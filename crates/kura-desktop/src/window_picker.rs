use crate::events;
use kura_types::Platform;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::AppHandle;

/// Recognized Chromium/desktop browsers eligible for cross-window session picking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserKind {
    Chrome,
    Edge,
    Brave,
    Chromium,
    Opera,
    Vivaldi,
}

impl BrowserKind {
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Chrome => "Chrome",
            Self::Edge => "Edge",
            Self::Brave => "Brave",
            Self::Chromium => "Chromium",
            Self::Opera => "Opera",
            Self::Vivaldi => "Vivaldi",
        }
    }

    /// Classify a process executable name or full path (case-insensitive).
    pub fn from_process_name(raw: &str) -> Option<Self> {
        let base = raw
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(raw)
            .trim()
            .to_ascii_lowercase();
        match base.as_str() {
            "chrome.exe" | "chrome" | "google chrome" => Some(Self::Chrome),
            "msedge.exe" | "msedge" | "microsoft edge" => Some(Self::Edge),
            "brave.exe" | "brave" => Some(Self::Brave),
            "chromium.exe" | "chromium" => Some(Self::Chromium),
            "opera.exe" | "opera" => Some(Self::Opera),
            "vivaldi.exe" | "vivaldi" => Some(Self::Vivaldi),
            _ => None,
        }
    }
}

/// Metadata describing the top-level window beneath the user's cursor.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PickedWindowInfo {
    pub pid: u32,
    pub process_name: String,
    pub window_title: String,
    pub browser: Option<BrowserKind>,
    pub detected_platform: Option<Platform>,
    pub is_self: bool,
    /// Top-level HWND under the cursor (0 when unknown).
    #[serde(default)]
    pub hwnd: i64,
    /// Full executable image path of `pid`, e.g. `C:\...\chrome.exe`.
    #[serde(default)]
    pub image_path: String,
    /// Command line of `pid` when the same-user token allows reading it.
    #[serde(default)]
    pub command_line: Option<String>,
    /// `--remote-debugging-port` parsed from `command_line`, when present.
    #[serde(default)]
    pub remote_debugging_port: Option<u16>,
}

const PLATFORM_TITLE_HINTS: &[(Platform, &[&str])] = &[
    (Platform::Boss, &["boss直聘", "boss 直聘", "zhipin"]),
    (Platform::Zhaopin, &["智联", "zhaopin"]),
    (Platform::Liepin, &["猎聘", "liepin"]),
    (Platform::Job51, &["前程无忧", "51job"]),
    (Platform::Job58, &["58同城", "58 同城", "58.com"]),
    (Platform::Yupao, &["鱼泡", "yupao"]),
];

fn self_process_names() -> &'static [String] {
    static NAMES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| {
        let mut names = vec!["jobmother.exe".to_string(), "kura-desktop.exe".to_string()];
        if let Some(name) = std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()))
        {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        names
    })
}

/// Infer one of the 6 supported recruitment platforms from a browser window title.
pub fn detect_platform_from_title(title: &str) -> Option<Platform> {
    let lower = title.to_ascii_lowercase();
    PLATFORM_TITLE_HINTS
        .iter()
        .find(|(_, hints)| hints.iter().any(|h| lower.contains(h)))
        .map(|(platform, _)| *platform)
}

/// Tracks an active Spy++-style drag-to-pick gesture (0% CPU when idle).
#[derive(Clone, Default)]
pub struct WindowPickerManager {
    active: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
}

impl WindowPickerManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.active.store(false, Ordering::SeqCst);
    }

    pub fn start(&self, app: AppHandle) -> Result<(), String> {
        self.cancelled.store(false, Ordering::SeqCst);
        if self.active.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        #[cfg(windows)]
        {
            let active = self.active.clone();
            let cancelled = self.cancelled.clone();
            tauri::async_runtime::spawn(async move {
                run_windows_picker(app, active, cancelled).await;
            });
            Ok(())
        }
        #[cfg(not(windows))]
        {
            self.active.store(false, Ordering::SeqCst);
            events::emit_window_picker(&app, json!({ "phase": "cancelled" }));
            Err("当前系统暂不支持跨窗口拖拽拾取，请使用粘贴导入或扫码登录。".into())
        }
    }
}

