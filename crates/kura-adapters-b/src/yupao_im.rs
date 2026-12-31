//! 鱼泡直聘 chat helpers: Tencent IM message normalization, guards (`<=300` chars, no phones),
//! and `/chat/?ypChatConvId=...` DOM verification scripts.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use url::Url;

pub const CHAT_PATH: &str = "/chat/";
pub const MAX_WORDS: usize = 300;
pub const MAX_TEXT: usize = 4000;
pub const UNREADABLE: &str = "[非文字消息，需到鱼泡网网页查看]";
/// Centered grey notices shown differently to each side; not part of the conversation.
pub const TIPS: &[&str] = &["390.1", "932.0"];
pub const HEADER_BAND: i32 = 96;
pub const PANE_MARGIN: i32 = 80;

static PHONE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[^0-9])1[3-9][0-9]{9}(?:[^0-9]|$)").expect("phone regex"));
static WHITESPACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+").expect("whitespace regex"));
static NEWLINE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*[\r\n]+\s*").expect("newline regex"));
static DIGITS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]{1,20}$").expect("digits regex"));
static RECRUITER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]{1,20}_1$").expect("recruiter regex"));

pub fn chat_url(conversation: &str) -> String {
    let mut url = Url::parse("https://www.yupao.com/chat/").expect("static URL");
    url.query_pairs_mut()
        .append_pair("ypChatConvId", conversation);
    url.to_string()
}

/// Extract the recruiter's IM account (`<uid>_1`) from `<uid>_<role>_<uid>_<role>`.
pub fn peer_of(conversation: &str) -> String {
    let parts: Vec<&str> = conversation.split('_').collect();
    if parts.len() != 4 || !parts.iter().all(|p| DIGITS_RE.is_match(p)) {
        return String::new();
    }
    let halves = [(parts[0], parts[1]), (parts[2], parts[3])];
    let mut roles = [halves[0].1, halves[1].1];
    roles.sort_unstable();
    if roles != ["1", "2"] {
        return String::new();
    }
    halves
        .iter()
        .find(|(_, role)| *role == "1")
        .map(|(uid, _)| format!("{uid}_1"))
        .unwrap_or_default()
}

pub fn recruiter_account(value: &str) -> String {
    if RECRUITER_RE.is_match(value) {
        return value.to_string();
    }
    if DIGITS_RE.is_match(value) {
        return format!("{value}_1");
    }
    String::new()
}

pub fn normalize(text: &str) -> String {
    let cleaned = text.replace(['\u{200b}', '\u{feff}'], "");
    WHITESPACE_RE.replace_all(&cleaned, " ").trim().to_string()
}

pub fn outgoing(message: &str) -> String {
    NEWLINE_RE.replace_all(message, " ").trim().to_string()
}

/// Reject blank messages, messages over `max_words` (default 300), or messages containing phone numbers.
pub fn text_problem(text: &str, max_words: Option<usize>) -> String {
    let limit = max_words.filter(|&n| n > 0).unwrap_or(MAX_WORDS);
    if text.is_empty() {
        return "正文为空".to_string();
    }
    if text.chars().count() > limit {
        return format!("超过鱼泡网单条消息 {limit} 字的限制");
    }
    if PHONE_RE.is_match(text) {
        return "正文含手机号，鱼泡网会拦截并改为交换电话".to_string();
    }
    String::new()
}

/// Extract `(type, transmitType)` from a Tencent IM custom element's JSON `data`.
pub fn custom_type(data: Option<&str>) -> (String, i64) {
    let Some(raw) = data else {
        return (String::new(), 1);
    };
    let Ok(parsed) = serde_json::from_str::<Value>(raw) else {
        return (String::new(), 1);
    };
    let Some(obj) = parsed.as_object() else {
        return (String::new(), 1);
    };
    let kind = match obj.get("type") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    let transmit = match obj.get("transmitType") {
        None | Some(Value::Null) => 1,
        Some(Value::String(s)) if s.is_empty() => 1,
        Some(Value::String(s)) => s.parse::<i64>().unwrap_or(1),
        Some(Value::Number(n)) => n.as_i64().unwrap_or(1),
        _ => 1,
    };
    (kind, transmit)
}

