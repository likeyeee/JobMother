mod commands;
mod dialogs;
mod events;
mod lock;
mod session_import;
mod session_index;
mod session_pick;
mod spotlight_win;
mod theme;
mod updater;
mod webview_host;
mod window_picker;

#[cfg(windows)]
mod appbound;
#[cfg(windows)]
mod browser_process;
#[cfg(windows)]
mod chromium_crypto;
#[cfg(windows)]
mod chromium_session;
#[cfg(windows)]
mod chromium_store;

use commands::{is_service_running, AppState};
use kura_browser::spotlight::OVERLAY_HTML;
use kura_engine::{
    migrate_legacy_profile_dir, AccountAdapterFactory, AccountBrowserFactory, AccountManager,
};
use kura_types::{BrowserDriver, Platform, PlatformAdapter};
use lock::SingleInstanceLock;
use spotlight_win::{SpotlightRouter, SpotlightWindow, SPOTLIGHT_SCHEME};
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::http::Response;
use tauri::webview::{WebviewBuilder, WebviewWindowBuilder};
use tauri::window::WindowBuilder;
use tauri::{
    AppHandle, DragDropEvent, LogicalPosition, LogicalSize, Manager, PhysicalPosition, Position,
    Rect, Size, Webview, WebviewUrl, Window, WindowEvent,
};
use webview_host::WebViewHost;

const SPLASH_LABEL: &str = "splashscreen";
const SPLASH_FALLBACK_MS: u64 = 4500;

struct StartupFailure(String);

#[tauri::command]
fn startup_issue(app: AppHandle) -> Option<String> {
    app.try_state::<StartupFailure>()
        .map(|issue| issue.0.clone())
}

struct SplashState {
    closed: Arc<AtomicBool>,
}

fn fit_ui_webview(win: &Window, ui: &Webview) {
    if let Ok(inner) = win.inner_size() {
        let _ = ui.set_bounds(Rect {
            position: Position::Physical(PhysicalPosition { x: 0, y: 0 }),
            size: Size::Physical(inner),
        });
    }
}

/// Ensure WebView2's native external file drag-and-drop stays enabled on `"ui"` so Windows OLE
/// accepts dragged files (`+ Copy`) and delivers `DataTransfer.files` directly to HTML5 drop.
fn enable_external_drop(ui: &Webview) {
    #[cfg(windows)]
    {
        let _ = ui.with_webview(|pw| unsafe {
            use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller4;
            use windows::core::Interface;
            if let Ok(c4) = pw.controller().cast::<ICoreWebView2Controller4>() {
                let _ = c4.SetAllowExternalDrop(true);
            }
        });
    }
    #[cfg(not(windows))]
    let _ = ui;
}

fn finish_splashscreen(app: &AppHandle) {
    let already = app
        .try_state::<SplashState>()
        .map(|s| s.closed.swap(true, Ordering::SeqCst))
        .unwrap_or(false);
    if already {
        return;
    }
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(splash) = handle.get_webview_window(SPLASH_LABEL) {
            let _ = splash.close();
        }
        if let Some(main_win) = handle.get_window("main") {
            let _ = main_win.show();
            let _ = main_win.set_focus();
            if let Some(ui) = handle.get_webview("ui") {
                fit_ui_webview(&main_win, &ui);
                enable_external_drop(&ui);
            }
        }
        if let Some(state) = handle.try_state::<AppState>() {
            state.browser.on_window_resized();
        }
    });
}

#[tauri::command]
fn close_splashscreen(app: AppHandle) {
    finish_splashscreen(&app);
}

fn build_account_adapter_factory() -> AccountAdapterFactory {
    Arc::new(
        |_account_id: &str, platform: Platform, driver: Option<Arc<dyn BrowserDriver>>| -> Option<Arc<dyn PlatformAdapter>> {
            match platform {
                Platform::Boss | Platform::Zhaopin | Platform::Liepin => {
                    kura_adapters_a::create_adapter(platform, driver, None)
                }
                Platform::Job51 => Some(Arc::new(kura_adapters_b::Job51Adapter::new(driver))),
                Platform::Job58 => Some(Arc::new(kura_adapters_b::Job58Adapter::new())),
                Platform::Yupao => Some(Arc::new(kura_adapters_b::YupaoAdapter::new(driver))),
            }
        },
    )
}

