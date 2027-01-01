//! 展開した値を、IFS で区切って複数の語にする(XCU 2.6.5)。

use std::ffi::OsString;
use std::mem;
use std::os::unix::ffi::OsStringExt;

use crate::characters::Encoding;
use crate::pattern::Finder;
use crate::variables::Variables;

/// 区切る文字。
pub struct Separators<'a> {
    ifs: &'a [u8],
    encoding: Encoding,
}

/// 見つかった区切り。
struct Separator {
    length: usize,
    /// 空白、タブ、改行のどれか。続けて書いても1つの区切りになる。
    is_space: bool,
}

impl<'a> Separators<'a> {
    pub fn new(variables: &'a Variables) -> Self {
        // 未設定のときは、既定の値と同じに働く。
        let ifs = variables
            .get("IFS")
            .map_or(&b" \t\n"[..], |ifs| ifs.as_encoded_bytes());
        let encoding = match ifs.is_ascii() {
            true => Encoding::Bytes,
            false => Encoding::of(variables),
        };
        Separators { ifs, encoding }
    }

    /// `"$*"` をつなぐ文字。IFS の最初の文字で、IFS が空なら空(XCU 2.5.2)。
    pub fn first(&self) -> &'a [u8] {
        self.encoding.first(self.ifs)
    }

    /// `text` の先頭にある区切り。
    fn at(&self, text: &[u8]) -> Option<Separator> {
        let first = self.encoding.first(text);
        let found = match first {
            [byte] if byte.is_ascii() || self.encoding == Encoding::Bytes => {
                self.ifs.contains(byte)
            }
            _ => self
                .encoding
                .split(self.ifs)
                .any(|separator| separator == first),
        };
        found.then_some(Separator {
            length: first.len(),
            is_space: matches!(first, b" " | b"\t" | b"\n"),
        })
    }
}

/// 展開の結果を、語に組み立てる。
#[derive(Default)]
pub struct Fields {
    finished: Vec<OsString>,
    /// 組み立てている途中の語。
    field: Vec<u8>,
    /// 途中の語があるか。`""` だけの語は、中身が空でもある。
    started: bool,
    /// 直前の語を空白が終わらせた。次の空白でない区切りは、それと合わせて1つになる。
    after_space: bool,
    /// 途中の語の、引用符の外にある `*` など。
    pattern: Finder,
    /// パス名展開が要る、最初の語。
    first_pattern: Option<OsString>,
}

impl Fields {
    /// 引用された文字列を、途中の語に足す。
    pub fn append_quoted(&mut self, text: &[u8]) {
        self.field.extend_from_slice(text);
        self.started = true;
        self.after_space = false;
    }

    /// 引用符の外の文字列を、区切らずに足す。
    pub fn append_unquoted(&mut self, text: &[u8]) {
        self.pattern.add(text);
        self.append_quoted(text);
    }

    /// 引用符の外で展開した値を、区切りながら足す。
    pub fn split(&mut self, mut text: &[u8], separators: &Separators) {
        while !text.is_empty() {
            let mut plain = 0;
            let separator = loop {
                if plain == text.len() {
                    break None;
                }
                if let Some(separator) = separators.at(&text[plain..]) {
                    break Some(separator);
                }
                plain += separators.encoding.first(&text[plain..]).len();
            };
            if plain > 0 {
                self.append_unquoted(&text[..plain]);
            }
            let Some(separator) = separator else {
                return;
            };
            text = &text[plain + separator.length..];

            let ends = match separator.is_space {
                true => self.started,
                // 空白でない区切りは、前に何もなければ、空の語を終わらせる。
                false => self.started || !self.after_space,
            };
            if ends {
                self.finish_field();
            }
            self.after_space = separator.is_space && (ends || self.after_space);
        }
    }

    /// 途中の語があれば、終わらせる。
    pub fn end_field(&mut self) {
        if self.started {
            self.finish_field();
        }
        self.after_space = false;
    }

