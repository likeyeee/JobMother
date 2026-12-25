//! Legacy data compatibility tests matching `deliver-desk` schemas:
//! - `desktop.yaml` migration & zero-loss round-trip
//! - SQLite pre-v13 `history.db` (all 20 tables, 7 indexes, 2 triggers) -> v13 migration
//! - `resume.json` schema parity & SHA-256 revision stability

use std::collections::BTreeSet;
use std::fs;

use kura_ai::ResumeDocument;
use kura_storage::{EXPECTED_INDEXES, EXPECTED_TABLES, EXPECTED_TRIGGERS, SCHEMA_VERSION, Store};
use kura_types::{dump_config, load_config, DEFAULT_SYSTEM_PROMPT, Platform};
use kura_workspace_tests::{workspace_root, TempDir};
use rusqlite::Connection;

#[test]
fn legacy_desktop_yaml_migrates_and_round_trips_zero_loss() {
    let fixture_path = workspace_root().join("tests/fixtures/desktop.yaml");
    let cfg = load_config(&fixture_path, true).expect("load legacy desktop.yaml");

    assert_eq!(cfg.platform, Platform::Boss);
    assert_eq!(cfg.search.city, "上海");
    assert_eq!(cfg.search.keywords, vec!["AI应用", "产品经理"]);
    assert_eq!(cfg.search.limits_version, 1);
    assert_eq!(cfg.search.max_jobs, None, "unversioned legacy max_jobs cleared");
    assert_eq!(cfg.search.max_scrolls, None, "unversioned legacy max_scrolls cleared");
    assert_eq!(cfg.run.daily_limit, None, "legacy implicit daily_limit=20 cleared");
    assert_eq!(cfg.llm.system_prompt, DEFAULT_SYSTEM_PROMPT, "previous prompt upgraded");
    assert_eq!(cfg.platform_filters.len(), 2);
    assert_eq!(cfg.schedule.batches.len(), 1);
    assert_eq!(cfg.schedule.batches[0].id, "morning_boss");
    assert!(cfg.match_config.business.enabled);
    assert_eq!(cfg.match_config.description_all, vec!["双休"]);
    assert!(cfg.message.job51_greeting);

    // Dump and reload must preserve every field identically.
    let tmp = TempDir::new("yaml_roundtrip");
    let dumped_path = tmp.path().join("desktop.yaml");
    let yaml_text = dump_config(&cfg).expect("dump config");
    fs::write(&dumped_path, &yaml_text).expect("write dumped yaml");
    let reloaded = load_config(&dumped_path, true).expect("reload config");
    assert_eq!(
        serde_json::to_value(&cfg).unwrap(),
        serde_json::to_value(&reloaded).unwrap(),
        "Config must round-trip with zero loss"
    );
}

#[test]
fn legacy_resume_json_round_trips_with_stable_revision() {
    let raw = fs::read_to_string(workspace_root().join("tests/fixtures/resume.json"))
        .expect("read resume.json fixture");
    let doc: ResumeDocument = serde_json::from_str(&raw).expect("parse legacy resume.json");
    doc.validate().expect("resume validates");

    let rev1 = doc.revision();
    assert_eq!(rev1.len(), 64, "SHA-256 hex digest must be 64 chars");

    let encoded = serde_json::to_string(&doc).expect("serialize resume.json");
    let decoded: ResumeDocument = serde_json::from_str(&encoded).expect("deserialize resume.json");
    assert_eq!(decoded, doc);
    assert_eq!(decoded.revision(), rev1, "revision must be deterministic across round-trip");
}

