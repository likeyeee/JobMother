use tauri::{Theme, Window};

/// Sync main window theme with UI dark/light mode, including Win11 DWM caption bar color.
pub fn apply_window_theme(window: &Window, dark: bool) {
    let tauri_theme = if dark { Theme::Dark } else { Theme::Light };
    let _ = window.set_theme(Some(tauri_theme));

    #[cfg(windows)]
    {
        if let Ok(hwnd) = window.hwnd() {
            use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
            let value: i32 = if dark { 1 } else { 0 };
            unsafe {
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE,
                    (&value as *const i32).cast(),
                    std::mem::size_of::<i32>() as u32,
                );
            }
        }
    }
}
