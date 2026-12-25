//! Position identity helpers for the current Zhaopin search list.
//! Ported from `src/boss_cli/zhaopin_list.py` and `src/boss_cli/zhaopin_responses.py`.

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use url::Url;

pub const CARD_SELECTOR: &str =
    ".job-list-panel .job-card, .positionlist .joblist-box__item, .positionlist__list .joblist-box__item";

pub const CARD_STATE_JS: &str = r#"nodes => {
  const cardSelector = '.job-card, .joblist-box__item';
  const visible = node => node.getClientRects().length && getComputedStyle(node).visibility !== 'hidden';
  return nodes.filter(card => visible(card) && !card.parentElement?.closest(cardSelector)).map(card => {
    const owned = node => card.contains(node) && (!node.closest(cardSelector) || node.closest(cardSelector) === card);
    const fields = selector => [...card.querySelectorAll(selector)].filter(node => owned(node) && visible(node));
    const text = selector => (fields(selector)[0]?.innerText || '').trim();
    const titleFields = fields('.job-card__title-main, .job-card__title-clamp, a.jobinfo__name');
    const urls = new Set();
    for (const title of titleFields) {
      const enclosing = title.closest('a[href]');
      if (enclosing && owned(enclosing) && visible(enclosing)) urls.add(enclosing.href);
      for (const link of title.querySelectorAll('a[href]')) {
        if (owned(link) && visible(link)) urls.add(link.href);
      }
    }
    const numbers = ['data-job-number', 'data-position-number']
      .map(attr => card.getAttribute(attr)?.trim()).filter(Boolean);
    for (const attr of ['data-job-id', 'data-position-id', 'data-positionid']) {
      const value = card.getAttribute(attr)?.trim();
      if (/^CC\d+J\d+$/i.test(value || '')) numbers.push(value);
    }
    const token = card.getAttribute('data-deliverdesk-zhaopin-card') || crypto.randomUUID();
    card.setAttribute('data-deliverdesk-zhaopin-card', token);
    return {
      token, title: text('.job-card__title-clamp') || text('.job-card__title-main, a.jobinfo__name'),
      company: text('.job-card__company-name, .companyinfo__name'),
      salary: text('.job-card__salary, .jobinfo__salary'),
      location: text('.job-card__location, .jobinfo__other-info-item > span'),
      tags: text('.job-card__skill-tags'),
      signature: card.innerText.trim(), active: card.classList.contains('job-card--active'),
      identity_urls: [...urls], identity_numbers: [...new Set(numbers)], identity_error: '',
    };
  });
}"#;

pub const SSR_POSITIONS_JS: &str = r#"body => {
  if (location.hostname !== 'www.zhaopin.com' || !/^\/(jobs|sou)(\/|$)/.test(location.pathname)
      || body[Symbol.for('deliverdesk.zhaopinResults')]) return [];
  const navigation = performance.getEntriesByType('navigation')[0];
  if (!navigation || navigation.name.split('#')[0] !== location.href.split('#')[0]) return [];
  let state = window.__INITIAL_STATE__;
  if (typeof state === 'string') {
    if (state.length > 2 * 1024 * 1024) return [];
    try { state = JSON.parse(state); } catch { return []; }
  }
  const list = state?.positionList ?? state?.data?.list ?? state?.data?.data?.list;
  if (!Array.isArray(list) || list.length > 250 || !list.every(item =>
      typeof item?.name === 'string' && typeof item.companyName === 'string')) return [];
  const publicField = value => value == null ? '' : typeof value === 'string' ? value : 'invalid:';
  return list.map(item => ({
    name: item.name, companyName: item.companyName,
    positionUrl: publicField(item.positionUrl), positionURL: publicField(item.positionURL),
    number: publicField(item.number),
  }));
}"#;