#[cfg(windows)]
fn key_down(vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    unsafe { ((GetAsyncKeyState(vk.0 as i32) as u16) & 0x8000) != 0 }
}

#[cfg(windows)]
async fn run_windows_picker(
    app: AppHandle,
    active: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
) {
    use std::time::Duration;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_LBUTTON};
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let mut start_pt = POINT::default();
    let _ = unsafe { GetCursorPos(&mut start_pt) };
    let mut last_key: Option<(usize, String)> = None;
    let mut saw_button_down = false;
    let mut ticks = 0u32;

    loop {
        if cancelled.load(Ordering::SeqCst) || key_down(VK_ESCAPE) {
            events::emit_window_picker(&app, json!({ "phase": "cancelled" }));
            break;
        }
        let lbtn_down = key_down(VK_LBUTTON);
        saw_button_down |= lbtn_down;

        if let Some((hwnd_key, cx, cy, info)) = inspect_cursor_window() {
            if lbtn_down {
                let sig = (hwnd_key, info.window_title.clone());
                if last_key.as_ref() != Some(&sig) {
                    last_key = Some(sig);
                    events::emit_window_picker(&app, json!({ "phase": "hover", "window": info }));
                }
            } else if saw_button_down || ticks >= 1 {
                let dragged = ((cx - start_pt.x) as f64).hypot((cy - start_pt.y) as f64) >= 12.0
                    || !info.is_self;
                events::emit_window_picker(
                    &app,
                    json!({ "phase": "dropped", "dragged": dragged, "window": info }),
                );
                break;
            }
        } else if !lbtn_down && (saw_button_down || ticks >= 1) {
            events::emit_window_picker(&app, json!({ "phase": "cancelled" }));
            break;
        }

        ticks = ticks.saturating_add(1);
        if ticks > 7500 {
            events::emit_window_picker(&app, json!({ "phase": "cancelled" }));
            break;
        }
        tokio::time::sleep(Duration::from_millis(16)).await;
    }

    active.store(false, Ordering::SeqCst);
}

#[cfg(windows)]
pub fn inspect_cursor_window() -> Option<(usize, i32, i32, PickedWindowInfo)> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetCursorPos, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
        WindowFromPoint, GA_ROOT,
    };

    unsafe {
        let mut pt = POINT::default();
        GetCursorPos(&mut pt).ok()?;
        let raw_hwnd = WindowFromPoint(pt);
        if raw_hwnd.0.is_null() {
            return None;
        }
        let root_hwnd = GetAncestor(raw_hwnd, GA_ROOT);
        let hwnd = if root_hwnd.0.is_null() { raw_hwnd } else { root_hwnd };

        let mut pid: u32 = 0;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));

        let title_len = GetWindowTextLengthW(hwnd);
        let window_title = if title_len > 0 {
            let mut buf = vec![0u16; (title_len as usize) + 2];
            let written = GetWindowTextW(hwnd, &mut buf);
            String::from_utf16_lossy(&buf[..written.max(0) as usize])
        } else {
            String::new()
        };

        let proc_info = (pid != 0).then(|| crate::browser_process::query_process(pid)).flatten();
        let (process_name, image_path, command_line) = match proc_info {
            Some(info) => (
                info.file_name,
                info.image_path.to_string_lossy().to_string(),
                (!info.command_line.is_empty()).then_some(info.command_line),
            ),
            None => (String::new(), String::new(), None),
        };
        let remote_debugging_port = command_line
            .as_deref()
            .and_then(|c| crate::browser_process::parse_chrome_switches(c).remote_debugging_port);

        let is_self = pid == std::process::id()
            || (!process_name.is_empty()
                && self_process_names()
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case(&process_name)));
        let browser = (!is_self)
            .then(|| BrowserKind::from_process_name(&process_name))
            .flatten();
        let detected_platform = detect_platform_from_title(&window_title);

        Some((
            hwnd.0 as usize,
            pt.x,
            pt.y,
            PickedWindowInfo {
                pid,
                process_name,
                window_title,
                browser,
                detected_platform,
                is_self,
                hwnd: hwnd.0 as i64,
                image_path,
                command_line,
                remote_debugging_port,
            },
        ))
    }
}

