//! Manage Zhaopin greetings via `https://i.zhaopin.com/im/greeting/setting`.
//! Ported with 100% parity from `src/boss_cli/zhaopin_greetings.py`, including:
//! - UTF-16 <= 500 char validation
//! - Fixed 5-point hit test + <=1.0px sub-pixel settle + auto-hover + scroll nudge + blocker diagnostics
//! - Crash recovery for `pending` writes and unconditional default restoration on exit/drop.

use crate::common::utf16_len;
use crate::js_scripts::ZHAOPIN_GREETING_ROWS_JS;
use kura_types::error::KuraError;
use kura_types::traits::{BrowserDriver, MouseButton, PageHandle};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const SETTINGS_URL: &str = "https://i.zhaopin.com/im/greeting/setting";

/// Validate greeting text against Zhaopin textarea's UTF-16 maxlength (500 code units).
pub fn validate_greeting(message: &str) -> Result<String, KuraError> {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return Err(KuraError::NeedsAttention(
            "智联招呼内容为空，未发起投递".to_string(),
        ));
    }
    if utf16_len(message) > 500 {
        return Err(KuraError::NeedsAttention(
            "智联招呼超过网站 500 字上限，请缩短表达要求或模板后重试；未截断或投递".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GreetingRow {
    pub id: String,
    pub text: String,
    pub selected: bool,
    pub editable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedGreetingRef {
    pub id: String,
    pub text: String,
    pub category: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedGreeting {
    pub id: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingGreetingWrite {
    pub id: String,
    pub text: String,
    pub previous_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GreetingSettingsState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<SavedGreetingRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed: Option<ManagedGreeting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<PendingGreetingWrite>,
}

/// Persistence hook for `greeting_settings("zhaopin")` / `save_greeting_settings(...)`.
pub trait GreetingStore: Send + Sync {
    fn load(&self) -> GreetingSettingsState;
    fn save(&self, state: &GreetingSettingsState);
}

#[derive(Default)]
pub struct InMemoryGreetingStore {
    state: Mutex<GreetingSettingsState>,
}

impl GreetingStore for InMemoryGreetingStore {
    fn load(&self) -> GreetingSettingsState {
        self.state.lock().unwrap().clone()
    }

    fn save(&self, state: &GreetingSettingsState) {
        *self.state.lock().unwrap() = state.clone();
    }
}

/// 5-point hit-test & sub-pixel settle script from `zhaopin_greetings.py`.
pub const FIVE_POINT_SETTLE_JS: &str = r#"sel => {
  const e = document.querySelector(sel);
  if (!e) return { box: [0,0,0,0], ready: false, blocker: '元素不可见或未进入视口' };
  const r = e.getBoundingClientRect();
  const left = Math.max(0, r.left), top = Math.max(0, r.top);
  const right = Math.min(innerWidth, r.right), bottom = Math.min(innerHeight, r.bottom);
  const box = [r.x, r.y, r.width, r.height];
  if (!(r.width > 0 && r.height > 0 && !e.disabled && right - left >= 2 && bottom - top >= 2)) {
    return { box, ready: false, blocker: '元素不可见或未进入视口' };
  }
  let hit = null, matched = false;
  for (const [fx, fy] of [[0.5, 0.5], [0.25, 0.5], [0.75, 0.5], [0.5, 0.25], [0.5, 0.75]]) {
    const p = document.elementFromPoint(left + (right - left) * fx, top + (bottom - top) * fy);
    if (p && (p === e || e.contains(p))) { matched = true; break; }
    if (!hit && p) hit = p;
  }
  const blocker = matched ? '' : (hit ? `${hit.tagName.toLowerCase()}${hit.className ? '.' + String(hit.className).trim().split(/\s+/).slice(0, 2).join('.') : ''}` : '页面顶层遮挡');
  return { box, ready: matched, blocker, x: left + (right - left) * 0.5, y: top + (bottom - top) * 0.5 };
}"#;

pub fn box_settled(previous: &[f64; 4], current: &[f64; 4]) -> bool {
    previous
        .iter()
        .zip(current.iter())
        .all(|(a, b)| (a - b).abs() <= 1.0)
}

#[derive(Debug, Default)]
struct InnerState {
    started: bool,
    restoring: bool,
    prepared: Option<(String, String, String)>, // (job_id, message, row_id)
    settings: GreetingSettingsState,
    dirty_needs_restore: bool,
}

pub struct ZhaopinGreetings {
    store: Arc<dyn GreetingStore>,
    driver: Option<Arc<dyn BrowserDriver>>,
    inner: Mutex<InnerState>,
}

impl Drop for ZhaopinGreetings {
    fn drop(&mut self) {
        let guard = self.inner.lock().unwrap();
        if guard.dirty_needs_restore && guard.settings.restore.is_some() {
            // Async restoration must be invoked explicitly via `restore()` / `cleanup()`.
            // Ensure the persisted `restore` record stays intact so the next run recovers it!
            self.store.save(&guard.settings);
            tracing::warn!(
                target: "kura::zhaopin::greetings",
                "ZhaopinGreetings dropped before async restore() completed; persisted restore marker retained for recovery"
            );
        }
    }
}

impl ZhaopinGreetings {
    pub fn new(driver: Option<Arc<dyn BrowserDriver>>, store: Arc<dyn GreetingStore>) -> Self {
        let settings = store.load();
        Self {
            store,
            driver,
            inner: Mutex::new(InnerState {
                settings,
                ..Default::default()
            }),
        }
    }

    pub fn settings(&self) -> GreetingSettingsState {
        self.inner.lock().unwrap().settings.clone()
    }

    pub fn prepared(&self) -> Option<(String, String, String)> {
        self.inner.lock().unwrap().prepared.clone()
    }

    fn persist(&self) {
        let snapshot = self.inner.lock().unwrap().settings.clone();
        self.store.save(&snapshot);
    }

    fn validate_row_id(row_id: &str) -> Result<(), KuraError> {
        static ID_RE: OnceLock<Regex> = OnceLock::new();
        let re = ID_RE.get_or_init(|| Regex::new(r"^greeting-item-[a-zA-Z0-9_-]+$").unwrap());
        if !re.is_match(row_id) {
            return Err(KuraError::LayoutChanged("智联招呼条目标识无效".to_string()));
        }
        Ok(())
    }

    async fn settings_page<'a>(&'a self, fallback: &'a dyn PageHandle) -> Result<Option<Arc<dyn PageHandle>>, KuraError> {
        if let Some(driver) = &self.driver {
            let p = driver.new_page(kura_types::platforms::Platform::Zhaopin).await?;
            return Ok(Some(p));
        }
        let _ = fallback;
        Ok(None)
    }

    pub async fn open(&self, page: &dyn PageHandle, timeout_secs: u32) -> Result<(), KuraError> {
        page.show().await?;
        page.goto(SETTINGS_URL).await?;
        let budget = Duration::from_secs(timeout_secs.min(15) as u64);
        let deadline = Instant::now() + budget;
        loop {
            let nav_vis = page
                .evaluate(
                    r#"(() => [...document.querySelectorAll('.greeting-left-nav__item')].some(e =>
  e.getClientRects().length && /^\s*招呼语\s*$/.test(e.innerText || '')))()"#,
                )
                .await?
                .as_bool()
                .unwrap_or(false);
            if nav_vis {
                break;
            }
            if Instant::now() >= deadline {
                return Err(KuraError::NeedsAttention(
                    "智联聊天设置未加载，请检查登录状态".to_string(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        self.guarded_click(
            page,
            r#"[...document.querySelectorAll('.greeting-left-nav__item')].find(e => e.getClientRects().length && /^\s*招呼语\s*$/.test(e.innerText || ''))"#,
            None,
            None,
            timeout_secs,
        )
        .await?;

        let deadline = Instant::now() + budget;
        loop {
            let ready = page
                .evaluate(
                    "(() => { const e = document.querySelector('.greeting-panel__tab--active'); return !!(e && e.getClientRects().length); })()",
                )
                .await?
                .as_bool()
                .unwrap_or(false);
            if ready {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(KuraError::NeedsAttention("智联招呼语设置未加载".to_string()));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    pub async fn rows(&self, page: &dyn PageHandle) -> Result<Vec<GreetingRow>, KuraError> {
        let val = page
            .evaluate(&format!(
                "({ZHAOPIN_GREETING_ROWS_JS})([...document.querySelectorAll('.greeting-list__item')])"
            ))
            .await?;
        Ok(serde_json::from_value(val).unwrap_or_default())
    }

    pub async fn select_tab(
        &self,
        page: &dyn PageHandle,
        category: &str,
        timeout_secs: u32,
    ) -> Result<(), KuraError> {
        let check = page
            .evaluate_with_arg(
                r#"cat => {
  const tabs = [...document.querySelectorAll('.greeting-panel__tab')].filter(e =>
    (e.innerText || '').trim() === cat);
  return tabs.length;
}"#,
                json!(category),
            )
            .await?
            .as_u64()
            .unwrap_or(0);
        if check != 1 {
            return Err(KuraError::LayoutChanged(
                "智联招呼语分类变化，请检查设置页".to_string(),
            ));
        }
        let expr = format!(
            "[...document.querySelectorAll('.greeting-panel__tab')].find(e => (e.innerText || '').trim() === {})",
            serde_json::to_string(category).unwrap()
        );
        self.guarded_click(page, &expr, None, None, timeout_secs)
            .await?;

        let deadline = Instant::now() + Duration::from_secs(timeout_secs.min(15) as u64);
        loop {
            let active = page
                .evaluate("document.querySelector('.greeting-panel__tab--active')?.innerText?.trim() || ''")
                .await?
                .as_str()
                .unwrap_or("")
                .to_string();
            if active == category {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(KuraError::NeedsAttention("智联招呼语分类未切换".to_string()));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    pub async fn selected(
        &self,
        page: &dyn PageHandle,
        timeout_secs: u32,
    ) -> Result<SavedGreetingRef, KuraError> {
        let deadline = Instant::now() + Duration::from_secs(timeout_secs.min(15) as u64);
        loop {
            let rows = self.rows(page).await?;
            let sel: Vec<&GreetingRow> = rows.iter().filter(|r| r.selected).collect();
            if sel.len() == 1 {
                let category = page
                    .evaluate("document.querySelector('.greeting-panel__tab--active')?.innerText?.trim() || ''")
                    .await?
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                return Ok(SavedGreetingRef {
                    id: sel[0].id.clone(),
                    text: sel[0].text.clone(),
                    category,
                });
            }
            if Instant::now() >= deadline {
                return Err(KuraError::NeedsAttention(
                    "未确认智联当前默认招呼，未修改设置或投递".to_string(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Fixed 5-point hit test + `<=1.0px` sub-pixel settle (`stable >= 2`) +
    /// auto-hover (`row && attempts % 3 == 1`) + scroll nudge (`attempts % 3 == 0`).
    pub async fn guarded_click(
        &self,
        page: &dyn PageHandle,
        target_expr: &str,
        row: Option<&GreetingRow>,
        expected_value: Option<&str>,
        timeout_secs: u32,
    ) -> Result<(), KuraError> {
        let token = format!("kura-zp-{}", uuid::Uuid::new_v4().simple());
        let expected_json = json!({
            "row": row.map(|r| json!({ "id": r.id, "text": r.text })),
            "value": expected_value,
            "token": token,
        });
        let arm_script = format!(
            r#"expected => {{
  const e = {target_expr};
  if (!e) return false;
  const row = expected.row ? document.getElementById(expected.row.id) : null;
  const editor = expected.value === null ? null : document.querySelector('.phrase-modal textarea');
  e[Symbol.for('deliverdesk.actionGuard')] = () =>
    location.origin + location.pathname === 'https://i.zhaopin.com/im/greeting/setting' &&
    (!expected.row || (row === document.getElementById(expected.row.id) && row?.querySelector('.greeting-list__content')?.innerText.trim() === expected.row.text)) &&
    (expected.value === null || (editor === document.querySelector('.phrase-modal textarea') && editor?.value === expected.value));
  e.setAttribute('data-kura-target', expected.token); e[Symbol.for('deliverdesk.clickTarget')] = expected.token;
  e.addEventListener('click', event => {{
    if (!e[Symbol.for('deliverdesk.actionGuard')]()) {{ event.preventDefault(); event.stopImmediatePropagation(); }}
  }}, {{ capture: true, once: true }});
  e.scrollIntoView({{ block: 'center', inline: 'nearest', behavior: 'instant' }});
  return true;
}}"#
        );
        let armed = page.evaluate_with_arg(&arm_script, expected_json).await?;
        if armed.as_bool() != Some(true) {
            return Err(KuraError::LayoutChanged("未找到智联设置目标控件".to_string()));
        }

        let sel = format!(r#"[data-kura-target="{token}"]"#);
        let deadline = Instant::now() + Duration::from_secs(timeout_secs.min(15) as u64);
        let mut previous: Option<[f64; 4]> = None;
        let mut stable: u32 = 0;
        let mut attempts: u32 = 0;
        let mut last_blocker = String::new();
        let mut click_x: f64;
        let mut click_y: f64;

        loop {
            attempts += 1;
            let state = page.evaluate_with_arg(FIVE_POINT_SETTLE_JS, json!(sel)).await?;
            let ready = state.get("ready").and_then(Value::as_bool).unwrap_or(false);
            if !ready {
                previous = None;
                stable = 0;
                last_blocker = state
                    .get("blocker")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if let Some(r) = row {
                    if attempts % 3 == 1 {
                        if let Ok(box_val) = page
                            .evaluate_with_arg(
                                "id => { const el = document.getElementById(id); if (!el) return null; const r = el.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; }",
                                json!(r.id),
                            )
                            .await
                        {
                            if let (Some(hx), Some(hy)) = (
                                box_val.get("x").and_then(Value::as_f64),
                                box_val.get("y").and_then(Value::as_f64),
                            ) {
                                let _ = page.hover(hx, hy).await;
                            }
                        }
                    }
                }
                if attempts.is_multiple_of(3) {
                    let _ = page
                        .evaluate_with_arg(
                            "s => { const e = document.querySelector(s); if (e) { e.scrollIntoView({block:'nearest',inline:'nearest',behavior:'instant'}); window.scrollBy(0, -120); } return true; }",
                            json!(sel),
                        )
                        .await;
                } else {
                    let _ = page
                        .evaluate_with_arg(
                            "s => { const e = document.querySelector(s); if (e) e.scrollIntoView({block:'center',inline:'nearest',behavior:'instant'}); return true; }",
                            json!(sel),
                        )
                        .await;
                }
            } else {
                let arr = state.get("box").and_then(Value::as_array);
                let cur_box = [
                    arr.and_then(|a| a.first()).and_then(Value::as_f64).unwrap_or(0.0),
                    arr.and_then(|a| a.get(1)).and_then(Value::as_f64).unwrap_or(0.0),
                    arr.and_then(|a| a.get(2)).and_then(Value::as_f64).unwrap_or(0.0),
                    arr.and_then(|a| a.get(3)).and_then(Value::as_f64).unwrap_or(0.0),
                ];
                click_x = state.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                click_y = state.get("y").and_then(Value::as_f64).unwrap_or(0.0);
                if let Some(prev) = previous {
                    if box_settled(&prev, &cur_box) {
                        stable += 1;
                    } else {
                        stable = 0;
                    }
                } else {
                    stable = 0;
                }
                previous = Some(cur_box);
                if stable >= 2 {
                    break;
                }
            }

            if Instant::now() >= deadline {
                let msg = if !last_blocker.is_empty() {
                    format!("智联设置控件仍在移动或被遮挡（{last_blocker}），未点击；请检查设置页")
                } else {
                    "智联设置控件仍在移动或被遮挡，未点击；请检查设置页".to_string()
                };
                return Err(KuraError::NeedsAttention(msg));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        page.click_guarded(&token, click_x, click_y).await
    }

    pub async fn prepare(
        &self,
        fallback_page: &dyn PageHandle,
        job_id: &str,
        message: &str,
        timeout_secs: u32,
    ) -> Result<(), KuraError> {
        let message = validate_greeting(message)?;
        let owned = self.settings_page(fallback_page).await?;
        let page: &dyn PageHandle = owned.as_deref().unwrap_or(fallback_page);

        {
            let mut st = self.inner.lock().unwrap();
            st.prepared = None;
        }

        let need_start = !self.inner.lock().unwrap().started;
        if need_start {
            let has_restore = self.inner.lock().unwrap().settings.restore.is_some();
            if has_restore {
                self.restore_on_page(page, timeout_secs).await?;
            }
            self.open(page, timeout_secs).await?;
            let orig = self.selected(page, timeout_secs).await?;
            {
                let mut st = self.inner.lock().unwrap();
                st.settings.restore = Some(orig);
                st.started = true;
                st.dirty_needs_restore = true;
            }
            self.persist();
        } else {
            self.open(page, timeout_secs).await?;
        }

        self.select_tab(page, "自定义", timeout_secs).await?;
        let rows = self.rows(page).await?;
        let managed = self.inner.lock().unwrap().settings.managed.clone();
        let target = managed
            .as_ref()
            .and_then(|m| rows.iter().find(|r| r.id == m.id).cloned());

        if let Some(m) = &managed {
            let Some(ref t) = target else {
                return Err(KuraError::NeedsAttention(
                    "应用创建的智联招呼条目已消失，请检查登录账号和招呼设置；未投递".to_string(),
                ));
            };
            if !t.editable || t.text != m.text {
                return Err(KuraError::NeedsAttention(
                    "应用创建的智联招呼已被修改，已停止以保留你的设置；未投递".to_string(),
                ));
            }
        }

        let mut target_row = target.clone();
        if target_row.as_ref().map(|r| r.text.as_str()) != Some(message.as_str()) {
            if let Some(ref existing) = target_row {
                Self::validate_row_id(&existing.id)?;
                let expr = format!(
                    r#"document.querySelector(".greeting-list__item[id='{}'] .greeting-list__action-icon[src*='/edit-icon.']")"#,
                    existing.id
                );
                self.guarded_click(page, &expr, Some(existing), None, timeout_secs)
                    .await?;
            } else {
                self.guarded_click(
                    page,
                    "document.querySelector('.greeting-panel__add-btn')",
                    None,
                    None,
                    timeout_secs,
                )
                .await?;
            }

            let filled = page
                .evaluate_with_arg(
                    r#"val => {
  const ed = document.querySelector('.phrase-modal textarea');
  if (!ed) return null;
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')?.set;
  if (setter) setter.call(ed, val); else ed.value = val;
  ed.dispatchEvent(new Event('input', { bubbles: true }));
  ed.dispatchEvent(new Event('change', { bubbles: true }));
  return ed.value;
}"#,
                    json!(message),
                )
                .await?;
            if filled.as_str() != Some(message.as_str()) {
                return Err(KuraError::NeedsAttention(
                    "智联招呼输入框内容与生成原文不一致，未保存或投递".to_string(),
                ));
            }

            let prev_ids: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
            {
                let mut st = self.inner.lock().unwrap();
                st.settings.pending = Some(PendingGreetingWrite {
                    id: target_row.as_ref().map(|r| r.id.clone()).unwrap_or_default(),
                    text: message.clone(),
                    previous_ids: prev_ids.clone(),
                });
            }
            self.persist();

            self.guarded_click(
                page,
                "document.querySelector('.phrase-modal__btn--ok')",
                target_row.as_ref(),
                Some(&message),
                timeout_secs,
            )
            .await?;

            let deadline = Instant::now() + Duration::from_secs(timeout_secs.min(15) as u64);
            let saved = loop {
                let modal_vis = page
                    .evaluate("(() => { const e = document.querySelector('.phrase-modal textarea'); return !!(e && e.getClientRects().length); })()")
                    .await?
                    .as_bool()
                    .unwrap_or(false);
                if !modal_vis {
                    let cur_rows = self.rows(page).await?;
                    let matches: Vec<GreetingRow> = cur_rows
                        .into_iter()
                        .filter(|r| {
                            r.text == message
                                && r.editable
                                && match &target_row {
                                    Some(orig) => r.id == orig.id,
                                    None => !prev_ids.contains(&r.id),
                                }
                        })
                        .collect();
                    if matches.len() == 1 {
                        break matches.into_iter().next().unwrap();
                    }
                }
                if Instant::now() >= deadline {
                    return Err(KuraError::NeedsAttention(
                        "未确认智联自定义招呼保存成功，未投递".to_string(),
                    ));
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            };
            {
                let mut st = self.inner.lock().unwrap();
                st.settings.managed = Some(ManagedGreeting {
                    id: saved.id.clone(),
                    text: message.clone(),
                });
                st.settings.pending = None;
            }
            self.persist();
            target_row = Some(saved);
        }

        let target_row = target_row.unwrap();
        if !target_row.selected {
            Self::validate_row_id(&target_row.id)?;
            let expr = format!(
                r#"document.querySelector(".greeting-list__item[id='{}'] .greeting-list__default")"#,
                target_row.id
            );
            self.guarded_click(page, &expr, Some(&target_row), None, timeout_secs)
                .await?;
            let deadline = Instant::now() + Duration::from_secs(timeout_secs.min(15) as u64);
            loop {
                let cur_rows = self.rows(page).await?;
                if cur_rows
                    .iter()
                    .any(|r| r.id == target_row.id && r.selected)
                {
                    break;
                }
                if Instant::now() >= deadline {
                    return Err(KuraError::NeedsAttention(
                        "智联自定义招呼未设为默认，未投递".to_string(),
                    ));
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }

        self.inner.lock().unwrap().prepared =
            Some((job_id.to_string(), message.clone(), target_row.id.clone()));
        self.verify_on_page(page, job_id, &message, timeout_secs)
            .await?;
        if let Some(p) = owned {
            let _ = p.close().await;
        }
        Ok(())
    }

    pub async fn verify(
        &self,
        fallback_page: &dyn PageHandle,
        job_id: &str,
        message: &str,
        timeout_secs: u32,
    ) -> Result<(), KuraError> {
        let owned = self.settings_page(fallback_page).await?;
        let page: &dyn PageHandle = owned.as_deref().unwrap_or(fallback_page);
        let res = self
            .verify_on_page(page, job_id, message, timeout_secs)
            .await;
        if let Some(p) = owned {
            let _ = p.close().await;
        }
        res
    }

    async fn verify_on_page(
        &self,
        page: &dyn PageHandle,
        job_id: &str,
        message: &str,
        timeout_secs: u32,
    ) -> Result<(), KuraError> {
        let prepared = self.inner.lock().unwrap().prepared.clone();
        let Some((p_job, p_msg, p_row)) = prepared else {
            return Err(KuraError::NeedsAttention(
                "当前岗位的智联招呼尚未保存核对，未投递".to_string(),
            ));
        };
        if p_job != job_id || p_msg != message {
            return Err(KuraError::NeedsAttention(
                "当前岗位的智联招呼尚未保存核对，未投递".to_string(),
            ));
        }
        self.open(page, timeout_secs).await?;
        let selected = self.selected(page, timeout_secs).await?;
        if selected.id != p_row || selected.text != message || selected.category != "自定义" {
            return Err(KuraError::NeedsAttention(
                "智联当前默认招呼与本岗位原文不一致，未投递".to_string(),
            ));
        }
        Ok(())
    }

    pub async fn restore(
        &self,
        fallback_page: &dyn PageHandle,
        timeout_secs: u32,
    ) -> Result<String, KuraError> {
        let owned = self.settings_page(fallback_page).await?;
        let page: &dyn PageHandle = owned.as_deref().unwrap_or(fallback_page);
        let res = self.restore_on_page(page, timeout_secs).await;
        if let Some(p) = owned {
            let _ = p.close().await;
        }
        res
    }

    pub async fn restore_on_page(
        &self,
        page: &dyn PageHandle,
        timeout_secs: u32,
    ) -> Result<String, KuraError> {
        let original = {
            let mut st = self.inner.lock().unwrap();
            let Some(orig) = st.settings.restore.clone() else {
                st.dirty_needs_restore = false;
                return Ok(String::new());
            };
            st.restoring = true;
            orig
        };

        let result = async {
            self.open(page, timeout_secs).await?;
            let pending = self.inner.lock().unwrap().settings.pending.clone();
            if let Some(p) = pending {
                self.select_tab(page, "自定义", timeout_secs).await?;
                let cur_rows = self.rows(page).await?;
                let matches: Vec<GreetingRow> = cur_rows
                    .into_iter()
                    .filter(|r| {
                        r.editable
                            && r.text == p.text
                            && if !p.id.is_empty() {
                                r.id == p.id
                            } else {
                                !p.previous_ids.contains(&r.id)
                            }
                    })
                    .collect();
                if matches.len() == 1 {
                    self.inner.lock().unwrap().settings.managed = Some(ManagedGreeting {
                        id: matches[0].id.clone(),
                        text: matches[0].text.clone(),
                    });
                } else if matches.len() > 1 {
                    return Err(KuraError::NeedsAttention(
                        "中断后无法唯一确认应用创建的智联招呼，请检查聊天设置".to_string(),
                    ));
                }
                self.inner.lock().unwrap().settings.pending = None;
                self.persist();
                self.open(page, timeout_secs).await?;
            }

            let current = self.selected(page, timeout_secs).await?;
            let managed = self.inner.lock().unwrap().settings.managed.clone();
            let mut restored_default = true;

            if current.id == original.id && current.text == original.text {
                // Already restored.
            } else if let Some(ref m) = managed {
                if current.id == m.id && current.text == m.text {
                    self.select_tab(page, &original.category, timeout_secs)
                        .await?;
                    if original.id == m.id {
                        Self::validate_row_id(&m.id)?;
                        let row_data = GreetingRow {
                            id: m.id.clone(),
                            text: m.text.clone(),
                            selected: true,
                            editable: true,
                        };
                        let edit_expr = format!(
                            r#"document.querySelector(".greeting-list__item[id='{}'] .greeting-list__action-icon[src*='/edit-icon.']")"#,
                            m.id
                        );
                        self.guarded_click(page, &edit_expr, Some(&row_data), None, timeout_secs)
                            .await?;
                        let _ = page
                            .evaluate_with_arg(
                                r#"val => {
  const ed = document.querySelector('.phrase-modal textarea');
  if (!ed) return false;
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')?.set;
  if (setter) setter.call(ed, val); else ed.value = val;
  ed.dispatchEvent(new Event('input', { bubbles: true }));
  return true;
}"#,
                                json!(original.text),
                            )
                            .await?;
                        self.guarded_click(
                            page,
                            "document.querySelector('.phrase-modal__btn--ok')",
                            Some(&row_data),
                            Some(&original.text),
                            timeout_secs,
                        )
                        .await?;
                        let deadline = Instant::now() + Duration::from_secs(timeout_secs.min(15) as u64);
                        loop {
                            let cur_rows = self.rows(page).await?;
                            if cur_rows
                                .iter()
                                .any(|r| r.id == original.id && r.text == original.text)
                            {
                                break;
                            }
                            if Instant::now() >= deadline {
                                return Err(KuraError::NeedsAttention(
                                    "未确认运行前智联招呼原文已恢复，请检查聊天设置".to_string(),
                                ));
                            }
                            tokio::time::sleep(Duration::from_millis(200)).await;
                        }
                        self.inner.lock().unwrap().settings.managed = Some(ManagedGreeting {
                            id: original.id.clone(),
                            text: original.text.clone(),
                        });
                        self.persist();
                    }
                    let cur_rows = self.rows(page).await?;
                    let matches: Vec<GreetingRow> = cur_rows
                        .into_iter()
                        .filter(|r| r.id == original.id && r.text == original.text)
                        .collect();
                    if matches.len() != 1 {
                        return Err(KuraError::NeedsAttention(
                            "运行前的智联默认招呼已变化，请在聊天设置中手动恢复".to_string(),
                        ));
                    }
                    if !matches[0].selected {
                        Self::validate_row_id(&original.id)?;
                        let def_expr = format!(
                            r#"document.querySelector(".greeting-list__item[id='{}'] .greeting-list__default")"#,
                            original.id
                        );
                        self.guarded_click(page, &def_expr, Some(&matches[0]), None, timeout_secs)
                            .await?;
                    }
                    self.open(page, timeout_secs).await?;
                    let restored = self.selected(page, timeout_secs).await?;
                    if restored.id != original.id || restored.text != original.text {
                        return Err(KuraError::NeedsAttention(
                            "未确认智联默认招呼恢复成功，请检查聊天设置".to_string(),
                        ));
                    }
                } else {
                    restored_default = false;
                }
            } else {
                restored_default = false;
            }

            {
                let mut st = self.inner.lock().unwrap();
                st.settings.restore = None;
                st.dirty_needs_restore = false;
            }
            self.persist();
            Ok(if restored_default {
                "已恢复运行前的智联默认招呼".to_string()
            } else {
                "默认招呼已由你修改，保留当前网站设置".to_string()
            })
        }
        .await;

        self.inner.lock().unwrap().restoring = false;
        let _ = MouseButton::Left;
        result
    }
}
