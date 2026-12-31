//! Process / command-line / profile-directory resolution for cross-window session picking.
//!
//! Windows-only. Read-only with respect to the target browser: only queries process metadata,
//! file version info and directory listings.
#![cfg(windows)]

use crate::session_import::SessionImportError;
use crate::window_picker::{BrowserKind, PickedWindowInfo};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::core::{PCWSTR, PWSTR};
use windows::Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation};
use windows::Win32::Foundation::{CloseHandle, HANDLE, NTSTATUS, UNICODE_STRING};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// Metadata of one running browser process.
#[derive(Debug, Clone)]
pub struct ProcessInfo {
    pub image_path: PathBuf,
    pub file_name: String,
    pub command_line: String,
}

/// Parsed Chromium switches relevant for profile resolution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChromeSwitches {
    pub user_data_dir: Option<PathBuf>,
    pub profile_directory: Option<String>,
    pub remote_debugging_port: Option<u16>,
}

/// One candidate profile directory of the picked browser.
#[derive(Debug, Clone)]
pub struct ProfileDir {
    pub profile_dir: PathBuf,
    pub cookies_db: PathBuf,
    pub local_state: PathBuf,
    pub version: String,
}

/// Open the process with `PROCESS_QUERY_LIMITED_INFORMATION`, read its full image path and,
/// when the same-user token permits it, its command line via
/// `NtQueryInformationProcess(ProcessCommandLineInformation = 60)`.
pub fn query_process(pid: u32) -> Option<ProcessInfo> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let result = (|| {
            let mut buf = vec![0u16; 1024];
            let mut size = buf.len() as u32;
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut size,
            )
            .ok()?;
            if size == 0 {
                return None;
            }
            let image_path = PathBuf::from(String::from_utf16_lossy(&buf[..size as usize]));
            let file_name = image_path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            Some(ProcessInfo {
                image_path,
                file_name,
                command_line: query_command_line(handle).unwrap_or_default(),
            })
        })();
        let _ = CloseHandle(handle);
        result
    }
}

fn query_command_line(handle: HANDLE) -> Option<String> {
    unsafe {
        let mut required: u32 = 0;
        let _ = NtQueryInformationProcess(
            handle,
            ProcessCommandLineInformation,
            std::ptr::null_mut(),
            0,
            &mut required,
        );
        if required == 0 {
            return None;
        }
        // Grow slightly: the kernel may report a size that is not 8-byte aligned.
        let mut raw = vec![0u64; (required as usize).div_ceil(8) + 2];
        for _ in 0..2 {
            let mut returned: u32 = 0;
            let status: NTSTATUS = NtQueryInformationProcess(
                handle,
                ProcessCommandLineInformation,
                raw.as_mut_ptr() as *mut core::ffi::c_void,
                (raw.len() * 8) as u32,
                &mut returned,
            );
            if status.0 >= 0 {
                let us = std::ptr::read_unaligned(raw.as_ptr() as *const UNICODE_STRING);
                let units = (us.Length as usize) / 2;
                if units == 0 || us.Buffer.0.is_null() {
                    return None;
                }
                return Some(String::from_utf16_lossy(std::slice::from_raw_parts(
                    us.Buffer.0,
                    units,
                )));
            }
            if returned > (raw.len() * 8) as u32 {
                raw = vec![0u64; (returned as usize).div_ceil(8) + 2];
            }
        }
        None
    }
}

/// Split a Windows command line into arguments using the MSVC `CommandLineToArgvW` rules.
pub fn split_windows_cmdline(cmdline: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut has_token = false;
    let mut chars = cmdline.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                has_token = true;
            }
            '\\' => {
                let mut backslashes = 1usize;
                while chars.peek() == Some(&'\\') {
                    chars.next();
                    backslashes += 1;
                }
                if chars.peek() == Some(&'"') {
                    chars.next();
                    for _ in 0..(backslashes / 2) {
                        cur.push('\\');
                    }
                    if backslashes % 2 == 1 {
                        cur.push('"');
                    } else {
                        in_quotes = !in_quotes;
                    }
                } else {
                    for _ in 0..backslashes {
                        cur.push('\\');
                    }
                }
                has_token = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if has_token {
                    args.push(std::mem::take(&mut cur));
                    has_token = false;
                }
            }
            c => {
                cur.push(c);
                has_token = true;
            }
        }
    }
    if has_token {
        args.push(cur);
    }
    args
}

