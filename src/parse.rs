//! 1行を、コマンド名と引数に分ける。
//!
//! 今わかるのは空白区切りの単語とコメントだけ。クォートやパイプなどを普通の文字
//! として扱うと、`rm a > b` が `b` まで消すような事故になるため、エラーにする。

use std::ffi::OsString;
use std::fmt;
use std::os::unix::ffi::OsStringExt;

#[derive(Debug, PartialEq, Eq)]
pub struct Command {
    pub name: OsString,
    pub args: Vec<OsString>,
}

/// まだ対応していない構文。
#[derive(Debug, PartialEq, Eq)]
pub struct Unsupported {
    feature: &'static str,
    found: String,
}

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} not supported yet: `{}`", self.feature, self.found)
    }
}

/// コマンド名の位置にあると、ただの単語ではなくなる語。
///
/// 後ろの3つは、POSIX が予約語にしてよいと認めている語で、bash などの構文を始める。
const RESERVED_WORDS: [&[u8]; 19] = [
    b"!",
    b"{",
    b"}",
    b"case",
    b"do",
    b"done",
    b"elif",
    b"else",
    b"esac",
    b"fi",
    b"for",
    b"if",
    b"in",
    b"then",
    b"until",
    b"while",
    b"[[",
    b"function",
    b"select",
];

/// 空行やコメントだけの行は `None` になる。
pub fn parse(line: &[u8]) -> Result<Option<Command>, Unsupported> {
    let mut words = Vec::new();
    for word in line
        .split(|byte| matches!(byte, b' ' | b'\t'))
        .filter(|word| !word.is_empty())
    {
        if word[0] == b'#' {
            break;
        }
        if words.is_empty() {
            check_command_word(word)?;
        }
        check_supported(word)?;
        words.push(OsString::from_vec(word.to_vec()));
    }

    let mut words = words.into_iter();
    Ok(words.next().map(|name| Command {
        name,
        args: words.collect(),
    }))
}

/// 複数行の構文の始まりを「見つからないコマンド」として流すと、`if false` の中の
/// 行まで実行してしまう。代入も、効かないまま続けると後の行の意味が変わる。
fn check_command_word(word: &[u8]) -> Result<(), Unsupported> {
    let unsupported = |feature, found: &[u8]| {
        Err(Unsupported {
            feature,
            found: String::from_utf8_lossy(found).into_owned(),
        })
    };

    if RESERVED_WORDS.contains(&word) {
        return unsupported("compound commands are", word);
    }
    if let Some(equals) = word.iter().position(|&byte| byte == b'=')
        && is_name(&word[..equals])
    {
        return unsupported("assignments are", &word[..=equals]);
    }
    Ok(())
}

/// 変数名に使える語か。
fn is_name(word: &[u8]) -> bool {
    !word.is_empty()
        && !word[0].is_ascii_digit()
        && word
            .iter()
            .all(|&byte| byte == b'_' || byte.is_ascii_alphanumeric())
}

fn check_supported(word: &[u8]) -> Result<(), Unsupported> {
    let unsupported = |feature, byte| {
        Err(Unsupported {
            feature,
            found: char::from(byte).into(),
        })
    };

    if word[0] == b'~' {
        return unsupported("tilde expansion is", b'~');
    }
    for (i, &byte) in word.iter().enumerate() {
        match byte {
            b'\'' | b'"' | b'\\' => return unsupported("quoting is", byte),
            b'$' | b'`' => return unsupported("expansion is", byte),
            b'<' | b'>' => return unsupported("redirection is", byte),
            b'|' => return unsupported("pipelines and lists are", byte),
            b'&' | b';' => return unsupported("lists are", byte),
            b'(' | b')' => return unsupported("subshells and functions are", byte),
            b'*' | b'?' => return unsupported("pathname expansion is", byte),
            // `[` は単独ならコマンド名なので、`]` と対になるときだけ。
            b'[' if word[i..].contains(&b']') => {
                return unsupported("pathname expansion is", byte);
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        let Some(command) = parse(line.as_bytes()).unwrap() else {
            return Vec::new();
        };
        std::iter::once(command.name)
            .chain(command.args)
            .map(|word| word.into_string().unwrap())
            .collect()
    }

    #[test]
    fn splits_on_blanks() {
        assert_eq!(words("  echo\ta   日本語 "), ["echo", "a", "日本語"]);
    }

    #[test]
    fn blank_and_comment_lines_have_no_command() {
        assert!(words("").is_empty());
        assert!(words(" \t ").is_empty());
        assert!(words("# it's a comment").is_empty());
    }

    #[test]
    fn hash_starts_a_comment_only_at_the_start_of_a_word() {
        assert_eq!(words("echo a#b #c | d"), ["echo", "a#b"]);
    }

    #[test]
    fn rejects_syntax_that_is_not_implemented() {
        for line in [
            "echo 'a b'",
            "echo \"a\"",
            "echo a\\ b",
            "echo $HOME",
            "echo `date`",
            "rm a > b",
            "cat < a",
            "ls | wc",
            "sleep 1 &",
            "true; false",
            "(true)",
            "rm *.o",
            "ls ?",
            "ls [ab]",
            "ls ~",
        ] {
            assert!(parse(line.as_bytes()).is_err(), "accepted: {line}");
        }
    }

    #[test]
    fn rejects_reserved_words_and_assignments_as_the_command() {
        for word in RESERVED_WORDS {
            assert!(parse(word).is_err(), "accepted: {}", word.escape_ascii());
        }
        for line in ["if true", "A=", "_a1=b", "HOME=/ cd"] {
            assert!(parse(line.as_bytes()).is_err(), "accepted: {line}");
        }
    }

    #[test]
    fn accepts_reserved_words_and_equals_signs_elsewhere() {
        assert_eq!(words("echo if A=b"), ["echo", "if", "A=b"]);
        for command in ["iffy", "1a=b", "a-b=c", "=b", "./a=b"] {
            assert_eq!(words(command), [command]);
        }
    }

    #[test]
    fn lone_brackets_are_ordinary_words() {
        assert_eq!(words("[ -d / ]"), ["[", "-d", "/", "]"]);
    }
}
