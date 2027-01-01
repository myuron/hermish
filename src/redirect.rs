//! リダイレクト(XCU 2.7)。
//!
//! 外部コマンドでも組み込みコマンドでも、シェル自身のファイル記述子を一時的に変える。
//! 子プロセスはそれを引き継ぐ。こうすると、失敗をその場で知らせられ、`posix_spawn` も
//! 使える。できないときだけ、`fork` した子プロセスの中で行う([`needs_own_process`])。

use std::ffi::{OsStr, OsString, c_int};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::fs::FileTypeExt;
use std::{fmt, fs, io};

use hermish::syntax::ast::{Redirect, RedirectOp, RedirectTarget};

use crate::message::{self, describe};
use crate::shell::Shell;
use crate::{expand, fd, here_doc};

/// 行う直前のリダイレクト。
///
/// 語の展開は、変数を変えたりコマンドを動かしたりするので、1回だけにする。調べるときも
/// 行うときも、展開した結果を使う。
pub struct Action {
    /// 変える番号。
    to: RawFd,
    source: Source,
}

/// 番号が、リダイレクトのあとに指すもの。
enum Source {
    /// 開くファイルと、`open` のフラグ。
    File(OsString, c_int),
    /// 同じファイルを指させる番号。
    Descriptor(RawFd),
    Closed,
    HereDoc(Vec<u8>),
}

/// 書かれた順に、語を展開する。
pub fn expand(redirects: &[Redirect]) -> Vec<Action> {
    redirects.iter().map(Action::new).collect()
}

impl Action {
    fn new(redirect: &Redirect) -> Self {
        let (default, source) = match &redirect.target {
            RedirectTarget::HereDoc(here_doc) => (0, Source::HereDoc(expand::here_doc(here_doc))),
            RedirectTarget::File(op, word) => {
                let word = expand::word(word);
                match op {
                    RedirectOp::Read => (0, Source::File(word, libc::O_RDONLY)),
                    RedirectOp::ReadWrite => (0, Source::File(word, libc::O_RDWR | libc::O_CREAT)),
                    // `>|` が `>` と違うのは、`set -C` のときだけ。
                    RedirectOp::Write | RedirectOp::Clobber => {
                        (1, Source::File(word, CREATE | libc::O_TRUNC))
                    }
                    RedirectOp::Append => (1, Source::File(word, CREATE | libc::O_APPEND)),
                    RedirectOp::DuplicateInput => (0, descriptor(&word)),
                    RedirectOp::DuplicateOutput => (1, descriptor(&word)),
                }
            }
        };
        Action {
            to: redirect.fd.map_or(default, number),
            source,
        }
    }
}

const CREATE: c_int = libc::O_WRONLY | libc::O_CREAT;

/// リダイレクトで変えたファイル記述子。破棄すると、元に戻す。
#[derive(Default)]
pub struct Redirected {
    saved: Vec<Saved>,
    /// 利用者が使う、10以上の番号。控えに使うと、利用者に見えたり、上書きされたりする。
    mentioned: Vec<RawFd>,
    /// 元に戻さない。控えも作らない。
    permanent: bool,
}

struct Saved {
    fd: RawFd,
    /// 元のファイルの複製。もともと閉じていれば `None`。
    original: Option<OwnedFd>,
}

/// リダイレクトの失敗。
#[derive(Debug)]
pub struct Failure {
    /// ファイル名か番号。
    target: String,
    pub error: io::Error,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.target, describe(&self.error))
    }
}

impl Redirected {
    /// 変えたままにする。コマンドのための子プロセスで使う。
    pub fn permanent() -> Self {
        Redirected {
            saved: Vec::new(),
            mentioned: Vec::new(),
            permanent: true,
        }
    }

    /// パイプの端を、標準入力か標準出力にする。
    pub fn connect(&mut self, end: OwnedFd, to: RawFd) -> Result<(), Failure> {
        self.place(to, "pipe", || Ok(end))
    }

    /// 書かれた順に行い、失敗したらそこでやめる。
    pub fn apply(&mut self, shell: &Shell, actions: &[Action]) -> Result<(), Failure> {
        self.mentioned = actions.iter().flat_map(large_numbers).collect();
        actions
            .iter()
            .try_for_each(|action| self.perform(shell, action))
    }

