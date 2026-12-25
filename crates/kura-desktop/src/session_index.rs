//! Stable cookie fingerprint -> account_id index so a second drag of the same login refreshes
//! the existing isolated account instead of creating a duplicate card.
//!
//! Stored at `<data_dir>/session_index.json`; writes are atomic (temp file + rename).
use crate::session_import::ValidatedCookie;
use kura_types::Platform;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

const INDEX_FILE: &str = "session_index.json";

pub struct SessionIndex {
    path: PathBuf,
    inner: Mutex<HashMap<String, String>>,
}

impl SessionIndex {
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join(INDEX_FILE);
        let map = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<HashMap<String, String>>(&text).ok())
            .unwrap_or_default();
        Self {
            path,
            inner: Mutex::new(map),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, String>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn key(platform: Platform, fingerprint: &str) -> String {
        format!("{}:{fingerprint}", platform.as_str())
    }

    /// Hex SHA-256 over `platform + "\0" + sorted("name=value\0")`, truncated to 16 hex chars.
    pub fn fingerprint(platform: Platform, cookies: &[ValidatedCookie]) -> String {
        let mut parts: Vec<String> = cookies
            .iter()
            .map(|c| format!("{}={}", c.name, c.value))
            .collect();
        parts.sort();
        let mut hasher = Sha256::new();
        hasher.update(platform.as_str().as_bytes());
        hasher.update([0u8]);
        for part in parts {
            hasher.update(part.as_bytes());
            hasher.update([0u8]);
        }
        hasher.finalize()[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    pub fn lookup(&self, platform: Platform, fingerprint: &str) -> Option<String> {
        self.lock().get(&Self::key(platform, fingerprint)).cloned()
    }

    pub fn record(&self, platform: Platform, fingerprint: &str, account_id: &str) -> Result<(), String> {
        let mut guard = self.lock();
        guard.insert(Self::key(platform, fingerprint), account_id.to_string());
        self.persist(&guard)
    }

    pub fn forget(&self, platform: Platform, fingerprint: &str) {
        let mut guard = self.lock();
        if guard.remove(&Self::key(platform, fingerprint)).is_some() {
            let _ = self.persist(&guard);
        }
    }

    fn persist(&self, map: &HashMap<String, String>) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let text = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(|e| format!("写入会话索引失败: {e}"))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| format!("替换会话索引失败: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_import::{CookieSameSite, RawCookie};

    fn cookie(name: &str, value: &str) -> ValidatedCookie {
        ValidatedCookie::try_new(
            RawCookie {
                name: name.into(),
                value: value.into(),
                domain: ".zhipin.com".into(),
                path: "/".into(),
                http_only: true,
                secure: true,
                same_site: CookieSameSite::Lax,
                expires: None,
            },
            Platform::Boss,
        )
        .unwrap()
    }

    #[test]
    fn fingerprint_is_order_independent_and_platform_scoped() {
        let a = vec![cookie("wt2", "v1"), cookie("__zp_stoken__", "v2")];
        let b = vec![cookie("__zp_stoken__", "v2"), cookie("wt2", "v1")];
        let fp_a = SessionIndex::fingerprint(Platform::Boss, &a);
        assert_eq!(fp_a, SessionIndex::fingerprint(Platform::Boss, &b));
        assert_eq!(fp_a.len(), 16);
        assert_ne!(fp_a, SessionIndex::fingerprint(Platform::Zhaopin, &a));
        assert_ne!(
            fp_a,
            SessionIndex::fingerprint(Platform::Boss, &[cookie("wt2", "v1-new"), cookie("__zp_stoken__", "v2")])
        );
    }

    #[test]
    fn records_looks_up_and_forgets_on_disk() {
        let dir = std::env::temp_dir().join(format!("kura-index-test-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let idx = SessionIndex::load(&dir);
        idx.record(Platform::Boss, "abc123", "acct-1").unwrap();
        assert_eq!(idx.lookup(Platform::Boss, "abc123").as_deref(), Some("acct-1"));
        assert_eq!(idx.lookup(Platform::Zhaopin, "abc123"), None);

        let reloaded = SessionIndex::load(&dir);
        assert_eq!(reloaded.lookup(Platform::Boss, "abc123").as_deref(), Some("acct-1"));
        reloaded.forget(Platform::Boss, "abc123");
        assert_eq!(SessionIndex::load(&dir).lookup(Platform::Boss, "abc123"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
