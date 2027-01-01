//! 単語の中の、引用(XCU 2.2)と展開(XCU 2.6)を読む。

use std::mem;
use std::ops::Range;

use super::ast::{
    Assignment, List, Parameter, ParameterExpansion, ParameterOp, PartKind, Side, Span,
    SpecialParameter, Substitute, Word, WordPart,
};
use super::error::ErrorKind;
use super::lexer::{Operator, Token, number};
use super::origin::Origin;
use super::parser::{Parser, Result};
use super::{is_name, is_name_byte};

/// 読んでいる場所。どの文字が特別で、どこで終わるかが変わる。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Context {
    /// 普通の単語。空白、改行、演算子の手前で終わる。
    Word = 1,
    /// 引用符の外の `${x-...}` の中。`}` で終わる。
    Braces = 2,
    /// `"` で終わる。
    DoubleQuotes = 4,
    /// 引用符の中の `"${x-...}"` の中。`}` で終わる。
    QuotedBraces = 8,
    /// 対応する `))` で終わる。
    Arithmetic = 16,
    /// 文字列の最後まで。
    HereDoc = 32,
}

impl Context {
    /// `"..."` の中と同じように、`\` が一部の文字しか引用しないか。
    fn is_quoted(self) -> bool {
        !matches!(self, Context::Word | Context::Braces)
    }

    /// `\` が引用できる文字か。
    fn can_escape(self, byte: u8) -> bool {
        match byte {
            _ if !self.is_quoted() => true,
            b'$' | b'`' | b'\\' => true,
            b'"' => matches!(self, Context::DoubleQuotes | Context::QuotedBraces),
            b'}' => self == Context::QuotedBraces,
            _ => false,
        }
    }
}

/// それぞれのバイトが、どの [`Context`] で特別か。
const SPECIAL: [u8; 256] = {
    const fn mark(table: &mut [u8; 256], bytes: &[u8], contexts: u8) {
        let mut i = 0;
        while i < bytes.len() {
            table[bytes[i] as usize] |= contexts;
            i += 1;
        }
    }
    let word = Context::Word as u8;
    let braces = Context::Braces as u8;
    let quoted_braces = Context::QuotedBraces as u8;
    let double_quotes = Context::DoubleQuotes as u8;

    let mut table = [0; 256];
    mark(&mut table, b"\\$`", u8::MAX);
    mark(&mut table, b" \t\n&;|<>()", word);
    mark(&mut table, b"'", word | braces);
    mark(
        &mut table,
        b"\"",
        word | braces | quoted_braces | double_quotes,
    );
    mark(&mut table, b"}", braces | quoted_braces);
    mark(&mut table, b"()", Context::Arithmetic as u8);
    table
};

/// 読んだ部品と、まだ部品にしていない、引用符のない文字列。
#[derive(Default)]
struct Parts {
    parts: Vec<WordPart>,
    literal: Vec<u8>,
    range: Range<usize>,
}

impl Parts {
    fn literal(&mut self, text: &[u8], range: Range<usize>) {
        if self.literal.is_empty() {
            self.range.start = range.start;
        }
        self.literal.extend_from_slice(text);
        self.range.end = range.end;
    }

    fn flush(&mut self, parser: &Parser) {
        if !self.literal.is_empty() {
            // ほとんどの語は部品が1つなので、余分に確保しない。
            if self.parts.is_empty() {
                self.parts.reserve_exact(1);
            }
            self.parts.push(WordPart {
                kind: PartKind::Literal(mem::take(&mut self.literal)),
                span: parser.span(self.range.clone()),
            });
        }
    }

    fn push(&mut self, parser: &Parser, kind: PartKind, start: usize) {
        self.flush(parser);
        self.parts.push(WordPart {
            kind,
            span: parser.span(start..parser.pos),
        });
    }
}

