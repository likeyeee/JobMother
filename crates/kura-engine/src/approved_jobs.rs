//! Task-local approved public job snapshots; never infer approval from a new result row.

use kura_types::{canonical_job_url, Job, KuraError, Platform};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedJob {
    pub job_id: String,
    pub platform: Platform,
    pub url: String,
    pub title: String,
    pub company: String,
    #[serde(default)]
    pub description: String,
}

impl ApprovedJob {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// SHA-256 of whitespace-collapsed JD text, matching Python `" ".join(value.split())`.
pub fn description_hash(value: &str) -> String {
    let normalized = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut hasher = Sha256::new();
    hasher.update(normalized.as_bytes());
    hex::encode(hasher.finalize())
}

/// Validates and canonicalizes an approved public job URL.
pub fn public_job_url(value: &str) -> Result<String, KuraError> {
    if value.is_empty() || value.chars().count() > 2000 {
        return Err(KuraError::Config("批准职位缺少有效的公开链接".into()));
    }
    canonical_job_url(value)
        .map(|(_, canonical)| canonical)
        .map_err(|_| KuraError::Config("批准职位公开链接无效".into()))
}

/// Validates an explicit per-task scope (1..=10 IDs matching the platform format).
/// An empty scope never means "all jobs".
pub fn validate_allowed_job_ids(
    platform: Platform,
    values: &[String],
) -> Result<Vec<String>, KuraError> {
    if values.is_empty() || values.len() > 10 {
        return Err(KuraError::Config(
            "批准职位必须是包含 1–10 个职位编号的列表，空列表不会启动投递".into(),
        ));
    }
    static BOSS_RE: OnceLock<Regex> = OnceLock::new();
    static ZHAOPIN_RE: OnceLock<Regex> = OnceLock::new();
    static LIEPIN_RE: OnceLock<Regex> = OnceLock::new();
    static JOB51_RE: OnceLock<Regex> = OnceLock::new();
    static JOB58_RE: OnceLock<Regex> = OnceLock::new();
    static YUPAO_RE: OnceLock<Regex> = OnceLock::new();

    let pattern = match platform {
        Platform::Boss => BOSS_RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_~\-]+$").unwrap()),
        Platform::Zhaopin => {
            ZHAOPIN_RE.get_or_init(|| Regex::new(r"^zhaopin:[A-Za-z0-9_-]+$").unwrap())
        }
        Platform::Liepin => {
            LIEPIN_RE.get_or_init(|| Regex::new(r"^liepin:[12]:[0-9]{1,20}$").unwrap())
        }
        Platform::Job51 => JOB51_RE.get_or_init(|| Regex::new(r"^job51:[0-9]{1,20}$").unwrap()),
        Platform::Job58 => JOB58_RE.get_or_init(|| Regex::new(r"^job58:[0-9]{6,20}$").unwrap()),
        Platform::Yupao => YUPAO_RE.get_or_init(|| Regex::new(r"^yupao:[0-9]{1,20}$").unwrap()),
    };

    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(values.len());
    for value in values {
        if value.chars().count() > 200 || !pattern.is_match(value) {
            return Err(KuraError::Config(
                "批准职位编号无效或不属于当前平台，未启动投递".into(),
            ));
        }
        if seen.insert(value.as_str()) {
            out.push(value.clone());
        }
    }
    Ok(out)
}

