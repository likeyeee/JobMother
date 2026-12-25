use kura_types::{
    allowed_url, canonical_job_url, data_dir, dump_config, is_chrome_platform, load_config,
    parse_config_value, platform_for_url, readable_salary, render_message, salary_range,
    validate_platform, yupao_occupations, Config, Job, KuraError, MessageConfig, MessageMode,
    Platform, RunMode, SendResult, SendStatus, SkipCode, TaskEvent, DEFAULT_SYSTEM_PROMPT,
    PREVIOUS_SYSTEM_PROMPT,
};
use serde_json::json;
use std::fs;

#[test]
fn platforms_and_urls() {
    assert_eq!(Platform::ALL.len(), 6);
    assert_eq!(serde_json::to_string(&Platform::Boss).unwrap(), "\"boss\"");
    assert_eq!(
        serde_json::to_string(&Platform::Zhaopin).unwrap(),
        "\"zhaopin\""
    );
    assert_eq!(
        serde_json::to_string(&Platform::Liepin).unwrap(),
        "\"liepin\""
    );
    assert_eq!(
        serde_json::to_string(&Platform::Job51).unwrap(),
        "\"job51\""
    );
    assert_eq!(
        serde_json::to_string(&Platform::Job58).unwrap(),
        "\"job58\""
    );
    assert_eq!(
        serde_json::to_string(&Platform::Yupao).unwrap(),
        "\"yupao\""
    );

    assert!(!is_chrome_platform(Platform::Boss));
    assert!(!is_chrome_platform(Platform::Zhaopin));
    assert!(!is_chrome_platform(Platform::Liepin));
    assert!(is_chrome_platform(Platform::Job51));
    assert!(is_chrome_platform(Platform::Job58));
    assert!(is_chrome_platform(Platform::Yupao));

    assert_eq!(
        platform_for_url("https://www.zhipin.com/web/geek/jobs"),
        Some(Platform::Boss)
    );
    assert_eq!(
        platform_for_url("https://jobs.zhaopin.com/CC123.htm"),
        Some(Platform::Zhaopin)
    );
    assert_eq!(
        platform_for_url("https://www.liepin.com/job/12345.shtml"),
        Some(Platform::Liepin)
    );
    assert_eq!(
        platform_for_url("https://we.51job.com/pc/search"),
        Some(Platform::Job51)
    );
    assert_eq!(
        platform_for_url("https://nj.58.com/job/"),
        Some(Platform::Job58)
    );
    assert_eq!(
        platform_for_url("https://www.yupao.com/zhaogong/"),
        Some(Platform::Yupao)
    );
    // Reject HTTP and credentials
    assert_eq!(platform_for_url("http://www.zhipin.com/"), None);
    assert_eq!(platform_for_url("https://user:pass@www.zhipin.com/"), None);
    assert!(allowed_url(
        "https://www.zhipin.com/web/geek/jobs",
        Some(Platform::Boss)
    ));
    assert!(!allowed_url(
        "https://www.zhipin.com/web/geek/jobs",
        Some(Platform::Liepin)
    ));
}

#[test]
fn canonical_job_urls_all_platforms() {
    assert_eq!(
        canonical_job_url("https://www.zhipin.com/job_detail/abc_123~x.html?securityId=secret")
            .unwrap(),
        (
            "abc_123~x".into(),
            "https://www.zhipin.com/job_detail/abc_123~x.html".into()
        )
    );
    assert_eq!(
        canonical_job_url("https://jobs.zhaopin.com/CC001.htm?ref=abc").unwrap(),
        (
            "zhaopin:CC001".into(),
            "https://www.zhaopin.com/jobdetail/CC001.htm".into()
        )
    );
    assert_eq!(
        canonical_job_url("https://www.liepin.com/a/998877.shtml?ckId=1").unwrap(),
        (
            "liepin:route:a:998877".into(),
            "https://www.liepin.com/a/998877.shtml".into()
        )
    );
    assert_eq!(
        canonical_job_url("https://jobs.51job.com/nanjing-yhq/123456789.html?s=1").unwrap(),
        (
            "job51:123456789".into(),
            "https://jobs.51job.com/nanjing-yhq/123456789.html".into()
        )
    );
    assert!(canonical_job_url("https://jobs.51job.com/all/co12345.html").is_err());
    assert_eq!(
        canonical_job_url("https://nj.58.com/tech/5566778899x.shtml?from=list").unwrap(),
        (
            "job58:5566778899".into(),
            "https://nj.58.com/tech/5566778899x.shtml".into()
        )
    );
    assert_eq!(
        canonical_job_url("https://yupao.com/zhaogong/123456/AbCdEf1234.html?x=1").unwrap(),
        (
            "yupao:123456".into(),
            "https://www.yupao.com/zhaogong/123456/AbCdEf1234.html".into()
        )
    );
    assert!(canonical_job_url("https://evil.example.com/job_detail/123.html").is_err());
}

