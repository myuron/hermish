//! ヒアドキュメントの本文を、コマンドが読めるファイルにする(XCU 2.7.4)。

use std::ffi::{CString, OsStr, OsString};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStringExt;
use std::path::Path;

use crate::fd;
use crate::shell::Shell;
use crate::signals;

/// これより長い本文は、パイプに入れてみない。
const PIPE_LIMIT: usize = 64 * 1024;

/// 本文を読み出せるファイル。
///
/// パイプに全部入れば、それを使う。入りきらなければ、読む相手がいないまま書くと止まって
/// しまうので、一時ファイルにする。
pub fn open(shell: &Shell, body: &[u8]) -> io::Result<OwnedFd> {
    if body.len() <= PIPE_LIMIT {
        let (reader, writer) = fd::pipe()?;
        fd::set_nonblocking(writer.as_raw_fd())?;
        if fd::write_all(writer.as_raw_fd(), body).is_ok() {
            return Ok(reader);
        }
    }

    let tmpdir = shell.env.get(OsStr::new("TMPDIR"));
    let in_tmpdir = tmpdir
        .filter(|dir| !dir.is_empty())
        .map(|dir| temporary_file(Path::new(dir), body));
    match in_tmpdir {
        Some(Ok(file)) => Ok(file),
        _ => temporary_file(Path::new("/tmp"), body),
    }
}

/// `body` を書いた、名前のない読み込み用のファイル。
fn temporary_file(dir: &Path, body: &[u8]) -> io::Result<OwnedFd> {
    let template = dir.join("hermish.XXXXXX").into_os_string();
    let (path, writer) = fd::create_temporary(CString::new(template.into_vec())?)?;
    let path = OsString::from_vec(path.into_bytes());
    // 書き込めるほうを渡すと、コマンドが本文を変えられるので、開き直す。
    let reader = fd::open(&path, libc::O_RDONLY);
    // 開いている間は、名前がなくても読める。
    std::fs::remove_file(&path)?;
    signals::without_size_signal(|| fd::write_all(writer.as_raw_fd(), body))?;
    reader
}
