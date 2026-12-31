//! 前程无忧 (51job) adapter: `list_bound = true`, CDN area lookup, filter clearing,
//! 6 dropdowns + 2 cascaders, `search-pc` `[sensorsdata]` binding, `platform`-only apply
//! (default resume dialog, closing attachment dialog without sending attachments),
//! optional HMAC IM greeting/reply (gracefully disabled when unconfigured), and inbox reader.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use url::{form_urlencoded, Url};

use crate::html::unescape_html;
use crate::job51_areas::{read_areas_script, resolve_area, start_area_fetch_script, AreaEntry};
use crate::job51_im::{
    card_job_id, im_configured, im_messages, missing_secrets_reason, valid_im_id, valid_numeric_id,
    ImTurn, Job51ImSecrets,
};

pub const JOBS_URL: &str = "https://we.51job.com/pc/search?searchType=2";
pub const LOGIN_URL: &str =
    "https://login.51job.com/login.php?lang=c&url=https%3A%2F%2Fwe.51job.com%2Fpc%2Fsearch";
pub const MESSAGE: &str = "[前程无忧在线简历投递；网页端不发送招呼正文]";
pub const MODE_ERROR: &str =
    "前程无忧请使用平台投递方式；投递后招呼由“投递成功后打招呼”开关控制";
pub const NO_CHAT: &str = "该前程无忧职位不支持在线沟通";
pub const NO_CONVERSATION: &str = "该前程无忧职位还没有已关联的会话，请在前程无忧查看；开启“投递成功后打招呼”并成功发送后可关联会话";
pub const APPLIED: &str = "已申请";
pub const UNCONFIRMED: &str = "；已点击投递，结果待核对，不会自动重投";

pub const CARD_SELECTOR: &str = ".joblist-item";
pub const SEARCH_HOST: &str = "we.51job.com";
pub const SEARCH_PATH: &str = "/pc/search";
pub const SEARCH_API: &str = "/api/job/search-pc";
pub const APPLY_HOST: &str = "cupid.51job.com";
pub const APPLY_API: &str = "/open/user-apply/open/user-apply/light-apply-job";
pub const CHECK_API: &str = "/open/user/apply-chat/check";
pub const MAX_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_ITEMS: usize = 250;

pub const CHALLENGE_SELECTOR: &str = concat!(
    r#"iframe[src*="captcha"], iframe[src*="verify"], iframe[src*="geetest"], .nc_wrapper, "#,
    r#"#nc_1_wrapper, .geetest_panel, .geetest_holder, [id^="aliyunCaptcha"]"#
);

pub const JOB51_UNSET: &[&str] = &["不限", "全部"];

/// `(kura_label, control_name, search_pc_param, options)`. `None` means a 1..=3 level cascader.
pub const JOB51_FILTER_SPECS: &[(&str, &str, &str, Option<&[&str]>)] = &[
    (
        "薪资待遇",
        "月薪范围",
        "salary",
        Some(&[
            "8千以下",
            "0.8-1万",
            "1-1.5万",
            "1.5-2万",
            "2-3万",
            "3-4万",
            "4-5万",
            "5万以上",
        ]),
    ),
    (
        "工作经验",
        "工作年限",
        "workYear",
        Some(&[
            "在校生/应届生",
            "1-3年",
            "3-5年",
            "5-10年",
            "10年以上",
            "无需经验",
        ]),
    ),
    (
        "学历要求",
        "学历要求",
        "degree",
        Some(&[
            "初中及以下",
            "高中/中技/中专",
            "大专",
            "本科",
            "硕士",
            "博士",
            "无学历要求",
        ]),
    ),
    (
        "公司规模",
        "公司规模",
        "companySize",
        Some(&[
            "少于50人",
            "50-150人",
            "150-500人",
            "500-1000人",
            "1000-5000人",
            "5000-10000人",
            "10000人以上",
        ]),
    ),
    ("求职类型", "工作类型", "jobType", Some(&["全职", "兼职", "实习"])),
    (
        "公司性质",
        "公司性质",
        "companyType",
        Some(&[
            "国企",
            "外资（欧美）",
            "外资（非欧美）",
            "已上市",
            "合资",
            "民营",
            "外企代表处",
            "政府机关",
            "事业单位",
            "非营利组织",
            "创业公司",
        ]),
    ),
    ("公司行业", "行业领域", "industry", None),
    ("职位类型", "工作职能", "function", None),
];

pub const SEARCH_PARAMS: &[&str] = &[
    "keyword",
    "searchType",
    "jobArea",
    "function",
    "industry",
    "salary",
    "workYear",
    "degree",
    "companyType",
    "companySize",
    "jobType",
    "issueDate",
    "sortType",
    "pageNum",
    "pageSize",
];

pub const TEXT_FIELD_LIMITS: &[(&str, usize)] = &[
    ("jobName", 250),
    ("fullCompanyName", 250),
    ("companyName", 250),
    ("provideSalaryString", 100),
    ("jobAreaString", 100),
    ("workYearString", 100),
    ("degreeString", 100),
    ("termStr", 50),
    ("companyTypeString", 100),
    ("companySizeString", 100),
    ("industryType1Str", 100),
    ("hrName", 100),
    ("hrPosition", 100),
    ("issueDateString", 50),
    ("jobDescribe", 20000),
];

static WHITESPACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+").expect("whitespace regex"));
static VTAB_ENTITY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)&#(?:x0*b|0*11);").expect("vtab entity regex"));
pub static GATE_TEXT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?m)^(?:安全验证|请完成安全验证|请完成验证|请拖动滑块.{0,40}|滑动验证.{0,40}|",
        r"访问过于频繁.{0,60}|操作过于频繁.{0,60}|.*今日.*投递.*上限.*|.*投递次数.*用完.*)$"
    ))
    .expect("gate text regex")
});

pub fn cascade_title(control_name: &str) -> Option<&'static str> {
    match control_name {
        "工作职能" => Some("选择职能"),
        "行业领域" => Some("选择行业"),
        _ => None,
    }
}

pub fn norm(value: &str) -> String {
    WHITESPACE_RE.replace_all(value, " ").trim().to_string()
}

/// `jobDescribe` arrives HTML-escaped (`&amp;`, `&nbsp;`, `&#xb;`).
pub fn plain_text(value: &str) -> String {
    let with_newlines = VTAB_ENTITY_RE.replace_all(value, "\n");
    unescape_html(&with_newlines).replace('\u{00a0}', " ")
}

pub fn filter_path(value: &str) -> Vec<String> {
    value
        .replace('＞', ">")
        .split('>')
        .map(|s| s.trim().to_string())
        .collect()
}

/// Validate 51job search & message constraints (`list_bound`, concrete city, `platform` mode, 6+2 filters).
pub fn validate_job51_conditions(
    city: &str,
    message_mode: &str,
    filters: &HashMap<String, String>,
) -> Result<(), String> {
    let city = city.trim();
    if city.is_empty() || city == "全国" {
        return Err("前程无忧需要选择具体城市（网站不支持“全国”搜索），请在任务工作台选择城市".to_string());
    }
    if message_mode != "platform" {
        return Err(format!("{MODE_ERROR}，自定义与 AI 招呼模式不可用，未开始任务"));
    }
    for (label, value) in filters {
        let trimmed = value.trim();
        if JOB51_UNSET.contains(&trimmed) {
            continue;
        }
        let Some(&(_, name, _, options)) =
            JOB51_FILTER_SPECS.iter().find(|(k, _, _, _)| *k == label)
        else {
            return Err(format!("前程无忧暂不支持筛选：{label}"));
        };
        match options {
            None => {
                let path = filter_path(trimmed);
                if path.is_empty() || path.len() > 3 || path.iter().any(|p| p.is_empty()) {
                    return Err(format!("前程无忧{name}请按“大类 > 子类”填写网页上的选项文字"));
                }
            }
            Some(allowed) => {
                if !allowed.contains(&trimmed) {
                    return Err(format!(
                        "前程无忧{name}没有“{trimmed}”选项，可选：{}",
                        allowed.join("、")
                    ));
                }
            }
        }
    }
    Ok(())
}

pub fn build_search_url(keyword: &str, area_code: &str) -> String {
    let mut url = Url::parse("https://we.51job.com/pc/search").expect("static URL");
    url.query_pairs_mut()
        .append_pair("keyword", keyword)
        .append_pair("searchType", "2")
        .append_pair("jobArea", area_code);
    url.to_string()
}

pub fn is_search_page(url: &str) -> bool {
    let Ok(parts) = Url::parse(url) else {
        return false;
    };
    parts.scheme() == "https"
        && parts.host_str() == Some(SEARCH_HOST)
        && parts.port().is_none()
        && parts.path().trim_end_matches('/') == SEARCH_PATH
}

pub fn endpoint(url: &str) -> Option<&'static str> {
    let parts = Url::parse(url).ok()?;
    if parts.scheme() != "https" || parts.port().is_some() || !parts.username().is_empty() || parts.password().is_some() {
        return None;
    }
    match (parts.host_str()?, parts.path()) {
        (SEARCH_HOST, SEARCH_API) => Some("search"),
        (APPLY_HOST, APPLY_API) => Some("apply"),
        (APPLY_HOST, CHECK_API) => Some("check"),
        _ => None,
    }
}

pub fn clean_job_href(raw: Option<&str>) -> String {
    let Some(raw) = raw.filter(|s| !s.is_empty()) else {
        return String::new();
    };
    let Ok(parts) = Url::parse(raw) else {
        return "invalid:".to_string();
    };
    if !matches!(parts.scheme(), "http" | "https")
        || parts.host_str() != Some("jobs.51job.com")
        || parts.port().is_some()
        || !parts.username().is_empty()
        || parts.password().is_some()
    {
        return "invalid:".to_string();
    }
    format!("https://jobs.51job.com{}", parts.path())
}

pub fn search_params(url: &str) -> HashMap<String, String> {
    let Ok(parts) = Url::parse(url) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    if let Some(query) = parts.query() {
        for (k, v) in form_urlencoded::parse(query.as_bytes()) {
            if SEARCH_PARAMS.contains(&k.as_ref()) {
                out.insert(k.into_owned(), v.into_owned());
            }
        }
    }
    out
}