#[test]
fn salary_and_pua_handling() {
    assert_eq!(salary_range("15-25K·14薪"), Some((15_000, 25_000)));
    assert_eq!(salary_range("8千-1.6万"), Some((8_000, 16_000)));
    assert_eq!(salary_range("5000-8000元"), Some((5_000, 8_000)));
    assert_eq!(salary_range("10~15k"), Some((10_000, 15_000)));
    assert_eq!(salary_range("200-300元/天"), None);
    assert_eq!(salary_range("面议"), None);
    assert_eq!(salary_range("\u{e031}\u{e032}-\u{e033}\u{e034}K"), None);
    assert_eq!(
        readable_salary("\u{e031}0-20K"),
        "网页字体编码（请在浏览器查看）"
    );
    assert_eq!(readable_salary(""), "未提供");
    assert_eq!(readable_salary("12-20K"), "12-20K");
}

#[test]
fn config_migration_validation_and_byok() {
    let legacy = json!({
        "platform": "boss",
        "search": {
            "keywords": ["  Rust ", "Rust", "Go"],
            "city": "南京",
            "max_jobs": 50,
            "max_scrolls": 10
        },
        "match": {
            "title_any": ["AI", "人工智能", "大模型", "AIGC", "智能体"],
            "salary_min": 10000,
            "salary_max": 30000
        },
        "llm": {
            "provider": "openai-compat",
            "base_url": "http://localhost:11434/v1/",
            "model": "qwen2.5:7b",
            "max_tokens": 1024,
            "system_prompt": PREVIOUS_SYSTEM_PROMPT
        }
    });
    let cfg = parse_config_value(legacy, true).unwrap();
    assert_eq!(cfg.search.keywords, vec!["Rust", "Go"]);
    assert_eq!(cfg.search.max_jobs, None);
    assert_eq!(cfg.search.max_scrolls, None);
    assert_eq!(cfg.search.limits_version, 1);
    assert!(cfg.match_config.legacy_title_pending());
    assert_eq!(cfg.llm.base_url.as_deref(), Some("http://localhost:11434/v1"));
    assert_eq!(cfg.llm.model, "qwen2.5:7b");
    assert_eq!(cfg.llm.system_prompt, DEFAULT_SYSTEM_PROMPT);

    // Reject non-localhost http base_url
    let bad_url = json!({
        "llm": { "base_url": "http://api.example.com/v1" }
    });
    assert!(parse_config_value(bad_url, false).is_err());

    // Reject bad CDP URL
    let bad_cdp = json!({
        "browser": { "cdp_url": "ws://evil.com:9222/devtools" }
    });
    assert!(parse_config_value(bad_cdp, false).is_err());

    // Reject overlapping schedule batches
    let overlap = json!({
        "schedule": {
            "batches": [
                { "id": "b1", "start": "09:00", "end": "11:00", "platform": "boss", "quantity": 10, "rest_minutes": 10 },
                { "id": "b2", "start": "10:30", "end": "12:00", "platform": "zhaopin", "quantity": 10, "rest_minutes": 10 }
            ]
        }
    });
    assert!(parse_config_value(overlap, false).is_err());

    // Round-trip dump & load desktop.yaml resetting legacy daily_limit: 20
    let tmp_dir = std::env::temp_dir().join(format!("kura_types_test_{}", std::process::id()));
    fs::create_dir_all(&tmp_dir).unwrap();
    let cfg_path = tmp_dir.join("desktop.yaml");
    let mut cfg2 = Config::default();
    cfg2.run.daily_limit = Some(20);
    cfg2.run.daily_limit_custom = false;
    fs::write(&cfg_path, dump_config(&cfg2).unwrap()).unwrap();
    let loaded = load_config(&cfg_path, true).unwrap();
    assert_eq!(loaded.run.daily_limit, None);
    let _ = fs::remove_dir_all(&tmp_dir);
}

