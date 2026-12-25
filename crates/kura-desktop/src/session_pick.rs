//! Cross-window pick orchestration: provider chain -> dedupe/refresh account -> WebView2 hydration
//! -> nickname probe -> account card.
use crate::commands::{extract_account_id, run_blocking, AppState};
use crate::events;
use crate::session_import::{
    BrowserSessionProvider, CdpSessionProvider, ImportedSession, SessionImportError,
};
use crate::session_index::SessionIndex;
use crate::window_picker::PickedWindowInfo;
use kura_types::Platform;
use serde_json::{json, Value};
use std::sync::Arc;
use tauri::AppHandle;

fn needs_import(
    reason: &str,
    platform: Option<Platform>,
    window: &PickedWindowInfo,
    blocked_v20: usize,
    message: String,
) -> Value {
    json!({
        "status": "needs_import",
        "reason": reason,
        "platform": platform,
        "browser": window.browser,
        "windowTitle": window.window_title,
        "cdpAvailable": false,
        "blockedV20": blocked_v20,
        "message": message,
    })
}

fn classify_error(err: &SessionImportError) -> (&'static str, usize) {
    match err {
        SessionImportError::AppBoundLocked { blocked } => ("app_bound_locked", *blocked),
        SessionImportError::ProfileNotFound(_) => ("profile_not_found", 0),
        SessionImportError::NoCookies | SessionImportError::NoValidCookies(_) => ("no_cookies", 0),
        SessionImportError::DecryptFailed(_) => ("decrypt_failed", 0),
        SessionImportError::StoreFailed(_) => ("read_failed", 0),
        _ => ("cdp_or_adapter_failed", 0),
    }
}

fn nickname_selectors(platform: Platform) -> &'static [&'static str] {
    match platform {
        Platform::Boss => &[".nav-figure .name", ".user-name", ".geek-name", ".nav-figure .user-name"],
        Platform::Zhaopin => &[".user-info .name", ".resume-name", ".user-name", ".userinfo-name"],
        Platform::Liepin => &[".user-name", ".name-box .name", ".header-user .name"],
        Platform::Job51 => &[".user-name", ".uname", ".header-login .name", ".user_info .name"],
        Platform::Job58 => &[".user-name", ".header-user .name", ".userinfo .name"],
        Platform::Yupao => &[".user-name", ".nickname", ".header-user .name"],
    }
}

fn nickname_script(platform: Platform) -> String {
    let sels = serde_json::to_string(nickname_selectors(platform)).unwrap_or_else(|_| "[]".into());
    format!(
        "(function(){{var s={sels};for(var i=0;i<s.length;i++){{var e=document.querySelector(s[i]);if(e){{var t=(e.textContent||'').trim();if(t&&t.length<=32)return t;}}}}return '';}})()"
    )
}