/// Parse `--user-data-dir`, `--profile-directory` and `--remote-debugging-port` from a Chromium
/// command line. Unknown switches and positional arguments are ignored.
pub fn parse_chrome_switches(cmdline: &str) -> ChromeSwitches {
    let mut out = ChromeSwitches::default();
    for token in split_windows_cmdline(cmdline).into_iter().skip(1) {
        let Some((key, raw_val)) = token.strip_prefix("--").and_then(|s| s.split_once('=')) else {
            continue;
        };
        let val = raw_val.trim().trim_matches('"');
        if val.is_empty() {
            continue;
        }
        match key.trim().to_ascii_lowercase().as_str() {
            "user-data-dir" => out.user_data_dir = Some(PathBuf::from(val)),
            "profile-directory" => out.profile_directory = Some(val.to_string()),
            "remote-debugging-port" => {
                out.remote_debugging_port = val.parse::<u16>().ok().filter(|&p| p > 0);
            }
            _ => {}
        }
    }
    out
}

/// Default Chromium `User Data` root for a browser kind on Windows.
pub fn default_user_data_dir(kind: BrowserKind) -> Option<PathBuf> {
    let (env_var, rel): (&str, &[&str]) = match kind {
        BrowserKind::Chrome => ("LOCALAPPDATA", &["Google", "Chrome", "User Data"]),
        BrowserKind::Edge => ("LOCALAPPDATA", &["Microsoft", "Edge", "User Data"]),
        BrowserKind::Brave => ("LOCALAPPDATA", &["BraveSoftware", "Brave-Browser", "User Data"]),
        BrowserKind::Chromium => ("LOCALAPPDATA", &["Chromium", "User Data"]),
        BrowserKind::Opera => ("APPDATA", &["Opera Software", "Opera Stable"]),
        BrowserKind::Vivaldi => ("LOCALAPPDATA", &["Vivaldi", "User Data"]),
    };
    let mut dir = PathBuf::from(std::env::var_os(env_var)?);
    for seg in rel {
        dir.push(seg);
    }
    Some(dir)
}

fn cookies_db_in(dir: &Path) -> Option<PathBuf> {
    [dir.join("Network").join("Cookies"), dir.join("Cookies")]
        .into_iter()
        .find(|p| p.is_file())
}

fn mtime_key(path: &Path) -> std::time::SystemTime {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
}

fn make_profile_dir(user_data_dir: &Path, profile_dir: PathBuf, cookies_db: PathBuf) -> ProfileDir {
    ProfileDir {
        local_state: user_data_dir.join("Local State"),
        profile_dir,
        cookies_db,
        version: String::new(),
    }
}

/// Resolve candidate profiles for the picked browser, best first.
///
/// 1. `--user-data-dir` + `--profile-directory` (explicit win).
/// 2. Profiles under the default/explicit `User Data` root ordered by `Cookies` mtime descending.
pub fn candidate_profiles(win: &PickedWindowInfo) -> Result<Vec<ProfileDir>, SessionImportError> {
    let kind = win.browser.ok_or_else(|| {
        SessionImportError::AdapterFailed("命中窗口不是受支持的浏览器".into())
    })?;
    let switches = parse_chrome_switches(win.command_line.as_deref().unwrap_or_default());

    let user_data_dir = switches
        .user_data_dir
        .or_else(|| default_user_data_dir(kind))
        .ok_or_else(|| SessionImportError::ProfileNotFound("无法确定 User Data 目录".into()))?;

    let mut out = Vec::new();
    let mut push_unique = |cand: ProfileDir| {
        if out.len() < 8 && !out.iter().any(|c: &ProfileDir| c.cookies_db == cand.cookies_db) {
            out.push(cand);
        }
    };

    if let Some(profile) = switches.profile_directory.as_deref() {
        let dir = user_data_dir.join(profile);
        if let Some(db) = cookies_db_in(&dir) {
            push_unique(make_profile_dir(&user_data_dir, dir, db));
        }
    }

    // Opera keeps cookies directly in the user-data root.
    if let Some(db) = cookies_db_in(&user_data_dir) {
        push_unique(make_profile_dir(&user_data_dir, user_data_dir.clone(), db));
    }

    let mut scanned: Vec<_> = std::fs::read_dir(&user_data_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|dir| dir.is_dir())
        .filter_map(|dir| {
            let db = cookies_db_in(&dir)?;
            Some((mtime_key(&db), make_profile_dir(&user_data_dir, dir, db)))
        })
        .collect();
    scanned.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    for (_, cand) in scanned {
        push_unique(cand);
    }

    if out.is_empty() {
        return Err(SessionImportError::ProfileNotFound(format!(
            "{} 下未发现 Network/Cookies",
            user_data_dir.display()
        )));
    }
    Ok(out)
}