/// Job ID of the newest job card (`custom` message with `type == "1"`).
pub fn card_job_id(messages: &[Value]) -> String {
    for msg in messages.iter().rev() {
        let Some(obj) = msg.as_object() else {
            continue;
        };
        if obj.get("kind").and_then(|v| v.as_str()) != Some("custom") {
            continue;
        }
        let Some(raw_data) = obj.get("data").and_then(|v| v.as_str()) else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<Value>(raw_data) else {
            continue;
        };
        let Some(data) = parsed.as_object() else {
            continue;
        };
        let is_card = match data.get("type") {
            Some(Value::String(s)) => s == "1",
            Some(Value::Number(n)) => n.as_i64() == Some(1),
            _ => false,
        };
        if !is_card {
            continue;
        }
        let content_val = match data.get("content") {
            Some(Value::String(s)) => serde_json::from_str::<Value>(s).ok(),
            Some(v) => Some(v.clone()),
            None => None,
        };
        let job_id_val = content_val
            .as_ref()
            .and_then(|v| v.as_object())
            .and_then(|m| m.get("job_id"));
        match job_id_val {
            Some(Value::String(s)) if DIGITS_RE.is_match(s) => return s.clone(),
            Some(Value::Number(n)) if n.is_u64() => {
                let s = n.to_string();
                if DIGITS_RE.is_match(&s) {
                    return s;
                }
            }
            _ => continue,
        }
    }
    String::new()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImTurn {
    pub role: String,
    pub content: String,
    pub supported: bool,
    pub id: String,
}

/// Convert Tencent IM rows to reply bubbles, dropping `transmitType == 2` and `TIPS` (`"390.1"`, `"932.0"`).
pub fn im_messages(rows: &[Value]) -> Vec<ImTurn> {
    let mut out = Vec::new();
    for row in rows {
        let Some(obj) = row.as_object() else {
            continue;
        };
        let kind = obj.get("kind").and_then(|v| v.as_str()).unwrap_or("");
        if kind == "custom" {
            let (ct, transmit) = custom_type(obj.get("data").and_then(|v| v.as_str()));
            if transmit == 2 || TIPS.contains(&ct.as_str()) {
                continue;
            }
        }
        let text = obj.get("text").and_then(|v| v.as_str()).unwrap_or("");
        let trimmed = text.trim();
        let supported = kind == "text" && !trimmed.is_empty() && text.chars().count() <= MAX_TEXT;
        let mine = obj.get("mine").and_then(|v| v.as_bool()).unwrap_or(false);
        let id = obj
            .get("id")
            .map(|v| match v {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                _ => String::new(),
            })
            .unwrap_or_default();
        out.push(ImTurn {
            role: if mine { "assistant" } else { "user" }.to_string(),
            content: if supported {
                trimmed.to_string()
            } else {
                UNREADABLE.to_string()
            },
            supported,
            id: id.chars().take(200).collect(),
        });
    }
    out
}

pub fn dom_prelude() -> String {
    let selectors = serde_json::to_string(&json!({ "band": HEADER_BAND, "margin": PANE_MARGIN }))
        .expect("selectors JSON");
    r#"
const S = __SELECTORS__;
const norm = v => String(v ?? '').replace(/[\u200b\ufeff]/g, '').replace(/\s+/g, ' ').trim();
const visible = n => {
  if (!n || !n.isConnected) return false;
  const style = getComputedStyle(n), rect = n.getBoundingClientRect();
  return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 1 && rect.height > 1;
};
const editable = 'textarea, [contenteditable="true"], [contenteditable=""], [contenteditable="plaintext-only"]';
const editors = () => [...document.querySelectorAll(editable)]
  .filter(e => visible(e) && !e.parentElement?.closest(editable));
const editorText = e => {
  if (e.tagName === 'TEXTAREA') return norm(e.value);
  if (!e.querySelector('[class*="placeholder"]')) return norm(e.innerText);
  const copy = e.cloneNode(true);
  copy.querySelectorAll('[class*="placeholder"]').forEach(n => n.remove());
  return norm(copy.textContent);
};
const pane = e => {
  const box = e.getBoundingClientRect();
  let node = e;
  for (let up = e.parentElement; up && up !== document.body && up !== document.documentElement; up = up.parentElement) {
    const rect = up.getBoundingClientRect();
    if (rect.left < box.left - S.margin || rect.right > box.right + S.margin) break;
    node = up;
  }
  return node;
};
const header = e => {
  const box = pane(e), top = box.getBoundingClientRect().top, texts = [];
  for (const n of box.querySelectorAll('*')) {
    if (n.contains(e) || e.contains(n) || !visible(n)) continue;
    const rect = n.getBoundingClientRect();
    if (rect.top < top - 1 || rect.top >= top + S.band) continue;
    const own = norm([...n.childNodes].filter(c => c.nodeType === 3).map(c => c.textContent).join(' '));
    if (own) texts.push(own.slice(0, 200));
  }
  return texts.slice(0, 40);
};
const conversation = () => new URLSearchParams(location.search).get('ypChatConvId') || '';
const named = (texts, names) => names.some(name => name.length >= 2 && texts.some(t => t.includes(name)));
const titled = (texts, title) => !title || texts.some(t => t.includes(title)
  || (title.length >= 6 && t.includes(title.slice(0, 6))));
const shownAs = x => {
  const id = conversation();
  if (!id || id !== x.conversation) return '页面打开的不是目标会话';
  const found = editors();
  if (found.length !== 1) return '聊天页没有唯一的输入框';
  if (x.pinned) {
    const b = found[0][Symbol.for('kura.yupao.history')];
    if (!b || b.token !== x.pinned || !b.valid()) return '聊天内容已变化';
  }
  const texts = header(found[0]);
  if (!named(texts, x.names)) return '聊天头部没有显示目标招聘方';
  if (!titled(texts, x.title)) return '聊天头部的职位与目标职位不一致';
  return '';
};
"#
    .replace("__SELECTORS__", &selectors)
}

pub fn identity_script(target: &Value) -> String {
    format!(
        "(() => {{\n{}\nconst x = {}, found = editors();\nreturn {{reason: shownAs(x), draft: found.length === 1 ? editorText(found[0]) : null, header: found.length === 1 ? header(found[0]).slice(0, 6) : []}};\n}})()",
        dom_prelude(),
        serde_json::to_string(target).expect("target JSON")
    )
}

pub fn arm_editor_script(target: &Value) -> String {
    format!(
        "(() => {{\n{}\nconst x = {}, reason = shownAs(x);\nif (reason) return {{reason, draft: null}};\nconst e = editors()[0];\ne[Symbol.for('deliverdesk.actionGuard')] = () => e.isConnected && editors().length === 1 && editors()[0] === e && !shownAs(x);\ne[Symbol.for('deliverdesk.inputText')] = () => editorText(e);\nObject.defineProperty(e, Symbol.for('deliverdesk.inputTarget'), {{value: x.token, configurable: true}});\ne.setAttribute('data-kura-yupao-editor', x.token); e.focus();\nreturn {{reason: '', draft: editorText(e)}};\n}})()",
        dom_prelude(),
        serde_json::to_string(target).expect("target JSON")
    )
}

pub fn arm_send_script(target: &Value) -> String {
    format!(
        "(() => {{\n{}\nconst x = {}, reason = shownAs(x);\nif (reason) return {{reason, mode: ''}};\nconst e = editors()[0];\nconst label = /^发\\s*送$/;\nconst buttons = [...pane(e).querySelectorAll('*')].filter(n => visible(n) && !e.contains(n) && label.test(norm(n.innerText)) && ![...n.children].some(c => label.test(norm(c.innerText))));\nif (!buttons.length) return {{reason: '', mode: 'enter'}};\nif (buttons.length > 1) return {{reason: '聊天区有多个“发送”按钮', mode: ''}};\nconst button = buttons[0], guard = Symbol.for('deliverdesk.actionGuard');\nconst control = button.closest('button, [role=\"button\"]') || button;\nif (control.disabled || control.getAttribute('aria-disabled') === 'true') return {{reason: '“发送”按钮不可用', mode: ''}};\nbutton[guard] = () => button.isConnected && visible(button) && !shownAs(x) && editors()[0] === e && editorText(e) === norm(x.text);\nbutton.addEventListener('click', event => {{ if (!button[guard]()) {{ event.preventDefault(); event.stopImmediatePropagation(); }} }}, {{capture: true, once: true}});\nbutton.setAttribute('data-kura-yupao-send', x.token);\nreturn {{reason: '', mode: 'button'}};\n}})()",
        dom_prelude(),
        serde_json::to_string(target).expect("target JSON")
    )
}

pub fn conversation_script(target: &Value) -> String {
    let script = r#"
if (shownAs(x)) return {ready:false};
const editor=editors()[0], box=pane(editor);
const lists=[...box.querySelectorAll('.chat-record-body')].filter(visible);
if(lists.length!==1)return {ready:false};
const rows=[...lists[0].querySelectorAll('.msg-wrap .msg-inner')].filter(visible).slice(-50);
const messages=rows.map(n=>{
  const texts=[...n.querySelectorAll('.message-section .message-text')].filter(visible);
  const self=n.classList.contains('msg-self'), them=!!n.querySelector('.message-left') && !self;
  const body=texts.length===1?texts[0].innerText.trim():'';
  const ok=(self||them)&&!!body&&body.length<4000&&!texts[0].querySelector('img,a,button,video');
  return {role:self?'assistant':'user',supported:ok,content:ok?body:'[非文字消息]',id:''};
});
const snapshot = () => JSON.stringify([...lists[0].querySelectorAll('.msg-wrap .msg-inner')].filter(visible).slice(-50)
  .map(n => [n.classList.contains('msg-self'), n.querySelector('.message-text')?.innerText || '']));
const stamp = snapshot();
editor[Symbol.for('kura.yupao.history')] = {
  token:x.pin, valid:()=>lists[0].isConnected && box.contains(lists[0]) && snapshot()===stamp
};
return {ready:messages.length>0,messages,draft:!!editorText(editor)};
"#;
    format!(
        "(() => {{\n{}\nconst x={target};\n{script}\n}})()",
        dom_prelude()
    )
}

pub fn receipt_script(target: &Value) -> String {
    let body = r#"
const reason = shownAs(x);
if (reason || !x.text) return {reason};
const box = pane(editors()[0]);
const matches = [...box.querySelectorAll('.chat-record-body .msg-inner.msg-self')].filter(n => {
  const texts = [...n.querySelectorAll('.message-section .message-text')].filter(visible);
  return visible(n) && texts.length===1 && norm(texts[0].innerText)===norm(x.text);
});
const saved = matches.length === 1 && [...matches[0].querySelectorAll('.message-section [class*="status-"]')].some(t =>
  visible(t) && !t.children.length && /^(送达|已送达|已读|发送成功)$/.test(norm(t.innerText)));
return {matching:matches.length,saved};
"#;
    format!("(() => {{\n{}\nconst x={target};\n{body}\n}})()", dom_prelude())
}

pub fn editor_text_script() -> String {
    format!(
        "(() => {{\n{}\nconst found = editors();\nreturn found.length === 1 ? editorText(found[0]) : null;\n}})()",
        dom_prelude()
    )
}
