//! 58同城 adapter: static city lookup, `final=1` redirect + path filter injection
//! (`5354`/`5356`/`5357`/`6693`/`postdate` + district slug), recommendation separator cutoff,
//! detail `____json4fe.infoid` + `same_title` check + `PASSPORT_HOP` cookie restore,
//! `a.applyJobBtn` handling `.danger-pop` / `#chooseResume` 1st radio / micro-resume close & stop,
//! JSONP `check`/`process`/`precheck` resolution, optional `webim.58.com` greeting, and inbox reader.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use url::{form_urlencoded, Url};

use crate::job58_areas::resolve_city;
use crate::job58_im::{outgoing, text_problem};

pub const JOBS_URL: &str = "https://bj.58.com/job/";
pub const PASSPORT_HOP: &str =
    "https://passport.58.com/v2/login?appid=wxa9a9dec97e6ee639&source=58-applet-pc&path=";
pub const SESSION_LOST: &str = "58同城登录已失效，请在求职浏览器重新登录后重新运行";
pub const LOGIN_URL: &str =
    "https://passport.58.com/login/?path=https%3A%2F%2Fjianli.58.com%2Fresumecommon%2Fjobsearch";
pub const MESSAGE: &str = "[58同城简历投递；不发送招呼]";
pub const GREETING_MESSAGE: &str = "[58同城简历投递；投递成功后经微聊打招呼]";
pub const NO_GREETING: &str = "58同城投递后不发送招呼；招聘方发来消息后可在“消息回复”中处理";
pub const NO_CONVERSATION: &str =
    "58同城微聊中没有该职位的会话：招聘方发来消息后才会出现，请在 58同城网页或 App 中查看";
pub const MODE_ERROR: &str = "58同城未开启投递后打招呼，只投递简历；自定义或 AI 招呼不会发送";
pub const GREETING_MODE_ERROR: &str = "58同城投递后打招呼需要选择自定义招呼或 AI 岗位招呼";
pub const CHALLENGE: &str = "58同城要求安全验证，请在求职浏览器手动完成后重新运行";
pub const UNCONFIRMED: &str = "；已点击申请职位，结果待核对，不会自动重投";
pub const APPLY_TEXT: &str = "申请职位";
pub const NOTICE_SECONDS: u64 = 7;
pub const EMPTY_LIST_WAIT_SECS: f64 = 3.0;
pub const NAMES_WAIT_SECS: f64 = 2.0;
pub const FRESH_SECONDS: f64 = 10.0;
pub const CARD_SELECTOR: &str = "li.job_item";
pub const JOB58_DISTRICT: &str = "工作区域";
pub const JOB58_UNSET: &[&str] = &["不限", "全部"];
pub const MAX_JSONP_BYTES: usize = 64 * 1024;
pub const MAX_INVITATION: usize = 4096;

pub const CHALLENGE_SELECTOR: &str = concat!(
    r#"iframe[src*="captcha"], iframe[src*="verify"], iframe[src*="geetest"], .geetest_panel, "#,
    r#".geetest_holder, .nc_wrapper, #nc_1_wrapper, [id^="aliyunCaptcha"]"#
);

pub const CHAT_FIELDS: &[&str] = &["userid", "postid", "cateid", "rootcateid", "cityid"];

pub const CHECK_SINGLE: i64 = 12_000_000;
pub const CHECK_CHOOSE: i64 = 12_000_001;
pub const NO_RESUME_CODES: &[i64] = &[12_000_002, 12_000_003, 12_000_004];
pub const SENT_CODES: &[i64] = &[
    12_000_011, 12_000_012, 12_000_013, 12_000_014, 12_000_016, 12_000_017, 12_000_018, 12_000_021,
];

pub type Job58FilterMeta = (&'static str, &'static str, &'static [(&'static str, Option<&'static str>)]);

/// `(kura_label, filter_name, code, options_map)`. `None` means dynamic value read from page link.
pub fn filter_options(label: &str) -> Option<Job58FilterMeta> {
    match label {
        "薪资待遇" => Some((
            "薪资",
            "5354",
            &[
                ("1000元以下", Some("0_999")),
                ("1000-2000元", Some("1000_1999")),
                ("2000-3000元", Some("2000_2999")),
                ("3000-5000元", Some("3000_4999")),
                ("5000-8000元", Some("5000_7999")),
                ("8000-12000元", Some("8000_11999")),
                ("12000-20000元", Some("12000_19999")),
                ("20000-25000元", Some("20000_24999")),
                ("25000元以上", Some("25000_999999")),
            ],
        )),
        "学历要求" => Some((
            "学历",
            "5356",
            &[
                ("高中", Some("2")),
                ("技校", Some("3")),
                ("中专", Some("4")),
                ("大专", Some("5")),
                ("本科", Some("6")),
                ("硕士", Some("7")),
                ("博士", Some("8")),
            ],
        )),
        "工作经验" => Some((
            "经验",
            "5357",
            &[
                ("1年以下", Some("4")),
                ("1-2年", Some("5")),
                ("3-5年", Some("6")),
                ("6-7年", Some("7")),
                ("8-10年", Some("8")),
                ("10年以上", Some("9")),
            ],
        )),
        "福利待遇" => Some((
            "福利",
            "6693",
            &[
                ("五险一金", None),
                ("五险", None),
                ("包住", None),
                ("包吃", None),
                ("年底双薪", None),
                ("周末双休", None),
                ("交通补助", None),
                ("加班补助", None),
                ("饭补", None),
                ("话补", None),
                ("房补", None),
            ],
        )),
        "发布时间" => Some((
            "发布时间",
            "postdate",
            &[
                ("一天以内", None),
                ("三天以内", None),
                ("七天以内", None),
                ("十五天以内", None),
                ("一个月以内", None),
            ],
        )),
        _ => None,
    }
}

pub const FILTER_CODES: &[&str] = &["5354", "5356", "5357", "6693", "postdate"];

static WHITESPACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+").expect("whitespace regex"));
static CITY_HOST_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([a-z0-9]+)\.58\.com$").expect("city host regex"));
static PAGE_SEG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^pn([1-9][0-9]{0,3})$").expect("page seg regex"));
static FILTER_SEG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^pve_[0-9]+(?:_[0-9]+)+(?:_pve_[0-9]+(?:_[0-9]+)+)*$").expect("filter seg regex")
});
static SLUG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9]+$").expect("slug regex"));
static POSTDATE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]{8}_[0-9]{8}$").expect("postdate regex"));
static NUMBER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]{1,20}$").expect("number regex"));
static INFO_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]{6,20}$").expect("infoid regex"));
static LOCAL_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|,)displocalid_([0-9]+)(?:,|$)").expect("local id regex"));
static APPLIED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"已申请|已投递").expect("applied regex"));
static LIST_LABEL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[^：:]{1,6}[：:]|『[^』]{1,10}』|【[^】]{1,10}】)").expect("list label regex"));
static JSONP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)^\s*(?:/\*\*/)?\s*[A-Za-z_$][\w$.]*\s*\(\s*(.*?)\s*\)\s*;?\s*$")
        .expect("jsonp regex")
});
static IM_USER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{8,200}$").expect("im user regex"));
static INT_CODE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^-?[0-9]{1,9}$").expect("int code regex"));
static RECOMMENDATION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"暂无相关职位|为您提供以下职位|为您推荐").expect("recommendation regex"));
pub static GATE_TEXT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?m)^(?:安全验证|请完成安全验证.{0,40}|请输入验证码.{0,40}|请拖动滑块.{0,40}|",
        r"访问过于频繁.{0,60}|您的访问过于频繁.{0,60}|操作过于频繁.{0,60}|.*今日投递次数已达上限.*)$"
    ))
    .expect("gate text regex")
});

pub fn norm(value: &str) -> String {
    WHITESPACE_RE.replace_all(value, " ").trim().to_string()
}

pub fn site_host(host: &str) -> bool {
    host == "58.com" || host.ends_with(".58.com")
}

pub fn is_applied(text: &str) -> bool {
    APPLIED_RE.is_match(text)
}

pub fn is_recommendation_separator(has_job_link: bool, text: &str) -> bool {
    !has_job_link && RECOMMENDATION_RE.is_match(text)
}

pub fn validate_job58_conditions(
    city: &str,
    message_mode: &str,
    template: &str,
    job58_greeting: bool,
    filters: &HashMap<String, String>,
) -> Result<(), String> {
    resolve_city(city).map_err(|e| e.to_string())?;
    if job58_greeting {
        if message_mode != "custom" && message_mode != "ai" {
            return Err("58同城投递后打招呼请选择“自定义招呼”或“AI 岗位招呼”作为招呼内容，未开始任务".to_string());
        }
        if message_mode == "custom" {
            let problem = text_problem(&outgoing(template));
            if !problem.is_empty() {
                return Err(format!("58同城自定义招呼不可用：{problem}；请修改模板后再开始任务"));
            }
        }
    } else if message_mode != "platform" {
        return Err(format!("{MODE_ERROR}，未开始任务"));
    }
    for (label, value) in filters {
        let trimmed = value.trim();
        if JOB58_UNSET.contains(&trimmed) || label == JOB58_DISTRICT {
            continue;
        }
        let Some((name, _, options)) = filter_options(label) else {
            return Err(format!("58同城暂不支持筛选：{label}"));
        };
        if !options.iter().any(|(k, _)| *k == trimmed) {
            let valid: Vec<&str> = options.iter().map(|(k, _)| *k).collect();
            return Err(format!(
                "58同城{name}没有“{trimmed}”选项，可选：{}",
                valid.join("、")
            ));
        }
    }
    Ok(())
}

/// `pve_5354_5000_7999_pve_5356_5` -> `{"5354": "5000_7999", "5356": "5"}`.
pub fn parse_filters(segment: &str) -> Option<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    let trimmed = segment.strip_prefix("pve_")?;
    for group in trimmed.split("_pve_") {
        let (code, value) = group.split_once('_')?;
        if result.contains_key(code) {
            return None;
        }
        result.insert(code.to_string(), value.to_string());
    }
    Some(result)
}

