//! バイト列を、文字に区切る。

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;

use crate::variables::Variables;

/// 文字の表し方。`LC_CTYPE` で決まる(XBD 8.2)。
///
/// UTF-8 でなければ、1バイトを1文字とする。ほかの文字コードには対応しない。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Bytes,
    Utf8,
}

impl Encoding {
    pub fn of(variables: &Variables) -> Self {
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .into_iter()
            .filter_map(|name| variables.get(name))
            .find(|value| !value.is_empty());
        let locale = locale.map(OsStr::as_bytes).unwrap_or_default();
        let locale = locale.to_ascii_lowercase();
        let has = |name: &[u8]| locale.windows(name.len()).any(|part| part == name);
        match has(b"utf-8") || has(b"utf8") {
            true => Encoding::Utf8,
            false => Encoding::Bytes,
        }
    }

    /// 先頭の1文字。空なら空。文字として正しくないバイトは、1バイトを1文字とする。
    pub fn first(self, text: &[u8]) -> &[u8] {
        let length = match text.first() {
            None => 0,
            Some(0xc2..=0xdf) => 2,
            Some(0xe0..=0xef) => 3,
            Some(0xf0..=0xf4) => 4,
            Some(_) => 1,
        };
        match text.get(..length) {
            Some(first)
                if length <= 1 || self == Encoding::Utf8 && str::from_utf8(first).is_ok() =>
            {
                first
            }
            _ => &text[..1],
        }
    }

    pub fn split(self, mut text: &[u8]) -> impl Iterator<Item = &[u8]> {
        std::iter::from_fn(move || {
            let first = self.first(text);
            text = &text[first.len()..];
            (!first.is_empty()).then_some(first)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_into_characters() {
        let text = "aé日🦀".as_bytes();
        let lengths = |encoding: Encoding, text| -> Vec<usize> {
            encoding.split(text).map(<[u8]>::len).collect()
        };
        assert_eq!(lengths(Encoding::Utf8, text), [1, 2, 3, 4]);
        assert_eq!(lengths(Encoding::Bytes, text), [1; 10]);
        // 途中で切れた文字や、続きから始まる文字。
        assert_eq!(lengths(Encoding::Utf8, &text[2..]), [1, 3, 4]);
        assert_eq!(lengths(Encoding::Utf8, &text[..5]), [1, 2, 1, 1]);
        assert_eq!(
            lengths(Encoding::Utf8, b"\xff\xe3\x81a\xed\xa0\x80"),
            [1; 7]
        );
    }

    #[test]
    fn the_locale_variables_decide_the_encoding() {
        for (variables, expected) in [
            (&[][..], Encoding::Bytes),
            (&[("LANG", "ja_JP.UTF-8")], Encoding::Utf8),
            (&[("LANG", "ja_JP.UTF-8"), ("LC_ALL", "C")], Encoding::Bytes),
            (&[("LC_CTYPE", "C.utf8"), ("LANG", "C")], Encoding::Utf8),
            (&[("LC_ALL", ""), ("LC_CTYPE", "UTF-8")], Encoding::Utf8),
        ] {
            let pairs = variables
                .iter()
                .map(|&(name, value)| (name.into(), value.into()));
            let variables = Variables::from_environment(pairs);
            assert_eq!(Encoding::of(&variables), expected);
        }
    }
}
