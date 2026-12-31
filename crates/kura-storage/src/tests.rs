use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Barrier};
use std::thread;

use rusqlite::Connection;
use serde_json::{json, Map, Value};
use uuid::Uuid;

use kura_types::{Config, Job, Platform, ResumeProfile};

use crate::{
    export_rows, filter_rows_parallel, is_active, python_canonical_json, sanitize_csv_cell,
    scan_key, scan_state, ExportError, LockError, RowFilter, RunPatch, Store, TaskLock,
    EXPECTED_INDEXES, EXPECTED_TABLES, EXPECTED_TRIGGERS, SCHEMA_VERSION, UTF8_BOM,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("kura-storage-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn log_filters_apply_before_the_page_limit() {
    let dir = TempDir::new("filtered-events");
    let store = Store::open(dir.path()).unwrap();
    let first = store
        .record_event(None, "WARNING", "old_warning", "请检查搜索结果", None)
        .unwrap();
    for i in 0..252 {
        store
            .record_event(None, "INFO", "progress", &format!("进度 {i}"), None)
            .unwrap();
    }
    let latest = store
        .record_event(None, "WARN", "latest_warning", "已停止", None)
        .unwrap();
    let warnings = store.filtered_events(Some("warn"), None, "", 250).unwrap();
    assert_eq!(
        warnings.iter().map(|row| row.id).collect::<Vec<_>>(),
        [latest, first]
    );
    let earlier = store
        .filtered_events(Some("WARNING"), None, "OLD_WARNING", 1)
        .unwrap();
    assert_eq!(earlier[0].id, first);
    assert_eq!(
        store.filtered_events(None, None, "搜索结果", 1).unwrap()[0].id,
        first
    );
    assert!(store
        .filtered_events(Some("info"), None, "搜索结果", 250)
        .unwrap()
        .is_empty());
    assert_eq!(
        store.filtered_events(None, None, "", 250).unwrap().len(),
        250
    );
}

fn sample_job(id: &str, platform: Platform) -> Job {
    let mut job = Job::new(
        id,
        "Rust 后端工程师",
        "示例科技有限公司",
        format!("https://www.zhipin.com/job_detail/{id}.html"),
    );
    job.platform = platform;
    job.location = "北京".into();
    job.salary = "20-35K".into();
    job.description = "负责核心系统研发".into();
    job
}

#[test]
fn schema_has_exact_tables_indexes_triggers_and_pragmas() {
    let temp = TempDir::new("schema");
    let store = Store::open(temp.path()).expect("open store");
    drop(store);

    let conn = Connection::open(temp.path().join("history.db")).expect("open sqlite");
    let version: i32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);

    let journal: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(journal.to_lowercase(), "wal");

    let tables: HashSet<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    for expected in EXPECTED_TABLES {
        assert!(tables.contains(*expected), "missing table: {expected}");
    }
    assert_eq!(tables.len(), EXPECTED_TABLES.len());

    let indexes: HashSet<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='index' AND sql IS NOT NULL")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    for expected in EXPECTED_INDEXES {
        assert!(indexes.contains(*expected), "missing index: {expected}");
    }
    assert_eq!(indexes.len(), EXPECTED_INDEXES.len());

    let triggers: HashSet<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='trigger'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    for expected in EXPECTED_TRIGGERS {
        assert!(triggers.contains(*expected), "missing trigger: {expected}");
    }
    assert_eq!(triggers.len(), EXPECTED_TRIGGERS.len());
}

