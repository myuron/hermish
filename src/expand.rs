//! 構文木の語を、コマンドに渡す文字列にする(XCU 2.6)。
//!
//! まだできない展開を含む語は、先に `support::check` が断る。

use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::{fmt, iter, mem};

use hermish::syntax::ast::{
    Command, CommandKind, HereDoc, Parameter, ParameterExpansion, ParameterOp, PartKind,
    RedirectTarget, Side, SpecialParameter, Substitute, Word, WordPart,
};

use crate::characters::Encoding;
use crate::message;
use crate::pattern::Pattern;
use crate::shell::Shell;
use crate::split::{Fields, Separators};
use crate::users;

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
pub fn words(shell: &mut Shell, words: &[Word]) -> Result<Vec<OsString>> {
    let mut fields = Vec::with_capacity(words.len());
    for word in words {
        // ほとんどの語には、引用も展開もない。
        if let Some(text) = word.as_literal() {
            fields.push(OsString::from_vec(text.to_vec()));
            continue;
        }
        if word.is_assignment {
            fields.push(OsString::from_vec(value(shell, word)?));
            continue;
        }
        let mut output = Output::new(Context::Fields);
        parts(shell, &word.parts, Style::Written, &mut output)?;
        fields.append(&mut output.into_fields()?);
    }
    Ok(fields)
}

/// リダイレクト先のように、いつも1つの文字列になる語。
pub fn word(shell: &mut Shell, word: &Word) -> Result<OsString> {
    value(shell, word).map(OsString::from_vec)
}

/// 代入する値。
pub fn value(shell: &mut Shell, word: &Word) -> Result<Vec<u8>> {
    if let Some(text) = word.as_literal() {
        return Ok(text.to_vec());
    }
    let mut output = Output::new(Context::Single);
    parts(shell, &word.parts, Style::Written, &mut output)?;
    Ok(output.into_value())
}

/// ヒアドキュメントの本文。`"..."` の中と同じように展開する。
pub fn here_doc(shell: &mut Shell, here_doc: &HereDoc) -> Result<Vec<u8>> {
    let mut output = Output::new(Context::Single);
    parts(shell, &here_doc.body().parts, Style::Quoted, &mut output)?;
    Ok(output.into_value())
}

/// 展開の結果を、どう使うか。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Context {
    /// 引用符の外の値を、IFS で複数の語に区切る。
    Fields,
    /// 区切らずに、1つの文字列にする。
    Single,
    /// 区切らずに、どこが引用されていたかも残して、パターンにする。
    Pattern,
}

/// 展開の結果を集める。
struct Output {
    context: Context,
    fields: Fields,
    /// `Context::Pattern` のとき、それぞれのバイトが引用されていたか。
    is_quoted: Vec<bool>,
}

impl Output {
    fn new(context: Context) -> Self {
        Output {
            context,
            fields: Fields::default(),
            is_quoted: Vec::new(),
        }
    }

    /// 引用された文字列。空でも、語があることになる。
    fn quoted(&mut self, text: &[u8]) {
        self.fields.append_quoted(text);
        self.mark(text, true);
    }

    /// 引用符の外に書かれた文字列。
    fn literal(&mut self, text: &[u8]) {
        self.fields.append_unquoted(text);
        self.mark(text, false);
    }

    fn mark(&mut self, text: &[u8], quoted: bool) {
        if self.context == Context::Pattern {
            self.is_quoted.extend(iter::repeat_n(quoted, text.len()));
        }
    }

