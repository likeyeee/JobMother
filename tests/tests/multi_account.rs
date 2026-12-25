//! Workspace integration tests for OpenKura Multi-Account Parallel Matrix (#82):
//! - Automatic legacy single-account migration (`desktop.yaml` + `history.db` + `resume.json`
//!   -> `accounts/default/` + `global-preset.yaml` + `accounts.json`) with zero data loss
//! - Concurrent same-platform account isolation (independent SQLite DBs & `worker.lock`,
//!   same `job_id` reserved independently across two `boss` accounts)
//! - Sparse override deep-merge + `resetKeys` + `#[serde(deny_unknown_fields)]` enforcement

use std::fs;
use std::sync::Arc;

use kura_engine::AccountManager;
use kura_storage::Store;
use kura_types::{
    collect_override_keys, deep_merge_json, dump_config, remove_json_paths, Config, Job, Platform,
};
use kura_workspace_tests::{workspace_root, TempDir};
use serde_json::{json, Value};

#[tokio::test]
async fn legacy_single_account_migrates_zero_loss_into_accounts_default() {
    let tmp = TempDir::new("legacy_migrate");
    let root = tmp.path();

    // Seed legacy single-account files matching `deliver-desk` layout.
    let yaml = fs::read_to_string(workspace_root().join("tests/fixtures/desktop.yaml"))
        .expect("read desktop.yaml fixture");
    fs::write(root.join("desktop.yaml"), &yaml).expect("write legacy desktop.yaml");

    let resume_raw = fs::read_to_string(workspace_root().join("tests/fixtures/resume.json"))
        .expect("read resume.json fixture");
    fs::write(root.join("resume.json"), &resume_raw).expect("write legacy resume.json");

    {
        let store = Store::open(root).expect("seed legacy history.db");
        let job = Job::new(
            "boss_legacy_001",
            "AI产品经理",
            "示例科技",
            "https://www.zhipin.com/job_detail/boss_legacy_001.html",
        );
        store.upsert_job(&job).expect("upsert legacy job");
        store.start_run("run_legacy_1", "send").expect("start run");
        let blocked = store
            .reserve(&job, "run_legacy_1", "您好，对岗位感兴趣", None, None)
            .expect("reserve legacy delivery");
        assert!(blocked.is_none(), "fresh job should reserve cleanly");
        store
            .settle_delivery(
                "boss_legacy_001",
                "sent",
                "已送达",
                Some("您好，对岗位感兴趣"),
            )
            .expect("settle legacy delivery");
    }

    // Open AccountManager -> triggers automatic one-time migration into `accounts/default/`.
    let mgr = AccountManager::open(root, None, None, None).expect("open AccountManager");
    let reg = mgr.registry();
    assert!(reg.migrated_from_legacy, "must mark migrated_from_legacy");
    assert_eq!(reg.accounts.len(), 1);
    assert_eq!(reg.accounts[0].id, "default");
    assert_eq!(reg.accounts[0].platform, Platform::Boss);

    assert!(root.join("accounts.json").is_file(), "accounts.json created");
    assert!(
        root.join("global-preset.yaml").is_file(),
        "global-preset.yaml created"
    );
    let default_dir = mgr.account_dir("default");
    assert!(default_dir.join("config.yaml").is_file());
    assert!(default_dir.join("history.db").is_file());
    assert!(default_dir.join("resume.json").is_file());

    // Confirm legacy delivery survived inside `accounts/default/history.db` with zero loss.
    let all = mgr.all_deliveries(json!({})).expect("query all_deliveries");
    let items = all["items"].as_array().expect("items array");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["job_id"], "boss_legacy_001");
    assert_eq!(items[0]["status"], "sent");
    assert_eq!(items[0]["account_id"], "default");
    assert_eq!(items[0]["platform"], "boss");

    // Confirm migrated resume is intact.
    let migrated_resume = fs::read_to_string(default_dir.join("resume.json")).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&migrated_resume).unwrap(),
        serde_json::from_str::<Value>(&resume_raw).unwrap()
    );

    // Re-opening must be idempotent and never duplicate accounts.
    mgr.shutdown().await;
    let mgr2 = AccountManager::open(root, None, None, None).expect("reopen AccountManager");
    assert_eq!(mgr2.registry().accounts.len(), 1);
    mgr2.shutdown().await;
}