impl Parser<'_> {
    /// `context` の終わりまで読む。`"` や `}` などの閉じる記号は、読み終えておく。
    /// `opened` は、それを開いた記号の位置で、閉じていないときのエラーに使う。
    pub(super) fn parts(&mut self, context: Context, opened: usize) -> Result<Vec<WordPart>> {
        self.nested(|parser| parser.parts_unguarded(context, opened))
    }

    fn parts_unguarded(&mut self, context: Context, opened: usize) -> Result<Vec<WordPart>> {
        let mut parts = Parts::default();
        // 算術展開の中で、まだ閉じていない `(` の数。
        let mut open_parens = 0usize;
        loop {
            let start = self.pos;
            let length = self.text[start..]
                .iter()
                .position(|&byte| SPECIAL[usize::from(byte)] & context as u8 != 0)
                .unwrap_or(self.text.len() - start);
            if length > 0 {
                self.pos += length;
                parts.literal(&self.text[start..self.pos], start..self.pos);
            }
            let Some(byte) = self.byte()? else {
                let (expected, length) = match context {
                    Context::Word | Context::HereDoc => break,
                    Context::DoubleQuotes => ("`\"`", 1),
                    Context::Braces | Context::QuotedBraces => ("`}`", 2),
                    Context::Arithmetic => ("`))`", 3),
                };
                return Err(self.incomplete(expected, opened..opened + length));
            };
            if SPECIAL[usize::from(byte)] & context as u8 == 0 {
                continue;
            }

            let start = self.pos;
            match byte {
                b'\\' => self.backslash(context, &mut parts),
                b'$' => match self.dollar(context)? {
                    Some(kind) => parts.push(self, kind, start),
                    None => parts.literal(b"$", start..start + 1),
                },
                b'`' => {
                    let kind = PartKind::Command(self.backquotes(context)?);
                    parts.push(self, kind, start);
                }
                b'\'' => {
                    let text = self.single_quotes()?;
                    parts.push(self, PartKind::Quoted(text), start);
                }
                b'"' if context != Context::DoubleQuotes => {
                    self.pos += 1;
                    let inner = self.parts(Context::DoubleQuotes, start)?;
                    parts.push(self, PartKind::DoubleQuoted(inner), start);
                }
                b'"' | b'}' => {
                    self.pos += 1;
                    break;
                }
                b'(' | b')' if context == Context::Arithmetic => {
                    self.pos += 1;
                    if byte == b'(' {
                        open_parens += 1;
                    } else if open_parens > 0 {
                        open_parens -= 1;
                    } else if self.peek()? == Some(b')') {
                        self.pos += 1;
                        break;
                    } else if self.byte()?.is_none() {
                        return Err(self.incomplete("`))`", opened..opened + 3));
                    } else {
                        return Err(self.syntax_error("unexpected `)`", start..start + 1));
                    }
                    parts.literal(&[byte], start..start + 1);
                }
                _ => break,
            }
        }
        parts.flush(self);
        Ok(parts.parts)
    }

    /// 部品を1つの語にまとめる。`start` は、部品がないときの位置。
    pub(super) fn word(&self, parts: Vec<WordPart>, start: usize) -> Word {
        let span = match (parts.first(), parts.last()) {
            (Some(first), Some(last)) => Span {
                start: first.span.start,
                end: last.span.end,
            },
            _ => self.span(start..start),
        };
        Word {
            parts,
            span,
            is_assignment: false,
        }
    }

    fn backslash(&mut self, context: Context, parts: &mut Parts) {
        let start = self.pos;
        match self.text.get(start + 1) {
            Some(b'\n') => self.pos += 2,
            Some(&next) if context.can_escape(next) => {
                self.pos += 2;
                if context.is_quoted() {
                    parts.literal(&[next], start..self.pos);
                    return;
                }
                // UTF-8 の文字は、途中で切らずに全体を引用する。
                while next >= 0xc0
                    && self.pos < start + 5
                    && matches!(self.text.get(self.pos), Some(0x80..=0xbf))
                {
                    self.pos += 1;
                }
                let text = self.text[start + 1..self.pos].to_vec();
                parts.push(self, PartKind::Quoted(text), start);
            }
            // 後ろの文字を引用しない `\` は、ただの文字。
            _ => {
                self.pos += 1;
                parts.literal(b"\\", start..self.pos);
            }
        }
    }

    pub(super) fn single_quotes(&mut self) -> Result<Vec<u8>> {
        let opened = self.pos;
        self.pos += 1;
        loop {
            let rest = &self.text[self.pos..];
            if let Some(length) = rest.iter().position(|&byte| byte == b'\'') {
                self.pos += length + 1;
                return Ok(self.text[opened + 1..self.pos - 1].to_vec());
            }
            self.pos = self.text.len();
            if self.byte()?.is_none() {
                return Err(self.incomplete("`'`", opened..opened + 1));
            }
        }
    }

    /// `$` から始まる展開。展開でなければ `None` で、`$` はただの文字になる。
    fn dollar(&mut self, context: Context) -> Result<Option<PartKind>> {
        let start = self.pos;
        self.pos += 1;
        let kind = match self.peek()? {
            Some(b'{') => {
                self.pos += 1;
                self.braces(context, start)?
            }
            Some(b'(') => {
                self.pos += 1;
                self.parentheses(start)?
            }
            Some(b'\'') if !context.is_quoted() => PartKind::Quoted(self.dollar_single_quotes()?),
            // `$10` は `${1}0` と同じ。
            Some(digit @ b'0'..=b'9') => {
                self.pos += 1;
                let parameter = Parameter::Positional(u32::from(digit - b'0'));
                value_of(parameter)
            }
            _ => match self.parameter()? {
                Some(parameter) => value_of(parameter),
                None => return Ok(None),
            },
        };
        Ok(Some(kind))
    }

    /// 変数名、番号、特殊パラメータのどれか。
    fn parameter(&mut self) -> Result<Option<Parameter>> {
        let special = match self.peek()? {
            Some(b'@') => SpecialParameter::At,
            Some(b'*') => SpecialParameter::Star,
            Some(b'#') => SpecialParameter::Count,
            Some(b'?') => SpecialParameter::Status,
            Some(b'-') => SpecialParameter::Options,
            Some(b'$') => SpecialParameter::ShellPid,
            Some(b'!') => SpecialParameter::BackgroundPid,
            Some(first) if is_name_byte(first) => {
                let digits = first.is_ascii_digit();
                let mut name = Vec::new();
                while let Some(byte) = self.peek()?
                    && is_name_byte(byte)
                    && (!digits || byte.is_ascii_digit())
                {
                    name.push(byte);
                    self.pos += 1;
                }
                return Ok(Some(match number(&name) {
                    Some(number) => Parameter::Positional(number),
                    None => Parameter::Variable(into_name(name)),
                }));
            }
            _ => return Ok(None),
        };
        self.pos += 1;
        Ok(Some(Parameter::Special(special)))
    }

    /// `${` のあとを、`}` まで読む。
    fn braces(&mut self, context: Context, start: usize) -> Result<PartKind> {
        let unclosed = |parser: &Self| parser.incomplete("`}`", start..start + 2);

        let parameter = if self.peek()? == Some(b'#') {
            self.pos += 1;
            let after_hash = self.pos;
            // `${#x}` と `${#-}` は長さ。`${#}` と `${#-x}` は `$#` を表す。
            if let Some(parameter) = self.parameter()?
                && self.peek()? == Some(b'}')
            {
                self.pos += 1;
                return Ok(expansion(parameter, ParameterOp::Length));
            }
            self.pos = after_hash;
            Some(Parameter::Special(SpecialParameter::Count))
        } else {
            self.parameter()?
        };

        let value_context = match context.is_quoted() {
            true => Context::QuotedBraces,
            false => Context::Braces,
        };
        let Some(parameter) = parameter else {
            return self.bad_substitution(value_context, start);
        };
        let or_empty = self.peek()? == Some(b':');
        if or_empty {
            self.pos += 1;
        }
        let kind = match self.peek()? {
            None => return Err(unclosed(self)),
            Some(b'}') if !or_empty => {
                self.pos += 1;
                return Ok(value_of(parameter));
            }
            Some(side @ (b'#' | b'%')) if !or_empty => {
                self.pos += 1;
                let longest = self.peek()? == Some(side);
                if longest {
                    self.pos += 1;
                }
                let op = ParameterOp::Remove {
                    side: match side {
                        b'#' => Side::Prefix,
                        _ => Side::Suffix,
                    },
                    longest,
                    pattern: self.braces_word(Context::Braces, start)?,
                };
                return Ok(expansion(parameter, op));
            }
            Some(b'-') => Substitute::Default,
            Some(b'=') => Substitute::Assign,
            Some(b'?') => Substitute::Error,
            Some(b'+') => Substitute::Alternative,
            Some(_) => return self.bad_substitution(value_context, start),
        };
        self.pos += 1;
        let op = ParameterOp::Substitute {
            kind,
            or_empty,
            word: self.braces_word(value_context, start)?,
        };
        Ok(expansion(parameter, op))
    }

    fn braces_word(&mut self, context: Context, opened: usize) -> Result<Word> {
        let start = self.pos;
        let parts = self.parts(context, opened)?;
        let mut word = self.word(parts, start);
        if context == Context::Braces {
            word.mark_tilde();
        }
        Ok(word)
    }

    fn bad_substitution(&mut self, context: Context, opened: usize) -> Result<PartKind> {
        self.parts(context, opened)?;
        let source = self.text[opened..self.pos].to_vec();
        Ok(PartKind::BadSubstitution(source))
    }

    /// `$(` のあとを読む。
    fn parentheses(&mut self, start: usize) -> Result<PartKind> {
        let inside = self.pos;
        let mut arithmetic_error = None;
        // `$((` は、まず算術展開として読み、だめならサブシェルで始まるコマンド置換と
        // して読み直す(XCU 2.6.3)。
        if self.peek()? == Some(b'(') && !self.not_arithmetic.contains(&inside) {
            // 読み直すときは、途中で見つけたヒアドキュメントも見つけ直す。
            let mut here_docs = mem::take(&mut self.here_docs);
            self.pos += 1;
            match self.parts(Context::Arithmetic, start) {
                Ok(parts) => {
                    here_docs.append(&mut self.here_docs);
                    self.here_docs = here_docs;
                    return Ok(PartKind::Arithmetic(parts));
                }
                Err(err)
                    if matches!(err.kind, ErrorKind::Syntax(_) | ErrorKind::Unsupported(_)) =>
                {
                    self.not_arithmetic.insert(inside);
                    self.pos = inside;
                    self.token = None;
                    self.here_docs = here_docs;
                    arithmetic_error = Some(err);
                }
                Err(err) => return Err(err),
            }
        }

        match (self.command_substitution(start), arithmetic_error) {
            (Ok(list), _) => Ok(PartKind::Command(list)),
            // どちらでも読めなければ、より先まで読めたほうのエラーが役に立つ。
            (Err(err), Some(arithmetic))
                if matches!(err.kind, ErrorKind::Syntax(_))
                    && arithmetic.span.start > err.span.start =>
            {
                Err(arithmetic)
            }
            (Err(err), _) => Err(err),
        }
    }

    /// `$(` のあとを、対応する `)` まで読む。
    fn command_substitution(&mut self, start: usize) -> Result<List> {
        // 中の改行は外側の改行ではないので、外側のヒアドキュメントの本文は始まらない。
        let outer = mem::take(&mut self.here_docs);
        let list = self.nested(|parser| {
            let list = parser.list(true)?;
            let close = parser.take()?;
            match close.token {
                Token::Operator(Operator::CloseParen) => Ok(list),
                Token::End => Err(parser.incomplete("`)`", start..start + 2)),
                _ => Err(parser.unexpected(&close, Some("`)`"))),
            }
        })?;
        // `)` までに本文が始まらなければ、外側の次の改行のあとから読む。
        let inner = mem::replace(&mut self.here_docs, outer);
        self.here_docs.extend(inner);
        Ok(list)
    }

    /// `` `...` ``。外側の `\` を外した文字列を、1つの入力として解析する。
    fn backquotes(&mut self, context: Context) -> Result<List> {
        let opened = self.pos;
        self.pos += 1;
        let mut text = Vec::new();
        let mut origin = Origin::default();
        loop {
            let start = self.pos;
            let length = self.text[start..]
                .iter()
                .position(|byte| matches!(byte, b'`' | b'\\'))
                .unwrap_or(self.text.len() - start);
            self.pos += length;
            origin.copied(&self.origin, start..self.pos, text.len());
            text.extend_from_slice(&self.text[start..self.pos]);

            match self.byte()? {
                None => return Err(self.incomplete("`` ` ``", opened..opened + 1)),
                Some(b'`') => {
                    self.pos += 1;
                    break;
                }
                Some(b'\\') => {
                    let escapes = match self.text.get(self.pos + 1) {
                        Some(b'$' | b'`' | b'\\') => true,
                        Some(b'"') => {
                            matches!(context, Context::DoubleQuotes | Context::QuotedBraces)
                        }
                        _ => false,
                    };
                    if escapes {
                        self.pos += 1;
                    }
                    // 外した `\` の次の文字か、外さない `\` とその次の文字を写す。
                    let end = self.text.len().min(self.pos + if escapes { 1 } else { 2 });
                    origin.copied(&self.origin, self.pos..end, text.len());
                    text.extend_from_slice(&self.text[self.pos..end]);
                    self.pos = end;
                }
                Some(_) => {}
            }
        }

        self.parse_inner(text, opened + 1, origin, |inner| inner.program())
    }

    /// `$'...'` の `'` から読み、エスケープを処理した文字列を返す(XCU 2.2.4)。
    pub(super) fn dollar_single_quotes(&mut self) -> Result<Vec<u8>> {
        let opened = self.pos;
        self.pos += 1;
        let mut text = Vec::new();
        loop {
            let Some(byte) = self.byte()? else {
                return Err(self.incomplete("`'`", opened..opened + 1));
            };
            self.pos += 1;
            match byte {
                b'\'' => break,
                b'\\' => {
                    if self.byte()?.is_none() {
                        continue;
                    }
                    self.escape_sequence(&mut text);
                }
                _ => text.push(byte),
            }
        }
        // ヌル文字は引数にできない。規格が認めるとおり、そこから後ろを捨てる。
        if let Some(nul) = text.iter().position(|&byte| byte == 0) {
            text.truncate(nul);
        }
        Ok(text)
    }

    /// `\` のあとを読む。規格が決めていない組み合わせは、`\` も残す。
    fn escape_sequence(&mut self, text: &mut Vec<u8>) {
        let rest = &self.text[self.pos..];
        let (length, byte) = match *rest {
            [byte @ (b'"' | b'\'' | b'\\'), ..] => (1, byte),
            [b'a', ..] => (1, 0x07),
            [b'b', ..] => (1, 0x08),
            [b'e', ..] => (1, 0x1b),
            [b'f', ..] => (1, 0x0c),
            [b'n', ..] => (1, b'\n'),
            [b'r', ..] => (1, b'\r'),
            [b't', ..] => (1, b'\t'),
            [b'v', ..] => (1, 0x0b),
            [b'c', b'\\', b'\\', ..] => (3, 0x1c),
            [b'c', b'?', ..] => (2, 0x7f),
            [b'c', byte @ (b'@'..=b'[' | b']'..=b'_' | b'a'..=b'z'), ..] => (2, byte & 0x1f),
            [b'x', digit, ..] if digit.is_ascii_hexdigit() => {
                let (length, value) = digits(&rest[1..], 2, 16);
                (1 + length, value)
            }
            [b'0'..=b'7', ..] => digits(rest, 3, 8),
            _ => (0, b'\\'),
        };
        self.pos += length;
        text.push(byte);
    }
}

