fn main() {
    // Tauri uses TaskDialogIndirect, which is exported by Common Controls v6.
    // The desktop binary gets this manifest from tauri-build. The console
    // executable must request it separately, including in test builds.
    if cfg!(feature = "webview")
        && std::env::var("TARGET").is_ok_and(|target| target.ends_with("-windows-msvc"))
    {
        #[cfg(windows)]
        tauri_winres::WindowsResource::new()
            .set_icon("../kura-desktop/icons/icon.ico")
            .compile()
            .expect("embed the Windows application icon");
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'");
    }
}