pub fn numeric_id(value: Option<&Value>) -> String {
    match value {
        Some(Value::Number(n)) if n.as_u64().is_some_and(|v| v > 0) => n.to_string(),
        Some(Value::String(s)) if valid_numeric_id(s) => s.clone(),
        _ => String::new(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchPcItem {
    #[serde(rename = "jobId")]
    pub job_id: String,
    #[serde(rename = "jobHref")]
    pub job_href: String,
    #[serde(rename = "jobName")]
    pub job_name: String,
    #[serde(rename = "fullCompanyName")]
    pub full_company_name: String,
    #[serde(rename = "companyName")]
    pub company_name: String,
    #[serde(rename = "provideSalaryString")]
    pub provide_salary_string: String,
    #[serde(rename = "jobAreaString")]
    pub job_area_string: String,
    #[serde(rename = "workYearString")]
    pub work_year_string: String,
    #[serde(rename = "degreeString")]
    pub degree_string: String,
    #[serde(rename = "termStr")]
    pub term_str: String,
    #[serde(rename = "companyTypeString")]
    pub company_type_string: String,
    #[serde(rename = "companySizeString")]
    pub company_size_string: String,
    #[serde(rename = "industryType1Str")]
    pub industry_type1_str: String,
    #[serde(rename = "hrName")]
    pub hr_name: String,
    #[serde(rename = "hrPosition")]
    pub hr_position: String,
    #[serde(rename = "issueDateString")]
    pub issue_date_string: String,
    #[serde(rename = "jobDescribe")]
    pub job_describe: String,
    #[serde(rename = "jobTags")]
    pub job_tags: Vec<String>,
    #[serde(rename = "isApply")]
    pub is_apply: bool,
    #[serde(rename = "isExpire")]
    pub is_expire: bool,
    #[serde(rename = "hrUid")]
    pub hr_uid: String,
    #[serde(rename = "ctmId")]
    pub ctm_id: String,
    #[serde(rename = "isAllowChat")]
    pub is_allow_chat: bool,
    #[serde(rename = "allowChatOnline")]
    pub allow_chat_online: bool,
}

fn clip_str_field(obj: &Map<String, Value>, key: &str) -> String {
    let limit = TEXT_FIELD_LIMITS
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, l)| *l)
        .unwrap_or(200);
    obj.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.chars().take(limit).collect())
        .unwrap_or_default()
}

