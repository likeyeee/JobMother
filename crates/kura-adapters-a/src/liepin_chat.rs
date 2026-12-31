//! Shared rendered Liepin chat identity, delivery receipts, and 3-transport reply logic.
//! Ported from `src/boss_cli/liepin_chat.py`, `liepin_replies.py`, and `liepin_api_replies.py`.

use crate::common::{build_conversation, sha256_hex, utf16_len, ConversationMessage};
use crate::js_scripts::{LIEPIN_DETAIL_SCRIPT_JS, LIEPIN_DOM_JS};
use crate::liepin_api::{
    wire_id_opt, ApiRequest, ApiSendStatus, ChatClientError, LiepinChatClient,
    LiepinTransport as ApiTransport, Peer, unwrap_transport_result, FETCH_FUNCTION_JS,
};
use async_trait::async_trait;
use kura_types::config::{Config, LiepinTransport};
use kura_types::error::{KuraError, SendResult, SendStatus};
use kura_types::models::{canonical_job_url, Job};
use kura_types::traits::{ChatMessage, ConversationData, InboxEntry, MouseButton, PageHandle};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use url::Url;
use uuid::Uuid;

pub const LIEPIN_ROWS_JS: &str = r#"rows => {
  __DOM__
  return rows.filter(shown).map(row=>{
    if(!row.dataset.kuraLiepinRow)row.dataset.kuraLiepinRow=crypto.randomUUID();
    const id=contactId(row),name=text(row.querySelector('.im-ui-contact-title-name'));
    const company=text(row.querySelector('.im-ui-contact-title-sub'));
    const previewNode=row.querySelector('.im-ui-last-message')?.cloneNode(true);
    previewNode?.querySelectorAll('.im-ui-message-read-status').forEach(e=>e.remove());
    const preview=(previewNode?.textContent||'').trim(),hasDraft=/^\[草稿\]/.test(preview);
    return {token:row.dataset.kuraLiepinRow,contactId:id,name,company,preview,hasDraft,
      signature:JSON.stringify([id,name,company,preview,hasDraft])};
  }).filter(row=>row.contactId&&row.contactId.length<=200&&row.name);
}"#;

