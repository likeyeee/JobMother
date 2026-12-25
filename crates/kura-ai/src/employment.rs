//! Employment intent (`实习` / `全职` / `兼职`) inference and verification.
//!
//! Independent of occupation and company business. Mirrors `src/boss_cli/employment.py`.

use std::sync::OnceLock;

use kura_types::config::Config;
use kura_types::error::SkipCode;
use kura_types::models::Job;
use kura_types::platforms::Platform;
use regex::Regex;
use serde_json::json;

use crate::matching::Rejection;

/// Infer the requested employment type (`"实习"`, `"全职"`, `"兼职"`, or `""`).
pub fn requested_type(config: &Config, keyword: &str) -> &'static str {
    let mut selected = config
        .search
        .filters
        .get("求职类型")
        .map(|s| s.trim())
        .unwrap_or("");
    if config.platform == Platform::Zhaopin && selected == "兼职/临时" {
        selected = "兼职";
    }
    if !selected.is_empty() {
        return match selected {
            "实习" => "实习",
            "全职" => "全职",
            "兼职" => "兼职",
            _ => "",
        };
    }

    static NOT_INTERN_KW: OnceLock<Regex> = OnceLock::new();
    let not_intern = NOT_INTERN_KW
        .get_or_init(|| Regex::new(r"不.*实习|实习经历|实习经验").expect("valid regex"));

    let keywords: Vec<&str> = if !keyword.is_empty() {
        vec![keyword]
    } else {
        config.search.keywords.iter().map(String::as_str).collect()
    };
    if !keywords.is_empty()
        && keywords
            .iter()
            .all(|word| word.contains("实习") && !not_intern.is_match(word))
    {
        return "实习";
    }
    ""
}

