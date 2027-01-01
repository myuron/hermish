//! 外部コマンドを実行し、終わるのを待つ。

use std::ffi::OsString;
use std::io::ErrorKind;

use crate::message::describe;
use crate::process::{self, Ended, Image};
use crate::search::find_program;
use crate::shell::Shell;

const NOT_EXECUTABLE: u8 = 126;
const NOT_FOUND: u8 = 127;

/// コマンドを実行し、終わり方を返す。`words` は、コマンド名と引数。
pub fn run(shell: &Shell, words: Vec<OsString>) -> Ended {
    let name = words[0].clone();
    let Some(program) = find_program(shell, &name) else {
        shell.error(format_args!("{}: command not found", name.display()));
        return Ended::Exited(NOT_FOUND);
    };
    let result = Image::new(program, words, &shell.env)
        .and_then(|image| image.spawn())
        .and_then(process::wait);
    result.unwrap_or_else(|err| {
        shell.error(format_args!("{}: {}", name.display(), describe(&err)));
        Ended::Exited(match err.kind() {
            ErrorKind::NotFound => NOT_FOUND,
            _ => NOT_EXECUTABLE,
        })
    })
}
