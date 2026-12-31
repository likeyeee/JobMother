//! BOSS 直聘 adapter ported with 100% behavioral parity from `src/boss_cli/browser.py`.

use crate::boss_filters::{filter_params, select_company_sizes, BossFilterPicker};
use crate::common::{
    build_conversation, description_hash, parse_query_map, percent_encode_strict,
    ConversationMessage, BOSS_MESSAGE_SCRIPT,
};
use crate::company_profile::{company_url, profile_script};
use crate::inbox::BossInboxReader;
use crate::js_scripts::{
    APPROVED_BOSS_PUBLIC_JS, BOSS_CARD_SCRIPT_JS, BOSS_CHAT_BINDING_JS, BOSS_DISMISS_POPUP_JS,
    BOSS_JOB_SUPPLEMENT_JS, CSS_PATH_JS,
};
use async_trait::async_trait;
use kura_types::config::{Config, MessageMode};
use kura_types::error::{clean_error_text, KuraError, SendResult, SendStatus};
use kura_types::models::{canonical_job_url, Job};
use kura_types::platforms::Platform;
use kura_types::traits::{
    BrowserDriver, ChatMessage, ConversationData, InboxEntry, MouseButton, PageHandle,
    PlatformAdapter,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use url::Url;
use uuid::Uuid;

pub const JOBS_URL: &str = "https://www.zhipin.com/web/geek/jobs";
pub const LOGIN_URL: &str = "https://www.zhipin.com/web/user/?ka=header-login";

pub const DEFAULT_SELECTORS: &[(&str, &str)] = &[
    ("profile", r#"a[href*="/web/geek/recommend"]"#),
    ("search_input", r#"input[placeholder="搜索职位、公司"]"#),
    (
        "search_results",
        ".job-list-box, .rec-job-list, .job-list-container, ul.job-list",
    ),
    (
        "city_trigger",
        ".cur-city-label, .city-select-label, .nav-city-box, .city-area-select, .condition-city, .filter-city",
    ),
    ("city_dialog", ".city-select-dialog"),
    (
        "city_current",
        ".cur-city-label, .nav-city-selected, .city-label.active, .city-item.active, .condition-city-select .active",
    ),
    ("filter_root", ".condition-filter-select"),
    (
        "description",
        ".job-sec-text, .job-description, .job-detail-description, .detail-content .text",
    ),
    (
        "detail_benefits",
        ".job-tags, .job-benefits, .job-welfare, .job-detail-welfare",
    ),
    (
        "detail_tags",
        ".job-keyword, .job-labels, .job-detail .tag-list, .job-sec .tag-list",
    ),
    ("detail_salary", ".name .salary"),
    (
        "recruiter",
        ".job-boss-info h2, .boss-name, .boss-info h2, .recruiter-name",
    ),
    (
        "chat_scope",
        r#".dialog-container, .chat-conversation, .chat-content, .chat-window, [role="dialog"]"#,
    ),
    (
        "chat_editor",
        r#"#chat-input, .input-area[contenteditable="true"], textarea.input-area, [contenteditable="true"][role="textbox"], textarea[placeholder*="消息"], [contenteditable="true"]"#,
    ),
    ("chat_send", ".send-message, .chat-op .btn-send"),
    (
        "outgoing_messages",
        ".message-item.item-myself .text-content, .message-item.is-self .text, .message-item.is-self .message-text, .message-item.is-me .text, .message-item.is-me .message-text, .message-item.send .text",
    ),
    ("inbox_root", ".chat-user"),
    ("inbox_list", ".chat-user .user-list-content"),
    (
        "inbox_rows",
        ".chat-user .user-list .friend-content:not(.drawer)",
    ),
    ("inbox_name", ".user-info .base-info .name-text"),
    (
        "inbox_company",
        ".user-info .base-info > span:not(.base-title)",
    ),
    ("inbox_position", ".chat-position-content .position-name"),
];

/// Canonical BOSS直聘 city query codes (`?city=<code>`).
/// Passing the explicit city code prevents BOSS from silently defaulting to the user's IP/profile city.
pub fn boss_city_code(city: &str) -> Option<&'static str> {
    let clean = city.trim().trim_end_matches('市');
    match clean {
        "全国" => Some("100010000"),
        "北京" => Some("101010100"),
        "上海" => Some("101020100"),
        "天津" => Some("101030100"),
        "重庆" => Some("101040100"),
        "哈尔滨" => Some("101050100"),
        "长春" => Some("101060100"),
        "沈阳" => Some("101070100"),
        "大连" => Some("101070200"),
        "呼和浩特" => Some("101080100"),
        "石家庄" => Some("101090100"),
        "保定" => Some("101090200"),
        "唐山" => Some("101090500"),
        "太原" => Some("101100100"),
        "西安" => Some("101110100"),
        "济南" => Some("101120100"),
        "青岛" => Some("101120200"),
        "烟台" => Some("101120500"),
        "潍坊" => Some("101120600"),
        "乌鲁木齐" => Some("101130100"),
        "拉萨" => Some("101140100"),
        "西宁" => Some("101150100"),
        "兰州" => Some("101160100"),
        "银川" => Some("101170100"),
        "郑州" => Some("101180100"),
        "洛阳" => Some("101180900"),
        "南京" => Some("101190100"),
        "无锡" => Some("101190200"),
        "苏州" => Some("101190400"),
        "南通" => Some("101190500"),
        "扬州" => Some("101190600"),
        "徐州" => Some("101190800"),
        "常州" => Some("101191100"),
        "武汉" => Some("101200100"),
        "杭州" => Some("101210100"),
        "嘉兴" => Some("101210300"),
        "宁波" => Some("101210400"),
        "绍兴" => Some("101210500"),
        "台州" => Some("101210600"),
        "温州" => Some("101210700"),
        "金华" => Some("101210900"),
        "合肥" => Some("101220100"),
        "芜湖" => Some("101220300"),
        "福州" => Some("101230100"),
        "厦门" => Some("101230200"),
        "莆田" => Some("101230400"),
        "泉州" => Some("101230500"),
        "漳州" => Some("101230600"),
        "南昌" => Some("101240100"),
        "长沙" => Some("101250100"),
        "贵阳" => Some("101260100"),
        "成都" => Some("101270100"),
        "广州" => Some("101280100"),
        "惠州" => Some("101280300"),
        "汕头" => Some("101280500"),
        "深圳" => Some("101280600"),
        "珠海" => Some("101280700"),
        "佛山" => Some("101280800"),
        "江门" => Some("101281100"),
        "东莞" => Some("101281600"),
        "中山" => Some("101281700"),
        "昆明" => Some("101290100"),
        "南宁" => Some("101300100"),
        "桂林" => Some("101300500"),
        "海口" => Some("101310100"),
        "三亚" => Some("101310200"),
        _ => None,
    }
}

/// Replace or append `city=<code>` on a BOSS search URL while preserving all other query parameters.
pub fn with_boss_city_param(raw_url: &str, code: &str) -> String {
    let Ok(mut parsed) = Url::parse(raw_url) else {
        return format!("{JOBS_URL}?city={code}");
    };
    let pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| k != "city")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    {
        let mut qp = parsed.query_pairs_mut();
        qp.clear();
        for (k, v) in pairs {
            qp.append_pair(&k, &v);
        }
        qp.append_pair("city", code);
    }
    parsed.to_string()
}

pub fn default_selector(key: &str, config: &Config) -> String {
    if let Some(custom) = config.selectors.get(key) {
        return custom.clone();
    }
    DEFAULT_SELECTORS
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| (*v).to_string())
        .unwrap_or_default()
}

pub fn gate_text_match(text: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?m)^(?:安全验证|请完成安全验证|请完成下方验证|请拖动.{0,40}|访问过于频繁.{0,60}|",
            r"操作过于频繁.{0,60}|您的访问.{0,40}异常.{0,40}|账号异常.{0,60}|",
            r".*今日.*沟通.*上限.*|.*今日.*打招呼.*上限.*|.*沟通次数.*已用完.*)$"
        ))
        .unwrap()
    });
    re.find(text).map(|m| m.as_str().chars().take(100).collect())
}

/// Check BOSS WAPI `{36, 37}` risk code from JSON response payload or URL redirect.
pub fn check_wapi_risk_code(code: &Value) -> Option<String> {
    let matched = match code {
        Value::Number(n) => matches!(n.as_i64(), Some(36) | Some(37)),
        Value::String(s) => matches!(s.as_str(), "36" | "37"),
        _ => false,
    };
    if matched {
        let label = match code {
            Value::Number(n) => n.to_string(),
            Value::String(s) => s.clone(),
            _ => "未知".to_string(),
        };
        Some(format!(
            "BOSS 返回环境/安全检查异常（code={label}）；请在浏览器手动处理网站验证，再重新运行；本次不再尝试搜索或发送"
        ))
    } else {
        None
    }
}

/// Check security redirect URL (`/web/passport/zp/security?code=...`).
pub fn check_security_redirect(address: &str) -> Option<String> {
    let parsed = Url::parse(address).ok()?;
    if parsed.host_str() == Some("www.zhipin.com")
        && parsed.path().starts_with("/web/passport/zp/security")
    {
        let code = parse_query_map(address)
            .get("code")
            .and_then(|v| v.first())
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .cloned()
            .unwrap_or_else(|| "未知".to_string());
        return Some(format!(
            "BOSS 安全检查拦截（code={code}）；页面跳转会清空搜索输入。请先在浏览器手动处理网站验证，再重新运行；本次不再尝试搜索或发送"
        ));
    }
    None
}