pub fn public_item(item: &Value) -> Option<SearchPcItem> {
    let obj = item.as_object()?;
    let job_id = numeric_id(obj.get("jobId"));
    if job_id.is_empty() {
        return None;
    }
    let job_tags = obj
        .get("jobTags")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .take(50)
                .filter_map(|t| t.as_str().map(|s| s.chars().take(50).collect()))
                .collect()
        })
        .unwrap_or_default();

    Some(SearchPcItem {
        job_id,
        job_href: clean_job_href(obj.get("jobHref").and_then(|v| v.as_str())),
        job_name: clip_str_field(obj, "jobName"),
        full_company_name: clip_str_field(obj, "fullCompanyName"),
        company_name: clip_str_field(obj, "companyName"),
        provide_salary_string: clip_str_field(obj, "provideSalaryString"),
        job_area_string: clip_str_field(obj, "jobAreaString"),
        work_year_string: clip_str_field(obj, "workYearString"),
        degree_string: clip_str_field(obj, "degreeString"),
        term_str: clip_str_field(obj, "termStr"),
        company_type_string: clip_str_field(obj, "companyTypeString"),
        company_size_string: clip_str_field(obj, "companySizeString"),
        industry_type1_str: clip_str_field(obj, "industryType1Str"),
        hr_name: clip_str_field(obj, "hrName"),
        hr_position: clip_str_field(obj, "hrPosition"),
        issue_date_string: clip_str_field(obj, "issueDateString"),
        job_describe: plain_text(&clip_str_field(obj, "jobDescribe")),
        job_tags,
        is_apply: obj.get("isApply").and_then(|v| v.as_bool()) == Some(true),
        is_expire: obj.get("isExpire").and_then(|v| v.as_bool()) == Some(true),
        hr_uid: numeric_id(obj.get("hrUid")),
        ctm_id: numeric_id(obj.get("ctmId")),
        is_allow_chat: obj.get("isAllowChat").and_then(|v| v.as_bool()) == Some(true),
        allow_chat_online: obj.get("allowChatOnline").and_then(|v| v.as_bool()) == Some(true),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchSnapshot {
    pub seq: usize,
    pub params: HashMap<String, String>,
    pub total: Option<i64>,
    pub items: Vec<SearchPcItem>,
}

pub fn search_snapshot(url: &str, payload: &Value, seq: usize) -> Option<SearchSnapshot> {
    let obj = payload.as_object()?;
    let status_ok = match obj.get("status") {
        Some(Value::String(s)) => s == "1",
        Some(Value::Number(n)) => n.to_string() == "1",
        _ => false,
    };
    if !status_ok {
        return None;
    }
    let job = obj.get("resultbody")?.get("job")?;
    let items_arr = job.get("items")?.as_array()?;
    if items_arr.len() > MAX_ITEMS {
        return None;
    }
    let mut rows = Vec::with_capacity(items_arr.len());
    for raw in items_arr {
        let item = public_item(raw)?;
        if item.job_name.is_empty() {
            return None;
        }
        rows.push(item);
    }
    let total = job
        .get("totalCount")
        .or_else(|| job.get("totalcount"))
        .and_then(|v| v.as_i64());
    Some(SearchSnapshot {
        seq,
        params: search_params(url),
        total,
        items: rows,
    })
}

pub fn apply_job_ids(body: &Value) -> Vec<String> {
    body.get("applyJobList")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|j| {
                    let v = j.get("jobId")?;
                    match v {
                        Value::String(s) if !s.is_empty() => Some(s.clone()),
                        Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplySuccessItem {
    #[serde(rename = "jobId")]
    pub job_id: String,
    #[serde(rename = "jobName")]
    pub job_name: String,
    #[serde(rename = "companyName")]
    pub company_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyOutcome {
    pub status: String,
    pub message: String,
    pub success: Vec<ApplySuccessItem>,
    pub failed: Vec<String>,
}

/// Extract only job identities from a `light-apply-job` response.
pub fn apply_outcome(payload: &Value) -> ApplyOutcome {
    let Some(obj) = payload.as_object() else {
        return ApplyOutcome {
            status: String::new(),
            message: String::new(),
            success: Vec::new(),
            failed: Vec::new(),
        };
    };
    let result = obj
        .get("resultbody")
        .and_then(|rb| rb.get("applyJobResult"))
        .and_then(|v| v.as_object());
    let success = result
        .and_then(|r| r.get("applySuccessJobList"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let id = numeric_id(item.get("jobId"));
                    if id.is_empty() {
                        return None;
                    }
                    Some(ApplySuccessItem {
                        job_id: id,
                        job_name: item
                            .get("jobName")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        company_name: item
                            .get("companyName")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let failed = result
        .and_then(|r| r.get("applyFailJobIdList"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| match v {
                    Value::String(s) if !s.is_empty() => Some(s.clone()),
                    Value::Number(n) => Some(n.to_string()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    let status = obj
        .get("status")
        .map(|v| match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        })
        .unwrap_or_default();
    let message = obj
        .get("message")
        .and_then(|v| v.as_str())
        .map(|s| s.chars().take(200).collect())
        .unwrap_or_default();
    ApplyOutcome {
        status,
        message,
        success,
        failed,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyEvent {
    pub seq: usize,
    #[serde(rename = "jobIds")]
    pub job_ids: Vec<String>,
    pub ok: bool,
    pub status: String,
    pub message: String,
    pub success: Vec<ApplySuccessItem>,
    pub failed: Vec<String>,
}

/// Evaluate captured `light-apply-job` events strictly after `mark` for a single job number.
pub fn resolve_apply_events(events: &[ApplyEvent], job_num: &str, mark: usize) -> Option<(&'static str, String)> {
    for entry in events {
        if entry.seq <= mark || !entry.job_ids.iter().any(|id| id == job_num) {
            continue;
        }
        let extra = if entry.job_ids.len() != 1 {
            format!("；网站同时提交了 {} 个职位，请到网站核对", entry.job_ids.len())
        } else {
            String::new()
        };
        if entry.success.iter().any(|s| s.job_id == job_num) {
            return Some(("sent", extra));
        }
        if entry.ok && entry.failed.iter().any(|id| id == job_num) {
            return Some(("failed", format!("失败清单包含该职位{extra}")));
        }
        if entry.ok && entry.status != "1" {
            let msg = if entry.message.is_empty() {
                format!("状态 {}", entry.status)
            } else {
                entry.message.clone()
            };
            return Some(("failed", format!("{msg}{extra}")));
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardState {
    pub token: String,
    #[serde(rename = "jobId")]
    pub job_id: String,
    pub identity_error: String,
    #[serde(rename = "sensorTitle", default)]
    pub sensor_title: String,
    #[serde(rename = "pageNum", default)]
    pub page_num: String,
    pub title: String,
    pub company: String,
    #[serde(default)]
    pub salary: String,
    #[serde(default)]
    pub location: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub apply: String,
    #[serde(rename = "applyCount", default)]
    pub apply_count: usize,
    #[serde(rename = "applyDisabled", default)]
    pub apply_disabled: bool,
    #[serde(default)]
    pub signature: String,
    #[serde(default)]
    pub item: Option<SearchPcItem>,
}

/// Bind each visible DOM card to its unique `search-pc` item via `[sensorsdata]` `jobId`,
/// title, company, and pageNum. Any mismatch leaves `item = None` with `identity_error`.
pub fn bind_cards(rows: &mut [CardState], snapshot: Option<&SearchSnapshot>) {
    let mut by_id: HashMap<&str, Vec<&SearchPcItem>> = HashMap::new();
    let page = snapshot
        .and_then(|s| s.params.get("pageNum"))
        .map(|s| s.as_str())
        .unwrap_or("");
    if let Some(snap) = snapshot {
        for item in &snap.items {
            by_id.entry(item.job_id.as_str()).or_default().push(item);
        }
    }
    let mut counts: HashMap<String, usize> = HashMap::new();
    for row in rows.iter() {
        if !row.job_id.is_empty() {
            *counts.entry(row.job_id.clone()).or_insert(0) += 1;
        }
    }

    for row in rows.iter_mut() {
        row.item = None;
        if !row.identity_error.is_empty() {
            continue;
        }
        let Some(_snap) = snapshot else {
            row.identity_error = "尚未取得本页的前程无忧列表接口数据，无法核对职位身份".to_string();
            continue;
        };
        if counts.get(&row.job_id).copied().unwrap_or(0) != 1 {
            row.identity_error = "同一职位编号出现在多张卡片上".to_string();
            continue;
        }
        let Some(matches) = by_id.get(row.job_id.as_str()) else {
            row.identity_error = "列表接口中没有唯一对应的职位编号".to_string();
            continue;
        };
        if matches.len() != 1 {
            row.identity_error = "列表接口中没有唯一对应的职位编号".to_string();
            continue;
        }
        let item = matches[0];
        let full_co = norm(&item.full_company_name);
        let short_co = norm(&item.company_name);
        if row.title.is_empty() || norm(&item.job_name) != row.title {
            row.identity_error = "卡片职位名称与列表接口不一致".to_string();
        } else if !row.sensor_title.is_empty() && row.sensor_title != row.title {
            row.identity_error = "卡片标识中的职位名称与可见名称不一致".to_string();
        } else if row.company.is_empty() || (row.company != full_co && row.company != short_co) {
            row.identity_error = "卡片公司与列表接口不一致".to_string();
        } else if !row.page_num.is_empty() && !page.is_empty() && row.page_num != page {
            row.identity_error = "卡片与列表接口的页码不一致".to_string();
        } else {
            row.item = Some(item.clone());
        }
    }
}

/// Evaluate the outcome of post-click dialog handling.
/// Attachments are NEVER sent — if an attachment dialog appears, it is closed safely without submitting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogReaction {
    ConfirmDefaultResume,
    CloseAttachmentWithoutSending,
    CloseSuccessPopup,
    StopBlocked(String),
    StopIncompleteResume(String),
    Ignore,
}

pub fn classify_dialog(kind: &str, text: &str) -> DialogReaction {
    match kind {
        "resume" => DialogReaction::ConfirmDefaultResume,
        "attachment" => DialogReaction::CloseAttachmentWithoutSending,
        "success" => DialogReaction::CloseSuccessPopup,
        "block" => DialogReaction::StopBlocked(format!(
            "前程无忧投递受阻，已停止任务：{}",
            if text.is_empty() { "限制提示" } else { text }
        )),
        "hint" => DialogReaction::StopIncompleteResume(format!(
            "前程无忧提示在线简历需要处理：{}；请先到前程无忧完善在线简历，Kura 未点击“去完善”",
            if text.is_empty() { "简历不完整" } else { text }
        )),
        _ => DialogReaction::Ignore,
    }
}

/// Check whether optional 51job IM greeting is available without failing resume delivery.
pub fn im_greeting_availability() -> Result<(), String> {
    if im_configured() {
        Ok(())
    } else {
        Err(missing_secrets_reason().to_string())
    }
}

pub fn load_optional_im_secrets() -> Option<Job51ImSecrets> {
    Job51ImSecrets::load_from_env()
}

pub fn condition_problem(
    params: &HashMap<String, String>,
    search_keyword: &str,
    area_code: &str,
    area_name: &str,
    filter_codes: &HashMap<String, String>,
    strict: bool,
) -> Option<String> {
    if params.get("keyword").map(|s| s.as_str()) != Some(search_keyword) {
        return Some("前程无忧搜索关键词与本次任务不一致".to_string());
    }
    if params.get("jobArea").map(|s| s.as_str()) != Some(area_code) {
        return Some(format!("前程无忧搜索城市不是“{area_name}”"));
    }
    if !strict {
        return None;
    }
    for &(_, name, param, _) in JOB51_FILTER_SPECS {
        let actual = params.get(param).map(|s| s.as_str()).unwrap_or("");
        if let Some(expected) = filter_codes.get(param) {
            if actual != expected {
                return Some(format!("前程无忧{name}筛选已变化"));
            }
        } else if !actual.is_empty() {
            return Some(format!("前程无忧出现了未设置的{name}筛选"));
        }
    }
    None
}

// ----- Inbox Reader (drops custom type "8" status notices) -----

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job51InboxItem {
    pub token: String,
    pub signature: String,
    pub job_id: String,
    pub name: String,
    pub turns: Vec<ImTurn>,
}

/// Process raw Tencent IM conversations for 51job, dropping status notices (`type == "8"`)
/// and only keeping conversations whose last non-notice turn is from the HR (`user`).
pub fn filter_inbox_conversations(
    conversations: &[Value],
    known_contacts: &HashMap<String, String>, // peer -> job_id ("job51:...")
    delivered_job_ids: &HashSet<String>,
) -> Vec<Job51InboxItem> {
    let mut out = Vec::new();
    for conv in conversations {
        let Some(peer) = conv.get("peer").and_then(|v| v.as_str()).filter(|p| valid_im_id(p)) else {
            continue;
        };
        let raw_msgs = conv
            .get("messages")
            .and_then(|v| v.as_array())
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        let turns = im_messages(raw_msgs);
        let Some(last) = turns.last() else {
            continue;
        };
        if last.role != "user" {
            continue;
        }
        let job_id = if let Some(known) = known_contacts.get(peer) {
            known.clone()
        } else {
            let cid = card_job_id(raw_msgs);
            if cid.is_empty() {
                continue;
            }
            let full = format!("job51:{cid}");
            if !delivered_job_ids.contains(&full) {
                continue;
            }
            full
        };
        let sig = hex::encode(Sha256::digest(
            format!("{}|{}", last.id, last.content).as_bytes(),
        ));
        let nick = conv
            .get("nick")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("HR")
            .to_string();
        out.push(Job51InboxItem {
            token: peer.to_string(),
            signature: sig,
            job_id,
            name: nick,
            turns,
        });
    }
    out
}

/// Area resolver helper re-exports for browser execution.
pub fn area_fetch_script() -> String {
    format!("({})(document.body)", start_area_fetch_script())
}

pub fn area_read_script(city: &str) -> String {
    format!("({})(document.body)", read_areas_script(city))
}

pub fn resolve_area_entries(entries: &[AreaEntry], city: &str) -> Result<(String, String), String> {
    resolve_area(entries, city).map_err(|e| e.to_string())
}

// ----- DOM / Element UI JS scripts -----

pub const DIALOGS_JS: &str = r#"
const visible = n => !!(n && n.getClientRects().length && getComputedStyle(n).visibility !== 'hidden'
  && getComputedStyle(n).display !== 'none');
const norm = v => String(v ?? '').replace(/\s+/g, ' ').trim();
const matches = (w, selector) => w.matches(selector) || !!w.querySelector(':scope > .el-dialog')?.matches(selector);
const dialogKind = w => {
  const text = norm(w.innerText);
  if (matches(w, '.success-popup')) return 'success';
  if (matches(w, '.apply-component-resume-dialog') || text.includes('请选择需要投递的简历')) return 'resume';
  if (matches(w, '.attachment_resume_dialog, [class*="attachment_resume"]') || text.includes('同步发送的附件简历')) return 'attachment';
  if (matches(w, '.apply_block_dialog, [class*="apply_block"]')) return 'block';
  if (matches(w, '.apply-component-hint-dialog')) return 'hint';
  if (matches(w, '.jbs_cascader_dialog')) return 'filter';
  return 'other';
};
const shownDialogs = () => [...document.querySelectorAll('.el-dialog__wrapper')]
  .filter(w => visible(w) && visible(w.querySelector('.el-dialog')));
"#;

pub fn gate_state_script() -> String {
    let challenge = serde_json::to_string(CHALLENGE_SELECTOR).expect("challenge JSON");
    format!(
        "(() => {{\n{DIALOGS_JS}\nconst body = document.body;\nconst challenge = [...document.querySelectorAll({challenge})].some(visible);\nreturn {{challenge, text: (body?.innerText || '').slice(0, 50000), dialogs: shownDialogs().map(w => ({{kind: dialogKind(w), text: norm(w.innerText).slice(0, 300)}})), toasts: [...document.querySelectorAll('.el-message, .el-notification, .el-message-box__wrapper')].filter(visible).map(n => norm(n.innerText).slice(0, 200)).filter(Boolean)}};\n}})()"
    )
}

pub const FILTER_STATE_SCRIPT: &str = r#"(() => {
  const visible = n => !!(n && n.getClientRects().length && getComputedStyle(n).visibility !== 'hidden');
  const norm = v => String(v ?? '').replace(/\s+/g, ' ').trim();
  const count = text => { const m = /·\s*(\d+)/.exec(text || ''); return m ? Number(m[1]) : 0; };
  const label = w => {
    const node = w.querySelector('.fixed-text');
    if (!node) return '';
    const copy = node.cloneNode(true);
    copy.querySelectorAll('.u-num').forEach(n => n.remove());
    return norm(copy.textContent);
  };
  const selects = [...document.querySelectorAll('.otab .custom-select-wrapper')].filter(visible).map(w => ({
    name: label(w), count: count(w.querySelector('.u-num')?.textContent),
    open: visible(w.querySelector('.custom-select-dropdown-wrapper')),
    selected: [...w.querySelectorAll('.custom-option.selected')].map(n => norm(n.textContent)),
    token: w.getAttribute('data-kura-job51-filter') || '',
  }));
  const ops = [...document.querySelectorAll('.otab .op')].filter(visible).map(o => {
    const text = norm(o.querySelector('.at')?.textContent || o.textContent);
    return {name: norm(text.split('·')[0]), text, count: count(text)};
  });
  return {selects, ops};
})()"#;

pub const CARD_STATE_SCRIPT: &str = r#"(() => {
  const nodes = [...document.querySelectorAll('.joblist-item')];
  const visible = n => !!(n.getClientRects().length && getComputedStyle(n).visibility !== 'hidden');
  const norm = v => String(v ?? '').replace(/\s+/g, ' ').trim();
  return nodes.filter(card => visible(card) && !card.parentElement?.closest('.joblist-item')).map(card => {
    const token = card.getAttribute('data-kura-job51-card') || crypto.randomUUID();
    card.setAttribute('data-kura-job51-card', token);
    const owned = selector => [...card.querySelectorAll(selector)].filter(n => n.closest('.joblist-item') === card);
    const read = (selector, attribute) => {
      const node = owned(selector)[0];
      return node ? norm((attribute && node.getAttribute(attribute)) || node.innerText) : '';
    };
    let sensors = {}, identity_error = '';
    const holders = owned('[sensorsdata]');
    if (holders.length !== 1) identity_error = '卡片缺少唯一的职位标识';
    else {
      try { sensors = JSON.parse(holders[0].getAttribute('sensorsdata') || '{}') || {}; }
      catch { identity_error = '卡片职位标识无法解析'; }
    }
    const raw = sensors.jobId;
    const jobId = typeof raw === 'string' || typeof raw === 'number' ? String(raw) : '';
    if (!identity_error && !/^[0-9]{1,20}$/.test(jobId)) identity_error = '卡片职位编号无效';
    const buttons = owned('.btn.apply');
    const button = buttons.length === 1 ? buttons[0] : null;
    return {
      token, jobId, identity_error,
      sensorTitle: norm(sensors.jobTitle),
      pageNum: sensors.pageNum == null ? '' : String(sensors.pageNum),
      title: read('.jname', 'title'), company: read('.cname', 'title'),
      salary: read('.sal'), location: read('.area'),
      tags: owned('.tags .tag').map(n => norm(n.innerText)).filter(Boolean),
      apply: button ? norm(button.innerText) : '', applyCount: buttons.length,
      applyDisabled: !!button && (button.disabled || button.getAttribute('aria-disabled') === 'true'),
      signature: norm(card.innerText),
    };
  });
})()"#;

pub const PAGER_STATE_SCRIPT: &str = r#"(() => {
  const visible = n => !!(n && n.getClientRects().length && getComputedStyle(n).visibility !== 'hidden');
  const norm = v => String(v ?? '').replace(/\s+/g, ' ').trim();
  const roots = [...document.querySelectorAll('.el-pagination')].filter(visible);
  if (roots.length !== 1) return {count: roots.length, active: '', next: false};
  const active = [...roots[0].querySelectorAll('.el-pager li.active')].filter(visible).map(n => norm(n.textContent));
  const next = roots[0].querySelector('.btn-next');
  return {count: 1, active: active.length === 1 ? active[0] : '',
    next: !!next && visible(next) && !next.disabled && !next.classList.contains('disabled')
      && next.getAttribute('aria-disabled') !== 'true'};
})()"#;

pub fn mark_script(spec: &Value) -> String {
    let spec_json = serde_json::to_string(spec).expect("mark spec JSON");
    format!(
        r#"(() => {{
  const visible = n => !!(n && n.getClientRects().length && getComputedStyle(n).visibility !== 'hidden');
  const norm = v => String(v ?? '').replace(/\s+/g, ' ').trim();
  const spec = {spec_json};
  const text = n => {{
    const node = spec.label ? n.querySelector(spec.label) : n;
    if (!node) return '';
    const copy = node.cloneNode(true);
    copy.querySelectorAll('.u-num').forEach(e => e.remove());
    return norm(copy.textContent).split('·')[0].trim();
  }};
  const scope = spec.scope ? document.querySelector(spec.scope) : document;
  let nodes = scope ? [...scope.querySelectorAll(spec.selector)] : [];
  if (spec.level !== undefined) {{
    const menus = scope ? [...scope.querySelectorAll('.cascader_panel_menu')].filter(visible) : [];
    nodes = menus[spec.level] ? [...menus[spec.level].querySelectorAll(spec.selector)] : [];
  }}
  const shape = v => spec.compact ? v.replace(/\s/g, '') : v;
  const found = nodes.filter(n => visible(n) && shape(text(n)) === shape(norm(spec.text)));
  if (found.length !== 1) return {{count: found.length}};
  const token = crypto.randomUUID();
  found[0].setAttribute(spec.attribute, token);
  return {{count: 1, token}};
}})()"#
    )
}

pub fn mark_dialog_script(kind: &str, title: &str) -> String {
    let k = serde_json::to_string(kind).expect("kind JSON");
    let t = serde_json::to_string(title).expect("title JSON");
    format!(
        "(() => {{\n{DIALOGS_JS}\nconst kind = {k}, title = {t};\nconst found = shownDialogs().filter(w => dialogKind(w) === kind && (!title || norm(w.querySelector('.jbs_cascader_dialog_title')?.textContent) === title));\nif (found.length !== 1) return {{count: found.length}};\nconst token = crypto.randomUUID();\nfound[0].setAttribute('data-kura-job51-dialog', token);\nreturn {{count: 1, token}};\n}})()"
    )
}

pub fn arm_apply_script(card_token: &str, expected: &Value) -> String {
    let exp = serde_json::to_string(expected).expect("expected JSON");
    let sel = serde_json::to_string(&format!("[data-kura-job51-card=\"{card_token}\"] .btn.apply"))
        .expect("selector JSON");
    format!(
        "(() => {{\n{DIALOGS_JS}\nconst e = document.querySelector({sel});\nif (!e) return false;\nconst expected = {exp};\nconst card = e.closest('.joblist-item');\nconst read = (selector) => {{ const node = card?.querySelector(selector); return node ? norm(node.getAttribute('title') || node.innerText) : ''; }};\nconst identity = () => {{ try {{ return String(JSON.parse(card.querySelector('[sensorsdata]').getAttribute('sensorsdata')).jobId); }} catch {{ return ''; }} }};\ne[Symbol.for('deliverdesk.actionGuard')] = () => !!card && card.isConnected && e.closest('.joblist-item') === card && card.getAttribute('data-kura-job51-card') === expected.token && identity() === expected.jobId && read('.jname') === expected.title && expected.companies.includes(read('.cname')) && norm(e.innerText) === '投递' && !e.disabled && shownDialogs().length === 0;\ne.addEventListener('click', event => {{ if (!e[Symbol.for('deliverdesk.actionGuard')]()) {{ event.preventDefault(); event.stopImmediatePropagation(); }} }}, {{capture: true, once: true}});\nreturn true;\n}})()"
    )
}

pub fn arm_resume_script(dialog_token: &str) -> String {
    let sel = serde_json::to_string(&format!("[data-kura-job51-dialog=\"{dialog_token}\"]"))
        .expect("selector JSON");
    format!(
        "(() => {{\n{DIALOGS_JS}\nconst w = document.querySelector({sel});\nif (!w) return {{ok: false, reason: '简历选择窗口已消失'}};\nconst body = w.querySelector('.el-dialog__body');\nconst chosen = n => /(^|\\s)(is-checked|is-active|active|selected|checked)(\\s|$)/.test(n.className || '') || n.getAttribute('aria-checked') === 'true' || n.checked === true;\nconst candidates = body ? [...body.querySelectorAll('.el-radio, [role=\"radio\"], input[type=\"radio\"], [class*=\"resume-item\"], [class*=\"resumeItem\"], [class*=\"resume_item\"]')] : [];\nconst top = list => list.filter(n => !list.some(other => other !== n && other.contains(n)));\nconst items = top(candidates);\nconst selected = top(candidates.filter(chosen));\nif (selected.length !== 1) return {{ok: false, reason: '未识别到唯一选中的简历'}};\nlet row = selected[0];\nwhile (row.parentElement && row.parentElement !== body && !items.some(item => !item.contains(selected[0]) && row.parentElement.contains(item))) row = row.parentElement;\nif (items.length !== 1 && !norm(row.innerText).includes('默认')) return {{ok: false, reason: '选中的简历不是网站标记的默认简历'}};\nconst buttons = [...w.querySelectorAll('.el-dialog__footer a, .el-dialog__footer button')].filter(n => visible(n) && norm(n.innerText) === '立即申请');\nif (buttons.length !== 1) return {{ok: false, reason: '没有唯一的“立即申请”按钮'}};\nconst marked = selected[0], button = buttons[0], token = crypto.randomUUID();\nbutton.setAttribute('data-kura-job51-resume', token);\nbutton[Symbol.for('deliverdesk.actionGuard')] = () => w.isConnected && visible(w) && dialogKind(w) === 'resume' && marked.isConnected && chosen(marked) && top(candidates.filter(n => n.isConnected && chosen(n))).length === 1;\nbutton.addEventListener('click', event => {{ if (!button[Symbol.for('deliverdesk.actionGuard')]()) {{ event.preventDefault(); event.stopImmediatePropagation(); }} }}, {{capture: true, once: true}});\nreturn {{ok: true, token}};\n}})()"
    )
}

pub fn arm_close_script(dialog_token: &str, kind: &str) -> String {
    let sel = serde_json::to_string(&format!("[data-kura-job51-dialog=\"{dialog_token}\"]"))
        .expect("selector JSON");
    let k = serde_json::to_string(kind).expect("kind JSON");
    format!(
        "(() => {{\n{DIALOGS_JS}\nconst w = document.querySelector({sel});\nconst kind = {k};\nif (!w) return '';\nconst selector = kind === 'success' ? '.close-button' : '.el-dialog__headerbtn';\nconst buttons = [...w.querySelectorAll(selector)].filter(visible);\nif (dialogKind(w) !== kind || buttons.length !== 1) return '';\nconst button = buttons[0], token = crypto.randomUUID();\nbutton.setAttribute('data-kura-job51-close', token);\nbutton[Symbol.for('deliverdesk.actionGuard')] = () => w.isConnected && visible(w) && dialogKind(w) === kind;\nreturn token;\n}})()"
    )
}

pub fn login_state_script(profile_selector: &str) -> String {
    let sel = serde_json::to_string(profile_selector).expect("selector JSON");
    let ch = serde_json::to_string(CHALLENGE_SELECTOR).expect("challenge JSON");
    format!(
        r#"(() => {{
  const visible = n => !!(n && n.getClientRects().length && getComputedStyle(n).visibility !== 'hidden' && getComputedStyle(n).display !== 'none');
  if (location.protocol !== 'https:' || location.host !== 'we.51job.com') return false;
  if ([...document.querySelectorAll({ch})].some(visible)) return false;
  for (const item of document.querySelectorAll({sel})) {{
    if (!visible(item)) continue;
    const name = (item.innerText || '').trim();
    if (name && !/^(?:登录|注册)(?:\s*[/／|]\s*(?:登录|注册))?$/.test(name)) return true;
  }}
  return false;
}})()"#
    )
}

pub fn select_state_script(filter_token: &str) -> String {
    let sel = serde_json::to_string(&format!("[data-kura-job51-filter=\"{filter_token}\"]"))
        .expect("selector JSON");
    format!(
        r#"(() => {{
  const w = document.querySelector({sel});
  if (!w) return {{count: 0, open: false, selected: []}};
  const visible = n => !!(n && n.getClientRects().length && getComputedStyle(n).visibility !== 'hidden');
  const norm = v => String(v ?? '').replace(/\s+/g, ' ').trim();
  const m = /·\s*(\d+)/.exec(w.querySelector('.u-num')?.textContent || '');
  return {{count: m ? Number(m[1]) : 0, open: visible(w.querySelector('.custom-select-dropdown-wrapper')),
    selected: [...w.querySelectorAll('.custom-option.selected')].map(n => norm(n.textContent))}};
}})()"#
    )
}

pub fn cascade_state_script(dialog_token: &str) -> String {
    let sel = serde_json::to_string(&format!("[data-kura-job51-dialog=\"{dialog_token}\"]"))
        .expect("selector JSON");
    format!(
        r#"(() => {{
  const nodes = [...document.querySelectorAll({sel})];
  const visible = n => !!(n && n.getClientRects().length && getComputedStyle(n).visibility !== 'hidden' && getComputedStyle(n).display !== 'none');
  const norm = v => String(v ?? '').replace(/\s+/g, ' ').trim();
  if (nodes.length !== 1) return {{open: false, count: 0, tags: []}};
  const w = nodes[0];
  return {{open: visible(w) && visible(w.querySelector('.el-dialog')),
    count: Number(norm(w.querySelector('.count_checked')?.textContent) || 0),
    tags: [...w.querySelectorAll('.selected_list_wrapper_tag .el-tag')].filter(visible).map(n => norm(n.textContent))}};
}})()"#
    )
}

