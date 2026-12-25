//! GitHub Releases update checker & portable Windows self-updater.
//!
//! Security boundaries:
//! - Queries only `https://api.github.com/repos/likeyeee/JobMother/releases/latest`.
//! - Download & redirect targets are restricted to HTTPS GitHub release hosts.
//! - Verifies PE header (`MZ`), size bounds, and SHA-256 digest before swapping `jobmother.exe`.

use crate::events;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tauri::AppHandle;
use url::Url;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const RELEASES_PAGE_URL: &str = "https://github.com/likeyeee/JobMother/releases/latest";
const LATEST_RELEASE_API: &str = "https://api.github.com/repos/likeyeee/JobMother/releases/latest";
const MIN_EXE_BYTES: u64 = 1024 * 1024;
const MAX_EXE_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_version: String,
    pub has_update: bool,
    pub tag_name: String,
    pub release_url: String,
    pub download_url: Option<String>,
    pub asset_size: Option<u64>,
    pub expected_sha256: Option<String>,
    pub notes: String,
    pub published_at: String,
    pub can_self_update: bool,
}

fn parse_semver(raw: &str) -> Option<(u64, u64, u64, bool)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let without_build = trimmed.split('+').next()?;
    let (core, is_pre) = match without_build.split_once('-') {
        Some((c, _)) => (c, true),
        None => (without_build, false),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch, !is_pre))
}

/// Compare semantic versions: returns true strictly when `latest > current`.
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => false,
    }
}

/// Strictly allow HTTPS GitHub release download/redirect hosts only.
pub fn is_allowed_download_url(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw.trim()) else {
        return false;
    };
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str().map(|h| h.to_ascii_lowercase()) else {
        return false;
    };
    match host.as_str() {
        "github.com" => url.path().starts_with("/likeyeee/JobMother/releases/"),
        "objects.githubusercontent.com" | "release-assets.githubusercontent.com" => true,
        _ => false,
    }
}

/// Extract 64-hex SHA-256 from GitHub's `asset.digest` ("sha256:...") or release notes.
pub fn extract_expected_sha256(asset_digest: Option<&str>, release_body: &str) -> Option<String> {
    let valid_hex = |s: &str| {
        let t = s.trim().trim_matches('`');
        (t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit())).then(|| t.to_ascii_lowercase())
    };
    if let Some(d) = asset_digest {
        if let Some(hex) = d.strip_prefix("sha256:").and_then(valid_hex).or_else(|| valid_hex(d)) {
            return Some(hex);
        }
    }
    for line in release_body.lines() {
        if !line.to_ascii_lowercase().contains("jobmother.exe") {
            continue;
        }
        for tok in line.split(|c: char| !c.is_ascii_hexdigit()) {
            if let Some(hex) = valid_hex(tok) {
                return Some(hex);
            }
        }
    }
    None
}

fn github_client(timeout_secs: u64) -> Result<reqwest::Client, String> {
    let redirect = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 5 {
            return attempt.error("重定向次数过多");
        }
        if is_allowed_download_url(attempt.url().as_str()) {
            attempt.follow()
        } else {
            attempt.error("已拦截非 GitHub Release 重定向地址")
        }
    });
    reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .user_agent(format!("JobMother/{CURRENT_VERSION}"))
        .redirect(redirect)
        .build()
        .map_err(|e| format!("初始化 HTTP 客户端失败: {e}"))
}

