//! パターン(XCU 2.14)。

use std::mem;
use std::ops::RangeInclusive;

use crate::characters::Encoding;

/// 引用符の外の文字列に、`*` などの、パターンの記号があるかを調べる。
///
/// 1つの語を、前から順に渡す。`[` は、後ろに `]` があるときだけ数える。
#[derive(Default)]
pub struct Finder {
    in_bracket: bool,
    found: bool,
}

impl Finder {
    pub fn add(&mut self, text: &[u8]) {
        for byte in text {
            match byte {
                b'*' | b'?' => self.found = true,
                b'[' => self.in_bracket = true,
                b']' => self.found |= self.in_bracket,
                _ => {}
            }
        }
    }

    pub fn found(&self) -> bool {
        self.found
    }
}

/// 比べられる形にしたパターン。
pub struct Pattern {
    tokens: Vec<Token>,
    encoding: Encoding,
}

/// 文字の番号。Unicode の番号か、文字として正しくないバイトなら、それより大きい番号。
type Code = u32;

enum Token {
    Literal(Code),
    /// `?`
    AnyCharacter,
    /// `*`
    AnyString,
    Bracket(Bracket),
}

/// `[...]`(XCU 2.14.1、XBD 9.3.5)。
struct Bracket {
    /// `[!...]`
    negated: bool,
    ranges: Vec<RangeInclusive<Code>>,
    /// `[:alpha:]` など。
    classes: Vec<fn(char) -> bool>,
}

/// パターンの中の1文字。
#[derive(Clone, Copy)]
struct Item {
    code: Code,
    /// 引用されていて、特別な意味を持たない。
    quoted: bool,
}

impl Item {
    fn is(self, special: u8) -> bool {
        !self.quoted && self.code == Code::from(special)
    }
}

impl Pattern {
    /// `quoted` は、`text` のそれぞれのバイトが引用されていたか。
    pub fn new(text: &[u8], quoted: &[bool], encoding: Encoding) -> Self {
        let mut items = Vec::with_capacity(text.len());
        let mut position = 0;
        for character in encoding.split(text) {
            items.push(Item {
                code: code(character),
                quoted: quoted[position],
            });
            position += character.len();
        }

        // 閉じる `]` がもうなければ、`[` のたびに最後まで調べなくてよい。
        let brackets_end = items.iter().rposition(|item| item.is(b']'));
        let mut tokens = Vec::with_capacity(items.len());
        let mut rest = &items[..];
        while let Some((&first, after)) = rest.split_first() {
            rest = after;
            tokens.push(if first.is(b'*') {
                // 続けて書いても、1つと同じ意味になる。
                while rest.first().is_some_and(|next| next.is(b'*')) {
                    rest = &rest[1..];
                }
                Token::AnyString
            } else if first.is(b'?') {
                Token::AnyCharacter
            } else if first.is(b'[')
                && brackets_end.is_some_and(|end| end >= items.len() - rest.len())
                && let Some((bracket, after)) = Bracket::parse(rest)
            {
                rest = after;
                Token::Bracket(bracket)
            } else if first.is(b'\\')
                && let Some((next, after)) = rest.split_first()
            {
                // 展開した値の中の `\` は、次の文字を引用する。
                rest = after;
                Token::Literal(next.code)
            } else {
                Token::Literal(first.code)
            });
        }
        Pattern { tokens, encoding }
    }

    /// 前から一致する部分の長さ。`longest` なら最も長いもの、違えば最も短いもの。
    pub fn prefix(&self, text: &[u8], longest: bool) -> Option<usize> {
        let token = |i: usize| &self.tokens[i];
        let characters = self.encoding.split(text);
        self.search(token, characters.map(measure), longest)
    }

    /// 後ろから一致する部分の長さ。
    pub fn suffix(&self, text: &[u8], longest: bool) -> Option<usize> {
        let token = |i: usize| &self.tokens[self.tokens.len() - 1 - i];
        if text.is_ascii() || self.encoding == Encoding::Bytes {
            let characters = text.chunks(1).rev();
            return self.search(token, characters.map(measure), longest);
        }
        let characters: Vec<&[u8]> = self.encoding.split(text).collect();
        let characters = characters.into_iter().rev();
        self.search(token, characters.map(measure), longest)
    }

