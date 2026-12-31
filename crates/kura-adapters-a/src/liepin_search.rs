//! Liepin search XHR receipt validator and query canonicalizer.
//! Ported from `src/boss_cli/liepin_search_responses.py` and `desktop/liepin-list-capture.cjs`.

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;
use url::Url;

pub const MAX_BODY: usize = 2 * 1024 * 1024;
pub const MAX_REQUEST: usize = 64 * 1024;
pub const MAX_JOBS: usize = 250;
pub const SAFE_INTEGER: u64 = (1u64 << 53) - 1;

pub const QUERY_FIELDS: &[&str] = &[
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

pub const TRACKING_FIELDS: &[&str] = &[
    "ckId",
    "skId",
    "fkId",
    "scene",
    "inputFrom",
    "headId",
    "oldCkId",
    "suggestId",
    "sfrom",
];

pub use kura_browser::captures::LiepinJobRef as SearchJobRef;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedSearchRequest {
    pub query: BTreeMap<String, String>,
    #[serde(rename = "ckId")]
    pub ck_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedSearchReceipt {
    pub query: BTreeMap<String, String>,
    pub count: usize,
    pub empty: bool,
    pub jobs: Vec<SearchJobRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureReceipt {
    pub query: BTreeMap<String, String>,
    pub count: usize,
    pub empty: bool,
    pub jobs: Vec<SearchJobRef>,
    pub seq: u64,
    pub request: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureReadState {
    pub version: u64,
    pub doc: u64,
    pub epoch: u64,
    pub seq: u64,
    pub reqs: u64,
    #[serde(rename = "latestRequest")]
    pub latest_request: u64,
    pub pending: bool,
    pub receipt: Option<CaptureReceipt>,
}

fn is_valid_text(value: &str, limit: usize) -> bool {
    value.encode_utf16().count() <= limit && !value.chars().any(|c| matches!(c, '\0' | '\r' | '\n'))
}

fn json_integer(value: Option<&Value>) -> Option<u64> {
    let v = value?;
    if v.is_boolean() {
        return None;
    }
    if let Some(u) = v.as_u64() {
        return (u <= SAFE_INTEGER).then_some(u);
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() && f >= 0.0 && f <= SAFE_INTEGER as f64 && f.fract() == 0.0 {
            return Some(f as u64);
        }
    }
    None
}

fn is_marker(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn valid_job_id(value: Option<&Value>) -> Option<String> {
    let v = value?;
    if let Some(n) = json_integer(Some(v)) {
        if n > 0 {
            return Some(n.to_string());
        }
        return None;
    }
    let s = v.as_str()?;
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^[1-9][0-9]{0,19}$").unwrap());
    re.is_match(s).then(|| s.to_string())
}

fn valid_job_kind(value: Option<&Value>) -> Option<String> {
    let v = value?;
    if v.is_boolean() {
        return None;
    }
    if let Some(n) = json_integer(Some(v)) {
        return match n {
            1 => Some("1".to_string()),
            2 => Some("2".to_string()),
            _ => None,
        };
    }
    match v.as_str()? {
        "1" => Some("1".to_string()),
        "2" => Some("2".to_string()),
        _ => None,
    }
}

fn has_bad_percent_escape(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'%'
            && (i + 2 >= bytes.len()
                || !bytes[i + 1].is_ascii_hexdigit()
                || !bytes[i + 2].is_ascii_hexdigit())
        {
            return true;
        }
    }
    false
}

fn percent_decode_strict(raw: &str) -> Option<String> {
    if has_bad_percent_escape(raw) {
        return None;
    }
    let mut out = Vec::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = (bytes[i + 1] as char).to_digit(16)? as u8;
            let lo = (bytes[i + 2] as char).to_digit(16)? as u8;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

pub fn search_page(url: &str) -> bool {
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    parsed.scheme() == "https"
        && parsed.host_str() == Some("www.liepin.com")
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && matches!(parsed.port(), None | Some(443))
        && matches!(parsed.path(), "/zhaopin" | "/zhaopin/")
}

pub fn endpoint(url: &str) -> bool {
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    parsed.scheme() == "https"
        && parsed.host_str() == Some("api-c.liepin.com")
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && matches!(parsed.port(), None | Some(443))
        && parsed.path() == "/api/com.liepin.searchfront4c.pc-search-job"
        && parsed.query().is_none()
        && parsed.fragment().is_none()
}

/// Only the documented public query fields and their two observed aliases (`city`, `pubTime`).
pub fn canonical_query(form: &serde_json::Map<String, Value>) -> Option<BTreeMap<String, String>> {
    for key in form.keys() {
        if !QUERY_FIELDS.contains(&key.as_str()) && key != "city" && key != "pubTime" {
            return None;
        }
    }
    let mut query = BTreeMap::new();
    for &key in QUERY_FIELDS {
        let val_str = match form.get(key) {
            None => match key {
                "currentPage" => "0".to_string(),
                "pageSize" => "40".to_string(),
                _ => String::new(),
            },
            Some(v) => {
                if (key == "currentPage" || key == "pageSize") && !v.is_string() {
                    json_integer(Some(v))?.to_string()
                } else {
                    v.as_str()?.to_string()
                }
            }
        };
        if !is_valid_text(&val_str, 2000) {
            return None;
        }
        query.insert(key.to_string(), val_str);
    }
    if query.get("key")?.trim().is_empty() {
        return None;
    }
    for key in ["currentPage", "pageSize"] {
        let raw = query.get(key)?;
        if !is_digits(raw) {
            return None;
        }
        let number: u64 = raw.parse().ok()?;
        if number > SAFE_INTEGER || (key == "pageSize" && !(1..=MAX_JOBS as u64).contains(&number)) {
            return None;
        }
        query.insert(key.to_string(), number.to_string());
    }
    let city = match form.get("city") {
        None => "",
        Some(v) => v.as_str()?,
    };
    let pub_time = match form.get("pubTime") {
        None => "",
        Some(v) => v.as_str()?,
    };
    if !is_valid_text(city, 2000) || !is_valid_text(pub_time, 2000) {
        return None;
    }
    let dq = query.get("dq").cloned().unwrap_or_default();
    let hr = query.get("hrActiveTimeCode").cloned().unwrap_or_default();
    if (!city.is_empty() && !dq.is_empty() && city != dq)
        || (!pub_time.is_empty() && !hr.is_empty() && pub_time != hr)
    {
        return None;
    }
    query.insert(
        "dq".to_string(),
        if dq.is_empty() {
            city.to_string()
        } else {
            dq
        },
    );
    query.insert(
        "hrActiveTimeCode".to_string(),
        if hr.is_empty() {
            pub_time.to_string()
        } else {
            hr
        },
    );
    let salary_code = query.get("salaryCode").cloned().unwrap_or_default();
    if salary_code.contains('$') {
        let parts: Vec<&str> = salary_code.split('$').collect();
        if parts.len() != 2 || !parts.iter().all(|p| is_digits(p)) {
            return None;
        }
        let sal_low = query.get("salaryLow").cloned().unwrap_or_default();
        let sal_high = query.get("salaryHigh").cloned().unwrap_or_default();
        if (!sal_low.is_empty() && sal_low != parts[0])
            || (!sal_high.is_empty() && sal_high != parts[1])
        {
            return None;
        }
        query.insert("salaryLow".to_string(), parts[0].to_string());
        query.insert("salaryHigh".to_string(), parts[1].to_string());
        query.insert("salaryCode".to_string(), String::new());
    }
    Some(query)
}

/// Project a public Liepin search URL without keeping its URL or tracking values.
pub fn canonical_query_url(url: &str) -> Option<BTreeMap<String, String>> {
    if !search_page(url) {
        return None;
    }
    let parsed = Url::parse(url).ok()?;
    let raw = parsed.query().unwrap_or("");
    if has_bad_percent_escape(raw) {
        return None;
    }
    let mut form = serde_json::Map::new();
    let mut seen = HashSet::new();
    if !raw.is_empty() {
        for pair in raw.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k_raw, v_raw) = match pair.split_once('=') {
                Some((k, v)) => (k, v),
                None => return None,
            };
            let key = percent_decode_strict(&k_raw.replace('+', " "))?;
            let value = percent_decode_strict(&v_raw.replace('+', " "))?;
            if !seen.insert(key.clone()) {
                return None;
            }
            if QUERY_FIELDS.contains(&key.as_str()) || key == "city" || key == "pubTime" {
                form.insert(key, Value::String(value));
            } else if !TRACKING_FIELDS.contains(&key.as_str()) && !value.is_empty() {
                return None;
            }
        }
    }
    canonical_query(&form)
}

/// Keep only a fixed query and an internal response-echo marker (`ckId`).
pub fn parse_search_request(post_data: &str) -> Option<ParsedSearchRequest> {
    if post_data.encode_utf16().count() > MAX_REQUEST || post_data.len() > MAX_REQUEST {
        return None;
    }
    let payload: Value = serde_json::from_str(post_data).ok()?;
    let data = payload.get("data")?.as_object()?;
    let pass_through = data.get("passThroughForm")?.as_object()?;
    let cond = data.get("mainSearchPcConditionForm")?.as_object()?;
    let query = canonical_query(cond)?;
    let ck_id = pass_through.get("ckId")?.as_str()?;
    is_marker(ck_id).then(|| ParsedSearchRequest {
        query,
        ck_id: ck_id.to_string(),
    })
}

/// Validate a positive reply, including the observed omitted-list empty shape.
pub fn parse_search_response(
    payload: &Value,
    request: &ParsedSearchRequest,
) -> Option<ParsedSearchReceipt> {
    if !is_marker(&request.ck_id) {
        return None;
    }
    let req_form: serde_json::Map<String, Value> = request
        .query
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    if canonical_query(&req_form)? != request.query {
        return None;
    }
    let obj = payload.as_object()?;
    let flag = obj.get("flag")?;
    if flag.is_boolean() || flag.as_i64() != Some(1) {
        return None;
    }
    let data = obj.get("data")?.as_object()?;
    let passed = data.get("passThroughData")?.as_object()?;
    if passed.get("ckId").and_then(Value::as_str) != Some(request.ck_id.as_str()) {
        return None;
    }
    let result = data.get("data")?.as_object()?;
    let pages = data.get("pagination")?.as_object()?;
    let cur_page = json_integer(pages.get("currentPage"))?;
    let page_size = json_integer(pages.get("pageSize"))?;
    let total_page = json_integer(pages.get("totalPage"))?;
    let total_counts = json_integer(pages.get("totalCounts"))?;
    let has_next = pages.get("hasNext")?.as_bool()?;
    let expected_cur: u64 = request.query.get("currentPage")?.parse().ok()?;
    let expected_size: u64 = request.query.get("pageSize")?.parse().ok()?;
    if cur_page != expected_cur || page_size != expected_size {
        return None;
    }

    let jobs: &[Value] = match result.get("jobCardList") {
        None => &[],
        Some(v) => v.as_array()?.as_slice(),
    };
    if jobs.len() > MAX_JOBS {
        return None;
    }
    if jobs.is_empty() {
        if result
            .keys()
            .any(|k| k != "jobCardList" && k != "jobSubscribeInfo")
        {
            return None;
        }
        let subscribe = result.get("jobSubscribeInfo")?.as_object()?;
        for key in ["keyword", "qrUrl", "dqCode", "dqName", "id"] {
            let val = subscribe.get(key)?.as_str()?;
            if !is_valid_text(val, 2000) {
                return None;
            }
        }
        if subscribe.get("keyword").and_then(Value::as_str)
            != Some(request.query.get("key")?.as_str())
            || subscribe.get("dqCode").and_then(Value::as_str)
                != Some(request.query.get("dq")?.as_str())
            || cur_page != 0
            || page_size != 40
            || total_page != 0
            || total_counts != 0
            || has_next
        {
            return None;
        }
    } else if total_page < 1 || total_counts < 1 || cur_page >= total_page {
        return None;
    }

    let mut public = Vec::with_capacity(jobs.len());
    for item in jobs {
        let item_obj = item.as_object()?;
        let job_obj = item_obj.get("job")?.as_object()?;
        let job_id = valid_job_id(job_obj.get("jobId"))?;
        let job_kind = valid_job_kind(job_obj.get("jobKind"))?;
        if let Some(raw_meta_val) = item_obj.get("dataInfo") {
            if !raw_meta_val.is_null() {
                let raw_meta = raw_meta_val.as_str()?;
                if !raw_meta.is_empty() {
                    if !is_valid_text(raw_meta, 16 * 1024) {
                        return None;
                    }
                    let decoded = percent_decode_strict(raw_meta)?;
                    let meta: Value = serde_json::from_str(&decoded).ok()?;
                    let meta_obj = meta.as_object()?;
                    if let Some(mid) = meta_obj.get("jobId") {
                        if valid_job_id(Some(mid)).as_deref() != Some(job_id.as_str()) {
                            return None;
                        }
                    }
                    if let Some(mk) = meta_obj.get("jobKind") {
                        if valid_job_kind(Some(mk)).as_deref() != Some(job_kind.as_str()) {
                            return None;
                        }
                    }
                    for key in ["ckId", "skId", "fkId"] {
                        if let Some(mv) = meta_obj.get(key) {
                            let ms = mv.as_str()?;
                            if !is_valid_text(ms, 2000)
                                || passed.get(key).and_then(Value::as_str) != Some(ms)
                            {
                                return None;
                            }
                        }
                    }
                }
            }
        }
        public.push(SearchJobRef {
            id: job_id,
            kind: job_kind,
            url: String::new(),
            title: String::new(),
            company: String::new(),
            company_id: String::new(),
            location: String::new(),
            salary: String::new(),
        });
    }

    Some(ParsedSearchReceipt {
        query: request.query.clone(),
        count: public.len(),
        empty: public.is_empty(),
        jobs: public,
    })
}

/// SHA-256 fingerprint of a canonical query excluding pagination fields.
pub fn query_hash(query: &BTreeMap<String, String>) -> String {
    let scope: BTreeMap<&str, &str> = query
        .iter()
        .filter(|(k, _)| k.as_str() != "currentPage" && k.as_str() != "pageSize")
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let encoded = serde_json::to_string(&scope).unwrap_or_default();
    let digest = Sha256::digest(encoded.as_bytes());
    hex::encode(digest)
}

/// Validate a raw capture state returned by the browser driver.
pub fn validate_capture_state(raw: &Value) -> Option<CaptureReadState> {
    let obj = raw.as_object()?;
    if obj.get("version").and_then(Value::as_u64) != Some(1) {
        return None;
    }
    let doc = json_integer(obj.get("doc"))?;
    let epoch = json_integer(obj.get("epoch"))?;
    let seq = json_integer(obj.get("seq"))?;
    let reqs = json_integer(obj.get("reqs"))?;
    let latest_request = json_integer(obj.get("latestRequest"))?;
    let pending = obj.get("pending")?.as_bool()?;

    let receipt = match obj.get("receipt") {
        None | Some(Value::Null) => None,
        Some(rv) => {
            let ro = rv.as_object()?;
            let r_seq = json_integer(ro.get("seq"))?;
            let r_req = json_integer(ro.get("request"))?;
            let r_count = json_integer(ro.get("count"))? as usize;
            let r_empty = ro.get("empty")?.as_bool()?;
            if pending
                || r_seq != seq
                || r_req != latest_request
                || r_req == 0
                || r_req > reqs
                || r_count > MAX_JOBS
                || r_empty != (r_count == 0)
            {
                return None;
            }
            let jobs_arr = ro.get("jobs")?.as_array()?;
            if jobs_arr.len() != r_count {
                return None;
            }
            let mut jobs = Vec::with_capacity(r_count);
            for jv in jobs_arr {
                let jo = jv.as_object()?;
                let id = jo.get("id")?.as_str()?;
                let kind = jo.get("kind")?.as_str()?;
                if !is_valid_job_id_str(id) || (kind != "1" && kind != "2") {
                    return None;
                }
                jobs.push(serde_json::from_value::<SearchJobRef>(jv.clone()).ok()?);
            }
            let q_obj = ro.get("query")?.as_object()?;
            let mut query = BTreeMap::new();
            for (k, v) in q_obj {
                query.insert(k.clone(), v.as_str()?.to_string());
            }
            Some(CaptureReceipt {
                query,
                count: r_count,
                empty: r_empty,
                jobs,
                seq: r_seq,
                request: r_req,
            })
        }
    };

    Some(CaptureReadState {
        version: 1,
        doc,
        epoch,
        seq,
        reqs,
        latest_request,
        pending,
        receipt,
    })
}

fn is_valid_job_id_str(s: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^[1-9][0-9]{0,19}$").unwrap());
    re.is_match(s)
}
