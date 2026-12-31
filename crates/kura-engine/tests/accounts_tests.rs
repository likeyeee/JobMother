use async_trait::async_trait;
use kura_engine::{
    migrate_legacy_profile_dir, AccountBrowserFactory, AccountManager, AdapterFactory,
    ThrottledLlmProvider,
};
use kura_storage::lock::task_lock;
use kura_storage::Store;
use kura_types::{
    BrowserDriver, BrowserTabInfo, CaptureEvent, Config, ConversationData, InboxEntry, Job,
    KuraError, LlmConfig, LlmModelInfo, LlmProvider, LoginProbeSource, LoginState, MatchMode,
    MouseButton, PageHandle, Platform, PlatformAdapter, Rect, ResumeProfile, SendResult,
    SendStatus, SpotlightMode, TaskEvent,
};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::time::{sleep, Duration};

struct DummyPage {
    platform: Platform,
}

#[async_trait]
impl PageHandle for DummyPage {
    fn id(&self) -> &str { "p1" }
    fn platform(&self) -> Platform { self.platform }
    async fn url(&self) -> Result<String, KuraError> { Ok(self.platform.jobs_url().into()) }
    async fn title(&self) -> Result<String, KuraError> { Ok("jobs".into()) }
    async fn is_closed(&self) -> bool { false }
    async fn goto(&self, _: &str) -> Result<(), KuraError> { Ok(()) }
    async fn reload(&self) -> Result<(), KuraError> { Ok(()) }
    async fn go_back(&self) -> Result<(), KuraError> { Ok(()) }
    async fn go_forward(&self) -> Result<(), KuraError> { Ok(()) }
    async fn evaluate(&self, _: &str) -> Result<Value, KuraError> { Ok(Value::Null) }
    async fn evaluate_with_arg(&self, _: &str, _: Value) -> Result<Value, KuraError> { Ok(Value::Null) }
    async fn click(&self, _: f64, _: f64, _: MouseButton) -> Result<(), KuraError> { Ok(()) }
    async fn click_guarded(&self, _: &str, _: f64, _: f64) -> Result<(), KuraError> { Ok(()) }
    async fn hover(&self, _: f64, _: f64) -> Result<(), KuraError> { Ok(()) }
    async fn wheel(&self, _: f64, _: f64, _: f64, _: f64) -> Result<(), KuraError> { Ok(()) }
    async fn insert_text(&self, _: &str) -> Result<(), KuraError> { Ok(()) }
    async fn press_key(&self, _: &str, _: &[&str]) -> Result<(), KuraError> { Ok(()) }
    async fn screenshot(&self) -> Result<Vec<u8>, KuraError> { Ok(vec![]) }
    async fn show(&self) -> Result<(), KuraError> { Ok(()) }
    async fn close(&self) -> Result<(), KuraError> { Ok(()) }
    async fn set_viewport(&self, _: Rect) -> Result<(), KuraError> { Ok(()) }
    async fn set_zoom(&self, _: f64) -> Result<(), KuraError> { Ok(()) }
    async fn highlight(&self, _: SpotlightMode, _: Option<Rect>, _: Option<(f64, f64)>) -> Result<(), KuraError> { Ok(()) }
    async fn cookies(&self, _: &[String]) -> Result<Value, KuraError> { Ok(json!([])) }
    async fn reset_capture(&self, _: &str) -> Result<bool, KuraError> { Ok(true) }
    async fn read_capture(&self, _: &str, _: u64) -> Result<Vec<CaptureEvent>, KuraError> { Ok(vec![]) }
}

struct DummyBrowser;

