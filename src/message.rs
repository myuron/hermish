//! 利用者へのメッセージを標準エラーに出す。

use std::ffi::OsStr;
use std::fmt::Display;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;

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

/// エラーに出すための、コマンドやファイルの名前。長ければ途中で切る。
///
/// シェルは、まだ誰も読んでいないパイプにエラーを書くことがある。パイプの容量より長い
/// と、読む相手を始める前に止まってしまう。
pub fn name(name: &OsStr) -> String {
    const LIMIT: usize = 1000;
    let bytes = name.as_bytes();
    if bytes.len() <= LIMIT {
        return name.to_string_lossy().into_owned();
    }
    // UTF-8 の文字の途中では切らない。
    let is_start = |&i: &usize| !matches!(bytes[i], 0x80..=0xbf);
    let end = (LIMIT - 3..=LIMIT).rev().find(is_start).unwrap_or(LIMIT);
    format!("{}...", String::from_utf8_lossy(&bytes[..end]))
}

/// Rust が付ける「(os error 2)」を除いたエラーの説明。
pub fn describe(err: &io::Error) -> String {
    let text = err.to_string();
    match text.split_once(" (os error") {
        Some((message, _)) => message.to_owned(),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_long_names_between_characters() {
        let long = |text: &str| name(OsStr::new(text));
        assert_eq!(long("日本語"), "日本語");
        assert_eq!(long(&"a".repeat(1000)), "a".repeat(1000));
        assert_eq!(long(&"a".repeat(1001)), "a".repeat(1000) + "...");
        assert_eq!(long(&"日".repeat(1000)), "日".repeat(333) + "...");
    }
}
