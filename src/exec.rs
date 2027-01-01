//! 外部コマンドを探して実行し、終わるのを待つ。

use std::ffi::{CString, OsStr, OsString};
use std::io::{self, ErrorKind};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr;

use crate::command::Command;
use crate::process::{self, Ended, Image};
use crate::shell::Shell;

const NOT_EXECUTABLE: u8 = 126;
const NOT_FOUND: u8 = 127;

/// コマンドを実行し、終わり方を返す。
pub fn run(shell: &Shell, command: Command) -> Ended {
    let name = command.name.clone();
    let name = name.display();
    let Some(program) = find_program(shell, &command.name) else {
        shell.error(format_args!("{name}: command not found"));
        return Ended::Exited(NOT_FOUND);
    };

    let mut args = command.args;
    args.insert(0, command.name);
    let result = Image::new(program, args, &shell.env)
        .and_then(|image| image.spawn())
        .and_then(process::wait);
    result.unwrap_or_else(|err| {
        shell.error(format_args!("{name}: {}", describe(&err)));
        Ended::Exited(match err.kind() {
            ErrorKind::NotFound => NOT_FOUND,
            _ => NOT_EXECUTABLE,
        })
    })
}

/// `/` を含む名前はそのまま使い、含まなければ PATH から探す。
///
/// 実行できるファイルがなければ、同名の実行できないファイルを返す。「見つからない」
/// (127) と「見つかったが実行できない」(126) を区別するため。
fn find_program(shell: &Shell, name: &OsStr) -> Option<PathBuf> {
    if name.as_bytes().contains(&b'/') {
        return Some(name.into());
    }

    let path = match shell.env.get(OsStr::new("PATH")) {
        Some(path) => path,
        None => &standard_path(),
    };
    let mut not_executable = None;
    for dir in std::env::split_paths(path) {
        // PATH の空の要素は、現在のディレクトリを表す。
        let candidate = if dir.as_os_str().is_empty() {
            Path::new(".").join(name)
        } else {
            dir.join(name)
        };
        let Ok(metadata) = candidate.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        if is_executable(&candidate) {
            return Some(candidate);
        }
        not_executable.get_or_insert(candidate);
    }
    not_executable
}

/// 標準のコマンドがそろっている PATH。環境変数 PATH がないときに使う。
fn standard_path() -> OsString {
    // SAFETY: 長さが0なら書き込まず、必要な長さだけを返す。
    let length = unsafe { libc::confstr(libc::_CS_PATH, ptr::null_mut(), 0) };
    let mut path = vec![0; length];
    // SAFETY: `path` には `length` バイトまで書き込める。
    unsafe { libc::confstr(libc::_CS_PATH, path.as_mut_ptr().cast(), length) };
    // 最後のヌル文字を除く。
    path.pop();
    OsString::from_vec(path)
}

/// 自分に実行する権限があるか。
fn is_executable(path: &Path) -> bool {
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `path` はヌル文字で終わる文字列。
    let result =
        unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::X_OK, libc::AT_EACCESS) };
    result == 0
}

/// Rust が付ける「(os error 2)」を除いたエラーの説明。
pub fn describe(err: &io::Error) -> String {
    let text = err.to_string();
    match text.split_once(" (os error") {
        Some((message, _)) => message.to_owned(),
        None => text,
    }
}