/// Explicitly read plain Unicode text from the Windows clipboard when the user clicks
/// "从剪贴板一键导入".
#[cfg(windows)]
pub fn read_clipboard_text() -> Result<String, String> {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};

    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            let _ = unsafe { CloseClipboard() };
        }
    }

    const CF_UNICODETEXT: u32 = 13;
    unsafe {
        OpenClipboard(None).map_err(|e| format!("无法打开剪贴板: {e}"))?;
        let _guard = ClipboardGuard;
        let handle =
            GetClipboardData(CF_UNICODETEXT).map_err(|_| "剪贴板中没有文本内容".to_string())?;
        if handle.0.is_null() {
            return Err("剪贴板中没有文本内容".to_string());
        }
        let hglobal = HGLOBAL(handle.0);
        let ptr = GlobalLock(hglobal) as *const u16;
        if ptr.is_null() {
            return Err("无法读取剪贴板文本".to_string());
        }
        let mut len = 0usize;
        while *ptr.add(len) != 0 && len < 2 * 1024 * 1024 {
            len += 1;
        }
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
        let _ = GlobalUnlock(hglobal);
        Ok(text)
    }
}

#[cfg(not(windows))]
pub fn read_clipboard_text() -> Result<String, String> {
    Err("当前系统暂不支持直接读取剪贴板，请使用 Ctrl+V 粘贴导入。".into())
}

#[cfg(test)]
mod tests {
    use super::{detect_platform_from_title, BrowserKind};
    use kura_types::Platform;

    #[test]
    fn classifies_browser_executables_and_paths() {
        assert_eq!(
            BrowserKind::from_process_name(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            Some(BrowserKind::Chrome)
        );
        assert_eq!(BrowserKind::from_process_name("MSEDGE.EXE"), Some(BrowserKind::Edge));
        assert_eq!(BrowserKind::from_process_name("brave.exe"), Some(BrowserKind::Brave));
        assert_eq!(BrowserKind::from_process_name("chromium"), Some(BrowserKind::Chromium));
        assert_eq!(BrowserKind::from_process_name("opera.exe"), Some(BrowserKind::Opera));
        assert_eq!(BrowserKind::from_process_name("vivaldi.exe"), Some(BrowserKind::Vivaldi));
        assert_eq!(BrowserKind::from_process_name("WeChat.exe"), None);
        assert_eq!(BrowserKind::from_process_name("explorer.exe"), None);
    }

    #[test]
    fn detects_all_six_platforms_from_window_titles() {
        assert_eq!(
            detect_platform_from_title("「北京招聘」- BOSS直聘 - Google Chrome"),
            Some(Platform::Boss)
        );
        assert_eq!(detect_platform_from_title("zhipin.com/web/geek/jobs"), Some(Platform::Boss));
        assert_eq!(detect_platform_from_title("智联招聘 - 个人中心 - Microsoft Edge"), Some(Platform::Zhaopin));
        assert_eq!(detect_platform_from_title("猎聘网 | 招聘职位"), Some(Platform::Liepin));
        assert_eq!(detect_platform_from_title("前程无忧 51job 搜索"), Some(Platform::Job51));
        assert_eq!(detect_platform_from_title("58同城招聘 - 北京"), Some(Platform::Job58));
        assert_eq!(detect_platform_from_title("鱼泡直聘 - 招工信息"), Some(Platform::Yupao));
        assert_eq!(detect_platform_from_title("GitHub - Dashboard"), None);
    }
}