pub fn liepin_rows_script() -> String {
    LIEPIN_ROWS_JS.replace("__DOM__", LIEPIN_DOM_JS)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiepinChatHeader {
    pub id: String,
    pub name: String,
    pub title: String,
    pub company: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiepinChatBinding {
    pub job_id: String,
    pub token: String,
    pub contact_id: String,
    pub require_contact: bool,
    #[serde(default)]
    pub api_owner: Option<String>,
    #[serde(default)]
    pub api_peer: Option<(String, String, String)>,
    #[serde(default)]
    pub api_only: bool,
}

/// Normalize newest-first Liepin API history without converting opaque message IDs to numbers.
pub fn history_messages(
    rows: &[Map<String, Value>],
    contact_id: &str,
) -> Result<Vec<ConversationMessage>, KuraError> {
    let mut messages = Vec::with_capacity(rows.len());
    let mut seen = HashSet::new();
    for row in rows.iter().rev() {
        if wire_id_opt(row.get("oppositeImId")) != contact_id {
            return Err(KuraError::ConversationChanged(
                "猎聘历史消息的联系人不一致，请重新读取".to_string(),
            ));
        }
        let dir = match row.get("direction") {
            Some(Value::String(s)) => s.as_str(),
            Some(Value::Number(n)) if !n.is_f64() => {
                if n.as_i64() == Some(0) {
                    "0"
                } else if n.as_i64() == Some(1) {
                    "1"
                } else {
                    ""
                }
            }
            _ => "",
        };
        let role = match dir {
            "0" => "assistant",
            "1" => "user",
            _ => {
                return Err(KuraError::LayoutChanged(
                    "猎聘历史消息的方向或标识无法核对".to_string(),
                ));
            }
        };
        let mid = wire_id_opt(row.get("msgId"));
        if mid.is_empty() || mid.starts_with("LP_WEBIM_") || !seen.insert(mid.clone()) {
            return Err(KuraError::LayoutChanged(
                "猎聘历史消息的方向或标识无法核对".to_string(),
            ));
        }
        let payload: Value = row
            .get("payload")
            .and_then(Value::as_str)
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(Value::Null);
        let po = payload.as_object();
        let body = po
            .and_then(|p| p.get("bodies"))
            .and_then(Value::as_array)
            .filter(|a| a.len() == 1)
            .and_then(|a| a[0].as_object());
        let ext = po.and_then(|p| p.get("ext")).and_then(Value::as_object);
        let ext_type_ok = ext
            .and_then(|e| e.get("extType"))
            .map(|v| v.as_str() == Some("1") || v.as_i64() == Some(1))
            .unwrap_or(false);
        let biz = ext
            .and_then(|e| e.get("extBody"))
            .and_then(Value::as_object)
            .and_then(|eb| eb.get("bizData"))
            .and_then(Value::as_object);
        let biz_ok = biz
            .map(|b| {
                let quote_empty = match b.get("quote") {
                    None | Some(Value::Null) => true,
                    Some(Value::Object(m)) => m.is_empty(),
                    Some(Value::Bool(false)) => true,
                    Some(Value::String(s)) => s.is_empty(),
                    _ => false,
                };
                let only_quote = b.keys().all(|k| k == "quote");
                quote_empty && only_quote
            })
            .unwrap_or(false);
        let revoke_ok = match row.get("revokeFlag") {
            None | Some(Value::Bool(false)) => true,
            Some(Value::Number(n)) => n.as_i64() == Some(0),
            Some(Value::String(s)) => s == "0",
            _ => false,
        };
        let text = body.and_then(|b| b.get("msg")).and_then(Value::as_str);
        let body_type_ok = body
            .and_then(|b| b.get("type"))
            .and_then(Value::as_str)
            == Some("txt");
        let supported = text
            .map(|t| !t.trim().is_empty() && utf16_len(t) <= 4000)
            .unwrap_or(false)
            && body_type_ok
            && ext_type_ok
            && biz_ok
            && revoke_ok;
        messages.push(ConversationMessage {
            role: role.to_string(),
            supported,
            id: mid,
            content: if supported {
                text.unwrap().to_string()
            } else {
                "[非文字或过长消息，需到浏览器查看]".to_string()
            },
        });
    }
    Ok(messages)
}

/// Compare API history tail against rendered DOM tail (`liepin_api_replies.py::same_visible_turn`).
pub fn same_visible_turn(
    api_messages: &[ConversationMessage],
    visible: &[ConversationMessage],
) -> bool {
    if api_messages.is_empty() || visible.is_empty() {
        return false;
    }
    let count = visible.len().min(api_messages.len()).min(50);
    let api_tail = &api_messages[api_messages.len() - count..];
    let dom_tail = &visible[visible.len() - count..];
    api_tail.iter().zip(dom_tail.iter()).all(|(l, r)| {
        l.role == r.role
            && l.supported == r.supported
            && l.content.trim() == r.content.trim()
    })
}

pub fn scoped_digest(scope_parts: &[&str], inner_hash: &str) -> String {
    let mut parts: Vec<String> = scope_parts.iter().map(|s| (*s).to_string()).collect();
    parts.push(inner_hash.to_string());
    let serialized = serde_json::to_string(&parts).unwrap_or_default();
    sha256_hex(serialized.as_bytes())
}

pub fn web_scoped_digest(job_id: &str, contact_id: &str, inner_hash: &str) -> String {
    sha256_hex(format!("{job_id}:{contact_id}:{inner_hash}").as_bytes())
}

pub fn map_api_error(error: ChatClientError) -> KuraError {
    match error {
        ChatClientError::ApiRejected { code, .. } => {
            let safe = if !code.is_empty()
                && code.len() < 50
                && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                code
            } else {
                "未知".to_string()
            };
            KuraError::NeedsAttention(format!(
                "猎聘聊天接口拒绝请求（{safe}），请在求职浏览器检查登录和验证"
            ))
        }
        _ => KuraError::NeedsAttention(
            "猎聘聊天接口未返回可核对的数据，请检查登录或切换到网页模式".to_string(),
        ),
    }
}

/// `ApiTransport` backed by `PageHandle::evaluate_with_arg` executing `FETCH_FUNCTION_JS`.
pub struct PageFetchTransport {
    page: Arc<dyn PageHandle>,
    send_guard: Mutex<Option<String>>,
}

impl PageFetchTransport {
    pub fn new(page: Arc<dyn PageHandle>) -> Self {
        Self {
            page,
            send_guard: Mutex::new(None),
        }
    }
}

#[async_trait]
impl ApiTransport for PageFetchTransport {
    async fn request(&self, mut req: ApiRequest) -> Result<Value, ChatClientError> {
        if req.url.ends_with("chat.send-common-msg") {
            req.send_guard_token = self.send_guard.lock().unwrap().clone();
        }
        let payload = req.to_browser_payload()?;
        let script = format!("req => ({FETCH_FUNCTION_JS})(req)");
        let raw = self
            .page
            .evaluate_with_arg(&script, payload)
            .await
            .map_err(|_| ChatClientError::BrowserFetchError {
                code: "PAGE_EVALUATION_FAILED".to_string(),
                dispatched: true,
            })?;
        unwrap_transport_result(&raw)
    }

    fn set_send_guard(&self, token: Option<String>) {
        *self.send_guard.lock().unwrap() = token;
    }
}

pub async fn chat_header(
    page: &dyn PageHandle,
    require_contact: bool,
) -> Result<Option<LiepinChatHeader>, KuraError> {
    let val = page
        .evaluate(&format!(
            "(() => {{ {LIEPIN_DOM_JS} const v = view({require_contact}); return v ? {{ id: v.id, name: v.name, title: v.title, company: v.company }} : null; }})()"
        ))
        .await?;
    if val.is_null() {
        return Ok(None);
    }
    Ok(serde_json::from_value(val).ok())
}

pub async fn bind_chat(
    page: &dyn PageHandle,
    header: &LiepinChatHeader,
    require_contact: bool,
    source: Option<&Value>,
) -> Result<String, KuraError> {
    let token = Uuid::new_v4().simple().to_string();
    let options = json!({
        "id": header.id,
        "name": header.name,
        "title": header.title,
        "company": header.company,
        "token": token,
        "requireContact": require_contact,
        "source": source,
    });
    let bound = page
        .evaluate_with_arg(
            &format!(
                r#"expected => {{
  {LIEPIN_DOM_JS}
  const current = () => view(expected.requireContact);
  const source = expected.source;
  const origin = source ? document.querySelector(`[data-kura-liepin-contact="${{source.token}}"]`) : null;
  const originValid = () => {{
    if (!source) return true;
    if (!origin?.isConnected) return false;
    try {{
      const p = JSON.parse(origin.getAttribute('data-params') || '{{}}'), c = window.$CONFIG || {{}};
      return String(p.jobKind) + ':' + String(p.jobId) === source.jobKey
        && String(c.jobKind) + ':' + String(c.jobId) === source.displayKey
        && (source.companyId === undefined || String(c.compId || '') === source.companyId)
        && String(p.imId) === source.id && p.recruiterName === source.name;
    }} catch {{ return false; }}
  }};
  const v = current(); if (!same(v, expected) || !originValid()) return false;
  document[Symbol.for('kura.liepin.chatBinding')]?.dispose();
  let alive = true;
  const valid = () => {{
    const now = current();
    return alive && v.root.isConnected && v.editor.isConnected && (!v.row || v.row.isConnected)
      && originValid() && same(now, expected) && now.root === v.root && now.header === v.header
      && now.row === v.row && now.editor === v.editor;
  }};
  const observer = new MutationObserver(records => {{
    if (!valid() || records.some(r => v.header.contains(r.target) || (v.row && r.target === v.row && r.attributeName === 'class'))) {{
      alive = false; observer.disconnect();
    }}
  }});
  observer.observe(document.body, {{ subtree: true, childList: true, characterData: true, attributes: true, attributeFilter: ['class', 'data-tlg-ext', 'data-params'] }});
  const state = {{ token: expected.token, valid, dispose: () => {{ alive = false; observer.disconnect(); }} }};
  document[Symbol.for('kura.liepin.chatBinding')] = state;
  v.editor[Symbol.for('kura.liepin.chatBinding')] = state;
  v.editor[Symbol.for('deliverdesk.actionGuard')] = () => valid() && !v.editor.disabled && !v.editor.readOnly && !v.editor.value.trim();
  v.button[Symbol.for('deliverdesk.actionGuard')] = valid;
  v.editor.dataset.kuraLiepinChatEditor = expected.token;
  v.button.dataset.kuraLiepinChatJob = expected.token;
  return true;
}}"#
            ),
            options,
        )
        .await?;
    if bound.as_bool() != Some(true) {
        return Err(KuraError::LayoutChanged(
            "核对猎聘会话时联系人或职位发生变化，未继续发送".to_string(),
        ));
    }
    Ok(token)
}

