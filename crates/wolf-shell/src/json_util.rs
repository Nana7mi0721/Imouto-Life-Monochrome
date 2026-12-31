//! Pure-Rust strict JSON string escaping shared by platform bridges.

use std::fmt::Write as _;

/// Escapes `input` for embedding inside a JSON double-quoted string.
///
/// `"`, `\`, `\n`, `\r`, `\t`, `\x08` (`\b`), and `\x0C` (`\f`) use standard
/// two-character escapes; every other character `< 0x20` becomes `\u00XX`.
/// Characters `>= 0x20` (including `/` and non-ASCII UTF-8) pass through unchanged.
#[cfg_attr(not(target_env = "ohos"), allow(dead_code))]
pub(crate) fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expected_escape(input: &str) -> String {
        let mut expected = String::new();
        for ch in input.chars() {
            match ch as u32 {
                0x00 => expected.push_str("\\u0000"),
                0x08 => expected.push_str("\\b"),
                0x09 => expected.push_str("\\t"),
                0x0a => expected.push_str("\\n"),
                0x0c => expected.push_str("\\f"),
                0x0d => expected.push_str("\\r"),
                code if code < 0x20 => {
                    let hex = format!("{code:04x}");
                    expected.push_str("\\u");
                    expected.push_str(&hex);
                }
                _ => expected.push(ch),
            }
        }
        expected
    }

    // Strict JSON string body decoder: rejects raw control chars and unknown escapes.
    fn decode_json_string_body(encoded: &str) -> Option<String> {
        let mut out = String::new();
        let mut chars = encoded.chars();
        while let Some(ch) = chars.next() {
            if (ch as u32) < 0x20 {
                return None;
            }
            if ch != '\\' {
                out.push(ch);
                continue;
            }
            match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'b' => out.push('\x08'),
                'f' => out.push('\x0c'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    if hex.len() != 4 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return None;
                    }
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                _ => return None,
            }
        }
        Some(out)
    }

    #[test]
    fn all_ascii_control_chars_escape_without_raw_controls() {
        for code in 0u32..=0x1F {
            let ch = char::from_u32(code).unwrap();
            let escaped = json_escape(&ch.to_string());
            assert_eq!(
                escaped,
                expected_escape(&ch.to_string()),
                "code 0x{code:02x}"
            );
            assert!(
                escaped.starts_with('\\') && !escaped.contains(ch),
                "control char U+{code:04X} leaked raw or unescaped: {escaped:?}"
            );
            assert_eq!(
                decode_json_string_body(&escaped).as_deref(),
                Some(ch.to_string().as_str())
            );
        }

        let all_controls: String = (0u32..=0x1F).map(|c| char::from_u32(c).unwrap()).collect();
        let escaped = json_escape(&all_controls);
        assert!(escaped.chars().all(|c| (c as u32) >= 0x20));
        assert_eq!(
            decode_json_string_body(&escaped).as_deref(),
            Some(all_controls.as_str())
        );
    }

    #[test]
    fn quotes_backslashes_and_control_mix_match_strict_json() {
        let input = "a\"b\\c\n\r\t\x08\x0c\x00\x01\x1f/中文路径.sav";
        let escaped = json_escape(input);
        assert_eq!(
            escaped,
            "a\\\"b\\\\c\\n\\r\\t\\b\\f\\u0000\\u0001\\u001f/中文路径.sav"
        );
        assert_eq!(decode_json_string_body(&escaped).as_deref(), Some(input));
    }

    #[test]
    fn printable_ascii_and_unicode_pass_through_unchanged() {
        for code in 0x20u32..=0x7E {
            let ch = char::from_u32(code).unwrap();
            if ch != '"' && ch != '\\' {
                assert_eq!(json_escape(&ch.to_string()), ch.to_string());
            }
        }
        let text = "标题画面 BGM/悪魔のためらい (1) 🎵";
        assert_eq!(json_escape(text), text);
        assert_eq!(
            decode_json_string_body(&json_escape(text)).as_deref(),
            Some(text)
        );
        assert_eq!(json_escape(""), "");
    }
}