/// Build validated `ApprovedJob` snapshots either from caller-supplied JSON (map or array)
/// or from stored `jobs` rows fetched via `load_stored`.
pub fn prepare_approved_jobs<F>(
    platform: Platform,
    allowed_job_ids: &[String],
    values: Option<&Value>,
    load_stored: F,
) -> Result<HashMap<String, ApprovedJob>, KuraError>
where
    F: Fn(&str) -> Result<Option<Job>, KuraError>,
{
    let id_set: HashSet<&str> = allowed_job_ids.iter().map(String::as_str).collect();
    let rows: Vec<Value> = match values {
        None => {
            let mut loaded = Vec::with_capacity(allowed_job_ids.len());
            for job_id in allowed_job_ids {
                let Some(job) = load_stored(job_id)? else {
                    return Err(KuraError::Config(
                        "批准职位没有已审核快照，请先预览并核对具体职位".into(),
                    ));
                };
                loaded.push(
                    serde_json::to_value(job)
                        .map_err(|e| KuraError::Config(format!("批准职位快照无效: {e}")))?,
                );
            }
            loaded
        }
        Some(Value::Object(map)) => {
            let map_keys: HashSet<&str> = map.keys().map(String::as_str).collect();
            if map_keys != id_set {
                return Err(KuraError::Config("批准职位快照与编号范围必须一一对应".into()));
            }
            let mut out = Vec::with_capacity(map.len());
            for (key, row) in map {
                let row_id = row.get("job_id").and_then(Value::as_str);
                if !row.is_object() || row_id != Some(key.as_str()) {
                    return Err(KuraError::Config("批准职位快照与编号范围必须一一对应".into()));
                }
                out.push(row.clone());
            }
            out
        }
        Some(Value::Array(arr)) if (1..=10).contains(&arr.len()) => arr.clone(),
        Some(_) => {
            return Err(KuraError::Config(
                "批准职位快照必须是非空列表或按职位编号保存的映射".into(),
            ));
        }
    };

    let mut approved: HashMap<String, ApprovedJob> = HashMap::with_capacity(id_set.len());
    for row in rows {
        let obj = row
            .as_object()
            .ok_or_else(|| KuraError::Config("批准职位快照无效".into()))?;
        let job_id = obj
            .get("job_id")
            .and_then(Value::as_str)
            .ok_or_else(|| KuraError::Config("批准职位快照与当前平台及编号范围不一致".into()))?;
        let row_platform: Platform = obj
            .get("platform")
            .cloned()
            .ok_or_else(|| KuraError::Config("批准职位快照与当前平台及编号范围不一致".into()))
            .and_then(|v| {
                serde_json::from_value(v)
                    .map_err(|_| KuraError::Config("批准职位快照与当前平台及编号范围不一致".into()))
            })?;
        if !id_set.contains(job_id) || approved.contains_key(job_id) || row_platform != platform {
            return Err(KuraError::Config(
                "批准职位快照与当前平台及编号范围不一致".into(),
            ));
        }

        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().count() <= 1000)
            .ok_or_else(|| KuraError::Config("批准职位快照缺少准确的职位名称或公司".into()))?
            .to_string();
        let company = obj
            .get("company")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().count() <= 1000)
            .ok_or_else(|| KuraError::Config("批准职位快照缺少准确的职位名称或公司".into()))?
            .to_string();

        let raw_url = obj
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| KuraError::Config("批准职位缺少有效的公开链接".into()))?;
        let address = public_job_url(raw_url)?;
        let (address_id, _) = canonical_job_url(&address)
            .map_err(|_| KuraError::Config("批准职位公开链接无效".into()))?;
        if address_id != job_id
            && !(platform == Platform::Liepin && address_id.starts_with("liepin:route:"))
        {
            return Err(KuraError::Config("批准职位公开链接与编号不一致".into()));
        }

        let description = match obj.get("description") {
            None => String::new(),
            Some(Value::String(s)) if s.chars().count() <= 100_000 => s.clone(),
            Some(_) => return Err(KuraError::Config("批准职位职责快照无效".into())),
        };

        approved.insert(
            job_id.to_string(),
            ApprovedJob {
                job_id: job_id.to_string(),
                platform,
                url: address,
                title,
                company,
                description,
            },
        );
    }

    if approved.len() != id_set.len() {
        return Err(KuraError::Config("批准职位快照与编号范围必须一一对应".into()));
    }
    Ok(approved)
}