/// Infer requested employment type (`employment.py::requested_type`).
pub fn requested_employment_type(config: &Config, keyword: &str) -> Option<String> {
    let selected = config
        .search
        .filters
        .get("求职类型")
        .map(|s| s.trim())
        .unwrap_or("");
    let normalized = if config.platform == Platform::Zhaopin && selected == "兼职/临时" {
        "兼职"
    } else {
        selected
    };
    if !normalized.is_empty() {
        return match normalized {
            "实习" | "全职" | "兼职" => Some(normalized.to_string()),
            _ => None,
        };
    }
    static NOT_INTERN_RE: OnceLock<Regex> = OnceLock::new();
    let re = NOT_INTERN_RE.get_or_init(|| Regex::new(r"不.*实习|实习经历|实习经验").unwrap());
    let words: Vec<&str> = if !keyword.is_empty() {
        vec![keyword]
    } else {
        config.search.keywords.iter().map(String::as_str).collect()
    };
    if !words.is_empty()
        && words
            .iter()
            .all(|w| w.contains("实习") && !re.is_match(w))
    {
        return Some("实习".to_string());
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecoveryContext {
    keyword: String,
    city: String,
    filters: BTreeMap<String, String>,
    employment: Option<String>,
}

#[derive(Debug, Clone)]
struct RecoverySearch {
    context: RecoveryContext,
    parameters: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
struct CachedCompanyProfile {
    expires_at: Instant,
    company_industry: String,
    company_description: String,
    company_description_source: String,
    company_info_status: String,
}

#[derive(Debug, Clone)]
struct ChatBindingRecord {
    job_id: String,
    editor_path: String,
    token: String,
    scope_path: String,
}

#[derive(Debug, Clone)]
struct ApprovedJobBinding {
    job_id: String,
    page_id: String,
    token: String,
}

#[derive(Debug, Clone, Default)]
pub struct BossState {
    pub live_urls: HashMap<String, String>,
    pub search_keyword: String,
    pub recovery_keyword: String,
    recovery_search: Option<RecoverySearch>,
    pub search_filter_receipts: HashMap<String, Vec<String>>,
    pub security_errors: HashMap<String, String>,
    chat_bindings: HashMap<String, ChatBindingRecord>,
    approved_binding: Option<ApprovedJobBinding>,
    company_cache: HashMap<String, CachedCompanyProfile>,
    capture_seq: u64,
    pub last_expected_context: Option<String>,
}

/// Sanitize `CHAT_BINDING.diagnostics()` output (fixed reasons, booleans, bounded counts only).
pub fn sanitize_chat_binding_diagnostic(raw: &Value) -> Value {
    let valid_reasons: HashSet<&str> = [
        "none",
        "invalid",
        "outside_input",
        "url_changed",
        "scope_disconnected",
        "editor_disconnected",
        "control_disconnected",
        "containment_changed",
        "identity_root_disconnected",
        "control_mutation",
        "identity_mutation",
        "other_mutation",
        "missing_binding",
        "diagnostic_unavailable",
    ]
    .into_iter()
    .collect();

    let obj = raw.as_object();
    let reason = obj
        .and_then(|o| o.get("reason"))
        .and_then(Value::as_str)
        .filter(|r| valid_reasons.contains(r))
        .unwrap_or("diagnostic_unavailable");

    let mut out = serde_json::Map::new();
    out.insert("reason".into(), Value::String(reason.to_string()));

    for field in [
        "bindingPresent",
        "guardValid",
        "sameUrl",
        "scopeConnected",
        "editorConnected",
        "controlConnected",
        "editorContained",
        "controlContained",
        "editorSameAtPath",
        "controlSameAtPath",
        "rootsConnected",
        "selectedRowSameNow",
        "selectedRowConnected",
        "selectedRowTokenPresent",
        "selectedRowTokenSame",
        "selectedRowIdentitySame",
        "editorEmpty",
        "nameSame",
        "companySame",
        "titleSame",
        "continuityIntact",
        "recheckStarted",
        "recheckClicked",
        "witnessInstalled",
        "selectedRowObjectWitness",
    ] {
        let val = obj
            .and_then(|o| o.get(field))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        out.insert(field.into(), Value::Bool(val));
    }

    let groups: &[(&str, &[&str])] = &[
        ("mutationTypes", &["childList", "characterData", "attributes"]),
        (
            "mutationRoles",
            &[
                "name",
                "company",
                "title",
                "control",
                "identity_ancestor",
                "other",
            ],
        ),
        ("outsideInputs", &["pointerdown", "keydown"]),
        (
            "counts",
            &[
                "rootCount",
                "nameNodeCount",
                "companyNodeCount",
                "titleNodeCount",
                "companyNodesCaptured",
                "companyNodesOmitted",
                "headerCompanyNodesBefore",
                "headerCompanyNodesNow",
                "selectedRowsBefore",
                "selectedRowsNow",
                "relevantMutations",
                "ignoredAttributes",
            ],
        ),
    ];
    for (group, fields) in groups {
        let grp_obj = obj.and_then(|o| o.get(*group)).and_then(Value::as_object);
        let mut clean = serde_json::Map::new();
        for field in *fields {
            let v = grp_obj
                .and_then(|g| g.get(*field))
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .clamp(0, 1_000_000);
            clean.insert((*field).into(), json!(v));
        }
        out.insert((*group).into(), Value::Object(clean));
    }

    let company_fields = [
        "hasRects",
        "shown",
        "visibilityHidden",
        "rawExactJobCompany",
        "uniqueHeaderCompany",
        "inHeaderBaseInfo",
        "inCard",
        "inSelectedRow",
    ];
    let mut nodes_out = Vec::new();
    if let Some(arr) = obj.and_then(|o| o.get("companyNodes")).and_then(Value::as_array) {
        for item in arr.iter().take(8) {
            let Some(io) = item.as_object() else {
                continue;
            };
            let mut clean_node = serde_json::Map::new();
            for (phase, extra) in [("initial", false), ("current", true)] {
                let po = io.get(phase).and_then(Value::as_object);
                let mut cp = serde_json::Map::new();
                for f in company_fields {
                    cp.insert(
                        f.into(),
                        Value::Bool(po.and_then(|p| p.get(f)).and_then(Value::as_bool).unwrap_or(false)),
                    );
                }
                if extra {
                    for f in ["connected", "sameHeaderBaseInfo"] {
                        cp.insert(
                            f.into(),
                            Value::Bool(
                                po.and_then(|p| p.get(f)).and_then(Value::as_bool).unwrap_or(false),
                            ),
                        );
                    }
                }
                clean_node.insert(phase.into(), Value::Object(cp));
            }
            nodes_out.push(Value::Object(clean_node));
        }
    }
    out.insert("companyNodes".into(), Value::Array(nodes_out));
    Value::Object(out)
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct CollectedRow {
    url: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    company: String,
    #[serde(default)]
    company_url: String,
    #[serde(default)]
    salary: String,
    #[serde(default)]
    location: String,
    #[serde(default)]
    experience: String,
    #[serde(default)]
    education: String,
    #[serde(default)]
    tags: String,
    #[serde(default)]
    benefits: String,
    #[serde(default)]
    contacted: bool,
}

pub struct BossAdapter {
    driver: Option<Arc<dyn BrowserDriver>>,
    state: Mutex<BossState>,
}

impl Default for BossAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl BossAdapter {
    pub fn new() -> Self {
        Self {
            driver: None,
            state: Mutex::new(BossState::default()),
        }
    }

    pub fn with_driver(driver: Arc<dyn BrowserDriver>) -> Self {
        Self {
            driver: Some(driver),
            state: Mutex::new(BossState::default()),
        }
    }

    pub fn state_snapshot(&self) -> BossState {
        self.state.lock().unwrap().clone()
    }

    pub fn set_expected_context(&self, fingerprint: Option<String>) {
        self.state.lock().unwrap().last_expected_context = fingerprint;
    }

    /// Build the `CHAT_BINDING` evaluation script with JSON options.
    pub fn build_chat_binding_script(options: &Value) -> String {
        BOSS_CHAT_BINDING_JS.replace("__OPTIONS__", &serde_json::to_string(options).unwrap())
    }

    /// Build the BOSS `APPROVED_BOSS_PUBLIC` read script.
    pub fn build_approved_public_script(description_selector: &str) -> String {
        format!(
            "(() => {{ const descriptionSelector = {}; {} return readApproved(); }})()",
            serde_json::to_string(description_selector).unwrap(),
            APPROVED_BOSS_PUBLIC_JS
        )
    }

    async fn poll_security_capture(&self, page: &dyn PageHandle) -> Result<(), KuraError> {
        let after = self.state.lock().unwrap().capture_seq;
        if let Ok(events) = page.read_capture("boss", after).await {
            let mut st = self.state.lock().unwrap();
            for ev in events {
                if ev.seq > st.capture_seq {
                    st.capture_seq = ev.seq;
                }
                if let Some(code) = ev.payload.get("code") {
                    if let Some(err) = check_wapi_risk_code(code) {
                        st.security_errors.insert(page.id().to_string(), err);
                    }
                }
            }
        }
        Ok(())
    }

    pub async fn gate(&self, page: &dyn PageHandle, config: &Config) -> Result<(), KuraError> {
        if page.is_closed().await {
            return Err(KuraError::NeedsAttention("浏览器页面已关闭".to_string()));
        }
        let url = page.url().await?;
        if let Some(err) = check_security_redirect(&url) {
            self.state
                .lock()
                .unwrap()
                .security_errors
                .insert(page.id().to_string(), err.clone());
            return Err(KuraError::NeedsAttention(err));
        }
        self.poll_security_capture(page).await?;
        if let Some(err) = self
            .state
            .lock()
            .unwrap()
            .security_errors
            .values()
            .next()
            .cloned()
        {
            return Err(KuraError::NeedsAttention(err));
        }
        if url == "chrome-error://chromewebdata/" {
            return Err(KuraError::LayoutChanged(
                "浏览器显示网络加载错误页，需要恢复原搜索页面".to_string(),
            ));
        }
        if let Ok(parsed) = Url::parse(&url) {
            if let Some(host) = parsed.host_str() {
                if !host.is_empty() && host != "www.zhipin.com" {
                    return Err(KuraError::NeedsAttention(
                        "页面已离开 BOSS 直聘，请检查浏览器".to_string(),
                    ));
                }
            }
        }

        let probe = page
            .evaluate(
                r#"(() => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  const challenge = [...document.querySelectorAll('iframe[src*="captcha"], iframe[src*="verify"], .geetest_panel')].some(vis);
  return { text: (document.body?.innerText || ''), challenge };
})()"#,
            )
            .await?;

        if probe.get("challenge").and_then(Value::as_bool) == Some(true) {
            return Err(KuraError::NeedsAttention(
                "网站要求验证，请在浏览器手动完成后重新运行".to_string(),
            ));
        }
        let text = probe.get("text").and_then(Value::as_str).unwrap_or("");
        if let Some(matched) = gate_text_match(text) {
            return Err(KuraError::NeedsAttention(format!("网站暂停操作：{matched}")));
        }
        static LOGIN_PROMPT_RE: OnceLock<Regex> = OnceLock::new();
        let login_re = LOGIN_PROMPT_RE.get_or_init(|| Regex::new(r"扫码登录|短信登录|登录后继续").unwrap());
        if login_re.is_match(text) && !self.is_logged_in(page, config).await? {
            return Err(KuraError::NeedsAttention(
                "登录已失效，请重新登录 BOSS 直聘".to_string(),
            ));
        }
        Ok(())
    }

    pub async fn is_logged_in(&self, page: &dyn PageHandle, config: &Config) -> Result<bool, KuraError> {
        if !config.selectors.contains_key("profile") {
            if let Some(probe) = kura_browser::login_state_js("boss", None) {
                let state = page.evaluate(&probe).await?;
                if state == "verification" {
                    return Err(KuraError::NeedsAttention("网站要求验证，请在浏览器手动完成后重新运行".into()));
                }
                return Ok(state == "authenticated");
            }
        }
        let sel = default_selector("profile", config);
        let val = page
            .evaluate_with_arg(
                r#"sel => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  return [...document.querySelectorAll(sel)].some(e => {
    if (!vis(e)) return false;
    const t = (e.innerText || '').trim();
    return !!t && t !== '推荐';
  });
}"#,
                json!(sel),
            )
            .await?;
        Ok(val.as_bool().unwrap_or(false))
    }

    async fn wait_ready(&self, page: &dyn PageHandle, config: &Config) -> Result<(), KuraError> {
        let search_sel = default_selector("search_input", config);
        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        while Instant::now() < deadline {
            self.gate(page, config).await?;
            let url = page.url().await?;
            let path_ok = Url::parse(&url)
                .map(|u| u.path() == "/web/geek/jobs")
                .unwrap_or(false);
            if path_ok && self.is_logged_in(page, config).await? {
                let visible = page
                    .evaluate_with_arg(
                        r#"sel => {
  const e = document.querySelector(sel);
  return !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
}"#,
                        json!(search_sel),
                    )
                    .await?;
                if visible.as_bool().unwrap_or(false) {
                    return Ok(());
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Err(KuraError::NeedsAttention(
            "未检测到登录后的搜索页，请先登录；若已登录请运行诊断检查".to_string(),
        ))
    }

    async fn current_city_is(&self, page: &dyn PageHandle, config: &Config, city: &str) -> Result<bool, KuraError> {
        let target_norm = city.trim().trim_end_matches('市');
        let cur_url = page.url().await.unwrap_or_default();
        if let Some(expected_code) = boss_city_code(city) {
            if let Some(vals) = parse_query_map(&cur_url).get("city") {
                return Ok(vals.len() == 1 && vals[0] == expected_code);
            }
        }
        let sel = default_selector("city_current", config);
        let val = page
            .evaluate_with_arg(
                r#"args => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  const norm = s => (s || '').replace(/[\s\uE000-\uF8FF]/g, '').replace(/\[?切换\]?$/g, '').replace(/市$/, '');
  const isActiveCityEl = e => {
    const cls = String(e.className || '');
    if (/\b(cur-city-label|nav-city-selected)\b/.test(cls)) return true;
    if (/\b(active|selected|is-active)\b/.test(cls)) return true;
    if (e.getAttribute('aria-current') === 'true' || e.getAttribute('aria-selected') === 'true') return true;
    return !!e.closest('.cur-city-label, .nav-city-selected');
  };
  for (const e of document.querySelectorAll(args.sel)) {
    if (!vis(e) || !isActiveCityEl(e)) continue;
    if (norm(e.innerText) === args.city) return true;
  }
  return false;
}"#,
                json!({ "sel": sel, "city": target_norm }),
            )
            .await?;
        Ok(val.as_bool().unwrap_or(false))
    }

    async fn wait_city_applied(&self, page: &dyn PageHandle, config: &Config, city: &str) -> Result<bool, KuraError> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.gate(page, config).await?;
            if self.current_city_is(page, config, city).await? {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            tokio::time::sleep(Duration::from_millis(220)).await;
        }
    }

    fn record_city_receipt(&self, url: &str) {
        if let Some(vals) = parse_query_map(url).get("city").filter(|v| !v.is_empty()) {
            self.state
                .lock()
                .unwrap()
                .search_filter_receipts
                .insert("city".to_string(), vals.clone());
        }
    }

    pub async fn select_city(&self, page: &dyn PageHandle, config: &Config, city: &str) -> Result<(), KuraError> {
        self.gate(page, config).await?;
        if self.current_city_is(page, config, city).await? {
            self.record_city_receipt(&page.url().await?);
            return Ok(());
        }
        self.state
            .lock()
            .unwrap()
            .search_filter_receipts
            .remove("city");

        // Fast & deterministic path: apply canonical BOSS `?city=<code>` directly on the search URL.
        if let Some(code) = boss_city_code(city) {
            let cur_url = page.url().await?;
            let next_url = with_boss_city_param(&cur_url, code);
            page.goto(&next_url).await?;
            self.wait_ready(page, config).await?;
            if self.wait_city_applied(page, config, city).await? {
                self.wait_results(page, config).await?;
                self.record_city_receipt(&page.url().await?);
                return Ok(());
            }
        }

        // Direct hot-city chip click on search page (e.g. when a city is visible in the hot-city bar).
        let target_norm = city.trim().trim_end_matches('市');
        let hot_chip = page
            .evaluate_with_arg(
                r#"args => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  const norm = s => (s || '').replace(/[\s\uE000-\uF8FF]/g, '').replace(/市$/, '');
  const roots = [...document.querySelectorAll('.condition-city-select, .city-bar, .hot-city-list, .search-condition-wrapper, .filter-select-box')].filter(vis);
  const hits = [];
  for (const root of roots) {
    for (const e of root.querySelectorAll('a, li, span, button')) {
      if (!vis(e) || e.children.length) continue;
      if (norm(e.innerText) === args.city) hits.push(e);
    }
  }
  const uniq = [...new Set(hits)];
  if (uniq.length !== 1) return null;
  const r = uniq[0].getBoundingClientRect();
  return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
}"#,
                json!({ "city": target_norm }),
            )
            .await?;
        if let (Some(hx), Some(hy)) = (
            hot_chip.get("x").and_then(Value::as_f64),
            hot_chip.get("y").and_then(Value::as_f64),
        ) {
            page.click(hx, hy, MouseButton::Left).await?;
            if self.wait_city_applied(page, config, city).await? {
                self.wait_results(page, config).await?;
                self.record_city_receipt(&page.url().await?);
                return Ok(());
            }
        }

        let city_trigger = default_selector("city_trigger", config);
        let city_dialog = default_selector("city_dialog", config);
        let trigger = page
            .evaluate_with_arg(
                &format!(
                    r#"args => {{
  const pathFn = {CSS_PATH_JS};
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  const exact = [...document.querySelectorAll('*')].filter(e =>
    vis(e) && !e.children.length && ['城市', '全部城市', '切换'].includes((e.innerText || '').replace(/[\[\]\s]/g, '')));
  let candidates = exact;
  if (!candidates.length) {{
    const all = [...document.querySelectorAll(args.sel)].filter(e =>
      vis(e) && getComputedStyle(e).pointerEvents !== 'none' && /[\p{{L}}\p{{N}}]/u.test(e.innerText || ''));
    candidates = all.filter(e => !all.some(child => child !== e && e.contains(child)));
  }}
  if (!candidates.length) return {{ error: '找不到筛选入口：城市' }};
  const t = candidates[0];
  const r = t.getBoundingClientRect();
  return {{ path: pathFn(t), text: (t.innerText || '').trim(), x: r.left + r.width / 2, y: r.top + r.height / 2 }};
}}"#
                ),
                json!({ "sel": city_trigger }),
            )
            .await?;
        if let Some(err) = trigger.get("error").and_then(Value::as_str) {
            return Err(KuraError::LayoutChanged(err.to_string()));
        }
        let tx = trigger.get("x").and_then(Value::as_f64).unwrap_or(0.0);
        let ty = trigger.get("y").and_then(Value::as_f64).unwrap_or(0.0);
        page.click(tx, ty, MouseButton::Left).await?;

        let find_city_in_dialog = |group: Option<&str>| {
            let arg = json!({ "dialog": city_dialog, "city": target_norm, "group": group });
            async move {
                page.evaluate_with_arg(
                    r#"args => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  const norm = s => (s || '').replace(/[\s\uE000-\uF8FF]/g, '').replace(/市$/, '');
  const dialogs = [...document.querySelectorAll(args.dialog)].filter(vis);
  if (dialogs.length !== 1) return { status: 'bad_dialog', count: dialogs.length };
  const scope = dialogs[0];
  if (args.group) {
    const tabs = [...scope.querySelectorAll('*')].filter(e =>
      vis(e) && !e.children.length && (e.innerText || '').trim() === args.group);
    if (tabs.length !== 1) return { status: 'no_tab' };
    const r = tabs[0].getBoundingClientRect();
    return { status: 'tab', x: r.left + r.width / 2, y: r.top + r.height / 2 };
  }
  const matches = [...scope.querySelectorAll('*')].filter(e =>
    vis(e) && !e.children.length && norm(e.innerText) === args.city);
  if (matches.length === 1) {
    const r = matches[0].getBoundingClientRect();
    const ka = matches[0].closest('[ka]')?.getAttribute('ka') || '';
    return { status: 'found', x: r.left + r.width / 2, y: r.top + r.height / 2, ka };
  }
  if (matches.length > 1) return { status: 'ambiguous', count: matches.length };
  return { status: 'missing' };
}"#,
                    arg,
                )
                .await
            }
        };

        let mut opt = find_city_in_dialog(None).await?;
        if opt.get("status").and_then(Value::as_str) == Some("bad_dialog") {
            let count = opt.get("count").and_then(Value::as_u64).unwrap_or(0);
            return Err(KuraError::LayoutChanged(format!(
                "城市选择弹窗匹配到 {count} 个可见元素，请运行诊断检查"
            )));
        }
        if opt.get("status").and_then(Value::as_str) == Some("missing") {
            for group in ["ABCDE", "FGHJ", "KLMN", "PQRST", "WXYZ"] {
                let tab = find_city_in_dialog(Some(group)).await?;
                if tab.get("status").and_then(Value::as_str) == Some("tab") {
                    let gx = tab.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                    let gy = tab.get("y").and_then(Value::as_f64).unwrap_or(0.0);
                    page.click(gx, gy, MouseButton::Left).await?;
                    self.gate(page, config).await?;
                    opt = find_city_in_dialog(None).await?;
                    if opt.get("status").and_then(Value::as_str) == Some("found") {
                        break;
                    }
                }
            }
        }
        if opt.get("status").and_then(Value::as_str) != Some("found") {
            return Err(KuraError::LayoutChanged(format!(
                "城市选项“{city}”未唯一定位，任务已停止以避免错筛"
            )));
        }
        let ox = opt.get("x").and_then(Value::as_f64).unwrap_or(0.0);
        let oy = opt.get("y").and_then(Value::as_f64).unwrap_or(0.0);
        page.click(ox, oy, MouseButton::Left).await?;
        if self.wait_city_applied(page, config, city).await? {
            self.wait_results(page, config).await?;
            self.record_city_receipt(&page.url().await?);
            return Ok(());
        }
        Err(KuraError::LayoutChanged(format!(
            "无法确认“城市={city}”生效，任务已停止以避免错筛"
        )))
    }

    pub async fn select_filter(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        label: &str,
        value: &str,
    ) -> Result<(), KuraError> {
        if label == "公司规模" {
            return select_company_sizes(page, value, config).await;
        }
        if label == "城市" {
            return self.select_city(page, config, value).await;
        }
        let mut picker = BossFilterPicker::new(label, value, config, false);
        picker.select(page).await
    }

    pub fn confirm_search_filter_receipts(&self, url: &str, phase: &str) -> Result<(), KuraError> {
        let current = parse_query_map(url);
        let receipts = self.state.lock().unwrap().search_filter_receipts.clone();
        let mut changed = Vec::new();
        if let Some(expected_city) = receipts.get("city") {
            let actual_city = current.get("city").cloned().unwrap_or_default();
            if &actual_city != expected_city {
                changed.push("城市");
            }
        }
        for label in [
            "薪资待遇",
            "工作经验",
            "学历要求",
            "公司规模",
            "公司行业",
            "求职类型",
        ] {
            let (param, _) = filter_params(label);
            if let Some(expected) = receipts.get(param) {
                let actual = current.get(param).cloned().unwrap_or_default();
                if &actual != expected {
                    changed.push(label);
                }
            }
        }
        if !changed.is_empty() {
            return Err(KuraError::LayoutChanged(format!(
                "{}筛选在{}期间发生变化，请重新预览",
                changed.join("、"),
                phase
            )));
        }
        Ok(())
    }

    async fn collect_visible(&self, page: &dyn PageHandle, config: &Config) -> Result<Vec<Job>, KuraError> {
        let url = page.url().await?;
        self.confirm_search_filter_receipts(&url, "采集")?;
        let search_kw = self.state.lock().unwrap().search_keyword.clone();
        if !search_kw.is_empty() {
            let parsed = Url::parse(&url).ok();
            let path_ok = parsed
                .as_ref()
                .map(|u| u.path() == "/web/geek/jobs")
                .unwrap_or(false);
            let q_vals = parse_query_map(&url);
            if !path_ok || q_vals.get("query").map(Vec::as_slice) != Some(std::slice::from_ref(&search_kw)) {
                return Err(KuraError::LayoutChanged(
                    "页面已离开本次关键词搜索结果，未采集推荐职位".to_string(),
                ));
            }
            let input_val = page
                .evaluate_with_arg(
                    "sel => document.querySelector(sel)?.value || ''",
                    json!(default_selector("search_input", config)),
                )
                .await?;
            if input_val.as_str().unwrap_or("") != search_kw {
                return Err(KuraError::LayoutChanged(
                    "搜索关键词在采集期间发生变化，请重新开始".to_string(),
                ));
            }
        }
        let sel = default_selector("search_results", config);
        let collection = page
            .evaluate_with_arg(
                &format!("sel => ({BOSS_CARD_SCRIPT_JS})([...document.querySelectorAll(sel)])"),
                json!(sel),
            )
            .await?;
        if collection.get("status").and_then(Value::as_str) == Some("ambiguous") {
            return Err(KuraError::LayoutChanged(
                "发现多个独立职位列表，无法确认主搜索结果，未混入推荐职位".to_string(),
            ));
        }
        let rows: Vec<CollectedRow> = collection
            .get("rows")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let mut jobs = Vec::new();
        let mut st = self.state.lock().unwrap();
        for row in rows {
            let Ok((job_id, canon_url)) = canonical_job_url(&row.url) else {
                continue;
            };
            if row.title.is_empty() || row.company.is_empty() {
                continue;
            }
            let clean_company_url = company_url(&row.company_url);
            st.live_urls.insert(job_id.clone(), row.url);
            let mut job = Job::new(job_id, row.title, row.company, canon_url);
            job.platform = Platform::Boss;
            job.search_keyword = search_kw.clone();
            job.source = "BOSS 搜索结果区".to_string();
            job.company_url = clean_company_url;
            job.salary = row.salary;
            job.location = row.location;
            job.experience = row.experience;
            job.education = row.education;
            job.tags = row.tags;
            job.benefits = row.benefits;
            job.contacted = row.contacted;
            jobs.push(job);
        }
        Ok(jobs)
    }

    async fn wait_results(&self, page: &dyn PageHandle, config: &Config) -> Result<(), KuraError> {
        static EMPTY_RE: OnceLock<Regex> = OnceLock::new();
        let empty_re = EMPTY_RE
            .get_or_init(|| Regex::new(r"暂无相关职位|没有找到相关职位|没有找到符合条件|暂无搜索结果").unwrap());
        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        while Instant::now() < deadline {
            self.gate(page, config).await?;
            if !self.collect_visible(page, config).await?.is_empty() {
                return Ok(());
            }
            let text = page
                .evaluate("document.body?.innerText || ''")
                .await?
                .as_str()
                .unwrap_or("")
                .to_string();
            if empty_re.is_match(&text) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        Err(KuraError::LayoutChanged(
            "职位列表未加载或卡片结构变化；未将超时误判为零条结果".to_string(),
        ))
    }

    /// Scroll & pagination with DOM mutation check (`deliverdesk.listTurn`).
    pub async fn more(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        previous: &HashSet<String>,
    ) -> Result<bool, KuraError> {
        self.gate(page, config).await?;
        let collected = self.collect_visible(page, config).await?;
        let visible_before: HashSet<String> = collected.iter().map(|j| j.job_id.clone()).collect();
        if collected.is_empty() {
            let text = page
                .evaluate("document.body?.innerText || ''")
                .await?
                .as_str()
                .unwrap_or("")
                .to_string();
            if Regex::new(r"暂无相关职位|没有找到相关职位|没有找到符合条件|暂无搜索结果")
                .unwrap()
                .is_match(&text)
            {
                return Ok(false);
            }
            return Err(KuraError::LayoutChanged(
                "翻页期间职位列表暂未加载，未将空白页面当作处理完成".to_string(),
            ));
        }

        let results_sel = default_selector("search_results", config);
        let idle_secs = (config.browser.timeout_seconds.min(5)) as u64;
        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds.max(5) as u64 + idle_secs);
        let mut idle_deadline = Instant::now() + Duration::from_secs(idle_secs);
        let mut last_top: Option<f64> = None;
        let mut last_wheel: Option<Instant> = None;
        let mut at_bottom = false;
        let mut loading = false;

        while Instant::now() < deadline {
            self.gate(page, config).await?;
            let jobs = self.collect_visible(page, config).await?;
            if jobs
                .iter()
                .any(|j| !previous.contains(&j.job_id) || !visible_before.contains(&j.job_id))
            {
                return Ok(true);
            }
            if !jobs.is_empty() {
                let state = page
                    .evaluate_with_arg(
                        r#"sel => {
  const excluded = 'aside, .recommend-job-list, .recommend-list, .similar-job-list, [data-source="recommend"]';
  const visible = [...document.querySelectorAll(sel)].filter(e =>
    e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && !e.closest(excluded));
  const candidates = visible.filter(e => !visible.some(o => o !== e && e.contains(o)));
  if (candidates.length !== 1) return { ambiguous: true };
  const root = candidates[0];
  let scroller = document.scrollingElement, panel = null;
  for (let e = root; e && e !== document.scrollingElement; e = e.parentElement) {
    if (/auto|scroll/.test(getComputedStyle(e).overflowY) && e.clientHeight > 0) {
      if (!panel) panel = e;
      if (e.scrollHeight > e.clientHeight) { scroller = e; break; }
    }
  }
  if (scroller === document.scrollingElement && panel) scroller = panel;
  const r = root.getBoundingClientRect(), s = scroller.getBoundingClientRect();
  const docScroll = scroller === document.scrollingElement;
  const left = Math.max(0, r.left, docScroll ? 0 : s.left);
  const top = Math.max(0, r.top, docScroll ? 0 : s.top);
  const right = Math.min(innerWidth, r.right, docScroll ? innerWidth : s.right);
  const bottom = Math.min(innerHeight, r.bottom, docScroll ? innerHeight : s.bottom);
  let point = null;
  for (const fx of [.5, .25, .75]) for (const fy of [.5, .25, .75]) {
    if (right <= left || bottom <= top || point) continue;
    const x = left + (right - left) * fx, y = top + (bottom - top) * fy;
    const hit = document.elementFromPoint(x, y);
    if (hit && root.contains(hit)) point = { x, y };
  }
  const scope = docScroll ? root : scroller;
  const loadingNodes = [scope, ...scope.querySelectorAll('[aria-busy="true"], [role="progressbar"], .loading')];
  const loading = loadingNodes.some(e => {
    if (!e.matches('[aria-busy="true"], [role="progressbar"], .loading') || e.closest(excluded)) return false;
    const style = getComputedStyle(e), rect = e.getBoundingClientRect();
    const clip = docScroll ? { left: 0, top: 0, right: innerWidth, bottom: innerHeight } : s;
    return e.getClientRects().length && style.visibility !== 'hidden' && style.display !== 'none'
      && rect.right > Math.max(0, clip.left) && rect.left < Math.min(innerWidth, clip.right)
      && rect.bottom > Math.max(0, clip.top) && rect.top < Math.min(innerHeight, clip.bottom);
  });
  return { top: scroller.scrollTop, max: Math.max(0, scroller.scrollHeight - scroller.clientHeight), point, loading };
}"#,
                        json!(results_sel),
                    )
                    .await?;
                if state.get("ambiguous").and_then(Value::as_bool) == Some(true) {
                    return Err(KuraError::LayoutChanged(
                        "翻页期间无法确认唯一的主职位列表，请重新预览".to_string(),
                    ));
                }
                let cur_top = state.get("top").and_then(Value::as_f64).unwrap_or(0.0);
                let max_top = state.get("max").and_then(Value::as_f64).unwrap_or(0.0);
                at_bottom = max_top - cur_top <= 2.0;
                let was_loading = loading;
                loading = state.get("loading").and_then(Value::as_bool).unwrap_or(false);
                if let Some(prev_top) = last_top {
                    if (cur_top - prev_top).abs() > 1.0 {
                        idle_deadline = Instant::now() + Duration::from_secs(idle_secs);
                    }
                }
                if was_loading && !loading {
                    idle_deadline = Instant::now() + Duration::from_secs(idle_secs);
                }
                last_top = Some(cur_top);
                if at_bottom && !loading && Instant::now() >= idle_deadline {
                    break;
                }
                let wheel_due = last_wheel
                    .map(|t| t.elapsed() >= Duration::from_millis(500))
                    .unwrap_or(true);
                if (!at_bottom || last_wheel.is_none()) && wheel_due {
                    let Some(pt) = state.get("point").and_then(Value::as_object) else {
                        return Err(KuraError::LayoutChanged(
                            "职位列表滚动区域被遮挡，未将无法滚动当作处理完成".to_string(),
                        ));
                    };
                    let px = pt.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                    let py = pt.get("y").and_then(Value::as_f64).unwrap_or(0.0);
                    page.wheel(px, py, 0.0, 750.0).await?;
                    last_wheel = Some(Instant::now());
                }
            } else {
                at_bottom = false;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        if loading {
            return Err(KuraError::LayoutChanged(
                "职位列表仍显示加载中，等待已超时；请稍后继续，未将加载超时当作处理完成"
                    .to_string(),
            ));
        }
        if !at_bottom || Instant::now() < idle_deadline {
            return Err(KuraError::LayoutChanged(
                "职位列表尚未稳定滚动到底部或仍在加载，请稍后继续扫描".to_string(),
            ));
        }

        // Check `下一页` button/link and arm `deliverdesk.listTurn` DOM mutation check.
        let token = Uuid::new_v4().simple().to_string();
        let next_btn = page
            .evaluate_with_arg(
                r#"args => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  const candidates = [...document.querySelectorAll('a, button, [role="button"], [role="link"]')].filter(e =>
    vis(e) && (e.innerText || '').trim() === '下一页'
    && !e.disabled && e.getAttribute('aria-disabled') !== 'true'
    && !/(?:^|\s)(?:disabled|is-disabled)(?:\s|$)/.test(e.className || ''));
  if (!candidates.length) return { found: false };
  const roots = [...document.querySelectorAll(args.resultsSel)].filter(e =>
    vis(e) && !e.closest('aside, .recommend-job-list, .recommend-list, .similar-job-list, [data-source="recommend"]'));
  const main = roots.filter(e => !roots.some(o => o !== e && e.contains(o)));
  if (main.length !== 1) return { found: false, ambiguous: true };
  window[Symbol.for('deliverdesk.listTurn')] = {
    token: args.token,
    root: main[0],
    links: [...main[0].querySelectorAll('a[href*="/job_detail/"]')],
  };
  const markers = [...new Set([...document.querySelectorAll('[aria-current="page"], .options-pages .selected, .pagination .active')]
    .filter(vis).map(e => (e.innerText || '').trim()).filter(t => /^\d+$/.test(t)))];
  const r = candidates[0].getBoundingClientRect();
  return { found: true, markers, x: r.left + r.width / 2, y: r.top + r.height / 2 };
}"#,
                json!({ "resultsSel": results_sel, "token": token }),
            )
            .await?;
        if next_btn.get("found").and_then(Value::as_bool) != Some(true) {
            return Ok(false);
        }
        let marker_before = next_btn.get("markers").cloned().unwrap_or(json!([]));
        let url_before = page.url().await?;
        let page_param_before = parse_query_map(&url_before)
            .get("page")
            .cloned()
            .unwrap_or_default();
        let nx = next_btn.get("x").and_then(Value::as_f64).unwrap_or(0.0);
        let ny = next_btn.get("y").and_then(Value::as_f64).unwrap_or(0.0);
        page.click(nx, ny, MouseButton::Left).await?;

        let turn_deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        while Instant::now() < turn_deadline {
            self.gate(page, config).await?;
            let jobs = self.collect_visible(page, config).await?;
            if jobs.iter().any(|j| !visible_before.contains(&j.job_id)) {
                return Ok(true);
            }
            if !jobs.is_empty() {
                let url_now = page.url().await?;
                let page_param_now = parse_query_map(&url_now)
                    .get("page")
                    .cloned()
                    .unwrap_or_default();
                let check = page
                    .evaluate_with_arg(
                        r#"args => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden');
  const markers = [...new Set([...document.querySelectorAll('[aria-current="page"], .options-pages .selected, .pagination .active')]
    .filter(vis).map(e => (e.innerText || '').trim()).filter(t => /^\d+$/.test(t)))];
  const old = window[Symbol.for('deliverdesk.listTurn')];
  if (!old || old.token !== args.token) return { markers, changed: false };
  const roots = [...document.querySelectorAll(args.resultsSel)].filter(e =>
    vis(e) && !e.closest('aside, .recommend-job-list, .recommend-list, .similar-job-list, [data-source="recommend"]'));
  const main = roots.filter(e => !roots.some(o => o !== e && e.contains(o)));
  if (main.length !== 1) return { markers, changed: false };
  const links = [...main[0].querySelectorAll('a[href*="/job_detail/"]')];
  const changed = main[0] !== old.root || links.length !== old.links.length
    || links.some((link, i) => link !== old.links[i]);
  return { markers, changed };
}"#,
                        json!({ "resultsSel": results_sel, "token": token }),
                    )
                    .await?;
                let markers_now = check.get("markers").cloned().unwrap_or(json!([]));
                let marker_changed = markers_now != marker_before || page_param_now != page_param_before;
                if marker_changed && check.get("changed").and_then(Value::as_bool) == Some(true) {
                    return Ok(true);
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Err(KuraError::LayoutChanged(
            "已点击下一页，但未确认职位列表更新；请稍后继续，未将等待超时当作处理完成"
                .to_string(),
        ))
    }

    /// Safe non-editable popup dismissal (`BOSS_DISMISS_POPUP_JS`).
    pub async fn dismiss_obstructions(&self, page: &dyn PageHandle, config: &Config) -> Result<(), KuraError> {
        self.gate(page, config).await?;
        for _ in 0..3 {
            let res = page
                .evaluate(&format!(
                    r#"(() => {{
  const guard = {BOSS_DISMISS_POPUP_JS};
  const pathFn = {CSS_PATH_JS};
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  const controls = [...document.querySelectorAll('[role="dialog"] button, [role="dialog"] [role="button"], [aria-modal="true"] button, [aria-modal="true"] [role="button"], .dialog-wrap button, .dialog-container button, .boss-dialog button, .modal button, .dialog-close, .dialog__close, .boss-dialog__close, .modal-close')];
  for (const btn of controls) {{
    if (!vis(btn) || btn.disabled) continue;
    if (!guard(btn)) continue;
    const dialog = btn.closest('[role="dialog"], [aria-modal="true"], .dialog-wrap, .dialog-container, .boss-dialog, .modal');
    const r = btn.getBoundingClientRect();
    const token = 'kura-dismiss-' + Math.random().toString(36).slice(2);
    btn.setAttribute('data-kura-target', token); btn[Symbol.for('deliverdesk.clickTarget')] = token;
    return {{ found: true, token, dialogPath: pathFn(dialog), x: r.left + r.width / 2, y: r.top + r.height / 2 }};
  }}
  return {{ found: false }};
}})()"#
                ))
                .await?;
            if res.get("found").and_then(Value::as_bool) != Some(true) {
                return Ok(());
            }
            let token = res.get("token").and_then(Value::as_str).unwrap_or("");
            let dialog_path = res.get("dialogPath").and_then(Value::as_str).unwrap_or("");
            let x = res.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let y = res.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            if page.click_guarded(token, x, y).await.is_err() {
                continue;
            }
            let close_deadline = Instant::now() + Duration::from_millis(700);
            while Instant::now() < close_deadline {
                let still_vis = page
                    .evaluate_with_arg(
                        "p => { const e = document.querySelector(p); return !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden'); }",
                        json!(dialog_path),
                    )
                    .await?
                    .as_bool()
                    .unwrap_or(false);
                if !still_vis {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            self.gate(page, config).await?;
            let still_vis = page
                .evaluate_with_arg(
                    "p => { const e = document.querySelector(p); return !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden'); }",
                    json!(dialog_path),
                )
                .await?
                .as_bool()
                .unwrap_or(false);
            if still_vis {
                return Ok(());
            }
            tracing::info!(target: "kura::boss", "已关闭普通提示弹窗，重新核对页面");
        }
        Ok(())
    }

    async fn inspect_company(
        &self,
        page: &dyn PageHandle,
        job: &mut Job,
        config: &Config,
    ) -> Result<(), KuraError> {
        job.company_url = company_url(&job.company_url);
        job.company_description.clear();
        job.company_description_source.clear();
        job.company_industry.clear();
        job.company_info_status = "未读取到可确认的公司介绍".to_string();

        let script = profile_script(&job.company, &job.company_url, false);
        let info = page.evaluate(&script).await.ok().filter(|v| v.is_object());
        let Some(info) = info else {
            job.company_info_status = "公司资料归属未确认，未使用页面上的公司介绍".to_string();
            return Ok(());
        };
        job.company_url = company_url(info.get("url").and_then(Value::as_str).unwrap_or(""));
        job.company_industry = info
            .get("industry")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let desc = info
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !desc.is_empty() {
            job.company_description = desc.to_string();
            job.company_description_source = job.url.clone();
            job.company_info_status = "已读取职位页公司介绍".to_string();
            return Ok(());
        }
        if job.company_url.is_empty() {
            return Ok(());
        }
        let cache_key = format!("{}\n{}", job.company_url, job.company);
        if let Some(cached) = self.state.lock().unwrap().company_cache.get(&cache_key).cloned() {
            if cached.expires_at > Instant::now() {
                job.company_industry = cached.company_industry;
                job.company_description = cached.company_description;
                job.company_description_source = cached.company_description_source;
                job.company_info_status = cached.company_info_status;
                return Ok(());
            }
        }
        if let Some(driver) = &self.driver {
            if let Ok(cp) = driver.new_page(Platform::Boss).await {
                let mut blocked = false;
                let res: Result<(), KuraError> = async {
                    cp.goto(&job.company_url).await?;
                    let deadline = Instant::now() + Duration::from_secs(3);
                    loop {
                        match self.gate(cp.as_ref(), config).await {
                            Ok(()) => {}
                            Err(e @ KuraError::NeedsAttention(_)) => {
                                blocked = true;
                                return Err(e);
                            }
                            Err(e) => return Err(e),
                        }
                        let st_script = profile_script(&job.company, &job.company_url, true);
                        let st_info = cp.evaluate(&st_script).await?;
                        if let Some(d) = st_info
                            .get("description")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            job.company_description = d.to_string();
                            job.company_description_source = job.company_url.clone();
                            let ind = st_info.get("industry").and_then(Value::as_str).unwrap_or("");
                            if !ind.is_empty() {
                                job.company_industry = ind.to_string();
                            }
                            job.company_info_status = "已读取关联公司主页".to_string();
                            break;
                        }
                        if Instant::now() >= deadline {
                            job.company_info_status = "公司主页未提供可确认的介绍".to_string();
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                    Ok(())
                }
                .await;
                if !blocked {
                    let _ = cp.close().await;
                }
                if let Err(e @ KuraError::NeedsAttention(_)) = res {
                    return Err(e);
                }
                if res.is_err() {
                    job.company_info_status =
                        "公司主页读取失败，使用已取得的职位资料复核".to_string();
                }
                let ttl = if !job.company_description.is_empty() {
                    Duration::from_secs(1800)
                } else {
                    Duration::from_secs(60)
                };
                self.state.lock().unwrap().company_cache.insert(
                    cache_key,
                    CachedCompanyProfile {
                        expires_at: Instant::now() + ttl,
                        company_industry: job.company_industry.clone(),
                        company_description: job.company_description.clone(),
                        company_description_source: job.company_description_source.clone(),
                        company_info_status: job.company_info_status.clone(),
                    },
                );
            }
        }
        Ok(())
    }

    async fn find_contact_control(
        &self,
        page: &dyn PageHandle,
        existing: bool,
    ) -> Result<Option<(f64, f64, String)>, KuraError> {
        let labels = if existing {
            vec!["继续沟通", "已沟通"]
        } else {
            vec!["立即沟通", "打招呼"]
        };
        let res = page
            .evaluate_with_arg(
                r#"labels => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  const controls = [...document.querySelectorAll('a, button, [role="link"], [role="button"]')].filter(e =>
    vis(e) && labels.includes((e.innerText || '').trim()));
  if (controls.length > 1) return { status: 'ambiguous' };
  if (controls.length === 0) return { status: 'none' };
  const c = controls[0], r = c.getBoundingClientRect();
  return { status: 'found', x: r.left + r.width / 2, y: r.top + r.height / 2, label: (c.innerText || '').trim() };
}"#,
                json!(labels),
            )
            .await?;
        match res.get("status").and_then(Value::as_str) {
            Some("ambiguous") => Err(KuraError::LayoutChanged(
                "详情中有多个沟通按钮，无法确定发送目标".to_string(),
            )),
            Some("found") => Ok(Some((
                res.get("x").and_then(Value::as_f64).unwrap_or(0.0),
                res.get("y").and_then(Value::as_f64).unwrap_or(0.0),
                res.get("label")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            ))),
            _ => Ok(None),
        }
    }

    pub async fn release_approved_job(&self, page: &dyn PageHandle) {
        let binding = self.state.lock().unwrap().approved_binding.take();
        if let Some(b) = binding {
            if !page.is_closed().await {
                let _ = page
                    .evaluate_with_arg(
                        "tok => { const b = window[Symbol.for('deliverdesk.approvedBossContact')]; if (b?.token === tok) b.dispose(); }",
                        json!(b.token),
                    )
                    .await;
            }
        }
    }

    async fn check_chat_binding(
        &self,
        page: &dyn PageHandle,
        editor_selector: &str,
        token: &str,
        confirm: bool,
    ) -> Result<bool, KuraError> {
        let op = if confirm { "confirm" } else { "check" };
        let val = page
            .evaluate_with_arg(
                &format!(
                    r#"args => {{
  const e = document.querySelector(args.editor);
  if (!e) return false;
  const b = e[Symbol.for('deliverdesk.chatIdentity')];
  return !!b && b.token === args.token && b.{op}();
}}"#
                ),
                json!({ "editor": editor_selector, "token": token }),
            )
            .await?;
        Ok(val.as_bool().unwrap_or(false))
    }

    async fn check_conversation_declined(
        &self,
        page: &dyn PageHandle,
        scope_path: &str,
    ) -> Result<bool, KuraError> {
        let val = page
            .evaluate_with_arg(
                r#"sel => {
  const scope = document.querySelector(sel) || document.body;
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden');
  return [...scope.querySelectorAll('*')].some(e =>
    vis(e) && !e.children.length && /^(?:感谢您的关注[，,]\s*暂时不合适该职位[。！!]?|对方已拒绝沟通)$/.test((e.innerText || '').trim()));
}"#,
                json!(scope_path),
            )
            .await?;
        Ok(val.as_bool().unwrap_or(false))
    }

    async fn has_delivery_receipt(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        scope_path: &str,
        message: &str,
        after: usize,
    ) -> Result<bool, KuraError> {
        let pin = self
            .state
            .lock()
            .unwrap()
            .chat_bindings
            .get(page.id())
            .cloned();
        let editor_sel = pin
            .as_ref()
            .map(|b| b.editor_path.clone())
            .unwrap_or_else(|| default_selector("chat_editor", config));
        let outgoing_sel = default_selector("outgoing_messages", config);
        let val = page
            .evaluate_with_arg(
                r#"args => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  const scope = document.querySelector(args.scope);
  const editor = document.querySelector(args.editor);
  if (!scope || !editor || !scope.contains(editor) || !args.message.trim()) return false;
  const binding = editor[Symbol.for("deliverdesk.chatIdentity")];
  if (args.token && (!binding || binding.token!==args.token || !binding.check())) return false;
  const draft = editor.getAttribute('contenteditable') === 'true' ? (editor.innerText || '') : (editor.value || '');
  if (draft.trim()) return false;
  if ([...scope.querySelectorAll('*')].some(e => vis(e) && !e.children.length && (e.innerText || '').trim() === '发送失败')) return false;
  const msgs = [...scope.querySelectorAll(args.outgoing)].filter(e => vis(e) && (e.innerText || '').trim() === args.message);
  if (msgs.length !== args.after + 1) return false;
  for (const item of msgs.slice(args.after)) {
    const bubble = item.closest('.message-item');
    if (!bubble) continue;
    const ok = [...bubble.querySelectorAll('.message-status,.status-delivery,.status-read,[data-message-status]')]
      .some(m => vis(m) && !item.contains(m) && /^(?:送达|已送达|已读|发送成功)$/.test((m.innerText || '').trim()));
    if (ok) return true;
  }
  return false;
}"#,
                json!({
                    "scope": scope_path,
                    "editor": editor_sel,
                    "outgoing": outgoing_sel,
                    "token": pin.as_ref().map(|b| &b.token),
                    "message": message,
                    "after": after,
                }),
            )
            .await?;
        Ok(val.as_bool().unwrap_or(false))
    }

    /// Expose inbox scan helper using `BossInboxReader`.
    pub async fn scan_inbox_rows(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        limit: usize,
    ) -> Result<Vec<InboxEntry>, KuraError> {
        let mut reader = BossInboxReader::from_config(config);
        reader.open(page).await?;
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        loop {
            let rows = reader.rows(page).await?;
            for row in rows {
                if !seen.insert(row.token.clone()) {
                    continue;
                }
                let mut extra = serde_json::Map::new();
                extra.insert("token".into(), Value::String(row.token.clone()));
                extra.insert("hasDraft".into(), Value::Bool(row.has_draft));
                extra.insert("signature".into(), Value::String(row.signature));
                out.push(InboxEntry {
                    job_id: String::new(),
                    contact_id: row.token,
                    title: String::new(),
                    company: row.company,
                    recruiter: row.name,
                    preview: row.preview,
                    unread: row.unread,
                    job: None,
                    extra,
                });
                if out.len() >= limit {
                    return Ok(out);
                }
            }
            if !reader.next_page(page).await? {
                break;
            }
        }
        Ok(out)
    }

    /// Install `CHAT_BINDING` observer and run cold-start recheck witness if needed.
    #[allow(clippy::too_many_arguments)]
    pub async fn install_chat_binding(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        job: &Job,
        scope_path: &str,
        editor_path: &str,
        control_path: &str,
        allow_recheck: bool,
        allow_untokened_row: bool,
        recheck_from: Option<&str>,
    ) -> Result<String, KuraError> {
        let token = Uuid::new_v4().simple().to_string();
        let mut options = json!({
            "token": token,
            "editor": editor_path,
            "control": control_path,
            "title": job.title,
            "company": job.company,
            "nameSelector": default_selector("inbox_name", config),
            "rowSelector": default_selector("inbox_rows", config),
            "editorSelector": default_selector("chat_editor", config),
            "allowRecheck": allow_recheck,
            "allowUntokenedRow": allow_untokened_row,
        });
        if let Some(prev) = recheck_from {
            options["recheckFrom"] = Value::String(prev.to_string());
        }
        let body = Self::build_chat_binding_script(&options);
        let script = format!(
            "scopeSel => {{ const scope = document.querySelector(scopeSel); if (!scope) return false; return ({body})(scope); }}"
        );
        let ok = page
            .evaluate_with_arg(&script, json!(scope_path))
            .await?
            .as_bool()
            .unwrap_or(false);
        if !ok {
            return Err(KuraError::LayoutChanged(
                "核对职位期间收件人发生变化，请重新核对；未继续发送".to_string(),
            ));
        }
        self.state.lock().unwrap().chat_bindings.insert(
            page.id().to_string(),
            ChatBindingRecord {
                job_id: job.job_id.clone(),
                editor_path: editor_path.to_string(),
                token: token.clone(),
                scope_path: scope_path.to_string(),
            },
        );
        Ok(token)
    }

    pub async fn chat_binding_diagnostics(
        &self,
        page: &dyn PageHandle,
        token: &str,
    ) -> Value {
        let raw = page
            .evaluate_with_arg(
                r#"tok => {
  const b = document[Symbol.for('deliverdesk.chatIdentityDiagnostic')];
  return b && b.token === tok ? b.diagnostics() : { reason: 'missing_binding', bindingPresent: false };
}"#,
                json!(token),
            )
            .await
            .unwrap_or_else(|_| json!({ "reason": "diagnostic_unavailable" }));
        sanitize_chat_binding_diagnostic(&raw)
    }

    /// Navigate only to the site's own existing-conversation link. Never repeat
    /// the first-contact action to recover a failed or incomplete delivery.
    async fn open_existing_chat(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<(), KuraError> {
        self.gate(page, config).await?;
        if canonical_job_url(&page.url().await?)?.0 != job.job_id {
            return Err(KuraError::LayoutChanged("会话入口的职位编号已变化".into()));
        }
        let target = page.evaluate_with_arg(r#"x => {
          const shown = n => n.getClientRects().length && getComputedStyle(n).visibility !== 'hidden';
          const all = s => [...document.querySelectorAll(s)].filter(shown);
          const same = (n,t) => !!t && n.innerText.trim() === t;
          if (location.origin !== 'https://www.zhipin.com' || location.pathname !== '/job_detail/'+x.id+'.html'
              || !all('h1').some(n => same(n,x.title))
              || !all('.company-info a, .company-name, .sider-company a').some(n => same(n,x.company))) return '';
          const links = all('.btn-startchat[redirect-url]').filter(n => same(n,'继续沟通') || same(n,'已沟通'));
          if (links.length !== 1) return '';
          const u = new URL(links[0].getAttribute('redirect-url'), location.href);
          if (u.origin !== location.origin || u.pathname !== '/web/geek/chat' || u.username || u.password ||
              u.searchParams.getAll('jobId').length !== 1 || u.searchParams.get('jobId') !== x.id ||
              u.searchParams.getAll('id').length !== 1 || !u.searchParams.get('id')) return '';
          return u.href;
        }"#, json!({"id":job.job_id, "title":job.title, "company":job.company})).await?;
        let url = target.as_str().filter(|v| !v.is_empty()).ok_or_else(||
            KuraError::LayoutChanged("无法核对原职位的继续沟通入口，未重新发起沟通".into()))?;
        self.state.lock().unwrap().chat_bindings.remove(page.id());
        page.goto(url).await.map_err(|_| KuraError::LayoutChanged("打开原职位会话失败，未重新发起沟通".into()))?;
        self.gate(page, config).await
    }

    /// Modern BOSS renders the job card without a link. Pin the current row
    /// and editor, open its read-only job page and check the actual job ID.
    async fn bind_position_card(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        job: &Job,
        probe: &Value,
    ) -> Result<(String, String), KuraError> {
        let driver = self.driver.as_ref().ok_or_else(|| KuraError::LayoutChanged(
            "核对职位卡片需要当前账号的求职浏览器".into()))?;
        let scope = probe["scopePath"].as_str().unwrap_or_default();
        let editor = probe["editorPath"].as_str().unwrap_or_default();
        let card = probe["cardPath"].as_str().unwrap_or_default();
        let tabs: HashSet<_> = driver.list_tabs().await?.into_iter().map(|t| t.id).collect();
        let token = self.install_chat_binding(page, config, job, scope, editor, card, false, false, None).await?;
        let point = page.evaluate_with_arg(r#"x => {
          const e = document.querySelector(x.card), input = document.querySelector(x.editor);
          const b = input?.[Symbol.for('deliverdesk.chatIdentity')];
          if (!e || !b || b.token !== x.token || !b.check() || e.innerText.trim() !== x.title) return null;
          e[Symbol.for('deliverdesk.actionGuard')] = () => b.check() && e.isConnected && e.innerText.trim() === x.title;
          Object.defineProperty(e,Symbol.for('deliverdesk.clickTarget'),{value:x.token,configurable:true});
          const r=e.getBoundingClientRect();
          return {x:r.left+r.width/2,y:r.top+r.height/2};
        }"#, json!({"card":card,"editor":editor,"title":job.title,"token":token})).await?;
        let (Some(x),Some(y)) = (point["x"].as_f64(),point["y"].as_f64()) else {
            return Err(KuraError::LayoutChanged("查看职位前会话已变化".into()));
        };
        page.click_guarded(&token,x,y).await.map_err(|_| KuraError::LayoutChanged(
            "无法打开当前会话的职位卡片，未发送".into()))?;
        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds.min(8) as u64);
        loop {
            if let Some(tab) = driver.active_page().await.filter(|p| !tabs.contains(p.id()) && p.platform() == Platform::Boss) {
                let address = tab.url().await?;
                if address != "about:blank" && !address.is_empty() {
                    self.gate(tab.as_ref(),config).await?;
                    let matches = canonical_job_url(&address).is_ok_and(|(id,_)| id == job.job_id);
                    if !matches {
                        return Err(KuraError::LayoutChanged("聊天职位卡片的编号与投递目标不同，未发送".into()));
                    }
                    let ready = tab.evaluate_with_arg(r#"x => {
                      const title = [...document.querySelectorAll('h1')].some(n=>n.innerText.trim()===x.title);
                      const company = [...document.querySelectorAll('.company-info a,.company-name,.sider-company a')].some(n=>n.innerText.trim()===x.company);
                      return title && company && location.pathname === '/job_detail/'+x.id+'.html';
                    }"#,json!({"title":job.title,"company":job.company,"id":job.job_id})).await?;
                    if ready == true {
                        tab.close().await?;
                        page.show().await?;
                        self.gate(page,config).await?;
                        if self.check_chat_binding(page,editor,&token,true).await? {
                            return Ok((editor.to_string(),scope.to_string()));
                        }
                        return Err(KuraError::LayoutChanged("核对职位时会话发生变化，未发送".into()));
                    }
                }
            }
            if Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged("未确认聊天职位编号和公司，未发送".into()));
            }
            tokio::time::sleep(Duration::from_millis(180)).await;
        }
    }

    async fn wait_for_chat(
        &self, page: &dyn PageHandle, config: &Config, job: &Job,
    ) -> Result<(String, String), KuraError> {
        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        loop {
            self.gate(page, config).await?;
            let ready = page.evaluate_with_arg(r#"sel => {
                const visible = n => !!n.getClientRects().length && getComputedStyle(n).visibility !== 'hidden';
                return [...document.querySelectorAll(sel)].filter(visible).length === 1 &&
                    (location.pathname !== '/web/geek/chat' ||
                    [...document.querySelectorAll('.chat-conversation .position-name')].some(n => visible(n) && n.innerText.trim()) &&
                    [...document.querySelectorAll('.chat-user .friend-content.selected')].some(visible));
            }"#,json!(default_selector("chat_editor",config))).await?;
            if ready == true {
                // A cold conversation renders the position, then fills the rest
                // of its header. Wait for that render before pinning the nodes.
                let settled = page.evaluate(r#"new Promise(resolve=>{
                  const pane = document.querySelector('.chat-conversation');
                  if (!pane) return resolve(location.pathname!=='/web/geek/chat');
                  let quiet, timer;
                  const header = pane.querySelector('.user-info-wrap')?.parentElement || pane;
                  const card = pane.querySelector('.chat-position-content');
                  const done = ok => {
                    clearTimeout(quiet); clearTimeout(timer); observer.disconnect();
                    document.removeEventListener('pointerdown',cancel,true);
                    document.removeEventListener('keydown',cancel,true);
                    resolve(ok && pane.isConnected && header.isConnected && !!card?.isConnected);
                  };
                  const cancel = () => done(false);
                  const reset = () => { clearTimeout(quiet); quiet=setTimeout(()=>done(true),1200); };
                  const observer = new MutationObserver(reset);
                  for (const node of [header,card]) if(node) observer.observe(node,{subtree:true,childList:true,characterData:true});
                  document.addEventListener('pointerdown',cancel,true);
                  document.addEventListener('keydown',cancel,true);
                  timer=setTimeout(cancel,4500); reset();
                })"#).await?;
                if settled != true {
                    return Err(KuraError::LayoutChanged("职位卡片加载期间会话不稳定，未发送".into()));
                }
                self.gate(page,config).await?;
                return self.resolve_chat_scope(page,config,job).await;
            }
            if Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged("原职位聊天页未出现唯一的输入框和选中会话".into()));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    async fn resolve_chat_scope(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        job: &Job,
    ) -> Result<(String, String), KuraError> {
        let editor_sel = default_selector("chat_editor", config);
        let scope_sel = default_selector("chat_scope", config);
        let existing_binding = self
            .state
            .lock()
            .unwrap()
            .chat_bindings
            .get(page.id())
            .cloned();
        if let Some(binding) = existing_binding {
            if binding.job_id != job.job_id
                || !self
                    .check_chat_binding(page, &binding.editor_path, &binding.token, false)
                    .await?
            {
                return Err(KuraError::LayoutChanged(
                    "已核对的会话发生变化，请重新核对收件人；未继续发送".to_string(),
                ));
            }
            return Ok((binding.editor_path, binding.scope_path));
        }

        let probe = page
            .evaluate_with_arg(
                &format!(
                    r#"args => {{
  const pathFn = {CSS_PATH_JS};
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  const editors = [...document.querySelectorAll(args.editorSel)].filter(vis);
  if (editors.length !== 1) return {{ status: 'bad_editor', count: editors.length }};
  const editor = editors[0];
  const scopes = [...document.querySelectorAll(args.scopeSel)].filter(s => vis(s) && s.contains(editor));
  if (location.origin === 'https://www.zhipin.com' && location.pathname === '/web/geek/chat') {{
    const pane = editor.closest('.chat-conversation');
    const one = (el,sel) => {{
      const found = [...(el?.querySelectorAll(sel)||[])].filter(vis);
      return found.length === 1 ? found[0] : null;
    }};
    const name = one(pane,'.user-info .base-info .name-text');
    const title = one(pane,'.chat-position-content .position-name');
    const row = one(document,'.chat-user .user-list .friend-content.selected:not(.drawer)');
    const exact = (n,text) => !!text && n?.innerText.trim() === text;
    const company = (root,sel) => [...(root?.querySelectorAll(sel)||[])].filter(n=>vis(n)&&exact(n,args.company)).length===1;
    if (!pane || !row || !name || !title || !exact(title,args.title) || !exact(name,args.name)
        || !exact(one(row,'.name-text'),args.name)
        || !company(row,'.title-box .name-box > span:not(.name-text)')
        || !company(pane,'.user-info .base-info > span:not(.base-title)')) return {{status:'identity_mismatch'}};
    return {{status:'position',scopePath:pathFn(pane),editorPath:pathFn(editor),cardPath:pathFn(title)}};
  }}
  const valid = [];
  const observed = [];
  for (const s of scopes) {{
    const links = [...s.querySelectorAll('a[href*="/job_detail/"]')].filter(vis).map(a => a.href);
    observed.push(...links);
    if (links.length > 0 && links.every(h => h.includes('/job_detail/' + args.jobId + '.html'))) {{
      if (args.company && (s.innerText || '').includes(args.company)) valid.push({{ path:pathFn(s) }});
    }}
  }}
  if (valid.length) return {{ status: 'direct', scope: valid[valid.length - 1], editorPath: pathFn(editor) }};
  if (observed.length) return {{ status: 'mismatch' }};
  return {{ status: 'needs_popup', editorPath: pathFn(editor) }};
}}"#
                ),
                json!({
                    "editorSel": editor_sel,
                    "scopeSel": scope_sel,
                    "jobId": job.job_id,
                    "title": job.title,
                    "company": job.company,
                    "name": job.recruiter.split_whitespace().next().unwrap_or_default(),
                }),
            )
            .await?;

        match probe.get("status").and_then(Value::as_str) {
            Some("bad_editor") => {
                let c = probe.get("count").and_then(Value::as_u64).unwrap_or(0);
                Err(KuraError::LayoutChanged(format!(
                    "聊天输入框匹配到 {c} 个可见元素，请运行诊断检查"
                )))
            }
            Some("position") => {
                let result = self.bind_position_card(page,config,job,&probe).await;
                if result.is_err() {
                    self.state.lock().unwrap().chat_bindings.remove(page.id());
                }
                result
            }
            Some("identity_mismatch") => Err(KuraError::LayoutChanged(
                "选中会话、招聘方、公司或职位标题不一致，未发送".into()
            )),
            Some("direct") => {
                let scope_path = probe
                    .get("scope")
                    .and_then(|s| s.get("path"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let editor_path = probe
                    .get("editorPath")
                    .and_then(Value::as_str)
                    .unwrap_or(&editor_sel)
                    .to_string();
                Ok((editor_path, scope_path))
            }
            Some("mismatch") => Err(KuraError::LayoutChanged(
                "当前会话中的职位链接与目标不一致".to_string(),
            )),
            _ => Err(KuraError::LayoutChanged(
                "无法通过当前会话中的职位链接或查看职位入口确认收件人".to_string(),
            )),
        }
    }
}

