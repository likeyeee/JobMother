//! Walk BOSS's rendered inbox, then verify each conversation's public job popup.
//! Ported from `src/boss_cli/inbox.py`.

use crate::js_scripts::BOSS_INBOX_ROWS_JS;
use kura_types::config::Config;
use kura_types::error::KuraError;
use kura_types::models::Job;
use kura_types::platforms::Platform;
use kura_types::traits::{MouseButton, PageHandle};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use url::Url;

pub const BOSS_JOBS_URL: &str = "https://www.zhipin.com/web/geek/jobs";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BossInboxRow {
    pub token: String,
    pub name: String,
    pub company: String,
    #[serde(default)]
    pub preview: String,
    #[serde(default, rename = "hasDraft")]
    pub has_draft: bool,
    #[serde(default)]
    pub unread: bool,
    #[serde(default)]
    pub signature: String,
}

pub struct BossInboxReader {
    pub inbox_root: String,
    pub inbox_list: String,
    pub inbox_rows: String,
    pub inbox_name: String,
    pub inbox_company: String,
    pub inbox_position: String,
    pub chat_editor: String,
    pub timeout_secs: u32,
    pub list_ready: bool,
}

impl BossInboxReader {
    pub fn from_config(config: &Config) -> Self {
        let sel = |k: &str, default: &str| {
            config
                .selectors
                .get(k)
                .cloned()
                .unwrap_or_else(|| default.to_string())
        };
        Self {
            inbox_root: sel("inbox_root", ".chat-user"),
            inbox_list: sel("inbox_list", ".chat-user .user-list-content"),
            inbox_rows: sel("inbox_rows", ".chat-user .user-list .friend-content:not(.drawer)"),
            inbox_name: sel("inbox_name", ".user-info .base-info .name-text"),
            inbox_company: sel("inbox_company", ".user-info .base-info > span:not(.base-title)"),
            inbox_position: sel("inbox_position", ".chat-position-content .position-name"),
            chat_editor: sel(
                "chat_editor",
                r#"#chat-input, .input-area[contenteditable="true"], textarea.input-area, [contenteditable="true"][role="textbox"], textarea[placeholder*="消息"], [contenteditable="true"]"#,
            ),
            timeout_secs: config.browser.timeout_seconds,
            list_ready: false,
        }
    }

