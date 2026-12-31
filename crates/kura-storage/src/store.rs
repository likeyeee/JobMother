use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Mutex;

use chrono::{Local, SecondsFormat};
use rusqlite::{params, params_from_iter, types::Value as SqlValue, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use kura_types::{Config, Job, KuraError, Platform, ResumeProfile, SkipCode};

use crate::export::{export_rows_with_headers, filter_rows_parallel, ExportError, RowFilter};
use crate::scan::{python_canonical_json, scan_key, scan_key_from_config_json, scan_state};
use crate::schema::{ensure_private_dir, init_schema, set_private_file_permissions};

pub const ACTIVE_RUN_STATES: &[&str] = &["starting", "running", "paused", "stopping"];
pub const DELIVERY_STATES: &[&str] = &[
    "sending",
    "sent",
    "resume_sent",
    "unknown",
    "partial",
    "contacted",
    "not_sent",
];

pub const HISTORY_CSV_HEADERS: &[&str] = &[
    "job_id",
    "run_id",
    "status",
    "message",
    "note",
    "attempted_day",
    "created_at",
    "updated_at",
    "title",
    "company",
    "url",
    "location",
    "salary",
    "platform",
];

pub const JOBS_CSV_HEADERS: &[&str] = &[
    "job_id",
    "title",
    "company",
    "location",
    "salary",
    "url",
    "updated_at",
    "platform",
];

pub fn now_iso() -> String {
    Local::now().to_rfc3339_opts(SecondsFormat::Secs, false)
}

pub fn now_millis_iso() -> String {
    Local::now().to_rfc3339_opts(SecondsFormat::Millis, false)
}

pub fn today_iso() -> String {
    Local::now().format("%Y-%m-%d").to_string()
}

fn storage_err(err: impl std::fmt::Display) -> KuraError {
    KuraError::Storage(err.to_string())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RunPatch {
    pub status: Option<String>,
    pub pid: Option<i64>,
    pub control: Option<String>,
    pub scanned: Option<i64>,
    pub matched: Option<i64>,
    pub sent: Option<i64>,
    pub skipped: Option<i64>,
    pub errors: Option<i64>,
    pub note: Option<String>,
    pub target: Option<i64>,
    pub attempts: Option<i64>,
    pub platform: Option<String>,
    pub scan_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecord {
    pub run_id: String,
    pub status: String,
    pub mode: String,
    pub pid: Option<i64>,
    pub started_at: String,
    pub updated_at: String,
    pub control: String,
    pub scanned: i64,
    pub matched: i64,
    pub sent: i64,
    pub skipped: i64,
    pub errors: i64,
    pub note: String,
    pub target: i64,
    pub attempts: i64,
    pub platform: String,
    pub job_details_version: i64,
    pub scan_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventRow {
    pub id: i64,
    pub time: String,
    pub run_id: Option<String>,
    pub level: String,
    pub kind: String,
    pub job_id: Option<String>,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryRow {
    pub job_id: String,
    pub run_id: Option<String>,
    pub status: String,
    pub message: String,
    pub note: String,
    pub attempted_day: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub title: String,
    pub company: String,
    pub url: String,
    pub location: String,
    pub salary: String,
    pub platform: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRow {
    pub job_id: String,
    pub title: String,
    pub company: String,
    pub location: String,
    pub salary: String,
    pub url: String,
    pub updated_at: String,
    pub platform: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkipSummaryRow {
    pub code: String,
    pub label: String,
    pub count: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BusinessResolution {
    pub decision: String,
    pub time: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanProgress {
    pub id: String,
    pub search_key: String,
    pub platform: String,
    pub created_at: String,
    pub updated_at: String,
    pub scanned: i64,
    pub matched: i64,
    pub sent: i64,
    pub skipped: i64,
    pub ready: i64,
    pub retry: i64,
    pub mode: String,
    pub started_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiagnosticsPage {
    pub items: Vec<Value>,
    #[serde(rename = "nextCursor")]
    pub next_cursor: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiagnosticsDetail {
    pub run: RunRecord,
    #[serde(rename = "appVersion")]
    pub app_version: Option<String>,
    pub config: Option<Value>,
    #[serde(rename = "skipSummary")]
    pub skip_summary: Vec<SkipSummaryRow>,
    #[serde(rename = "unclassifiedSkips")]
    pub unclassified_skips: i64,
    #[serde(rename = "browserFailure")]
    pub browser_failure: Option<Value>,
    #[serde(rename = "cumulativeScan")]
    pub cumulative_scan: Option<Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GreetingRecord {
    pub id: String,
    pub run_id: String,
    pub job_id: String,
    pub mode: String,
    pub title: String,
    pub company: String,
    pub job_json: Value,
    pub resume_revision: String,
    pub resume_name: String,
    pub profile_json: Value,
    pub model: String,
    pub instructions: String,
    pub input_hash: String,
    pub reused_from: String,
    pub message: String,
    pub usage: Value,
    pub status: String,
    pub note: String,
    pub delivery_status: String,
    pub delivery_note: String,
    pub created_at: String,
    pub updated_at: String,
    pub evidence_json: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GreetingsOverview {
    pub total: i64,
    pub updated_at: String,
    pub revision: Vec<(String, String, i64)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScheduledBatchRow {
    pub day: String,
    pub batch_id: String,
    pub batch: Value,
    pub status: String,
    pub run_id: Option<String>,
    pub note: String,
    pub finished_at: Option<f64>,
    pub rest_until: f64,
}

/// Thread-safe SQLite v13 compatible persistence store.
pub struct Store {
    directory: PathBuf,
    db_path: PathBuf,
    conn: Mutex<Connection>,
}

impl Store {
    /// Open (or create & migrate) `<directory>/history.db` with WAL mode, FK enforcement,
    /// all 20 tables, 7 indexes, 2 triggers, and `PRAGMA user_version = 13`.
    pub fn open(directory: impl AsRef<Path>) -> Result<Self, KuraError> {
        let dir = directory.as_ref().to_path_buf();
        ensure_private_dir(&dir)?;
        let db_path = dir.join("history.db");
        let conn = Connection::open(&db_path).map_err(storage_err)?;
        let _ = set_private_file_permissions(&db_path);
        init_schema(&conn).map_err(storage_err)?;
        Ok(Self {
            directory: dir,
            db_path,
            conn: Mutex::new(conn),
        })
    }

    /// Open an isolated in-memory SQLite v13 database (primarily for tests).
    pub fn open_in_memory() -> Result<Self, KuraError> {
        let conn = Connection::open_in_memory().map_err(storage_err)?;
        init_schema(&conn).map_err(storage_err)?;
        Ok(Self {
            directory: PathBuf::from(":memory:"),
            db_path: PathBuf::from(":memory:"),
            conn: Mutex::new(conn),
        })
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>, KuraError> {
        self.conn
            .lock()
            .map_err(|_| KuraError::Storage("数据库互斥锁已损坏".into()))
    }

    /// Execute a closure inside a `BEGIN IMMEDIATE` transaction, rolling back on `Err`
    /// or when the closure returns `Ok(TxOutcome::Rollback(val))`.
    fn with_immediate_tx<T, F>(&self, f: F) -> Result<T, KuraError>
    where
        F: FnOnce(&Connection) -> Result<TxOutcome<T>, KuraError>,
    {
        let conn = self.lock_conn()?;
        conn.execute_batch("BEGIN IMMEDIATE").map_err(storage_err)?;
        match f(&conn) {
            Ok(TxOutcome::Commit(value)) => {
                if let Err(err) = conn.execute_batch("COMMIT") {
                    let _ = conn.execute_batch("ROLLBACK");
                    return Err(storage_err(err));
                }
                Ok(value)
            }
            Ok(TxOutcome::Rollback(value)) => {
                let _ = conn.execute_batch("ROLLBACK");
                Ok(value)
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    // -------------------------------------------------------------------------
    // Crash recovery
    // -------------------------------------------------------------------------

    /// Must be called only while holding the exclusive `worker.lock`.
    /// Never retries an ambiguous `sending` submission.
    pub fn recover(&self) -> Result<(), KuraError> {
        let conn = self.lock_conn()?;
        let ts = now_iso();
        conn.execute(
            "UPDATE deliveries SET status='unknown',note=?1,updated_at=?2 WHERE status='sending'",
            params!["上次任务在发送期间退出，请到网站核对；不会自动重发", ts],
        )
        .map_err(storage_err)?;
        conn.execute(
            "UPDATE run_job_details SET delivery_status='unknown',note=?1,updated_at=?2 WHERE delivery_status='sending'",
            params!["上次任务在发送期间退出，请到网站核对；不会自动重发", ts],
        )
        .map_err(storage_err)?;
        conn.execute(
            "UPDATE replies SET status='unknown',note=?1,updated_at=?2 WHERE status='sending'",
            params!["上次回复期间退出，请到网站核对；不会自动重发", ts],
        )
        .map_err(storage_err)?;
        conn.execute(
            "UPDATE auto_reply_checks SET status='failed',note=?1,updated_at=?2 WHERE status='generating'",
            params!["上次生成期间退出，未自动发送；重新开启监控后可再次生成", ts],
        )
        .map_err(storage_err)?;
        conn.execute(
            "UPDATE greetings SET status='stopped',note=?1,updated_at=?2 WHERE status='generating'",
            params!["上次生成期间退出，未发起沟通", ts],
        )
        .map_err(storage_err)?;
        conn.execute(
            "UPDATE greetings SET delivery_status='not_sent',delivery_note=?1,updated_at=?2 \
             WHERE mode='send' AND status='generated' AND delivery_status=''",
            params!["上次任务已退出，未发起沟通", ts],
        )
        .map_err(storage_err)?;
        conn.execute(
            "UPDATE runs SET status='interrupted',updated_at=?1,note=?2 \
             WHERE status IN ('starting','running','paused','stopping')",
            params![ts, "上次进程已退出"],
        )
        .map_err(storage_err)?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Jobs
    // -------------------------------------------------------------------------

    pub fn upsert_job(&self, job: &Job) -> Result<(), KuraError> {
        let conn = self.lock_conn()?;
        upsert_job_conn(&conn, job)
    }

    pub fn get_job(&self, job_id: &str) -> Result<Option<Job>, KuraError> {
        let conn = self.lock_conn()?;
        let data: Option<String> = conn
            .query_row(
                "SELECT data FROM jobs WHERE job_id=?1",
                params![job_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage_err)?;
        match data {
            Some(raw) => serde_json::from_str::<Job>(&raw)
                .map(Some)
                .map_err(storage_err),
            None => Ok(None),
        }
    }

    pub fn jobs(&self, limit: usize) -> Result<Vec<JobRow>, KuraError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT job_id,title,company,location,salary,url,updated_at, \
                 CASE WHEN job_id LIKE 'zhaopin:%' THEN 'zhaopin' \
                      WHEN job_id LIKE 'liepin:%' THEN 'liepin' \
                      WHEN job_id LIKE 'job51:%' THEN 'job51' \
                      WHEN job_id LIKE 'job58:%' THEN 'job58' \
                      WHEN job_id LIKE 'yupao:%' THEN 'yupao' \
                      ELSE 'boss' END AS platform \
                 FROM jobs ORDER BY updated_at DESC LIMIT ?1",
            )
            .map_err(storage_err)?;
        let rows = stmt
            .query_map(params![limit as i64], |row| {
                Ok(JobRow {
                    job_id: row.get(0)?,
                    title: row.get(1)?,
                    company: row.get(2)?,
                    location: row.get(3)?,
                    salary: row.get(4)?,
                    url: row.get(5)?,
                    updated_at: row.get(6)?,
                    platform: row.get(7)?,
                })
            })
            .map_err(storage_err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(storage_err)
    }

    // -------------------------------------------------------------------------
    // Runs & control
    // -------------------------------------------------------------------------

    pub fn start_run(&self, run_id: &str, mode: &str) -> Result<(), KuraError> {
        let conn = self.lock_conn()?;
        let ts = now_iso();
        let details_ver = i64::from(matches!(mode, "send" | "preview"));
        conn.execute(
            "INSERT INTO runs(run_id,status,mode,pid,started_at,updated_at,job_details_version) \
             VALUES(?1,'starting',?2,?3,?4,?5,?6)",
            params![run_id, mode, std::process::id() as i64, ts, ts, details_ver],
        )
        .map_err(storage_err)?;
        Ok(())
    }

    pub fn update_run(&self, run_id: &str, patch: &RunPatch) -> Result<(), KuraError> {
        let mut assignments: Vec<String> = Vec::new();
        let mut values: Vec<SqlValue> = Vec::new();

        macro_rules! push_field {
            ($field:ident, $col:expr) => {
                if let Some(ref val) = patch.$field {
                    assignments.push(format!("{} = ?", $col));
                    values.push(SqlValue::from(val.clone()));
                }
            };
        }
        push_field!(status, "status");
        push_field!(pid, "pid");
        push_field!(control, "control");
        push_field!(scanned, "scanned");
        push_field!(matched, "matched");
        push_field!(sent, "sent");
        push_field!(skipped, "skipped");
        push_field!(errors, "errors");
        push_field!(note, "note");
        push_field!(target, "target");
        push_field!(attempts, "attempts");
        push_field!(platform, "platform");
        push_field!(scan_id, "scan_id");

        if assignments.is_empty() {
            return Err(KuraError::Config("非法任务字段：更新不能为空".into()));
        }
        assignments.push("updated_at = ?".to_string());
        values.push(SqlValue::from(now_iso()));
        values.push(SqlValue::from(run_id.to_string()));

        let sql = format!("UPDATE runs SET {} WHERE run_id = ?", assignments.join(", "));
        let conn = self.lock_conn()?;
        conn.execute(&sql, params_from_iter(values))
            .map_err(storage_err)?;
        Ok(())
    }

    pub fn finish_run(&self, run_id: &str, status: &str, note: &str) -> Result<(), KuraError> {
        let conn = self.lock_conn()?;
        let ts = now_iso();
        conn.execute(
            "UPDATE runs SET status=?1,note=?2,updated_at=?3 WHERE run_id=?4",
            params![status, note, ts, run_id],
        )
        .map_err(storage_err)?;
        conn.execute(
            "UPDATE greetings SET delivery_status='not_sent',delivery_note=?1,updated_at=?2 \
             WHERE mode='send' AND status='generated' AND delivery_status='' AND run_id=?3",
            params![if note.is_empty() { "任务已结束，未发起沟通" } else { note }, ts, run_id],
        )
        .map_err(storage_err)?;
        Ok(())
    }

    pub fn run(&self, run_id: &str) -> Result<Option<RunRecord>, KuraError> {
        let conn = self.lock_conn()?;
        get_run_conn(&conn, run_id)
    }

    pub fn latest_run(&self) -> Result<Option<RunRecord>, KuraError> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT run_id,status,mode,pid,started_at,updated_at,control,scanned,matched,\
             sent,skipped,errors,note,target,attempts,platform,job_details_version,scan_id \
             FROM runs ORDER BY rowid DESC LIMIT 1",
            [],
            row_to_run,
        )
        .optional()
        .map_err(storage_err)
    }

    pub fn latest_job_run(&self, platform: &str) -> Result<Option<RunRecord>, KuraError> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT run_id,status,mode,pid,started_at,updated_at,control,scanned,matched,\
             sent,skipped,errors,note,target,attempts,platform,job_details_version,scan_id \
             FROM runs WHERE mode IN ('send','preview') AND platform=?1 \
             ORDER BY rowid DESC LIMIT 1",
            params![platform],
            row_to_run,
        )
        .optional()
        .map_err(storage_err)
    }

    /// Account cards must keep job counts separate from inbox scans and
    /// show receipts that were verified after the send task ended.
    pub fn job_metrics(&self, platform: &str) -> Result<Value, KuraError> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT r.scanned,r.matched,r.mode, \
             (SELECT COUNT(*) FROM deliveries d WHERE d.run_id=r.run_id \
                AND d.attempted_day IS NOT NULL AND d.status IN ('sent','resume_sent')) \
             FROM runs r WHERE r.mode IN ('preview','send') AND r.platform=?1 \
             ORDER BY r.rowid DESC LIMIT 1",
            params![platform],
            |row| {
                Ok(json!({
                    "scanned":row.get::<_,i64>(0)?, "matched":row.get::<_,i64>(1)?,
                    "mode":row.get::<_,String>(2)?, "sent":row.get::<_,i64>(3)?,
                }))
            },
        )
        .optional()
        .map_err(storage_err)
        .map(|row| row.unwrap_or_else(|| json!({"scanned":0,"matched":0,"sent":0,"mode":""})))
    }

    pub fn control(&self, run_id: &str) -> Result<String, KuraError> {
        let conn = self.lock_conn()?;
        let val: Option<String> = conn
            .query_row(
                "SELECT control FROM runs WHERE run_id=?1",
                params![run_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage_err)?;
        Ok(val.unwrap_or_else(|| "stop".to_string()))
    }

    pub fn request_control(
        &self,
        run_id: &str,
        action: &str,
        reason: &str,
    ) -> Result<(), KuraError> {
        let label = match action {
            "stop" => "用户请求停止任务",
            "pause" => "用户暂停任务",
            "run" => "用户继续任务",
            _ => return Err(KuraError::Config("无效的任务操作".into())),
        };
        let run = self
            .run(run_id)?
            .ok_or_else(|| KuraError::Storage("任务不存在".into()))?;
        if run.control == "stop" {
            if action == "stop" {
                return Ok(());
            }
            return Err(KuraError::Config("任务正在停止，请等待退出后重新启动".into()));
        }
        let message = if reason.is_empty() { label } else { reason };
        let note = if action == "stop" { message } else { "" };
        self.update_run(
            run_id,
            &RunPatch {
                control: Some(action.to_string()),
                note: Some(note.to_string()),
                ..Default::default()
            },
        )?;
        self.record_event(
            Some(run_id),
            "INFO",
            &format!("control_{action}"),
            message,
            None,
        )?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Deliveries, atomic reservation, dedup, quota
    // -------------------------------------------------------------------------

    pub fn blocked(&self, job_id: &str) -> Result<Option<String>, KuraError> {
        let conn = self.lock_conn()?;
        blocked_conn(&conn, job_id)
    }

    /// Verified outcomes are attributed to the date of the original attempt.
    /// A read-only verification must not create another reservation.
    pub fn confirmed_today(&self) -> Result<usize, KuraError> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT COUNT(*) FROM deliveries WHERE attempted_day=?1 AND status IN ('sent','resume_sent')",
            params![today_iso()],
            |row| row.get(0),
        ).map_err(storage_err)
    }

    pub fn attempts_today(&self) -> Result<usize, KuraError> {
        let conn = self.lock_conn()?;
        attempts_today_conn(&conn)
    }

    /// Atomic dedup + daily quota + write-ahead record in a `BEGIN IMMEDIATE` transaction.
    /// Returns `Ok(None)` if reserved successfully, or `Ok(Some(reason))` if blocked/capped.
    pub fn reserve(
        &self,
        job: &Job,
        run_id: &str,
        message: &str,
        limit: Option<usize>,
        expected_message: Option<&str>,
    ) -> Result<Option<String>, KuraError> {
        self.with_immediate_tx(|conn| {
            if let Some(prev) = blocked_conn(conn, &job.job_id)? {
                return Ok(TxOutcome::Rollback(Some(format!("历史状态：{prev}"))));
            }
            if let Some(max_attempts) = limit {
                if attempts_today_conn(conn)? >= max_attempts {
                    return Ok(TxOutcome::Rollback(Some("今日发送上限".to_string())));
                }
            }
            let ts = now_iso();
            let d = today_iso();
            conn.execute(
                "INSERT INTO deliveries(job_id,run_id,status,message,note,attempted_day,created_at,updated_at) \
                 VALUES(?1,?2,'sending',?3,'发送前已登记',?4,?5,?6) \
                 ON CONFLICT(job_id) DO UPDATE SET run_id=excluded.run_id,status=excluded.status,\
                 message=excluded.message,note=excluded.note,attempted_day=excluded.attempted_day,\
                 updated_at=excluded.updated_at",
                params![job.job_id, run_id, message, d, ts, ts],
            )
            .map_err(storage_err)?;
            conn.execute(
                "INSERT INTO events(time,run_id,level,kind,job_id,message) \
                 VALUES(?1,?2,'INFO','send_reserved',?3,'预占发送名额')",
                params![ts, run_id, job.job_id],
            )
            .map_err(storage_err)?;
            conn.execute(
                "DELETE FROM delivery_expectations WHERE job_id=?1",
                params![job.job_id],
            )
            .map_err(storage_err)?;
            if let Some(expected) = expected_message {
                conn.execute(
                    "INSERT INTO delivery_expectations(job_id,message) VALUES(?1,?2)",
                    params![job.job_id, expected],
                )
                .map_err(storage_err)?;
            }
            conn.execute(
                "UPDATE run_job_details SET delivery_status='sending',message=?1,note='发送前已登记',updated_at=?2 \
                 WHERE run_id=?3 AND job_id=?4",
                params![message, ts, run_id, job.job_id],
            )
            .map_err(storage_err)?;
            Ok(TxOutcome::Commit(None))
        })
    }

    pub fn settle_delivery(
        &self,
        job_id: &str,
        status: &str,
        note: &str,
        message: Option<&str>,
    ) -> Result<(), KuraError> {
        if !DELIVERY_STATES.contains(&status) {
            return Err(KuraError::Config("非法投递状态".into()));
        }
        let conn = self.lock_conn()?;
        settle_delivery_conn(&conn, job_id, status, note, message)
    }

    pub fn mark_contacted(&self, job: &Job, run_id: &str) -> Result<(), KuraError> {
        let conn = self.lock_conn()?;
        let ts = now_iso();
        conn.execute(
            "INSERT INTO deliveries(job_id,run_id,status,message,note,attempted_day,created_at,updated_at) \
             VALUES(?1,?2,'contacted','','网页显示已沟通',NULL,?3,?4) \
             ON CONFLICT(job_id) DO NOTHING",
            params![job.job_id, run_id, ts, ts],
        )
        .map_err(storage_err)?;
        conn.execute(
            "UPDATE run_job_details SET delivery_status='contacted',note='网页显示已沟通',updated_at=?1 \
             WHERE run_id=?2 AND job_id=?3",
            params![ts, run_id, job.job_id],
        )
        .map_err(storage_err)?;
        Ok(())
    }

    pub fn resolve_delivery(
        &self,
        job_id: &str,
        status: &str,
        note: &str,
    ) -> Result<(), KuraError> {
        if !matches!(status, "sent" | "not_sent") {
            return Err(KuraError::Config("只能人工核实为 sent 或 not_sent".into()));
        }
        let conn = self.lock_conn()?;
        let current: Option<String> = conn
            .query_row(
                "SELECT status FROM deliveries WHERE job_id=?1",
                params![job_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage_err)?;
        if !matches!(
            current.as_deref(),
            Some("unknown" | "partial" | "sending")
        ) {
            return Err(KuraError::Config(
                "只能核实 sending / unknown / partial 记录".into(),
            ));
        }
        settle_delivery_conn(&conn, job_id, status, &format!("人工核实：{note}"), None)?;
        let scan_next = if status == "not_sent" { "retry" } else { "done" };
        conn.execute(
            "UPDATE scan_jobs SET state=?1 WHERE job_id=?2",
            params![scan_next, job_id],
        )
        .map_err(storage_err)?;
        let ts = now_iso();
        conn.execute(
            "UPDATE scan_sessions SET updated_at=?1 WHERE id IN (SELECT scan_id FROM scan_jobs WHERE job_id=?2)",
            params![ts, job_id],
        )
        .map_err(storage_err)?;
        record_event_conn(
            &conn,
            None,
            "INFO",
            "manual_resolve",
            &format!("人工核实为 {status}：{note}"),
            Some(job_id),
        )?;
        Ok(())
    }

    pub fn expected_delivery_message(&self, job_id: &str) -> Result<Option<String>, KuraError> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT message FROM delivery_expectations WHERE job_id=?1",
            params![job_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(storage_err)
    }

    /// Confirmed 51job applications can also be inspected without replacing
    /// their original receipt. Use the identity captured at reservation time.
    pub fn verification_target(&self, job_id: &str) -> Result<(Job, String), KuraError> {
        if job_id.starts_with("job51:") {
            let conn = self.lock_conn()?;
            let original: Option<(String, String)> = conn
                .query_row(
                    "SELECT r.job_json,d.message FROM deliveries d JOIN run_job_details r \
                 ON d.run_id=r.run_id AND d.job_id=r.job_id \
                 WHERE d.job_id=?1 AND d.attempted_day IS NOT NULL \
                 AND d.status IN ('sent','resume_sent','partial','unknown') LIMIT 1",
                    params![job_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(storage_err)?;
            if let Some((data, message)) = original {
                let job: Job = serde_json::from_str(&data).map_err(storage_err)?;
                if job.job_id != job_id || job.platform != Platform::Job51 {
                    return Err(KuraError::Config(
                        "前程无忧历史职位标识不一致，未继续核对".into(),
                    ));
                }
                return Ok((job, message));
            }
        }
        self.pending_message(job_id)
    }

    pub fn pending_message(&self, job_id: &str) -> Result<(Job, String), KuraError> {
        let conn = self.lock_conn()?;
        let row: Option<(String, String, String)> = conn
            .query_row(
                "SELECT j.data,d.message,d.status FROM deliveries d JOIN jobs j USING(job_id) WHERE job_id=?1",
                params![job_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(storage_err)?;
        match row {
            Some((data, message, status)) if matches!(status.as_str(), "partial" | "unknown") => {
                let job: Job = serde_json::from_str(&data).map_err(storage_err)?;
                Ok((job, message))
            }
            _ => Err(KuraError::Config("只能核对待处理的历史消息".into())),
        }
    }

    pub fn history(&self, status: Option<&str>, limit: usize) -> Result<Vec<HistoryRow>, KuraError> {
        let conn = self.lock_conn()?;
        let sql = if status.is_some() {
            "SELECT d.job_id,d.run_id,d.status,d.message,d.note,d.attempted_day,d.created_at,d.updated_at,\
             j.title,j.company,j.url,j.location,j.salary,\
             CASE WHEN j.job_id LIKE 'zhaopin:%' THEN 'zhaopin' \
                  WHEN j.job_id LIKE 'liepin:%' THEN 'liepin' \
                  WHEN j.job_id LIKE 'job51:%' THEN 'job51' \
                  WHEN j.job_id LIKE 'job58:%' THEN 'job58' \
                  WHEN j.job_id LIKE 'yupao:%' THEN 'yupao' \
                  ELSE 'boss' END AS platform \
             FROM deliveries d JOIN jobs j USING(job_id) \
             WHERE d.status=?1 ORDER BY d.updated_at DESC LIMIT ?2"
        } else {
            "SELECT d.job_id,d.run_id,d.status,d.message,d.note,d.attempted_day,d.created_at,d.updated_at,\
             j.title,j.company,j.url,j.location,j.salary,\
             CASE WHEN j.job_id LIKE 'zhaopin:%' THEN 'zhaopin' \
                  WHEN j.job_id LIKE 'liepin:%' THEN 'liepin' \
                  WHEN j.job_id LIKE 'job51:%' THEN 'job51' \
                  WHEN j.job_id LIKE 'job58:%' THEN 'job58' \
                  WHEN j.job_id LIKE 'yupao:%' THEN 'yupao' \
                  ELSE 'boss' END AS platform \
             FROM deliveries d JOIN jobs j USING(job_id) \
             ORDER BY d.updated_at DESC LIMIT ?1"
        };
        let mut stmt = conn.prepare(sql).map_err(storage_err)?;
        let mapper = |row: &Row<'_>| {
            Ok(HistoryRow {
                job_id: row.get(0)?,
                run_id: row.get(1)?,
                status: row.get(2)?,
                message: row.get(3)?,
                note: row.get(4)?,
                attempted_day: row.get(5)?,
                created_at: row.get(6)?,
                updated_at: row.get(7)?,
                title: row.get(8)?,
                company: row.get(9)?,
                url: row.get(10)?,
                location: row.get(11)?,
                salary: row.get(12)?,
                platform: row.get(13)?,
            })
        };
        let result = if let Some(st) = status {
            stmt.query_map(params![st, limit as i64], mapper)
                .map_err(storage_err)?
                .collect::<Result<Vec<_>, _>>()
        } else {
            stmt.query_map(params![limit as i64], mapper)
                .map_err(storage_err)?
                .collect::<Result<Vec<_>, _>>()
        };
        result.map_err(storage_err)
    }

    // -------------------------------------------------------------------------
    // Events
    // -------------------------------------------------------------------------

    pub fn record_event(
        &self,
        run_id: Option<&str>,
        level: &str,
        kind: &str,
        message: &str,
        job_id: Option<&str>,
    ) -> Result<i64, KuraError> {
        let conn = self.lock_conn()?;
        record_event_conn(&conn, run_id, level, kind, message, job_id)
    }

    pub fn events(
        &self,
        after: i64,
        limit: usize,
        run_id: Option<&str>,
    ) -> Result<Vec<EventRow>, KuraError> {
        let conn = self.lock_conn()?;
        if let Some(rid) = run_id {
            let mut stmt = conn
                .prepare(
                    "SELECT id,time,run_id,level,kind,job_id,message FROM events \
                     WHERE id>?1 AND run_id=?2 ORDER BY id LIMIT ?3",
                )
                .map_err(storage_err)?;
            let rows = stmt
                .query_map(params![after, rid, limit as i64], row_to_event)
                .map_err(storage_err)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(storage_err)
        } else {
            let mut stmt = conn
                .prepare(
                    "SELECT id,time,run_id,level,kind,job_id,message FROM events \
                     WHERE id>?1 ORDER BY id LIMIT ?2",
                )
                .map_err(storage_err)?;
            let rows = stmt
                .query_map(params![after, limit as i64], row_to_event)
                .map_err(storage_err)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(storage_err)
        }
    }

    /// Filter before limiting so a burst of INFO entries cannot hide older errors.
    pub fn filtered_events(
        &self,
        level: Option<&str>,
        after: Option<&str>,
        query: &str,
        limit: usize,
    ) -> Result<Vec<EventRow>, KuraError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT id,time,run_id,level,kind,job_id,message FROM events \
             WHERE (?1 IS NULL OR lower(level)=lower(?1) OR \
             (lower(?1) IN ('warning','warn') AND lower(level) IN ('warning','warn'))) \
             AND (?2 IS NULL OR time>?2) \
             AND (?3='' OR instr(lower(message),lower(?3))>0 OR instr(lower(kind),lower(?3))>0 \
             OR instr(lower(run_id),lower(?3))>0 OR instr(lower(job_id),lower(?3))>0) \
             ORDER BY time DESC, id DESC LIMIT ?4",
            )
            .map_err(storage_err)?;
        let rows = stmt
            .query_map(params![level, after, query, limit as i64], row_to_event)
            .map_err(storage_err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(storage_err)
    }

    pub fn recent_events(&self, limit: usize) -> Result<Vec<EventRow>, KuraError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT id,time,run_id,level,kind,job_id,message FROM events \
                 ORDER BY id DESC LIMIT ?1",
            )
            .map_err(storage_err)?;
        let mut rows = stmt
            .query_map(params![limit as i64], row_to_event)
            .map_err(storage_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage_err)?;
        rows.reverse();
        Ok(rows)
    }

    // -------------------------------------------------------------------------
    // Track job / skips / matches / business resolutions
    // -------------------------------------------------------------------------

    pub fn track_job(
        &self,
        run_id: &str,
        job: &Job,
        matched: bool,
        sent: bool,
    ) -> Result<(), KuraError> {
        let conn = self.lock_conn()?;
        let ts = now_iso();
        let job_json = serde_json::to_string(job).map_err(storage_err)?;
        conn.execute(
            "INSERT INTO run_job_details(run_id,job_id,job_json,scanned_at,updated_at,matched,sent) \
             VALUES(?1,?2,?3,?4,?5,?6,?7) \
             ON CONFLICT(run_id,job_id) DO UPDATE SET job_json=excluded.job_json,\
             updated_at=excluded.updated_at,matched=MAX(matched,excluded.matched),\
             sent=MAX(sent,excluded.sent)",
            params![run_id, job.job_id, job_json, ts, ts, i64::from(matched), i64::from(sent)],
        )
        .map_err(storage_err)?;
        sync_scan_job_conn(&conn, run_id, &job.job_id)
    }

    pub fn track_message(
        &self,
        run_id: &str,
        job_id: &str,
        message: &str,
    ) -> Result<(), KuraError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE run_job_details SET message=?1,updated_at=?2 WHERE run_id=?3 AND job_id=?4",
            params![message, now_iso(), run_id, job_id],
        )
        .map_err(storage_err)?;
        Ok(())
    }

    pub fn record_skip(
        &self,
        run_id: &str,
        job: &Job,
        code: &str,
        reason: &str,
        rule: &Value,
    ) -> Result<(), KuraError> {
        if SkipCode::from_str(code).is_err() {
            return Err(KuraError::Config("未知的跳过原因".into()));
        }
        let conn = self.lock_conn()?;
        let ts = now_iso();
        let rule_json = serde_json::to_string(rule).map_err(storage_err)?;
        let job_json = serde_json::to_string(job).map_err(storage_err)?;
        conn.execute(
            "INSERT INTO job_skips(run_id,job_id,reason_code,reason,rule_json,job_json,time) \
             VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![run_id, job.job_id, code, reason, rule_json, job_json, ts],
        )
        .map_err(storage_err)?;
        conn.execute(
            "UPDATE run_job_details SET skipped=1,skip_reason=?1,reason_code=?2,updated_at=?3 \
             WHERE run_id=?4 AND job_id=?5",
            params![reason, code, ts, run_id, job.job_id],
        )
        .map_err(storage_err)?;
        Ok(())
    }

    pub fn skip_summary(&self, run_id: &str) -> Result<Vec<SkipSummaryRow>, KuraError> {
        let conn = self.lock_conn()?;
        skip_summary_conn(&conn, run_id)
    }

    pub fn record_match(
        &self,
        run_id: &str,
        job: &Job,
        review: &Value,
        input_hash: &str,
    ) -> Result<(), KuraError> {
        let conn = self.lock_conn()?;
        let job_json = serde_json::to_string(job).map_err(storage_err)?;
        let review_json = serde_json::to_string(review).map_err(storage_err)?;
        conn.execute(
            "INSERT INTO job_matches(run_id,job_id,job_json,review_json,input_hash,time) \
             VALUES(?1,?2,?3,?4,?5,?6)",
            params![run_id, job.job_id, job_json, review_json, input_hash, now_iso()],
        )
        .map_err(storage_err)?;
        Ok(())
    }

    /// Look up a cached AI match decision within the 3-day TTL window.
    pub fn cached_match(&self, input_hash: &str) -> Result<Option<Value>, KuraError> {
        let conn = self.lock_conn()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT review_json FROM job_matches \
                 WHERE input_hash=?1 AND julianday(time)>julianday('now','-3 days') \
                 ORDER BY id DESC LIMIT 1",
                params![input_hash],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage_err)?;
        let Some(text) = raw else { return Ok(None) };
        let review: Value = serde_json::from_str(&text).map_err(storage_err)?;
        let stage = review.get("stage").and_then(Value::as_str);
        let decision = review.get("decision").and_then(Value::as_str);
        if stage == Some("ai") && matches!(decision, Some("matched" | "rejected")) {
            let mut filtered = Map::new();
            for key in ["decision", "matched_role", "reason", "evidence", "business"] {
                if let Some(val) = review.get(key) {
                    filtered.insert(key.to_string(), val.clone());
                }
            }
            return Ok(Some(Value::Object(filtered)));
        }
        Ok(None)
    }

    pub fn business_resolution(
        &self,
        input_hash: &str,
    ) -> Result<Option<BusinessResolution>, KuraError> {
        let conn = self.lock_conn()?;
        business_resolution_conn(&conn, input_hash)
    }

    pub fn resolve_business(
        &self,
        run_id: &str,
        match_id: i64,
        decision: &str,
    ) -> Result<Option<BusinessResolution>, KuraError> {
        if !matches!(decision, "approved" | "dismissed" | "clear") {
            return Err(KuraError::Config("无效的业务核对操作".into()));
        }
        let conn = self.lock_conn()?;
        let row: Option<(String, String, String, String)> = conn
            .query_row(
                "SELECT job_id,input_hash,review_json,job_json FROM job_matches \
                 WHERE run_id=?1 AND id=?2",
                params![run_id, match_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(storage_err)?;
        let Some((job_id, input_hash, review_raw, job_raw)) = row else {
            return Err(KuraError::Config("此记录不能人工确认，请重新预览岗位".into()));
        };
        if input_hash.is_empty() {
            return Err(KuraError::Config("此记录不能人工确认，请重新预览岗位".into()));
        }
        let review: Value = serde_json::from_str(&review_raw).map_err(storage_err)?;
        let job: Value = serde_json::from_str(&job_raw).map_err(storage_err)?;
        let platform = job.get("platform").and_then(Value::as_str).unwrap_or("boss");
        let stage = review.get("stage").and_then(Value::as_str);
        let biz_decision = review
            .get("business")
            .and_then(|b| b.get("decision"))
            .and_then(Value::as_str);
        let review_decision = review.get("decision").and_then(Value::as_str);

        if platform != "boss"
            || stage != Some("ai")
            || biz_decision != Some("uncertain")
            || review_decision == Some("rejected")
        {
            return Err(KuraError::Config("仅能处理业务信息不足的 BOSS 岗位".into()));
        }
        if decision == "approved" && review_decision != Some("matched") {
            return Err(KuraError::Config(
                "岗位职责未确认符合，不能仅确认业务后放行".into(),
            ));
        }
        if decision != "clear" && blocked_conn(&conn, &job_id)?.is_some() {
            return Err(KuraError::Config(
                "此岗位已有沟通或待核对发送记录，无需重新确认业务".into(),
            ));
        }
        if decision == "clear" {
            conn.execute(
                "DELETE FROM business_resolutions WHERE input_hash=?1",
                params![input_hash],
            )
            .map_err(storage_err)?;
            record_event_conn(
                &conn,
                Some(run_id),
                "INFO",
                "business_manual",
                "已撤销人工业务核对，后续按原文重新判断",
                Some(&job_id),
            )?;
            return Ok(None);
        }
        let ts = now_iso();
        conn.execute(
            "INSERT INTO business_resolutions(input_hash,decision,time) VALUES(?1,?2,?3) \
             ON CONFLICT(input_hash) DO UPDATE SET decision=excluded.decision,time=excluded.time",
            params![input_hash, decision, ts],
        )
        .map_err(storage_err)?;
        let msg = if decision == "approved" {
            "已人工确认业务符合，后续任务仍需核对其他条件"
        } else {
            "已将业务待核对岗位标记为暂不考虑"
        };
        record_event_conn(
            &conn,
            Some(run_id),
            "INFO",
            "business_manual",
            msg,
            Some(&job_id),
        )?;
        business_resolution_conn(&conn, &input_hash)
    }

    // -------------------------------------------------------------------------
    // Greetings & greeting settings
    // -------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn record_greeting(
        &self,
        greeting_id: &str,
        run_id: &str,
        job: &Job,
        mode: &str,
        resume_revision: &str,
        resume_name: &str,
        profile: &ResumeProfile,
        config: &Config,
        input_hash: &str,
    ) -> Result<(), KuraError> {
        let conn = self.lock_conn()?;
        upsert_job_conn(&conn, job)?;
        let ts = now_iso();
        let job_json = serde_json::to_string(job).map_err(storage_err)?;
        let profile_json = serde_json::to_string(profile).map_err(storage_err)?;
        conn.execute(
            "INSERT INTO greetings(id,run_id,job_id,mode,title,company,job_json,\
             resume_revision,resume_name,profile_json,model,instructions,input_hash,created_at,updated_at) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
            params![
                greeting_id,
                run_id,
                job.job_id,
                mode,
                job.title,
                job.company,
                job_json,
                resume_revision,
                resume_name,
                profile_json,
                config.llm.model,
                config.message.instructions,
                input_hash,
                ts,
                ts
            ],
        )
        .map_err(storage_err)?;
        Ok(())
    }

    pub fn cached_greeting(
        &self,
        job_id: &str,
        input_hash: &str,
    ) -> Result<Option<Value>, KuraError> {
        let conn = self.lock_conn()?;
        let row: Option<(String, String, String)> = conn
            .query_row(
                "SELECT id,message,evidence_json FROM greetings \
                 WHERE job_id=?1 AND input_hash=?2 AND status='generated' AND message<>'' \
                 ORDER BY rowid DESC LIMIT 1",
                params![job_id, input_hash],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(storage_err)?;
        match row {
            Some((id, message, evidence_raw)) => {
                let evidence: Value =
                    serde_json::from_str(&evidence_raw).unwrap_or_else(|_| json!([]));
                Ok(Some(json!({
                    "id": id,
                    "message": message,
                    "evidence_json": evidence,
                })))
            }
            None => Ok(None),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finish_greeting(
        &self,
        greeting_id: &str,
        status: &str,
        message: &str,
        usage: Option<&Value>,
        note: &str,
        reused_from: &str,
        evidence: Option<&Value>,
    ) -> Result<(), KuraError> {
        if !matches!(status, "generated" | "failed" | "stopped") {
            return Err(KuraError::Config("无效的招呼生成状态".into()));
        }
        let conn = self.lock_conn()?;
        let usage_json = serde_json::to_string(usage.unwrap_or(&json!({}))).map_err(storage_err)?;
        let evidence_json =
            serde_json::to_string(evidence.unwrap_or(&json!([]))).map_err(storage_err)?;
        conn.execute(
            "UPDATE greetings SET status=?1,message=?2,usage=?3,note=?4,reused_from=?5,\
             updated_at=?6,evidence_json=?7 WHERE id=?8 AND status='generating'",
            params![
                status,
                message,
                usage_json,
                note,
                reused_from,
                now_iso(),
                evidence_json,
                greeting_id
            ],
        )
        .map_err(storage_err)?;
        Ok(())
    }

    pub fn skip_greeting(
        &self,
        run_id: &str,
        job_id: &str,
        note: &str,
    ) -> Result<(), KuraError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE greetings SET delivery_status='not_sent',delivery_note=?1,updated_at=?2 \
             WHERE run_id=?3 AND job_id=?4 AND mode='send' AND status='generated' AND delivery_status=''",
            params![note, now_iso(), run_id, job_id],
        )
        .map_err(storage_err)?;
        Ok(())
    }

    pub fn settle_greeting(
        &self,
        run_id: &str,
        job_id: &str,
        status: &str,
        note: &str,
    ) -> Result<(), KuraError> {
        if !matches!(status, "sent" | "unknown" | "not_sent") {
            return Err(KuraError::Config("无效的招呼发送状态".into()));
        }
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE greetings SET delivery_status=?1,delivery_note=?2,updated_at=?3 \
             WHERE run_id=?4 AND job_id=?5 AND mode='send' AND status='generated' AND delivery_status=''",
            params![status, note, now_iso(), run_id, job_id],
        )
        .map_err(storage_err)?;
        Ok(())
    }

    pub fn finish_greetings(&self, run_id: Option<&str>, note: &str) -> Result<(), KuraError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE greetings SET delivery_status='not_sent',delivery_note=?1,updated_at=?2 \
             WHERE mode='send' AND status='generated' AND delivery_status='' AND (?3 IS NULL OR run_id=?3)",
            params![note, now_iso(), run_id],
        )
        .map_err(storage_err)?;
        Ok(())
    }

    pub fn greeting(&self, greeting_id: &str) -> Result<GreetingRecord, KuraError> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT id,run_id,job_id,mode,title,company,job_json,resume_revision,resume_name,\
             profile_json,model,instructions,input_hash,reused_from,message,usage,status,note,\
             delivery_status,delivery_note,created_at,updated_at,evidence_json \
             FROM greetings WHERE id=?1",
            params![greeting_id],
            |r| {
                let job_raw: String = r.get(6)?;
                let profile_raw: String = r.get(9)?;
                let usage_raw: String = r.get(15)?;
                let evidence_raw: String = r.get(22)?;
                Ok(GreetingRecord {
                    id: r.get(0)?,
                    run_id: r.get(1)?,
                    job_id: r.get(2)?,
                    mode: r.get(3)?,
                    title: r.get(4)?,
                    company: r.get(5)?,
                    job_json: serde_json::from_str(&job_raw).unwrap_or(Value::Null),
                    resume_revision: r.get(7)?,
                    resume_name: r.get(8)?,
                    profile_json: serde_json::from_str(&profile_raw).unwrap_or(Value::Null),
                    model: r.get(10)?,
                    instructions: r.get(11)?,
                    input_hash: r.get(12)?,
                    reused_from: r.get(13)?,
                    message: r.get(14)?,
                    usage: serde_json::from_str(&usage_raw).unwrap_or_else(|_| json!({})),
                    status: r.get(16)?,
                    note: r.get(17)?,
                    delivery_status: r.get(18)?,
                    delivery_note: r.get(19)?,
                    created_at: r.get(20)?,
                    updated_at: r.get(21)?,
                    evidence_json: serde_json::from_str(&evidence_raw).unwrap_or_else(|_| json!([])),
                })
            },
        )
        .optional()
        .map_err(storage_err)?
        .ok_or_else(|| KuraError::Storage("招呼记录不存在".into()))
    }

    pub fn greetings_overview(&self) -> Result<GreetingsOverview, KuraError> {
        let conn = self.lock_conn()?;
        let (total, updated_at): (i64, String) = conn
            .query_row(
                "SELECT COUNT(*),COALESCE(MAX(updated_at),'') FROM greetings",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(storage_err)?;
        let mut stmt = conn
            .prepare("SELECT status,delivery_status,COUNT(*) FROM greetings GROUP BY status,delivery_status")
            .map_err(storage_err)?;
        let revision = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(storage_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage_err)?;
        Ok(GreetingsOverview {
            total,
            updated_at,
            revision,
        })
    }

    pub fn greeting_history(&self, cursor: i64, limit: usize) -> Result<DiagnosticsPage, KuraError> {
        let cursor = cursor.max(0);
        let limit = limit.clamp(1, 100);
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT rowid AS cursor,id,job_id,title,company,mode,model,status,note,\
                 delivery_status,delivery_note,reused_from,created_at,updated_at \
                 FROM greetings WHERE (?1=0 OR rowid<?1) ORDER BY rowid DESC LIMIT ?2",
            )
            .map_err(storage_err)?;
        let mut rows: Vec<(i64, Value)> = stmt
            .query_map(params![cursor, (limit + 1) as i64], |r| {
                let row_cursor: i64 = r.get(0)?;
                Ok((
                    row_cursor,
                    json!({
                        "cursor": row_cursor,
                        "id": r.get::<_, String>(1)?,
                        "job_id": r.get::<_, String>(2)?,
                        "title": r.get::<_, String>(3)?,
                        "company": r.get::<_, String>(4)?,
                        "mode": r.get::<_, String>(5)?,
                        "model": r.get::<_, String>(6)?,
                        "status": r.get::<_, String>(7)?,
                        "note": r.get::<_, String>(8)?,
                        "delivery_status": r.get::<_, String>(9)?,
                        "delivery_note": r.get::<_, String>(10)?,
                        "reused_from": r.get::<_, String>(11)?,
                        "created_at": r.get::<_, String>(12)?,
                        "updated_at": r.get::<_, String>(13)?,
                    }),
                ))
            })
            .map_err(storage_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage_err)?;
        let has_more = rows.len() > limit;
        if has_more {
            rows.truncate(limit);
        }
        let next_cursor = if has_more {
            rows.last().map(|(c, _)| *c)
        } else {
            None
        };
        Ok(DiagnosticsPage {
            items: rows.into_iter().map(|(_, v)| v).collect(),
            next_cursor,
        })
    }

    pub fn greeting_settings(&self, platform: &str) -> Result<Value, KuraError> {
        let conn = self.lock_conn()?;
        let data: Option<String> = conn
            .query_row(
                "SELECT data FROM greeting_settings WHERE platform=?1",
                params![platform],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage_err)?;
        match data {
            Some(raw) => serde_json::from_str(&raw).map_err(storage_err),
            None => Ok(json!({})),
        }
    }

    pub fn save_greeting_settings(&self, platform: &str, data: &Value) -> Result<(), KuraError> {
        let conn = self.lock_conn()?;
        let raw = serde_json::to_string(data).map_err(storage_err)?;
        conn.execute(
            "INSERT INTO greeting_settings(platform,data) VALUES(?1,?2) \
             ON CONFLICT(platform) DO UPDATE SET data=excluded.data",
            params![platform, raw],
        )
        .map_err(storage_err)?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Replies & auto-reply checks
    // -------------------------------------------------------------------------

    pub fn reply_job(&self, job_id: &str) -> Result<Job, KuraError> {
        let conn = self.lock_conn()?;
        let data: Option<String> = conn
            .query_row(
                "SELECT j.data FROM jobs j LEFT JOIN deliveries d USING(job_id) \
                 LEFT JOIN reply_members m USING(job_id) WHERE j.job_id=?1 \
                 AND (d.status IN ('sent','resume_sent','contacted','partial','unknown') OR m.job_id IS NOT NULL)",
                params![job_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage_err)?;
        let raw = data.ok_or_else(|| {
            KuraError::Config("请选择已沟通的职位，或先扫描网站中的会话".into())
        })?;
        let mut job: Job = serde_json::from_str(&raw).map_err(storage_err)?;
        if job.platform == Platform::Zhaopin {
            let original:Option<String> = conn.query_row(
                "SELECT message FROM deliveries WHERE job_id=?1 AND status IN ('sent','resume_sent') \
                 AND attempted_day IS NOT NULL AND length(trim(message))>0",
                params![job_id], |r| r.get(0)
            ).optional().map_err(storage_err)?;
            let message = original
                .ok_or_else(|| KuraError::Config("智联只能读取有原招呼记录的已确认投递".into()))?;
            job.extra.insert(
                "originalGreetingDigest".into(),
                json!(hex::encode(Sha256::digest(message.trim().as_bytes()))),
            );
        }
        if !job.platform.supports_reply() {
            return Err(KuraError::Config("此平台尚不支持消息回复".into()));
        }
        Ok(job)
    }

    pub fn mark_reply_contact(&self, job: &Job) -> Result<(), KuraError> {
        if !job.platform.supports_reply() {
            return Err(KuraError::Config("此平台暂不支持消息联系人".into()));
        }
        for platform in [
            Platform::Zhaopin,
            Platform::Liepin,
            Platform::Job51,
            Platform::Job58,
            Platform::Yupao,
        ] {
            let prefix = format!("{}:", platform.as_str());
            if (job.platform == platform) != job.job_id.starts_with(&prefix) {
                return Err(KuraError::Config("消息联系人的平台与职位不一致".into()));
            }
        }
        let conn = self.lock_conn()?;
        let mut merged = job.clone();
        merged.extra.remove("originalGreetingDigest");
        let known: Option<String> = conn
            .query_row(
                "SELECT data FROM jobs WHERE job_id=?1",
                params![job.job_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage_err)?;
        if let Some(raw) = known {
            if let Ok(prev) = serde_json::from_str::<Job>(&raw) {
                if merged.location.is_empty() {
                    merged.location = prev.location;
                }
                if merged.salary.is_empty() {
                    merged.salary = prev.salary;
                }
                if merged.experience.is_empty() {
                    merged.experience = prev.experience;
                }
                if merged.education.is_empty() {
                    merged.education = prev.education;
                }
                if merged.tags.is_empty() {
                    merged.tags = prev.tags;
                }
                if merged.description.is_empty() {
                    merged.description = prev.description;
                }
            }
        }
        upsert_job_conn(&conn, &merged)?;
        conn.execute(
            "INSERT INTO reply_members(job_id,last_seen_at) VALUES(?1,?2) \
             ON CONFLICT(job_id) DO UPDATE SET last_seen_at=excluded.last_seen_at",
            params![merged.job_id, now_iso()],
        )
        .map_err(storage_err)?;
        Ok(())
    }

    pub fn reply_contacts(&self, platform: Option<&str>) -> Result<Vec<Value>, KuraError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT j.data,COALESCE(m.last_seen_at,d.updated_at) AS updated_at,\
                 c.saved_at AS conversation_saved_at, \
                 CASE WHEN d.status IN ('sent','resume_sent') AND d.attempted_day IS NOT NULL THEN 1 ELSE 0 END, \
                 CASE WHEN json_extract(c.context_json,'$.canReply')=1 THEN a.status END \
                 FROM jobs j LEFT JOIN deliveries d USING(job_id) \
                 LEFT JOIN reply_members m USING(job_id) \
                 LEFT JOIN reply_conversations c ON c.job_id=j.job_id \
                   AND c.contact_id=CASE WHEN json_extract(j.data,'$.platform')='liepin' \
                   THEN COALESCE(json_extract(j.data,'$.reply_contact_id'),'') ELSE '' END \
                 LEFT JOIN auto_reply_checks a ON a.job_id=j.job_id AND a.context_hash=COALESCE(\
                   NULLIF(json_extract(c.context_json,'$.replyKey'),''),json_extract(c.context_json,'$.fingerprint')) \
                 WHERE (j.job_id NOT LIKE 'zhaopin:%' OR (d.status IN ('sent','resume_sent') \
                    AND d.attempted_day IS NOT NULL AND length(trim(d.message))>0)) \
                 AND (?1 IS NULL OR COALESCE(json_extract(j.data,'$.platform'),'boss')=?1) \
                 AND (d.status IN ('sent','resume_sent','contacted','partial','unknown') OR m.job_id IS NOT NULL) \
                 ORDER BY updated_at DESC LIMIT 500",
            )
            .map_err(storage_err)?;
        let rows = stmt
            .query_map(params![platform], |r| {
                let raw: String = r.get(0)?;
                let updated_at: Option<String> = r.get(1)?;
                let saved_at: Option<String> = r.get(2)?;
                Ok((
                    raw,
                    updated_at,
                    saved_at,
                    r.get::<_, bool>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            })
            .map_err(storage_err)?;
        let mut out = Vec::new();
        for item in rows {
            let (raw, updated_at, saved_at, confirmed, check_status) = item.map_err(storage_err)?;
            let data: Value = serde_json::from_str(&raw).map_err(storage_err)?;
            out.push(json!({
                "job_id": data.get("job_id").and_then(Value::as_str).unwrap_or(""),
                "title": data.get("title").and_then(Value::as_str).unwrap_or(""),
                "company": data.get("company").and_then(Value::as_str).unwrap_or(""),
                "recruiter": data.get("recruiter").and_then(Value::as_str).unwrap_or(""),
                "reply_contact_id": data.get("reply_contact_id").and_then(Value::as_str).unwrap_or(""),
                "updated_at": updated_at,
                "platform": data.get("platform").and_then(Value::as_str).unwrap_or("boss"),
                "conversation_saved_at": saved_at,
                "check_status": check_status,
                "url": data.get("url").and_then(Value::as_str).unwrap_or(""),
                "confirmed": confirmed,
            }));
        }
        Ok(out)
    }

    pub fn save_reply_conversation(
        &self,
        job: &Job,
        context: &Value,
    ) -> Result<Option<String>, KuraError> {
        let has_messages = context
            .get("messages")
            .and_then(Value::as_array)
            .is_some_and(|arr| !arr.is_empty());
        if !has_messages {
            // A temporarily empty/loading webpage must not erase an earlier read.
            return Ok(None);
        }
        let contact_id = if job.platform == Platform::Liepin {
            job.reply_contact_id.as_str()
        } else {
            ""
        };
        let saved_at = now_millis_iso();
        let context_json = serde_json::to_string(context).map_err(storage_err)?;
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO reply_conversations(job_id,contact_id,context_json,saved_at) \
             VALUES(?1,?2,?3,?4) \
             ON CONFLICT(job_id,contact_id) DO UPDATE SET \
             context_json=excluded.context_json,saved_at=excluded.saved_at",
            params![job.job_id, contact_id, context_json, saved_at],
        )
        .map_err(storage_err)?;
        Ok(Some(saved_at))
    }

    pub fn reply_conversation(
        &self,
        job_id: &str,
        platform: &str,
    ) -> Result<Option<Value>, KuraError> {
        let job = self.reply_job(job_id)?;
        if job.platform.as_str() != platform {
            return Err(KuraError::Config(
                "所选会话与当前平台不一致，请重新选择".into(),
            ));
        }
        let contact_id = if platform == "liepin" {
            job.reply_contact_id.as_str()
        } else {
            ""
        };
        let conn = self.lock_conn()?;
        let direct: Option<(String, String)> = conn
            .query_row(
                "SELECT context_json,saved_at FROM reply_conversations WHERE job_id=?1 AND contact_id=?2",
                params![job_id, contact_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(storage_err)?;
        let has_direct = direct.is_some();
        let candidates = if let Some(pair) = direct {
            vec![pair]
        } else {
            let mut stmt = conn
                .prepare(
                    "SELECT context,updated_at AS saved_at FROM auto_reply_checks WHERE job_id=?1 \
                     UNION ALL SELECT context,updated_at AS saved_at FROM replies WHERE job_id=?1 \
                     ORDER BY saved_at DESC LIMIT 20",
                )
                .map_err(storage_err)?;
            let rows = stmt
                .query_map(params![job_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(storage_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(storage_err)?;
            rows
        };

        for (ctx_raw, saved_at) in candidates {
            let context: Value = serde_json::from_str(&ctx_raw).map_err(storage_err)?;
            let Some(messages) = context.get("messages").and_then(Value::as_array) else {
                continue;
            };
            if messages.is_empty() {
                continue;
            }
            if !has_direct && platform == "liepin" {
                let key = compute_reply_key(messages);
                let expected = hex::encode(Sha256::digest(
                    format!("{job_id}:{contact_id}:{key}").as_bytes(),
                ));
                if context.get("replyKey").and_then(Value::as_str) != Some(expected.as_str()) {
                    continue;
                }
            }
            return Ok(Some(json!({
                "jobId": job_id,
                "platform": platform,
                "contactId": contact_id,
                "context": context,
                "savedAt": saved_at,
            })));
        }
        Ok(None)
    }

    pub fn reply(&self, reply_id: &str) -> Result<Value, KuraError> {
        let conn = self.lock_conn()?;
        get_reply_conn(&conn, reply_id)
    }

    /// Use confirmed replies even if the platform only renders a sliding history.
    pub fn confirmed_reply_texts(&self, job_id: &str) -> Result<Vec<String>, KuraError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT DISTINCT message FROM replies WHERE job_id=?1 AND status='sent' AND message<>''"
        ).map_err(storage_err)?;
        let rows = stmt
            .query_map(params![job_id], |row| row.get(0))
            .map_err(storage_err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(storage_err)
    }

    /// A fresh explicit check may retry a failed model response only if
    /// nothing was ever drafted or reserved for this same turn.
    pub fn reply_record_exists(
        &self,
        job_id: &str,
        fingerprint: &str,
        key: &str,
    ) -> Result<bool, KuraError> {
        self.lock_conn()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM replies WHERE job_id=?1 AND \
                (context_hash=?2 OR (?3<>'' AND json_extract(context,'$.replyKey')=?3)))",
                params![job_id, fingerprint, key],
                |r| r.get(0),
            )
            .map_err(storage_err)
    }

    pub fn draft_reply(&self, job_id: &str, fingerprint: &str) -> Result<Option<Value>, KuraError> {
        let conn = self.lock_conn()?;
        let id: Option<String> = conn.query_row(
            "SELECT id FROM replies WHERE job_id=?1 AND context_hash=?2 AND status='draft'",
            params![job_id, fingerprint],
            |row| row.get(0),
        ).optional().map_err(storage_err)?;
        id.map(|id| get_reply_conn(&conn, &id)).transpose()
    }

    pub fn reply_history(
        &self,
        limit: usize,
        platform: Option<&str>,
    ) -> Result<Vec<Value>, KuraError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT r.id,r.job_id,r.model,r.message,r.status,r.note,r.source,r.usage,\
                 r.created_at,r.updated_at,j.title,j.company,\
                 COALESCE(json_extract(j.data,'$.platform'),'boss') AS platform \
                 FROM replies r JOIN jobs j USING(job_id) \
                 WHERE (?1 IS NULL OR COALESCE(json_extract(j.data,'$.platform'),'boss')=?1) \
                 ORDER BY r.rowid DESC LIMIT ?2",
            )
            .map_err(storage_err)?;
        let rows = stmt
            .query_map(params![platform, limit as i64], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "job_id": r.get::<_, String>(1)?,
                    "model": r.get::<_, String>(2)?,
                    "message": r.get::<_, String>(3)?,
                    "status": r.get::<_, String>(4)?,
                    "note": r.get::<_, String>(5)?,
                    "source": r.get::<_, String>(6)?,
                    "usage": r.get::<_, String>(7)?,
                    "created_at": r.get::<_, String>(8)?,
                    "updated_at": r.get::<_, String>(9)?,
                    "title": r.get::<_, String>(10)?,
                    "company": r.get::<_, String>(11)?,
                    "platform": r.get::<_, String>(12)?,
                }))
            })
            .map_err(storage_err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(storage_err)
    }

    pub fn check_reply_pending(&self, job_id: &str) -> Result<(), KuraError> {
        let conn = self.lock_conn()?;
        check_reply_pending_conn(&conn, job_id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn save_reply(
        &self,
        reply_id: &str,
        job_id: &str,
        context: &Value,
        model: &str,
        message: &str,
        source: &str,
        usage: Option<&Value>,
    ) -> Result<Value, KuraError> {
        if !matches!(source, "manual" | "auto") {
            return Err(KuraError::Config("无效的回复来源".into()));
        }
        let fingerprint = context
            .get("fingerprint")
            .and_then(Value::as_str)
            .ok_or_else(|| KuraError::Config("会话上下文缺少 fingerprint".into()))?;
        let conn = self.lock_conn()?;
        check_reply_pending_conn(&conn, job_id)?;
        let old: Option<(String, String)> = conn
            .query_row(
                "SELECT id,status FROM replies WHERE job_id=?1 AND context_hash=?2",
                params![job_id, fingerprint],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(storage_err)?;
        let target_id = if let Some((existing_id, existing_status)) = old {
            if !matches!(existing_status.as_str(), "draft" | "not_sent") {
                return Err(KuraError::Config("这段会话已经回复，未重复生成".into()));
            }
            existing_id
        } else {
            reply_id.to_string()
        };
        let ts = now_iso();
        let ctx_json = serde_json::to_string(context).map_err(storage_err)?;
        let usage_json = serde_json::to_string(usage.unwrap_or(&json!({}))).map_err(storage_err)?;
        conn.execute(
            "INSERT INTO replies(id,job_id,run_id,context_hash,context,model,message,\
             status,note,created_at,updated_at,source,usage) \
             VALUES(?1,?2,NULL,?3,?4,?5,?6,'draft','草稿待确认',?7,?8,?9,?10) \
             ON CONFLICT(id) DO UPDATE SET model=excluded.model,message=excluded.message,\
             context=excluded.context,status='draft',note=excluded.note,\
             updated_at=excluded.updated_at,source=excluded.source,usage=excluded.usage",
            params![
                target_id, job_id, fingerprint, ctx_json, model, message, ts, ts, source, usage_json
            ],
        )
        .map_err(storage_err)?;
        get_reply_conn(&conn, &target_id)
    }

    pub fn reserve_reply(
        &self,
        reply_id: &str,
        run_id: &str,
        message: &str,
        limit: Option<usize>,
    ) -> Result<(), KuraError> {
        self.reserve_reply_with_quota(reply_id, run_id, message, limit, false)
    }

    pub fn reserve_reply_with_quota(
        &self,
        reply_id: &str,
        run_id: &str,
        message: &str,
        limit: Option<usize>,
        independent: bool,
    ) -> Result<(), KuraError> {
        self.with_immediate_tx(|conn| {
            let record = get_reply_conn(conn, reply_id)?;
            if record.get("status").and_then(Value::as_str) != Some("draft") {
                return Err(KuraError::Config("这条回复已处理，未重复发送".into()));
            }
            let job_id = record
                .get("job_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            check_reply_pending_conn(conn, &job_id)?;
            if let Some(max_attempts) = limit.filter(|_| !independent) {
                if attempts_today_conn(conn)? >= max_attempts {
                    return Err(KuraError::Config("今日发送上限（含投递和回复）已达到".into()));
                }
            }
            conn.execute(
                "UPDATE replies SET run_id=?1,message=?2,status='sending',note='回复发送前已登记',updated_at=?3 WHERE id=?4",
                params![run_id, message, now_iso(), reply_id],
            )
            .map_err(storage_err)?;
            record_event_conn(
                conn,
                Some(run_id),
                "INFO",
                if independent { "reply_reserved" } else { "send_reserved" },
                if independent { "已登记独立计数的会话回复" } else { "预占回复发送名额" },
                Some(&job_id),
            )?;
            conn.execute(
                "UPDATE runs SET attempts=attempts+1 WHERE run_id=?1",
                params![run_id],
            ).map_err(storage_err)?;
            Ok(TxOutcome::Commit(()))
        })
    }

    pub fn settle_reply(
        &self,
        reply_id: &str,
        status: &str,
        note: &str,
    ) -> Result<(), KuraError> {
        if !matches!(status, "sent" | "unknown" | "not_sent") {
            return Err(KuraError::Config("无效的回复状态".into()));
        }
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE replies SET status=?1,note=?2,updated_at=?3 WHERE id=?4",
            params![status, note, now_iso(), reply_id],
        )
        .map_err(storage_err)?;
        Ok(())
    }

    pub fn resolve_reply(
        &self,
        reply_id: &str,
        status: &str,
        note: &str,
    ) -> Result<(), KuraError> {
        let trimmed = note.trim();
        if !matches!(status, "sent" | "not_sent")
            || trimmed.is_empty()
            || note.chars().count() > 1000
        {
            return Err(KuraError::Config(
                "请选择核实结果并填写 1–1000 字说明".into(),
            ));
        }
        let conn = self.lock_conn()?;
        let record = get_reply_conn(&conn, reply_id)?;
        if record.get("status").and_then(Value::as_str) != Some("unknown") {
            return Err(KuraError::Config("只能人工核实待核对的回复".into()));
        }
        conn.execute(
            "UPDATE replies SET status=?1,note=?2,updated_at=?3 WHERE id=?4",
            params![status, format!("人工核实：{trimmed}"), now_iso(), reply_id],
        )
        .map_err(storage_err)?;
        let job_id = record.get("job_id").and_then(Value::as_str);
        record_event_conn(
            &conn,
            None,
            "INFO",
            "reply_resolved",
            &format!("回复人工核实为 {status}"),
            job_id,
        )?;
        Ok(())
    }

    pub fn auto_reply_check(
        &self,
        job_id: &str,
        context_hash: &str,
    ) -> Result<Option<Value>, KuraError> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT job_id,context_hash,context,status,note,created_at,updated_at \
             FROM auto_reply_checks WHERE job_id=?1 AND context_hash=?2",
            params![job_id, context_hash],
            |r| {
                Ok(json!({
                    "job_id": r.get::<_, String>(0)?,
                    "context_hash": r.get::<_, String>(1)?,
                    "context": r.get::<_, String>(2)?,
                    "status": r.get::<_, String>(3)?,
                    "note": r.get::<_, String>(4)?,
                    "created_at": r.get::<_, String>(5)?,
                    "updated_at": r.get::<_, String>(6)?,
                }))
            },
        )
        .optional()
        .map_err(storage_err)
    }

    pub fn record_auto_check(
        &self,
        job_id: &str,
        context: &Value,
        status: &str,
        note: &str,
    ) -> Result<(), KuraError> {
        if !matches!(
            status,
            "pending" | "generating" | "sent" | "skipped" | "failed" | "superseded" | "manual"
        ) {
            return Err(KuraError::Config("无效的监控状态".into()));
        }
        let context_hash = context
            .get("replyKey")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                context
                    .get("fingerprint")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            })
            .ok_or_else(|| KuraError::Config("会话上下文缺少 replyKey / fingerprint".into()))?;
        let ctx_json = serde_json::to_string(context).map_err(storage_err)?;
        let ts = now_iso();
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO auto_reply_checks(job_id,context_hash,context,status,note,created_at,updated_at) \
             VALUES(?1,?2,?3,?4,?5,?6,?7) \
             ON CONFLICT(job_id,context_hash) DO UPDATE SET context=excluded.context,\
             status=excluded.status,note=excluded.note,updated_at=excluded.updated_at \
             WHERE auto_reply_checks.status <> 'sent' OR excluded.status='sent'",
            params![job_id, context_hash, ctx_json, status, note, ts, ts],
        )
        .map_err(storage_err)?;
        Ok(())
    }

    pub fn reset_auto_failures(&self, platform: Option<&str>) -> Result<(), KuraError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE auto_reply_checks SET status='pending',updated_at=?1 WHERE status='failed' \
             AND (?2 IS NULL OR job_id IN (SELECT job_id FROM jobs \
                 WHERE COALESCE(json_extract(data,'$.platform'),'boss')=?2))",
            params![now_iso(), platform],
        )
        .map_err(storage_err)?;
        Ok(())
    }

    pub fn reply_events(
        &self,
        limit: usize,
        platform: Option<&str>,
    ) -> Result<Vec<Value>, KuraError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT e.id,e.time,e.run_id,e.level,e.kind,e.job_id,e.message,j.title,j.company \
                 FROM events e LEFT JOIN jobs j USING(job_id) \
                 LEFT JOIN run_diagnostics d ON d.run_id=e.run_id \
                 WHERE (e.kind LIKE 'reply_%' OR e.kind LIKE 'auto_%') \
                 AND (?1 IS NULL OR COALESCE(json_extract(j.data,'$.platform'),\
                     json_extract(d.config_json,'$.platform'),\
                     CASE WHEN e.kind IN ('auto_enabled_liepin','auto_disabled_liepin') \
                     THEN 'liepin' ELSE 'boss' END)=?1) \
                 ORDER BY e.id DESC LIMIT ?2",
            )
            .map_err(storage_err)?;
        let rows = stmt
            .query_map(params![platform, limit as i64], |r| {
                Ok(json!({
                    "id": r.get::<_, i64>(0)?,
                    "time": r.get::<_, String>(1)?,
                    "run_id": r.get::<_, Option<String>>(2)?,
                    "level": r.get::<_, String>(3)?,
                    "kind": r.get::<_, String>(4)?,
                    "job_id": r.get::<_, Option<String>>(5)?,
                    "message": r.get::<_, String>(6)?,
                    "title": r.get::<_, Option<String>>(7)?,
                    "company": r.get::<_, Option<String>>(8)?,
                }))
            })
            .map_err(storage_err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(storage_err)
    }

    // -------------------------------------------------------------------------
    // Cumulative scan sessions
    // -------------------------------------------------------------------------

    pub fn current_scan(&self, config: &Config) -> Result<Option<ScanProgress>, KuraError> {
        let key = scan_key(config);
        let conn = self.lock_conn()?;
        let scan_id: Option<String> = conn
            .query_row(
                "SELECT id FROM scan_sessions WHERE search_key=?1 ORDER BY rowid DESC LIMIT 1",
                params![key],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage_err)?;
        match scan_id {
            Some(id) => scan_progress_conn(&conn, &id).map(Some),
            None => Ok(None),
        }
    }

    pub fn open_scan(&self, config: &Config, restart: bool) -> Result<String, KuraError> {
        let key = scan_key(config);
        let conn = self.lock_conn()?;
        if !restart {
            let prev: Option<String> = conn
                .query_row(
                    "SELECT id FROM scan_sessions WHERE search_key=?1 ORDER BY rowid DESC LIMIT 1",
                    params![key],
                    |r| r.get(0),
                )
                .optional()
                .map_err(storage_err)?;
            if let Some(id) = prev {
                return Ok(id);
            }
        }
        let scan_id = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
        let ts = now_iso();
        conn.execute(
            "INSERT INTO scan_sessions(id,search_key,platform,created_at,updated_at) \
             VALUES(?1,?2,?3,?4,?5)",
            params![scan_id, key, config.platform.as_str(), ts, ts],
        )
        .map_err(storage_err)?;

        if !restart {
            let mut stmt = conn
                .prepare(
                    "SELECT r.run_id,r.mode,d.config_json FROM runs r \
                     JOIN run_diagnostics d USING(run_id) \
                     WHERE r.mode IN ('preview','send') AND r.job_details_version=1 ORDER BY r.rowid",
                )
                .map_err(storage_err)?;
            let runs: Vec<(String, String, String)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_err(storage_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(storage_err)?;
            for (run_id, mode, cfg_raw) in runs {
                let same = serde_json::from_str::<Value>(&cfg_raw)
                    .ok()
                    .and_then(|val| scan_key_from_config_json(&val))
                    .is_some_and(|saved_key| saved_key == key);
                if same {
                    let mut detail_stmt = conn
                        .prepare(
                            "SELECT id,job_id,matched,sent,skipped,delivery_status,reason_code \
                             FROM run_job_details WHERE run_id=?1 ORDER BY id",
                        )
                        .map_err(storage_err)?;
                    let details: Vec<DetailStateRow> = detail_stmt
                        .query_map(params![run_id], |r| {
                            Ok(DetailStateRow {
                                id: r.get(0)?,
                                job_id: r.get(1)?,
                                matched: r.get::<_, i64>(2)? != 0,
                                sent: r.get::<_, i64>(3)? != 0,
                                skipped: r.get::<_, i64>(4)? != 0,
                                delivery_status: r.get(5)?,
                                reason_code: r.get(6)?,
                            })
                        })
                        .map_err(storage_err)?
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(storage_err)?;
                    for detail in details {
                        link_scan_job_conn(&conn, &scan_id, &detail, &mode)?;
                    }
                }
            }
        }
        Ok(scan_id)
    }

    pub fn sync_scan_job(&self, run_id: &str, job_id: &str) -> Result<(), KuraError> {
        let conn = self.lock_conn()?;
        sync_scan_job_conn(&conn, run_id, job_id)
    }

    pub fn scan_states(&self, scan_id: &str) -> Result<BTreeMap<String, String>, KuraError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare("SELECT job_id,state FROM scan_jobs WHERE scan_id=?1")
            .map_err(storage_err)?;
        let rows = stmt
            .query_map(params![scan_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(storage_err)?;
        let mut map = BTreeMap::new();
        for pair in rows {
            let (k, v) = pair.map_err(storage_err)?;
            map.insert(k, v);
        }
        Ok(map)
    }

    pub fn scan_skip_summary(&self, scan_id: &str) -> Result<Vec<SkipSummaryRow>, KuraError> {
        let conn = self.lock_conn()?;
        scan_skip_summary_conn(&conn, scan_id)
    }

    pub fn scan_pending(&self, scan_id: &str, send: bool) -> Result<Vec<Job>, KuraError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT r.job_json FROM scan_jobs s \
                 JOIN run_job_details r ON r.id=s.detail_id \
                 LEFT JOIN deliveries d ON d.job_id=s.job_id \
                 WHERE s.scan_id=?1 AND (s.state='retry' OR (?2=1 AND s.state='ready')) \
                 AND (d.status IS NULL OR d.status='not_sent') ORDER BY s.id",
            )
            .map_err(storage_err)?;
        let rows = stmt
            .query_map(params![scan_id, i64::from(send)], |r| r.get::<_, String>(0))
            .map_err(storage_err)?;
        let mut out = Vec::new();
        for raw in rows {
            let job: Job = serde_json::from_str(&raw.map_err(storage_err)?).map_err(storage_err)?;
            out.push(job);
        }
        Ok(out)
    }

    pub fn scan_progress(&self, scan_id: &str) -> Result<ScanProgress, KuraError> {
        let conn = self.lock_conn()?;
        scan_progress_conn(&conn, scan_id)
    }

    pub fn scan_jobs_page(
        &self,
        scan_id: &str,
        category: &str,
        cursor: i64,
        limit: usize,
    ) -> Result<Value, KuraError> {
        if !matches!(category, "scanned" | "matched" | "sent" | "skipped") {
            return Err(KuraError::Config("无效的统计类别".into()));
        }
        let conn = self.lock_conn()?;
        let progress = scan_progress_conn(&conn, scan_id)?;
        let condition = match category {
            "scanned" => "1".to_string(),
            "sent" => "(d.status IN ('sent','resume_sent') OR (d.status IS NULL AND r.sent=1))".to_string(),
            other => format!("r.{other}=1"),
        };
        let sql = format!(
            "SELECT r.id,r.run_id,r.job_id,r.job_json,r.scanned_at,r.updated_at,r.matched,r.sent,\
             r.skipped,r.delivery_status,r.message,r.note,r.skip_reason,r.reason_code,r.error,\
             s.id AS scan_row_id,t.mode AS run_mode,d.status AS current_status,\
             d.message AS current_message,d.note AS current_note,\
             (SELECT rule_json FROM job_skips k WHERE k.run_id=r.run_id AND k.job_id=r.job_id \
              ORDER BY k.id DESC LIMIT 1) AS skip_rule_json \
             FROM scan_jobs s JOIN run_job_details r ON r.id=s.detail_id \
             JOIN runs t ON t.run_id=r.run_id \
             LEFT JOIN deliveries d ON d.job_id=s.job_id \
             WHERE s.scan_id=?1 AND {condition} AND s.id>?2 ORDER BY s.id LIMIT ?3"
        );
        let mut stmt = conn.prepare(&sql).map_err(storage_err)?;
        let mut rows: Vec<(i64, Value)> = stmt
            .query_map(params![scan_id, cursor, (limit + 1) as i64], |r| {
                let scan_row_id: i64 = r.get(15)?;
                let job_raw: String = r.get(3)?;
                let rule_raw: Option<String> = r.get(20)?;
                let cur_status: Option<String> = r.get(17)?;
                let cur_msg: Option<String> = r.get(18)?;
                let cur_note: Option<String> = r.get(19)?;
                let mut sent_val: i64 = r.get(7)?;
                let mut deliv_status: String = r.get(9)?;
                let mut msg_val: String = r.get(10)?;
                let mut note_val: String = r.get(11)?;
                if let Some(st) = cur_status {
                    sent_val = i64::from(matches!(st.as_str(), "sent" | "resume_sent"));
                    deliv_status = st;
                    msg_val = cur_msg.unwrap_or_default();
                    note_val = cur_note.unwrap_or_default();
                }
                Ok((
                    scan_row_id,
                    json!({
                        "id": scan_row_id,
                        "run_id": r.get::<_, String>(1)?,
                        "job_id": r.get::<_, String>(2)?,
                        "job": serde_json::from_str::<Value>(&job_raw).unwrap_or(Value::Null),
                        "scanned_at": r.get::<_, String>(4)?,
                        "updated_at": r.get::<_, String>(5)?,
                        "matched": r.get::<_, i64>(6)?,
                        "sent": sent_val,
                        "skipped": r.get::<_, i64>(8)?,
                        "delivery_status": deliv_status,
                        "message": msg_val,
                        "note": note_val,
                        "skip_reason": r.get::<_, String>(12)?,
                        "reason_code": r.get::<_, String>(13)?,
                        "error": r.get::<_, String>(14)?,
                        "run_mode": r.get::<_, String>(16)?,
                        "skipRule": serde_json::from_str::<Value>(rule_raw.as_deref().unwrap_or("{}")).unwrap_or_else(|_| json!({})),
                    }),
                ))
            })
            .map_err(storage_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage_err)?;
        let has_more = rows.len() > limit;
        if has_more {
            rows.truncate(limit);
        }
        let next_cursor = if has_more {
            rows.last().map(|(id, _)| *id)
        } else {
            None
        };
        let total = match category {
            "scanned" => progress.scanned,
            "matched" => progress.matched,
            "sent" => progress.sent,
            "skipped" => progress.skipped,
            _ => 0,
        };
        Ok(json!({
            "items": rows.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
            "nextCursor": next_cursor,
            "total": total,
            "reportedCount": total,
            "complete": true,
            "run": progress,
        }))
    }

    // -------------------------------------------------------------------------
    // Diagnostics & run job details
    // -------------------------------------------------------------------------

    pub fn save_run_config(
        &self,
        run_id: &str,
        config: &Config,
        app_version: &str,
    ) -> Result<(), KuraError> {
        // Explicit allowlist: never persist credentials, resume text, or persona in diagnostics.
        let data = json!({
            "platform": config.platform,
            "search": config.search,
            "match": config.match_config,
            "message": { "mode": config.message.mode },
            "run": config.run,
        });
        let raw = serde_json::to_string(&data).map_err(storage_err)?;
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO run_diagnostics(run_id,app_version,config_json) VALUES(?1,?2,?3)",
            params![run_id, app_version, raw],
        )
        .map_err(storage_err)?;
        conn.execute(
            "UPDATE runs SET platform=?1 WHERE run_id=?2",
            params![config.platform.as_str(), run_id],
        )
        .map_err(storage_err)?;
        Ok(())
    }

    pub fn record_job_failure(
        &self,
        run_id: &str,
        job: &Job,
        stage: &str,
        reason: &str,
        status: &str,
        evidence: Option<&Map<String, Value>>,
    ) -> Result<i64, KuraError> {
        let conn = self.lock_conn()?;
        let clipped_reason: String = reason.chars().take(1000).collect();
        conn.execute(
            "UPDATE run_job_details SET error=?1,updated_at=?2 WHERE run_id=?3 AND job_id=?4",
            params![clipped_reason, now_iso(), run_id, job.job_id],
        )
        .map_err(storage_err)?;
        let prev_raw: Option<String> = conn
            .query_row(
                "SELECT data_json FROM run_browser_failures WHERE run_id=?1",
                params![run_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage_err)?;
        let report: Value = prev_raw
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({}));
        let sequence = report.get("jobErrorCount").and_then(Value::as_i64).unwrap_or(0) + 1;
        let mut errors: Vec<Value> = report
            .get("jobErrors")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if errors.len() > 19 {
            let drain_count = errors.len() - 19;
            errors.drain(..drain_count);
        }
        let filtered_evidence: Map<String, Value> = evidence
            .map(|m| {
                m.iter()
                    .filter(|(_, v)| !v.is_null())
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default();
        errors.push(json!({
            "sequence": sequence,
            "jobId": job.job_id,
            "title": job.title,
            "company": job.company,
            "time": now_iso(),
            "stage": stage,
            "reason": clipped_reason,
            "deliveryStatus": status,
            "evidence": filtered_evidence,
        }));
        record_browser_failure_conn(
            &conn,
            run_id,
            &json!({ "jobErrorCount": sequence, "jobErrors": errors }),
        )?;
        Ok(sequence)
    }

    pub fn record_job_recovery(
        &self,
        run_id: &str,
        sequence: i64,
        status: &str,
        attempts: i64,
        reason: &str,
    ) -> Result<(), KuraError> {
        let conn = self.lock_conn()?;
        let prev_raw: Option<String> = conn
            .query_row(
                "SELECT data_json FROM run_browser_failures WHERE run_id=?1",
                params![run_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage_err)?;
        let report: Value = prev_raw
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({}));
        let mut errors: Vec<Value> = report
            .get("jobErrors")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let clipped: String = reason.chars().take(1000).collect();
        for error in &mut errors {
            if error.get("sequence").and_then(Value::as_i64) == Some(sequence) {
                if let Value::Object(ref mut map) = error {
                    map.insert(
                        "recovery".to_string(),
                        json!({
                            "status": status,
                            "attempts": attempts,
                            "reason": clipped,
                        }),
                    );
                }
            }
        }
        record_browser_failure_conn(&conn, run_id, &json!({ "jobErrors": errors }))
    }

    pub fn diagnostics_runs(
        &self,
        cursor: i64,
        limit: usize,
    ) -> Result<DiagnosticsPage, KuraError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT rowid AS cursor,run_id,status,mode,pid,started_at,updated_at,control,\
                 scanned,matched,sent,skipped,errors,note,target,attempts,platform,\
                 job_details_version,scan_id \
                 FROM runs WHERE (?1=0 OR rowid<?1) ORDER BY rowid DESC LIMIT ?2",
            )
            .map_err(storage_err)?;
        let mut rows: Vec<(i64, Value)> = stmt
            .query_map(params![cursor, (limit + 1) as i64], |r| {
                let row_cursor: i64 = r.get(0)?;
                Ok((
                    row_cursor,
                    json!({
                        "cursor": row_cursor,
                        "run_id": r.get::<_, String>(1)?,
                        "status": r.get::<_, String>(2)?,
                        "mode": r.get::<_, String>(3)?,
                        "pid": r.get::<_, Option<i64>>(4)?,
                        "started_at": r.get::<_, String>(5)?,
                        "updated_at": r.get::<_, String>(6)?,
                        "control": r.get::<_, String>(7)?,
                        "scanned": r.get::<_, i64>(8)?,
                        "matched": r.get::<_, i64>(9)?,
                        "sent": r.get::<_, i64>(10)?,
                        "skipped": r.get::<_, i64>(11)?,
                        "errors": r.get::<_, i64>(12)?,
                        "note": r.get::<_, String>(13)?,
                        "target": r.get::<_, i64>(14)?,
                        "attempts": r.get::<_, i64>(15)?,
                        "platform": r.get::<_, String>(16)?,
                        "job_details_version": r.get::<_, i64>(17)?,
                        "scan_id": r.get::<_, String>(18)?,
                    }),
                ))
            })
            .map_err(storage_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage_err)?;
        let has_more = rows.len() > limit;
        if has_more {
            rows.truncate(limit);
        }
        let next_cursor = if has_more {
            rows.last().map(|(c, _)| *c)
        } else {
            None
        };
        Ok(DiagnosticsPage {
            items: rows.into_iter().map(|(_, v)| v).collect(),
            next_cursor,
        })
    }

    pub fn diagnostics_detail(&self, run_id: &str) -> Result<DiagnosticsDetail, KuraError> {
        let conn = self.lock_conn()?;
        diagnostics_detail_conn(&conn, run_id)
    }

    pub fn diagnostics_events(
        &self,
        run_id: &str,
        cursor: i64,
        limit: usize,
    ) -> Result<DiagnosticsPage, KuraError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT id,time,run_id,level,kind,job_id,message FROM events \
                 WHERE run_id=?1 AND (?2=0 OR id<?2) ORDER BY id DESC LIMIT ?3",
            )
            .map_err(storage_err)?;
        let mut rows: Vec<(i64, Value)> = stmt
            .query_map(params![run_id, cursor, (limit + 1) as i64], |r| {
                let id: i64 = r.get(0)?;
                Ok((
                    id,
                    json!({
                        "id": id,
                        "time": r.get::<_, String>(1)?,
                        "run_id": r.get::<_, Option<String>>(2)?,
                        "level": r.get::<_, String>(3)?,
                        "kind": r.get::<_, String>(4)?,
                        "job_id": r.get::<_, Option<String>>(5)?,
                        "message": r.get::<_, String>(6)?,
                    }),
                ))
            })
            .map_err(storage_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage_err)?;
        let has_more = rows.len() > limit;
        if has_more {
            rows.truncate(limit);
        }
        let next_cursor = if has_more {
            rows.last().map(|(c, _)| *c)
        } else {
            None
        };
        Ok(DiagnosticsPage {
            items: rows.into_iter().map(|(_, v)| v).collect(),
            next_cursor,
        })
    }

    pub fn diagnostics_skips(
        &self,
        run_id: &str,
        code: &str,
        cursor: i64,
        limit: usize,
    ) -> Result<DiagnosticsPage, KuraError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT id,run_id,job_id,reason_code,reason,rule_json,job_json,time \
                 FROM job_skips WHERE run_id=?1 AND (?2='' OR reason_code=?2) AND id>?3 \
                 ORDER BY id LIMIT ?4",
            )
            .map_err(storage_err)?;
        let mut rows: Vec<(i64, Value)> = stmt
            .query_map(params![run_id, code, cursor, (limit + 1) as i64], |r| {
                let id: i64 = r.get(0)?;
                let rule_raw: String = r.get(5)?;
                let job_raw: String = r.get(6)?;
                Ok((
                    id,
                    json!({
                        "id": id,
                        "run_id": r.get::<_, String>(1)?,
                        "job_id": r.get::<_, String>(2)?,
                        "reason_code": r.get::<_, String>(3)?,
                        "reason": r.get::<_, String>(4)?,
                        "rule": serde_json::from_str::<Value>(&rule_raw).unwrap_or(Value::Null),
                        "job": serde_json::from_str::<Value>(&job_raw).unwrap_or(Value::Null),
                        "time": r.get::<_, String>(7)?,
                    }),
                ))
            })
            .map_err(storage_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage_err)?;
        let has_more = rows.len() > limit;
        if has_more {
            rows.truncate(limit);
        }
        let next_cursor = if has_more {
            rows.last().map(|(c, _)| *c)
        } else {
            None
        };
        Ok(DiagnosticsPage {
            items: rows.into_iter().map(|(_, v)| v).collect(),
            next_cursor,
        })
    }

    pub fn diagnostics_matches(
        &self,
        run_id: &str,
        cursor: i64,
        limit: usize,
        pending: bool,
    ) -> Result<DiagnosticsPage, KuraError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT id,run_id,job_id,job_json,review_json,input_hash,time \
                 FROM job_matches m WHERE run_id=?1 AND id>?2 AND (?3=0 OR ( \
                     json_extract(review_json,'$.business.decision')='uncertain' \
                     AND json_extract(review_json,'$.decision')!='rejected' \
                     AND NOT EXISTS (SELECT 1 FROM deliveries d WHERE d.job_id=m.job_id AND d.status!='not_sent') \
                     AND NOT EXISTS (SELECT 1 FROM business_resolutions r WHERE r.input_hash=m.input_hash \
                         AND julianday(r.time)>julianday('now','-3 days')) \
                 )) ORDER BY id LIMIT ?4",
            )
            .map_err(storage_err)?;
        let raw_rows: Vec<(i64, String, String, String, String, String, String)> = stmt
            .query_map(params![run_id, cursor, i64::from(pending), (limit + 1) as i64], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })
            .map_err(storage_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage_err)?;
        let has_more = raw_rows.len() > limit;
        let mut items = Vec::with_capacity(raw_rows.len().min(limit));
        let mut last_id = None;
        for (id, rid, jid, job_raw, review_raw, input_hash, time) in raw_rows.into_iter().take(limit)
        {
            let review: Value = serde_json::from_str(&review_raw).unwrap_or(Value::Null);
            let mut obj = json!({
                "id": id,
                "run_id": rid,
                "job_id": jid,
                "job": serde_json::from_str::<Value>(&job_raw).unwrap_or(Value::Null),
                "review": review,
                "time": time,
            });
            if review.get("business_requirements").is_some() {
                let resolution = business_resolution_conn(&conn, &input_hash)?;
                if let Value::Object(ref mut map) = obj {
                    map.insert(
                        "business_resolution".to_string(),
                        serde_json::to_value(resolution).unwrap_or(Value::Null),
                    );
                }
            }
            last_id = Some(id);
            items.push(obj);
        }
        Ok(DiagnosticsPage {
            items,
            next_cursor: if has_more { last_id } else { None },
        })
    }

    pub fn run_jobs_page(
        &self,
        run_id: &str,
        category: &str,
        cursor: i64,
        limit: usize,
    ) -> Result<Value, KuraError> {
        if !matches!(category, "scanned" | "matched" | "sent" | "skipped") {
            return Err(KuraError::Config("无效的统计类别".into()));
        }
        let conn = self.lock_conn()?;
        let run = get_run_conn(&conn, run_id)?
            .ok_or_else(|| KuraError::Storage("任务不存在".into()))?;
        let condition = if category == "scanned" {
            "1".to_string()
        } else {
            format!("{category}=1")
        };
        let complete = run.job_details_version != 0;
        let (items, next_cursor, total) = if complete {
            let count_sql = format!(
                "SELECT COUNT(*) FROM run_job_details WHERE run_id=?1 AND {condition}"
            );
            let total: i64 = conn
                .query_row(&count_sql, params![run_id], |r| r.get(0))
                .map_err(storage_err)?;
            let page_sql = format!(
                "SELECT id,run_id,job_id,job_json,scanned_at,updated_at,matched,sent,skipped,\
                 delivery_status,message,note,skip_reason,reason_code,error,\
                 (SELECT rule_json FROM job_skips s WHERE s.run_id=r.run_id \
                  AND s.job_id=r.job_id ORDER BY id DESC LIMIT 1) AS skip_rule_json \
                 FROM run_job_details r WHERE run_id=?1 AND {condition} AND id>?2 \
                 ORDER BY id LIMIT ?3"
            );
            let mut stmt = conn.prepare(&page_sql).map_err(storage_err)?;
            let mut rows: Vec<(i64, Value)> = stmt
                .query_map(params![run_id, cursor, (limit + 1) as i64], |r| {
                    let id: i64 = r.get(0)?;
                    let job_raw: String = r.get(3)?;
                    let rule_raw: Option<String> = r.get(15)?;
                    Ok((
                        id,
                        json!({
                            "id": id,
                            "run_id": r.get::<_, String>(1)?,
                            "job_id": r.get::<_, String>(2)?,
                            "job": serde_json::from_str::<Value>(&job_raw).unwrap_or(Value::Null),
                            "scanned_at": r.get::<_, String>(4)?,
                            "updated_at": r.get::<_, String>(5)?,
                            "matched": r.get::<_, i64>(6)?,
                            "sent": r.get::<_, i64>(7)?,
                            "skipped": r.get::<_, i64>(8)?,
                            "delivery_status": r.get::<_, String>(9)?,
                            "message": r.get::<_, String>(10)?,
                            "note": r.get::<_, String>(11)?,
                            "skip_reason": r.get::<_, String>(12)?,
                            "reason_code": r.get::<_, String>(13)?,
                            "error": r.get::<_, String>(14)?,
                            "skipRule": serde_json::from_str::<Value>(rule_raw.as_deref().unwrap_or("{}")).unwrap_or_else(|_| json!({})),
                        }),
                    ))
                })
                .map_err(storage_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(storage_err)?;
            let has_more = rows.len() > limit;
            if has_more {
                rows.truncate(limit);
            }
            let next = if has_more {
                rows.last().map(|(id, _)| *id)
            } else {
                None
            };
            (rows.into_iter().map(|(_, v)| v).collect(), next, total)
        } else {
            let mut rows = if matches!(run.mode.as_str(), "send" | "preview") {
                legacy_run_jobs_conn(&conn, run_id)?
            } else {
                Vec::new()
            };
            rows.retain(|row| {
                category == "scanned"
                    || row.get(category).and_then(Value::as_i64).unwrap_or(0) != 0
            });
            let total = rows.len() as i64;
            rows.retain(|row| row.get("id").and_then(Value::as_i64).unwrap_or(0) > cursor);
            let has_more = rows.len() > limit;
            if has_more {
                rows.truncate(limit);
            }
            let next = if has_more {
                rows.last().and_then(|v| v.get("id").and_then(Value::as_i64))
            } else {
                None
            };
            (rows, next, total)
        };
        let reported_count = match category {
            "scanned" => run.scanned,
            "matched" => run.matched,
            "sent" => run.sent,
            "skipped" => run.skipped,
            _ => 0,
        };
        Ok(json!({
            "items": items,
            "nextCursor": next_cursor,
            "total": total,
            "reportedCount": reported_count,
            "complete": complete,
            "run": run,
        }))
    }

    pub fn export_diagnostics(
        &self,
        run_id: &str,
        exported_by_version: &str,
    ) -> Result<Value, KuraError> {
        let conn = self.lock_conn()?;
        let detail = diagnostics_detail_conn(&conn, run_id)?;
        let latest_run_id: Option<String> = conn
            .query_row("SELECT run_id FROM runs ORDER BY rowid DESC LIMIT 1", [], |r| {
                r.get(0)
            })
            .optional()
            .map_err(storage_err)?;

        let mut match_stmt = conn
            .prepare(
                "SELECT id,run_id,job_id,job_json,review_json,input_hash,time \
                 FROM job_matches WHERE run_id=?1 ORDER BY id",
            )
            .map_err(storage_err)?;
        let raw_matches: Vec<(i64, String, String, String, String, String, String)> = match_stmt
            .query_map(params![run_id], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })
            .map_err(storage_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage_err)?;
        let mut matches = Vec::with_capacity(raw_matches.len());
        for (id, rid, jid, job_raw, review_raw, input_hash, time) in raw_matches {
            let review: Value = serde_json::from_str(&review_raw).unwrap_or(Value::Null);
            let mut obj = json!({
                "id": id,
                "run_id": rid,
                "job_id": jid,
                "job": serde_json::from_str::<Value>(&job_raw).unwrap_or(Value::Null),
                "review": review,
                "time": time,
            });
            if review.get("business_requirements").is_some() {
                let res = business_resolution_conn(&conn, &input_hash)?;
                if let Value::Object(ref mut map) = obj {
                    map.insert(
                        "business_resolution".to_string(),
                        serde_json::to_value(res).unwrap_or(Value::Null),
                    );
                }
            }
            matches.push(obj);
        }

        let mut event_stmt = conn
            .prepare(
                "SELECT id,time,run_id,level,kind,job_id,message FROM events \
                 WHERE run_id=?1 ORDER BY id",
            )
            .map_err(storage_err)?;
        let events: Vec<EventRow> = event_stmt
            .query_map(params![run_id], row_to_event)
            .map_err(storage_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage_err)?;

        let mut skip_stmt = conn
            .prepare(
                "SELECT id,run_id,job_id,reason_code,reason,rule_json,job_json,time \
                 FROM job_skips WHERE run_id=?1 ORDER BY id",
            )
            .map_err(storage_err)?;
        let skips: Vec<Value> = skip_stmt
            .query_map(params![run_id], |r| {
                let rule_raw: String = r.get(5)?;
                let job_raw: String = r.get(6)?;
                Ok(json!({
                    "id": r.get::<_, i64>(0)?,
                    "run_id": r.get::<_, String>(1)?,
                    "job_id": r.get::<_, String>(2)?,
                    "reason_code": r.get::<_, String>(3)?,
                    "reason": r.get::<_, String>(4)?,
                    "rule": serde_json::from_str::<Value>(&rule_raw).unwrap_or(Value::Null),
                    "job": serde_json::from_str::<Value>(&job_raw).unwrap_or(Value::Null),
                    "time": r.get::<_, String>(7)?,
                }))
            })
            .map_err(storage_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage_err)?;

        let mut root = Map::new();
        root.insert("exportedAt".to_string(), json!(now_iso()));
        root.insert(
            "exportedByVersion".to_string(),
            json!(exported_by_version),
        );
        root.insert("latestRunId".to_string(), json!(latest_run_id));
        if let Value::Object(detail_map) = serde_json::to_value(detail).map_err(storage_err)? {
            for (k, v) in detail_map {
                root.insert(k, v);
            }
        }
        root.insert("matches".to_string(), json!(matches));
        root.insert("events".to_string(), json!(events));
        root.insert("skips".to_string(), json!(skips));
        Ok(Value::Object(root))
    }

    // -------------------------------------------------------------------------
    // Scheduled batches CRUD (`scheduled_batches`)
    // -------------------------------------------------------------------------

    pub fn scheduled_batches(
        &self,
        status: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ScheduledBatchRow>, KuraError> {
        let conn = self.lock_conn()?;
        if let Some(st) = status {
            let mut stmt = conn
                .prepare(
                    "SELECT day,batch_id,data,status,run_id,note,finished_at,rest_until \
                     FROM scheduled_batches WHERE status=?1 \
                     ORDER BY day DESC, rowid DESC LIMIT ?2",
                )
                .map_err(storage_err)?;
            let rows = stmt
                .query_map(params![st, limit as i64], row_to_scheduled_batch)
                .map_err(storage_err)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(storage_err)
        } else {
            let mut stmt = conn
                .prepare(
                    "SELECT day,batch_id,data,status,run_id,note,finished_at,rest_until \
                     FROM scheduled_batches ORDER BY day DESC, rowid DESC LIMIT ?1",
                )
                .map_err(storage_err)?;
            let rows = stmt
                .query_map(params![limit as i64], row_to_scheduled_batch)
                .map_err(storage_err)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(storage_err)
        }
    }

    pub fn scheduled_batch_get(
        &self,
        day: &str,
        batch_id: &str,
    ) -> Result<Option<ScheduledBatchRow>, KuraError> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT day,batch_id,data,status,run_id,note,finished_at,rest_until \
             FROM scheduled_batches WHERE day=?1 AND batch_id=?2",
            params![day, batch_id],
            row_to_scheduled_batch,
        )
        .optional()
        .map_err(storage_err)
    }

    pub fn scheduled_batches_for_day(&self, day: &str) -> Result<Vec<String>, KuraError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare("SELECT batch_id FROM scheduled_batches WHERE day=?1")
            .map_err(storage_err)?;
        let rows = stmt
            .query_map(params![day], |r| r.get::<_, String>(0))
            .map_err(storage_err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(storage_err)
    }

    /// Durable `INSERT OR IGNORE` claim before launching a scheduled batch.
    /// Returns `Ok(None)` if this `(day, batch_id)` was already claimed.
    pub fn scheduled_batch_claim(
        &self,
        day: &str,
        batch_id: &str,
        batch_data: &Value,
        run_id: Option<&str>,
        skipped_note: Option<&str>,
    ) -> Result<Option<ScheduledBatchRow>, KuraError> {
        let conn = self.lock_conn()?;
        let data_json = serde_json::to_string(batch_data).map_err(storage_err)?;
        let status = if skipped_note.is_some() {
            "skipped"
        } else {
            "running"
        };
        let note = skipped_note.unwrap_or("");
        let changed = conn
            .execute(
                "INSERT OR IGNORE INTO scheduled_batches(day,batch_id,data,status,run_id,note) \
                 VALUES(?1,?2,?3,?4,?5,?6)",
                params![day, batch_id, data_json, status, run_id, note],
            )
            .map_err(storage_err)?;
        if changed == 0 {
            return Ok(None);
        }
        Ok(Some(ScheduledBatchRow {
            day: day.to_string(),
            batch_id: batch_id.to_string(),
            batch: batch_data.clone(),
            status: status.to_string(),
            run_id: run_id.map(str::to_string),
            note: note.to_string(),
            finished_at: None,
            rest_until: 0.0,
        }))
    }

    pub fn scheduled_batch_finish(
        &self,
        day: &str,
        batch_id: &str,
        status: &str,
        note: &str,
        finished_at: f64,
        rest_until: f64,
    ) -> Result<(), KuraError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE scheduled_batches SET status=?1,note=?2,finished_at=?3,rest_until=?4 \
             WHERE day=?5 AND batch_id=?6",
            params![status, note, finished_at, rest_until, day, batch_id],
        )
        .map_err(storage_err)?;
        Ok(())
    }

    pub fn scheduled_batch_delete(&self, day: &str, batch_id: &str) -> Result<bool, KuraError> {
        let conn = self.lock_conn()?;
        let changed = conn
            .execute(
                "DELETE FROM scheduled_batches WHERE day=?1 AND batch_id=?2",
                params![day, batch_id],
            )
            .map_err(storage_err)?;
        Ok(changed > 0)
    }

    pub fn scheduled_batch_rest_until(&self) -> Result<f64, KuraError> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT COALESCE(MAX(rest_until),0) FROM scheduled_batches",
            [],
            |r| r.get(0),
        )
        .map_err(storage_err)
    }

    /// Mark any in-flight `running` batch claims as `interrupted` after a crash.
    pub fn recover_scheduled_batches(
        &self,
        finished_at: f64,
    ) -> Result<Vec<ScheduledBatchRow>, KuraError> {
        let running = self.scheduled_batches(Some("running"), 100)?;
        for row in &running {
            let rest_minutes = row
                .batch
                .get("rest_minutes")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let rest_until = finished_at + rest_minutes * 60.0;
            let note = "上次运行中断，本批不自动重投；请核对投递记录";
            self.scheduled_batch_finish(
                &row.day,
                &row.batch_id,
                "interrupted",
                note,
                finished_at,
                rest_until,
            )?;
            self.record_event(
                row.run_id.as_deref(),
                "INFO",
                "schedule_batch_finished",
                note,
                None,
            )?;
        }
        Ok(running)
    }

    // -------------------------------------------------------------------------
    // Streaming export integration (Rayon filter + BufWriter CSV/JSON)
    // -------------------------------------------------------------------------

    /// Filter history rows in parallel using Rayon and stream directly to CSV/JSON.
    pub fn export_history(
        &self,
        path: &Path,
        filter: &RowFilter,
        limit: usize,
    ) -> Result<usize, ExportError> {
        let rows = self
            .history(filter.status.as_deref(), limit)
            .map_err(|err| ExportError::Io(std::io::Error::other(err.to_string())))?;
        let maps: Vec<Map<String, Value>> = rows
            .into_iter()
            .filter_map(|row| match serde_json::to_value(row) {
                Ok(Value::Object(map)) => Some(map),
                _ => None,
            })
            .collect();
        let filtered = filter_rows_parallel(&maps, filter);
        export_rows_with_headers(path, HISTORY_CSV_HEADERS, &filtered)
    }

    /// Filter discovered jobs in parallel using Rayon and stream directly to CSV/JSON.
    pub fn export_jobs(
        &self,
        path: &Path,
        filter: &RowFilter,
        limit: usize,
    ) -> Result<usize, ExportError> {
        let rows = self
            .jobs(limit)
            .map_err(|err| ExportError::Io(std::io::Error::other(err.to_string())))?;
        let maps: Vec<Map<String, Value>> = rows
            .into_iter()
            .filter_map(|row| match serde_json::to_value(row) {
                Ok(Value::Object(map)) => Some(map),
                _ => None,
            })
            .collect();
        let filtered = filter_rows_parallel(&maps, filter);
        export_rows_with_headers(path, JOBS_CSV_HEADERS, &filtered)
    }
}

