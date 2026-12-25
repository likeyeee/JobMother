use crate::error::KuraError;
use crate::platforms::Platform;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::sync::OnceLock;
use url::Url;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub job_id: String,
    pub title: String,
    pub company: String,
    pub url: String,
    #[serde(default)]
    pub location: String,
    #[serde(default)]
    pub salary: String,
    #[serde(default)]
    pub experience: String,
    #[serde(default)]
    pub education: String,
    #[serde(default)]
    pub tags: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub recruiter: String,
    #[serde(default)]
    pub contacted: bool,
    #[serde(default)]
    pub platform: Platform,
    #[serde(default)]
    pub search_keyword: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub benefits: String,
    #[serde(default)]
    pub company_url: String,
    #[serde(default)]
    pub company_industry: String,
    #[serde(default)]
    pub company_description: String,
    #[serde(default)]
    pub company_description_source: String,
    #[serde(default)]
    pub company_info_status: String,
    #[serde(default)]
    pub reply_contact_id: String,
    #[serde(default)]
    pub extra: Map<String, Value>,
}

impl Job {
    pub fn new(
        job_id: impl Into<String>,
        title: impl Into<String>,
        company: impl Into<String>,
        url: impl Into<String>,
    ) -> Self {
        Self {
            job_id: job_id.into(),
            title: title.into(),
            company: company.into(),
            url: url.into(),
            ..Default::default()
        }
    }

    pub fn canonical_job_url(&self) -> Result<(String, String), KuraError> {
        canonical_job_url(&self.url)
    }
}

/// Only accept real job-detail URLs; tracking/security query strings never enter history.
pub fn canonical_job_url(url_str: &str) -> Result<(String, String), KuraError> {
    static LIEPIN_RE: OnceLock<Regex> = OnceLock::new();
    static ZHAOPIN_JOBS_RE: OnceLock<Regex> = OnceLock::new();
    static ZHAOPIN_WWW_RE: OnceLock<Regex> = OnceLock::new();
    static JOB51_RE: OnceLock<Regex> = OnceLock::new();
    static JOB58_HOST_RE: OnceLock<Regex> = OnceLock::new();
    static JOB58_PATH_RE: OnceLock<Regex> = OnceLock::new();
    static YUPAO_RE: OnceLock<Regex> = OnceLock::new();
    static BOSS_RE: OnceLock<Regex> = OnceLock::new();

    let parts = Url::parse(url_str)
        .map_err(|_| KuraError::Config("职位链接必须属于支持的招聘平台".into()))?;
    if parts.port().is_some() || !parts.username().is_empty() || parts.password().is_some() {
        return Err(KuraError::Config("职位链接必须属于支持的招聘平台".into()));
    }
    let scheme = parts.scheme();
    let host = parts.host_str().unwrap_or("");
    let path = parts.path();

    if scheme == "https" && host == "www.liepin.com" {
        let re = LIEPIN_RE.get_or_init(|| Regex::new(r"^/(job|a)/([0-9]+)\.shtml$").unwrap());
        let caps = re
            .captures(path)
            .ok_or_else(|| KuraError::Config("无法识别猎聘职位链接".into()))?;
        return Ok((
            format!("liepin:route:{}:{}", &caps[1], &caps[2]),
            format!("https://www.liepin.com{path}"),
        ));
    }
    if (scheme == "http" || scheme == "https")
        && (host == "www.zhaopin.com" || host == "jobs.zhaopin.com")
    {
        let re = if host == "jobs.zhaopin.com" {
            ZHAOPIN_JOBS_RE.get_or_init(|| Regex::new(r"^/([A-Za-z0-9_-]+)\.htm$").unwrap())
        } else {
            ZHAOPIN_WWW_RE
                .get_or_init(|| Regex::new(r"^/jobdetail/([A-Za-z0-9_-]+)\.htm$").unwrap())
        };
        let caps = re
            .captures(path)
            .ok_or_else(|| KuraError::Config("无法识别智联职位 ID".into()))?;
        let id = &caps[1];
        return Ok((
            format!("zhaopin:{id}"),
            format!("https://www.zhaopin.com/jobdetail/{id}.htm"),
        ));
    }
    if (scheme == "http" || scheme == "https") && host == "jobs.51job.com" {
        let re = JOB51_RE.get_or_init(|| Regex::new(r"^/([a-z0-9-]+)/([0-9]+)\.html$").unwrap());
        let caps = re
            .captures(path)
            .ok_or_else(|| KuraError::Config("无法识别前程无忧职位链接".into()))?;
        return Ok((
            format!("job51:{}", &caps[2]),
            format!("https://jobs.51job.com{path}"),
        ));
    }
    let host58_re = JOB58_HOST_RE.get_or_init(|| Regex::new(r"^[a-z0-9]+\.58\.com$").unwrap());
    if (scheme == "http" || scheme == "https") && host58_re.is_match(host) {
        let re = JOB58_PATH_RE
            .get_or_init(|| Regex::new(r"^/([a-z0-9_-]+)/([0-9]{6,20})x\.shtml$").unwrap());
        let caps = re
            .captures(path)
            .ok_or_else(|| KuraError::Config("无法识别 58同城职位链接".into()))?;
        return Ok((
            format!("job58:{}", &caps[2]),
            format!("https://{host}{path}"),
        ));
    }
    if (scheme == "http" || scheme == "https") && (host == "www.yupao.com" || host == "yupao.com") {
        let re = YUPAO_RE.get_or_init(|| {
            Regex::new(r"^/zhaogong/([0-9]{1,20})(?:/[A-Za-z0-9]{6,40})?\.html$").unwrap()
        });
        let caps = re
            .captures(path)
            .ok_or_else(|| KuraError::Config("无法识别鱼泡网职位链接".into()))?;
        return Ok((
            format!("yupao:{}", &caps[1]),
            format!("https://www.yupao.com{path}"),
        ));
    }
    if scheme != "https" || host != "www.zhipin.com" {
        return Err(KuraError::Config("职位链接必须属于支持的招聘平台".into()));
    }
    let re =
        BOSS_RE.get_or_init(|| Regex::new(r"^/job_detail/([A-Za-z0-9_~\-]+)\.html$").unwrap());
    let caps = re
        .captures(path)
        .ok_or_else(|| KuraError::Config("无法识别职位 ID".into()))?;
    Ok((
        caps[1].to_string(),
        format!("https://www.zhipin.com{path}"),
    ))
}

