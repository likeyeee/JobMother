//! Lock-free snapshot of a running Chromium cookie store and strictly whitelisted SQL reads.
//!
//! Copies the live database (and WAL sidecars) into a private temp directory using shared read
//! (falling back to raw NTFS volume copy if exclusively locked). SQLite then runs read-only on
//! the private copy so the live browser is never mutated.
#![cfg(windows)]

use crate::session_import::SessionImportError;
use kura_types::Platform;
use rusqlite::{params, Connection, OpenFlags};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const FILE_SHARE_READ_WRITE_DELETE: u32 = 0x1 | 0x2 | 0x4;
const WINDOWS_EPOCH_DELTA_SECS: i64 = 11_644_473_600;
const HOST_WHERE: &str = "host_key = ?1 OR host_key = ?2 OR host_key LIKE ?3";

fn store_err(ctx: &str, err: impl std::fmt::Display) -> SessionImportError {
    SessionImportError::StoreFailed(format!("{ctx}: {err}"))
}

fn domain_params(platform: Platform) -> [String; 3] {
    let domain = platform.domain();
    [
        domain.to_string(),
        format!(".{domain}"),
        format!("%.{domain}"),
    ]
}

/// One row of the Chromium `cookies` table (whitelisted columns only).
#[derive(Debug, Clone)]
pub struct StoredCookie {
    pub host_key: String,
    pub path: String,
    pub secure: bool,
    pub expires_utc: i64,
    pub name: String,
    pub value: String,
    pub encrypted_value: Vec<u8>,
    pub http_only: bool,
    pub same_site: i64,
}

/// A private copy of `Network/Cookies` (+ WAL sidecars). Removed on drop.
#[derive(Debug)]
pub struct Snapshot {
    pub dir: PathBuf,
    pub db: PathBuf,
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn copy_shared(src: &Path, dest: &Path) -> io::Result<u64> {
    let mut input = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ_WRITE_DELETE)
        .open(src)?;
    io::copy(&mut input, &mut File::create(dest)?)
}

/// Fallback when the browser holds `Cookies` without read sharing (Chrome 15x on Windows):
/// read the NTFS volume directly via `rawcopy-rs-next`. Requires an elevated process.
fn copy_file_locked(src: &Path, dest: &Path) -> Result<(), SessionImportError> {
    let parent = dest
        .parent()
        .ok_or_else(|| SessionImportError::StoreFailed(format!("无效目标路径: {}", dest.display())))?;
    fs::create_dir_all(parent).map_err(|e| store_err("创建目标目录失败", e))?;
    if copy_shared(src, dest).is_ok() {
        return Ok(());
    }
    let _ = fs::remove_file(dest);
    let src_str = src.to_string_lossy().to_string();
    let dir_str = parent.to_string_lossy().to_string();
    tracing::warn!(path = %src_str, "shared read denied; copying locked file through raw NTFS volume");
    rawcopy_rs_next::rawcopy(&src_str, &dir_str)
        .map_err(|e| SessionImportError::StoreFailed(format!("rawcopy({src_str}) 失败: {e}")))?;
    if dest.is_file() {
        Ok(())
    } else {
        Err(SessionImportError::StoreFailed(format!(
            "原始卷拷贝未生成目标文件: {}",
            dest.display()
        )))
    }
}

/// Copy the live cookie database and optional `-wal` / `-shm` / `-journal` sidecars into a temp dir.
pub fn snapshot_cookies_db(src: &Path) -> Result<Snapshot, SessionImportError> {
    let file_name = src
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| SessionImportError::StoreFailed("Cookie 数据库路径无效".into()))?;
    let dir = std::env::temp_dir().join(format!(
        "kura-cookie-snap-{}-{:016x}",
        std::process::id(),
        rand::random::<u64>()
    ));
    fs::create_dir_all(&dir).map_err(|e| store_err("创建快照目录失败", e))?;

    let db = dir.join(file_name);
    if let Err(err) = copy_file_locked(src, &db) {
        let _ = fs::remove_dir_all(&dir);
        return Err(SessionImportError::StoreFailed(format!(
            "读取 Cookie 数据库失败 ({}): {err}",
            src.display()
        )));
    }

    let src_parent = src.parent().unwrap_or_else(|| Path::new("."));
    for suffix in ["-wal", "-shm", "-journal"] {
        let sidecar_src = src_parent.join(format!("{file_name}{suffix}"));
        if sidecar_src.is_file() {
            let _ = copy_file_locked(&sidecar_src, &dir.join(format!("{file_name}{suffix}")));
        }
    }

    Ok(Snapshot { dir, db })
}

/// Open the private snapshot read-write so SQLite can replay WAL, then lock it via `query_only=ON`.
pub fn open_snapshot(snapshot: &Snapshot) -> Result<Connection, SessionImportError> {
    let conn = Connection::open_with_flags(
        &snapshot.db,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| store_err("打开快照失败", e))?;
    conn.execute_batch("PRAGMA query_only = ON;")
        .map_err(|e| store_err("设置只读查询失败", e))?;
    Ok(conn)
}

