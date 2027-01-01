//! 構文木の語を、コマンドに渡す文字列にする(XCU 2.6)。
//!
//! 今できるのは、引用符を外すことだけ。展開が要る語は、先に `support::check` が断る。

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;

use hermish::syntax::ast::{HereDoc, PartKind, Word, WordPart};

pub fn words(words: &[Word]) -> Vec<OsString> {
    words.iter().map(word).collect()
}

pub fn word(word: &Word) -> OsString {
    OsString::from_vec(value(word))
}

/// 代入する値。
pub fn value(word: &Word) -> Vec<u8> {
    let mut value = Vec::new();
    append(&word.parts, &mut value);
    value
}

/// ヒアドキュメントの本文。
pub fn here_doc(here_doc: &HereDoc) -> Vec<u8> {
    value(here_doc.body())
}

fn append(parts: &[WordPart], value: &mut Vec<u8>) {
    for part in parts {
        match &part.kind {
            PartKind::Literal(text) | PartKind::Quoted(text) => value.extend(text),
            PartKind::DoubleQuoted(inner) => append(inner, value),
            PartKind::Tilde(_)
            | PartKind::Parameter(_)
            | PartKind::Command(_)
            | PartKind::Arithmetic(_)
            | PartKind::BadSubstitution(_) => unreachable!("support::check() rejects expansions"),
        }
    }
}

#[cfg(test)]
mod tests {
    use hermish::syntax::Parser;
    use hermish::syntax::ast::CommandKind;

    use super::*;

    #[test]
    fn removes_quotes() {
        for (line, expected) in [
            ("  echo\ta   日本語 ", &["echo", "a", "日本語"][..]),
            (
                r#"e'ch'o 'a  b'"c d"\ e '' "" $'\t' \日"#,
                &["echo", "a  bc d e", "", "", "\t", "日"],
            ),
            (
                r#"ls '*' "?" \[a] [a"]" ]["#,
                &["ls", "*", "?", "[a]", "[a]", "]["],
            ),
        ] {
            let list = Parser::new(line).next_command().unwrap().unwrap();
            let CommandKind::Simple(simple) = &list.items[0].and_or.first.commands[0].kind else {
                panic!("{line}");
            };
            assert_eq!(words(&simple.words), expected);
        }
    }
}