/// 先頭の `radix` 進数を、`limit` 桁まで読む。桁数と値を返す。
fn digits(text: &[u8], limit: usize, radix: u32) -> (usize, u8) {
    let digits = text
        .iter()
        .take(limit)
        .map_while(|&byte| char::from(byte).to_digit(radix));
    let (length, value) = digits.fold((0, 0), |(length, value), digit| {
        (length + 1, value * radix + digit)
    });
    // `\777` のように1バイトに収まらない値は、規格では決まっていない。
    (length, value as u8)
}

fn value_of(parameter: Parameter) -> PartKind {
    expansion(parameter, ParameterOp::Value)
}

fn expansion(parameter: Parameter, op: ParameterOp) -> PartKind {
    PartKind::Parameter(Box::new(ParameterExpansion { parameter, op }))
}

/// 英数字と `_` だけだとわかっているバイト列を、文字列にする。
pub(super) fn into_name(name: Vec<u8>) -> String {
    name.into_iter().map(char::from).collect()
}

impl Word {
    /// 先頭の `~` を、チルダ展開にする(XCU 2.6.1)。
    pub(super) fn mark_tilde(&mut self) {
        if let Some(WordPart {
            kind: PartKind::Literal(text),
            ..
        }) = self.parts.first()
            && text[0] == b'~'
        {
            self.split_tildes(0, 0, false);
        }
    }