pub fn filter_segment(codes: &BTreeMap<String, String>) -> String {
    let mut entries: Vec<(&str, &str)> = codes
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    entries.sort_by_key(|(k, _)| k.parse::<u64>().unwrap_or(u64::MAX));
    entries
        .into_iter()
        .map(|(code, value)| format!("pve_{code}_{value}"))
        .collect::<Vec<_>>()
        .join("_")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job58SearchState {
    pub city: String,
    pub district: String,
    pub category: String,
    pub filters: BTreeMap<String, String>,
    pub page: usize,
    pub key: String,
    pub postdate: String,
    pub displocal: String,
    pub final_page: bool,
}

pub fn search_state(url: &str) -> Option<Job58SearchState> {
    let parts = Url::parse(url).ok()?;
    if parts.scheme() != "https"
        || parts.port().is_some()
        || !parts.username().is_empty()
        || parts.password().is_some()
    {
        return None;
    }
    let host = parts.host_str()?;
    let city_cap = CITY_HOST_RE.captures(host)?;
    let city = city_cap[1].to_string();

    let mut page = 1usize;
    let mut filters: Option<BTreeMap<String, String>> = None;
    let mut names: Vec<String> = Vec::new();
    for segment in parts.path().split('/').filter(|s| !s.is_empty()) {
        if let Some(cap) = PAGE_SEG_RE.captures(segment) {
            if page != 1 {
                return None;
            }
            page = cap[1].parse().ok()?;
        } else if FILTER_SEG_RE.is_match(segment) {
            if filters.is_some() {
                return None;
            }
            filters = Some(parse_filters(segment)?);
        } else if SLUG_RE.is_match(segment) && page == 1 && filters.is_none() {
            names.push(segment.to_string());
        } else {
            return None;
        }
    }
    if !matches!(names.len(), 1 | 2) {
        return None;
    }
    let (district, category) = if names.len() == 2 {
        (names[0].clone(), names[1].clone())
    } else {
        (String::new(), names[0].clone())
    };
    let mut query: HashMap<String, String> = HashMap::new();
    if let Some(q) = parts.query() {
        for (k, v) in form_urlencoded::parse(q.as_bytes()) {
            query.insert(k.into_owned(), v.into_owned());
        }
    }
    let policy = query.get("classpolicy").map(|s| s.as_str()).unwrap_or("");
    let displocal = LOCAL_ID_RE
        .captures(policy)
        .map(|c| c[1].to_string())
        .unwrap_or_default();
    let final_page = query.get("final").map(|s| s.as_str()) == Some("1")
        && query.get("search_uuid").is_some_and(|s| !s.is_empty())
        && !policy.is_empty();
    Some(Job58SearchState {
        city,
        district,
        category,
        filters: filters.unwrap_or_default(),
        page,
        key: query.remove("key").unwrap_or_default(),
        postdate: query.remove("postdate").unwrap_or_default(),
        displocal,
        final_page,
    })
}

/// Insert path filter segments (`district`, `pve_*`, `postdate`) on top of the site's `final=1` URL.
pub fn search_url(
    base: &str,
    district: &str,
    filters: &BTreeMap<String, String>,
    postdate: &str,
) -> Result<String, String> {
    let state = search_state(base).ok_or_else(|| "不是 58同城重定向后的搜索结果地址".to_string())?;
    if !state.final_page {
        return Err("不是 58同城重定向后的搜索结果地址".to_string());
    }
    let parts = Url::parse(base).map_err(|_| "不是 58同城重定向后的搜索结果地址".to_string())?;
    let host = parts.host_str().ok_or_else(|| "URL 缺少主机名".to_string())?;
    let mut segments: Vec<String> = Vec::new();
    if !district.is_empty() {
        segments.push(district.to_string());
    }
    segments.push(state.category);
    if !filters.is_empty() {
        segments.push(filter_segment(filters));
    }
    let mut query_items: Vec<String> = parts
        .query()
        .unwrap_or("")
        .split('&')
        .filter(|item| !item.is_empty() && !item.starts_with("postdate="))
        .map(|s| s.to_string())
        .collect();
    if !postdate.is_empty() {
        query_items.push(format!("postdate={postdate}"));
    }
    let q = if query_items.is_empty() {
        String::new()
    } else {
        format!("?{}", query_items.join("&"))
    };
    Ok(format!("https://{host}/{}/{q}", segments.join("/")))
}

pub fn short_district(name: &str) -> String {
    let n = norm(name);
    let chars: Vec<char> = n.chars().collect();
    if chars.len() > 2 && matches!(chars.last(), Some('区' | '县' | '市')) {
        chars[..chars.len() - 1].iter().collect()
    } else {
        n
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FilterLinkItem {
    pub text: String,
    pub href: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FilterLinkRow {
    pub name: String,
    pub area: bool,
    pub links: Vec<FilterLinkItem>,
}

pub fn district_slug(rows: &[FilterLinkRow], value: &str, category: &str) -> Result<String, String> {
    let wanted = short_district(value);
    let mut found = HashSet::new();
    for row in rows {
        if !row.area {
            continue;
        }
        for link in &row.links {
            if short_district(&link.text) == wanted {
                if let Some(target) = search_state(&link.href) {
                    if !target.district.is_empty() && target.category == category {
                        found.insert(target.district);
                    }
                }
            }
        }
    }
    if found.len() != 1 {
        let reason = if found.is_empty() {
            "当前城市没有这个区县"
        } else {
            "有多个同名区县"
        };
        return Err(format!(
            "58同城{reason}：{value}；请按网页“地点”一行的名称填写，未开始搜索"
        ));
    }
    Ok(found.into_iter().next().expect("len == 1"))
}

pub fn link_filter(rows: &[FilterLinkRow], name: &str, value: &str, code: &str) -> Result<String, String> {
    let mut found = HashSet::new();
    for row in rows {
        if row.name != name {
            continue;
        }
        for link in &row.links {
            if link.text == value {
                if let Some(target) = search_state(&link.href) {
                    if let Some(val) = target.filters.get(code) {
                        found.insert(val.clone());
                    }
                }
            }
        }
    }
    if found.len() != 1 {
        return Err(format!(
            "58同城当前搜索结果页没有唯一的{name}“{value}”选项，未开始搜索"
        ));
    }
    Ok(found.into_iter().next().expect("len == 1"))
}

pub fn link_postdate(rows: &[FilterLinkRow], value: &str) -> Result<String, String> {
    let mut found = HashSet::new();
    for row in rows {
        for link in &row.links {
            if link.text == value {
                if let Some(target) = search_state(&link.href) {
                    if POSTDATE_RE.is_match(&target.postdate) {
                        found.insert(target.postdate);
                    }
                }
            }
        }
    }
    if found.len() != 1 {
        return Err(format!(
            "58同城当前搜索结果页没有唯一的发布时间“{value}”选项，未开始搜索"
        ));
    }
    Ok(found.into_iter().next().expect("len == 1"))
}

pub fn chat_route(zpim: Option<&Value>, employer: &str) -> BTreeMap<String, String> {
    let mut result = BTreeMap::new();
    if let Some(obj) = zpim.and_then(|v| v.as_object()) {
        for &key in CHAT_FIELDS {
            if let Some(val) = obj.get(key) {
                let s = match val {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => String::new(),
                };
                if NUMBER_RE.is_match(&s) {
                    result.insert(key.to_string(), s);
                }
            }
        }
    }
    if !result.contains_key("userid") && NUMBER_RE.is_match(employer) {
        result.insert("userid".to_string(), employer.to_string());
    }
    result
}

/// Compare detail title against list card title allowing short prefixes, promoted tails, and ellipsis truncation.
pub fn same_title(detail: &str, card: &str) -> bool {
    let detail = norm(detail);
    let card = norm(card);
    if detail == card {
        return true;
    }
    let shortened = card.trim_end_matches(['.', '…']);
    let cut = shortened != card;
    let stripped = LIST_LABEL_RE.replace(shortened, "");
    for candidate in [shortened, stripped.as_ref()] {
        if candidate == detail {
            return true;
        }
        let min_chars = candidate.chars().count().min(detail.chars().count());
        if min_chars >= 4
            && (candidate.starts_with(&detail) || (cut && detail.starts_with(candidate)))
        {
            return true;
        }
    }
    false
}

/// Check `PASSPORT_HOP` restoration URL construction.
pub fn passport_hop_url(return_url: &str) -> String {
    let encoded: String = form_urlencoded::byte_serialize(return_url.as_bytes()).collect();
    format!("{PASSPORT_HOP}{encoded}")
}

/// Check whether `document.cookie` carries `userid=<digits>`.
pub fn has_userid_cookie(cookie: &str) -> bool {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"userid=\d+").expect("userid cookie regex"));
    RE.is_match(cookie)
}

// ----- JSONP `check` / `process` / `precheck` resolution -----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// `sent` | `contacted` | `not_sent` | `unknown` | `no_resume`
    pub status: String,
    pub note: String,
    pub stop: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonpEvent {
    pub seq: usize,
    pub kind: String,
    #[serde(rename = "infoId")]
    pub info_id: String,
    pub state: String,
    pub code: Option<i64>,
    #[serde(default)]
    pub msg: String,
    #[serde(default)]
    pub guide: bool,
    #[serde(default)]
    pub tips: String,
    #[serde(default)]
    pub chat: Option<Value>,
}

pub fn jsonp_endpoint(url: &str) -> Option<&'static str> {
    let parts = Url::parse(url).ok()?;
    if parts.scheme() != "https"
        || parts.port().is_some()
        || !parts.username().is_empty()
        || parts.password().is_some()
    {
        return None;
    }
    match (parts.host_str()?, parts.path()) {
        ("jianli.58.com", "/resumedelivery/check") => Some("check"),
        ("jianli.58.com", "/resumedelivery/process") => Some("process"),
        ("wbim.58.com", "/im/precheck") => Some("precheck"),
        _ => None,
    }
}

pub fn extract_info_id(url: &str) -> String {
    let Ok(parts) = Url::parse(url) else {
        return String::new();
    };
    let mut found = String::new();
    if let Some(q) = parts.query() {
        for (k, v) in form_urlencoded::parse(q.as_bytes()) {
            if k == "infoId" {
                found = v.into_owned();
            }
        }
    }
    if INFO_ID_RE.is_match(&found) {
        found
    } else {
        String::new()
    }
}

/// Unwrap `/**/callback({...});` or plain JSON object into `serde_json::Value`.
pub fn unwrap_jsonp(body: &str) -> Option<Value> {
    let candidate = JSONP_RE
        .captures(body)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str())
        .unwrap_or(body);
    let parsed: Value = serde_json::from_str(candidate).ok()?;
    parsed.is_object().then_some(parsed)
}

pub fn extract_chat_data(data: &Value) -> Option<Value> {
    let obj = data.as_object()?;
    let guide_ok = match obj.get("resumeCreateGuide") {
        Some(Value::Number(n)) => n.as_i64() == Some(0),
        Some(Value::String(s)) => s == "0",
        _ => false,
    };
    if !guide_ok {
        return None;
    }
    let user = obj.get("eUserId")?.as_str()?;
    if !IM_USER_RE.is_match(user) || user.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let invitation = match obj.get("invitation") {
        None | Some(Value::Null) => json!({}),
        Some(Value::String(s)) if s.is_empty() => json!({}),
        Some(Value::Bool(false)) => json!({}),
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => json!({}),
        Some(v) if v.is_object() => v.clone(),
        _ => return None,
    };
    if serde_json::to_string(&invitation).ok()?.len() > MAX_INVITATION {
        return None;
    }
    let valid_opt = |v: Option<&Value>| match v {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.chars().count() <= 50,
        Some(Value::Number(_)) => true,
        _ => false,
    };
    let source = obj.get("userSource");
    let fresh = obj.get("newSession");
    if !valid_opt(source) || !valid_opt(fresh) {
        return None;
    }
    Some(json!({
        "eUserId": user,
        "userSource": source.cloned().unwrap_or(Value::Null),
        "newSession": fresh.cloned().unwrap_or(Value::Null),
        "invitation": invitation,
    }))
}

pub fn parse_jsonp_result(kind: &str, payload: &Value) -> (Option<i64>, String, bool, String, Option<Value>) {
    let obj = payload.as_object();
    let code = obj.and_then(|m| m.get("code")).and_then(|v| match v {
        Value::Bool(_) => None,
        Value::Number(n) => n.as_i64(),
        Value::String(s) if INT_CODE_RE.is_match(s) => s.parse::<i64>().ok(),
        _ => None,
    });
    let msg: String = obj
        .and_then(|m| m.get("msg"))
        .and_then(|v| v.as_str())
        .map(|s| s.chars().take(200).collect())
        .unwrap_or_default();
    if kind == "precheck" {
        let data = obj.and_then(|m| m.get("data"));
        let guide = data
            .and_then(|d| d.get("resumeCreateGuide"))
            .map(|v| match v {
                Value::Number(n) => n.as_i64() == Some(1),
                Value::String(s) => s == "1",
                _ => false,
            })
            .unwrap_or(false);
        let tips: String = data
            .and_then(|d| d.get("tips"))
            .and_then(|v| v.as_str())
            .map(|s| s.chars().take(200).collect())
            .unwrap_or_default();
        let chat = if code == Some(0) {
            data.and_then(extract_chat_data)
        } else {
            None
        };
        return (code, msg, guide, tips, chat);
    }
    (code, msg, false, String::new(), None)
}