    pub async fn ensure_empty_editor(&self, page: &dyn PageHandle) -> Result<(), KuraError> {
        let val = page
            .evaluate_with_arg(
                r#"sel => {
  for (const e of document.querySelectorAll(sel)) {
    if (!e.getClientRects().length || getComputedStyle(e).display === 'none' || getComputedStyle(e).visibility === 'hidden') continue;
    const value = e.getAttribute('contenteditable') === 'true' ? (e.innerText || '') : (e.value || '');
    if (value.trim()) return { hasDraft: true };
  }
  return { hasDraft: false };
}"#,
                json!(self.chat_editor),
            )
            .await?;
        if val.get("hasDraft").and_then(Value::as_bool) == Some(true) {
            return Err(KuraError::NeedsAttention(
                "浏览器输入框有未发送草稿，请先处理后再开启自动回复".to_string(),
            ));
        }
        Ok(())
    }

    pub async fn open(&mut self, page: &dyn PageHandle) -> Result<(), KuraError> {
        let cur_url = page.url().await?;
        let parsed = Url::parse(&cur_url).ok();
        let on_chat = parsed
            .as_ref()
            .map(|u| u.host_str() == Some("www.zhipin.com") && u.path() == "/web/geek/chat")
            .unwrap_or(false);

        if !on_chat {
            if cur_url.is_empty() || cur_url == "about:blank" {
                page.goto(BOSS_JOBS_URL).await?;
            } else {
                self.ensure_empty_editor(page).await?;
            }
            let deadline = Instant::now() + Duration::from_secs(self.timeout_secs as u64);
            loop {
                let links = page
                    .evaluate(
                        r#"(() => {
  return [...document.querySelectorAll('a[href*="/web/geek/chat"]')]
    .filter(e => e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden')
    .map(e => e.href);
})()"#,
                    )
                    .await?;
                let mut destinations = HashSet::new();
                if let Some(arr) = links.as_array() {
                    for lv in arr {
                        if let Some(href) = lv.as_str() {
                            if let Ok(u) = Url::parse(href) {
                                if u.scheme() == "https"
                                    && u.host_str() == Some("www.zhipin.com")
                                    && u.path() == "/web/geek/chat"
                                {
                                    destinations.insert("https://www.zhipin.com/web/geek/chat".to_string());
                                }
                            }
                        }
                    }
                }
                if destinations.len() == 1 {
                    let target = destinations.into_iter().next().unwrap();
                    page.goto(&target).await?;
                    break;
                }
                if Instant::now() >= deadline {
                    return Err(KuraError::LayoutChanged(
                        "无法确认网站的唯一消息入口，请先在浏览器打开消息页".to_string(),
                    ));
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }

        self.ensure_empty_editor(page).await?;
        let deadline = Instant::now() + Duration::from_secs(self.timeout_secs as u64);
        loop {
            let ready = page
                .evaluate_with_arg(
                    r#"sel => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  const roots = [...document.querySelectorAll(sel.root)];
  if (roots.length !== 1 || !vis(roots[0])) return { ready: false };
  const labels = [...roots[0].querySelectorAll('.label-list .label-name')]
    .filter(e => vis(e) && (e.innerText || '').trim() === '全部');
  if (labels.length !== 1) return { ready: false };
  const search = roots[0].querySelector('input[placeholder*="联系人"]');
  if (search && search.value.trim()) {
    search.value = '';
    search.dispatchEvent(new Event('input', { bubbles: true }));
  }
  const selected = labels[0].parentElement?.classList.contains('selected') || false;
  const r = labels[0].getBoundingClientRect();
  return { ready: true, selected, x: r.left + r.width / 2, y: r.top + r.height / 2 };
}"#,
                    json!({ "root": self.inbox_root }),
                )
                .await?;
            if ready.get("ready").and_then(Value::as_bool) == Some(true) {
                if ready.get("selected").and_then(Value::as_bool) != Some(true) {
                    let x = ready.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                    let y = ready.get("y").and_then(Value::as_f64).unwrap_or(0.0);
                    page.click(x, y, MouseButton::Left).await?;
                }
                break;
            }
            if Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged(
                    "会话列表区域尚未加载或结构已变化，请查看浏览器；未自动发送".to_string(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        let deadline = Instant::now() + Duration::from_secs(self.timeout_secs as u64);
        loop {
            let status = page
                .evaluate_with_arg(
                    r#"sel => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  const lists = [...document.querySelectorAll(sel.list)];
  if (lists.length === 1 && vis(lists[0])) {
    const rows = document.querySelectorAll(sel.rows).length;
    const footer = lists[0].querySelector('.boss-list-footer .finished');
    const finished = !!footer && (footer.innerText || '').includes('没有更多');
    if (rows > 0 || finished) { lists[0].scrollTop = 0; return { status: 'ready' }; }
  }
  const root = document.querySelector(sel.root);
  const text = root ? (root.innerText || '') : '';
  if (/暂无(?:消息|沟通|联系人)|当前没有/.test(text)) return { status: 'empty' };
  return { status: 'pending' };
}"#,
                    json!({
                        "root": self.inbox_root,
                        "list": self.inbox_list,
                        "rows": self.inbox_rows,
                    }),
                )
                .await?;
            match status.get("status").and_then(Value::as_str) {
                Some("ready") => {
                    self.list_ready = true;
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    return Ok(());
                }
                Some("empty") => {
                    self.list_ready = false;
                    return Ok(());
                }
                _ => {}
            }
            if Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged(
                    "会话列表尚未加载或结构已变化，请查看浏览器；未自动发送".to_string(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    pub async fn rows(&self, page: &dyn PageHandle) -> Result<Vec<BossInboxRow>, KuraError> {
        if !self.list_ready {
            return Ok(Vec::new());
        }
        let val = page
            .evaluate_with_arg(
                &format!(
                    "sel => ({BOSS_INBOX_ROWS_JS})([...document.querySelectorAll(sel)])"
                ),
                json!(self.inbox_rows),
            )
            .await?;
        let rows: Vec<BossInboxRow> = serde_json::from_value(val).unwrap_or_default();
        Ok(rows)
    }

    pub async fn next_page(&self, page: &dyn PageHandle) -> Result<bool, KuraError> {
        if !self.list_ready {
            return Ok(false);
        }
        let state = page
            .evaluate_with_arg(
                r#"sel => {
  const el = document.querySelector(sel);
  if (!el) return { done: true };
  const footer = el.querySelector('.boss-list-footer .finished');
  const finished = !!footer && (footer.innerText || '').includes('没有更多');
  if (el.scrollTop + el.clientHeight >= el.scrollHeight - 3 && finished) return { done: true };
  el.scrollBy(0, Math.max(200, el.clientHeight * 0.8));
  return { done: false };
}"#,
                json!(self.inbox_list),
            )
            .await?;
        if state.get("done").and_then(Value::as_bool) == Some(true) {
            return Ok(false);
        }
        tokio::time::sleep(Duration::from_millis(350)).await;
        Ok(true)
    }

    /// Verify and select a single inbox row, returning the preliminary `Job` identity
    /// for subsequent `chat_scope_via_job_popup(..., discover=true)` verification.
    pub async fn select_row(
        &self,
        page: &dyn PageHandle,
        entry: &BossInboxRow,
    ) -> Result<Job, KuraError> {
        static TOKEN_RE: OnceLock<Regex> = OnceLock::new();
        static PREFIX_RE: OnceLock<Regex> = OnceLock::new();
        static ELLIPSIS_RE: OnceLock<Regex> = OnceLock::new();

        self.ensure_empty_editor(page).await?;
        let token_re = TOKEN_RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9-]+$").unwrap());
        if !token_re.is_match(&entry.token) {
            return Err(KuraError::LayoutChanged("会话条目标记无效".to_string()));
        }
        if entry.has_draft {
            return Err(KuraError::LayoutChanged(
                "此会话已有网页草稿，保留给本人处理".to_string(),
            ));
        }

        let check = page
            .evaluate_with_arg(
                &format!(
                    r#"args => {{
  const rows = ({BOSS_INBOX_ROWS_JS})([...document.querySelectorAll('[data-deliverdesk-inbox-id="' + args.token + '"]')]);
  if (rows.length !== 1 || rows[0].signature !== args.signature) return {{ ok: false }};
  const el = document.querySelector('[data-deliverdesk-inbox-id="' + args.token + '"]');
  const r = el.getBoundingClientRect();
  return {{ ok: true, x: r.left + r.width / 2, y: r.top + r.height / 2 }};
}}"#
                ),
                json!({ "token": entry.token, "signature": entry.signature }),
            )
            .await?;
        if check.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(KuraError::LayoutChanged(
                "会话列表已更新，下次检查将重新定位".to_string(),
            ));
        }
        let x = check.get("x").and_then(Value::as_f64).unwrap_or(0.0);
        let y = check.get("y").and_then(Value::as_f64).unwrap_or(0.0);
        page.click(x, y, MouseButton::Left).await?;

        let deadline = Instant::now() + Duration::from_secs(self.timeout_secs as u64);
        let (company_text, position_text) = loop {
            let header = page
                .evaluate_with_arg(
                    r#"args => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden');
  const row = document.querySelector('[data-deliverdesk-inbox-id="' + args.token + '"]');
  const selected = !!row && row.classList.contains('selected');
  const names = [...document.querySelectorAll(args.nameSel)].filter(vis);
  const companies = [...document.querySelectorAll(args.companySel)].filter(vis);
  const positions = [...document.querySelectorAll(args.posSel)].filter(vis);
  if (selected && names.length === 1 && companies.length === 1 && positions.length === 1) {
    return {
      ok: true,
      name: (names[0].innerText || '').trim(),
      company: (companies[0].innerText || '').trim(),
      position: (positions[0].innerText || '').trim(),
    };
  }
  return { ok: false };
}"#,
                    json!({
                        "token": entry.token,
                        "nameSel": self.inbox_name,
                        "companySel": self.inbox_company,
                        "posSel": self.inbox_position,
                    }),
                )
                .await?;
            if header.get("ok").and_then(Value::as_bool) == Some(true) {
                let name = header.get("name").and_then(Value::as_str).unwrap_or("");
                let company = header.get("company").and_then(Value::as_str).unwrap_or("");
                let position = header.get("position").and_then(Value::as_str).unwrap_or("");
                if name == entry.name && !company.is_empty() && !position.is_empty() {
                    break (company.to_string(), position.to_string());
                }
            }
            if Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged(
                    "联系人、公司或职位信息尚未加载完整或与所选会话不一致，未自动回复".to_string(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        };

        let prefix_re = PREFIX_RE.get_or_init(|| Regex::new(r"^(?:兼职|全职|实习)[·•\s]+").unwrap());
        let ellipsis_re = ELLIPSIS_RE.get_or_init(|| Regex::new(r"(?:\.{3}|…)+$").unwrap());

        let title = prefix_re.replace(&position_text, "").trim().to_string();
        if title.is_empty() || company_text.is_empty() {
            return Err(KuraError::LayoutChanged(
                "联系人缺少可核对的公司或职位，未自动回复".to_string(),
            ));
        }

        let listed_company = ellipsis_re.replace(&entry.company, "").trim().to_string();
        let abbreviated = listed_company != entry.company;
        let same_company = if abbreviated {
            company_text.starts_with(&listed_company)
        } else {
            company_text == listed_company
        };
        if listed_company.is_empty() || !same_company {
            return Err(KuraError::LayoutChanged(
                "聊天页公司与选中条目不一致，未自动回复".to_string(),
            ));
        }

        let mut job = Job::new("", title, company_text, "");
        job.platform = Platform::Boss;
        job.recruiter = entry.name.clone();
        job.contacted = true;
        Ok(job)
    }
}
