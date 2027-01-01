//! 外部コマンドを探して実行し、終わるのを待つ。

use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{self, ExitStatus};

use crate::command::Command;
use crate::message;
use crate::shell::Shell;

const NOT_EXECUTABLE: u8 = 126;
const NOT_FOUND: u8 = 127;

/// コマンドを実行し、終了ステータスを返す。
pub fn run(shell: &Shell, command: &Command) -> u8 {
    let name = command.name.display();
    let path = shell.env.get(OsStr::new("PATH"));
    let Some(program) = find_program(&command.name, path) else {
        message::error(format_args!("{name}: command not found"));
        return NOT_FOUND;
    };

    let result = process::Command::new(program)
        .arg0(&command.name)
        .args(&command.args)
        .env_clear()
        .envs(&shell.env)
        .status();
    match result {
        Ok(status) => exit_code(status),
        Err(err) => {
            message::error(format_args!("{name}: {}", describe(&err)));
            if err.kind() == ErrorKind::NotFound {
                NOT_FOUND
            } else {
                NOT_EXECUTABLE
            }
        }
    }
}

/// `/` を含む名前はそのまま使い、含まなければ PATH から探す。
///
/// 実行できるファイルがなければ、同名の実行できないファイルを返す。「見つからない」
/// (127) と「見つかったが実行できない」(126) を区別するため。
fn find_program(name: &OsStr, path: Option<&OsString>) -> Option<PathBuf> {
    if name.as_bytes().contains(&b'/') {
        return Some(name.into());
    }

    let mut not_executable = None;
    for dir in std::env::split_paths(path?) {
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
        if metadata.permissions().mode() & 0o111 != 0 {
            return Some(candidate);
        }
        not_executable.get_or_insert(candidate);
    }
    not_executable
}

/// シグナルで終わったコマンドは、128 にシグナル番号を足した値にする。
fn exit_code(status: ExitStatus) -> u8 {
    match (status.code(), status.signal()) {
        (Some(code), _) => code as u8,
        (None, Some(signal)) => 128 + signal as u8,
        (None, None) => 1,
    }
}

/// Rust が付ける「(os error 2)」を除いたエラーの説明。
pub fn describe(err: &io::Error) -> String {
    let text = err.to_string();
    match text.split_once(" (os error") {
        Some((message, _)) => message.to_owned(),
        None => text,
    }
}