fn strip_ws(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Reject jobs whose employment type conflicts with (or fails to confirm) the requested type.
pub fn employment_rejection(job: &Job, config: &Config, detail: bool) -> Option<Rejection> {
    let wanted = requested_type(config, &job.search_keyword);
    if wanted.is_empty() {
        return None;
    }

    static INTERN_TITLE: OnceLock<Regex> = OnceLock::new();
    static INTERN_EXPERIENCE_AFTER: OnceLock<Regex> = OnceLock::new();
    static DAYS_WEEK: OnceLock<Regex> = OnceLock::new();
    static MONTHS: OnceLock<Regex> = OnceLock::new();
    static DESC_INTERN_LABEL: OnceLock<Regex> = OnceLock::new();
    static DESC_INTERN_RECRUIT: OnceLock<Regex> = OnceLock::new();
    static NO_INTERN: OnceLock<Regex> = OnceLock::new();
    static NOT_PART_TIME: OnceLock<Regex> = OnceLock::new();

    let title = strip_ws(&job.title);
    let tags = strip_ws(&job.tags);
    let description = strip_ws(&job.description);

    // Rust `regex` lacks negative lookahead `(?!经[历验])`, so check each match of `实习` manually.
    let intern_re = INTERN_TITLE.get_or_init(|| Regex::new(r"实习").expect("valid regex"));
    let exp_after =
        INTERN_EXPERIENCE_AFTER.get_or_init(|| Regex::new(r"^经[历验]").expect("valid regex"));
    let title_is_intern = intern_re
        .find_iter(&title)
        .any(|m| !exp_after.is_match(&title[m.end()..]));

    let days_week = DAYS_WEEK.get_or_init(|| Regex::new(r"[1-7]天/周").expect("valid regex"));
    let months = MONTHS.get_or_init(|| Regex::new(r"\d+个月").expect("valid regex"));
    let desc_label = DESC_INTERN_LABEL
        .get_or_init(|| Regex::new(r"(?:岗位性质|工作性质|职位类型|求职类型)[:：]?实习").expect("valid regex"));
    let desc_recruit = DESC_INTERN_RECRUIT.get_or_init(|| {
        Regex::new(r"(?:招聘|招收|招募|本岗位为|本职位为)(?:[\u{4e00}-\u{9fff}]{0,8})实习生")
            .expect("valid regex")
    });

    let internship = title_is_intern
        || (days_week.is_match(&tags) && months.is_match(&tags))
        || desc_label.is_match(&description)
        || desc_recruit.is_match(&description);

    let no_intern = NO_INTERN.get_or_init(|| {
        Regex::new(
            r"(?:不招|不收|不接受|不考虑)实习|非实习(?:岗|职位)|仅招(?:聘)?全职|只招(?:聘)?全职|(?:岗位性质|工作性质)[:：]?全职",
        )
        .expect("valid regex")
    });
    let title_and_desc = format!("{title}；{description}");
    let no_internship = no_intern.is_match(&title_and_desc);

    let not_pt = NOT_PART_TIME
        .get_or_init(|| Regex::new(r"不(?:接受|招|做)?兼职").expect("valid regex"));
    let part_time = title.contains("兼职") && !not_pt.is_match(&title);

    let conflict = match wanted {
        "实习" => no_internship || (title.contains("全职") && !internship) || part_time,
        "全职" => internship || part_time,
        "兼职" => {
            internship || title.contains("全职") || not_pt.is_match(&format!("{title}{description}"))
        }
        _ => false,
    };

    let rule = json!({
        "employment_type": wanted,
        "title": job.title,
        "tags": job.tags,
    });
    if conflict {
        return Some(Rejection::new(SkipCode::EmploymentMismatch, rule));
    }
    if detail && wanted == "实习" && !internship {
        return Some(Rejection::new(SkipCode::EmploymentUncertain, rule));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg_with_filter(platform: Platform, value: &str) -> Config {
        let mut cfg = Config {
            platform,
            ..Default::default()
        };
        if !value.is_empty() {
            cfg.search.filters.insert("求职类型".into(), value.into());
        }
        cfg
    }

    #[test]
    fn zhaopin_maps_part_time_temp() {
        let cfg = cfg_with_filter(Platform::Zhaopin, "兼职/临时");
        assert_eq!(requested_type(&cfg, ""), "兼职");
    }

    #[test]
    fn infers_internship_from_keywords_only_when_unanimous() {
        let mut cfg = Config::default();
        cfg.search.keywords = vec!["运维实习".into(), "开发实习生".into()];
        assert_eq!(requested_type(&cfg, ""), "实习");

        cfg.search.keywords.push("后端开发".into());
        assert_eq!(requested_type(&cfg, ""), "");
        assert_eq!(requested_type(&cfg, "运维实习"), "实习");
        assert_eq!(requested_type(&cfg, "有实习经历优先"), "");
    }

    #[test]
    fn internship_rejection_handles_conflicts_and_uncertainty() {
        let cfg = cfg_with_filter(Platform::Boss, "实习");

        let mut job = Job::new("1", "后端实习生", "示例", "https://www.zhipin.com/job_detail/1.html");
        assert!(employment_rejection(&job, &cfg, true).is_none());

        // "实习经历" in title is not an internship position.
        job.title = "后端开发（有实习经历优先）".into();
        assert_eq!(
            employment_rejection(&job, &cfg, true).unwrap().code,
            SkipCode::EmploymentUncertain
        );

        // Attendance tags confirm internship.
        job.tags = "4天/周 3个月".into();
        assert!(employment_rejection(&job, &cfg, true).is_none());

        // Explicit exclusion mismatches.
        job.description = "本岗位仅招聘全职".into();
        assert_eq!(
            employment_rejection(&job, &cfg, true).unwrap().code,
            SkipCode::EmploymentMismatch
        );
    }

    #[test]
    fn full_time_rejects_internship_and_part_time() {
        let cfg = cfg_with_filter(Platform::Boss, "全职");
        let job = Job::new("1", "前端实习生", "示例", "https://www.zhipin.com/job_detail/1.html");
        assert_eq!(
            employment_rejection(&job, &cfg, false).unwrap().code,
            SkipCode::EmploymentMismatch
        );
    }
}
