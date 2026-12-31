use crate::dialogs;
use crate::events;
use crate::session_import::{
    parse_session_payload, BrowserSessionProvider, CdpSessionProvider, SessionSource,
};
use crate::theme;
use crate::updater;
use crate::webview_host::{is_valid_job_url, ViewportBounds, WebViewHost};
use crate::window_picker::{read_clipboard_text, PickedWindowInfo, WindowPickerManager};
use kura_engine::{AccountManager, KuraService};
use kura_types::{platform_for_url, LoginProbeSource, LoginState, Platform};
use serde_json::{json, Value};
use std::fs;
use std::process::Command;
use std::str::FromStr;
use std::sync::Arc;
use tauri::ipc::{InvokeBody, Request};
use tauri::{AppHandle, Manager, State};

#[derive(Clone)]
pub struct AppState {
    pub manager: Arc<AccountManager>,
    pub browser: WebViewHost,
    pub picker: WindowPickerManager,
    pub session_index: Arc<crate::session_index::SessionIndex>,
}

fn req_json(req: &Request<'_>) -> Value {
    match req.body() {
        InvokeBody::Json(v) => v.clone(),
        _ => json!({}),
    }
}

fn get_str<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| v.get(*k).and_then(Value::as_str))
}

fn get_trimmed(v: &Value, keys: &[&str]) -> Option<String> {
    get_str(v, keys)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn get_bool(v: &Value, keys: &[&str]) -> Option<bool> {
    keys.iter().find_map(|k| v.get(*k).and_then(Value::as_bool))
}

fn get_f64(v: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|k| v.get(*k).and_then(Value::as_f64))
}

fn optional_account_id(v: &Value) -> Option<String> {
    get_trimmed(v, &["accountId", "account_id"])
}

fn require_account_id(v: &Value) -> Result<String, String> {
    optional_account_id(v).ok_or_else(|| "缺少 accountId 参数".to_string())
}

fn err_str(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub(crate) async fn run_blocking<T, E, F>(f: F) -> Result<T, String>
where
    T: Send + 'static,
    E: std::fmt::Display + Send + 'static,
    F: FnOnce() -> Result<T, E> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(err_str)?
        .map_err(err_str)
}

