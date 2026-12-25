use chrono::Utc;
use serde::Serialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use tauri::{AppHandle, Emitter};
use tokio::sync::broadcast;

pub const EVENT_CHANNEL: &str = "kura:event";

#[derive(Debug, Clone, Serialize)]
pub struct EventEnvelope {
    pub account_id: Option<String>,
    #[serde(rename = "type")]
    pub event_type: String,
    pub ts: String,
    pub payload: Value,
}

impl EventEnvelope {
    pub fn new(account_id: Option<String>, event_type: impl Into<String>, payload: Value) -> Self {
        Self {
            account_id,
            event_type: event_type.into(),
            ts: Utc::now().to_rfc3339(),
            payload,
        }
    }
}

pub fn emit_event(app: &AppHandle, account_id: Option<String>, event_type: &str, payload: Value) {
    let envelope = EventEnvelope::new(account_id, event_type, payload);
    if let Err(err) = app.emit(EVENT_CHANNEL, envelope) {
        tracing::warn!(%err, event_type, "failed to emit kura:event");
    }
}

/// Emit an event strictly to the `"ui"` webview (zero exposure to `acct-*` external webviews).
fn emit_to_ui(app: &AppHandle, event_type: &str, payload: Value) {
    let envelope = EventEnvelope::new(None, event_type, payload);
    if let Err(err) = app.emit_to("ui", EVENT_CHANNEL, envelope) {
        tracing::warn!(%err, event_type, "failed to emit event to ui");
    }
}

pub fn emit_shortcut(app: &AppHandle, name: &str) {
    emit_event(app, None, "shortcut", json!({ "name": name }));
}

pub fn emit_accounts_changed(app: &AppHandle, reason: &str) {
    emit_event(app, None, "accounts_changed", json!({ "reason": reason }));
}

pub fn emit_browser_tabs(app: &AppHandle, account_id: &str, payload: Value) {
    emit_event(app, Some(account_id.to_string()), "browser_tabs", payload);
}

pub fn emit_browser_login_state(
    app: &AppHandle,
    account_id: &str,
    platform: kura_types::Platform,
    login_state: kura_types::LoginState,
) {
    emit_event(
        app,
        Some(account_id.to_string()),
        "browser_state",
        json!({
            "type": "browser_state",
            "platform": platform,
            "loginState": login_state,
            "login_state": login_state,
        }),
    );
}

/// Build the normalized `file_drag` event payload (`enter` | `over` | `drop` | `leave`).
pub fn build_file_drag_payload(
    phase: &str,
    paths: Option<&[PathBuf]>,
    position: Option<(f64, f64)>,
    scale_factor: f64,
) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("phase".to_string(), Value::String(phase.to_string()));
    if let Some(list) = paths {
        obj.insert(
            "paths".to_string(),
            Value::Array(
                list.iter()
                    .map(|p| Value::String(p.to_string_lossy().to_string()))
                    .collect(),
            ),
        );
    }
    if let Some((x, y)) = position {
        let sf = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        obj.insert("x".to_string(), json!(x));
        obj.insert("y".to_string(), json!(y));
        obj.insert("scaleFactor".to_string(), json!(sf));
    }
    Value::Object(obj)
}

pub fn emit_file_drag(app: &AppHandle, payload: Value) {
    emit_to_ui(app, "file_drag", payload);
}

pub fn build_window_focus_payload(focused: bool) -> Value {
    json!({ "focused": focused })
}

pub fn emit_window_focus(app: &AppHandle, focused: bool) {
    emit_to_ui(app, "window_focus", build_window_focus_payload(focused));
}

pub fn emit_window_picker(app: &AppHandle, payload: Value) {
    emit_to_ui(app, "window_picker", payload);
}

pub fn emit_update_progress(app: &AppHandle, downloaded: u64, total: Option<u64>, phase: &str) {
    emit_to_ui(
        app,
        "update_progress",
        json!({ "downloaded": downloaded, "total": total, "phase": phase }),
    );
}

