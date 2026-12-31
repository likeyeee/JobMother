//! 58同城 webim capture normalizers, phone-number/length guards, and DOM scripts.

use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use url::Url;

pub const WEBIM_URL: &str = "https://webim.58.com/indexNew?p=rb";
pub const SESSION_SELECTOR: &str = "li.im-session";
pub const ACTIVE_CLASS: &str = "im-session-active";
pub const EDITOR_SELECTOR: &str = "div.im-input-richtext";
pub const EXPAND_SELECTOR: &str = ".im-contactwindow-info";
pub const MINIMIZED_SELECTOR: &str = ".im-app.im-min";
pub const TOPIC_SELECTOR: &str = ".im-chatwindow-topic-content";
pub const HEADER_BAND: i32 = 72;
pub const MINE_SELECTOR: &str = ".im-msg.im-msg-me";
pub const CONTENT_SELECTOR: &str = ".im-msg-content";
pub const SENDING_CLASS: &str = "im-msg-sending";
pub const MAX_BODY: usize = 1024 * 1024;
pub const MAX_TEXT: usize = 4000;
pub const MAX_ITEMS: usize = 100;
pub const MAX_MESSAGES: usize = 200;
pub const MAX_EVENTS: usize = 30;
pub const KEPT_EVENTS: usize = 200;
pub const MAX_REPLY: usize = 500;
pub const UNREADABLE: &str = "[非文字或过长消息，需到浏览器查看]";

const SAFE_INT: i64 = (1_i64 << 53) - 1;

static PHONE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[^0-9])1[3-9][0-9]{9}(?:[^0-9]|$)").expect("phone regex"));
static STRIP_SEP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\s-]+").expect("strip sep regex"));
static WHITESPACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+").expect("whitespace regex"));
static NEWLINE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*[\r\n]+\s*").expect("newline regex"));
static CONTROL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\x00-\x1f\x7f]").expect("control regex"));
static OWN_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]{1,20}$").expect("own regex"));
static OTHER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{8,200}$").expect("other regex"));
static DIGITS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]{1,25}$").expect("digits regex"));
static INFO_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]{6,20}$").expect("infoid regex"));
static TYPE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_]{1,30}$").expect("type regex"));
static INT_STR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^-?[0-9]{1,15}$").expect("int str regex"));

fn parse_https_host(url: &str, host: &str) -> Option<Url> {
    let parsed = Url::parse(url).ok()?;
    if parsed.scheme() != "https"
        || parsed.port().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.host_str() != Some(host)
    {
        return None;
    }
    Some(parsed)
}

pub fn is_webim_url(url: &str) -> bool {
    parse_https_host(url, "webim.58.com").is_some()
}

pub fn im_endpoint(url: &str, method: Option<&str>) -> Option<&'static str> {
    let parsed = parse_https_host(url, "im.58.com")?;
    let (kind, expected_method) = match parsed.path() {
        "/msg/get_session_list" => ("sessions", "GET"),
        "/msg/get_chat_records" => ("records", "GET"),
        "/msg/ack_msg_show" => ("ack", "POST"),
        "/user/get_user_info_batch" => ("users", "POST"),
        _ => return None,
    };
    if let Some(m) = method {
        if !m.eq_ignore_ascii_case(expected_method) {
            return None;
        }
    }
    Some(kind)
}

fn parse_json_obj(raw: Option<&str>) -> Option<serde_json::Map<String, Value>> {
    let s = raw?;
    if s.len() > MAX_BODY {
        return None;
    }
    serde_json::from_str::<Value>(s)
        .ok()
        .and_then(|v| v.as_object().cloned())
}

fn as_safe_int(val: Option<&Value>) -> Option<i64> {
    match val? {
        Value::Bool(_) => None,
        Value::Number(n) => {
            let i = n.as_i64()?;
            (i.abs() <= SAFE_INT).then_some(i)
        }
        Value::String(s) if INT_STR_RE.is_match(s) => s.parse::<i64>().ok(),
        _ => None,
    }
}

fn as_digits(val: Option<&Value>) -> String {
    match val {
        Some(Value::Number(n)) => {
            if let Some(u) = n.as_u64() {
                if u <= SAFE_INT as u64 {
                    return u.to_string();
                }
                // Preserve exact large integer JSON tokens when available (up to 25 digits).
                let s = n.to_string();
                if DIGITS_RE.is_match(&s) {
                    return s;
                }
            }
            String::new()
        }
        Some(Value::String(s)) if DIGITS_RE.is_match(s) => s.clone(),
        _ => String::new(),
    }
}