fn process_code_meta(code: i64) -> Option<(&'static str, bool, &'static str)> {
    match code {
        12_000_005 => Some(("unknown", true, "58同城要求短信验证简历手机号")),
        12_000_049 => Some(("unknown", true, "58同城提示简历手机号与账号手机号不一致")),
        12_000_006 => Some(("unknown", true, "58同城提示简历手机号被举报，需要修改")),
        12_000_030 => Some(("unknown", true, "58同城要求完成滑块验证")),
        12_000_007 | 12_000_044 => Some(("not_sent", true, "58同城提示简历异常，无法投递")),
        12_000_024 => Some(("not_sent", true, "58同城提示简历已被删除")),
        12_000_025 => Some(("not_sent", true, "58同城提示账号因违规已被冻结")),
        12_000_009 | 12_000_023 => Some(("not_sent", true, "58同城今日投递次数已达上限")),
        12_000_008 => Some(("not_sent", false, "58同城提示职位状态异常")),
        12_000_026 => Some(("not_sent", false, "58同城提示这是自己发布的职位")),
        12_000_010 => Some(("contacted", false, "58同城提示已投递过该公司")),
        -1 => Some(("unknown", false, "58同城返回网络异常")),
        _ => None,
    }
}

pub fn process_outcome(code: Option<i64>, message: &str, success_shown: bool) -> Option<Outcome> {
    let shown = match code {
        Some(c) if !message.is_empty() => format!("（code {c}：{message}）"),
        Some(c) => format!("（code {c}）"),
        None => String::new(),
    };
    let Some(c) = code else {
        return Some(Outcome {
            status: "unknown".to_string(),
            note: "58同城投递接口返回无法识别的结果".to_string(),
            stop: false,
        });
    };
    if SENT_CODES.contains(&c) {
        return Some(Outcome {
            status: "sent".to_string(),
            note: format!("58同城投递接口确认已投递简历{shown}"),
            stop: false,
        });
    }
    if c == 13_000_060 {
        return Some(Outcome {
            status: "sent".to_string(),
            note: format!("58同城投递接口按投递成功处理并提示合并简历{shown}"),
            stop: false,
        });
    }
    if let Some((status, stop, reason)) = process_code_meta(c) {
        return Some(Outcome {
            status: status.to_string(),
            note: format!("{reason}{shown}"),
            stop,
        });
    }
    if (CHECK_SINGLE..=12_000_004).contains(&c) {
        return Some(Outcome {
            status: "unknown".to_string(),
            note: format!("58同城投递接口返回无法识别的结果{shown}"),
            stop: false,
        });
    }
    if success_shown {
        return Some(Outcome {
            status: "sent".to_string(),
            note: format!("58同城投递接口返回未列出的结果，网站显示投递成功提示{shown}"),
            stop: false,
        });
    }
    None
}

pub fn delivery_outcome(
    events: &[JsonpEvent],
    number: &str,
    success_shown: bool,
    failure_shown: bool,
    final_poll: bool,
) -> Option<Outcome> {
    let mine: Vec<&JsonpEvent> = events.iter().filter(|e| e.info_id == number).collect();
    let process = mine.iter().copied().find(|e| e.kind == "process");
    let check = mine.iter().copied().find(|e| e.kind == "check");
    if let Some(p) = process {
        if p.state == "failed" {
            return Some(Outcome {
                status: "unknown".to_string(),
                note: "58同城投递请求未取得有效响应".to_string(),
                stop: false,
            });
        }
        if p.state == "done" {
            let outcome = process_outcome(p.code, &p.msg, success_shown);
            if outcome.is_some() || !final_poll {
                return outcome;
            }
            return Some(Outcome {
                status: "unknown".to_string(),
                note: format!("58同城投递接口返回 code {:?}，未见成功提示", p.code),
                stop: false,
            });
        }
    } else if let Some(ch) = check.filter(|e| e.state == "done") {
        let code = ch.code;
        if let Some(c) = code {
            if NO_RESUME_CODES.contains(&c) {
                return Some(Outcome {
                    status: "no_resume".to_string(),
                    note: "58同城提示没有可投递的简历".to_string(),
                    stop: true,
                });
            }
            if c != CHECK_SINGLE && c != CHECK_CHOOSE {
                let msg = if ch.msg.is_empty() {
                    "网站提示申请失败"
                } else {
                    &ch.msg
                };
                return Some(Outcome {
                    status: "not_sent".to_string(),
                    note: format!("58同城投递预检返回 code {c}（{msg}），网站未提交投递"),
                    stop: false,
                });
            }
        }
    } else if check.is_some_and(|e| e.state == "failed") && failure_shown {
        return Some(Outcome {
            status: "not_sent".to_string(),
            note: "58同城投递预检请求失败，网站提示申请失败且未提交投递".to_string(),
            stop: false,
        });
    }
    final_poll.then(|| Outcome {
        status: "unknown".to_string(),
        note: "已点击申请职位，但未取得 58同城投递接口的明确结果".to_string(),
        stop: false,
    })
}

// ----- DOM / Detail / Apply / Micro-Resume JS scripts -----

pub const DIALOGS_JS: &str = r#"
const visible = n => {
  if (!n || !n.isConnected) return false;
  const style = getComputedStyle(n), rect = n.getBoundingClientRect();
  return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 1 && rect.height > 1;
};
const norm = v => String(v ?? '').replace(/\s+/g, ' ').trim();
const microFrames = () => [...document.querySelectorAll('iframe')]
  .filter(f => /\/resumepost\/createmicro|\/pcdeliveryresume/.test(f.getAttribute('src') || ''));
const shownDialogs = () => {
  const found = [];
  const add = (kind, selector, inner) => {
    for (const node of document.querySelectorAll(selector))
      if (visible(inner ? node.querySelector(inner) : node)) found.push({kind, node});
  };
  add('danger', '.danger-pop', '.danger-pop-main');
  add('resume', '#chooseResume', '.guide-content');
  add('phone', '#authMobileBox', '.authMobile-content');
  add('result', '#guideBox', '.guide-content');
  const micro = microFrames().find(visible);
  if (micro) found.push({kind: 'micro', node: micro});
  for (const node of document.querySelectorAll('.pop_container, #pop_container'))
    if (visible(node) && !microFrames().some(f => node.contains(f))) found.push({kind: 'popup', node});
  return found;
};
"#;

pub fn gate_state_script() -> String {
    let ch = serde_json::to_string(CHALLENGE_SELECTOR).expect("challenge JSON");
    format!(
        "(() => {{\n{DIALOGS_JS}\nconst body = document.body;\nconst isd = document.querySelector('#ISDCaptcha');\nconst challenge = [...document.querySelectorAll({ch})].some(visible) || (!!isd && [...isd.querySelectorAll('*')].some(visible));\nreturn {{challenge, text: (body?.innerText || '').slice(0, 50000), dialogs: shownDialogs().map(({{kind, node}}) => {{ const text = norm(node.innerText).slice(0, 300); return {{kind, text, success: kind === 'result' && (!!node.querySelector('.success-icon') || /申请成功|投递越多/.test(text)), failure: kind === 'result' && (!!node.querySelector('.fail-icon') || /申请失败|投递失败/.test(text))}}; }})}};\n}})()"
    )
}

pub const LOGIN_STATE_SCRIPT: &str = r#"(() => {
  const visible = n => !!(n && n.getClientRects().length && getComputedStyle(n).visibility !== 'hidden');
  const bar = document.querySelector('#commonTopbar');
  if (!visible(bar)) return 'unknown';
  const links = [...bar.querySelectorAll('a')];
  if (links.some(a => a.textContent.trim() === '退出' || /logout/i.test(a.getAttribute('href') || '')))
    return 'authenticated';
  if (links.some(a => visible(a) && /^(?:登录|请登录|注册)$/.test(a.textContent.trim()))) return 'signed-out';
  return 'unknown';
})()"#;

pub const CARD_STATE_SCRIPT: &str = r#"(() => {
  const nodes = [...document.querySelectorAll('li.job_item')];
  const visible = n => !!(n && n.getClientRects().length && getComputedStyle(n).visibility !== 'hidden');
  const norm = v => String(v ?? '').replace(/\s+/g, ' ').trim();
  const parse = text => { try { return JSON.parse(text || 'null'); } catch { return null; } };
  const route = raw => {
    let value = null;
    try { value = JSON.parse(decodeURIComponent(raw || '')); } catch {}
    if (!value || typeof value !== 'object') return null;
    return Object.fromEntries(['userid', 'postid', 'cateid', 'rootcateid', 'cityid'].map(k => [k, String(value[k] ?? '')]));
  };
  const rows = [];
  for (const card of nodes) {
    if (!visible(card) || card.parentElement?.closest('li.job_item')) continue;
    if (!card.querySelector('.job_name a') && /暂无相关职位|为您提供以下职位|为您推荐/.test(norm(card.innerText))) {
      rows.push({separator: true, name: norm(card.innerText).slice(0, 60)});
      break;
    }
    const token = card.getAttribute('data-kura-job58-card') || crypto.randomUUID();
    card.setAttribute('data-kura-job58-card', token);
    const owned = selector => [...card.querySelectorAll(selector)].filter(n => n.closest('li.job_item') === card);
    const one = selector => { const found = owned(selector); return found.length === 1 ? found[0] : null; };
    const link = one('.job_name a'), company = one('.comp_name a'), applies = owned('a.apply');
    const trace = parse(link?.getAttribute('tracelogext'));
    rows.push({
      separator: false, token,
      error: !link ? '卡片缺少唯一的职位链接' : !company ? '卡片缺少唯一的公司'
        : applies.length !== 1 ? '卡片缺少唯一的申请按钮' : '',
      href: link?.href || '', name: norm(link?.innerText),
      company: norm(company?.getAttribute('title') || company?.innerText),
      salary: norm(one('.job_salary')?.innerText),
      welfare: owned('.job_wel span, .job_wel i').map(n => norm(n.innerText)).filter(Boolean),
      cate: norm(one('.job_require .cate')?.innerText),
      education: norm(one('.job_require .xueli')?.innerText),
      experience: norm(one('.job_require .jingyan')?.innerText),
      apply: applies.length === 1 ? norm(applies[0].innerText) : '',
      infoid: applies.length === 1 ? applies[0].getAttribute('infoid') || '' : '',
      employer: String(trace?.b ?? ''),
      zpim: route(owned('[data-zpim]')[0]?.getAttribute('data-zpim')),
    });
  }
  return rows;
})()"#;

