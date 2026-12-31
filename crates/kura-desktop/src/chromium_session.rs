//! `BrowserSessionProvider` backed by a lock-free snapshot of the picked browser's own profile.
#![cfg(windows)]

use crate::browser_process::{
    candidate_profiles, fill_version, query_process, user_agent_for, ProfileDir,
};
use crate::chromium_crypto::{decrypt_rows, DecryptError};
use crate::chromium_store::{
    open_snapshot, platform_activity, read_platform_rows, snapshot_cookies_db,
};
use crate::session_import::{
    convert_raw_cookies, BrowserSessionProvider, ImportedSession, SessionImportError, SessionSource,
};
use crate::window_picker::{BrowserKind, PickedWindowInfo};
use async_trait::async_trait;
use kura_types::Platform;

/// Executable image path of the picked process (drop-time value or fallback `OpenProcess` query).
fn image_path_of(window: &PickedWindowInfo) -> std::path::PathBuf {
    if !window.image_path.trim().is_empty() {
        return std::path::PathBuf::from(window.image_path.trim());
    }
    query_process(window.pid)
        .map(|p| p.image_path)
        .unwrap_or_default()
}

fn try_candidate_profile(
    cand: &mut ProfileDir,
    window: &PickedWindowInfo,
    kind: BrowserKind,
    platform: Platform,
) -> Result<ImportedSession, SessionImportError> {
    let snapshot = snapshot_cookies_db(&cand.cookies_db)?;
    let conn = open_snapshot(&snapshot)?;
    let rows = read_platform_rows(&conn, platform)?;
    drop(conn);
    if rows.is_empty() {
        return Err(SessionImportError::NoCookies);
    }

    let report = decrypt_rows(&cand.local_state, &rows).map_err(|err| match err {
        DecryptError::AppBoundLocked { blocked } => SessionImportError::AppBoundLocked { blocked },
        other => SessionImportError::DecryptFailed(other.to_string()),
    })?;
    let (cookies, skipped) = convert_raw_cookies(report.cookies, platform);
    if cookies.is_empty() {
        return Err(SessionImportError::NoValidCookies(skipped + report.skipped));
    }

    fill_version(cand, &image_path_of(window));
    let user_agent = user_agent_for(kind, &cand.version);
    tracing::info!(
        browser = kind.display_name(),
        profile = %cand.profile_dir.display(),
        cookies = cookies.len(),
        blocked_v20 = report.blocked_v20,
        "chromium store snapshot decrypted"
    );
    Ok(ImportedSession {
        platform,
        cookies,
        user_agent,
        source: SessionSource::StoreSnapshot,
        skipped_count: skipped + report.skipped,
        blocked_v20: report.blocked_v20,
    })
}

/// Pick the first candidate profile containing decryptable whitelisted cookies for `platform`.
fn fetch_blocking(
    window: &PickedWindowInfo,
    platform: Platform,
) -> Result<ImportedSession, SessionImportError> {
    let kind = window.browser.ok_or_else(|| {
        SessionImportError::AdapterFailed("命中窗口不是受支持的浏览器".into())
    })?;
    let candidates = candidate_profiles(window)?;

    let mut last_err: Option<SessionImportError> = None;
    let mut blocked_total = 0usize;

    for mut cand in candidates {
        match try_candidate_profile(&mut cand, window, kind, platform) {
            Ok(session) => return Ok(session),
            Err(err) => {
                if let SessionImportError::AppBoundLocked { blocked } = err {
                    blocked_total = blocked_total.max(blocked);
                }
                last_err = Some(err);
            }
        }
    }

    if blocked_total > 0 {
        return Err(SessionImportError::AppBoundLocked {
            blocked: blocked_total,
        });
    }
    Err(last_err.unwrap_or(SessionImportError::NoCookies))
}

/// Session provider: profile resolution -> shared snapshot -> whitelist SQL -> DPAPI/AES-GCM.
pub struct ChromiumStoreProvider;