#[test]
fn migrates_legacy_pre_v13_database() {
    let temp = TempDir::new("migrate");
    let db_path = temp.path().join("history.db");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE runs (
              run_id TEXT PRIMARY KEY, status TEXT NOT NULL, mode TEXT NOT NULL,
              pid INTEGER, started_at TEXT NOT NULL, updated_at TEXT NOT NULL,
              control TEXT NOT NULL DEFAULT 'run', scanned INTEGER NOT NULL DEFAULT 0,
              matched INTEGER NOT NULL DEFAULT 0, sent INTEGER NOT NULL DEFAULT 0,
              skipped INTEGER NOT NULL DEFAULT 0, errors INTEGER NOT NULL DEFAULT 0,
              note TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE run_diagnostics (
              run_id TEXT PRIMARY KEY REFERENCES runs(run_id), app_version TEXT NOT NULL,
              config_json TEXT NOT NULL
            );
            INSERT INTO runs(run_id,status,mode,started_at,updated_at)
              VALUES('legacy-run','completed','send','2026-01-01T00:00:00+08:00','2026-01-01T00:00:00+08:00');
            INSERT INTO run_diagnostics VALUES('legacy-run','0.10.0','{"platform":"liepin"}');
            PRAGMA user_version = 10;
            "#,
        )
        .unwrap();
    }

    let store = Store::open(temp.path()).expect("migrate legacy db");
    let run = store.run("legacy-run").unwrap().expect("legacy run exists");
    assert_eq!(run.platform, "liepin");
    assert_eq!(run.target, 0);
    assert_eq!(run.attempts, 0);
    assert_eq!(run.job_details_version, 0);
    assert_eq!(run.scan_id, "");

    let conn = Connection::open(&db_path).unwrap();
    let version: i32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 13);
    let reply_cols: HashSet<String> = conn
        .prepare("PRAGMA table_info(replies)")
        .unwrap()
        .query_map([], |r| r.get(1))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(reply_cols.contains("source") && reply_cols.contains("usage"));
    let greeting_cols: HashSet<String> = conn
        .prepare("PRAGMA table_info(greetings)")
        .unwrap()
        .query_map([], |r| r.get(1))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(greeting_cols.contains("evidence_json"));
}

#[test]
fn atomic_reserve_prevents_double_spend_across_threads() {
    let temp = TempDir::new("reserve");
    let store = Store::open(temp.path()).unwrap();
    let job = sample_job("job-race-1", Platform::Boss);
    store.upsert_job(&job).unwrap();
    store.start_run("run-1", "send").unwrap();
    drop(store);

    let threads = 8;
    let barrier = Arc::new(Barrier::new(threads));
    let mut handles = Vec::new();
    for idx in 0..threads {
        let dir = temp.path().to_path_buf();
        let barrier = Arc::clone(&barrier);
        let job = job.clone();
        handles.push(thread::spawn(move || {
            let local_store = Store::open(&dir).unwrap();
            barrier.wait();
            local_store.reserve(&job, "run-1", &format!("hello-{idx}"), Some(5), None)
        }));
    }

    let mut wins = 0;
    let mut blocked = 0;
    for handle in handles {
        match handle.join().unwrap().unwrap() {
            None => wins += 1,
            Some(reason) => {
                assert!(reason.contains("sending"), "unexpected block reason: {reason}");
                blocked += 1;
            }
        }
    }
    assert_eq!(wins, 1);
    assert_eq!(blocked, threads - 1);

    let store = Store::open(temp.path()).unwrap();
    assert_eq!(store.attempts_today().unwrap(), 1);
    assert_eq!(store.blocked(&job.job_id).unwrap().as_deref(), Some("sending"));

    // Daily limit prevents reserving another job.
    let job2 = sample_job("job-race-2", Platform::Boss);
    store.upsert_job(&job2).unwrap();
    let limited = store.reserve(&job2, "run-1", "hi", Some(1), None).unwrap();
    assert_eq!(limited.as_deref(), Some("今日发送上限"));

    // Resolving as not_sent re-allows reservation.
    store.resolve_delivery(&job.job_id, "not_sent", "网页未找到会话").unwrap();
    assert_eq!(store.blocked(&job.job_id).unwrap(), None);
    assert_eq!(store.reserve(&job, "run-1", "retry-msg", Some(5), None).unwrap(), None);
}