pub const DETAIL_STATE_SCRIPT: &str = r#"(() => {
  const norm = v => String(v ?? '').replace(/\s+/g, ' ').trim();
  const visible = n => !!(n && n.getClientRects().length && getComputedStyle(n).visibility !== 'hidden'
    && getComputedStyle(n).display !== 'none');
  const text = selector => norm(document.querySelector(selector)?.innerText);
  const all = selector => [...document.querySelectorAll(selector)].map(n => norm(n.innerText)).filter(Boolean);
  const info = window.____json4fe && typeof window.____json4fe === 'object' ? window.____json4fe : {};
  const applies = [...document.querySelectorAll('a.applyJobBtn')].filter(n => visible(n) &&
    n.getBoundingClientRect().width > 1 && n.getBoundingClientRect().height > 1);
  const company = document.querySelector('.comp_baseInfo_title .baseInfo_link a, .comp_baseInfo_title a');
  const description = document.querySelector('.posDes .des') || document.querySelector('.posDes');
  let zpim = null;
  try { zpim = JSON.parse(decodeURIComponent(document.querySelector('.bangbangBtn[data-zpim]')?.getAttribute('data-zpim') || '')); } catch {}
  return {
    infoid: String(info.infoid ?? ''), userid: String(info.userid ?? ''),
    title: text('.pos_name'), category: text('.pos_title'), salary: text('.pos_salary'),
    tags: all('.pos_welfare_item'), conditions: all('.pos_base_condition .item_condition'),
    area: all('.pos-area .pos_area_item'),
    description: description ? String(description.innerText || '').trim().slice(0, 20000) : '',
    company: norm(company?.innerText), industry: text('.comp_baseInfo_belong'),
    apply: {
      count: applies.length,
      text: applies.length === 1 ? norm(applies[0].innerText) : '',
      visible: applies.length === 1 && visible(applies[0]),
      disabled: applies.length === 1 && (/(^|\s)(disabled|disable|gray|grey|applied)(\s|$)/.test(applies[0].className)
        || applies[0].matches('[disabled],[aria-disabled="true"]')),
    },
    zpim: zpim && typeof zpim === 'object'
      ? Object.fromEntries(['userid', 'postid', 'cateid', 'rootcateid', 'cityid'].map(k => [k, String(zpim[k] ?? '')]))
      : null,
    session: /userid=\d+/.test(document.cookie),
    closed: !document.querySelector('.pos_name')
      && /信息已过期|已过期|已被删除|已删除|已下架|已失效|已关闭|停止招聘|暂停招聘/.test(norm(document.body?.innerText || '').slice(0, 5000)),
  };
})()"#;

pub const FILTER_LINKS_SCRIPT: &str = r#"(() => {
  const norm = v => String(v ?? '').replace(/\s+/g, ' ').trim();
  return [...document.querySelectorAll('.filter_item')].map(row => {
    const area = row.classList.contains('filter_area');
    const links = area ? row.querySelectorAll(':scope > ul.filter_items > li > a') : row.querySelectorAll('a');
    return {
      name: norm(row.querySelector('.filter_name')?.textContent).replace(/[：:]$/, ''),
      area,
      links: [...links].map(a => ({text: norm(a.textContent), href: a.href})).filter(l => l.text && l.href),
    };
  });
})()"#;

pub const PAGER_STATE_SCRIPT: &str = r#"(() => {
  const visible = n => !!(n && n.getClientRects().length && getComputedStyle(n).visibility !== 'hidden');
  const norm = v => String(v ?? '').replace(/\s+/g, ' ').trim();
  const roots = [...document.querySelectorAll('.pagesout')].filter(visible);
  if (roots.length !== 1) return {count: roots.length, current: '', next: ''};
  const current = [...roots[0].querySelectorAll('.page_nums .current')].map(n => norm(n.innerText));
  const next = [...roots[0].querySelectorAll('a.next')].filter(n => visible(n) && !n.classList.contains('disabled') && n.href);
  return {count: 1, current: current.length === 1 ? current[0] : '', next: next.length === 1 ? next[0].href : ''};
})()"#;

pub const LIST_READY_SCRIPT: &str = r#"(() => document.readyState !== 'loading' && (
  !!document.querySelector('li.job_item, #list_con, .filter_item, .pagesout')
  || /没有找到|暂无.{0,10}职位|没有符合/.test(String(document.body?.innerText || '').slice(0, 5000))))()"#;

pub fn arm_apply_script(expected: &Value) -> String {
    let exp = serde_json::to_string(expected).expect("expected JSON");
    format!(
        r#"(() => {{
{DIALOGS_JS}
const expected = {exp};
const buttons = () => [...document.querySelectorAll('a.applyJobBtn')].filter(visible);
const hits = buttons();
if (hits.length !== 1 || !expected.token) return false;
const e = hits[0];
const company = () => norm(document.querySelector('.comp_baseInfo_title .baseInfo_link a, .comp_baseInfo_title a')?.innerText);
const safe = () => e.isConnected && visible(e) && buttons().length === 1 && buttons()[0] === e
  && !e.matches('[disabled],[aria-disabled="true"],.disabled,.disable,.gray,.grey,.applied')
  && norm(e.innerText) === '申请职位' && String(window.____json4fe?.infoid ?? '') === expected.infoid
  && location.pathname.endsWith('/' + expected.infoid + 'x.shtml')
  && norm(document.querySelector('.pos_name')?.innerText) === expected.title
  && company() === expected.company && shownDialogs().length === 0;
if (!safe()) return false;
e[Symbol.for('deliverdesk.actionGuard')] = safe;
e.setAttribute('data-kura-job58-apply', expected.token);
e.addEventListener('click', event => {{ if (!safe()) {{ event.preventDefault(); event.stopImmediatePropagation(); }} }}, {{capture: true, once: true}});
return true;
}})()"#
    )
}

pub fn arm_resume_script() -> String {
    format!(
        "(() => {{\n{DIALOGS_JS}\nconst w = document.querySelector('#chooseResume');\nif (!w) return {{ok: false, reason: '未找到简历选择弹窗'}};\nconst radios = [...w.querySelectorAll('input[type=\"radio\"][name=\"resumeGroup\"]')];\nconst checked = radios.filter(r => r.checked);\nif (!radios.length || checked.length !== 1) return {{ok: false, reason: '未识别到唯一选中的简历'}};\nif (checked[0] !== radios[0]) return {{ok: false, reason: '选中的不是网站默认的第一份简历'}};\nconst buttons = [...w.querySelectorAll('#resumeList_delivery')].filter(visible);\nif (buttons.length !== 1 || norm(buttons[0].innerText) !== '立即申请') return {{ok: false, reason: '没有唯一的“立即申请”按钮'}};\nconst button = buttons[0], marked = checked[0], token = crypto.randomUUID();\nbutton.setAttribute('data-kura-job58-resume', token);\nbutton[Symbol.for('deliverdesk.actionGuard')] = () => w.isConnected && marked.isConnected && marked.checked && radios.filter(r => r.isConnected && r.checked).length === 1;\nbutton.addEventListener('click', event => {{ if (!button[Symbol.for('deliverdesk.actionGuard')]()) {{ event.preventDefault(); event.stopImmediatePropagation(); }} }}, {{capture: true, once: true}});\nreturn {{ok: true, token}};\n}})()"
    )
}

pub fn arm_notice_script() -> String {
    format!(
        "(() => {{\n{DIALOGS_JS}\nconst pops = [...document.querySelectorAll('.danger-pop')].filter(n => visible(n.querySelector('.danger-pop-main')));\nconst buttons = pops.length === 1 ? [...pops[0].querySelectorAll('.danger-pop-btn')].filter(n => visible(n) && norm(n.innerText) === '我知道了') : [];\nif (buttons.length !== 1) return '';\nconst token = crypto.randomUUID();\nbuttons[0].setAttribute('data-kura-job58-notice', token);\nreturn token;\n}})()"
    )
}

pub fn arm_chat_script(expected: &Value) -> String {
    let exp = serde_json::to_string(expected).expect("expected JSON");
    format!(
        "(() => {{\n{DIALOGS_JS}\nconst x = {exp};\nconst company = () => norm(document.querySelector('.comp_baseInfo_title .baseInfo_link a, .comp_baseInfo_title a')?.innerText);\nconst entries = () => [...document.querySelectorAll('.im-online-status')];\nconst buttons = [...document.querySelectorAll('a.bangbangBtn[data-zpim]')];\nif (buttons.length !== 1 || entries().length !== 1 || entries()[0] !== buttons[0]) return {{ok: false, reason: '详情页没有唯一的“微聊”入口'}};\nconst e = buttons[0], raw = e.getAttribute('data-zpim');\nlet zpim = null;\ntry {{ zpim = JSON.parse(decodeURIComponent(raw)); }} catch {{}}\nif (!zpim || typeof zpim !== 'object' || Array.isArray(zpim)) return {{ok: false, reason: '“微聊”入口没有可读取的会话参数'}};\nif (String(zpim.postid ?? '') !== x.infoid) return {{ok: false, reason: '“微聊”入口的职位编号与目标职位不一致'}};\nconst same = () => e.isConnected && visible(e) && /微聊/.test(norm(e.innerText)) && e.getAttribute('data-zpim') === raw && entries().length === 1 && entries()[0] === e && String(window.____json4fe?.infoid ?? '') === x.infoid && location.pathname.endsWith('/' + x.infoid + 'x.shtml') && norm(document.querySelector('.pos_name')?.innerText) === x.title && company() === x.company && shownDialogs().length === 0;\nif (!same()) return {{ok: false, reason: '“微聊”入口不可用，或详情页与目标职位不一致'}};\nconst token = crypto.randomUUID();\ne.setAttribute('data-kura-job58-chat', token);\ne[Symbol.for('deliverdesk.actionGuard')] = same;\ne.addEventListener('click', event => {{ if (!same()) {{ event.preventDefault(); event.stopImmediatePropagation(); }} }}, {{capture: true, once: true}});\nreturn {{ok: true, token, zpim}};\n}})()"
    )
}

/// Remove the create-micro-resume popup (never fills it in).
pub const CLOSE_MICRO_SCRIPT: &str = r#"(() => {
  const frames = () => [...document.querySelectorAll('iframe')]
    .filter(f => /\/resumepost\/createmicro|\/pcdeliveryresume/.test(f.getAttribute('src') || ''));
  const found = frames().length;
  for (const frame of frames()) {
    let box = frame;
    for (let n = frame.parentElement; n && n !== document.body; n = n.parentElement)
      if (['fixed', 'absolute'].includes(getComputedStyle(n).position)) box = n;
    box.remove();
  }
  if (found && !frames().length) document.querySelectorAll('.pop_mask, #pop_mask').forEach(n => n.remove());
  return {found, left: frames().length};
})()"#;

pub fn arm_approved_apply_script(token: &str) -> String {
    let tok = serde_json::to_string(token).expect("token JSON");
    format!(
        "(() => {{ const e = document.querySelector('a.applyJobBtn'); if (!e) return false; const key=Symbol.for('deliverdesk.approved58Apply'), guardKey=Symbol.for('deliverdesk.actionGuard'); window[key]?.dispose(); const previous=e[guardKey], token={tok}; const guard=()=>e.isConnected&&document.querySelectorAll('a.applyJobBtn').length===1&&document.querySelector('a.applyJobBtn')===e&&typeof previous==='function'&&previous(); const binding={{button:e,token,guard,dispose:()=>{{ if(e[guardKey]===guard)e[guardKey]=previous; if(window[key]===binding)delete window[key]; }}}}; e[guardKey]=guard; window[key]=binding; return guard(); }})()"
    )
}

// ----- PlatformAdapter Implementation -----

use async_trait::async_trait;
use kura_types::{
    CaptureEvent, ChatMessage, Config, ConversationData, InboxEntry, Job, KuraError, MessageMode,
    PageHandle, Platform, PlatformAdapter, SendResult, SendStatus,
};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::job58_im::{
    arm_editor_script, arm_session_script, bubble_proof, chat_ready_script, editor_text_script,
    filter_inbox_candidates, history_messages, identity_script, input_ready_script, is_bot,
    is_webim_url, public_records, public_sessions, public_users, sent_bubble_script,
    PublicRecordsBatch, PublicSessionItem, WEBIM_URL,
};

pub const CAPTURE_CHANNEL: &str = "job58";
pub const IM_CAPTURE_CHANNEL: &str = "job58_im";

#[derive(Default)]
struct Job58Runtime {
    search_keyword: String,
    expected_city: String,
    expected_city_id: String,
    expected_category: String,
    expected_district: String,
    expected_filters: BTreeMap<String, String>,
    expected_postdate: String,
    recommended_cutoff: bool,
    jsonp_events: Vec<JsonpEvent>,
    jsonp_seq: usize,
    im_sessions: Vec<PublicSessionItem>,
    im_names: BTreeMap<String, String>,
    im_records: HashMap<String, PublicRecordsBatch>,
    im_seq: usize,
    im_page: String,
    im_loaded: bool,
    fresh_application: Option<(String, String)>,
    bound_session: Option<BoundChat>,
}