/// Query GitHub Releases latest endpoint and compare with `CURRENT_VERSION`.
pub async fn check_for_update() -> Result<UpdateCheckResult, String> {
    let client = github_client(12)?;
    let resp = client
        .get(LATEST_RELEASE_API)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("连接 GitHub 检查更新失败: {e}"))?;

    if resp.status().as_u16() == 404 {
        return Err("仓库尚未发布任何 Release 版本".into());
    }
    if !resp.status().is_success() {
        return Err(format!("GitHub 返回状态码 {}", resp.status().as_u16()));
    }

    let meta: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析 Release 信息失败: {e}"))?;

    let tag_name = meta
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let latest_version = tag_name.trim_start_matches(['v', 'V']).to_string();
    if latest_version.is_empty() {
        return Err("Release 缺少有效版本号".into());
    }

    let release_url = meta
        .get("html_url")
        .and_then(Value::as_str)
        .filter(|u| is_allowed_download_url(u))
        .unwrap_or(RELEASES_PAGE_URL)
        .to_string();
    let notes = meta
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let published_at = meta
        .get("published_at")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let exe_asset = meta
        .get("assets")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter().find(|a| {
                a.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.eq_ignore_ascii_case("jobmother.exe"))
            })
        });

    let download_url = exe_asset
        .and_then(|a| a.get("browser_download_url").and_then(Value::as_str))
        .filter(|u| is_allowed_download_url(u))
        .map(str::to_string);
    let asset_size = exe_asset.and_then(|a| a.get("size").and_then(Value::as_u64));
    let asset_digest = exe_asset.and_then(|a| a.get("digest").and_then(Value::as_str));
    let expected_sha256 = extract_expected_sha256(asset_digest, &notes);
    let has_update = is_newer_version(CURRENT_VERSION, &latest_version);

    Ok(UpdateCheckResult {
        current_version: CURRENT_VERSION.to_string(),
        latest_version,
        has_update,
        tag_name,
        release_url,
        download_url: download_url.clone(),
        asset_size,
        expected_sha256,
        notes,
        published_at,
        can_self_update: cfg!(windows) && download_url.is_some(),
    })
}

/// Remove any leftover `jobmother.exe.old` / `.new` from a previous portable self-update.
pub fn cleanup_old_binary() {
    #[cfg(windows)]
    if let Ok(exe) = std::env::current_exe() {
        for suffix in ["exe.old", "exe.new"] {
            let p = exe.with_extension(suffix);
            if p.is_file() {
                let _ = fs::remove_file(&p);
            }
        }
    }
}

/// Open a strictly validated GitHub Releases URL in the system default browser.
pub fn open_releases_page(raw_url: Option<&str>) -> Result<(), String> {
    let url = raw_url
        .filter(|u| is_allowed_download_url(u))
        .unwrap_or(RELEASES_PAGE_URL);
    #[cfg(target_os = "windows")]
    let res = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
    #[cfg(target_os = "macos")]
    let res = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let res = std::process::Command::new("xdg-open").arg(url).spawn();
    res.map(|_| ()).map_err(|e| format!("无法打开浏览器: {e}"))
}

/// Download, SHA-256 verify, and atomically swap the running portable `jobmother.exe` on Windows.
/// Returns the path of the replaced executable ready to relaunch once this process exits.
#[cfg(windows)]
pub async fn download_and_stage_update(
    app: &AppHandle,
    download_url: &str,
    expected_sha256: Option<&str>,
) -> Result<PathBuf, String> {
    if !is_allowed_download_url(download_url) {
        return Err("下载地址不在 GitHub Releases 白名单内".into());
    }
    let current_exe =
        std::env::current_exe().map_err(|e| format!("无法定位当前程序路径: {e}"))?;
    let new_exe = current_exe.with_extension("exe.new");
    let old_exe = current_exe.with_extension("exe.old");
    let _ = fs::remove_file(&new_exe);

    let client = github_client(180)?;
    let mut resp = client
        .get(download_url)
        .send()
        .await
        .map_err(|e| format!("下载新版本失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("下载失败，HTTP 状态码 {}", resp.status().as_u16()));
    }
    let total = resp.content_length();
    if let Some(len) = total {
        if len > MAX_EXE_BYTES {
            return Err("更新包体积超出安全上限（128 MB）".into());
        }
    }

    let mut file = File::create(&new_exe).map_err(|e| format!("无法写入更新临时文件: {e}"))?;
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut magic = [0u8; 2];
    let mut magic_len = 0usize;
    let mut last_emit = Instant::now();

    events::emit_update_progress(app, 0, total, "downloading");

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| {
            let _ = fs::remove_file(&new_exe);
            format!("下载中断: {e}")
        })?
    {
        downloaded = downloaded.saturating_add(chunk.len() as u64);
        if downloaded > MAX_EXE_BYTES {
            drop(file);
            let _ = fs::remove_file(&new_exe);
            return Err("更新包体积超出安全上限（128 MB）".into());
        }
        if magic_len < 2 {
            let need = (2 - magic_len).min(chunk.len());
            magic[magic_len..magic_len + need].copy_from_slice(&chunk[..need]);
            magic_len += need;
        }
        hasher.update(&chunk);
        if let Err(e) = file.write_all(&chunk) {
            drop(file);
            let _ = fs::remove_file(&new_exe);
            return Err(format!("写入更新文件失败: {e}"));
        }
        if last_emit.elapsed() >= Duration::from_millis(120) {
            events::emit_update_progress(app, downloaded, total, "downloading");
            last_emit = Instant::now();
        }
    }
    file.flush().map_err(|e| format!("刷新更新文件失败: {e}"))?;
    drop(file);

    events::emit_update_progress(app, downloaded, total.or(Some(downloaded)), "verifying");

    if downloaded < MIN_EXE_BYTES || &magic != b"MZ" {
        let _ = fs::remove_file(&new_exe);
        return Err("下载的文件不是有效的 Windows 可执行程序".into());
    }

    let actual_sha: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if let Some(expected) = expected_sha256.map(|s| s.trim().to_ascii_lowercase()) {
        if !expected.is_empty() && actual_sha != expected {
            let _ = fs::remove_file(&new_exe);
            return Err("更新包 SHA-256 校验失败，已取消安装".into());
        }
    }

    // Windows allows renaming a running executable; swap current -> .old, .new -> current.
    let _ = fs::remove_file(&old_exe);
    fs::rename(&current_exe, &old_exe).map_err(|e| {
        let _ = fs::remove_file(&new_exe);
        format!("备份旧版本程序失败（请检查目录写权限）: {e}")
    })?;
    if let Err(e) = fs::rename(&new_exe, &current_exe) {
        let _ = fs::rename(&old_exe, &current_exe);
        let _ = fs::remove_file(&new_exe);
        return Err(format!("替换新版程序失败，已自动回滚: {e}"));
    }

    Ok(current_exe)
}

