use crate::error::{KuraError, TaskEvent};
use crate::platforms::Platform;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;
use std::sync::OnceLock;

pub const DEFAULT_REGISTRY_VERSION: u32 = 1;
pub const DEFAULT_MAX_CONCURRENT_RUNS: usize = 6;
pub const DEFAULT_SOFT_CONCURRENT_WARNING: usize = 4;
pub const DEFAULT_IDLE_UNLOAD_MINUTES: u64 = 15;
pub const DEFAULT_LLM_MAX_CONCURRENCY: usize = 3;

fn default_registry_version() -> u32 {
    DEFAULT_REGISTRY_VERSION
}
fn default_max_concurrent_runs() -> usize {
    DEFAULT_MAX_CONCURRENT_RUNS
}
fn default_soft_concurrent_warning() -> usize {
    DEFAULT_SOFT_CONCURRENT_WARNING
}
fn default_idle_unload_minutes() -> u64 {
    DEFAULT_IDLE_UNLOAD_MINUTES
}
fn default_llm_max_concurrency() -> usize {
    DEFAULT_LLM_MAX_CONCURRENCY
}

/// Validates an account ID against `^[a-z0-9][a-z0-9_-]{0,31}$`.
/// Keeps IDs safe for filesystem paths and Tauri WebView labels.
pub fn validate_account_id(raw: &str) -> Result<String, KuraError> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9_-]{0,31}$").unwrap());
    let trimmed = raw.trim();
    if !re.is_match(trimmed) {
        return Err(KuraError::Config(
            "账号 ID 需以小写字母或数字开头，仅含小写字母、数字、_ 或 -，长度 1–32".into(),
        ));
    }
    Ok(trimmed.to_string())
}

/// Returns a Tauri-safe WebView label prefix (`[a-z0-9-]`) for an account ID:
/// `acct-<sanitized_id>-tab-`.
pub fn account_webview_prefix(id: &str) -> String {
    let sanitized: String = id
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let safe = if sanitized.is_empty() {
        "default"
    } else {
        sanitized.as_str()
    };
    format!("acct-{safe}-tab-")
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AccountId(String);

impl AccountId {
    pub fn new(raw: &str) -> Result<Self, KuraError> {
        validate_account_id(raw).map(Self)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn webview_prefix(&self) -> String {
        account_webview_prefix(&self.0)
    }
}

impl fmt::Display for AccountId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for AccountId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for AccountId {
    type Err = KuraError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl TryFrom<String> for AccountId {
    type Error = KuraError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl TryFrom<&str> for AccountId {
    type Error = KuraError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<AccountId> for String {
    fn from(id: AccountId) -> Self {
        id.0
    }
}

/// Typed login state for an isolated platform account (makes illegal states unrepresentable).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LoginState {
    #[default]
    Unknown,
    Authenticated,
    SignedOut,
    Verification,
    /// A platform refusal without an interactive verification step.
    Restricted,
}

impl LoginState {
    pub const ALL: [Self; 5] = [
        Self::Unknown,
        Self::Authenticated,
        Self::SignedOut,
        Self::Verification,
        Self::Restricted,
    ];

    /// Parse canonical probe script output; any unexpected/garbage string becomes `Unknown`.
    pub fn from_probe_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "authenticated" => Self::Authenticated,
            "signed-out" => Self::SignedOut,
            "verification" => Self::Verification,
            "restricted" => Self::Restricted,
            _ => Self::Unknown,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Authenticated => "authenticated",
            Self::SignedOut => "signed-out",
            Self::Verification => "verification",
            Self::Restricted => "restricted",
        }
    }

    pub const fn is_authenticated(self) -> bool {
        matches!(self, Self::Authenticated)
    }

    /// Durable states persisted in `accounts.json` across restarts.
    /// Transient page states (unknown, verification and restricted) are not persisted.
    pub const fn is_durable(self) -> bool {
        matches!(self, Self::Authenticated | Self::SignedOut)
    }

    /// Default navigation target when opening the preview drawer for this account.
    pub const fn initial_preview_action(self) -> &'static str {
        if matches!(self, Self::SignedOut) {
            "login"
        } else {
            "jobs"
        }
    }
}

/// Origin of a login-state observation fed into [`reconcile_login_state`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginProbeSource {
    PageProbe,
    ManualCheck,
    SessionHydrated,
    TaskAdapter,
}

/// Deterministic outcome of applying one login observation to an account's current state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoginTransition {
    pub next: LoginState,
    pub changed: bool,
    pub should_persist: bool,
}