fn build_browser_factory(host: WebViewHost) -> AccountBrowserFactory {
    Arc::new(move |account_id: &str, platform: Platform| -> Option<Arc<dyn BrowserDriver>> {
        host.register_account(account_id, platform);
        #[cfg(windows)]
        {
            let acct_host = Arc::new(webview_host::AccountWebViewHost {
                parent: host.clone(),
                account_id: account_id.to_string(),
            });
            let sink = host.spotlight_router().sink_for(account_id);
            let drv = Arc::new(kura_browser::webview2_cdp::WebView2CdpDriver::new(
                Some(acct_host),
                sink,
                None,
            ));
            host.attach_account_driver(account_id, platform, drv.clone());
            Some(drv)
        }
        #[cfg(not(windows))]
        {
            let _ = platform;
            None
        }
    })
}

fn open_account_manager(
    data_dir: &std::path::Path,
    browser_host: &WebViewHost,
) -> Result<Arc<AccountManager>, String> {
    let tauri::async_runtime::RuntimeHandle::Tokio(rt_handle) = tauri::async_runtime::handle();
    let _rt_guard = rt_handle.enter();
    let manager = Arc::new(
        AccountManager::open_with_account_adapters(
            data_dir,
            Some(build_browser_factory(browser_host.clone())),
            Some(build_account_adapter_factory()),
            None,
        )
        .map_err(|e| format!("初始化 AccountManager 失败: {e}"))?,
    );
    manager.attach_runtime(rt_handle.clone());
    let weak_manager = Arc::downgrade(&manager);
    browser_host.set_login_state_handler(move |acct_id, observed, source| {
        weak_manager.upgrade()
            .and_then(|mgr| mgr.set_account_login_state(acct_id, observed, source).ok())
            .map(|tr| tr.next)
            .unwrap_or(observed)
    });
    let reg = manager.registry();
    if reg.migrated_from_legacy {
        if let Some(default_acct) = reg.accounts.iter().find(|a| a.id == "default") {
            let _ = migrate_legacy_profile_dir(data_dir, default_acct.platform);
        }
    }
    for acct in &reg.accounts {
        browser_host.register_account_with_login(&acct.id, acct.platform, acct.login_state);
    }
    Ok(manager)
}