/// Fill `ProfileDir.version` from the browser executable's version resource.
pub fn fill_version(profile: &mut ProfileDir, image_path: &Path) {
    profile.version = browser_version(image_path).unwrap_or_default();
}

/// Read `ProductVersion` from the PE version resource of the browser executable.
pub fn browser_version(image_path: &Path) -> Option<String> {
    let wide: Vec<u16> = image_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(wide.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(PCWSTR(wide.as_ptr()), None, size, data.as_mut_ptr() as _).ok()?;
        for lang in ["040904b0", "040904e4", "04090000"] {
            let sub_w: Vec<u16> = format!("\\StringFileInfo\\{lang}\\ProductVersion")
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
            let mut len: u32 = 0;
            if VerQueryValueW(data.as_ptr() as _, PCWSTR(sub_w.as_ptr()), &mut ptr, &mut len)
                .as_bool()
                && !ptr.is_null()
                && len > 0
            {
                let slice = std::slice::from_raw_parts(ptr as *const u16, (len as usize) / 2);
                let text = String::from_utf16_lossy(slice)
                    .trim_matches('\0')
                    .trim()
                    .to_string();
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
    }
    None
}

/// Compose the browser User-Agent from its version so the embedded WebView2 presents
/// the same major version the cookies were minted under.
pub fn user_agent_for(kind: BrowserKind, version: &str) -> Option<String> {
    let major = version
        .trim()
        .split('.')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))?;
    let v = format!("{major}.0.0.0");
    let base = format!(
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{v} Safari/537.36"
    );
    Some(match kind {
        BrowserKind::Edge => format!("{base} Edg/{v}"),
        BrowserKind::Opera => format!("{base} OPR/{v}"),
        BrowserKind::Vivaldi => format!("{base} Vivaldi/{v}"),
        _ => base,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chrome_switches_quoted_and_defaults() {
        let cmd = r#""C:\Program Files\Google\Chrome\Application\chrome.exe" --user-data-dir="C:\Users\me\My Data" --profile-directory="Profile 1" --remote-debugging-port=9333 --flag"#;
        let sw = parse_chrome_switches(cmd);
        assert_eq!(sw.user_data_dir.as_deref(), Some(Path::new(r"C:\Users\me\My Data")));
        assert_eq!(sw.profile_directory.as_deref(), Some("Profile 1"));
        assert_eq!(sw.remote_debugging_port, Some(9333));

        let plain =
            parse_chrome_switches(r#"chrome.exe --user-data-dir=C:\tmp\ud --profile-directory=Default"#);
        assert_eq!(plain.user_data_dir.as_deref(), Some(Path::new(r"C:\tmp\ud")));
        assert_eq!(plain.profile_directory.as_deref(), Some("Default"));
        assert_eq!(plain.remote_debugging_port, None);
        assert_eq!(parse_chrome_switches("chrome.exe"), ChromeSwitches::default());
    }

    #[test]
    fn ignores_dashdash_inside_positional_url() {
        let sw = parse_chrome_switches(
            r#"chrome.exe --profile-directory=Default "https://example.com/?q=--user-data-dir=C:\evil""#,
        );
        assert_eq!(sw.user_data_dir, None);
        assert_eq!(sw.profile_directory.as_deref(), Some("Default"));
    }

    #[test]
    fn splits_windows_argv_with_escaped_quotes() {
        let argv = split_windows_cmdline(r#"exe "a b" c\ d "e\"f" g\\"#);
        assert_eq!(argv, vec!["exe", "a b", r"c\", "d", "e\"f", r"g\\"]);
    }

    #[test]
    fn composes_user_agent_from_major_version() {
        assert!(user_agent_for(BrowserKind::Chrome, "131.0.6778.86")
            .unwrap()
            .contains("Chrome/131.0.0.0"));
        assert!(user_agent_for(BrowserKind::Edge, "131.0.2903.70")
            .unwrap()
            .contains("Edg/131.0.0.0"));
        assert!(user_agent_for(BrowserKind::Chrome, "").is_none());
    }
}