    /// 最初の部品の `value` から後ろを見て、`~` をチルダ展開にする。`start` より前は捨てる。
    ///
    /// 代入では、値の先頭だけでなく、`:` の直後でも展開する。
    fn split_tildes(&mut self, start: usize, value: usize, assignment: bool) {
        let count = self.parts.len();
        let mut parts = Vec::with_capacity(count + 2);
        for (i, part) in mem::take(&mut self.parts).into_iter().enumerate() {
            let PartKind::Literal(text) = part.kind else {
                parts.push(part);
                continue;
            };
            // `done` までは、もう部品にした。
            let (mut done, first) = if i == 0 { (start, value) } else { (0, 0) };
            for start in first..text.len() {
                let can_start = match start == first {
                    true => i == 0,
                    false => assignment && text[start - 1] == b':',
                };
                if !can_start || text[start] != b'~' {
                    continue;
                }
                let length = text[start..]
                    .iter()
                    .position(|&byte| byte == b'/' || assignment && byte == b':');
                let end = match length {
                    Some(length) => start + length,
                    None if i + 1 == count => text.len(),
                    // ユーザー名の途中に引用や展開があれば、展開しない。
                    None => continue,
                };
                parts.extend(literal_part(&text, done..start, part.span));
                parts.push(WordPart {
                    kind: PartKind::Tilde(text[start + 1..end].to_vec()),
                    span: span_within(part.span, &text, start..end),
                });
                done = end;
            }
            parts.extend(literal_part(&text, done..text.len(), part.span));
        }
        self.parts = parts;
    }

