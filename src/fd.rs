//! ファイル記述子の操作。

use std::ffi::{CString, OsStr, c_int};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;

/// シェルが自分のために使う番号は、ここから上にする。0から9は、利用者が使う(XCU 2.7)。
pub const FIRST_INTERNAL: c_int = 10;

/// 失敗した場合の -1 を、エラーにする。シグナルで中断されても、やり直さない。
fn check(result: c_int) -> io::Result<c_int> {
    match result {
        0.. => Ok(result),
        _ => Err(io::Error::last_os_error()),
    }
}

/// ファイルを開く。子プロセスには渡らない。
///
/// 名前つきパイプでは、相手が開くまで待つ。Ctrl-C でやめられるように、標準ライブラリと
/// 違って、シグナルで中断されたらエラーにする。
pub fn open(path: &OsStr, flags: c_int) -> io::Result<OwnedFd> {
    let path = CString::new(path.as_bytes())?;
    // シェルがセッションの先頭のとき、開いた端末を制御端末にしてしまわない。
    let flags = flags | libc::O_CLOEXEC | libc::O_NOCTTY;
    // SAFETY: `path` はヌル文字で終わる。返った番号は、ほかの誰も持っていない。
    unsafe {
        let fd = check(libc::open(path.as_ptr(), flags, 0o666 as libc::c_uint))?;
        Ok(OwnedFd::from_raw_fd(fd))
    }
}

/// `fd` の複製を、シェルだけが使う番号に作る。子プロセスには渡らない。
pub fn copy_aside(fd: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: 返った番号は、ほかの誰も持っていない。
    unsafe {
        let copy = check(libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, FIRST_INTERNAL));
        let copy = copy.map_err(|err| match err.raw_os_error() {
            // 番号が、開ける数の上限を超えている。
            Some(libc::EINVAL) => io::Error::from_raw_os_error(libc::EMFILE),
            _ => err,
        })?;
        Ok(OwnedFd::from_raw_fd(copy))
    }
}

/// `from` の複製を `to` に作る。`to` が開いていれば置き換える。子プロセスにも渡る。
pub fn copy_to(from: RawFd, to: RawFd) -> io::Result<()> {
    loop {
        // SAFETY: 番号を渡すだけで、`to` を OwnedFd で持たないのは呼ぶ側の責任。
        let result = unsafe {
            match from == to {
                // 同じ番号の dup2 は何もしないので、子プロセスに渡らないままになる。
                true => check(libc::fcntl(to, libc::F_SETFD, 0)),
                false => check(libc::dup2(from, to)),
            }
        };
        match result {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            result => return result.map(drop),
        }
    }
}

/// 読む側と書く側。どちらも、シェルだけが使う番号で、子プロセスには渡らない。
pub fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut ends = [0; 2];
    // SAFETY: `ends` には2つ書き込める。返った番号は、ほかの誰も持っていない。
    let (reader, writer) = unsafe {
        check(libc::pipe(ends.as_mut_ptr()))?;
        (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1]))
    };
    Ok((
        copy_aside(reader.as_raw_fd())?,
        copy_aside(writer.as_raw_fd())?,
    ))
}

/// 読み書きで待たずに、エラーを返すようにする。
pub fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: 設定を読み書きするだけで、ポインタは渡さない。
    unsafe {
        let flags = check(libc::fcntl(fd, libc::F_GETFL))?;
        check(libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK))?;
    }
    Ok(())
}

/// 自分だけが読み書きできる、新しいファイルを作る。`template` の最後の `XXXXXX` を、
/// 使われていない名前に変える。子プロセスには渡らない。
pub fn create_temporary(template: CString) -> io::Result<(CString, OwnedFd)> {
    let template = template.into_raw();
    // SAFETY: `template` は書き換えてよい文字列で、長さは変わらない。返った番号は、
    // ほかの誰も持っていない。
    unsafe {
        let fd = check(libc::mkstemp(template));
        let path = CString::from_raw(template);
        let file = OwnedFd::from_raw_fd(fd?);
        // umask によっては、自分でも開き直せない。
        check(libc::fchmod(file.as_raw_fd(), 0o600))?;
        Ok((path, copy_aside(file.as_raw_fd())?))
    }
}

/// 閉じる。もともと開いていなくてもよい。
pub fn close(fd: RawFd) {
    // SAFETY: `fd` を OwnedFd で持たないのは、呼ぶ側の責任。
    unsafe { libc::close(fd) };
}

/// 全部を書く。
pub fn write_all(fd: RawFd, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        // SAFETY: `bytes` は、その長さまで読める。
        let length = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
        match usize::try_from(length) {
            Ok(length) => bytes = &bytes[length..],
            Err(_) => {
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::Interrupted {
                    return Err(err);
                }
            }
        }
    }
    Ok(())
}

/// 利用者に見えるものか。開いていなければ `None`。
///
/// シェルだけが使うものには、子プロセスに渡さない印を、いつも付けてある。利用者が使う
/// ものには付かず、印の付いたものを親から受け継ぐこともない。
fn is_visible(fd: RawFd) -> Option<bool> {
    // SAFETY: 設定を読むだけで、ポインタは渡さない。
    let flags = check(unsafe { libc::fcntl(fd, libc::F_GETFD) }).ok()?;
    Some(flags & libc::FD_CLOEXEC == 0)
}

/// 利用者から見て、開いているか。
pub fn is_open(fd: RawFd) -> bool {
    is_visible(fd) == Some(true)
}

/// シェルが、自分のために開いているものか。
pub fn is_internal(fd: RawFd) -> bool {
    fd >= FIRST_INTERNAL && is_visible(fd) == Some(false)
}

/// [`copy_to`] で置き換えた番号を、またシェルだけが使うものにする。
pub fn make_internal(fd: RawFd) {
    // SAFETY: 設定を変えるだけで、ポインタは渡さない。
    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
}

pub fn is_bad_descriptor(err: &io::Error) -> bool {
    err.raw_os_error() == Some(libc::EBADF)
}

pub fn bad_descriptor() -> io::Error {
    io::Error::from_raw_os_error(libc::EBADF)
}

/// 開いたファイルを `to` に移す。`to` が開いていれば置き換える。子プロセスにも渡る。
pub fn move_to(file: OwnedFd, to: RawFd) -> io::Result<()> {
    if file.as_raw_fd() != to {
        return copy_to(file.as_raw_fd(), to);
    }
    // 閉じていた番号に、ちょうど開いた。破棄すると閉じてしまうので、手放す。
    let fd = file.into_raw_fd();
    copy_to(fd, to)
}