// =============================================================================
// Internal connection-level helpers
// =============================================================================

enum TxOutcome<T> {
    Commit(T),
    Rollback(T),
}

struct DetailStateRow {
    id: i64,
    job_id: String,
    matched: bool,
    sent: bool,
    skipped: bool,
    delivery_status: String,
    reason_code: String,
}

fn upsert_job_conn(conn: &Connection, job: &Job) -> Result<(), KuraError> {
    let mut stored = job.clone();

    if stored.platform == Platform::Liepin && stored.reply_contact_id.is_empty() {
        let prev: Option<String> = conn
            .query_row(
                "SELECT data FROM jobs WHERE job_id=?1",
                params![stored.job_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage_err)?;
        if let Some(raw) = prev {
            if let Ok(old) = serde_json::from_str::<Value>(&raw) {
                if let Some(cid) = old.get("reply_contact_id").and_then(Value::as_str) {
                    stored.reply_contact_id = cid.to_string();
                }
            }
        }
    }

    if stored.platform == Platform::Job51 && !stored.extra.contains_key("hrImId") {
        let prev: Option<String> = conn
            .query_row(
                "SELECT data FROM jobs WHERE job_id=?1",
                params![stored.job_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage_err)?;
        if let Some(raw) = prev {
            let old_extra = serde_json::from_str::<Value>(&raw)
                .ok()
                .and_then(|v| v.get("extra").and_then(Value::as_object).cloned())
                .unwrap_or_default();
            if stored.extra.is_empty() {
                stored.extra = old_extra;
            } else if is_truthy(old_extra.get("hrImId"))
                && old_extra.get("hrUid") == stored.extra.get("hrUid")
            {
                if let Some(im_id) = old_extra.get("hrImId") {
                    stored.extra.insert("hrImId".to_string(), im_id.clone());
                }
            }
        }
    }

    if stored.platform == Platform::Yupao && !stored.extra.contains_key("conversationId") {
        let prev: Option<String> = conn
            .query_row(
                "SELECT data FROM jobs WHERE job_id=?1",
                params![stored.job_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage_err)?;
        if let Some(raw) = prev {
            let old_extra = serde_json::from_str::<Value>(&raw)
                .ok()
                .and_then(|v| v.get("extra").and_then(Value::as_object).cloned())
                .unwrap_or_default();
            if !is_truthy(stored.extra.get("imPeer")) {
                for key in ["conversationId", "imPeer"] {
                    if let Some(val) = old_extra.get(key).filter(|v| is_truthy(Some(v))) {
                        stored.extra.insert(key.to_string(), val.clone());
                    }
                }
            }
        }
    }

    let data_json = serde_json::to_string(&stored).map_err(storage_err)?;
    conn.execute(
        "INSERT INTO jobs(job_id,title,company,url,location,salary,data,updated_at) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8) \
         ON CONFLICT(job_id) DO UPDATE SET title=excluded.title,company=excluded.company,\
         url=excluded.url,location=excluded.location,salary=excluded.salary,\
         data=excluded.data,updated_at=excluded.updated_at",
        params![
            stored.job_id,
            stored.title,
            stored.company,
            stored.url,
            stored.location,
            stored.salary,
            data_json,
            now_iso()
        ],
    )
    .map_err(storage_err)?;
    Ok(())
}

fn is_truthy(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
    }
}

fn row_to_run(row: &Row<'_>) -> rusqlite::Result<RunRecord> {
    Ok(RunRecord {
        run_id: row.get(0)?,
        status: row.get(1)?,
        mode: row.get(2)?,
        pid: row.get(3)?,
        started_at: row.get(4)?,
        updated_at: row.get(5)?,
        control: row.get(6)?,
        scanned: row.get(7)?,
        matched: row.get(8)?,
        sent: row.get(9)?,
        skipped: row.get(10)?,
        errors: row.get(11)?,
        note: row.get(12)?,
        target: row.get(13)?,
        attempts: row.get(14)?,
        platform: row.get(15)?,
        job_details_version: row.get(16)?,
        scan_id: row.get(17)?,
    })
}

fn row_to_event(row: &Row<'_>) -> rusqlite::Result<EventRow> {
    Ok(EventRow {
        id: row.get(0)?,
        time: row.get(1)?,
        run_id: row.get(2)?,
        level: row.get(3)?,
        kind: row.get(4)?,
        job_id: row.get(5)?,
        message: row.get(6)?,
    })
}

fn row_to_scheduled_batch(row: &Row<'_>) -> rusqlite::Result<ScheduledBatchRow> {
    let raw: String = row.get(2)?;
    let batch = serde_json::from_str(&raw).unwrap_or(Value::Null);
    Ok(ScheduledBatchRow {
        day: row.get(0)?,
        batch_id: row.get(1)?,
        batch,
        status: row.get(3)?,
        run_id: row.get(4)?,
        note: row.get(5)?,
        finished_at: row.get(6)?,
        rest_until: row.get(7)?,
    })
}

fn get_run_conn(conn: &Connection, run_id: &str) -> Result<Option<RunRecord>, KuraError> {
    conn.query_row(
        "SELECT run_id,status,mode,pid,started_at,updated_at,control,scanned,matched,\
         sent,skipped,errors,note,target,attempts,platform,job_details_version,scan_id \
         FROM runs WHERE run_id=?1",
        params![run_id],
        row_to_run,
    )
    .optional()
    .map_err(storage_err)
}

fn blocked_conn(conn: &Connection, job_id: &str) -> Result<Option<String>, KuraError> {
    let status: Option<String> = conn
        .query_row(
            "SELECT status FROM deliveries WHERE job_id=?1",
            params![job_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(storage_err)?;
    Ok(status.filter(|s| s != "not_sent"))
}

fn attempts_today_conn(conn: &Connection) -> Result<usize, KuraError> {
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM events WHERE kind='send_reserved' AND substr(time,1,10)=?1",
            params![today_iso()],
            |r| r.get(0),
        )
        .map_err(storage_err)?;
    Ok(count.max(0) as usize)
}

fn settle_delivery_conn(
    conn: &Connection,
    job_id: &str,
    status: &str,
    note: &str,
    message: Option<&str>,
) -> Result<(), KuraError> {
    let ts = now_iso();
    conn.execute(
        "UPDATE deliveries SET status=?1,note=?2,message=COALESCE(?3,message),updated_at=?4 WHERE job_id=?5",
        params![status, note, message, ts, job_id],
    )
    .map_err(storage_err)?;
    conn.execute(
        "UPDATE run_job_details SET delivery_status=?1,note=?2,message=COALESCE(?3,message),updated_at=?4 \
         WHERE job_id=?5 AND run_id=(SELECT run_id FROM deliveries WHERE job_id=?5)",
        params![status, note, message, ts, job_id],
    )
    .map_err(storage_err)?;
    Ok(())
}

fn record_event_conn(
    conn: &Connection,
    run_id: Option<&str>,
    level: &str,
    kind: &str,
    message: &str,
    job_id: Option<&str>,
) -> Result<i64, KuraError> {
    conn.execute(
        "INSERT INTO events(time,run_id,level,kind,job_id,message) VALUES(?1,?2,?3,?4,?5,?6)",
        params![now_iso(), run_id, level, kind, job_id, message],
    )
    .map_err(storage_err)?;
    Ok(conn.last_insert_rowid())
}

fn business_resolution_conn(
    conn: &Connection,
    input_hash: &str,
) -> Result<Option<BusinessResolution>, KuraError> {
    conn.query_row(
        "SELECT decision,time FROM business_resolutions \
         WHERE input_hash=?1 AND julianday(time)>julianday('now','-3 days')",
        params![input_hash],
        |r| {
            Ok(BusinessResolution {
                decision: r.get(0)?,
                time: r.get(1)?,
            })
        },
    )
    .optional()
    .map_err(storage_err)
}

fn check_reply_pending_conn(conn: &Connection, job_id: &str) -> Result<(), KuraError> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM replies WHERE job_id=?1 AND status IN ('sending','unknown')",
            params![job_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(storage_err)?;
    if exists.is_some() {
        return Err(KuraError::Config(
            "这个会话有待核对的回复，请先在回复记录中人工核实".into(),
        ));
    }
    Ok(())
}

fn get_reply_conn(conn: &Connection, reply_id: &str) -> Result<Value, KuraError> {
    conn.query_row(
        "SELECT id,job_id,run_id,context_hash,context,model,message,status,note,\
         created_at,updated_at,source,usage FROM replies WHERE id=?1",
        params![reply_id],
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "job_id": r.get::<_, String>(1)?,
                "run_id": r.get::<_, Option<String>>(2)?,
                "context_hash": r.get::<_, String>(3)?,
                "context": r.get::<_, String>(4)?,
                "model": r.get::<_, String>(5)?,
                "message": r.get::<_, String>(6)?,
                "status": r.get::<_, String>(7)?,
                "note": r.get::<_, String>(8)?,
                "created_at": r.get::<_, String>(9)?,
                "updated_at": r.get::<_, String>(10)?,
                "source": r.get::<_, String>(11)?,
                "usage": r.get::<_, String>(12)?,
            }))
        },
    )
    .optional()
    .map_err(storage_err)?
    .ok_or_else(|| KuraError::Storage("回复草稿不存在，请重新读取会话".into()))
}