fn message_side(msg: &serde_json::Map<String, Value>) -> Option<(bool, String)> {
    let val_to_str = |k: &str| match msg.get(k) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => other.to_string(),
    };
    let sender = val_to_str("sender_id");
    let to = val_to_str("to_id");
    let is_other = |v: &str| OTHER_RE.is_match(v) && !v.bytes().all(|b| b.is_ascii_digit());
    if OWN_RE.is_match(&sender) && is_other(&to) {
        return Some((true, to));
    }
    if OWN_RE.is_match(&to) && is_other(&sender) {
        return Some((false, sender));
    }
    None
}

fn clean_label(val: Option<&Value>) -> String {
    val.and_then(|v| v.as_str())
        .map(|s| {
            CONTROL_RE
                .replace_all(s, "")
                .trim()
                .chars()
                .take(50)
                .collect()
        })
        .unwrap_or_default()
}

fn extract_info_id(refer: Option<&Value>) -> String {
    let raw = refer.and_then(|v| v.as_str());
    let Some(obj) = parse_json_obj(raw) else {
        return String::new();
    };
    let id_val = obj.get("invitation").and_then(|v| v.get("id"));
    let s = match id_val {
        Some(Value::Number(n)) if !n.is_f64() => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => return String::new(),
    };
    if INFO_ID_RE.is_match(&s) {
        s
    } else {
        String::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicMessage {
    pub id: String,
    pub time: Option<i64>,
    pub mine: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub peer: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub infoid: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub text: String,
    pub long: bool,
}

pub fn public_message(raw: &Value) -> Option<PublicMessage> {
    let obj = raw.as_object()?;
    let (mine, peer) = message_side(obj)?;
    let info_key = if mine { "to_info" } else { "sender_info" };
    let info = obj.get(info_key).and_then(|v| v.as_object());
    let name = clean_label(info.and_then(|m| m.get("user_name")));

    let content = parse_json_obj(obj.get("content").and_then(|v| v.as_str()));
    let raw_kind = content
        .as_ref()
        .and_then(|m| m.get("type"))
        .and_then(|v| v.as_str())
        .or_else(|| obj.get("show_type").and_then(|v| v.as_str()))
        .unwrap_or("");
    let raw_text = content
        .as_ref()
        .and_then(|m| m.get("msg"))
        .and_then(|v| v.as_str());

    let (kind, text, long) = match (raw_kind, raw_text) {
        ("text", Some(t)) if t.chars().count() > MAX_TEXT => {
            ("text".to_string(), String::new(), true)
        }
        ("text", Some(t)) => ("text".to_string(), t.to_string(), false),
        (k, _) if k != "text" && TYPE_RE.is_match(k) => (k.to_string(), String::new(), false),
        _ => ("other".to_string(), String::new(), false),
    };

    Some(PublicMessage {
        id: as_digits(obj.get("msg_id")),
        time: as_safe_int(obj.get("send_time")),
        mine,
        peer,
        name,
        infoid: extract_info_id(obj.get("refer")),
        kind,
        text,
        long,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicSessionItem {
    pub peer: String,
    pub name: String,
    pub infoid: String,
    pub last: PublicMessage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicSessionsBatch {
    pub error: Option<i64>,
    pub more: bool,
    pub items: Vec<PublicSessionItem>,
}

pub fn public_sessions(payload: &Value) -> PublicSessionsBatch {
    let data = payload.get("data").and_then(|v| v.as_object());
    let rows = data
        .and_then(|m| m.get("session_list"))
        .and_then(|v| v.as_array());
    let mut items = Vec::new();
    if let Some(list) = rows {
        for row in list.iter().take(MAX_ITEMS) {
            let Some(msg_info) = row.get("msg_info") else {
                continue;
            };
            let Some(mut last) = public_message(msg_info) else {
                continue;
            };
            let peer = std::mem::take(&mut last.peer);
            let name = std::mem::take(&mut last.name);
            let infoid = last.infoid.clone();
            items.push(PublicSessionItem {
                peer,
                name,
                infoid,
                last,
            });
        }
    }
    PublicSessionsBatch {
        error: as_safe_int(payload.get("error_code")),
        more: as_safe_int(data.and_then(|m| m.get("have_more"))) == Some(1),
        items,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordShape {
    #[serde(rename = "rawCount")]
    pub raw_count: usize,
    pub truncated: bool,
    #[serde(rename = "peerCount")]
    pub peer_count: usize,
    #[serde(rename = "jobCount")]
    pub job_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicRecordsBatch {
    #[serde(default)]
    pub seq: usize,
    #[serde(default)]
    pub req: usize,
    pub error: Option<i64>,
    pub more: bool,
    pub peer: String,
    pub name: String,
    pub infoid: String,
    pub dropped: usize,
    pub shape: RecordShape,
    pub messages: Vec<PublicMessage>,
}

pub fn public_records(payload: &Value) -> PublicRecordsBatch {
    let data = payload.get("data").and_then(|v| v.as_object());
    let rows = data
        .and_then(|m| m.get("msg_list"))
        .and_then(|v| v.as_array());
    let raw_count = rows.map(|r| r.len()).unwrap_or(0);
    let limited: Vec<&Value> = rows
        .map(|r| r.iter().take(MAX_MESSAGES).collect())
        .unwrap_or_default();
    let limited_len = limited.len();
    let mut messages: Vec<PublicMessage> = limited
        .into_iter()
        .filter_map(public_message)
        .collect();
    messages.sort_by(|a, b| {
        (a.time.unwrap_or(0), a.id.len(), a.id.as_str())
            .cmp(&(b.time.unwrap_or(0), b.id.len(), b.id.as_str()))
    });
    let peers: HashSet<String> = messages.iter().map(|m| m.peer.clone()).collect();
    let peer_count = peers.len();
    let job_count = messages
        .iter()
        .filter(|m| !m.infoid.is_empty())
        .map(|m| m.infoid.as_str())
        .collect::<HashSet<_>>()
        .len();
    let peer = if peers.len() == 1 {
        peers.into_iter().next().unwrap_or_default()
    } else {
        String::new()
    };
    let name = messages
        .iter()
        .rev()
        .find(|m| !m.mine && !m.name.is_empty())
        .map(|m| m.name.clone())
        .unwrap_or_default();
    let infoid = messages
        .iter()
        .rev()
        .find(|m| !m.infoid.is_empty())
        .map(|m| m.infoid.clone())
        .unwrap_or_default();
    let dropped = limited_len.saturating_sub(messages.len());
    for m in &mut messages {
        m.peer.clear();
        m.name.clear();
    }
    PublicRecordsBatch {
        seq: 0,
        req: 0,
        error: as_safe_int(payload.get("error_code")),
        more: as_safe_int(data.and_then(|m| m.get("have_more"))) == Some(1),
        peer,
        name,
        infoid,
        dropped,
        shape: RecordShape {
            raw_count,
            truncated: raw_count > MAX_MESSAGES,
            peer_count,
            job_count,
        },
        messages,
    }
}

/// Recognize only a disjoint older history page of the exact same explicit job and peer.
pub fn older_history_page(current: &PublicRecordsBatch, later: &PublicRecordsBatch) -> bool {
    if !current.more
        || current.peer.is_empty()
        || current.peer != later.peer
        || current.infoid.is_empty()
        || current.infoid != later.infoid
    {
        return false;
    }

    let valid_ids = |event: &PublicRecordsBatch| -> Option<Vec<u128>> {
        if event.error != Some(0)
            || event.dropped != 0
            || event.shape.truncated
            || event.shape.peer_count != 1
            || event.shape.job_count != 1
            || event.messages.is_empty()
        {
            return None;
        }
        let mut seen = HashSet::new();
        let mut ids = Vec::with_capacity(event.messages.len());
        for m in &event.messages {
            if !DIGITS_RE.is_match(&m.id) {
                return None;
            }
            if !seen.insert(m.id.as_str()) {
                return None;
            }
            if !m.infoid.is_empty() && m.infoid != event.infoid {
                return None;
            }
            ids.push(m.id.parse::<u128>().ok()?);
        }
        Some(ids)
    };

    let (Some(cur_ids), Some(lat_ids)) = (valid_ids(current), valid_ids(later)) else {
        return false;
    };
    match (lat_ids.iter().max(), cur_ids.iter().min()) {
        (Some(later_max), Some(current_min)) => later_max < current_min,
        _ => false,
    }
}

/// Keep the newest page only when later requests provably fetch its older history.
pub fn select_record_batch<'a>(
    events: &'a [PublicRecordsBatch],
) -> (Option<&'a PublicRecordsBatch>, HashSet<usize>) {
    let mut ordered: Vec<&'a PublicRecordsBatch> = events.iter().collect();
    ordered.sort_by_key(|e| (e.req, e.seq));
    let mut selected: Option<&'a PublicRecordsBatch> = None;
    let mut ignored = HashSet::new();
    for event in ordered {
        if let Some(sel) = selected {
            if older_history_page(sel, event) {
                ignored.insert(event.seq);
                continue;
            }
        }
        selected = Some(event);
    }
    (selected, ignored)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicAck {
    pub error: Option<i64>,
    pub peer: String,
    pub count: Option<i64>,
    #[serde(rename = "lastId")]
    pub last_id: String,
}

pub fn public_ack(payload: &Value) -> PublicAck {
    let data = payload.get("data").and_then(|v| v.as_object());
    let peer = data
        .and_then(|m| m.get("other_id"))
        .and_then(|v| match v {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            other => Some(other.to_string()),
        })
        .filter(|s| OTHER_RE.is_match(s) && !s.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or_default();
    PublicAck {
        error: as_safe_int(payload.get("error_code")),
        peer,
        count: as_safe_int(data.and_then(|m| m.get("other_showed_count"))),
        last_id: as_digits(data.and_then(|m| m.get("other_last_showed_msg_id"))),
    }
}

pub fn public_users(payload: &Value) -> (Option<i64>, BTreeMap<String, String>) {
    let mut users = BTreeMap::new();
    if let Some(data) = payload.get("data").and_then(|v| v.as_object()) {
        for (key, value) in data.iter().take(MAX_ITEMS) {
            let peer = key.split(':').next().unwrap_or("");
            let name = clean_label(value.get("user_name"));
            if OTHER_RE.is_match(peer)
                && !peer.bytes().all(|b| b.is_ascii_digit())
                && !name.is_empty()
            {
                users.insert(peer.to_string(), name);
            }
        }
    }
    (as_safe_int(payload.get("error_code")), users)
}

pub fn normalize(text: &str) -> String {
    let cleaned = text.replace(['\u{200b}', '\u{feff}'], "");
    WHITESPACE_RE.replace_all(&cleaned, " ").trim().to_string()
}

/// Convert reply to one line because Enter sends on 58同城.
pub fn outgoing(message: &str) -> String {
    NEWLINE_RE.replace_all(message, " ").trim().to_string()
}

/// Return why a greeting/reply text is rejected, or empty string if allowed.
/// Rejects empty strings, >500 chars, and mobile phone numbers (raw or separated by spaces/hyphens).
pub fn text_problem(text: &str) -> &'static str {
    if text.is_empty() {
        return "正文为空";
    }
    if text.chars().count() > MAX_REPLY {
        return "超过 58同城单条消息 500 字的限制";
    }
    if PHONE_RE.is_match(text) {
        return "正文含手机号";
    }
    let compact = STRIP_SEP_RE.replace_all(text, "");
    if PHONE_RE.is_match(&compact) {
        return "正文含手机号";
    }
    ""
}

/// 58's own service accounts (e.g., 帮帮智能客服); never a recruiter to reply to.
pub fn is_bot(name: &str) -> bool {
    name.contains("智能客服")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImTurn {
    pub role: String,
    pub content: String,
    pub supported: bool,
    pub id: String,
}

/// Convert 58 webim history messages to reply bubbles, dropping `tip` notices.
pub fn history_messages(records: &PublicRecordsBatch) -> Vec<ImTurn> {
    let mut out = Vec::new();
    for row in &records.messages {
        if row.kind == "tip" {
            continue;
        }
        let trimmed = row.text.trim();
        let supported = row.kind == "text" && !row.long && !trimmed.is_empty();
        out.push(ImTurn {
            role: if row.mine { "assistant" } else { "user" }.to_string(),
            content: if supported {
                trimmed.to_string()
            } else {
                UNREADABLE.to_string()
            },
            supported,
            id: row.id.chars().take(200).collect(),
        });
    }
    out
}

/// Verify chat-pane bubble evidence after Enter.
pub fn bubble_proof(bubble_text: &str, bubble_id: &str, sending: bool, target_text: &str, newest: u128) -> Option<String> {
    if sending || !DIGITS_RE.is_match(bubble_id) {
        return None;
    }
    let id_num = bubble_id.parse::<u128>().ok()?;
    if normalize(bubble_text) != normalize(target_text) || id_num <= newest {
        return None;
    }
    Some(format!(
        "58同城聊天窗口出现本条消息（消息 {bubble_id}），输入框已清空"
    ))
}

pub fn session_signature(last_id: &str, last_time: Option<i64>) -> String {
    let raw = format!("{last_id}|{}", last_time.map(|t| t.to_string()).unwrap_or_default());
    hex::encode(Sha256::digest(raw.as_bytes()))
}

/// Filter inbox rows for 58同城, dropping own-last messages, bots (`智能客服`), unnamed rows,
/// and rows without an explicit `infoid`.
pub fn filter_inbox_candidates<'a>(
    items: &'a [PublicSessionItem],
    names: &BTreeMap<String, String>,
) -> Vec<(&'a PublicSessionItem, String, String)> {
    let mut out = Vec::new();
    for item in items {
        if item.last.mine {
            continue;
        }
        let resolved_name = if !item.name.is_empty() {
            item.name.clone()
        } else {
            names.get(&item.peer).cloned().unwrap_or_default()
        };
        if is_bot(&resolved_name) || resolved_name.is_empty() || item.infoid.is_empty() {
            continue;
        }
        let sig = session_signature(&item.last.id, item.last.time);
        out.push((item, resolved_name, sig));
    }
    out
}

pub fn selectors_json() -> String {
    serde_json::to_string(&json!({
        "session": SESSION_SELECTOR,
        "active": ACTIVE_CLASS,
        "editor": EDITOR_SELECTOR,
        "expand": EXPAND_SELECTOR,
        "minimized": MINIMIZED_SELECTOR,
        "topic": TOPIC_SELECTOR,
        "band": HEADER_BAND,
        "mine": MINE_SELECTOR,
        "content": CONTENT_SELECTOR,
        "sending": SENDING_CLASS,
    }))
    .expect("selectors JSON")
}

pub fn dom_prelude() -> String {
    r#"
const S = __SELECTORS__;
const norm = v => String(v ?? '').replace(/[\u200b\ufeff]/g, '').replace(/\s+/g, ' ').trim();
const visible = n => {
  if (!n || !n.isConnected) return false;
  const style = getComputedStyle(n), rect = n.getBoundingClientRect();
  return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 1 && rect.height > 1;
};
const firstLine = n => norm(String(n?.innerText ?? '').split('\n').find(line => line.trim()) ?? '');
const rows = () => [...document.querySelectorAll(S.session)].filter(visible);
const actives = () => rows().filter(n => n.classList.contains(S.active));
const editors = () => [...document.querySelectorAll(S.editor)].filter(visible);
const editorText = e => {
  if (!e.querySelector('[class*="placeholder"]')) return norm(e.innerText);
  const copy = e.cloneNode(true);
  copy.querySelectorAll('[class*="placeholder"]').forEach(n => n.remove());
  return norm(copy.textContent);
};
const pane = e => {
  let node = e;
  while (node.parentElement && node.parentElement !== document.body
    && !node.parentElement.querySelector(S.session)) node = node.parentElement;
  return node;
};
const header = e => {
  const box = pane(e), top = box.getBoundingClientRect().top, texts = [], links = [];
  for (const n of box.querySelectorAll('*')) {
    if (n.contains(e) || !visible(n)) continue;
    const rect = n.getBoundingClientRect();
    if (rect.top < top - 1 || rect.top >= top + S.band) continue;
    if (n.tagName === 'A' && n.href) links.push(n.href);
    const own = norm([...n.childNodes].filter(c => c.nodeType === 3).map(c => c.textContent).join(' '));
    if (own) texts.push(own.slice(0, 200));
  }
  for (const n of box.querySelectorAll(S.topic)) {
    const shown = [...n.querySelectorAll('span')].filter(visible);
    if (!shown.length) continue;
    const own = norm(shown.map(s => [...s.childNodes].filter(c => c.nodeType === 3)
      .map(c => c.textContent).join(' ')).join(' '));
    if (own) texts.push(own.slice(0, 200));
    for (const a of n.querySelectorAll('a[href]')) links.push(a.href);
    for (const c of n.querySelectorAll('[onclick]')) {
      const opened = /openNewHtml\(\s*['"]([^'"]+)['"]\s*\)/.exec(c.getAttribute('onclick') || '');
      if (opened) links.push(opened[1]);
    }
  }
  return {texts: texts.slice(0, 40), links: links.slice(0, 10)};
};
const ellipsis = /(?:…|\.\.\.)$/;
const titleShown = (texts, title) => !!title && texts.some(t => (t.includes(title) && t.length <= title.length + 24)
  || (ellipsis.test(t) && t.replace(ellipsis, '').length >= 4 && title.startsWith(t.replace(ellipsis, ''))));
const headerOk = (e, x) => {
  const {texts, links} = header(e);
  const ids = links.map(h => (/\/([0-9]{6,20})x\.shtml/.exec(h) || [])[1]).filter(Boolean);
  return titleShown(texts, x.title) && ids.every(id => id === x.infoid);
};
const shownAs = x => {
  const named = rows().filter(n => firstLine(n) === x.name), active = actives();
  if (named.length !== 1) return '会话列表中没有唯一的“' + x.name + '”';
  if (active.length !== 1 || active[0] !== named[0]) return '当前打开的不是目标会话';
  if (x.preview && norm(active[0].querySelector('.im-last-msg')?.innerText) !== norm(x.preview))
    return '微聊最新消息与会话列表不一致';
  const found = editors();
  if (found.length !== 1) return '没有唯一的输入框';
  if (!headerOk(found[0], x)) return '聊天头部的职位与目标职位不一致';
  return '';
};
"#
    .replace("__SELECTORS__", &selectors_json())
}

pub fn im_state_script() -> String {
    format!(
        "(() => {{\n{}\nconst found = editors();\nreturn {{rows: rows().map(n => ({{name: firstLine(n), active: n.classList.contains(S.active)}})), expand: [...document.querySelectorAll(S.expand)].filter(visible).length, minimized: !!document.querySelector(S.minimized), editors: found.length, draft: found.length === 1 ? editorText(found[0]) : null}};\n}})()",
        dom_prelude()
    )
}

pub fn chat_ready_script() -> String {
    format!(
        "(() => {{\n{}\nconst found = editors();\nreturn {{chatTo: window.top === window && location.hostname === 'webim.58.com' && typeof window.chatTo === 'function', draft: found.length === 1 ? editorText(found[0]) : null}};\n}})()",
        dom_prelude()
    )
}

pub fn chat_to_script(target: &Value) -> String {
    r#"(() => {
  const x = __TARGET__;
  if (window.top !== window || location.hostname !== 'webim.58.com')
    return {ok: false, reason: '当前页面不是 58同城微聊顶层页面，未打开会话'};
  if (typeof window.chatTo !== 'function')
    return {ok: false, reason: '微聊页面没有可调用的 chatTo，未打开会话'};
  const extend = (target, source) => {
    for (const key of Object.keys(source))
      if (key !== '__proto__' && source[key] !== undefined) target[key] = source[key];
    return target;
  };
  const chatData = x.zpim, data = x.data, infoid = x.infoid;
  const invitation = data && data.invitation || {};
  if (data) extend(extend(chatData, invitation),
    {userid: data.eUserId || '', usersource: data.userSource != null ? data.userSource : ''});
  if (chatData.root && !chatData.rootcateid) chatData.rootcateid = chatData.root;
  delete chatData.root;
  if (chatData.scene === 'pc_listing') chatData.scene = 'pclisting';
  chatData.postid = chatData.postid || chatData.id || invitation.id || infoid || '';
  if (data && data.newSession != null) chatData.newSession = data.newSession;
  try { window.chatTo(chatData); }
  catch (error) {
    return {ok: false, reason: '微聊页面的 chatTo 调用失败（' + String(error && error.message || error).slice(0, 80) + '），未重试'};
  }
  return {ok: true};
})()"#
    .replace("__TARGET__", &serde_json::to_string(target).expect("chat target JSON"))
}

pub fn arm_session_script(target: &Value) -> String {
    format!(
        "(() => {{\n{}\nconst x = {};\nconst found = rows().filter(n => firstLine(n) === x.name);\nif (found.length !== 1) return {{count: found.length, active: false}};\nconst row = found[0];\nrow.setAttribute('data-kura-job58-session', x.token);\nrow[Symbol.for('deliverdesk.actionGuard')] = () => row.isConnected && visible(row) && firstLine(row) === x.name && rows().filter(n => firstLine(n) === x.name).length === 1;\nrow.addEventListener('click', event => {{ if (!row[Symbol.for('deliverdesk.actionGuard')]()) {{ event.preventDefault(); event.stopImmediatePropagation(); }} }}, {{capture: true, once: true}});\nreturn {{count: 1, active: row.classList.contains(S.active)}};\n}})()",
        dom_prelude(),
        serde_json::to_string(target).expect("target JSON")
    )
}

pub fn identity_script(target: &Value) -> String {
    format!(
        "(() => {{\n{}\nconst x = {}, found = editors();\nreturn {{reason: shownAs(x), draft: found.length === 1 ? editorText(found[0]) : null, header: found.length === 1 ? header(found[0]).texts.slice(0, 6) : []}};\n}})()",
        dom_prelude(),
        serde_json::to_string(target).expect("target JSON")
    )
}

pub fn arm_editor_script(target: &Value) -> String {
    format!(
        "(() => {{\n{}\nconst x = {}, reason = shownAs(x);\nif (reason) return {{reason, draft: null}};\nconst e = editors()[0];\ne[Symbol.for('deliverdesk.actionGuard')] = () => e.isConnected && editors().length === 1 && editors()[0] === e && !shownAs(x);\ne[Symbol.for('deliverdesk.inputText')] = () => editorText(e);\nObject.defineProperty(e, Symbol.for('deliverdesk.inputTarget'), {{value: x.token, configurable: true}});\ne.setAttribute('data-kura-job58-editor', x.token); e.focus();\nreturn {{reason: '', draft: editorText(e)}};\n}})()",
        dom_prelude(),
        serde_json::to_string(target).expect("target JSON")
    )
}

pub fn editor_text_script() -> String {
    format!(
        "(() => {{\n{}\nconst found = editors();\nreturn found.length === 1 ? editorText(found[0]) : null;\n}})()",
        dom_prelude()
    )
}

pub fn sent_bubble_script() -> String {
    format!(
        "(() => {{\n{}\nconst found = editors();\nif (found.length !== 1) return null;\nconst mine = [...pane(found[0]).querySelectorAll(S.mine)].filter(n => visible(n) && n.querySelector(S.content));\nconst n = mine[mine.length - 1];\nif (!n) return null;\nconst id = typeof window.jQuery === 'function' ? String(window.jQuery(n).data('msgId') ?? '') : '';\nreturn {{text: norm(n.querySelector(S.content).innerText), sending: n.classList.contains(S.sending) || !!n.querySelector('.' + S.sending), id: /^[0-9]{{1,25}}$/.test(id) ? id : ''}};\n}})()",
        dom_prelude()
    )
}

pub fn input_ready_script(token: &str, expected: &str) -> String {
    let payload = serde_json::to_string(&json!({ "token": token, "expected": expected }))
        .expect("input ready JSON");
    format!(
        r#"((args) => {{
  const target = Symbol.for('deliverdesk.inputTarget'), guard = Symbol.for('deliverdesk.actionGuard');
  const read = Symbol.for('deliverdesk.inputText');
  const norm = v => String(v ?? '').replace(/[\u200b\ufeff]/g, '').replace(/\s+/g, ' ').trim();
  const found = [...document.querySelectorAll('[contenteditable], textarea, input')].filter(e => e[target] === args.token);
  if (found.length !== 1) return {{ok: false, reason: '输入框已被替换'}};
  const e = found[0], active = document.activeElement;
  if (!e.isConnected || !(active === e || e.contains(active))) return {{ok: false, reason: '输入框未获得焦点'}};
  if (e[guard] && !e[guard]()) return {{ok: false, reason: '目标会话已变化'}};
  const text = e[read] ? e[read]() : (e.isContentEditable ? e.innerText : e.value);
  if (norm(text) !== norm(args.expected)) return {{ok: false, reason: '输入框内容与预期不一致'}};
  return {{ok: true}};
}})({payload})"#
    )
}
