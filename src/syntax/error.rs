use std::{fmt, io};

use super::ast::Span;

#[derive(Debug)]
pub struct Error {
    pub kind: ErrorKind,
    /// 閉じていない構文では、開いた場所。
    pub span: Span,
    /// `span` の先頭がある行。入力の最初の行が1。
    pub line: usize,
}

#[derive(Debug)]
pub enum ErrorKind {
    /// ここまでは正しいが、途中で入力が終わった。続きがあれば正しくなりうる。
    Incomplete { expected: String },
    /// 続きに何が来ても正しくならない。
    Syntax(String),
    /// 入れ子が深すぎる。間違いとは限らないが、これ以上は読めない。
    TooDeep,
    /// POSIX が予約語にしてよいと認めている、bash などの構文。
    Unsupported(String),
    /// 入力を読めなかった。Ctrl-C で中断されたときも、これになる。
    Read(io::Error),
}

impl Error {
    /// 続きの入力があれば正しくなりうるか。
    pub fn is_incomplete(&self) -> bool {
        matches!(self.kind, ErrorKind::Incomplete { .. })
    }

    pub(super) fn new(kind: ErrorKind, span: Span) -> Self {
        // 行は、入力全体を知っている一番外側のパーサが入れる。
        Error {
            kind,
            span,
            line: 0,
        }
    }

    /// 中身がすべてそろっている範囲での「続きが要る」は、ただの間違い。
    pub(super) fn closed(mut self) -> Self {
        if let ErrorKind::Incomplete { expected } = self.kind {
            self.kind = ErrorKind::Syntax(format!("expected {expected}"));
        }
        self
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            ErrorKind::Incomplete { expected } => {
                write!(
                    f,
                    "syntax error: unexpected end of input, expected {expected}"
                )
            }
            ErrorKind::Syntax(message) => write!(f, "syntax error: {message}"),
            ErrorKind::TooDeep => write!(f, "syntax error: nested too deeply"),
            ErrorKind::Unsupported(word) => write!(f, "`{word}` is not supported yet"),
            ErrorKind::Read(err) => write!(f, "cannot read the input: {err}"),
        }
    }
}

impl std::error::Error for Error {}
