use kura_types::{
    account_webview_prefix, collect_override_keys, deep_merge_json, remove_json_paths,
    validate_account_id, AccountEvent, AccountId, AccountMeta, AccountRegistry,
    BatchAccountResult, Platform, RunMode, TaskEvent,
};
use serde_json::json;

#[test]
fn account_id_validation_and_prefix() {
    assert_eq!(validate_account_id("default").unwrap(), "default");
    assert_eq!(validate_account_id("boss_main-1").unwrap(), "boss_main-1");
    assert_eq!(validate_account_id("a").unwrap(), "a");
    assert_eq!(
        validate_account_id(&"a".repeat(32)).unwrap().len(),
        32
    );

    assert!(validate_account_id("").is_err());
    assert!(validate_account_id("_bad").is_err());
    assert!(validate_account_id("-bad").is_err());
    assert!(validate_account_id("Upper").is_err());
    assert!(validate_account_id("has space").is_err());
    assert!(validate_account_id("a/b").is_err());
    assert!(validate_account_id(&"a".repeat(33)).is_err());

    let id = AccountId::new("boss_01").unwrap();
    assert_eq!(id.as_str(), "boss_01");
    assert_eq!(id.webview_prefix(), "acct-boss-01-tab-");
    assert_eq!(account_webview_prefix("boss_01"), "acct-boss-01-tab-");

    // Serde enforces validation
    assert!(serde_json::from_str::<AccountId>("\"INVALID\"").is_err());
    let round: AccountId = serde_json::from_str("\"zp-main\"").unwrap();
    assert_eq!(round.as_str(), "zp-main");
}

#[test]
fn account_registry_defaults_and_validation() {
    let reg: AccountRegistry = serde_json::from_str("{}").unwrap();
    assert_eq!(reg.version, 1);
    assert_eq!(reg.max_concurrent_runs, 6);
    assert_eq!(reg.soft_concurrent_warning, 4);
    assert_eq!(reg.idle_unload_minutes, 15);
    assert_eq!(reg.llm_max_concurrency, 3);
    assert!(!reg.migrated_from_legacy);
    assert!(reg.accounts.is_empty());
    assert!(reg.validate().is_ok());

    let mut dup = AccountRegistry {
        accounts: vec![
            AccountMeta {
                id: "boss-1".into(),
                alias: "主号".into(),
                note: String::new(),
                platform: Platform::Boss,
                created_at: "2026-12-25T00:00:00Z".into(),
            },
            AccountMeta {
                id: "boss-1".into(),
                alias: "重复号".into(),
                note: String::new(),
                platform: Platform::Zhaopin,
                created_at: "2026-12-25T00:00:00Z".into(),
            },
        ],
        ..Default::default()
    };
    assert!(dup.validate().is_err());
    dup.accounts[1].id = "zp-1".into();
    assert!(dup.validate().is_ok());

    let mut zero_cap = AccountRegistry {
        max_concurrent_runs: 0,
        ..Default::default()
    };
    assert!(zero_cap.validate().is_err());
    zero_cap.max_concurrent_runs = 6;
    zero_cap.llm_max_concurrency = 0;
    assert!(zero_cap.validate().is_err());
}

#[test]
fn account_event_and_batch_result_json_shape() {
    let ev = AccountEvent::new(
        "boss-1",
        TaskEvent::RunStarted {
            run_id: "r1".into(),
            mode: RunMode::Send,
            platform: Platform::Boss,
        },
    );
    let val = serde_json::to_value(&ev).unwrap();
    assert_eq!(
        val,
        json!({
            "account_id": "boss-1",
            "event": {
                "type": "run_started",
                "run_id": "r1",
                "mode": "send",
                "platform": "boss"
            }
        })
    );
    let decoded: AccountEvent = serde_json::from_value(val).unwrap();
    assert_eq!(decoded, ev);

    let ok_res = BatchAccountResult::ok("boss-1", Some("r1".into()));
    assert_eq!(
        serde_json::to_value(&ok_res).unwrap(),
        json!({ "account_id": "boss-1", "ok": true, "run_id": "r1" })
    );
    let err_res = BatchAccountResult::err("zp-1", "请先选择城市");
    assert_eq!(
        serde_json::to_value(&err_res).unwrap(),
        json!({ "account_id": "zp-1", "ok": false, "error": "请先选择城市" })
    );
}

#[test]
fn deep_merge_collect_and_remove_json_paths() {
    let base = json!({
        "platform": "boss",
        "search": {
            "city": "全国",
            "keywords": ["Rust", "Go"],
            "filters": { "公司规模": "100-499人" }
        },
        "run": { "max_sends": 5, "daily_limit": null },
        "match": { "salary_min": 15000 }
    });
    let mut overrides = json!({
        "search": {
            "city": "上海",
            "keywords": ["AI应用"]
        },
        "run": { "max_sends": 20 },
        "empty_obj": {}
    });

    let merged = deep_merge_json(&base, &overrides);
    assert_eq!(merged["search"]["city"], "上海");
    assert_eq!(merged["search"]["keywords"], json!(["AI应用"]));
    assert_eq!(merged["search"]["filters"]["公司规模"], "100-499人");
    assert_eq!(merged["run"]["max_sends"], 20);
    assert_eq!(merged["match"]["salary_min"], 15000);

    assert_eq!(
        collect_override_keys(&overrides),
        vec![
            "run.max_sends".to_string(),
            "search.city".to_string(),
            "search.keywords".to_string(),
        ]
    );

    remove_json_paths(
        &mut overrides,
        &[
            "run.max_sends".into(),
            "search.city".into(),
            "nonexistent.path".into(),
        ],
    );
    assert!(overrides.get("run").is_none());
    assert_eq!(
        collect_override_keys(&overrides),
        vec!["search.keywords".to_string()]
    );

    remove_json_paths(&mut overrides, &["search.keywords".into()]);
    assert!(overrides.get("search").is_none());
    assert!(collect_override_keys(&overrides).is_empty());
}
