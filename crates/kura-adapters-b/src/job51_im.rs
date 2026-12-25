//! Optional HMAC-SHA256 client for 51job's IM API and message/notice helpers.
//!
//! ZERO secrets are embedded in source code. Users who want optional IM greeting/reply
//! support provide their own configuration via `KURA_JOB51_IM_SECRET_PATH` (a JSON file
//! containing `domain`, `key`, `api_key`, and optional `fromDomain`) or via environment
//! variables (`KURA_JOB51_IM_DOMAIN`, `KURA_JOB51_IM_KEY`, `KURA_JOB51_IM_API_KEY`,
//! optional `KURA_JOB51_IM_FROM_DOMAIN`).
//! When unconfigured, IM greeting cleanly degrades to disabled while resume delivery
//! keeps working normally.

use std::collections::HashMap;
use std::path::Path;

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;
use url::form_urlencoded;

type HmacSha256 = Hmac<Sha256>;

pub const MAX_TEXT: usize = 2000;
pub const MAX_PEERS: usize = 50;
pub const DEFAULT_FROM_DOMAIN: &str = "51job_weixin_wxapp";
pub const UNREADABLE: &str = "[非文字或过长消息，需到浏览器查看]";

/// 51job's own status notices (resume sent, resume marked unsuitable).
pub const NOTICES: &[&str] = &["8"];