/// Run a single CLI operation on the native event loop. The hidden owner window
/// hosts only the selected account's WebView2. There is no shell UI or IPC server.
#[cfg(windows)]
pub fn with_background_account<F, Fut, T>(
    root: std::path::PathBuf,
    account_id: String,
    operation: F,
) -> Result<T, String>
where
    F: FnOnce(Arc<kura_engine::KuraService>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<T, String>> + Send + 'static,
    T: Send + 'static,
{
    let id = kura_types::validate_account_id(&account_id).map_err(|e| e.to_string())?;
    if !root.join("accounts.json").is_file() {
        return Err("找不到账号注册表，请先在桌面端登录或指定 KURA_DATA_DIR".into());
    }
    let _instance = SingleInstanceLock::acquire(&root)?;
    let (tx, rx) = std::sync::mpsc::channel();
    let app = tauri::Builder::default()
        .setup(move |app| {
            let handle = app.handle().clone();
            let host = WebViewHost::new(
                handle.clone(),
                root.clone(),
                SpotlightRouter::new(SpotlightWindow::new(handle.clone(), root.clone())),
            );
            let setup = (|| -> Result<_, String> {
                WindowBuilder::new(app, "main")
                    .visible(false)
                    .skip_taskbar(true)
                    .inner_size(1280.0, 850.0)
                    .build()
                    .map_err(|err| err.to_string())?;
                let manager = open_account_manager(&root, &host)?;
                let service = manager.account_service(&id).map_err(|e| e.to_string())?;
                Ok((manager, service))
            })();
            tauri::async_runtime::spawn(async move {
                let result = match setup {
                    Ok((manager, service)) => {
                        host.set_account_running(&id, true);
                        let result = tokio::spawn(operation(service)).await
                            .unwrap_or_else(|_| Err("后台任务异常中断，请核对投递记录".into()));
                        manager.shutdown().await;
                        host.destroy_all();
                        result
                    }
                    Err(e) => Err(e),
                };
                let _ = tx.send(result);
                handle.exit(0);
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .map_err(|e| format!("启动 WebView2 失败：{e}"))?;
    app.run_return(|_, _| {});
    rx.try_recv().map_err(|_| "后台窗口已关闭，请核对任务状态".to_string())?
}

pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();

    let data_dir = kura_types::data_dir();
    updater::cleanup_old_binary();
    let instance_lock = match SingleInstanceLock::acquire(&data_dir) {
        Ok(lock) => lock,
        Err(msg) => {
            eprintln!("{msg}");
            return;
        }
    };
    let ui_webview_dir = data_dir.join("ui-webview");
    let _ = fs::create_dir_all(&ui_webview_dir);

    let quitting = Arc::new(AtomicBool::new(false));
    let quit_prompting = Arc::new(AtomicBool::new(false));

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .register_uri_scheme_protocol(SPOTLIGHT_SCHEME, |_ctx, _req| {
            Response::builder()
                .status(200)
                .header("Content-Type", "text/html; charset=utf-8")
                .header("Cache-Control", "no-store")
                .body(OVERLAY_HTML.as_bytes().to_vec())
                .unwrap_or_else(|_| Response::new(Vec::new()))
        })
        .setup(move |app| {
            app.manage(instance_lock);

            let app_handle = app.handle().clone();
            let (init_w, init_h, min_w, min_h, init_pos) = match app.primary_monitor().ok().flatten() {
                Some(mon) => {
                    let scale = mon.scale_factor().max(1.0);
                    let wa = mon.work_area();
                    let work_w = (wa.size.width as f64 / scale).max(640.0);
                    let work_h = (wa.size.height as f64 / scale).max(480.0);
                    let min_w = 860.0_f64.min(work_w);
                    let min_h = 600.0_f64.min(work_h);
                    let w = (work_w * 0.92).min(1360.0).max(min_w);
                    let h = (work_h * 0.90).min(880.0).max(min_h);
                    let x = wa.position.x as f64 / scale + ((work_w - w) * 0.5).max(0.0);
                    let y = wa.position.y as f64 / scale + ((work_h - h) * 0.5).max(0.0);
                    (w, h, min_w, min_h, Some((x, y)))
                }
                None => (1240.0, 760.0, 860.0, 600.0, None),
            };

            app.manage(SplashState {
                closed: Arc::new(AtomicBool::new(false)),
            });

            // Frameless 640x400 splash while main initializes.
            let splash_win = WebviewWindowBuilder::new(
                app,
                SPLASH_LABEL,
                WebviewUrl::App("splash.html?bar=1".into()),
            )
            .title("JobMother")
            .inner_size(640.0, 400.0)
            .decorations(false)
            .shadow(true)
            .resizable(false)
            .always_on_top(true)
            .center()
            .data_directory(ui_webview_dir.clone())
            .build()?;

            let splash_app = app_handle.clone();
            splash_win.on_window_event(move |event| {
                if matches!(event, WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed) {
                    finish_splashscreen(&splash_app);
                }
            });

            let fallback_app = app_handle.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(SPLASH_FALLBACK_MS)).await;
                finish_splashscreen(&fallback_app);
            });

            let mut win_builder = WindowBuilder::new(app, "main")
                .title("JobMother · 多平台求职工作台")
                .decorations(false)
                .shadow(true)
                .resizable(true)
                .visible(false)
                .inner_size(init_w, init_h)
                .min_inner_size(min_w, min_h);
            if let Some((x, y)) = init_pos {
                win_builder = win_builder.position(x, y);
            }
            let main_win = win_builder.build()?;

            // Pin UI WebView2 profile under `./data/ui-webview`, enable WS_CLIPSIBLINGS, and
            // disable wry's one-shot OLE drag-drop override (which forces SetAllowExternalDrop(false)
            // and causes Windows to show the prohibited cursor on hidden/async child HWNDs).
            let ui_view = main_win.add_child(
                WebviewBuilder::new("ui", WebviewUrl::App("index.html".into()))
                    .data_directory(ui_webview_dir)
                    .disable_drag_drop_handler()
                    .auto_resize(),
                LogicalPosition::new(0.0, 0.0),
                LogicalSize::new(init_w, init_h),
            )?;
            fit_ui_webview(&main_win, &ui_view);
            webview_host::enable_clipsiblings(&ui_view);
            enable_external_drop(&ui_view);

            // Secondary native drag-drop bridge for outer `main` window borders.
            fn forward_drag_drop(
                app: &AppHandle,
                win: &Window,
                last_over: &Mutex<Option<Instant>>,
                dd: &DragDropEvent,
            ) {
                let sf = win.scale_factor().unwrap_or(1.0);
                let mut guard = last_over.lock().unwrap_or_else(|e| e.into_inner());
                let (phase, paths, pos) = match dd {
                    DragDropEvent::Enter { paths, position } => {
                        *guard = None;
                        ("enter", Some(paths.as_slice()), Some((position.x, position.y)))
                    }
                    DragDropEvent::Over { position } => {
                        let now = Instant::now();
                        if guard.is_some_and(|p| now.duration_since(p) < Duration::from_millis(40)) {
                            return;
                        }
                        *guard = Some(now);
                        ("over", None, Some((position.x, position.y)))
                    }
                    DragDropEvent::Drop { paths, position } => {
                        *guard = None;
                        ("drop", Some(paths.as_slice()), Some((position.x, position.y)))
                    }
                    DragDropEvent::Leave => {
                        *guard = None;
                        ("leave", None, None)
                    }
                    _ => return,
                };
                drop(guard);
                events::emit_file_drag(
                    app,
                    events::build_file_drag_payload(phase, paths, pos, sf),
                );
            }
            let dnd_last_over = Arc::new(Mutex::new(None::<Instant>));

            let spotlight = SpotlightRouter::new(SpotlightWindow::new(
                app_handle.clone(),
                data_dir.clone(),
            ));
            spotlight.bind_main_window(&main_win);

            let browser_host = WebViewHost::new(app_handle.clone(), data_dir.clone(), spotlight.clone());

            let manager = match open_account_manager(&data_dir, &browser_host) {
                Ok(manager) => manager,
                Err(reason) => {
                    let hint = if reason.contains("accounts.json") {
                        "账号注册表 accounts.json 无法读取。"
                    } else if reason.contains("global-preset.yaml") {
                        "全局配置 global-preset.yaml 无法读取或未通过校验。"
                    } else {
                        "无法加载本地数据，请检查目录权限、磁盘空间及配置文件。"
                    };
                    app.manage(StartupFailure(hint.into()));
                    finish_splashscreen(&app_handle);
                    return Ok(());
                }
            };

            let mgr_reaper = manager.clone();
            browser_host.spawn_idle_reaper(move || mgr_reaper.registry().idle_unload_minutes);

            let mgr_ev = manager.clone();
            let host_ev = browser_host.clone();
            events::spawn_account_event_bridge(app_handle.clone(), manager.subscribe(), move |acct_id| {
                if let Ok(svc) = mgr_ev.account_service(acct_id) {
                    host_ev.set_account_running(acct_id, is_service_running(&svc));
                }
            });

            // Unified main-window lifecycle handler (resize, focus, clean quit confirmation).
            let win_ev = main_win.clone();
            let ui_ev = ui_view.clone();
            let host_win = browser_host.clone();
            let spot_win = spotlight.clone();
            let mgr_win = manager.clone();
            let app_win = app_handle.clone();
            let q_flag = quitting.clone();
            let qp_flag = quit_prompting.clone();
            let dnd_lo_win = dnd_last_over.clone();
            main_win.on_window_event(move |event| match event {
                WindowEvent::DragDrop(dd) => {
                    forward_drag_drop(&app_win, &win_ev, &dnd_lo_win, dd);
                }
                WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                    fit_ui_webview(&win_ev, &ui_ev);
                    host_win.on_window_resized();
                    if matches!(event, WindowEvent::Resized(_)) && win_ev.is_minimized().unwrap_or(false) {
                        events::emit_window_focus(&app_win, false);
                    }
                }
                WindowEvent::Focused(focused) => events::emit_window_focus(&app_win, *focused),
                WindowEvent::CloseRequested { api, .. } => {
                    if q_flag.load(Ordering::SeqCst) {
                        return;
                    }
                    if mgr_win.is_any_busy_or_scheduled() {
                        api.prevent_close();
                        if qp_flag.swap(true, Ordering::SeqCst) {
                            return;
                        }
                        let (mgr, host, spot, app, q, qp) = (
                            mgr_win.clone(),
                            host_win.clone(),
                            spot_win.clone(),
                            app_win.clone(),
                            q_flag.clone(),
                            qp_flag.clone(),
                        );
                        tauri::async_runtime::spawn(async move {
                            if dialogs::confirm_quit(&app).await {
                                mgr.shutdown().await;
                                host.destroy_all();
                                spot.destroy();
                                q.store(true, Ordering::SeqCst);
                                app.exit(0);
                            } else {
                                qp.store(false, Ordering::SeqCst);
                            }
                        });
                    } else {
                        host_win.destroy_all();
                        spot_win.destroy();
                        q_flag.store(true, Ordering::SeqCst);
                    }
                }
                _ => {}
            });

            app.manage(AppState {
                manager,
                browser: browser_host,
                picker: window_picker::WindowPickerManager::new(),
                session_index: Arc::new(session_index::SessionIndex::load(&data_dir)),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            startup_issue,
            commands::account_retry_mount,
            commands::accounts_list,
            commands::account_create,
            commands::account_update_meta,
            commands::account_remove,
            commands::account_snapshot,
            commands::account_start,
            commands::account_control,
            commands::batch_control,
            commands::account_check_login,
            commands::account_save_config,
            commands::account_preview_viewport,
            commands::account_browser_open,
            commands::account_browser_navigate,
            commands::account_browser_tab,
            commands::account_open_job,
            commands::account_resume_action,
            commands::account_schedule_action,
            commands::account_reply_action,
            commands::account_reply_conversation,
            commands::account_resolve_reply,
            commands::account_auto_reply_action,
            commands::account_resolve_delivery,
            commands::account_diagnostics_query,
            commands::account_greetings_list,
            commands::global_preset_get,
            commands::global_preset_save,
            commands::global_settings_save,
            commands::global_resume_action,
            commands::llm_action,
            commands::all_deliveries,
            commands::all_replies,
            commands::all_logs,
            commands::export_history_csv,
            commands::export_diagnostics_json,
            commands::export_config_json,
            commands::import_config_json,
            commands::open_data_dir,
            commands::set_theme,
            commands::window_picker_start,
            commands::window_picker_cancel,
            commands::session_probe_picked,
            commands::session_import_and_create,
            commands::app_check_update,
            commands::app_apply_update,
            close_splashscreen,
        ])
        .run(tauri::generate_context!())
        .expect("error while running JobMother");
}

#[cfg(test)]
mod tests {
    #[test]
    fn ui_webview_uses_native_external_drop_instead_of_wry_override() {
        let src = include_str!("lib.rs");
        let code_only = src.split("#[cfg(test)]").next().unwrap_or(src);
        assert!(
            code_only.contains(".disable_drag_drop_handler()"),
            "ui child webview must disable wry's broken OLE drag-drop override so Windows does not show prohibited cursor"
        );
        assert!(
            code_only.contains("SetAllowExternalDrop(true)"),
            "ui child webview must explicitly ensure WebView2 AllowExternalDrop stays enabled"
        );
    }
}