#[async_trait]
impl BrowserDriver for DummyBrowser {
    async fn primary(&self, platform: Platform) -> Result<Arc<dyn PageHandle>, KuraError> {
        Ok(Arc::new(DummyPage { platform }))
    }
    async fn new_page(&self, platform: Platform) -> Result<Arc<dyn PageHandle>, KuraError> {
        Ok(Arc::new(DummyPage { platform }))
    }
    async fn active_page(&self) -> Option<Arc<dyn PageHandle>> { None }
    async fn set_viewport(&self, _: Rect) -> Result<(), KuraError> { Ok(()) }
    async fn list_tabs(&self) -> Result<Vec<BrowserTabInfo>, KuraError> { Ok(vec![]) }
    async fn highlight(&self, _: SpotlightMode, _: Option<Rect>, _: Option<(f64, f64)>) -> Result<(), KuraError> { Ok(()) }
    async fn im_read(&self, _: Platform, _: &str, _: Value) -> Result<Value, KuraError> { Ok(Value::Null) }
    async fn im_greet(&self, _: Platform, _: Value) -> Result<Value, KuraError> { Ok(Value::Null) }
    async fn im_reply(&self, _: Platform, _: Value) -> Result<Value, KuraError> { Ok(Value::Null) }
    async fn close_all(&self) -> Result<(), KuraError> { Ok(()) }
}

struct SlowBossAdapter {
    delay_ms: u64,
    jobs: Vec<Job>,
}

#[async_trait]
impl PlatformAdapter for SlowBossAdapter {
    fn platform(&self) -> Platform { Platform::Boss }
    async fn ensure_logged_in(&self, _: &dyn PageHandle, _: u32) -> Result<(), KuraError> {
        if self.delay_ms > 0 {
            sleep(Duration::from_millis(self.delay_ms)).await;
        }
        Ok(())
    }
    async fn search(&self, _: &dyn PageHandle, _: &Config, _: &str) -> Result<(), KuraError> { Ok(()) }
    async fn iter_jobs(&self, _: &dyn PageHandle, _: &Config, _: &str) -> Result<Vec<Job>, KuraError> {
        Ok(self.jobs.clone())
    }
    async fn inspect_job(&self, _: &dyn PageHandle, job: &Job, _: &Config) -> Result<Job, KuraError> {
        Ok(job.clone())
    }
    async fn preflight(&self, _: &dyn PageHandle, _: &Job, _: &Config) -> Result<(), KuraError> { Ok(()) }
    async fn greet(&self, _: &dyn PageHandle, _: &Job, msg: Option<&str>, _: &Config) -> Result<SendResult, KuraError> {
        Ok(SendResult::new(SendStatus::Sent, "已送达", msg.map(str::to_string)))
    }
    async fn verify_approved_job(&self, _: &dyn PageHandle, _: &Job, _: &Config) -> Result<(), KuraError> { Ok(()) }
    async fn delivery_receipt(&self, _: &dyn PageHandle, _: &Job, _: Option<&str>, _: &Config) -> Result<SendResult, KuraError> {
        Ok(SendResult::new(SendStatus::Sent, "确认", None))
    }
    async fn read_conversation(&self, _: &dyn PageHandle, _: &Job, _: &Config) -> Result<ConversationData, KuraError> {
        Ok(ConversationData::default())
    }
    async fn send_custom(&self, _: &dyn PageHandle, _: &Job, text: &str, _: &Config) -> Result<SendResult, KuraError> {
        Ok(SendResult::new(SendStatus::Sent, "ok", Some(text.to_string())))
    }
    async fn inbox_scan(&self, _: &dyn PageHandle, _: &Config, _: usize) -> Result<Vec<InboxEntry>, KuraError> {
        Ok(vec![])
    }
    async fn diagnostics(&self, _: &dyn PageHandle) -> Result<Value, KuraError> { Ok(json!({ "ok": true })) }
    async fn cleanup(&self, _: &dyn PageHandle) -> Result<(), KuraError> { Ok(()) }
}

struct TrackingLlm {
    active: AtomicUsize,
    peak: AtomicUsize,
    cancelled: Mutex<Vec<String>>,
    delay_ms: u64,
}