/// Pure helper returning `json!` metadata fields preserved on `Job.extra` for optional IM greeting.
pub fn chat_extra_from_item(item: &SearchPcItem) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("hrUid".to_string(), Value::String(item.hr_uid.clone()));
    map.insert("ctmId".to_string(), Value::String(item.ctm_id.clone()));
    map.insert("isAllowChat".to_string(), Value::Bool(item.is_allow_chat));
    map.insert(
        "allowChatOnline".to_string(),
        Value::Bool(item.allow_chat_online),
    );
    map
}

/// Build the `approved_jobs` payload for `verify_approved_job`.
pub fn approved_payload(row: &CardState, item: &SearchPcItem) -> Value {
    let full = norm(&item.full_company_name);
    let company = if !full.is_empty() {
        full
    } else {
        norm(&item.company_name)
    };
    json!({
        "job_id": format!("job51:{}", row.job_id),
        "platform": "job51",
        "url": item.job_href,
        "title": row.title,
        "company": company,
        "description": item.job_describe,
    })
}

/// Check if an error message corresponds to a known 51job block/captcha gate.
pub fn match_gate_text(text: &str) -> Option<String> {
    GATE_TEXT_RE.find(text).map(|m| m.as_str().chars().take(100).collect())
}

// ----- PlatformAdapter Implementation -----

