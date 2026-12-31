//! Pure Rust state machines for all 6 platform CDP `Network.*` passive observers.
//!
//! Ported with strict parity from:
//! - `desktop/zhaopin-list.cjs`
//! - `desktop/liepin-list-capture.cjs`
//! - `desktop/job51-list.cjs`
//! - `desktop/job58-capture.cjs`
//! - `desktop/job58-im-capture.cjs`
//! - `desktop/yupao-capture.cjs`
//!
//! Plus a lightweight passive observer for BOSS直聘 (`/wapi/zpgeek/` risk codes `{36, 37}`).
//!
//! All state machines are strictly passive: they never issue site requests, never expose
//! raw response bodies, headers, cookies, tracking tokens, or viewer self IDs.

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use url::Url;

use crate::tim_reader::TimCredentials;

/// Decode standard base64 (with optional ASCII whitespace) without extra crate dependencies.
pub fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if !bytes.len().is_multiple_of(4) {
        return Err("invalid base64 length".into());
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.as_chunks::<4>().0 {
        let a = val(chunk[0]).ok_or_else(|| "invalid base64 char".to_string())?;
        let b = val(chunk[1]).ok_or_else(|| "invalid base64 char".to_string())?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2]).ok_or_else(|| "invalid base64 char".to_string())?;
            out.push(((b & 0x0f) << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3]).ok_or_else(|| "invalid base64 char".to_string())?;
                out.push(((c & 0x03) << 6) | d);
            }
        } else if chunk[3] != b'=' {
            return Err("invalid base64 padding".into());
        }
    }
    Ok(out)
}

/// Decode a CDP `Network.getResponseBody` response respecting `max_bytes`.
pub fn decode_cdp_body(body: &str, base64_encoded: bool, max_bytes: usize) -> Option<String> {
    let max_len = if base64_encoded {
        (4 * max_bytes) / 3 + 4
    } else {
        max_bytes
    };
    if body.len() > max_len {
        return None;
    }
    let decoded = if base64_encoded {
        let bytes = decode_base64(body).ok()?;
        String::from_utf8(bytes).ok()?
    } else {
        body.to_string()
    };
    if decoded.len() > max_bytes {
        return None;
    }
    Some(decoded)
}

/// Action requested by a capture state machine after handling a CDP `Network.*` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureAction {
    None,
    FetchPostData { request_id: String },
    FetchResponseBody { request_id: String, max_bytes: usize },
}

fn parse_https_url(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return None;
    }
    Some(url)
}

fn is_xhr_or_fetch(event_type: &str) -> bool {
    matches!(event_type, "XHR" | "Fetch")
}

fn is_json_mime(mime: &str) -> bool {
    mime.to_ascii_lowercase().contains("json")
}

fn clip_str(value: &str, limit: usize) -> String {
    value.chars().take(limit).collect()
}

fn clean_label(value: Option<&Value>) -> String {
    let Some(s) = value.and_then(Value::as_str) else {
        return String::new();
    };
    s.chars()
        .filter(|c| !(*c <= '\u{001f}' || *c == '\u{007f}'))
        .collect::<String>()
        .trim()
        .chars()
        .take(50)
        .collect()
}

fn json_int(value: Option<&Value>, max_digits: usize) -> Option<i64> {
    match value? {
        Value::Number(n) => {
            let v = n.as_i64()?;
            if v.unsigned_abs() <= 9_007_199_254_740_991 {
                Some(v)
            } else {
                None
            }
        }
        Value::String(s) => {
            let digits = s.strip_prefix('-').unwrap_or(s);
            if !digits.is_empty()
                && digits.len() <= max_digits
                && digits.bytes().all(|b| b.is_ascii_digit())
            {
                s.parse::<i64>().ok()
            } else {
                None
            }
        }
        _ => None,
    }
}

fn digits_str(value: Option<&Value>, min_len: usize, max_len: usize) -> String {
    let raw = match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => match n.as_u64() {
            Some(v) if v > 0 && v <= 9_007_199_254_740_991 => v.to_string(),
            _ => return String::new(),
        },
        _ => return String::new(),
    };
    if raw.len() >= min_len && raw.len() <= max_len && raw.bytes().all(|b| b.is_ascii_digit()) {
        raw
    } else {
        String::new()
    }
}

// ============================================================================
// 1. BOSS直聘 (passive WAPI risk/list observer)
// ============================================================================

pub const BOSS_MAX_BODY: usize = 2 * 1024 * 1024;
pub const BOSS_RISK_CODES: [i64; 2] = [36, 37];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BossRiskSignal {
    pub seq: u64,
    pub path: String,
    pub code: i64,
    pub message: String,
}

#[derive(Debug, Default)]
pub struct BossCapture {
    frame_id: Option<String>,
    sequence: u64,
    pending: HashMap<String, String>,
    pub risk: Option<BossRiskSignal>,
    pub signals: Vec<BossRiskSignal>,
}

impl BossCapture {
    pub fn start(&mut self, frame_id: String) {
        self.reset();
        self.frame_id = Some(frame_id);
    }

    pub fn reset(&mut self) {
        self.pending.clear();
        self.risk = None;
        self.signals.clear();
    }

    pub fn stop(&mut self) {
        self.frame_id = None;
        self.reset();
    }

    pub fn on_event(&mut self, method: &str, event: &Value) -> CaptureAction {
        let Some(ref frame_id) = self.frame_id else {
            return CaptureAction::None;
        };
        let req_id = event
            .get("requestId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        match method {
            "Network.requestWillBeSent" => {
                self.pending.remove(&req_id);
                let ev_frame = event.get("frameId").and_then(Value::as_str).unwrap_or("");
                let ev_type = event.get("type").and_then(Value::as_str).unwrap_or("");
                let url = event
                    .pointer("/request/url")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if ev_frame == frame_id && is_xhr_or_fetch(ev_type) {
                    if let Some(parsed) = parse_https_url(url) {
                        if parsed.host_str() == Some("www.zhipin.com")
                            && parsed.path().starts_with("/wapi/zpgeek/")
                        {
                            self.pending.insert(req_id, parsed.path().to_string());
                        }
                    }
                }
                CaptureAction::None
            }
            "Network.responseReceived" => {
                if let Some(path) = self.pending.get(&req_id) {
                    let status = event
                        .pointer("/response/status")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    let mime = event
                        .pointer("/response/mimeType")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if status != 200 || !is_json_mime(mime) || path.is_empty() {
                        self.pending.remove(&req_id);
                    }
                }
                CaptureAction::None
            }
            "Network.loadingFailed" => {
                self.pending.remove(&req_id);
                CaptureAction::None
            }
            "Network.loadingFinished" => {
                if !self.pending.contains_key(&req_id) {
                    return CaptureAction::None;
                }
                let encoded_len = event
                    .get("encodedDataLength")
                    .and_then(Value::as_f64)
                    .unwrap_or(f64::INFINITY);
                if encoded_len >= 0.0 && encoded_len <= BOSS_MAX_BODY as f64 {
                    CaptureAction::FetchResponseBody {
                        request_id: req_id,
                        max_bytes: BOSS_MAX_BODY,
                    }
                } else {
                    self.pending.remove(&req_id);
                    CaptureAction::None
                }
            }
            _ => CaptureAction::None,
        }
    }

    pub fn finish_body(&mut self, request_id: &str, body: &str, base64_encoded: bool) {
        let Some(path) = self.pending.remove(request_id) else {
            return;
        };
        let Some(decoded) = decode_cdp_body(body, base64_encoded, BOSS_MAX_BODY) else {
            return;
        };
        let Ok(payload) = serde_json::from_str::<Value>(&decoded) else {
            return;
        };
        let Some(code) = json_int(payload.get("code"), 9) else {
            return;
        };
        if BOSS_RISK_CODES.contains(&code) {
            let msg = payload
                .get("message")
                .and_then(Value::as_str)
                .map(|s| clip_str(s, 200))
                .unwrap_or_default();
            self.sequence += 1;
            let signal = BossRiskSignal {
                seq: self.sequence,
                path,
                code,
                message: msg,
            };
            if self.risk.is_none() {
                self.risk = Some(signal.clone());
            }
            self.signals.push(signal);
            if self.signals.len() > 20 {
                let drop_n = self.signals.len() - 20;
                self.signals.drain(0..drop_n);
            }
        }
    }
}

// ============================================================================
// 2. 智联招聘 (zhaopin-list.cjs)
// ============================================================================

pub const ZHAOPIN_MAX_BODY: usize = 2 * 1024 * 1024;
pub const ZHAOPIN_MAX_JOBS: usize = 250;

pub fn zhaopin_list_page(value: &str) -> Option<String> {
    let url = Url::parse(value).ok()?;
    if url.scheme() == "https"
        && url.host_str() == Some("www.zhaopin.com")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
    {
        let path = url.path();
        if path == "/jobs"
            || path.starts_with("/jobs/")
            || path == "/sou"
            || path.starts_with("/sou/")
        {
            return Some(url.to_string());
        }
    }
    None
}

pub fn zhaopin_list_endpoint(value: &str, page_url: &str) -> bool {
    let Some(url) = parse_https_url(value) else {
        return false;
    };
    let host = url.host_str().unwrap_or("");
    let host_ok = host == "zhaopin.com"
        || host == "zhaopin.cn"
        || host.ends_with(".zhaopin.com")
        || host.ends_with(".zhaopin.cn");
    if !host_ok {
        return false;
    }
    let path = url.path();
    if path == "/c/i/search/positions" || path == "/c/i/search/positions/" {
        return true;
    }
    let Ok(page) = Url::parse(page_url) else {
        return false;
    };
    let has_kw = page.query_pairs().any(|(k, _)| k == "kw");
    let is_search_mode = page
        .query_pairs()
        .any(|(k, v)| k == "pageMode" && v == "search");
    if has_kw || is_search_mode {
        return false;
    }
    matches!(
        path,
        "/c/i/position/recommend-tag"
            | "/c/i/position/recommend-tag/"
            | "/c/i/position/recommend-tag-newest"
            | "/c/i/position/recommend-tag-newest/"
    )
}

pub fn zhaopin_position_link(raw: Option<&Value>) -> String {
    let Some(s) = raw.and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        return String::new();
    };
    let base = match Url::parse("https://www.zhaopin.com") {
        Ok(b) => b,
        Err(_) => return "invalid:".into(),
    };
    let Ok(url) = base.join(s) else {
        return "invalid:".into();
    };
    if !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || !matches!(url.scheme(), "http" | "https")
        || !matches!(
            url.host_str(),
            Some("www.zhaopin.com" | "jobs.zhaopin.com")
        )
    {
        return "invalid:".into();
    }
    format!(
        "{}://{}{}",
        url.scheme(),
        url.host_str().unwrap_or(""),
        url.path()
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZhaopinIdentity {
    pub name: String,
    pub company_name: String,
    pub number: String,
    pub job_id: String,
    pub position_url: String,
    #[serde(rename = "positionURL")]
    pub position_url_upper: String,
}

/// Extract public position identities from a Zhaopin search/recommend response body.
pub fn zhaopin_identities(body: &str) -> Vec<ZhaopinIdentity> {
    let Ok(payload) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    let list_opt = payload
        .pointer("/data/list")
        .or_else(|| payload.pointer("/data/data/list"))
        .or_else(|| payload.get("positionList"));
    let Some(list) = list_opt.and_then(Value::as_array) else {
        return Vec::new();
    };
    // Never truncate a result set and accidentally turn duplicate names into a unique match.
    if list.len() > ZHAOPIN_MAX_JOBS {
        return Vec::new();
    }
    let id_of = |v: Option<&Value>| -> String {
        match v {
            Some(Value::String(s)) if s.len() <= 128 => s.clone(),
            Some(Value::Number(n)) => match n.as_u64() {
                Some(num) if num > 0 && num <= 9_007_199_254_740_991 => num.to_string(),
                _ => String::new(),
            },
            _ => String::new(),
        }
    };
    let mut out = Vec::with_capacity(list.len());
    for job in list {
        let Some(name) = job.get("name").and_then(Value::as_str) else {
            return Vec::new();
        };
        let Some(company) = job.get("companyName").and_then(Value::as_str) else {
            return Vec::new();
        };
        if name.chars().count() > 250 || company.chars().count() > 250 {
            return Vec::new();
        }
        out.push(ZhaopinIdentity {
            name: name.to_string(),
            company_name: company.to_string(),
            number: id_of(job.get("number")),
            job_id: id_of(job.get("jobId")),
            position_url: zhaopin_position_link(job.get("positionUrl")),
            position_url_upper: zhaopin_position_link(job.get("positionURL")),
        });
    }
    out
}

#[derive(Debug, Clone)]
struct ZhaopinCurrent {
    request_id: String,
    page: String,
    valid: bool,
    rows: Vec<ZhaopinIdentity>,
}

#[derive(Debug, Default)]
pub struct ZhaopinListCapture {
    frame_id: Option<String>,
    current: Option<ZhaopinCurrent>,
}

impl ZhaopinListCapture {
    pub fn start(&mut self, page_url: &str, frame_id: String) -> bool {
        self.reset();
        if zhaopin_list_page(page_url).is_none() {
            return false;
        }
        self.frame_id = Some(frame_id);
        true
    }

    pub fn reset(&mut self) {
        self.current = None;
    }

    pub fn stop(&mut self) {
        self.frame_id = None;
        self.reset();
    }

    pub fn on_event(&mut self, method: &str, event: &Value, current_url: &str) -> CaptureAction {
        let Some(frame_id) = self.frame_id.clone() else {
            return CaptureAction::None;
        };
        let req_id = event
            .get("requestId")
            .and_then(Value::as_str)
            .unwrap_or("");
        if method == "Network.requestWillBeSent" {
            if self
                .current
                .as_ref()
                .is_some_and(|c| c.request_id == req_id)
            {
                self.reset();
            }
            let doc_url = event
                .get("documentURL")
                .and_then(Value::as_str)
                .unwrap_or("");
            let ev_frame = event.get("frameId").and_then(Value::as_str).unwrap_or("");
            let ev_type = event.get("type").and_then(Value::as_str).unwrap_or("");
            let req_url = event
                .pointer("/request/url")
                .and_then(Value::as_str)
                .unwrap_or("");
            if let Some(page) = zhaopin_list_page(doc_url) {
                if ev_frame == frame_id.as_str()
                    && is_xhr_or_fetch(ev_type)
                    && page == current_url
                    && zhaopin_list_endpoint(req_url, &page)
                {
                    self.current = Some(ZhaopinCurrent {
                        request_id: req_id.to_string(),
                        page,
                        valid: false,
                        rows: Vec::new(),
                    });
                }
            }
            return CaptureAction::None;
        }

        let Some(current) = self.current.as_mut() else {
            return CaptureAction::None;
        };
        if req_id != current.request_id {
            return CaptureAction::None;
        }
        match method {
            "Network.responseReceived" => {
                let status = event
                    .pointer("/response/status")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let resp_url = event
                    .pointer("/response/url")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let mime = event
                    .pointer("/response/mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                current.valid = status == 200
                    && zhaopin_list_endpoint(resp_url, &current.page)
                    && is_json_mime(mime);
                CaptureAction::None
            }
            "Network.loadingFailed" => {
                self.reset();
                CaptureAction::None
            }
            "Network.loadingFinished" => {
                let encoded_len = event
                    .get("encodedDataLength")
                    .and_then(Value::as_f64)
                    .unwrap_or(f64::INFINITY);
                if current.valid && encoded_len <= ZHAOPIN_MAX_BODY as f64 {
                    CaptureAction::FetchResponseBody {
                        request_id: req_id.to_string(),
                        max_bytes: ZHAOPIN_MAX_BODY,
                    }
                } else {
                    CaptureAction::None
                }
            }
            _ => CaptureAction::None,
        }
    }

    pub fn finish_body(
        &mut self,
        request_id: &str,
        body: &str,
        base64_encoded: bool,
        current_url: &str,
    ) {
        let Some(current) = self.current.as_mut() else {
            return;
        };
        if current.request_id != request_id || current.page != current_url {
            return;
        }
        if let Some(decoded) = decode_cdp_body(body, base64_encoded, ZHAOPIN_MAX_BODY) {
            current.rows = zhaopin_identities(&decoded);
        }
    }

    pub fn rows(&self, expected_page: &str, current_url: &str) -> Vec<ZhaopinIdentity> {
        let Some(page) = zhaopin_list_page(current_url) else {
            return Vec::new();
        };
        if page != expected_page {
            return Vec::new();
        }
        match &self.current {
            Some(c) if c.page == page => c.rows.clone(),
            _ => Vec::new(),
        }
    }
}

// ============================================================================
// 3. 猎聘 (liepin-list-capture.cjs)
// ============================================================================

pub const LIEPIN_MAX_BODY: usize = 2 * 1024 * 1024;
pub const LIEPIN_MAX_REQUEST: usize = 64 * 1024;
pub const LIEPIN_MAX_JOBS: usize = 250;

pub const LIEPIN_QUERY_FIELDS: [&str; 20] = [
    "key",
    "dq",
    "workYearCode",
    "industry",
    "salaryCode",
    "salaryLow",
    "salaryHigh",
    "jobKind",
    "compScale",
    "compKind",
    "compStage",
    "eduLevel",
    "hrActiveTimeCode",
    "compId",
    "compName",
    "compTag",
    "suggestTag",
    "otherCity",
    "currentPage",
    "pageSize",
];

static NEXT_LIEPIN_EPOCH: AtomicU64 = AtomicU64::new(1);

fn liepin_text(value: &Value, limit: usize) -> Option<&str> {
    let s = value.as_str()?;
    if s.encode_utf16().count() <= limit && !s.contains(['\0', '\r', '\n']) {
        Some(s)
    } else {
        None
    }
}

fn liepin_marker(value: Option<&Value>) -> Option<&str> {
    let s = value?.as_str()?;
    if s.len() == 32 && s.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        Some(s)
    } else {
        None
    }
}

fn liepin_non_neg_int(value: &Value) -> Option<u64> {
    let n = value.as_u64()?;
    if n <= 9_007_199_254_740_991 {
        Some(n)
    } else {
        None
    }
}

fn liepin_identity(value: Option<&Value>) -> Option<String> {
    let s = match value? {
        Value::Number(n) => {
            let v = n.as_u64()?;
            if v == 0 || v > 9_007_199_254_740_991 {
                return None;
            }
            v.to_string()
        }
        Value::String(s) => s.clone(),
        _ => return None,
    };
    let bytes = s.as_bytes();
    if !bytes.is_empty()
        && bytes.len() <= 20
        && (b'1'..=b'9').contains(&bytes[0])
        && bytes[1..].iter().all(|b| b.is_ascii_digit())
    {
        Some(s)
    } else {
        None
    }
}

fn liepin_kind(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::Number(n) if n.as_u64() == Some(1) => Some("1".into()),
        Value::Number(n) if n.as_u64() == Some(2) => Some("2".into()),
        Value::String(s) if s == "1" || s == "2" => Some(s.clone()),
        _ => None,
    }
}

