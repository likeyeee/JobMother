//! Chromium cookie crypto: Local State key (user DPAPI) + AES-256-GCM, plus optional
//! App-Bound (`v20`) key recovery with explicit blocked-row reporting for UI fallback.
#![cfg(windows)]

use crate::chromium_store::{expires_unix, StoredCookie};
use crate::session_import::{CookieSameSite, RawCookie};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use sha2::{Digest, Sha256};
use std::path::Path;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptUnprotectData, CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecryptError {
    AppBoundLocked { blocked: usize },
    KeyMissing,
    Dpapi(String),
    BadPrefix(String),
    InvalidUtf8,
}

impl std::fmt::Display for DecryptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AppBoundLocked { blocked } => {
                write!(f, "App-Bound (v20) 加密挡住 {blocked} 条 Cookie")
            }
            Self::KeyMissing => f.write_str("Local State 缺少 os_crypt.encrypted_key"),
            Self::Dpapi(msg) => write!(f, "DPAPI 解密失败: {msg}"),
            Self::BadPrefix(prefix) => write!(f, "未知 Cookie 密文前缀: {prefix}"),
            Self::InvalidUtf8 => f.write_str("Cookie 明文不是合法 UTF-8"),
        }
    }
}

impl std::error::Error for DecryptError {}

#[derive(Debug, Default)]
pub struct DecryptReport {
    pub cookies: Vec<RawCookie>,
    pub blocked_v20: usize,
    pub skipped: usize,
}

/// Read a non-empty string field from `Local State` JSON by JSON Pointer.
pub(crate) fn read_local_state_str(
    local_state: &Path,
    pointer: &str,
) -> Result<Option<String>, String> {
    let text =
        std::fs::read_to_string(local_state).map_err(|e| format!("读取 Local State 失败: {e}"))?;
    let value: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("Local State JSON 无效: {e}"))?;
    Ok(value
        .pointer(pointer)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string))
}

/// User-level DPAPI unprotect (`CryptUnprotectData`), no UI prompt.
pub fn unprotect_user(blob: &[u8]) -> Result<Vec<u8>, DecryptError> {
    if blob.is_empty() {
        return Err(DecryptError::Dpapi("空数据".into()));
    }
    unsafe {
        let input = CRYPT_INTEGER_BLOB {
            cbData: blob.len() as u32,
            pbData: blob.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| DecryptError::Dpapi(format!("CryptUnprotectData: {e}")))?;
        if output.pbData.is_null() || output.cbData == 0 {
            return Err(DecryptError::Dpapi("DPAPI 返回空缓冲区".into()));
        }
        let plain = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(output.pbData as *mut core::ffi::c_void)));
        Ok(plain)
    }
}

/// Load the profile's 32-byte AES key from `<user-data-dir>/Local State`:
/// base64 -> strip `DPAPI` prefix -> user `CryptUnprotectData`.
pub fn load_local_state_key(local_state: &Path) -> Result<[u8; 32], DecryptError> {
    let encoded = read_local_state_str(local_state, "/os_crypt/encrypted_key")
        .ok()
        .flatten()
        .ok_or(DecryptError::KeyMissing)?;
    let raw = B64
        .decode(encoded)
        .map_err(|e| DecryptError::Dpapi(format!("encrypted_key base64: {e}")))?;
    let plain = unprotect_user(raw.strip_prefix(b"DPAPI").unwrap_or(&raw))?;
    <[u8; 32]>::try_from(plain.as_slice())
        .map_err(|_| DecryptError::Dpapi(format!("密钥长度异常: {} 字节（期望 32）", plain.len())))
}

/// AES-256-GCM open with explicit nonce and ciphertext+tag slices.
pub(crate) fn open_gcm_parts(key: &[u8; 32], nonce: &[u8], ct_with_tag: &[u8]) -> Option<Vec<u8>> {
    if nonce.len() != 12 || ct_with_tag.len() < 16 {
        return None;
    }
    Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key))
        .decrypt(Nonce::from_slice(nonce), ct_with_tag)
        .ok()
}

/// AES-256-GCM open with Chromium layout: `blob[0..12]` nonce, rest ciphertext + 16-byte tag.
fn open_gcm(key: &[u8; 32], blob: &[u8]) -> Option<Vec<u8>> {
    (blob.len() >= 12 + 16).then(|| open_gcm_parts(key, &blob[..12], &blob[12..]))?
}

/// Chromium DB v24+ prefixes plaintext with `SHA256(host_key)` (32 bytes); older rows do not.
pub(crate) fn decode_plain(plain: &[u8], host_key: &str) -> Option<String> {
    if plain.len() > 32 && plain[..32] == Sha256::digest(host_key.as_bytes())[..] {
        return String::from_utf8(plain[32..].to_vec()).ok();
    }
    String::from_utf8(plain.to_vec())
        .ok()
        .or_else(|| (plain.len() > 32).then(|| String::from_utf8(plain[32..].to_vec()).ok())?)
}

fn to_raw_cookie(row: &StoredCookie, value: String) -> RawCookie {
    RawCookie {
        name: row.name.clone(),
        value,
        domain: row.host_key.clone(),
        path: if row.path.trim().is_empty() {
            "/".to_string()
        } else {
            row.path.clone()
        },
        http_only: row.http_only,
        secure: row.secure,
        same_site: CookieSameSite::from_chromium_i64(row.same_site),
        expires: expires_unix(row.expires_utc),
    }
}