/// Pure headless login-state transition function enforcing domain invariants:
/// - Transient `Unknown` probes NEVER downgrade a known `Authenticated`/`SignedOut`/`Verification` state.
/// - `SessionHydrated` with pending verification lifts `SignedOut` -> `Unknown` without falsely claiming `Authenticated`.
/// - Only durable transitions (`Authenticated` / `SignedOut`) trigger disk persistence.
pub fn reconcile_login_state(
    current: LoginState,
    observed: LoginState,
    source: LoginProbeSource,
) -> LoginTransition {
    let next = match observed {
        LoginState::Unknown => match source {
            LoginProbeSource::SessionHydrated if current == LoginState::SignedOut => {
                LoginState::Unknown
            }
            _ => current,
        },
        definitive => definitive,
    };
    let changed = next != current;
    LoginTransition {
        next,
        changed,
        should_persist: changed && next.is_durable(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountMeta {
    pub id: String,
    pub alias: String,
    #[serde(default)]
    pub note: String,
    pub platform: Platform,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub login_state: LoginState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRegistry {
    #[serde(default = "default_registry_version")]
    pub version: u32,
    #[serde(default = "default_max_concurrent_runs")]
    pub max_concurrent_runs: usize,
    #[serde(default = "default_soft_concurrent_warning")]
    pub soft_concurrent_warning: usize,
    #[serde(default = "default_idle_unload_minutes")]
    pub idle_unload_minutes: u64,
    #[serde(default = "default_llm_max_concurrency")]
    pub llm_max_concurrency: usize,
    #[serde(default)]
    pub migrated_from_legacy: bool,
    #[serde(default)]
    pub accounts: Vec<AccountMeta>,
}

impl Default for AccountRegistry {
    fn default() -> Self {
        Self {
            version: default_registry_version(),
            max_concurrent_runs: default_max_concurrent_runs(),
            soft_concurrent_warning: default_soft_concurrent_warning(),
            idle_unload_minutes: default_idle_unload_minutes(),
            llm_max_concurrency: default_llm_max_concurrency(),
            migrated_from_legacy: false,
            accounts: Vec::new(),
        }
    }
}

impl AccountRegistry {
    pub fn validate(&self) -> Result<(), KuraError> {
        if self.version != DEFAULT_REGISTRY_VERSION {
            return Err(KuraError::Config(format!(
                "accounts.json version 必须为 {DEFAULT_REGISTRY_VERSION}"
            )));
        }
        if self.max_concurrent_runs == 0 {
            return Err(KuraError::Config("max_concurrent_runs 至少为 1".into()));
        }
        if self.soft_concurrent_warning == 0 {
            return Err(KuraError::Config("soft_concurrent_warning 至少为 1".into()));
        }
        if self.llm_max_concurrency == 0 {
            return Err(KuraError::Config("llm_max_concurrency 至少为 1".into()));
        }
        let mut seen = HashSet::new();
        for account in &self.accounts {
            let valid_id = validate_account_id(&account.id)?;
            if valid_id != account.id {
                return Err(KuraError::Config(format!(
                    "账号 ID 不能包含前后空白: {:?}",
                    account.id
                )));
            }
            if !seen.insert(valid_id) {
                return Err(KuraError::Config(format!(
                    "账号 ID 重复: {}",
                    account.id
                )));
            }
            if account.alias.trim().is_empty() {
                return Err(KuraError::Config(format!(
                    "账号 {} 别名不能为空",
                    account.id
                )));
            }
        }
        Ok(())
    }
}

/// Account-scoped envelope around `TaskEvent` so `TaskEvent`'s `#[serde(tag = "type")]`
/// never collides with account metadata.
///
/// Serialized JSON shape:
/// ```json
/// { "account_id": "default", "event": { "type": "run_started", "run_id": "...", "mode": "preview", "platform": "boss" } }
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AccountEvent {
    pub account_id: String,
    pub event: TaskEvent,
}

impl AccountEvent {
    pub fn new(account_id: impl Into<String>, event: TaskEvent) -> Self {
        Self {
            account_id: account_id.into(),
            event,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchAccountResult {
    pub account_id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl BatchAccountResult {
    pub fn ok(account_id: impl Into<String>, run_id: Option<String>) -> Self {
        Self {
            account_id: account_id.into(),
            ok: true,
            run_id,
            error: None,
        }
    }

    pub fn err(account_id: impl Into<String>, error: impl Into<String>) -> Self {
        Self {
            account_id: account_id.into(),
            ok: false,
            run_id: None,
            error: Some(error.into()),
        }
    }
}

/// Deep-merges sparse `overrides` onto `base`: JSON objects recurse key-by-key;
/// arrays, scalars, and nulls replace the target value wholesale.
pub fn deep_merge_json(base: &Value, overrides: &Value) -> Value {
    match (base, overrides) {
        (Value::Object(base_map), Value::Object(ov_map)) => {
            let mut merged = base_map.clone();
            for (key, ov_val) in ov_map {
                let next = match merged.get(key) {
                    Some(base_val) => deep_merge_json(base_val, ov_val),
                    None => ov_val.clone(),
                };
                merged.insert(key.clone(), next);
            }
            Value::Object(merged)
        }
        (_, ov) => ov.clone(),
    }
}

/// Removes dot-separated paths (e.g. `"search.city"`, `"run.max_sends"`) from an
/// overrides JSON object and prunes any parent objects that become empty.
pub fn remove_json_paths(overrides: &mut Value, reset_keys: &[String]) {
    for raw_path in reset_keys {
        let segments: Vec<&str> = raw_path
            .split('.')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if !segments.is_empty() {
            remove_path_segments(overrides, &segments);
        }
    }
}

fn remove_path_segments(node: &mut Value, segments: &[&str]) -> bool {
    let Some(map) = node.as_object_mut() else {
        return false;
    };
    let head = segments[0];
    if segments.len() == 1 {
        map.remove(head);
    } else if let Some(child) = map.get_mut(head) {
        let child_empty = remove_path_segments(child, &segments[1..]);
        if child_empty {
            map.remove(head);
        }
    }
    map.is_empty()
}

/// Collects sorted leaf dot-paths present in an overrides JSON object (skipping empty objects).
pub fn collect_override_keys(overrides: &Value) -> Vec<String> {
    let mut keys = Vec::new();
    collect_keys_inner(overrides, "", &mut keys);
    keys.sort();
    keys
}

fn collect_keys_inner(node: &Value, prefix: &str, out: &mut Vec<String>) {
    match node {
        Value::Object(map) => {
            for (k, v) in map {
                let path = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                match v {
                    Value::Object(child) if child.is_empty() => {}
                    Value::Object(_) => collect_keys_inner(v, &path, out),
                    _ => out.push(path),
                }
            }
        }
        _ if !prefix.is_empty() => out.push(prefix.to_string()),
        _ => {}
    }
}