pub fn liepin_page_url(value: &str, search_only: bool) -> bool {
    let Some(url) = parse_https_url(value) else {
        return false;
    };
    let host = url.host_str().unwrap_or("");
    if search_only {
        host == "www.liepin.com" && matches!(url.path(), "/zhaopin" | "/zhaopin/")
    } else {
        matches!(host, "www.liepin.com" | "c.liepin.com")
    }
}

pub fn liepin_endpoint(value: &str) -> bool {
    let Some(url) = parse_https_url(value) else {
        return false;
    };
    url.host_str() == Some("api-c.liepin.com")
        && url.path() == "/api/com.liepin.searchfront4c.pc-search-job"
        && url.query().is_none()
        && url.fragment().is_none()
}

pub fn liepin_canonical_query(form: &Value) -> Option<BTreeMap<String, String>> {
    let obj = form.as_object()?;
    for key in obj.keys() {
        if !LIEPIN_QUERY_FIELDS.contains(&key.as_str()) && key != "city" && key != "pubTime" {
            return None;
        }
    }
    let mut query = BTreeMap::new();
    for key in LIEPIN_QUERY_FIELDS {
        let mut value = if let Some(raw) = obj.get(key) {
            if matches!(key, "currentPage" | "pageSize") {
                if let Some(n) = liepin_non_neg_int(raw) {
                    n.to_string()
                } else {
                    liepin_text(raw, 2000)?.to_string()
                }
            } else {
                liepin_text(raw, 2000)?.to_string()
            }
        } else if key == "currentPage" {
            "0".to_string()
        } else if key == "pageSize" {
            "40".to_string()
        } else {
            String::new()
        };
        if matches!(key, "currentPage" | "pageSize") {
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let num = value.parse::<u64>().ok()?;
            if num > 9_007_199_254_740_991 {
                return None;
            }
            value = num.to_string();
        }
        query.insert(key.to_string(), value);
    }
    if query.get("key")?.trim().is_empty() {
        return None;
    }
    let page_size: u64 = query.get("pageSize")?.parse().ok()?;
    if page_size < 1 || page_size > LIEPIN_MAX_JOBS as u64 {
        return None;
    }
    let city = match obj.get("city") {
        Some(v) => liepin_text(v, 2000)?.to_string(),
        None => String::new(),
    };
    let pub_time = match obj.get("pubTime") {
        Some(v) => liepin_text(v, 2000)?.to_string(),
        None => String::new(),
    };
    let dq = query.get("dq")?.clone();
    let hr_active = query.get("hrActiveTimeCode")?.clone();
    if (!city.is_empty() && !dq.is_empty() && city != dq)
        || (!pub_time.is_empty() && !hr_active.is_empty() && pub_time != hr_active)
    {
        return None;
    }
    if dq.is_empty() && !city.is_empty() {
        query.insert("dq".into(), city);
    }
    if hr_active.is_empty() && !pub_time.is_empty() {
        query.insert("hrActiveTimeCode".into(), pub_time);
    }
    let salary_code = query.get("salaryCode")?.clone();
    if salary_code.contains('$') {
        let parts: Vec<&str> = salary_code.split('$').collect();
        if parts.len() != 2
            || parts
                .iter()
                .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
        {
            return None;
        }
        let low = query.get("salaryLow")?.clone();
        let high = query.get("salaryHigh")?.clone();
        if (!low.is_empty() && low != parts[0]) || (!high.is_empty() && high != parts[1]) {
            return None;
        }
        query.insert("salaryLow".into(), parts[0].to_string());
        query.insert("salaryHigh".into(), parts[1].to_string());
        query.insert("salaryCode".into(), String::new());
    }
    Some(query)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiepinParsedRequest {
    pub query: BTreeMap<String, String>,
    pub ck_id: String,
}

pub fn liepin_parse_request(post_data: &str) -> Option<LiepinParsedRequest> {
    if post_data.len() > LIEPIN_MAX_REQUEST || post_data.encode_utf16().count() > LIEPIN_MAX_REQUEST
    {
        return None;
    }
    let payload: Value = serde_json::from_str(post_data).ok()?;
    let data = payload.get("data")?.as_object()?;
    let pass_through = data.get("passThroughForm")?.as_object()?;
    let query = liepin_canonical_query(data.get("mainSearchPcConditionForm")?)?;
    let ck_id = liepin_marker(pass_through.get("ckId"))?;
    Some(LiepinParsedRequest {
        query,
        ck_id: ck_id.to_string(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiepinJobRef {
    pub id: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub company: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub company_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub location: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub salary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiepinParsedResponse {
    pub query: BTreeMap<String, String>,
    pub count: usize,
    pub empty: bool,
    pub jobs: Vec<LiepinJobRef>,
}

fn liepin_valid_subscribe(subscribe: &Value, query: &BTreeMap<String, String>) -> bool {
    let Some(obj) = subscribe.as_object() else {
        return false;
    };
    for key in ["keyword", "qrUrl", "dqCode", "dqName", "id"] {
        if obj.get(key).and_then(|v| liepin_text(v, 2000)).is_none() {
            return false;
        }
    }
    obj.get("keyword").and_then(Value::as_str) == query.get("key").map(String::as_str)
        && obj.get("dqCode").and_then(Value::as_str) == query.get("dq").map(String::as_str)
}

fn decode_uri_component_basic(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

pub fn liepin_parse_response(
    payload: &Value,
    request: &LiepinParsedRequest,
) -> Option<LiepinParsedResponse> {
    let root = payload.as_object()?;
    if root.get("flag").and_then(Value::as_i64) != Some(1) {
        return None;
    }
    let data = root.get("data")?.as_object()?;
    let pass_through = data.get("passThroughData")?.as_object()?;
    if pass_through.get("ckId").and_then(Value::as_str) != Some(request.ck_id.as_str()) {
        return None;
    }
    let inner = data.get("data")?.as_object()?;
    let pages = data.get("pagination")?.as_object()?;
    let current_page = liepin_non_neg_int(pages.get("currentPage")?)?;
    let page_size = liepin_non_neg_int(pages.get("pageSize")?)?;
    let total_page = liepin_non_neg_int(pages.get("totalPage")?)?;
    let total_counts = liepin_non_neg_int(pages.get("totalCounts")?)?;
    let has_next = pages.get("hasNext")?.as_bool()?;
    if current_page != request.query.get("currentPage")?.parse::<u64>().ok()?
        || page_size != request.query.get("pageSize")?.parse::<u64>().ok()?
    {
        return None;
    }

    let list_slice: &[Value] = if let Some(list_val) = inner.get("jobCardList") {
        let arr = list_val.as_array()?;
        if arr.len() > LIEPIN_MAX_JOBS {
            return None;
        }
        arr.as_slice()
    } else {
        // Observed successful empty replies omit jobCardList: demand the exact zero-pagination envelope.
        let subscribe = inner.get("jobSubscribeInfo")?;
        if inner.len() != 1
            || !liepin_valid_subscribe(subscribe, &request.query)
            || total_page != 0
            || total_counts != 0
            || has_next
        {
            return None;
        }
        &[]
    };

    let mut jobs = Vec::with_capacity(list_slice.len());
    for row in list_slice {
        let row_obj = row.as_object()?;
        let job_obj = row_obj.get("job")?.as_object()?;
        let id = liepin_identity(job_obj.get("jobId"))?;
        let kind = liepin_kind(job_obj.get("jobKind"))?;
        if let Some(info_val) = row_obj.get("dataInfo") {
            if !info_val.is_null() && info_val.as_str() != Some("") {
                let info_str = liepin_text(info_val, 16 * 1024)?;
                let decoded = decode_uri_component_basic(info_str)?;
                let meta: Value = serde_json::from_str(&decoded).ok()?;
                let meta_obj = meta.as_object()?;
                if meta_obj.contains_key("jobId")
                    && liepin_identity(meta_obj.get("jobId")).as_deref() != Some(id.as_str())
                {
                    return None;
                }
                if meta_obj.contains_key("jobKind")
                    && liepin_kind(meta_obj.get("jobKind")).as_deref() != Some(kind.as_str())
                {
                    return None;
                }
                for key in ["ckId", "skId", "fkId"] {
                    if let Some(mv) = meta_obj.get(key) {
                        let ms = liepin_text(mv, 2000)?;
                        if pass_through.get(key).and_then(Value::as_str) != Some(ms) {
                            return None;
                        }
                    }
                }
            }
        }
        // The split-pane list renders no public link. Preserve only the public
        // card fields and canonical path from the validated search response.
        let public = |value: Option<&Value>| {
            value.and_then(Value::as_str).map(|s| clip_str(s.trim(), 500)).unwrap_or_default()
        };
        let url = job_obj.get("link").and_then(Value::as_str)
            .and_then(|s| kura_types::canonical_job_url(s).ok())
            .filter(|(route, _)| route.starts_with("liepin:route:"))
            .map(|(_, url)| url).unwrap_or_default();
        jobs.push(LiepinJobRef {
            id, kind, url,
            title: public(job_obj.get("title")),
            company: public(row.pointer("/comp/compName")),
            company_id: digits_str(row.pointer("/comp/compId"), 1, 20),
            location: public(job_obj.get("dq")),
            salary: public(job_obj.get("salary")),
        });
    }

    if jobs.is_empty() {
        let subscribe = inner.get("jobSubscribeInfo")?;
        if inner
            .keys()
            .any(|k| k != "jobCardList" && k != "jobSubscribeInfo")
            || !liepin_valid_subscribe(subscribe, &request.query)
            || current_page != 0
            || page_size != 40
            || total_page != 0
            || total_counts != 0
            || has_next
        {
            return None;
        }
    } else if total_page < 1 || total_counts < 1 || current_page >= total_page {
        return None;
    }

    Some(LiepinParsedResponse {
        query: request.query.clone(),
        count: jobs.len(),
        empty: jobs.is_empty(),
        jobs,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiepinReceipt {
    #[serde(flatten)]
    pub response: LiepinParsedResponse,
    pub seq: u64,
    pub request: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiepinReadResult {
    pub version: u32,
    pub doc: u64,
    pub epoch: u64,
    pub seq: u64,
    pub reqs: u64,
    pub latest_request: u64,
    pub pending: bool,
    pub receipt: Option<LiepinReceipt>,
    pub unchanged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LiepinEntryState {
    Pending,
    Success,
    Failed,
}

#[derive(Debug, Clone)]
struct LiepinEntry {
    request: u64,
    document: u64,
    epoch: u64,
    state: LiepinEntryState,
    valid: bool,
    request_data: Option<LiepinParsedRequest>,
    awaiting_post_data: bool,
    receipt: Option<LiepinReceipt>,
}

#[derive(Debug, Default)]
pub struct LiepinListCapture {
    frame_id: Option<String>,
    active: bool,
    document: u64,
    epoch: u64,
    sequence: u64,
    requests: u64,
    latest_id: Option<String>,
    latest: Option<LiepinEntry>,
    pending_ids: HashSet<String>,
}

impl LiepinListCapture {
    pub fn reset(&mut self) {
        self.document += 1;
        self.epoch = NEXT_LIEPIN_EPOCH.fetch_add(1, Ordering::Relaxed);
        self.latest_id = None;
        self.latest = None;
        self.pending_ids.clear();
    }

    pub fn start(&mut self, current_url: &str, frame_id: String) -> bool {
        self.reset();
        if current_url != "about:blank" && !liepin_page_url(current_url, false) {
            return false;
        }
        self.frame_id = Some(frame_id);
        self.active = true;
        true
    }

    pub fn stop(&mut self) {
        self.active = false;
        self.frame_id = None;
        self.reset();
    }

    pub fn on_event(&mut self, method: &str, event: &Value, current_url: &str) -> CaptureAction {
        let req_id = event
            .get("requestId")
            .and_then(Value::as_str)
            .unwrap_or("");
        if method == "Network.requestWillBeSent" {
            let was_pending = self.pending_ids.remove(req_id);
            if was_pending && self.latest_id.as_deref() == Some(req_id) {
                if let Some(entry) = self.latest.as_mut() {
                    entry.state = LiepinEntryState::Failed;
                    entry.receipt = None;
                }
            }
            let Some(ref frame_id) = self.frame_id else {
                return CaptureAction::None;
            };
            let ev_frame = event.get("frameId").and_then(Value::as_str).unwrap_or("");
            let ev_type = event.get("type").and_then(Value::as_str).unwrap_or("");
            let verb = event
                .pointer("/request/method")
                .and_then(Value::as_str)
                .unwrap_or("");
            let req_url = event
                .pointer("/request/url")
                .and_then(Value::as_str)
                .unwrap_or("");
            let doc_url = event
                .get("documentURL")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !self.active
                || ev_frame != frame_id
                || !is_xhr_or_fetch(ev_type)
                || verb != "POST"
                || !liepin_endpoint(req_url)
                || !liepin_page_url(doc_url, true)
                || !liepin_page_url(current_url, true)
            {
                return CaptureAction::None;
            }
            self.requests += 1;
            let post_data = event.pointer("/request/postData").and_then(Value::as_str);
            let has_post_data = event
                .pointer("/request/hasPostData")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut action = CaptureAction::None;
            let (request_data, state, awaiting_post_data) = if let Some(pd) = post_data {
                match liepin_parse_request(pd) {
                    Some(parsed) => (Some(parsed), LiepinEntryState::Pending, false),
                    None => (None, LiepinEntryState::Failed, false),
                }
            } else if has_post_data {
                action = CaptureAction::FetchPostData {
                    request_id: req_id.to_string(),
                };
                (None, LiepinEntryState::Pending, true)
            } else {
                (None, LiepinEntryState::Failed, false)
            };
            self.pending_ids.clear();
            self.pending_ids.insert(req_id.to_string());
            self.latest_id = Some(req_id.to_string());
            self.latest = Some(LiepinEntry {
                request: self.requests,
                document: self.document,
                epoch: self.epoch,
                state,
                valid: false,
                request_data,
                awaiting_post_data,
                receipt: None,
            });
            return action;
        }

        if !self.pending_ids.contains(req_id) {
            return CaptureAction::None;
        }
        let Some(entry) = self.latest.as_mut() else {
            return CaptureAction::None;
        };
        let is_current = self.active
            && self.latest_id.as_deref() == Some(req_id)
            && entry.document == self.document
            && entry.epoch == self.epoch
            && liepin_page_url(current_url, true);

        match method {
            "Network.responseReceived" => {
                let status = event
                    .pointer("/response/status")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let resp_url = event
                    .pointer("/response/url")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let mime = event
                    .pointer("/response/mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                entry.valid = status == 200 && liepin_endpoint(resp_url) && is_json_mime(mime);
                CaptureAction::None
            }
            "Network.loadingFailed" => {
                self.pending_ids.remove(req_id);
                if is_current {
                    entry.state = LiepinEntryState::Failed;
                    entry.request_data = None;
                }
                CaptureAction::None
            }
            "Network.loadingFinished" => {
                self.pending_ids.remove(req_id);
                let encoded_len = event
                    .get("encodedDataLength")
                    .and_then(Value::as_f64)
                    .unwrap_or(-1.0);
                if !entry.valid
                    || !encoded_len.is_finite()
                    || encoded_len < 0.0
                    || encoded_len > LIEPIN_MAX_BODY as f64
                {
                    if is_current {
                        entry.state = LiepinEntryState::Failed;
                        entry.request_data = None;
                    }
                    CaptureAction::None
                } else {
                    CaptureAction::FetchResponseBody {
                        request_id: req_id.to_string(),
                        max_bytes: LIEPIN_MAX_BODY,
                    }
                }
            }
            _ => CaptureAction::None,
        }
    }

    pub fn finish_post_data(&mut self, request_id: &str, post_data: &str, current_url: &str) {
        if self.latest_id.as_deref() != Some(request_id) {
            return;
        }
        let Some(entry) = self.latest.as_mut() else {
            return;
        };
        entry.awaiting_post_data = false;
        let parsed = liepin_parse_request(post_data);
        if parsed.is_none()
            && self.active
            && entry.document == self.document
            && entry.epoch == self.epoch
            && liepin_page_url(current_url, true)
        {
            entry.state = LiepinEntryState::Failed;
        }
        entry.request_data = parsed;
    }

    pub fn finish_body(
        &mut self,
        request_id: &str,
        body: &str,
        base64_encoded: bool,
        current_url: &str,
    ) {
        if self.latest_id.as_deref() != Some(request_id) {
            return;
        }
        let Some(entry) = self.latest.as_mut() else {
            return;
        };
        if !self.active
            || entry.document != self.document
            || entry.epoch != self.epoch
            || !liepin_page_url(current_url, true)
            || entry.awaiting_post_data
        {
            return;
        }
        let Some(ref req_data) = entry.request_data else {
            return;
        };
        let parsed_resp = decode_cdp_body(body, base64_encoded, LIEPIN_MAX_BODY)
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| liepin_parse_response(&v, req_data));
        if let Some(resp) = parsed_resp {
            self.sequence += 1;
            entry.state = LiepinEntryState::Success;
            entry.receipt = Some(LiepinReceipt {
                response: resp,
                seq: self.sequence,
                request: entry.request,
            });
        } else {
            entry.state = LiepinEntryState::Failed;
            entry.receipt = None;
        }
        entry.request_data = None;
    }

    pub fn read(&self, after: u64, current_url: &str) -> Option<LiepinReadResult> {
        if !self.active || self.frame_id.is_none() || !liepin_page_url(current_url, true) {
            return None;
        }
        let receipt = self.latest.as_ref().and_then(|e| {
            if e.state == LiepinEntryState::Success {
                e.receipt.clone()
            } else {
                None
            }
        });
        let unchanged = receipt.as_ref().is_some_and(|r| after == r.seq);
        Some(LiepinReadResult {
            version: 1,
            doc: self.document,
            epoch: self.epoch,
            seq: self.sequence,
            reqs: self.requests,
            latest_request: self.latest.as_ref().map(|e| e.request).unwrap_or(0),
            pending: self
                .latest
                .as_ref()
                .is_some_and(|e| e.state == LiepinEntryState::Pending),
            receipt,
            unchanged,
        })
    }
}

// ============================================================================
// 4. 前程无忧 51job (job51-list.cjs)
// ============================================================================

pub const JOB51_MAX_BODY: usize = 2 * 1024 * 1024;
pub const JOB51_MAX_ITEMS: usize = 250;
pub const JOB51_MAX_EVENTS: usize = 20;

pub const JOB51_SEARCH_PARAMS: [&str; 15] = [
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

pub fn job51_site(value: &str) -> bool {
    parse_https_url(value).is_some_and(|u| u.host_str() == Some("we.51job.com"))
}

pub fn job51_search_page(value: &str) -> bool {
    parse_https_url(value).is_some_and(|u| {
        u.host_str() == Some("we.51job.com") && u.path().trim_end_matches('/') == "/pc/search"
    })
}

pub fn job51_endpoint(value: &str) -> Option<&'static str> {
    let url = parse_https_url(value)?;
    if url.host_str() == Some("we.51job.com") && url.path() == "/api/job/search-pc" {
        return Some("search");
    }
    if url.host_str() != Some("cupid.51job.com") {
        return None;
    }
    match url.path() {
        "/open/user-apply/open/user-apply/light-apply-job" => Some("apply"),
        "/open/user/apply-chat/check" => Some("check"),
        _ => None,
    }
}

fn job51_href(raw: Option<&Value>) -> String {
    let Some(s) = raw.and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        return String::new();
    };
    let Ok(url) = Url::parse(s) else {
        return "invalid:".into();
    };
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str() != Some("jobs.51job.com")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return "invalid:".into();
    }
    format!("https://jobs.51job.com{}", url.path())
}

fn job51_numeric_id(value: Option<&Value>) -> String {
    digits_str(value, 1, 20)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job51Item {
    pub job_id: String,
    pub job_href: String,
    pub job_name: String,
    pub full_company_name: String,
    pub company_name: String,
    pub provide_salary_string: String,
    pub job_area_string: String,
    pub work_year_string: String,
    pub degree_string: String,
    pub term_str: String,
    pub company_type_string: String,
    pub company_size_string: String,
    pub industry_type1_str: String,
    pub hr_name: String,
    pub hr_position: String,
    pub issue_date_string: String,
    pub job_describe: String,
    pub job_tags: Vec<String>,
    pub is_apply: bool,
    pub is_expire: bool,
    pub hr_uid: String,
    pub ctm_id: String,
    pub is_allow_chat: bool,
    pub allow_chat_online: bool,
}

pub fn job51_public_item(item: &Value) -> Option<Job51Item> {
    let obj = item.as_object()?;
    let job_id = job51_numeric_id(obj.get("jobId"));
    if job_id.is_empty() {
        return None;
    }
    let field = |name: &str, limit: usize| -> String {
        obj.get(name)
            .and_then(Value::as_str)
            .map(|s| clip_str(s, limit))
            .unwrap_or_default()
    };
    let job_tags = obj
        .get("jobTags")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(50)
                .filter_map(Value::as_str)
                .map(|s| clip_str(s, 50))
                .collect()
        })
        .unwrap_or_default();

    Some(Job51Item {
        job_id,
        job_href: job51_href(obj.get("jobHref")),
        job_name: field("jobName", 250),
        full_company_name: field("fullCompanyName", 250),
        company_name: field("companyName", 250),
        provide_salary_string: field("provideSalaryString", 100),
        job_area_string: field("jobAreaString", 100),
        work_year_string: field("workYearString", 100),
        degree_string: field("degreeString", 100),
        term_str: field("termStr", 50),
        company_type_string: field("companyTypeString", 100),
        company_size_string: field("companySizeString", 100),
        industry_type1_str: field("industryType1Str", 100),
        hr_name: field("hrName", 100),
        hr_position: field("hrPosition", 100),
        issue_date_string: field("issueDateString", 50),
        job_describe: field("jobDescribe", 20_000),
        job_tags,
        is_apply: obj.get("isApply").and_then(Value::as_bool) == Some(true),
        is_expire: obj.get("isExpire").and_then(Value::as_bool) == Some(true),
        hr_uid: job51_numeric_id(obj.get("hrUid")),
        ctm_id: job51_numeric_id(obj.get("ctmId")),
        is_allow_chat: obj.get("isAllowChat").and_then(Value::as_bool) == Some(true),
        allow_chat_online: obj.get("allowChatOnline").and_then(Value::as_bool) == Some(true),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job51Snapshot {
    pub seq: u64,
    pub params: BTreeMap<String, String>,
    pub total: Option<i64>,
    pub items: Vec<Job51Item>,
}

pub fn job51_search_snapshot(req_url: &str, body: &str, seq: u64) -> Option<Job51Snapshot> {
    let payload: Value = serde_json::from_str(body).ok()?;
    let status_str = match payload.get("status") {
        Some(Value::String(s)) => s.as_str(),
        Some(Value::Number(n)) if n.as_i64() == Some(1) => "1",
        _ => return None,
    };
    if status_str != "1" {
        return None;
    }
    let job = payload.pointer("/resultbody/job")?.as_object()?;
    let raw_items = job.get("items")?.as_array()?;
    if raw_items.len() > JOB51_MAX_ITEMS {
        return None;
    }
    let mut items = Vec::with_capacity(raw_items.len());
    for raw in raw_items {
        let item = job51_public_item(raw)?;
        if item.job_name.is_empty() {
            return None;
        }
        items.push(item);
    }
    let url = Url::parse(req_url).ok()?;
    let mut params = BTreeMap::new();
    for (k, v) in url.query_pairs() {
        if JOB51_SEARCH_PARAMS.contains(&k.as_ref()) {
            params.insert(k.into_owned(), v.into_owned());
        }
    }
    let total = json_int(job.get("totalCount").or_else(|| job.get("totalcount")), 15);
    Some(Job51Snapshot {
        seq,
        params,
        total,
        items,
    })
}

pub fn job51_apply_job_ids(post_data: &str) -> Vec<String> {
    let Ok(payload) = serde_json::from_str::<Value>(post_data) else {
        return Vec::new();
    };
    let Some(list) = payload.get("applyJobList").and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|job| {
            let v = job.get("jobId")?;
            match v {
                Value::String(s) if !s.is_empty() => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            }
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job51ApplySuccess {
    pub job_id: String,
    pub job_name: String,
    pub company_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job51ApplyEvent {
    pub seq: u64,
    pub job_ids: Vec<String>,
    pub ok: bool,
    pub status: String,
    pub message: String,
    pub success: Vec<Job51ApplySuccess>,
    pub failed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job51CheckEvent {
    pub seq: u64,
    pub job_id: String,
    pub status: String,
    pub tip_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job51ApplyResults {
    pub applies: Vec<Job51ApplyEvent>,
    pub checks: Vec<Job51CheckEvent>,
}

pub fn job51_apply_outcome(body: &str, status_code: i64, job_ids: Vec<String>, seq: u64) -> Job51ApplyEvent {
    let payload = serde_json::from_str::<Value>(body).ok();
    let result = payload
        .as_ref()
        .and_then(|p| p.pointer("/resultbody/applyJobResult"))
        .and_then(Value::as_object);
    let status = payload
        .as_ref()
        .and_then(|p| p.get("status"))
        .map(|v| match v {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        })
        .unwrap_or_default();
    let message = payload
        .as_ref()
        .and_then(|p| p.get("message"))
        .and_then(Value::as_str)
        .map(|s| clip_str(s, 200))
        .unwrap_or_default();
    let success = result
        .and_then(|r| r.get("applySuccessJobList"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let obj = item.as_object()?;
                    let jid = match obj.get("jobId")? {
                        Value::String(s) if !s.is_empty() => s.clone(),
                        Value::Number(n) => n.to_string(),
                        _ => return None,
                    };
                    Some(Job51ApplySuccess {
                        job_id: jid,
                        job_name: obj
                            .get("jobName")
                            .and_then(Value::as_str)
                            .map(|s| clip_str(s, 250))
                            .unwrap_or_default(),
                        company_name: obj
                            .get("companyName")
                            .and_then(Value::as_str)
                            .map(|s| clip_str(s, 250))
                            .unwrap_or_default(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let failed = result
        .and_then(|r| r.get("applyFailJobIdList"))
        .and_then(Value::as_array)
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

    Job51ApplyEvent {
        seq,
        job_ids,
        ok: status_code == 200 && payload.is_some(),
        status,
        message,
        success,
        failed,
    }
}

#[derive(Debug, Clone)]
struct Job51Pending {
    kind: &'static str,
    url: String,
    job_ids: Vec<String>,
    status: i64,
    valid: bool,
}

#[derive(Debug, Default)]
pub struct Job51Capture {
    frame_id: Option<String>,
    sequence: u64,
    search: Option<Job51Snapshot>,
    search_request: Option<String>,
    pending: HashMap<String, Job51Pending>,
    applies: Vec<Job51ApplyEvent>,
    checks: Vec<Job51CheckEvent>,
}

impl Job51Capture {
    pub fn reset(&mut self) {
        self.search = None;
        self.search_request = None;
        self.pending.clear();
        self.applies.clear();
        self.checks.clear();
    }

    pub fn start(&mut self, current_url: &str, frame_id: String) -> bool {
        self.reset();
        if !job51_site(current_url) {
            return false;
        }
        self.frame_id = Some(frame_id);
        true
    }

    pub fn stop(&mut self) {
        self.frame_id = None;
        self.reset();
    }

    pub fn on_event(&mut self, method: &str, event: &Value, current_url: &str) -> CaptureAction {
        let Some(ref frame_id) = self.frame_id else {
            return CaptureAction::None;
        };
        let req_id = event
            .get("requestId")
            .and_then(Value::as_str)
            .unwrap_or("");
        if method == "Network.requestWillBeSent" {
            self.pending.remove(req_id);
            if self.search_request.as_deref() == Some(req_id) {
                self.search_request = None;
            }
            let req_url = event
                .pointer("/request/url")
                .and_then(Value::as_str)
                .unwrap_or("");
            let Some(kind) = job51_endpoint(req_url) else {
                return CaptureAction::None;
            };
            let verb = event
                .pointer("/request/method")
                .and_then(Value::as_str)
                .unwrap_or("");
            let ev_frame = event.get("frameId").and_then(Value::as_str).unwrap_or("");
            let ev_type = event.get("type").and_then(Value::as_str).unwrap_or("");
            let doc_url = event
                .get("documentURL")
                .and_then(Value::as_str)
                .unwrap_or("");
            if ev_frame != frame_id
                || !is_xhr_or_fetch(ev_type)
                || !job51_search_page(doc_url)
                || !job51_search_page(current_url)
            {
                return CaptureAction::None;
            }
            if kind == "search" && verb == "GET" {
                self.search = None;
                self.search_request = Some(req_id.to_string());
                self.pending.insert(
                    req_id.to_string(),
                    Job51Pending {
                        kind,
                        url: req_url.to_string(),
                        job_ids: Vec::new(),
                        status: 0,
                        valid: false,
                    },
                );
            } else if kind == "apply" && verb == "POST" {
                let job_ids = event
                    .pointer("/request/postData")
                    .and_then(Value::as_str)
                    .map(job51_apply_job_ids)
                    .unwrap_or_default();
                let need_post = job_ids.is_empty()
                    && event
                        .pointer("/request/hasPostData")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                self.pending.insert(
                    req_id.to_string(),
                    Job51Pending {
                        kind,
                        url: req_url.to_string(),
                        job_ids,
                        status: 0,
                        valid: false,
                    },
                );
                if need_post {
                    return CaptureAction::FetchPostData {
                        request_id: req_id.to_string(),
                    };
                }
            } else if kind == "check" && verb == "GET" {
                self.pending.insert(
                    req_id.to_string(),
                    Job51Pending {
                        kind,
                        url: req_url.to_string(),
                        job_ids: Vec::new(),
                        status: 0,
                        valid: false,
                    },
                );
            }
            return CaptureAction::None;
        }

        let Some(entry) = self.pending.get_mut(req_id) else {
            return CaptureAction::None;
        };
        match method {
            "Network.responseReceived" => {
                let status = event
                    .pointer("/response/status")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let resp_url = event
                    .pointer("/response/url")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let mime = event
                    .pointer("/response/mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                entry.status = status;
                entry.valid = job51_endpoint(resp_url) == Some(entry.kind) && is_json_mime(mime);
                CaptureAction::None
            }
            "Network.loadingFailed" => {
                self.pending.remove(req_id);
                CaptureAction::None
            }
            "Network.loadingFinished" => {
                let encoded_len = event
                    .get("encodedDataLength")
                    .and_then(Value::as_f64)
                    .unwrap_or(f64::INFINITY);
                if encoded_len <= JOB51_MAX_BODY as f64 {
                    CaptureAction::FetchResponseBody {
                        request_id: req_id.to_string(),
                        max_bytes: JOB51_MAX_BODY,
                    }
                } else {
                    self.pending.remove(req_id);
                    CaptureAction::None
                }
            }
            _ => CaptureAction::None,
        }
    }

    pub fn finish_post_data(&mut self, request_id: &str, post_data: &str) {
        if let Some(entry) = self.pending.get_mut(request_id) {
            entry.job_ids = job51_apply_job_ids(post_data);
        }
    }

    pub fn finish_body(&mut self, request_id: &str, body: &str, base64_encoded: bool) {
        let Some(entry) = self.pending.remove(request_id) else {
            return;
        };
        let data = if entry.valid {
            decode_cdp_body(body, base64_encoded, JOB51_MAX_BODY).unwrap_or_default()
        } else {
            String::new()
        };
        if data.len() > JOB51_MAX_BODY {
            return;
        }
        match entry.kind {
            "search" => {
                if entry.status != 200 || self.search_request.as_deref() != Some(request_id) {
                    return;
                }
                if let Some(snapshot) = job51_search_snapshot(&entry.url, &data, self.sequence + 1) {
                    self.sequence += 1;
                    self.search = Some(snapshot);
                }
            }
            "apply" => {
                self.sequence += 1;
                let ev = job51_apply_outcome(&data, entry.status, entry.job_ids, self.sequence);
                self.applies.push(ev);
                if self.applies.len() > JOB51_MAX_EVENTS {
                    let drop_n = self.applies.len() - JOB51_MAX_EVENTS;
                    self.applies.drain(0..drop_n);
                }
            }
            "check" => {
                let payload = serde_json::from_str::<Value>(&data).ok();
                let job_id = Url::parse(&entry.url)
                    .ok()
                    .and_then(|u| {
                        u.query_pairs()
                            .find(|(k, _)| k == "jobId")
                            .map(|(_, v)| v.into_owned())
                    })
                    .unwrap_or_default();
                let status = payload
                    .as_ref()
                    .and_then(|p| p.get("status"))
                    .map(|v| match v {
                        Value::String(s) => s.clone(),
                        Value::Null => String::new(),
                        other => other.to_string(),
                    })
                    .unwrap_or_default();
                let tip_type = payload
                    .as_ref()
                    .and_then(|p| p.pointer("/resultbody/tipType"))
                    .map(|v| match v {
                        Value::String(s) => s.clone(),
                        Value::Null => String::new(),
                        other => other.to_string(),
                    })
                    .unwrap_or_default();
                self.sequence += 1;
                self.checks.push(Job51CheckEvent {
                    seq: self.sequence,
                    job_id,
                    status,
                    tip_type,
                });
                if self.checks.len() > JOB51_MAX_EVENTS {
                    let drop_n = self.checks.len() - JOB51_MAX_EVENTS;
                    self.checks.drain(0..drop_n);
                }
            }
            _ => {}
        }
    }

    /// Returns `None` if no snapshot exists, or `Value` (`{ seq, unchanged: true }` when `known == seq`).
    pub fn rows(&self, known: Option<u64>) -> Option<Value> {
        let s = self.search.as_ref()?;
        if known == Some(s.seq) {
            Some(json!({ "seq": s.seq, "unchanged": true }))
        } else {
            serde_json::to_value(s).ok()
        }
    }

    pub fn results(&self) -> Job51ApplyResults {
        Job51ApplyResults {
            applies: self.applies.clone(),
            checks: self.checks.clone(),
        }
    }
}

// ============================================================================
// 5. 58同城 JSONP delivery/precheck (job58-capture.cjs)
// ============================================================================

pub const JOB58_MAX_BODY: usize = 64 * 1024;
pub const JOB58_MAX_EVENTS: usize = 20;
pub const JOB58_MAX_INVITATION: usize = 4096;

fn jsonp_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\s*(?:/\*\*/)?\s*[A-Za-z_$][\w$.]*\s*\(\s*([\s\S]*?)\s*\)\s*;?\s*$")
            .expect("valid JSONP regex")
    })
}

pub fn job58_site(value: &str) -> bool {
    parse_https_url(value).is_some_and(|u| {
        let host = u.host_str().unwrap_or("");
        host == "58.com" || host.ends_with(".58.com")
    })
}

pub fn job58_endpoint(value: &str) -> Option<&'static str> {
    let url = parse_https_url(value)?;
    if url.host_str() == Some("jianli.58.com") {
        if url.path() == "/resumedelivery/check" {
            return Some("check");
        }
        if url.path() == "/resumedelivery/process" {
            return Some("process");
        }
    }
    if url.host_str() == Some("wbim.58.com") && url.path() == "/im/precheck" {
        return Some("precheck");
    }
    None
}

pub fn job58_info_id(value: &str) -> String {
    let id = parse_https_url(value)
        .and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "infoId")
                .map(|(_, v)| v.into_owned())
        })
        .unwrap_or_default();
    if (6..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit()) {
        id
    } else {
        String::new()
    }
}

/// Unwrap JSONP `"callback({...})"` (with optional `/**/` prefix and trailing `;`)
/// or plain JSON object. Returns `None` for invalid JSON or non-object payloads.
pub fn unwrap_jsonp(body: &str) -> Option<Value> {
    let inner = jsonp_regex()
        .captures(body)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str())
        .unwrap_or(body);
    let parsed: Value = serde_json::from_str(inner).ok()?;
    if parsed.is_object() {
        Some(parsed)
    } else {
        None
    }
}

fn is_job58_im_user(id: &str) -> bool {
    (8..=200).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && !id.bytes().all(|b| b.is_ascii_digit())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job58ChatData {
    pub e_user_id: String,
    pub user_source: Option<Value>,
    pub new_session: Option<Value>,
    pub invitation: Value,
}

fn is_guide_flag(val: Option<&Value>, target_true: bool) -> bool {
    match (target_true, val) {
        (false, Some(Value::Number(n))) => n.as_i64() == Some(0),
        (false, Some(Value::String(s))) => s == "0",
        (false, Some(Value::Bool(b))) => !*b,
        (true, Some(Value::Number(n))) => n.as_i64() == Some(1),
        (true, Some(Value::String(s))) => s == "1",
        (true, Some(Value::Bool(b))) => *b,
        _ => false,
    }
}

pub fn job58_chat_data(data: &Value) -> Option<Job58ChatData> {
    let obj = data.as_object()?;
    if !is_guide_flag(obj.get("resumeCreateGuide"), false) {
        return None;
    }
    let user = obj.get("eUserId")?.as_str()?;
    if !is_job58_im_user(user) {
        return None;
    }
    let invitation = match obj.get("invitation") {
        Some(Value::Null) | None => Value::Object(Map::new()),
        Some(v) if v.is_object() => v.clone(),
        _ => return None,
    };
    if serde_json::to_string(&invitation).ok()?.len() > JOB58_MAX_INVITATION {
        return None;
    }
    let validate_prim = |v: Option<&Value>| -> Option<Option<Value>> {
        match v {
            None | Some(Value::Null) => Some(None),
            Some(Value::String(s)) if s.chars().count() <= 50 => Some(Some(Value::String(s.clone()))),
            Some(Value::Number(n)) => Some(Some(Value::Number(n.clone()))),
            Some(Value::Bool(b)) => Some(Some(Value::Bool(*b))),
            _ => None,
        }
    };
    let user_source = validate_prim(obj.get("userSource"))?;
    let new_session = validate_prim(obj.get("newSession"))?;
    Some(Job58ChatData {
        e_user_id: user.to_string(),
        user_source,
        new_session,
        invitation,
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job58Event {
    pub seq: u64,
    pub kind: String,
    pub info_id: String,
    pub state: String,
    pub code: Option<i64>,
    pub msg: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guide: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tips: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat: Option<Job58ChatData>,
}

fn fill_job58_public(entry: &mut Job58Event, payload: Option<&Value>) {
    entry.code = payload.and_then(|p| json_int(p.get("code"), 9));
    entry.msg = payload
        .and_then(|p| p.get("msg"))
        .and_then(Value::as_str)
        .map(|s| clip_str(s, 200))
        .unwrap_or_default();
    if entry.kind == "precheck" {
        let data = payload.and_then(|p| p.get("data")).filter(|v| v.is_object());
        entry.guide = Some(data.is_some_and(|d| is_guide_flag(d.get("resumeCreateGuide"), true)));
        entry.tips = Some(
            data.and_then(|d| d.get("tips"))
                .and_then(Value::as_str)
                .map(|s| clip_str(s, 200))
                .unwrap_or_default(),
        );
        entry.chat = if entry.code == Some(0) {
            data.and_then(job58_chat_data)
        } else {
            None
        };
    }
}

#[derive(Debug, Default)]
pub struct Job58Capture {
    frame_id: Option<String>,
    sequence: u64,
    events: Vec<Job58Event>,
    pending: HashMap<String, (u64, bool)>,
}

impl Job58Capture {
    pub fn reset(&mut self) {
        self.events.clear();
        self.pending.clear();
    }

    pub fn start(&mut self, current_url: &str, frame_id: String) -> bool {
        self.reset();
        if !job58_site(current_url) {
            return false;
        }
        self.frame_id = Some(frame_id);
        true
    }

    pub fn stop(&mut self) {
        self.frame_id = None;
        self.reset();
    }

    pub fn on_event(&mut self, method: &str, event: &Value, current_url: &str) -> CaptureAction {
        let Some(ref frame_id) = self.frame_id else {
            return CaptureAction::None;
        };
        let req_id = event
            .get("requestId")
            .and_then(Value::as_str)
            .unwrap_or("");
        if method == "Network.requestWillBeSent" {
            self.pending.remove(req_id);
            let req_url = event
                .pointer("/request/url")
                .and_then(Value::as_str)
                .unwrap_or("");
            let Some(kind) = job58_endpoint(req_url) else {
                return CaptureAction::None;
            };
            let ev_frame = event.get("frameId").and_then(Value::as_str).unwrap_or("");
            let verb = event
                .pointer("/request/method")
                .and_then(Value::as_str)
                .unwrap_or("");
            let ev_type = event.get("type").and_then(Value::as_str).unwrap_or("");
            let doc_url = event
                .get("documentURL")
                .and_then(Value::as_str)
                .unwrap_or("");
            if ev_frame != frame_id
                || verb != "GET"
                || !matches!(ev_type, "Script" | "XHR" | "Fetch")
                || !job58_site(doc_url)
                || !job58_site(current_url)
            {
                return CaptureAction::None;
            }
            self.sequence += 1;
            let seq = self.sequence;
            let mut entry = Job58Event {
                seq,
                kind: kind.to_string(),
                info_id: job58_info_id(req_url),
                state: "pending".into(),
                code: None,
                msg: String::new(),
                guide: None,
                tips: None,
                chat: None,
            };
            fill_job58_public(&mut entry, None);
            self.events.push(entry);
            if self.events.len() > JOB58_MAX_EVENTS {
                let drop_n = self.events.len() - JOB58_MAX_EVENTS;
                self.events.drain(0..drop_n);
            }
            self.pending.insert(req_id.to_string(), (seq, false));
            return CaptureAction::None;
        }

        let Some((seq, ok)) = self.pending.get_mut(req_id) else {
            return CaptureAction::None;
        };
        let target_seq = *seq;
        match method {
            "Network.responseReceived" => {
                let status = event
                    .pointer("/response/status")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let resp_url = event
                    .pointer("/response/url")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let expected_kind = self
                    .events
                    .iter()
                    .find(|e| e.seq == target_seq)
                    .map(|e| e.kind.as_str());
                *ok = status == 200 && job58_endpoint(resp_url) == expected_kind;
                CaptureAction::None
            }
            "Network.loadingFailed" => {
                self.pending.remove(req_id);
                if let Some(ev) = self.events.iter_mut().find(|e| e.seq == target_seq) {
                    ev.state = "failed".into();
                }
                CaptureAction::None
            }
            "Network.loadingFinished" => {
                let is_ok = *ok;
                self.pending.remove(req_id);
                let encoded_len = event
                    .get("encodedDataLength")
                    .and_then(Value::as_f64)
                    .unwrap_or(f64::INFINITY);
                if is_ok && encoded_len <= JOB58_MAX_BODY as f64 {
                    CaptureAction::FetchResponseBody {
                        request_id: req_id.to_string(),
                        max_bytes: JOB58_MAX_BODY,
                    }
                } else {
                    if let Some(ev) = self.events.iter_mut().find(|e| e.seq == target_seq) {
                        ev.state = "failed".into();
                    }
                    CaptureAction::None
                }
            }
            _ => CaptureAction::None,
        }
    }

    pub fn finish_body(&mut self, request_id: &str, body: &str, base64_encoded: bool) {
        let Some((seq, _)) = self.pending.remove(request_id) else {
            return;
        };
        let Some(entry) = self.events.iter_mut().find(|e| e.seq == seq) else {
            return;
        };
        let Some(decoded) = decode_cdp_body(body, base64_encoded, JOB58_MAX_BODY) else {
            entry.state = "failed".into();
            return;
        };
        let payload = unwrap_jsonp(&decoded);
        entry.state = "done".into();
        fill_job58_public(entry, payload.as_ref());
    }

    pub fn results(&self) -> Vec<Job58Event> {
        self.events.clone()
    }
}

// ============================================================================
// 5b. 58同城 webim IM observer (job58-im-capture.cjs)
// ============================================================================

pub const JOB58_IM_MAX_BODY: usize = 1024 * 1024;
pub const JOB58_IM_MAX_TEXT: usize = 4000;
pub const JOB58_IM_MAX_ITEMS: usize = 100;
pub const JOB58_IM_MAX_MESSAGES: usize = 200;
pub const JOB58_IM_MAX_EVENTS: usize = 30;

pub fn job58_webim_site(value: &str) -> bool {
    parse_https_url(value).is_some_and(|u| u.host_str() == Some("webim.58.com"))
}

pub fn job58_im_endpoint(value: &str, method: Option<&str>) -> Option<&'static str> {
    let url = parse_https_url(value)?;
    if url.host_str() != Some("im.58.com") {
        return None;
    }
    let (kind, verb) = match url.path() {
        "/msg/get_session_list" => ("sessions", "GET"),
        "/msg/get_chat_records" => ("records", "GET"),
        "/msg/ack_msg_show" => ("ack", "POST"),
        "/user/get_user_info_batch" => ("users", "POST"),
        _ => return None,
    };
    if method.is_none_or(|m| m == verb) {
        Some(kind)
    } else {
        None
    }
}

/// Decimal message ID exceeding 2^53 (up to 25 ASCII digits, comparable as `u128`).
pub fn job58_msg_id_digits(value: Option<&Value>) -> String {
    digits_str(value, 1, 25)
}

/// Parse a 1..=25 digit decimal message ID as `u128` (exact parity with JS `BigInt`).
pub fn parse_msg_id_u128(id: &str) -> Option<u128> {
    if !id.is_empty() && id.len() <= 25 && id.bytes().all(|b| b.is_ascii_digit()) {
        id.parse::<u128>().ok()
    } else {
        None
    }
}

fn job58_own_id(id: &str) -> bool {
    (1..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

fn job58_im_side(msg: &Map<String, Value>) -> Option<(bool, String)> {
    let val_str = |k: &str| -> String {
        match msg.get(k) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => String::new(),
        }
    };
    let sender = val_str("sender_id");
    let to = val_str("to_id");
    if job58_own_id(&sender) && is_job58_im_user(&to) {
        Some((true, to))
    } else if job58_own_id(&to) && is_job58_im_user(&sender) {
        Some((false, sender))
    } else {
        None
    }
}

fn job58_im_info_id(refer: Option<&Value>) -> String {
    let parsed = refer
        .and_then(Value::as_str)
        .filter(|s| s.len() <= JOB58_IM_MAX_BODY)
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let id_val = parsed.as_ref().and_then(|p| p.pointer("/invitation/id"));
    digits_str(id_val, 6, 20)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job58ImMessage {
    pub id: String,
    pub time: Option<i64>,
    pub mine: bool,
    pub infoid: String,
    #[serde(rename = "type")]
    pub msg_type: String,
    pub text: String,
    pub long: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job58ImSessionItem {
    pub peer: String,
    pub name: String,
    pub infoid: String,
    pub last: Job58ImMessage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job58RecordShape {
    pub raw_count: usize,
    pub truncated: bool,
    pub peer_count: usize,
    pub job_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job58RecordsBatch {
    pub error: Option<i64>,
    pub more: bool,
    pub peer: String,
    pub name: String,
    pub infoid: String,
    pub dropped: usize,
    pub shape: Job58RecordShape,
    pub messages: Vec<Job58ImMessage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Job58ImPayload {
    Sessions {
        error: Option<i64>,
        more: bool,
        items: Vec<Job58ImSessionItem>,
    },
    Records(Job58RecordsBatch),
    Ack {
        error: Option<i64>,
        peer: String,
        count: Option<i64>,
        #[serde(rename = "lastId")]
        last_id: String,
    },
    Users {
        error: Option<i64>,
        users: Vec<Job58ImUser>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job58ImUser {
    pub peer: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job58ImEvent {
    pub seq: u64,
    pub req: u64,
    #[serde(flatten)]
    pub payload: Job58ImPayload,
}

fn job58_im_body(msg: &Map<String, Value>) -> (String, String, bool) {
    let content = msg
        .get("content")
        .and_then(Value::as_str)
        .filter(|s| s.len() <= JOB58_IM_MAX_BODY)
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let content_type = content
        .as_ref()
        .and_then(|c| c.get("type"))
        .and_then(Value::as_str)
        .or_else(|| msg.get("show_type").and_then(Value::as_str))
        .unwrap_or("");
    if content_type == "text" {
        if let Some(txt) = content
            .as_ref()
            .and_then(|c| c.get("msg"))
            .and_then(Value::as_str)
        {
            return if txt.encode_utf16().count() > JOB58_IM_MAX_TEXT {
                ("text".into(), String::new(), true)
            } else {
                ("text".into(), txt.to_string(), false)
            };
        }
    }
    let kind = if content_type != "text"
        && !content_type.is_empty()
        && content_type.len() <= 30
        && content_type
            .bytes()
            .all(|b| b.is_ascii_alphabetic() || b == b'_')
    {
        content_type
    } else {
        "other"
    };
    (kind.into(), String::new(), false)
}

fn job58_public_message(raw: &Value) -> Option<(String, String, Job58ImMessage)> {
    let msg = raw.as_object()?;
    let (mine, peer) = job58_im_side(msg)?;
    let peer_info = msg
        .get(if mine { "to_info" } else { "sender_info" })
        .and_then(Value::as_object);
    let name = clean_label(peer_info.and_then(|p| p.get("user_name")));
    let (msg_type, text, long) = job58_im_body(msg);
    Some((
        peer,
        name,
        Job58ImMessage {
            id: job58_msg_id_digits(msg.get("msg_id")),
            time: json_int(msg.get("send_time"), 15),
            mine,
            infoid: job58_im_info_id(msg.get("refer")),
            msg_type,
            text,
            long,
        },
    ))
}

pub fn job58_public_sessions(payload: &Value) -> Job58ImPayload {
    let data = payload.get("data").and_then(Value::as_object);
    let list = data
        .and_then(|d| d.get("session_list"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut items = Vec::new();
    for entry in list.iter().take(JOB58_IM_MAX_ITEMS) {
        if let Some(msg_info) = entry.get("msg_info") {
            if let Some((peer, name, last)) = job58_public_message(msg_info) {
                items.push(Job58ImSessionItem {
                    peer,
                    name,
                    infoid: last.infoid.clone(),
                    last,
                });
            }
        }
    }
    Job58ImPayload::Sessions {
        error: json_int(payload.get("error_code"), 15),
        more: json_int(data.and_then(|d| d.get("have_more")), 15) == Some(1),
        items,
    }
}

pub fn job58_public_records(payload: &Value) -> Job58RecordsBatch {
    let data = payload.get("data").and_then(Value::as_object);
    let raw = data
        .and_then(|d| d.get("msg_list"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let slice = &raw[..raw.len().min(JOB58_IM_MAX_MESSAGES)];
    let mut full: Vec<(String, String, Job58ImMessage)> =
        slice.iter().filter_map(job58_public_message).collect();
    full.sort_by(|a, b| {
        a.2.time
            .unwrap_or(0)
            .cmp(&b.2.time.unwrap_or(0))
            .then_with(|| a.2.id.len().cmp(&b.2.id.len()))
            .then_with(|| a.2.id.cmp(&b.2.id))
    });
    let peers: HashSet<String> = full.iter().map(|(p, _, _)| p.clone()).collect();
    let jobs: HashSet<String> = full
        .iter()
        .filter(|(_, _, m)| !m.infoid.is_empty())
        .map(|(_, _, m)| m.infoid.clone())
        .collect();
    let name = full
        .iter()
        .rev()
        .find(|(_, n, m)| !m.mine && !n.is_empty())
        .map(|(_, n, _)| n.clone())
        .unwrap_or_default();
    let infoid = full
        .iter()
        .rev()
        .find(|(_, _, m)| !m.infoid.is_empty())
        .map(|(_, _, m)| m.infoid.clone())
        .unwrap_or_default();
    let dropped = slice.len() - full.len();
    let peer_count = peers.len();
    let peer = if peer_count == 1 {
        peers.into_iter().next().unwrap_or_default()
    } else {
        String::new()
    };
    let messages = full.into_iter().map(|(_, _, m)| m).collect();
    Job58RecordsBatch {
        error: json_int(payload.get("error_code"), 15),
        more: json_int(data.and_then(|d| d.get("have_more")), 15) == Some(1),
        peer,
        name,
        infoid,
        dropped,
        shape: Job58RecordShape {
            raw_count: raw.len(),
            truncated: raw.len() > JOB58_IM_MAX_MESSAGES,
            peer_count,
            job_count: jobs.len(),
        },
        messages,
    }
}

pub fn job58_public_ack(payload: &Value) -> Job58ImPayload {
    let data = payload.get("data").and_then(Value::as_object);
    let peer = data
        .and_then(|d| d.get("other_id"))
        .and_then(Value::as_str)
        .filter(|s| is_job58_im_user(s))
        .unwrap_or("")
        .to_string();
    Job58ImPayload::Ack {
        error: json_int(payload.get("error_code"), 15),
        peer,
        count: json_int(data.and_then(|d| d.get("other_showed_count")), 15),
        last_id: job58_msg_id_digits(data.and_then(|d| d.get("other_last_showed_msg_id"))),
    }
}

pub fn job58_public_users(payload: &Value) -> Job58ImPayload {
    let mut users = Vec::new();
    if let Some(data) = payload.get("data").and_then(Value::as_object) {
        for (key, value) in data.iter().take(JOB58_IM_MAX_ITEMS) {
            let peer = key.split(':').next().unwrap_or("");
            let name = clean_label(value.get("user_name"));
            if is_job58_im_user(peer) && !name.is_empty() {
                users.push(Job58ImUser {
                    peer: peer.to_string(),
                    name,
                });
            }
        }
    }
    Job58ImPayload::Users {
        error: json_int(payload.get("error_code"), 15),
        users,
    }
}

fn valid_batch_ids(batch: &Job58RecordsBatch) -> Option<Vec<u128>> {
    if batch.error != Some(0)
        || batch.dropped != 0
        || batch.shape.truncated
        || batch.shape.peer_count != 1
        || batch.shape.job_count != 1
        || batch.messages.is_empty()
    {
        return None;
    }
    let mut seen = HashSet::new();
    let mut ids = Vec::with_capacity(batch.messages.len());
    for m in &batch.messages {
        let id_num = parse_msg_id_u128(&m.id)?;
        if !seen.insert(m.id.as_str()) {
            return None;
        }
        if !m.infoid.is_empty() && m.infoid != batch.infoid {
            return None;
        }
        ids.push(id_num);
    }
    Some(ids)
}

/// Exact parity with `olderHistoryPage(current, later)` in `desktop/job58-im-capture.cjs`.
pub fn older_history_page(current: &Job58RecordsBatch, later: &Job58RecordsBatch) -> bool {
    if !current.more
        || current.peer.is_empty()
        || current.peer != later.peer
        || current.infoid.is_empty()
        || current.infoid != later.infoid
    {
        return false;
    }
    let (Some(cur_ids), Some(later_ids)) = (valid_batch_ids(current), valid_batch_ids(later)) else {
        return false;
    };
    let Some(&min_cur) = cur_ids.iter().min() else {
        return false;
    };
    later_ids.iter().all(|&id| id < min_cur)
}

/// Select the newest non-older-history record batch from ordered `(seq, req, batch)` tuples.
pub fn select_record_batch<'a>(
    events: &'a [(u64, u64, &'a Job58RecordsBatch)],
) -> (Option<u64>, HashSet<u64>) {
    let mut sorted: Vec<&(u64, u64, &Job58RecordsBatch)> = events.iter().collect();
    sorted.sort_by_key(|(seq, req, _)| (*req, *seq));
    let mut selected: Option<(u64, &Job58RecordsBatch)> = None;
    let mut ignored = HashSet::new();
    for &(seq, _, batch) in sorted {
        if let Some((_, sel_batch)) = selected {
            if older_history_page(sel_batch, batch) {
                ignored.insert(seq);
                continue;
            }
        }
        selected = Some((seq, batch));
    }
    (selected.map(|(seq, _)| seq), ignored)
}

fn message_digest(m: &Job58ImMessage) -> String {
    let encoded = serde_json::to_string(&json!([m.id, m.mine, m.msg_type, m.text, m.long]))
        .unwrap_or_default();
    let hash = Sha256::digest(encoded.as_bytes());
    hex::encode(hash)
}

/// Build v2 record diagnostics matching `recordDiagnostics(events)` in `desktop/job58-im-capture.cjs`.
pub fn record_diagnostics(events: &[Job58ImEvent]) -> Value {
    let signals: Vec<Value> = events
        .iter()
        .map(|ev| {
            let kind = match ev.payload {
                Job58ImPayload::Sessions { .. } => "sessions",
                Job58ImPayload::Records(_) => "records",
                Job58ImPayload::Ack { .. } => "ack",
                Job58ImPayload::Users { .. } => "users",
            };
            json!({ "seq": ev.seq, "req": ev.req, "kind": kind })
        })
        .collect();

    let mut batches: Vec<(u64, u64, &Job58RecordsBatch)> = events
        .iter()
        .filter_map(|ev| match &ev.payload {
            Job58ImPayload::Records(b) => Some((ev.seq, ev.req, b)),
            _ => None,
        })
        .collect();
    batches.sort_by_key(|(seq, req, _)| (*req, *seq));

    let mut by_peer: HashMap<&str, Vec<(u64, u64, &Job58RecordsBatch)>> = HashMap::new();
    for &item in &batches {
        if !item.2.peer.is_empty() {
            by_peer.entry(item.2.peer.as_str()).or_default().push(item);
        }
    }
    let selections: HashMap<&str, (Option<u64>, HashSet<u64>)> = by_peer
        .iter()
        .map(|(&p, list)| (p, select_record_batch(list)))
        .collect();

    let mut peer_groups: HashMap<String, usize> = HashMap::new();
    let mut job_groups: HashMap<String, usize> = HashMap::new();
    let mut previous: HashMap<&str, (u64, &Job58RecordsBatch)> = HashMap::new();

    let group_id = |map: &mut HashMap<String, usize>, key: &str| -> usize {
        if key.is_empty() {
            return 0;
        }
        let next = map.len() + 1;
        *map.entry(key.to_string()).or_insert(next)
    };

    let mut summaries = Vec::with_capacity(batches.len());
    for (idx, &(seq, req, batch)) in batches.iter().enumerate() {
        let prior = if batch.peer.is_empty() {
            None
        } else {
            previous.get(batch.peer.as_str()).copied()
        };
        let cur_ids: Vec<&str> = batch
            .messages
            .iter()
            .filter_map(|m| parse_msg_id_u128(&m.id).map(|_| m.id.as_str()))
            .collect();
        let mut cur_range: Vec<u128> = cur_ids
            .iter()
            .filter_map(|id| parse_msg_id_u128(id))
            .collect();
        cur_range.sort();

        let prior_ids: Vec<&str> = prior
            .map(|(_, pb)| {
                pb.messages
                    .iter()
                    .filter_map(|m| parse_msg_id_u128(&m.id).map(|_| m.id.as_str()))
                    .collect()
            })
            .unwrap_or_default();
        let mut prior_range: Vec<u128> = prior_ids
            .iter()
            .filter_map(|id| parse_msg_id_u128(id))
            .collect();
        prior_range.sort();

        let full_ids = !cur_ids.is_empty() && cur_ids.len() == batch.messages.len();
        let prior_full_ids = prior
            .is_some_and(|(_, pb)| !prior_ids.is_empty() && prior_ids.len() == pb.messages.len());
        let comparable = full_ids && prior_full_ids;

        let prior_map: HashMap<&str, String> = prior
            .map(|(_, pb)| {
                pb.messages
                    .iter()
                    .filter(|m| !m.id.is_empty())
                    .map(|m| (m.id.as_str(), message_digest(m)))
                    .collect()
            })
            .unwrap_or_default();
        let cur_digests: Vec<String> = batch.messages.iter().map(message_digest).collect();
        let prior_digests: Vec<String> = prior
            .map(|(_, pb)| pb.messages.iter().map(message_digest).collect())
            .unwrap_or_default();

        let unique_cur_ids: HashSet<&str> = cur_ids.iter().copied().collect();
        let sel = if batch.peer.is_empty() {
            None
        } else {
            selections.get(batch.peer.as_str())
        };
        let pg = group_id(&mut peer_groups, &batch.peer);
        let jg = group_id(&mut job_groups, &batch.infoid);

        summaries.push(json!({
            "seq": seq,
            "req": req,
            "selectedForPeer": sel.is_some_and(|(s, _)| *s == Some(seq)),
            "ignoredAsOlderPage": sel.is_some_and(|(_, ig)| ig.contains(&seq)),
            "peerGroup": pg,
            "jobGroup": jg,
            "samePeerAsPreviousBatch": idx > 0 && !batch.peer.is_empty() && batches[idx - 1].2.peer == batch.peer,
            "hasPreviousPeerBatch": prior.is_some(),
            "sameJobAsPreviousPeerBatch": prior.is_some_and(|(_, pb)| !batch.infoid.is_empty() && !pb.infoid.is_empty() && batch.infoid == pb.infoid),
            "jobKnownInBothBatches": prior.is_some_and(|(_, pb)| !batch.infoid.is_empty() && !pb.infoid.is_empty()),
            "responseArrivedBeforePreviousPeerBatch": prior.is_some_and(|(pseq, _)| seq < pseq),
            "messageCount": batch.messages.len(),
            "contextMessageCount": batch.messages.iter().filter(|m| m.msg_type != "tip").count(),
            "validIdCount": cur_ids.len(),
            "missingIdCount": batch.messages.len() - cur_ids.len(),
            "duplicateIdCount": cur_ids.len() - unique_cur_ids.len(),
            "droppedCount": batch.dropped,
            "more": batch.more,
            "rawCount": batch.shape.raw_count,
            "truncated": batch.shape.truncated,
            "peerCount": batch.shape.peer_count,
            "jobCount": batch.shape.job_count,
            "idsComparable": comparable,
            "overlapIdCount": cur_ids.iter().filter(|id| prior_map.contains_key(*id)).count(),
            "allIdsOlderThanPrevious": comparable && cur_range.last() < prior_range.first(),
            "allIdsNewerThanPrevious": comparable && cur_range.first() > prior_range.last(),
            "sameMessageSequence": prior.is_some() && cur_digests == prior_digests,
            "sameLastMessage": prior.is_some() && !cur_digests.is_empty() && !prior_digests.is_empty() && cur_digests.last() == prior_digests.last(),
            "sharedIdConflict": batch.messages.iter().any(|m| !m.id.is_empty() && prior_map.get(m.id.as_str()).is_some_and(|d| d != &message_digest(m))),
        }));
        if !batch.peer.is_empty() {
            previous.insert(batch.peer.as_str(), (seq, batch));
        }
    }

    json!({
        "version": 2,
        "signals": signals,
        "recordBatches": summaries,
    })
}

#[derive(Debug, Default)]
pub struct Job58ImCapture {
    frame_id: Option<String>,
    sequence: u64,
    requests: u64,
    document: u64,
    events: Vec<Job58ImEvent>,
    pending: HashMap<String, (&'static str, u64, u64, bool)>,
}

impl Job58ImCapture {
    pub fn reset(&mut self) {
        self.document += 1;
        self.events.clear();
        self.pending.clear();
    }

    pub fn start(&mut self, current_url: &str, frame_id: String) -> bool {
        self.reset();
        if current_url != "about:blank" && !job58_site(current_url) {
            return false;
        }
        self.frame_id = Some(frame_id);
        true
    }

    pub fn stop(&mut self) {
        self.frame_id = None;
        self.reset();
    }

    pub fn on_event(&mut self, method: &str, event: &Value, current_url: &str) -> CaptureAction {
        let Some(ref frame_id) = self.frame_id else {
            return CaptureAction::None;
        };
        let req_id = event
            .get("requestId")
            .and_then(Value::as_str)
            .unwrap_or("");
        if method == "Network.requestWillBeSent" {
            self.pending.remove(req_id);
            let req_url = event
                .pointer("/request/url")
                .and_then(Value::as_str)
                .unwrap_or("");
            let verb = event.pointer("/request/method").and_then(Value::as_str);
            let Some(kind) = job58_im_endpoint(req_url, verb) else {
                return CaptureAction::None;
            };
            let ev_frame = event.get("frameId").and_then(Value::as_str).unwrap_or("");
            let ev_type = event.get("type").and_then(Value::as_str).unwrap_or("");
            let doc_url = event
                .get("documentURL")
                .and_then(Value::as_str)
                .unwrap_or("");
            if ev_frame != frame_id
                || !is_xhr_or_fetch(ev_type)
                || !job58_webim_site(doc_url)
                || !job58_webim_site(current_url)
            {
                return CaptureAction::None;
            }
            self.requests += 1;
            self.pending
                .insert(req_id.to_string(), (kind, self.requests, self.document, false));
            return CaptureAction::None;
        }

        let Some(entry) = self.pending.get_mut(req_id) else {
            return CaptureAction::None;
        };
        match method {
            "Network.responseReceived" => {
                let status = event
                    .pointer("/response/status")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let resp_url = event
                    .pointer("/response/url")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                entry.3 = status == 200 && job58_im_endpoint(resp_url, None) == Some(entry.0);
                CaptureAction::None
            }
            "Network.loadingFailed" => {
                self.pending.remove(req_id);
                CaptureAction::None
            }
            "Network.loadingFinished" => {
                let ok = entry.3;
                let encoded_len = event
                    .get("encodedDataLength")
                    .and_then(Value::as_f64)
                    .unwrap_or(f64::INFINITY);
                if ok && encoded_len <= JOB58_IM_MAX_BODY as f64 {
                    CaptureAction::FetchResponseBody {
                        request_id: req_id.to_string(),
                        max_bytes: JOB58_IM_MAX_BODY,
                    }
                } else {
                    self.pending.remove(req_id);
                    CaptureAction::None
                }
            }
            _ => CaptureAction::None,
        }
    }

    pub fn finish_body(&mut self, request_id: &str, body: &str, base64_encoded: bool) {
        let Some((kind, req, doc, _)) = self.pending.remove(request_id) else {
            return;
        };
        if doc != self.document {
            return;
        }
        let Some(decoded) = decode_cdp_body(body, base64_encoded, JOB58_IM_MAX_BODY) else {
            return;
        };
        let Ok(payload) = serde_json::from_str::<Value>(&decoded) else {
            return;
        };
        if !payload.is_object() {
            return;
        }
        let parsed = match kind {
            "sessions" => job58_public_sessions(&payload),
            "records" => Job58ImPayload::Records(job58_public_records(&payload)),
            "ack" => job58_public_ack(&payload),
            "users" => job58_public_users(&payload),
            _ => return,
        };
        self.sequence += 1;
        self.events.push(Job58ImEvent {
            seq: self.sequence,
            req,
            payload: parsed,
        });
        if self.events.len() > JOB58_IM_MAX_EVENTS {
            let drop_n = self.events.len() - JOB58_IM_MAX_EVENTS;
            self.events.drain(0..drop_n);
        }
    }

    pub fn read(&self, after: u64) -> Value {
        let events: Vec<&Job58ImEvent> = self.events.iter().filter(|e| e.seq > after).collect();
        json!({
            "seq": self.sequence,
            "reqs": self.requests,
            "doc": self.document,
            "events": events,
            "diagnostics": record_diagnostics(&self.events),
        })
    }
}

// ============================================================================
// 6. 鱼泡直聘 (yupao-capture.cjs)
// ============================================================================

pub const YUPAO_API_HOST: &str = "yupao-prod.yupaowang.com";
pub const YUPAO_DISPOSAL_PATH: &str = "/disposal_center/v1/disposal/queryGlobal";
pub const YUPAO_MAX_BODY: usize = 2 * 1024 * 1024;
pub const YUPAO_SIGNAL_BODY: usize = 256 * 1024;
pub const YUPAO_MAX_ITEMS: usize = 100;
pub const YUPAO_MAX_PAGES: usize = 60;
pub const YUPAO_MAX_DETAILS: usize = 20;
pub const YUPAO_MAX_SIGNALS: usize = 20;
pub const YUPAO_MAX_CONTACTS: usize = 40;
pub const YUPAO_MAX_CONVERSATIONS: usize = 200;

/// Global Yupao stop codes (`STOP_CODES` in `yupao-capture.cjs`).
pub const YUPAO_STOP_CODES: [i64; 9] = [
    10_010_029, 10_301, 401, 601, 10_160_001, 429, 1_610_002, 701, 430,
];

/// Global Yupao risk dialogs (`STOP_DIALOGS` in `yupao-capture.cjs`).
pub const YUPAO_STOP_DIALOGS: [&str; 10] = [
    "need_gee_slider",
    "app_qr_verify",
    "disposal",
    "zhanghaoyichang",
    "statusRestrictPublish",
    "IM_fengkongtanchuang1",
    "Face_authentication",
    "Face_authentication1",
    "Face_authentication_risk_2",
    "member_realname1",
];

pub fn yupao_site(value: &str) -> bool {
    parse_https_url(value)
        .is_some_and(|u| matches!(u.host_str(), Some("www.yupao.com" | "yupao.com")))
}

pub fn yupao_endpoint(value: &str) -> Option<&'static str> {
    let url = parse_https_url(value)?;
    if url.host_str() != Some(YUPAO_API_HOST) {
        return None;
    }
    let kind = match url.path() {
        "/job/v2/search/job/search" => "search",
        "/job/v3/list/job/list" => "list",
        "/job/v3/detail/info"
        | "/job/v3/detail/infoSeo"
        | "/job/v2/job/info"
        | "/job/v2/job/infoSeo" => "detail",
        "/reach/v2/im/account/getImToken" => "token",
        "/job/v3/contact/job/im/preCheck" => "precheck",
        "/job/v3/contact/job/im/call" => "call",
        "/reach/v2/im/chat/init" => "init",
        "/reach/v2/im/chat/sendResumeEmail" => "email",
        "/resume/v3/attach/myAttach" => "attach",
        "/reach/v2/im/chat/detailV2" => "chat",
        "/reach/v2/im/chat/pcList" => "convs",
        "/reach/v2/im/config/query" => "imconfig",
        _ => "api",
    };
    Some(kind)
}

fn is_yupao_contact_kind(kind: &str) -> bool {
    matches!(
        kind,
        "precheck" | "call" | "init" | "email" | "attach" | "chat" | "convs" | "imconfig"
    )
}

fn is_yupao_full_body(kind: &str) -> bool {
    matches!(kind, "search" | "list" | "detail")
}

fn yupao_conversation_id(value: Option<&Value>) -> String {
    let Some(s) = value.and_then(Value::as_str) else {
        return String::new();
    };
    if (4..=100).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        s.to_string()
    } else {
        String::new()
    }
}

fn yupao_im_account(value: Option<&Value>) -> String {
    let raw = match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(_)) => digits_str(value, 1, 20),
        _ => return String::new(),
    };
    let digits = match raw.split_once('_') {
        Some((d, "1" | "2")) => d,
        Some(_) => return String::new(),
        None => raw.as_str(),
    };
    if !digits.is_empty() && digits.len() <= 20 && digits.bytes().all(|b| b.is_ascii_digit()) {
        raw
    } else {
        String::new()
    }
}

fn yupao_ids(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(20)
                .filter_map(|v| {
                    let s = match v {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => n.to_string(),
                        _ => return None,
                    };
                    if !s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit()) {
                        Some(s)
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn yupao_tags(value: Option<&Value>) -> Value {
    let list: Vec<Value> = value
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(60)
                .filter_map(|t| {
                    let name = t.get("name")?.as_str()?;
                    if name.trim().is_empty() {
                        return None;
                    }
                    Some(json!({
                        "type": json_int(t.get("type"), 12),
                        "name": clip_str(name, 60),
                    }))
                })
                .collect()
        })
        .unwrap_or_default();
    Value::Array(list)
}

pub fn yupao_conditions(body: &Value) -> Value {
    let obj = body.as_object();
    let filters = obj
        .and_then(|o| o.get("filterCondition"))
        .and_then(Value::as_object);
    let mut occ = Vec::new();
    if let Some(groups) = obj.and_then(|o| o.get("occV2")).and_then(Value::as_array) {
        for g in groups {
            if let Some(g_obj) = g.as_object() {
                occ.extend(yupao_ids(g_obj.get("occIds")));
            }
        }
    }
    occ.truncate(20);
    let salary_code = filters
        .and_then(|f| f.get("salary"))
        .and_then(Value::as_object)
        .map(|s| {
            let low = digits_str(s.get("min"), 1, 20);
            let high = digits_str(s.get("max"), 1, 20);
            if !low.is_empty() || !high.is_empty() {
                format!(
                    "{}_{}",
                    if low.is_empty() { "0" } else { &low },
                    if high.is_empty() { "1" } else { &high }
                )
            } else {
                String::new()
            }
        })
        .unwrap_or_default();
    let settlement = yupao_ids(filters.and_then(|f| f.get("settlementMethod"))).join(",");
    let is_empty_val = |v: &Value| match v {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(m) => m.is_empty(),
        _ => false,
    };
    let mut others: Vec<String> = filters
        .map(|f| {
            f.iter()
                .filter(|(k, v)| {
                    *k != "settlementMethod" && *k != "salary" && !is_empty_val(v)
                })
                .map(|(k, _)| clip_str(k, 60))
                .collect()
        })
        .unwrap_or_default();
    others.sort();
    others.truncate(20);
    json!({
        "keyword": obj.and_then(|o| o.get("keywords")).and_then(Value::as_str).map(|s| clip_str(s, 100)).unwrap_or_default(),
        "areas": yupao_ids(obj.and_then(|o| o.get("areaIds"))),
        "occ": occ,
        "salary": salary_code,
        "settlement": settlement,
        "others": others,
        "page": json_int(obj.and_then(|o| o.get("currentPage")), 12),
        "size": json_int(obj.and_then(|o| o.get("pageSize")), 12),
    })
}

pub fn yupao_public_item(item: &Value) -> Option<Value> {
    let obj = item.as_object()?;
    let job_id = digits_str(obj.get("jobId"), 1, 20);
    if job_id.is_empty() {
        return None;
    }
    let seo = obj.get("seo").and_then(Value::as_object);
    let company = obj.get("companyInfo").and_then(Value::as_object);
    let perfect = obj.get("showPerfect").and_then(Value::as_object);
    let shown = yupao_tags(obj.get("showTags"));
    let salary_from_perfect = perfect
        .and_then(|p| p.get("salary"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let salary = if !salary_from_perfect.is_empty() {
        clip_str(salary_from_perfect, 100)
    } else {
        shown
            .as_array()
            .and_then(|arr| {
                arr.iter()
                    .find(|t| t.get("type").and_then(Value::as_i64) == Some(1))
                    .and_then(|t| t.get("name").and_then(Value::as_str))
            })
            .map(|s| clip_str(s, 100))
            .unwrap_or_default()
    };
    let biz_id = obj
        .get("jobBizId")
        .and_then(Value::as_str)
        .filter(|s| (6..=40).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        .unwrap_or("");
    let description = seo
        .and_then(|s| s.get("detail"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| obj.get("detail").and_then(Value::as_str))
        .map(|s| clip_str(s, 20_000))
        .unwrap_or_default();
    let company_name = company
        .and_then(|c| c.get("enterpriseName"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| company.and_then(|c| c.get("brandName")).and_then(Value::as_str))
        .map(|s| clip_str(s, 250))
        .unwrap_or_default();
    let active = obj
        .get("activeDate")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| obj.get("showDate").and_then(Value::as_str))
        .map(|s| clip_str(s, 50))
        .unwrap_or_default();
    let occupations: Vec<String> = obj
        .get("occInfos")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(10)
                .filter_map(|o| o.get("occName").and_then(Value::as_str))
                .map(|s| clip_str(s, 40))
                .collect()
        })
        .unwrap_or_default();

    Some(json!({
        "jobId": job_id,
        "bizId": biz_id,
        "title": obj.get("title").and_then(Value::as_str).map(|s| clip_str(s, 500)).unwrap_or_default(),
        "description": description,
        "salary": salary,
        "tags": shown,
        "company": company_name,
        "address": obj.get("address").and_then(Value::as_str).map(|s| clip_str(s, 200)).unwrap_or_default(),
        "recruiter": obj.get("userName").and_then(Value::as_str).map(|s| clip_str(s, 50)).unwrap_or_default(),
        "position": obj.get("userPositionName").and_then(Value::as_str).map(|s| clip_str(s, 50)).unwrap_or_default(),
        "active": active,
        "ended": json_int(obj.get("isEnd").and_then(|e| e.get("code")), 12) == Some(2),
        "isIm": obj.get("isIm").and_then(Value::as_bool) == Some(true),
        "isLook": obj.get("isLook").and_then(Value::as_bool) == Some(true),
        "recruitType": json_int(obj.get("recruitType"), 12),
        "occupations": occupations,
    }))
}

pub fn yupao_page_snapshot(
    kind: &str,
    conditions: Option<Value>,
    payload: &Value,
    seq: u64,
) -> Option<Value> {
    let obj = payload.as_object()?;
    let code = json_int(obj.get("code"), 12);
    let data = obj.get("data").and_then(Value::as_object);
    let mut snap = json!({
        "seq": seq,
        "kind": kind,
        "conditions": conditions.unwrap_or(Value::Null),
        "code": code,
        "message": obj.get("message").and_then(Value::as_str).map(|s| clip_str(s, 200)).unwrap_or_default(),
        "total": json_int(data.and_then(|d| d.get("total")), 12),
        "items": [],
    });
    if code != Some(0) {
        return Some(snap);
    }
    let list = data?.get("list")?.as_array()?;
    if list.len() > YUPAO_MAX_ITEMS {
        return None;
    }
    let mut items = Vec::with_capacity(list.len());
    for raw in list {
        items.push(yupao_public_item(raw)?);
    }
    snap["items"] = Value::Array(items);
    Some(snap)
}

pub fn yupao_public_detail(data: &Value, seq: u64) -> Option<Value> {
    let obj = data.as_object()?;
    let job_id = digits_str(obj.get("jobId"), 1, 20);
    if job_id.is_empty() {
        return None;
    }
    let perfect = obj
        .get("showPerfects")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_object);
    let areas = obj.get("urbanAreas").and_then(Value::as_object);
    let specifics = obj.get("aboutInfoSpecifics").and_then(Value::as_object);
    let post = specifics
        .and_then(|s| s.get("postInfo"))
        .and_then(Value::as_object);
    let str_list = |key: &str| -> Vec<String> {
        perfect
            .and_then(|p| p.get(key))
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .take(20)
                    .filter_map(Value::as_str)
                    .map(|s| clip_str(s, 60))
                    .collect()
            })
            .unwrap_or_default()
    };
    let str_field = |src: Option<&Map<String, Value>>, key: &str, limit: usize| -> String {
        src.and_then(|m| m.get(key))
            .and_then(Value::as_str)
            .map(|s| clip_str(s, limit))
            .unwrap_or_default()
    };
    let title = str_field(Some(obj), "rawTitle", 500);
    let company = str_field(Some(obj), "companyName", 250);
    Some(json!({
        "seq": seq,
        "jobId": job_id,
        "title": if !title.is_empty() { title } else { str_field(Some(obj), "title", 500) },
        "description": str_field(Some(obj), "detail", 20_000),
        "company": if !company.is_empty() { company } else { str_field(Some(obj), "companyBrandName", 250) },
        "address": str_field(Some(obj), "address", 200),
        "city": str_field(areas, "cityName", 40),
        "county": str_field(areas, "countyName", 40),
        "salary": str_field(perfect, "salary", 100),
        "settlement": str_field(perfect, "settlementMethod", 40),
        "welfare": str_list("welfare"),
        "education": str_field(perfect, "educationalRequirements", 40),
        "experience": str_field(perfect, "workExperience", 40),
        "labels": str_list("selectLabelList"),
        "tags": yupao_tags(obj.get("showTags")),
        "ended": json_int(obj.get("isEnd").and_then(|e| e.get("code")), 12) == Some(2),
        "posted": post.and_then(|p| p.get("hasPost")).and_then(Value::as_bool) == Some(true),
        "postText": str_field(post, "btnText", 20),
        "isIm": specifics.and_then(|s| s.get("isIm")).and_then(Value::as_bool) == Some(true),
        "isLook": specifics.and_then(|s| s.get("isLook")).and_then(Value::as_bool) == Some(true),
        "recruiter": str_field(Some(obj), "userName", 50),
        "position": str_field(Some(obj), "userPositionName", 50),
        "active": str_field(Some(obj), "activeDate", 50),
    }))
}

pub fn yupao_request_fields(kind: &str, body: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(obj) = body.as_object() else {
        return out;
    };
    match kind {
        "precheck" | "call" | "email" => {
            out.insert("jobId".into(), json!(digits_str(obj.get("jobId"), 1, 20)));
            out.insert("postType".into(), json!(json_int(obj.get("postType"), 12)));
            out.insert("scene".into(), json!(json_int(obj.get("scene"), 12)));
        }
        "init" => {
            out.insert("jobId".into(), json!(digits_str(obj.get("infoId"), 1, 20)));
            out.insert("postType".into(), json!(json_int(obj.get("postType"), 12)));
            out.insert("fromType".into(), json!(json_int(obj.get("fromType"), 12)));
            let attached = obj
                .get("resumeAttachUuid")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            out.insert("attached".into(), json!(attached));
        }
        "chat" => {
            out.insert(
                "conversationId".into(),
                json!(yupao_conversation_id(obj.get("conversationId"))),
            );
        }
        _ => {}
    }
    out
}

pub fn yupao_contact_event(
    kind: &str,
    request: &Map<String, Value>,
    payload: &Value,
    seq: u64,
) -> Option<Value> {
    let obj = payload.as_object()?;
    let data = obj.get("data").and_then(Value::as_object);
    let mut ev = Map::new();
    ev.insert("seq".into(), json!(seq));
    ev.insert("kind".into(), json!(kind));
    for (k, v) in request {
        ev.insert(k.clone(), v.clone());
    }
    ev.insert("code".into(), json!(json_int(obj.get("code"), 12)));
    ev.insert(
        "dialog".into(),
        json!(data
            .and_then(|d| d.get("dialogData"))
            .and_then(|dd| dd.get("dialogIdentify"))
            .and_then(Value::as_str)
            .map(|s| clip_str(s, 80))
            .unwrap_or_default()),
    );
    ev.insert(
        "message".into(),
        json!(obj
            .get("message")
            .and_then(Value::as_str)
            .map(|s| clip_str(s, 200))
            .unwrap_or_default()),
    );
    match kind {
        "call" => {
            let call_tel = data
                .and_then(|d| d.get("callTel"))
                .is_some_and(|v| !v.is_null() && *v != Value::Bool(false) && *v != Value::String(String::new()) && v.as_i64() != Some(0));
            ev.insert("callTel".into(), json!(call_tel));
        }
        "init" => {
            ev.insert(
                "conversationId".into(),
                json!(yupao_conversation_id(data.and_then(|d| d.get("conversationId")))),
            );
        }
        "attach" => {
            let count = data
                .and_then(|d| d.get("fileList"))
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter(|f| json_int(f.get("checkStatus"), 12) != Some(3))
                        .count()
                });
            ev.insert("count".into(), json!(count));
        }
        "chat" => {
            let info = data
                .and_then(|d| d.get("infoDetail"))
                .and_then(Value::as_object);
            let send = data
                .and_then(|d| d.get("rightsStatusInfo"))
                .and_then(Value::as_array)
                .and_then(|rights| {
                    rights
                        .iter()
                        .find(|r| r.get("type").and_then(Value::as_str) == Some("sendMsg"))
                })
                .map(|r| json_int(r.get("hasImRight"), 12) == Some(1));
            let conv_id = yupao_conversation_id(data.and_then(|d| d.get("conversationId")));
            let fallback_conv = request
                .get("conversationId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let job_id = {
                let a = digits_str(data.and_then(|d| d.get("relatedJobId")), 1, 20);
                if !a.is_empty() {
                    a
                } else {
                    let b = digits_str(info.and_then(|i| i.get("relatedInfoId")), 1, 20);
                    if !b.is_empty() {
                        b
                    } else {
                        digits_str(info.and_then(|i| i.get("infoId")), 1, 20)
                    }
                }
            };
            ev.insert(
                "conversationId".into(),
                json!(if !conv_id.is_empty() {
                    conv_id
                } else {
                    fallback_conv
                }),
            );
            ev.insert(
                "peer".into(),
                json!(yupao_im_account(data.and_then(|d| d.get("toUserId")))),
            );
            ev.insert("name".into(), json!(clean_label(data.and_then(|d| d.get("toUserName")))));
            ev.insert("remark".into(), json!(clean_label(data.and_then(|d| d.get("toUserRemark")))));
            ev.insert("jobId".into(), json!(job_id));
            ev.insert("send".into(), json!(send));
        }
        "convs" => {
            let items: Vec<Value> = data
                .and_then(|d| d.get("list"))
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .take(YUPAO_MAX_CONVERSATIONS)
                        .filter_map(|item| {
                            let peer = yupao_im_account(item.get("toUserImId"));
                            let conv = yupao_conversation_id(item.get("conversationId"));
                            if peer.is_empty() || conv.is_empty() {
                                return None;
                            }
                            Some(json!({
                                "peer": peer,
                                "conversationId": conv,
                                "name": clean_label(item.get("toUserName")),
                                "jobId": digits_str(item.get("relatedJobId"), 1, 20),
                            }))
                        })
                        .collect()
                })
                .unwrap_or_default();
            ev.insert("items".into(), Value::Array(items));
        }
        "imconfig" => {
            let cfg = data
                .and_then(|d| d.get("chatConfig"))
                .and_then(Value::as_object)
                .filter(|c| !c.is_empty())
                .or(data);
            ev.insert(
                "maxWords".into(),
                json!(json_int(cfg.and_then(|c| c.get("maxMessageWordCountLimit")), 12)),
            );
            ev.insert(
                "phoneIntercept".into(),
                json!(cfg.and_then(|c| c.get("sendPhoneNumberInterceptSwitch")).and_then(Value::as_bool)),
            );
        }
        _ => {}
    }
    Some(Value::Object(ev))
}

/// Extract Tencent IM credentials from Yupao's own `getImToken` reply.
/// These stay strictly in-process and never enter `read()` output.
pub fn yupao_im_credentials(payload: &Value) -> Option<TimCredentials> {
    if json_int(payload.get("code"), 12) != Some(0) {
        return None;
    }
    let data = payload.get("data")?.as_object()?;
    let user_id = match data.get("imAccount")? {
        Value::Number(_) => digits_str(data.get("imAccount"), 1, 20),
        Value::String(s) => s.clone(),
        _ => return None,
    };
    if user_id.is_empty()
        || user_id.len() > 64
        || !user_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return None;
    }
    let user_sig = data.get("imToken")?.as_str()?;
    if user_sig.len() < 16 || user_sig.len() > 4096 {
        return None;
    }
    let app_id = json_int(data.get("imAppid"), 12).unwrap_or(0);
    Some(TimCredentials {
        sdk_app_id: if app_id > 0 {
            app_id as u64
        } else {
            crate::tim_reader::YUPAO_SDK_APP_ID
        },
        user_id,
        user_sig: user_sig.to_string(),
    })
}

/// Risk/response signal matching `signal(path, payload)` in `desktop/yupao-capture.cjs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct YupaoSignal {
    pub seq: u64,
    pub path: String,
    pub code: Option<i64>,
    pub dialog: String,
    pub message: String,
    pub release: String,
    pub stop: bool,
}

pub fn yupao_signal(path: &str, payload: &Value) -> Option<YupaoSignal> {
    let obj = payload.as_object()?;
    let code = json_int(obj.get("code"), 12);
    let data = obj.get("data").and_then(Value::as_object);
    let popup = data
        .and_then(|d| d.get("dialogData"))
        .and_then(Value::as_object);
    let template = data
        .and_then(|d| d.get("template"))
        .and_then(Value::as_object)
        .filter(|t| !t.is_empty())
        .or_else(|| {
            popup
                .and_then(|p| p.get("template"))
                .and_then(Value::as_object)
        });
    let mut dialog = popup
        .and_then(|p| p.get("dialogIdentify"))
        .and_then(Value::as_str)
        .map(|s| clip_str(s, 80))
        .unwrap_or_default();
    let has_actions = data
        .and_then(|d| d.get("actionCodes"))
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    let disposal_result = data.and_then(|d| d.get("result")).and_then(Value::as_bool) == Some(true);
    if path == YUPAO_DISPOSAL_PATH && code == Some(0) && (disposal_result || has_actions) {
        dialog = "disposal".into();
    }
    if code == Some(0) && dialog.is_empty() {
        return None;
    }
    let release = template
        .and_then(|t| t.get("releaseTime"))
        .map(|v| match v {
            Value::String(s) => clip_str(s, 40),
            Value::Number(n) => clip_str(&n.to_string(), 40),
            _ => String::new(),
        })
        .unwrap_or_default();
    let dialog_norm = dialog.strip_suffix("_Web").unwrap_or(&dialog);
    let stop = code.is_some_and(|c| YUPAO_STOP_CODES.contains(&c))
        || YUPAO_STOP_DIALOGS.contains(&dialog_norm);
    Some(YupaoSignal {
        seq: 0,
        path: clip_str(path, 120),
        code,
        dialog,
        message: obj
            .get("message")
            .and_then(Value::as_str)
            .map(|s| clip_str(s, 200))
            .unwrap_or_default(),
        release,
        stop,
    })
}

#[derive(Debug, Clone)]
struct YupaoPending {
    kind: &'static str,
    path: String,
    document: u64,
    ok: bool,
    conditions: Option<Value>,
    request: Map<String, Value>,
}

#[derive(Debug, Default)]
pub struct YupaoCapture {
    frame_id: Option<String>,
    sequence: u64,
    document: u64,
    pages: Vec<Value>,
    details: Vec<Value>,
    signals: Vec<YupaoSignal>,
    contacts: Vec<Value>,
    risk: Option<YupaoSignal>,
    pending: HashMap<String, YupaoPending>,
    latest_credentials: Option<TimCredentials>,
}

impl YupaoCapture {
    /// Reset document-scoped lists while preserving `risk`, `signals`, and `contacts` across redirects.
    pub fn reset(&mut self) {
        self.document += 1;
        self.pages.clear();
        self.details.clear();
        self.pending.clear();
    }

    pub fn clear(&mut self) {
        self.reset();
        self.signals.clear();
        self.contacts.clear();
        self.risk = None;
    }

    pub fn start(&mut self, current_url: &str, frame_id: String) -> bool {
        self.clear();
        if current_url != "about:blank" && !yupao_site(current_url) {
            return false;
        }
        self.frame_id = Some(frame_id);
        true
    }

    pub fn stop(&mut self) {
        self.frame_id = None;
        self.clear();
        self.latest_credentials = None;
    }

    /// Take the latest captured in-process `TimCredentials` (never exposed in `read()`).
    pub fn take_credentials(&mut self) -> Option<TimCredentials> {
        self.latest_credentials.take()
    }

    pub fn on_event(&mut self, method: &str, event: &Value, current_url: &str) -> CaptureAction {
        let Some(ref frame_id) = self.frame_id else {
            return CaptureAction::None;
        };
        let req_id = event
            .get("requestId")
            .and_then(Value::as_str)
            .unwrap_or("");
        if method == "Network.requestWillBeSent" {
            self.pending.remove(req_id);
            let req_url = event
                .pointer("/request/url")
                .and_then(Value::as_str)
                .unwrap_or("");
            let Some(kind) = yupao_endpoint(req_url) else {
                return CaptureAction::None;
            };
            let ev_frame = event.get("frameId").and_then(Value::as_str).unwrap_or("");
            let verb = event
                .pointer("/request/method")
                .and_then(Value::as_str)
                .unwrap_or("");
            let ev_type = event.get("type").and_then(Value::as_str).unwrap_or("");
            let doc_url = event
                .get("documentURL")
                .and_then(Value::as_str)
                .unwrap_or("");
            if ev_frame != frame_id
                || verb != "POST"
                || !is_xhr_or_fetch(ev_type)
                || !yupao_site(doc_url)
                || !yupao_site(current_url)
            {
                return CaptureAction::None;
            }
            let path = parse_https_url(req_url)
                .map(|u| u.path().to_string())
                .unwrap_or_default();
            let post_data = event.pointer("/request/postData").and_then(Value::as_str);
            let has_post_data = event
                .pointer("/request/hasPostData")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut action = CaptureAction::None;
            let mut entry = YupaoPending {
                kind,
                path,
                document: self.document,
                ok: false,
                conditions: None,
                request: Map::new(),
            };
            if let Some(pd) = post_data {
                if pd.len() <= 64 * 1024 {
                    if let Ok(parsed) = serde_json::from_str::<Value>(pd) {
                        if kind == "search" || kind == "list" {
                            entry.conditions = Some(yupao_conditions(&parsed));
                        } else if is_yupao_contact_kind(kind) {
                            entry.request = yupao_request_fields(kind, &parsed);
                        }
                    }
                }
            } else if has_post_data && (kind == "search" || kind == "list" || is_yupao_contact_kind(kind)) {
                action = CaptureAction::FetchPostData {
                    request_id: req_id.to_string(),
                };
            }
            self.pending.insert(req_id.to_string(), entry);
            return action;
        }

        let Some(entry) = self.pending.get_mut(req_id) else {
            return CaptureAction::None;
        };
        match method {
            "Network.responseReceived" => {
                let status = event
                    .pointer("/response/status")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let resp_url = event
                    .pointer("/response/url")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let mime = event
                    .pointer("/response/mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                entry.ok =
                    status == 200 && yupao_endpoint(resp_url) == Some(entry.kind) && is_json_mime(mime);
                CaptureAction::None
            }
            "Network.loadingFailed" => {
                self.pending.remove(req_id);
                CaptureAction::None
            }
            "Network.loadingFinished" => {
                let limit = if is_yupao_full_body(entry.kind) {
                    YUPAO_MAX_BODY
                } else {
                    YUPAO_SIGNAL_BODY
                };
                let ok = entry.ok;
                let encoded_len = event
                    .get("encodedDataLength")
                    .and_then(Value::as_f64)
                    .unwrap_or(f64::INFINITY);
                if ok && encoded_len <= limit as f64 {
                    CaptureAction::FetchResponseBody {
                        request_id: req_id.to_string(),
                        max_bytes: limit,
                    }
                } else {
                    self.pending.remove(req_id);
                    CaptureAction::None
                }
            }
            _ => CaptureAction::None,
        }
    }

    pub fn finish_post_data(&mut self, request_id: &str, post_data: &str) {
        if post_data.len() > 64 * 1024 {
            return;
        }
        let Ok(parsed) = serde_json::from_str::<Value>(post_data) else {
            return;
        };
        if let Some(entry) = self.pending.get_mut(request_id) {
            if entry.kind == "search" || entry.kind == "list" {
                entry.conditions = Some(yupao_conditions(&parsed));
            } else if is_yupao_contact_kind(entry.kind) {
                entry.request = yupao_request_fields(entry.kind, &parsed);
            }
        }
    }

    pub fn finish_body(&mut self, request_id: &str, body: &str, base64_encoded: bool) {
        let Some(entry) = self.pending.remove(request_id) else {
            return;
        };
        let limit = if is_yupao_full_body(entry.kind) {
            YUPAO_MAX_BODY
        } else {
            YUPAO_SIGNAL_BODY
        };
        let Some(decoded) = decode_cdp_body(body, base64_encoded, limit) else {
            return;
        };
        let Ok(payload) = serde_json::from_str::<Value>(&decoded) else {
            return;
        };
        self.record(entry, &payload);
    }

    /// Record a decoded Yupao API reply directly (useful both from CDP and unit tests).
    pub fn record_payload(&mut self, kind: &'static str, path: &str, conditions: Option<Value>, request: Map<String, Value>, payload: &Value) {
        self.record(
            YupaoPending {
                kind,
                path: path.to_string(),
                document: self.document,
                ok: true,
                conditions,
                request,
            },
            payload,
        );
    }

    fn record(&mut self, entry: YupaoPending, payload: &Value) {
        if let Some(mut sig) = yupao_signal(&entry.path, payload) {
            self.sequence += 1;
            sig.seq = self.sequence;
            if sig.stop && self.risk.is_none() {
                self.risk = Some(sig.clone());
            }
            self.signals.push(sig);
            if self.signals.len() > YUPAO_MAX_SIGNALS {
                let drop_n = self.signals.len() - YUPAO_MAX_SIGNALS;
                self.signals.drain(0..drop_n);
            }
        }
        // Keep contact/risk evidence across navigation, but never mix old jobs or tokens.
        if entry.document != self.document && !is_yupao_contact_kind(entry.kind) {
            return;
        }
        if entry.kind == "search" || entry.kind == "list" {
            if let Some(snap) =
                yupao_page_snapshot(entry.kind, entry.conditions, payload, self.sequence + 1)
            {
                self.sequence += 1;
                self.pages.push(snap);
                if self.pages.len() > YUPAO_MAX_PAGES {
                    let drop_n = self.pages.len() - YUPAO_MAX_PAGES;
                    self.pages.drain(0..drop_n);
                }
            }
        } else if entry.kind == "detail" && json_int(payload.get("code"), 12) == Some(0) {
            if let Some(data) = payload.get("data") {
                if let Some(detail) = yupao_public_detail(data, self.sequence + 1) {
                    self.sequence += 1;
                    self.details.push(detail);
                    if self.details.len() > YUPAO_MAX_DETAILS {
                        let drop_n = self.details.len() - YUPAO_MAX_DETAILS;
                        self.details.drain(0..drop_n);
                    }
                }
            }
        } else if entry.kind == "token" {
            if let Some(creds) = yupao_im_credentials(payload) {
                self.latest_credentials = Some(creds);
            }
        } else if is_yupao_contact_kind(entry.kind) {
            if let Some(contact) =
                yupao_contact_event(entry.kind, &entry.request, payload, self.sequence + 1)
            {
                self.sequence += 1;
                self.contacts.push(contact);
                if self.contacts.len() > YUPAO_MAX_CONTACTS {
                    let drop_n = self.contacts.len() - YUPAO_MAX_CONTACTS;
                    self.contacts.drain(0..drop_n);
                }
            }
        }
    }

    pub fn read(&self, after: u64) -> Value {
        let pages: Vec<&Value> = self
            .pages
            .iter()
            .filter(|p| p.get("seq").and_then(Value::as_u64).unwrap_or(0) > after)
            .collect();
        let details: Vec<&Value> = self
            .details
            .iter()
            .filter(|d| d.get("seq").and_then(Value::as_u64).unwrap_or(0) > after)
            .collect();
        let contacts: Vec<&Value> = self
            .contacts
            .iter()
            .filter(|c| c.get("seq").and_then(Value::as_u64).unwrap_or(0) > after)
            .collect();
        json!({
            "seq": self.sequence,
            "risk": self.risk,
            "signals": self.signals,
            "pages": pages,
            "details": details,
            "contacts": contacts,
        })
    }
}
