//! 文法(XCU 2.10)。関数は、規格の生成規則とほぼ1対1で対応する。

use std::ops::Range;
use std::sync::Arc;

use super::ast::{
    AndOr, Case, CaseItem, Command, CommandKind, Connector, ForLoop, Function, If, List, ListItem,
    Loop, Pipeline, Redirect, RedirectOp, RedirectTarget, SimpleCommand, Span, Word,
};
use super::error::{Error, ErrorKind};
use super::is_name;
use super::lexer::{Lexed, Operator, Token};
use super::parser::{Parser, Result};
use super::word::into_name;

/// コマンドの先頭にあるとき、特別な意味を持つ語(XCU 2.4)。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reserved {
    /// 複合コマンドを始める語。
    Opening,
    Bang,
    /// 複合コマンドの途中か終わりの語。ここでは新しいコマンドは始まらない。
    Closing,
    /// 予約語にしてよいと規格が認めている語のうち、bash の構文を始めるもの。
    Extension,
}

fn reserved(word: &[u8]) -> Option<Reserved> {
    match word {
        b"{" | b"case" | b"for" | b"if" | b"until" | b"while" => Some(Reserved::Opening),
        b"!" => Some(Reserved::Bang),
        b"}" | b"do" | b"done" | b"elif" | b"else" | b"esac" | b"fi" | b"in" | b"then" => {
            Some(Reserved::Closing)
        }
        b"[[" | b"function" | b"select" => Some(Reserved::Extension),
        _ => None,
    }
}

