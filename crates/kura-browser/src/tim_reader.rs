//! Read-only ephemeral Tencent IM bridge abstraction.
//!
//! Ported from `desktop/tim-reader.cjs` and `desktop/yupao-im.cjs`:
//! - Strictly read-only (never sends, never marks read).
//! - Logs in for one fetch and immediately logs out so mobile/web sessions stay intact.
//! - Credentials live only in memory and are redacted from `Debug` output.
//! - Filters Yupao system notices (`*yupao*`) and delivery advisers (`agent_*`).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::fmt;

/// Maximum text length preserved per message (`TEXT_LIMIT` in `tim-reader.cjs`).
pub const TEXT_LIMIT: usize = 4000;
/// Default read timeout (`READ_TIMEOUT` in `tim-reader.cjs`).
pub const DEFAULT_READ_TIMEOUT_MS: u64 = 45_000;
/// Default Yupao SDKAppID (`SDK_APP_ID` in `yupao-im.cjs`).
pub const YUPAO_SDK_APP_ID: u64 = 1_600_019_200;
/// Maximum peer IDs requested per fetch.
pub const MAX_PEERS: usize = 50;

/// Ephemeral in-memory Tencent IM credentials. `user_sig` is redacted from `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimCredentials {
    #[serde(rename = "SDKAppID")]
    pub sdk_app_id: u64,
    #[serde(rename = "userID")]
    pub user_id: String,
    pub user_sig: String,
}

impl fmt::Debug for TimCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TimCredentials")
            .field("sdk_app_id", &self.sdk_app_id)
            .field("user_id", &self.user_id)
            .field("user_sig", &"[REDACTED]")
            .finish()
    }
}

/// Normalized message from Tencent IM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimMessage {
    pub id: String,
    pub time: i64,
    pub mine: bool,
    /// `"text"`, `"custom"`, or `"other"`.
    pub kind: String,
    pub text: String,
    pub data: String,
    pub revoked: bool,
}

/// Normalized C2C conversation from Tencent IM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimConversation {
    pub peer: String,
    pub nick: String,
    pub unread: u64,
    pub messages: Vec<TimMessage>,
    pub awaiting_reply: bool,
}

/// Outcome of one ephemeral Tencent IM read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimReadOutput {
    pub conversations: Vec<TimConversation>,
    #[serde(default)]
    pub kicked: Vec<String>,
}

/// Strip leading `"C2C"` prefix from a Tencent IM conversation ID.
pub fn peer_of(conversation_id: &str) -> &str {
    conversation_id.strip_prefix("C2C").unwrap_or("")
}

fn clip(value: &str) -> String {
    value.chars().take(TEXT_LIMIT).collect()
}

/// Normalize one raw Tencent IM message object (exact parity with `normalizeMessage` in `tim-reader.cjs`).
pub fn normalize_message(message: &Value, self_id: &str) -> TimMessage {
    let msg_type = message.get("type").and_then(Value::as_str).unwrap_or("");
    let kind = match msg_type {
        "TIMTextElem" => "text",
        "TIMCustomElem" => "custom",
        _ => "other",
    };
    let text_field = message.get("text").and_then(Value::as_str).unwrap_or("");
    let desc_field = message
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("");
    let data_field = message.get("data").and_then(Value::as_str).unwrap_or("");
    let id = match message.get("id") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    let time = message.get("time").and_then(Value::as_i64).unwrap_or(0);
    let from = message.get("from").and_then(Value::as_str).unwrap_or("");
    let flow = message.get("flow").and_then(Value::as_str).unwrap_or("");
    let revoked = message
        .get("revoked")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let chosen_text = if kind == "text" {
        text_field
    } else if !desc_field.is_empty() {
        desc_field
    } else {
        text_field
    };

    TimMessage {
        id,
        time,
        mine: from == self_id || flow == "out",
        kind: kind.to_string(),
        text: clip(chosen_text),
        data: if kind == "custom" {
            clip(data_field)
        } else {
            String::new()
        },
        revoked,
    }
}

/// Normalize one raw Tencent IM conversation object (exact parity with `normalizeConversation`).
pub fn normalize_conversation(conversation: &Value, self_id: &str) -> TimConversation {
    let conv_id = conversation
        .get("conversationID")
        .and_then(Value::as_str)
        .unwrap_or("");
    let nick = conversation
        .get("nick")
        .and_then(Value::as_str)
        .unwrap_or("");
    let unread = conversation
        .get("unread")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let mut messages: Vec<TimMessage> = conversation
        .get("messages")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|m| normalize_message(m, self_id))
                .filter(|m| !m.revoked)
                .collect()
        })
        .unwrap_or_default();
    messages.sort_by_key(|m| m.time);
    let awaiting_reply = messages.last().is_some_and(|m| !m.mine);

    TimConversation {
        peer: peer_of(conv_id).to_string(),
        nick: clip(nick),
        unread,
        messages,
        awaiting_reply,
    }
}

/// Filter out Yupao system/bot accounts (`*yupao*` and `agent_*`, exact parity with `yupao-im.cjs`).
pub fn is_yupao_recruiter_peer(peer: &str) -> bool {
    !peer.is_empty()
        && !peer.to_ascii_lowercase().contains("yupao")
        && !peer.starts_with("agent_")
}

/// Validate a Yupao recruiter IM account (`<userId>_1`).
pub fn is_yupao_recruiter_account(peer: &str) -> bool {
    if let Some((digits, role)) = peer.split_once('_') {
        role == "1"
            && !digits.is_empty()
            && digits.len() <= 20
            && digits.bytes().all(|b| b.is_ascii_digit())
    } else {
        false
    }
}

/// Validate a 51job IM ID (`[A-Za-z0-9_.@-]{1,100}`).
pub fn is_valid_job51_im_id(peer: &str) -> bool {
    !peer.is_empty()
        && peer.len() <= 100
        && peer
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'@' | b'-'))
}

/// Deduplicate and filter Yupao recruiter peer IDs (up to `MAX_PEERS`).
pub fn filter_yupao_peers<'a>(peers: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for peer in peers {
        if is_yupao_recruiter_account(peer) && seen.insert(peer) {
            out.push(peer.to_string());
            if out.len() >= MAX_PEERS {
                break;
            }
        }
    }
    out
}

/// Deduplicate and filter 51job peer IDs (up to `MAX_PEERS`).
pub fn filter_job51_peers<'a>(peers: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for peer in peers {
        if is_valid_job51_im_id(peer) && seen.insert(peer) {
            out.push(peer.to_string());
            if out.len() >= MAX_PEERS {
                break;
            }
        }
    }
    out
}

/// Filter out system/bot conversations from a Yupao read result.
pub fn filter_yupao_conversations(conversations: Vec<TimConversation>) -> Vec<TimConversation> {
    conversations
        .into_iter()
        .filter(|c| is_yupao_recruiter_peer(&c.peer))
        .collect()
}

/// Read-only ephemeral Tencent IM reader abstraction.
#[async_trait]
pub trait TimReader: Send + Sync {
    async fn read(
        &self,
        key: &str,
        creds: &TimCredentials,
        peers: &[String],
        limit: usize,
        timeout_ms: u64,
    ) -> Result<TimReadOutput, String>;
}
