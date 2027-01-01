//! 構文木。
//!
//! 文字列はすべて自分で持つので、入力を捨てたあとも使える。展開は実行のときに行うため、
//! ここでは「何を展開するか」だけを表す。

use std::fmt;
use std::sync::{Arc, OnceLock};

/// 入力の中の範囲。先頭からのバイト数で、`end` は含まない。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

/// `;`、`&`、改行で区切られたコマンドの並び。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct List {
    pub items: Vec<ListItem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListItem {
    pub and_or: AndOr,
    /// 後ろに `&` が付いているか。
    pub background: bool,
}

/// `&&` と `||` でつないだパイプライン。優先順位は同じで、左から順に評価する。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AndOr {
    pub first: Pipeline,
    pub rest: Vec<(Connector, Pipeline)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connector {
    /// `&&`
    And,
    /// `||`
    Or,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pipeline {
    /// 前に `!` が付いているか。
    pub negated: bool,
    /// `|` でつないだコマンド。必ず1つ以上ある。
    pub commands: Vec<Command>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    pub kind: CommandKind,
    /// 書かれた順。関数定義では空で、本体のほうに付く。
    pub redirects: Vec<Redirect>,
    /// 始まりの行。入力の最初の行が1。`span` と違って、入力を捨てたあとも使える。
    pub line: usize,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandKind {
    Simple(SimpleCommand),
    /// `{ list; }`
    Group(List),
    /// `(list)`
    Subshell(List),
    For(ForLoop),
    Case(Case),
    If(If),
    Loop(Loop),
    Function(Function),
}

/// 代入とリダイレクトだけで、`words` が空のこともある。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SimpleCommand {
    pub assignments: Vec<Assignment>,
    /// コマンド名と引数。
    pub words: Vec<Word>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assignment {
    pub name: String,
    pub value: Word,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForLoop {
    pub variable: String,
    /// `in` がなければ `None` で、`in "$@"` と同じ意味になる。
    pub words: Option<Vec<Word>>,
    pub body: List,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Case {
    pub word: Word,
    pub items: Vec<CaseItem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaseItem {
    /// `|` で区切ったパターン。必ず1つ以上ある。
    pub patterns: Vec<Word>,
    /// 空のこともある。
    pub body: List,
    /// `;&` で終わり、次の項目の本体へ続くか。
    pub falls_through: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct If {
    /// `if` と `elif` の、条件と本体。必ず1つ以上ある。
    pub branches: Vec<(List, List)>,
    pub otherwise: Option<List>,
}

/// `while` と `until`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loop {
    pub until: bool,
    pub condition: List,
    pub body: List,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Function {
    pub name: String,
    /// 定義したあとも使い続けるので、複製せずに共有できるようにする。
    pub body: Arc<Command>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Redirect {
    /// 演算子の直前に書かれたファイル記述子の番号。
    pub fd: Option<u32>,
    pub target: RedirectTarget,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RedirectTarget {
    File(RedirectOp, Word),
    HereDoc(HereDoc),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedirectOp {
    /// `<`
    Read,
    /// `>`
    Write,
    /// `>|`
    Clobber,
    /// `>>`
    Append,
    /// `<>`
    ReadWrite,
    /// `<&`
    DuplicateInput,
    /// `>&`
    DuplicateOutput,
}

/// `<<` と `<<-`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HereDoc {
    /// 本文は次の改行のあとに書かれるので、あとから入る。
    pub(super) body: Arc<OnceLock<Word>>,
}

impl HereDoc {
    /// 本文。区切りの語が引用されていれば、展開を含まない。`<<-` のタブは除いてある。
    pub fn body(&self) -> &Word {
        // 解析が成功していれば、必ず入っている。
        self.body.get_or_init(Word::default)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Word {
    pub parts: Vec<WordPart>,
    pub span: Span,
    /// `export` などの引数で、`名前=値` の形をしているか。
    ///
    /// 代入と同じように展開し、単語分割とパス名展開をしない(XCU 2.9.1.1)。
    pub is_assignment: bool,
}

impl Word {
    /// 引用も展開も含まなければ、その文字列。予約語になれるのは、この形の語だけ。
    pub fn as_literal(&self) -> Option<&[u8]> {
        match &self.parts[..] {
            [
                WordPart {
                    kind: PartKind::Literal(text),
                    ..
                },
            ] => Some(text),
            _ => None,
        }
    }

    /// 展開を含まなければ、引用符を外した文字列。
    pub fn without_quotes(&self) -> Option<Vec<u8>> {
        fn append(parts: &[WordPart], text: &mut Vec<u8>) -> Option<()> {
            for part in parts {
                match &part.kind {
                    PartKind::Literal(part) | PartKind::Quoted(part) => text.extend(part),
                    PartKind::DoubleQuoted(inner) => append(inner, text)?,
                    _ => return None,
                }
            }
            Some(())
        }
        let mut text = Vec::new();
        append(&self.parts, &mut text)?;
        Some(text)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WordPart {
    pub kind: PartKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PartKind {
    /// 引用符のない文字列。`*` などはパターンとして働く。
    ///
    /// [`PartKind::DoubleQuoted`]、算術展開、ヒアドキュメントの直下では、ただの文字列。
    Literal(Vec<u8>),
    /// `\x`、`'...'`、`$'...'` で引用された文字列。エスケープは処理してある。
    Quoted(Vec<u8>),
    /// `"..."`
    DoubleQuoted(Vec<WordPart>),
    /// `~` か `~user`。中身はユーザー名で、`~` だけなら空。
    Tilde(Vec<u8>),
    Parameter(Box<ParameterExpansion>),
    /// `$(...)` か `` `...` ``
    Command(List),
    /// `$((...))`。中の展開を済ませてから、残った文字列を式として計算する。
    Arithmetic(Vec<WordPart>),
    /// `${x!}` のように、規格にない形の `${...}`。
    ///
    /// 実行されない枝に書いてあるだけなら問題ないので、構文エラーではなく、展開する
    /// ときのエラーにする。中身は、エラーに出すための、元の文字列。
    BadSubstitution(Vec<u8>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParameterExpansion {
    pub parameter: Parameter,
    pub op: ParameterOp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Parameter {
    Variable(String),
    /// `$1` など。0 は `$0`。
    Positional(u32),
    Special(SpecialParameter),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpecialParameter {
    /// `$@`
    At,
    /// `$*`
    Star,
    /// `$#`
    Count,
    /// `$?`
    Status,
    /// `$-`
    Options,
    /// `$$`
    ShellPid,
    /// `$!`
    BackgroundPid,
}

/// `$` のあとに書く形。
impl fmt::Display for Parameter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let special = match self {
            Parameter::Variable(name) => return f.write_str(name),
            Parameter::Positional(number) => return number.fmt(f),
            Parameter::Special(special) => special,
        };
        f.write_str(match special {
            SpecialParameter::At => "@",
            SpecialParameter::Star => "*",
            SpecialParameter::Count => "#",
            SpecialParameter::Status => "?",
            SpecialParameter::Options => "-",
            SpecialParameter::ShellPid => "$",
            SpecialParameter::BackgroundPid => "!",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParameterOp {
    /// `$x` か `${x}`
    Value,
    /// `${#x}`
    Length,
    /// `${x-word}` などの4つ。
    Substitute {
        kind: Substitute,
        /// `:` が付いていて、空の値も未設定と同じに扱うか。
        or_empty: bool,
        word: Word,
    },
    /// `${x%word}` などの4つ。
    ///
    /// 全体が `"..."` の中にあっても、`word` の [`PartKind::Literal`] は引用されて
    /// いないものとして扱う(XCU 2.2.3)。
    Remove {
        side: Side,
        /// 記号が2つ重なっていて、最も長い一致を除くか。
        longest: bool,
        pattern: Word,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Substitute {
    /// `-`: 未設定なら代わりに使う。
    Default,
    /// `=`: 未設定なら代入する。
    Assign,
    /// `?`: 未設定ならエラーにする。
    Error,
    /// `+`: 設定されていれば代わりに使う。
    Alternative,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// `#`: 前から除く。
    Prefix,
    /// `%`: 後ろから除く。
    Suffix,
}
