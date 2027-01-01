//! 外部コマンドのファイルを探す。

use std::ffi::{CString, OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr;

use crate::shell::Shell;

/// `/` を含む名前はそのまま使い、含まなければ PATH から探す。
///
/// 実行できるファイルがなければ、同名の実行できないファイルを返す。「見つからない」
/// (127) と「見つかったが実行できない」(126) を区別するため。
pub fn find_program(shell: &Shell, name: &OsStr) -> Option<PathBuf> {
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
