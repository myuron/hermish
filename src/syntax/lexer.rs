//! 入力を単語と演算子に分ける(XCU 2.3)。

use std::fmt;
use std::ops::Range;

use super::ast::Word;
use super::parser::{Parser, Result};
use super::word::Context;

#[derive(Debug)]
pub enum Token {
    Word(Word),
    /// `<` や `>` の直前に書かれた番号。
    IoNumber(u32),
    Operator(Operator),
    Newline,
    End,
}

#[derive(Debug)]
pub struct Lexed {
    pub token: Token,
    /// `text` の中の範囲。
    pub range: Range<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operator {
    And,
    AndIf,
    Semicolon,
    DoubleSemicolon,
    SemicolonAnd,
    Pipe,
    OrIf,
    OpenParen,
    CloseParen,
    Less,
    Great,
    LessAnd,
    GreatAnd,
    LessGreat,
    Clobber,
    DoubleGreat,
    DoubleLess,
    DoubleLessDash,
}

impl fmt::Display for Operator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Operator::And => "&",
            Operator::AndIf => "&&",
            Operator::Semicolon => ";",
            Operator::DoubleSemicolon => ";;",
            Operator::SemicolonAnd => ";&",
            Operator::Pipe => "|",
            Operator::OrIf => "||",
            Operator::OpenParen => "(",
            Operator::CloseParen => ")",
            Operator::Less => "<",
            Operator::Great => ">",
            Operator::LessAnd => "<&",
            Operator::GreatAnd => ">&",
            Operator::LessGreat => "<>",
            Operator::Clobber => ">|",
            Operator::DoubleGreat => ">>",
            Operator::DoubleLess => "<<",
            Operator::DoubleLessDash => "<<-",
        })
    }
}

impl Parser<'_> {
    pub(super) fn lex(&mut self) -> Result<Lexed> {
        let first = loop {
            match self.peek()? {
                Some(b' ' | b'\t') => self.pos += 1,
                // コメントの中では、行末の `\` も行の継続にならない。
                Some(b'#') => self.pos = self.end_of_line(),
                other => break other,
            }
        };

        let start = self.pos;
        let token = match first {
            None => {
                if let Some(here_doc) = self.here_docs.first() {
                    return Err(here_doc.unclosed());
                }
                Token::End
            }
            Some(b'\n') => {
                self.pos += 1;
                let range = start..self.pos;
                self.read_here_docs()?;
                return Ok(Lexed {
                    token: Token::Newline,
                    range,
                });
            }
            Some(byte) => match self.operator(byte)? {
                Some(operator) => Token::Operator(operator),
                None => self.word_or_io_number()?,
            },
        };
        // 単語は、後ろに続く行の継続も読み終えている。
        let mut end = self.pos;
        while matches!(token, Token::Word(_)) && self.text[start..end].ends_with(b"\\\n") {
            end -= 2;
        }
        Ok(Lexed {
            token,
            range: start..end,
        })
    }

    /// 今いる行の改行の位置。改行がなければ、入力の終わり。
    pub(super) fn end_of_line(&self) -> usize {
        let rest = &self.text[self.pos..];
        let length = rest.iter().position(|&byte| byte == b'\n');
        self.pos + length.unwrap_or(rest.len())
    }

    /// 演算子なら読む。いつも、できるだけ長いものを取る。
    fn operator(&mut self, first: u8) -> Result<Option<Operator>> {
        let choices: &[(u8, Operator)] = match first {
            b'&' => &[(b'&', Operator::AndIf)],
            b'|' => &[(b'|', Operator::OrIf)],
            b';' => &[
                (b';', Operator::DoubleSemicolon),
                (b'&', Operator::SemicolonAnd),
            ],
            b'<' => &[
                (b'<', Operator::DoubleLess),
                (b'&', Operator::LessAnd),
                (b'>', Operator::LessGreat),
            ],
            b'>' => &[
                (b'>', Operator::DoubleGreat),
                (b'&', Operator::GreatAnd),
                (b'|', Operator::Clobber),
            ],
            b'(' | b')' => &[],
            _ => return Ok(None),
        };
        self.pos += 1;
        if !choices.is_empty() {
            let second = self.peek()?;
            if let Some(&(_, operator)) = choices.iter().find(|(byte, _)| Some(*byte) == second) {
                self.pos += 1;
                if operator == Operator::DoubleLess && self.peek()? == Some(b'-') {
                    self.pos += 1;
                    return Ok(Some(Operator::DoubleLessDash));
                }
                return Ok(Some(operator));
            }
        }
        Ok(Some(match first {
            b'&' => Operator::And,
            b'|' => Operator::Pipe,
            b';' => Operator::Semicolon,
            b'<' => Operator::Less,
            b'>' => Operator::Great,
            b'(' => Operator::OpenParen,
            _ => Operator::CloseParen,
        }))
    }

    fn word_or_io_number(&mut self) -> Result<Token> {
        let start = self.pos;
        let parts = self.parts(Context::Word, start)?;
        let mut word = self.word(parts, start);
        if matches!(self.text.get(self.pos), Some(b'<' | b'>'))
            && let Some(digits) = word.as_literal()
            && let Some(number) = number(digits)
        {
            return Ok(Token::IoNumber(number));
        }
        word.mark_tilde();
        Ok(Token::Word(word))
    }
}

/// 10進数だけの語なら、その値。大きすぎれば、表せる最大の値にする。
pub(super) fn number(digits: &[u8]) -> Option<u32> {
    if digits.is_empty() {
        return None;
    }
    digits.iter().try_fold(0u32, |number, byte| {
        byte.is_ascii_digit().then(|| {
            number
                .saturating_mul(10)
                .saturating_add(u32::from(byte - b'0'))
        })
    })
}