impl Parser<'_> {
    pub(super) fn complete_command(&mut self) -> Result<Option<List>> {
        if matches!(self.token()?, Token::End) {
            return Ok(None);
        }
        let list = self.list(false)?;
        // 改行の先はまだ読まない。残りの入力は、このコマンドが使うかもしれない。
        let end = self.take()?;
        match end.token {
            Token::Newline | Token::End => Ok(Some(list)),
            _ => Err(self.unexpected(&end, None)),
        }
    }

    /// 入力の終わりまで全部を、1つの並びとして読む。
    pub(super) fn program(&mut self) -> Result<List> {
        let list = self.list(true)?;
        let end = self.take()?;
        match end.token {
            Token::End => Ok(list),
            _ => Err(self.unexpected(&end, None)),
        }
    }

    /// コマンドの並び。空のこともある。`newlines` なら、改行でも区切る。
    pub(super) fn list(&mut self, newlines: bool) -> Result<List> {
        let mut items = Vec::new();
        loop {
            if newlines {
                self.skip_newlines()?;
            }
            if !self.at_command()? {
                break;
            }
            let and_or = self.and_or()?;
            let (background, separated) = match self.token()? {
                Token::Operator(Operator::And) => (true, true),
                Token::Operator(Operator::Semicolon) => (false, true),
                Token::Newline => (false, newlines),
                _ => (false, false),
            };
            items.push(ListItem { and_or, background });
            if !separated {
                break;
            }
            self.take()?;
        }
        Ok(List { items })
    }

    /// 複合コマンドの中の、空ではない並び。
    fn compound_list(&mut self) -> Result<List> {
        let list = self.list(true)?;
        if list.items.is_empty() {
            let found = self.take()?;
            return Err(self.unexpected(&found, Some("a command")));
        }
        Ok(list)
    }

    /// 次のトークンからコマンドが始まるか。
    fn at_command(&mut self) -> Result<bool> {
        Ok(match self.token()? {
            Token::Word(word) => word.as_literal().and_then(reserved) != Some(Reserved::Closing),
            Token::IoNumber(_) => true,
            Token::Operator(operator) => {
                *operator == Operator::OpenParen || redirect_op(*operator).is_some()
            }
            Token::Newline | Token::End => false,
        })
    }

    fn skip_newlines(&mut self) -> Result<()> {
        while matches!(self.token()?, Token::Newline) {
            self.take()?;
        }
        Ok(())
    }

    fn and_or(&mut self) -> Result<AndOr> {
        let first = self.pipeline()?;
        let mut rest = Vec::new();
        loop {
            let connector = match self.token()? {
                Token::Operator(Operator::AndIf) => Connector::And,
                Token::Operator(Operator::OrIf) => Connector::Or,
                _ => return Ok(AndOr { first, rest }),
            };
            self.take()?;
            self.skip_newlines()?;
            rest.push((connector, self.pipeline()?));
        }
    }

    fn pipeline(&mut self) -> Result<Pipeline> {
        let bang = match self.token()? {
            Token::Word(word) if word.as_literal() == Some(b"!") => Some(word.span),
            _ => None,
        };
        if bang.is_some() {
            self.take()?;
        }
        let mut commands = vec![self.command()?];
        while matches!(self.token()?, Token::Operator(Operator::Pipe)) {
            self.take()?;
            self.skip_newlines()?;
            commands.push(self.command()?);
        }
        let start = bang.unwrap_or(commands[0].span);
        Ok(Pipeline {
            negated: bang.is_some(),
            span: join(start, commands[commands.len() - 1].span),
            commands,
        })
    }

    fn command(&mut self) -> Result<Command> {
        let keyword = match self.token()? {
            Token::Word(word) => word.as_literal().and_then(reserved),
            Token::Operator(Operator::OpenParen) => Some(Reserved::Opening),
            Token::Operator(operator) if redirect_op(*operator).is_none() => {
                Some(Reserved::Closing)
            }
            Token::Newline | Token::End => Some(Reserved::Closing),
            Token::Operator(_) | Token::IoNumber(_) => None,
        };
        match keyword {
            None => self.simple_command(),
            Some(Reserved::Opening) => self.nested(Self::compound_command),
            Some(Reserved::Extension) => {
                let found = self.take()?;
                let word = self.describe(&found);
                Err(Error::new(
                    ErrorKind::Unsupported(word),
                    self.span(found.range),
                ))
            }
            Some(Reserved::Bang | Reserved::Closing) => {
                let found = self.take()?;
                Err(self.unexpected(&found, Some("a command")))
            }
        }
    }

    fn compound_command(&mut self) -> Result<Command> {
        let line = self.token_line()?;
        let open = self.take()?;
        let kind = match &open.token {
            Token::Operator(_) => {
                let list = self.compound_list()?;
                self.close_paren(&open)?;
                CommandKind::Subshell(list)
            }
            Token::Word(word) => match word.as_literal() {
                Some(b"{") => {
                    let list = self.compound_list()?;
                    self.keyword("}", &open)?;
                    CommandKind::Group(list)
                }
                Some(b"for") => CommandKind::For(self.for_loop(&open)?),
                Some(b"case") => CommandKind::Case(self.case(&open)?),
                Some(b"if") => CommandKind::If(self.if_clause(&open)?),
                keyword => {
                    let condition = self.compound_list()?;
                    CommandKind::Loop(Loop {
                        until: keyword == Some(b"until"),
                        condition,
                        body: self.do_group(&open)?,
                    })
                }
            },
            _ => unreachable!("command() looked at the token"),
        };
        let mut span = self.span(open.range.start..self.taken_end);
        let mut redirects = Vec::new();
        while let Some(redirect) = self.redirect()? {
            span = join(span, redirect.span);
            redirects.push(redirect);
        }
        Ok(Command {
            kind,
            redirects,
            line,
            span,
        })
    }

    fn for_loop(&mut self, open: &Lexed) -> Result<ForLoop> {
        let name = self.take()?;
        let variable = match &name.token {
            Token::Word(word) => word.as_literal().filter(|name| is_name(name)),
            _ => None,
        };
        let Some(variable) = variable else {
            return Err(self.unexpected(&name, Some("a variable name")));
        };
        let variable = into_name(variable.to_vec());

        let mut words = None;
        if matches!(self.token()?, Token::Operator(Operator::Semicolon)) {
            self.take()?;
            self.skip_newlines()?;
        } else {
            self.skip_newlines()?;
            if self.at_keyword(b"in")? {
                self.take()?;
                words = Some(self.for_words()?);
            }
        }
        Ok(ForLoop {
            variable,
            words,
            body: self.do_group(open)?,
        })
    }

    /// `in` のあとの語と、その後ろの `;` か改行。
    fn for_words(&mut self) -> Result<Vec<Word>> {
        let mut words = Vec::new();
        loop {
            let next = self.take()?;
            match next.token {
                Token::Word(word) => words.push(word),
                Token::Newline | Token::Operator(Operator::Semicolon) => {
                    self.skip_newlines()?;
                    return Ok(words);
                }
                _ => return Err(self.unexpected(&next, Some("`;` or a newline"))),
            }
        }
    }

    fn do_group(&mut self, open: &Lexed) -> Result<List> {
        self.keyword("do", open)?;
        let body = self.compound_list()?;
        self.keyword("done", open)?;
        Ok(body)
    }

    fn if_clause(&mut self, open: &Lexed) -> Result<If> {
        let mut branches = Vec::new();
        let mut otherwise = None;
        loop {
            let condition = self.compound_list()?;
            self.keyword("then", open)?;
            branches.push((condition, self.compound_list()?));
            if !self.at_keyword(b"elif")? {
                break;
            }
            self.take()?;
        }
        if self.at_keyword(b"else")? {
            self.take()?;
            otherwise = Some(self.compound_list()?);
        }
        self.keyword("fi", open)?;
        Ok(If {
            branches,
            otherwise,
        })
    }

    fn case(&mut self, open: &Lexed) -> Result<Case> {
        let word = self.expect_word()?;
        self.skip_newlines()?;
        self.keyword("in", open)?;
        self.skip_newlines()?;
        let mut items = Vec::new();
        while !self.at_keyword(b"esac")? {
            let (item, last) = self.case_item(open)?;
            items.push(item);
            if last {
                break;
            }
            self.skip_newlines()?;
        }
        self.keyword("esac", open)?;
        Ok(Case { word, items })
    }

    /// 1つの項目と、`;;` も `;&` もなくて最後の項目になるか。
    fn case_item(&mut self, open: &Lexed) -> Result<(CaseItem, bool)> {
        // 最初のパターンが `esac` なら `case` の終わりだが、`(` があればパターン。
        if matches!(self.token()?, Token::Operator(Operator::OpenParen)) {
            self.take()?;
        } else if matches!(self.token()?, Token::End) {
            return Err(self.unclosed("`esac`", open));
        }
        let mut patterns = vec![self.expect_word()?];
        while matches!(self.token()?, Token::Operator(Operator::Pipe)) {
            self.take()?;
            patterns.push(self.expect_word()?);
        }
        let close = self.take()?;
        if !matches!(close.token, Token::Operator(Operator::CloseParen)) {
            return Err(self.unexpected(&close, Some("`)`")));
        }

        let body = self.list(true)?;
        let (falls_through, last) = match self.token()? {
            Token::Operator(Operator::DoubleSemicolon) => (false, false),
            Token::Operator(Operator::SemicolonAnd) => (true, false),
            _ => (false, true),
        };
        if !last {
            self.take()?;
        }
        let item = CaseItem {
            patterns,
            body,
            falls_through,
        };
        Ok((item, last))
    }

    /// 単純コマンドか、関数定義。
    fn simple_command(&mut self) -> Result<Command> {
        let line = self.token_line()?;
        let mut command = SimpleCommand::default();
        let mut redirects = Vec::new();
        let mut span: Option<Span> = None;
        let mut declares = false;
        loop {
            let new = if let Some(redirect) = self.redirect()? {
                let span = redirect.span;
                redirects.push(redirect);
                span
            } else if matches!(self.token()?, Token::Word(_)) {
                let word = self.expect_word()?;
                let span = word.span;
                // 代入になるのは、コマンド名より前だけ。
                if command.words.is_empty() {
                    match word.into_assignment() {
                        Ok(assignment) => command.assignments.push(assignment),
                        Err(word) => {
                            declares = is_declaration_utility(&word);
                            command.words.push(word);
                        }
                    }
                } else {
                    let mut word = word;
                    if declares {
                        word.mark_assignment();
                    }
                    command.words.push(word);
                }
                span
            } else {
                break;
            };
            let first = span.is_none();
            span = Some(span.map_or(new, |span| join(span, new)));

            if first
                && matches!(self.token()?, Token::Operator(Operator::OpenParen))
                && let Some(name) = command.words.pop()
            {
                return self.function(name, line);
            }
        }
        Ok(Command {
            kind: CommandKind::Simple(command),
            redirects,
            line,
            span: span.unwrap_or_default(),
        })
    }

    /// 名前のあとの `(` から、関数定義を読む。
    fn function(&mut self, name: Word, line: usize) -> Result<Command> {
        let open = self.take()?;
        if !matches!(
            self.token()?,
            Token::Operator(Operator::CloseParen) | Token::End
        ) {
            return Err(self.unexpected(&open, None));
        }
        self.close_paren(&open)?;
        let Some(text) = name.as_literal().filter(|name| is_name(name)) else {
            let message = "a function name must be letters, digits and `_`";
            return Err(Error::new(ErrorKind::Syntax(message.into()), name.span));
        };
        let text = into_name(text.to_vec());
        self.skip_newlines()?;
        let compound = match self.token()? {
            Token::Word(word) => word.as_literal().and_then(reserved) == Some(Reserved::Opening),
            Token::Operator(operator) => *operator == Operator::OpenParen,
            _ => false,
        };
        if !compound {
            let found = self.take()?;
            return Err(self.unexpected(&found, Some("the function body, such as `{`")));
        }
        let body = self.command()?;
        Ok(Command {
            span: join(name.span, body.span),
            kind: CommandKind::Function(Function {
                name: text,
                body: Arc::new(body),
            }),
            redirects: Vec::new(),
            line,
        })
    }

    /// 次がリダイレクトなら読む。
    fn redirect(&mut self) -> Result<Option<Redirect>> {
        let (fd, start) = match self.token()? {
            Token::IoNumber(fd) => {
                let fd = *fd;
                (Some(fd), Some(self.take()?.range.start))
            }
            Token::Operator(operator) if redirect_op(*operator).is_some() => (None, None),
            _ => return Ok(None),
        };
        let operator = self.take()?;
        let start = self.span(start.unwrap_or(operator.range.start)..operator.range.end);
        let Token::Operator(kind) = operator.token else {
            unreachable!("an IO number is always followed by `<` or `>`");
        };

        let target = self.take()?;
        let Token::Word(word) = target.token else {
            return Err(self.unexpected(&target, Some("a word")));
        };
        let span = join(start, word.span);
        let target = match redirect_op(kind) {
            Some(RedirectKind::File(op)) => RedirectTarget::File(op, word),
            _ => RedirectTarget::HereDoc(
                self.add_here_doc(target.range, kind == Operator::DoubleLessDash),
            ),
        };
        Ok(Some(Redirect { fd, target, span }))
    }

    fn expect_word(&mut self) -> Result<Word> {
        let next = self.take()?;
        match next.token {
            Token::Word(word) => Ok(word),
            _ => Err(self.unexpected(&next, Some("a word"))),
        }
    }

    fn at_keyword(&mut self, keyword: &[u8]) -> Result<bool> {
        Ok(matches!(self.token()?, Token::Word(word) if word.as_literal() == Some(keyword)))
    }

    /// `open` で始まった構文に必要な予約語を読む。
    fn keyword(&mut self, keyword: &str, open: &Lexed) -> Result<()> {
        if self.at_keyword(keyword.as_bytes())? {
            self.take()?;
            return Ok(());
        }
        let expected = format!("`{keyword}`");
        let found = self.take()?;
        Err(match found.token {
            Token::End => self.unclosed(expected, open),
            _ => self.unexpected(&found, Some(&expected)),
        })
    }

    fn close_paren(&mut self, open: &Lexed) -> Result<()> {
        let found = self.take()?;
        match found.token {
            Token::Operator(Operator::CloseParen) => Ok(()),
            Token::End => Err(self.unclosed("`)`", open)),
            _ => Err(self.unexpected(&found, Some("`)`"))),
        }
    }

    fn unclosed(&self, expected: impl Into<String>, open: &Lexed) -> Error {
        self.incomplete(expected, open.range.clone())
    }

    /// 文法に合わないトークン。入力の終わりなら、続きが要るというエラーになる。
    pub(super) fn unexpected(&self, found: &Lexed, expected: Option<&str>) -> Error {
        if matches!(found.token, Token::End) {
            return self.incomplete(expected.unwrap_or("a command"), found.range.clone());
        }
        let mut message = match &found.token {
            Token::Newline => "unexpected newline".into(),
            _ => format!("unexpected `{}`", self.describe(found)),
        };
        if let Some(expected) = expected {
            message += &format!(", expected {expected}");
        }
        self.syntax_error(message, found.range.clone())
    }

    /// エラーに出すための、トークンの文字列。長い語は途中までにする。
    fn describe(&self, found: &Lexed) -> String {
        const LIMIT: usize = 40;
        if let Token::Operator(operator) = found.token {
            return operator.to_string();
        }
        let Range { start, end } = found.range;
        let text = String::from_utf8_lossy(&self.text[start..end]).replace("\\\n", "");
        let line = text.lines().next().unwrap_or_default();
        match line.char_indices().nth(LIMIT) {
            Some((cut, _)) => format!("{}...", &line[..cut]),
            None => line.into(),
        }
    }
}

