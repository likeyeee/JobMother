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
        if self.rule.get("resume_any").is_some() {
            return "职位与简历没有共同命中的匹配词".into();
        }
        if let Some(term) = self.rule.get("title_exclude").and_then(Value::as_str) {
            return format!("职位名称命中排除词：{term}");
        }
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

/// Constrain a task-local copy using only terms the user chose. Never turn free-form
/// resume text into a public search query. Changing the active terms changes the scan key.
pub fn bind_resume_terms(
    config: &mut kura_types::Config,
    resume: Option<&crate::resume::ResumeDocument>,
) -> Result<(), kura_types::KuraError> {
    if config.match_config.resume_any.is_empty() {
        return Ok(());
    }
    let text = resume.map(|doc| normalized_keyword_text(&doc.text))
        .filter(|text| !text.is_empty())
        .ok_or_else(|| kura_types::KuraError::Config(
            "已启用简历匹配，请先导入默认简历或该账号的独立简历".into(),
        ))?;
    let terms: Vec<_> = config.match_config.resume_any.iter()
        .filter(|term| {
            let normalized = normalized_keyword_text(term);
            !normalized.is_empty() && text.contains(&normalized)
        })
        .cloned()
        .collect();
    if terms.is_empty() {
        return Err(kura_types::KuraError::Config(
            "简历正文未命中任何简历匹配词，请检查简历或修改匹配词，未开始任务".into(),
        ));
    }
    config.match_config.resume_any = terms;
    // Use the analyzed profile to prioritize confirmed specialties, without
    // introducing terms that are absent from the original resume or settings.
    if let Some(profile) = resume.and_then(|doc| doc.profile.as_ref()) {
        let profile_terms: Vec<_> = profile.target_roles.iter().chain(&profile.match_terms)
            .map(|s| normalized_keyword_text(s)).collect();
        config.match_config.resume_any.sort_by_key(|word|
            !profile_terms.contains(&normalized_keyword_text(word)));
    }
    // The UI already offers keywords derived from the analyzed resume.
    // Respect the applicant's final ordering, especially with a scan cap.
    Ok(())
}

/// Local overlap after bind_resume_terms has filtered the account's word list.
pub fn matched_resume_terms<'a>(job: &Job, config: &'a MatchConfig) -> Vec<&'a str> {
    let fields = [&job.title, &job.tags, &job.description].map(|s| normalized_keyword_text(s));
    config.resume_any.iter().filter(|word| required_keyword_present(word, &fields))
        .map(String::as_str).collect()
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

    // Truncation can hide a required word, but cannot undo a visible
    // exclusion. Avoid loading a detail page just to reject it again.
    if !config.title_exclude.is_empty() {
        let compact = normalized_keyword_text(&title);
        if let Some(term) = config.title_exclude.iter().find(|w| {
            let word = normalized_keyword_text(w);
            !word.is_empty() && compact.contains(&word)
        }) {
            return Some(Rejection::new(
                SkipCode::KeywordExcluded,
                json!({ "title_exclude": term }),
            ));
        }
    }
    if detail && !config.resume_any.is_empty() && matched_resume_terms(job, config).is_empty() {
        return Some(Rejection::new(
            SkipCode::DescriptionMissing,
            json!({ "resume_any": true }),
        ));
    }

    let company = normalized_keyword_text(&job.company);
    let listed_company = job
        .extra
        .get("listed_company")
        .and_then(Value::as_str)
        .map(normalized_keyword_text)
        .unwrap_or_default();
    for word in &config.exclude_companies {
        let key = normalized_keyword_text(word);
        if !key.is_empty() && (company.contains(&key) || listed_company.contains(&key)) {
            return Some(Rejection::new(
                SkipCode::CompanyExcluded,
                json!({ "exclude_companies": [word] }),
            ));
        }
    }

    // Location can be a separate field (e.g. “远程办公”). Normalize CJK
    // spacing without creating matches across independent fields.
    let content = [
        &job.title,
        &job.company,
        &job.location,
        &job.tags,
        &job.benefits,
        &job.description,
    ]
    .map(|field| normalized_keyword_text(field));
    for word in &config.exclude {
        let key = normalized_keyword_text(word);
        if !key.is_empty() && content.iter().any(|field| field.contains(&key)) {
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
    fn truncated_title_still_honors_visible_exclusions() {
        let mut job = sample_job();
        job.extra.insert("titleTruncated".into(), json!(true));
        job.title = "聊天陪玩主播/时间自由/接受…".into();
        let mut cfg = MatchConfig {
            title_any: vec!["主播".into()],
            title_exclude: vec!["陪玩".into()],
            ..Default::default()
        };
        for detail in [false, true] {
            assert_eq!(
                evaluate_match(&job, &cfg, detail).unwrap().code,
                SkipCode::KeywordExcluded
            );
        }
        cfg.title_exclude.clear();
        job.company = "甲乙科技".into();
        job.extra
            .insert("listed_company".into(), json!("杭州甲乙科技有限公司"));
        cfg.exclude_companies = vec!["杭州甲乙科技有限公司".into()];
        assert_eq!(
            evaluate_match(&job, &cfg, false).unwrap().code,
            SkipCode::CompanyExcluded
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
    fn resume_priorities_do_not_override_the_chosen_search_order() {
        let mut cfg = kura_types::Config::default();
        let keywords = vec![
            "带货主播".to_string(),
            "电商主播".to_string(),
            "电商带货主播".to_string(),
        ];
        cfg.search.keywords = keywords.clone();
        cfg.match_config.resume_any =
            vec!["商品讲解".into(), "电商带货主播".into(), "无依据".into()];
        let doc:crate::resume::ResumeDocument=serde_json::from_value(serde_json::json!({
            "source_name":"resume.txt","text":"电商带货主播，商品讲解","imported_at":"test",
            "profile":{"summary":"主播","skills":[],"strengths":[],"experiences":[],"target_roles":["电商带货主播"]}
        })).unwrap();
        bind_resume_terms(&mut cfg, Some(&doc)).unwrap();
        assert_eq!(cfg.search.keywords, keywords);
        assert_eq!(cfg.match_config.resume_any, ["电商带货主播", "商品讲解"]);
    }

    #[test]
    fn exclusions_match_location_and_do_not_cross_fields() {
        let mut job = sample_job();
        let cfg = MatchConfig {
            exclude: vec!["远程办公".into(), "广东梅州".into()],
            ..Default::default()
        };
        job.location = "远 程 办 公".into();
        assert_eq!(
            evaluate_match(&job, &cfg, false).unwrap().code,
            SkipCode::KeywordExcluded
        );
        job.location = "萧山区".into();
        job.title = "电商主播（工作地广东 梅州）".into();
        assert_eq!(
            evaluate_match(&job, &cfg, true).unwrap().code,
            SkipCode::KeywordExcluded
        );
        job.title = "广东".into();
        job.company = "梅州".into();
        assert!(evaluate_match(&job, &cfg, true).is_none());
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
