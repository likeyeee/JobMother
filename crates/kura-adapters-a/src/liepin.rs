//! 猎聘 adapter ported with 100% behavioral parity from `src/boss_cli/liepin.py`.

use crate::common::{description_hash, parse_query_map, percent_encode_strict, utf16_len};
use crate::js_scripts::{
    liepin_result_batch_js, LIEPIN_CITY_DIAGNOSTIC_JS, LIEPIN_CITY_SEARCH_JS,
    LIEPIN_DETAIL_SCRIPT_JS, LIEPIN_DOM_JS, LIEPIN_FILTER_CONTROL_JS,
};
use crate::liepin_api::{LiepinChatClient, LiepinTransport as ApiTransport};
use crate::liepin_chat::{
    bind_chat, build_api_context, build_web_context, chat_header, history_messages,
    inspect_bound_chat_job, map_api_error, read_dom_chat_state, same_visible_turn, scan_api_inbox,
    scan_web_inbox, send_reply_by_transport, LiepinChatBinding, LiepinReplyState,
};
use crate::liepin_search::{
    canonical_query_url, query_hash, validate_capture_state, CaptureReadState, CaptureReceipt,
};
use async_trait::async_trait;
use chrono::{DateTime, Local, NaiveTime, Timelike};
use kura_types::config::{Config, LiepinTransport, MessageMode};
use kura_types::error::{KuraError, SendResult, SendStatus};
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
use uuid::Uuid;

pub const JOBS_URL: &str = "https://www.liepin.com/zhaopin/";
pub const CARDS_SELECTOR: &str =
    r#"div[class*="jobCardPcContainer"], div[class*="job-card-pc-container"]"#;
pub const PROFILE_SELECTOR: &str = "#header-quick-menu-user-info .header-quick-menu-username";
pub const IM_SELECTOR: &str = ".im-ui-chat-container";

pub fn filter_site_name(label: &str) -> &str {
    match label {
        "城市" => "城市",
        "薪资待遇" => "薪资",
        "工作经验" => "经验",
        "学历要求" => "学历",
        "公司规模" => "企业规模",
        "公司性质" => "企业性质",
        "融资阶段" => "融资阶段",
        "职位来源" => "职位类型",
        "公司行业" => "行业",
        other => other,
    }
}

pub fn liepin_identity(kind: &str, raw_id: &str) -> Result<String, KuraError> {
    if (kind != "1" && kind != "2")
        || raw_id.is_empty()
        || !raw_id.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(KuraError::LayoutChanged(
            "猎聘未提供明确的职位 ID 与职位类型，未发起沟通".to_string(),
        ));
    }
    Ok(format!("liepin:{kind}:{raw_id}"))
}

// A listing can show the legal name and the detail page the brand. The
// listing name was retained only after both pages proved the same company ID.
// It is never sufficient to guess an alias from a common substring.
pub(crate) fn chat_company_matches(job: &Job, header: &str, live_id: &str) -> bool {
    if header.is_empty() || job.company.trim().is_empty() {
        return false;
    }
    let stored_id = job
        .extra
        .get("liepin_company_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !live_id.is_empty() && !stored_id.is_empty() && live_id != stored_id {
        return false;
    }
    if header == job.company {
        return true;
    }
    live_id == stored_id
        && !stored_id.is_empty()
        && stored_id.len() <= 20
        && !stored_id.starts_with('0')
        && stored_id.bytes().all(|b| b.is_ascii_digit())
        && job.extra.get("listed_company").and_then(Value::as_str) == Some(header)
        && job.company.chars().count() >= 4
        && header.contains(&job.company)
}

/// Whole-city / separator boundary matcher (`liepin.py::city_matches`).
pub fn city_matches(location: &str, city: &str) -> bool {
    let city = city.split_whitespace().collect::<Vec<_>>().join(" ");
    let location = location.split_whitespace().collect::<Vec<_>>().join(" ");
    if matches!(city.as_str(), "全国" | "不限") {
        return true;
    }
    !city.is_empty()
        && (location == city
            || location.starts_with(&format!("{city}-"))
            || location.starts_with(&format!("{city}·"))
            || location.starts_with(&format!("{city} ")))
}