#[test]
fn render_message_strictness() {
    let mut job = Job::new("1", "Rust工程师", "示例公司", "https://www.zhipin.com/job_detail/1.html");
    job.location = "南京".into();
    job.recruiter = "张女士".into();

    let msg = MessageConfig {
        template: "您好{recruiter}，我对{company}的{title}（{city}）感兴趣{{!}}".into(),
        ..Default::default()
    };
    assert_eq!(
        render_message(&msg, &job).unwrap(),
        "您好张女士，我对示例公司的Rust工程师（南京）感兴趣{!}"
    );

    let bad = MessageConfig {
        template: "您好{unknown}".into(),
        ..Default::default()
    };
    assert!(render_message(&bad, &job).is_err());

    let bad_spec = MessageConfig {
        template: "您好{title:>10}".into(),
        ..Default::default()
    };
    assert!(render_message(&bad_spec, &job).is_err());

    assert!(parse_config_value(json!({"message": {"template": "您好{evil}"}}), false).is_err());
}

#[test]
fn platform_validation_rules() {
    let mut cfg = Config {
        platform: Platform::Job51,
        ..Default::default()
    };
    cfg.search.city = "全国".into();
    assert!(validate_platform(&cfg).is_err());

    cfg.search.city = "南京".into();
    cfg.message.mode = MessageMode::Custom;
    assert!(validate_platform(&cfg).is_err());
    cfg.message.mode = MessageMode::Platform;
    cfg.search.filters.insert("公司行业".into(), "互联网/电商 > 人工智能".into());
    assert!(validate_platform(&cfg).is_ok());

    cfg.platform = Platform::Job58;
    cfg.search.filters.clear();
    cfg.message.job58_greeting = true;
    cfg.message.mode = MessageMode::Custom;
    cfg.message.template = "请联系 13800138000".into();
    assert!(validate_platform(&cfg).is_err());
    cfg.message.template = "您好，期待交流".into();
    assert!(validate_platform(&cfg).is_ok());

    cfg.platform = Platform::Yupao;
    cfg.message.job58_greeting = false;
    cfg.search.filters.insert("职位类型".into(), "c824, 901".into());
    assert_eq!(yupao_occupations("c824, 901, 824").unwrap(), vec!["824", "901"]);
    assert!(validate_platform(&cfg).is_ok());
}

#[test]
fn errors_skip_codes_events_and_regions() {
    assert_eq!(SkipCode::ALL.len(), 20);
    assert_eq!(
        SkipCode::ALL.iter().filter(|c| c.is_filter_code()).count(),
        13
    );
    for code in SkipCode::ALL {
        assert!(!code.label().is_empty());
        assert_eq!(code.as_str().parse::<SkipCode>().unwrap(), code);
    }

    let err = KuraError::LayoutChanged("boom https://example.com/a?token=secret Call log: details".into());
    let cleaned = err.clean_message();
    assert!(!cleaned.contains("secret"));
    assert!(!cleaned.contains("Call log:"));
    assert!(cleaned.contains("?[已隐藏参数]"));

    let res = SendResult::new(SendStatus::Sent, "ok", Some("hi".into()));
    assert!(res.status.is_success());
    assert!(res.status.blocks_retry());
    assert!(!SendStatus::NotSent.blocks_retry());

    let ev = TaskEvent::RunStarted {
        run_id: "r1".into(),
        mode: RunMode::Preview,
        platform: Platform::Boss,
    };
    let s = serde_json::to_string(&ev).unwrap();
    let round: TaskEvent = serde_json::from_str(&s).unwrap();
    assert_eq!(round, ev);

    let dir = data_dir();
    assert!(!dir.as_os_str().is_empty());
}
