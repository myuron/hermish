//! 読み取れても、まだ実行できないコマンドを見つける。
//!
//! 一部だけを実行したり、間違った意味で実行したりしないように、実行を始める前に全体を
//! 調べる。

use std::ffi::OsStr;
use std::fmt;
use std::os::unix::ffi::OsStrExt;

use hermish::syntax::Span;
use hermish::syntax::ast::{
    Command, CommandKind, List, ParameterOp, PartKind, Redirect, RedirectOp, RedirectTarget, Word,
    WordPart,
};

use crate::builtins;
use crate::message;
use crate::pattern::Finder;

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
            let mut line = 1;
            for command in &pipeline.commands {
                line = command.line;
                Checker { text, line }.command(command)?;
            }
            if item.background {
                return Err(Checker { text, line }.feature("asynchronous lists are", "&"));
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
        for assignment in &simple.assignments {
            self.parts(&assignment.value.parts, false)?;
        }
        for word in &simple.words {
            self.word(word, true)?;
        }
        for redirect in &command.redirects {
            self.redirect(redirect)?;
        }
        let mut words = simple.words.iter().map(Word::without_quotes);
        if let Some(Some(name)) = words.next() {
            let name = OsStr::from_bytes(&name);
            if builtins::is_unsupported(name) {
                return Err(self.error(format!("{}: not supported yet", name.display())));
            }
            if name == "set"
                && let Some(Some(option)) = words.next()
                && let option = OsStr::from_bytes(&option)
                && builtins::set::is_option(option)
            {
                return Err(self.feature("options of `set` are", &message::name(option)));
            }
        }
        Ok(())
    }

    /// `*` などは、語が1つに決まらないので、対話でなければ展開しない(XCU 2.7)。対話の
    /// ときは決まっていないので、いつも展開しないことにする。
    fn redirect(&self, redirect: &Redirect) -> Result<(), Unsupported> {
        let source = || self.source(redirect.span);
        let (op, word) = match &redirect.target {
            RedirectTarget::File(op, word) => (op, word),
            RedirectTarget::HereDoc(here_doc) => return self.parts(&here_doc.body().parts, false),
        };
        self.parts(&word.parts, false)?;
        if matches!(op, RedirectOp::DuplicateInput | RedirectOp::DuplicateOutput) {
            // 展開を含む語は、展開したあとで調べる。
            let Some(word) = word.without_quotes() else {
                return Ok(());
            };
            let digits = !word.is_empty() && word.iter().all(u8::is_ascii_digit);
            // ほかの語の意味は、規格では決まっていない。
            if !digits && word != b"-" {
                return Err(self.feature("`<&` or `>&` with a file name is", &source()));
            }
        }
        Ok(())
    }

    /// `files` は、パス名展開の対象になる場所か。
    fn word(&self, word: &Word, files: bool) -> Result<(), Unsupported> {
        if files && has_pattern(word) {
            return Err(self.feature("pathname expansion is", &self.source(word.span)));
        }
        self.parts(&word.parts, files)
    }

    fn parts(&self, parts: &[WordPart], files: bool) -> Result<(), Unsupported> {
        for part in parts {
            match &part.kind {
                PartKind::Literal(_) | PartKind::Quoted(_) => {}
                // 使わない枝にあるだけなら問題ないので、展開するときのエラーにする。
                PartKind::BadSubstitution(source) if !runs_commands(source) => {}
                PartKind::Parameter(expansion) => match &expansion.op {
                    ParameterOp::Value | ParameterOp::Length => {}
                    ParameterOp::Substitute { word, .. } => self.word(word, files)?,
                    ParameterOp::Remove { .. } => {
                        return Err(self.feature("expansion is", &self.source(part.span)));
                    }
                },
                PartKind::DoubleQuoted(inner) => self.parts(inner, false)?,
                PartKind::Tilde(_) => {
                    return Err(self.feature("tilde expansion is", &self.source(part.span)));
                }
                PartKind::Command(_) | PartKind::Arithmetic(_) | PartKind::BadSubstitution(_) => {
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

/// 正しくない `${...}` の中に、コマンド置換か算術展開があるか。中は構文木になっていない
/// ので、ただの文字列でも、あることにする。
fn runs_commands(source: &[u8]) -> bool {
    source.contains(&b'`') || source.windows(2).any(|pair| pair == b"$(")
}

/// 引用符の外に、パス名展開の記号があるか。展開した値は、展開するときに調べる。
fn has_pattern(word: &Word) -> bool {
    let mut finder = Finder::default();
    for part in &word.parts {
        if let PartKind::Literal(literal) = &part.kind {
            finder.add(literal);
        }
    }
    finder.found()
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
            ("echo a$(a)", "expansion is not supported yet: `$(a)`"),
            (
                "echo \"`date`\"",
                "expansion is not supported yet: ``date``",
            ),
            ("echo $((1))", "expansion is not supported yet: `$((1))`"),
            ("echo ${x#a}", "expansion is not supported yet: `${x#a}`"),
            (
                "echo ${x!$(a)}",
                "expansion is not supported yet: `${x!$(a)}`",
            ),
            ("echo ${x-$(a)}", "expansion is not supported yet: `$(a)`"),
            (
                "echo ${x-a*}",
                "pathname expansion is not supported yet: `a*`",
            ),
            ("rm a > $(b)", "expansion is not supported yet: `$(b)`"),
            (
                "rm a 2>& b",
                "`<&` or `>&` with a file name is not supported yet: `2>& b`",
            ),
            (
                "cat <<E\na $(b)\nE",
                "expansion is not supported yet: `$(b)`",
            ),
            ("a | b <$(c) | d", "expansion is not supported yet: `$(c)`"),
            ("a | read b", "read: not supported yet"),
            ("sleep 1 &", "asynchronous lists are not supported yet: `&`"),
            (
                "a; b && c &",
                "asynchronous lists are not supported yet: `&`",
            ),
            ("a; $(b)", "expansion is not supported yet: `$(b)`"),
            ("a && b || ! $(c)", "expansion is not supported yet: `$(c)`"),
            ("(true)", "compound commands are not supported yet: `(`"),
            (
                "until a; do b; done",
                "compound commands are not supported yet: `until`",
            ),
            ("f() { a; }", "functions are not supported yet: `f`"),
            ("a=b$(c)", "expansion is not supported yet: `$(c)`"),
            ("a=b:~/c d", "tilde expansion is not supported yet: `~`"),
            ("rm *.o", "pathname expansion is not supported yet: `*.o`"),
            ("ls 'a'?", "pathname expansion is not supported yet: `'a'?`"),
            (
                "ls [a'b']",
                "pathname expansion is not supported yet: `[a'b']`",
            ),
            ("ls ~/a", "tilde expansion is not supported yet: `~`"),
            ("'e'val a", "eval: not supported yet"),
            ("s'et' -e", "options of `set` are not supported yet: `-e`"),
            ("set + a", "options of `set` are not supported yet: `+`"),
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
            "a; ! b && c || d | e",
            "[ -d / ]",
            "ls '*' ][",
            "a=* b='$c' d$e",
            "echo ${x!} ${#x} \"${x-*}\"",
            "x=${x-*} echo >${x-*}",
            "set -- -e $1",
            "$a >$b 2>&$c",
            "cat <<E\na\\$(b) $b *\nE",
            "cat <<'E'\n$a\nE",
            ">a b <* 2>&1 3<&'-'",
        ] {
            assert_eq!(check(line), Ok(()), "{line}");
        }
    }
}