    /// 1文字ずつ進みながら、パターンの何番目まで一致しうるかを、全部まとめて調べる。
    ///
    /// 長さごとに比べ直したり、`*` のたびにやり直したりしないので、値の長さとパターンの
    /// 長さの積より遅くならない。
    fn search<'a>(
        &self,
        token: impl Fn(usize) -> &'a Token,
        characters: impl Iterator<Item = (usize, Code)>,
        longest: bool,
    ) -> Option<usize> {
        let end = self.tokens.len();
        // `reached[i]` は、最初の i 個が、ここまでの文字とちょうど一致するか。
        let mut reached = vec![false; end + 1];
        let mut next = reached.clone();
        reached[0] = true;
        // `*` は、何もなくても一致する。
        let skip_strings = |reached: &mut Vec<bool>| {
            for i in 0..end {
                if reached[i] && matches!(token(i), Token::AnyString) {
                    reached[i + 1] = true;
                }
            }
        };
        skip_strings(&mut reached);

        let mut length = 0;
        let mut found = reached[end].then_some(0);
        for (size, code) in characters {
            if found.is_some() && !longest {
                break;
            }
            next.fill(false);
            let mut alive = false;
            for i in (0..end).filter(|&i| reached[i]) {
                let token = token(i);
                if matches!(token, Token::AnyString) {
                    next[i] = true;
                    alive = true;
                } else if token.matches(code) {
                    next[i + 1] = true;
                    alive = true;
                }
            }
            if !alive {
                break;
            }
            mem::swap(&mut reached, &mut next);
            skip_strings(&mut reached);
            length += size;
            if reached[end] {
                found = Some(length);
            }
        }
        found
    }
}

impl Token {
    fn matches(&self, code: Code) -> bool {
        match self {
            Token::Literal(literal) => *literal == code,
            Token::AnyCharacter | Token::AnyString => true,
            Token::Bracket(bracket) => bracket.matches(code),
        }
    }
}

impl Bracket {
    /// `[` のあとを読む。閉じていなければ `None` で、`[` はただの文字になる。
    fn parse(items: &[Item]) -> Option<(Self, &[Item])> {
        let mut bracket = Bracket {
            negated: false,
            ranges: Vec::new(),
            classes: Vec::new(),
        };
        let mut rest = items;
        // `^` で始まるものは、規格では決まっていない。dash や bash と同じ意味にする。
        if let Some((first, after)) = rest.split_first()
            && (first.is(b'!') || first.is(b'^'))
        {
            bracket.negated = true;
            rest = after;
        }
        let mut is_first = true;
        loop {
            // 最初の `]` は、終わりではなく、ただの文字。
            if rest.first()?.is(b']') && !is_first {
                return Some((bracket, &rest[1..]));
            }
            is_first = false;

            if let Some((name, after)) = named(rest, b':') {
                // 知らない名前には、どの文字も一致しない。
                bracket.classes.extend(class(&name));
                rest = after;
                continue;
            }
            let (start, after) = element(rest)?;
            rest = after;
            // `-` は、最初か最後なら、ただの文字。
            let end = match rest {
                [dash, last, ..] if dash.is(b'-') && !last.is(b']') => {
                    let (end, after) = element(&rest[1..])?;
                    rest = after;
                    end
                }
                _ => start,
            };
            if let (Some(start), Some(end)) = (start, end) {
                bracket.ranges.push(start..=end);
            }
        }
    }

    fn matches(&self, code: Code) -> bool {
        let character = char::from_u32(code);
        let found = self.ranges.iter().any(|range| range.contains(&code))
            || character.is_some_and(|c| self.classes.iter().any(|class| class(c)));
        found != self.negated
    }
}

/// `[...]` の中の1文字。2文字以上の照合要素は知らないので、`None` にする。
fn element(items: &[Item]) -> Option<(Option<Code>, &[Item])> {
    for &kind in b".=" {
        if let Some((name, after)) = named(items, kind) {
            let code = match name[..] {
                [code] => Some(code),
                _ => None,
            };
            return Some((code, after));
        }
    }
    match items {
        [backslash, next, after @ ..] if backslash.is(b'\\') => Some((Some(next.code), after)),
        [first, after @ ..] => Some((Some(first.code), after)),
        [] => None,
    }
}