#[async_trait]
impl LlmProvider for TrackingLlm {
    async fn test_models(&self, _: &LlmConfig, _: &str) -> Result<Vec<LlmModelInfo>, KuraError> {
        let cur = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(cur, Ordering::SeqCst);
        sleep(Duration::from_millis(self.delay_ms)).await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        Ok(vec![])
    }
    async fn analyze_resume(&self, _: &LlmConfig, _: &str, _: &str) -> Result<ResumeProfile, KuraError> {
        Ok(ResumeProfile::default())
    }
    async fn generate_greeting(&self, _: &LlmConfig, _: Value, _: &str) -> Result<Value, KuraError> {
        Ok(json!({ "message": "hi" }))
    }
    async fn classify_job(&self, _: &LlmConfig, _: Value, _: &str) -> Result<Value, KuraError> {
        Ok(json!({}))
    }
    async fn generate_reply(&self, _: &LlmConfig, _: Value, _: &str) -> Result<Value, KuraError> {
        Ok(json!({ "message": "ok" }))
    }
    fn cancel(&self, request_id: &str) {
        self.cancelled.lock().unwrap().push(request_id.to_string());
    }
}

fn temp_dir(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "kura_accounts_test_{label}_{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn make_boss_job(id: &str, title: &str) -> Job {
    let mut job = Job::new(
        id,
        title,
        "示例公司",
        format!("https://www.zhipin.com/job_detail/{id}.html"),
    );
    job.platform = Platform::Boss;
    job.salary = "15-25K".into();
    job.location = "上海".into();
    job.description = "负责 Rust 异步后端开发".into();
    job
}