#[test]
fn zhaopin_inbox_membership_does_not_authorize_an_unconfirmed_job() {
    let store = Store::open_in_memory().unwrap();
    let mut job = sample_job("zhaopin:existing", Platform::Zhaopin);
    job.extra
        .insert("originalGreetingDigest".into(), json!("not a receipt"));
    store.mark_reply_contact(&job).unwrap();
    assert!(store.reply_job(&job.job_id).is_err());
    assert!(store.reply_contacts(Some("zhaopin")).unwrap().is_empty());
    assert!(store
        .get_job(&job.job_id)
        .unwrap()
        .unwrap()
        .extra
        .get("originalGreetingDigest")
        .is_none());
}

#[test]
fn independent_reply_reservation_is_counted_once_and_uses_no_delivery_quota() {
    let store = Store::open_in_memory().unwrap();
    let job = sample_job("r-only", Platform::Boss);
    store.upsert_job(&job).unwrap();
    store.start_run("check", "reply_auto").unwrap();
    let ctx = json!({"fingerprint":"turn","replyKey":"","messages":[]});
    store
        .save_reply("q1", &job.job_id, &ctx, "model", "draft", "auto", None)
        .unwrap();
    assert!(store
        .reserve_reply("q1", "check", "draft", Some(0))
        .is_err());
    assert_eq!(store.run("check").unwrap().unwrap().attempts, 0);
    store
        .reserve_reply_with_quota("q1", "check", "draft", Some(0), true)
        .unwrap();
    assert!(store
        .reserve_reply_with_quota("q1", "check", "draft", None, true)
        .is_err());
    assert_eq!(store.attempts_today().unwrap(), 0);
    assert_eq!(store.run("check").unwrap().unwrap().attempts, 1);
    store.recover().unwrap();
    assert!(store.check_reply_pending(&job.job_id).is_err());
    assert_eq!(store.reply("q1").unwrap()["status"], "unknown");
}

#[test]
fn fallback_key_and_confirmed_state_cannot_be_overwritten_by_later_scans() {
    let store = Store::open_in_memory().unwrap();
    let job = sample_job("check-fp", Platform::Boss);
    store.upsert_job(&job).unwrap();
    let turn = json!({"fingerprint":"fp","replyKey":""});
    store
        .record_auto_check(&job.job_id, &turn, "sent", "receipt")
        .unwrap();
    store
        .record_auto_check(&job.job_id, &turn, "skipped", "later scan")
        .unwrap();
    let record = store.auto_reply_check(&job.job_id, "fp").unwrap().unwrap();
    assert_eq!(record["status"], "sent");
    assert_eq!(record["note"], "receipt");
    assert!(store.auto_reply_check(&job.job_id, "").unwrap().is_none());
}

#[test]
fn crash_recovery_marks_inflight_sending_as_unknown() {
    let store = Store::open_in_memory().unwrap();
    let job = sample_job("recover-1", Platform::Boss);
    store.upsert_job(&job).unwrap();
    store.start_run("r-crash", "send").unwrap();
    store.track_job("r-crash", &job, true, false).unwrap();
    assert_eq!(store.reserve(&job, "r-crash", "你好", None, None).unwrap(), None);

    let ctx = json!({
        "fingerprint": "fp-1",
        "replyKey": "rk-1",
        "messages": [{"role": "user", "content": "在吗"}],
    });
    store
        .save_reply("rep-1", &job.job_id, &ctx, "gpt-4o-mini", "在的", "manual", None)
        .unwrap();
    store.reserve_reply("rep-1", "r-crash", "在的", None).unwrap();
    store.record_auto_check(&job.job_id, &ctx, "generating", "生成中").unwrap();

    let cfg = Config::default();
    store
        .record_greeting(
            "g-gen",
            "r-crash",
            &job,
            "send",
            "rev1",
            "resume.pdf",
            &ResumeProfile::default(),
            &cfg,
            "hash-gen",
        )
        .unwrap();

    let job2 = sample_job("recover-2", Platform::Boss);
    store
        .record_greeting(
            "g-ready",
            "r-crash",
            &job2,
            "send",
            "rev1",
            "resume.pdf",
            &ResumeProfile::default(),
            &cfg,
            "hash-ready",
        )
        .unwrap();
    store
        .finish_greeting("g-ready", "generated", "你好呀", None, "", "", None)
        .unwrap();

    store.recover().unwrap();

    assert_eq!(store.blocked(&job.job_id).unwrap().as_deref(), Some("unknown"));
    assert_eq!(
        store.reply("rep-1").unwrap().get("status").and_then(Value::as_str),
        Some("unknown")
    );
    assert_eq!(
        store
            .auto_reply_check(&job.job_id, "rk-1")
            .unwrap()
            .and_then(|v| v.get("status").and_then(Value::as_str).map(str::to_string)),
        Some("failed".into())
    );
    assert_eq!(store.greeting("g-gen").unwrap().status, "stopped");
    assert_eq!(store.greeting("g-ready").unwrap().delivery_status, "not_sent");
    assert_eq!(store.run("r-crash").unwrap().unwrap().status, "interrupted");
}

