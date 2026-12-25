//! 智联招聘 adapter ported with 100% behavioral parity from `src/boss_cli/zhaopin.py`.

use crate::boss::requested_employment_type;
use crate::common::{description_hash, parse_query_map};
use crate::js_scripts::{ZHAOPIN_DETAIL_STATE_JS, ZHAOPIN_PANE_STATE_JS};
use crate::zhaopin_greetings::{GreetingStore, InMemoryGreetingStore, ZhaopinGreetings};
use crate::zhaopin_list::{
    bind_response_rows, canonical_zhaopin_url, identity_diagnostics, row_version, CardRow,
    RowVersion, CARD_SELECTOR, CARD_STATE_JS, SSR_POSITIONS_JS,
};
use async_trait::async_trait;
use kura_types::config::{Config, MessageMode};
use kura_types::error::{clean_error_text, KuraError, SendResult, SendStatus};
use kura_types::models::{canonical_job_url, Job};
use kura_types::platforms::Platform;
use kura_types::traits::{
    BrowserDriver, ConversationData, InboxEntry, MouseButton, PageHandle, PlatformAdapter,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use url::Url;

pub const JOBS_URL: &str = "https://www.zhaopin.com/jobs/?pageMode=search";
pub const LOGIN_URL: &str = "https://passport.zhaopin.com/login";
pub const SCHEDULE_VIEWED_URL: &str = "https://i.zhaopin.com/schedule?status=viewed";
pub const CHALLENGE_SELECTOR: &str = r#"iframe[src*="captcha"], iframe[src*="verify"], .nc_wrapper"#;

pub fn filter_site_name(label: &str) -> Option<&'static str> {
    match label {
        "薪资待遇" => Some("薪资"),
        "学历要求" => Some("学历"),
        "工作经验" => Some("经验"),
        "公司性质" => Some("公司性质"),
        "融资阶段" => Some("融资阶段"),
        "公司规模" => Some("公司人数"),
        "求职类型" => Some("工作性质"),
        "职位类型" => Some("职位类别"),
        "公司行业" => Some("公司行业"),
        _ => None,
    }
}

/// Normalize filter value (`经验+不限 -> 全部`, `工作性质+兼职 -> 兼职/临时`).
pub fn normalize_filter_value(site_name: &str, value: &str) -> String {
    if site_name == "经验" && value == "不限" {
        "全部".to_string()
    } else if site_name == "工作性质" && value == "兼职" {
        "兼职/临时".to_string()
    } else {
        value.to_string()
    }
}

/// Verify all list evidence on a card identifies the exact same public Zhaopin job.
pub fn list_identity(row: &CardRow) -> Result<Option<(String, String)>, KuraError> {
    if !row.identity_error.is_empty() {
        return Err(KuraError::LayoutChanged(row.identity_error.clone()));
    }
    static NUM_RE: OnceLock<Regex> = OnceLock::new();
    let num_re = NUM_RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_-]+$").unwrap());
    let base = Url::parse(JOBS_URL).unwrap();

    let mut identities: HashSet<(String, String)> = HashSet::new();
    for raw in &row.identity_urls {
        let joined = base
            .join(raw)
            .map_err(|_| KuraError::LayoutChanged("智联列表职位链接无效".to_string()))?;
        let pair = canonical_zhaopin_url(joined.as_str()).map_err(KuraError::LayoutChanged)?;
        if !pair.0.starts_with("zhaopin:") {
            return Err(KuraError::LayoutChanged(
                "智联列表职位链接指向其他平台".to_string(),
            ));
        }
        identities.insert(pair);
    }
    for number in &row.identity_numbers {
        if !num_re.is_match(number) {
            return Err(KuraError::LayoutChanged(
                "智联列表中的职位编号无效".to_string(),
            ));
        }
        let pair = canonical_zhaopin_url(&format!("https://www.zhaopin.com/jobdetail/{number}.htm"))
            .map_err(KuraError::LayoutChanged)?;
        identities.insert(pair);
    }
    if identities.len() > 1 {
        return Err(KuraError::LayoutChanged(
            "智联列表中的职位编号与链接冲突".to_string(),
        ));
    }
    Ok(identities.into_iter().next())
}

