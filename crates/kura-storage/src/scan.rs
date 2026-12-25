use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use kura_types::Config;

/// Compute the cumulative scan identity key with 100% SHA-256 parity to
/// legacy Python `boss_cli.scan.scan_key`.
///
/// Batch size, pacing, message, and resume changes are intentionally excluded
/// so existing scan results remain resumable.
pub fn scan_key(config: &Config) -> String {
    let mut match_value =
        serde_json::to_value(&config.match_config).unwrap_or(Value::Object(Default::default()));
    if let Value::Object(ref mut map) = match_value {
        map.remove("legacy_title_reviewed");
    }
    let data = json!({
        "platform": config.platform,
        "keywords": config.search.keywords,
        "city": config.search.city,
        "filters": config.search.filters,
        "match": match_value,
    });
    scan_key_from_value(&data)
}

/// Compute SHA-256 hex digest over Python-canonical JSON (`ensure_ascii=False, sort_keys=True`).
pub fn scan_key_from_value(data: &Value) -> String {
    let canonical = python_canonical_json(data);
    let digest = Sha256::digest(canonical.as_bytes());
    hex::encode(digest)
}

/// Compute `scan_key` directly from a raw diagnostic `config_json` value,
/// returning `None` if required keys are missing or invalid.
pub fn scan_key_from_config_json(config_json: &Value) -> Option<String> {
    let obj = config_json.as_object()?;
    let platform = obj.get("platform")?;
    let search = obj.get("search")?.as_object()?;
    let keywords = search.get("keywords")?;
    let city = search.get("city")?;
    let filters = search.get("filters")?;
    let mut match_value = obj.get("match")?.clone();
    if let Value::Object(ref mut map) = match_value {
        map.remove("legacy_title_reviewed");
    }
    let data = json!({
        "platform": platform,
        "keywords": keywords,
        "city": city,
        "filters": filters,
        "match": match_value,
    });
    Some(scan_key_from_value(&data))
}

/// Resumable state for a `run_job_details` row inside a cumulative `scan_session`.
/// Exact parity with `boss_cli.scan.scan_state`.
pub fn scan_state(
    sent: bool,
    delivery_status: &str,
    reason_code: &str,
    skipped: bool,
    matched: bool,
    mode: &str,
) -> &'static str {
    if sent
        || matches!(
            delivery_status,
            "sending" | "sent" | "resume_sent" | "unknown" | "partial" | "contacted"
        )
    {
        return "done";
    }
    if matches!(
        reason_code,
        "role_review_failed" | "page_interference" | "business_uncertain"
    ) {
        return "retry";
    }
    if skipped {
        return "done";
    }
    if matched && mode == "preview" {
        return "ready";
    }
    // An interrupted read or generation has no final outcome and can be rechecked.
    "retry"
}

/// Format a JSON value identically to Python `json.dumps(val, ensure_ascii=False, sort_keys=True)`:
/// sorted object keys (immune to `serde_json/preserve_order` feature unification),
/// `", "` item separator, and `": "` key/value separator.
pub fn python_canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical_json(value, &mut out);
    out
}

fn write_canonical_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(num) => out.push_str(&num.to_string()),
        Value::String(s) => write_json_string(s, out),
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                write_canonical_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (idx, key) in keys.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                write_json_string(key, out);
                out.push_str(": ");
                if let Some(val) = map.get(*key) {
                    write_canonical_json(val, out);
                }
            }
            out.push('}');
        }
    }
}

fn write_json_string(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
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