/// Inspect the bound chat on the public detail page without navigating or sending.
pub async fn inspect_chat_job(
    page: &dyn PageHandle,
    header: &LiepinChatHeader,
    token: &str,
) -> Result<(Value, String), KuraError> {
    inspect_bound_chat_job(page, header, token, None).await
}

pub(crate) async fn inspect_bound_chat_job(
    page: &dyn PageHandle,
    header: &LiepinChatHeader,
    token: &str,
    job: Option<&Job>,
) -> Result<(Value, String), KuraError> {
    let popup_res = page
        .evaluate_with_arg(
            &format!(
                r#"token => {{
          const binding = document[Symbol.for('kura.liepin.chatBinding')];
          if (!binding || binding.token !== token || !binding.valid()) return null;
          const data = ({LIEPIN_DETAIL_SCRIPT_JS})(document.body);
          return {{ data, url: location.href }};
        }}"#
            ),
            json!(token),
        )
        .await?;
    if popup_res.is_null() {
        return Err(KuraError::ConversationChanged(
            "猎聘会话核对期间已变化，未继续".into(),
        ));
    }
    let url_raw = popup_res
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("");
    let (_, canon_url) = canonical_job_url(url_raw)?;
    let data = popup_res
        .get("data")
        .cloned()
        .unwrap_or(Value::Null);
    let company = data["company"].as_str().unwrap_or("");
    let live_id = data["company_id"].as_str().unwrap_or("");
    let company_ok = match job {
        Some(job) => {
            company == job.company
                && crate::liepin::chat_company_matches(job, &header.company, live_id)
        }
        None => company == header.company && !company.is_empty(),
    };
    if data.get("title").and_then(Value::as_str) != Some(header.title.as_str())
        || !company_ok
        || data["external"] == true
        || data["identityConflict"] == true
    {
        return Err(KuraError::LayoutChanged(
            "猎聘会话关联职位与公开详情不一致，未继续发送".to_string(),
        ));
    }
    Ok((data, canon_url))
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LiepinWebRow {
    pub token: String,
    #[serde(rename = "contactId")]
    pub contact_id: String,
    pub name: String,
    #[serde(default)]
    pub company: String,
    #[serde(default)]
    pub preview: String,
    #[serde(default, rename = "hasDraft")]
    pub has_draft: bool,
    #[serde(default)]
    pub signature: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DomChatState {
    #[serde(default)]
    pub changed: bool,
    #[serde(default)]
    pub messages: Vec<ConversationMessage>,
    #[serde(default)]
    pub draft: String,
    #[serde(default)]
    pub blocked: bool,
    #[serde(default)]
    pub matching: usize,
    #[serde(default)]
    pub snapshot: String,
    #[serde(default)]
    pub send: bool,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Manages all 3 Liepin reply transports (`hybrid`, `api`, `web`).
#[derive(Default)]
pub struct LiepinReplyState {
    pub bindings: HashMap<String, LiepinChatBinding>,
    pub contacts: HashMap<String, Map<String, Value>>,
    pub last_expected_context: Option<String>,
    pub client: Option<Arc<LiepinChatClient>>,
}

pub async fn ensure_empty_editor(page: &dyn PageHandle) -> Result<(), KuraError> {
    let has_draft = page
        .evaluate(
            r#"(() => [...document.querySelectorAll('.im-ui-chat-input textarea.im-ui-textarea')]
  .some(e => e.getClientRects().length && (e.value || '').trim().length > 0))()"#,
        )
        .await?
        .as_bool()
        .unwrap_or(false);
    if has_draft {
        return Err(KuraError::NeedsAttention(
            "猎聘输入框有未发送草稿，请先处理后再扫描会话".to_string(),
        ));
    }
    Ok(())
}

pub async fn read_dom_chat_state(
    page: &dyn PageHandle,
    binding: &LiepinChatBinding,
    message: &str,
    arm: bool,
) -> Result<DomChatState, KuraError> {
    let val = page
        .evaluate_with_arg(
            &format!(
                r#"expected => {{
  {LIEPIN_DOM_JS}
  const v = view(expected.requireContact), state = v?.editor[Symbol.for('kura.liepin.chatBinding')];
  if (!state || state.token !== expected.token || !state.valid()) return {{ changed: true }};
  const items = messages(v.root), value = v.editor.value;
  const matching = expected.message ? [...v.root.querySelectorAll('.im-ui-message-item-send')].filter(row => deliveredText(row) === expected.message).length : 0;
  const isBlocked = blocked(v.root);
  const sends = [...v.root.querySelectorAll('.im-ui-chat-input button.im-ui-basic-send-btn')]
    .filter(n => shown(n) && !n.disabled && n.getAttribute('aria-disabled') !== 'true' && text(n) === '发送');
  if (expected.arm && sends.length === 1 && !isBlocked) {{
    const before = snapshot(v.root), send = sends[0];
    send.dataset.kuraLiepinReplySend = expected.token;
    send[Symbol.for('deliverdesk.actionGuard')] = () => state.valid() && !blocked(v.root) && snapshot(v.root) === before && v.editor.value === expected.message;
  }}
  return {{
    changed: false,
    messages: items,
    draft: value,
    blocked: isBlocked,
    matching,
    snapshot: snapshot(v.root),
    send: sends.length === 1,
    limit: v.editor.maxLength > 0 ? v.editor.maxLength : null,
  }};
}}"#
            ),
            json!({
                "token": binding.token,
                "requireContact": binding.require_contact,
                "message": message,
                "arm": arm,
            }),
        )
        .await?;
    let state: DomChatState = serde_json::from_value(val)
        .map_err(|_| KuraError::ConversationChanged("猎聘会话状态无法读取".to_string()))?;
    if state.changed {
        return Err(KuraError::ConversationChanged(
            "猎聘当前联系人或职位发生变化，请重新读取；未继续发送".to_string(),
        ));
    }
    Ok(state)
}