enum RedirectKind {
    File(RedirectOp),
    HereDoc,
}

fn redirect_op(operator: Operator) -> Option<RedirectKind> {
    Some(match operator {
        Operator::Less => RedirectKind::File(RedirectOp::Read),
        Operator::Great => RedirectKind::File(RedirectOp::Write),
        Operator::Clobber => RedirectKind::File(RedirectOp::Clobber),
        Operator::DoubleGreat => RedirectKind::File(RedirectOp::Append),
        Operator::LessGreat => RedirectKind::File(RedirectOp::ReadWrite),
        Operator::LessAnd => RedirectKind::File(RedirectOp::DuplicateInput),
        Operator::GreatAnd => RedirectKind::File(RedirectOp::DuplicateOutput),
        Operator::DoubleLess | Operator::DoubleLessDash => RedirectKind::HereDoc,
        _ => return None,
    })
}

/// 引数を、代入と同じように展開するコマンドか。展開したあとの名前は調べない
/// (XCU 2.9.1.1)。
fn is_declaration_utility(name: &Word) -> bool {
    let name = name.without_quotes();
    matches!(name.as_deref(), Some(b"export" | b"readonly"))
}

fn join(first: Span, last: Span) -> Span {
    Span {
        start: first.start,
        end: last.end.max(first.end),
    }
}