/// Bridges `AccountManager`'s aggregated Tokio broadcast channel (`AccountEvent`)
/// directly to the Tauri UI event stream (`kura:event`) with zero polling.
pub fn spawn_account_event_bridge<T, F>(
    app: AppHandle,
    mut rx: broadcast::Receiver<T>,
    on_account_event: F,
) where
    T: Serialize + Clone + Send + 'static,
    F: Fn(&str) + Send + Sync + 'static,
{
    tauri::async_runtime::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(acct_event) => {
                    let raw = serde_json::to_value(&acct_event).unwrap_or(Value::Null);
                    let account_id = raw
                        .get("account_id")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let inner = raw.get("event").cloned().unwrap_or(raw);
                    let inner_type = inner.get("type").and_then(Value::as_str);
                    let event_type = match inner_type {
                        Some("schedule_changed") => "schedule",
                        Some("auto_reply_changed") => "auto_reply",
                        Some("browser_state") => "browser_state",
                        _ => "task_event",
                    };
                    if let Some(ref id) = account_id {
                        if matches!(
                            inner_type,
                            Some("run_started" | "run_finished" | "schedule_changed" | "auto_reply_changed")
                        ) {
                            on_account_event(id);
                        }
                    }
                    emit_event(&app, account_id, event_type, inner);
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::debug!(skipped, "account event bridge lagged");
                    emit_event(
                        &app,
                        None,
                        "task_event",
                        json!({ "type": "lagged", "skipped": skipped }),
                    );
                }
                Err(broadcast::error::RecvError::Closed) => {
                    tracing::info!("account event broadcast channel closed");
                    break;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{build_file_drag_payload, build_window_focus_payload, EventEnvelope};
    use serde_json::json;
    use std::path::PathBuf;

    #[test]
    fn event_envelope_serializes_account_scoped_shape() {
        let env = EventEnvelope::new(
            Some("acct-boss-1".to_string()),
            "task_event",
            json!({ "type": "progress" }),
        );
        let v = serde_json::to_value(&env).expect("serialize envelope");
        assert_eq!(v.get("account_id").and_then(|x| x.as_str()), Some("acct-boss-1"));
        assert_eq!(v.get("type").and_then(|x| x.as_str()), Some("task_event"));
        assert!(v.get("ts").and_then(|x| x.as_str()).is_some_and(|s| !s.is_empty()));
        assert_eq!(v.pointer("/payload/type").and_then(|x| x.as_str()), Some("progress"));
    }

    #[test]
    fn file_drag_payload_covers_all_phases_and_dpi_fallback() {
        let paths = vec![PathBuf::from(r"C:\tmp\resume.pdf")];
        let enter = build_file_drag_payload("enter", Some(&paths), Some((300.0, 450.0)), 1.5);
        assert_eq!(enter.get("phase").and_then(|x| x.as_str()), Some("enter"));
        assert_eq!(enter.pointer("/paths/0").and_then(|x| x.as_str()), Some(r"C:\tmp\resume.pdf"));
        assert_eq!(enter.get("x").and_then(|x| x.as_f64()), Some(300.0));
        assert_eq!(enter.get("y").and_then(|x| x.as_f64()), Some(450.0));
        assert_eq!(enter.get("scaleFactor").and_then(|x| x.as_f64()), Some(1.5));

        let over = build_file_drag_payload("over", None, Some((320.0, 460.0)), 0.0);
        assert_eq!(over.get("phase").and_then(|x| x.as_str()), Some("over"));
        assert!(over.get("paths").is_none());
        assert_eq!(over.get("scaleFactor").and_then(|x| x.as_f64()), Some(1.0));

        let drop_ev = build_file_drag_payload("drop", Some(&paths), Some((325.0, 465.0)), 1.25);
        assert_eq!(drop_ev.get("phase").and_then(|x| x.as_str()), Some("drop"));
        assert_eq!(drop_ev.get("scaleFactor").and_then(|x| x.as_f64()), Some(1.25));

        let leave = build_file_drag_payload("leave", None, None, 1.0);
        assert_eq!(leave.get("phase").and_then(|x| x.as_str()), Some("leave"));
        assert!(leave.get("x").is_none() && leave.get("paths").is_none());
    }

    #[test]
    fn window_focus_payload_contains_only_focused_bool() {
        let on = build_window_focus_payload(true);
        assert_eq!(on.as_object().unwrap().len(), 1);
        assert_eq!(on.get("focused").and_then(|v| v.as_bool()), Some(true));

        let off = build_window_focus_payload(false);
        assert_eq!(off.as_object().unwrap().len(), 1);
        assert_eq!(off.get("focused").and_then(|v| v.as_bool()), Some(false));
    }
}
