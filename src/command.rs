//! 構文木から、今のシェルが実行できるコマンドを取り出す。
//!
//! 実行できるのは、展開の要らない語だけでできた、1つの単純コマンド。ほかは読み取れても
//! まだ実行できないので、一部だけを動かさずに、全体をエラーにする。

use std::ffi::OsString;
use std::fmt;
use std::os::unix::ffi::OsStringExt;

use hermish::syntax::Span;
use hermish::syntax::ast::{self, CommandKind, List, PartKind, Word, WordPart};

#[derive(Debug, PartialEq, Eq)]
pub struct Command {
    pub name: OsString,
    pub args: Vec<OsString>,
}

/// 読み取れたが、まだ実行できない構文。
#[derive(Debug, PartialEq, Eq)]
pub struct Unsupported {
    feature: &'static str,
    found: String,
}

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} not supported yet: `{}`", self.feature, self.found)
    }
}

/// 空行やコメントだけなら `None`。`text` は、`list` の位置が指す入力。
pub fn from_list(list: &List, text: &[u8]) -> Result<Option<Command>, Unsupported> {
    let Some(item) = list.items.first() else {
        return Ok(None);
    };
    let pipeline = &item.and_or.first;
    if pipeline.negated {
        return Err(unsupported("`!` is", "!"));
    }
    let words = simple_words(&pipeline.commands[0], text)?;
    if pipeline.commands.len() > 1 {
        return Err(unsupported("pipelines are", "|"));
    }
    if let Some((connector, _)) = item.and_or.rest.first() {
        let found = match connector {
            ast::Connector::And => "&&",
            ast::Connector::Or => "||",
        };
        return Err(unsupported("lists are", found));
    }
    if item.background {
        return Err(unsupported("lists are", "&"));
    }
    if list.items.len() > 1 {
        return Err(unsupported("lists are", ";"));
    }

    let mut words = words.into_iter();
    Ok(words.next().map(|name| Command {
        name,
        args: words.collect(),
    }))
}

fn simple_words(command: &ast::Command, text: &[u8]) -> Result<Vec<OsString>, Unsupported> {
    let simple = match &command.kind {
        CommandKind::Simple(simple) => simple,
        CommandKind::Function(function) => {
            return Err(unsupported("functions are", &function.name));
        }
        CommandKind::Group(_) => return Err(unsupported("compound commands are", "{")),
        CommandKind::Subshell(_) => return Err(unsupported("compound commands are", "(")),
        CommandKind::For(_) => return Err(unsupported("compound commands are", "for")),
        CommandKind::Case(_) => return Err(unsupported("compound commands are", "case")),
        CommandKind::If(_) => return Err(unsupported("compound commands are", "if")),
        CommandKind::Loop(l) => {
            let keyword = if l.until { "until" } else { "while" };
            return Err(unsupported("compound commands are", keyword));
        }
    };
    if let Some(assignment) = simple.assignments.first() {
        let name = format!("{}=", assignment.name);
        return Err(unsupported("assignments are", &name));
    }
    if let Some(redirect) = command.redirects.first() {
        return Err(unsupported("redirection is", &source(text, redirect.span)));
    }
    simple.words.iter().map(|word| value(word, text)).collect()
}

/// 引用符を外した文字列。展開が要る語はエラーにする。
fn value(word: &Word, text: &[u8]) -> Result<OsString, Unsupported> {
    if has_pattern(word) {
        return Err(unsupported(
            "pathname expansion is",
            &source(text, word.span),
        ));
    }
    let mut value = Vec::new();
    append_parts(&word.parts, text, &mut value)?;
    Ok(OsString::from_vec(value))
}

fn append_parts(parts: &[WordPart], text: &[u8], value: &mut Vec<u8>) -> Result<(), Unsupported> {
    for part in parts {
        match &part.kind {
            PartKind::Literal(literal) | PartKind::Quoted(literal) => value.extend(literal),
            PartKind::DoubleQuoted(inner) => append_parts(inner, text, value)?,
            PartKind::Tilde(_) => {
                return Err(unsupported("tilde expansion is", &source(text, part.span)));
            }
            PartKind::Parameter(_)
            | PartKind::Command(_)
            | PartKind::Arithmetic(_)
            | PartKind::BadSubstitution => {
                return Err(unsupported("expansion is", &source(text, part.span)));
            }
        }
    }
    Ok(())
}