pub fn build_web_context(
    state: &DomChatState,
    job: &Job,
    contact_id: &str,
    context_limit: usize,
) -> ConversationData {
    let conv = build_conversation(&state.messages, context_limit);
    let mut can_reply = conv.can_reply;
    let mut reason = conv.reason;
    if state.blocked {
        can_reply = false;
        reason = "猎聘当前会话已无法继续沟通，请在网页处理".to_string();
    } else if !state.draft.trim().is_empty() {
        can_reply = false;
        reason = "猎聘输入框已有草稿，请先在网页处理".to_string();
    }
    ConversationData {
        fingerprint: web_scoped_digest(&job.job_id, contact_id, &conv.fingerprint),
        reply_key: web_scoped_digest(&job.job_id, contact_id, &conv.reply_key),
        messages: conv
            .messages
            .into_iter()
            .map(|m| ChatMessage {
                role: m.role,
                content: m.content,
                supported: m.supported,
                id: m.id,
            })
            .collect(),
        can_reply,
        reason,
        extra: Map::new(),
    }
}

pub fn build_api_context(
    owner_im_id: &str,
    job: &Job,
    messages: &[ConversationMessage],
    context_limit: usize,
) -> ConversationData {
    let conv = build_conversation(messages, context_limit);
    let scope = [owner_im_id, &job.job_id, &job.reply_contact_id];
    ConversationData {
        fingerprint: scoped_digest(&scope, &conv.fingerprint),
        reply_key: scoped_digest(&scope, &conv.reply_key),
        messages: conv
            .messages
            .into_iter()
            .map(|m| ChatMessage {
                role: m.role,
                content: m.content,
                supported: m.supported,
                id: m.id,
            })
            .collect(),
        can_reply: conv.can_reply,
        reason: conv.reason,
        extra: Map::new(),
    }
}