pub fn pane_job_identity(urls: &[String]) -> Result<(String, String), KuraError> {
    if urls.is_empty() || urls.iter().any(|u| u.is_empty()) {
        return Err(KuraError::LayoutChanged("智联详情职位链接缺失".to_string()));
    }
    let mut identities: HashSet<(String, String)> = HashSet::new();
    for u in urls {
        let pair = canonical_job_url(u)
            .map_err(|_| KuraError::LayoutChanged("智联详情包含无效的职位链接".to_string()))?;
        if !pair.0.starts_with("zhaopin:") {
            return Err(KuraError::LayoutChanged(
                "智联详情链接的平台不一致".to_string(),
            ));
        }
        identities.insert(pair);
    }
    if identities.len() != 1 {
        return Err(KuraError::LayoutChanged(
            "智联详情同时显示不同的职位链接".to_string(),
        ));
    }
    Ok(identities.into_iter().next().unwrap())
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DetailState {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub company: String,
    #[serde(default)]
    pub salary: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tags: String,
    #[serde(default)]
    pub benefits: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub receipt: String,
    #[serde(default)]
    pub greeting: String,
}

#[derive(Debug, Clone, Default)]
struct ZhaopinState {
    card_cache: HashMap<String, (RowVersion, Job)>,
    card_failures: HashMap<String, RowVersion>,
    list_bindings: HashMap<(String, RowVersion), HashSet<String>>,
    list_document: Option<String>,
    completed_cards: HashMap<(String, String, String, RowVersion), String>,
    previous_processed: HashSet<String>,
    list_identity_diagnostic: Option<Value>,
    keyword: Option<String>,
    live_urls: HashMap<String, String>,
    capture_seq: u64,
    captured_positions: Vec<Value>,
}

pub struct ZhaopinAdapter {
    driver: Option<Arc<dyn BrowserDriver>>,
    pub greetings: ZhaopinGreetings,
    state: Mutex<ZhaopinState>,
}

impl Default for ZhaopinAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl ZhaopinAdapter {
    pub fn new() -> Self {
        Self::with_driver_and_store(None, Arc::new(InMemoryGreetingStore::default()))
    }

    pub fn with_driver_and_store(
        driver: Option<Arc<dyn BrowserDriver>>,
        store: Arc<dyn GreetingStore>,
    ) -> Self {
        Self {
            greetings: ZhaopinGreetings::new(driver.clone(), store),
            driver,
            state: Mutex::new(ZhaopinState::default()),
        }
    }

    pub async fn gate(&self, page: &dyn PageHandle, allow_login: bool) -> Result<(), KuraError> {
        if page.is_closed().await {
            return Err(KuraError::NeedsAttention("智联页面已关闭".to_string()));
        }
        let url = page.url().await?;
        let parsed = Url::parse(&url).ok();
        let host = parsed.as_ref().and_then(|u| u.host_str()).unwrap_or("");
        if !host.is_empty() && host != "zhaopin.com" && !host.ends_with(".zhaopin.com") {
            return Err(KuraError::NeedsAttention(
                "页面已离开智联招聘，请检查浏览器".to_string(),
            ));
        }
        if !allow_login && host == "passport.zhaopin.com" {
            return Err(KuraError::NeedsAttention(
                "智联登录已失效，请在求职浏览器重新登录".to_string(),
            ));
        }
        if !allow_login {
            let probe = page
                .evaluate_with_arg(
                    r#"sel => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  return {
    challenge: [...document.querySelectorAll(sel)].some(vis),
    text: document.body?.innerText || '',
  };
}"#,
                    json!(CHALLENGE_SELECTOR),
                )
                .await?;
            if probe.get("challenge").and_then(Value::as_bool) == Some(true) {
                return Err(KuraError::NeedsAttention(
                    "智联要求安全验证，请在浏览器手动处理后重新运行".to_string(),
                ));
            }
            static GATE_RE: OnceLock<Regex> = OnceLock::new();
            let re = GATE_RE.get_or_init(|| {
                Regex::new(r"(?m)^(?:安全验证|请完成验证|访问过于频繁.*|操作过于频繁.*|.*今日.*投递.*上限.*|.*投递次数.*用完.*)$").unwrap()
            });
            let text = probe.get("text").and_then(Value::as_str).unwrap_or("");
            if re.is_match(text) {
                return Err(KuraError::NeedsAttention(
                    "智联要求验证或已达到操作限制，请检查浏览器".to_string(),
                ));
            }
        }
        Ok(())
    }

    pub async fn is_logged_in(
        &self,
        page: &dyn PageHandle,
        config: &Config,
    ) -> Result<bool, KuraError> {
        let url = page.url().await?;
        let Ok(parsed) = Url::parse(&url) else {
            return Ok(false);
        };
        if parsed.scheme() != "https"
            || !matches!(parsed.host_str(), Some("www.zhaopin.com") | Some("i.zhaopin.com"))
        {
            return Ok(false);
        }
        let profile_sel = config
            .selectors
            .get("profile")
            .cloned()
            .unwrap_or_else(|| ".c-login__top__name".to_string());
        let val = page
            .evaluate_with_arg(
                r#"args => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  if ([...document.querySelectorAll(args.challenge)].some(vis)) return false;
  for (const e of document.querySelectorAll(args.profile)) {
    if (!vis(e)) continue;
    const name = (e.innerText || '').trim();
    if (name && !/^(?:请)?登录(?:\s*[/／|]\s*注册)?$|^注册$/.test(name)) return true;
  }
  if (location.hostname === 'i.zhaopin.com' && location.pathname.replace(/\/$/, '') === '/resume') {
    const hasOnlineTab = [...document.querySelectorAll('.resume-tabs-item')].some(e => vis(e) && (e.innerText || '').trim() === '在线简历');
    if (hasOnlineTab) {
      return [...document.querySelectorAll('.online-resume__left, .zp-resume-info-oprate')].some(vis);
    }
  }
  return false;
}"#,
                json!({ "challenge": CHALLENGE_SELECTOR, "profile": profile_sel }),
            )
            .await?;
        Ok(val.as_bool().unwrap_or(false))
    }

    async fn dismiss_search_tip(&self, page: &dyn PageHandle) -> Result<(), KuraError> {
        let tip = page
            .evaluate(
                r#"(() => {
  const e = document.querySelector('.intention-tabs__tips-close');
  if (!e || !e.getClientRects().length || getComputedStyle(e).visibility === 'hidden') return null;
  const r = e.getBoundingClientRect();
  return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
})()"#,
            )
            .await?;
        if let (Some(x), Some(y)) = (
            tip.get("x").and_then(Value::as_f64),
            tip.get("y").and_then(Value::as_f64),
        ) {
            page.click(x, y, MouseButton::Left).await?;
        }
        Ok(())
    }

    async fn begin_result_change(&self, page: &dyn PageHandle) -> Result<(), KuraError> {
        let _ = page.reset_capture("zhaopin").await;
        {
            let mut st = self.state.lock().unwrap();
            st.capture_seq = 0;
            st.captured_positions.clear();
        }
        let _ = page
            .evaluate(
                r#"(() => {
  const body = document.body;
  const key = Symbol.for('deliverdesk.zhaopinResults');
  body[key]?.observer.disconnect();
  const state = { changed: false, at: performance.now() };
  state.observer = new MutationObserver(records => {
    if (records.some(r => r.type !== 'attributes' && (
      r.target.parentElement?.closest('.job-list-panel, .positionlist, .positionlist__list')
      || r.target.matches?.('.job-list-panel, .positionlist, .positionlist__list')
      || [...r.addedNodes, ...r.removedNodes].some(n =>
        n.matches?.('.job-list-panel, .positionlist, .positionlist__list')
        || n.querySelector?.('.job-list-panel, .positionlist, .positionlist__list'))))) {
      state.changed = true; state.at = performance.now();
    }
  });
  state.observer.observe(body, { subtree: true, childList: true, characterData: true });
  body[key] = state;
  return true;
})()"#,
            )
            .await?;
        Ok(())
    }

    async fn poll_list_capture(&self, page: &dyn PageHandle) -> Vec<Value> {
        // `CaptureHub` returns the current-page row snapshot with fixed `seq: 1`,
        // so always pass `after_seq = 0` to avoid filtering out fresh updates.
        if let Ok(events) = page.read_capture("zhaopin", 0).await {
            let mut st = self.state.lock().unwrap();
            if let Some(ev) = events.last() {
                if let Some(arr) = ev.payload.get("rows").and_then(Value::as_array) {
                    st.captured_positions = arr.clone();
                } else if let Some(arr) = ev.payload.as_array() {
                    st.captured_positions = arr.clone();
                }
            } else {
                st.captured_positions.clear();
            }
            return st.captured_positions.clone();
        }
        self.state.lock().unwrap().captured_positions.clone()
    }

    pub async fn card_states(
        &self,
        page: &dyn PageHandle,
        config: &Config,
    ) -> Result<Vec<CardRow>, KuraError> {
        let cards_sel = config
            .selectors
            .get("cards")
            .cloned()
            .unwrap_or_else(|| CARD_SELECTOR.to_string());
        let batch = page
            .evaluate_with_arg(
                &format!(
                    r#"sel => {{
  const nodes = [...document.querySelectorAll(sel)];
  const key = Symbol.for('deliverdesk.zhaopinDocument');
  const state = document[key] || (document[key] = {{ id: crypto.randomUUID(), nodes: new WeakMap() }});
  const rows = ({CARD_STATE_JS})(nodes);
  const owners = new Map();
  for (const node of nodes) {{
    const token = node.getAttribute('data-deliverdesk-zhaopin-card');
    if (token) owners.set(token, [...(owners.get(token) || []), node]);
  }}
  for (const row of rows) {{
    const matches = owners.get(row.token) || [];
    row.node_token = '';
    if (matches.length === 1) {{
      const node = matches[0];
      if (!state.nodes.has(node)) state.nodes.set(node, crypto.randomUUID());
      row.node_token = state.nodes.get(node);
    }}
  }}
  return {{ document_id: state.id, rows }};
}}"#
                ),
                json!(cards_sel),
            )
            .await?;

        let document_id = batch
            .get("document_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let mut rows: Vec<CardRow> = batch
            .get("rows")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();

        {
            let mut st = self.state.lock().unwrap();
            if st.list_document.as_deref() != Some(document_id.as_str()) {
                st.list_document = Some(document_id.clone());
                st.card_cache.clear();
                st.card_failures.clear();
                st.list_bindings.clear();
                st.completed_cards.clear();
                st.previous_processed.clear();
            }
        }
        for row in &mut rows {
            row.document_id = document_id.clone();
        }

        let mut positions = Vec::new();
        let mut from_network = false;
        if !rows.is_empty() {
            let cap = self.poll_list_capture(page).await;
            if !cap.is_empty() {
                from_network = true;
                positions = cap;
            } else {
                let ssr = page
                    .evaluate(&format!("({SSR_POSITIONS_JS})(document.body)"))
                    .await
                    .unwrap_or(Value::Null);
                if let Some(arr) = ssr.as_array() {
                    positions = arr.clone();
                }
            }
        }

        let mut diag = identity_diagnostics(&rows, &positions);
        if let Some(obj) = diag.as_object_mut() {
            obj.insert("from_network".into(), Value::Bool(from_network));
        }
        if !rows.is_empty() {
            bind_response_rows(&mut rows, &positions);
        }

        let mut st = self.state.lock().unwrap();
        st.list_identity_diagnostic = Some(diag);
        let mut new_bindings = HashMap::new();
        for row in &mut rows {
            let rv = row_version(row);
            let key = (row.token.clone(), rv);
            let mut seen = st.list_bindings.get(&key).cloned().unwrap_or_default();
            if let Ok(Some((id, _))) = list_identity(row) {
                if seen.len() < 2 {
                    seen.insert(id);
                }
            }
            if !seen.is_empty() {
                new_bindings.insert(key, seen.clone());
            }
            if seen.len() > 1 {
                row.identity_error = "同一卡片先后匹配到不同的列表职位编号".to_string();
            }
        }
        st.list_bindings = new_bindings;
        Ok(rows)
    }

    async fn wait_results(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        changed: bool,
    ) -> Result<(), KuraError> {
        static EMPTY_RE: OnceLock<Regex> = OnceLock::new();
        let empty_re = EMPTY_RE.get_or_init(|| {
            Regex::new(r"^(?:暂未找到符合你要求的职位|暂无相关职位|没有找到相关职位|没有找到符合条件.*|暂无搜索结果|暂无职位|没有更多了)$").unwrap()
        });
        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        let mut last: Option<Vec<RowVersion>> = None;
        let mut stable = Instant::now();
        while Instant::now() < deadline {
            self.gate(page, false).await?;
            let cards = self.card_states(page, config).await?;
            let sigs: Vec<RowVersion> = cards.iter().map(row_version).collect();
            if last.as_ref() != Some(&sigs) {
                last = Some(sigs);
                stable = Instant::now();
            }
            if stable.elapsed() >= Duration::from_millis(400) {
                let changed_ok = if changed {
                    page.evaluate(
                        "(() => { const s = document.body[Symbol.for('deliverdesk.zhaopinResults')]; return !!s?.changed && performance.now() - s.at > 400; })()",
                    )
                    .await?
                    .as_bool()
                    .unwrap_or(false)
                } else {
                    true
                };
                if changed_ok {
                    if cards
                        .iter()
                        .any(|r| !r.title.is_empty() && !r.company.is_empty())
                    {
                        return Ok(());
                    }
                    let texts = page
                        .evaluate(
                            r#"(() => [...document.querySelectorAll('*')].filter(e =>
  !e.children.length && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden')
  .map(e => (e.innerText || '').trim()).filter(Boolean))()"#,
                        )
                        .await?;
                    if texts
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .any(|t| empty_re.is_match(t))
                        })
                        .unwrap_or(false)
                    {
                        return Ok(());
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Err(KuraError::LayoutChanged(
            "智联列表未加载，未将超时当作空结果".to_string(),
        ))
    }

    pub async fn select_city(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        city: &str,
    ) -> Result<(), KuraError> {
        if city == "全国" {
            return Err(KuraError::NeedsAttention(
                "智联当前城市选择器不提供“全国”，请在工作台选择具体城市".to_string(),
            ));
        }
        self.dismiss_search_tip(page).await?;
        let current = page
            .evaluate("document.querySelector('.filter-region-box .filter-select-box__label')?.innerText?.trim() || ''")
            .await?
            .as_str()
            .unwrap_or("")
            .to_string();
        if current == city {
            return Ok(());
        }
        let trigger = page
            .evaluate(
                "(() => { const e = document.querySelector('.filter-region-box .filter-select-box__trigger'); if (!e) return null; const r = e.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()",
            )
            .await?;
        let (Some(tx), Some(ty)) = (
            trigger.get("x").and_then(Value::as_f64),
            trigger.get("y").and_then(Value::as_f64),
        ) else {
            return Err(KuraError::LayoutChanged(
                "智联地区选择器未找到入口".to_string(),
            ));
        };
        page.click(tx, ty, MouseButton::Left).await?;

        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        loop {
            let dialogs = page
                .evaluate(
                    r#"(() => {
  const vis = [...document.querySelectorAll('.s-dialog')].filter(e => e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden');
  if (vis.length > 1) return { count: vis.length };
  if (vis.length === 1) {
    const input = vis[0].querySelector('input[placeholder="搜索城市名/区县"]');
    if (!input) return { count: 1, hasInput: false };
    const r = input.getBoundingClientRect();
    return { count: 1, hasInput: true, x: r.left + r.width / 2, y: r.top + r.height / 2 };
  }
  return { count: 0 };
})()"#,
                )
                .await?;
            let count = dialogs.get("count").and_then(Value::as_u64).unwrap_or(0);
            if count > 1 {
                return Err(KuraError::LayoutChanged(
                    "智联出现多个地区弹窗".to_string(),
                ));
            }
            if count == 1 && dialogs.get("hasInput").and_then(Value::as_bool) == Some(true) {
                let ix = dialogs.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                let iy = dialogs.get("y").and_then(Value::as_f64).unwrap_or(0.0);
                let _ = page
                    .evaluate_with_arg(
                        r#"val => {
  const dlg = [...document.querySelectorAll('.s-dialog')].find(e => e.getClientRects().length);
  const inp = dlg?.querySelector('input[placeholder="搜索城市名/区县"]');
  if (!inp) return false;
  inp.focus();
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set;
  if (setter) setter.call(inp, val); else inp.value = val;
  inp.dispatchEvent(new Event('input', { bubbles: true }));
  inp.dispatchEvent(new Event('change', { bubbles: true }));
  return true;
}"#,
                        json!(city),
                    )
                    .await?;
                let _ = (ix, iy);
                break;
            }
            if Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged(
                    "智联地区选择器未打开".to_string(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        let opt_deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        let (ox, oy) = loop {
            let opt = page
                .evaluate_with_arg(
                    r#"city => {
  const dlg = [...document.querySelectorAll('.s-dialog')].find(e => e.getClientRects().length);
  if (!dlg) return { status: 'missing' };
  const matches = [...dlg.querySelectorAll('.s-option__label')].filter(e => {
    if (!e.getClientRects().length || getComputedStyle(e).visibility === 'hidden') return false;
    const parts = (e.innerText || '').trim().split('-');
    return parts[parts.length - 1] === city;
  });
  if (matches.length > 1) return { status: 'ambiguous' };
  if (matches.length === 1) {
    const r = matches[0].getBoundingClientRect();
    return { status: 'found', x: r.left + r.width / 2, y: r.top + r.height / 2 };
  }
  return { status: 'pending' };
}"#,
                    json!(city),
                )
                .await?;
            match opt.get("status").and_then(Value::as_str) {
                Some("ambiguous") => {
                    return Err(KuraError::LayoutChanged(
                        "智联存在多个同名地区，请选择更明确的城市或区县".to_string(),
                    ));
                }
                Some("found") => {
                    break (
                        opt.get("x").and_then(Value::as_f64).unwrap_or(0.0),
                        opt.get("y").and_then(Value::as_f64).unwrap_or(0.0),
                    );
                }
                _ => {}
            }
            if Instant::now() >= opt_deadline {
                return Err(KuraError::LayoutChanged(format!(
                    "智联未提供唯一的地区：{city}"
                )));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        };

        self.begin_result_change(page).await?;
        page.click(ox, oy, MouseButton::Left).await?;

        let apply_deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        loop {
            self.gate(page, false).await?;
            let state = page
                .evaluate(
                    r#"(() => ({
  label: document.querySelector('.filter-region-box .filter-select-box__label')?.innerText?.trim() || '',
  dialogOpen: [...document.querySelectorAll('.s-dialog')].some(e => e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden'),
}))()"#,
                )
                .await?;
            if state.get("label").and_then(Value::as_str) == Some(city)
                && state.get("dialogOpen").and_then(Value::as_bool) != Some(true)
            {
                break;
            }
            if Instant::now() >= apply_deadline {
                return Err(KuraError::LayoutChanged(format!(
                    "未确认智联地区 {city} 生效"
                )));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        self.wait_results(page, config, true).await
    }

    /// Single & 2-level filter selector including the **fixed single-level `"不限"` fallback**:
    /// tries `"不限"` -> `"全部"` -> `"<name>不限"`; if none found, closes dropdown and skips
    /// when `current_label == name`, otherwise returns `NeedsAttention`.
    pub async fn select_filter(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        label: &str,
        value: &str,
    ) -> Result<(), KuraError> {
        let Some(name) = filter_site_name(label) else {
            return Err(KuraError::NeedsAttention(format!(
                "智联暂不支持筛选：{label}"
            )));
        };

        let located = page
            .evaluate_with_arg(
                r#"name => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden');
  const roots = [...document.querySelectorAll('.filter-select-box')].filter(box => {
    if (!vis(box)) return false;
    const lbl = box.querySelector('.filter-select-box__label');
    return lbl && vis(lbl) && (lbl.innerText || '').trim() === name;
  });
  if (roots.length !== 1) return { count: roots.length };
  const token = crypto.randomUUID();
  roots[0].setAttribute('data-deliverdesk-filter', token);
  const trig = roots[0].querySelector('.filter-select-box__trigger');
  const r = trig ? trig.getBoundingClientRect() : roots[0].getBoundingClientRect();
  return { count: 1, token, x: r.left + r.width / 2, y: r.top + r.height / 2 };
}"#,
                json!(name),
            )
            .await?;
        let count = located.get("count").and_then(Value::as_u64).unwrap_or(0);
        if count != 1 {
            return Err(KuraError::LayoutChanged(format!(
                "智联{name}筛选匹配到 {count} 个可见元素，请运行诊断检查"
            )));
        }
        let token = located
            .get("token")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let trig_x = located.get("x").and_then(Value::as_f64).unwrap_or(0.0);
        let trig_y = located.get("y").and_then(Value::as_f64).unwrap_or(0.0);
        page.click(trig_x, trig_y, MouseButton::Left).await?;

        let normalized = normalize_filter_value(name, value);
        static SPLIT_RE: OnceLock<Regex> = OnceLock::new();
        let split_re = SPLIT_RE.get_or_init(|| Regex::new(r"[>＞]").unwrap());
        let path: Vec<String> = split_re
            .split(&normalized)
            .map(|p| p.trim().to_string())
            .collect();
        if path.is_empty() || path.iter().any(|p| p.is_empty()) {
            return Err(KuraError::NeedsAttention(format!(
                "智联{name}请按“大类 > 子类”填写完整路径"
            )));
        }

        let sel_info: Value = if path.len() == 1 && path[0] == "不限" {
            // Fixed single-level "不限" fallback: try "不限" / "全部" / "<name>不限".
            let fallback = page
                .evaluate_with_arg(
                    r#"args => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden');
  const root = document.querySelector('[data-deliverdesk-filter="' + args.token + '"]');
  if (!root || !vis(root)) return { status: 'missing_root' };
  for (const cand of ['不限', '全部', args.name + '不限']) {
    const matches = [...root.querySelectorAll('.filter-select-box__item')].filter(item => {
      if (!vis(item)) return false;
      const t = item.querySelector('.filter-select-box__item-text');
      return t && (t.innerText || '').trim() === cand;
    });
    if (matches.length === 1) {
      const m = matches[0];
      const r = m.getBoundingClientRect();
      const id = 'kura-zp-opt-' + Math.random().toString(36).slice(2);
      m.setAttribute('data-kura-opt', id);
      return {
        status: 'found',
        optId: id,
        selected: m.classList.contains('filter-select-box__item--selected'),
        x: r.left + r.width / 2,
        y: r.top + r.height / 2,
      };
    }
  }
  const currentLabel = (root.querySelector('.filter-select-box__label')?.innerText || '').trim();
  return { status: 'not_found', currentLabel };
}"#,
                    json!({ "token": token, "name": name }),
                )
                .await?;
            match fallback.get("status").and_then(Value::as_str) {
                Some("missing_root") => {
                    return Err(KuraError::LayoutChanged(format!(
                        "智联{name}第 1 级菜单未加载"
                    )));
                }
                Some("not_found") => {
                    let current_label = fallback
                        .get("currentLabel")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    // Close menu cleanly before deciding whether to skip.
                    page.click(trig_x, trig_y, MouseButton::Left).await?;
                    if current_label == name {
                        return Ok(());
                    }
                    return Err(KuraError::NeedsAttention(format!(
                        "智联{name}菜单未找到“不限”选项，请改为“使用网站当前条件”"
                    )));
                }
                _ => fallback,
            }
        } else {
            let mut last_opt = Value::Null;
            for (index, part) in path.iter().enumerate() {
                let res = page
                    .evaluate_with_arg(
                        r#"args => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden');
  const root = document.querySelector('[data-deliverdesk-filter="' + args.token + '"]');
  if (!root || !vis(root)) return { status: 'missing_scope' };
  const scope = args.multiLevel ? root.querySelectorAll('.filter-select-box__column')[args.index] : root;
  if (!scope || !vis(scope)) return { status: 'missing_scope' };
  const matches = [...scope.querySelectorAll('.filter-select-box__item')].filter(item => {
    if (!vis(item)) return false;
    const t = item.querySelector('.filter-select-box__item-text');
    return t && (t.innerText || '').trim() === args.part;
  });
  if (matches.length !== 1) return { status: 'bad_count', count: matches.length };
  const m = matches[0];
  const r = m.getBoundingClientRect();
  const id = 'kura-zp-opt-' + Math.random().toString(36).slice(2);
  m.setAttribute('data-kura-opt', id);
  return {
    status: 'found',
    optId: id,
    hasChild: m.classList.contains('filter-select-box__item--has-child'),
    selected: m.classList.contains('filter-select-box__item--selected'),
    x: r.left + r.width / 2,
    y: r.top + r.height / 2,
  };
}"#,
                        json!({
                            "token": token,
                            "multiLevel": path.len() > 1,
                            "index": index,
                            "part": part,
                        }),
                    )
                    .await?;
                match res.get("status").and_then(Value::as_str) {
                    Some("missing_scope") => {
                        return Err(KuraError::LayoutChanged(format!(
                            "智联{name}第 {} 级菜单未加载",
                            index + 1
                        )));
                    }
                    Some("bad_count") => {
                        let c = res.get("count").and_then(Value::as_u64).unwrap_or(0);
                        return Err(KuraError::LayoutChanged(format!(
                            "智联{name}第 {} 级选项“{part}”匹配到 {c} 个可见元素",
                            index + 1
                        )));
                    }
                    _ => {}
                }
                let has_child = res.get("hasChild").and_then(Value::as_bool).unwrap_or(false);
                if index < path.len() - 1 {
                    if !has_child {
                        return Err(KuraError::NeedsAttention(format!(
                            "智联{name}的“{part}”没有下一级选项"
                        )));
                    }
                    let ox = res.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                    let oy = res.get("y").and_then(Value::as_f64).unwrap_or(0.0);
                    page.click(ox, oy, MouseButton::Left).await?;
                } else if has_child {
                    return Err(KuraError::NeedsAttention(format!(
                        "智联{name}请填写完整路径，如“大类 > 子类”，或“大类 > 不限”"
                    )));
                }
                last_opt = res;
            }
            last_opt
        };

        if sel_info.get("selected").and_then(Value::as_bool) == Some(true) {
            page.click(trig_x, trig_y, MouseButton::Left).await?;
            return Ok(());
        }
        let opt_id = sel_info
            .get("optId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let ox = sel_info.get("x").and_then(Value::as_f64).unwrap_or(0.0);
        let oy = sel_info.get("y").and_then(Value::as_f64).unwrap_or(0.0);

        self.begin_result_change(page).await?;
        page.click(ox, oy, MouseButton::Left).await?;
        // Re-open dropdown and verify `.filter-select-box__item--selected` class directly.
        page.click(trig_x, trig_y, MouseButton::Left).await?;
        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        loop {
            let applied = page
                .evaluate_with_arg(
                    "id => !!document.querySelector('[data-kura-opt=\"' + id + '\"]')?.classList.contains('filter-select-box__item--selected')",
                    json!(opt_id),
                )
                .await?
                .as_bool()
                .unwrap_or(false);
            if applied {
                break;
            }
            if Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged(format!(
                    "未确认智联{name}筛选生效"
                )));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        page.click(trig_x, trig_y, MouseButton::Left).await?;
        self.wait_results(page, config, true).await
    }

    async fn pane_identity(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        row: &CardRow,
    ) -> Result<(String, String), KuraError> {
        let before = page
            .evaluate(&format!(
                r#"(() => {{
  const panes = [...document.querySelectorAll('.job-detail-modules')].filter(e =>
    e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden');
  if (panes.length !== 1) return {{}};
  return ({ZHAOPIN_PANE_STATE_JS})(panes[0]);
}})()"#
            ))
            .await?;

        let before_urls: Vec<String> = before
            .get("urls")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        let (before_identity, before_error) = if !before_urls.is_empty() {
            match pane_job_identity(&before_urls) {
                Ok(id) => (Some(id), None),
                Err(e) => (None, Some(e.clean_message())),
            }
        } else {
            (None, None)
        };
        let before_token = before.get("token").and_then(Value::as_str).unwrap_or("");
        if before_token != row.token {
            self.select_card(page, row, config).await?;
        }

        let total = config.browser.timeout_seconds as f64;
        let mut last_reasons = vec!["详情区域不可见".to_string()];

        for (attempt, frac) in [(0, 0.7), (1, 0.3)] {
            if attempt == 1 {
                self.select_card(page, row, config).await?;
            }
            let deadline = Instant::now() + Duration::from_secs_f64((total * frac).max(1.0));
            while Instant::now() < deadline {
                self.gate(page, false).await?;
                let probe = page
                    .evaluate(&format!(
                        r#"(() => {{
  const panes = [...document.querySelectorAll('.job-detail-modules')].filter(e =>
    e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden');
  if (panes.length !== 1) return {{ count: panes.length }};
  return {{ count: 1, state: ({ZHAOPIN_PANE_STATE_JS})(panes[0]) }};
}})()"#
                    ))
                    .await?;
                let pcount = probe.get("count").and_then(Value::as_u64).unwrap_or(0);
                if pcount != 1 {
                    last_reasons = vec![if pcount == 0 {
                        "详情区域不可见".to_string()
                    } else {
                        "存在多个可见详情区域".to_string()
                    }];
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    continue;
                }
                let st = probe.get("state").unwrap_or(&Value::Null);
                let mut reasons = Vec::new();
                if st.get("loading").and_then(Value::as_bool) == Some(true) {
                    reasons.push("详情仍在加载".to_string());
                }
                if st.get("token").and_then(Value::as_str).unwrap_or("") != row.token {
                    reasons.push("选中卡片不一致或不唯一".to_string());
                }
                for (key, lbl) in [("title", "标题"), ("company", "公司")] {
                    let expected = if key == "title" {
                        &row.title
                    } else {
                        &row.company
                    };
                    let actual = st.get(key).and_then(Value::as_str).unwrap_or("");
                    if actual != expected {
                        let exp_s: String = expected
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .chars()
                            .take(100)
                            .collect();
                        let act_s: String = if actual.trim().is_empty() {
                            "空".to_string()
                        } else {
                            actual
                                .split_whitespace()
                                .collect::<Vec<_>>()
                                .join(" ")
                                .chars()
                                .take(100)
                                .collect()
                        };
                        reasons.push(format!("{lbl}不一致（卡片：{exp_s}；详情：{act_s}）"));
                    }
                }
                let urls: Vec<String> = st
                    .get("urls")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default();
                let cur_id = match pane_job_identity(&urls) {
                    Ok(id) => Some(id),
                    Err(e) => {
                        reasons.push(e.clean_message());
                        None
                    }
                };
                if let Some(ref be) = before_error {
                    reasons.push(format!("原详情职位链接无法核对：{be}"));
                }
                if cur_id.is_some()
                    && before_token != row.token
                    && cur_id == before_identity
                {
                    reasons.push("职位链接未刷新".to_string());
                }
                if reasons.is_empty() {
                    return Ok(cur_id.unwrap());
                }
                last_reasons = reasons;
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
        Err(KuraError::LayoutChanged(format!(
            "智联选中卡片与详情未一致刷新：{}；未使用旧职位链接",
            last_reasons.join("；")
        )))
    }

    async fn select_card(
        &self,
        page: &dyn PageHandle,
        row: &CardRow,
        config: &Config,
    ) -> Result<(), KuraError> {
        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        let (tx, ty) = loop {
            self.gate(page, false).await?;
            let probe = page
                .evaluate_with_arg(
                    r#"args => {
  const card = document.querySelector('[data-deliverdesk-zhaopin-card="' + args.token + '"]');
  if (!card) return { status: 'changed' };
  if ((card.innerText || '').trim() !== args.signature) return { status: 'changed' };
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden');
  let titles = [...card.querySelectorAll('.job-card__title-main')].filter(vis);
  if (!titles.length) titles = [...card.querySelectorAll('.job-card__title-clamp')].filter(vis);
  if (titles.length !== 1) return { status: 'missing_title' };
  const t = titles[0];
  t.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' });
  const r = t.getBoundingClientRect();
  const hit = document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2);
  if (r.width && r.height && (hit === t || t.contains(hit))) {
    return { status: 'ready', x: r.x + r.width / 2, y: r.y + r.height / 2 };
  }
  return { status: 'blocked' };
}"#,
                    json!({ "token": row.token, "signature": row.signature }),
                )
                .await?;
            match probe.get("status").and_then(Value::as_str) {
                Some("changed") => {
                    return Err(KuraError::LayoutChanged(
                        "智联职位列表在读取期间变化，请重新预览".to_string(),
                    ));
                }
                Some("missing_title") => {
                    return Err(KuraError::LayoutChanged(
                        "智联卡片缺少可核验的职位链接和唯一可选标题".to_string(),
                    ));
                }
                Some("ready") => {
                    break (
                        probe.get("x").and_then(Value::as_f64).unwrap_or(0.0),
                        probe.get("y").and_then(Value::as_f64).unwrap_or(0.0),
                    );
                }
                _ => {}
            }
            if Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged(
                    "智联职位标题被遮挡，未点击其他控件".to_string(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        };
        page.click(tx, ty, MouseButton::Left).await
    }

    async fn collect_card(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        row: &CardRow,
    ) -> Result<Job, KuraError> {
        if row.title.is_empty() || row.company.is_empty() {
            return Err(KuraError::LayoutChanged(
                "智联职位卡片缺少岗位或公司，未猜测职位身份".to_string(),
            ));
        }
        let current_rows = self.card_states(page, config).await?;
        let matches: Vec<&CardRow> = current_rows
            .iter()
            .filter(|r| r.token == row.token)
            .collect();
        if matches.len() != 1 || matches[0].signature != row.signature {
            return Err(KuraError::LayoutChanged(
                "智联职位列表在读取期间变化，请重新预览".to_string(),
            ));
        }
        let expected = list_identity(row)?;
        let cur = matches[0].clone();
        let mut identity = list_identity(&cur)?;
        if expected.is_some() && identity != expected {
            return Err(KuraError::LayoutChanged(
                "智联卡片的职位编号或链接在读取期间变化，请重新预览".to_string(),
            ));
        }
        let mut version = row_version(&cur);
        if let Some(ref id) = identity {
            if let Some((cached_ver, cached_job)) =
                self.state.lock().unwrap().card_cache.get(&cur.token).cloned()
            {
                if cached_ver == version && cached_job.job_id == id.0 {
                    return Ok(cached_job);
                }
            }
        }
        if identity.is_none() {
            let pane_id = self.pane_identity(page, config, &cur).await?;
            let latest_rows = self.card_states(page, config).await?;
            let latest: Vec<&CardRow> = latest_rows
                .iter()
                .filter(|r| r.token == cur.token)
                .collect();
            if latest.len() != 1 || latest[0].signature != cur.signature {
                return Err(KuraError::LayoutChanged(
                    "智联职位列表在读取期间变化，请重新预览".to_string(),
                ));
            }
            if let Some(confirmed) = list_identity(latest[0])? {
                if confirmed != pane_id {
                    return Err(KuraError::LayoutChanged(
                        "智联列表与侧栏显示的职位编号不一致".to_string(),
                    ));
                }
            }
            version = row_version(latest[0]);
            self.state
                .lock()
                .unwrap()
                .list_bindings
                .insert((cur.token.clone(), row_version(&cur)), [pane_id.0.clone()].into_iter().collect());
            identity = Some(pane_id);
        }
        let (job_id, url) = identity.unwrap();
        let mut job = Job::new(job_id.clone(), cur.title, cur.company, url.clone());
        job.platform = Platform::Zhaopin;
        job.source = "智联搜索结果区".to_string();
        job.salary = cur.salary;
        job.location = cur.location;
        job.tags = cur.tags;
        let mut st = self.state.lock().unwrap();
        st.live_urls.insert(job_id, url);
        st.card_cache.insert(cur.token, (version, job.clone()));
        Ok(job)
    }

    pub fn check_detail_identity(state: &DetailState, job: &Job) -> Result<(), KuraError> {
        let (job_id, _) = canonical_job_url(&state.url)
            .map_err(|_| KuraError::LayoutChanged("智联详情跳转到了其他页面".to_string()))?;
        if job_id != job.job_id || state.title != job.title || state.company != job.company {
            return Err(KuraError::LayoutChanged(
                "智联职位 ID、公司或标题与目标不一致".to_string(),
            ));
        }
        Ok(())
    }

    async fn read_detail_state(&self, page: &dyn PageHandle, job: &Job) -> Result<DetailState, KuraError> {
        self.gate(page, false).await?;
        let raw = page
            .evaluate(&format!("({ZHAOPIN_DETAIL_STATE_JS})(document.body)"))
            .await?;
        let state: DetailState = serde_json::from_value(raw)
            .map_err(|e| KuraError::LayoutChanged(format!("智联详情读取失败：{e}")))?;
        Self::check_detail_identity(&state, job)?;
        Ok(state)
    }

    /// Fallback verification via `https://i.zhaopin.com/schedule?status=viewed`.
    pub async fn verify_resume_receipt(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        timeout_secs: u32,
    ) -> Result<bool, KuraError> {
        let state = self.read_detail_state(page, job).await?;
        if matches!(state.action.as_str(), "已投递" | "已申请")
            || (state.receipt == "已向对方发送简历和打招呼语" && !state.greeting.is_empty())
        {
            return Ok(true);
        }
        let owned = if let Some(driver) = &self.driver {
            Some(driver.new_page(Platform::Zhaopin).await?)
        } else {
            None
        };
        let feedback: &dyn PageHandle = owned.as_deref().unwrap_or(page);
        let result = async {
            feedback.goto(SCHEDULE_VIEWED_URL).await?;
            let deadline = Instant::now() + Duration::from_secs(timeout_secs as u64);
            let (tx, ty) = loop {
                self.gate(feedback, false).await?;
                let tab = feedback
                    .evaluate(
                        r#"(() => {
  const nav = document.querySelector('.st-nav');
  if (!nav) return null;
  const target = [...nav.querySelectorAll('*')].find(e => e.getClientRects().length && !e.children.length && (e.innerText || '').trim() === '投递成功');
  if (!target) return null;
  const r = target.getBoundingClientRect();
  return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
})()"#,
                    )
                    .await?;
                if let (Some(x), Some(y)) = (
                    tab.get("x").and_then(Value::as_f64),
                    tab.get("y").and_then(Value::as_f64),
                ) {
                    break (x, y);
                }
                if Instant::now() >= deadline {
                    return Ok(false);
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            };
            feedback.click(tx, ty, MouseButton::Left).await?;

            let deadline = Instant::now() + Duration::from_secs(timeout_secs as u64);
            while Instant::now() < deadline {
                self.gate(feedback, false).await?;
                let rows = feedback
                    .evaluate(
                        r#"(() => {
  const on = [...document.querySelectorAll('.st-nav li.on')].some(e => e.getClientRects().length && (e.innerText || '').includes('投递成功'));
  if (!on) return { ready: false, rows: [] };
  const rows = [...document.querySelectorAll('.ji-item')].filter(e => e.getClientRects().length).map(e => ({
    url: e.querySelector('.ji-item-info-jobName')?.href || '',
    title: (e.querySelector('.ji-item-info-jobName')?.innerText || '').trim(),
    company: (e.querySelector('.ji-item-info-companyName')?.innerText || '').trim(),
    status: (e.querySelector('.ji-item-status p')?.innerText || '').trim(),
  }));
  return { ready: true, rows };
})()"#,
                    )
                    .await?;
                if rows.get("ready").and_then(Value::as_bool) == Some(true) {
                    if let Some(arr) = rows.get("rows").and_then(Value::as_array) {
                        for r in arr {
                            let url = r.get("url").and_then(Value::as_str).unwrap_or("");
                            let title = r.get("title").and_then(Value::as_str).unwrap_or("");
                            let company = r.get("company").and_then(Value::as_str).unwrap_or("");
                            let status = r.get("status").and_then(Value::as_str).unwrap_or("");
                            if let Ok((jid, _)) = canonical_job_url(url) {
                                if jid == job.job_id
                                    && title == job.title
                                    && company == job.company
                                    && status == "成功投递"
                                {
                                    return Ok(true);
                                }
                            }
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Ok(false)
        }
        .await;
        if let Some(p) = owned {
            let _ = p.close().await;
        }
        result
    }

    pub async fn delivery_receipt_with_expected(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        expected_message: Option<&str>,
        timeout_secs: u32,
    ) -> Result<Option<SendResult>, KuraError> {
        let popup_receipt = |state: &DetailState| -> Option<SendResult> {
            if state.receipt == "已向对方发送简历和打招呼语"
                && state.action == "继续沟通"
                && !state.greeting.is_empty()
            {
                if let Some(exp) = expected_message {
                    if state.greeting != exp {
                        return Some(SendResult::new(
                            SendStatus::Partial,
                            "简历已投递，但招呼原文不一致；请在网站核对，不会自动补发",
                            None,
                        ));
                    }
                }
                return Some(SendResult::new(
                    SendStatus::Sent,
                    "已核对该职位的简历与招呼回执；未重新投递",
                    Some(state.greeting.clone()),
                ));
            }
            None
        };

        let first = self.read_detail_state(page, job).await?;
        if let Some(r) = popup_receipt(&first) {
            return Ok(Some(r));
        }
        let verified = self
            .verify_resume_receipt(page, job, timeout_secs)
            .await
            .unwrap_or(false);
        if !verified {
            return Ok(None);
        }
        if let Ok(second) = self.read_detail_state(page, job).await {
            if let Some(r) = popup_receipt(&second) {
                return Ok(Some(r));
            }
        }
        if expected_message.is_some() {
            Ok(Some(SendResult::new(
                SendStatus::ResumeSent,
                "智联投递反馈已确认该职位简历投递成功；未取得本次招呼回执（与同一招聘者已有会话时可能不重复发送），未自动补发",
                Some(String::new()),
            )))
        } else {
            Ok(Some(SendResult::new(
                SendStatus::Sent,
                "智联投递反馈已确认该职位简历投递成功；未重新投递",
                None,
            )))
        }
    }
}

