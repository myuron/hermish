//! 構文木の語を、コマンドに渡す文字列にする(XCU 2.6)。
//!
//! まだできない展開を含む語は、先に `support::check` が断る。

use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::os::unix::ffi::{OsStrExt, OsStringExt};

use hermish::syntax::ast::{
    HereDoc, Parameter, ParameterExpansion, PartKind, SpecialParameter, Word, WordPart,
};

use crate::message;
use crate::shell::Shell;
use crate::split::{Fields, Separators};

/// 展開の誤り。対話でないシェルは終わる(XCU 2.8.1)。
#[derive(Debug)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

type Result<T> = std::result::Result<T, Error>;

/// コマンド名と引数。1つの語が、0個や2個以上になることもある。
pub fn words(shell: &Shell, words: &[Word]) -> Result<Vec<OsString>> {
    let mut fields = Vec::with_capacity(words.len());
    for word in words {
        // ほとんどの語には、引用も展開もない。
        if let Some(text) = word.as_literal() {
            fields.push(OsString::from_vec(text.to_vec()));
            continue;
        }
        let mut output = Output::new(Context::Fields);
        parts(shell, &word.parts, false, &mut output)?;
        fields.append(&mut output.into_fields()?);
    }
    Ok(fields)
}

/// リダイレクト先のように、いつも1つの文字列になる語。
pub fn word(shell: &Shell, word: &Word) -> Result<OsString> {
    value(shell, word).map(OsString::from_vec)
}

/// 代入する値。
pub fn value(shell: &Shell, word: &Word) -> Result<Vec<u8>> {
    if let Some(text) = word.as_literal() {
        return Ok(text.to_vec());
    }
    let mut output = Output::new(Context::Single);
    parts(shell, &word.parts, false, &mut output)?;
    Ok(output.into_value())
}

/// ヒアドキュメントの本文。`"..."` の中と同じように展開する。
pub fn here_doc(shell: &Shell, here_doc: &HereDoc) -> Result<Vec<u8>> {
    let mut output = Output::new(Context::Single);
    parts(shell, &here_doc.body().parts, true, &mut output)?;
    Ok(output.into_value())
}

/// 展開の結果を、どう使うか。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Context {
    /// 引用符の外の値を、IFS で複数の語に区切る。
    Fields,
    /// 区切らずに、1つの文字列にする。
    Single,
}

/// 展開の結果を集める。
struct Output {
    context: Context,
    fields: Fields,
}

impl Output {
    fn new(context: Context) -> Self {
        Output {
            context,
            fields: Fields::default(),
        }
    }

    /// 引用された文字列。空でも、語があることになる。
    fn quoted(&mut self, text: &[u8]) {
        self.fields.append_quoted(text);
    }

    /// 引用符の外に書かれた文字列。
    fn literal(&mut self, text: &[u8]) {
        self.fields.append_unquoted(text);
    }

    /// 展開した値。
    fn expanded(&mut self, shell: &Shell, value: &[u8], quoted: bool) {
        match (quoted, self.context) {
            (true, _) => self.quoted(value),
            (false, Context::Single) => self.literal(value),
            (false, Context::Fields) => {
                self.fields.split(value, &Separators::new(&shell.variables));
            }
        }
    }

    fn into_fields(self) -> Result<Vec<OsString>> {
        self.fields.into_vec().map_err(|pattern| {
            let pattern = message::name(&pattern);
            // 一致するファイルがあるかを調べずに、`*` のまま渡すと、間違った意味になる。
            Error(format!(
                "pathname expansion is not supported yet: `{pattern}`"
            ))
        })
    }

    fn into_value(self) -> Vec<u8> {
        self.fields.into_value()
    }
}

/// `quoted` は、`"..."` かヒアドキュメントの中か。
fn parts(shell: &Shell, parts: &[WordPart], quoted: bool, output: &mut Output) -> Result<()> {
    for part in parts {
        match &part.kind {
            PartKind::Literal(text) if quoted => output.quoted(text),
            PartKind::Literal(text) => output.literal(text),
            PartKind::Quoted(text) => output.quoted(text),
            PartKind::DoubleQuoted(inner) if inner.is_empty() => output.quoted(b""),
            PartKind::DoubleQuoted(inner) => self::parts(shell, inner, true, output)?,
            PartKind::Parameter(expansion) => parameter(shell, expansion, quoted, output),
            PartKind::BadSubstitution(source) => {
                let source = message::name(OsStr::from_bytes(source));
                return Err(Error(format!("{source}: bad substitution")));
            }
            PartKind::Tilde(_) | PartKind::Command(_) | PartKind::Arithmetic(_) => {
                unreachable!("support::check() rejects these expansions")
            }
        }
    }
    Ok(())
}

fn parameter(shell: &Shell, expansion: &ParameterExpansion, quoted: bool, output: &mut Output) {
    let is_star = match expansion.parameter {
        Parameter::Special(SpecialParameter::At) => false,
        Parameter::Special(SpecialParameter::Star) => true,
        _ => {
            let value = lookup(shell, &expansion.parameter);
            output.expanded(shell, &value.unwrap_or_default(), quoted);
            return;
        }
    };
    positional(shell, is_star, quoted, output);
}

/// `$@` と `$*`(XCU 2.5.2)。
fn positional(shell: &Shell, is_star: bool, quoted: bool, output: &mut Output) {
    let separate = output.context == Context::Fields && !(is_star && quoted);
    if separate {
        for (i, value) in shell.positional.iter().enumerate() {
            if i > 0 {
                output.fields.end_field();
            }
            output.expanded(shell, value.as_bytes(), quoted);
        }
        return;
    }
    let separator = match is_star {
        true => Separators::new(&shell.variables).first(),
        // 語を分けられない場所での `$@` は、規格では決まっていない。
        false => b" ",
    };
    let values: Vec<&[u8]> = shell.positional.iter().map(|v| v.as_bytes()).collect();
    output.expanded(shell, &values.join(separator), quoted);
}
/// 値。未設定なら `None`。
fn lookup<'a>(shell: &'a Shell, parameter: &Parameter) -> Option<Cow<'a, [u8]>> {
    let text = match parameter {
        Parameter::Variable(name) => match shell.variables.get(name) {
            Some(value) => return Some(value.as_bytes().into()),
            // 代入するまでは、実行中の行を表す。
            None if name == "LINENO" => shell.line.to_string(),
            None => return None,
        },
        Parameter::Positional(0) => return Some(shell.name.as_bytes().into()),
        Parameter::Positional(number) => {
            let value = shell.positional.get(*number as usize - 1)?;
            return Some(value.as_bytes().into());
        }
        Parameter::Special(special) => match special {
            SpecialParameter::Status => shell.last_status.to_string(),
            // まだ変えられる設定はなく、対話かどうかだけがある。
            SpecialParameter::Options if shell.interactive => "i".into(),
            SpecialParameter::Options => String::new(),
            SpecialParameter::ShellPid => shell.pid.to_string(),
            // `&` がまだ動かないので、設定されることがない。
            SpecialParameter::BackgroundPid => return None,
            SpecialParameter::Count => shell.positional.len().to_string(),
            SpecialParameter::At | SpecialParameter::Star => {
                unreachable!("positional() expands these")
            }
        },
    };
    Some(text.into_bytes().into())
}