pub const DIAGNOSTIC_CARD_ROWS_JS: &str = r#"nodes => {
  const selector = '.job-card, .joblist-box__item';
  const visible = node => node.getClientRects().length && getComputedStyle(node).visibility !== 'hidden';
  return nodes.filter(card => visible(card) && !card.parentElement?.closest(selector)).map(card => {
    const owned = node => card.contains(node) && node.closest(selector) === card;
    const fields = query => [...card.querySelectorAll(query)].filter(node => owned(node) && visible(node));
    const text = query => (fields(query)[0]?.innerText || '').trim();
    const urls = new Set();
    for (const title of fields('.job-card__title-main, .job-card__title-clamp, a.jobinfo__name')) {
      const enclosing = title.closest('a[href]');
      if (enclosing && owned(enclosing) && visible(enclosing)) urls.add(enclosing.href);
      for (const link of title.querySelectorAll('a[href]')) if (owned(link) && visible(link)) urls.add(link.href);
    }
    const numbers = ['data-job-number', 'data-position-number'].map(attr => card.getAttribute(attr)?.trim()).filter(Boolean);
    for (const attr of ['data-job-id', 'data-position-id', 'data-positionid']) {
      const value = card.getAttribute(attr)?.trim();
      if (/^CC\d+J\d+$/i.test(value || '')) numbers.push(value);
    }
    return {
      title: text('.job-card__title-clamp') || text('.job-card__title-main, a.jobinfo__name'),
      company: text('.job-card__company-name, .companyinfo__name'),
      identity_urls: [...urls], identity_numbers: [...new Set(numbers)]
    };
  });
}"#;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardRow {
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub node_token: String,
    #[serde(default)]
    pub document_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub company: String,
    #[serde(default)]
    pub salary: String,
    #[serde(default)]
    pub location: String,
    #[serde(default)]
    pub tags: String,
    #[serde(default)]
    pub signature: String,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub identity_urls: Vec<String>,
    #[serde(default)]
    pub identity_numbers: Vec<String>,
    #[serde(default)]
    pub identity_error: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RowVersion {
    pub signature: String,
    pub urls: Vec<String>,
    pub numbers: Vec<String>,
    pub error: String,
}

pub fn row_version(row: &CardRow) -> RowVersion {
    let mut urls: Vec<String> = row.identity_urls.clone();
    urls.sort();
    urls.dedup();
    let mut numbers: Vec<String> = row.identity_numbers.clone();
    numbers.sort();
    numbers.dedup();
    RowVersion {
        signature: row.signature.clone(),
        urls,
        numbers,
        error: row.identity_error.clone(),
    }
}

/// Canonicalize a Zhaopin job URL without pulling in `kura-types`.
pub fn canonical_zhaopin_url(url_str: &str) -> Result<(String, String), String> {
    static JOB_RE: OnceLock<Regex> = OnceLock::new();
    static SHORT_RE: OnceLock<Regex> = OnceLock::new();
    let parsed = Url::parse(url_str).map_err(|_| "无法识别智联职位 ID".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.port().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err("无法识别智联职位 ID".to_string());
    }
    let id = match parsed.host_str() {
        Some("jobs.zhaopin.com") => {
            let re = SHORT_RE.get_or_init(|| Regex::new(r"^/([A-Za-z0-9_-]+)\.htm$").unwrap());
            re.captures(parsed.path())
                .map(|c| c[1].to_string())
                .ok_or_else(|| "无法识别智联职位 ID".to_string())?
        }
        Some("www.zhaopin.com") => {
            let re =
                JOB_RE.get_or_init(|| Regex::new(r"^/jobdetail/([A-Za-z0-9_-]+)\.htm$").unwrap());
            re.captures(parsed.path())
                .map(|c| c[1].to_string())
                .ok_or_else(|| "无法识别智联职位 ID".to_string())?
        }
        _ => return Err("智联列表职位链接指向其他平台".to_string()),
    };
    Ok((
        format!("zhaopin:{id}"),
        format!("https://www.zhaopin.com/jobdetail/{id}.htm"),
    ))
}