/// Returns true if any character falls in the Unicode Private Use Area (custom font glyphs).
pub fn has_pua_glyphs(text: &str) -> bool {
    text.chars()
        .any(|c| ('\u{E000}'..='\u{F8FF}').contains(&c))
}

/// Monthly RMB only. Rejects PUA custom-font glyphs, daily/hourly/yearly/weekly wages, and 面议.
pub fn salary_range(text: &str) -> Option<(i64, i64)> {
    static NON_MONTHLY_RE: OnceLock<Regex> = OnceLock::new();
    static RANGE_RE: OnceLock<Regex> = OnceLock::new();

    if has_pua_glyphs(text) {
        return None;
    }
    let non_monthly = NON_MONTHLY_RE.get_or_init(|| Regex::new(r"[天时日年周]|面议").unwrap());
    if non_monthly.is_match(text) {
        return None;
    }
    let re = RANGE_RE.get_or_init(|| {
        Regex::new(r"(\d+(?:\.\d+)?)\s*([千万])?\s*[-~–至]\s*(\d+(?:\.\d+)?)\s*([kK千万]|元)")
            .unwrap()
    });
    let caps = re.captures(text)?;
    let factor = |unit: &str| -> Option<f64> {
        match unit {
            "k" | "K" | "千" => Some(1000.0),
            "万" => Some(10_000.0),
            "元" => Some(1.0),
            _ => None,
        }
    };
    let high_factor = factor(&caps[4])?;
    let low_factor = caps
        .get(2)
        .and_then(|m| factor(m.as_str()))
        .unwrap_or(high_factor);
    let low_num: f64 = caps[1].parse().ok()?;
    let high_num: f64 = caps[3].parse().ok()?;
    let low = (low_num * low_factor) as i64;
    let high = (high_num * high_factor) as i64;
    (0..=high).contains(&low).then_some((low, high))
}

pub fn readable_salary(text: &str) -> String {
    if has_pua_glyphs(text) {
        "网页字体编码（请在浏览器查看）".into()
    } else if text.is_empty() {
        "未提供".into()
    } else {
        text.to_string()
    }
}