#[async_trait]
impl PlatformAdapter for BossAdapter {
    fn platform(&self) -> Platform {
        Platform::Boss
    }

    async fn ensure_logged_in(
        &self,
        page: &dyn PageHandle,
        timeout_secs: u32,
    ) -> Result<(), KuraError> {
        let cfg = Config::default();
        // The first document may still be about:blank, or the SPA may not have
        // mounted its header. Do not replace a restored session with the QR page.
        let ready_by = Instant::now() + Duration::from_secs(u64::from(timeout_secs.min(8)));
        loop {
            let url = page.url().await?;
            if let Some(err) = check_security_redirect(&url) {
                return Err(KuraError::NeedsAttention(err));
            }
            if let Ok(u) = Url::parse(&url) {
                if u.host_str() == Some("www.zhipin.com") {
                    if self.is_logged_in(page, &cfg).await? {
                        self.gate(page, &cfg).await?;
                        page.show().await?;
                        return Ok(());
                    }
                    if u.path().starts_with("/web/user") {
                        break;
                    }
                }
            }
            if Instant::now() >= ready_by {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        page.goto(LOGIN_URL).await?;
        page.show().await?;
        let deadline = Instant::now() + Duration::from_secs(timeout_secs as u64);
        let mut stable_since: Option<Instant> = None;
        let mut blank_since: Option<Instant> = None;
        let mut last_url = String::new();

        while Instant::now() < deadline {
            if page.is_closed().await {
                return Err(KuraError::NeedsAttention("登录页面已关闭".to_string()));
            }
            let cur_url = page.url().await?;
            if let Some(err) = check_security_redirect(&cur_url) {
                return Err(KuraError::NeedsAttention(err));
            }
            if cur_url == "about:blank" {
                let start = blank_since.get_or_insert_with(Instant::now);
                if start.elapsed() >= Duration::from_secs(3) {
                    return Err(KuraError::NeedsAttention(
                        "登录页意外跳到 about:blank，已停止并移除过期二维码截图；这不是普通的扫码超时，请检查浏览器环境"
                            .to_string(),
                    ));
                }
            } else {
                blank_since = None;
            }
            let url_changed = cur_url != last_url;
            last_url = cur_url.clone();
            let parsed = Url::parse(&cur_url).ok();
            let host_ok = parsed
                .as_ref()
                .map(|u| u.host_str() == Some("www.zhipin.com"))
                .unwrap_or(false);
            let path_ok = parsed
                .as_ref()
                .map(|u| {
                    matches!(
                        u.path(),
                        "/" | "/web/user/" | "/web/geek/jobs" | "/web/geek/recommend"
                    )
                })
                .unwrap_or(false);
            if host_ok && path_ok && self.is_logged_in(page, &cfg).await? {
                if url_changed || stable_since.is_none() {
                    stable_since = Some(Instant::now());
                }
                if stable_since
                    .map(|t| t.elapsed() >= Duration::from_secs(3))
                    .unwrap_or(false)
                {
                    return Ok(());
                }
            } else {
                stable_since = None;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Err(KuraError::NeedsAttention("等待登录超时；请重新登录".to_string()))
    }

    async fn search(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        keyword: &str,
    ) -> Result<(), KuraError> {
        let _ = page.reset_capture("boss").await;
        let employment = requested_employment_type(config, keyword);
        let ctx = RecoveryContext {
            keyword: keyword.to_string(),
            city: config.search.city.clone(),
            filters: config.search.filters.clone(),
            employment: employment.clone(),
        };
        let mut query_str = format!("query={}", percent_encode_strict(keyword));
        let mut has_city_param = false;
        if let Some(prev) = self.state.lock().unwrap().recovery_search.clone() {
            if prev.context == ctx {
                for (k, v) in prev.parameters {
                    if k == "city" {
                        has_city_param = true;
                    }
                    query_str.push('&');
                    query_str.push_str(&percent_encode_strict(&k));
                    query_str.push('=');
                    query_str.push_str(&percent_encode_strict(&v));
                }
            }
        }
        if !has_city_param {
            if let Some(code) = boss_city_code(&config.search.city) {
                query_str.push_str("&city=");
                query_str.push_str(code);
            }
        }
        {
            let mut st = self.state.lock().unwrap();
            st.search_keyword.clear();
            st.search_filter_receipts.clear();
        }
        self.gate(page, config).await?;
        page.goto(&format!("{JOBS_URL}?{query_str}")).await?;
        self.wait_ready(page, config).await?;

        let search_sel = default_selector("search_input", config);
        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        loop {
            let cur_url = page.url().await?;
            let q = parse_query_map(&cur_url);
            let input_val = page
                .evaluate_with_arg(
                    "sel => document.querySelector(sel)?.value || ''",
                    json!(search_sel),
                )
                .await?
                .as_str()
                .unwrap_or("")
                .to_string();
            if q.get("query").map(Vec::as_slice) == Some(&[keyword.to_string()])
                && input_val == keyword
            {
                break;
            }
            if Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged("无法确认搜索关键词已生效".to_string()));
            }
            self.gate(page, config).await?;
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        self.state.lock().unwrap().search_keyword = keyword.to_string();
        self.wait_results(page, config).await?;
        self.select_city(page, config, &config.search.city).await?;

        let remember = |label: &str, url: &str| {
            let (param, _) = filter_params(label);
            if !param.is_empty() {
                let vals = parse_query_map(url)
                    .get(param)
                    .cloned()
                    .unwrap_or_default();
                self.state
                    .lock()
                    .unwrap()
                    .search_filter_receipts
                    .insert(param.to_string(), vals);
            }
        };

        if let Some(emp) = &employment {
            self.select_filter(page, config, "求职类型", emp).await?;
            remember("求职类型", &page.url().await?);
            tracing::info!(target: "kura::boss::filter", "本关键词求职类型：{emp}");
        }
        for (label, value) in &config.search.filters {
            if label == "求职类型" && employment.is_some() {
                continue;
            }
            self.select_filter(page, config, label, value).await?;
            remember(label, &page.url().await?);
        }

        let after_url = page.url().await?;
        self.confirm_search_filter_receipts(&after_url, "设置")?;
        self.wait_results(page, config).await?;
        let final_url = page.url().await?;
        self.confirm_search_filter_receipts(&final_url, "设置")?;

        let observed = parse_query_map(&final_url);
        let mut params = BTreeMap::new();
        static DIGIT_LIST_RE: OnceLock<Regex> = OnceLock::new();
        let re = DIGIT_LIST_RE.get_or_init(|| Regex::new(r"^\d+(?:,\d+)*$").unwrap());
        let keys: Vec<String> = {
            let st = self.state.lock().unwrap();
            std::iter::once("city".to_string())
                .chain(st.search_filter_receipts.keys().cloned())
                .collect()
        };
        for param in keys {
            if let Some(vals) = observed.get(&param) {
                if vals.len() == 1 && re.is_match(&vals[0]) {
                    params.insert(param, vals[0].clone());
                }
            }
        }
        let mut st = self.state.lock().unwrap();
        st.recovery_search = Some(RecoverySearch {
            context: ctx,
            parameters: params,
        });
        st.recovery_keyword = keyword.to_string();
        Ok(())
    }

    async fn iter_jobs(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        _keyword: &str,
    ) -> Result<Vec<Job>, KuraError> {
        self.collect_visible(page, config).await
    }

    async fn inspect_job(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<Job, KuraError> {
        self.release_approved_job(page).await;
        self.set_expected_context(None);
        self.state.lock().unwrap().chat_bindings.remove(page.id());
        let raw_url = self
            .state
            .lock()
            .unwrap()
            .live_urls
            .get(&job.job_id)
            .cloned()
            .unwrap_or_else(|| job.url.clone());
        canonical_job_url(&raw_url)?;
        page.goto(&raw_url).await?;

        let desc_sel = default_selector("description", config);
        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        loop {
            self.gate(page, config).await?;
            let ready = page
                .evaluate_with_arg(
                    r#"args => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  const hasDesc = [...document.querySelectorAll(args.descSel)].some(e => vis(e) && (e.innerText || '').trim().length > 0);
  if (hasDesc) return true;
  const isDescHeading = e => {
    if (!vis(e)) return false;
    const own = [...e.childNodes].filter(n => n.nodeType === 3).map(n => n.textContent || '').join('').trim();
    if (own === '职位描述') return true;
    const raw = (e.innerText || '').trim();
    return raw === '职位描述' || /^职位描述(?:\s|$)/.test(raw);
  };
  return [...document.querySelectorAll('h1,h2,h3,h4,[role="heading"]')].some(isDescHeading);
}"#,
                    json!({ "descSel": desc_sel }),
                )
                .await?
                .as_bool()
                .unwrap_or(false);
            if ready {
                break;
            }
            if Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged("详情页未显示职位描述".to_string()));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        let cur_url = page.url().await?;
        let (detail_id, _) = canonical_job_url(&cur_url)
            .map_err(|_| KuraError::LayoutChanged("详情页发生意外跳转".to_string()))?;
        if detail_id != job.job_id {
            return Err(KuraError::LayoutChanged(
                "打开的详情页与目标职位 ID 不一致".to_string(),
            ));
        }

        let detail = page
            .evaluate_with_arg(
                &format!(
                    r#"args => {{
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  const isDescHeading = e => {{
    if (!vis(e)) return false;
    const own = [...e.childNodes].filter(n => n.nodeType === 3).map(n => n.textContent || '').join('').trim();
    if (own === '职位描述') return true;
    const raw = (e.innerText || '').trim();
    return raw === '职位描述' || /^职位描述(?:\s|$)/.test(raw);
  }};
  const sup = {BOSS_JOB_SUPPLEMENT_JS};
  const bodyText = document.body?.innerText || '';
  const descs = [...document.querySelectorAll(args.descSel)].filter(e => vis(e) && (e.innerText || '').trim().length > 0);
  const headings = [...document.querySelectorAll('h1,h2,h3,h4,[role="heading"]')].filter(isDescHeading);
  const description = descs.length ? (descs[0].innerText || '') : (headings.length === 1 ? (headings[0].parentElement?.innerText || '') : '');
  const benefits = sup([...document.querySelectorAll(args.benefitsSel)]);
  const tags = sup([...document.querySelectorAll(args.tagsSel)]);
  const salaries = [...document.querySelectorAll(args.salarySel)].filter(vis);
  const salary = salaries.length === 1 ? (salaries[0].innerText || '').trim() : '';
  const recruiters = [...document.querySelectorAll(args.recruiterSel)].filter(vis);
  const recruiter = recruiters.length ? (recruiters[0].innerText || '').trim() : '';
  return {{ bodyText, description, benefits, tags, salary, recruiter }};
}}"#
                ),
                json!({
                    "descSel": desc_sel,
                    "benefitsSel": default_selector("detail_benefits", config),
                    "tagsSel": default_selector("detail_tags", config),
                    "salarySel": default_selector("detail_salary", config),
                    "recruiterSel": default_selector("recruiter", config),
                }),
            )
            .await?;

        let body_text = detail.get("bodyText").and_then(Value::as_str).unwrap_or("");
        if !body_text.contains(&job.title) || !body_text.contains(&job.company) {
            return Err(KuraError::LayoutChanged(
                "详情中的职位或公司与搜索结果不一致".to_string(),
            ));
        }

        let mut updated = job.clone();
        updated.description = detail
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        let join_unique = |a: &str, b: &str| -> String {
            let mut parts = Vec::new();
            for s in [a, b] {
                if !s.is_empty() && !parts.contains(&s) {
                    parts.push(s);
                }
            }
            parts.join(" / ")
        };
        updated.benefits = join_unique(
            &job.benefits,
            detail.get("benefits").and_then(Value::as_str).unwrap_or(""),
        );
        updated.tags = join_unique(
            &job.tags,
            detail.get("tags").and_then(Value::as_str).unwrap_or(""),
        );
        // Prefer standalone detail's `.name .salary` over PUA-encoded card glyphs.
        let det_salary = detail.get("salary").and_then(Value::as_str).unwrap_or("");
        if !det_salary.is_empty() {
            updated.salary = det_salary.to_string();
        }
        let det_recruiter = detail.get("recruiter").and_then(Value::as_str).unwrap_or("");
        if !det_recruiter.is_empty() {
            updated.recruiter = det_recruiter.to_string();
        }
        updated.contacted = self.find_contact_control(page, true).await?.is_some();

        if config.platform == Platform::Boss && config.match_config.business.enabled && !updated.contacted {
            self.inspect_company(page, &mut updated, config).await?;
        }
        Ok(updated)
    }

    async fn preflight(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<(), KuraError> {
        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds.min(4) as u64);
        loop {
            self.gate(page, config).await?;
            self.dismiss_obstructions(page, config).await?;
            let (cur_id, _) = canonical_job_url(&page.url().await?)?;
            if cur_id != job.job_id {
                return Err(KuraError::LayoutChanged("发送前页面已切换到其他职位".to_string()));
            }
            if self.find_contact_control(page, true).await?.is_some() {
                return Err(KuraError::NeedsAttention("网页已显示沟通过".to_string()));
            }
            if let Some((bx, by, _)) = self.find_contact_control(page, false).await? {
                let clear = page
                    .evaluate_with_arg(
                        "pt => { const hit = document.elementFromPoint(pt.x, pt.y); return !!hit; }",
                        json!({ "x": bx, "y": by }),
                    )
                    .await?
                    .as_bool()
                    .unwrap_or(false);
                if clear {
                    return Ok(());
                }
            } else {
                return Err(KuraError::LayoutChanged("找不到唯一的立即沟通按钮".to_string()));
            }
            if Instant::now() >= deadline {
                return Err(KuraError::ClickNotDispatched(
                    "沟通按钮暂时被遮挡或不可操作".to_string(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    async fn verify_approved_job(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<(), KuraError> {
        self.release_approved_job(page).await;
        if config.platform != Platform::Boss || job.platform != Platform::Boss {
            return Err(KuraError::NeedsAttention(
                "当前平台未提供批准职位的发送前核对，未投递".to_string(),
            ));
        }
        self.gate(page, config).await?;
        let desc_sel = default_selector("description", config);
        let data = page
            .evaluate(&Self::build_approved_public_script(&desc_sel))
            .await?;
        let titles: Vec<&str> = data
            .get("titles")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let companies: Vec<&str> = data
            .get("companies")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if titles.len() != 1 || companies.len() != 1 {
            return Err(KuraError::NeedsAttention(
                "批准职位缺少唯一的公开职位名称或公司，未发起沟通".to_string(),
            ));
        }
        let raw_url = data.get("url").and_then(Value::as_str).unwrap_or("");
        let (cur_id, canon_url) = canonical_job_url(raw_url)
            .map_err(|_| KuraError::NeedsAttention("批准职位详情发生意外跳转，未发起沟通".into()))?;
        let cur_desc = data.get("description").and_then(Value::as_str).unwrap_or("");
        let valid = cur_id == job.job_id
            && canon_url == job.url
            && titles[0].trim() == job.title.trim()
            && companies[0].trim() == job.company.trim()
            && (job.description.trim().is_empty()
                || description_hash(cur_desc) == description_hash(&job.description));
        if !valid {
            return Err(KuraError::NeedsAttention(
                "职位名称、公司、公开链接或职责与批准快照不一致，未投递其他职位".to_string(),
            ));
        }
        if self.find_contact_control(page, false).await?.is_none() {
            return Err(KuraError::NeedsAttention(
                "批准职位没有唯一的新沟通入口，未发起沟通".to_string(),
            ));
        }
        let token = Uuid::new_v4().simple().to_string();
        let expected = json!({
            "token": token,
            "url": canon_url,
            "title": titles[0],
            "company": companies[0],
            "sourceDescription": if job.description.trim().is_empty() { Value::Null } else { Value::String(cur_desc.to_string()) },
        });
        let arm_script = format!(
            r#"expected => {{
  const descriptionSelector = {desc_json};
  {APPROVED_BOSS_PUBLIC_JS}
  const btns = [...document.querySelectorAll('a, button, [role="link"], [role="button"]')].filter(e =>
    visible(e) && ['立即沟通', '打招呼'].includes((e.innerText || '').trim()));
  if (btns.length !== 1) return false;
  const button = btns[0];
  const key = Symbol.for('deliverdesk.approvedBossContact'), guardKey = Symbol.for('deliverdesk.actionGuard');
  window[key]?.dispose();
  const previous = button[guardKey];
  const guard = () => {{
    if (binding.dispatched) return false;
    if (previous !== undefined && (typeof previous !== 'function' || !previous())) return false;
    if (!button.isConnected || !visible(button)) return false;
    const marked = [...document.querySelectorAll('[data-kura-approved-boss-contact]')]
      .filter(n => n.getAttribute('data-kura-approved-boss-contact') === expected.token);
    if (marked.length !== 1 || marked[0] !== button) return false;
    const data = readApproved();
    let url; try {{ const u = new URL(data.url); url = u.origin + u.pathname; }} catch {{ return false; }}
    return url === expected.url && data.titles.length === 1 && data.titles[0] === expected.title
      && data.companies.length === 1 && data.companies[0] === expected.company
      && (expected.sourceDescription === null || data.description === expected.sourceDescription);
  }};
  const binding = {{ token: expected.token, button, dispatched: false, guard,
    dispose() {{
      observer.disconnect();
      button.removeEventListener('click', clicked, true);
      if (button[guardKey] === guard) {{ if (previous === undefined) delete button[guardKey]; else button[guardKey] = previous; }}
      if (button.getAttribute('data-kura-approved-boss-contact') === expected.token)
        button.removeAttribute('data-kura-approved-boss-contact');
      if (window[key] === binding) delete window[key];
    }}
  }};
  const clicked = event => {{ if (!guard()) {{ event.preventDefault(); event.stopImmediatePropagation(); return; }} binding.dispatched = true; }};
  const observer = new MutationObserver(() => {{
    for (const n of document.querySelectorAll('[data-kura-approved-boss-contact]'))
      if (n !== button && n.getAttribute('data-kura-approved-boss-contact') === expected.token)
        n.removeAttribute('data-kura-approved-boss-contact');
  }});
  observer.observe(document.body, {{ subtree: true, childList: true, attributes: true, attributeFilter: ['data-kura-approved-boss-contact'] }});
  button.setAttribute('data-kura-approved-boss-contact', expected.token);
  button[guardKey] = guard;
  button.addEventListener('click', clicked, true);
  window[key] = binding;
  if (!guard()) {{ binding.dispose(); return false; }}
  return true;
}}"#,
            desc_json = serde_json::to_string(&desc_sel).unwrap(),
        );
        let armed = page.evaluate_with_arg(&arm_script, expected).await?;
        if armed.as_bool() != Some(true) {
            return Err(KuraError::NeedsAttention(
                "批准职位控件或身份在核对期间变化，未发起沟通".to_string(),
            ));
        }
        self.state.lock().unwrap().approved_binding = Some(ApprovedJobBinding {
            job_id: job.job_id.clone(),
            page_id: page.id().to_string(),
            token,
        });
        Ok(())
    }

    async fn greet(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        message: Option<&str>,
        config: &Config,
    ) -> Result<SendResult, KuraError> {
        let res = self.greet_inner(page, job, message, config).await;
        self.release_approved_job(page).await;
        res
    }

    async fn delivery_receipt(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        expected: Option<&str>,
        config: &Config,
    ) -> Result<SendResult, KuraError> {
        self.gate(page, config).await?;
        let Some(text) = expected.filter(|t| !t.trim().is_empty()) else {
            return Ok(SendResult::new(SendStatus::Unknown,
                "没有保存本次招呼原文，无法凭历史消息确认送达", None));
        };
        self.open_existing_chat(page, job, config).await?;
        let (_, scope) = self.wait_for_chat(page, config, job).await?;
        if self.has_delivery_receipt(page, config, &scope, text, 0).await? {
            return Ok(SendResult::new(SendStatus::Sent,
                "只读核验：同一职位的己方招呼原文与送达回执一致", Some(text.to_owned())));
        }
        Ok(SendResult::new(SendStatus::Partial,
            "只读核验已确认该职位会话，未找到同一招呼原文的送达回执，未重新发起沟通", None))
    }

    async fn read_conversation(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<ConversationData, KuraError> {
        self.gate(page, config).await?;
        let pinned = self
            .state
            .lock()
            .unwrap()
            .chat_bindings
            .get(page.id())
            .cloned();
        let (_, scope_path) = if pinned.is_some() {
            self.resolve_chat_scope(page, config, job).await?
        } else {
            // An existing conversation can be reopened from the verified
            // posting. Never issue a first-contact click for a reply.
            let detail = self.inspect_job(page, job, config).await?;
            if !detail.contacted {
                return Err(KuraError::ConversationChanged(
                    "原职位没有显示已沟通，不发起新联系".into(),
                ));
            }
            self.open_existing_chat(page, job, config).await?;
            self.wait_for_chat(page, config, job).await?
        };
        let raw_msgs = page
            .evaluate_with_arg(
                &format!(
                    "sel => {{ const s = document.querySelector(sel); return s ? ({BOSS_MESSAGE_SCRIPT})(s) : []; }}"
                ),
                json!(scope_path),
            )
            .await?;
        let parsed: Vec<ConversationMessage> =
            serde_json::from_value(raw_msgs).unwrap_or_default();
        let mut state = build_conversation(&parsed, config.llm.context_messages as usize);
        if self.check_conversation_declined(page, &scope_path).await? {
            state.can_reply = false;
            state.reason = "招聘方已拒绝沟通，请人工处理".to_string();
        }
        self.set_expected_context(Some(state.fingerprint.clone()));
        Ok(ConversationData {
            fingerprint: state.fingerprint,
            reply_key: state.reply_key,
            messages: state
                .messages
                .into_iter()
                .map(|m| ChatMessage {
                    role: m.role,
                    content: m.content,
                    supported: m.supported,
                    id: m.id,
                })
                .collect(),
            can_reply: state.can_reply,
            reason: state.reason,
            extra: serde_json::Map::new(),
        })
    }

    async fn send_custom(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        text: &str,
        config: &Config,
    ) -> Result<SendResult, KuraError> {
        self.dismiss_obstructions(page, config).await?;
        let (editor_sel, scope_path) = self.resolve_chat_scope(page, config, job).await?;
        if self.check_conversation_declined(page, &scope_path).await? {
            return Ok(SendResult::new(
                SendStatus::Contacted,
                "招聘方已回复不合适/拒绝沟通，未追加自定义消息",
                None,
            ));
        }
        let existing_draft = page
            .evaluate_with_arg(
                r#"sel => {
  const e = document.querySelector(sel);
  if (!e) return '';
  return e.getAttribute('contenteditable') === 'true' ? (e.innerText || '') : (e.value || '');
}"#,
                json!(editor_sel),
            )
            .await?
            .as_str()
            .unwrap_or("")
            .to_string();
        if !existing_draft.trim().is_empty() {
            return Err(KuraError::ConversationChanged(
                "输入框已有草稿，请先人工处理".to_string(),
            ));
        }

        let outgoing_sel = default_selector("outgoing_messages", config);
        let send_token = Uuid::new_v4().simple().to_string();
        let before = page
            .evaluate_with_arg(
                r#"args => {
  const scope = document.querySelector(args.scope);
  if (!scope) return null;
  // Keep this snapshot across typing AND every poll of the disabled send
  // button. Replacing it while waiting can authorize a stale reply.
  const snapshot = () => JSON.stringify([...scope.querySelectorAll('.message-item')].slice(-100).map(row=>[
    row.getAttribute('data-mid')||row.getAttribute('data-message-id')||'',
    row.matches('.item-myself, .is-self, .is-me, .send'),
    [...row.querySelectorAll('.text-content,.text')].map(n=>n.innerText?.trim())
  ]));
  const before=snapshot();
  scope[Symbol.for('kura.boss.replyTurn')] = {token:args.token,valid:()=>scope.isConnected && snapshot()===before};
  return [...scope.querySelectorAll(args.outgoing)].filter(e => (e.innerText || '').trim() === args.msg).length;
}"#,
                json!({ "scope": scope_path, "outgoing": outgoing_sel, "msg": text, "token":send_token }),
            )
            .await?
            .as_u64()
            .ok_or_else(||KuraError::ConversationChanged("聊天区域已变化，未输入正文".into()))? as usize;

        let expected_ctx = self.state.lock().unwrap().last_expected_context.clone();
        if before != 0 && expected_ctx.is_none() {
            return Err(KuraError::LayoutChanged("当前会话已有相同文字，不再发送".into()));
        }
        if let Some(ref exp) = expected_ctx {
            let ctx = self.read_conversation(page, job, config).await?;
            if &ctx.fingerprint != exp || !ctx.can_reply {
                return Err(KuraError::ConversationChanged(
                    "会话出现新消息或已不适合回复，请重新读取后生成".to_string(),
                ));
            }
        }

        // Focus editor and insert text.
        let focus = page
            .evaluate_with_arg(
                "sel => { const e = document.querySelector(sel); if (!e) return false; e.focus(); return true; }",
                json!(editor_sel),
            )
            .await?;
        if focus.as_bool() != Some(true) {
            return Err(KuraError::LayoutChanged("聊天输入框已消失".to_string()));
        }
        page.insert_text(text).await?;

        self.dismiss_obstructions(page, config).await?;
        let (_, scope_path) = self.resolve_chat_scope(page, config, job).await?;
        let editor_now = page
            .evaluate_with_arg(
                r#"sel => {
  const e = document.querySelector(sel);
  if (!e) return '';
  return e.getAttribute('contenteditable') === 'true' ? (e.innerText || '') : (e.value || '');
}"#,
                json!(editor_sel),
            )
            .await?
            .as_str()
            .unwrap_or("")
            .trim()
            .to_string();
        if editor_now != text.trim() {
            return Err(KuraError::ConversationChanged(
                "待发送草稿已变化，未点击发送".to_string(),
            ));
        }
        if self.check_conversation_declined(page, &scope_path).await? {
            return Ok(SendResult::new(
                SendStatus::Contacted,
                "招聘方在等待期间回复不合适，未发送",
                None,
            ));
        }
        self.gate(page, config).await?;
        if let Some(ref exp) = expected_ctx {
            let ctx = self.read_conversation(page, job, config).await?;
            if &ctx.fingerprint != exp || !ctx.can_reply {
                return Err(KuraError::ConversationChanged(
                    "等待期间会话出现新消息，未发送".to_string(),
                ));
            }
        }

        let send_sel = default_selector("chat_send", config);
        let target_binding = self.state.lock().unwrap().chat_bindings.get(page.id()).map(|b| b.token.clone());
        let button_deadline = Instant::now() + Duration::from_secs(4);
        let btn = loop {
            let probe = page.evaluate_with_arg(
                r#"args => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  const scope = document.querySelector(args.scope);
  if (!scope) return { found: false };
  const cands = [...scope.querySelectorAll('button, a, [role="button"], ' + args.sendSel)].filter(e =>
    vis(e) && (e.innerText || '').trim() === '发送');
  if (cands.length !== 1) return { found: false, count: cands.length };
  const button=cands[0], editor=document.querySelector(args.editor);
  const binding=editor?.[Symbol.for('deliverdesk.chatIdentity')];
  const turn = scope[Symbol.for('kura.boss.replyTurn')];
  if (!turn || turn.token!==args.token || !turn.valid()) return { changed:true };
  const guard = () => button.isConnected && vis(button) && scope.contains(button)
    && (button.innerText || '').trim() === '发送' && !button.disabled
    && !button.classList.contains('disabled') && button.getAttribute('aria-disabled') !== 'true'
    && editor && scope.contains(editor) && document.querySelector(args.editor) === editor
    && (editor.isContentEditable ? editor.innerText : editor.value).trim() === args.text
    && (!args.binding || binding && binding.token === args.binding && binding.check())
    && turn.token===args.token && turn.valid();
  if (button.disabled || button.classList.contains('disabled') || button.getAttribute('aria-disabled')==='true')
    return {waiting:true};
  if (!guard()) return { found:false };
  button[Symbol.for('deliverdesk.actionGuard')]=guard;
  button.addEventListener('click',event=>{
    if(!guard()){event.preventDefault();event.stopImmediatePropagation();}
  },{capture:true,once:true});
  Object.defineProperty(button,Symbol.for('deliverdesk.clickTarget'),{value:args.token,configurable:true});
  button.scrollIntoView({behavior:'instant',block:'nearest',inline:'center'});
  const r = button.getBoundingClientRect();
  return { found: true, x: r.left + r.width / 2, y: r.top + r.height / 2 };
}"#,
                json!({ "scope": scope_path, "sendSel": send_sel, "token":send_token, "editor":editor_sel, "text":text.trim(), "binding":target_binding }),
            )
            .await?;
            if probe["found"] == true {
                break probe;
            }
            if probe["changed"] == true {
                return Err(KuraError::ConversationChanged(
                    "等待发送期间有新消息，已保留草稿，未提交".into(),
                ));
            }
            if probe["waiting"] != true || Instant::now() >= button_deadline {
                return Err(KuraError::ConversationChanged(
                    "发送按钮未就绪，或会话、草稿有变化，未点击发送".into(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
            self.gate(page, config).await?;
        };
        let sx = btn.get("x").and_then(Value::as_f64).unwrap_or(0.0);
        let sy = btn.get("y").and_then(Value::as_f64).unwrap_or(0.0);
        page.click_guarded(&send_token,sx,sy).await?;

        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        while Instant::now() < deadline {
            self.gate(page, config).await?;
            if self
                .has_delivery_receipt(page, config, &scope_path, text, before)
                .await?
            {
                return Ok(SendResult::new(
                    SendStatus::Sent,
                    "当前会话的己方消息已出现送达/已读回执",
                    Some(text.to_string()),
                ));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        Ok(SendResult::new(
            SendStatus::Partial,
            "沟通已建立，自定义消息送达回执不明确；不会自动补发",
            None,
        ))
    }

    async fn inbox_scan(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        limit: usize,
    ) -> Result<Vec<InboxEntry>, KuraError> {
        self.scan_inbox_rows(page, config, limit).await
    }

    async fn diagnostics(&self, page: &dyn PageHandle) -> Result<Value, KuraError> {
        let cfg = Config::default();
        let mut selectors = serde_json::Map::new();
        for (name, sel) in DEFAULT_SELECTORS {
            match page
                .evaluate_with_arg(
                    r#"s => [...document.querySelectorAll(s)].filter(e => e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden').length"#,
                    json!(sel),
                )
                .await
            {
                Ok(v) => {
                    selectors.insert(
                        (*name).into(),
                        json!({ "selector": sel, "visible": v.as_u64().unwrap_or(0) }),
                    );
                }
                Err(e) => {
                    selectors.insert((*name).into(), json!({ "error": clean_error_text(&e.to_string()) }));
                }
            }
        }
        let url = page.url().await.unwrap_or_default();
        let clean_url = Url::parse(&url)
            .ok()
            .and_then(|u| Some(format!("{}://{}{}", u.scheme(), u.host_str()?, u.path())))
            .unwrap_or(url);
        let security_error = self
            .state
            .lock()
            .unwrap()
            .security_errors
            .values()
            .next()
            .cloned();
        let _ = cfg;
        Ok(json!({
            "url": clean_url,
            "security_error": security_error,
            "selectors": selectors,
        }))
    }

    async fn cleanup(&self, page: &dyn PageHandle) -> Result<(), KuraError> {
        self.release_approved_job(page).await;
        self.state.lock().unwrap().chat_bindings.clear();
        Ok(())
    }
}

impl BossAdapter {
    async fn greet_inner(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        message: Option<&str>,
        config: &Config,
    ) -> Result<SendResult, KuraError> {
        self.gate(page, config).await?;
        self.dismiss_obstructions(page, config).await?;
        let (cur_id, _) = canonical_job_url(&page.url().await?)?;
        if cur_id != job.job_id {
            return Err(KuraError::LayoutChanged("沟通前目标职位已变化".to_string()));
        }
        if self.find_contact_control(page, true).await?.is_some() {
            return Ok(SendResult::new(
                SendStatus::Contacted,
                "网页已显示沟通过，本次未点击",
                None,
            ));
        }

        let approved_token = self
            .state
            .lock()
            .unwrap()
            .approved_binding
            .as_ref()
            .filter(|b| b.job_id == job.job_id && b.page_id == page.id())
            .map(|b| b.token.clone());

        let (bx, by) = if let Some(ref tok) = approved_token {
            let check = page
                .evaluate_with_arg(
                    r#"tok => {
  const b = window[Symbol.for('deliverdesk.approvedBossContact')];
  if (!b || b.token !== tok || !b.guard()) return { ok: false };
  const r = b.button.getBoundingClientRect();
  return { ok: true, x: r.left + r.width / 2, y: r.top + r.height / 2 };
}"#,
                    json!(tok),
                )
                .await?;
            if check.get("ok").and_then(Value::as_bool) != Some(true) {
                return Err(KuraError::ContactNotStarted(
                    "批准职位的身份或原控件已变化，未发起沟通".to_string(),
                ));
            }
            (
                check.get("x").and_then(Value::as_f64).unwrap_or(0.0),
                check.get("y").and_then(Value::as_f64).unwrap_or(0.0),
            )
        } else {
            let Some((x, y, _)) = self.find_contact_control(page, false).await? else {
                return Ok(SendResult::new(
                    SendStatus::Unknown,
                    "沟通入口在发送前变化，请人工核对",
                    None,
                ));
            };
            (x, y)
        };

        let token = Uuid::new_v4().simple().to_string();
        let ready = page.evaluate_with_arg(r#"x => {
            const visible = e => e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden';
            const text = e => e.innerText.trim();
            const candidates = [...document.querySelectorAll('a,button,[role="button"],[role="link"]')]
                .filter(e => visible(e) && /^(立即沟通|打招呼)$/.test(text(e)));
            if (candidates.length !== 1) return false;
            const b = candidates[0];
            const guard = Symbol.for('deliverdesk.actionGuard'), prior = b[guard];
            const ok = () => b.isConnected && visible(b) && /^(立即沟通|打招呼)$/.test(text(b))
                && location.origin === 'https://www.zhipin.com' && location.pathname === '/job_detail/'+x.id+'.html'
                && [...document.querySelectorAll('h1')].some(n => visible(n)&&text(n)===x.title)
                && [...document.querySelectorAll('.sider-company .company-info a,.company-name')].some(n => visible(n)&&text(n)===x.company)
                && (!prior || prior());
            if (!ok()) return false;
            b[guard] = ok;
            Object.defineProperty(b,Symbol.for('deliverdesk.clickTarget'),{value:x.token,configurable:true});
            return true;
        }"#,json!({"id":job.job_id,"title":job.title,"company":job.company,"token":token})).await?;
        if ready != true {
            return Err(KuraError::ContactNotStarted("沟通前无法核对职位、公司和唯一按钮，未点击".into()));
        }
        let click_res = page.click_guarded(&token,bx,by).await;
        if let Err(e) = click_res {
            if e.is_not_dispatched() {
                return Err(KuraError::ContactNotStarted(format!(
                    "沟通按钮被遮挡或不可操作，确认未发出点击：{}",
                    e.clean_message()
                )));
            }
            return Err(e);
        }
        if approved_token.is_some() {
            let dispatched = page
                .evaluate("(() => { const b = window[Symbol.for('deliverdesk.approvedBossContact')]; return b ? b.dispatched : null; })()")
                .await?;
            if dispatched.as_bool() == Some(false) {
                return Err(KuraError::ContactNotStarted(
                    "批准职位在点击前变化，已阻止沟通，未发送".to_string(),
                ));
            }
        }

        let deadline = Instant::now() + Duration::from_secs(config.browser.timeout_seconds as u64);
        let mut contact_confirmed = false;
        let mut message_confirmed = false;
        let mut chat_ready = false;
        while Instant::now() < deadline {
            self.gate(page, config).await?;
            self.dismiss_obstructions(page, config).await?;
            let cur_url = page.url().await?;
            if cur_url.contains("/job_detail/") {
                let (id, _) = canonical_job_url(&cur_url)?;
                if id != job.job_id {
                    return Err(KuraError::LayoutChanged(
                        "等待沟通回执时页面已切换到其他职位".to_string(),
                    ));
                }
            }
            let receipt_probe = page
                .evaluate(
                    r#"(() => {
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden');
  const leaves = [...document.querySelectorAll('*')].filter(e => vis(e) && !e.children.length);
  const contactOk = leaves.some(e => /^(?:打招呼成功[！!]?|已成功打招呼)$/.test((e.innerText || '').trim()));
  const msgOk = leaves.some(e => (e.innerText || '').trim() === '消息已发送');
  return { contactOk, msgOk };
})()"#,
                )
                .await?;
            if receipt_probe.get("contactOk").and_then(Value::as_bool) == Some(true) {
                contact_confirmed = true;
            }
            if receipt_probe.get("msgOk").and_then(Value::as_bool) == Some(true) {
                message_confirmed = true;
            }
            if cur_url.contains("/job_detail/")
                && self.find_contact_control(page, true).await?.is_some()
            {
                contact_confirmed = true;
            }
            if config.message.mode != MessageMode::Platform && (contact_confirmed || message_confirmed
                || Url::parse(&cur_url).is_ok_and(|u|u.path()=="/web/geek/chat")) {
                let ready = async {
                    if cur_url.contains("/job_detail/") {
                        self.open_existing_chat(page,job,config).await?;
                    }
                    self.wait_for_chat(page,config,job).await
                }.await;
                if let Err(e) = ready {
                    return Ok(SendResult::new(
                        if contact_confirmed || message_confirmed { SendStatus::Partial } else { SendStatus::Unknown },
                        format!("未发送配置文字，核对收件人失败：{}", e.clean_message()), None,
                    ));
                }
                contact_confirmed = true;
                chat_ready = true;
            }
            if (config.message.mode == MessageMode::Platform
                && (contact_confirmed || message_confirmed))
                || (config.message.mode != MessageMode::Platform && chat_ready)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }

        if !contact_confirmed && !message_confirmed {
            return Ok(SendResult::new(
                SendStatus::Unknown,
                "已点击沟通，但未看到明确成功回执；请在网站核对，不会自动重发",
                None,
            ));
        }
        if config.message.mode == MessageMode::Platform {
            return if message_confirmed {
                Ok(SendResult::new(
                    SendStatus::Sent,
                    "网页明确提示消息已发送；使用平台当前招呼语",
                    None,
                ))
            } else {
                Ok(SendResult::new(
                    SendStatus::Contacted,
                    "网页已确认建立沟通；未确认文字消息发送，不计入已发送数",
                    None,
                ))
            };
        }
        if !chat_ready {
            return Ok(SendResult::new(
                SendStatus::Partial,
                "沟通已建立，但无法核对聊天输入框及收件人；未发送配置文字",
                None,
            ));
        }
        let msg = message.unwrap_or("").trim();
        if msg.is_empty() {
            return Ok(SendResult::new(
                SendStatus::Partial,
                "沟通已建立，但未提供自定义招呼正文",
                None,
            ));
        }
        match self.send_custom(page, job, msg, config).await {
            Ok(r) => Ok(r),
            Err(e) => Ok(SendResult::new(
                SendStatus::Partial,
                format!("沟通已建立，自定义消息未确认：{}", e.clean_message()),
                None,
            )),
        }
    }
}
