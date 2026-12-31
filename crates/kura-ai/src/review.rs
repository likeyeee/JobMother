//! Job duty & BOSS business-direction AI review with verbatim NFKC source grounding.
//!
//! Mirrors `src/boss_cli/job_review.py`, `src/boss_cli/business.py`,
//! `server/job-review.cjs`, and `server/business-review.cjs`.

use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::Duration;

use kura_types::config::{Config, LlmConfig, MatchMode};
use kura_types::error::KuraError;
use kura_types::models::Job;
use kura_types::platforms::Platform;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use thiserror::Error;

use crate::employment::requested_type;
use crate::llm::{extract_usage, validate_model_params, OpenAiCompatClient};
use crate::prompts::{
    BUSINESS_POLICY, BUSINESS_REVIEW_PROMPT, EMPLOYMENT_POLICY, JOB_REVIEW_EMPLOYMENT_PROMPT,
    JOB_REVIEW_POLICY, JOB_REVIEW_PROMPT, JOB_REVIEW_RETRY_PROMPT,
};
use crate::source_text::{compact, py_json_dumps, readable, sha256_hex};

pub const REVIEW_TIMEOUT_SECS: u64 = 45;

pub const GENERIC_ROLES: &[&str] = &[
    "工程师", "技术", "技术岗", "实习生", "应届生", "经理", "专员", "助理", "岗位", "工作",
    "不限", "全职", "兼职",
];

pub const BUSINESS_SOURCES: &[&str] = &[
    "title",
    "company",
    "tags",
    "description",
    "company_industry",
    "company_description",
];