/// Count ambiguity without exposing text/IDs or changing any binding decision.
pub fn identity_diagnostics(rows: &[CardRow], positions: &[Value]) -> Value {
    static NUM_RE: OnceLock<Regex> = OnceLock::new();
    let num_re = NUM_RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_-]+$").unwrap());
    let base = Url::parse("https://www.zhaopin.com/jobs/").unwrap();

    let mut dom: HashMap<(String, String), Vec<&CardRow>> = HashMap::new();
    let mut records: HashMap<(String, String), Vec<&Value>> = HashMap::new();

    for row in rows {
        dom.entry((row.title.clone(), row.company.clone()))
            .or_default()
            .push(row);
    }
    for item in positions {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let (Some(name), Some(company)) = (
            obj.get("name").and_then(Value::as_str),
            obj.get("companyName").and_then(Value::as_str),
        ) else {
            continue;
        };
        let (n, c) = (name.trim(), company.trim());
        if !n.is_empty() && !c.is_empty() {
            records
                .entry((n.to_string(), c.to_string()))
                .or_default()
                .push(item);
        }
    }

    type RowIdentitySig = (Vec<String>, (String, String), String);
    let mut groups = Vec::new();
    for (key, cards) in &dom {
        let matched = records.get(key).map(Vec::as_slice).unwrap_or(&[]);
        let mut number_ids: HashSet<String> = HashSet::new();
        let mut url_ids: HashSet<String> = HashSet::new();
        let mut valid_ids: Vec<String> = Vec::new();
        let mut signatures: Vec<(String, RowIdentitySig)> = Vec::new();
        let mut metadata: HashMap<String, HashSet<RowIdentitySig>> = HashMap::new();
        let mut invalid_rows = 0usize;
        let mut unknown_rows = 0usize;
        let mut conflicting_rows = 0usize;
        let mut url_number_conflict = false;
        let mut url_conflict = false;

        for item in matched {
            let mut numbers: HashSet<String> = HashSet::new();
            let mut urls: HashSet<String> = HashSet::new();
            let mut invalid = false;

            if let Some(num_val) = item.get("number") {
                if !num_val.is_null() && num_val.as_str() != Some("") {
                    if let Some(ns) = num_val.as_str() {
                        let ns = ns.trim();
                        if num_re.is_match(ns) {
                            let target = format!("https://www.zhaopin.com/jobdetail/{ns}.htm");
                            match canonical_zhaopin_url(&target) {
                                Ok((id, _)) => {
                                    numbers.insert(id);
                                }
                                Err(_) => invalid = true,
                            }
                        } else {
                            invalid = true;
                        }
                    } else {
                        invalid = true;
                    }
                }
            }

            let mut link_pair = (String::new(), String::new());
            for (idx, field) in ["positionUrl", "positionURL"].iter().enumerate() {
                if let Some(val) = item.get(*field) {
                    if val.is_null() || val.as_str() == Some("") {
                        continue;
                    }
                    let Some(s) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                        invalid = true;
                        continue;
                    };
                    match base.join(s).ok().and_then(|u| canonical_zhaopin_url(u.as_str()).ok()) {
                        Some((id, _)) if id.starts_with("zhaopin:") => {
                            urls.insert(id.clone());
                            if idx == 0 {
                                link_pair.0 = id;
                            } else {
                                link_pair.1 = id;
                            }
                        }
                        _ => {
                            invalid = true;
                        }
                    }
                }
            }

            number_ids.extend(numbers.iter().cloned());
            url_ids.extend(urls.iter().cloned());
            let mut identities: HashSet<String> = numbers.iter().cloned().collect();
            identities.extend(urls.iter().cloned());
            if invalid {
                invalid_rows += 1;
            }
            if identities.is_empty() {
                unknown_rows += 1;
            }
            if identities.len() > 1 {
                conflicting_rows += 1;
            }
            if !numbers.is_empty() && !urls.is_empty() && numbers != urls {
                url_number_conflict = true;
            }
            if urls.len() > 1 {
                url_conflict = true;
            }
            if identities.len() == 1 && !invalid {
                let identity = identities.into_iter().next().unwrap();
                valid_ids.push(identity.clone());
                let job_id = match item.get("jobId") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Number(n)) if !n.is_f64() => n.to_string(),
                    _ => String::new(),
                };
                let mut sorted_nums: Vec<String> = numbers.into_iter().collect();
                sorted_nums.sort();
                let sig = (sorted_nums, link_pair, job_id);
                signatures.push((identity.clone(), sig.clone()));
                metadata.entry(identity).or_default().insert(sig);
            }
        }

        let unique_valid: HashSet<&String> = valid_ids.iter().collect();
        let unique_sigs: HashSet<_> = signatures.iter().collect();
        let unlinked_cards = cards
            .iter()
            .filter(|c| c.identity_urls.is_empty() && c.identity_numbers.is_empty())
            .count();
        let mut public_ids = number_ids.clone();
        public_ids.extend(url_ids.iter().cloned());

        groups.push(json!({
            "dom_cards": cards.len(),
            "api_rows": matched.len(),
            "number_identities": number_ids.len(),
            "url_identities": url_ids.len(),
            "public_identities": public_ids.len(),
            "duplicate_identity_rows": valid_ids.len() - unique_valid.len(),
            "exact_duplicate_rows": signatures.len() - unique_sigs.len(),
            "unknown_identity_rows": unknown_rows,
            "invalid_identity_rows": invalid_rows,
            "conflicting_identity_rows": conflicting_rows,
            "url_number_conflict": url_number_conflict,
            "url_conflict": url_conflict,
            "same_identity_fields_differ": metadata.values().any(|s| s.len() > 1),
            "unlinked_dom_cards": unlinked_cards,
            "binding_ambiguous": !matched.is_empty() && (cards.len() != 1 || matched.len() != 1) && unlinked_cards > 0,
        }));
    }

    json!({
        "dom_cards": rows.len(),
        "api_rows": positions.len(),
        "groups": groups,
    })
}

