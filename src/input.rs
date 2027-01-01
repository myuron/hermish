//! 標準入力から1行ずつ読む。

use std::fs::File;
use std::io::{self, ErrorKind, Read};
use std::os::fd::AsFd;
use std::{mem, ptr};

#[derive(Debug, PartialEq, Eq)]
pub enum Input {
    /// 改行を除いた1行。
    Line(Vec<u8>),
    /// 入力中に Ctrl-C が押された。
    Interrupted,
    Eof,
}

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
    pub fn read_line(&mut self) -> io::Result<Input> {
        let mut line = Vec::new();
        let mut byte = [0];
        loop {
            match self.source.read(&mut byte) {
                Ok(0) if line.is_empty() => return Ok(Input::Eof),
                Ok(0) => return Ok(Input::Line(line)),
                Ok(_) if byte[0] == b'\n' => return Ok(Input::Line(line)),
                Ok(_) => line.push(byte[0]),
                Err(err) if err.kind() == ErrorKind::Interrupted => return Ok(Input::Interrupted),
                Err(err) => return Err(err),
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

    fn line(text: &str) -> Input {
        Input::Line(text.into())
    }

    #[test]
    fn splits_lines_and_keeps_an_unterminated_last_line() {
        let mut reader = LineReader {
            source: &b"one\n\ntwo"[..],
        };
        assert_eq!(reader.read_line().unwrap(), line("one"));
        assert_eq!(reader.read_line().unwrap(), line(""));
        assert_eq!(reader.read_line().unwrap(), line("two"));
        assert_eq!(reader.read_line().unwrap(), Input::Eof);
    }

    #[test]
    fn does_not_read_past_the_newline() {
        let mut source = &b"cat\nrest\n"[..];
        LineReader {
            source: &mut source,
        }
        .read_line()
        .unwrap();
        assert_eq!(source, b"rest\n");
    }
}