#[async_trait]
impl PlatformAdapter for ZhaopinAdapter {
    fn platform(&self) -> Platform {
        Platform::Zhaopin
    }

    async fn ensure_logged_in(
        &self,
        page: &dyn PageHandle,
        timeout_secs: u32,
    ) -> Result<(), KuraError> {
        let cfg = Config::default();
        let url = page.url().await?;
        if Url::parse(&url)
            .map(|u| matches!(u.host_str(), Some("www.zhaopin.com") | Some("i.zhaopin.com")))
            .unwrap_or(false)
        {
            self.gate(page, false).await?;
        }
        if self.is_logged_in(page, &cfg).await? {
            return Ok(());
        }
        page.goto(JOBS_URL).await?;
        for _ in 0..12 {
            if self.is_logged_in(page, &cfg).await? {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        page.goto(LOGIN_URL).await?;
        page.show().await?;
        let deadline = Instant::now() + Duration::from_secs(timeout_secs as u64);
        let mut switched = false;
        while Instant::now() < deadline {
            self.gate(page, true).await?;
            if self.is_logged_in(page, &cfg).await? {
                return Ok(());
            }
            if !switched {
                let toggle = page
                    .evaluate(
                        "(() => { const e = document.querySelector('.zppp-panel-normal-bar__img'); if (!e || !e.getClientRects().length) return null; const r = e.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()",
                    )
                    .await?;
                if let (Some(x), Some(y)) = (
                    toggle.get("x").and_then(Value::as_f64),
                    toggle.get("y").and_then(Value::as_f64),
                ) {
                    let _ = page.click(x, y, MouseButton::Left).await;
                    switched = true;
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Err(KuraError::NeedsAttention(
            "等待智联扫码登录超时，请在求职浏览器中完成登录".to_string(),
        ))
    }

    async fn search(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        keyword: &str,
    ) -> Result<(), KuraError> {
        {
            let mut st = self.state.lock().unwrap();
            st.card_cache.clear();
            st.card_failures.clear();
            st.list_bindings.clear();
            st.completed_cards.clear();
            st.previous_processed.clear();
        }
        page.goto(JOBS_URL).await?;
        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        let search_sel = config
            .selectors
            .get("search_input")
            .cloned()
            .unwrap_or_else(|| ".query-sug__input".to_string());
        loop {
            self.gate(page, false).await?;
            if self.is_logged_in(page, config).await? {
                let vis = page
                    .evaluate_with_arg(
                        "sel => { const e = document.querySelector(sel); return !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden'); }",
                        json!(search_sel),
                    )
                    .await?
                    .as_bool()
                    .unwrap_or(false);
                if vis {
                    break;
                }
            }
            if Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged(
                    "未检测到智联登录后的职位搜索页".to_string(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        page.evaluate_with_arg(
            r#"args => {
  const inp = document.querySelector(args.sel);
  if (!inp) return false;
  inp.focus();
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set;
  if (setter) setter.call(inp, args.kw); else inp.value = args.kw;
  inp.dispatchEvent(new Event('input', { bubbles: true }));
  inp.dispatchEvent(new Event('change', { bubbles: true }));
  return true;
}"#,
            json!({ "sel": search_sel, "kw": keyword }),
        )
        .await?;

        self.begin_result_change(page).await?;
        let btn = page
            .evaluate(
                "(() => { const b = [...document.querySelectorAll('.query-sug__button')].filter(e => e.getClientRects().length); if (b.length !== 1) return { count: b.length }; const r = b[0].getBoundingClientRect(); return { count: 1, x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()",
            )
            .await?;
        if btn.get("count").and_then(Value::as_u64).unwrap_or(0) != 1 {
            return Err(KuraError::LayoutChanged("智联搜索按钮不唯一".to_string()));
        }
        page.click(
            btn.get("x").and_then(Value::as_f64).unwrap_or(0.0),
            btn.get("y").and_then(Value::as_f64).unwrap_or(0.0),
            MouseButton::Left,
        )
        .await?;

        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        loop {
            self.gate(page, false).await?;
            let url = page.url().await?;
            let q = parse_query_map(&url);
            let inp_val = page
                .evaluate_with_arg(
                    "sel => document.querySelector(sel)?.value || ''",
                    json!(search_sel),
                )
                .await?
                .as_str()
                .unwrap_or("")
                .to_string();
            if q.get("kw").map(Vec::as_slice) == Some(&[keyword.to_string()]) && inp_val == keyword
            {
                break;
            }
            if Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged("未确认智联搜索词生效".to_string()));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        self.state.lock().unwrap().keyword = Some(keyword.to_string());
        self.wait_results(page, config, true).await?;
        self.dismiss_search_tip(page).await?;
        self.select_city(page, config, &config.search.city).await?;

        let mut filters = config.search.filters.clone();
        if let Some(wanted) = requested_employment_type(config, keyword) {
            filters.entry("求职类型".to_string()).or_insert(wanted);
        }
        for (label, value) in &filters {
            if label == "工作区域" {
                self.select_city(page, config, value).await?;
            } else {
                self.select_filter(page, config, label, value).await?;
            }
        }
        self.wait_results(page, config, false).await
    }

    async fn iter_jobs(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        _keyword: &str,
    ) -> Result<Vec<Job>, KuraError> {
        self.gate(page, false).await?;
        let rows = self.card_states(page, config).await?;
        let mut jobs = Vec::new();
        let mut failed = 0usize;
        for row in &rows {
            let ver = row_version(row);
            if self
                .state
                .lock()
                .unwrap()
                .card_failures
                .get(&row.token)
                == Some(&ver)
            {
                failed += 1;
                continue;
            }
            match self.collect_card(page, config, row).await {
                Ok(job) => jobs.push(job),
                Err(e) => {
                    self.gate(page, false).await?;
                    failed += 1;
                    self.state
                        .lock()
                        .unwrap()
                        .card_failures
                        .insert(row.token.clone(), ver);
                    tracing::warn!(
                        target: "kura::zhaopin::card_skipped",
                        "已跳过无法确认身份的智联卡片“{}”：{}；未投递，继续核对其他职位",
                        if row.title.is_empty() { "未命名职位" } else { &row.title },
                        e.clean_message()
                    );
                }
            }
        }
        if failed > 0 && jobs.is_empty() {
            return Err(KuraError::LayoutChanged(
                "智联当前列表的职位身份均未能核对，请检查网页或重新预览".to_string(),
            ));
        }
        Ok(jobs)
    }

    async fn inspect_job(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<Job, KuraError> {
        if job.platform != Platform::Zhaopin || !job.job_id.starts_with("zhaopin:") {
            return Err(KuraError::LayoutChanged("目标不是智联职位".to_string()));
        }
        page.goto(&job.url).await?;
        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        let state = loop {
            self.gate(page, false).await?;
            let raw = page
                .evaluate(&format!("({ZHAOPIN_DETAIL_STATE_JS})(document.body)"))
                .await?;
            if let Ok(st) = serde_json::from_value::<DetailState>(raw) {
                if !st.title.is_empty() && !st.company.is_empty() && !st.description.is_empty() {
                    break st;
                }
            }
            if Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged(
                    "智联独立详情未显示完整的职位与公司".to_string(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        };
        Self::check_detail_identity(&state, job)?;

        let mut updated = job.clone();
        updated.salary = state.salary;
        updated.description = state.description;
        let mut tag_parts = Vec::new();
        for t in [&job.tags, &state.tags] {
            if !t.is_empty() && !tag_parts.contains(&t.as_str()) {
                tag_parts.push(t.as_str());
            }
        }
        updated.tags = tag_parts.join("\n");
        updated.benefits = state.benefits;
        updated.contacted = matches!(state.action.as_str(), "继续沟通" | "已投递" | "已申请");

        static EXP_RE: OnceLock<Regex> = OnceLock::new();
        static EDU_RE: OnceLock<Regex> = OnceLock::new();
        let exp_re = EXP_RE.get_or_init(|| Regex::new(r"经验不限|\d.*年").unwrap());
        let edu_re = EDU_RE
            .get_or_init(|| Regex::new(r"^(?:初中及以下|高中|中专/中技|大专|本科|硕士|MBA/EMBA|博士)$").unwrap());
        updated.experience = state
            .summary
            .lines()
            .find(|l| exp_re.is_match(l))
            .unwrap_or("")
            .to_string();
        updated.education = state
            .summary
            .lines()
            .find(|l| edu_re.is_match(l.trim()))
            .unwrap_or("")
            .to_string();
        Ok(updated)
    }

    async fn preflight(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<(), KuraError> {
        let state = self.read_detail_state(page, job).await?;
        if matches!(state.action.as_str(), "继续沟通" | "已投递" | "已申请") {
            return Err(KuraError::NeedsAttention(
                "智联显示已投递或已沟通，未重复提交".to_string(),
            ));
        }
        if state.action != "立即投递" {
            return Err(KuraError::LayoutChanged(
                "智联没有唯一可用的立即投递按钮".to_string(),
            ));
        }
        if !state.receipt.is_empty() {
            return Err(KuraError::LayoutChanged(
                "智联仍有上一次投递结果弹窗，请先处理".to_string(),
            ));
        }
        let apply_sel = config
            .selectors
            .get("apply")
            .cloned()
            .unwrap_or_else(|| ".summary-planes__action button".to_string());
        let btn = page
            .evaluate_with_arg(
                r#"sel => {
  const btns = [...document.querySelectorAll(sel)].filter(e => e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden');
  if (btns.length !== 1) return { count: btns.length };
  const r = btns[0].getBoundingClientRect();
  return { count: 1, disabled: !!btns[0].disabled, x: r.left + r.width / 2, y: r.top + r.height / 2 };
}"#,
                json!(apply_sel),
            )
            .await?;
        if btn.get("count").and_then(Value::as_u64).unwrap_or(0) != 1 {
            return Err(KuraError::LayoutChanged(
                "智联立即投递按钮不唯一".to_string(),
            ));
        }
        if btn.get("disabled").and_then(Value::as_bool) == Some(true) {
            return Err(KuraError::ClickNotDispatched(
                "智联立即投递按钮不可操作".to_string(),
            ));
        }
        page.show().await?;
        Ok(())
    }

    async fn greet(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        message: Option<&str>,
        config: &Config,
    ) -> Result<SendResult, KuraError> {
        let custom = config.message.mode != MessageMode::Platform;
        let msg = message.unwrap_or("");
        if custom {
            self.greetings
                .verify(page, &job.job_id, msg, config.browser.timeout_seconds)
                .await?;
        }
        if let Err(e) = self.preflight(page, job, config).await {
            if matches!(e, KuraError::NeedsAttention(ref s) if s.contains("已投递或已沟通")) {
                return Ok(SendResult::new(
                    SendStatus::Contacted,
                    "智联显示已投递或已沟通，未重复提交",
                    None,
                ));
            }
            return Err(KuraError::ContactNotStarted(format!(
                "智联发送前复核失败，尚未点击投递：{}",
                e.clean_message()
            )));
        }

        let apply_sel = config
            .selectors
            .get("apply")
            .cloned()
            .unwrap_or_else(|| ".summary-planes__action button".to_string());
        let token = format!("kura-zp-apply-{}", uuid::Uuid::new_v4().simple());
        let armed = page
            .evaluate_with_arg(
                r#"expected => {
  const btns = [...document.querySelectorAll(expected.sel)].filter(e => e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden');
  if (btns.length !== 1) return null;
  const e = btns[0];
  const title = document.querySelector('.summary-planes__title');
  const company = document.querySelector('.company-info__name');
  e[Symbol.for('deliverdesk.actionGuard')] = () =>
    location.origin + location.pathname === expected.url &&
    title === document.querySelector('.summary-planes__title') &&
    company === document.querySelector('.company-info__name') &&
    title?.innerText.trim() === expected.title &&
    company?.innerText.trim() === expected.company &&
    e.innerText.trim() === '立即投递';
  e.setAttribute('data-kura-target', expected.token);
  e.addEventListener('click', event => {
    if (!e[Symbol.for('deliverdesk.actionGuard')]()) { event.preventDefault(); event.stopImmediatePropagation(); }
  }, { capture: true, once: true });
  const r = e.getBoundingClientRect();
  return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
}"#,
                json!({
                    "sel": apply_sel,
                    "url": job.url,
                    "title": job.title,
                    "company": job.company,
                    "token": token,
                }),
            )
            .await?;
        let (Some(bx), Some(by)) = (
            armed.get("x").and_then(Value::as_f64),
            armed.get("y").and_then(Value::as_f64),
        ) else {
            return Err(KuraError::ContactNotStarted(
                "智联立即投递按钮消失，确认未点击".to_string(),
            ));
        };
        if let Err(e) = page.click_guarded(&token, bx, by).await {
            if e.is_not_dispatched() {
                return Err(KuraError::ContactNotStarted(format!(
                    "智联投递按钮不可操作，确认未发出点击：{}",
                    e.clean_message()
                )));
            }
            return Err(e);
        }

        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        while Instant::now() < deadline {
            let state = self.read_detail_state(page, job).await?;
            if state.receipt == "已向对方发送简历和打招呼语"
                && state.action == "继续沟通"
                && !state.greeting.is_empty()
            {
                let result = if custom && state.greeting != msg {
                    SendResult::new(
                        SendStatus::Partial,
                        format!(
                            "智联已投递简历，但实际招呼与本岗位原文不一致；请到网站核对，不会补发。实际招呼：{}",
                            state.greeting
                        ),
                        None,
                    )
                } else {
                    SendResult::new(
                        SendStatus::Sent,
                        if custom {
                            "智联确认已向该职位发送在线简历，招呼原文核对一致"
                        } else {
                            "智联确认已向该职位发送在线简历和平台招呼"
                        },
                        Some(state.greeting),
                    )
                };
                // Cleanup close failure must never downgrade a confirmed delivery.
                if let Ok(close) = page
                    .evaluate(
                        "(() => { const e = document.querySelector('.deliver-greeting-modal__btn--secondary'); if (!e || !e.getClientRects().length) return null; const r = e.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()",
                    )
                    .await
                {
                    if let (Some(cx), Some(cy)) = (
                        close.get("x").and_then(Value::as_f64),
                        close.get("y").and_then(Value::as_f64),
                    ) {
                        let _ = page.click(cx, cy, MouseButton::Left).await;
                    }
                }
                return Ok(result);
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }

        if let Some(recovered) = self
            .delivery_receipt_with_expected(
                page,
                job,
                if custom { Some(msg) } else { None },
                config.browser.timeout_seconds,
            )
            .await?
        {
            return Ok(recovered);
        }
        Ok(SendResult::new(
            SendStatus::Unknown,
            "已点击智联投递，但未取得该职位的明确成功回执；保留待核对记录，不会自动重投",
            None,
        ))
    }

    async fn verify_approved_job(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        _config: &Config,
    ) -> Result<(), KuraError> {
        let state = self.read_detail_state(page, job).await?;
        let (live_id, live_url) = canonical_job_url(&state.url)?;
        let valid = live_id == job.job_id
            && live_url == job.url
            && state.title.trim() == job.title.trim()
            && state.company.trim() == job.company.trim()
            && (job.description.trim().is_empty()
                || description_hash(&state.description) == description_hash(&job.description));
        if !valid {
            return Err(KuraError::NeedsAttention(
                "职位名称、公司、公开链接或职责与批准快照不一致，未投递其他职位".to_string(),
            ));
        }
        Ok(())
    }

    async fn delivery_receipt(
        &self,
        page: &dyn PageHandle,
        job: &Job,
    ) -> Result<SendResult, KuraError> {
        let cfg = Config::default();
        Ok(self
            .delivery_receipt_with_expected(page, job, None, cfg.browser.timeout_seconds)
            .await?
            .unwrap_or_else(|| {
                SendResult::new(
                    SendStatus::Unknown,
                    "未取得该智联职位的明确投递回执；请人工核对",
                    None,
                )
            }))
    }

    async fn read_conversation(
        &self,
        _page: &dyn PageHandle,
        _job: &Job,
        _config: &Config,
    ) -> Result<ConversationData, KuraError> {
        Err(KuraError::NeedsAttention(
            "智联招聘暂不支持消息回复读取，请在网页内处理".to_string(),
        ))
    }

    async fn send_custom(
        &self,
        _page: &dyn PageHandle,
        _job: &Job,
        _text: &str,
        _config: &Config,
    ) -> Result<SendResult, KuraError> {
        Err(KuraError::NeedsAttention(
            "智联招聘暂不支持自定义消息回复，请在网页内处理".to_string(),
        ))
    }

    async fn inbox_scan(
        &self,
        _page: &dyn PageHandle,
        _config: &Config,
        _limit: usize,
    ) -> Result<Vec<InboxEntry>, KuraError> {
        Err(KuraError::NeedsAttention(
            "智联招聘暂不支持会话列表扫描，请在网页内处理".to_string(),
        ))
    }

    async fn diagnostics(&self, page: &dyn PageHandle) -> Result<Value, KuraError> {
        let url = page.url().await.unwrap_or_default();
        let clean_url = Url::parse(&url)
            .ok()
            .and_then(|u| Some(format!("{}://{}{}", u.scheme(), u.host_str()?, u.path())))
            .unwrap_or(url);
        let list_diag = self
            .state
            .lock()
            .unwrap()
            .list_identity_diagnostic
            .clone()
            .unwrap_or_else(|| json!({ "available": false }));
        Ok(json!({
            "url": clean_url,
            "job_list_identity": list_diag,
        }))
    }

    async fn cleanup(&self, page: &dyn PageHandle) -> Result<(), KuraError> {
        if self.greetings.settings().restore.is_some() {
            let _ = self.greetings.restore(page, 15).await;
        }
        let _ = clean_error_text;
        Ok(())
    }
}
