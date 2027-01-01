//! 値を、シェルが読み直せる形にする。

/// 1つの語として読み直すと `value` になるように、必要なら引用符で囲んで足す。
pub fn append(value: &[u8], output: &mut Vec<u8>) {
    let is_plain = |byte: &u8| byte.is_ascii_alphanumeric() || b"_/.,:+-@%".contains(byte);
    if !value.is_empty() && value.iter().all(is_plain) {
        output.extend_from_slice(value);
        return;
    }
    output.push(b'\'');
    for &byte in value {
        match byte {
            b'\'' => output.extend_from_slice(b"'\\''"),
            _ => output.push(byte),
        }
    }
    output.push(b'\'');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_only_when_needed() {
        for (value, expected) in [
            ("/usr/bin:/bin", "/usr/bin:/bin"),
            ("", "''"),
            ("a b", "'a b'"),
            ("it's\n", "'it'\\''s\n'"),
            ("~", "'~'"),
            ("日本", "'日本'"),
        ] {
            let mut output = Vec::new();
            append(value.as_bytes(), &mut output);
            assert_eq!(output, expected.as_bytes());
        }
    }
}
