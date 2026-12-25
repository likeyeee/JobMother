//! Trusted guarded keyboard/IME input into a single pinned DOM field.
//!
//! Ported from `desktop/guarded-input.cjs`:
//! - Text arrives as IME-committed chunks (`<= 32` UTF-16 code units) via CDP `Input.insertText`.
//! - Control keys (`Enter`, `Backspace`, `SelectAll`) use native `Input.dispatchKeyEvent`.
//! - Right before EVERY chunk or key, the renderer re-verifies:
//!   1. Exactly one `[contenteditable], textarea, input` matches `Symbol.for('deliverdesk.inputTarget')`.
//!   2. The node is connected and focused (`activeElement === e || e.contains(activeElement)`).
//!   3. `Symbol.for('deliverdesk.actionGuard')()` returns truthy (if installed).
//!   4. Normalized `Symbol.for('deliverdesk.inputText')()` (or `innerText`/`value`) equals `expected`.
//! - A failed check dispatches nothing and returns `{ ok: false, reason }`.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::human_input::between;

/// Maximum UTF-16 code unit length per IME chunk (`MAX_CHUNK` in `guarded-input.cjs`).
pub const MAX_CHUNK: usize = 32;

/// Native control keys supported by `guarded_input`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GuardedKey {
    Enter,
    Backspace,
    SelectAll,
}

impl GuardedKey {
    /// Parse legacy key name (`"Enter"`, `"Backspace"`, `"SelectAll"`).
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "Enter" => Some(Self::Enter),
            "Backspace" => Some(Self::Backspace),
            "SelectAll" => Some(Self::SelectAll),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Enter => "Enter",
            Self::Backspace => "Backspace",
            Self::SelectAll => "SelectAll",
        }
    }

    /// Build the CDP `Input.dispatchKeyEvent` down/up parameters (parity with `KEYS` in `guarded-input.cjs`).
    pub fn key_spec(&self, is_macos: bool) -> KeySpec {
        match self {
            Self::Enter => KeySpec {
                key: "Enter",
                code: "Enter",
                windows_virtual_key_code: 13,
                text: Some("\r"),
                modifiers: None,
                commands: None,
            },
            Self::Backspace => KeySpec {
                key: "Backspace",
                code: "Backspace",
                windows_virtual_key_code: 8,
                text: None,
                modifiers: None,
                commands: None,
            },
            Self::SelectAll => KeySpec {
                key: "a",
                code: "KeyA",
                windows_virtual_key_code: 65,
                text: None,
                modifiers: Some(if is_macos { 4 } else { 2 }),
                commands: Some(&["selectAll"]),
            },
        }
    }
}

/// Low-level CDP keyboard event specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeySpec {
    pub key: &'static str,
    pub code: &'static str,
    pub windows_virtual_key_code: i32,
    pub text: Option<&'static str>,
    pub modifiers: Option<i32>,
    pub commands: Option<&'static [&'static str]>,
}

impl KeySpec {
    /// Parameters for the initial `keyDown` / `rawKeyDown` CDP call.
    pub fn down_params(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert(
            "type".into(),
            json!(if self.text.is_some() {
                "keyDown"
            } else {
                "rawKeyDown"
            }),
        );
        obj.insert("key".into(), json!(self.key));
        obj.insert("code".into(), json!(self.code));
        obj.insert(
            "windowsVirtualKeyCode".into(),
            json!(self.windows_virtual_key_code),
        );
        obj.insert(
            "nativeVirtualKeyCode".into(),
            json!(self.windows_virtual_key_code),
        );
        if let Some(m) = self.modifiers {
            obj.insert("modifiers".into(), json!(m));
        }
        if let Some(t) = self.text {
            obj.insert("text".into(), json!(t));
            obj.insert("unmodifiedText".into(), json!(t));
        }
        if let Some(cmds) = self.commands {
            obj.insert("commands".into(), json!(cmds));
        }
        Value::Object(obj)
    }

    /// Parameters for the matching `keyUp` CDP call.
    pub fn up_params(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("type".into(), json!("keyUp"));
        obj.insert("key".into(), json!(self.key));
        obj.insert("code".into(), json!(self.code));
        obj.insert(
            "windowsVirtualKeyCode".into(),
            json!(self.windows_virtual_key_code),
        );
        obj.insert(
            "nativeVirtualKeyCode".into(),
            json!(self.windows_virtual_key_code),
        );
        if let Some(m) = self.modifiers {
            obj.insert("modifiers".into(), json!(m));
        }
        Value::Object(obj)
    }
}

/// Outcome of a guarded input check or dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardedInputResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl GuardedInputResult {
    pub fn ok() -> Self {
        Self {
            ok: true,
            reason: None,
        }
    }

    pub fn fail(reason: impl Into<String>) -> Self {
        Self {
            ok: false,
            reason: Some(reason.into()),
        }
    }

    pub fn from_js_value(value: &Value) -> Self {
        let ok = value.get("ok").and_then(Value::as_bool).unwrap_or(false);
        if ok {
            Self::ok()
        } else {
            let reason = value
                .get("reason")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("输入框状态无法核对");
            Self::fail(reason)
        }
    }
}