fn record_browser_failure_conn(
    conn: &Connection,
    run_id: &str,
    data: &Value,
) -> Result<(), KuraError> {
    let prev_raw: Option<String> = conn
        .query_row(
            "SELECT data_json FROM run_browser_failures WHERE run_id=?1",
            params![run_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(storage_err)?;
    let mut merged = prev_raw
        .and_then(|s| serde_json::from_str::<Map<String, Value>>(&s).ok())
        .unwrap_or_default();
    if let Some(patch) = data.as_object() {
        for (k, v) in patch {
            merged.insert(k.clone(), v.clone());
        }
    }
    let raw = serde_json::to_string(&merged).map_err(storage_err)?;
    conn.execute(
        "INSERT INTO run_browser_failures(run_id,data_json) VALUES(?1,?2) \
         ON CONFLICT(run_id) DO UPDATE SET data_json=excluded.data_json",
        params![run_id, raw],
    )
    .map_err(storage_err)?;
    Ok(())
}

fn skip_summary_conn(conn: &Connection, run_id: &str) -> Result<Vec<SkipSummaryRow>, KuraError> {
    let mut stmt = conn
        .prepare(
            "SELECT reason_code,COUNT(*) AS total FROM job_skips WHERE run_id=?1 \
             GROUP BY reason_code ORDER BY total DESC,reason_code",
        )
        .map_err(storage_err)?;
    let rows = stmt
        .query_map(params![run_id], |r| {
            let code: String = r.get(0)?;
            let count: i64 = r.get(1)?;
            let label = SkipCode::from_str(&code)
                .map(SkipCode::label)
                .unwrap_or("其他原因")
                .to_string();
            Ok(SkipSummaryRow { code, label, count })
        })
        .map_err(storage_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(storage_err)
}

fn scan_skip_summary_conn(
    conn: &Connection,
    scan_id: &str,
) -> Result<Vec<SkipSummaryRow>, KuraError> {
    let mut stmt = conn
        .prepare(
            "SELECT r.reason_code,COUNT(*) AS total FROM scan_jobs s \
             JOIN run_job_details r ON r.id=s.detail_id \
             WHERE s.scan_id=?1 AND r.skipped=1 \
             GROUP BY r.reason_code ORDER BY total DESC,r.reason_code",
        )
        .map_err(storage_err)?;
    let rows = stmt
        .query_map(params![scan_id], |r| {
            let code: String = r.get(0)?;
            let count: i64 = r.get(1)?;
            let label = SkipCode::from_str(&code)
                .map(SkipCode::label)
                .unwrap_or("其他原因")
                .to_string();
            Ok(SkipSummaryRow { code, label, count })
        })
        .map_err(storage_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(storage_err)
}

fn scan_progress_conn(conn: &Connection, scan_id: &str) -> Result<ScanProgress, KuraError> {
    let session: (String, String, String, String, String) = conn
        .query_row(
            "SELECT id,search_key,platform,created_at,updated_at FROM scan_sessions WHERE id=?1",
            params![scan_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .map_err(storage_err)?
        .ok_or_else(|| KuraError::Storage("累计扫描记录不存在".into()))?;
    let (scanned, matched, sent, skipped, ready, retry): (i64, i64, i64, i64, i64, i64) = conn
        .query_row(
            "SELECT COUNT(*),COALESCE(SUM(r.matched),0),\
             COALESCE(SUM(CASE WHEN d.status IN ('sent','resume_sent') THEN 1 \
             WHEN d.status IS NULL THEN r.sent ELSE 0 END),0),\
             COALESCE(SUM(r.skipped),0),\
             COALESCE(SUM(s.state='ready' AND (d.status IS NULL OR d.status='not_sent')),0),\
             COALESCE(SUM(s.state='retry' AND (d.status IS NULL OR d.status='not_sent')),0) \
             FROM scan_jobs s JOIN run_job_details r ON r.id=s.detail_id \
             LEFT JOIN deliveries d ON d.job_id=s.job_id WHERE s.scan_id=?1",
            params![scan_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .map_err(storage_err)?;
    Ok(ScanProgress {
        id: session.0,
        search_key: session.1,
        platform: session.2,
        started_at: session.3.clone(),
        created_at: session.3,
        updated_at: session.4,
        scanned,
        matched,
        sent,
        skipped,
        ready,
        retry,
        mode: "cumulative".to_string(),
    })
}

fn link_scan_job_conn(
    conn: &Connection,
    scan_id: &str,
    detail: &DetailStateRow,
    mode: &str,
) -> Result<(), KuraError> {
    let mut chosen_id = detail.id;
    let mut chosen_sent = detail.sent;
    let mut chosen_delivery = detail.delivery_status.as_str();
    let mut chosen_reason = detail.reason_code.as_str();
    let mut chosen_skipped = detail.skipped;
    let mut chosen_matched = detail.matched;

    let prev: Option<DetailStateRow> =
        if matches!(detail.reason_code.as_str(), "history_blocked" | "site_contacted") {
            conn.query_row(
                "SELECT r.id,r.job_id,r.matched,r.sent,r.skipped,r.delivery_status,r.reason_code \
                 FROM scan_jobs s JOIN run_job_details r ON r.id=s.detail_id \
                 WHERE s.scan_id=?1 AND s.job_id=?2",
                params![scan_id, detail.job_id],
                |r| {
                    Ok(DetailStateRow {
                        id: r.get(0)?,
                        job_id: r.get(1)?,
                        matched: r.get::<_, i64>(2)? != 0,
                        sent: r.get::<_, i64>(3)? != 0,
                        skipped: r.get::<_, i64>(4)? != 0,
                        delivery_status: r.get(5)?,
                        reason_code: r.get(6)?,
                    })
                },
            )
            .optional()
            .map_err(storage_err)?
        } else {
            None
        };

    if let Some(ref previous) = prev {
        if previous.sent {
            // A later duplicate skip has not invalidated the original receipt.
            chosen_id = previous.id;
            chosen_sent = previous.sent;
            chosen_delivery = previous.delivery_status.as_str();
            chosen_reason = previous.reason_code.as_str();
            chosen_skipped = previous.skipped;
            chosen_matched = previous.matched;
        }
    }

    let state = scan_state(
        chosen_sent,
        chosen_delivery,
        chosen_reason,
        chosen_skipped,
        chosen_matched,
        mode,
    );
    conn.execute(
        "INSERT INTO scan_jobs(scan_id,job_id,detail_id,state) VALUES(?1,?2,?3,?4) \
         ON CONFLICT(scan_id,job_id) DO UPDATE SET detail_id=excluded.detail_id,state=excluded.state",
        params![scan_id, detail.job_id, chosen_id, state],
    )
    .map_err(storage_err)?;
    conn.execute(
        "UPDATE scan_sessions SET updated_at=?1 WHERE id=?2",
        params![now_iso(), scan_id],
    )
    .map_err(storage_err)?;
    Ok(())
}

fn sync_scan_job_conn(conn: &Connection, run_id: &str, job_id: &str) -> Result<(), KuraError> {
    let run = get_run_conn(conn, run_id)?;
    let Some(run) = run else { return Ok(()) };
    if run.scan_id.is_empty() {
        return Ok(());
    }
    let detail: Option<DetailStateRow> = conn
        .query_row(
            "SELECT id,job_id,matched,sent,skipped,delivery_status,reason_code \
             FROM run_job_details WHERE run_id=?1 AND job_id=?2",
            params![run_id, job_id],
            |r| {
                Ok(DetailStateRow {
                    id: r.get(0)?,
                    job_id: r.get(1)?,
                    matched: r.get::<_, i64>(2)? != 0,
                    sent: r.get::<_, i64>(3)? != 0,
                    skipped: r.get::<_, i64>(4)? != 0,
                    delivery_status: r.get(5)?,
                    reason_code: r.get(6)?,
                })
            },
        )
        .optional()
        .map_err(storage_err)?;
    if let Some(detail) = detail {
        link_scan_job_conn(conn, &run.scan_id, &detail, &run.mode)?;
    }
    Ok(())
}

fn diagnostics_detail_conn(conn: &Connection, run_id: &str) -> Result<DiagnosticsDetail, KuraError> {
    let run = get_run_conn(conn, run_id)?
        .ok_or_else(|| KuraError::Storage("任务不存在".into()))?;
    let saved: Option<(String, String)> = conn
        .query_row(
            "SELECT app_version,config_json FROM run_diagnostics WHERE run_id=?1",
            params![run_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(storage_err)?;
    let summary = skip_summary_conn(conn, run_id)?;
    let classified: i64 = summary.iter().map(|r| r.count).sum();
    let unclassified_skips = (run.skipped - classified).max(0);
    let failure_raw: Option<String> = conn
        .query_row(
            "SELECT data_json FROM run_browser_failures WHERE run_id=?1",
            params![run_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(storage_err)?;
    let browser_failure = failure_raw.and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let cumulative_scan = if !run.scan_id.is_empty() {
        let progress = scan_progress_conn(conn, &run.scan_id)?;
        let scan_skips = scan_skip_summary_conn(conn, &run.scan_id)?;
        Some(json!({
            "progress": progress,
            "skipSummary": scan_skips,
        }))
    } else {
        None
    };
    let (app_version, config) = match saved {
        Some((ver, cfg_raw)) => (
            Some(ver),
            serde_json::from_str::<Value>(&cfg_raw).ok(),
        ),
        None => (None, None),
    };
    Ok(DiagnosticsDetail {
        run,
        app_version,
        config,
        skip_summary: summary,
        unclassified_skips,
        browser_failure,
        cumulative_scan,
    })
}

fn legacy_run_jobs_conn(conn: &Connection, run_id: &str) -> Result<Vec<Value>, KuraError> {
    let mut stmt = conn
        .prepare(
            "WITH ids AS ( \
              SELECT job_id FROM events WHERE run_id=:run AND job_id IS NOT NULL \
              UNION SELECT job_id FROM job_skips WHERE run_id=:run \
              UNION SELECT job_id FROM job_matches WHERE run_id=:run \
              UNION SELECT job_id FROM greetings WHERE run_id=:run \
              UNION SELECT job_id FROM deliveries WHERE run_id=:run \
            ), evidence AS ( \
              SELECT job_id,MIN(time) AS time,MAX(kind='candidate') AS matched,\
                MAX(kind IN ('sent','resume_sent')) AS sent,MAX(kind='skip') AS skipped \
              FROM events WHERE run_id=:run AND job_id IS NOT NULL GROUP BY job_id \
            ) SELECT ROW_NUMBER() OVER (ORDER BY COALESCE(e.time,j.updated_at),ids.job_id) AS id,\
              ids.job_id,:run AS run_id,\
              COALESCE((SELECT job_json FROM job_skips WHERE run_id=:run AND job_id=ids.job_id \
                ORDER BY id DESC LIMIT 1),\
                (SELECT job_json FROM job_matches WHERE run_id=:run AND job_id=ids.job_id),\
                (SELECT job_json FROM greetings WHERE run_id=:run AND job_id=ids.job_id),\
                j.data,json_object('job_id',ids.job_id,'title','未记录职位','company','','url','')) AS job_json,\
              COALESCE(e.time,j.updated_at,'') AS scanned_at,\
              COALESCE(d.updated_at,e.time,j.updated_at,'') AS updated_at,\
              MAX(COALESCE(e.matched,0),EXISTS(SELECT 1 FROM greetings \
                WHERE run_id=:run AND job_id=ids.job_id)) AS matched,\
              COALESCE(e.sent,0) AS sent,\
              MAX(COALESCE(e.skipped,0),EXISTS(SELECT 1 FROM job_skips \
                WHERE run_id=:run AND job_id=ids.job_id)) AS skipped,\
              COALESCE(d.status,'') AS delivery_status,COALESCE(d.message,'') AS message,\
              COALESCE(d.note,'') AS note,\
              COALESCE((SELECT reason FROM job_skips WHERE run_id=:run AND job_id=ids.job_id \
                ORDER BY id DESC LIMIT 1),(SELECT message FROM events \
                WHERE run_id=:run AND job_id=ids.job_id AND kind='skip' ORDER BY id DESC LIMIT 1),'') AS skip_reason,\
              COALESCE((SELECT reason_code FROM job_skips WHERE run_id=:run AND job_id=ids.job_id \
                ORDER BY id DESC LIMIT 1),'') AS reason_code,'' AS error,\
              (SELECT rule_json FROM job_skips WHERE run_id=:run AND job_id=ids.job_id \
                ORDER BY id DESC LIMIT 1) AS skip_rule_json \
            FROM ids LEFT JOIN jobs j USING(job_id) LEFT JOIN evidence e USING(job_id) \
            LEFT JOIN deliveries d ON d.job_id=ids.job_id AND d.run_id=:run \
            ORDER BY id",
        )
        .map_err(storage_err)?;
    let rows = stmt
        .query_map(&[(":run", run_id)], |r| {
            let job_raw: String = r.get(3)?;
            let rule_raw: Option<String> = r.get(15)?;
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "job_id": r.get::<_, String>(1)?,
                "run_id": r.get::<_, String>(2)?,
                "job": serde_json::from_str::<Value>(&job_raw).unwrap_or(Value::Null),
                "scanned_at": r.get::<_, String>(4)?,
                "updated_at": r.get::<_, String>(5)?,
                "matched": r.get::<_, i64>(6)?,
                "sent": r.get::<_, i64>(7)?,
                "skipped": r.get::<_, i64>(8)?,
                "delivery_status": r.get::<_, String>(9)?,
                "message": r.get::<_, String>(10)?,
                "note": r.get::<_, String>(11)?,
                "skip_reason": r.get::<_, String>(12)?,
                "reason_code": r.get::<_, String>(13)?,
                "error": r.get::<_, String>(14)?,
                "skipRule": serde_json::from_str::<Value>(rule_raw.as_deref().unwrap_or("{}")).unwrap_or_else(|_| json!({})),
            }))
        })
        .map_err(storage_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(storage_err)
}

fn compute_reply_key(messages: &[Value]) -> String {
    let last = messages.last();
    let prev_own = if messages.len() > 1 {
        messages[..messages.len() - 1]
            .iter()
            .rev()
            .find(|item| item.get("role").and_then(Value::as_str) == Some("assistant"))
    } else {
        None
    };
    let pair = Value::Array(vec![
        prev_own.cloned().unwrap_or(Value::Null),
        last.cloned().unwrap_or(Value::Null),
    ]);
    let canonical = python_canonical_json(&pair);
    hex::encode(Sha256::digest(canonical.as_bytes()))
}