/// Convert Chromium's `expires_utc` (microseconds since 1601-01-01) to a Unix timestamp.
/// Returns `None` for session cookies (`expires_utc <= 0`).
pub fn expires_unix(expires_utc: i64) -> Option<f64> {
    (expires_utc > 0).then(|| (expires_utc / 1_000_000 - WINDOWS_EPOCH_DELTA_SECS).max(0) as f64)
}

/// SELECT only rows whose host is the platform's own domain or a subdomain of it.
pub fn read_platform_rows(
    conn: &Connection,
    platform: Platform,
) -> Result<Vec<StoredCookie>, SessionImportError> {
    let [bare, dotted, suffix] = domain_params(platform);
    let sql = format!(
        "SELECT host_key, path, is_secure, expires_utc, name, value, \
                CAST(encrypted_value AS BLOB), is_httponly, samesite \
         FROM cookies WHERE {HOST_WHERE}"
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| store_err("准备查询失败", e))?;
    let rows = stmt
        .query_map(params![bare, dotted, suffix], |row| {
            Ok(StoredCookie {
                host_key: row.get(0)?,
                path: row.get(1)?,
                secure: row.get::<_, i64>(2)? != 0,
                expires_utc: row.get(3)?,
                name: row.get(4)?,
                value: row.get(5)?,
                encrypted_value: row.get::<_, Option<Vec<u8>>>(6)?.unwrap_or_default(),
                http_only: row.get::<_, i64>(7)? != 0,
                same_site: row.get(8)?,
            })
        })
        .map_err(|e| store_err("执行查询失败", e))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| store_err("读取查询结果失败", e))
}

/// Return `(whitelisted_row_count, max_last_update_utc)` for `platform` in one SQLite pass.
pub fn platform_activity(
    conn: &Connection,
    platform: Platform,
) -> Result<(u64, i64), SessionImportError> {
    let [bare, dotted, suffix] = domain_params(platform);
    let sql = format!(
        "SELECT COUNT(*), COALESCE(MAX(last_update_utc), 0) FROM cookies WHERE {HOST_WHERE}"
    );
    conn.query_row(&sql, params![bare, dotted, suffix], |row| {
        Ok((row.get::<_, i64>(0)?.max(0) as u64, row.get::<_, i64>(1)?))
    })
    .map_err(|e| store_err("统计白名单 Cookie 失败", e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn create_store(path: &Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE cookies (
                host_key TEXT, path TEXT, is_secure INTEGER, expires_utc INTEGER,
                name TEXT, value TEXT, encrypted_value BLOB, is_httponly INTEGER,
                samesite INTEGER, last_update_utc INTEGER
            );",
        )
        .unwrap();
        for (host, name, val) in [
            ("zhipin.com", "wt2", "enc-a"),
            (".zhipin.com", "__zp_stoken__", "enc-b"),
            (".www.zhipin.com", "sid", "enc-c"),
            ("evil-zhipin.com", "bad1", "x"),
            ("zhipin.com.evil.com", "bad2", "x"),
            ("google.com", "SID", "x"),
        ] {
            conn.execute(
                "INSERT INTO cookies VALUES (?1,'/',1,13380000000000000,?2,'',?3,1,2,0)",
                params![host, name, val.as_bytes()],
            )
            .unwrap();
        }
    }

    #[test]
    fn snapshot_succeeds_while_source_is_held_with_shared_read() {
        let dir = std::env::temp_dir().join(format!("kura-store-test-{}", rand::random::<u64>()));
        fs::create_dir_all(&dir).unwrap();
        let src = dir.join("Cookies");
        create_store(&src);

        let mut held = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(FILE_SHARE_READ_WRITE_DELETE)
            .open(&src)
            .unwrap();
        held.write_all(b"").unwrap();

        let snap = snapshot_cookies_db(&src).expect("shared snapshot must succeed while held");
        assert!(snap.db.is_file());
        let conn = open_snapshot(&snap).unwrap();
        let rows = read_platform_rows(&conn, Platform::Boss).unwrap();
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(rows.len(), 3, "only whitelisted hosts may be returned: {names:?}");
        assert!(names.contains(&"wt2") && names.contains(&"__zp_stoken__") && names.contains(&"sid"));
        assert!(!names.contains(&"bad1") && !names.contains(&"bad2") && !names.contains(&"SID"));
        assert_eq!(platform_activity(&conn, Platform::Boss).unwrap().0, 3);
        assert_eq!(platform_activity(&conn, Platform::Zhaopin).unwrap().0, 0);

        drop(conn);
        let snap_dir = snap.dir.clone();
        drop(snap);
        assert!(!snap_dir.exists(), "snapshot dir must be cleaned on drop");
        drop(held);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn converts_chromium_expiry_to_unix() {
        assert_eq!(expires_unix(0), None);
        assert_eq!(expires_unix(11_644_473_600 * 1_000_000), Some(0.0));
        let unix = expires_unix((11_644_473_600i64 + 1_900_000_000) * 1_000_000).unwrap();
        assert!((unix - 1_900_000_000.0).abs() < 1.0);
    }
}