/// Normalize text the exact same way as `fieldState` in `guarded-input.cjs`
/// (strip `\u200b` / `\ufeff`, collapse whitespace, trim).
pub fn normalize_field_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev_ws = true; // trim leading whitespace
    for ch in value.chars() {
        if ch == '\u{200b}' || ch == '\u{feff}' {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// JavaScript expression checking the marked field right before dispatching input.
/// Exact parity with `fieldState(token, expected)` in `desktop/guarded-input.cjs`.
pub fn field_state_js(token: &str, expected: &str) -> String {
    let token_json = serde_json::to_string(token).unwrap_or_else(|_| "\"\"".into());
    let expected_json = serde_json::to_string(expected).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(() => {{
  const token = {token_json}, expected = {expected_json};
  const target = Symbol.for('deliverdesk.inputTarget'), guard = Symbol.for('deliverdesk.actionGuard');
  const read = Symbol.for('deliverdesk.inputText');
  const norm = v => String(v ?? '').replace(/[\u200b\ufeff]/g, '').replace(/\s+/g, ' ').trim();
  const found = [...document.querySelectorAll('[contenteditable], textarea, input')].filter(e => e[target] === token);
  if (found.length !== 1) return {{ok: false, reason: '输入框已被替换'}};
  const e = found[0], active = document.activeElement;
  if (!e.isConnected || !(active === e || e.contains(active))) return {{ok: false, reason: '输入框未获得焦点'}};
  if (e[guard] && !e[guard]()) return {{ok: false, reason: '目标会话已变化'}};
  const text = e[read] ? e[read]() : (e.isContentEditable ? e.innerText : e.value);
  if (norm(text) !== norm(expected)) return {{ok: false, reason: '输入框内容与预期不一致'}};
  return {{ok: true}};
}})()"#
    )
}

/// Split `text` into IME chunks of at most `MAX_CHUNK` (32) UTF-16 code units without
/// ever breaking a Unicode scalar value or surrogate pair.
pub fn split_ime_chunks(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    let mut start = 0usize;
    let mut utf16_len = 0usize;
    for (idx, ch) in text.char_indices() {
        let ch_u16 = ch.len_utf16();
        if utf16_len + ch_u16 > MAX_CHUNK && idx > start {
            chunks.push(&text[start..idx]);
            start = idx;
            utf16_len = 0;
        }
        utf16_len += ch_u16;
    }
    if start < text.len() {
        chunks.push(&text[start..]);
    }
    chunks
}

/// Validate a single `insertText` chunk length against `MAX_CHUNK` (UTF-16 code units).
pub fn validate_chunk(target: &str, text: &str) -> Result<(), String> {
    if target.is_empty() || text.is_empty() || text.encode_utf16().count() > MAX_CHUNK {
        return Err("无效的输入参数".into());
    }
    Ok(())
}

/// Random key hold delay between `keyDown` and `keyUp` in ms (`between(40, 110)`).
pub fn key_hold_ms() -> f64 {
    between(40.0, 110.0)
}

/// Helper to execute a single guarded text chunk or key press against any CDP backend.
///
/// The caller provides `eval_js` (to run `field_state_js`) and `send_cdp` (to invoke
/// `Input.insertText` / `Input.dispatchKeyEvent`).
pub async fn dispatch_guarded_text<Eval, EvalFut, Cdp, CdpFut>(
    target: &str,
    expected: &str,
    text: &str,
    mut eval_js: Eval,
    mut send_cdp: Cdp,
) -> Result<GuardedInputResult, String>
where
    Eval: FnMut(String) -> EvalFut,
    EvalFut: std::future::Future<Output = Result<Value, String>>,
    Cdp: FnMut(&'static str, Value) -> CdpFut,
    CdpFut: std::future::Future<Output = Result<Value, String>>,
{
    if target.is_empty() || text.is_empty() {
        return Err("无效的输入参数".into());
    }
    let mut running_expected = expected.to_string();
    for chunk in split_ime_chunks(text) {
        let check_js = field_state_js(target, &running_expected);
        let state_val = eval_js(check_js).await?;
        let state = GuardedInputResult::from_js_value(&state_val);
        if !state.ok {
            return Ok(state);
        }
        send_cdp("Input.insertText", json!({ "text": chunk })).await?;
        running_expected.push_str(chunk);
    }
    Ok(GuardedInputResult::ok())
}

/// Helper to execute a single guarded native key press against any CDP backend.
pub async fn dispatch_guarded_key<Eval, EvalFut, Cdp, CdpFut>(
    target: &str,
    expected: &str,
    key: GuardedKey,
    mut eval_js: Eval,
    mut send_cdp: Cdp,
) -> Result<GuardedInputResult, String>
where
    Eval: FnMut(String) -> EvalFut,
    EvalFut: std::future::Future<Output = Result<Value, String>>,
    Cdp: FnMut(&'static str, Value) -> CdpFut,
    CdpFut: std::future::Future<Output = Result<Value, String>>,
{
    if target.is_empty() {
        return Err("无效的输入参数".into());
    }
    let check_js = field_state_js(target, expected);
    let state_val = eval_js(check_js).await?;
    let state = GuardedInputResult::from_js_value(&state_val);
    if !state.ok {
        return Ok(state);
    }
    let spec = key.key_spec(cfg!(target_os = "macos"));
    send_cdp("Input.dispatchKeyEvent", spec.down_params()).await?;
    tokio::time::sleep(std::time::Duration::from_millis(key_hold_ms().round() as u64)).await;
    send_cdp("Input.dispatchKeyEvent", spec.up_params()).await?;
    Ok(GuardedInputResult::ok())
}