/// `[:name:]` のような、`[` と `kind` で囲んだ名前。
fn named(items: &[Item], kind: u8) -> Option<(Vec<Code>, &[Item])> {
    let [open, mark, rest @ ..] = items else {
        return None;
    };
    if !open.is(b'[') || !mark.is(kind) {
        return None;
    }
    let length = rest
        .windows(2)
        .position(|pair| pair[0].is(kind) && pair[1].is(b']'))?;
    let name = rest[..length].iter().map(|item| item.code).collect();
    Some((name, &rest[length + 2..]))
}

/// 文字クラス(XBD 7.3.1)。
fn class(name: &[Code]) -> Option<fn(char) -> bool> {
    let name: String = name
        .iter()
        .filter_map(|&code| char::from_u32(code))
        .collect();
    let is_graphic = |c: char| !c.is_control() && !c.is_whitespace();
    Some(match &*name {
        "alnum" => |c| c.is_alphanumeric(),
        "alpha" => |c| c.is_alphabetic(),
        "blank" => |c| matches!(c, ' ' | '\t'),
        "cntrl" => |c| c.is_control(),
        "digit" => |c| c.is_ascii_digit(),
        "graph" => is_graphic,
        "lower" => |c| c.is_lowercase(),
        "print" => |c| !c.is_control(),
        "punct" => |c| !c.is_control() && !c.is_whitespace() && !c.is_alphanumeric(),
        "space" => |c| c.is_whitespace() || c == '\x0b',
        "upper" => |c| c.is_uppercase(),
        "xdigit" => |c| c.is_ascii_hexdigit(),
        _ => return None,
    })
}

fn code(character: &[u8]) -> Code {
    const INVALID: Code = char::MAX as Code + 1;
    match (character, str::from_utf8(character)) {
        ([byte], _) if byte.is_ascii() => Code::from(*byte),
        ([byte], _) => INVALID + Code::from(*byte),
        (_, Ok(text)) => text.chars().next().map_or(INVALID, Code::from),
        _ => INVALID,
    }
}