    /// 展開した値。
    fn expanded(&mut self, shell: &Shell, value: &[u8], quoted: bool) {
        match (quoted, self.context) {
            (true, _) => self.quoted(value),
            (false, Context::Single | Context::Pattern) => self.literal(value),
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

/// 引用符のない文字列を、どう扱うか。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    /// 語に書いたまま。単語分割はしない。
    Written,
    /// `"..."` かヒアドキュメントの中。
    Quoted,
    /// 引用符の外の `${x-...}` の中。展開した値と同じように、単語分割をする。
    Substituted,
}

fn parts(shell: &mut Shell, parts: &[WordPart], style: Style, output: &mut Output) -> Result<()> {
    for (i, part) in parts.iter().enumerate() {
        match &part.kind {
            PartKind::Literal(text) => match style {
                Style::Written => output.literal(text),
                Style::Quoted => output.quoted(text),
                Style::Substituted => output.expanded(shell, text, false),
            },
            PartKind::Quoted(text) => output.quoted(text),
            PartKind::DoubleQuoted(inner) if inner.is_empty() => output.quoted(b""),
            PartKind::DoubleQuoted(inner) => self::parts(shell, inner, Style::Quoted, output)?,
            PartKind::Parameter(expansion) => {
                parameter(shell, expansion, style == Style::Quoted, output)?;
            }
            PartKind::BadSubstitution(source) => {
                let source = message::name(OsStr::from_bytes(source));
                return Err(Error(format!("{source}: bad substitution")));
            }
            PartKind::Tilde(user) => {
                let next = parts.get(i + 1).map(|part| &part.kind);
                let before_slash = matches!(next, Some(PartKind::Literal(text)) if text[0] == b'/');
                tilde(shell, user, before_slash, output);
            }
            PartKind::Command(_) | PartKind::Arithmetic(_) => {
                unreachable!("support::check() rejects these expansions")
            }
        }
    }
    Ok(())
}

/// チルダ展開(XCU 2.6.1)。`user` が空なら、HOME を使う。
fn tilde(shell: &Shell, user: &[u8], before_slash: bool, output: &mut Output) {
    let home = match user {
        [] => shell.variables.get("HOME").map(OsStr::to_owned),
        _ => users::home(user),
    };
    // 規格では決まっていない。dash と同じく、書いたままにする。
    let Some(home) = home else {
        output.literal(b"~");
        output.literal(user);
        return;
    };
    // `/` で終わる場所でも、`//a` にはしない。
    let home = match home.as_bytes() {
        [path @ .., b'/'] if before_slash => path,
        path => path,
    };
    // 結果は引用されたものとして扱うので、単語分割もパス名展開もしない。
    output.quoted(home);
}

/// パラメータの展開(XCU 2.6.2)。
fn parameter(
    shell: &mut Shell,
    expansion: &ParameterExpansion,
    quoted: bool,
    output: &mut Output,
) -> Result<()> {
    let parameter = &expansion.parameter;
    match &expansion.op {
        ParameterOp::Value => value_of(shell, parameter, quoted, output, whole),
        ParameterOp::Length => {
            let length = length(shell, parameter).to_string();
            output.expanded(shell, length.as_bytes(), quoted);
        }
        ParameterOp::Substitute {
            kind,
            or_empty,
            word,
        } => {
            let usable = match is_empty(shell, parameter) {
                None => false,
                Some(is_empty) => !(*or_empty && is_empty),
            };
            let replacement = match (kind, usable) {
                (Substitute::Default, false) | (Substitute::Alternative, true) => &word.parts[..],
                // 何にも置き換わらない。引用符の中なら、空の語になる。
                (Substitute::Alternative, false) => &[],
                (Substitute::Error, false) => {
                    let message = match word.parts.is_empty() {
                        false => value(shell, word)?,
                        true if *or_empty => b"parameter not set or empty".to_vec(),
                        true => b"parameter not set".to_vec(),
                    };
                    let message = String::from_utf8_lossy(&message);
                    return Err(Error(format!("{parameter}: {message}")));
                }
                (Substitute::Assign, false) => {
                    let Parameter::Variable(name) = parameter else {
                        return Err(Error(format!("{parameter}: cannot be assigned")));
                    };
                    let value = value(shell, word)?;
                    let set = shell.variables.set(name, value);
                    set.map_err(|err| Error(err.to_string()))?;
                    value_of(shell, parameter, quoted, output, whole);
                    return Ok(());
                }
                (Substitute::Default | Substitute::Error | Substitute::Assign, true) => {
                    value_of(shell, parameter, quoted, output, whole);
                    return Ok(());
                }
            };
            let style = match quoted {
                true => Style::Quoted,
                false => Style::Substituted,
            };
            if quoted && replacement.is_empty() {
                output.quoted(b"");
            }
            parts(shell, replacement, style, output)?;
        }
        ParameterOp::Remove {
            side,
            longest,
            pattern,
        } => {
            let mut text = Output::new(Context::Pattern);
            parts(shell, &pattern.parts, Style::Written, &mut text)?;
            let quoted_bytes = mem::take(&mut text.is_quoted);
            let encoding = Encoding::of(&shell.variables);
            let pattern = Pattern::new(&text.into_value(), &quoted_bytes, encoding);
            value_of(shell, parameter, quoted, output, |value| match side {
                Side::Prefix => &value[pattern.prefix(value, *longest).unwrap_or(0)..],
                Side::Suffix => {
                    let length = pattern.suffix(value, *longest).unwrap_or(0);
                    &value[..value.len() - length]
                }
            });
        }
    }
    Ok(())
}

fn whole(value: &[u8]) -> &[u8] {
    value
}

/// 値のうち、`part` が返す部分を足す。`$@` と `$*` では、1つずつに使う。
fn value_of(
    shell: &Shell,
    parameter: &Parameter,
    quoted: bool,
    output: &mut Output,
    part: impl Fn(&[u8]) -> &[u8],
) {
    match parameter {
        Parameter::Special(SpecialParameter::At) => positional(shell, false, quoted, output, part),
        Parameter::Special(SpecialParameter::Star) => positional(shell, true, quoted, output, part),
        _ => {
            let value = lookup(shell, parameter).unwrap_or_default();
            output.expanded(shell, part(&value), quoted);
        }
    }
}

/// 値が空か。未設定なら `None`。
fn is_empty(shell: &Shell, parameter: &Parameter) -> Option<bool> {
    match parameter {
        // 規格では決まっていない。dash や bash と同じく、展開した結果が空の語1つになるか
        // で考える。
        Parameter::Special(special @ (SpecialParameter::At | SpecialParameter::Star)) => {
            let values = &shell.positional;
            let joined = *special == SpecialParameter::Star
                && Separators::new(&shell.variables).first().is_empty();
            match values.len() {
                0 => None,
                1 => Some(values[0].is_empty()),
                _ => Some(joined && values.iter().all(|value| value.is_empty())),
            }
        }
        _ => lookup(shell, parameter).map(|value| value.is_empty()),
    }
}

/// 値の文字数。`${#@}` と `${#*}` は規格では決まっておらず、bash と同じく個数にする。
fn length(shell: &Shell, parameter: &Parameter) -> usize {
    match parameter {
        Parameter::Special(SpecialParameter::At | SpecialParameter::Star) => shell.positional.len(),
        _ => {
            let value = lookup(shell, parameter).unwrap_or_default();
            match value.is_ascii() {
                true => value.len(),
                false => Encoding::of(&shell.variables).split(&value).count(),
            }
        }
    }
}

/// `$@` と `$*`(XCU 2.5.2)。
fn positional(
    shell: &Shell,
    is_star: bool,
    quoted: bool,
    output: &mut Output,
    part: impl Fn(&[u8]) -> &[u8],
) {
    let values = shell.positional.iter().map(|value| part(value.as_bytes()));
    let separate = output.context == Context::Fields && !(is_star && quoted);
    if separate {
        for (i, value) in values.enumerate() {
            if i > 0 {
                output.fields.end_field();
            }
            output.expanded(shell, value, quoted);
        }
        return;
    }
    let separator = match is_star {
        true => Separators::new(&shell.variables).first(),
        // 語を分けられない場所での `$@` は、規格では決まっていない。
        false => b" ",
    };
    let values: Vec<&[u8]> = values.collect();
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
                unreachable!("these are not a single value")
            }
        },
    };
    Some(text.into_bytes().into())
}