fn sanitize_nickname(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(32)
        .collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[cfg(windows)]
async fn probe_nickname(
    host: &crate::webview_host::WebViewHost,
    account_id: &str,
    platform: Platform,
) -> Option<String> {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2ExecuteScriptCompletedHandler;
    use webview2_com::ExecuteScriptCompletedHandler;
    use windows::core::HSTRING;

    let tab_id = host.active_tab_id(account_id)?;
    let js = nickname_script(platform);
    for attempt in 0..20u32 {
        let (tx, rx) = tokio::sync::oneshot::channel::<Option<String>>();
        let tx_cell = Arc::new(std::sync::Mutex::new(Some(tx)));
        let js_owned = js.clone();
        if host
            .with_core_webview2(&tab_id, move |core| {
                let handler: ICoreWebView2ExecuteScriptCompletedHandler =
                    ExecuteScriptCompletedHandler::create(Box::new(move |hr, result| {
                        let value = hr.is_ok().then(|| {
                            serde_json::from_str::<Value>(&result.to_string())
                                .ok()
                                .and_then(|v| v.as_str().map(str::to_string))
                        })
                        .flatten();
                        if let Some(sender) =
                            tx_cell.lock().unwrap_or_else(|e| e.into_inner()).take()
                        {
                            let _ = sender.send(value);
                        }
                        Ok(())
                    }));
                let _ = unsafe { core.ExecuteScript(&HSTRING::from(js_owned.as_str()), &handler) };
            })
            .is_err()
        {
            return None;
        }
        if let Ok(Ok(Some(value))) =
            tokio::time::timeout(std::time::Duration::from_millis(1500), rx).await
        {
            if let Some(name) = sanitize_nickname(&value) {
                return Some(name);
            }
        }
        if attempt < 19 {
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        }
    }
    None
}

#[cfg(not(windows))]
async fn probe_nickname(
    _host: &crate::webview_host::WebViewHost,
    _account_id: &str,
    _platform: Platform,
) -> Option<String> {
    None
}

/// Fallback provider chain after store snapshot fails:
/// 1. loopback CDP (`--remote-debugging-port`, else 9222)
/// 2. `rookie` adapter (legacy v10/v11 profiles)
#[cfg(windows)]
async fn fallback_providers(
    window: &PickedWindowInfo,
    platform: Platform,
) -> Result<ImportedSession, SessionImportError> {
    let port = window.remote_debugging_port.unwrap_or(9222);
    match CdpSessionProvider::new(port).fetch_session(window, platform).await {
        Ok(session) => Ok(session),
        Err(cdp_err) => {
            tracing::debug!(error = %cdp_err, port, "CDP fallback unavailable after store snapshot");
            crate::session_import::RookieSessionProvider
                .fetch_session(window, platform)
                .await
        }
    }
}

#[cfg(windows)]
async fn pick_windows(
    app: &AppHandle,
    state: &AppState,
    window: &PickedWindowInfo,
) -> Result<Value, String> {
    use crate::chromium_session::{detect_platform_from_store, ChromiumStoreProvider};

    let platform = match window.detected_platform {
        Some(p) => Some(p),
        None => {
            let win = window.clone();
            tokio::task::spawn_blocking(move || detect_platform_from_store(&win))
                .await
                .ok()
                .flatten()
        }
    };
    let Some(platform) = platform else {
        return Ok(needs_import(
            "platform_unknown",
            None,
            window,
            0,
            "已命中浏览器窗口，但标题与本地会话都未识别到招聘平台，请在弹窗中选择平台并导入登录态。"
                .into(),
        ));
    };

    let mut blocked_v20 = 0usize;
    let session = match ChromiumStoreProvider.fetch_session(window, platform).await {
        Ok(session) => session,
        Err(store_err) => {
            if let SessionImportError::AppBoundLocked { blocked } = &store_err {
                blocked_v20 = *blocked;
            }
            tracing::debug!(
                error = %store_err,
                browser = ?window.browser,
                platform = platform.as_str(),
                "chromium store snapshot unavailable; trying fallbacks"
            );
            match fallback_providers(window, platform).await {
                Ok(session) => session,
                Err(_) => {
                    let (reason, blocked) = classify_error(&store_err);
                    let blocked_v20 = blocked_v20.max(blocked);
                    let message = if blocked_v20 > 0 {
                        format!(
                            "检测到 Chrome App-Bound (v20) 加密，{blocked_v20} 条 Cookie 无法直接解密。请在下方按 Ctrl+V 粘贴 Cookie / cURL，或使用浏览器 DevTools 的 Copy as cURL 导入。"
                        )
                    } else if matches!(
                        store_err,
                        SessionImportError::NoCookies | SessionImportError::NoValidCookies(_)
                    ) {
                        "目标浏览器的 Profile 中没有该招聘平台的登录 Cookie，请先在该浏览器中登录招聘网站，或粘贴 Cookie / cURL 导入。"
                            .to_string()
                    } else {
                        format!("自动读取浏览器 Cookie 未成功（{store_err}）。请在下方粘贴 Cookie / cURL 导入。")
                    };
                    return Ok(needs_import(reason, Some(platform), window, blocked_v20, message));
                }
            }
        }
    };

    apply_session(app, state, window, platform, session, blocked_v20).await
}

/// Create or refresh the account for a fetched session, hydrate it through WebView2's native
/// CookieManager, probe the nickname, and return the response payload.
async fn apply_session(
    app: &AppHandle,
    state: &AppState,
    window: &PickedWindowInfo,
    platform: Platform,
    session: ImportedSession,
    blocked_v20: usize,
) -> Result<Value, String> {
    let fingerprint = SessionIndex::fingerprint(platform, &session.cookies);
    let existing_id = state.session_index.lookup(platform, &fingerprint).filter(|id| {
        if state.manager.account_service(id).is_ok() {
            true
        } else {
            state.session_index.forget(platform, &fingerprint);
            false
        }
    });

    let (account_id, refreshed) = if let Some(id) = existing_id {
        (id, true)
    } else {
        let alias = match window.browser {
            Some(b) => format!("{} · {}", b.display_name(), platform.display_name()),
            None => format!("{} · 已导入", platform.display_name()),
        };
        let create_body = json!({
            "platform": platform.as_str(),
            "alias": alias,
            "note": format!("来源：{} 跨窗口拾取（{}）", window.process_name, session.source.as_str()),
        });
        let mgr = state.manager.clone();
        let created = run_blocking(move || mgr.account_create(create_body)).await?;
        let id = extract_account_id(&created)
            .ok_or_else(|| "创建账号后未返回 account_id".to_string())?;
        (id, false)
    };

    let blocked_for_response = blocked_v20.max(session.blocked_v20);
    let hydrated = state
        .browser
        .hydrate_account_session(
            &account_id,
            platform,
            session.cookies,
            session.user_agent,
        )
        .await?;

    // Silent login-state probe: read nickname & confirm live login state on the hydrated page.
    let nickname = probe_nickname(&state.browser, &account_id, platform).await;
    let _ = state
        .browser
        .check_account_login_state(
            &account_id,
            platform,
            kura_types::LoginProbeSource::SessionHydrated,
        )
        .await;
    if let Some(name) = &nickname {
        let mgr = state.manager.clone();
        let body = json!({ "accountId": account_id, "alias": name });
        if let Err(err) = tokio::task::spawn_blocking(move || mgr.account_update_meta(body)).await {
            tracing::debug!(error = %err, "nickname alias update task failed");
        }
    }

    let _ = state.session_index.record(platform, &fingerprint, &account_id);

    let mgr = state.manager.clone();
    let snap_id = account_id.clone();
    let account_val = run_blocking(move || mgr.account_snapshot(&snap_id))
        .await
        .unwrap_or_else(|_| json!({ "id": account_id }));

    events::emit_accounts_changed(app, if refreshed { "refreshed" } else { "imported" });

    Ok(json!({
        "status": "hydrated",
        "account": account_val,
        "injectedCount": hydrated.injected_count,
        "skippedCount": session.skipped_count,
        "blockedV20": blocked_for_response,
        "source": session.source.as_str(),
        "userAgentApplied": hydrated.user_agent_applied,
        "refreshed": refreshed,
        "identity": { "nickname": nickname },
    }))
}

/// Entry point used by the `session_probe_picked` Tauri command.
pub async fn pick_and_apply(
    app: &AppHandle,
    state: &AppState,
    window: &PickedWindowInfo,
) -> Result<Value, String> {
    #[cfg(windows)]
    {
        pick_windows(app, state, window).await
    }
    #[cfg(not(windows))]
    {
        let _ = (app, state, window);
        Err("当前系统暂不支持跨窗口拖拽拾取，请使用粘贴导入或扫码登录。".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_nickname() {
        assert_eq!(sanitize_nickname("  小王\u{0007}  ").as_deref(), Some("小王"));
        assert_eq!(sanitize_nickname("   "), None);
        assert_eq!(sanitize_nickname(&"a".repeat(80)).unwrap().chars().count(), 32);
    }

    #[test]
    fn nickname_script_embeds_platform_selectors() {
        let js = nickname_script(Platform::Boss);
        assert!(js.contains(".nav-figure .name") && js.contains("querySelector") && js.ends_with("})()"));
    }

    #[test]
    fn maps_errors_to_reasons() {
        assert_eq!(classify_error(&SessionImportError::AppBoundLocked { blocked: 2 }).0, "app_bound_locked");
        assert_eq!(classify_error(&SessionImportError::NoCookies).0, "no_cookies");
        assert_eq!(classify_error(&SessionImportError::ProfileNotFound("x".into())).0, "profile_not_found");
        assert_eq!(classify_error(&SessionImportError::DecryptFailed("x".into())).0, "decrypt_failed");
    }
}