/// 長さと番号。
fn measure(character: &[u8]) -> (usize, Code) {
    (character.len(), code(character))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `\x` は、引用された `x`。ただし `\\` は、展開した値の中の `\`。
    fn pattern(text: &str, encoding: Encoding) -> Pattern {
        let (mut bytes, mut quoted) = (Vec::new(), Vec::new());
        let mut rest = text.as_bytes();
        while let [first, after @ ..] = rest {
            let (byte, is_quoted) = match (first, after) {
                (b'\\', [b'\\', ..]) => (b'\\', false),
                (b'\\', [next, ..]) => (*next, true),
                _ => (*first, false),
            };
            rest = if *first == b'\\' { &after[1..] } else { after };
            bytes.push(byte);
            quoted.push(is_quoted);
        }
        Pattern::new(&bytes, &quoted, encoding)
    }

    fn matches(text: &str, value: &str) -> bool {
        // 全体と一致するかは、最も長い一致でわかる。
        let pattern = pattern(text, Encoding::Utf8);
        let prefix = pattern.prefix(value.as_bytes(), true) == Some(value.len());
        let suffix = pattern.suffix(value.as_bytes(), true) == Some(value.len());
        assert_eq!(prefix, suffix, "{text} {value}");
        prefix
    }

    #[test]
    fn patterns_match_whole_strings() {
        for (pattern, yes, no) in [
            ("", &[""][..], &["a"][..]),
            ("abc", &["abc"], &["ab", "abcd", "xbc"]),
            ("a?c", &["abc", "a日c", "a?c"], &["ac", "abbc"]),
            ("*", &["", "abc"], &[]),
            ("a**b*c", &["abc", "axxbbyc"], &["ab", "acb"]),
            ("\\*\\?\\[a]", &["*?[a]"], &["ab[a]", "*?a"]),
            // 展開した値の中の `\`。
            ("\\\\*\\\\a\\\\", &["*a\\"], &["xa\\"]),
            ("[abc]", &["a", "c"], &["d", "", "ab"]),
            ("[!a-c]", &["d", "-", "日"], &["a", "b", ""]),
            ("[^a]", &["b"], &["a"]),
            ("[]a]", &["]", "a"], &["b"]),
            ("[!]a]", &["b"], &["]", "a"]),
            ("[a-]", &["a", "-"], &["b"]),
            ("[-a]", &["a", "-"], &["b"]),
            ("[a\\-c]", &["a", "-", "c"], &["b"]),
            ("[a\\\\-c]", &["a", "-", "c"], &["b", "\\"]),
            ("[a\\]b]", &["a", "]", "b"], &["ab]"]),
            ("[\\!a]", &["!", "a"], &["b"]),
            ("[z-a]", &[], &["a", "z", "m"]),
            // 閉じていなければ、ただの文字。
            ("[a", &["[a"], &["a"]),
            ("[]", &["[]"], &["]"]),
            ("[a\\]", &["[a]"], &["a"]),
            ("[[:alpha:]_]", &["a", "é", "_"], &["1", ":"]),
            ("[![:space:]]", &["a"], &[" ", "\n"]),
            ("[[:digit:]-z]", &["1", "-", "z"], &["a"]),
            ("[[:none:]]", &[], &["n", ":"]),
            ("[[.a.]-[=c=]]", &["a", "b", "c"], &["d", "."]),
            ("[[.-.]a]", &["-", "a"], &["b"]),
            ("[[a]", &["[", "a"], &["b"]),
            ("[あ-ん]", &["い"], &["ア"]),
        ] {
            for value in yes {
                assert!(matches(pattern, value), "{pattern} {value}");
            }
            for value in no {
                assert!(!matches(pattern, value), "{pattern} {value}");
            }
        }
    }

    #[test]
    fn finds_the_shortest_and_the_longest_match() {
        for (text, value, prefix, suffix) in [
            ("*/", "a/b/c", (Some(2), Some(4)), (None, None)),
            ("/*", "a/b/c", (None, None), (Some(2), Some(4))),
            ("*", "abc", (Some(0), Some(3)), (Some(0), Some(3))),
            ("", "abc", (Some(0), Some(0)), (Some(0), Some(0))),
            ("a*b", "abab", (Some(2), Some(4)), (Some(2), Some(4))),
            ("?", "日a本", (Some(3), Some(3)), (Some(3), Some(3))),
            ("x", "abc", (None, None), (None, None)),
        ] {
            let pattern = pattern(text, Encoding::Utf8);
            let value = value.as_bytes();
            let both = |find: fn(&Pattern, &[u8], bool) -> Option<usize>| {
                (find(&pattern, value, false), find(&pattern, value, true))
            };
            assert_eq!(both(Pattern::prefix), prefix, "{text}");
            assert_eq!(both(Pattern::suffix), suffix, "{text}");
        }
    }

    #[test]
    fn a_character_is_a_byte_unless_the_locale_is_utf8() {
        let value = "日".as_bytes();
        assert_eq!(pattern("?", Encoding::Bytes).prefix(value, true), Some(1));
        assert_eq!(pattern("?", Encoding::Bytes).suffix(value, true), Some(1));
        assert_eq!(pattern("日", Encoding::Bytes).suffix(value, true), Some(3));
        // 文字の途中からは、一致しない。
        let last_byte = Pattern::new(&value[2..], &[false], Encoding::Utf8);
        assert_eq!(last_byte.suffix(value, true), None);
    }

    #[test]
    fn invalid_bytes_differ_from_each_other() {
        let pattern = Pattern::new(b"\xfe", &[false], Encoding::Utf8);
        assert_eq!(pattern.prefix(b"\xff", true), None);
        assert_eq!(pattern.prefix(b"\xfe", true), Some(1));
    }

    #[test]
    fn unclosed_brackets_do_not_take_cubic_time() {
        for text in ["[", "[:", "[["] {
            let pattern = pattern(&text.repeat(50_000), Encoding::Utf8);
            assert_eq!(pattern.prefix(b"x", true), None);
        }
    }

    /// やり直しながら比べると、終わらない長さ。
    #[test]
    fn long_values_do_not_take_exponential_time() {
        let pattern = pattern(&"*a".repeat(50), Encoding::Utf8);
        let value = "a".repeat(20_000) + "b";
        assert_eq!(pattern.prefix(value.as_bytes(), true), Some(20_000));
        assert_eq!(pattern.suffix(value.as_bytes(), true), None);
    }
}
