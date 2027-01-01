//! 標準入力から1行ずつ読む。

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsFd;
use std::{mem, ptr};

pub struct LineReader<R> {
    source: R,
}

impl LineReader<File> {
    /// `io::stdin()` は先読みするので使わず、バッファなしで読む。
    ///
    /// 先読みすると、`printf 'cat\nhello\n' | hermish` の `hello` をシェルが
    /// 取ってしまい、`cat` に届かない。
    pub fn stdin() -> io::Result<Self> {
        let fd = io::stdin().as_fd().try_clone_to_owned()?;
        Ok(LineReader {
            source: File::from(fd),
        })
    }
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
            line.push(byte[0]);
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