pub async fn open_web_inbox(page: &dyn PageHandle, timeout_secs: u32) -> Result<bool, KuraError> {
    let cur = page.url().await?;
    if cur.is_empty() || cur == "about:blank" {
        page.goto("https://c.liepin.com/").await?;
    }
    let host_ok = Url::parse(&page.url().await?)
        .map(|u| matches!(u.host_str(), Some("www.liepin.com") | Some("c.liepin.com")))
        .unwrap_or(false);
    if !host_ok {
        return Err(KuraError::NeedsAttention(
            "请先在 Kura 求职浏览器打开猎聘并登录".to_string(),
        ));
    }
    ensure_empty_editor(page).await?;

    let deadline = Instant::now() + Duration::from_secs(timeout_secs as u64);
    let surface = loop {
        let s = page
            .evaluate(
                r#"(() => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden');
  const roots = [...document.querySelectorAll('#im-basic-contact')].filter(vis);
  const entries = [...document.querySelectorAll('.im-ui-basic-entry-c')].filter(vis);
  if (roots.length > 1) return { error: '猎聘我的沟通窗口不唯一' };
  if (entries.length > 1) return { error: '猎聘我的沟通入口不唯一' };
  const entry = entries[0];
  return {
    root: roots.length === 1,
    entry: entries.length === 1,
    x: entry ? entry.getBoundingClientRect().left + entry.getBoundingClientRect().width / 2 : 0,
    y: entry ? entry.getBoundingClientRect().top + entry.getBoundingClientRect().height / 2 : 0,
  };
})()"#,
            )
            .await?;
        if let Some(err) = s.get("error").and_then(Value::as_str) {
            return Err(KuraError::LayoutChanged(err.to_string()));
        }
        if s.get("root").and_then(Value::as_bool) == Some(true)
            || s.get("entry").and_then(Value::as_bool) == Some(true)
        {
            break s;
        }
        if Instant::now() >= deadline {
            return Err(KuraError::LayoutChanged(
                "猎聘我的沟通入口尚未加载，请在求职浏览器打开“我的沟通”".to_string(),
            ));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    };

    if surface.get("root").and_then(Value::as_bool) != Some(true) {
        let x = surface.get("x").and_then(Value::as_f64).unwrap_or(0.0);
        let y = surface.get("y").and_then(Value::as_f64).unwrap_or(0.0);
        page.click(x, y, MouseButton::Left).await?;
    }

    let deadline = Instant::now() + Duration::from_secs(timeout_secs as u64);
    loop {
        let st = page
            .evaluate(
                r#"(() => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden');
  const root = [...document.querySelectorAll('#im-basic-contact')].find(vis);
  if (!root) return 'pending';
  const lists = [...root.querySelectorAll('.im-ui-contacts-wrap')].filter(vis);
  if (lists.length !== 1) return 'pending';
  if (lists[0].classList.contains('im-ui-list-loading')) return 'pending';
  if (lists[0].querySelectorAll('.im-ui-contact-list-item').length) {
    const scroll = lists[0].querySelector('[data-overlayscrollbars-viewport], .os-viewport');
    if (scroll) { scroll.scrollTop = 0; return 'ready'; }
    return 'pending';
  }
  return /暂无(?:会话|消息|沟通|联系人)/.test(root.innerText || '') ? 'empty' : 'pending';
})()"#,
            )
            .await?;
        match st.as_str() {
            Some("ready") => return Ok(true),
            Some("empty") => return Ok(false),
            _ => {}
        }
        if Instant::now() >= deadline {
            return Err(KuraError::LayoutChanged(
                "猎聘会话列表尚未加载，请在求职浏览器打开“我的沟通”".to_string(),
            ));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

pub async fn scan_web_inbox(
    page: &dyn PageHandle,
    config: &Config,
    limit: usize,
) -> Result<Vec<InboxEntry>, KuraError> {
    if !open_web_inbox(page, config.browser.timeout_seconds).await? {
        return Ok(Vec::new());
    }
    let script = format!(
        "(() => ({})([...document.querySelectorAll('#im-basic-contact .im-ui-contact-list-item')]))()",
        liepin_rows_script()
    );
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    for _ in 0..100 {
        let val = page.evaluate(&script).await?;
        let rows: Vec<LiepinWebRow> = serde_json::from_value(val).unwrap_or_default();
        for row in rows {
            if !seen.insert(row.contact_id.clone()) {
                continue;
            }
            let mut extra = Map::new();
            extra.insert("token".into(), Value::String(row.token));
            extra.insert("hasDraft".into(), Value::Bool(row.has_draft));
            extra.insert("signature".into(), Value::String(row.signature));
            entries.push(InboxEntry {
                job_id: String::new(),
                contact_id: row.contact_id,
                title: String::new(),
                company: row.company,
                recruiter: row.name,
                preview: row.preview,
                unread: false,
                job: None,
                extra,
            });
            if entries.len() >= limit {
                return Ok(entries);
            }
        }
        let next = page
            .evaluate(
                r#"(() => {
  const s = document.querySelector('#im-basic-contact [data-overlayscrollbars-viewport], #im-basic-contact .os-viewport');
  if (!s) return 'done';
  const before = [s.scrollTop, s.scrollHeight, s.clientHeight];
  const footer = document.querySelector('#im-basic-contact .im-ui-max-contacts');
  if (footer && footer.getClientRects().length && (footer.innerText || '').trim()) return 'done';
  s.scrollBy(0, Math.max(200, s.clientHeight * 0.8));
  return before[0] + before[2] >= before[1] - 2 ? 'done' : 'more';
})()"#,
            )
            .await?;
        if next.as_str() != Some("more") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    Ok(entries)
}

