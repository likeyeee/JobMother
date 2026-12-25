//! Local rule-based job matching with Rayon batch evaluation.
//!
//! Mirrors `src/boss_cli/matching.py` with 100% parity across all 20 `SkipCode`s,
//! strict `双休`/`周末双休` conflict detection, `titleTruncated` list deferral,
//! and PUA custom-font salary handling.

use std::sync::OnceLock;

use kura_types::config::MatchConfig;
use kura_types::error::SkipCode;
use kura_types::models::{salary_range, Job};
use rayon::prelude::*;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use unicode_normalization::UnicodeNormalization;

/// Re-export of all 20 canonical skip codes.
pub use kura_types::error::SkipCode as MatchSkipCode;

/// Rejection outcome produced by [`evaluate_match`] or [`crate::employment::employment_rejection`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rejection {
    pub code: SkipCode,
    pub rule: Value,
}

impl Rejection {
    pub fn new(code: SkipCode, rule: Value) -> Self {
        Self { code, rule }
    }

    pub fn message(&self) -> String {
        if self.code == SkipCode::DescriptionMissing {
            if let Some(words) = self
                .rule
                .get("description_all")
                .and_then(Value::as_array)
            {
                let joined: Vec<&str> = words.iter().filter_map(Value::as_str).collect();
                if !joined.is_empty() {
                    return format!("未确认必需关键词：{}", joined.join("、"));
                }
            }
        }
        self.code.label().to_string()
    }
}

#[inline]
fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x9FFF)
}

/// Normalize text for keyword matching identically to `matching.py::normalized_keyword_text`:
/// - Unicode NFKC + lowercase/casefold
/// - Remove zero-width characters (`U+200B..=U+200D`, `U+FEFF`)
/// - Collapse whitespace to single ASCII spaces and trim
/// - Remove spaces strictly between CJK characters (`U+3400..=U+9FFF`) while preserving
///   word boundaries for Latin technical terms like `"C++"` and `"Go"`.
pub fn normalized_keyword_text(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    let mut last_was_space = true; // trims leading whitespace
    for ch in text.nfkc() {
        let code = ch as u32;
        if (0x200B..=0x200D).contains(&code) || code == 0xFEFF {
            continue;
        }
        for lc in ch.to_lowercase() {
            if lc.is_whitespace() {
                if !last_was_space {
                    folded.push(' ');
                    last_was_space = true;
                }
            } else {
                folded.push(lc);
                last_was_space = false;
            }
        }
    }
    let trimmed = folded.trim_end();
    let chars: Vec<char> = trimmed.chars().collect();
    let mut out = String::with_capacity(trimmed.len());
    for i in 0..chars.len() {
        let c = chars[i];
        if c == ' '
            && i > 0
            && i + 1 < chars.len()
            && is_cjk(chars[i - 1])
            && is_cjk(chars[i + 1])
        {
            continue;
        }
        out.push(c);
    }
    out
}

/// Verify whether a required keyword is reliably satisfied by the job's own fields.
///
/// For `双休` / `周末双休`, enforces strict conflict detection: a benefit badge never
/// overrides a contradictory schedule (单休, 大小周, 不双休, 周六上班, etc.) anywhere in
/// the job fields, and absence is never assumed to mean yes.
pub fn required_keyword_present(word: &str, fields: &[String]) -> bool {
    let norm = normalized_keyword_text(word);
    if norm == "双休" || norm == "周末双休" {
        static CONFLICT_RE: OnceLock<Regex> = OnceLock::new();
        static WEEKEND_RE: OnceLock<Regex> = OnceLock::new();
        let conflict = CONFLICT_RE.get_or_init(|| {
            Regex::new(concat!(
                r"单休|大小周|单双周|单双休|(?:不|非|无|没有|并非|隔周)双休|",
                r"(?:不保证|不提供|不支持|不能|无法|不是)\w{0,3}双休|",
                r"双休(?:勿投|勿扰|请绕道|不适合|不考虑)|",
                r"(?:每周|一周|周)休[一1]天|",
                r"周末休息?(?:[一1]天|半天)|",
                r"(?:周六|周日|星期六|星期日|周末)(?:正常|需|需要|要|均|都)?上班"
            ))
            .expect("valid conflict regex")
        });
        if fields.iter().any(|field| conflict.is_match(field)) {
            return false;
        }
        let weekend = WEEKEND_RE.get_or_init(|| {
            Regex::new(
                r"(?:周六[、及和与/]?(?:周[日天]|日|天)|星期六[、及和与/]?(?:星期[日天]|日|天)|周末)(?:均|都|正常)?休息",
            )
            .expect("valid weekend regex")
        });
        if norm == "双休" {
            return fields
                .iter()
                .any(|field| field.contains("双休") || weekend.is_match(field));
        }
        return fields
            .iter()
            .any(|field| field.contains("周末双休") || weekend.is_match(field));
    }
    fields.iter().any(|field| field.contains(&norm))
}