/// Bind uniquely matching `(title, company)` public records without relying on array offsets.
pub fn bind_response_rows(rows: &mut [CardRow], positions: &[Value]) {
    if positions.is_empty() {
        return;
    }
    let mut records: HashMap<(String, String), Vec<&Value>> = HashMap::new();
    for item in positions {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let (Some(name), Some(company)) = (
            obj.get("name").and_then(Value::as_str),
            obj.get("companyName").and_then(Value::as_str),
        ) else {
            continue;
        };
        let (n, c) = (name.trim(), company.trim());
        if !n.is_empty() && !c.is_empty() {
            records
                .entry((n.to_string(), c.to_string()))
                .or_default()
                .push(item);
        }
    }

    let mut counts: HashMap<(String, String), usize> = HashMap::new();
    for row in rows.iter() {
        *counts
            .entry((row.title.clone(), row.company.clone()))
            .or_insert(0) += 1;
    }

    for row in rows.iter_mut() {
        let key = (row.title.clone(), row.company.clone());
        let Some(matches) = records.get(&key) else {
            continue;
        };
        if counts.get(&key).copied().unwrap_or(0) != 1 || matches.len() != 1 {
            if row.identity_urls.is_empty() && row.identity_numbers.is_empty() {
                row.identity_error =
                    "同名同公司职位不唯一，无法将列表链接绑定到这张卡片".to_string();
            }
            continue;
        }
        let item = matches[0];
        for field in ["positionUrl", "positionURL"] {
            if let Some(val) = item.get(field).and_then(Value::as_str) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    row.identity_urls.push(trimmed.to_string());
                }
            }
        }
        if let Some(number) = item.get("number").and_then(Value::as_str) {
            let trimmed = number.trim();
            if !trimmed.is_empty() {
                row.identity_numbers.push(trimmed.to_string());
            }
        }
    }
}

/// Check if an XHR endpoint matches Zhaopin's list API (`zhaopin_responses.py`).
pub fn is_list_endpoint(url: &str, page_url: &str) -> bool {
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if parsed.scheme() != "https"
        || parsed.port().is_some()
        || (!host.ends_with(".zhaopin.com") && !host.ends_with(".zhaopin.cn"))
    {
        return false;
    }
    let path = parsed.path().trim_end_matches('/');
    if path == "/c/i/search/positions" {
        return true;
    }
    if path != "/c/i/position/recommend-tag" && path != "/c/i/position/recommend-tag-newest" {
        return false;
    }
    let Ok(page) = Url::parse(page_url) else {
        return false;
    };
    let has_kw = page.query_pairs().any(|(k, _)| k == "kw");
    let has_search_mode = page
        .query_pairs()
        .any(|(k, v)| k == "pageMode" && v == "search");
    !has_kw && !has_search_mode
}

pub fn is_search_page(url: &str) -> bool {
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    parsed.scheme() == "https"
        && parsed.host_str() == Some("www.zhaopin.com")
        && parsed.port().is_none()
        && matches!(parsed.path().split('/').nth(1), Some("jobs") | Some("sou"))
}
