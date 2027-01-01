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
    found: char,
}

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} not supported yet: `{}`", self.feature, self.found)
    }
}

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
        check_supported(word)?;
        words.push(OsString::from_vec(word.to_vec()));
    }

    let mut words = words.into_iter();
    Ok(words.next().map(|name| Command {
        name,
        args: words.collect(),
    }))
}

fn check_supported(word: &[u8]) -> Result<(), Unsupported> {
    let unsupported = |feature, byte| {
        Err(Unsupported {
            feature,
            found: char::from(byte),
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
    fn lone_brackets_are_ordinary_words() {
        assert_eq!(words("[ -d / ]"), ["[", "-d", "/", "]"]);
    }
}
