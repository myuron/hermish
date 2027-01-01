//! 標準入力から1行ずつ読む。

use std::io::{self, Read};
use std::{mem, ptr};

/// 標準入力。`io::stdin()` は先読みするので使わない。
///
/// 先読みすると、`printf 'cat\nhello\n' | hermish` の `hello` をシェルが取ってしまい、
/// `cat` に届かない。複製した番号から読むと、利用者がリダイレクトに使う番号とぶつかる
/// ので、0番をそのまま使う。
pub struct Stdin;

impl Read for Stdin {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            // SAFETY: `buffer` には、その長さまで書き込める。
            let length =
                unsafe { libc::read(libc::STDIN_FILENO, buffer.as_mut_ptr().cast(), buffer.len()) };
            if let Ok(length) = usize::try_from(length) {
                return Ok(length);
            }
            let err = io::Error::last_os_error();
            // 端末などの設定は共有されるので、前のコマンドが変えたままにすることがある。
            if err.kind() != io::ErrorKind::WouldBlock || !clear_nonblocking() {
                return Err(err);
            }
        }
    }
}

/// 標準入力を、入力が来るまで待つ設定に戻す。できたら `true`。
fn clear_nonblocking() -> bool {
    // SAFETY: 設定を読み書きするだけで、ポインタは渡さない。
    unsafe {
        let flags = libc::fcntl(libc::STDIN_FILENO, libc::F_GETFL);
        flags >= 0 && libc::fcntl(libc::STDIN_FILENO, libc::F_SETFL, flags & !libc::O_NONBLOCK) >= 0
    }
}

pub struct LineReader<R> {
    pub source: R,
}

impl<R: Read> LineReader<R> {
    /// 次の1行を、改行も含めて `line` の後ろに足す。入力が終わっていれば `false`。
    pub fn read_line(&mut self, line: &mut Vec<u8>) -> io::Result<bool> {
        let start = line.len();
        let mut byte = [0];
        loop {
            if self.source.read(&mut byte)? == 0 {
                return Ok(line.len() > start);
            }
            // ヌル文字は、引数にも変数にもできない。dash や bash と同じく捨てる。
            if byte[0] != 0 {
                line.push(byte[0]);
            }
            if byte[0] == b'\n' {
                return Ok(true);
            }
        }
    }
}

/// 端末に届いていて、まだ読んでいない入力を捨てる。
///
/// 長い貼り付けは何回かに分かれて届くので、少しの間、何も来なくなるまで続ける。
pub fn discard_typed_lines() {
    const QUIET: libc::timeval = libc::timeval {
        tv_sec: 0,
        tv_usec: 30_000,
    };
    loop {
        // SAFETY: fd_set はゼロで初期化してよく、渡すポインタはすべて有効。
        let more = unsafe {
            // 端末が切れると、ずっと「読める」ままになるので、そこでやめる。
            if libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH) != 0 {
                return;
            }
            let mut stdin: libc::fd_set = mem::zeroed();
            libc::FD_SET(libc::STDIN_FILENO, &mut stdin);
            libc::select(
                libc::STDIN_FILENO + 1,
                &mut stdin,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut { QUIET },
            )
        };
        if more <= 0 {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_lines_and_keeps_an_unterminated_last_line() {
        let mut reader = LineReader {
            source: &b"one\n\ntwo"[..],
        };
        let mut read = || {
            let mut line = b"> ".to_vec();
            let more = reader.read_line(&mut line).unwrap();
            (more, String::from_utf8(line).unwrap())
        };
        assert_eq!(read(), (true, "> one\n".into()));
        assert_eq!(read(), (true, "> \n".into()));
        assert_eq!(read(), (true, "> two".into()));
        assert_eq!(read(), (false, "> ".into()));
    }

    #[test]
    fn drops_null_bytes() {
        let mut reader = LineReader {
            source: &b"a\0b\n\0"[..],
        };
        let mut line = Vec::new();
        assert!(reader.read_line(&mut line).unwrap());
        assert_eq!(line, b"ab\n");
        assert!(!reader.read_line(&mut line).unwrap());
    }

    #[test]
    fn does_not_read_past_the_newline() {
        let mut source = &b"cat\nrest\n"[..];
        LineReader {
            source: &mut source,
        }
        .read_line(&mut Vec::new())
        .unwrap();
        assert_eq!(source, b"rest\n");
    }
}