/// Spawn a hidden helper that waits for this PID to exit completely before starting `exe_path`.
#[cfg(windows)]
pub fn spawn_relaunch_after_exit(exe_path: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-WindowStyle",
            "Hidden",
            "-Command",
            "Wait-Process -Id $env:KURA_OLD_PID -ErrorAction SilentlyContinue; Start-Process -FilePath $env:KURA_NEW_EXE",
        ])
        .env("KURA_OLD_PID", std::process::id().to_string())
        .env("KURA_NEW_EXE", exe_path)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("启动重启器失败: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_versions_correctly() {
        assert!(is_newer_version("0.1.0", "0.1.1"));
        assert!(is_newer_version("0.1.0", "v0.2.0"));
        assert!(is_newer_version("0.1.9", "0.2.0"));
        assert!(is_newer_version("0.1.0-beta.1", "0.1.0"));
        assert!(!is_newer_version("0.1.0", "0.1.0"));
        assert!(!is_newer_version("0.2.0", "0.1.9"));
        assert!(!is_newer_version("0.1.0", "0.1.0-rc1"));
        assert!(!is_newer_version("0.1.0", "not-a-version"));
    }

    #[test]
    fn enforces_github_release_download_allowlist() {
        assert!(is_allowed_download_url(
            "https://github.com/likeyeee/JobMother/releases/download/v0.1.1/jobmother.exe"
        ));
        assert!(is_allowed_download_url(
            "https://github.com/likeyeee/JobMother/releases/tag/v0.1.1"
        ));
        assert!(is_allowed_download_url(
            "https://objects.githubusercontent.com/github-production-release-asset/123"
        ));
        assert!(is_allowed_download_url(
            "https://release-assets.githubusercontent.com/asset/123"
        ));
        assert!(!is_allowed_download_url(
            "http://github.com/likeyeee/JobMother/releases/download/v0.1.1/jobmother.exe"
        ));
        assert!(!is_allowed_download_url(
            "https://github.com/other/repo/releases/download/v0.1.1/jobmother.exe"
        ));
        assert!(!is_allowed_download_url("https://evil.example.com/jobmother.exe"));
    }

    #[test]
    fn extracts_sha256_from_digest_or_release_notes() {
        let digest = "8fd5fc9f7dc43d74435e2577f52883e6ff1d06d5beb2c35d1ec9de56710ef939";
        assert_eq!(
            extract_expected_sha256(Some(&format!("sha256:{digest}")), "").as_deref(),
            Some(digest)
        );
        let notes = format!("## SHA-256\n- `jobmother.exe`: `{digest}`\n");
        assert_eq!(extract_expected_sha256(None, &notes).as_deref(), Some(digest));
        assert_eq!(extract_expected_sha256(None, "no hash here"), None);
    }
}