    /// 代入の値の `value` から後ろで、チルダを展開する。`start` より前は捨てる。
    ///
    /// 引用符の外の `${x-...}` の中も、代入の値の続きなので、`:` の直後でも展開する。
    fn assignment_tildes(&mut self, start: usize, value: usize) {
        self.split_tildes(start, value, true);
        for part in &mut self.parts {
            if let PartKind::Parameter(expansion) = &mut part.kind
                && let ParameterOp::Substitute { word, .. } = &mut expansion.op
            {
                word.unmark_tilde();
                word.assignment_tildes(0, 0);
            }
        }
    }

    /// `mark_tilde` でチルダ展開にした先頭を、元の文字列に戻す。
    fn unmark_tilde(&mut self) {
        let Some(WordPart {
            kind: PartKind::Tilde(user),
            span,
        }) = self.parts.first()
        else {
            return;
        };
        let (mut text, mut span) = ([b"~", &user[..]].concat(), *span);
        let mut merged = 1;
        if let Some(WordPart {
            kind: PartKind::Literal(rest),
            span: last,
        }) = self.parts.get(1)
        {
            text.extend(rest);
            span.end = last.end;
            merged = 2;
        }
        let literal = WordPart {
            kind: PartKind::Literal(text),
            span,
        };
        self.parts.splice(..merged, [literal]);
    }

