//! 読み取れても、まだ実行できないコマンドを見つける。
//!
//! 一部だけを実行したり、間違った意味で実行したりしないように、実行を始める前に全体を
//! 調べる。

use std::fmt;
use std::os::unix::ffi::OsStrExt;

use hermish::syntax::Span;
use hermish::syntax::ast::{
    Command, CommandKind, List, PartKind, Redirect, RedirectOp, RedirectTarget, Word, WordPart,
};

use crate::{builtins, expand};

/// まだ実行できない構文か、組み込みコマンド。
#[derive(Debug, PartialEq, Eq)]
pub struct Unsupported {
    message: String,
    /// それを含むコマンドが始まる行。
    pub line: usize,
}

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// 全体を実行できるか。`text` は、`list` の位置が指す入力。
pub fn check(list: &List, text: &[u8]) -> Result<(), Unsupported> {
    for item in &list.items {
        let rest = item.and_or.rest.iter().map(|(_, pipeline)| pipeline);
        for pipeline in std::iter::once(&item.and_or.first).chain(rest) {
            let command = &pipeline.commands[0];
            let check = Checker {
                text,
                line: command.line,
            };
            check.command(command)?;
            if pipeline.commands.len() > 1 {
                return Err(check.feature("pipelines are", "|"));
            }
            if item.background {
                return Err(check.feature("asynchronous lists are", "&"));
            }
        }
    }
    Ok(())
}

/// 1つのコマンドを調べる。
struct Checker<'a> {
    text: &'a [u8],
    line: usize,
}

impl Checker<'_> {
    fn command(&self, command: &Command) -> Result<(), Unsupported> {
        let simple = match &command.kind {
            CommandKind::Simple(simple) => simple,
            CommandKind::Function(function) => {
                return Err(self.feature("functions are", &function.name));
            }
            CommandKind::Group(_) => return Err(self.compound("{")),
            CommandKind::Subshell(_) => return Err(self.compound("(")),
            CommandKind::For(_) => return Err(self.compound("for")),
            CommandKind::Case(_) => return Err(self.compound("case")),
            CommandKind::If(_) => return Err(self.compound("if")),
            CommandKind::Loop(l) => {
                return Err(self.compound(if l.until { "until" } else { "while" }));
            }
        };
        if let Some(assignment) = simple.assignments.first() {
            let name = format!("{}=", assignment.name);
            return Err(self.feature("assignments are", &name));
        }
        for word in &simple.words {
            if has_pattern(word) {
                return Err(self.feature("pathname expansion is", &self.source(word.span)));
            }
            self.parts(&word.parts)?;
        }
        for redirect in &command.redirects {
            self.redirect(redirect)?;
        }
        if let Some(name) = simple.words.first().map(expand::word)
            && builtins::is_unsupported(&name)
        {
            return Err(self.error(format!("{}: not supported yet", name.display())));
        }
        Ok(())
    }

    /// `*` などは、語が1つに決まらないので、対話でなければ展開しない(XCU 2.7)。対話の
    /// ときは決まっていないので、いつも展開しないことにする。
    fn redirect(&self, redirect: &Redirect) -> Result<(), Unsupported> {
        let source = || self.source(redirect.span);
        let (op, word) = match &redirect.target {
            RedirectTarget::File(op, word) => (op, word),
            RedirectTarget::HereDoc(here_doc) => return self.parts(&here_doc.body().parts),
        };
        self.parts(&word.parts)?;
        if matches!(op, RedirectOp::DuplicateInput | RedirectOp::DuplicateOutput) {
            let word = expand::word(word);
            let digits = !word.is_empty() && word.as_bytes().iter().all(u8::is_ascii_digit);
            // ほかの語の意味は、規格では決まっていない。
            if !digits && word != "-" {
                return Err(self.feature("`<&` or `>&` with a file name is", &source()));
            }
        }
        Ok(())
    }

    fn parts(&self, parts: &[WordPart]) -> Result<(), Unsupported> {
        for part in parts {
            match &part.kind {
                PartKind::Literal(_) | PartKind::Quoted(_) => {}
                PartKind::DoubleQuoted(inner) => self.parts(inner)?,
                PartKind::Tilde(_) => {
                    return Err(self.feature("tilde expansion is", &self.source(part.span)));
                }
                PartKind::Parameter(_)
                | PartKind::Command(_)
                | PartKind::Arithmetic(_)
                | PartKind::BadSubstitution => {
                    return Err(self.feature("expansion is", &self.source(part.span)));
                }
            }
        }
        Ok(())
    }

    fn compound(&self, keyword: &str) -> Unsupported {
        self.feature("compound commands are", keyword)
    }

    fn feature(&self, feature: &str, found: &str) -> Unsupported {
        self.error(format!("{feature} not supported yet: `{found}`"))
    }

    fn error(&self, message: String) -> Unsupported {
        Unsupported {
            message,
            line: self.line,
        }
    }

    /// エラーに出すための、元の文字列。複数行なら、最初の行だけ。
    fn source(&self, span: Span) -> String {
        let range = span.start as usize..span.end as usize;
        let text = self.text.get(range).unwrap_or_default();
        let text = String::from_utf8_lossy(text);
        text.lines().next().unwrap_or_default().into()
    }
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

#[cfg(test)]
mod tests {
    use hermish::syntax::Parser;

    fn check(line: &str) -> Result<(), String> {
        let mut parser = Parser::new(line);
        let list = parser.next_command().unwrap().unwrap_or_default();
        super::check(&list, parser.text()).map_err(|err| err.to_string())
    }

    #[test]
    fn rejects_what_cannot_run_yet() {
        for (line, message) in [
            ("echo a$HOME", "expansion is not supported yet: `$HOME`"),
            (
                "echo \"`date`\"",
                "expansion is not supported yet: ``date``",
            ),
            ("echo $((1))", "expansion is not supported yet: `$((1))`"),
            ("echo ${x!}", "expansion is not supported yet: `${x!}`"),
            ("rm a > $b", "expansion is not supported yet: `$b`"),
            (
                "rm a 2>& b",
                "`<&` or `>&` with a file name is not supported yet: `2>& b`",
            ),
            ("cat <<E\na $b\nE", "expansion is not supported yet: `$b`"),
            ("ls | wc", "pipelines are not supported yet: `|`"),
            ("sleep 1 &", "asynchronous lists are not supported yet: `&`"),
            (
                "a; b && c &",
                "asynchronous lists are not supported yet: `&`",
            ),
            ("a; $b", "expansion is not supported yet: `$b`"),
            ("a && b || ! $c", "expansion is not supported yet: `$c`"),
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
            ("'s'et -e", "set: not supported yet"),
        ] {
            assert_eq!(check(line), Err(message.into()), "{line}");
        }
    }

    #[test]
    fn accepts_what_can_run() {
        for line in [
            "",
            "# it's a comment",
            "echo a;",
            "a; ! b && c || d",
            "[ -d / ]",
            "ls '*' ][",
            "cat <<E\na\\$b *\nE",
            "cat <<'E'\n$a\nE",
            ">a b <* 2>&1 3<&'-'",
        ] {
            assert_eq!(check(line), Ok(()), "{line}");
        }
    }
}
