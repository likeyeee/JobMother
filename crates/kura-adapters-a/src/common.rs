//! Shared pure helpers for adapters (encoding, hashing, error sanitization, clocks).

use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};
use url::Url;

/// Strip Playwright/CDP call logs, redact URL query params, strip control chars, cap at 700 chars.
pub fn clean_error(error: &str) -> String {
    static URL_RE: OnceLock<Regex> = OnceLock::new();
    let url_re = URL_RE.get_or_init(|| Regex::new(r"(https?://[^\s?]+)\?[^\s]+").unwrap());

    let head = error.split("Call log:").next().unwrap_or(error);
    let redacted = url_re.replace_all(head, "$1?[已隐藏参数]");
    let cleaned: String = redacted
        .chars()
        .filter(|&c| {
            let code = c as u32;
            !((0x00..=0x08).contains(&code)
                || code == 0x0b
                || code == 0x0c
                || (0x0e..=0x1f).contains(&code)
                || code == 0x7f)
        })
        .collect();
    cleaned.chars().take(700).collect()
}

/// UTF-16 code unit count (matching JS `str.length` / HTML textarea `maxlength`).
pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// SHA-256 lowercase hex digest.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// SHA-256 digest of whitespace-collapsed description text (matches `approved_jobs.py`).
pub fn description_hash(value: &str) -> String {
    let collapsed = value.split_whitespace().collect::<Vec<_>>().join(" ");
    sha256_hex(collapsed.as_bytes())
}

/// Returns true if any character falls in the Private Use Area `U+E000..=U+F8FF`.
pub fn has_pua_glyphs(text: &str) -> bool {
    text.chars()
        .any(|c| ('\u{E000}'..='\u{F8FF}').contains(&c))
}

/// Parse query parameters from a URL into a multi-map (`parse_qs` equivalent, dropping empty keys).
pub fn parse_query_map(url_str: &str) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    let Ok(parsed) = Url::parse(url_str) else {
        return map;
    };
    for (k, v) in parsed.query_pairs() {
        map.entry(k.into_owned()).or_default().push(v.into_owned());
    }
    map
}

/// Return current UNIX epoch milliseconds.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Strict percent-encode for URL query values (matches Python `urllib.parse.quote(s, safe="")`).
pub fn percent_encode_strict(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push_str(&format!("{b:02X}"));
        }
    }
    out
}

/// Deterministic JSON string for sorted `BTreeMap` values.
pub fn sorted_json_str(map: &BTreeMap<String, serde_json::Value>) -> String {
    serde_json::to_string(map).unwrap_or_else(|_| "{}".to_string())
}

/// Read-only rendered conversation message (shared across BOSS & Liepin).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationMessage {
    pub role: String,
    pub content: String,
    pub supported: bool,
    #[serde(default)]
    pub id: String,
}

/// Normalized conversation state returned by `conversation()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationState {
    pub fingerprint: String,
    #[serde(rename = "replyKey")]
    pub reply_key: String,
    pub messages: Vec<ConversationMessage>,
    #[serde(rename = "canReply")]
    pub can_reply: bool,
    pub reason: String,
}

/// Port of `src/boss_cli/conversation.py::conversation()`.
/// Fingerprints the last 50 messages independent of `context_limit`.
pub fn build_conversation(
    messages: &[ConversationMessage],
    context_limit: usize,
) -> ConversationState {
    let window_start = messages.len().saturating_sub(50);
    let window = &messages[window_start..];
    // Python uses `json.dumps(messages[-50:], ensure_ascii=False, sort_keys=True)`.
    let sorted_window: Vec<BTreeMap<&str, serde_json::Value>> = window
        .iter()
        .map(|m| {
            let mut obj = BTreeMap::new();
            obj.insert("content", serde_json::Value::String(m.content.clone()));
            obj.insert("id", serde_json::Value::String(m.id.clone()));
            obj.insert("role", serde_json::Value::String(m.role.clone()));
            obj.insert("supported", serde_json::Value::Bool(m.supported));
            obj
        })
        .collect();
    let digest = sha256_hex(
        serde_json::to_string(&sorted_window)
            .unwrap_or_default()
            .as_bytes(),
    );

    let reason = if messages.is_empty() {
        "当前会话没有可读取的消息，请先在浏览器确认聊天记录已加载"
    } else if messages.last().unwrap().role != "user" {
        "最后一条消息是你发送的，等待招聘方回复后再生成"
    } else if !messages.last().unwrap().supported {
        "最新消息不是可识别的纯文字，请到浏览器查看并手动处理"
    } else {
        ""
    };

    let previous_own = if messages.len() > 1 {
        messages[..messages.len() - 1]
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
    } else {
        None
    };
    let last_msg = messages.last();
    let to_sorted_val = |m: Option<&ConversationMessage>| -> serde_json::Value {
        match m {
            None => serde_json::Value::Null,
            Some(msg) => {
                let mut obj = BTreeMap::new();
                obj.insert("content", serde_json::Value::String(msg.content.clone()));
                obj.insert("id", serde_json::Value::String(msg.id.clone()));
                obj.insert("role", serde_json::Value::String(msg.role.clone()));
                obj.insert("supported", serde_json::Value::Bool(msg.supported));
                serde_json::to_value(obj).unwrap_or(serde_json::Value::Null)
            }
        }
    };
    let reply_pair = vec![to_sorted_val(previous_own), to_sorted_val(last_msg)];
    let reply_key = sha256_hex(
        serde_json::to_string(&reply_pair)
            .unwrap_or_default()
            .as_bytes(),
    );

    let ctx_start = if context_limit == 0 {
        messages.len()
    } else {
        messages.len().saturating_sub(context_limit)
    };

    ConversationState {
        fingerprint: digest,
        reply_key,
        messages: messages[ctx_start..].to_vec(),
        can_reply: reason.is_empty(),
        reason: reason.to_string(),
    }
}

/// Port of `MESSAGE_SCRIPT` from `src/boss_cli/conversation.py`.
pub const BOSS_MESSAGE_SCRIPT: &str = r#"scope => {
  const visible = e => !!e.getClientRects().length && getComputedStyle(e).display !== 'none'
    && getComputedStyle(e).visibility !== 'hidden';
  return [...scope.querySelectorAll('.message-item')].filter(visible)
    .filter(row => !row.matches('.item-system, .system-message')).slice(-100).map(row => {
    const role = row.matches('.item-myself, .is-self, .is-me, .send') ? 'assistant' : 'user';
    const texts = [...row.querySelectorAll('.text-content, .text')].filter(visible)
      .filter(e => !e.querySelector('.text-content, .text'));
    const supported = texts.length === 1 && !row.matches('.item-system, .system-message')
      && !texts[0].querySelector('img, video, audio, a, button, .file-card');
    const text = supported ? texts[0].innerText.trim() : '';
    const usable = supported && !!text && text.length <= 4000;
    const content = usable ? text : '[非文字或过长消息，需到浏览器查看]';
    return {role, content, supported: usable,
      id: (row.getAttribute('data-message-id') || row.getAttribute('data-mid') || '').slice(0, 200)};
  });
}"#;