#[test]
fn legacy_pre_v13_history_db_migrates_all_20_tables_and_triggers() {
    let tmp = TempDir::new("legacy_db");
    let db_path = tmp.path().join("history.db");

    // Seed an authentic legacy pre-v13 SQLite database missing newer columns on
    // `runs`, `replies`, and `greetings`, plus a mislabeled run platform.
    {
        let conn = Connection::open(&db_path).expect("create legacy db");
        conn.execute_batch(
            r#"
            PRAGMA journal_mode=WAL;
            PRAGMA foreign_keys=ON;
            CREATE TABLE jobs (
              job_id TEXT PRIMARY KEY, title TEXT NOT NULL, company TEXT NOT NULL,
              url TEXT NOT NULL, location TEXT NOT NULL, salary TEXT NOT NULL,
              data TEXT NOT NULL, updated_at TEXT NOT NULL
            );
            CREATE TABLE runs (
              run_id TEXT PRIMARY KEY, status TEXT NOT NULL, mode TEXT NOT NULL,
              pid INTEGER, started_at TEXT NOT NULL, updated_at TEXT NOT NULL,
              control TEXT NOT NULL DEFAULT 'run', scanned INTEGER NOT NULL DEFAULT 0,
              matched INTEGER NOT NULL DEFAULT 0, sent INTEGER NOT NULL DEFAULT 0,
              skipped INTEGER NOT NULL DEFAULT 0, errors INTEGER NOT NULL DEFAULT 0,
              note TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE deliveries (
              job_id TEXT PRIMARY KEY REFERENCES jobs(job_id), run_id TEXT REFERENCES runs(run_id),
              status TEXT NOT NULL, message TEXT NOT NULL, note TEXT NOT NULL,
              attempted_day TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
            );
            CREATE TABLE events (
              id INTEGER PRIMARY KEY AUTOINCREMENT, time TEXT NOT NULL,
              run_id TEXT, level TEXT NOT NULL, kind TEXT NOT NULL,
              job_id TEXT, message TEXT NOT NULL
            );
            CREATE TABLE replies (
              id TEXT PRIMARY KEY, job_id TEXT NOT NULL REFERENCES jobs(job_id),
              run_id TEXT REFERENCES runs(run_id), context_hash TEXT NOT NULL,
              context TEXT NOT NULL, model TEXT NOT NULL, message TEXT NOT NULL,
              status TEXT NOT NULL, note TEXT NOT NULL, created_at TEXT NOT NULL,
              updated_at TEXT NOT NULL, UNIQUE(job_id, context_hash)
            );
            CREATE TABLE reply_members (
              job_id TEXT PRIMARY KEY REFERENCES jobs(job_id), last_seen_at TEXT NOT NULL
            );
            CREATE TABLE reply_conversations (
              job_id TEXT NOT NULL REFERENCES jobs(job_id), contact_id TEXT NOT NULL,
              context_json TEXT NOT NULL, saved_at TEXT NOT NULL,
              PRIMARY KEY(job_id, contact_id)
            );
            CREATE TABLE auto_reply_checks (
              job_id TEXT NOT NULL REFERENCES jobs(job_id), context_hash TEXT NOT NULL,
              context TEXT NOT NULL, status TEXT NOT NULL, note TEXT NOT NULL,
              created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
              PRIMARY KEY(job_id, context_hash)
            );
            CREATE TABLE greetings (
              id TEXT PRIMARY KEY, run_id TEXT NOT NULL REFERENCES runs(run_id),
              job_id TEXT NOT NULL REFERENCES jobs(job_id), mode TEXT NOT NULL,
              title TEXT NOT NULL, company TEXT NOT NULL, job_json TEXT NOT NULL,
              resume_revision TEXT NOT NULL, resume_name TEXT NOT NULL, profile_json TEXT NOT NULL,
              model TEXT NOT NULL, instructions TEXT NOT NULL, input_hash TEXT NOT NULL,
              reused_from TEXT NOT NULL DEFAULT '', message TEXT NOT NULL DEFAULT '',
              usage TEXT NOT NULL DEFAULT '{}', status TEXT NOT NULL DEFAULT 'generating',
              note TEXT NOT NULL DEFAULT '', delivery_status TEXT NOT NULL DEFAULT '',
              delivery_note TEXT NOT NULL DEFAULT '', created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
              UNIQUE(run_id, job_id)
            );
            CREATE TABLE greeting_settings (platform TEXT PRIMARY KEY, data TEXT NOT NULL);
            CREATE TABLE delivery_expectations (job_id TEXT PRIMARY KEY REFERENCES jobs(job_id), message TEXT NOT NULL);
            CREATE TABLE run_diagnostics (run_id TEXT PRIMARY KEY REFERENCES runs(run_id), app_version TEXT NOT NULL, config_json TEXT NOT NULL);
            CREATE TABLE run_browser_failures (run_id TEXT PRIMARY KEY REFERENCES runs(run_id), data_json TEXT NOT NULL);
            CREATE TABLE job_skips (
              id INTEGER PRIMARY KEY AUTOINCREMENT, run_id TEXT NOT NULL REFERENCES runs(run_id),
              job_id TEXT NOT NULL, reason_code TEXT NOT NULL, reason TEXT NOT NULL,
              rule_json TEXT NOT NULL, job_json TEXT NOT NULL, time TEXT NOT NULL
            );
            CREATE TABLE job_matches (
              id INTEGER PRIMARY KEY AUTOINCREMENT, run_id TEXT NOT NULL REFERENCES runs(run_id),
              job_id TEXT NOT NULL, job_json TEXT NOT NULL, review_json TEXT NOT NULL,
              input_hash TEXT NOT NULL, time TEXT NOT NULL, UNIQUE(run_id, job_id)
            );
            CREATE TABLE run_job_details (
              id INTEGER PRIMARY KEY AUTOINCREMENT, run_id TEXT NOT NULL REFERENCES runs(run_id),
              job_id TEXT NOT NULL, job_json TEXT NOT NULL, scanned_at TEXT NOT NULL,
              updated_at TEXT NOT NULL, matched INTEGER NOT NULL DEFAULT 0,
              sent INTEGER NOT NULL DEFAULT 0, skipped INTEGER NOT NULL DEFAULT 0,
              delivery_status TEXT NOT NULL DEFAULT '', message TEXT NOT NULL DEFAULT '',
              note TEXT NOT NULL DEFAULT '', skip_reason TEXT NOT NULL DEFAULT '',
              reason_code TEXT NOT NULL DEFAULT '', error TEXT NOT NULL DEFAULT '',
              UNIQUE(run_id, job_id)
            );
            CREATE TABLE business_resolutions (input_hash TEXT PRIMARY KEY, decision TEXT NOT NULL, time TEXT NOT NULL);
            CREATE TABLE scan_sessions (id TEXT PRIMARY KEY, search_key TEXT NOT NULL, platform TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
            CREATE TABLE scan_jobs (
              id INTEGER PRIMARY KEY AUTOINCREMENT, scan_id TEXT NOT NULL REFERENCES scan_sessions(id),
              job_id TEXT NOT NULL, detail_id INTEGER NOT NULL REFERENCES run_job_details(id),
              state TEXT NOT NULL, UNIQUE(scan_id,job_id)
            );
            CREATE TABLE scheduled_batches (
              day TEXT NOT NULL, batch_id TEXT NOT NULL, data TEXT NOT NULL,
              status TEXT NOT NULL, run_id TEXT, note TEXT NOT NULL DEFAULT '',
              finished_at REAL, rest_until REAL NOT NULL DEFAULT 0,
              PRIMARY KEY(day,batch_id)
            );
            PRAGMA user_version=12;

            INSERT INTO jobs VALUES (
              'zhaopin:CC123', 'AI产品经理', '示例科技',
              'https://www.zhaopin.com/jobdetail/CC123.htm', '上海', '20-30k',
              '{"job_id":"zhaopin:CC123","title":"AI产品经理","company":"示例科技","url":"https://www.zhaopin.com/jobdetail/CC123.htm","platform":"zhaopin"}',
              '2026-12-01T10:00:00+08:00'
            );
            INSERT INTO runs VALUES (
              'run_legacy_1', 'finished', 'send', 1234,
              '2026-12-01T10:00:00+08:00', '2026-12-01T10:05:00+08:00',
              'run', 5, 2, 1, 3, 0, 'done'
            );
            INSERT INTO run_diagnostics VALUES (
              'run_legacy_1', '0.10.27', '{"platform":"zhaopin"}'
            );
            INSERT INTO greetings VALUES (
              'grt_1', 'run_legacy_1', 'zhaopin:CC123', 'ai', 'AI产品经理', '示例科技',
              '{}', 'rev1', 'resume.docx', '{}', 'deepseek-chat', 'inst', 'inhash',
              '', '您好，我对贵公司AI产品经理岗位感兴趣。', '{}', 'ready', '', '', '',
              '2026-12-01T10:01:00+08:00', '2026-12-01T10:01:00+08:00'
            );
            INSERT INTO deliveries VALUES (
              'zhaopin:CC123', 'run_legacy_1', 'sending',
              '您好，我对贵公司AI产品经理岗位感兴趣。', 'in-flight',
              '2026-12-01', '2026-12-01T10:01:05+08:00', '2026-12-01T10:01:05+08:00'
            );
            "#,
        )
        .expect("seed legacy v12 db");
    }

    // Open with OpenKura Store -> must migrate cleanly to v13.
    let store = Store::open(tmp.path()).expect("open legacy db via Store");
    let run = store
        .run("run_legacy_1")
        .expect("query run")
        .expect("legacy run must survive migration");
    assert_eq!(
        run.platform, "zhaopin",
        "v13 migration must backfill platform from run_diagnostics"
    );
    let history = store.history(None, 10).expect("query history");
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].job_id, "zhaopin:CC123");
    assert_eq!(history[0].status, "sending");

    // Inspect schema objects directly (20 tables, 7 indexes, 2 triggers, user_version=13).
    let conn = Connection::open(&db_path).expect("reopen db for schema inspection");
    let version: i32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);

    let tables: BTreeSet<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    for expected in EXPECTED_TABLES {
        assert!(tables.contains(*expected), "missing table: {expected}");
    }
    assert_eq!(tables.len(), 20, "expected exactly 20 tables, got {tables:?}");

    let indexes: BTreeSet<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='index' AND name NOT LIKE 'sqlite_%'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    for expected in EXPECTED_INDEXES {
        assert!(indexes.contains(*expected), "missing index: {expected}");
    }

    let triggers: BTreeSet<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='trigger'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    for expected in EXPECTED_TRIGGERS {
        assert!(triggers.contains(*expected), "missing trigger: {expected}");
    }

    // Verify greeting_delivery_update trigger fires cleanly on delivery settlement.
    conn.execute(
        "UPDATE deliveries SET status='sent', note='confirmed', updated_at='2026-12-01T10:02:00+08:00' WHERE job_id='zhaopin:CC123'",
        [],
    )
    .expect("update delivery");
    let grt = store.greeting("grt_1").expect("fetch greeting");
    assert_eq!(grt.delivery_status, "sent", "trigger must sync delivery_status");
    assert_eq!(grt.delivery_note, "confirmed", "trigger must sync delivery_note");
}