pub const ENV_SECRET_PATH: &str = "KURA_JOB51_IM_SECRET_PATH";
pub const ENV_DOMAIN: &str = "KURA_JOB51_IM_DOMAIN";
pub const ENV_KEY: &str = "KURA_JOB51_IM_KEY";
pub const ENV_API_KEY: &str = "KURA_JOB51_IM_API_KEY";
pub const ENV_FROM_DOMAIN: &str = "KURA_JOB51_IM_FROM_DOMAIN";

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Job51ImSecrets {
    pub domain: String,
    pub key: String,
    pub api_key: String,
    #[serde(rename = "fromDomain", default)]
    pub from_domain: Option<Job51FromDomain>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Job51FromDomain {
    Single(String),
    Map(HashMap<String, String>),
}

impl Job51ImSecrets {
    pub fn is_valid(&self) -> bool {
        !self.domain.trim().is_empty()
            && !self.key.trim().is_empty()
            && !self.api_key.trim().is_empty()
    }

    pub fn from_domain_tag(&self) -> &str {
        match &self.from_domain {
            Some(Job51FromDomain::Single(s)) if !s.trim().is_empty() => s.trim(),
            Some(Job51FromDomain::Map(map)) => map
                .get("51job")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or(DEFAULT_FROM_DOMAIN),
            _ => DEFAULT_FROM_DOMAIN,
        }
    }

    /// Load optional user-provided secrets from a specific JSON file path.
    pub fn load_from_file(path: &Path) -> Option<Self> {
        let raw = std::fs::read_to_string(path).ok()?;
        let parsed: Self = serde_json::from_str(&raw).ok()?;
        parsed.is_valid().then_some(parsed)
    }

    /// Load optional user-provided secrets from environment variables.
    /// Priority: `KURA_JOB51_IM_SECRET_PATH` JSON file, then individual env vars.
    /// Never reads any embedded secret or default private file in the repository.
    pub fn load_from_env() -> Option<Self> {
        if let Ok(path) = std::env::var(ENV_SECRET_PATH) {
            let trimmed = path.trim();
            if !trimmed.is_empty() {
                if let Some(loaded) = Self::load_from_file(Path::new(trimmed)) {
                    return Some(loaded);
                }
            }
        }
        let domain = std::env::var(ENV_DOMAIN).ok()?.trim().to_string();
        let key = std::env::var(ENV_KEY).ok()?.trim().to_string();
        let api_key = std::env::var(ENV_API_KEY).ok()?.trim().to_string();
        let from_domain = std::env::var(ENV_FROM_DOMAIN)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(Job51FromDomain::Single);
        let candidate = Self {
            domain,
            key,
            api_key,
            from_domain,
        };
        candidate.is_valid().then_some(candidate)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedRequest {
    pub url: String,
    pub method: String,
    pub body: Value,
    pub sign: String,
}

fn encode_query(params: &Value) -> String {
    let Some(obj) = params.as_object() else {
        return String::new();
    };
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    for (k, v) in obj {
        let val = match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        serializer.append_pair(k, &val);
    }
    serializer.finish()
}

/// Mirror `job51-im.cjs` `signedRequest`: build signed path then HMAC-SHA256(`query[+body]`).
pub fn signed_request_at(
    secrets: &Job51ImSecrets,
    method: &str,
    path_name: &str,
    params: &Value,
    timestamp: u64,
) -> SignedRequest {
    let method_upper = method.to_ascii_uppercase();
    let trimmed_path = path_name.trim_start_matches('/');
    let mut query = format!(
        "/{trimmed_path}?api_key={}&timestamp={timestamp}",
        secrets.api_key.trim()
    );
    let body = if params.is_null() {
        json!({})
    } else {
        params.clone()
    };
    if method_upper == "GET" {
        let encoded = encode_query(&body);
        if !encoded.is_empty() {
            query.push('&');
            query.push_str(&encoded);
        }
    }
    let mut sign_base = query.clone();
    if method_upper == "POST" {
        sign_base.push_str(&serde_json::to_string(&body).unwrap_or_else(|_| "{}".to_string()));
    }
    let mut mac =
        HmacSha256::new_from_slice(secrets.key.trim().as_bytes()).expect("HMAC accepts any key");
    mac.update(sign_base.as_bytes());
    let sign = hex::encode(mac.finalize().into_bytes());
    let domain = secrets.domain.trim().trim_end_matches('/');
    SignedRequest {
        url: format!("{domain}{query}"),
        method: method_upper,
        body,
        sign,
    }
}

/// Optional IM status check. Cleanly reports unconfigured state without panicking or failing apply.
pub fn missing_secrets_reason() -> &'static str {
    "缺少前程无忧 IM 本地配置（请通过 KURA_JOB51_IM_SECRET_PATH 或 KURA_JOB51_IM_* 环境变量提供），打招呼与回复发送已停用"
}

pub fn im_configured() -> bool {
    Job51ImSecrets::load_from_env().is_some()
}

/// Map a `job51Greet` / `job51Reply` bridge result to `(status, note)`.
pub fn im_result(result: Option<&Value>, what: &str) -> (String, String) {
    let map = result.and_then(|v| v.as_object());
    let reason = map
        .and_then(|m| m.get("reason"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().chars().take(200).collect::<String>())
        .unwrap_or_default();
    let ok = map
        .and_then(|m| m.get("ok"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if ok {
        let key = map
            .and_then(|m| m.get("msgKey"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().chars().take(100).collect::<String>())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "未返回".to_string());
        return (
            "sent".to_string(),
            format!("前程无忧消息接口确认{what}已发送（msgKey：{key}）"),
        );
    }
    let dispatched = map
        .and_then(|m| m.get("dispatched"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !dispatched {
        let why = if reason.is_empty() {
            "消息通道未就绪"
        } else {
            &reason
        };
        return (
            "not_sent".to_string(),
            format!("前程无忧{what}未发送：{why}"),
        );
    }
    let why = if reason.is_empty() {
        "接口未返回成功"
    } else {
        &reason
    };
    (
        "unknown".to_string(),
        format!("前程无忧{what}已提交但未确认送达（{why}）；不会自动重发"),
    )
}

/// Extract the `type` field of a Tencent IM custom message's JSON `data`.
pub fn custom_type(data: Option<&str>) -> String {
    let Some(raw) = data else {
        return String::new();
    };
    let Ok(parsed) = serde_json::from_str::<Value>(raw) else {
        return String::new();
    };
    match parsed.get("type") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// Normalized chat turn produced from Tencent IM rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImTurn {
    pub role: String,
    pub content: String,
    pub supported: bool,
    pub id: String,
}

/// Convert Tencent IM messages to reply bubbles, dropping 51job status notices (`type == "8"`).
pub fn im_messages(rows: &[Value]) -> Vec<ImTurn> {
    let mut out = Vec::new();
    for row in rows {
        let Some(obj) = row.as_object() else {
            continue;
        };
        let kind = obj.get("kind").and_then(|v| v.as_str()).unwrap_or("");
        if kind == "custom" {
            let data = obj.get("data").and_then(|v| v.as_str());
            let ct = custom_type(data);
            if NOTICES.contains(&ct.as_str()) {
                continue;
            }
        }
        let text = obj.get("text").and_then(|v| v.as_str()).unwrap_or("");
        let trimmed = text.trim();
        let supported = kind == "text" && !trimmed.is_empty() && text.chars().count() <= 4000;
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

/// The job ID of the newest job card in a conversation, as 51job's app reads it.
pub fn card_job_id(messages: &[Value]) -> String {
    for msg in messages.iter().rev() {
        let Some(obj) = msg.as_object() else {
            continue;
        };
        if obj.get("kind").and_then(|v| v.as_str()) != Some("custom") {
            continue;
        }
        let Some(data_str) = obj.get("data").and_then(|v| v.as_str()) else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<Value>(data_str) else {
            continue;
        };
        let job_id_val = parsed.get("data").and_then(|d| d.get("jobId"));
        match job_id_val {
            Some(Value::String(s)) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => {
                return s.clone();
            }
            Some(Value::Number(n)) if n.is_u64() => {
                return n.to_string();
            }
            _ => continue,
        }
    }
    String::new()
}

/// Validate a 51job IM ID format (`[A-Za-z0-9_.@-]{1,100}`).
pub fn valid_im_id(value: &str) -> bool {
    let len = value.len();
    (1..=100).contains(&len)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'@' | b'-'))
}

/// Validate a numeric ID string (`[0-9]{1,20}`).
pub fn valid_numeric_id(value: &str) -> bool {
    (1..=20).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit())
}