use std::sync::Arc;

use async_trait::async_trait;
use kura_types::{
    BrowserDriver, CaptureEvent, Config, ConversationData, ChatMessage, InboxEntry, Job,
    KuraError, MessageMode, PageHandle, Platform, PlatformAdapter, SendResult, SendStatus,
};
use tokio::sync::Mutex;

pub const CAPTURE_CHANNEL: &str = "job51";

#[derive(Default)]
struct Job51Runtime {
    search_keyword: String,
    area_code: String,
    area_name: String,
    area_cache: HashMap<String, (String, String)>,
    filter_codes: HashMap<String, String>,
    filter_values: HashMap<String, (String, String)>,
    latest_snapshot: Option<SearchSnapshot>,
    applies: Vec<ApplyEvent>,
    seq: usize,
}

/// 前程无忧 (51job) adapter implementing `PlatformAdapter` (`is_list_bound = true`).
pub struct Job51Adapter {
    driver: Option<Arc<dyn BrowserDriver>>,
    im_secrets: Option<Job51ImSecrets>,
    state: Mutex<Job51Runtime>,
}

impl Default for Job51Adapter {
    fn default() -> Self {
        Self::new(None)
    }
}

impl Job51Adapter {
    pub fn new(driver: Option<Arc<dyn BrowserDriver>>) -> Self {
        Self {
            driver,
            im_secrets: load_optional_im_secrets(),
            state: Mutex::new(Job51Runtime::default()),
        }
    }

    pub fn with_im_secrets(mut self, secrets: Option<Job51ImSecrets>) -> Self {
        self.im_secrets = secrets;
        self
    }

    pub fn has_im_secrets(&self) -> bool {
        self.im_secrets.as_ref().is_some_and(|s| s.is_valid())
    }

    /// Check optional IM secrets for a given config override or env. Never fails resume apply.
    pub fn resolve_im_secrets(&self, config: &Config) -> Option<Job51ImSecrets> {
        if let Some(ref s) = self.im_secrets {
            if s.is_valid() {
                return Some(s.clone());
            }
        }
        if let Some(path) = config.job51_im_secret_path.as_deref() {
            let trimmed = path.trim();
            if !trimmed.is_empty() {
                if let Some(loaded) = Job51ImSecrets::load_from_file(std::path::Path::new(trimmed)) {
                    return Some(loaded);
                }
            }
        }
        Job51ImSecrets::load_from_env()
    }

