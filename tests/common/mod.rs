//! hermish を起動するテストで使う、共通の関数。

// テストのファイルごとに別々にコンパイルされ、使わない関数もある。
#![allow(dead_code)]

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

pub fn hermish() -> Command {
    Command::new(env!("CARGO_BIN_EXE_hermish"))
}

/// `script` を標準入力から流し込んで、終わるまで待つ。
pub fn run(command: &mut Command, script: &str) -> Output {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

pub fn stdout(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

pub fn stderr(output: &Output) -> &str {
    std::str::from_utf8(&output.stderr).unwrap()
}

/// テストごとの空のディレクトリ。パスはシンボリックリンクを含まない。
pub fn temp_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

pub fn write_script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// `dir` で `script` を実行し、標準出力、標準エラー、終了ステータスを返す。
pub fn run_in(dir: &Path, script: &str) -> (String, String, i32) {
    let output = run(hermish().current_dir(dir), script);
    (
        stdout(&output).into(),
        stderr(&output).into(),
        output.status.code().unwrap(),
    )
}
