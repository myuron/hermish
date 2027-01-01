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
    /// 番号でも `-` でもなかった、`<&` と `>&` のあとの語。
    Invalid(OsString),
    HereDoc(Vec<u8>),
}

/// 書かれた順に、語を展開する。
pub fn expand(shell: &mut Shell, redirects: &[Redirect]) -> Result<Vec<Action>, expand::Error> {
    let actions = redirects.iter();
    actions
        .map(|redirect| Action::new(shell, redirect))
        .collect()
}

impl Action {
    fn new(shell: &mut Shell, redirect: &Redirect) -> Result<Self, expand::Error> {
        let (default, source) = match &redirect.target {
            RedirectTarget::HereDoc(here_doc) => {
                (0, Source::HereDoc(expand::here_doc(shell, here_doc)?))
            }
            RedirectTarget::File(op, word) => {
                let word = expand::word(shell, word)?;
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
        Ok(Action {
            to: redirect.fd.map_or(default, number),
            source,
        })
    }
}

const CREATE: c_int = libc::O_WRONLY | libc::O_CREAT;

/// リダイレクトで変えたファイル記述子。破棄すると、元に戻す。
#[derive(Default)]
pub struct Redirected {
    /// 変えた順。1つの番号が何度も出てくることがある。
    saved: Vec<Saved>,
    /// 元に戻さない。控えも作らない。
    permanent: bool,
}

struct Saved {
    fd: RawFd,
    /// 元のファイルの複製。もともと閉じていれば `None`。
    original: Option<OwnedFd>,
    /// 元のファイルは、シェルだけが使うものだった。
    internal: bool,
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
            permanent: true,
        }
    }

    /// パイプの端を、標準入力か標準出力にする。
    pub fn connect(&mut self, end: OwnedFd, to: RawFd) -> Result<(), Failure> {
        self.place(to, "pipe", || Ok(end))
    }

    /// 書かれた順に行い、失敗したらそこでやめる。
    pub fn apply(&mut self, shell: &Shell, actions: &[Action]) -> Result<(), Failure> {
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
            Source::Invalid(word) => Err(Failure {
                target: message::name(word),
                error: io::Error::new(io::ErrorKind::InvalidInput, "not a file descriptor"),
            }),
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
    ///
    /// 利用者が10以上の番号を使うと、シェルが使っている番号とぶつかることがある。利用者
    /// からは閉じているように見せるが、シェルのためには、ほかの番号と同じように控えて
    /// 戻す。同じコマンドで先に作った控えともぶつかるので、変えたことのある番号でも、
    /// もう一度控える。
    fn save(&mut self, fd: RawFd) -> Result<(), Failure> {
        let internal = fd::is_internal(fd);
        let done = !internal && self.saved.iter().any(|saved| saved.fd == fd);
        if self.permanent || done {
            return Ok(());
        }
        let original = match fd::copy_aside(fd) {
            Ok(copy) => Some(copy),
            Err(err) if fd::is_bad_descriptor(&err) => None,
            Err(err) => return Err(failure(fd, err)),
        };
        self.saved.push(Saved {
            fd,
            original,
            internal,
        });
        Ok(())
    }
}

impl Drop for Redirected {
    fn drop(&mut self) {
        while let Some(saved) = self.saved.pop() {
            match saved.original {
                // 控えは開いていて、`fd` は前に開いていた番号なので、失敗しない。
                Some(copy) => _ = fd::copy_to(copy.as_raw_fd(), saved.fd),
                None => fd::close(saved.fd),
            }
            if saved.internal {
                fd::make_internal(saved.fd);
            }
        }
    }
}

/// シェルの中で行わずに、子プロセスに任せたほうがよいか。
///
/// 名前つきパイプを開くと、相手が開くまで止まる。パイプラインでは、その相手が、まだ
/// 始めていない、後ろのコマンドかもしれない。
pub fn needs_own_process(actions: &[Action]) -> bool {
    let opens_pipe =
        |action: &Action| matches!(&action.source, Source::File(path, _) if is_named_pipe(path));
    actions.iter().any(opens_pipe)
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
        Some(number) if is_number(number) => {
            // 失敗するのは、大きすぎるときだけ。
            Source::Descriptor(number.parse().unwrap_or(RawFd::MAX))
        }
        _ => Source::Invalid(word.to_owned()),
    }
}

fn is_number(word: &str) -> bool {
    !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use crate::process;

    use super::*;

    fn apply(redirected: &mut Redirected, to: RawFd, source: Source) -> bool {
        let action = Action { to, source };
        redirected
            .apply(&Shell::new("test".into()), &[action])
            .is_ok()
    }

    fn null() -> Source {
        Source::File("/dev/null".into(), libc::O_RDWR)
    }

    /// 複合コマンドと、その中のコマンドのように、リダイレクトが重なったとき。
    fn nested() -> Result<(), &'static str> {
        let ensure = |ok: bool, what| if ok { Ok(()) } else { Err(what) };
        let mut outer = Redirected::default();
        ensure(apply(&mut outer, 5, null()), "outer")?;
        ensure(apply(&mut outer, 1, null()), "outer")?;
        let Some(copy) = &outer.saved[1].original else {
            return Err("saved");
        };
        let copy = copy.as_raw_fd();

        let mut inner = Redirected::default();
        let reached = apply(&mut inner, 5, Source::Descriptor(copy));
        ensure(!reached, "the saved descriptor is reachable")?;
        ensure(apply(&mut inner, copy, Source::Descriptor(5)), "inner")?;
        ensure(fd::is_open(copy), "the number belongs to the user now")?;
        ensure(apply(&mut inner, copy, Source::Closed), "inner")?;
        ensure(!fd::is_open(copy), "the number is closed")?;
        drop(inner);
        ensure(fd::is_internal(copy), "the saved descriptor would leak")?;
        ensure(fd::is_open(5), "5 is restored")?;
        drop(outer);
        ensure(!fd::is_internal(copy), "the saved descriptor is closed")
    }

    #[test]
    fn nested_redirections_cannot_reach_saved_descriptors() {
        // ほかのテストのスレッドが開くファイルと、番号がぶつからないようにする。
        let Some(pid) = process::fork().unwrap() else {
            let status = nested().map_or_else(
                |what| {
                    message::error(what);
                    1
                },
                |()| 0,
            );
            process::exit(status);
        };
        assert_eq!(process::wait(pid), process::Ended::Exited(0));
    }
}
