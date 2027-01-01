//! ヒアドキュメントの区切りと本文を読む(XCU 2.7.4)。

use std::ops::Range;
use std::sync::{Arc, OnceLock};

use super::ast::{HereDoc, PartKind, Span, Word, WordPart};
use super::error::{Error, ErrorKind};
use super::origin::Origin;
use super::parser::{Parser, Result};
use super::word::Context;

/// `<<` は読んだが、本文がまだのヒアドキュメント。
#[derive(Debug)]
pub(super) struct PendingHereDoc {
    body: Arc<OnceLock<Word>>,
    delimiter: Vec<u8>,
    /// 区切りの語の位置。
    span: Span,
    /// 区切りの語が引用されていて、本文を展開しないか。
    quoted: bool,
    /// `<<-` で、行頭のタブを除くか。
    strip_tabs: bool,
}

impl PendingHereDoc {
    /// 区切りの行がないまま、入力が終わった。
    pub fn unclosed(&self) -> Error {
        let expected = format!(
            "`{}` to end the here-document",
            String::from_utf8_lossy(&self.delimiter)
        );
        Error::new(ErrorKind::Incomplete { expected }, self.span)
    }
}

impl Parser<'_> {
    /// 区切りの語を受け取り、次の改行のあとに本文を読むように覚えておく。
    pub(super) fn add_here_doc(&mut self, delimiter: Range<usize>, strip_tabs: bool) -> HereDoc {
        let span = self.span(delimiter.clone());
        let (delimiter, quoted) = remove_quotes(&self.text[delimiter]);
        let body = Arc::new(OnceLock::new());
        self.here_docs.push(PendingHereDoc {
            body: Arc::clone(&body),
            delimiter,
            span,
            quoted,
            strip_tabs,
        });
        HereDoc { body }
    }

    /// 改行を読んだ直後に、待っている本文を順に読む。
    pub(super) fn read_here_docs(&mut self) -> Result<()> {
        for here_doc in std::mem::take(&mut self.here_docs) {
            let body = self.read_here_doc(&here_doc)?;
            // 1つの本文は一度しか読まないので、必ず空いている。
            let _ = here_doc.body.set(body);
        }
        Ok(())
    }

    fn read_here_doc(&mut self, here_doc: &PendingHereDoc) -> Result<Word> {
        let start = self.pos;
        let mut body = Vec::new();
        let mut origin = Origin::default();
        let end = loop {
            if self.byte()?.is_none() {
                return Err(here_doc.unclosed());
            }
            let (end, line_start) = (self.pos, body.len());
            if here_doc.strip_tabs {
                // 行の継続をつないだあとの行頭で考えるので、`\` と改行の次のタブも除く。
                loop {
                    let next = match here_doc.quoted {
                        true => self.byte()?,
                        false => self.peek()?,
                    };
                    if next != Some(b'\t') {
                        break;
                    }
                    self.pos += 1;
                }
            }
            // 引用されていなければ、行の継続でつながった全体を1行と見る。
            loop {
                let line = self.pos..self.text.len().min(self.end_of_line() + 1);
                origin.copied(&self.origin, line.clone(), body.len());
                body.extend_from_slice(&self.text[line.clone()]);
                self.pos = line.end;
                if here_doc.quoted
                    || !ends_with_continuation(&self.text[line])
                    || self.byte()?.is_none()
                {
                    break;
                }
            }
            if is_delimiter(&body[line_start..], here_doc) {
                body.truncate(line_start);
                break end;
            }
        };

        let span = self.span(start..end);
        if here_doc.quoted {
            let parts = match body.is_empty() {
                true => Vec::new(),
                false => vec![WordPart {
                    kind: PartKind::Literal(body),
                    span,
                }],
            };
            return Ok(body_word(parts, span));
        }
        let parts = self.parse_inner(body, start, origin, |inner| {
            let parts = inner.parts(Context::HereDoc, 0)?;
            // 本文の中の `$(cat <<E)` には、続きの行がない。
            match inner.here_docs.first() {
                Some(here_doc) => Err(here_doc.unclosed()),
                None => Ok(parts),
            }
        })?;
        Ok(body_word(parts, span))
    }
}

fn body_word(parts: Vec<WordPart>, span: Span) -> Word {
    Word {
        parts,
        span,
        is_assignment: false,
    }
}

/// 改行の前に、引用されていない `\` があるか。
fn ends_with_continuation(line: &[u8]) -> bool {
    let Some(line) = line.strip_suffix(b"\n") else {
        return false;
    };
    let backslashes = line.iter().rev().take_while(|&&byte| byte == b'\\').count();
    backslashes % 2 == 1
}

fn is_delimiter(line: &[u8], here_doc: &PendingHereDoc) -> bool {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    if here_doc.quoted || !line.contains(&b'\n') {
        return line == here_doc.delimiter;
    }
    // 途中の改行は、どれも `\` が前にある行の継続。
    let mut joined = Vec::with_capacity(line.len());
    for piece in line.split_inclusive(|&byte| byte == b'\n') {
        joined.extend_from_slice(piece.strip_suffix(b"\\\n").unwrap_or(piece));
    }
    joined == here_doc.delimiter
}

/// 区切りの語から引用符を外す。引用があったかも返す。
///
/// 展開はしないので、`$x` などはそのまま残る。
/// 展開の中の引用符は数え方が違い、ここでは閉じないことがある。そのときは、残りを
/// そのまま使う。
fn remove_quotes(word: &[u8]) -> (Vec<u8>, bool) {
    let mut text = Vec::with_capacity(word.len());
    let mut quoted = false;
    let mut in_double_quotes = false;
    let mut rest = Parser::new(word);
    while let Ok(Some(byte)) = rest.peek() {
        let start = rest.pos;
        let next = word.get(start + 1).copied();
        match byte {
            b'"' => {
                quoted = true;
                in_double_quotes = !in_double_quotes;
                rest.pos += 1;
            }
            b'\'' if !in_double_quotes => {
                quoted = true;
                match rest.single_quotes() {
                    Ok(inner) => text.extend(inner),
                    Err(_) => text.extend(&word[start..]),
                }
            }
            b'$' if !in_double_quotes && next == Some(b'\'') => {
                quoted = true;
                rest.pos += 1;
                match rest.dollar_single_quotes() {
                    Ok(inner) => text.extend(inner),
                    Err(_) => text.extend(&word[start..]),
                }
            }
            // `$$'a'` は、`$$` と `'a'`。
            b'$' if next == Some(b'$') => {
                text.extend(b"$$");
                rest.pos += 2;
            }
            b'\\'
                if matches!(next, Some(b'$' | b'`' | b'"' | b'\\'))
                    || !in_double_quotes && next.is_some() =>
            {
                quoted = true;
                text.extend(next);
                rest.pos += 2;
            }
            _ => {
                text.push(byte);
                rest.pos += 1;
            }
        }
    }
    (text, quoted)
}