/// 展開すると変数を変えることがあるか。
///
/// パイプラインのコマンドは、どれもサブシェルで動く(XCU 2.13)。そこでの代入をシェルに
/// 残さないように、展開する前に子プロセスを作らなければならない。
pub fn assigns(command: &Command) -> bool {
    let CommandKind::Simple(simple) = &command.kind else {
        return false;
    };
    let values = simple
        .assignments
        .iter()
        .map(|assignment| &assignment.value);
    let targets = command
        .redirects
        .iter()
        .map(|redirect| match &redirect.target {
            RedirectTarget::File(_, word) => word,
            RedirectTarget::HereDoc(here_doc) => here_doc.body(),
        });
    let mut words = simple.words.iter().chain(values).chain(targets);
    words.any(|word| any_assigns(&word.parts))
}

fn any_assigns(parts: &[WordPart]) -> bool {
    parts.iter().any(|part| match &part.kind {
        PartKind::DoubleQuoted(inner) => any_assigns(inner),
        PartKind::Parameter(expansion) => match &expansion.op {
            ParameterOp::Value | ParameterOp::Length => false,
            ParameterOp::Substitute {
                kind: Substitute::Assign,
                ..
            } => true,
            ParameterOp::Substitute { word, .. } | ParameterOp::Remove { pattern: word, .. } => {
                any_assigns(&word.parts)
            }
        },
        _ => false,
    })
}