#[test]
fn greeting_triggers_sync_insert_and_update() {
    let store = Store::open_in_memory().unwrap();
    let job = sample_job("trig-1", Platform::Boss);
    let cfg = Config::default();
    store.start_run("r-trig", "send").unwrap();
    store
        .record_greeting(
            "g-1",
            "r-trig",
            &job,
            "send",
            "rev",
            "cv.pdf",
            &ResumeProfile::default(),
            &cfg,
            "in-hash",
        )
        .unwrap();
    store
        .finish_greeting("g-1", "generated", "您好，很期待交流", None, "", "", None)
        .unwrap();

    // INSERT trigger syncs 'sending'
    assert_eq!(
        store
            .reserve(&job, "r-trig", "您好，很期待交流", None, Some("您好，很期待交流"))
            .unwrap(),
        None
    );
    assert_eq!(store.greeting("g-1").unwrap().delivery_status, "sending");
    assert_eq!(
        store.expected_delivery_message(&job.job_id).unwrap().as_deref(),
        Some("您好，很期待交流")
    );

    // UPDATE trigger syncs 'sent' and note
    store.settle_delivery(&job.job_id, "sent", "已送达回执", None).unwrap();
    let g = store.greeting("g-1").unwrap();
    assert_eq!(g.delivery_status, "sent");
    assert_eq!(g.delivery_note, "已送达回执");
}

#[test]
fn cached_match_ttl_and_business_resolution() {
    let temp = TempDir::new("ttl");
    let store = Store::open(temp.path()).unwrap();
    let job = sample_job("biz-1", Platform::Boss);
    store.upsert_job(&job).unwrap();
    store.start_run("r-match", "preview").unwrap();

    let review = json!({
        "stage": "ai",
        "decision": "matched",
        "matched_role": "后端",
        "reason": "职责符合",
        "evidence": ["负责核心系统研发"],
        "business": {"decision": "uncertain", "reason": "业务不明"},
        "business_requirements": {"include_any": ["AI"]},
    });
    store.record_match("r-match", &job, &review, "h-fresh").unwrap();
    assert!(store.cached_match("h-fresh").unwrap().is_some());

    // Backdate row past 3-day TTL
    {
        let conn = Connection::open(temp.path().join("history.db")).unwrap();
        conn.execute(
            "UPDATE job_matches SET time='2020-01-01T00:00:00+08:00' WHERE input_hash='h-fresh'",
            [],
        )
        .unwrap();
    }
    assert!(store.cached_match("h-fresh").unwrap().is_none());

    let page = store.diagnostics_matches("r-match", 0, 10, true).unwrap();
    assert_eq!(page.items.len(), 1);
    let match_id = page.items[0]["id"].as_i64().unwrap();
    let res = store.resolve_business("r-match", match_id, "approved").unwrap();
    assert_eq!(res.unwrap().decision, "approved");

    // Once resolved, pending filter excludes it.
    let pending = store.diagnostics_matches("r-match", 0, 10, true).unwrap();
    assert!(pending.items.is_empty());

    // Clearing restores pending status.
    assert!(store.resolve_business("r-match", match_id, "clear").unwrap().is_none());
    let pending_again = store.diagnostics_matches("r-match", 0, 10, true).unwrap();
    assert_eq!(pending_again.items.len(), 1);
}