fn casefold_basic(s: &str) -> String {
    s.chars().flat_map(|c| c.to_lowercase()).collect()
}

/// Evaluate local matching rules for a single job (list phase when `detail == false`,
/// detail phase when `detail == true`).
pub fn evaluate_match(job: &Job, config: &MatchConfig, detail: bool) -> Option<Rejection> {
    let title = casefold_basic(&job.title);
    let unsure = !detail
        && job
            .extra
            .get("titleTruncated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    if !config.title_any.is_empty()
        && !unsure
        && !config
            .title_any
            .iter()
            .any(|w| title.contains(&casefold_basic(w)))
    {
        return Some(Rejection::new(
            SkipCode::TitleMismatch,
            json!({ "title_any": config.title_any }),
        ));
    }

    let company = casefold_basic(&job.company);
    for word in &config.exclude_companies {
        if company.contains(&casefold_basic(word)) {
            return Some(Rejection::new(
                SkipCode::CompanyExcluded,
                json!({ "exclude_companies": [word] }),
            ));
        }
    }

    let content = casefold_basic(&format!(
        "{} {} {} {} {}",
        job.title, job.company, job.tags, job.benefits, job.description
    ));
    for word in &config.exclude {
        if content.contains(&casefold_basic(word)) {
            return Some(Rejection::new(
                SkipCode::KeywordExcluded,
                json!({ "exclude": [word] }),
            ));
        }
    }

    if detail && !config.description_all.is_empty() {
        // Company names and unrelated page text are not evidence of job conditions.
        let fields = [
            normalized_keyword_text(&job.title),
            normalized_keyword_text(&job.tags),
            normalized_keyword_text(&job.benefits),
            normalized_keyword_text(&job.description),
        ];
        let missing: Vec<String> = config
            .description_all
            .iter()
            .filter(|w| !required_keyword_present(w, &fields))
            .cloned()
            .collect();
        if !missing.is_empty() {
            return Some(Rejection::new(
                SkipCode::DescriptionMissing,
                json!({ "description_all": missing }),
            ));
        }
    }

    if config.salary_min.is_some() || config.salary_max.is_some() {
        let salary = salary_range(&job.salary);
        match salary {
            None => {
                if config.unknown_salary == kura_types::config::UnknownSalaryPolicy::Skip && detail
                {
                    return Some(Rejection::new(
                        SkipCode::SalaryUnreadable,
                        json!({
                            "salary_min": config.salary_min,
                            "salary_max": config.salary_max,
                            "unknown_salary": "skip",
                        }),
                    ));
                }
            }
            Some((low, high)) => {
                if let Some(min) = config.salary_min {
                    if high < min {
                        return Some(Rejection::new(
                            SkipCode::SalaryBelow,
                            json!({
                                "salary_min": config.salary_min,
                                "salary_max": config.salary_max,
                            }),
                        ));
                    }
                }
                if let Some(max) = config.salary_max {
                    if low > max {
                        return Some(Rejection::new(
                            SkipCode::SalaryAbove,
                            json!({
                                "salary_min": config.salary_min,
                                "salary_max": config.salary_max,
                            }),
                        ));
                    }
                }
            }
        }
    }

    None
}

/// Convenience helper returning the user-facing skip reason if rejected.
pub fn reject_reason(job: &Job, config: &MatchConfig, detail: bool) -> Option<String> {
    evaluate_match(job, config, detail).map(|r| r.message())
}

/// Evaluate a batch of jobs in parallel via Rayon while preserving input order.
pub fn evaluate_batch(
    jobs: &[Job],
    config: &MatchConfig,
    detail: bool,
) -> Vec<Option<Rejection>> {
    jobs.par_iter()
        .map(|job| evaluate_match(job, config, detail))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kura_types::config::UnknownSalaryPolicy;

    fn sample_job() -> Job {
        Job {
            job_id: "1".into(),
            title: "Rust 后端工程师".into(),
            company: "示例科技".into(),
            url: "https://www.zhipin.com/job_detail/1.html".into(),
            salary: "15-25K".into(),
            benefits: "五险一金 周末双休".into(),
            description: "负责异步服务开发".into(),
            ..Default::default()
        }
    }

    #[test]
    fn all_20_skip_codes_exist_and_label() {
        assert_eq!(SkipCode::ALL.len(), 20);
        for code in SkipCode::ALL {
            assert!(!code.label().is_empty());
        }
    }

    #[test]
    fn shuangxiu_conflict_overrides_benefit_badge() {
        let cfg = MatchConfig {
            description_all: vec!["双休".into()],
            ..Default::default()
        };

        let mut job = sample_job();
        job.description = "周末双休，五险一金".into();
        assert!(evaluate_match(&job, &cfg, true).is_none());

        // Contradiction in JD overrides benefit badge
        for bad in [
            "大小周轮休",
            "单休",
            "单双周休息",
            "不保证双休",
            "非双休岗位",
            "每周休一天",
            "周末休半天",
            "周六需上班",
            "双休勿投",
        ] {
            let mut j = sample_job();
            j.benefits = "周末双休".into();
            j.description = bad.into();
            let rej = evaluate_match(&j, &cfg, true)
                .unwrap_or_else(|| panic!("should reject: {bad}"));
            assert_eq!(rej.code, SkipCode::DescriptionMissing);
        }

        // Absence is never assumed to mean yes
        let mut j = sample_job();
        j.benefits = "五险一金".into();
        j.description = "弹性工作".into();
        assert_eq!(
            evaluate_match(&j, &cfg, true).unwrap().code,
            SkipCode::DescriptionMissing
        );

        // Explicit weekend phrase passes
        let mut j = sample_job();
        j.benefits = String::new();
        j.description = "周六、周日正常休息".into();
        assert!(evaluate_match(&j, &cfg, true).is_none());

        // Split Chinese chars across HTML lines normalize properly
        let mut j = sample_job();
        j.benefits = String::new();
        j.description = "周\n末\n双\n休".into();
        assert!(evaluate_match(&j, &cfg, true).is_none());
    }

    #[test]
    fn title_truncated_defers_list_rejection() {
        let cfg = MatchConfig {
            title_any: vec!["后端工程师".into()],
            ..Default::default()
        };
        let mut job = sample_job();
        job.title = "Rust...".into();
        job.extra.insert("titleTruncated".into(), json!(true));

        // List phase defers rejection
        assert!(evaluate_match(&job, &cfg, false).is_none());
        // Detail phase rejects if still missing
        assert_eq!(
            evaluate_match(&job, &cfg, true).unwrap().code,
            SkipCode::TitleMismatch
        );
    }

    #[test]
    fn pua_salary_rejected_only_when_unknown_skip_and_detail() {
        let mut cfg = MatchConfig {
            salary_min: Some(10_000),
            unknown_salary: UnknownSalaryPolicy::Skip,
            ..Default::default()
        };
        let mut job = sample_job();
        job.salary = "\u{e031}\u{e032}-\u{e033}K".into();

        assert!(evaluate_match(&job, &cfg, false).is_none());
        assert_eq!(
            evaluate_match(&job, &cfg, true).unwrap().code,
            SkipCode::SalaryUnreadable
        );

        cfg.unknown_salary = UnknownSalaryPolicy::Allow;
        assert!(evaluate_match(&job, &cfg, true).is_none());
    }

    #[test]
    fn salary_bounds_and_company_and_keyword_exclusions() {
        let mut cfg = MatchConfig {
            salary_min: Some(10_000),
            salary_max: Some(20_000),
            ..Default::default()
        };
        let mut job = sample_job();
        job.salary = "5-8K".into();
        assert_eq!(
            evaluate_match(&job, &cfg, true).unwrap().code,
            SkipCode::SalaryBelow
        );
        job.salary = "25-30K".into();
        assert_eq!(
            evaluate_match(&job, &cfg, true).unwrap().code,
            SkipCode::SalaryAbove
        );
        job.salary = "8千-1.6万".into();
        assert!(evaluate_match(&job, &cfg, true).is_none());

        cfg.exclude_companies = vec!["外包".into()];
        job.company = "某外包公司".into();
        assert_eq!(
            evaluate_match(&job, &cfg, false).unwrap().code,
            SkipCode::CompanyExcluded
        );

        cfg.exclude_companies.clear();
        cfg.exclude = vec!["驻场".into()];
        job.description = "需要长期驻场".into();
        assert_eq!(
            evaluate_match(&job, &cfg, false).unwrap().code,
            SkipCode::KeywordExcluded
        );
    }

    #[test]
    fn normalized_keyword_preserves_latin_boundaries() {
        assert_eq!(normalized_keyword_text("双 休"), "双休");
        assert_eq!(normalized_keyword_text("熟悉 C++ 和 Go 语言"), "熟悉 c++ 和 go 语言");
        assert_eq!(normalized_keyword_text("ＡＩ\u{200b}工 程"), "ai工程");
        assert_eq!(normalized_keyword_text("ＡＩ 工 程"), "ai 工程");
    }

    #[test]
    fn rayon_batch_preserves_order() {
        let cfg = MatchConfig {
            exclude: vec!["销售".into()],
            ..Default::default()
        };
        let j1 = sample_job();
        let mut j2 = sample_job();
        j2.title = "销售代表".into();
        let j3 = sample_job();
        let results = evaluate_batch(&[j1, j2, j3], &cfg, true);
        assert_eq!(results.len(), 3);
        assert!(results[0].is_none());
        assert_eq!(results[1].as_ref().unwrap().code, SkipCode::KeywordExcluded);
        assert!(results[2].is_none());
    }
}
