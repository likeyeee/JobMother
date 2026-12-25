use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use rusqlite::Connection;

pub const SCHEMA_VERSION: i32 = 13;

pub const EXPECTED_TABLES: &[&str] = &[
    "jobs",
    "runs",
    "deliveries",
    "events",
    "replies",
    "reply_members",
    "reply_conversations",
    "auto_reply_checks",
    "greetings",
    "greeting_settings",
    "delivery_expectations",
    "run_diagnostics",
    "run_browser_failures",
    "job_skips",
    "job_matches",
    "run_job_details",
    "business_resolutions",
    "scan_sessions",
    "scan_jobs",
    "scheduled_batches",
];

pub const EXPECTED_INDEXES: &[&str] = &[
    "events_run",
    "deliveries_day",
    "greetings_input",
    "job_skips_run",
    "job_skips_job",
    "job_matches_input",
    "scan_sessions_key",
];

pub const EXPECTED_TRIGGERS: &[&str] = &["greeting_delivery_insert", "greeting_delivery_update"];

const SCHEMA_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS jobs (
  job_id TEXT PRIMARY KEY, title TEXT NOT NULL, company TEXT NOT NULL,
  url TEXT NOT NULL, location TEXT NOT NULL, salary TEXT NOT NULL,
  data TEXT NOT NULL, updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS runs (
  run_id TEXT PRIMARY KEY, status TEXT NOT NULL, mode TEXT NOT NULL,
  pid INTEGER, started_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  control TEXT NOT NULL DEFAULT 'run', scanned INTEGER NOT NULL DEFAULT 0,
  matched INTEGER NOT NULL DEFAULT 0, sent INTEGER NOT NULL DEFAULT 0,
  skipped INTEGER NOT NULL DEFAULT 0, errors INTEGER NOT NULL DEFAULT 0,
  note TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS deliveries (
  job_id TEXT PRIMARY KEY REFERENCES jobs(job_id), run_id TEXT REFERENCES runs(run_id),
  status TEXT NOT NULL, message TEXT NOT NULL, note TEXT NOT NULL,
  attempted_day TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS events (
  id INTEGER PRIMARY KEY AUTOINCREMENT, time TEXT NOT NULL,
  run_id TEXT, level TEXT NOT NULL, kind TEXT NOT NULL,
  job_id TEXT, message TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS events_run ON events(run_id, id);
CREATE INDEX IF NOT EXISTS deliveries_day ON deliveries(attempted_day);
CREATE TABLE IF NOT EXISTS replies (
  id TEXT PRIMARY KEY, job_id TEXT NOT NULL REFERENCES jobs(job_id),
  run_id TEXT REFERENCES runs(run_id), context_hash TEXT NOT NULL,
  context TEXT NOT NULL, model TEXT NOT NULL, message TEXT NOT NULL,
  status TEXT NOT NULL, note TEXT NOT NULL, created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL, UNIQUE(job_id, context_hash)
);
CREATE TABLE IF NOT EXISTS reply_members (
  job_id TEXT PRIMARY KEY REFERENCES jobs(job_id), last_seen_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS reply_conversations (
  job_id TEXT NOT NULL REFERENCES jobs(job_id), contact_id TEXT NOT NULL,
  context_json TEXT NOT NULL, saved_at TEXT NOT NULL,
  PRIMARY KEY(job_id, contact_id)
);
CREATE TABLE IF NOT EXISTS auto_reply_checks (
  job_id TEXT NOT NULL REFERENCES jobs(job_id), context_hash TEXT NOT NULL,
  context TEXT NOT NULL, status TEXT NOT NULL, note TEXT NOT NULL,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  PRIMARY KEY(job_id, context_hash)
);
CREATE TABLE IF NOT EXISTS greetings (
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
CREATE INDEX IF NOT EXISTS greetings_input ON greetings(job_id, input_hash);
CREATE TABLE IF NOT EXISTS greeting_settings (
  platform TEXT PRIMARY KEY, data TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS delivery_expectations (
  job_id TEXT PRIMARY KEY REFERENCES jobs(job_id), message TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS run_diagnostics (
  run_id TEXT PRIMARY KEY REFERENCES runs(run_id), app_version TEXT NOT NULL,
  config_json TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS run_browser_failures (
  run_id TEXT PRIMARY KEY REFERENCES runs(run_id), data_json TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS job_skips (
  id INTEGER PRIMARY KEY AUTOINCREMENT, run_id TEXT NOT NULL REFERENCES runs(run_id),
  job_id TEXT NOT NULL, reason_code TEXT NOT NULL, reason TEXT NOT NULL,
  rule_json TEXT NOT NULL, job_json TEXT NOT NULL, time TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS job_skips_run ON job_skips(run_id, reason_code, id);
CREATE INDEX IF NOT EXISTS job_skips_job ON job_skips(run_id, job_id, id);
CREATE TABLE IF NOT EXISTS job_matches (
  id INTEGER PRIMARY KEY AUTOINCREMENT, run_id TEXT NOT NULL REFERENCES runs(run_id),
  job_id TEXT NOT NULL, job_json TEXT NOT NULL, review_json TEXT NOT NULL,
  input_hash TEXT NOT NULL, time TEXT NOT NULL, UNIQUE(run_id, job_id)
);
CREATE INDEX IF NOT EXISTS job_matches_input ON job_matches(input_hash, time);
CREATE TABLE IF NOT EXISTS run_job_details (
  id INTEGER PRIMARY KEY AUTOINCREMENT, run_id TEXT NOT NULL REFERENCES runs(run_id),
  job_id TEXT NOT NULL, job_json TEXT NOT NULL, scanned_at TEXT NOT NULL,
  updated_at TEXT NOT NULL, matched INTEGER NOT NULL DEFAULT 0,
  sent INTEGER NOT NULL DEFAULT 0, skipped INTEGER NOT NULL DEFAULT 0,
  delivery_status TEXT NOT NULL DEFAULT '', message TEXT NOT NULL DEFAULT '',
  note TEXT NOT NULL DEFAULT '', skip_reason TEXT NOT NULL DEFAULT '',
  reason_code TEXT NOT NULL DEFAULT '', error TEXT NOT NULL DEFAULT '',
  UNIQUE(run_id, job_id)
);
CREATE TABLE IF NOT EXISTS business_resolutions (
  input_hash TEXT PRIMARY KEY, decision TEXT NOT NULL, time TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS scan_sessions (
  id TEXT PRIMARY KEY, search_key TEXT NOT NULL, platform TEXT NOT NULL,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS scan_sessions_key ON scan_sessions(search_key);
CREATE TABLE IF NOT EXISTS scan_jobs (
  id INTEGER PRIMARY KEY AUTOINCREMENT, scan_id TEXT NOT NULL REFERENCES scan_sessions(id),
  job_id TEXT NOT NULL, detail_id INTEGER NOT NULL REFERENCES run_job_details(id),
  state TEXT NOT NULL, UNIQUE(scan_id,job_id)
);
CREATE TABLE IF NOT EXISTS scheduled_batches (
  day TEXT NOT NULL, batch_id TEXT NOT NULL, data TEXT NOT NULL,
  status TEXT NOT NULL, run_id TEXT, note TEXT NOT NULL DEFAULT '',
  finished_at REAL, rest_until REAL NOT NULL DEFAULT 0,
  PRIMARY KEY(day,batch_id)
);
CREATE TRIGGER IF NOT EXISTS greeting_delivery_insert AFTER INSERT ON deliveries BEGIN
  UPDATE greetings SET delivery_status=NEW.status, delivery_note=NEW.note,
    updated_at=NEW.updated_at
  WHERE run_id=NEW.run_id AND job_id=NEW.job_id AND message=NEW.message;
END;
CREATE TRIGGER IF NOT EXISTS greeting_delivery_update AFTER UPDATE ON deliveries BEGIN
  UPDATE greetings SET delivery_status=NEW.status, delivery_note=NEW.note,
    updated_at=NEW.updated_at
  WHERE run_id=NEW.run_id AND job_id=NEW.job_id AND message=NEW.message;
END;
"#;

const BACKFILL_RUN_PLATFORM_SQL: &str = r#"
UPDATE runs SET platform=(
  SELECT json_extract(config_json,'$.platform') FROM run_diagnostics d
  WHERE d.run_id=runs.run_id
)
WHERE run_id IN (
  SELECT run_id FROM run_diagnostics
  WHERE json_extract(config_json,'$.platform')
    IN ('boss','zhaopin','liepin','job51','job58','yupao')
)
AND platform != (
  SELECT json_extract(config_json,'$.platform')
  FROM run_diagnostics d WHERE d.run_id=runs.run_id
);
"#;

/// Initialize WAL mode, foreign keys, all 20 tables, 7 indexes, 2 triggers,
/// and idempotent legacy `< 13` migrations matching Python `boss_cli.storage`.
pub fn init_schema(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.busy_timeout(Duration::from_secs(10))?;
    // `PRAGMA journal_mode=WAL` returns a row (e.g. "wal" on disk, "memory" for `:memory:`),
    // so read it via `query_row` instead of `execute`.
    let _mode: String = conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
    conn.execute_batch("PRAGMA foreign_keys=ON;")?;
    conn.execute_batch(SCHEMA_DDL)?;

    let run_columns = table_columns(conn, "runs")?;
    for (name, definition) in [
        ("target", "INTEGER NOT NULL DEFAULT 0"),
        ("attempts", "INTEGER NOT NULL DEFAULT 0"),
        ("platform", "TEXT NOT NULL DEFAULT 'boss'"),
        ("job_details_version", "INTEGER NOT NULL DEFAULT 0"),
        ("scan_id", "TEXT NOT NULL DEFAULT ''"),
    ] {
        if !run_columns.contains(name) {
            conn.execute_batch(&format!("ALTER TABLE runs ADD COLUMN {name} {definition};"))?;
        }
    }

    let reply_columns = table_columns(conn, "replies")?;
    for (name, definition) in [
        ("source", "TEXT NOT NULL DEFAULT 'manual'"),
        ("usage", "TEXT NOT NULL DEFAULT '{}'"),
    ] {
        if !reply_columns.contains(name) {
            conn.execute_batch(&format!("ALTER TABLE replies ADD COLUMN {name} {definition};"))?;
        }
    }

    let greeting_columns = table_columns(conn, "greetings")?;
    if !greeting_columns.contains("evidence_json") {
        conn.execute_batch(
            "ALTER TABLE greetings ADD COLUMN evidence_json TEXT NOT NULL DEFAULT '[]';",
        )?;
    }

    let current_version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if current_version < SCHEMA_VERSION {
        // Older reply/scan runs inherited the BOSS default; the saved diagnostic
        // config is authoritative when present.
        conn.execute_batch(BACKFILL_RUN_PLATFORM_SQL)?;
    }
    conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    Ok(())
}

fn table_columns(conn: &Connection, table: &str) -> Result<HashSet<String>, rusqlite::Error> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    let mut cols = HashSet::new();
    for row in rows {
        cols.insert(row?);
    }
    Ok(cols)
}

/// Ensure the state directory exists with private permissions (`0o700` on Unix).
pub fn ensure_private_dir(directory: &Path) -> io::Result<()> {
    fs::create_dir_all(directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Restrict a file to owner read/write (`0o600` on Unix); no-op on Windows.
pub fn set_private_file_permissions(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