#[test]
fn upsert_job_preserves_platform_routing_metadata() {
    let store = Store::open_in_memory().unwrap();

    let mut liepin = sample_job("liepin:123", Platform::Liepin);
    liepin.reply_contact_id = "c-99".into();
    store.upsert_job(&liepin).unwrap();
    let mut liepin_refresh = sample_job("liepin:123", Platform::Liepin);
    liepin_refresh.reply_contact_id = String::new();
    store.upsert_job(&liepin_refresh).unwrap();
    assert_eq!(store.get_job("liepin:123").unwrap().unwrap().reply_contact_id, "c-99");

    let mut j51 = sample_job("job51:456", Platform::Job51);
    j51.extra.insert("hrUid".into(), json!("u1"));
    j51.extra.insert("hrImId".into(), json!("im1"));
    store.upsert_job(&j51).unwrap();
    let mut j51_same_hr = sample_job("job51:456", Platform::Job51);
    j51_same_hr.extra.insert("hrUid".into(), json!("u1"));
    store.upsert_job(&j51_same_hr).unwrap();
    assert_eq!(
        store.get_job("job51:456").unwrap().unwrap().extra.get("hrImId"),
        Some(&json!("im1"))
    );
    let mut j51_new_hr = sample_job("job51:456", Platform::Job51);
    j51_new_hr.extra.insert("hrUid".into(), json!("u2"));
    store.upsert_job(&j51_new_hr).unwrap();
    assert_eq!(
        store.get_job("job51:456").unwrap().unwrap().extra.get("hrImId"),
        None
    );

    let mut yp = sample_job("yupao:789", Platform::Yupao);
    yp.extra.insert("conversationId".into(), json!("conv1"));
    yp.extra.insert("imPeer".into(), json!("peer1"));
    store.upsert_job(&yp).unwrap();
    let yp_refresh = sample_job("yupao:789", Platform::Yupao);
    store.upsert_job(&yp_refresh).unwrap();
    let saved_yp = store.get_job("yupao:789").unwrap().unwrap();
    assert_eq!(saved_yp.extra.get("conversationId"), Some(&json!("conv1")));
    assert_eq!(saved_yp.extra.get("imPeer"), Some(&json!("peer1")));
}

