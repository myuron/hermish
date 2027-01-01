//! リダイレクト(XCU 2.7)。
//!
//! 外部コマンドでも組み込みコマンドでも、シェル自身のファイル記述子を一時的に変える。
//! 子プロセスはそれを引き継ぐ。こうすると、失敗をその場で知らせられ、`posix_spawn` も
//! 使える。

use std::ffi::{OsStr, c_int};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::{fmt, io};

use hermish::syntax::ast::{Redirect, RedirectOp, RedirectTarget};

use crate::message::describe;
use crate::{expand, fd};

/// リダイレクトで変えたファイル記述子。破棄すると、元に戻す。
#[derive(Default)]
pub struct Redirected {
    saved: Vec<Saved>,
    /// 利用者が使う、10以上の番号。控えに使うと、利用者に見えたり、上書きされたりする。
    mentioned: Vec<RawFd>,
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
    /// 書かれた順に行い、失敗したらそこでやめる。
    pub fn apply(&mut self, redirects: &[Redirect]) -> Result<(), Failure> {
        self.mentioned = redirects.iter().flat_map(large_numbers).collect();
        redirects
            .iter()
            .try_for_each(|redirect| self.redirect(redirect))
    }

    fn redirect(&mut self, redirect: &Redirect) -> Result<(), Failure> {
        let RedirectTarget::File(op, word) = &redirect.target else {
            unreachable!("support::check() rejects here-documents");
        };
        let default = match op {
            RedirectOp::Read | RedirectOp::ReadWrite | RedirectOp::DuplicateInput => 0,
            RedirectOp::Write
            | RedirectOp::Clobber
            | RedirectOp::Append
            | RedirectOp::DuplicateOutput => 1,
        };
        let to = redirect.fd.map_or(default, number);
        let word = expand::word(word);

        let flags = match op {
            RedirectOp::Read => libc::O_RDONLY,
            // `>|` が `>` と違うのは、`set -C` のときだけ。
            RedirectOp::Write | RedirectOp::Clobber => {
                libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC
            }
            RedirectOp::Append => libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND,
            RedirectOp::ReadWrite => libc::O_RDWR | libc::O_CREAT,
            RedirectOp::DuplicateInput | RedirectOp::DuplicateOutput => {
                return match descriptor(word.as_bytes()) {
                    Some(from) => self.duplicate(from, to),
                    None => self.save(to).map(|()| fd::close(to)),
                };
            }
        };
        self.open(&word, flags, to)
    }

    fn open(&mut self, path: &OsStr, flags: c_int, to: RawFd) -> Result<(), Failure> {
        // 閉じている番号は、開いたファイルがちょうどそこに来ることがあるので、先に控える。
        self.save(to)?;
        let file = fd::open(path, flags).map_err(|error| Failure {
            target: path.display().to_string(),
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
        if self.saved.iter().any(|saved| saved.fd == fd) {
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

/// `<&` と `>&` のあとの番号。`-` なら `None` で、閉じることを表す。
fn descriptor(word: &[u8]) -> Option<RawFd> {
    let word = std::str::from_utf8(word).ok().filter(|word| *word != "-")?;
    // `support::check` が数字だけだと確かめたので、失敗するのは大きすぎるとき。
    Some(word.parse().unwrap_or(RawFd::MAX))
}

/// リダイレクトに書かれた、シェルが控えに使うかもしれない番号。
fn large_numbers(redirect: &Redirect) -> impl Iterator<Item = RawFd> + use<> {
    let from = match &redirect.target {
        RedirectTarget::File(RedirectOp::DuplicateInput | RedirectOp::DuplicateOutput, word) => {
            descriptor(expand::word(word).as_bytes())
        }
        _ => None,
    };
    let to = redirect.fd.map(number);
    from.into_iter()
        .chain(to)
        .filter(|&fd| fd >= fd::FIRST_INTERNAL)
}