pub async fn scan_api_inbox(
    client: &LiepinChatClient,
    state: &Mutex<LiepinReplyState>,
    limit: usize,
) -> Result<Vec<InboxEntry>, KuraError> {
    if client.identity().is_none() {
        client.initialize().await.map_err(map_api_error)?;
    }
    let mut entries = Vec::new();
    let mut cursor = String::new();
    let mut page_num = 0u64;
    let mut seen_cursors = HashSet::new();
    while entries.len() < limit && page_num < 100 {
        let batch = client
            .contacts(&cursor, page_num, 30)
            .await
            .map_err(map_api_error)?;
        for row in &batch.items {
            let cid = wire_id_opt(row.get("oppositeImId"));
            if cid.is_empty() {
                return Err(KuraError::LayoutChanged("猎聘联系人列表缺少对方标识".to_string()));
            }
            state.lock().unwrap().contacts.insert(cid.clone(), row.clone());
            let mut extra = Map::new();
            extra.insert(
                "hasDraft".into(),
                Value::Bool(row.get("draft").and_then(Value::as_bool).unwrap_or(false)),
            );
            extra.insert(
                "oppositeUserId".into(),
                Value::String(wire_id_opt(row.get("oppositeUserId"))),
            );
            extra.insert(
                "oppositeImUserType".into(),
                Value::String(wire_id_opt(row.get("oppositeImUserType"))),
            );
            entries.push(InboxEntry {
                job_id: String::new(),
                contact_id: cid,
                title: String::new(),
                company: row
                    .get("companyName")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                recruiter: row
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("猎聘联系人")
                    .to_string(),
                preview: String::new(),
                unread: false,
                job: None,
                extra,
            });
            if entries.len() >= limit {
                return Ok(entries);
            }
        }
        if !batch.has_more {
            break;
        }
        if batch.next_sort_value.is_empty() || !seen_cursors.insert(batch.next_sort_value.clone()) {
            return Err(KuraError::LayoutChanged("猎聘联系人分页未安全推进".to_string()));
        }
        cursor = batch.next_sort_value;
        page_num += 1;
    }
    Ok(entries)
}

