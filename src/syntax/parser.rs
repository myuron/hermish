use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::{io, mem};

use super::ast::{List, Span};
use super::error::{Error, ErrorKind};
use super::here_doc::PendingHereDoc;
use super::lexer::{Lexed, Token};
use super::origin::Origin;

pub(super) type Result<T> = std::result::Result<T, Error>;

/// 入れ子の上限。これがないと、`((((...` のような入力でスタックを使い切って落ちる。
const MAX_DEPTH: usize = 200;

/// 足りなくなるたびに続きの行を渡す、入力のもと。
pub trait Source {
    /// 次の1行を、改行も含めて `text` の後ろに足す。入力が終わっていれば `false`。
    ///
    /// `continued` は、まだ終わっていないコマンドの続きか。対話なら、プロンプトを
    /// 使い分けられる。
    fn read_line(&mut self, text: &mut Vec<u8>, continued: bool) -> io::Result<bool>;
}

/// 再帰下降のパーサ。
///
/// `$(...)` の終わりは、中身を文法どおりに読まないとわからない。そのため、字句解析と
/// 構文解析は互いに呼び合い、同じ状態を使う(`lexer`、`word`、`here_doc`、`grammar`)。
///
/// エイリアスの置き換えはまだない。入れるときは、`grammar` がコマンド名になりうる語を
/// 見たところで、`text` のその語を定義に置き換え、`pos` を戻して読み直せばよい。元の
/// 位置は `origin` に残せる。
pub struct Parser<'s> {
    pub(super) text: Vec<u8>,
    pub(super) pos: usize,
    source: Option<&'s mut dyn Source>,
    /// 入力の終わりに達した。
    ended: bool,
    /// 行番号を最後に調べた位置と、そこの行番号。次はここから数える。
    line_mark: (usize, usize),
    pub(super) origin: Origin,
    /// 読み取ったが、まだ使っていないトークン。
    pub(super) token: Option<Lexed>,
    /// 次の改行のあとに本文が来るヒアドキュメント。
    pub(super) here_docs: Vec<PendingHereDoc>,
    /// 最後に使ったトークンの終わり。
    pub(super) taken_end: usize,
    depth: usize,
    /// `$((` で始まるが、算術展開ではないとわかった位置。
    ///
    /// 調べ直しを重ねると、入れ子の深さに対して指数的に遅くなる。
    pub(super) not_arithmetic: BTreeSet<usize>,
    /// 内側のパーサで調べた `not_arithmetic`。同じ文字列なら、結果も同じになる。
    inner_not_arithmetic: BTreeMap<Vec<u8>, BTreeSet<usize>>,
}

impl<'s> Parser<'s> {
    /// 全体がそろっている入力を解析する。
    pub fn new(text: impl Into<Vec<u8>>) -> Self {
        Parser {
            text: text.into(),
            pos: 0,
            source: None,
            ended: false,
            line_mark: (0, 1),
            origin: Origin::default(),
            token: None,
            here_docs: Vec::new(),
            taken_end: 0,
            depth: 0,
            not_arithmetic: BTreeSet::new(),
            inner_not_arithmetic: BTreeMap::new(),
        }
    }

    /// 必要になった分だけ、1行ずつ読みながら解析する。
    ///
    /// コマンドが完結した行より先は読まないので、残りをほかのコマンドに渡せる。ただし
    /// `$((` が算術展開かどうかを決めるために、先の行まで読むことがある(XCU 2.6.3)。
    /// 読みすぎた行は、次のコマンドとして使う。
    pub fn from_source(source: &'s mut dyn Source) -> Self {
        Parser {
            source: Some(source),
            ..Parser::new(Vec::new())
        }
    }

    /// 構文木の位置が指す入力。[`Parser::from_source`] では、読み終えたコマンドの分は
    /// 次のコマンドを読むときに捨てるので、最後の構文木にしか使えない。
    pub fn text(&self) -> &[u8] {
        &self.text
    }

    /// 1つの完結したコマンド(文法の `complete_command`)を読む。
    ///
    /// 空行とコメントだけの行は空の [`List`] に、入力の終わりは `None` になる。エラーの
    /// あとは、解析していた入力の残りを捨てる。
    pub fn next_command(&mut self) -> std::result::Result<Option<List>, Error> {
        self.ended = false;
        self.token = None;
        self.here_docs.clear();
        self.inner_not_arithmetic.clear();
        self.depth = 0;
        // 読み終えた分を捨てる。残りを詰める手間がかさまないよう、半分を超えてから。
        if self.source.is_some() && self.pos >= self.text.len() - self.pos {
            let line = self.line_at(self.pos);
            self.line_mark = (0, line);
            self.text.drain(..self.pos);
            self.pos = 0;
            self.not_arithmetic.clear();
        }

        let result = match self.check_length() {
            Ok(()) => self.complete_command(),
            Err(err) => Err(err),
        };
        result.map_err(|mut err| {
            let start = self.text.len().min(err.span.start as usize);
            err.line = self.line_at(start);
            self.discard_rest();
            err
        })
    }

    /// 読んであって、まだ使っていない入力を捨てる。
    pub fn discard_rest(&mut self) {
        self.pos = self.text.len();
    }