#[test]
fn scan_key_canonical_json_and_cumulative_scan_flow() {
    let mut cfg = Config::default();
    cfg.search.keywords = vec!["Rust".into()];
    cfg.search.city = "北京".into();
    cfg.search.filters = BTreeMap::from([("学历要求".into(), "本科".into())]);

    let key1 = scan_key(&cfg);
    // Changing batch size / message / legacy_title_reviewed must NOT change scan_key
    cfg.run.max_sends = 99;
    cfg.message.template = "不同模板".into();
    cfg.match_config.legacy_title_reviewed = true;
    assert_eq!(key1, scan_key(&cfg));

    // Changing city changes scan_key
    cfg.search.city = "上海".into();
    assert_ne!(key1, scan_key(&cfg));

    // Verify canonical JSON uses Python separators (", ", ": ") and sorted keys
    let val = json!({"b": 1, "a": ["中", "文"]});
    assert_eq!(
        python_canonical_json(&val),
        r#"{"a": ["中", "文"], "b": 1}"#
    );

    // Cumulative scan workflow
    let store = Store::open_in_memory().unwrap();
    let scan_id = store.open_scan(&cfg, false).unwrap();
    store.start_run("r-scan", "preview").unwrap();
    store
        .update_run(
            "r-scan",
            &RunPatch {
                scan_id: Some(scan_id.clone()),
                platform: Some("boss".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let job = sample_job("s-1", Platform::Boss);
    store.upsert_job(&job).unwrap();
    store.track_job("r-scan", &job, true, false).unwrap();

    let progress = store.scan_progress(&scan_id).unwrap();
    assert_eq!(progress.scanned, 1);
    assert_eq!(progress.matched, 1);
    assert_eq!(progress.ready, 1);
    assert_eq!(store.scan_pending(&scan_id, false).unwrap().len(), 0);
    assert_eq!(store.scan_pending(&scan_id, true).unwrap().len(), 1);

    let page = store.scan_jobs_page(&scan_id, "matched", 0, 10).unwrap();
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(scan_state(false, "", "role_review_failed", true, false, "send"), "retry");
    assert_eq!(scan_state(false, "", "title_mismatch", true, false, "send"), "done");
}

#[test]
fn diagnostics_allowlist_and_scheduled_batches_crud() {
    let store = Store::open_in_memory().unwrap();
    let mut cfg = Config::default();
    cfg.llm.base_url = Some("https://secret.example.com/v1".into());
    cfg.llm.api_key_env = Some("MY_SECRET_KEY".into());
    cfg.llm.system_prompt = "PRIVATE_PERSONA".into();

    store.start_run("r-diag", "preview").unwrap();
    store.save_run_config("r-diag", &cfg, "0.1.0").unwrap();
    let exported = store.export_diagnostics("r-diag", "0.1.0").unwrap();
    let dumped = serde_json::to_string(&exported).unwrap();
    assert!(!dumped.contains("secret.example.com"));
    assert!(!dumped.contains("MY_SECRET_KEY"));
    assert!(!dumped.contains("PRIVATE_PERSONA"));

    let batch_json = json!({"id": "b1", "start": "09:00", "end": "10:00", "platform": "boss", "quantity": 10, "rest_minutes": 15});
    let claimed = store
        .scheduled_batch_claim("2026-12-25", "b1", &batch_json, Some("r-diag"), None)
        .unwrap()
        .expect("first claim wins");
    assert_eq!(claimed.status, "running");
    assert!(
        store
            .scheduled_batch_claim("2026-12-25", "b1", &batch_json, Some("r-other"), None)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store.scheduled_batches_for_day("2026-12-25").unwrap(),
        vec!["b1".to_string()]
    );
    let recovered = store.recover_scheduled_batches(1000.0).unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(
        store.scheduled_batch_get("2026-12-25", "b1").unwrap().unwrap().status,
        "interrupted"
    );
    assert!((store.scheduled_batch_rest_until().unwrap() - 1900.0).abs() < 0.01);
    assert!(store.scheduled_batch_delete("2026-12-25", "b1").unwrap());
    assert!(store.scheduled_batch_get("2026-12-25", "b1").unwrap().is_none());
}

#[test]
fn csv_formula_escaping_bom_and_rayon_batch_filter() {
    assert_eq!(sanitize_csv_cell("=SUM(A1:A2)"), "'=SUM(A1:A2)");
    assert_eq!(sanitize_csv_cell("+cmd"), "'+cmd");
    assert_eq!(sanitize_csv_cell("-100"), "'-100");
    assert_eq!(sanitize_csv_cell("@evil"), "'@evil");
    assert_eq!(sanitize_csv_cell("\tfoo"), "'\tfoo");
    assert_eq!(sanitize_csv_cell("\rbar"), "'\rbar");
    assert_eq!(sanitize_csv_cell("  =1+1"), "'  =1+1");
    assert_eq!(sanitize_csv_cell("正常公司名称"), "正常公司名称");

    let temp = TempDir::new("export");
    let csv_path = temp.path().join("history.csv");
    let mut row = Map::new();
    row.insert("job_id".into(), json!("j1"));
    row.insert("title".into(), json!("=HYPERLINK(\"http://evil\")"));
    row.insert("company".into(), json!("@cmd"));
    row.insert("status".into(), json!("sent"));
    row.insert("url".into(), json!("https://www.zhipin.com/job_detail/j1.html"));
    export_rows(&csv_path, &[row]).unwrap();

    let bytes = fs::read(&csv_path).unwrap();
    assert!(bytes.starts_with(UTF8_BOM.as_bytes()));
    let content = String::from_utf8(bytes).unwrap();
    assert!(content.contains("'=HYPERLINK"));
    assert!(content.contains("'@cmd"));

    // Existing file must not be overwritten
    assert!(matches!(export_rows(&csv_path, &[]), Err(ExportError::AlreadyExists)));
    // Unsupported extension rejected
    assert!(matches!(
        export_rows(&temp.path().join("bad.txt"), &[]),
        Err(ExportError::UnsupportedExtension)
    ));

    // Rayon parallel batch filter over 5,000 synthetic records
    let dataset: Vec<Map<String, Value>> = (0..5_000)
        .map(|i| {
            let mut m = Map::new();
            let platform = if i % 5 == 0 { "liepin" } else { "boss" };
            let status = if i % 2 == 0 { "sent" } else { "unknown" };
            let title = if i % 10 == 0 { "Rust 高级工程师" } else { "前端开发" };
            m.insert("job_id".into(), json!(format!("{platform}:{i}")));
            m.insert("platform".into(), json!(platform));
            m.insert("status".into(), json!(status));
            m.insert("title".into(), json!(title));
            m.insert("company".into(), json!("测试企业"));
            m
        })
        .collect();
    let filtered = filter_rows_parallel(
        &dataset,
        &RowFilter {
            platform: Some("liepin".into()),
            status: Some("sent".into()),
            query: Some("rust".into()),
        },
    );
    assert_eq!(filtered.len(), 500);
}

#[test]
fn worker_lock_exclusivity_and_is_active() {
    let temp = TempDir::new("lock");
    assert!(!is_active(temp.path()));

    let guard = TaskLock::try_acquire(temp.path()).expect("acquire lock");
    assert!(is_active(temp.path()));
    assert!(matches!(
        TaskLock::try_acquire(temp.path()),
        Err(LockError::Busy(_))
    ));

    drop(guard);
    assert!(!is_active(temp.path()));
    let _reacquired = TaskLock::try_acquire(temp.path()).expect("reacquire after drop");
}

#[test]
fn reply_conversation_legacy_liepin_key_check() {
    let store = Store::open_in_memory().unwrap();
    let mut job = sample_job("liepin:777", Platform::Liepin);
    job.reply_contact_id = "contact-42".into();
    store.mark_reply_contact(&job).unwrap();

    let messages = vec![
        json!({"role": "assistant", "content": "您好"}),
        json!({"role": "user", "content": "方便聊吗"}),
    ];
    let pair = Value::Array(messages.clone());
    use sha2::{Digest, Sha256};
    let inner_key = hex::encode(Sha256::digest(python_canonical_json(&pair).as_bytes()));
    let bound_key = hex::encode(Sha256::digest(
        format!("liepin:777:contact-42:{inner_key}").as_bytes(),
    ));
    let ctx = json!({
        "fingerprint": "fp-lp",
        "replyKey": bound_key,
        "messages": messages,
    });
    store
        .save_reply("r-lp", &job.job_id, &ctx, "m", "方便的", "manual", None)
        .unwrap();

    let preview = store
        .reply_conversation(&job.job_id, "liepin")
        .unwrap()
        .expect("legacy liepin conversation recovered");
    assert_eq!(preview["contactId"], "contact-42");

    // Empty message snapshot must not erase a saved conversation.
    let saved_at = store.save_reply_conversation(&job, &ctx).unwrap().unwrap();
    assert!(!saved_at.is_empty());
    assert!(store.save_reply_conversation(&job, &json!({"messages": []})).unwrap().is_none());
    assert!(store.reply_conversation(&job.job_id, "liepin").unwrap().is_some());
}