    fn finish_field(&mut self) {
        let field = OsString::from_vec(mem::take(&mut self.field));
        if mem::take(&mut self.pattern).found() && self.first_pattern.is_none() {
            self.first_pattern = Some(field.clone());
        }
        self.finished.push(field);
        self.started = false;
    }

    /// できた語。パス名展開が要るものがあれば、それをエラーとして返す。
    pub fn into_vec(mut self) -> Result<Vec<OsString>, OsString> {
        self.end_field();
        match self.first_pattern {
            Some(pattern) => Err(pattern),
            None => Ok(self.finished),
        }
    }

    /// 一度も区切っていないときの、1つの文字列。
    pub fn into_value(self) -> Vec<u8> {
        self.field
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `"` で囲んだものは引用された文字列、ほかは展開した値として、順に渡す。
    fn split(ifs: Option<&str>, pieces: &[&str]) -> Vec<String> {
        let mut variables = Variables::default();
        if let Some(ifs) = ifs {
            variables.set("IFS", ifs.into()).unwrap();
        }
        variables.set("LC_ALL", "C.UTF-8".into()).unwrap();
        let separators = Separators::new(&variables);
        let mut fields = Fields::default();
        for piece in pieces {
            match piece.strip_prefix('"').and_then(|p| p.strip_suffix('"')) {
                Some(quoted) => fields.append_quoted(quoted.as_bytes()),
                None => fields.split(piece.as_bytes(), &separators),
            }
        }
        let fields = fields.into_vec().unwrap().into_iter();
        fields.map(|field| field.into_string().unwrap()).collect()
    }

    #[test]
    fn white_space_separates_fields() {
        for (pieces, expected) in [
            (&[" a \t b\n"][..], &["a", "b"][..]),
            (&["a\t\tb\n\nc"], &["a", "b", "c"]),
            (&["", " "], &[]),
            (&["\"\""], &[""]),
            (&[" ", "\"\""], &[""]),
            (&["a", "b "], &["ab"]),
            (&["a ", " b"], &["a", "b"]),
            (&["\"x \"", "a b", "\" y\""], &["x a", "b y"]),
            (&["\"x\"", " ", "\"y\""], &["x", "y"]),
        ] {
            assert_eq!(split(None, pieces), expected, "{pieces:?}");
            assert_eq!(split(Some("\n\t "), pieces), expected, "{pieces:?}");
        }
    }

    #[test]
    fn other_separators_can_make_empty_fields() {
        for (ifs, pieces, expected) in [
            (", ", &[" a , b ,, c , "][..], &["a", "b", "", "c"][..]),
            (":", &["a:b:"], &["a", "b"]),
            (":", &[":a::"], &["", "a", ""]),
            (":", &["::"], &["", ""]),
            (":", &[": "], &["", " "]),
            (" :", &[" : "], &[""]),
            (" :", &["a ", ":b"], &["a", "b"]),
            (" :", &["a ", " ", ": b"], &["a", "b"]),
            (" :", &["a: :b"], &["a", "", "b"]),
            (":", &["a:", "\"\""], &["a", ""]),
            (" :", &["\"a\"", "a : : b:", "\"b\""], &["aa", "", "b", "b"]),
            ("b", &["abc"], &["a", "c"]),
        ] {
            assert_eq!(split(Some(ifs), pieces), expected, "{ifs:?} {pieces:?}");
        }
    }

    #[test]
    fn an_empty_ifs_separates_nothing() {
        assert_eq!(split(Some(""), &[" a b "]), [" a b "]);
        assert!(split(Some(""), &[""]).is_empty());
    }

    #[test]
    fn a_separator_can_be_more_than_one_byte() {
        assert_eq!(split(Some("、"), &["日、本、"]), ["日", "本"]);
        // 途中のバイトだけが同じ文字では、区切らない。
        assert_eq!(split(Some("é"), &["aéb©"]), ["a", "b©"]);
    }
}
