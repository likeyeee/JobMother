//! Unicode NFKC equivalence and canonical Python-compatible JSON serialization.

use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

/// Normalize Unicode compatibility forms (full-width ASCII, CJK radicals) and strip whitespace.
///
/// Mirrors `source_text.py::compact` and `source-text.cjs::compact`.
pub fn compact(text: &str) -> String {
    text.nfkc().filter(|c| !c.is_whitespace()).collect()
}

/// Normalize CJK radical glyphs (`U+2E80..=U+2FFF`) before sending text to a model.
/// All other characters are preserved verbatim.
///
/// Mirrors `source_text.py::readable`.
pub fn readable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut buf = [0u8; 4];
    for ch in text.chars() {
        let code = ch as u32;
        if (0x2E80..=0x2FFF).contains(&code) {
            let encoded = ch.encode_utf8(&mut buf);
            out.extend(encoded.nfkc());
        } else {
            out.push(ch);
        }
    }
    out
}

/// Count UTF-16 code units, matching JavaScript `str.length` / Python `len(s.encode("utf-16-le")) // 2`.
pub fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Serialize a `serde_json::Value` identically to Python's
/// `json.dumps(value, ensure_ascii=False, sort_keys=True)`.
///
/// Uses `", "` and `": "` separators and sorted object keys so SHA-256 hashes
/// (`conversation.fingerprint`, `reply_key`, `cached_match`, `cached_greeting`)
/// match legacy Python records byte-for-byte.
pub fn py_json_dumps(value: &Value) -> String {
    let mut out = String::new();
    write_py_json(value, &mut out);
    out
}

fn write_py_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => write_py_json_string(s, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_py_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_unstable();
            out.push('{');
            for (i, key) in keys.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_py_json_string(key, out);
                out.push_str(": ");
                write_py_json(&map[*key], out);
            }
            out.push('}');
        }
    }
}

fn write_py_json_string(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// SHA-256 lowercase hex digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    hex::encode(digest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compact_normalizes_radicals_and_fullwidth() {
        // CJK radical U+2F2F (⼯) -> 工, U+2F08 (⼈) -> 人, full-width ABC -> ABC
        assert_eq!(compact("⼯\u{00a0}作\n⼈员　ＡＢＣ"), "工作人员ABC");
        assert_eq!(compact("不接受，  无双休"), "不接受,无双休");
    }

    #[test]
    fn readable_only_normalizes_cjk_radicals() {
        assert_eq!(readable("⼯作 ＡＢＣ １２３"), "工作 ＡＢＣ １２３");
        assert_eq!(readable("⽆经验要求"), "无经验要求");
    }

    #[test]
    fn utf16_len_counts_surrogate_pairs() {
        assert_eq!(utf16_len("abc"), 3);
        assert_eq!(utf16_len("你好"), 2);
        assert_eq!(utf16_len("😀"), 2);
        assert_eq!(utf16_len("a😀b"), 4);
    }

    #[test]
    fn py_json_dumps_matches_python_separators_and_key_order() {
        let v = json!({"b": "中文\n", "a": [1, true, null]});
        assert_eq!(
            py_json_dumps(&v),
            r#"{"a": [1, true, null], "b": "中文\n"}"#
        );
    }
}