    /// `名前=値` の形なら、値のチルダを代入と同じように展開する語にする。
    pub(super) fn mark_assignment(&mut self) {
        if let Some((_, _, equals)) = self.assignment() {
            self.is_assignment = true;
            self.assignment_tildes(0, equals + 1);
        }
    }

    /// `名前=値` の形なら、最初の部品と、その中の `=` の位置。
    fn assignment(&self) -> Option<(&[u8], Span, usize)> {
        let part = self.parts.first()?;
        let PartKind::Literal(text) = &part.kind else {
            return None;
        };
        let equals = text.iter().position(|&byte| byte == b'=')?;
        is_name(&text[..equals]).then_some((text, part.span, equals))
    }

    /// `名前=値` の形なら、代入にする。違えば、そのまま返す。
    pub(super) fn into_assignment(mut self) -> std::result::Result<Assignment, Word> {
        let Some((text, span, equals)) = self.assignment() else {
            return Err(self);
        };

        let name = into_name(text[..equals].to_vec());
        let whole = self.span;
        let start = span_within(span, text, equals + 1..text.len()).start;
        self.assignment_tildes(equals + 1, equals + 1);
        self.span.start = start;
        Ok(Assignment {
            name,
            value: self,
            span: whole,
        })
    }
}

fn literal_part(text: &[u8], range: Range<usize>, whole: Span) -> Option<WordPart> {
    (!range.is_empty()).then(|| WordPart {
        span: span_within(whole, text, range.clone()),
        kind: PartKind::Literal(text[range].to_vec()),
    })
}

/// `whole` にある `text` の、`range` の位置。
///
/// 途中に行の継続があると細かい位置はわからないので、全体を指す。
fn span_within(whole: Span, text: &[u8], range: Range<usize>) -> Span {
    if (whole.end - whole.start) as usize != text.len() {
        return whole;
    }
    Span {
        start: whole.start + range.start as u32,
        end: whole.start + range.end as u32,
    }
}