/// 引用符の外に、パス名展開の記号があるか。`[` は、後ろに `]` があるときだけ。
fn has_pattern(word: &Word) -> bool {
    let mut in_bracket = false;
    for part in &word.parts {
        let PartKind::Literal(literal) = &part.kind else {
            continue;
        };
        for byte in literal {
            match byte {
                b'*' | b'?' => return true,
                b'[' => in_bracket = true,
                b']' if in_bracket => return true,
                _ => {}
            }
        }
    }
    false
}

fn unsupported(feature: &'static str, found: &str) -> Unsupported {
    Unsupported {
        feature,
        found: found.into(),
    }
}

/// エラーに出すための、元の文字列。複数行なら、最初の行だけ。
fn source(text: &[u8], span: Span) -> String {
    let text = text
        .get(span.start as usize..span.end as usize)
        .unwrap_or_default();
    let text = String::from_utf8_lossy(text);
    text.lines().next().unwrap_or_default().into()
}

#[cfg(test)]
mod tests {
    use hermish::syntax::Parser;

    use super::*;

    fn lower(line: &str) -> Result<Option<Command>, Unsupported> {
        let mut parser = Parser::new(line);
        let list = parser.next_command().unwrap().unwrap_or_default();
        from_list(&list, parser.text())
    }

    fn words(line: &str) -> Vec<String> {
        let Some(command) = lower(line).unwrap() else {
            return Vec::new();
        };
        std::iter::once(command.name)
            .chain(command.args)
            .map(|word| word.into_string().unwrap())
            .collect()
    }

    #[test]
    fn splits_words_and_removes_quotes() {
        assert_eq!(words("  echo\ta   日本語 "), ["echo", "a", "日本語"]);
        assert_eq!(
            words(r#"e'ch'o 'a  b'"c d"\ e '' "" $'\t' \日"#),
            ["echo", "a  bc d e", "", "", "\t", "日"]
        );
        assert_eq!(words("echo a;"), ["echo", "a"]);
    }

    #[test]
    fn blank_and_comment_lines_have_no_command() {
        for line in ["", " \t ", "# it's a comment", "\n"] {
            assert_eq!(lower(line), Ok(None));
        }
    }

    #[test]
    fn rejects_what_cannot_run_yet() {
        for (line, message) in [
            ("echo a$HOME", "expansion is not supported yet: `$HOME`"),
            (
                "echo \"`date`\"",
                "expansion is not supported yet: `` `date` ``",
            ),
            ("echo $((1))", "expansion is not supported yet: `$((1))`"),
            ("echo ${x!}", "expansion is not supported yet: `${x!}`"),
            ("rm a > b", "redirection is not supported yet: `> b`"),
            ("cat <<E\na\nE", "redirection is not supported yet: `<<E`"),
            ("ls | wc", "pipelines are not supported yet: `|`"),
            ("sleep 1 &", "lists are not supported yet: `&`"),
            ("true; false", "lists are not supported yet: `;`"),
            ("true && false", "lists are not supported yet: `&&`"),
            ("! true", "`!` is not supported yet: `!`"),
            ("(true)", "compound commands are not supported yet: `(`"),
            (
                "until a; do b; done",
                "compound commands are not supported yet: `until`",
            ),
            ("f() { a; }", "functions are not supported yet: `f`"),
            ("HOME=/ cd", "assignments are not supported yet: `HOME=`"),
            ("rm *.o", "pathname expansion is not supported yet: `*.o`"),
            ("ls 'a'?", "pathname expansion is not supported yet: `'a'?`"),
            (
                "ls [a'b']",
                "pathname expansion is not supported yet: `[a'b']`",
            ),
            ("ls ~/a", "tilde expansion is not supported yet: `~`"),
        ] {
            let message = message.replace("`` `date` ``", "``date``");
            assert_eq!(lower(line).unwrap_err().to_string(), message, "{line}");
        }
    }

    #[test]
    fn quoted_patterns_and_lone_brackets_are_ordinary() {
        assert_eq!(words("[ -d / ]"), ["[", "-d", "/", "]"]);
        assert_eq!(
            words(r#"ls '*' "?" \[a] [a"]" ]["#),
            ["ls", "*", "?", "[a]", "[a]", "]["]
        );
    }
}