/// Decrypt all whitelisted rows (plaintext, v10/v11 user DPAPI+GCM, and v20 App-Bound recovery).
/// Unrecoverable `v20` rows are counted in `blocked_v20`; if none decrypt and `blocked_v20 > 0`,
/// returns `DecryptError::AppBoundLocked`.
pub fn decrypt_rows(
    local_state: &Path,
    rows: &[StoredCookie],
) -> Result<DecryptReport, DecryptError> {
    let mut report = DecryptReport::default();
    let mut key_cache: Option<Result<[u8; 32], DecryptError>> = None;
    let mut last_error: Option<DecryptError> = None;
    let mut v20_rows: Vec<&StoredCookie> = Vec::new();

    for row in rows {
        if row.name.trim().is_empty() {
            report.skipped += 1;
            continue;
        }
        if row.encrypted_value.is_empty() {
            if row.value.is_empty() {
                report.skipped += 1;
            } else {
                report.cookies.push(to_raw_cookie(row, row.value.clone()));
            }
            continue;
        }
        let Some((prefix, payload)) = row.encrypted_value.split_at_checked(3) else {
            report.skipped += 1;
            continue;
        };
        match prefix {
            b"v20" => {
                v20_rows.push(row);
                continue;
            }
            b"v10" | b"v11" => {}
            _ => {
                report.skipped += 1;
                last_error = Some(DecryptError::BadPrefix(
                    String::from_utf8_lossy(prefix).to_string(),
                ));
                continue;
            }
        }

        let key = key_cache.get_or_insert_with(|| load_local_state_key(local_state));
        let decrypted = key
            .as_ref()
            .ok()
            .and_then(|k| open_gcm(k, payload))
            // Pre-Chrome-80 legacy rows: the v10 payload itself is a DPAPI blob.
            .or_else(|| (prefix == b"v10").then(|| unprotect_user(payload).ok()).flatten());

        match decrypted {
            Some(plain) => match decode_plain(&plain, &row.host_key) {
                Some(value) => report.cookies.push(to_raw_cookie(row, value)),
                None => {
                    report.skipped += 1;
                    last_error = Some(DecryptError::InvalidUtf8);
                }
            },
            None => {
                report.skipped += 1;
                if let Err(err) = key {
                    last_error = Some(err.clone());
                }
            }
        }
    }

    if !v20_rows.is_empty() {
        let keys = match crate::appbound::recover_appbound_keys(local_state) {
            Ok(k) => k,
            Err(err) => {
                tracing::warn!(error = %err, "app-bound key recovery unavailable; v20 rows blocked");
                Vec::new()
            }
        };
        if keys.is_empty() {
            report.blocked_v20 += v20_rows.len();
        } else {
            for row in &v20_rows {
                let payload = &row.encrypted_value[3..];
                let decrypted = keys
                    .iter()
                    .find_map(|k| open_gcm(k, payload).and_then(|p| decode_plain(&p, &row.host_key)));
                match decrypted {
                    Some(value) => report.cookies.push(to_raw_cookie(row, value)),
                    None => report.blocked_v20 += 1,
                }
            }
            tracing::info!(
                v20_rows = v20_rows.len(),
                v20_blocked = report.blocked_v20,
                keys = keys.len(),
                "app-bound v20 recovery attempted"
            );
        }
    }

    if report.cookies.is_empty() {
        if report.blocked_v20 > 0 {
            return Err(DecryptError::AppBoundLocked {
                blocked: report.blocked_v20,
            });
        }
        if let Some(err) = last_error {
            return Err(err);
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_row(host: &str, encrypted: Vec<u8>) -> StoredCookie {
        StoredCookie {
            host_key: host.to_string(),
            path: "/".to_string(),
            secure: true,
            expires_utc: 0,
            name: "wt2".to_string(),
            value: String::new(),
            encrypted_value: encrypted,
            http_only: true,
            same_site: 1,
        }
    }

    #[test]
    fn decodes_host_bound_and_legacy_plaintexts() {
        let host = ".zhipin.com";
        let mut bound = Sha256::digest(host.as_bytes()).to_vec();
        bound.extend_from_slice(b"token-123");
        assert_eq!(decode_plain(&bound, host).as_deref(), Some("token-123"));
        assert_eq!(decode_plain(b"plain-value", host).as_deref(), Some("plain-value"));
        let mut other = vec![0xffu8; 32];
        other.extend_from_slice(b"value");
        assert_eq!(decode_plain(&other, host).as_deref(), Some("value"));
    }

    #[test]
    fn aes_gcm_roundtrip_and_v20_classification() {
        let key = [7u8; 32];
        let nonce_bytes = [3u8; 12];
        let mut plain = Sha256::digest(b"zhipin.com").to_vec();
        plain.extend_from_slice(b"wt2-value");
        let ct = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key))
            .encrypt(Nonce::from_slice(&nonce_bytes), plain.as_slice())
            .unwrap();
        let blob = [nonce_bytes.as_slice(), ct.as_slice()].concat();
        let opened = open_gcm(&key, &blob).unwrap();
        assert_eq!(decode_plain(&opened, "zhipin.com").as_deref(), Some("wt2-value"));

        let tmp =
            std::env::temp_dir().join(format!("kura-crypto-test-{}.json", rand::random::<u64>()));
        std::fs::write(&tmp, r#"{"os_crypt":{}}"#).unwrap();
        let rows = vec![sample_row(".zhipin.com", b"v20abcdefghijklmnop".to_vec())];
        assert_eq!(
            decrypt_rows(&tmp, &rows).unwrap_err(),
            DecryptError::AppBoundLocked { blocked: 1 }
        );
        let _ = std::fs::remove_file(tmp);
    }
}