struct BoundChat {
    job_id: String,
    page_id: String,
    peer: String,
    name: String,
    last_id: String,
    preview: String,
    greeting: bool,
}

/// 58同城 adapter implementing `PlatformAdapter`.
pub struct Job58Adapter {
    state: Mutex<Job58Runtime>,
}

impl Default for Job58Adapter {
    fn default() -> Self {
        Self::new()
    }
}

impl Job58Adapter {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(Job58Runtime::default()),
        }
    }


    async fn open_existing_chat(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
        greeting: bool,
    ) -> Result<ConversationData, KuraError> {
        self.state.lock().await.bound_session = None;
        self.open_im_list(page, config).await?;
        let num = job.job_id.trim_start_matches("job58:");
        let (peer, name, last_id, preview) = {
            let st = self.state.lock().await;
            let entries: Vec<_> = st.im_sessions.iter().filter(|s| s.infoid == num).collect();
            let [entry] = entries.as_slice() else {
                return Err(KuraError::NeedsAttention(if entries.is_empty() {
                    format!(
                        "微聊列表已加载 {} 个会话，未找到带有该职位编号的会话，未发起新联系",
                        st.im_sessions.len()
                    )
                } else {
                    "该职位有多个联系人，未自动选择".into()
                }));
            };
            let name = st
                .im_names
                .get(&entry.peer)
                .filter(|s| !s.is_empty())
                .unwrap_or(&entry.name);
            // The session list often contains only the site's application
            // notification. This is not a recruiter turn and has no message body
            // in the pane. Never open or answer such rows as new messages.
            let last = &entry.last;
            let bot = is_bot(name) || is_bot(&entry.name);
            let notice = last.kind == "tip"
                || (last.text.contains(&job.title)
                    && [
                        "已投递",
                        "投递了",
                        "申请了",
                        "已申请",
                        "投递简历",
                        "投递职位",
                        "投递成功",
                        "求职简历",
                    ]
                    .iter()
                    .any(|w| last.text.contains(w)));
            if entry.peer.trim().is_empty() || num.is_empty() || last.infoid != num {
                return Err(KuraError::ConversationChanged(
                    "微聊会话缺少可核对的职位或联系人，未继续".into(),
                ));
            }
            if greeting {
                // An opt-in greeting is allowed only for the site's application
                // notice from this specific confirmed application, never for an incoming turn.
                if bot
                    || !notice
                    || !last.text.contains(&job.title)
                    || last.long
                    || last.id.is_empty()
                {
                    return Err(KuraError::ContactNotStarted(
                        "微聊中没有该职位可核对的投递通知，未发送招呼".into(),
                    ));
                }
            } else if last.mine || bot || notice || last.kind != "text" || last.long {
                let why = if bot {
                    "58 同城智能客服，未自动回复"
                } else if notice {
                    "58 同城最新记录为投递或系统通知，未自动回复"
                } else if last.mine {
                    "最后一条是本人发送的记录，等待招聘方回复"
                } else {
                    "58 同城最新记录不是可核对的文字，未自动回复"
                };
                let fp = crate::job58_im::session_signature(
                    &format!("{}|{}", job.job_id, last.id),
                    last.time,
                );
                return Ok(ConversationData {
                    fingerprint: fp.clone(),
                    reply_key: fp,
                    can_reply: false,
                    reason: why.to_string(),
                    messages: vec![],
                    extra: serde_json::Map::new(),
                });
            }
            if name.is_empty() || entry.peer.is_empty() {
                return Err(KuraError::NeedsAttention(
                    "58 同城未提供可核对的联系人或名称，未自动回复".into(),
                ));
            }
            if last.id.is_empty() || last.text.trim().is_empty() {
                return Err(KuraError::ConversationChanged(
                    "微聊最近一条消息缺少可核对的编号或文字".into(),
                ));
            }
            (
                entry.peer.clone(),
                name.clone(),
                last.id.clone(),
                last.text.clone(),
            )
        };
        let token = uuid::Uuid::new_v4().simple().to_string();
        let target = json!({"name":name,"infoid":num,"title":norm(&job.title),"token":token,"preview":preview});
        let limit = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
        let mut selected = false;
        loop {
            self.gate(page, false).await?;
            self.sync_im(page).await?;
            let row = page.evaluate(&arm_session_script(&target)).await?;
            if row["count"] == 1 && row["active"] == true {
                let ui = page.evaluate(&identity_script(&target)).await?;
                if ui["draft"].as_str().is_some_and(|s| !s.trim().is_empty()) {
                    return Err(KuraError::ConversationChanged(
                        "58 同城网页已有草稿，未继续".into(),
                    ));
                }
                if ui["reason"] == ""
                    && (greeting || self.state.lock().await.im_records.contains_key(&peer))
                {
                    break;
                }
            } else if !selected && row["count"] == 1 {
                let lock = page.evaluate(&chat_ready_script()).await?;
                if lock["draft"].as_str().is_some_and(|s| !s.trim().is_empty()) {
                    return Err(KuraError::ConversationChanged(
                        "58 同城网页已有草稿，保留给本人处理".into(),
                    ));
                }
                // This only selects an already identified session. No session
                // creation or messaging calls are made to open it.
                let opened = page
                    .evaluate_with_arg(
                        r#"tok=>{
                  const row=document.querySelector(`[data-kura-job58-session="${tok}"]`);
                  if (!row || row.tagName!=='LI' || !row.classList.contains('im-session') ||
                      !row[Symbol.for('deliverdesk.actionGuard')]?.()) return false;
                  row.scrollIntoView({behavior:'instant',block:'nearest'});
                  row.click(); return true;
                }"#,
                        json!(token),
                    )
                    .await?;
                if opened != true {
                    return Err(KuraError::ConversationChanged(
                        "微聊会话行已经变化，未打开".into(),
                    ));
                }
                selected = true;
            }
            if tokio::time::Instant::now() >= limit {
                return Err(KuraError::NeedsAttention(format!(
                    "58 同城微聊列表中已匹配职位，无法同时确认唯一会话、标题和记录（唯一={}，选中={}，记录={}）",
                    row["count"]==1,row["active"]==true,self.state.lock().await.im_records.contains_key(&peer))));
            }
            tokio::time::sleep(std::time::Duration::from_millis(240)).await;
        }
        let mut st = self.state.lock().await;
        let Some(latest) = st
            .im_sessions
            .iter()
            .find(|e| e.infoid == num && e.peer == peer)
        else {
            return Err(KuraError::ConversationChanged(
                "微聊目标会话已被替换".into(),
            ));
        };
        if latest.last.id != last_id || latest.last.text != preview || st.im_page != page.id() {
            return Err(KuraError::ConversationChanged(
                "微聊有新消息，请重新读取".into(),
            ));
        }
        let binding = BoundChat {
            job_id: job.job_id.clone(),
            page_id: page.id().to_owned(),
            peer: peer.clone(),
            name,
            last_id: last_id.clone(),
            preview: preview.clone(),
            greeting,
        };
        if greeting {
            if st.im_records.get(&peer).is_some_and(|rec| {
                rec.dropped > 0
                    || rec.shape.truncated
                    || rec.shape.peer_count != 1
                    || rec.shape.job_count != 1
                    || rec.infoid != num
                    || rec
                        .messages
                        .iter()
                        .any(|m| m.kind != "tip" && m.id != last_id)
            }) {
                return Err(KuraError::ContactNotStarted(
                    "目标会话已有其他内容，未发送首次招呼".into(),
                ));
            }
            st.bound_session = Some(binding);
            return Ok(ConversationData::default());
        }
        let rec = st
            .im_records
            .get(&peer)
            .ok_or_else(|| KuraError::ConversationChanged(NO_CONVERSATION.into()))?;
        if rec.infoid != num
            || rec.shape.job_count != 1
            || rec.shape.peer_count != 1
            || rec.peer != peer
            || rec.shape.truncated
            || rec.error.is_some_and(|c| c != 0)
            || !rec.messages.last().is_some_and(|m| {
                m.id == last_id && m.text == preview && !m.mine && m.kind == "text"
            })
        {
            return Err(KuraError::ConversationChanged(
                "微聊记录与职位编号不一致，未处理".into(),
            ));
        }
        if is_bot(&rec.name) {
            return Err(KuraError::LayoutChanged(
                "该会话是 58同城智能客服，已跳过".into(),
            ));
        }
        let turns = history_messages(rec);
        let limit = config.llm.context_messages as usize;
        let messages: Vec<ChatMessage> = turns
            .iter()
            .rev()
            .take(limit)
            .rev()
            .map(|t| ChatMessage {
                role: t.role.clone(),
                content: t.content.clone(),
                supported: t.supported,
                id: t.id.clone(),
            })
            .collect();
        let can_reply = rec.dropped == 0
            && turns
                .last()
                .is_some_and(|t| t.role == "user" && t.supported);
        if can_reply {
            st.bound_session = Some(binding);
        }
        let fp = hex::encode(Sha256::digest(
            format!(
                "{}|{}|{}",
                job.job_id,
                peer,
                serde_json::to_string(&messages).unwrap_or_default()
            )
            .as_bytes(),
        ));
        Ok(ConversationData {
            fingerprint: fp.clone(),
            reply_key: fp,
            messages,
            can_reply,
            reason: if can_reply {
                String::new()
            } else {
                "当前会话不支持自动回复".to_string()
            },
            extra: serde_json::Map::new(),
        })
    }

    async fn sync_jsonp(&self, page: &dyn PageHandle) -> Result<(), KuraError> {
        let after = { self.state.lock().await.jsonp_seq as u64 };
        let events: Vec<CaptureEvent> = page.read_capture(CAPTURE_CHANNEL, after).await?;
        let mut st = self.state.lock().await;
        for ev in events {
            let seq = ev.seq as usize;
            if seq > st.jsonp_seq {
                st.jsonp_seq = seq;
            }
            let payload = ev.payload;
            if payload.get("infoId").is_some() && payload.get("state").is_some() {
                let row: JsonpEvent = serde_json::from_value(payload)
                    .map_err(|_| KuraError::LayoutChanged("58同城投递回执无法解析".into()))?;
                st.jsonp_events.push(row);
                if st.jsonp_events.len() > 20 {
                    st.jsonp_events.remove(0);
                }
                continue;
            }
            let body_val = payload
                .get("body")
                .and_then(|v| v.as_str())
                .and_then(unwrap_jsonp)
                .unwrap_or_else(|| payload.clone());
            let (code, msg, guide, tips, chat) = parse_jsonp_result(&ev.kind, &body_val);
            let info_id = payload
                .get("infoId")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| payload.get("url").and_then(|v| v.as_str()).map(extract_info_id))
                .unwrap_or_default();
            let state_str = payload
                .get("state")
                .and_then(|v| v.as_str())
                .unwrap_or("done")
                .to_string();
            st.jsonp_events.push(JsonpEvent {
                seq,
                kind: ev.kind,
                info_id,
                state: state_str,
                code,
                msg,
                guide,
                tips,
                chat,
            });
            if st.jsonp_events.len() > 20 {
                let drop_n = st.jsonp_events.len() - 20;
                st.jsonp_events.drain(0..drop_n);
            }
        }
        Ok(())
    }

    async fn sync_im(&self, page: &dyn PageHandle) -> Result<(), KuraError> {
        let after = { self.state.lock().await.im_seq as u64 };
        let events: Vec<CaptureEvent> = page.read_capture(IM_CAPTURE_CHANNEL, after).await?;
        let mut st = self.state.lock().await;
        for ev in events {
            let seq = ev.seq as usize;
            if seq > st.im_seq {
                st.im_seq = seq;
            }
            if ev.kind == "job58_im" {
                for item in ev.payload["events"].as_array().into_iter().flatten() {
                    if item["error"].as_i64().is_some_and(|v| v != 0) {
                        return Err(KuraError::NeedsAttention(
                            "58 同城微聊接口未成功，请检查登录状态".into(),
                        ));
                    }
                    match item["kind"].as_str() {
                        Some("sessions") => {
                            let items: Vec<PublicSessionItem> =
                                serde_json::from_value(item["items"].clone()).map_err(|_| {
                                    KuraError::LayoutChanged("58 同城会话列表结构已变更".into())
                                })?;
                            for chat in items {
                                st.im_sessions.retain(|old| old.peer != chat.peer);
                                st.im_sessions.push(chat);
                            }
                            st.im_loaded = true;
                        }
                        Some("users") => {
                            for user in item["users"].as_array().into_iter().flatten() {
                                if let (Some(peer), Some(name)) =
                                    (user["peer"].as_str(), user["name"].as_str())
                                {
                                    st.im_names.insert(peer.to_owned(), name.to_owned());
                                }
                            }
                        }
                        Some("records") => {
                            let rec: PublicRecordsBatch = serde_json::from_value(item.clone())
                                .map_err(|_| {
                                    KuraError::LayoutChanged("58 同城会话记录结构已变更".into())
                                })?;
                            if !rec.peer.is_empty() {
                                st.im_records.insert(rec.peer.clone(), rec);
                            }
                        }
                        _ => {}
                    }
                }
                continue;
            }
            match ev.kind.as_str() {
                "sessions" => {
                    let batch = public_sessions(&ev.payload);
                    if !batch.items.is_empty() {
                        st.im_sessions = batch.items;
                    }
                }
                "users" => {
                    let (_, users) = public_users(&ev.payload);
                    st.im_names.extend(users);
                }
                "records" => {
                    let mut rec = public_records(&ev.payload);
                    rec.seq = seq;
                    rec.req = ev.req as usize;
                    if !rec.peer.is_empty() {
                        st.im_records.insert(rec.peer.clone(), rec);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    async fn open_im_list(&self, page: &dyn PageHandle, config: &Config) -> Result<(), KuraError> {
        let needs_open =
            self.state.lock().await.im_page != page.id() || !is_webim_url(&page.url().await?);
        if needs_open {
            if !page.reset_capture(IM_CAPTURE_CHANNEL).await? {
                return Err(KuraError::NeedsAttention(
                    "无法开始核对 58 同城微聊会话".into(),
                ));
            }
            {
                let mut st = self.state.lock().await;
                st.im_page = page.id().to_string();
                st.im_seq = 0;
                st.im_loaded = false;
                st.im_sessions.clear();
                st.im_names.clear();
                st.im_records.clear();
                st.bound_session = None;
            }
            page.goto(WEBIM_URL).await?;
        }
        let until = tokio::time::Instant::now()
            + std::time::Duration::from_secs(config.browser.timeout_seconds.min(9) as u64);
        let mut stable = None;
        loop {
            self.gate(page, false).await?;
            self.sync_im(page).await?;
            let (loaded, count, names) = {
                let s = self.state.lock().await;
                (s.im_loaded, s.im_sessions.len(), s.im_names.len())
            };
            if loaded && is_webim_url(&page.url().await?) {
                let rendered = page
                    .evaluate("document.querySelectorAll('li.im-session').length")
                    .await?
                    .as_u64()
                    .unwrap_or(0);
                if count > 0 && rendered > 0 {
                    if !needs_open {
                        return Ok(());
                    }
                    let now = tokio::time::Instant::now();
                    match stable {
                        Some((last, at)) if last == (count, names, rendered) => {
                            if now.duration_since(at) >= std::time::Duration::from_millis(950) {
                                return Ok(());
                            }
                        }
                        _ => stable = Some(((count, names, rendered), now)),
                    }
                }
            }
            if tokio::time::Instant::now() >= until {
                return Err(KuraError::NeedsAttention(
                    "未收到 58 同城微聊的会话列表，无法判断是否存在新消息".into(),
                ));
            }
            tokio::time::sleep(std::time::Duration::from_millis(260)).await;
        }
    }

    async fn gate(&self, page: &dyn PageHandle, allow_login: bool) -> Result<Value, KuraError> {
        if page.is_closed().await {
            return Err(KuraError::NeedsAttention(
                "58同城页面已关闭，请打开求职浏览器".into(),
            ));
        }
        let url = page.url().await?;
        if url.starts_with("chrome-error://") {
            return Err(KuraError::LayoutChanged(
                "浏览器显示网络加载错误页，需要恢复原页面".into(),
            ));
        }
        let host = Url::parse(&url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.to_string()))
            .unwrap_or_default();
        if !host.is_empty() && !site_host(&host) {
            return Err(KuraError::NeedsAttention(
                "页面已离开 58同城，请检查求职浏览器".into(),
            ));
        }
        if host == "callback.58.com" {
            // Classify locally. The platform notice can include private network
            // data, so only return a boolean to the host and never log the text.
            let restricted = page
                .evaluate(r#"String(document.body?.innerText || '').slice(0, 2000).replace(/\s+/g, '').includes('疑似使用网页抓取工具')"#)
                .await
                .is_ok_and(|v| v == true);
            return Err(KuraError::NeedsAttention(
                if restricted {
                    "58同城已限制访问，任务已停止。请暂停使用该平台，按网站提示处理，无需反复扫码"
                } else {
                    CHALLENGE
                }
                .into(),
            ));
        }
        if allow_login {
            return Ok(json!({}));
        }
        if host == "passport.58.com" {
            return Err(KuraError::NeedsAttention(
                "58同城登录已失效，请在求职浏览器重新登录".into(),
            ));
        }
        let state = page.evaluate(&gate_state_script()).await?;
        if state.get("challenge").and_then(|v| v.as_bool()) == Some(true) {
            return Err(KuraError::NeedsAttention(CHALLENGE.into()));
        }
        let text = state.get("text").and_then(|v| v.as_str()).unwrap_or("");
        if let Some(m) = GATE_TEXT_RE.find(text) {
            let clip: String = m.as_str().chars().take(100).collect();
            return Err(KuraError::NeedsAttention(format!("58同城暂停操作：{clip}")));
        }
        if let Some(dialogs) = state.get("dialogs").and_then(|v| v.as_array()) {
            if dialogs
                .iter()
                .any(|d| d.get("kind").and_then(|k| k.as_str()) == Some("phone"))
            {
                return Err(KuraError::NeedsAttention(
                    "58同城要求验证或修改简历手机号，请在网页处理后重新运行；Kura 不代填验证码"
                        .into(),
                ));
            }
        }
        Ok(state)
    }

    async fn restore_session(&self, page: &dyn PageHandle) -> Result<(), KuraError> {
        let current = page.url().await?;
        page.goto(&passport_hop_url(&current)).await?;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
        while tokio::time::Instant::now() < deadline {
            let u = page.url().await?;
            if Url::parse(&u).ok().and_then(|p| p.host_str().map(|s| s.to_string())).as_deref()
                != Some("passport.58.com")
            {
                let has_uid = page
                    .evaluate("(/userid=\\d+/.test(document.cookie))")
                    .await?
                    .as_bool()
                    == Some(true);
                if has_uid {
                    return Ok(());
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        Err(KuraError::NeedsAttention(SESSION_LOST.into()))
    }

    fn mode_problem(config: &Config) -> Option<&'static str> {
        if config.message.job58_greeting {
            matches!(config.message.mode, MessageMode::Custom | MessageMode::Ai)
                .then_some(())
                .ok_or(GREETING_MODE_ERROR)
                .err()
        } else {
            (config.message.mode == MessageMode::Platform)
                .then_some(())
                .ok_or(MODE_ERROR)
                .err()
        }
    }
}

#[async_trait]
impl PlatformAdapter for Job58Adapter {
    fn platform(&self) -> Platform {
        Platform::Job58
    }

    async fn ensure_logged_in(
        &self,
        page: &dyn PageHandle,
        timeout_secs: u32,
    ) -> Result<(), KuraError> {
        self.gate(page, true).await?;
        if page.evaluate(LOGIN_STATE_SCRIPT).await?.as_str() == Some("authenticated") {
            return Ok(());
        }
        page.goto(JOBS_URL).await?;
        for _ in 0..16 {
            self.gate(page, true).await?;
            if page.evaluate(LOGIN_STATE_SCRIPT).await?.as_str() == Some("authenticated") {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        page.goto(LOGIN_URL).await?;
        page.show().await?;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(timeout_secs as u64);
        while tokio::time::Instant::now() < deadline {
            self.gate(page, true).await?;
            if page.evaluate(LOGIN_STATE_SCRIPT).await?.as_str() == Some("authenticated") {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        Err(KuraError::NeedsAttention(
            "等待 58同城登录超时，请在求职浏览器使用 58同城 App 扫码或账号登录".into(),
        ))
    }

    async fn search(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        keyword: &str,
    ) -> Result<(), KuraError> {
        let filters_map: HashMap<String, String> = config
            .search
            .filters
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mode_str = match config.message.mode {
            MessageMode::Platform => "platform",
            MessageMode::Custom => "custom",
            MessageMode::Ai => "ai",
        };
        validate_job58_conditions(
            &config.search.city,
            mode_str,
            &config.message.template,
            config.message.job58_greeting,
            &filters_map,
        )
        .map_err(KuraError::Config)?;
        let (subdomain, city_id) =
            resolve_city(&config.search.city).map_err(|e| KuraError::NeedsAttention(e.to_string()))?;
        let encoded_kw: String = form_urlencoded::byte_serialize(keyword.as_bytes()).collect();
        let entry = format!("https://{subdomain}.58.com/job/?key={encoded_kw}");
        page.goto(&entry).await?;

        // Wait for the site's `final=1` redirect carrying `search_uuid` & `classpolicy`.
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs(config.browser.timeout_seconds as u64);
        let mut final_state = None;
        while tokio::time::Instant::now() < deadline {
            // Surface challenges directly. Retrying them until the deadline used
            // to replace a useful verification prompt with a list timeout.
            self.gate(page, false).await?;
            if page.evaluate(LIST_READY_SCRIPT).await?.as_bool() == Some(true) {
                let cur_url = page.url().await?;
                if let Some(st) = search_state(&cur_url) {
                    if st.final_page && st.city == subdomain && st.key == keyword {
                        final_state = Some((cur_url, st));
                        break;
                    }
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        let (base_url, base_state) = final_state.ok_or_else(|| {
            KuraError::LayoutChanged("58同城没有打开本次搜索结果，未开始搜索".into())
        })?;

        let mut district = String::new();
        let mut codes = BTreeMap::new();
        let mut postdate = String::new();
        let mut link_rows: Option<Vec<FilterLinkRow>> = None;
        for (label, value) in &config.search.filters {
            let trimmed = value.trim();
            if JOB58_UNSET.contains(&trimmed) {
                continue;
            }
            if label == JOB58_DISTRICT {
                if link_rows.is_none() {
                    let raw = page.evaluate(FILTER_LINKS_SCRIPT).await?;
                    link_rows = serde_json::from_value(raw).ok();
                }
                let rows = link_rows.as_deref().unwrap_or(&[]);
                district = district_slug(rows, trimmed, &base_state.category)
                    .map_err(KuraError::NeedsAttention)?;
            } else if let Some((name, code, options)) = filter_options(label) {
                let opt_val = options
                    .iter()
                    .find(|(k, _)| *k == trimmed)
                    .and_then(|(_, v)| *v);
                if let Some(static_code) = opt_val {
                    codes.insert(code.to_string(), static_code.to_string());
                } else {
                    if link_rows.is_none() {
                        let raw = page.evaluate(FILTER_LINKS_SCRIPT).await?;
                        link_rows = serde_json::from_value(raw).ok();
                    }
                    let rows = link_rows.as_deref().unwrap_or(&[]);
                    if code == "postdate" {
                        postdate = link_postdate(rows, trimmed).map_err(KuraError::NeedsAttention)?;
                    } else {
                        let resolved = link_filter(rows, name, trimmed, code)
                            .map_err(KuraError::NeedsAttention)?;
                        codes.insert(code.to_string(), resolved);
                    }
                }
            }
        }

        if !district.is_empty() || !codes.is_empty() || !postdate.is_empty() {
            let filtered_url = search_url(&base_url, &district, &codes, &postdate)
                .map_err(KuraError::NeedsAttention)?;
            page.goto(&filtered_url).await?;
        }

        let mut rt = self.state.lock().await;
        rt.search_keyword = keyword.to_string();
        rt.expected_city = subdomain.to_string();
        rt.expected_city_id = city_id.to_string();
        rt.expected_category = base_state.category;
        rt.expected_district = district;
        rt.expected_filters = codes;
        rt.expected_postdate = postdate;
        rt.recommended_cutoff = false;
        Ok(())
    }

    async fn iter_jobs(
        &self,
        page: &dyn PageHandle,
        _config: &Config,
        keyword: &str,
    ) -> Result<Vec<Job>, KuraError> {
        self.gate(page, false).await?;
        let raw = page.evaluate(CARD_STATE_SCRIPT).await?;
        let Some(rows) = raw.as_array() else {
            return Ok(Vec::new());
        };
        let mut jobs = Vec::new();
        for row in rows {
            // Stop immediately before the site's recommendation separator row.
            if row.get("separator").and_then(|v| v.as_bool()) == Some(true) {
                self.state.lock().await.recommended_cutoff = true;
                break;
            }
            if !row
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .is_empty()
            {
                continue;
            }
            let href = row.get("href").and_then(|v| v.as_str()).unwrap_or("");
            let Ok((job_id, canonical_url)) = kura_types::canonical_job_url(href) else {
                continue;
            };
            let number = job_id.trim_start_matches("job58:");
            if row.get("infoid").and_then(|v| v.as_str()) != Some(number) {
                continue;
            }
            let raw_name = row.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let (place, title) = match raw_name.split_once(" | ") {
                Some((p, t)) => (norm(p), norm(t)),
                None => (String::new(), norm(raw_name)),
            };
            let company = norm(row.get("company").and_then(|v| v.as_str()).unwrap_or(""));
            if title.is_empty() || company.is_empty() {
                continue;
            }
            let mut job = Job::new(job_id, title.clone(), company, canonical_url);
            job.platform = Platform::Job58;
            job.source = "58同城搜索结果".to_string();
            job.search_keyword = keyword.to_string();
            job.location = place;
            job.salary = norm(row.get("salary").and_then(|v| v.as_str()).unwrap_or(""));
            job.education = norm(row.get("education").and_then(|v| v.as_str()).unwrap_or(""));
            job.experience = norm(row.get("experience").and_then(|v| v.as_str()).unwrap_or(""));
            job.tags = norm(row.get("cate").and_then(|v| v.as_str()).unwrap_or(""));
            job.benefits = row
                .get("welfare")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(norm))
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" / ")
                })
                .unwrap_or_default();
            job.contacted = is_applied(row.get("apply").and_then(|v| v.as_str()).unwrap_or(""));
            let employer = row.get("employer").and_then(|v| v.as_str()).unwrap_or("");
            for (k, v) in chat_route(row.get("zpim"), employer) {
                job.extra.insert(k, Value::String(v));
            }
            if title.ends_with('…') || title.ends_with("...") {
                job.extra
                    .insert("titleTruncated".to_string(), Value::Bool(true));
            }
            jobs.push(job);
        }
        Ok(jobs)
    }

    async fn inspect_job(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<Job, KuraError> {
        page.goto(&job.url).await?;
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs(config.browser.timeout_seconds as u64);
        let state = loop {
            self.gate(page, false).await?;
            let state = page.evaluate(DETAIL_STATE_SCRIPT).await?;
            if state["closed"].as_bool() == Some(true)
                || ["infoid", "title", "company"].iter().all(|field| {
                    state[*field].as_str().is_some_and(|s| !s.trim().is_empty())
                })
            {
                break state;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged(format!(
                    "58同城详情缺少必要字段，编号 {}，名称 {}，公司 {}",
                    !state["infoid"].as_str().unwrap_or("").is_empty(),
                    !state["title"].as_str().unwrap_or("").is_empty(),
                    !state["company"].as_str().unwrap_or("").is_empty(),
                )));
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        };
        if state.get("closed").and_then(|v| v.as_bool()) == Some(true) {
            return Err(KuraError::LayoutChanged(
                "58同城显示该职位已失效或已删除，未投递".into(),
            ));
        }
        let infoid = state.get("infoid").and_then(|v| v.as_str()).unwrap_or("");
        let expected_num = job.job_id.trim_start_matches("job58:");
        if infoid != expected_num {
            return Err(KuraError::LayoutChanged(
                "58同城详情页与目标职位编号不一致".into(),
            ));
        }
        let detail_title = state.get("title").and_then(|v| v.as_str()).unwrap_or("");
        let detail_company = state.get("company").and_then(|v| v.as_str()).unwrap_or("");
        if !same_title(detail_title, &job.title) || norm(detail_company) != norm(&job.company) {
            return Err(KuraError::LayoutChanged(
                "58同城详情页的职位或公司与搜索结果不一致".into(),
            ));
        }
        let mut updated = job.clone();
        if !detail_title.is_empty() {
            updated.title = norm(detail_title);
        }
        updated.extra.remove("titleTruncated");
        if let Some(sal) = state.get("salary").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            updated.salary = sal.to_string();
        }
        if let Some(desc) = state.get("description").and_then(|v| v.as_str()) {
            updated.description = desc.to_string();
        }
        if let Some(ind) = state.get("industry").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            updated.company_industry = ind.to_string();
        }
        if let Some(apply_text) = state
            .get("apply")
            .and_then(|a| a.get("text"))
            .and_then(|v| v.as_str())
        {
            updated.contacted = is_applied(apply_text);
        }
        let userid = state.get("userid").and_then(|v| v.as_str()).unwrap_or("");
        for (k, v) in chat_route(state.get("zpim"), userid) {
            updated.extra.insert(k, Value::String(v));
        }
        Ok(updated)
    }

    async fn preflight(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<(), KuraError> {
        if let Some(problem) = Self::mode_problem(config) {
            return Err(KuraError::NeedsAttention(format!("{problem}，未投递")));
        }
        let expected_num = job.job_id.trim_start_matches("job58:");
        let mut refreshed = false;
        let mut ready_by = tokio::time::Instant::now() + std::time::Duration::from_secs(4);
        loop {
            self.gate(page, false).await?;
            let state = page.evaluate(DETAIL_STATE_SCRIPT).await?;
            if state["closed"] == true {
                return Err(KuraError::ContactNotStarted(
                    "58同城职位已过期或下架，未申请".into(),
                ));
            }
            if state["session"] != true {
                if refreshed {
                    return Err(KuraError::NeedsAttention(SESSION_LOST.into()));
                }
                self.restore_session(page).await?;
                refreshed = true;
                ready_by = tokio::time::Instant::now() + std::time::Duration::from_secs(4);
                continue; // Never check a button snapshot from before reauthentication.
            }
            let complete = ["infoid", "title", "company"]
                .iter()
                .all(|key| state[*key].as_str().is_some_and(|s| !s.trim().is_empty()));
            if complete {
                if state["infoid"].as_str() != Some(expected_num)
                    || norm(state["title"].as_str().unwrap_or("")) != norm(&job.title)
                    || norm(state["company"].as_str().unwrap_or("")) != norm(&job.company)
                {
                    return Err(KuraError::NeedsAttention(
                        "58同城申请前发现职位编号、标题或公司已变化，未提交".into(),
                    ));
                }
                let apply = &state["apply"];
                if is_applied(apply["text"].as_str().unwrap_or("")) {
                    return Err(KuraError::ContactNotStarted(
                        "58同城显示该职位已申请，未重复提交".into(),
                    ));
                }
                if apply["count"] == 1
                    && apply["text"] == APPLY_TEXT
                    && apply["visible"] == true
                    && apply["disabled"] == false
                {
                    return Ok(());
                }
            }
            if tokio::time::Instant::now() >= ready_by {
                if !complete {
                    return Err(KuraError::LayoutChanged(
                        "58同城职位身份未加载完整，未提交".into(),
                    ));
                }
                if state["apply"]["count"].as_u64().unwrap_or(0) > 1 {
                    return Err(KuraError::NeedsAttention(
                        "58同城出现多个可见申请按钮，未点击，请检查页面".into(),
                    ));
                }
                return Err(KuraError::ContactNotStarted(
                    "58同城此岗位暂无可用的网页申请按钮，未提交".into(),
                ));
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    }

    async fn greet(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        message: Option<&str>,
        config: &Config,
    ) -> Result<SendResult, KuraError> {
        if let Some(problem) = Self::mode_problem(config) {
            return Err(KuraError::ContactNotStarted(format!("{problem}，未点击申请")));
        }
        self.preflight(page, job, config).await?;
        let state = page.evaluate(DETAIL_STATE_SCRIPT).await?;
        let apply_text = state
            .get("apply")
            .and_then(|a| a.get("text"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if is_applied(apply_text) {
            return Ok(SendResult::new(
                SendStatus::Contacted,
                "58同城显示该职位已申请，未重复投递",
                None,
            ));
        }
        let number = job.job_id.trim_start_matches("job58:");
        let token = uuid::Uuid::new_v4().simple().to_string();
        let expected = json!({
            "infoid": number,
            "title": norm(&job.title),
            "company": norm(&job.company),
            "token":token,
        });
        if page.evaluate(&arm_apply_script(&expected)).await?.as_bool() != Some(true) {
            return Err(KuraError::ContactNotStarted(
                "58同城申请按钮护栏挂载失败，未点击申请".into(),
            ));
        }
        if !page.reset_capture(CAPTURE_CHANNEL).await? {
            return Err(KuraError::LayoutChanged(
                "无法读取 58同城投递接口回执，请重新打开求职浏览器后重试".into(),
            ));
        }
        {
            let mut st = self.state.lock().await;
            st.jsonp_events.clear();
            st.jsonp_seq = 0;
        }
        crate::click_selector(page, &format!("[data-kura-job58-apply=\"{token}\"]")).await?;

        let mut noticed = false;
        let mut notice_clicked = false;
        let mut resume_clicked = false;
        let mut success_shown = false;
        let mut failure_shown = false;
        let mut deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs(config.browser.timeout_seconds as u64);

        let final_outcome = loop {
            let final_poll = tokio::time::Instant::now() >= deadline;
            self.sync_jsonp(page).await?;
            let outcome = {
                let st = self.state.lock().await;
                delivery_outcome(&st.jsonp_events, number, success_shown, failure_shown, final_poll)
            };
            // A missing JSONP response can arrive before the site's success dialog.
            // Keep observing this same page, never issue another application.
            if let Some(o) = outcome {
                if o.stop || o.status != "unknown" || final_poll {
                    break o;
                }
            }
            let gstate = self.gate(page, false).await?;
            if let Some(dialogs) = gstate.get("dialogs").and_then(|v| v.as_array()) {
                success_shown |= dialogs
                    .iter()
                    .any(|d| d.get("success").and_then(|v| v.as_bool()) == Some(true));
                failure_shown |= dialogs
                    .iter()
                    .any(|d| d.get("failure").and_then(|v| v.as_bool()) == Some(true));
                if success_shown && !failure_shown {
                    let live = page.evaluate(DETAIL_STATE_SCRIPT).await?;
                    let confirmed = live["infoid"].as_str() == Some(number)
                        && live["apply"]["count"].as_u64() == Some(1)
                        && live["apply"]["visible"].as_bool() == Some(true)
                        && live["apply"]["text"].as_str().is_some_and(is_applied)
                        && live["title"] == state["title"] && live["company"] == state["company"];
                    if confirmed {
                        break Outcome {
                            status: "sent".into(),
                            note: "58同城显示申请成功，已核对同一职位的已申请状态".into(),
                            stop: false,
                        };
                    }
                }
                let kinds: HashSet<&str> = dialogs
                    .iter()
                    .filter_map(|d| d.get("kind").and_then(|k| k.as_str()))
                    .collect();
                if kinds.contains("micro") {
                    break Outcome {
                        status: "no_resume".to_string(),
                        note: "58同城弹出创建简历窗口".to_string(),
                        stop: true,
                    };
                }
                if kinds.contains("danger") && !noticed {
                    noticed = true;
                    deadline += std::time::Duration::from_secs(NOTICE_SECONDS);
                }
                if kinds.contains("danger") && !notice_clicked {
                    let tok_val = page.evaluate(&arm_notice_script()).await?;
                    if let Some(tok) = tok_val.as_str().filter(|s| !s.is_empty()) {
                        let _ = crate::click_selector(page, &format!("[data-kura-job58-notice=\"{tok}\"]"))
                            .await;
                        notice_clicked = true;
                    }
                }
                if kinds.contains("resume") && !resume_clicked {
                    let armed = page.evaluate(&arm_resume_script()).await?;
                    if armed.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                        if let Some(tok) = armed.get("token").and_then(|v| v.as_str()) {
                            crate::click_selector(
                                page,
                                &format!("[data-kura-job58-resume=\"{tok}\"]"),
                            )
                            .await?;
                            resume_clicked = true;
                        }
                    } else {
                        let reason = armed
                            .get("reason")
                            .and_then(|v| v.as_str())
                            .unwrap_or("无法确认默认简历");
                        return Err(KuraError::NeedsAttention(format!(
                            "58同城弹出“选择投递简历”窗口，{reason}，Kura 未点击“立即申请”{UNCONFIRMED}"
                        )));
                    }
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        };

        if final_outcome.status == "no_resume" {
            let _ = page.evaluate(CLOSE_MICRO_SCRIPT).await;
            return Err(KuraError::NeedsAttention(format!(
                "{}，未投递；请先在 58同城创建全职简历后重新运行，Kura 不代填简历",
                final_outcome.note
            )));
        }
        if final_outcome.stop {
            return Err(KuraError::NeedsAttention(final_outcome.note));
        }
        let status = final_outcome
            .status
            .parse::<SendStatus>()
            .unwrap_or(SendStatus::Unknown);
        let mut note = final_outcome.note;
        if status == SendStatus::Unknown {
            note.push_str(UNCONFIRMED);
        }
        self.state.lock().await.fresh_application = (status == SendStatus::Sent
            && config.message.job58_greeting)
            .then(|| (job.job_id.clone(), page.id().to_owned()));
        // Validate optional post-delivery greeting text before sending via webim.
        if status == SendStatus::Sent && config.message.job58_greeting {
            if let Some(msg) = message {
                let text = outgoing(msg);
                let problem = text_problem(&text);
                if !problem.is_empty() {
                    note.push_str(&format!("；招呼未发送：{problem}"));
                } else {
                    note.push_str("；已校验微聊招呼文本（需在 webim 顶层页面打开后发送）");
                }
            }
        }
        Ok(SendResult::new(status, note, None))
    }

    async fn verify_approved_job(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        _config: &Config,
    ) -> Result<(), KuraError> {
        let state = page.evaluate(DETAIL_STATE_SCRIPT).await?;
        let infoid = state.get("infoid").and_then(|v| v.as_str()).unwrap_or("");
        if infoid != job.job_id.trim_start_matches("job58:") {
            return Err(KuraError::NeedsAttention(
                "58同城批准职位的详情编号不一致".into(),
            ));
        }
        let _ = arm_approved_apply_script("verified");
        Ok(())
    }

    async fn delivery_receipt(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        _expected: Option<&str>,
        _config: &Config,
    ) -> Result<SendResult, KuraError> {
        page.goto(&job.url).await?;
        self.gate(page, false).await?;
        let state = page.evaluate(DETAIL_STATE_SCRIPT).await?;
        if state["infoid"].as_str() != Some(job.job_id.trim_start_matches("job58:"))
            || state["apply"]["count"].as_u64() != Some(1)
            || state["apply"]["visible"].as_bool() != Some(true)
            || !same_title(state["title"].as_str().unwrap_or(""), &job.title)
            || norm(state["company"].as_str().unwrap_or("")) != norm(&job.company)
        {
            return Err(KuraError::NeedsAttention("58同城核对页面与原职位不一致，原状态保留".into()));
        }
        let text = state
            .get("apply")
            .and_then(|a| a.get("text"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if is_applied(text) {
            return Ok(SendResult::new(
                SendStatus::Sent,
                "只读核验：58同城详情页显示该职位已申请；未重新投递",
                None,
            ));
        }
        Ok(SendResult::new(
            SendStatus::Unknown,
            "58同城详情页未显示已申请；未重新投递",
            None,
        ))
    }

    async fn read_conversation(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<ConversationData, KuraError> {
        self.open_existing_chat(page, job, config, false).await
    }

    async fn send_custom(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        text: &str,
        config: &Config,
    ) -> Result<SendResult, KuraError> {
        let cleaned = outgoing(text);
        let problem = text_problem(&cleaned);
        if !problem.is_empty() {
            return Err(KuraError::ConversationChanged(format!(
                "58同城回复{problem}；未发送回复"
            )));
        }
        let token = uuid::Uuid::new_v4().simple().to_string();
        let fresh = self.state.lock().await.fresh_application.take();
        if config.message.job58_greeting
            && fresh
                .as_ref()
                .is_some_and(|(id, p)| id == &job.job_id && p == page.id())
        {
            self.open_existing_chat(page, job, config, true)
                .await
                .map_err(|e| {
                    if matches!(e, KuraError::NeedsAttention(_)) {
                        e
                    } else {
                        KuraError::ContactNotStarted(e.clean_message())
                    }
                })?;
        }
        self.sync_im(page).await?;
        let binding = {
            let mut st = self.state.lock().await;
            st.bound_session
                .take()
                .filter(|b| {
                    b.job_id == job.job_id
                        && b.page_id == page.id()
                        && st.im_sessions.iter().any(|s| {
                            s.peer == b.peer
                                && s.infoid == job.job_id.trim_start_matches("job58:")
                                && s.last.id == b.last_id
                                && s.last.text == b.preview
                        })
                })
                .ok_or_else(|| {
                    KuraError::ConversationChanged(
                        "未绑定当前职位的微聊会话或已出现新消息，未发送".into(),
                    )
                })?
        };
        if !is_webim_url(&page.url().await?) {
            return Err(KuraError::ConversationChanged(
                "已离开微聊页面，未发送".into(),
            ));
        }
        let target = json!({
            "name": binding.name,
            "preview": binding.preview,
            "title": norm(&job.title),
            "infoid": job.job_id.trim_start_matches("job58:"),
            "token": token,
        });
        let armed = page.evaluate(&arm_editor_script(&target)).await?;
        if !armed["reason"].is_string() || !armed["draft"].is_string() {
            return Err(KuraError::ConversationChanged(
                "微聊输入框未能通过身份校验，未发送".into(),
            ));
        }
        if armed["reason"] == "" && armed["draft"] != "" {
            return Err(KuraError::ConversationChanged(
                "微聊输入框已有草稿，未发送".into(),
            ));
        }
        let reason = armed.get("reason").and_then(|v| v.as_str()).unwrap_or("");
        if !reason.is_empty() {
            return Err(KuraError::ConversationChanged(format!(
                "58同城{reason}；未发送回复"
            )));
        }
        let mut typed = String::new();
        for ch in cleaned.chars() {
            let check = page.evaluate(&input_ready_script(&token, &typed)).await?;
            if check.get("ok").and_then(|v| v.as_bool()) != Some(true) {
                return Err(KuraError::ConversationChanged(
                    "58同城输入期间输入框状态变化；未发送回复".into(),
                ));
            }
            let chunk = ch.to_string();
            page.insert_text(&chunk).await?;
            typed.push(ch);
        }
        let final_check = page.evaluate(&input_ready_script(&token, &typed)).await?;
        if final_check["ok"] != true {
            return Err(KuraError::ConversationChanged(
                "微聊会话或输入内容发生变化，未提交".into(),
            ));
        }
        let before = page.evaluate(&sent_bubble_script()).await?;
        if binding.greeting && !before.is_null() {
            return Err(KuraError::ConversationChanged(
                "已有本人发送的微聊内容，未重复问候".into(),
            ));
        }
        if page.evaluate(&input_ready_script(&token, &typed)).await?["ok"] != true {
            return Err(KuraError::ConversationChanged(
                "微聊提交前会话发生变化，未提交".into(),
            ));
        }
        let newest = before["id"]
            .as_str()
            .and_then(|s| s.parse::<u128>().ok())
            .unwrap_or(0)
            .max(binding.last_id.parse::<u128>().unwrap_or(0));
        page.press_key("Enter", &[]).await?;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(6);
        while tokio::time::Instant::now() < deadline {
            let mut receipt_target = target.clone();
            receipt_target["preview"] = Value::Null;
            if page.evaluate(&identity_script(&receipt_target)).await?["reason"] != "" {
                break;
            }
            let left = page
                .evaluate(&editor_text_script())
                .await?
                .as_str()
                .unwrap_or("")
                .to_string();
            let bubble = page.evaluate(&sent_bubble_script()).await?;
            let btext = bubble.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let bid = bubble.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let sending = bubble
                .get("sending")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            if left.is_empty() {
                if let Some(proof) = bubble_proof(btext, bid, sending, &cleaned, newest) {
                    return Ok(SendResult::new(SendStatus::Sent, proof, Some(cleaned)));
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        Ok(SendResult::new(
            SendStatus::Unknown,
            "已按回车提交 58同城回复，但未取得网站确认；请在网页核对，不会自动重发",
            None,
        ))
    }

    async fn inbox_scan(
        &self,
        page: &dyn PageHandle,
        _config: &Config,
        limit: usize,
    ) -> Result<Vec<InboxEntry>, KuraError> {
        self.open_im_list(page, _config).await?;
        let st = self.state.lock().await;
        let filtered = filter_inbox_candidates(&st.im_sessions, &st.im_names);
        Ok(filtered
            .into_iter()
            .take(limit)
            .map(|(item, name, _sig)| InboxEntry {
                job_id: format!("job58:{}", item.infoid),
                contact_id: item.peer.clone(),
                title: String::new(),
                company: String::new(),
                recruiter: name,
                preview: item.last.text.clone(),
                unread: true,
                job: None,
                extra: serde_json::Map::new(),
            })
            .collect())
    }

    async fn diagnostics(&self, page: &dyn PageHandle) -> Result<Value, KuraError> {
        self.sync_jsonp(page).await?;
        let st = self.state.lock().await;
        Ok(json!({
            "platform": "job58",
            "city": st.expected_city,
            "cityId": st.expected_city_id,
            "recommendedCutoff": st.recommended_cutoff,
            "jsonpEvents": st.jsonp_events.len(),
            "imSessions": st.im_sessions.len(),
        }))
    }

    async fn cleanup(&self, _page: &dyn PageHandle) -> Result<(), KuraError> {
        Ok(())
    }
}