#[tokio::test]
async fn same_platform_accounts_isolate_locks_and_reservations_concurrently() {
    let tmp = TempDir::new("multi_boss_iso");
    let mgr = Arc::new(
        AccountManager::open(tmp.path(), None, None, None).expect("open fresh AccountManager"),
    );

    mgr.account_create(json!({ "id": "boss-a", "platform": "boss", "alias": "主号" }))
        .expect("create boss-a");
    mgr.account_create(json!({ "id": "boss-b", "platform": "boss", "alias": "副号" }))
        .expect("create boss-b");

    let shared_job_id = "boss_shared_job_42";
    let svc_a = mgr.account_service("boss-a").expect("service boss-a");
    let svc_b = mgr.account_service("boss-b").expect("service boss-b");

    // Both same-platform accounts acquire locks & reserve the identical job_id concurrently.
    let a = tokio::task::spawn_blocking(move || {
        let store = svc_a.store();
        let job = Job::new(
            shared_job_id,
            "后端工程师",
            "示例A",
            "https://www.zhipin.com/job_detail/boss_shared_job_42.html",
        );
        store.upsert_job(&job).unwrap();
        store.start_run("run_a", "send").unwrap();
        let blocked = store
            .reserve(&job, "run_a", "来自主号", None, None)
            .unwrap();
        assert!(blocked.is_none(), "boss-a must reserve independently");
        store
            .settle_delivery(shared_job_id, "sent", "主号已送达", Some("来自主号"))
            .unwrap();
    });
    let b = tokio::task::spawn_blocking(move || {
        let store = svc_b.store();
        let job = Job::new(
            shared_job_id,
            "后端工程师",
            "示例A",
            "https://www.zhipin.com/job_detail/boss_shared_job_42.html",
        );
        store.upsert_job(&job).unwrap();
        store.start_run("run_b", "send").unwrap();
        let blocked = store
            .reserve(&job, "run_b", "来自副号", None, None)
            .unwrap();
        assert!(blocked.is_none(), "boss-b must reserve independently");
        store
            .settle_delivery(shared_job_id, "sent", "副号已送达", Some("来自副号"))
            .unwrap();
    });
    a.await.unwrap();
    b.await.unwrap();

    // Aggregated query returns both rows tagged with their distinct account IDs.
    let agg = mgr.all_deliveries(json!({})).expect("all_deliveries");
    assert_eq!(agg["total"], 2);
    let ids: std::collections::BTreeSet<&str> = agg["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["account_id"].as_str().unwrap())
        .collect();
    assert!(ids.contains("boss-a") && ids.contains("boss-b"));

    // Filtering by a single account returns only its own row.
    let only_b = mgr
        .all_deliveries(json!({ "accountId": "boss-b" }))
        .expect("filtered all_deliveries");
    assert_eq!(only_b["total"], 1);
    assert_eq!(only_b["items"][0]["account_id"], "boss-b");

    mgr.shutdown().await;
}

#[tokio::test]
async fn sparse_overrides_deep_merge_reset_keys_and_deny_unknown_fields() {
    let tmp = TempDir::new("sparse_overrides");
    let mgr = AccountManager::open(tmp.path(), None, None, None).expect("open AccountManager");
    mgr.account_create(json!({ "id": "zp-1", "platform": "zhaopin", "alias": "智联测试" }))
        .expect("create zp-1");

    // 1. Apply sparse override over global preset.
    let saved = mgr
        .account_save_config(json!({
            "accountId": "zp-1",
            "overrides": {
                "search": { "city": "深圳", "keywords": ["Rust"] },
                "run": { "max_sends": 12 }
            }
        }))
        .await
        .expect("save sparse overrides");

    assert_eq!(saved["effectiveConfig"]["search"]["city"], "深圳");
    assert_eq!(saved["effectiveConfig"]["search"]["keywords"], json!(["Rust"]));
    assert_eq!(saved["effectiveConfig"]["run"]["max_sends"], 12);
    let keys: Vec<String> = saved["overrideKeys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert!(keys.contains(&"search.city".to_string()));
    assert!(keys.contains(&"search.keywords".to_string()));
    assert!(keys.contains(&"run.max_sends".to_string()));

    // 2. Pure helpers verify deep merge + path removal pruning.
    let base = json!({ "search": { "city": "北京", "keywords": ["AI"] }, "run": { "max_sends": 5 } });
    let mut ov = json!({ "search": { "city": "深圳" }, "run": { "max_sends": 12 } });
    let merged = deep_merge_json(&base, &ov);
    assert_eq!(merged["search"]["city"], "深圳");
    assert_eq!(merged["search"]["keywords"], json!(["AI"]));
    remove_json_paths(&mut ov, &["search.city".to_string()]);
    assert_eq!(collect_override_keys(&ov), vec!["run.max_sends".to_string()]);

    // 3. `resetKeys` restores `search.city` back to global preset default.
    let global_city = mgr.global_preset().search.city.clone();
    let after_reset = mgr
        .account_save_config(json!({
            "accountId": "zp-1",
            "resetKeys": ["search.city"]
        }))
        .await
        .expect("reset search.city");
    assert_eq!(after_reset["effectiveConfig"]["search"]["city"], global_city);
    let after_keys: Vec<String> = after_reset["overrideKeys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert!(!after_keys.contains(&"search.city".to_string()));
    assert!(after_keys.contains(&"run.max_sends".to_string()));

    // 4. Unknown fields MUST be rejected (`#[serde(deny_unknown_fields)]`).
    let bad = mgr
        .account_save_config(json!({
            "accountId": "zp-1",
            "overrides": { "totally_unknown_field": true }
        }))
        .await;
    assert!(bad.is_err(), "unknown override field must be rejected");

    // 5. Effective Config YAML round-trips cleanly.
    let cfg: Config = serde_json::from_value(after_reset["effectiveConfig"].clone()).unwrap();
    let dumped = dump_config(&cfg).expect("dump effective config");
    assert!(dumped.contains("max_sends: 12"));

    mgr.shutdown().await;
}