    fn perform(&mut self, shell: &Shell, action: &Action) -> Result<(), Failure> {
        let to = action.to;
        match &action.source {
            Source::File(path, flags) => {
                self.place(to, &message::name(path), || fd::open(path, *flags))
            }
            Source::Descriptor(from) => self.duplicate(*from, to),
            Source::Closed => self.save(to).map(|()| fd::close(to)),
            Source::HereDoc(body) => {
                self.place(to, "here-document", || here_doc::open(shell, body))
            }
        }
    }

    /// `open` で開いたファイルを `to` に置く。`name` は、エラーに出す名前。
    fn place(
        &mut self,
        to: RawFd,
        name: &str,
        open: impl FnOnce() -> io::Result<OwnedFd>,
    ) -> Result<(), Failure> {
        // 閉じている番号は、開いたファイルがちょうどそこに来ることがあるので、先に控える。
        self.save(to)?;
        let file = open().map_err(|error| Failure {
            target: name.into(),
            error,
        })?;
        fd::move_to(file, to).map_err(|error| failure(to, error))
    }

    fn duplicate(&mut self, from: RawFd, to: RawFd) -> Result<(), Failure> {
        if !fd::is_open(from) {
            return Err(failure(from, fd::bad_descriptor()));
        }
        self.save(to)?;
        fd::copy_to(from, to).map_err(|error| failure(to, error))
    }

    /// あとで戻せるように、`fd` の今のファイルを控える。
    fn save(&mut self, fd: RawFd) -> Result<(), Failure> {
        if self.permanent || self.saved.iter().any(|saved| saved.fd == fd) {
            return Ok(());
        }
        let original = match fd::copy_aside(fd, &self.mentioned) {
            Ok(copy) => Some(copy),
            Err(err) if fd::is_bad_descriptor(&err) => None,
            Err(err) => return Err(failure(fd, err)),
        };
        self.saved.push(Saved { fd, original });
        Ok(())
    }
}

impl Drop for Redirected {
    fn drop(&mut self) {
        while let Some(Saved { fd, original }) = self.saved.pop() {
            match original {
                // 控えは開いていて、`fd` は前に開いていた番号なので、失敗しない。
                Some(copy) => _ = fd::copy_to(copy.as_raw_fd(), fd),
                None => fd::close(fd),
            }
        }
    }
}

/// シェルの中で行わずに、子プロセスに任せたほうがよいか。
///
/// パイプラインでは、次のどちらかがあると、シェルの中ではうまくいかない。
///
/// - 名前つきパイプを開くと、相手が開くまで止まる。その相手は、まだ始めていない、後ろの
///   コマンドかもしれない。
/// - 10以上の番号は、シェルが持っている、次のコマンドのためのパイプとぶつかる。
pub fn needs_own_process(actions: &[Action]) -> bool {
    actions.iter().any(|action| {
        large_numbers(action).next().is_some()
            || matches!(&action.source, Source::File(path, _) if is_named_pipe(path))
    })
}

fn is_named_pipe(path: &OsStr) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.file_type().is_fifo())
}

fn failure(fd: RawFd, error: io::Error) -> Failure {
    Failure {
        target: fd.to_string(),
        error,
    }
}

/// 大きすぎる番号は、開けない番号と同じエラーになる。
fn number(fd: u32) -> RawFd {
    RawFd::try_from(fd).unwrap_or(RawFd::MAX)
}

/// `<&` と `>&` のあとの番号か、閉じることを表す `-`。
fn descriptor(word: &OsStr) -> Source {
    match word.to_str() {
        Some("-") => Source::Closed,
        // `support::check` が数字だけだと確かめたので、失敗するのは大きすぎるとき。
        word => Source::Descriptor(word.and_then(|n| n.parse().ok()).unwrap_or(RawFd::MAX)),
    }
}

/// リダイレクトに書かれた、シェルが控えに使うかもしれない番号。
fn large_numbers(action: &Action) -> impl Iterator<Item = RawFd> + use<> {
    let from = match action.source {
        Source::Descriptor(from) => Some(from),
        _ => None,
    };
    from.into_iter()
        .chain([action.to])
        .filter(|&fd| fd >= fd::FIRST_INTERNAL)
}