    async fn sync_captures(&self, page: &dyn PageHandle) -> Result<(), KuraError> {
        let after = { self.state.lock().await.seq as u64 };
        let events: Vec<CaptureEvent> = page.read_capture(CAPTURE_CHANNEL, after).await?;
        let mut st = self.state.lock().await;
        for ev in events {
            let seq = ev.seq as usize;
            if seq > st.seq {
                st.seq = seq;
            }
            match ev.kind.as_str() {
                "search" if ev.payload.get("unchanged") == Some(&Value::Bool(true)) => {}
                "search" if ev.payload.get("items").is_some() => {
                    // The native capture hub already normalizes the site response.
                    let snapshot: SearchSnapshot = serde_json::from_value(ev.payload)
                        .map_err(|_| KuraError::LayoutChanged("前程无忧列表快照格式不正确".into()))?;
                    if snapshot.seq == seq && snapshot.items.len() <= MAX_ITEMS {
                        st.latest_snapshot = Some(snapshot);
                    }
                }
                "apply_results" => {
                    if let Some(applies) = ev.payload.get("applies").and_then(Value::as_array) {
                        for item in applies {
                            let apply: ApplyEvent = serde_json::from_value(item.clone())
                                .map_err(|_| KuraError::LayoutChanged("前程无忧投递回执格式不正确".into()))?;
                            if apply.seq > after as usize && !st.applies.iter().any(|a| a.seq == apply.seq) {
                                st.applies.push(apply);
                            }
                        }
                        let excess = st.applies.len().saturating_sub(20);
                        st.applies.drain(..excess);
                    }
                }
                "search" => {
                    let url = ev
                        .payload
                        .get("url")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let body = ev.payload.get("body").unwrap_or(&ev.payload);
                    if let Some(snap) = search_snapshot(url, body, seq) {
                        st.latest_snapshot = Some(snap);
                    }
                }
                "apply" => {
                    let job_ids = ev
                        .payload
                        .get("jobIds")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                                .collect()
                        })
                        .unwrap_or_default();
                    let ok = ev
                        .payload
                        .get("ok")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let parsed = apply_outcome(ev.payload.get("body").unwrap_or(&ev.payload));
                    st.applies.push(ApplyEvent {
                        seq,
                        job_ids,
                        ok,
                        status: parsed.status,
                        message: parsed.message,
                        success: parsed.success,
                        failed: parsed.failed,
                    });
                    if st.applies.len() > 20 {
                        let drop_n = st.applies.len() - 20;
                        st.applies.drain(0..drop_n);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    async fn gate(&self, page: &dyn PageHandle, allow_login: bool) -> Result<Value, KuraError> {
        if page.is_closed().await {
            return Err(KuraError::NeedsAttention(
                "前程无忧页面已关闭，请打开求职浏览器".into(),
            ));
        }
        let url_str = page.url().await?;
        let host = Url::parse(&url_str)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.to_string()))
            .unwrap_or_default();
        if !host.is_empty() && host != "51job.com" && !host.ends_with(".51job.com") {
            return Err(KuraError::NeedsAttention(
                "页面已离开前程无忧，请检查求职浏览器".into(),
            ));
        }
        if allow_login {
            return Ok(json!({}));
        }
        if host == "login.51job.com" {
            return Err(KuraError::NeedsAttention(
                "前程无忧登录已失效，请在求职浏览器重新登录".into(),
            ));
        }
        let state = page.evaluate(&gate_state_script()).await?;
        if state.get("challenge").and_then(|v| v.as_bool()) == Some(true) {
            return Err(KuraError::NeedsAttention(
                "前程无忧要求安全验证，请在求职浏览器手动完成后重新运行".into(),
            ));
        }
        let text = state.get("text").and_then(|v| v.as_str()).unwrap_or("");
        if let Some(matched) = match_gate_text(text) {
            return Err(KuraError::NeedsAttention(format!(
                "前程无忧暂停操作：{matched}"
            )));
        }
        if let Some(dialogs) = state.get("dialogs").and_then(|v| v.as_array()) {
            for dlg in dialogs {
                let kind = dlg.get("kind").and_then(|v| v.as_str()).unwrap_or("");
                let dtext = dlg.get("text").and_then(|v| v.as_str()).unwrap_or("");
                match classify_dialog(kind, dtext) {
                    DialogReaction::StopBlocked(msg) | DialogReaction::StopIncompleteResume(msg) => {
                        return Err(KuraError::NeedsAttention(msg));
                    }
                    _ => {}
                }
            }
        }
        Ok(state)
    }

    async fn read_cards(&self, page: &dyn PageHandle, strict: bool) -> Result<(Vec<CardState>, Option<SearchSnapshot>), KuraError> {
        self.sync_captures(page).await?;
        let raw = page.evaluate(CARD_STATE_SCRIPT).await?;
        let mut rows: Vec<CardState> = serde_json::from_value(raw).unwrap_or_default();
        let snap = {
            let st = self.state.lock().await;
            st.latest_snapshot.as_ref().filter(|s| {
                condition_problem(
                    &s.params,
                    &st.search_keyword,
                    &st.area_code,
                    &st.area_name,
                    &st.filter_codes,
                    strict,
                )
                .is_none()
            }).cloned()
        };
        bind_cards(&mut rows, snap.as_ref());
        Ok((rows, snap))
    }

    async fn resolve_city(&self, page: &dyn PageHandle, city: &str) -> Result<(String, String), KuraError> {
        if let Some(cached) = self.state.lock().await.area_cache.get(city).cloned() {
            return Ok(cached);
        }
        self.gate(page, false).await?;
        let fetch_js = area_fetch_script();
        let mut loaded = false;
        for _ in 0..40 {
            let res = page.evaluate(&fetch_js).await?;
            match res.get("status").and_then(|v| v.as_str()) {
                Some("ok") => {
                    loaded = true;
                    break;
                }
                Some("error") => {
                    let err = res.get("error").and_then(|v| v.as_str()).unwrap_or("未知错误");
                    return Err(KuraError::LayoutChanged(format!(
                        "前程无忧地区字典读取失败：{err}"
                    )));
                }
                _ => tokio::time::sleep(std::time::Duration::from_millis(250)).await,
            }
        }
        if !loaded {
            return Err(KuraError::LayoutChanged(
                "前程无忧地区字典未加载，未开始搜索".into(),
            ));
        }
        let raw_entries = page.evaluate(&area_read_script(city)).await?;
        let entries: Vec<AreaEntry> = serde_json::from_value(raw_entries).unwrap_or_default();
        let resolved = resolve_area_entries(&entries, city).map_err(KuraError::NeedsAttention)?;
        self.state
            .lock()
            .await
            .area_cache
            .insert(city.to_string(), resolved.clone());
        Ok(resolved)
    }


    async fn close_dialog(&self, page: &dyn PageHandle, kind: &str) -> Result<bool, KuraError> {
        let found = page.evaluate(&mark_dialog_script(kind, "")).await?;
        if found.get("count").and_then(|v| v.as_u64()) != Some(1) {
            return Ok(false);
        }
        let dtok = found
            .get("token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let close_tok_val = page.evaluate(&arm_close_script(&dtok, kind)).await?;
        let close_tok = close_tok_val.as_str().unwrap_or("");
        if close_tok.is_empty() {
            return Err(KuraError::LayoutChanged(
                "前程无忧弹窗没有可安全关闭的按钮，请在网页处理".into(),
            ));
        }
        crate::click_selector(page, &format!("[data-kura-job51-close=\"{close_tok}\"]"))
            .await?;
        Ok(true)
    }

    async fn clear_filters(&self, page: &dyn PageHandle) -> Result<(), KuraError> {
        let fstate = page.evaluate(FILTER_STATE_SCRIPT).await?;
        let has_ui_filters = ["selects", "ops"].iter().any(|k| {
            fstate
                .get(*k)
                .and_then(|v| v.as_array())
                .is_some_and(|arr| {
                    arr.iter()
                        .any(|i| i.get("count").and_then(|c| c.as_u64()).unwrap_or(0) > 0)
                })
        });
        let has_api_filters = {
            let st = self.state.lock().await;
            st.latest_snapshot.as_ref().is_some_and(|snap| {
                JOB51_FILTER_SPECS
                    .iter()
                    .any(|&(_, _, param, _)| snap.params.get(param).is_some_and(|v| !v.is_empty()))
            })
        };
        if !has_ui_filters && !has_api_filters {
            return Ok(());
        }
        crate::click_selector(page, ".otab .clear-select").await?;
        Ok(())
    }

    async fn select_filter(
        &self,
        page: &dyn PageHandle,
        label: &str,
        value: &str,
    ) -> Result<(), KuraError> {
        let Some(&(_, name, param, options)) =
            JOB51_FILTER_SPECS.iter().find(|(k, _, _, _)| *k == label)
        else {
            return Err(KuraError::NeedsAttention(format!(
                "前程无忧暂不支持筛选：{label}"
            )));
        };
        let value = value.trim();
        let code = if options.is_none() {
            let path = filter_path(value);
            if path.is_empty() || path.len() > 3 || path.iter().any(|p| p.is_empty()) {
                return Err(KuraError::NeedsAttention(format!(
                    "前程无忧{name}请按“大类 > 子类”填写网页上的选项文字"
                )));
            }
            let title = cascade_title(name).unwrap_or(name);
            let marked = page
                .evaluate(&mark_script(&json!({
                    "selector": ".otab .op",
                    "label": ".at",
                    "text": name,
                    "attribute": "data-kura-job51-filter",
                })))
                .await?;
            let tok = marked
                .get("token")
                .and_then(|v| v.as_str())
                .ok_or_else(|| KuraError::LayoutChanged(format!("找不到唯一的前程无忧筛选：{name}")))?;
            crate::click_selector(page, &format!("[data-kura-job51-filter=\"{tok}\"]"))
                .await?;
            let dlg = page.evaluate(&mark_dialog_script("filter", title)).await?;
            let dtok = dlg
                .get("token")
                .and_then(|v| v.as_str())
                .ok_or_else(|| KuraError::LayoutChanged(format!("前程无忧{name}选择窗口未打开")))?;
            let scope = format!("[data-kura-job51-dialog=\"{dtok}\"]");
            let cstate = page.evaluate(&cascade_state_script(dtok)).await?;
            if cstate.get("count").and_then(|v| v.as_u64()).unwrap_or(0) > 0 {
                return Err(KuraError::LayoutChanged(format!(
                    "前程无忧{name}已有其他选择，请在网页清空筛选后重试"
                )));
            }
            for (level, part) in path.iter().enumerate() {
                let item = page
                    .evaluate(&mark_script(&json!({
                        "scope": scope,
                        "level": level,
                        "selector": ".cascader_panel_item",
                        "label": ".cascader_item_label",
                        "text": part,
                        "attribute": "data-kura-job51-cascade",
                    })))
                    .await?;
                let itok = item.get("token").and_then(|v| v.as_str()).ok_or_else(|| {
                    KuraError::LayoutChanged(format!(
                        "前程无忧{name}第 {} 级没有唯一的“{part}”",
                        level + 1
                    ))
                })?;
                crate::click_selector(page, &format!("[data-kura-job51-cascade=\"{itok}\"]"))
                    .await?;
            }
            let confirm = page
                .evaluate(&mark_script(&json!({
                    "scope": format!("{scope} .el-dialog__footer"),
                    "selector": "button",
                    "text": "确定",
                    "compact": true,
                    "attribute": "data-kura-job51-confirm",
                })))
                .await?;
            let ctok = confirm
                .get("token")
                .and_then(|v| v.as_str())
                .ok_or_else(|| KuraError::LayoutChanged(format!("前程无忧{name}选择窗口没有唯一的“确定”按钮")))?;
            crate::click_selector(page, &format!("[data-kura-job51-confirm=\"{ctok}\"]"))
                .await?;
            self.sync_captures(page).await?;
            self.state
                .lock()
                .await
                .latest_snapshot
                .as_ref()
                .and_then(|s| s.params.get(param).cloned())
                .unwrap_or_default()
        } else {
            let allowed = options.unwrap_or(&[]);
            if !allowed.contains(&value) {
                return Err(KuraError::NeedsAttention(format!(
                    "前程无忧{name}没有“{value}”选项"
                )));
            }
            let marked = page
                .evaluate(&mark_script(&json!({
                    "selector": ".otab .custom-select-wrapper",
                    "label": ".fixed-text",
                    "text": name,
                    "attribute": "data-kura-job51-filter",
                })))
                .await?;
            let tok = marked
                .get("token")
                .and_then(|v| v.as_str())
                .ok_or_else(|| KuraError::LayoutChanged(format!("找不到唯一的前程无忧筛选：{name}")))?;
            let sstate = page.evaluate(&select_state_script(tok)).await?;
            let already = sstate.get("count").and_then(|v| v.as_u64()) == Some(1)
                && sstate
                    .get("selected")
                    .and_then(|v| v.as_array())
                    .is_some_and(|a| a.len() == 1 && a[0].as_str() == Some(value));
            if !already {
                if sstate.get("open").and_then(|v| v.as_bool()) != Some(true) {
                    crate::click_selector(
                        page,
                        &format!("[data-kura-job51-filter=\"{tok}\"] .custom-select-container"),
                    )
                    .await?;
                }
                let opt = page
                    .evaluate(&mark_script(&json!({
                        "scope": format!("[data-kura-job51-filter=\"{tok}\"]"),
                        "selector": ".custom-option",
                        "text": value,
                        "attribute": "data-kura-job51-option",
                    })))
                    .await?;
                let otok = opt
                    .get("token")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| KuraError::LayoutChanged(format!("前程无忧{name}没有唯一的“{value}”选项")))?;
                crate::click_selector(page, &format!("[data-kura-job51-option=\"{otok}\"]"))
                    .await?;
                let confirm = page
                    .evaluate(&mark_script(&json!({
                        "scope": format!("[data-kura-job51-filter=\"{tok}\"]"),
                        "selector": "button, .btn, [class*='confirm']",
                        "text": "确定",
                        "compact": true,
                        "attribute": "data-kura-job51-confirm",
                    })))
                    .await?;
                if let Some(ctok) = confirm.get("token").and_then(|v| v.as_str()) {
                    crate::click_selector(page, &format!("[data-kura-job51-confirm=\"{ctok}\"]"))
                        .await?;
                }
            }
            self.sync_captures(page).await?;
            self.state
                .lock()
                .await
                .latest_snapshot
                .as_ref()
                .and_then(|s| s.params.get(param).cloned())
                .unwrap_or_default()
        };
        let mut st = self.state.lock().await;
        st.filter_codes.insert(param.to_string(), code);
        st.filter_values
            .insert(param.to_string(), (name.to_string(), value.to_string()));
        Ok(())
    }

    fn apply_item_to_job(job: &mut Job, row: &CardState, item: &SearchPcItem) {
        job.salary = if !item.provide_salary_string.is_empty() {
            item.provide_salary_string.clone()
        } else {
            row.salary.clone()
        };
        job.location = if !item.job_area_string.is_empty() {
            item.job_area_string.clone()
        } else {
            row.location.clone()
        };
        job.experience = item.work_year_string.clone();
        job.education = item.degree_string.clone();
        let tags_src = if !item.job_tags.is_empty() {
            &item.job_tags
        } else {
            &row.tags
        };
        let mut seen = HashSet::new();
        job.tags = tags_src
            .iter()
            .filter(|t| seen.insert(t.as_str()))
            .cloned()
            .collect::<Vec<_>>()
            .join(" / ");
        job.description = item.job_describe.trim().to_string();
        job.recruiter = [item.hr_name.as_str(), item.hr_position.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        job.company_industry = item.industry_type1_str.clone();
        job.contacted = item.is_apply || row.apply == APPLIED;
        for (k, v) in chat_extra_from_item(item) {
            job.extra.insert(k, v);
        }
    }

    /// Attempt optional post-delivery IM greeting. When IM secrets are unconfigured,
    /// cleanly returns `SendStatus::NotSent` without panicking or affecting the resume apply.
    pub async fn try_im_greeting(
        &self,
        job: &Job,
        message: Option<&str>,
        config: &Config,
    ) -> SendResult {
        if self.resolve_im_secrets(config).is_none() {
            return SendResult::new(SendStatus::NotSent, missing_secrets_reason(), None);
        }
        let allow_chat = job
            .extra
            .get("isAllowChat")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if !allow_chat {
            return SendResult::new(SendStatus::NotSent, NO_CHAT, None);
        }
        let hr_uid = job
            .extra
            .get("hrUid")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if hr_uid.is_empty() {
            return SendResult::new(
                SendStatus::NotSent,
                "前程无忧列表未提供该职位的 HR 标识，未发送招呼",
                None,
            );
        }
        let Some(ref driver) = self.driver else {
            return SendResult::new(
                SendStatus::NotSent,
                "前程无忧招呼未发送：未接入 IM 消息通道",
                None,
            );
        };
        let text = message
            .map(|s| if s.starts_with('[') { "" } else { s.trim() })
            .unwrap_or("");
        let fallback = kura_types::render_message(&config.message, job).unwrap_or_default();
        let params = json!({
            "jobId": job.job_id.trim_start_matches("job51:"),
            "hrUid": hr_uid,
            "ctmId": job.extra.get("ctmId").and_then(|v| v.as_str()).unwrap_or(""),
            "text": text,
            "fallback": fallback,
        });
        match driver.im_greet(Platform::Job51, params).await {
            Ok(res) => {
                let (status_s, note) = crate::job51_im::im_result(Some(&res), "招呼");
                let status = status_s.parse::<SendStatus>().unwrap_or(SendStatus::Unknown);
                let sent_msg = res
                    .get("greeting")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                SendResult::new(status, note, sent_msg)
            }
            Err(err) => SendResult::new(
                SendStatus::NotSent,
                format!("前程无忧招呼未发送：{}", err.clean_message()),
                None,
            ),
        }
    }
}

#[async_trait]
impl PlatformAdapter for Job51Adapter {
    fn platform(&self) -> Platform {
        Platform::Job51
    }

    fn is_list_bound(&self) -> bool {
        true
    }

    async fn ensure_logged_in(
        &self,
        page: &dyn PageHandle,
        timeout_secs: u32,
    ) -> Result<(), KuraError> {
        let login_js = login_state_script(".user-info");
        if page.evaluate(&login_js).await?.as_bool() == Some(true) {
            return Ok(());
        }
        page.goto(JOBS_URL).await?;
        for _ in 0..12 {
            if page.evaluate(&login_js).await?.as_bool() == Some(true) {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        page.goto(LOGIN_URL).await?;
        page.show().await?;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(timeout_secs as u64);
        while tokio::time::Instant::now() < deadline {
            self.gate(page, true).await?;
            if page.evaluate(&login_js).await?.as_bool() == Some(true) {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        Err(KuraError::NeedsAttention(
            "等待前程无忧登录超时，请在求职浏览器使用前程无忧 App 或微信扫码登录".into(),
        ))
    }

    async fn search(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        keyword: &str,
    ) -> Result<(), KuraError> {
        let filters: HashMap<String, String> = config
            .search
            .filters
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        validate_job51_conditions(&config.search.city, match config.message.mode {
            MessageMode::Platform => "platform",
            MessageMode::Custom => "custom",
            MessageMode::Ai => "ai",
        }, &filters)
        .map_err(KuraError::Config)?;
        if !is_search_page(&page.url().await?) {
            page.goto(JOBS_URL).await?;
        }
        let (code, name) = self.resolve_city(page, &config.search.city).await?;
        if !page.reset_capture(CAPTURE_CHANNEL).await? {
            return Err(KuraError::LayoutChanged(
                "无法读取前程无忧列表接口数据，未开始搜索；请重新打开求职浏览器后重试".into(),
            ));
        }
        {
            let mut st = self.state.lock().await;
            st.search_keyword = keyword.to_string();
            st.area_code = code.clone();
            st.area_name = name;
            st.filter_codes.clear();
            st.filter_values.clear();
            st.latest_snapshot = None;
            st.applies.clear();
            st.seq = 0;
        }
        page.goto(&build_search_url(keyword, &code)).await?;
        // Wait for the new search response before interacting with the filter controls.
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs(config.browser.timeout_seconds as u64);
        loop {
            self.gate(page, false).await?;
            let (rows, snapshot) = self.read_cards(page, false).await?;
            if snapshot.as_ref().is_some_and(|s| s.total == Some(0)
                || rows.iter().any(|row| row.item.is_some())) {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                let detail = rows.first().map(|r| r.identity_error.as_str()).unwrap_or("未见职位卡片");
                return Err(KuraError::LayoutChanged(format!(
                    "前程无忧搜索页未就绪，卡片 {} 张，接口职位 {}，{detail}",
                    rows.len(), snapshot.as_ref().map_or(0, |s| s.items.len())
                )));
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        self.clear_filters(page).await?;
        for (label, value) in &config.search.filters {
            if !JOB51_UNSET.contains(&value.trim()) {
                self.select_filter(page, label, value).await?;
            }
        }
        Ok(())
    }

    async fn next_results(
        &self,
        page: &dyn PageHandle,
        config: &Config,
    ) -> Result<bool, KuraError> {
        self.gate(page, false).await?;
        if !is_search_page(&page.url().await?) {
            return Ok(false);
        }
        let pager = page.evaluate(PAGER_STATE_SCRIPT).await?;
        if pager["count"] != 1 || pager["next"] != true {
            return Ok(false);
        }
        let (rows, before) = self.read_cards(page, true).await?;
        let Some(before) = before else {
            return Ok(false);
        };
        let Some(index) = pager["active"].as_str().and_then(|s| s.parse::<u32>().ok()) else {
            return Ok(false);
        };
        let expected = index.to_string();
        if index == 0
            || index >= 10000
            || before.params.get("pageNum") != Some(&expected)
            || !rows.iter().any(|r| r.item.is_some())
        {
            return Ok(false);
        }
        let advanced = page.evaluate_with_arg(r#"current => {
          const visible = n => n && n.getClientRects().length && getComputedStyle(n).visibility !== 'hidden';
          const roots = [...document.querySelectorAll('.el-pagination')].filter(visible);
          if (roots.length !== 1) return false;
          const active = [...roots[0].querySelectorAll('.el-pager li.active')].filter(visible);
          const next = [...roots[0].querySelectorAll('button.btn-next')].filter(visible);
          if (active.length !== 1 || active[0].textContent.trim() !== current || next.length !== 1) return false;
          const btn = next[0];
          if (btn.disabled || btn.matches('.disabled,[aria-disabled=true]') || btn.closest('form,a[href]')) return false;
          if ([...document.querySelectorAll('[role=dialog],.el-dialog__wrapper')].some(visible)) return false;
          btn.click();
          return true;
        }"#,json!(expected)).await?;
        if advanced != true {
            return Ok(false);
        }
        let target = (index + 1).to_string();
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs(config.browser.timeout_seconds.min(12) as u64);
        while tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            self.gate(page, false).await?;
            let pager = page.evaluate(PAGER_STATE_SCRIPT).await?;
            if pager["active"].as_str() != Some(target.as_str()) {
                continue;
            }
            let (rows, snapshot) = self.read_cards(page, true).await?;
            if let Some(snapshot) = snapshot {
                if snapshot.seq > before.seq
                    && snapshot.params.get("pageNum") == Some(&target)
                    && rows.iter().any(|r| r.item.is_some())
                {
                    return Ok(true);
                }
            }
        }
        Err(KuraError::LayoutChanged(
            "前程无忧翻页后未核对到相同搜索条件与新页码，已停止采集".into(),
        ))
    }

    async fn iter_jobs(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        keyword: &str,
    ) -> Result<Vec<Job>, KuraError> {
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs(config.browser.timeout_seconds as u64);
        let rows = loop {
            self.gate(page, false).await?;
            let (rows, snapshot) = self.read_cards(page, true).await?;
            if snapshot.as_ref().is_some_and(|s| s.total == Some(0)) {
                return Ok(Vec::new());
            }
            if snapshot.is_some() && rows.iter().any(|r| r.item.is_some()) {
                break rows;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged(
                    "前程无忧筛选条件与当前列表未能匹配，请检查搜索页".into(),
                ));
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        };
        let mut jobs = Vec::new();
        for row in rows {
            if !row.identity_error.is_empty() {
                continue;
            }
            let Some(ref item) = row.item else {
                continue;
            };
            let Ok((canonical_id, canonical_url)) = kura_types::canonical_job_url(&item.job_href)
            else {
                continue;
            };
            if canonical_id != format!("job51:{}", row.job_id) {
                continue;
            }
            let full = norm(&item.full_company_name);
            let company = if !full.is_empty() {
                full
            } else {
                norm(&item.company_name)
            };
            let mut job = Job::new(canonical_id, row.title.clone(), company, canonical_url);
            job.platform = Platform::Job51;
            job.source = "前程无忧搜索结果".to_string();
            job.search_keyword = keyword.to_string();
            Self::apply_item_to_job(&mut job, &row, item);
            jobs.push(job);
        }
        Ok(jobs)
    }

    async fn inspect_job(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        _config: &Config,
    ) -> Result<Job, KuraError> {
        self.gate(page, false).await?;
        let (rows, _) = self.read_cards(page, true).await?;
        let job_num = job.job_id.trim_start_matches("job51:");
        let matches: Vec<&CardState> = rows.iter().filter(|r| r.job_id == job_num).collect();
        if matches.len() != 1 {
            return Err(KuraError::LayoutChanged(
                "当前前程无忧结果页没有唯一的目标职位卡片，未投递".into(),
            ));
        }
        let row = matches[0];
        let Some(ref item) = row.item else {
            return Err(KuraError::LayoutChanged(row.identity_error.clone()));
        };
        let mut updated = job.clone();
        Self::apply_item_to_job(&mut updated, row, item);
        Ok(updated)
    }

    async fn preflight(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<(), KuraError> {
        if config.message.mode != MessageMode::Platform {
            return Err(KuraError::NeedsAttention(format!("{MODE_ERROR}，未投递")));
        }
        self.gate(page, false).await?;
        let _ = self.close_dialog(page, "success").await?;
        let (rows, _) = self.read_cards(page, true).await?;
        let job_num = job.job_id.trim_start_matches("job51:");
        let Some(row) = rows.iter().find(|r| r.job_id == job_num) else {
            return Err(KuraError::LayoutChanged(
                "当前前程无忧结果页没有唯一的目标职位卡片，未投递".into(),
            ));
        };
        let Some(ref item) = row.item else {
            return Err(KuraError::LayoutChanged(row.identity_error.clone()));
        };
        if item.is_apply || row.apply == APPLIED {
            return Ok(());
        }
        if item.is_expire {
            return Err(KuraError::LayoutChanged(
                "前程无忧显示该职位已过期，未投递".into(),
            ));
        }
        if row.apply_count != 1 || row.apply != "投递" || row.apply_disabled {
            return Err(KuraError::LayoutChanged(
                "前程无忧卡片没有唯一可用的“投递”按钮".into(),
            ));
        }
        Ok(())
    }

    async fn greet(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        _message: Option<&str>,
        config: &Config,
    ) -> Result<SendResult, KuraError> {
        if config.message.mode != MessageMode::Platform {
            return Err(KuraError::ContactNotStarted(format!(
                "{MODE_ERROR}，未点击投递"
            )));
        }
        self.preflight(page, job, config).await?;
        let (rows, _) = self.read_cards(page, true).await?;
        let job_num = job.job_id.trim_start_matches("job51:");
        let Some(row) = rows.iter().find(|r| r.job_id == job_num) else {
            return Err(KuraError::ContactNotStarted(
                "当前前程无忧结果页找不到目标职位卡片，未点击投递".into(),
            ));
        };
        let Some(ref item) = row.item else {
            return Err(KuraError::ContactNotStarted(row.identity_error.clone()));
        };
        if item.is_apply || row.apply == APPLIED {
            return Ok(SendResult::new(
                SendStatus::Contacted,
                "前程无忧显示该职位已申请，未重复投递",
                None,
            ));
        }
        let companies = vec![norm(&item.full_company_name), norm(&item.company_name)];
        let expected = json!({
            "token": row.token,
            "jobId": job_num,
            "title": row.title,
            "companies": companies,
        });
        let armed = page.evaluate(&arm_apply_script(&row.token, &expected)).await?;
        if armed.as_bool() != Some(true) {
            return Err(KuraError::ContactNotStarted(
                "前程无忧投递按钮护栏挂载失败，未点击投递".into(),
            ));
        }
        let mark = self
            .state
            .lock()
            .await
            .applies
            .iter()
            .map(|e| e.seq)
            .max()
            .unwrap_or(0);
        crate::click_selector(page, &format!("[data-kura-job51-card=\"{}\"] .btn.apply", row.token))
            .await?;

        let mut popup = false;
        let mut applied_on_card = false;
        let mut resume_clicked = false;
        let mut attachment_closed = false;
        let mut outcome: Option<(&'static str, String)> = None;
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs(config.browser.timeout_seconds as u64);
        while tokio::time::Instant::now() < deadline {
            let state = self.gate(page, false).await?;
            self.sync_captures(page).await?;
            {
                let st = self.state.lock().await;
                outcome = resolve_apply_events(&st.applies, job_num, mark);
            }
            if outcome.is_some() {
                break;
            }
            if let Some(dialogs) = state.get("dialogs").and_then(|v| v.as_array()) {
                for dlg in dialogs {
                    let kind = dlg.get("kind").and_then(|v| v.as_str()).unwrap_or("");
                    match kind {
                        "success" => popup = true,
                        "resume" if !resume_clicked => {
                            let found = page.evaluate(&mark_dialog_script("resume", "")).await?;
                            if let Some(dtok) = found.get("token").and_then(|v| v.as_str()) {
                                let res = page.evaluate(&arm_resume_script(dtok)).await?;
                                if res.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                                    if let Some(rtok) = res.get("token").and_then(|v| v.as_str()) {
                                        crate::click_selector(
                                            page,
                                            &format!("[data-kura-job51-resume=\"{rtok}\"]"),
                                        )
                                        .await?;
                                        resume_clicked = true;
                                    }
                                } else {
                                    let reason = res
                                        .get("reason")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("无法确认默认简历");
                                    return Err(KuraError::NeedsAttention(format!(
                                        "前程无忧弹出“选择投递简历”窗口，{reason}，Kura 未点击“立即申请”{UNCONFIRMED}"
                                    )));
                                }
                            }
                        }
                        "attachment" if !attachment_closed => {
                            // NEVER send attachment resumes — close safely without submitting.
                            attachment_closed = self.close_dialog(page, "attachment").await?;
                        }
                        _ => {}
                    }
                }
            }
            if popup {
                let (cur_rows, _) = self.read_cards(page, true).await?;
                if cur_rows
                    .iter()
                    .find(|r| r.job_id == job_num)
                    .is_some_and(|r| r.item.is_some() && r.apply == APPLIED)
                {
                    applied_on_card = true;
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }

        let attach_note = if attachment_closed {
            "；已关闭附件简历窗口，未发送附件"
        } else {
            ""
        };
        let delivery = match outcome {
            Some(("sent", extra)) => SendResult::new(
                SendStatus::Sent,
                format!("前程无忧接口确认已投递在线简历（成功清单含该职位）{attach_note}{extra}"),
                None,
            ),
            Some(("failed", detail)) => SendResult::new(
                SendStatus::Unknown,
                format!("前程无忧接口返回投递未成功（{detail}）{UNCONFIRMED}"),
                None,
            ),
            _ if popup && applied_on_card => SendResult::new(
                SendStatus::Sent,
                format!("前程无忧卡片变为“已申请”并弹出“投递成功”；未取得接口回执{attach_note}"),
                None,
            ),
            _ if attachment_closed => {
                return Err(KuraError::NeedsAttention(
                    "前程无忧询问是否同步发送附件简历；Kura 不发送附件，已关闭窗口但未确认投递".into(),
                ));
            }
            _ => SendResult::new(
                SendStatus::Unknown,
                format!("已点击前程无忧投递，但未取得明确成功回执{UNCONFIRMED}"),
                None,
            ),
        };
        let _ = self.close_dialog(page, "success").await;
        let _ = self.close_dialog(page, "attachment").await;

        Ok(delivery)
    }

    async fn post_delivery(
        &self,
        _page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<SendResult, KuraError> {
        if !config.message.job51_greeting {
            return Err(KuraError::ContactNotStarted("未启用前程无忧招呼".into()));
        }
        Ok(self.try_im_greeting(job, None, config).await)
    }

    async fn verify_approved_job(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        _config: &Config,
    ) -> Result<(), KuraError> {
        let (rows, _) = self.read_cards(page, true).await?;
        let job_num = job.job_id.trim_start_matches("job51:");
        let Some(row) = rows.iter().find(|r| r.job_id == job_num) else {
            return Err(KuraError::NeedsAttention(
                "当前前程无忧列表未找到批准的职位".into(),
            ));
        };
        let Some(ref item) = row.item else {
            return Err(KuraError::NeedsAttention(row.identity_error.clone()));
        };
        let _ = approved_payload(row, item);
        Ok(())
    }

    async fn delivery_receipt(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        _expected: Option<&str>,
        config: &Config,
    ) -> Result<SendResult, KuraError> {
        // A new verification task starts on the login/search page, not on the
        // exact page that contained this application. Re-locate the original ID.
        let keyword = if job.search_keyword.trim().is_empty() {
            job.title.trim()
        } else {
            job.search_keyword.trim()
        };
        if job.platform != Platform::Job51 || keyword.is_empty() {
            return Err(KuraError::Config("缺少原职位的前程无忧搜索信息".into()));
        }
        let mut cfg = config.clone();
        cfg.message.mode = MessageMode::Platform;
        let mut searches = vec![keyword];
        let title = job.title.trim();
        if title != keyword
            && !title.is_empty()
            && title.chars().count() <= 60
            && !title.chars().any(char::is_control)
        {
            searches.push(title);
        }
        for keyword in searches {
            self.search(page, &cfg, keyword).await?;
            let turns = cfg.search.max_scrolls.unwrap_or(0);
            for i in 0..=turns {
                let jobs = self.iter_jobs(page, &cfg, keyword).await?;
                let mut matched = jobs.iter().filter(|j| j.job_id == job.job_id);
                if let Some(found) = matched.next() {
                    if matched.next().is_some()
                        || norm(&found.title) != norm(&job.title)
                        || norm(&found.company) != norm(&job.company)
                    {
                        return Err(KuraError::NeedsAttention(
                            "前程无忧原职位的标题或公司无法唯一核对，未重新投递".into(),
                        ));
                    }
                    if found.contacted {
                        return Ok(SendResult::new(
                            SendStatus::Sent,
                            "只读核验：前程无忧同一编号、标题和公司显示已申请，未重新投递",
                            None,
                        ));
                    }
                    return Ok(SendResult::new(
                        SendStatus::Unknown,
                        "已找到前程无忧原职位，当前卡片未显示已申请，未重新投递",
                        None,
                    ));
                }
                if jobs.is_empty() || i >= turns || !self.next_results(page, &cfg).await? {
                    break;
                }
            }
        }
        Ok(SendResult::new(
            SendStatus::Unknown,
            "当前前程无忧搜索结果未找到原职位编号，未重新投递",
            None,
        ))
    }

    async fn read_conversation(
        &self,
        _page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<ConversationData, KuraError> {
        let hr_im_id = job
            .extra
            .get("hrImId")
            .and_then(|v| v.as_str())
            .filter(|s| valid_im_id(s))
            .ok_or_else(|| KuraError::NeedsAttention(NO_CONVERSATION.into()))?;
        let Some(ref driver) = self.driver else {
            return Err(KuraError::NeedsAttention(missing_secrets_reason().into()));
        };
        let res = driver
            .im_read(Platform::Job51, "read", json!({ "peers": [hr_im_id] }))
            .await?;
        if res.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            let reason = res
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("消息通道未就绪");
            return Err(KuraError::NeedsAttention(format!(
                "读取前程无忧消息失败：{reason}"
            )));
        }
        let rows = res
            .get("conversations")
            .and_then(|v| v.as_array())
            .and_then(|arr| {
                arr.iter()
                    .find(|c| c.get("peer").and_then(|p| p.as_str()) == Some(hr_im_id))
            })
            .and_then(|c| c.get("messages"))
            .and_then(|v| v.as_array())
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        let turns = im_messages(rows);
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
        let can_reply = turns.last().is_some_and(|t| t.role == "user" && t.supported);
        let fp = hex::encode(Sha256::digest(
            serde_json::to_string(&messages).unwrap_or_default().as_bytes(),
        ));
        Ok(ConversationData {
            fingerprint: fp.clone(),
            reply_key: fp,
            messages,
            can_reply,
            reason: if can_reply {
                String::new()
            } else {
                "当前没有需要回复的 HR 文字消息".to_string()
            },
            extra: serde_json::Map::new(),
        })
    }

    async fn send_custom(
        &self,
        _page: &dyn PageHandle,
        job: &Job,
        text: &str,
        config: &Config,
    ) -> Result<SendResult, KuraError> {
        if self.resolve_im_secrets(config).is_none() {
            return Err(KuraError::ConversationChanged(
                missing_secrets_reason().into(),
            ));
        }
        let hr_im_id = job
            .extra
            .get("hrImId")
            .and_then(|v| v.as_str())
            .filter(|s| valid_im_id(s))
            .ok_or_else(|| {
                KuraError::ConversationChanged(
                    "缺少该前程无忧会话的 HR 标识，请重新读取会话；未发送回复".into(),
                )
            })?;
        let Some(ref driver) = self.driver else {
            return Err(KuraError::ConversationChanged(
                missing_secrets_reason().into(),
            ));
        };
        let res = driver
            .im_reply(
                Platform::Job51,
                json!({
                    "hrImId": hr_im_id,
                    "jobId": job.job_id.trim_start_matches("job51:"),
                    "ctmId": job.extra.get("ctmId").and_then(|v| v.as_str()).unwrap_or(""),
                    "text": text,
                }),
            )
            .await?;
        let (status_s, note) = crate::job51_im::im_result(Some(&res), "回复");
        if status_s == "not_sent" {
            return Err(KuraError::ConversationChanged(note));
        }
        let status = status_s.parse::<SendStatus>().unwrap_or(SendStatus::Unknown);
        Ok(SendResult::new(
            status,
            note,
            (status == SendStatus::Sent).then(|| text.to_string()),
        ))
    }

    async fn inbox_scan(
        &self,
        _page: &dyn PageHandle,
        _config: &Config,
        limit: usize,
    ) -> Result<Vec<InboxEntry>, KuraError> {
        let Some(ref driver) = self.driver else {
            return Err(KuraError::NeedsAttention(missing_secrets_reason().into()));
        };
        let res = driver.im_read(Platform::Job51, "read", json!({})).await?;
        if res.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            let reason = res
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("消息通道未就绪");
            return Err(KuraError::NeedsAttention(format!(
                "读取前程无忧消息失败：{reason}"
            )));
        }
        let convs = res
            .get("conversations")
            .and_then(|v| v.as_array())
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        let items = filter_inbox_conversations(convs, &HashMap::new(), &HashSet::new());
        Ok(items
            .into_iter()
            .take(limit)
            .map(|it| InboxEntry {
                job_id: it.job_id,
                contact_id: it.token,
                title: String::new(),
                company: String::new(),
                recruiter: it.name,
                preview: it.turns.last().map(|t| t.content.clone()).unwrap_or_default(),
                unread: true,
                job: None,
                extra: serde_json::Map::new(),
            })
            .collect())
    }

    async fn diagnostics(&self, page: &dyn PageHandle) -> Result<Value, KuraError> {
        self.sync_captures(page).await?;
        let st = self.state.lock().await;
        Ok(json!({
            "platform": "job51",
            "listBound": true,
            "imConfigured": self.has_im_secrets(),
            "areaCode": st.area_code,
            "areaName": st.area_name,
            "cachedItems": st.latest_snapshot.as_ref().map(|s| s.items.len()).unwrap_or(0),
            "applyEvents": st.applies.len(),
        }))
    }

    async fn cleanup(&self, page: &dyn PageHandle) -> Result<(), KuraError> {
        let _ = self.close_dialog(page, "success").await;
        Ok(())
    }
}