#[derive(Debug, Error)]
#[error("{0}")]
pub struct InvalidJobReview(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BusinessEvidence {
    pub source: String,
    pub quote: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BusinessDecision {
    pub decision: String,
    #[serde(default)]
    pub matched_business: String,
    pub reason: String,
    #[serde(default)]
    pub evidence: Vec<BusinessEvidence>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BusinessRuleInput {
    pub include_any: Vec<String>,
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobDecision {
    pub decision: String,
    #[serde(default)]
    pub matched_role: String,
    pub reason: String,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub business: Option<BusinessDecision>,
}

pub fn business_enabled(config: &Config) -> bool {
    config.platform == Platform::Boss && config.match_config.business.enabled
}

pub fn targets(config: &Config) -> Vec<String> {
    if !config.match_config.target_roles.is_empty() {
        config.match_config.target_roles.clone()
    } else {
        config.search.keywords.clone()
    }
}

pub fn validate_targets(config: &Config) -> Result<(), KuraError> {
    if business_enabled(config) {
        if config.match_config.mode != MatchMode::Precise {
            return Err(KuraError::Config(
                "公司业务方向筛选需要精准匹配，请切换后再开始".into(),
            ));
        }
        if config.match_config.business.include_any.is_empty()
            && config.match_config.business.exclude.is_empty()
        {
            return Err(KuraError::Config(
                "请填写希望从事或不考虑的业务，或关闭公司业务方向筛选".into(),
            ));
        }
    }
    if config.match_config.mode == MatchMode::Precise {
        let req_type = requested_type(config, "");
        let generic: Vec<String> = targets(config)
            .into_iter()
            .filter(|role| {
                GENERIC_ROLES.contains(&role.as_str())
                    && !(role == "实习生" && req_type == "实习")
            })
            .collect();
        if !generic.is_empty() {
            return Err(KuraError::Config(format!(
                "目标岗位过宽：{}；请填写具体方向，例如运维工程师、机械工程师，或明确选择宽松模式",
                generic.join("、")
            )));
        }
    }
    Ok(())
}

/// Prune unambiguous non-technical titles only when EVERY target role is technical.
pub fn title_rejection(job: &Job, roles: &[String]) -> Option<JobDecision> {
    static TECH_TARGET: OnceLock<Regex> = OnceLock::new();
    static NON_TECH_TARGET: OnceLock<Regex> = OnceLock::new();
    static NEGATED_SALES: OnceLock<Regex> = OnceLock::new();
    static NON_TECH_TITLES: OnceLock<[Regex; 3]> = OnceLock::new();

    if roles.is_empty() {
        return None;
    }
    let tech = TECH_TARGET.get_or_init(|| {
        Regex::new(r"运维|实施|技术支持|网络维护|系统维护|驻点维护|开发|程序员|测试|机械|电气|工艺|结构|算法|数据工程|网络安全|信息安全|嵌入式|硬件|软件|自动化|研发|装配|质量工程").unwrap()
    });
    let non_tech = NON_TECH_TARGET.get_or_init(|| {
        Regex::new(r"(?i)销售|售前|市场|商务|运营|人事|招聘|人力|hr|会务|行政|客户经理|客服").unwrap()
    });
    if !roles
        .iter()
        .all(|role| tech.is_match(role) && !non_tech.is_match(role))
    {
        return None;
    }
    let negated =
        NEGATED_SALES.get_or_init(|| Regex::new(r"(?:非|不做|不|无)(?:电话销售|电销|销售)").unwrap());
    if negated.is_match(&job.title) {
        return None;
    }
    let patterns = NON_TECH_TITLES.get_or_init(|| {
        [
            Regex::new(r"销售工程师|销售经理|销售代表|电话销售|电销|销售顾问|销售专员").unwrap(),
            Regex::new(r"(?i)hrbp|hr\s*实习|人事(?:专员|助理|经理)|招聘(?:专员|助理)|人力资源").unwrap(),
            Regex::new(r"市场运营|会务专员|行政(?:专员|助理)").unwrap(),
        ]
    });
    if patterns.iter().any(|p| p.is_match(&job.title)) {
        return Some(JobDecision {
            decision: "rejected".into(),
            matched_role: String::new(),
            reason: "职位名称明确属于销售、市场、人事或行政方向，与所选技术岗位方向不符".into(),
            evidence: vec![job.title.clone()],
            business: None,
        });
    }
    None
}

/// Build the normalized position JSON and Python-compatible SHA-256 cache key for `job_matches`.
pub fn build_review_request_payload(config: &Config, job: &Job) -> (Value, String) {
    let roles = targets(config);
    let biz_on = business_enabled(config);
    let mut pos = Map::new();
    pos.insert("title".into(), json!(readable(&job.title)));
    pos.insert("company".into(), json!(readable(&job.company)));
    pos.insert("location".into(), json!(readable(&job.location)));
    pos.insert("salary".into(), json!(readable(&job.salary)));
    pos.insert("experience".into(), json!(readable(&job.experience)));
    pos.insert("education".into(), json!(readable(&job.education)));
    pos.insert("tags".into(), json!(readable(&job.tags)));
    pos.insert("description".into(), json!(readable(&job.description)));
    pos.insert("platform".into(), json!(readable(job.platform.as_str())));
    if biz_on {
        pos.insert("company_url".into(), json!(readable(&job.company_url)));
        pos.insert(
            "company_industry".into(),
            json!(readable(&job.company_industry)),
        );
        pos.insert(
            "company_description".into(),
            json!(readable(&job.company_description)),
        );
        pos.insert(
            "company_description_source".into(),
            json!(readable(&job.company_description_source)),
        );
    }

    let mut hash_obj = Map::new();
    hash_obj.insert("policy".into(), json!(JOB_REVIEW_POLICY));
    hash_obj.insert("roles".into(), json!(roles));
    hash_obj.insert("job".into(), Value::Object(pos.clone()));
    hash_obj.insert("model".into(), json!(config.llm.model));

    let mut req = Map::new();
    req.insert("roles".into(), json!(roles));
    req.insert("job".into(), Value::Object(pos));
    if !config.match_config.resume_any.is_empty() {
        // This is a user-selected intersection, never the resume body.
        let overlap = crate::matching::matched_resume_terms(job, &config.match_config);
        req.insert("resume_focus".into(),json!(overlap));
        hash_obj.insert("resume_focus".into(),json!(overlap));
    }

    let emp = requested_type(config, &job.search_keyword);
    if !emp.is_empty() {
        req.insert("employment".into(), json!(emp));
        hash_obj.insert("employment".into(), json!(emp));
        hash_obj.insert("employment_policy".into(), json!(EMPLOYMENT_POLICY));
    }
    if biz_on {
        let biz = json!({
            "include_any": config.match_config.business.include_any,
            "exclude": config.match_config.business.exclude,
        });
        req.insert("business".into(), biz.clone());
        hash_obj.insert("business".into(), biz);
        hash_obj.insert("business_policy".into(), json!(BUSINESS_POLICY));
        hash_obj.insert("job_id".into(), json!(job.job_id));
    }

    let input_hash = sha256_hex(py_json_dumps(&Value::Object(hash_obj)).as_bytes());
    (Value::Object(req), input_hash)
}

pub fn failure_reason(err: &str, is_timeout: bool, is_invalid: bool) -> &'static str {
    if is_timeout {
        return "AI 岗位复核等待超时，本岗位未投递";
    }
    if is_invalid {
        return "岗位复核结果缺少可靠原文依据，本岗位未投递；已保留记录供后续复核";
    }
    match err {
        "岗位复核未完整返回，本岗位未投递" => "AI 岗位复核未完整返回，本岗位未投递",
        "岗位复核返回格式无效" => "AI 岗位复核格式无效，本岗位未投递",
        "岗位复核缺少可核对的职责依据，本岗位未投递" => {
            "AI 岗位复核依据无法与职位原文对应，本岗位未投递"
        }
        "业务复核缺少可核对的来源依据，本岗位未投递" => {
            "AI 业务复核依据无法与来源对应，本岗位未投递"
        }
        "求职类型无效" => "尚不支持当前求职类型，本岗位未投递",
        _ => "AI 岗位复核超时或返回无效结果，本岗位未投递",
    }
}

fn valid_text(value: Option<&Value>, min_trimmed: usize, max_len: usize) -> bool {
    let Some(s) = value.and_then(Value::as_str) else {
        return false;
    };
    s.trim().chars().count() >= min_trimmed && s.chars().count() <= max_len
}

fn validate_business_params(biz: &Value, job: &Value) -> Result<BusinessRuleInput, KuraError> {
    let obj = biz
        .as_object()
        .ok_or_else(|| KuraError::Ai("BOSS 业务方向参数无效".into()))?;
    if obj.len() != 2 || !obj.contains_key("include_any") || !obj.contains_key("exclude") {
        return Err(KuraError::Ai("BOSS 业务方向参数无效".into()));
    }
    if job.get("platform").and_then(Value::as_str) != Some("boss") {
        return Err(KuraError::Ai("BOSS 业务方向参数无效".into()));
    }
    let parse_list = |key: &str| -> Result<Vec<String>, KuraError> {
        let arr = obj
            .get(key)
            .and_then(Value::as_array)
            .ok_or_else(|| KuraError::Ai("BOSS 业务方向参数无效".into()))?;
        if arr.len() > 20 {
            return Err(KuraError::Ai("BOSS 业务方向参数无效".into()));
        }
        let mut seen = HashSet::new();
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let s = item
                .as_str()
                .ok_or_else(|| KuraError::Ai("BOSS 业务方向参数无效".into()))?;
            if s.trim().is_empty()
                || s.chars().count() > 100
                || s != s.trim()
                || !seen.insert(s.to_string())
            {
                return Err(KuraError::Ai("BOSS 业务方向参数无效".into()));
            }
            out.push(s.to_string());
        }
        Ok(out)
    };
    let include_any = parse_list("include_any")?;
    let exclude = parse_list("exclude")?;
    if include_any.is_empty() && exclude.is_empty() {
        return Err(KuraError::Ai("BOSS 业务方向参数无效".into()));
    }
    for (field, max_len) in [("company_industry", 500usize), ("company_description", 15_000usize)] {
        if let Some(val) = job.get(field) {
            if !val.is_null() && !valid_text(Some(val), 0, max_len) {
                return Err(KuraError::Ai("公司资料格式无效".into()));
            }
        }
    }
    Ok(BusinessRuleInput {
        include_any,
        exclude,
    })
}

/// Validate and NFKC-ground a parsed [`BusinessDecision`] against `position` fields.
pub fn validate_business_decision(
    value: &Value,
    position: &Map<String, Value>,
    business: &BusinessRuleInput,
) -> Result<BusinessDecision, InvalidJobReview> {
    let err = || InvalidJobReview("业务复核缺少可核对的来源依据，本岗位未投递".into());
    let obj = value.as_object().ok_or_else(err)?;
    let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    keys.sort_unstable();
    if keys != ["decision", "evidence", "matched_business", "reason"] {
        return Err(err());
    }
    let decision = obj.get("decision").and_then(Value::as_str).ok_or_else(err)?;
    if !matches!(decision, "matched" | "rejected" | "uncertain") {
        return Err(err());
    }
    if !valid_text(obj.get("reason"), 1, 500) {
        return Err(err());
    }
    let matched_business = obj
        .get("matched_business")
        .and_then(Value::as_str)
        .ok_or_else(err)?;
    if decision == "matched" && !business.include_any.is_empty() {
        if !business.include_any.iter().any(|b| b == matched_business) {
            return Err(err());
        }
    } else if !matched_business.is_empty() {
        return Err(err());
    }
    let ev_arr = obj.get("evidence").and_then(Value::as_array).ok_or_else(err)?;
    if ev_arr.len() > 5 {
        return Err(err());
    }
    let mut evidence = Vec::with_capacity(ev_arr.len());
    for item in ev_arr {
        let ev_obj = item.as_object().ok_or_else(err)?;
        let mut ek: Vec<&str> = ev_obj.keys().map(String::as_str).collect();
        ek.sort_unstable();
        if ek != ["quote", "source"] {
            return Err(err());
        }
        let source = ev_obj.get("source").and_then(Value::as_str).ok_or_else(err)?;
        if !BUSINESS_SOURCES.contains(&source) {
            return Err(err());
        }
        let quote_val = ev_obj.get("quote");
        if !valid_text(quote_val, 2, 500) {
            return Err(err());
        }
        let quote = quote_val.and_then(Value::as_str).unwrap_or("");
        let field_text = position
            .get(source)
            .and_then(Value::as_str)
            .unwrap_or("");
        if !compact(field_text).contains(&compact(quote)) {
            return Err(err());
        }
        evidence.push(BusinessEvidence {
            source: source.to_string(),
            quote: quote.to_string(),
        });
    }
    if decision != "uncertain"
        && (evidence.is_empty() || evidence.iter().all(|e| e.source == "company"))
    {
        return Err(err());
    }
    Ok(BusinessDecision {
        decision: decision.to_string(),
        matched_business: matched_business.to_string(),
        reason: obj["reason"].as_str().unwrap_or("").to_string(),
        evidence,
    })
}

/// Validate and NFKC-ground a model JSON response for `classifyJob`.
pub fn validate_review_response(
    result: &Value,
    roles: &[String],
    position: &Map<String, Value>,
    business: Option<&BusinessRuleInput>,
) -> Result<JobDecision, InvalidJobReview> {
    let choice = result
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_object);
    let Some(choice) = choice else {
        return Err(InvalidJobReview("岗位复核未完整返回，本岗位未投递".into()));
    };
    let finish_reason = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .unwrap_or("");
    let has_tool_calls = choice
        .get("message")
        .and_then(|m| m.get("tool_calls"))
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    if finish_reason != "stop" || has_tool_calls {
        return Err(InvalidJobReview("岗位复核未完整返回，本岗位未投递".into()));
    }
    let content = choice
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let review: Value = serde_json::from_str(content)
        .map_err(|_| InvalidJobReview("岗位复核返回格式无效".into()))?;
    let obj = review
        .as_object()
        .ok_or_else(|| InvalidJobReview("岗位复核缺少可核对的职责依据，本岗位未投递".into()))?;

    let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let expected_keys: &[&str] = if business.is_some() {
        &["business", "decision", "evidence", "matched_role", "reason"]
    } else {
        &["decision", "evidence", "matched_role", "reason"]
    };
    if keys != expected_keys {
        return Err(InvalidJobReview(
            "岗位复核缺少可核对的职责依据，本岗位未投递".into(),
        ));
    }

    let decision = obj
        .get("decision")
        .and_then(Value::as_str)
        .ok_or_else(|| InvalidJobReview("岗位复核缺少可核对的职责依据，本岗位未投递".into()))?;
    if !matches!(decision, "matched" | "rejected" | "uncertain") {
        return Err(InvalidJobReview(
            "岗位复核缺少可核对的职责依据，本岗位未投递".into(),
        ));
    }
    if !valid_text(obj.get("reason"), 1, 500) {
        return Err(InvalidJobReview(
            "岗位复核缺少可核对的职责依据，本岗位未投递".into(),
        ));
    }
    let matched_role = obj
        .get("matched_role")
        .and_then(Value::as_str)
        .ok_or_else(|| InvalidJobReview("岗位复核缺少可核对的职责依据，本岗位未投递".into()))?;
    if decision == "matched" {
        if !roles.iter().any(|r| r == matched_role) {
            return Err(InvalidJobReview(
                "岗位复核缺少可核对的职责依据，本岗位未投递".into(),
            ));
        }
    } else if !matched_role.is_empty() {
        return Err(InvalidJobReview(
            "岗位复核缺少可核对的职责依据，本岗位未投递".into(),
        ));
    }

    let ev_arr = obj
        .get("evidence")
        .and_then(Value::as_array)
        .ok_or_else(|| InvalidJobReview("岗位复核缺少可核对的职责依据，本岗位未投递".into()))?;
    if ev_arr.len() > 3 || (decision != "uncertain" && ev_arr.is_empty()) {
        return Err(InvalidJobReview(
            "岗位复核缺少可核对的职责依据，本岗位未投递".into(),
        ));
    }
    let desc_compact = compact(
        position
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    let mut evidence = Vec::with_capacity(ev_arr.len());
    for item in ev_arr {
        if !valid_text(Some(item), 5, 500) {
            return Err(InvalidJobReview(
                "岗位复核缺少可核对的职责依据，本岗位未投递".into(),
            ));
        }
        let quote = item.as_str().unwrap_or("");
        if !desc_compact.contains(&compact(quote)) {
            return Err(InvalidJobReview(
                "岗位复核缺少可核对的职责依据，本岗位未投递".into(),
            ));
        }
        evidence.push(quote.to_string());
    }

    let biz_decision = if let Some(biz_rule) = business {
        let biz_val = obj.get("business").ok_or_else(|| {
            InvalidJobReview("业务复核缺少可核对的来源依据，本岗位未投递".into())
        })?;
        Some(validate_business_decision(biz_val, position, biz_rule)?)
    } else {
        None
    };

    Ok(JobDecision {
        decision: decision.to_string(),
        matched_role: matched_role.to_string(),
        reason: obj["reason"].as_str().unwrap_or("").to_string(),
        evidence,
        business: biz_decision,
    })
}

/// Run `classifyJob` with `temperature: 0` and exactly 1 retry on invalid/ungrounded review output.
pub(crate) async fn classify_job_with_client(
    client: &OpenAiCompatClient,
    llm_config: &LlmConfig,
    payload: &Value,
    request_id: &str,
    timeout: Duration,
) -> Result<(JobDecision, Map<String, Value>), KuraError> {
    validate_model_params(llm_config)?;

    let roles_arr = payload
        .get("roles")
        .and_then(Value::as_array)
        .ok_or_else(|| KuraError::Ai("岗位复核参数无效，请检查目标岗位与职位描述".into()))?;
    if roles_arr.is_empty() || roles_arr.len() > 20 {
        return Err(KuraError::Ai("岗位复核参数无效，请检查目标岗位与职位描述".into()));
    }
    let mut role_set = HashSet::new();
    let mut roles = Vec::with_capacity(roles_arr.len());
    for item in roles_arr {
        let s = item
            .as_str()
            .ok_or_else(|| KuraError::Ai("岗位复核参数无效，请检查目标岗位与职位描述".into()))?;
        if s.trim().is_empty()
            || s.chars().count() > 100
            || s != s.trim()
            || !role_set.insert(s.to_string())
        {
            return Err(KuraError::Ai("岗位复核参数无效，请检查目标岗位与职位描述".into()));
        }
        roles.push(s.to_string());
    }

    let job_val = payload
        .get("job")
        .ok_or_else(|| KuraError::Ai("岗位复核参数无效，请检查目标岗位与职位描述".into()))?;
    if !valid_text(job_val.get("title"), 1, 500)
        || !valid_text(job_val.get("company"), 1, 500)
        || !valid_text(job_val.get("description"), 1, 50_000)
    {
        return Err(KuraError::Ai("岗位复核参数无效，请检查目标岗位与职位描述".into()));
    }

    let employment = match payload.get("employment") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let emp = v
                .as_str()
                .ok_or_else(|| KuraError::Ai("求职类型无效".into()))?;
            let plat = job_val
                .get("platform")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !matches!(plat, "boss" | "zhaopin" | "liepin" | "job51" | "job58" | "yupao")
                || !matches!(emp, "实习" | "全职" | "兼职")
            {
                return Err(KuraError::Ai("求职类型无效".into()));
            }
            Some(emp.to_string())
        }
    };

    let business = match payload.get("business") {
        None | Some(Value::Null) => None,
        Some(v) => Some(validate_business_params(v, job_val)?),
    };

    let mut pos = Map::new();
    let base_keys = [
        "title",
        "company",
        "description",
        "location",
        "salary",
        "experience",
        "education",
        "tags",
        "platform",
    ];
    for key in base_keys {
        let s = job_val.get(key).and_then(Value::as_str).unwrap_or("");
        pos.insert(key.into(), json!(s));
    }
    if business.is_some() {
        for key in ["company_industry", "company_description"] {
            let s = job_val.get(key).and_then(Value::as_str).unwrap_or("");
            pos.insert(key.into(), json!(s));
        }
    }
    let pos_limit = if business.is_some() { 76_000 } else { 60_000 };
    if serde_json::to_string(&Value::Object(pos.clone()))
        .unwrap_or_default()
        .chars()
        .count()
        > pos_limit
    {
        return Err(KuraError::Ai("职位资料过长，未进行岗位复核".into()));
    }

    let mut sys_messages = vec![json!({ "role": "system", "content": JOB_REVIEW_PROMPT })];
    if employment.is_some() {
        sys_messages.push(json!({ "role": "system", "content": JOB_REVIEW_EMPLOYMENT_PROMPT }));
    }
    if business.is_some() {
        sys_messages.push(json!({ "role": "system", "content": BUSINESS_REVIEW_PROMPT }));
    }
    let mut user_obj = Map::new();
    user_obj.insert("roles".into(), json!(roles));
    user_obj.insert("job".into(), Value::Object(pos.clone()));
    if let Some(words) = payload.get("resume_focus").and_then(Value::as_array) {
        if words.is_empty() || words.len() > 50 ||
            words.iter().any(|w| !valid_text(Some(w),1,100)) {
            return Err(KuraError::Ai("简历匹配词无效，未进行岗位复核".into()));
        }
        user_obj.insert("resume_focus".into(),json!(words));
        sys_messages.push(json!({
            "role":"system",
            "content":"resume_focus 是用户选择且简历与职位均出现的职业词，只作为判断工作方向的辅助资料。结合职责核对这些词是否用于目标岗位本身。如果只在描述其他协作岗位时出现，或主要职责偏离求职方向，请拒绝。不能仅凭词语重合通过。不要推测求职者能力，证据仍须逐字摘自职位描述。"
        }));
    }
    if let Some(emp) = &employment {
        user_obj.insert("employment".into(), json!(emp));
    }
    if let Some(biz) = &business {
        user_obj.insert("business".into(), json!(biz));
    }
    let user_msg = json!({
        "role": "user",
        "content": serde_json::to_string(&Value::Object(user_obj)).unwrap_or_default()
    });

    let mut usage_totals = Map::new();
    let mut missing_usage = HashSet::new();

    for attempt in 0..2 {
        let mut msgs = sys_messages.clone();
        if attempt == 1 {
            msgs.push(json!({ "role": "system", "content": JOB_REVIEW_RETRY_PROMPT }));
        }
        msgs.push(user_msg.clone());
        let body = client.build_chat_body(llm_config, Value::Array(msgs), 0.0, true)?;
        let raw = client
            .request_json(
                llm_config,
                request_id,
                "/chat/completions",
                Some(&body),
                Some(timeout),
            )
            .await?;
        let step_usage = extract_usage(&raw);
        for key in ["prompt_tokens", "completion_tokens", "total_tokens"] {
            if let Some(n) = step_usage.get(key).and_then(Value::as_u64) {
                if !missing_usage.contains(key) {
                    let prev = usage_totals.get(key).and_then(Value::as_u64).unwrap_or(0);
                    usage_totals.insert(key.into(), json!(prev + n));
                }
            } else {
                missing_usage.insert(key);
                usage_totals.remove(key);
            }
        }
        match validate_review_response(&raw, &roles, &pos, business.as_ref()) {
            Ok(review) => return Ok((review, usage_totals)),
            Err(err) if attempt == 1 => return Err(KuraError::Ai(err.to_string())),
            Err(_) => continue,
        }
    }
    Err(KuraError::Ai("岗位复核未完整返回，本岗位未投递".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfkc_evidence_grounding_accepts_radicals_and_fullwidth() {
        let mut pos = Map::new();
        pos.insert(
            "description".into(),
            json!("负责 ⼯作系统维护，熟悉Ｌｉｎｕｘ排障与部署。"),
        );
        let roles = vec!["运维工程师".to_string()];
        let resp = json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {
                    "content": json!({
                        "decision": "matched",
                        "matched_role": "运维工程师",
                        "reason": "匹配运维职责",
                        "evidence": ["负责工作系统维护，熟悉Linux排障"]
                    }).to_string()
                }
            }]
        });
        let decision = validate_review_response(&resp, &roles, &pos, None).unwrap();
        assert_eq!(decision.decision, "matched");
    }

    #[test]
    fn business_evidence_rejects_company_name_only() {
        let mut pos = Map::new();
        pos.insert("title".into(), json!("后端工程师"));
        pos.insert("company".into(), json!("环球留学咨询有限公司"));
        pos.insert("description".into(), json!("负责后台接口开发"));
        pos.insert("company_industry".into(), json!("教育"));
        pos.insert("company_description".into(), json!(""));
        let biz = BusinessRuleInput {
            include_any: vec!["留学".into()],
            exclude: vec![],
        };
        let bad = json!({
            "decision": "matched",
            "matched_business": "留学",
            "reason": "公司名含留学",
            "evidence": [{ "source": "company", "quote": "环球留学" }]
        });
        assert!(validate_business_decision(&bad, &pos, &biz).is_err());

        // Adding industry/description quote passes.
        pos.insert("company_description".into(), json!("主营出国留学与雅思培训服务"));
        let good = json!({
            "decision": "matched",
            "matched_business": "留学",
            "reason": "公司介绍明确主营出国留学",
            "evidence": [{ "source": "company_description", "quote": "主营出国留学" }]
        });
        assert!(validate_business_decision(&good, &pos, &biz).is_ok());
    }

    #[test]
    fn title_rejection_only_prunes_when_all_targets_technical() {
        let mut job = Job::new("1", "销售工程师", "示例", "https://www.zhipin.com/job_detail/1.html");
        assert!(title_rejection(&job, &["运维工程师".into()]).is_some());
        assert!(title_rejection(&job, &["运维工程师".into(), "售前工程师".into()]).is_none());
        job.title = "技术支持（无销售指标）".into();
        assert!(title_rejection(&job, &["运维工程师".into()]).is_none());
    }

    #[test]
    fn validate_targets_rejects_generic_role_in_precise_mode() {
        let mut cfg = Config::default();
        cfg.match_config.mode = MatchMode::Precise;
        cfg.match_config.target_roles = vec!["工程师".into()];
        assert!(validate_targets(&cfg).is_err());

        cfg.match_config.target_roles = vec!["实习生".into()];
        assert!(validate_targets(&cfg).is_err());
        cfg.search.filters.insert("求职类型".into(), "实习".into());
        assert!(validate_targets(&cfg).is_ok());
    }
}