/// Exact public metadata comparison, with whitespace-only JD normalization.
pub fn assert_approved_metadata(live: &Job, approved: &ApprovedJob) -> Result<(), KuraError> {
    let url_ok = public_job_url(&live.url)
        .map(|u| u == approved.url)
        .unwrap_or(false);
    let mut valid = live.job_id == approved.job_id
        && live.platform == approved.platform
        && live.title.trim() == approved.title
        && live.company.trim() == approved.company
        && url_ok;
    if valid && !approved.description.trim().is_empty() {
        valid = description_hash(&live.description) == description_hash(&approved.description);
    }
    if !valid {
        return Err(KuraError::NeedsAttention(
            "职位名称、公司、公开链接或职责与批准快照不一致，未投递其他职位".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_platform_scoped_ids() {
        let boss =
            validate_allowed_job_ids(Platform::Boss, &["abc_123".into(), "abc_123".into()])
                .unwrap();
        assert_eq!(boss, vec!["abc_123"]);
        assert!(validate_allowed_job_ids(Platform::Boss, &[]).is_err());
        assert!(validate_allowed_job_ids(
            Platform::Boss,
            &(0..11).map(|i| format!("id{i}")).collect::<Vec<_>>()
        )
        .is_err());
        assert!(validate_allowed_job_ids(Platform::Zhaopin, &["abc".into()]).is_err());
        assert!(validate_allowed_job_ids(Platform::Zhaopin, &["zhaopin:CC123_x".into()]).is_ok());
        assert!(validate_allowed_job_ids(Platform::Liepin, &["liepin:1:12345".into()]).is_ok());
        assert!(validate_allowed_job_ids(Platform::Liepin, &["liepin:3:12345".into()]).is_err());
        assert!(validate_allowed_job_ids(Platform::Job51, &["job51:987654".into()]).is_ok());
        assert!(validate_allowed_job_ids(Platform::Job58, &["job58:123456".into()]).is_ok());
        assert!(validate_allowed_job_ids(Platform::Job58, &["job58:12345".into()]).is_err());
        assert!(validate_allowed_job_ids(Platform::Yupao, &["yupao:42".into()]).is_ok());
    }

    #[test]
    fn description_hash_collapses_whitespace() {
        assert_eq!(
            description_hash("负责  Rust\n服务\t开发"),
            description_hash("负责 Rust 服务 开发")
        );
        assert_ne!(description_hash("Rust 开发"), description_hash("Go 开发"));
    }

    #[test]
    fn assert_metadata_checks_exact_fields_and_jd_hash() {
        let approved = ApprovedJob {
            job_id: "job51:12345".into(),
            platform: Platform::Job51,
            url: "https://jobs.51job.com/nanjing/12345.html".into(),
            title: "Rust 工程师".into(),
            company: "示例科技".into(),
            description: "负责 后端 开发".into(),
        };
        let mut live = Job::new(
            "job51:12345",
            " Rust 工程师 ",
            "示例科技",
            "https://jobs.51job.com/nanjing/12345.html?from=search",
        );
        live.platform = Platform::Job51;
        live.description = "负责\n  后端\t开发".into();
        assert!(assert_approved_metadata(&live, &approved).is_ok());

        live.description = "负责 前端 开发".into();
        assert!(assert_approved_metadata(&live, &approved).is_err());
    }

    #[test]
    fn prepare_allows_liepin_route_url_for_canonical_id() {
        let ids = vec!["liepin:1:123456".to_string()];
        let payload = serde_json::json!([{
            "job_id": "liepin:1:123456",
            "platform": "liepin",
            "url": "https://www.liepin.com/job/123456.shtml",
            "title": "后端开发",
            "company": "示例公司",
            "description": "负责服务开发"
        }]);
        let prepared =
            prepare_approved_jobs(Platform::Liepin, &ids, Some(&payload), |_| Ok(None)).unwrap();
        assert!(prepared.contains_key("liepin:1:123456"));
    }
}
