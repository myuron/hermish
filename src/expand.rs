//! 構文木の語を、コマンドに渡す文字列にする(XCU 2.6)。
//!
//! まだできない展開を含む語は、先に `support::check` が断る。

use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::os::unix::ffi::{OsStrExt, OsStringExt};

use hermish::syntax::ast::{HereDoc, Parameter, PartKind, SpecialParameter, Word, WordPart};

use crate::message;
use crate::shell::Shell;

/// 展開の誤り。対話でないシェルは終わる(XCU 2.8.1)。
#[derive(Debug)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

type Result<T> = std::result::Result<T, Error>;

/// コマンド名と引数。
pub fn words(shell: &Shell, words: &[Word]) -> Result<Vec<OsString>> {
    let mut fields = Vec::with_capacity(words.len());
    for word in words {
        // ほとんどの語には、引用も展開もない。
        if let Some(text) = word.as_literal() {
            fields.push(OsString::from_vec(text.to_vec()));
            continue;
        }
        fields.push(self::word(shell, word)?);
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
    let mut output = Vec::new();
    parts(shell, &word.parts, &mut output)?;
    Ok(output)
}

/// ヒアドキュメントの本文。`"..."` の中と同じように展開する。
pub fn here_doc(shell: &Shell, here_doc: &HereDoc) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    parts(shell, &here_doc.body().parts, &mut output)?;
    Ok(output)
}

fn parts(shell: &Shell, parts: &[WordPart], output: &mut Vec<u8>) -> Result<()> {
    for part in parts {
        match &part.kind {
            PartKind::Literal(text) | PartKind::Quoted(text) => output.extend(text),
            PartKind::DoubleQuoted(inner) => self::parts(shell, inner, output)?,
            PartKind::Parameter(expansion) => {
                let value = lookup(shell, &expansion.parameter);
                output.extend_from_slice(&value.unwrap_or_default());
            }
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
        Parameter::Special(special) => match special {
            SpecialParameter::Status => shell.last_status.to_string(),
            // まだ変えられる設定はなく、対話かどうかだけがある。
            SpecialParameter::Options if shell.interactive => "i".into(),
            SpecialParameter::Options => String::new(),
            SpecialParameter::ShellPid => shell.pid.to_string(),
            // `&` がまだ動かないので、設定されることがない。
            SpecialParameter::BackgroundPid => return None,
            _ => unreachable!("support::check() rejects these parameters"),
        },
        Parameter::Positional(_) => unreachable!("support::check() rejects these parameters"),
    };
    Some(text.into_bytes().into())
}