/// Recognize the first automatic outgoing opener sent by Liepin when opening chat.
pub fn is_site_opening(
    title: &str,
    opening: &str,
    opening_time: &str,
    opened_at: DateTime<Local>,
    now: DateTime<Local>,
) -> bool {
    if opening.is_empty() {
        return false;
    }
    static WS_RE: OnceLock<Regex> = OnceLock::new();
    static TPL1_RE: OnceLock<Regex> = OnceLock::new();
    static TPL2_RE: OnceLock<Regex> = OnceLock::new();
    static CLOCK_RE: OnceLock<Regex> = OnceLock::new();
    let ws = WS_RE.get_or_init(|| Regex::new(r"\s+").unwrap());
    let tpl1 = TPL1_RE.get_or_init(|| Regex::new(r"^请问(.+?)岗位还在招人吗[？?]?$").unwrap());
    let tpl2 = TPL2_RE.get_or_init(|| {
        Regex::new(r"^您好[！!，,。]?我对贵公司发布的(.+?)很感兴趣[，,。]期待进一步了解[。.!！]?$").unwrap()
    });
    let compact = ws.replace_all(opening, "");
    let title_compact = ws.replace_all(title, "");
    let matched_job = tpl1
        .captures(&compact)
        .or_else(|| tpl2.captures(&compact))
        .map(|c| c[1].to_string());
    let is_template = matched_job.is_some();
    if let Some(ref tpl_title) = matched_job {
        if tpl_title != &title_compact {
            return false;
        }
    }
    if opening_time.is_empty() {
        return is_template;
    }
    let clock_re = CLOCK_RE.get_or_init(|| Regex::new(r"^(?:今天\s*)?([01]?\d|2[0-3]):([0-5]\d)$").unwrap());
    let Some(caps) = clock_re.captures(opening_time) else {
        return false;
    };
    let (Ok(h), Ok(m)) = (caps[1].parse::<u32>(), caps[2].parse::<u32>()) else {
        return false;
    };
    let Some(nt) = NaiveTime::from_hms_opt(h, m, 0) else {
        return false;
    };
    let Some(minute) = now.date_naive().and_time(nt).and_local_timezone(Local).single() else {
        return false;
    };
    let opened_floor = opened_at
        .with_second(0)
        .and_then(|d| d.with_nanosecond(0))
        .unwrap_or(opened_at);
    minute >= opened_floor && minute <= now
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct LiepinCardRow {
    #[serde(default)]
    url: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    company: String,
    #[serde(default)]
    company_id: String,
    #[serde(default)]
    salary: String,
    #[serde(default)]
    location: String,
    #[serde(default)]
    recruiter: String,
    #[serde(default)]
    tags: String,
    #[serde(default)]
    contacted: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct LiepinDetailData {
    #[serde(default)]
    id: String,
    #[serde(default)]
    kind: String,
    #[serde(default, rename = "identityConflict")]
    identity_conflict: bool,
    #[serde(default)]
    unavailable: bool,
    #[serde(default)]
    company_id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    company: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    salary: String,
    #[serde(default)]
    recruiter: String,
    #[serde(default)]
    external: bool,
}

#[derive(Debug, Clone, Default)]
struct LiepinState {
    search_keyword: String,
    pinned_city: Option<String>,
    live_urls: HashMap<String, String>,
    search_receipts: Vec<(String, String)>,
    filter_bindings: HashMap<String, String>,
    result_generation: Option<String>,
    search_started: bool,
    query_capture_active: bool,
    query_fingerprint: Option<String>,
    capture_seq: u64,
    prepared: Option<(String, String, Value)>, // (job_id, contact_token, source)
    greeting_binding: Option<(String, String, bool)>, // (job_id, token, require_contact)
}

pub struct LiepinAdapter {
    driver: Option<Arc<dyn BrowserDriver>>,
    detail_tab: Mutex<Option<Arc<dyn PageHandle>>>,
    state: Mutex<LiepinState>,
    reply_state: Mutex<LiepinReplyState>,
}

impl Default for LiepinAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl LiepinAdapter {
    pub fn new() -> Self {
        Self {
            driver: None,
            detail_tab: Mutex::new(None),
            state: Mutex::new(LiepinState::default()),
            reply_state: Mutex::new(LiepinReplyState::default()),
        }
    }

    pub fn with_driver(driver: Arc<dyn BrowserDriver>) -> Self {
        Self {
            driver: Some(driver),
            detail_tab: Mutex::new(None),
            state: Mutex::new(LiepinState::default()),
            reply_state: Mutex::new(LiepinReplyState::default()),
        }
    }

    /// Inject a custom `LiepinChatClient` (e.g. for unit tests of all 3 reply transports).
    pub fn with_api_client(client: Arc<LiepinChatClient>) -> Self {
        let adapter = Self::new();
        adapter.reply_state.lock().unwrap().client = Some(client);
        adapter
    }

    pub fn with_api_transport(transport: Arc<dyn ApiTransport>) -> Self {
        Self::with_api_client(Arc::new(LiepinChatClient::new(transport)))
    }

    pub fn set_expected_context(&self, fingerprint: Option<String>) {
        self.reply_state.lock().unwrap().last_expected_context = fingerprint;
    }

    pub fn register_chat_binding(&self, page_id: &str, binding: LiepinChatBinding) {
        self.reply_state
            .lock()
            .unwrap()
            .bindings
            .insert(page_id.to_string(), binding);
    }

    pub fn register_contact(&self, contact_id: &str, row: serde_json::Map<String, Value>) {
        self.reply_state
            .lock()
            .unwrap()
            .contacts
            .insert(contact_id.to_string(), row);
    }

    pub async fn gate(&self, page: &dyn PageHandle) -> Result<(), KuraError> {
        if page.is_closed().await {
            return Err(KuraError::NeedsAttention(
                "猎聘页面已关闭，请打开求职浏览器".to_string(),
            ));
        }
        let url = page.url().await?;
        let parsed = Url::parse(&url).ok();
        let host = parsed.as_ref().and_then(|u| u.host_str()).unwrap_or("");
        if host == "safe.liepin.com" {
            return Err(KuraError::NeedsAttention(
                "猎聘要求安全验证，请在求职浏览器手动处理后重新运行".to_string(),
            ));
        }
        if !host.is_empty() && host != "liepin.com" && !host.ends_with(".liepin.com") {
            return Err(KuraError::NeedsAttention(
                "页面已离开猎聘，请检查求职浏览器".to_string(),
            ));
        }
        if parsed
            .as_ref()
            .map(|u| u.path().contains("/login"))
            .unwrap_or(false)
        {
            return Err(KuraError::NeedsAttention(
                "猎聘登录已失效，请在求职浏览器重新登录".to_string(),
            ));
        }
        let probe = page
            .evaluate(
                r#"(() => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  const challenge = [...document.querySelectorAll('iframe[src*="captcha"], iframe[src*="verify"], .nc_wrapper')].some(vis);
  return { text: document.body?.innerText || '', challenge };
})()"#,
            )
            .await?;
        if probe.get("challenge").and_then(Value::as_bool) == Some(true) {
            return Err(KuraError::NeedsAttention(
                "猎聘要求安全验证，请手动处理".to_string(),
            ));
        }
        static GATE_RE: OnceLock<Regex> = OnceLock::new();
        let re = GATE_RE.get_or_init(|| {
            Regex::new(r"(?m)^(?:安全验证|请完成验证|访问过于频繁.*|操作过于频繁.*|.*今日.*沟通.*上限.*|.*沟通次数.*用完.*)$").unwrap()
        });
        let text = probe.get("text").and_then(Value::as_str).unwrap_or("");
        if re.is_match(text) {
            return Err(KuraError::NeedsAttention(
                "猎聘要求验证或已达到沟通限制，请检查求职浏览器".to_string(),
            ));
        }
        Ok(())
    }

    async fn navigate(&self, page: &dyn PageHandle, url: &str) -> Result<(), KuraError> {
        let res = page.goto(url).await;
        if let Ok(cur) = page.url().await {
            if Url::parse(&cur)
                .map(|u| u.host_str() == Some("safe.liepin.com"))
                .unwrap_or(false)
            {
                self.gate(page).await?;
            }
        }
        res
    }

    pub async fn is_logged_in(
        &self,
        page: &dyn PageHandle,
        config: &Config,
    ) -> Result<bool, KuraError> {
        let url = page.url().await?;
        let host_ok = Url::parse(&url)
            .map(|u| matches!(u.host_str(), Some("www.liepin.com") | Some("c.liepin.com")))
            .unwrap_or(false);
        if !host_ok {
            return Ok(false);
        }
        let sel = config
            .selectors
            .get("profile")
            .cloned()
            .unwrap_or_else(|| PROFILE_SELECTOR.to_string());
        let val = page
            .evaluate_with_arg(
                "sel => [...document.querySelectorAll(sel)].some(n => n.getClientRects().length && getComputedStyle(n).visibility !== 'hidden')",
                json!(sel),
            )
            .await?;
        Ok(val.as_bool().unwrap_or(false))
    }

    async fn start_query_capture(&self, page: &dyn PageHandle) -> Result<(), KuraError> {
        let ok = page.reset_capture("liepin").await?;
        if !ok {
            return Err(KuraError::NeedsAttention(
                "猎聘查询回执监听未就绪，未开始扫描".to_string(),
            ));
        }
        let mut st = self.state.lock().unwrap();
        st.query_capture_active = true;
        st.capture_seq = 0;
        Ok(())
    }

    async fn read_query_capture(
        &self,
        page: &dyn PageHandle,
    ) -> Result<CaptureReadState, KuraError> {
        let events = page.read_capture("liepin", 0).await?;
        let Some(last) = events.last() else {
            return Err(KuraError::NeedsAttention(
                "猎聘查询回执监听已失联，请重新开始扫描".to_string(),
            ));
        };
        self.state.lock().unwrap().capture_seq = last.seq;
        validate_capture_state(&last.payload).ok_or_else(|| {
            KuraError::NeedsAttention("猎聘查询回执格式不完整，未继续扫描".to_string())
        })
    }

    async fn query_receipt(
        &self,
        page: &dyn PageHandle,
        after_request: Option<u64>,
    ) -> Result<(CaptureReadState, Option<CaptureReceipt>, String), KuraError> {
        let state = self.read_query_capture(page).await?;
        let address = page.url().await?;
        let expected = canonical_query_url(&address).ok_or_else(|| {
            KuraError::NeedsAttention("猎聘搜索地址的条件无法唯一确认，未继续扫描".to_string())
        })?;
        let receipt = state.receipt.clone().filter(|r| {
            !state.pending
                && r.query == expected
                && after_request.map(|a| r.request > a).unwrap_or(true)
        });
        Ok((state, receipt, address))
    }

    pub async fn select_other_city(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        city: &str,
    ) -> Result<(), KuraError> {
        let token = Uuid::new_v4().simple().to_string();
        let _ = page
            .evaluate_with_arg(
                &format!("args => ({LIEPIN_CITY_DIAGNOSTIC_JS})(document.body, args)"),
                json!({ "city": city, "token": token, "mode": "capture" }),
            )
            .await;

        let res = self.choose_other_city(page, config, city, &token).await;
        if res.is_err() {
            if let Ok(diag) = page
                .evaluate_with_arg(
                    &format!("args => ({LIEPIN_CITY_DIAGNOSTIC_JS})(document.body, args)"),
                    json!({ "city": city, "token": token, "mode": "read" }),
                )
                .await
            {
                tracing::warn!(target: "kura::liepin::city_diag", "{diag}");
            }
        }
        let _ = page
            .evaluate_with_arg(
                &format!("args => ({LIEPIN_CITY_SEARCH_JS})(document.body, args)"),
                json!({ "city": city, "token": token, "mode": "release" }),
            )
            .await;
        let _ = page
            .evaluate_with_arg(
                &format!("args => ({LIEPIN_CITY_DIAGNOSTIC_JS})(document.body, args)"),
                json!({ "city": city, "token": token, "mode": "release" }),
            )
            .await;
        res
    }

    async fn choose_other_city(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        city: &str,
        token: &str,
    ) -> Result<(), KuraError> {
        let entry = page
            .evaluate(
                r#"(() => {
  const els = [...document.querySelectorAll('#filter-option-other-city')].filter(n => n.getClientRects().length && getComputedStyle(n).visibility === 'visible');
  if (els.length !== 1) return { count: els.length };
  const r = els[0].getBoundingClientRect();
  return { count: 1, x: r.left + r.width / 2, y: r.top + r.height / 2 };
})()"#,
            )
            .await?;
        if entry.get("count").and_then(Value::as_u64).unwrap_or(0) != 1 {
            return Err(KuraError::LayoutChanged("猎聘其他城市入口不唯一".to_string()));
        }
        let start = page
            .evaluate_with_arg(
                &format!("args => ({LIEPIN_CITY_SEARCH_JS})(document.querySelector('#filter-option-other-city'), args)"),
                json!({ "city": city, "token": token, "mode": "start" }),
            )
            .await?;
        if let Some(err) = start.get("error").and_then(Value::as_str) {
            return Err(KuraError::LayoutChanged(format!("猎聘{err}，未继续城市选择")));
        }
        page.click(
            entry.get("x").and_then(Value::as_f64).unwrap_or(0.0),
            entry.get("y").and_then(Value::as_f64).unwrap_or(0.0),
            MouseButton::Left,
        )
        .await?;

        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        loop {
            self.gate(page).await?;
            let ready = page
                .evaluate_with_arg(
                    r#"city => {
  const shown = n => !!(n.getClientRects().length && getComputedStyle(n).visibility === 'visible');
  document.body.querySelectorAll('[data-kura-liepin-city-dialog]').forEach(n => n.removeAttribute('data-kura-liepin-city-dialog'));
  if (![...document.body.querySelectorAll('.ant-modal, .ant-popover, [role="dialog"]')].some(shown)) {
    const inputs = [...document.body.querySelectorAll('input[placeholder="搜索城市"]')].filter(shown);
    for (const input of inputs) {
      for (let node = input.parentElement; node && node !== document.body; node = node.parentElement) {
        const texts = [...node.querySelectorAll('*')].filter(shown).map(n => n.textContent.trim());
        if (['请选择城市', '国内', '海外'].every(t => texts.includes(t))) {
          node.setAttribute('data-kura-liepin-city-dialog', ''); break;
        }
      }
    }
  }
  const popups = [...document.querySelectorAll('.ant-modal, .ant-popover, [role="dialog"], [data-kura-liepin-city-dialog]')].filter(shown);
  if (popups.length !== 1) return false;
  const p = popups[0];
  return [...p.querySelectorAll('input[placeholder*="城市"], input[placeholder*="搜索"]')].some(shown)
    || [...p.querySelectorAll('*')].some(n => shown(n) && (n.innerText || '').trim() === city);
}"#,
                    json!(city),
                )
                .await?
                .as_bool()
                .unwrap_or(false);
            if ready {
                break;
            }
            if Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged(
                    "猎聘城市选择窗口尚未就绪，请在求职浏览器检查".to_string(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }

        let bound = page
            .evaluate_with_arg(
                &format!(
                    r#"args => {{
  const shown = n => !!(n.getClientRects().length && getComputedStyle(n).visibility === 'visible');
  const p = [...document.querySelectorAll('.ant-modal, .ant-popover, [role="dialog"], [data-kura-liepin-city-dialog]')].filter(shown)[0];
  return ({LIEPIN_CITY_SEARCH_JS})(p, args);
}}"#
                ),
                json!({ "city": city, "token": token, "mode": "bind" }),
            )
            .await?;
        if let Some(err) = bound.get("error").and_then(Value::as_str) {
            return Err(KuraError::LayoutChanged(format!("猎聘{err}，未继续城市选择")));
        }

        if bound.get("search").and_then(Value::as_bool) == Some(true) {
            let input_sel = format!(r#"[data-kura-liepin-city-action="{token}-input"]"#);
            page.evaluate_with_arg(
                r#"args => {
  const inp = document.querySelector(args.sel);
  if (!inp) return false;
  inp.focus();
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set;
  if (setter) setter.call(inp, args.city); else inp.value = args.city;
  inp.dispatchEvent(new Event('input', { bubbles: true }));
  inp.dispatchEvent(new Event('change', { bubbles: true }));
  return true;
}"#,
                json!({ "sel": input_sel, "city": city }),
            )
            .await?;

            let cand_deadline =
                Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
            loop {
                self.gate(page).await?;
                let rdy = page
                    .evaluate_with_arg(
                        &format!("args => ({LIEPIN_CITY_SEARCH_JS})(document.body, args)"),
                        json!({ "city": city, "token": token, "mode": "ready" }),
                    )
                    .await?;
                if let Some(err) = rdy.get("error").and_then(Value::as_str) {
                    return Err(KuraError::LayoutChanged(format!("猎聘{err}，未继续城市选择")));
                }
                if rdy.get("ready").and_then(Value::as_bool) == Some(true) {
                    break;
                }
                if Instant::now() >= cand_deadline {
                    return Err(KuraError::LayoutChanged(
                        "猎聘目标城市搜索结果尚未就绪，未选择历史城市".to_string(),
                    ));
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        } else {
            let leg = page
                .evaluate_with_arg(
                    &format!(
                        r#"args => {{
  const shown = n => !!(n.getClientRects().length && getComputedStyle(n).visibility === 'visible');
  const history = n => !!n.closest('.antd-lp-city-history,.ant-lp-city-history,[class*="city-history"]');
  const popups = [...document.querySelectorAll('.ant-modal, .ant-popover, [role="dialog"], [data-kura-liepin-city-dialog]')].filter(shown);
  if (popups.length !== 1) return {{ error: '原城市窗口不唯一' }};
  const matches = [...popups[0].querySelectorAll('*')].filter(n =>
    shown(n) && !history(n) && !n.children.length && (n.innerText || '').trim() === args.city);
  let target = matches.length === 1 ? matches[0] : null;
  if (!target && matches.length > 1) {{
    const prov = matches.filter(n => {{
      const parts = (n.parentElement?.innerText || '').replace(/\s+/g, '').split('·');
      return parts.length === 2 && parts[0] && parts[1] === args.city.replace(/\s+/g, '');
    }});
    if (prov.length === 1) target = prov[0];
  }}
  if (!target) return {{ error: '猎聘目标城市不唯一或缺失' }};
  return ({LIEPIN_CITY_SEARCH_JS})(target, args);
}}"#
                    ),
                    json!({ "city": city, "token": token, "mode": "legacy" }),
                )
                .await?;
            if let Some(err) = leg.get("error").and_then(Value::as_str) {
                return Err(KuraError::LayoutChanged(err.to_string()));
            }
        }

        let row_pt = page
            .evaluate_with_arg(
                r#"sel => { const e = document.querySelector(sel); if (!e) return null; const r = e.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; }"#,
                json!(format!(r#"[data-kura-liepin-city-action="{token}-row"]"#)),
            )
            .await?;
        let (Some(rx), Some(ry)) = (
            row_pt.get("x").and_then(Value::as_f64),
            row_pt.get("y").and_then(Value::as_f64),
        ) else {
            return Err(KuraError::LayoutChanged("未找到目标城市候选行".to_string()));
        };
        page.click_guarded(&format!("{token}-row"), rx, ry).await?;

        let conf = page
            .evaluate_with_arg(
                &format!("args => ({LIEPIN_CITY_SEARCH_JS})(document.body, args)"),
                json!({ "city": city, "token": token, "mode": "confirm" }),
            )
            .await?;
        if conf.get("ready").and_then(Value::as_bool) == Some(true) {
            if let Ok(pt) = page
                .evaluate_with_arg(
                    r#"sel => { const e = document.querySelector(sel); if (!e) return null; const r = e.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; }"#,
                    json!(format!(r#"[data-kura-liepin-city-action="{token}-confirm"]"#)),
                )
                .await
            {
                if let (Some(cx), Some(cy)) = (
                    pt.get("x").and_then(Value::as_f64),
                    pt.get("y").and_then(Value::as_f64),
                ) {
                    page.click_guarded(&format!("{token}-confirm"), cx, cy)
                        .await?;
                }
            }
        }

        let mut whole_clicked = false;
        let sel_deadline =
            Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        loop {
            self.gate(page).await?;
            if !whole_clicked {
                let whole = page
                    .evaluate_with_arg(
                        &format!("args => ({LIEPIN_CITY_SEARCH_JS})(document.body, args)"),
                        json!({ "city": city, "token": token, "mode": "whole" }),
                    )
                    .await?;
                if whole.get("applied").and_then(Value::as_bool) == Some(true) {
                    break;
                }
                if whole.get("ready").and_then(Value::as_bool) == Some(true) {
                    if let Ok(pt) = page
                        .evaluate_with_arg(
                            r#"sel => { const e = document.querySelector(sel); if (!e) return null; const r = e.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; }"#,
                            json!(format!(r#"[data-kura-liepin-city-action="{token}-whole"]"#)),
                        )
                        .await
                    {
                        if let (Some(wx), Some(wy)) = (
                            pt.get("x").and_then(Value::as_f64),
                            pt.get("y").and_then(Value::as_f64),
                        ) {
                            page.click_guarded(&format!("{token}-whole"), wx, wy)
                                .await?;
                            whole_clicked = true;
                        }
                    }
                }
            }
            let applied = page
                .evaluate_with_arg(
                    r#"city => [...document.querySelectorAll('[data-key="dq"].selected, #filter-option-other-city')]
  .some(n => n.getClientRects().length && (n.innerText || '').trim() === city)"#,
                    json!(city),
                )
                .await?
                .as_bool()
                .unwrap_or(false);
            if applied {
                break;
            }
            if Instant::now() >= sel_deadline {
                return Err(KuraError::LayoutChanged(format!(
                    "猎聘未确认城市“{city}”，未开始投递"
                )));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        self.state
            .lock()
            .unwrap()
            .search_receipts
            .push(("城市".to_string(), city.to_string()));
        Ok(())
    }

    pub async fn select_filter(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        label: &str,
        value: &str,
    ) -> Result<(), KuraError> {
        let token = Uuid::new_v4().simple().to_string();
        let site_label = filter_site_name(label);

        let eval_filter = |mode: &'static str| {
            let arg = json!({
                "mode": mode,
                "label": site_label,
                "value": value,
                "token": token,
            });
            async move {
                self.gate(page).await?;
                let res = page
                    .evaluate_with_arg(
                        &format!("args => ({LIEPIN_FILTER_CONTROL_JS})(document.body, args)"),
                        arg,
                    )
                    .await?;
                if let Some(err) = res.get("error").and_then(Value::as_str) {
                    return Err(KuraError::LayoutChanged(format!(
                        "猎聘筛选“{label}：{value}”：{err}，未继续操作"
                    )));
                }
                Ok(res)
            }
        };

        let mut found = eval_filter("locate").await?;
        if found.get("found").and_then(Value::as_bool) != Some(true) && label != "城市" {
            let expand = page
                .evaluate(
                    r#"(() => {
  const els = [...document.querySelectorAll('*')].filter(e =>
    e.getClientRects().length && getComputedStyle(e).visibility === 'visible' && !e.children.length && (e.innerText || '').trim() === '更多筛选');
  if (els.length !== 1) return null;
  const r = els[0].getBoundingClientRect();
  return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
})()"#,
                )
                .await?;
            if let (Some(ex), Some(ey)) = (
                expand.get("x").and_then(Value::as_f64),
                expand.get("y").and_then(Value::as_f64),
            ) {
                page.click(ex, ey, MouseButton::Left).await?;
                found = eval_filter("locate").await?;
            }
        }
        if found.get("found").and_then(Value::as_bool) != Some(true) && label == "城市" {
            return self.select_other_city(page, config, value).await;
        }
        if found.get("found").and_then(Value::as_bool) != Some(true) {
            return Err(KuraError::LayoutChanged(format!(
                "无法唯一定位猎聘筛选“{label}：{value}”，请检查网站筛选区域"
            )));
        }

        if found.get("open").and_then(Value::as_bool) == Some(true) {
            let open_pt = page
                .evaluate_with_arg(
                    r#"sel => { const e = document.querySelector(sel); if (!e) return null; const r = e.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; }"#,
                    json!(format!(r#"[data-kura-liepin-filter-action="{token}-open"]"#)),
                )
                .await?;
            page.click_guarded(
                &format!("{token}-open"),
                open_pt.get("x").and_then(Value::as_f64).unwrap_or(0.0),
                open_pt.get("y").and_then(Value::as_f64).unwrap_or(0.0),
            )
            .await?;

            let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
            loop {
                let opt = eval_filter("option").await?;
                if opt.get("ready").and_then(Value::as_bool) == Some(true) {
                    break;
                }
                if Instant::now() >= deadline {
                    return Err(KuraError::LayoutChanged(format!(
                        "猎聘{label}关联下拉菜单未提供唯一选项“{value}”，未继续操作"
                    )));
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            let act_pt = page
                .evaluate_with_arg(
                    r#"sel => { const e = document.querySelector(sel); if (!e) return null; const r = e.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; }"#,
                    json!(format!(r#"[data-kura-liepin-filter-action="{token}-option"]"#)),
                )
                .await?;
            page.click_guarded(
                &format!("{token}-option"),
                act_pt.get("x").and_then(Value::as_f64).unwrap_or(0.0),
                act_pt.get("y").and_then(Value::as_f64).unwrap_or(0.0),
            )
            .await?;
        } else if found.get("selected").and_then(Value::as_bool) != Some(true) {
            let act_pt = page
                .evaluate_with_arg(
                    r#"sel => { const e = document.querySelector(sel); if (!e) return null; const r = e.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; }"#,
                    json!(format!(r#"[data-kura-liepin-filter-action="{token}-option"]"#)),
                )
                .await?;
            page.click_guarded(
                &format!("{token}-option"),
                act_pt.get("x").and_then(Value::as_f64).unwrap_or(0.0),
                act_pt.get("y").and_then(Value::as_f64).unwrap_or(0.0),
            )
            .await?;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        let check = eval_filter("selected").await?;
        if check.get("selected").and_then(Value::as_bool) != Some(true) {
            return Err(KuraError::LayoutChanged(format!(
                "猎聘未确认筛选“{label}：{value}”，未开始投递"
            )));
        }
        let mut st = self.state.lock().unwrap();
        st.filter_bindings.insert(label.to_string(), token);
        st.search_receipts
            .push((label.to_string(), value.to_string()));
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn result_batch(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        call: &str,
        after: Option<&str>,
        after_request: Option<u64>,
        mode: &str,
        token: Option<&str>,
    ) -> Result<Value, KuraError> {
        let capture_active = self.state.lock().unwrap().query_capture_active;
        let mut state_opt: Option<CaptureReadState> = None;
        let mut receipt_opt: Option<CaptureReceipt> = None;
        let mut address_opt: Option<String> = None;
        let mut receipt_key = Value::Null;

        if capture_active && mode != "release" {
            let (st, rcp, addr) = self.query_receipt(page, after_request).await?;
            if let Some(ref r) = rcp {
                receipt_key = json!([st.doc, st.epoch, r.request, r.seq]);
            }
            state_opt = Some(st);
            receipt_opt = rcp;
            address_opt = Some(addr);
        }

        let (keyword, receipts_json): (String, Vec<Value>) = {
            let st = self.state.lock().unwrap();
            let list = st
                .search_receipts
                .iter()
                .map(|(l, v)| {
                    json!({
                        "label": filter_site_name(l),
                        "value": v,
                        "token": st.filter_bindings.get(l),
                    })
                })
                .collect();
            (st.search_keyword.clone(), list)
        };
        let cards_sel = config
            .selectors
            .get("cards")
            .cloned()
            .unwrap_or_else(|| CARDS_SELECTOR.to_string());
        let script = format!("args => ({})(document.body, args)", liepin_result_batch_js());
        let mut result = page
            .evaluate_with_arg(
                &script,
                json!({
                    "call": call,
                    "after": after,
                    "mode": mode,
                    "token": token,
                    "cards": cards_sel,
                    "requireReceipt": capture_active,
                    "receipt": receipt_opt,
                    "receiptKey": serde_json::to_string(&receipt_key).unwrap_or_default(),
                    "address": address_opt,
                    "keyword": keyword,
                    "receipts": receipts_json,
                }),
            )
            .await?;
        if result.get("error").is_some() {
            return Err(KuraError::LayoutChanged(
                "猎聘搜索条件或主结果批次已变化，未继续采集或沟通".to_string(),
            ));
        }
        if capture_active
            && mode != "release"
            && result.get("ready").and_then(Value::as_bool) == Some(true)
        {
            let latest = self.read_query_capture(page).await?;
            let (Some(ref st), Some(ref rcp)) = (state_opt, receipt_opt) else {
                return Ok(json!({
                    "ready": false,
                    "reason": "query_receipt_pending",
                    "diagnostic": result.get("diagnostic").cloned().unwrap_or(Value::Null),
                }));
            };
            if latest.pending
                || latest.receipt.as_ref() != Some(rcp)
                || latest.doc != st.doc
                || latest.epoch != st.epoch
                || latest.latest_request != st.latest_request
            {
                return Ok(json!({
                    "ready": false,
                    "reason": "query_receipt_pending",
                    "diagnostic": result.get("diagnostic").cloned().unwrap_or(Value::Null),
                }));
            }
            if let Some(obj) = result.as_object_mut() {
                obj.insert("query_hash".into(), Value::String(query_hash(&rcp.query)));
            }
        }
        Ok(result)
    }

    async fn wait_results(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        after: Option<&str>,
        after_request: Option<u64>,
    ) -> Result<(Value, String), KuraError> {
        let call = Uuid::new_v4().simple().to_string();
        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        loop {
            self.gate(page).await?;
            let res = self
                .result_batch(page, config, &call, after, after_request, "read", None)
                .await?;
            if res.get("ready").and_then(Value::as_bool) == Some(true) {
                return Ok((res, call));
            }
            if Instant::now() >= deadline {
                let reason = res["reason"].as_str().unwrap_or("unknown");
                let diag = &res["diagnostic"];
                let capture = self.read_query_capture(page).await?;
                return Err(KuraError::LayoutChanged(format!(
                    "猎聘搜索未就绪（{reason}），区域 {}/{}，可见卡片 {}，网站返回 {}，请求 {}，已收到结果 {}",
                    diag["rootCount"], diag["mainCount"], diag["visibleCardCount"], diag["responseJobCount"],
                    capture.reqs, capture.receipt.is_some(),
                )));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    pub async fn confirm_search(&self, page: &dyn PageHandle) -> Result<(), KuraError> {
        self.gate(page).await?;
        let (kw, receipts, bindings) = {
            let st = self.state.lock().unwrap();
            (
                st.search_keyword.clone(),
                st.search_receipts.clone(),
                st.filter_bindings.clone(),
            )
        };
        let url = page.url().await?;
        let query = parse_query_map(&url);
        let expected_city = self.state.lock().unwrap().pinned_city.clone();
        if let Some(city) = expected_city {
            if ["city", "dq"].iter().any(|k| query.get(*k).map(Vec::as_slice) != Some(std::slice::from_ref(&city))) {
                return Err(KuraError::LayoutChanged("猎聘搜索地区变化，未继续沟通".into()));
            }
        }
        if query.get("key").map(Vec::as_slice) != Some(&[kw]) {
            return Err(KuraError::LayoutChanged(
                "猎聘搜索关键词发生变化，未继续沟通".to_string(),
            ));
        }
        for (label, value) in receipts {
            let res = page
                .evaluate_with_arg(
                    &format!("args => ({LIEPIN_FILTER_CONTROL_JS})(document.body, args)"),
                    json!({
                        "mode": "selected",
                        "label": filter_site_name(&label),
                        "value": value,
                        "token": bindings.get(&label),
                    }),
                )
                .await?;
            if res.get("selected").and_then(Value::as_bool) != Some(true) {
                return Err(KuraError::LayoutChanged(format!(
                    "猎聘筛选“{label}：{value}”已变化或无法确认，未继续沟通"
                )));
            }
        }
        Ok(())
    }

    // Keep the query receipt on the list page. Opening a detail in that same
    // WebView discards its search state and makes the next preflight impossible.
    async fn ensure_detail_tab(&self) -> Result<Option<Arc<dyn PageHandle>>, KuraError> {
        let Some(driver) = &self.driver else { return Ok(None) };
        let existing = self.detail_tab.lock().unwrap().clone();
        if let Some(tab) = existing {
            if !tab.is_closed().await {
                return Ok(Some(tab));
            }
        }
        let tab = driver.new_page(Platform::Liepin).await?;
        *self.detail_tab.lock().unwrap() = Some(tab.clone());
        Ok(Some(tab))
    }

    async fn read_detail_data(
        &self,
        page: &dyn PageHandle,
        url: &str,
        timeout_secs: u32,
    ) -> Result<LiepinDetailData, KuraError> {
        canonical_job_url(url)?;
        let detail = self.ensure_detail_tab().await?;
        let page = detail.as_deref().unwrap_or(page);
        self.navigate(page, url).await?;
        let deadline = Instant::now() + Duration::from_secs(timeout_secs as u64);
        loop {
            self.gate(page).await?;
            let raw = page
                .evaluate(&format!("({LIEPIN_DETAIL_SCRIPT_JS})(document.body)"))
                .await?;
            let data: LiepinDetailData = serde_json::from_value(raw)
                .map_err(|e| KuraError::LayoutChanged(format!("猎聘详情读取失败：{e}")))?;
            if data.unavailable {
                return Err(KuraError::ContactNotStarted(
                    "猎聘显示该职位已暂停招聘，已跳过".into(),
                ));
            }
            if data.identity_conflict {
                return Err(KuraError::LayoutChanged(
                    "猎聘详情与沟通按钮的职位身份冲突，未发起沟通".to_string(),
                ));
            }
            if !data.id.is_empty() && !data.title.is_empty() && !data.description.is_empty() {
                return Ok(data);
            }
            if Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged(
                    "猎聘详情资料未就绪或职位已下架".to_string(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    async fn existing_contact(&self, page: &dyn PageHandle) -> Result<bool, KuraError> {
        let val = page
            .evaluate(
                r#"(() => [...document.querySelectorAll('.recruiter-container [data-selector="chat-chat"], .btn-main[data-selector="chat-chat"]')].some(n =>
  n.getClientRects().length && getComputedStyle(n).visibility !== 'hidden' && /^(继续聊|继续沟通)$/.test((n.innerText || '').trim())))()"#,
            )
            .await?;
        Ok(val.as_bool().unwrap_or(false))
    }

    async fn pin_contact(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        existing: bool,
    ) -> Result<(String, Value), KuraError> {
        // Static job HTML can show an enabled contact link several seconds
        // before the embedded IM client has registered its event handlers.
        let deadline = Instant::now() + Duration::from_secs(12);
        let mut ready = false;
        loop {
            self.gate(page).await?;
            let mounted = page.evaluate(r#"(() => {
              const visible = e => e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden';
              return document.readyState === 'complete'
                && document.querySelectorAll('.im-ui-chat-modal-container').length === 1
                && [...document.querySelectorAll('.im-ui-basic-entry')].filter(visible).length === 1;
            })()"#).await? == true;
            if mounted && ready {
                break;
            }
            if Instant::now() >= deadline {
                return Err(KuraError::ContactNotStarted(
                    "猎聘聊天组件未加载完成，未点击沟通入口".into(),
                ));
            }
            ready = mounted;
            tokio::time::sleep(Duration::from_millis(260)).await;
        }
        let token = Uuid::new_v4().simple().to_string();
        let expected_id = job.job_id.strip_prefix("liepin:").unwrap_or(&job.job_id);
        let source = page
            .evaluate_with_arg(
                r#"args => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden');
  let controls = [...document.querySelectorAll('.recruiter-container [data-selector="chat-chat"]')].filter(e => vis(e) && /^(聊一聊|继续聊|继续沟通)$/.test((e.innerText || '').trim()));
  if (!controls.length) controls = [...document.querySelectorAll('[data-selector="chat-chat"]')].filter(e => vis(e) && /^(聊一聊|继续聊|继续沟通)$/.test((e.innerText || '').trim()));
  if (controls.length !== 1) return null;
  const e = controls[0], label=e.innerText.trim();
  const entry = document.querySelector('.im-ui-basic-entry');
  if (!vis(entry)) return null;
  e.scrollIntoView({behavior:'instant',block:'center',inline:'nearest'});
  if (args.existing ? !['继续聊','继续沟通'].includes(label) : label!=='聊一聊') return null;
  let params; try { params = JSON.parse(e.getAttribute('data-params') || '{}'); } catch { return null; }
  if (String(params.jobKind) + ':' + String(params.jobId) !== args.id || !params.imId || !params.recruiterName) return null;
  const c = window.$CONFIG || {};
  if (String(c.jobId) !== String(params.jobId) || !(String(c.jobKind) === String(params.jobKind) || (String(c.jobKind) === '6' && String(params.jobKind) === '2'))) return null;
  const raw = e.getAttribute('data-params');
  const companyId = String(c.compId || '');
  const displayKey = String(c.jobKind) + ':' + String(c.jobId);
  document.querySelectorAll('[data-kura-liepin-contact]').forEach(n => n.removeAttribute('data-kura-liepin-contact'));
  e.setAttribute('data-kura-liepin-contact', args.token);
  e[Symbol.for('deliverdesk.actionGuard')] = () => vis(entry) && entry.isConnected && e.isConnected &&
    String(window.$CONFIG?.jobKind) + ':' + String(window.$CONFIG?.jobId) === displayKey
    && String(window.$CONFIG?.compId || '') === companyId
    && e.getAttribute('data-params') === raw && e.innerText.trim() === label
    && ![...document.querySelectorAll('.im-ui-chat-container')].some(n => n.getClientRects().length && getComputedStyle(n).visibility !== 'hidden');
  return { token: args.token, jobKey: args.id, displayKey, companyId, id: String(params.imId), name: String(params.recruiterName), existing: args.existing };
}"#,
                json!({ "id": expected_id, "token": token, "existing":existing }),
            )
            .await?;
        let cid = source.get("id").and_then(Value::as_str).unwrap_or("");
        let cname = source.get("name").and_then(Value::as_str).unwrap_or("");
        if source.is_null() || cid.is_empty() || cid.len() > 200 {
            return Err(KuraError::LayoutChanged(
                "猎聘聊一聊入口缺少明确的职位或招聘者标记，未点击".to_string(),
            ));
        }
        let recruiter = job.recruiter.split(['·', '\n']).next().unwrap_or("").trim();
        if !recruiter.is_empty() && recruiter != cname {
            return Err(KuraError::LayoutChanged(
                "猎聘聊一聊入口的招聘者与详情不一致，未点击".to_string(),
            ));
        }
        if existing
            && (!job.reply_contact_id.is_empty() && cid != job.reply_contact_id
                || recruiter.is_empty())
        {
            return Err(KuraError::ConversationChanged(
                "猎聘原联系人无法核对，未打开会话".into(),
            ));
        }
        Ok((token, source))
    }

    async fn reopen_chat(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<(), KuraError> {
        canonical_job_url(&job.url)?;
        self.navigate(page, &job.url).await?;
        let deadline =
            Instant::now() + Duration::from_secs(config.browser.timeout_seconds.min(10) as u64);
        loop {
            self.gate(page).await?;
            if self.existing_contact(page).await? {
                break;
            }
            if Instant::now() >= deadline {
                return Err(KuraError::ConversationChanged(
                    "猎聘原职位没有显示继续聊，未发起新沟通".into(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let data = page
            .evaluate(&format!("({LIEPIN_DETAIL_SCRIPT_JS})(document.body)"))
            .await?;
        if data["title"] != job.title
            || data["company"] != job.company
            || liepin_identity(
                data["kind"].as_str().unwrap_or(""),
                data["id"].as_str().unwrap_or(""),
            )? != job.job_id
        {
            return Err(KuraError::ConversationChanged(
                "猎聘职位编号、公司或名称与历史不一致".into(),
            ));
        }
        let (token, source) = self.pin_contact(page, job, true).await?;
        let point = page
            .evaluate_with_arg(
                r#"tok => {
          const n=document.querySelector(`[data-kura-liepin-contact="${tok}"]`);
          if (!n?.[Symbol.for('deliverdesk.actionGuard')]?.()) return null;
          n.scrollIntoView({behavior:'instant',block:'center',inline:'nearest'});
          n[Symbol.for('deliverdesk.clickTarget')]=tok;
          const r=n.getBoundingClientRect();
          return {x:r.x+r.width/2,y:r.y+r.height/2};
        }"#,
                json!(token),
            )
            .await?;
        let (Some(x), Some(y)) = (point["x"].as_f64(), point["y"].as_f64()) else {
            return Err(KuraError::ConversationChanged(
                "猎聘原会话入口已变更".into(),
            ));
        };
        page.click_guarded(&token, x, y).await?;
        self.bind_greeting_chat(page, job, Some(&source), config.browser.timeout_seconds)
            .await?;
        let until = Instant::now() + Duration::from_secs(6);
        while Instant::now() < until {
            let loaded = self.greeting_chat_state(page, job, "", false).await?;
            if loaded["ready"] == true && loaded["own"].as_array().is_some_and(|a| !a.is_empty()) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(220)).await;
        }
        Err(KuraError::ConversationChanged(
            "猎聘会话记录未加载完整，未继续".into(),
        ))
    }

    async fn bind_greeting_chat(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        source: Option<&Value>,
        timeout_secs: u32,
    ) -> Result<(), KuraError> {
        let require_contact = source.is_none();
        let recruiter = source
            .and_then(|s| s.get("name").and_then(Value::as_str))
            .map(String::from)
            .unwrap_or_else(|| {
                job.recruiter
                    .split(['·', '\n'])
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string()
            });
        let contact_id = source
            .and_then(|s| s.get("id").and_then(Value::as_str))
            .unwrap_or(&job.reply_contact_id);

        let deadline = Instant::now() + Duration::from_secs(timeout_secs as u64);
        let mut mismatch = "会话头部、编辑框或联系人未唯一显示";
        let header = loop {
            self.gate(page).await?;
            if let Some(h) = chat_header(page, require_contact).await? {
                let recruiter_ok = recruiter.is_empty() || h.name == recruiter;
                let contact_ok = contact_id.is_empty() || h.id.is_empty() || h.id == contact_id;
                let company_ok = chat_company_matches(
                    job,
                    &h.company,
                    source.and_then(|s| s["companyId"].as_str()).unwrap_or(""),
                );
                if h.title == job.title && company_ok && recruiter_ok && contact_ok {
                    break h;
                }
                mismatch = if h.title != job.title {
                    "职位标题不一致"
                } else if !company_ok {
                    "公司名称不一致"
                } else {
                    "招聘者与原职位不一致"
                };
            }
            if Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged(
                    if source.is_some_and(|s| s["existing"] == true) {
                        format!("猎聘已投会话暂时无法核对，{mismatch}。未发送回复，原投递记录不变")
                    } else {
                        format!("猎聘新会话暂时无法核对，{mismatch}。未发送配置招呼，请核对网站默认招呼")
                    },
                ));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        };

        let token = bind_chat(page, &header, require_contact, source).await?;
        let (data, actual_url) = inspect_bound_chat_job(page, &header, &token, Some(job)).await?;
        if actual_url != canonical_job_url(&job.url)?.1 {
            return Err(KuraError::LayoutChanged(
                "猎聘会话的原职位链接已变化，未继续".into(),
            ));
        }
        let d_kind = data.get("kind").and_then(Value::as_str).unwrap_or("");
        let d_id = data.get("id").and_then(Value::as_str).unwrap_or("");
        if liepin_identity(d_kind, d_id)? != job.job_id {
            return Err(KuraError::LayoutChanged(
                "猎聘会话关联的实际职位 ID 不符，未发送 Kura 招呼".to_string(),
            ));
        }
        self.state.lock().unwrap().greeting_binding =
            Some((job.job_id.clone(), token.clone(), require_contact));
        self.reply_state.lock().unwrap().bindings.insert(
            page.id().to_string(),
            LiepinChatBinding {
                job_id: job.job_id.clone(),
                token,
                contact_id: if header.id.is_empty() {
                    contact_id.to_owned()
                } else {
                    header.id
                },
                require_contact,
                api_owner: None,
                api_peer: None,
                api_only: false,
            },
        );
        Ok(())
    }

    async fn greeting_chat_state(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        message: &str,
        arm: bool,
    ) -> Result<Value, KuraError> {
        let binding = self.state.lock().unwrap().greeting_binding.clone();
        let Some((b_job, b_token, b_req_contact)) = binding else {
            return Ok(json!({ "ready": false }));
        };
        if b_job != job.job_id {
            return Ok(json!({ "ready": false }));
        }
        self.gate(page).await?;
        page.evaluate_with_arg(
            &format!(
                r#"expected => {{
  {LIEPIN_DOM_JS}
  const v = view(expected.requireContact), state = v?.editor[Symbol.for('kura.liepin.chatBinding')];
  if (!state || state.token !== expected.token || !state.valid()) return {{ ready: false }};
  if ([...v.root.querySelectorAll('.im-ui-msg-list-content .ant-im-spin-spinning')].some(shown)) return {{ ready: false }};
  const items = messages(v.root), own = items.filter(m => m.role === 'assistant').map(m => m.content);
  const opening = items.length === 1 && items[0].role === 'assistant' && items[0].supported ? items[0].content : '';
  let openingTime = '';
  if (opening) for (const el of v.root.querySelectorAll('.format-time,.im-ui-message-item-send')) {{
    if (!shown(el)) continue;
    if (el.matches('.im-ui-message-item-send')) break;
    openingTime = text(el);
  }}
  const delivered = [...v.root.querySelectorAll('.im-ui-message-item-send')].map(deliveredText).filter(Boolean);
  const sends = [...v.root.querySelectorAll('.im-ui-chat-input button.im-ui-basic-send-btn')]
    .filter(n => shown(n) && !n.disabled && n.getAttribute('aria-disabled') !== 'true' && text(n) === '发送');
  const isBlocked = blocked(v.root), before = snapshot(v.root);
  if (expected.arm && sends.length === 1 && !isBlocked) {{
    const send = sends[0]; send.dataset.kuraLiepinGreetingSend = expected.token;
    send[Symbol.for('deliverdesk.actionGuard')] = () => state.valid() && !blocked(v.root) && snapshot(v.root) === before && v.editor.value === expected.message;
  }}
  return {{
    ready: true, token: expected.token, header: JSON.stringify([v.id, v.name, v.title, v.company]),
    editor: v.editor.value, limit: v.editor.maxLength > 0 ? v.editor.maxLength : null,
    matching: expected.message ? delivered.filter(t => t === expected.message).length : 0,
    delivered, own, opening, openingTime, incoming: items.filter(m => m.role === 'user').length,
    blocked: isBlocked, snapshot: before, send: sends.length === 1 && !isBlocked,
  }};
}}"#
            ),
            json!({
                "token": b_token,
                "requireContact": b_req_contact,
                "message": message,
                "arm": arm,
            }),
        )
        .await
    }
}

#[async_trait]
impl PlatformAdapter for LiepinAdapter {
    fn platform(&self) -> Platform {
        Platform::Liepin
    }

    async fn ensure_logged_in(
        &self,
        page: &dyn PageHandle,
        timeout_secs: u32,
    ) -> Result<(), KuraError> {
        let cfg = Config::default();
        if !self.is_logged_in(page, &cfg).await? {
            self.navigate(page, JOBS_URL).await?;
            page.show().await?;
            let deadline = Instant::now() + Duration::from_secs(timeout_secs as u64);
            loop {
                if self.is_logged_in(page, &cfg).await? {
                    break;
                }
                if Instant::now() >= deadline {
                    return Err(KuraError::LayoutChanged(
                        "等待猎聘登录超时，请在求职浏览器完成登录".to_string(),
                    ));
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        }
        self.gate(page).await
    }

    async fn search(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        keyword: &str,
    ) -> Result<(), KuraError> {
        {
            let mut st = self.state.lock().unwrap();
            st.search_keyword = keyword.to_string();
            st.live_urls.clear();
            st.search_receipts.clear();
            st.filter_bindings.clear();
            st.result_generation = None;
            st.search_started = true;
            st.query_fingerprint = None;
        }
        self.start_query_capture(page).await?;
        // Use the site's verified search link for known cities. Other locations
        // continue through the city picker and the same query/receipt checks.
        let pinned_city = match config.search.city.as_str() {
            "杭州" => Some("070020"),
            _ => None,
        };
        self.state.lock().unwrap().pinned_city = pinned_city.map(str::to_owned);
        let area = pinned_city.unwrap_or("410");
        let url = format!(
            "{JOBS_URL}?key={}&currentPage=0&dq={area}&city={area}",
            percent_encode_strict(keyword)
        );
        self.navigate(page, &url).await?;
        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        loop {
            self.gate(page).await?;
            if self.is_logged_in(page, config).await? {
                break;
            }
            if Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged(
                    "未检测到猎聘登录状态，请在求职浏览器完成登录".to_string(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }

        let (mut before, _) = self.wait_results(page, config, None, None).await?;
        let mut filters: Vec<(String, String)> = Vec::new();
        if pinned_city.is_none() {
            filters.push(("城市".to_string(), config.search.city.clone()));
        } else {
            self.confirm_search(page).await?;
            let (_, receipt, _) = self.query_receipt(page, None).await?;
            if receipt.as_ref().and_then(|r| r.query.get("dq")).map(String::as_str) != pinned_city {
                return Err(KuraError::LayoutChanged("猎聘城市与查询回执不一致，未开始投递".into()));
            }
        }
        for (k, v) in &config.search.filters {
            filters.push((k.clone(), v.clone()));
        }
        for (label, value) in filters {
            if value.is_empty() || label == "求职类型" {
                continue;
            }
            let selected = page
                .evaluate_with_arg(
                    &format!("args => ({LIEPIN_FILTER_CONTROL_JS})(document.body, args)"),
                    json!({
                        "mode": "selected",
                        "label": filter_site_name(&label),
                        "value": value,
                    }),
                )
                .await?
                .get("selected")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mark = self.read_query_capture(page).await?.latest_request;
            self.select_filter(page, config, &label, &value).await?;
            let (next_batch, _) = self
                .wait_results(page, config, None, if selected { None } else { Some(mark) })
                .await?;
            before = next_batch;
        }

        let mut st = self.state.lock().unwrap();
        st.result_generation = before
            .get("generation")
            .and_then(Value::as_str)
            .map(String::from);
        st.query_fingerprint = before
            .get("query_hash")
            .and_then(Value::as_str)
            .map(String::from);
        Ok(())
    }

    async fn iter_jobs(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        _keyword: &str,
    ) -> Result<Vec<Job>, KuraError> {
        let (batch, call) = self.wait_results(page, config, None, None).await?;
        self.confirm_search(page).await?;
        let token = Uuid::new_v4().simple().to_string();
        let bound = self
            .result_batch(page, config, &call, None, None, "bind", Some(&token))
            .await?;
        if bound.get("ready").and_then(Value::as_bool) != Some(true)
            || bound.get("signature") != batch.get("signature")
        {
            let _ = self
                .result_batch(page, config, &call, None, None, "release", Some(&token))
                .await;
            return Err(KuraError::LayoutChanged(
                "猎聘主结果批次尚未稳定，未开始采集".to_string(),
            ));
        }

        let rows: Vec<LiepinCardRow> = bound
            .get("rows")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let capture_active = self.state.lock().unwrap().query_capture_active;
        let qhash = bound
            .get("query_hash")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let search_kw = self.state.lock().unwrap().search_keyword.clone();

        let mut jobs = Vec::new();
        let mut seen = HashSet::new();
        let res = async {
            for mut row in rows {
                if row.url.is_empty() || (!row.location.is_empty()
                    && !city_matches(&row.location, &config.search.city))
                {
                    continue;
                }
                let (_, url) = canonical_job_url(&row.url)?;
                if row.id.is_empty()
                    || (row.kind != "1" && row.kind != "2")
                    || row.title.is_empty()
                    || row.company.is_empty()
                {
                    let data = match self
                        .read_detail_data(page, &url, config.browser.timeout_seconds)
                        .await
                    {
                        Ok(data) => data,
                        Err(KuraError::ContactNotStarted(_)) => continue,
                        Err(e) => return Err(e),
                    };
                    if capture_active
                        && !row.id.is_empty()
                        && !row.kind.is_empty()
                        && liepin_identity(&data.kind, &data.id)?
                            != liepin_identity(&row.kind, &row.id)?
                    {
                        return Err(KuraError::LayoutChanged(
                            "猎聘卡片与公开详情的职位身份不一致，未继续采集".to_string(),
                        ));
                    }
                    row.id = data.id;
                    row.kind = data.kind;
                    row.title = data.title;
                    row.company = data.company;
                }
                let key = liepin_identity(&row.kind, &row.id)?;
                if !seen.insert(key.clone()) {
                    continue;
                }
                self.confirm_search(page).await?;
                let check = self
                    .result_batch(page, config, &call, None, None, "check", Some(&token))
                    .await?;
                if check.get("ready").and_then(Value::as_bool) != Some(true) {
                    return Err(KuraError::LayoutChanged(
                        "猎聘主结果批次尚未就绪，未继续采集".to_string(),
                    ));
                }
                self.state
                    .lock()
                    .unwrap()
                    .live_urls
                    .insert(key.clone(), url.clone());
                let mut job = Job::new(key.clone(), row.title, row.company, url);
                job.platform = Platform::Liepin;
                if !row.company_id.is_empty() {
                    job.extra
                        .insert("liepin_company_id".into(), json!(row.company_id));
                }
                job.salary = row.salary;
                job.location = row.location;
                job.recruiter = row.recruiter;
                job.tags = row.tags;
                job.contacted = row.contacted;
                job.search_keyword = search_kw.clone();
                job.source = if row.kind == "1" {
                    "猎头职位".to_string()
                } else {
                    "企业职位".to_string()
                };
                if capture_active {
                    job.extra.insert(
                        "liepin_query_proof".to_string(),
                        json!({
                            "version": 1,
                            "query_hash": qhash,
                            "job_id": key,
                        }),
                    );
                }
                jobs.push(job);
            }
            if jobs.is_empty() && bound.get("kind").and_then(Value::as_str) == Some("cards") {
                return Err(KuraError::LayoutChanged(
                    "猎聘有搜索结果，但没有同时匹配城市和公开链接的职位".into(),
                ));
            }
            Ok(jobs)
        }
        .await;

        let _ = self
            .result_batch(page, config, &call, None, None, "release", Some(&token))
            .await;
        res
    }

    async fn inspect_job(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<Job, KuraError> {
        let (search_started, qfp) = {
            let st = self.state.lock().unwrap();
            (st.search_started, st.query_fingerprint.clone())
        };
        if search_started {
            if !city_matches(&job.location, &config.search.city) {
                return Err(KuraError::LayoutChanged(
                    "猎聘候选地点与本次城市不一致或无法确认，未继续处理".to_string(),
                ));
            }
            self.confirm_search(page).await?;
            let (_, receipt, _) = self.query_receipt(page, None).await?;
            let proof = job.extra.get("liepin_query_proof").and_then(Value::as_object);
            let proof_ok = match (receipt.as_ref(), qfp.as_deref(), proof) {
                (Some(r), Some(expected), Some(p)) => {
                    query_hash(&r.query) == expected
                        && p.get("version").and_then(Value::as_u64) == Some(1)
                        && p.get("query_hash").and_then(Value::as_str) == Some(expected)
                        && p.get("job_id").and_then(Value::as_str) == Some(job.job_id.as_str())
                }
                _ => false,
            };
            if !proof_ok {
                return Err(KuraError::NeedsAttention(
                    "猎聘已保存候选缺少当前条件的查询证明，请重新开始扫描；未继续投递".to_string(),
                ));
            }
        }
        let data = self
            .read_detail_data(page, &job.url, config.browser.timeout_seconds)
            .await?;
        if liepin_identity(&data.kind, &data.id)? != job.job_id {
            return Err(KuraError::LayoutChanged(
                "猎聘详情的职位 ID 与候选记录不一致，未发起沟通".to_string(),
            ));
        }
        let same_id = !data.company_id.is_empty()
            && job.extra.get("liepin_company_id").and_then(Value::as_str)
                == Some(data.company_id.as_str());
        if !data.company_id.is_empty() && job.extra.contains_key("liepin_company_id") && !same_id {
            return Err(KuraError::LayoutChanged(
                "猎聘列表与详情的公司编号不一致，未发起沟通".into(),
            ));
        }
        if data.company != job.company
            && !(same_id
                && data.company.chars().count() >= 4
                && job.company.contains(&data.company))
        {
            return Err(KuraError::ContactNotStarted(
                "猎聘列表与详情的公司名称不同，无法通过公司编号核实，已跳过".into(),
            ));
        }
        static BRACKET_RE: OnceLock<Regex> = OnceLock::new();
        let re = BRACKET_RE.get_or_init(|| Regex::new(r"\r?\n【\r?\n[^\r\n]+\r?\n】$").unwrap());
        let candidate_title = re.replace(&job.title, "").trim().to_string();
        if data.title != job.title && data.title != candidate_title {
            return Err(KuraError::LayoutChanged(
                "猎聘详情的职位名称与候选记录不一致，未发起沟通".to_string(),
            ));
        }
        if data.external {
            return Err(KuraError::LayoutChanged(
                "该猎聘职位要求通过外部渠道申请，请在网页处理".to_string(),
            ));
        }
        let mut updated = job.clone();
        updated.title = data.title;
        if data.company != job.company {
            updated
                .extra
                .insert("listed_company".into(), json!(job.company));
            updated.company = data.company;
        }
        updated.description = data.description;
        if !data.salary.is_empty() {
            updated.salary = data.salary;
        }
        if !data.recruiter.is_empty() {
            updated.recruiter = data.recruiter;
        }
        let detail = self.detail_tab.lock().unwrap().clone();
        updated.contacted = self.existing_contact(detail.as_deref().unwrap_or(page)).await?;
        Ok(updated)
    }

    async fn preflight(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        _config: &Config,
    ) -> Result<(), KuraError> {
        {
            let mut st = self.state.lock().unwrap();
            st.prepared = None;
            st.greeting_binding = None;
        }
        self.confirm_search(page).await?;
        let detail = self.detail_tab.lock().unwrap().clone();
        let page = detail.as_deref().unwrap_or(page);
        self.gate(page).await?;
        let raw = page
            .evaluate(&format!("({LIEPIN_DETAIL_SCRIPT_JS})(document.body)"))
            .await?;
        let data: LiepinDetailData = serde_json::from_value(raw)
            .map_err(|_| KuraError::LayoutChanged("猎聘详情读取失败".to_string()))?;
        if liepin_identity(&data.kind, &data.id)? != job.job_id
            || data.title != job.title
            || data.company != job.company
            || data.external
            || data.unavailable
            || !chat_company_matches(job, &data.company, &data.company_id)
            || job.extra.contains_key("listed_company") && data.company_id.is_empty()
        {
            return Err(KuraError::LayoutChanged(
                "猎聘沟通前职位或公司身份已变化，未点击沟通".to_string(),
            ));
        }
        if self.existing_contact(page).await? {
            return Err(KuraError::NeedsAttention(
                "猎聘已显示继续沟通，未重复发起".to_string(),
            ));
        }
        let im_open = page
            .evaluate_with_arg(
                "sel => [...document.querySelectorAll(sel)].some(n => n.getClientRects().length && getComputedStyle(n).visibility !== 'hidden')",
                json!(IM_SELECTOR),
            )
            .await?
            .as_bool()
            .unwrap_or(false);
        if im_open {
            return Err(KuraError::LayoutChanged(
                "猎聘详情已有打开的会话，请先处理后再发起新招呼".to_string(),
            ));
        }
        let (token, source) = self.pin_contact(page, job, false).await?;
        self.state.lock().unwrap().prepared = Some((job.job_id.clone(), token, source));
        Ok(())
    }

    async fn greet(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        message: Option<&str>,
        config: &Config,
    ) -> Result<SendResult, KuraError> {
        self.confirm_search(page).await?;
        let detail = self.detail_tab.lock().unwrap().clone();
        let page = detail.as_deref().unwrap_or(page);
        let prepared = self.state.lock().unwrap().prepared.take();
        let Some((p_job, contact_tok, source)) = prepared else {
            return Err(KuraError::ContactNotStarted(
                "猎聘沟通预检已失效，未点击".to_string(),
            ));
        };
        if p_job != job.job_id {
            return Err(KuraError::ContactNotStarted(
                "猎聘沟通预检已失效，未点击".to_string(),
            ));
        }
        let btn = page
            .evaluate_with_arg(
                r#"tok => { const e = document.querySelector(`[data-kura-liepin-contact="${tok}"]`); if (!e) return null; const r = e.getBoundingClientRect(); e.setAttribute('data-kura-target', tok); e[Symbol.for('deliverdesk.clickTarget')] = tok; return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; }"#,
                json!(contact_tok),
            )
            .await?;
        let (Some(bx), Some(by)) = (
            btn.get("x").and_then(Value::as_f64),
            btn.get("y").and_then(Value::as_f64),
        ) else {
            return Err(KuraError::ContactNotStarted(
                "猎聘聊一聊按钮消失，确认未点击".to_string(),
            ));
        };
        let opened_at = Local::now();
        if let Err(e) = page.click_guarded(&contact_tok, bx, by).await {
            if e.is_not_dispatched() {
                return Err(KuraError::ContactNotStarted(e.clean_message()));
            }
            return Err(e);
        }

        self.bind_greeting_chat(page, job, Some(&source), config.browser.timeout_seconds)
            .await?;
        let msg = message.unwrap_or("");
        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        let mut state = loop {
            let st = self.greeting_chat_state(page, job, msg, false).await?;
            if st.get("ready").and_then(Value::as_bool) == Some(true) {
                break st;
            }
            if Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged(
                    "猎聘目标会话尚未完成加载，未发送 Kura 招呼；网站默认招呼待核对，不会再次点击"
                        .to_string(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        };

        let platform_only = config.message.mode == MessageMode::Platform;
        for _ in 0..10 {
            let arrived = if platform_only {
                state
                    .get("delivered")
                    .and_then(Value::as_array)
                    .map(|a| !a.is_empty())
                    .unwrap_or(false)
            } else {
                state
                    .get("own")
                    .and_then(Value::as_array)
                    .map(|a| !a.is_empty())
                    .unwrap_or(false)
            };
            if arrived
                || state.get("incoming").and_then(Value::as_u64).unwrap_or(0) > 0
                || state.get("blocked").and_then(Value::as_bool) == Some(true)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            let next = self.greeting_chat_state(page, job, msg, false).await?;
            if next.get("ready").and_then(Value::as_bool) != Some(true) {
                return Ok(SendResult::new(
                    SendStatus::Unknown,
                    "猎聘会话目标变化，平台招呼结果待核对",
                    None,
                ));
            }
            state = next;
        }
        if state.get("blocked").and_then(Value::as_bool) == Some(true) {
            return Ok(SendResult::new(
                SendStatus::Partial,
                "猎聘当前会话无法继续沟通，未发送所选招呼",
                Some(String::new()),
            ));
        }

        let opening = state.get("opening").and_then(Value::as_str).unwrap_or("");
        let opening_time = state
            .get("openingTime")
            .and_then(Value::as_str)
            .unwrap_or("");
        let site_opening = is_site_opening(&job.title, opening, opening_time, opened_at, Local::now());
        let delivered: Vec<&str> = state
            .get("delivered")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let own: Vec<&str> = state
            .get("own")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();

        if platform_only {
            if site_opening && delivered == vec![opening] {
                return Ok(SendResult::new(
                    SendStatus::Sent,
                    "猎聘目标会话已确认平台招呼送达",
                    Some(opening.to_string()),
                ));
            }
            return Ok(SendResult::new(
                SendStatus::Contacted,
                "已建立猎聘沟通；未确认消息送达，不计为简历投递",
                Some(String::new()),
            ));
        }
        if own.contains(&msg) {
            return Ok(SendResult::new(
                SendStatus::Contacted,
                "目标会话已有相同招呼，未重复发送",
                Some(String::new()),
            ));
        }
        if state.get("incoming").and_then(Value::as_u64).unwrap_or(0) > 0
            || (!own.is_empty() && !site_opening)
        {
            return Ok(SendResult::new(
                SendStatus::Contacted,
                "目标会话已有实际沟通，请在网页继续处理",
                Some(String::new()),
            ));
        }
        if !state
            .get("editor")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty()
        {
            return Ok(SendResult::new(
                SendStatus::Partial,
                "猎聘输入框已有草稿，已保留；未发送所选招呼",
                Some(String::new()),
            ));
        }
        if let Some(limit) = state.get("limit").and_then(Value::as_u64) {
            if utf16_len(msg) as u64 > limit {
                return Ok(SendResult::new(
                    SendStatus::Partial,
                    "招呼超过猎聘输入框当前字数限制，未发送",
                    Some(String::new()),
                ));
            }
        }

        let token = state.get("token").and_then(Value::as_str).unwrap_or("");
        page.evaluate_with_arg(
            r#"tok => { const ed = document.querySelector(`[data-kura-liepin-chat-editor="${tok}"]`); if (ed) ed.focus(); return !!ed; }"#,
            json!(token),
        )
        .await?;
        page.insert_text(msg).await?;

        let ready = self.greeting_chat_state(page, job, msg, true).await?;
        if ready.get("ready").and_then(Value::as_bool) != Some(true)
            || ready.get("header") != state.get("header")
            || ready.get("editor").and_then(Value::as_str) != Some(msg)
            || ready.get("send").and_then(Value::as_bool) != Some(true)
            || ready.get("snapshot") != state.get("snapshot")
        {
            return Ok(SendResult::new(
                SendStatus::Partial,
                "猎聘输入后目标或正文发生变化，已保留草稿；未点击发送",
                Some(String::new()),
            ));
        }

        let send_pt = page
            .evaluate_with_arg(
                r#"tok => { const b = document.querySelector(`[data-kura-liepin-greeting-send="${tok}"]`); if (!b) return null; const r = b.getBoundingClientRect(); b.setAttribute('data-kura-target', tok + '-greet'); b[Symbol.for('deliverdesk.clickTarget')] = tok + '-greet'; return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; }"#,
                json!(token),
            )
            .await?;
        let (Some(sx), Some(sy)) = (
            send_pt.get("x").and_then(Value::as_f64),
            send_pt.get("y").and_then(Value::as_f64),
        ) else {
            return Ok(SendResult::new(
                SendStatus::Partial,
                "猎聘发送按钮消失，已保留草稿；未点击发送",
                Some(String::new()),
            ));
        };
        if let Err(e) = page
            .click_guarded(&format!("{token}-greet"), sx, sy)
            .await
        {
            if e.is_not_dispatched() {
                return Ok(SendResult::new(
                    SendStatus::Partial,
                    "猎聘发送前目标变化或按钮被遮挡，已保留草稿；未点击发送",
                    Some(String::new()),
                ));
            }
            return Err(e);
        }

        let before_matching = state.get("matching").and_then(Value::as_u64).unwrap_or(0);
        let conf_deadline =
            Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        while Instant::now() < conf_deadline {
            let after = self.greeting_chat_state(page, job, msg, false).await?;
            if after.get("ready").and_then(Value::as_bool) == Some(true)
                && after.get("header") == state.get("header")
                && after
                    .get("editor")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .is_empty()
                && after.get("matching").and_then(Value::as_u64).unwrap_or(0) > before_matching
            {
                return Ok(SendResult::new(
                    SendStatus::Sent,
                    "猎聘同一职位会话中的招呼原文与送达回执一致",
                    Some(msg.to_string()),
                ));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        Err(KuraError::LayoutChanged(
            "猎聘消息回执未确认，结果待核对；不会自动重发".to_string(),
        ))
    }

    async fn verify_approved_job(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<(), KuraError> {
        let detail = self.detail_tab.lock().unwrap().clone();
        let page = detail.as_deref().unwrap_or(page);
        if job.platform != Platform::Liepin || config.platform != Platform::Liepin {
            return Err(KuraError::NeedsAttention(
                "猎聘当前平台与批准目标不一致，未继续投递".to_string(),
            ));
        }
        self.gate(page).await?;
        let raw = page
            .evaluate(&format!("({LIEPIN_DETAIL_SCRIPT_JS})(document.body)"))
            .await?;
        let data: LiepinDetailData = serde_json::from_value(raw)
            .map_err(|_| KuraError::NeedsAttention("猎聘公开详情缺少可核对的批准职位身份".into()))?;
        let cur_id = liepin_identity(&data.kind, &data.id)
            .map_err(|_| KuraError::NeedsAttention("猎聘公开详情缺少可核对的批准职位身份".into()))?;
        let (_, approved_url) = canonical_job_url(&job.url)?;
        let (_, cur_url) = canonical_job_url(&page.url().await?)?;
        if cur_id != job.job_id
            || cur_url != approved_url
            || data.external
            || data.title.trim() != job.title.trim()
            || data.company.trim() != job.company.trim()
            || (!job.description.trim().is_empty()
                && description_hash(&data.description) != description_hash(&job.description))
        {
            return Err(KuraError::NeedsAttention(
                "猎聘公开详情的职位身份、链接或职责与批准目标不一致，未继续投递".to_string(),
            ));
        }
        Ok(())
    }

    async fn delivery_receipt(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        expected: Option<&str>,
        _config: &Config,
    ) -> Result<SendResult, KuraError> {
        let text = expected.filter(|m| !m.trim().is_empty()).ok_or_else(||
            KuraError::NeedsAttention("没有保存招呼原文，保留待核对状态".into()))?;
        if self.state.lock().unwrap().greeting_binding.is_none() {
            self.reopen_chat(page, job, _config).await?;
        }
        let state = self.greeting_chat_state(page, job, text, false).await?;
        if state["ready"] == true && state["matching"].as_u64() == Some(1) {
            return Ok(SendResult::new(
                SendStatus::Sent,
                "只读核验：猎聘同一职位会话中唯一招呼原文与送达回执一致",
                Some(text.to_owned()),
            ));
        }
        if state["ready"] == true
            && state["matching"].as_u64() == Some(0)
            && state["own"].as_array().is_some_and(|v| !v.is_empty())
        {
            return Ok(SendResult::new(
                SendStatus::Partial,
                "只读核验：原职位会话有己方记录，但未找到所选招呼的唯一送达回执。未补发",
                None,
            ));
        }
        Err(KuraError::NeedsAttention(
            "当前猎聘页面未显示可核验的同职位会话，请在网页人工核对；本次未点击沟通或发送"
                .to_string(),
        ))
    }

    async fn read_conversation(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<ConversationData, KuraError> {
        let active = self
            .reply_state
            .lock()
            .unwrap()
            .bindings
            .contains_key(page.id());
        if !active && config.auto_reply.liepin_transport != LiepinTransport::Api {
            self.reopen_chat(page, job, config).await?;
        }
        let binding = self
            .reply_state
            .lock()
            .unwrap()
            .bindings
            .get(page.id())
            .cloned()
            .ok_or_else(|| {
                KuraError::ConversationChanged("猎聘会话尚未核对，请重新读取对话".into())
            })?;
        if binding.job_id != job.job_id
            || (!job.reply_contact_id.is_empty() && binding.contact_id != job.reply_contact_id)
        {
            return Err(KuraError::ConversationChanged(
                "猎聘会话尚未核对，请重新读取对话".to_string(),
            ));
        }
        let transport = if config.auto_reply.liepin_transport == LiepinTransport::Hybrid
            && self.reply_state.lock().unwrap().client.is_none()
        {
            LiepinTransport::Web
        } else {
            config.auto_reply.liepin_transport
        };
        match transport {
            LiepinTransport::Web => {
                let dom_state = read_dom_chat_state(page, &binding, "", false).await?;
                let ctx = build_web_context(
                    &dom_state,
                    job,
                    &binding.contact_id,
                    config.llm.context_messages as usize,
                );
                self.reply_state.lock().unwrap().last_expected_context =
                    Some(ctx.fingerprint.clone());
                Ok(ctx)
            }
            LiepinTransport::Hybrid | LiepinTransport::Api => {
                let client = self
                    .reply_state
                    .lock()
                    .unwrap()
                    .client
                    .clone()
                    .ok_or_else(|| {
                        KuraError::NeedsAttention("猎聘 API 客户端未就绪，请切换到网页模式".into())
                    })?;
                let owner = if let Some(id) = client.identity() {
                    id.im_id
                } else {
                    client.initialize().await.map_err(map_api_error)?.im_id
                };
                let hist = client
                    .history(&job.reply_contact_id, "", 50)
                    .await
                    .map_err(map_api_error)?;
                let api_msgs = history_messages(&hist.items, &job.reply_contact_id)?;
                let mut ctx = build_api_context(
                    &owner,
                    job,
                    &api_msgs,
                    config.llm.context_messages as usize,
                );
                if !binding.api_only {
                    let dom_state = read_dom_chat_state(page, &binding, "", false).await?;
                    if dom_state.blocked || !dom_state.draft.trim().is_empty() {
                        ctx.can_reply = false;
                        ctx.reason = "猎聘会话受限或输入框有草稿，请在网页处理".to_string();
                    } else if ctx.can_reply && !same_visible_turn(&api_msgs, &dom_state.messages) {
                        ctx.can_reply = false;
                        ctx.reason = "猎聘网页和接口的最新消息尚未同步，请稍后重新读取".to_string();
                    }
                }
                Ok(ctx)
            }
        }
    }

    async fn send_custom(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        text: &str,
        config: &Config,
    ) -> Result<SendResult, KuraError> {
        let client_opt = self.reply_state.lock().unwrap().client.clone();
        let mut effective = config.clone();
        if effective.auto_reply.liepin_transport == LiepinTransport::Hybrid && client_opt.is_none()
        {
            effective.auto_reply.liepin_transport = LiepinTransport::Web;
        }
        let mut linked = job.clone();
        if linked.reply_contact_id.is_empty() {
            let state = self.reply_state.lock().unwrap();
            if let Some(b) = state
                .bindings
                .get(page.id())
                .filter(|b| b.job_id == job.job_id)
            {
                linked.reply_contact_id = b.contact_id.clone();
            }
        }
        send_reply_by_transport(
            page,
            &self.reply_state,
            &linked,
            text,
            &effective,
            client_opt,
        )
        .await
    }

    async fn inbox_scan(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        limit: usize,
    ) -> Result<Vec<InboxEntry>, KuraError> {
        match config.auto_reply.liepin_transport {
            LiepinTransport::Web => scan_web_inbox(page, config, limit).await,
            LiepinTransport::Hybrid | LiepinTransport::Api => {
                let client = self
                    .reply_state
                    .lock()
                    .unwrap()
                    .client
                    .clone()
                    .ok_or_else(|| {
                        KuraError::NeedsAttention("猎聘 API 客户端未就绪，请切换到网页模式".into())
                    })?;
                scan_api_inbox(&client, &self.reply_state, limit).await
            }
        }
    }

    async fn diagnostics(&self, page: &dyn PageHandle) -> Result<Value, KuraError> {
        let url = page.url().await.unwrap_or_default();
        let clean_url = Url::parse(&url)
            .ok()
            .and_then(|u| Some(format!("{}://{}{}", u.scheme(), u.host_str()?, u.path())))
            .unwrap_or(url);
        let st = self.state.lock().unwrap();
        Ok(json!({
            "url": clean_url,
            "query_capture_active": st.query_capture_active,
            "query_fingerprint": st.query_fingerprint,
            "cards_selector": CARDS_SELECTOR,
            "driver_attached": self.driver.is_some(),
        }))
    }

    async fn cleanup(&self, _page: &dyn PageHandle) -> Result<(), KuraError> {
        self.state.lock().unwrap().prepared = None;
        let detail = self.detail_tab.lock().unwrap().take();
        if let Some(tab) = detail {
            tab.close().await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod company_identity_tests {
    use super::*;

    #[test]
    fn chat_uses_only_the_exact_list_name_and_same_public_company_id() {
        let mut job = Job::new("liepin:1:1", "电商主播", "甲乙科技", "");
        assert!(chat_company_matches(&job, "甲乙科技", ""));
        let name = "杭州甲乙科技股份有限公司";
        assert!(!chat_company_matches(&job, name, ""));
        job.extra.insert("listed_company".into(), json!(name));
        assert!(!chat_company_matches(&job, name, ""));
        job.extra.insert("liepin_company_id".into(), json!("1234"));
        assert!(chat_company_matches(&job, name, "1234"));
        assert!(!chat_company_matches(&job, name, "1235"));
        assert!(!chat_company_matches(&job, "甲乙科技", "1235"));
        assert!(!chat_company_matches(&job, name, ""));
        assert!(!chat_company_matches(&job, "杭州甲乙科技有限公司", "1234"));
        assert!(!chat_company_matches(&job, "甲乙", "1234"));
        assert!(!chat_company_matches(&job, "", "1234"));
    }
}
