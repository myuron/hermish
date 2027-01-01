//! パターン(XCU 2.14)。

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