/// Dispatch `send_custom` across the configured Liepin transport (`hybrid`, `api`, `web`).
pub async fn send_reply_by_transport(
    page: &dyn PageHandle,
    reply_state: &Mutex<LiepinReplyState>,
    job: &Job,
    message: &str,
    config: &Config,
    client_opt: Option<Arc<LiepinChatClient>>,
) -> Result<SendResult, KuraError> {
    let transport = config.auto_reply.liepin_transport;
    let expected_context = reply_state.lock().unwrap().last_expected_context.clone();
    let binding = reply_state
        .lock()
        .unwrap()
        .bindings
        .get(page.id())
        .cloned()
        .ok_or_else(|| KuraError::ConversationChanged("猎聘会话尚未核对，请重新读取对话".into()))?;

    if binding.job_id != job.job_id || binding.contact_id != job.reply_contact_id {
        return Err(KuraError::ConversationChanged(
            "猎聘会话尚未核对，请重新读取对话".to_string(),
        ));
    }

    match transport {
        LiepinTransport::Web => {
            send_web_dom_reply(page, &binding, job, message, expected_context.as_deref(), config)
                .await
        }
        LiepinTransport::Hybrid | LiepinTransport::Api => {
            let Some(client) = client_opt else {
                return Err(KuraError::NeedsAttention(
                    "猎聘 API 客户端未就绪，请切换到网页模式".to_string(),
                ));
            };
            let owner = if let Some(id) = client.identity() {
                id.im_id
            } else {
                client.initialize().await.map_err(map_api_error)?.im_id
            };
            if binding.api_owner.as_deref().unwrap_or(&owner) != owner {
                return Err(KuraError::ConversationChanged(
                    "猎聘登录账号已变化，请重新读取会话".to_string(),
                ));
            }
            let info = client
                .job_preview(&job.reply_contact_id)
                .await
                .map_err(map_api_error)?;
            let preview_kind = wire_id_opt(info.get("jobKind"));
            let preview_id = wire_id_opt(info.get("jobId"));
            let preview_job_id = format!("liepin:{preview_kind}:{preview_id}");
            let preview_title = info
                .get("jobTitle")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let preview_company = info
                .get("jobCompany")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if preview_job_id != job.job_id
                || preview_title != job.title
                || preview_company != job.company
            {
                return Err(KuraError::ConversationChanged(
                    "猎聘接口关联的职位与当前会话不一致".to_string(),
                ));
            }
            let hist = client
                .history(&job.reply_contact_id, "", 50)
                .await
                .map_err(map_api_error)?;
            let api_msgs = history_messages(&hist.items, &job.reply_contact_id)?;
            let dom_state = read_dom_chat_state(page, &binding, message, false).await?;
            let api_ctx = build_api_context(&owner, job, &api_msgs, config.llm.context_messages as usize);
            if dom_state.blocked || !dom_state.draft.trim().is_empty() {
                return Err(KuraError::ConversationChanged(
                    "猎聘会话受限或输入框有草稿，请在网页处理".to_string(),
                ));
            }
            if !api_ctx.can_reply || !same_visible_turn(&api_msgs, &dom_state.messages) {
                return Err(KuraError::ConversationChanged(
                    "猎聘网页和接口的最新消息尚未同步，请稍后重新读取".to_string(),
                ));
            }
            if let Some(ref exp) = expected_context {
                if &api_ctx.fingerprint != exp {
                    return Err(KuraError::ConversationChanged(
                        "猎聘接口上下文已变化，请重新读取后发送".to_string(),
                    ));
                }
            }
            if transport == LiepinTransport::Hybrid {
                let web_fp = build_web_context(
                    &dom_state,
                    job,
                    &job.reply_contact_id,
                    config.llm.context_messages as usize,
                )
                .fingerprint;
                return send_web_dom_reply(page, &binding, job, message, Some(&web_fp), config)
                    .await;
            }
            // Pure API send with DOM one-shot sendGuard + server `msgId` verification.
            let contact = reply_state
                .lock()
                .unwrap()
                .contacts
                .get(&job.reply_contact_id)
                .cloned()
                .ok_or_else(|| {
                    KuraError::ConversationChanged("猎聘当前账号的联系人列表中没有该会话".into())
                })?;
            let opp_uid = wire_id_opt(contact.get("oppositeUserId"));
            let opp_type = wire_id_opt(contact.get("oppositeImUserType"));
            if opp_uid.is_empty() || opp_type.is_empty() {
                return Err(KuraError::ConversationChanged(
                    "猎聘接口缺少完整的收件人标识，请在网页核对".to_string(),
                ));
            }
            if let Some(limit) = dom_state.limit {
                if utf16_len(message) > limit {
                    return Err(KuraError::ConversationChanged(
                        "回复超过猎聘输入框当前字数限制".to_string(),
                    ));
                }
            }
            let peer = Peer::new(&job.reply_contact_id, &opp_uid, &opp_type)
                .map_err(map_api_error)?;
            let guard_tok = Uuid::new_v4().simple().to_string();
            let armed = page
                .evaluate_with_arg(
                    &format!(
                        r#"x => {{
  {LIEPIN_DOM_JS}
  const v = view(x.requireContact), b = v?.editor[Symbol.for('kura.liepin.chatBinding')];
  const valid = () => b?.token === x.binding && b.valid() && v.id === x.contact
    && !blocked(v.root) && !v.editor.value && snapshot(v.root) === x.snapshot;
  if (!valid()) return false;
  document[Symbol.for('kura.liepin.chat.api.sendGuard')] = {{
    token: x.token,
    valid: fields => valid() && fields.oppositeImId === x.contact && JSON.parse(fields.payload).bodies[0].msg === x.text,
  }};
  return true;
}}"#
                    ),
                    json!({
                        "token": guard_tok,
                        "binding": binding.token,
                        "requireContact": binding.require_contact,
                        "contact": peer.im_id,
                        "snapshot": dom_state.snapshot,
                        "text": message,
                    }),
                )
                .await?;
            if armed.as_bool() != Some(true) {
                return Err(KuraError::ConversationChanged(
                    "猎聘联系人、草稿或消息在提交前变化".to_string(),
                ));
            }
            let prepared = client.prepare_text(&peer, message).map_err(map_api_error)?;
            client.set_send_guard(Some(guard_tok));
            let res = client.send_text(&prepared).await;
            client.set_send_guard(None);
            let sent = res.map_err(map_api_error)?;
            if !sent.dispatched {
                return Err(KuraError::ConversationChanged(
                    "猎聘账号、会话或草稿在派发前已变化；未提交回复".to_string(),
                ));
            }
            if sent.status != ApiSendStatus::Success {
                return Ok(SendResult::new(
                    SendStatus::Unknown,
                    "猎聘接口提交结果未确认，请到网站核对；不会自动重发",
                    None,
                ));
            }
            let mid = sent
                .data
                .as_ref()
                .and_then(Value::as_object)
                .map(|d| wire_id_opt(d.get("msgId")))
                .unwrap_or_default();
            let existing_ids: HashSet<String> = api_msgs.iter().map(|m| m.id.clone()).collect();
            if !mid.is_empty() && !mid.starts_with("LP_WEBIM_") && !existing_ids.contains(&mid) {
                let deadline =
                    Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
                while Instant::now() < deadline {
                    if read_dom_chat_state(page, &binding, message, false)
                        .await
                        .is_err()
                    {
                        break;
                    }
                    let Ok(after_info) = client.job_preview(&job.reply_contact_id).await else {
                        break;
                    };
                    let after_jid = format!(
                        "liepin:{}:{}",
                        wire_id_opt(after_info.get("jobKind")),
                        wire_id_opt(after_info.get("jobId"))
                    );
                    if after_jid != job.job_id
                        || after_info.get("jobTitle").and_then(Value::as_str).map(str::trim)
                            != Some(job.title.as_str())
                        || after_info.get("jobCompany").and_then(Value::as_str).map(str::trim)
                            != Some(job.company.as_str())
                    {
                        break;
                    }
                    let Ok(after_hist) = client.history(&job.reply_contact_id, "", 50).await else {
                        break;
                    };
                    let Ok(found) = history_messages(&after_hist.items, &job.reply_contact_id)
                    else {
                        break;
                    };
                    if found.iter().any(|m| {
                        m.id == mid
                            && m.role == "assistant"
                            && m.supported
                            && m.content == message
                    }) {
                        return Ok(SendResult::new(
                            SendStatus::Sent,
                            "猎聘同会话服务器消息 ID 与完整回复正文已核对",
                            Some(message.to_string()),
                        ));
                    }
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
            }
            Ok(SendResult::new(
                SendStatus::Unknown,
                "猎聘接口已受理，尚未核对同会话服务器消息；不会自动重发",
                None,
            ))
        }
    }
}

