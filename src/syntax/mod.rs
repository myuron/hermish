//! POSIX.1-2024 のシェル言語(XCU 2章)を読み取って、構文木にする。
//!
//! 端末にも実行にも依存しないので、スクリプトの実行だけでなく、構文ハイライトや、
//! 入力中の行が完結しているかの判定にも使える。
//!
//! - [`Parser`] が入力を読み、[`ast`] の構文木を返す。
//! - 「続きの入力が要る」と「構文が間違っている」は、[`Error::is_incomplete`] で
//!   区別できる。
//!   入力中の行が完結しているかは、[`Source`] で続きを求められるかを見るとわかる。行末
//!   の `\` のように、そこで終わっても正しい続きもあるため。
//! - 位置([`Span`])は、どれも [`Parser::text`] の中のバイト位置。

pub mod ast;
mod error;
mod grammar;
mod here_doc;
mod lexer;
mod origin;
mod parser;
mod word;

pub use ast::Span;
pub use error::{Error, ErrorKind};
pub use parser::{Parser, Source};

/// 変数や関数の名前に使える語か(XBD 3.216 Name)。
pub fn is_name(word: &[u8]) -> bool {
    word.first().is_some_and(|byte| !byte.is_ascii_digit())
        && word.iter().copied().all(is_name_byte)
}

fn is_name_byte(byte: u8) -> bool {
    byte == b'_' || byte.is_ascii_alphanumeric()
}