    /// 取り出した文字列を、内側のパーサで解析する。`start` は、その始まりの位置。
    ///
    /// 改行は取り除かずに渡すこと。行番号がずれてしまう。
    pub(super) fn parse_inner<T>(
        &mut self,
        text: Vec<u8>,
        start: usize,
        origin: Origin,
        parse: impl FnOnce(&mut Parser) -> Result<T>,
    ) -> Result<T> {
        let mut known = mem::take(&mut self.inner_not_arithmetic);
        let mut inner = Parser {
            line_mark: (0, self.line_at(start)),
            origin,
            depth: self.depth,
            not_arithmetic: known.remove(&text).unwrap_or_default(),
            inner_not_arithmetic: known,
            ..Parser::new(text)
        };
        let result = parse(&mut inner);

        self.inner_not_arithmetic = inner.inner_not_arithmetic;
        if !inner.not_arithmetic.is_empty() {
            self.inner_not_arithmetic
                .insert(inner.text, inner.not_arithmetic);
        }
        result.map_err(Error::closed)
    }

    /// 次のバイト。足りなければ続きを読む。
    pub(super) fn byte(&mut self) -> Result<Option<u8>> {
        loop {
            if let Some(&byte) = self.text.get(self.pos) {
                return Ok(Some(byte));
            }
            if !self.read_more()? {
                return Ok(None);
            }
        }
    }

    /// 次のバイト。行の継続(`\` と改行)は、なかったものとして読み飛ばす。
    pub(super) fn peek(&mut self) -> Result<Option<u8>> {
        loop {
            let byte = self.byte()?;
            if byte != Some(b'\\') || self.text.get(self.pos + 1) != Some(&b'\n') {
                return Ok(byte);
            }
            self.pos += 2;
        }
    }

    fn read_more(&mut self) -> Result<bool> {
        // 改行で終わらない行は、入力の最後の行。
        if self.ended || self.text.last().is_some_and(|&byte| byte != b'\n') {
            return Ok(false);
        }
        let old_len = self.text.len();
        if let Some(source) = &mut self.source {
            source
                .read_line(&mut self.text, old_len > 0)
                .map_err(|err| Error::new(ErrorKind::Read(err), Span::default()))?;
        }
        self.check_length()?;
        self.ended = self.text.len() == old_len;
        Ok(!self.ended)
    }

    /// 位置を表せる長さか。
    fn check_length(&self) -> Result<()> {
        match u32::try_from(self.text.len()) {
            Ok(_) => Ok(()),
            Err(_) => Err(self.syntax_error("the input is too long", self.pos..self.pos)),
        }
    }

    /// `text` の中の位置の行番号。
    ///
    /// 毎回先頭から数えると、長い入力で遅くなるので、前に調べた位置から数える。
    pub(super) fn line_at(&mut self, pos: usize) -> usize {
        let (mark, line) = self.line_mark;
        let line = match pos >= mark {
            true => line + count_newlines(&self.text[mark..pos]),
            false => line - count_newlines(&self.text[pos..mark]),
        };
        self.line_mark = (pos, line);
        line
    }

    /// 入れ子を1段深くする。
    pub(super) fn nested<T>(&mut self, parse: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.depth >= MAX_DEPTH {
            return Err(Error::new(
                ErrorKind::TooDeep,
                self.span(self.pos..self.pos),
            ));
        }
        self.depth += 1;
        let result = parse(self);
        self.depth -= 1;
        result
    }

    /// `text` の範囲を、元の入力の位置にする。
    pub(super) fn span(&self, range: Range<usize>) -> Span {
        let start = self.origin.at(range.start);
        // 終わりの直前までが中身なので、次の文字ではなく最後の文字から求める。
        let end = match range.is_empty() {
            true => start,
            false => self.origin.at(range.end - 1) + 1,
        };
        Span {
            start: start as u32,
            end: end as u32,
        }
    }

    pub(super) fn syntax_error(&self, message: impl Into<String>, range: Range<usize>) -> Error {
        Error::new(ErrorKind::Syntax(message.into()), self.span(range))
    }

    /// 入力の途中で終わった。`range` は、閉じていない構文の始まり。
    pub(super) fn incomplete(&self, expected: impl Into<String>, range: Range<usize>) -> Error {
        let expected = expected.into();
        Error::new(ErrorKind::Incomplete { expected }, self.span(range))
    }

    /// 次のトークンを、使わずに見る。
    pub(super) fn token(&mut self) -> Result<&Token> {
        if self.token.is_none() {
            self.token = Some(self.lex()?);
        }
        Ok(&self.token.as_ref().expect("just filled").token)
    }

    /// 次のトークンが始まる行。
    pub(super) fn token_line(&mut self) -> Result<usize> {
        self.token()?;
        let start = self.token.as_ref().expect("just filled").range.start;
        Ok(self.line_at(start))
    }

    /// 次のトークンを使う。
    pub(super) fn take(&mut self) -> Result<Lexed> {
        let lexed = match self.token.take() {
            Some(lexed) => lexed,
            None => self.lex()?,
        };
        self.taken_end = lexed.range.end;
        Ok(lexed)
    }
}

fn count_newlines(text: &[u8]) -> usize {
    text.iter().filter(|&&byte| byte == b'\n').count()
}