pub(crate) fn extract_account_id(created: &Value) -> Option<String> {
    created
        .get("id")
        .or_else(|| created.pointer("/account/id"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

pub(crate) fn is_service_running(svc: &KuraService) -> bool {
    svc.is_busy() || svc.is_scheduled() || svc.is_monitor_enabled()
}

fn sync_account_running(state: &AppState, account_id: &str) {
    if let Ok(svc) = state.manager.account_service(account_id) {
        state
            .browser
            .set_account_running(account_id, is_service_running(&svc));
    }
}

fn parse_viewport_obj(v: &Value, default_visible: bool) -> ViewportBounds {
    ViewportBounds {
        visible: get_bool(v, &["visible"]).unwrap_or(default_visible),
        x: get_f64(v, &["x", "left"]).unwrap_or(0.0),
        y: get_f64(v, &["y", "top"]).unwrap_or(0.0),
        width: get_f64(v, &["width"]).unwrap_or(0.0),
        height: get_f64(v, &["height"]).unwrap_or(0.0),
    }
}

async fn fill_resume_path_if_needed(app: &AppHandle, body: &mut Value) -> bool {
    if get_trimmed(body, &["path"]).is_some() {
        return true;
    }
    let Some(picked) = dialogs::pick_resume_file(app).await else {
        return false;
    };
    if let Some(obj) = body.as_object_mut() {
        obj.insert(
            "path".to_string(),
            Value::String(picked.to_string_lossy().to_string()),
        );
    }
    true
}

macro_rules! account_svc_cmd {
    ($fn_name:ident, $method:ident) => {
        #[tauri::command]
        pub async fn $fn_name(
            state: State<'_, AppState>,
            req: Request<'_>,
        ) -> Result<Value, String> {
            let body = req_json(&req);
            let acct = require_account_id(&body)?;
            let svc = state.manager.account_service(&acct).map_err(err_str)?;
            svc.$method(body).await.map_err(err_str)
        }
    };
    ($fn_name:ident, $method:ident, sync_running) => {
        #[tauri::command]
        pub async fn $fn_name(
            state: State<'_, AppState>,
            req: Request<'_>,
        ) -> Result<Value, String> {
            let body = req_json(&req);
            let acct = require_account_id(&body)?;
            let svc = state.manager.account_service(&acct).map_err(err_str)?;
            let res = svc.$method(body).await.map_err(err_str)?;
            state
                .browser
                .set_account_running(&acct, is_service_running(&svc));
            Ok(res)
        }
    };
}

macro_rules! manager_blocking_cmd {
    ($fn_name:ident) => {
        #[tauri::command]
        pub async fn $fn_name(
            state: State<'_, AppState>,
            req: Request<'_>,
        ) -> Result<Value, String> {
            let body = req_json(&req);
            let mgr = state.manager.clone();
            run_blocking(move || mgr.$fn_name(body)).await
        }
    };
}

// ---------- Accounts & Batch Orchestration ----------

#[tauri::command]
pub async fn account_retry_mount(
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<(), String> {
    let account_id = require_account_id(&req_json(&req))?;
    state
        .manager
        .retry_mount(&account_id)
        .await
        .map_err(err_str)
}

#[tauri::command]
pub async fn accounts_list(state: State<'_, AppState>) -> Result<Value, String> {
    let mgr = state.manager.clone();
    let mut list = tokio::task::spawn_blocking(move || mgr.accounts_list())
        .await
        .map_err(err_str)?;
    if let Some(obj) = list.as_object_mut() {
        let root = state.manager.root_dir();
        let directory = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
        obj.insert("dataDir".into(), json!(directory.to_string_lossy()));
        obj.insert(
            "customDataDir".into(),
            json!(std::env::var_os("KURA_DATA_DIR").is_some_and(|s| !s.is_empty())),
        );
    }
    if let Some(arr) = list.get_mut("accounts").and_then(Value::as_array_mut) {
        for item in arr {
            if let Some(id) = item.get("id").and_then(Value::as_str).map(str::to_string) {
                let browser = state.browser.account_status_json(&id);
                if let Some(obj) = item.as_object_mut() {
                    if let Some(live) = browser.get("loginState") {
                        obj.insert("loginState".into(), live.clone());
                    }
                    // Keep open tabs attached across refreshes, without forwarding URL queries.
                    let tabs = browser["tabs"].as_array().into_iter().flatten()
                        .map(|tab| json!({"id":tab["id"]})).collect::<Vec<_>>();
                    obj.insert("browser".into(), json!({"tabs":tabs,"activeId":browser["activeId"]}));
                }
            }
        }
    }
    Ok(list)
}

#[tauri::command]
pub async fn account_create(
    app: AppHandle,
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let body = req_json(&req);
    let mgr = state.manager.clone();
    let created = run_blocking(move || mgr.account_create(body)).await?;
    if let (Some(id), Some(plat)) = (
        extract_account_id(&created),
        created
            .get("platform")
            .or_else(|| created.pointer("/account/platform"))
            .and_then(Value::as_str)
            .and_then(|s| Platform::from_str(s).ok()),
    ) {
        state
            .browser
            .register_account_with_login(&id, plat, LoginState::SignedOut);
    }
    events::emit_accounts_changed(&app, "created");
    Ok(created)
}

#[tauri::command]
pub async fn account_update_meta(
    app: AppHandle,
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let body = req_json(&req);
    let mgr = state.manager.clone();
    let updated = run_blocking(move || mgr.account_update_meta(body)).await?;
    events::emit_accounts_changed(&app, "updated");
    serde_json::to_value(updated).map_err(err_str)
}

#[tauri::command]
pub async fn account_remove(
    app: AppHandle,
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let id = require_account_id(&req_json(&req))?;
    // Close WebView2 first so Windows releases profile directory file handles before deletion.
    state.browser.destroy_account(&id);
    let result = state.manager.account_remove(&id).await.map_err(err_str)?;
    events::emit_accounts_changed(&app, "removed");
    Ok(result)
}

#[tauri::command]
pub async fn account_snapshot(
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let id = require_account_id(&req_json(&req))?;
    let browser_status = state.browser.account_status_json(&id);
    let mgr = state.manager.clone();
    let mut snap = run_blocking(move || mgr.account_snapshot(&id)).await?;
    if let Some(obj) = snap.as_object_mut() {
        obj.insert("browser".to_string(), browser_status);
    }
    Ok(snap)
}

#[tauri::command]
pub async fn account_start(
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let body = req_json(&req);
    let acct = require_account_id(&body)?;
    if matches!(body["mode"].as_str(), Some("send" | "preview"))
        && state.browser.login_state(&acct) == Some(LoginState::Verification)
    {
        return Err("该平台正在要求验证，请在视口中处理后再启动".into());
    }
    let res = state.manager.account_start(body).await.map_err(err_str)?;
    state.browser.set_account_running(&acct, true);
    Ok(res)
}

#[tauri::command]
pub async fn account_control(
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let body = req_json(&req);
    let acct = require_account_id(&body)?;
    let res = state.manager.account_control(body).await.map_err(err_str)?;
    sync_account_running(&state, &acct);
    Ok(res)
}

#[tauri::command]
pub async fn batch_control(
    app: AppHandle,
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let results = state
        .manager
        .batch_control(req_json(&req))
        .await
        .map_err(err_str)?;
    for r in &results {
        sync_account_running(&state, &r.account_id);
    }
    events::emit_accounts_changed(&app, "batch");
    serde_json::to_value(results).map_err(err_str)
}

#[tauri::command]
pub async fn account_check_login(
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let body = req_json(&req);
    let mut targets: Vec<String> = Vec::new();
    if let Some(id) = optional_account_id(&body) {
        targets.push(id);
    } else if let Some(arr) = body
        .get("accountIds")
        .or_else(|| body.get("account_ids"))
        .and_then(Value::as_array)
    {
        for v in arr {
            if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                targets.push(s.to_string());
            }
        }
    } else {
        targets = state
            .manager
            .registry()
            .accounts
            .into_iter()
            .map(|a| a.id)
            .collect();
    }

    let mut results = Vec::with_capacity(targets.len());
    for id in targets {
        let Ok(svc) = state.manager.account_service(&id) else {
            results.push(json!({ "accountId": id, "ok": false, "error": "账号不存在" }));
            continue;
        };
        let platform = svc.config().platform;
        match state
            .browser
            .check_account_login_state(&id, platform, LoginProbeSource::ManualCheck)
            .await
        {
            Ok((login_state, changed)) => results.push(json!({
                "accountId": id,
                "platform": platform,
                "loginState": login_state,
                "changed": changed,
                "ok": true,
            })),
            Err(err) => results.push(json!({
                "accountId": id,
                "platform": platform,
                "ok": false,
                "error": err,
            })),
        }
    }
    Ok(json!({ "results": results }))
}

// ---------- Per-Account Embedded Browser Preview (3-State Parking) ----------

#[tauri::command]
pub async fn account_preview_viewport(
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let body = req_json(&req);
    let acct = optional_account_id(&body);
    let bounds = parse_viewport_obj(&body, false);
    if let Some(ref id) = acct {
        if let Ok(svc) = state.manager.account_service(id) {
            state.browser.register_account(id, svc.config().platform);
            state
                .browser
                .set_account_running(id, is_service_running(&svc));
        }
    }
    let (active_acct, applied) = state.browser.set_preview_viewport(acct, bounds);
    Ok(json!({
        "accountId": active_acct,
        "visible": applied.visible,
        "x": applied.x,
        "y": applied.y,
        "width": applied.width,
        "height": applied.height,
    }))
}

#[tauri::command]
pub async fn account_browser_open(
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let body = req_json(&req);
    let acct = require_account_id(&body)?;
    let platform = state.manager.account_service(&acct).map_err(err_str)?.config().platform;
    let url = get_trimmed(&body, &["url"]);
    let id = state
        .browser
        .show_or_open(&acct, url, platform)
        .await
        .inspect_err(|e| tracing::error!(error = %e, account_id = %acct, "account_browser_open failed"))?;
    Ok(Value::String(id))
}

#[tauri::command]
pub async fn account_browser_navigate(
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let body = req_json(&req);
    let acct = require_account_id(&body)?;
    let svc = state.manager.account_service(&acct).map_err(err_str)?;
    if svc.is_busy() || svc.is_scheduled() {
        return Err("请先停止该账号当前任务或定时挂机，再手动跳转或刷新网页".into());
    }
    if let Some(vp) = body.get("viewport").filter(|v| v.is_object()) {
        state
            .browser
            .set_preview_viewport(Some(acct.clone()), parse_viewport_obj(vp, true));
    } else if get_f64(&body, &["width"]).is_some() && get_f64(&body, &["height"]).is_some() {
        state
            .browser
            .set_preview_viewport(Some(acct.clone()), parse_viewport_obj(&body, true));
    }
    let action = get_str(&body, &["action"]).unwrap_or("reload");
    let url = get_str(&body, &["url"]).map(str::to_string);
    state
        .browser
        .navigate(&acct, action, url, svc.config().platform)
        .await
        .inspect_err(|e| {
            tracing::error!(error = %e, account_id = %acct, action, "account_browser_navigate failed");
        })
}

#[tauri::command]
pub async fn account_browser_tab(
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let body = req_json(&req);
    let acct = require_account_id(&body)?;
    let id = get_str(&body, &["id"]).ok_or_else(|| "缺少标签页 id".to_string())?;
    if get_bool(&body, &["close"]).unwrap_or(false) {
        let svc = state.manager.account_service(&acct).map_err(err_str)?;
        if svc.is_busy() || svc.is_scheduled() {
            return Err("请先停止该账号任务和定时挂机，再关闭网页".into());
        }
        return state.browser.close_tab(&acct, id);
    }
    state.browser.activate_tab(&acct, id)
}

#[tauri::command]
pub async fn account_open_job(
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let body = req_json(&req);
    let acct = require_account_id(&body)?;
    let url = get_trimmed(&body, &["url"]).ok_or_else(|| "缺少职位链接".to_string())?;
    if !is_valid_job_url(&url) {
        return Err("无效的职位链接".into());
    }
    let svc = state.manager.account_service(&acct).map_err(err_str)?;
    if is_service_running(&svc) {
        return Err("请先停止该账号任务、定时挂机和自动回复，再手动打开其他职位".into());
    }
    let url_platform =
        platform_for_url(&url).ok_or_else(|| "不支持的招聘平台域名".to_string())?;
    if url_platform != svc.config().platform {
        return Err(format!(
            "职位链接平台 ({}) 与当前账号平台 ({}) 不一致",
            url_platform.display_name(),
            svc.config().platform.display_name()
        ));
    }
    let id = state
        .browser
        .show_or_open(&acct, Some(url), url_platform)
        .await?;
    Ok(Value::String(id))
}

// ---------- Per-Account Config / Resume / Schedule / Replies / Diagnostics ----------

#[tauri::command]
pub async fn account_save_config(
    app: AppHandle,
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let body = req_json(&req);
    let validate_only = body.get("validateOnly").and_then(Value::as_bool) == Some(true);
    let res = state.manager.account_save_config(body).await.map_err(err_str)?;
    if !validate_only {
        events::emit_accounts_changed(&app, "config");
    }
    Ok(res)
}

#[tauri::command]
pub async fn account_resume_action(
    app: AppHandle,
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let mut body = req_json(&req);
    let acct = require_account_id(&body)?;
    let svc = state.manager.account_service(&acct).map_err(err_str)?;
    let action = get_str(&body, &["action"]).unwrap_or("status");
    if matches!(action, "import" | "importBytes") {
        if is_service_running(&svc) {
            return Err("请先停止该账号当前任务、定时挂机和自动回复，再处理简历".into());
        }
        if action == "import" && !fill_resume_path_if_needed(&app, &mut body).await {
            return Ok(Value::Null);
        }
    }
    svc.resume_action(body).await.map_err(err_str)
}

#[tauri::command]
pub async fn account_schedule_action(
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let body = req_json(&req);
    let acct = require_account_id(&body)?;
    if matches!(body["action"].as_str(), Some("check" | "enable" | "resume"))
        && matches!(
            state.browser.login_state(&acct),
            Some(LoginState::Verification | LoginState::Restricted | LoginState::SignedOut)
        )
    {
        return Err("请先在账号视口完成登录或验证，再开启排程".into());
    }
    let result = state
        .manager
        .account_schedule_action(body)
        .await
        .map_err(err_str);
    sync_account_running(&state, &acct);
    result
}
#[tauri::command]
pub async fn account_reply_action(state: State<'_, AppState>, req: Request<'_>) -> Result<Value, String> {
    let body = req_json(&req);
    let acct = require_account_id(&body)?;
    if state.browser.login_state(&acct) == Some(LoginState::Restricted) {
        return Err("平台限制访问，未打开或发送消息".into());
    }
    let svc = state.manager.account_service(&acct).map_err(err_str)?;
    state.browser.set_account_running(&acct, true);
    let result = svc.reply_action(body).await.map_err(err_str);
    sync_account_running(&state, &acct);
    result
}
account_svc_cmd!(account_reply_conversation, reply_conversation);
account_svc_cmd!(account_resolve_reply, resolve_reply);
#[tauri::command]
pub async fn account_auto_reply_action(
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let body = req_json(&req);
    let acct = require_account_id(&body)?;
    if state.browser.login_state(&acct) == Some(LoginState::Restricted)
        && !matches!(body["action"].as_str(), Some("disable" | "stop" | "status"))
    {
        return Err("平台限制访问，未启动自动回复".into());
    }
    let svc = state.manager.account_service(&acct).map_err(err_str)?;
    state.browser.set_account_running(&acct, true);
    let result = svc.auto_reply_action(body).await.map_err(err_str);
    sync_account_running(&state, &acct);
    result
}
account_svc_cmd!(account_resolve_delivery, resolve_delivery);
account_svc_cmd!(account_diagnostics_query, diagnostics_query);
account_svc_cmd!(account_greetings_list, greetings_list);

// ---------- Global Strategy, Settings, Shared Resume & BYOK AI ----------

#[tauri::command]
pub async fn global_preset_get(state: State<'_, AppState>) -> Result<Value, String> {
    let mgr = state.manager.clone();
    tokio::task::spawn_blocking(move || mgr.global_preset_get())
        .await
        .map_err(err_str)
}

#[tauri::command]
pub async fn global_preset_save(
    app: AppHandle,
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let body = req_json(&req);
    let validate_only = body.get("validateOnly").and_then(Value::as_bool) == Some(true);
    let preset_val = body.get("config").cloned().unwrap_or(body);
    let mgr = state.manager.clone();
    if validate_only {
        run_blocking(move || mgr.validate_global_preset(preset_val)).await?;
        return Ok(serde_json::json!({"valid":true}));
    }
    let saved = run_blocking(move || mgr.global_preset_save(preset_val)).await?;
    events::emit_accounts_changed(&app, "preset");
    Ok(saved)
}

#[tauri::command]
pub async fn global_settings_save(
    app: AppHandle,
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let body = req_json(&req);
    let mgr = state.manager.clone();
    let reg = run_blocking(move || mgr.global_settings_save(body)).await?;
    events::emit_accounts_changed(&app, "settings");
    serde_json::to_value(reg).map_err(err_str)
}

#[tauri::command]
pub async fn global_resume_action(
    app: AppHandle,
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let mut body = req_json(&req);
    if get_str(&body, &["action"]).unwrap_or("status") == "import"
        && !fill_resume_path_if_needed(&app, &mut body).await
    {
        return Ok(Value::Null);
    }
    state.manager.global_resume_action(body).await.map_err(err_str)
}

#[tauri::command]
pub async fn llm_action(state: State<'_, AppState>, req: Request<'_>) -> Result<Value, String> {
    state.manager.llm_action(req_json(&req)).await.map_err(err_str)
}

// ---------- Aggregated Multi-Account Views ----------

manager_blocking_cmd!(all_deliveries);
manager_blocking_cmd!(all_replies);
manager_blocking_cmd!(all_logs);

// ---------- Exports & Utilities ----------

fn target_service_for_optional_account(
    manager: &AccountManager,
    account_id: Option<&str>,
) -> Result<Arc<KuraService>, String> {
    if let Some(id) = account_id.map(str::trim).filter(|s| !s.is_empty()) {
        return manager.account_service(id).map_err(err_str);
    }
    let reg = manager.registry();
    let first = reg.accounts.first().ok_or_else(|| "当前没有可用账号".to_string())?;
    manager.account_service(&first.id).map_err(err_str)
}

#[tauri::command]
pub async fn export_history_csv(
    app: AppHandle,
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let body = req_json(&req);
    let manager = state.manager.clone();
    let Some(path) =
        dialogs::save_file_dialog(&app, "导出投递历史", "投递记录.csv", "CSV", &["csv"]).await
    else {
        return Ok(Value::Null);
    };
    let out_path = path.clone();
    run_blocking(move || manager.export_deliveries_csv(&body, &out_path)).await?;
    Ok(Value::String(path.to_string_lossy().to_string()))
}

#[tauri::command]
pub async fn export_diagnostics_json(
    app: AppHandle,
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let body = req_json(&req);
    let run_id =
        get_trimmed(&body, &["runId", "run_id"]).ok_or_else(|| "缺少任务 runId".to_string())?;
    let svc =
        target_service_for_optional_account(&state.manager, get_str(&body, &["accountId", "account_id"]))?;
    let Some(path) = dialogs::save_file_dialog(
        &app,
        &format!("导出任务 {run_id} 的诊断"),
        &format!("任务诊断-{run_id}.json"),
        "JSON",
        &["json"],
    )
    .await
    else {
        return Ok(Value::Null);
    };
    let out_path = path.clone();
    run_blocking(move || svc.export_diagnostics_json(&run_id, &out_path)).await?;
    Ok(Value::String(path.to_string_lossy().to_string()))
}

#[tauri::command]
pub async fn export_config_json(
    app: AppHandle,
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let body = req_json(&req);
    let acct = optional_account_id(&body);
    let Some(path) =
        dialogs::save_file_dialog(&app, "导出配置", "投递配置.json", "JSON", &["json"]).await
    else {
        return Ok(Value::Null);
    };
    let out_path = path.clone();
    if let Some(id) = acct {
        let svc = state.manager.account_service(&id).map_err(err_str)?;
        run_blocking(move || svc.export_config_json(&out_path)).await?;
    } else {
        let preset = state.manager.global_preset();
        run_blocking(move || {
            let content = serde_json::to_string_pretty(&preset).map_err(err_str)?;
            fs::write(&out_path, content).map_err(err_str)
        })
        .await?;
    }
    Ok(Value::String(path.to_string_lossy().to_string()))
}

#[tauri::command]
pub async fn import_config_json(
    app: AppHandle,
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let acct = optional_account_id(&req_json(&req));
    let Some(path) = dialogs::pick_config_json(&app).await else {
        return Ok(Value::Null);
    };
    let val: Value = run_blocking(move || {
        if fs::metadata(&path).map_err(err_str)?.len() > 1024 * 1024 {
            return Err("配置文件超过 1 MiB 限制".to_string());
        }
        let raw = fs::read_to_string(&path).map_err(err_str)?;
        let value: Value =
            serde_json::from_str(raw.trim_start_matches('\u{feff}')).map_err(|e| {
                format!(
                    "配置 JSON 解析失败，第 {} 行，第 {} 列",
                    e.line(),
                    e.column()
                )
            })?;
        if ![
            "search",
            "match",
            "message",
            "run",
            "llm",
            "auto_reply",
            "schedule",
            "browser",
        ]
        .iter()
        .any(|key| value.get(*key).is_some_and(Value::is_object))
        {
            return Err("未找到有效的投递配置分区，请选择从软件导出的 JSON 文件".into());
        }
        Ok(value)
    })
    .await?;

    let saved = if let Some(id) = acct {
        state
            .manager
            .account_save_config(json!({ "accountId": id, "fullConfig": val }))
            .await
            .map_err(err_str)?
    } else {
        let mgr = state.manager.clone();
        run_blocking(move || mgr.global_preset_save(val)).await?
    };
    events::emit_accounts_changed(&app, "import");
    Ok(saved)
}

#[tauri::command]
pub async fn open_data_dir(app: AppHandle, req: Request<'_>) -> Result<Value, String> {
    let dir = match optional_account_id(&req_json(&req)) {
        Some(id) => {
            let state = app
                .try_state::<AppState>()
                .ok_or_else(|| "账号尚未加载".to_string())?;
            let id = kura_types::validate_account_id(&id).map_err(err_str)?;
            if !state.manager.registry().accounts.iter().any(|a| a.id == id) {
                return Err("账号不存在".into());
            }
            state.manager.account_dir(&id)
        }
        None => kura_types::data_dir(),
    };
    fs::create_dir_all(&dir).map_err(|e| format!("无法创建数据目录: {e}"))?;
    #[cfg(target_os = "windows")]
    let status = Command::new("explorer").arg(&dir).spawn();
    #[cfg(target_os = "macos")]
    let status = Command::new("open").arg(&dir).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let status = Command::new("xdg-open").arg(&dir).spawn();
    status.map_err(|err| format!("无法打开数据目录: {err}"))?;
    Ok(Value::String(dir.to_string_lossy().to_string()))
}

#[tauri::command]
pub async fn set_theme(app: AppHandle, req: Request<'_>) -> Result<Value, String> {
    let dark = get_bool(&req_json(&req), &["dark"]).unwrap_or(false);
    if let Some(win) = app.get_window("main") {
        theme::apply_window_theme(&win, dark);
    }
    Ok(Value::Null)
}

// ---------- Cross-Window Session Picker & WebView2 CookieManager Hydration ----------

#[tauri::command]
pub async fn window_picker_start(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    state.picker.start(app)?;
    Ok(json!({ "ok": true }))
}

#[tauri::command]
pub async fn window_picker_cancel(state: State<'_, AppState>) -> Result<Value, String> {
    state.picker.cancel();
    Ok(json!({ "ok": true }))
}

#[tauri::command]
pub async fn session_probe_picked(
    app: AppHandle,
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let body = req_json(&req);
    let win_val = body
        .get("window")
        .cloned()
        .ok_or_else(|| "缺少 window 参数".to_string())?;
    let window: PickedWindowInfo =
        serde_json::from_value(win_val).map_err(|e| format!("窗口信息无效: {e}"))?;
    crate::session_pick::pick_and_apply(&app, &state, &window).await
}

#[tauri::command]
pub async fn session_import_and_create(
    app: AppHandle,
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let body = req_json(&req);
    let platform = Platform::from_str(
        get_str(&body, &["platform"]).ok_or_else(|| "请选择目标招聘平台".to_string())?,
    )
    .map_err(err_str)?;
    let alias = get_trimmed(&body, &["alias"]);
    let note = get_trimmed(&body, &["note"]).unwrap_or_else(|| "外部会话导入".to_string());
    let existing_id = get_trimmed(&body, &["existingAccountId", "existing_account_id"]);
    let raw_payload = get_trimmed(&body, &["rawPayload", "raw_payload"]);
    let use_clipboard = get_bool(&body, &["useClipboard", "use_clipboard"]).unwrap_or(false);
    let cdp_port = body
        .get("cdpPort")
        .or_else(|| body.get("cdp_port"))
        .and_then(Value::as_u64)
        .map(|p| p.clamp(1, 65535) as u16);

    let session = if let Some(text) = raw_payload {
        parse_session_payload(&text, platform, SessionSource::ManualPaste).map_err(err_str)?
    } else if use_clipboard {
        let clip = run_blocking(read_clipboard_text).await?;
        parse_session_payload(&clip, platform, SessionSource::Clipboard).map_err(err_str)?
    } else if let Some(port) = cdp_port {
        let dummy = PickedWindowInfo {
            detected_platform: Some(platform),
            ..Default::default()
        };
        CdpSessionProvider::new(port)
            .fetch_session(&dummy, platform)
            .await
            .map_err(err_str)?
    } else {
        return Err("请粘贴 cURL / Cookie JSON、点击从剪贴板导入，或指定本机 CDP 端口。".into());
    };

    let (account_val, account_id) = if let Some(id) = existing_id {
        let svc = state.manager.account_service(&id).map_err(err_str)?;
        if svc.config().platform != platform {
            return Err(format!(
                "目标账号平台 ({}) 与导入平台 ({}) 不一致",
                svc.config().platform.display_name(),
                platform.display_name()
            ));
        }
        let mgr = state.manager.clone();
        let snap_id = id.clone();
        (run_blocking(move || mgr.account_snapshot(&snap_id)).await?, id)
    } else {
        let mgr = state.manager.clone();
        let create_body = json!({
            "platform": platform.as_str(),
            "alias": alias.unwrap_or_else(|| format!("{} · 已导入", platform.display_name())),
            "note": note,
        });
        let created = run_blocking(move || mgr.account_create(create_body)).await?;
        let id = extract_account_id(&created)
            .ok_or_else(|| "创建账号后未返回 account_id".to_string())?;
        (created, id)
    };

    let hydrated = state
        .browser
        .hydrate_account_session(&account_id, platform, session.cookies, session.user_agent)
        .await?;
    events::emit_accounts_changed(&app, "imported");

    Ok(json!({
        "account": account_val,
        "injectedCount": hydrated.injected_count,
        "skippedCount": session.skipped_count,
        "source": session.source,
        "userAgentApplied": hydrated.user_agent_applied,
    }))
}

// ---------- GitHub Releases Self-Updater ----------

#[tauri::command]
pub async fn app_check_update() -> Result<Value, String> {
    let info = updater::check_for_update().await?;
    serde_json::to_value(info).map_err(err_str)
}

#[tauri::command]
pub async fn app_apply_update(
    app: AppHandle,
    state: State<'_, AppState>,
    req: Request<'_>,
) -> Result<Value, String> {
    let body = req_json(&req);
    let open_only = get_bool(&body, &["openOnly", "open_only"]).unwrap_or(false);
    let release_url = get_trimmed(&body, &["releaseUrl", "release_url"]);
    if open_only {
        updater::open_releases_page(release_url.as_deref())?;
        return Ok(json!({ "ok": true, "mode": "browser" }));
    }

    if state.manager.is_any_busy_or_scheduled() {
        return Err("请先停止正在运行的投递或定时任务，再执行更新。".into());
    }

    #[cfg(windows)]
    {
        let download_url = get_trimmed(&body, &["downloadUrl", "download_url"])
            .ok_or_else(|| "缺少更新包下载地址".to_string())?;
        let expected_sha = get_trimmed(&body, &["expectedSha256", "expected_sha256"]);
        let staged_exe =
            updater::download_and_stage_update(&app, &download_url, expected_sha.as_deref())
                .await?;
        state.manager.shutdown().await;
        state.browser.destroy_all();
        state.browser.spotlight_router().destroy();
        updater::spawn_relaunch_after_exit(&staged_exe)?;

        let exit_app = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(180)).await;
            exit_app.exit(0);
        });
        Ok(json!({ "ok": true, "mode": "restarting" }))
    }
    #[cfg(not(windows))]
    {
        updater::open_releases_page(release_url.as_deref())?;
        Ok(json!({ "ok": true, "mode": "browser" }))
    }
}