#[tokio::test]
async fn legacy_single_account_migrates_losslessly_and_respects_active_lock() {
    let dir = temp_dir("legacy_migrate");
    // Seed legacy desktop.yaml, history.db, resume.json, and profiles/boss
    let mut cfg = Config::default();
    cfg.search.city = "杭州".into();
    cfg.run.max_sends = 17;
    std::fs::write(dir.join("desktop.yaml"), kura_types::dump_config(&cfg).unwrap()).unwrap();
    let legacy_store = Store::open(&dir).unwrap();
    let job = make_boss_job("legacy1", "Rust 工程师");
    legacy_store.upsert_job(&job).unwrap();
    legacy_store.start_run("r_old", "send").unwrap();
    legacy_store.reserve(&job, "r_old", "hi", None, None).unwrap();
    legacy_store.settle_delivery("legacy1", "sent", "ok", Some("hi")).unwrap();
    drop(legacy_store);
    std::fs::write(dir.join("resume.json"), r#"{"source_name":"cv.txt","text":"Rust dev","imported_at":"2026-12-25T00:00:00Z"}"#).unwrap();
    std::fs::create_dir_all(dir.join("profiles/boss")).unwrap();
    std::fs::write(dir.join("profiles/boss/cookie.txt"), "keepme").unwrap();

    // Migration must refuse while legacy worker.lock is active.
    {
        let _held = task_lock(&dir).unwrap();
        assert!(AccountManager::open(&dir, None, None, None).is_err());
    }

    // Once released, automatic migration succeeds losslessly.
    let mgr = AccountManager::open(&dir, None, None, None).unwrap();
    assert!(mgr.registry().migrated_from_legacy);
    assert_eq!(mgr.registry().accounts.len(), 1);
    assert_eq!(mgr.registry().accounts[0].id, "default");
    assert!(dir.join("global-preset.yaml").exists());
    assert!(dir.join("accounts/default/config.yaml").exists());
    assert!(dir.join("accounts/default/resume.json").exists());
    assert!(!dir.join("desktop.yaml").exists());

    // Profile directory migration helper moves profiles/boss -> accounts/default/profile/
    assert!(migrate_legacy_profile_dir(&dir, Platform::Boss).unwrap());
    assert_eq!(
        std::fs::read_to_string(dir.join("accounts/default/profile/cookie.txt")).unwrap(),
        "keepme"
    );

    let default_svc = mgr.account_service("default").unwrap();
    assert_eq!(default_svc.config().search.city, "杭州");
    assert_eq!(default_svc.config().run.max_sends, 17);
    assert_eq!(
        default_svc.store().blocked("legacy1").unwrap().as_deref(),
        Some("sent")
    );
    mgr.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn sparse_overrides_reset_keys_and_deny_unknown_fields() {
    let dir = temp_dir("overrides");
    let mgr = AccountManager::open(&dir, None, None, None).unwrap();
    mgr.account_create(json!({ "platform": "boss", "alias": "主号", "id": "boss-1" }))
        .unwrap();

    // Save sparse override
    let res = mgr
        .account_save_config(json!({
            "accountId": "boss-1",
            "overrides": { "search": { "city": "上海" }, "run": { "max_sends": 25 } }
        }))
        .await
        .unwrap();
    assert_eq!(res["effectiveConfig"]["search"]["city"], "上海");
    assert_eq!(res["effectiveConfig"]["run"]["max_sends"], 25);
    assert_eq!(
        res["overrideKeys"],
        json!(["run.max_sends", "search.city"])
    );

    // Unknown field must be rejected by #[serde(deny_unknown_fields)]
    assert!(mgr
        .account_save_config(json!({
            "accountId": "boss-1",
            "overrides": { "bogus_field": true }
        }))
        .await
        .is_err());

    // Saving global preset updates un-overridden fields and keeps overridden ones
    let mut preset = mgr.global_preset();
    preset.search.city = "北京".into();
    preset.run.max_errors = 7;
    mgr.global_preset_save(serde_json::to_value(preset).unwrap())
        .unwrap();
    let svc = mgr.account_service("boss-1").unwrap();
    assert_eq!(svc.config().search.city, "上海"); // still overridden
    assert_eq!(svc.config().run.max_errors, 7); // inherited new preset

    // Resetting search.city reverts back to global preset ("北京")
    let res2 = mgr
        .account_save_config(json!({
            "accountId": "boss-1",
            "resetKeys": ["search.city"]
        }))
        .await
        .unwrap();
    assert_eq!(res2["effectiveConfig"]["search"]["city"], "北京");
    assert_eq!(res2["overrideKeys"], json!(["run.max_sends"]));

    mgr.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn concurrent_accounts_isolate_same_job_id_and_aggregate_queries() {
    let dir = temp_dir("concurrent");
    let shared_job = make_boss_job("same_job_1", "Rust 工程师");
    let browser_factory: AccountBrowserFactory =
        Arc::new(|_, _| Some(Arc::new(DummyBrowser)));
    let adapter_jobs = shared_job.clone();
    let adapters: AdapterFactory = Arc::new(move |_| {
        Some(Arc::new(SlowBossAdapter {
            delay_ms: 0,
            jobs: vec![adapter_jobs.clone()],
        }))
    });

    let mgr = AccountManager::open(&dir, Some(browser_factory), Some(adapters), None).unwrap();
    let mut rx = mgr.subscribe();
    mgr.account_create(json!({ "platform": "boss", "alias": "一号", "id": "boss-a" }))
        .unwrap();
    mgr.account_create(json!({ "platform": "boss", "alias": "二号", "id": "boss-b" }))
        .unwrap();

    // Set broad mode so no AI key is needed.
    let mut preset = mgr.global_preset();
    preset.match_config.mode = MatchMode::Broad;
    preset.run.action_delay = (0.0, 0.0);
    preset.run.job_delay = (0.0, 0.0);
    preset.run.cooldown_seconds = (0.0, 0.0);
    mgr.global_preset_save(serde_json::to_value(preset).unwrap())
        .unwrap();

    let batch = mgr
        .batch_control(json!({
            "accountIds": ["boss-a", "boss-b"],
            "action": "start",
            "mode": "send"
        }))
        .await
        .unwrap();
    assert_eq!(batch.len(), 2);
    assert!(batch.iter().all(|b| b.ok));

    // Wait for both accounts to complete.
    for _ in 0..100 {
        if mgr.running_count() == 0 {
            break;
        }
        sleep(Duration::from_millis(30)).await;
    }

    // Both accounts independently delivered the exact same job ID with zero collision.
    assert_eq!(
        mgr.account_service("boss-a")
            .unwrap()
            .store()
            .blocked("same_job_1")
            .unwrap()
            .as_deref(),
        Some("sent")
    );
    assert_eq!(
        mgr.account_service("boss-b")
            .unwrap()
            .store()
            .blocked("same_job_1")
            .unwrap()
            .as_deref(),
        Some("sent")
    );

    let all_del = mgr.all_deliveries(json!({ "limit": 10 })).unwrap();
    assert_eq!(all_del["total"], 2);
    let all_logs = mgr.all_logs(json!({ "limit": 50 })).unwrap();
    assert!(all_logs["total"].as_u64().unwrap() >= 2);

    // Event stream carries account_id tags for both accounts.
    let mut seen_a = false;
    let mut seen_b = false;
    while let Ok(ev) = rx.try_recv() {
        if ev.account_id == "boss-a" && matches!(ev.event, TaskEvent::RunFinished { .. }) {
            seen_a = true;
        }
        if ev.account_id == "boss-b" && matches!(ev.event, TaskEvent::RunFinished { .. }) {
            seen_b = true;
        }
    }
    assert!(seen_a && seen_b, "expected RunFinished events for both accounts");

    // Account removal cleans up registry + folder.
    mgr.account_remove("boss-b").await.unwrap();
    assert_eq!(mgr.registry().accounts.len(), 1);
    assert!(!mgr.account_dir("boss-b").exists());

    mgr.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn max_concurrent_runs_cap_is_enforced_in_batch_start() {
    let dir = temp_dir("cap");
    let browser_factory: AccountBrowserFactory =
        Arc::new(|_, _| Some(Arc::new(DummyBrowser)));
    let adapters: AdapterFactory = Arc::new(|_| {
        Some(Arc::new(SlowBossAdapter {
            delay_ms: 400,
            jobs: vec![],
        }))
    });

    let mgr = AccountManager::open(&dir, Some(browser_factory), Some(adapters), None).unwrap();
    mgr.global_settings_save(json!({ "maxConcurrentRuns": 2, "softConcurrentWarning": 1 }))
        .unwrap();
    let mut preset = mgr.global_preset();
    preset.match_config.mode = MatchMode::Broad;
    mgr.global_preset_save(serde_json::to_value(preset).unwrap())
        .unwrap();

    for i in 1..=3 {
        mgr.account_create(json!({
            "platform": "boss",
            "alias": format!("账号{i}"),
            "id": format!("acct-{i}")
        }))
        .unwrap();
    }

    let results = mgr
        .batch_control(json!({
            "accountIds": ["acct-1", "acct-2", "acct-3"],
            "action": "start",
            "mode": "preview"
        }))
        .await
        .unwrap();
    let ok_count = results.iter().filter(|r| r.ok).count();
    let err_count = results.iter().filter(|r| !r.ok).count();
    assert_eq!(ok_count, 2);
    assert_eq!(err_count, 1);

    mgr.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn throttled_llm_provider_caps_concurrency_and_namespaces_cancel() {
    let inner = Arc::new(TrackingLlm {
        active: AtomicUsize::new(0),
        peak: AtomicUsize::new(0),
        cancelled: Mutex::new(vec![]),
        delay_ms: 60,
    });
    let throttled = ThrottledLlmProvider::new(inner.clone(), 2);
    let llm_a = throttled.for_account("boss-a");
    let llm_b = throttled.for_account("boss-b");

    let cfg = LlmConfig::default();
    let mut set = tokio::task::JoinSet::new();
    for i in 0..6 {
        let p = if i % 2 == 0 { llm_a.clone() } else { llm_b.clone() };
        let c = cfg.clone();
        set.spawn(async move {
            p.test_models(&c, &format!("req-{i}")).await.unwrap();
        });
    }
    while set.join_next().await.is_some() {}
    assert!(inner.peak.load(Ordering::SeqCst) <= 2);

    llm_a.cancel("r1");
    llm_b.cancel("r1");
    let cancelled = inner.cancelled.lock().unwrap().clone();
    assert_eq!(cancelled, vec!["boss-a:r1", "boss-b:r1"]);
}

#[test]
fn open_from_plain_os_thread_with_migrated_legacy_account_never_panics() {
    let dir = temp_dir("plain_thread");
    let cfg = Config::default();
    std::fs::write(
        dir.join("desktop.yaml"),
        kura_types::dump_config(&cfg).unwrap(),
    )
    .unwrap();
    let legacy_store = Store::open(&dir).unwrap();
    legacy_store.start_run("r1", "preview").unwrap();
    drop(legacy_store);

    // Exact Tauri setup() condition: plain OS thread with NO Tokio runtime entered!
    let dir_clone = dir.clone();
    let mgr = std::thread::spawn(move || {
        let mgr = AccountManager::open(&dir_clone, None, None, None).unwrap();
        let list = mgr.accounts_list();
        assert_eq!(list["accounts"].as_array().unwrap().len(), 1);
        assert_eq!(list["accounts"][0]["id"], "default");
        mgr
    })
    .join()
    .expect("AccountManager::open must never panic outside a Tokio runtime");

    // Attaching a runtime later starts event forwarders cleanly.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut rx = mgr.subscribe();
        let svc = mgr.account_service("default").unwrap();
        svc.event_hub().config_saved(Platform::Boss);
        let ev = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("expected forwarded event")
            .unwrap();
        assert_eq!(ev.account_id, "default");
        assert!(matches!(ev.event, TaskEvent::ConfigSaved { .. }));
        mgr.shutdown().await;
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn login_state_persists_durable_transitions_across_restart_and_ignores_transient_unknown() {
    let dir = std::env::temp_dir().join(format!("kura-login-persist-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    let id = {
        let mgr = AccountManager::open(&dir, None, None, None).unwrap();
        let created = mgr
            .account_create(json!({ "platform": "boss", "alias": "BOSS主号" }))
            .unwrap();
        let id = created["id"].as_str().unwrap().to_string();
        assert_eq!(created["loginState"], "signed-out");

        // Confirming login updates snapshot and persists to accounts.json.
        let tr = mgr
            .set_account_login_state(&id, LoginState::Authenticated, LoginProbeSource::PageProbe)
            .unwrap();
        assert_eq!(tr.next, LoginState::Authenticated);
        assert!(tr.changed && tr.should_persist);
        assert_eq!(mgr.accounts_list()["accounts"][0]["loginState"], "authenticated");

        // Transient Unknown probe during SPA load MUST NOT downgrade Authenticated.
        let tr_unk = mgr
            .set_account_login_state(&id, LoginState::Unknown, LoginProbeSource::PageProbe)
            .unwrap();
        assert_eq!(tr_unk.next, LoginState::Authenticated);
        assert!(!tr_unk.changed && !tr_unk.should_persist);

        // Transient Verification updates live state in-memory without overwriting persisted Authenticated.
        let tr_ver = mgr
            .set_account_login_state(&id, LoginState::Verification, LoginProbeSource::PageProbe)
            .unwrap();
        assert_eq!(tr_ver.next, LoginState::Verification);
        assert!(tr_ver.changed && !tr_ver.should_persist);
        assert_eq!(mgr.accounts_list()["accounts"][0]["loginState"], "verification");

        mgr.shutdown().await;
        id
    };

    // Reopen AccountManager (simulating app restart): durable Authenticated survives!
    {
        let mgr2 = AccountManager::open(&dir, None, None, None).unwrap();
        assert_eq!(mgr2.accounts_list()["accounts"][0]["loginState"], "authenticated");

        // Explicit SignedOut on manual check persists across next restart.
        let tr_out = mgr2
            .set_account_login_state(&id, LoginState::SignedOut, LoginProbeSource::ManualCheck)
            .unwrap();
        assert!(tr_out.changed && tr_out.should_persist);
        mgr2.shutdown().await;
    }

    {
        let mgr3 = AccountManager::open(&dir, None, None, None).unwrap();
        assert_eq!(mgr3.accounts_list()["accounts"][0]["loginState"], "signed-out");
        mgr3.shutdown().await;
    }

    let _ = std::fs::remove_dir_all(&dir);
}