#[async_trait]
impl BrowserSessionProvider for ChromiumStoreProvider {
    async fn fetch_session(
        &self,
        window: &PickedWindowInfo,
        platform: Platform,
    ) -> Result<ImportedSession, SessionImportError> {
        let win = window.clone();
        tokio::task::spawn_blocking(move || fetch_blocking(&win, platform))
            .await
            .map_err(|e| SessionImportError::AdapterFailed(format!("快照任务异常: {e}")))?
    }
}

/// Fallback platform detection when the window title carries no platform keyword: scan the
/// 6 whitelisted recruitment domains in recent profiles and pick the most recently updated one.
pub fn detect_platform_from_store(window: &PickedWindowInfo) -> Option<Platform> {
    window.browser?;
    let candidates = candidate_profiles(window).ok()?;
    let mut best: Option<(i64, u64, Platform)> = None;

    for cand in candidates.iter().take(4) {
        let Ok(snapshot) = snapshot_cookies_db(&cand.cookies_db) else {
            continue;
        };
        let Ok(conn) = open_snapshot(&snapshot) else {
            continue;
        };
        for platform in Platform::ALL {
            let Ok((count, activity)) = platform_activity(&conn, platform) else {
                continue;
            };
            if count == 0 {
                continue;
            }
            if best.is_none_or(|(best_act, best_cnt, _)| (activity, count) > (best_act, best_cnt)) {
                best = Some((activity, count, platform));
            }
        }
    }
    best.map(|(_, _, p)| p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn protect_user(blob: &[u8]) -> Vec<u8> {
        use windows::Win32::Foundation::{LocalFree, HLOCAL};
        use windows::Win32::Security::Cryptography::{
            CryptProtectData, CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN,
        };
        unsafe {
            let input = CRYPT_INTEGER_BLOB {
                cbData: blob.len() as u32,
                pbData: blob.as_ptr() as *mut u8,
            };
            let mut out = CRYPT_INTEGER_BLOB::default();
            CryptProtectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
            .expect("CryptProtectData");
            let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            let _ = LocalFree(Some(HLOCAL(out.pbData as *mut core::ffi::c_void)));
            v
        }
    }

    #[tokio::test]
    async fn provider_reads_fake_chrome_profile_and_classifies_v20() {
        use aes_gcm::aead::{Aead, KeyInit};
        use aes_gcm::{Aes256Gcm, Key, Nonce};
        use base64::Engine as _;
        use sha2::{Digest, Sha256};

        let root =
            std::env::temp_dir().join(format!("kura-provider-test-{}", rand::random::<u64>()));
        let user_data = root.join("User Data");
        let network = user_data.join("Default").join("Network");
        std::fs::create_dir_all(&network).unwrap();
        let db_path = network.join("Cookies");

        let key = [9u8; 32];
        let nonce_bytes = [5u8; 12];
        let mut plain = Sha256::digest(b".zhipin.com").to_vec();
        plain.extend_from_slice(b"wt2-value");
        let ct = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key))
            .encrypt(Nonce::from_slice(&nonce_bytes), plain.as_slice())
            .unwrap();
        let enc = [b"v10".as_slice(), &nonce_bytes, &ct].concat();

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE cookies (
                host_key TEXT, path TEXT, is_secure INTEGER, expires_utc INTEGER,
                name TEXT, value TEXT, encrypted_value BLOB, is_httponly INTEGER,
                samesite INTEGER, last_update_utc INTEGER
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cookies VALUES (?1,'/',1,?2,'wt2','',?3,1,2,0)",
            rusqlite::params![
                ".zhipin.com",
                (11_644_473_600i64 + 1_900_000_000) * 1_000_000,
                enc
            ],
        )
        .unwrap();

        let dpapi_blob = [b"DPAPI".as_slice(), &protect_user(&key)].concat();
        let local_state = serde_json::json!({
            "os_crypt": { "encrypted_key": base64::engine::general_purpose::STANDARD.encode(&dpapi_blob) }
        });
        std::fs::write(user_data.join("Local State"), local_state.to_string()).unwrap();

        let window = PickedWindowInfo {
            process_name: "chrome.exe".to_string(),
            window_title: "「北京招聘」- BOSS直聘 - Google Chrome".to_string(),
            browser: Some(BrowserKind::Chrome),
            detected_platform: Some(Platform::Boss),
            command_line: Some(format!(
                r#""chrome.exe" --user-data-dir="{}" --profile-directory=Default"#,
                user_data.display()
            )),
            ..Default::default()
        };

        let session = ChromiumStoreProvider
            .fetch_session(&window, Platform::Boss)
            .await
            .expect("v10 profile must decrypt through DPAPI + AES-256-GCM");
        assert_eq!(session.source, SessionSource::StoreSnapshot);
        assert_eq!(session.cookies.len(), 1);
        assert_eq!(session.cookies[0].name, "wt2");
        assert_eq!(session.cookies[0].value, "wt2-value");
        assert!(session.cookies[0].http_only && session.cookies[0].secure);
        assert_eq!((session.blocked_v20, session.skipped_count), (0, 0));

        conn.execute(
            "UPDATE cookies SET encrypted_value = ?1 WHERE name = 'wt2'",
            rusqlite::params![b"v20deadbeefdeadbeefdeadbeef".to_vec()],
        )
        .unwrap();
        drop(conn);
        let err = ChromiumStoreProvider
            .fetch_session(&window, Platform::Boss)
            .await
            .expect_err("v20-only profile must be AppBoundLocked");
        assert!(
            matches!(err, SessionImportError::AppBoundLocked { blocked: 1 }),
            "unexpected error: {err}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    #[ignore = "reads the real local Chrome profile"]
    async fn real_chrome_profile_probe() {
        let Some(local) = std::env::var_os("LOCALAPPDATA") else {
            return;
        };
        let user_data = std::path::PathBuf::from(local).join("Google/Chrome/User Data");
        let mut profiles: Vec<_> = std::fs::read_dir(&user_data)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let db = entry.path().join("Network").join("Cookies");
                if !db.is_file() {
                    return None;
                }
                let mtime = std::fs::metadata(&db)
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                let count = snapshot_cookies_db(&db)
                    .ok()
                    .and_then(|s| open_snapshot(&s).ok())
                    .and_then(|c| read_platform_rows(&c, Platform::Boss).ok())
                    .map(|r| r.len())
                    .unwrap_or(0);
                (count > 0).then(|| (mtime, entry.path(), count))
            })
            .collect();
        profiles.sort_by_key(|entry| std::cmp::Reverse(entry.0));
        let Some((_, profile_dir, count)) = profiles.first() else {
            println!("[probe] no profile with BOSS cookies");
            return;
        };
        let profile_name = profile_dir.file_name().unwrap().to_string_lossy().to_string();
        println!("[probe] using profile {profile_name} boss_rows={count}");
        let window = PickedWindowInfo {
            process_name: "chrome.exe".to_string(),
            window_title: "BOSS直聘".to_string(),
            browser: Some(BrowserKind::Chrome),
            detected_platform: Some(Platform::Boss),
            image_path: r"C:\Program Files\Google\Chrome\Application\chrome.exe".to_string(),
            command_line: Some(format!(
                r#""chrome.exe" --user-data-dir="{}" --profile-directory="{}""#,
                user_data.display(),
                profile_name
            )),
            ..Default::default()
        };
        match ChromiumStoreProvider.fetch_session(&window, Platform::Boss).await {
            Ok(s) => println!(
                "[probe] OK cookies={} skipped={} blocked_v20={} ua={:?}",
                s.cookies.len(),
                s.skipped_count,
                s.blocked_v20,
                s.user_agent
            ),
            Err(err) => println!("[probe] fetch_session failed: {err}"),
        }
    }
}
