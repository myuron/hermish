//! 利用者へのメッセージを標準エラーに出す。

use std::fmt::Display;
use std::io::{self, Write};

/// `hermish: ` を付けて、1行のエラーを出す。
pub fn error(message: impl Display) {
    write(&format!("hermish: {message}\n"));
}

/// そのまま出す。
///
/// 出せなくても、コマンドの実行は続ける。`eprint!` は、書けないと panic するので使わない。
pub fn write(text: &str) {
    let _ = io::stderr().write_all(text.as_bytes());
}