async fn send_web_dom_reply(
    page: &dyn PageHandle,
    binding: &LiepinChatBinding,
    job: &Job,
    message: &str,
    expected_context: Option<&str>,
    config: &Config,
) -> Result<SendResult, KuraError> {
    let state = read_dom_chat_state(page, binding, message, false).await?;
    let current = build_web_context(
        &state,
        job,
        &binding.contact_id,
        config.llm.context_messages as usize,
    );
    if !state.draft.trim().is_empty() {
        return Err(KuraError::ConversationChanged(
            "猎聘网页已有草稿，未覆盖或发送".to_string(),
        ));
    }
    if let Some(exp) = expected_context {
        if !current.can_reply || current.fingerprint != exp {
            return Err(KuraError::ConversationChanged(
                "猎聘会话出现新消息或已不适合回复，请重新读取".to_string(),
            ));
        }
    } else if !current.can_reply {
        return Err(KuraError::ConversationChanged(
            "猎聘会话已不适合回复，请重新读取".to_string(),
        ));
    }
    if let Some(limit) = state.limit {
        if utf16_len(message) > limit {
            return Err(KuraError::ConversationChanged(
                "回复超过猎聘输入框的字数限制，请缩短后重新生成".to_string(),
            ));
        }
    }

    let focused = page
        .evaluate_with_arg(
            r#"tok => {
  const ed = document.querySelector(`[data-kura-liepin-chat-editor="${tok}"]`);
  if (!ed) return false;
  ed.focus();
  return true;
}"#,
            json!(binding.token),
        )
        .await?;
    if focused.as_bool() != Some(true) {
        return Err(KuraError::ConversationChanged(
            "猎聘输入框已变化，未发送".to_string(),
        ));
    }
    page.insert_text(message).await?;

    let ready = read_dom_chat_state(page, binding, message, true).await?;
    let ready_ctx = build_web_context(
        &ready,
        job,
        &binding.contact_id,
        config.llm.context_messages as usize,
    );
    if ready.draft != message || !ready.send || ready.blocked {
        return Err(KuraError::ConversationChanged(
            "猎聘会话或回复草稿发生变化，已保留草稿，未点击发送".to_string(),
        ));
    }
    if let Some(exp) = expected_context {
        if ready_ctx.fingerprint != exp || ready.snapshot != state.snapshot {
            return Err(KuraError::ConversationChanged(
                "猎聘会话或回复草稿发生变化，已保留草稿，未点击发送".to_string(),
            ));
        }
    }

    let btn_pt = page
        .evaluate_with_arg(
            r#"tok => {
  const b = document.querySelector(`[data-kura-liepin-reply-send="${tok}"]`);
  if (!b) return null;
  const r = b.getBoundingClientRect();
  b.setAttribute('data-kura-target', tok + '-send'); b[Symbol.for('deliverdesk.clickTarget')] = tok + '-send';
  return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
}"#,
            json!(binding.token),
        )
        .await?;
    let (Some(sx), Some(sy)) = (
        btn_pt.get("x").and_then(Value::as_f64),
        btn_pt.get("y").and_then(Value::as_f64),
    ) else {
        return Err(KuraError::ConversationChanged(
            "猎聘发送按钮未找到，已保留草稿".to_string(),
        ));
    };
    if let Err(e) = page
        .click_guarded(&format!("{}-send", binding.token), sx, sy)
        .await
    {
        if e.is_not_dispatched() {
            return Err(KuraError::ConversationChanged(
                "猎聘发送前目标变化或按钮被遮挡，未点击发送".to_string(),
            ));
        }
        return Err(e);
    }

    let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
    while Instant::now() < deadline {
        let after = match read_dom_chat_state(page, binding, message, false).await {
            Ok(s) => s,
            Err(_) => {
                // Click already happened: switching chats cannot prove non-delivery.
                return Ok(SendResult::new(
                    SendStatus::Unknown,
                    "提交后猎聘会话发生变化，请在网页核对；不会自动重发",
                    None,
                ));
            }
        };
        if after.draft.is_empty() && after.matching > state.matching {
            return Ok(SendResult::new(
                SendStatus::Sent,
                "猎聘同一会话中的完整回复已出现送达/已读回执",
                Some(message.to_string()),
            ));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    Ok(SendResult::new(
        SendStatus::Unknown,
        "猎聘回复回执尚未确认，请在网页核对；不会自动重发",
        None,
    ))
}
