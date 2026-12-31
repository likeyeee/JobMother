//! Multi-account parallel execution manager (`AccountManager`), shared LLM rate
//! limiter (`ThrottledLlmProvider`), sparse override merging, legacy single-account
//! migration, concurrent batch orchestration, and cross-account aggregated queries.

use crate::power::RefCountedPowerBlocker;
use crate::service::{handle_llm_action, AdapterFactory, AnalysisSlot, KuraService};
use async_trait::async_trait;
use chrono::{SecondsFormat, Utc};
use kura_ai::llm::{KeyStore, OpenAiCompatClient};
use kura_ai::resume::{ResumeProfile as AiResumeProfile, ResumeStore};
use kura_storage::lock::is_active;
use kura_storage::{ensure_private_dir, set_private_file_permissions};
use kura_types::error::clean_error_text;
use kura_types::{
    collect_override_keys, deep_merge_json, dump_config, load_config, parse_config_value,
    reconcile_login_state, remove_json_paths, validate_account_id, AccountEvent, AccountMeta,
    AccountRegistry, BatchAccountResult, BrowserDriver, Config, KuraError, LlmConfig,
    LlmModelInfo, LlmProvider, LoginProbeSource, LoginState, LoginTransition, Platform,
    PlatformAdapter, ResumeProfile,
};
use rayon::prelude::*;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::{broadcast, Notify};
use tokio::task::{JoinHandle, JoinSet};
use uuid::Uuid;

pub const ACCOUNTS_REGISTRY_FILE: &str = "accounts.json";
pub const GLOBAL_PRESET_FILE: &str = "global-preset.yaml";
pub const ACCOUNTS_DIR: &str = "accounts";
pub const ACCOUNT_CONFIG_FILE: &str = "config.yaml";
pub const ACCOUNT_OVERRIDES_FILE: &str = "overrides.json";

/// Factory producing a dedicated `BrowserDriver` per `(account_id, platform)`.
pub type AccountBrowserFactory =
    Arc<dyn Fn(&str, Platform) -> Option<Arc<dyn BrowserDriver>> + Send + Sync>;

/// Factory producing a platform adapter wired to a specific account's `BrowserDriver`.
pub type AccountAdapterFactory =
    Arc<dyn Fn(&str, Platform, Option<Arc<dyn BrowserDriver>>) -> Option<Arc<dyn PlatformAdapter>> + Send + Sync>;

/// Dynamic async semaphore allowing `llm_max_concurrency` to be resized live at runtime.
struct DynamicSemaphore {
    limit: AtomicUsize,
    in_use: Mutex<usize>,
    notify: Notify,
}

impl DynamicSemaphore {
    fn new(limit: usize) -> Self {
        Self {
            limit: AtomicUsize::new(limit.max(1)),
            in_use: Mutex::new(0),
            notify: Notify::new(),
        }
    }

    fn set_limit(&self, new_limit: usize) {
        self.limit.store(new_limit.max(1), Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    fn limit(&self) -> usize {
        self.limit.load(Ordering::SeqCst)
    }

    fn in_flight(&self) -> usize {
        *self.in_use.lock().unwrap()
    }

    async fn acquire(self: &Arc<Self>) -> DynamicPermit {
        loop {
            let notified = self.notify.notified();
            {
                let mut guard = self.in_use.lock().unwrap();
                if *guard < self.limit.load(Ordering::SeqCst) {
                    *guard += 1;
                    return DynamicPermit { sem: self.clone() };
                }
            }
            notified.await;
        }
    }
}

struct DynamicPermit {
    sem: Arc<DynamicSemaphore>,
}

impl Drop for DynamicPermit {
    fn drop(&mut self) {
        {
            let mut guard = self.sem.in_use.lock().unwrap();
            *guard = guard.saturating_sub(1);
        }
        self.sem.notify.notify_waiters();
    }
}

/// Shared OpenAI-compatible LLM wrapper enforcing a global dynamic concurrency cap
/// and account-namespaced request cancellation keys (`<account_id>:<request_id>`).
#[derive(Clone)]
pub struct ThrottledLlmProvider {
    inner: Arc<dyn LlmProvider>,
    sem: Arc<DynamicSemaphore>,
    in_flight_keys: Arc<Mutex<HashMap<String, Vec<String>>>>,
}

impl ThrottledLlmProvider {
    pub fn new(inner: Arc<dyn LlmProvider>, max_concurrency: usize) -> Self {
        Self {
            inner,
            sem: Arc::new(DynamicSemaphore::new(max_concurrency)),
            in_flight_keys: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn set_max_concurrency(&self, max_concurrency: usize) {
        self.sem.set_limit(max_concurrency);
    }

    pub fn max_concurrency(&self) -> usize {
        self.sem.limit()
    }

    pub fn in_flight(&self) -> usize {
        self.sem.in_flight()
    }

    pub fn for_account(&self, account_id: &str) -> Arc<dyn LlmProvider> {
        Arc::new(NamespacedLlmProvider {
            parent: self.clone(),
            account_id: account_id.to_string(),
        })
    }

    pub fn cancel_account(&self, account_id: &str) {
        let keys = self
            .in_flight_keys
            .lock()
            .unwrap()
            .remove(account_id)
            .unwrap_or_default();
        for key in keys {
            self.inner.cancel(&key);
        }
    }

    fn track(&self, account_id: &str, full_id: &str) {
        self.in_flight_keys
            .lock()
            .unwrap()
            .entry(account_id.to_string())
            .or_default()
            .push(full_id.to_string());
    }

    fn untrack(&self, account_id: &str, full_id: &str) {
        let mut map = self.in_flight_keys.lock().unwrap();
        if let Some(list) = map.get_mut(account_id) {
            list.retain(|k| k != full_id);
            if list.is_empty() {
                map.remove(account_id);
            }
        }
    }
}

struct TrackGuard {
    parent: ThrottledLlmProvider,
    account_id: String,
    full_id: String,
}

impl Drop for TrackGuard {
    fn drop(&mut self) {
        self.parent.untrack(&self.account_id, &self.full_id);
    }
}

struct NamespacedLlmProvider {
    parent: ThrottledLlmProvider,
    account_id: String,
}

impl NamespacedLlmProvider {
    fn full_id(&self, request_id: &str) -> String {
        format!("{}:{request_id}", self.account_id)
    }

    fn guard(&self, full_id: &str) -> TrackGuard {
        self.parent.track(&self.account_id, full_id);
        TrackGuard {
            parent: self.parent.clone(),
            account_id: self.account_id.clone(),
            full_id: full_id.to_string(),
        }
    }
}

#[async_trait]
impl LlmProvider for NamespacedLlmProvider {
    async fn test_models(
        &self,
        llm_config: &LlmConfig,
        request_id: &str,
    ) -> Result<Vec<LlmModelInfo>, KuraError> {
        let _permit = self.parent.sem.acquire().await;
        let full = self.full_id(request_id);
        let _track = self.guard(&full);
        self.parent.inner.test_models(llm_config, &full).await
    }

    async fn analyze_resume(
        &self,
        llm_config: &LlmConfig,
        resume_text: &str,
        request_id: &str,
    ) -> Result<ResumeProfile, KuraError> {
        let _permit = self.parent.sem.acquire().await;
        let full = self.full_id(request_id);
        let _track = self.guard(&full);
        self.parent
            .inner
            .analyze_resume(llm_config, resume_text, &full)
            .await
    }

    async fn generate_greeting(
        &self,
        llm_config: &LlmConfig,
        payload: Value,
        request_id: &str,
    ) -> Result<Value, KuraError> {
        let _permit = self.parent.sem.acquire().await;
        let full = self.full_id(request_id);
        let _track = self.guard(&full);
        self.parent
            .inner
            .generate_greeting(llm_config, payload, &full)
            .await
    }

    async fn classify_job(
        &self,
        llm_config: &LlmConfig,
        payload: Value,
        request_id: &str,
    ) -> Result<Value, KuraError> {
        let _permit = self.parent.sem.acquire().await;
        let full = self.full_id(request_id);
        let _track = self.guard(&full);
        self.parent
            .inner
            .classify_job(llm_config, payload, &full)
            .await
    }

    async fn generate_reply(
        &self,
        llm_config: &LlmConfig,
        payload: Value,
        request_id: &str,
    ) -> Result<Value, KuraError> {
        let _permit = self.parent.sem.acquire().await;
        let full = self.full_id(request_id);
        let _track = self.guard(&full);
        self.parent
            .inner
            .generate_reply(llm_config, payload, &full)
            .await
    }

    fn cancel(&self, request_id: &str) {
        let full = self.full_id(request_id);
        self.parent.inner.cancel(&full);
    }
}

#[async_trait]
impl LlmProvider for ThrottledLlmProvider {
    async fn test_models(
        &self,
        llm_config: &LlmConfig,
        request_id: &str,
    ) -> Result<Vec<LlmModelInfo>, KuraError> {
        let _permit = self.sem.acquire().await;
        self.inner.test_models(llm_config, request_id).await
    }

    async fn analyze_resume(
        &self,
        llm_config: &LlmConfig,
        resume_text: &str,
        request_id: &str,
    ) -> Result<ResumeProfile, KuraError> {
        let _permit = self.sem.acquire().await;
        self.inner
            .analyze_resume(llm_config, resume_text, request_id)
            .await
    }

    async fn generate_greeting(
        &self,
        llm_config: &LlmConfig,
        payload: Value,
        request_id: &str,
    ) -> Result<Value, KuraError> {
        let _permit = self.sem.acquire().await;
        self.inner
            .generate_greeting(llm_config, payload, request_id)
            .await
    }

    async fn classify_job(
        &self,
        llm_config: &LlmConfig,
        payload: Value,
        request_id: &str,
    ) -> Result<Value, KuraError> {
        let _permit = self.sem.acquire().await;
        self.inner
            .classify_job(llm_config, payload, request_id)
            .await
    }

    async fn generate_reply(
        &self,
        llm_config: &LlmConfig,
        payload: Value,
        request_id: &str,
    ) -> Result<Value, KuraError> {
        let _permit = self.sem.acquire().await;
        self.inner
            .generate_reply(llm_config, payload, request_id)
            .await
    }

    fn cancel(&self, request_id: &str) {
        self.inner.cancel(request_id);
    }
}

struct AccountEntry {
    meta: AccountMeta,
    service: Arc<KuraService>,
    overrides: Value,
    forwarder: Option<JoinHandle<()>>,
}

/// Manages concurrent isolated `KuraService` instances sharing a global preset,
/// BYOK `KeyStore`, `ThrottledLlmProvider`, `RefCountedPowerBlocker`, and event stream.
#[derive(Clone)]
pub struct AccountManager {
    root_dir: PathBuf,
    registry_path: PathBuf,
    preset_path: PathBuf,
    registry: Arc<RwLock<AccountRegistry>>,
    preset: Arc<RwLock<Config>>,
    global_analysis: AnalysisSlot,
    accounts: Arc<RwLock<HashMap<String, AccountEntry>>>,
    mount_errors: Arc<RwLock<HashMap<String, String>>>,
    events: broadcast::Sender<AccountEvent>,
    keys: KeyStore,
    llm: ThrottledLlmProvider,
    power: RefCountedPowerBlocker,
    browser_factory: Option<AccountBrowserFactory>,
    adapters: Option<AccountAdapterFactory>,
    runtime_handle: Arc<Mutex<Option<tokio::runtime::Handle>>>,
    start_gate: Arc<tokio::sync::Mutex<()>>,
}

struct PreparedPreset {
    cfg: Config,
    prepared: Vec<(String, Arc<KuraService>, Config)>,
}

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, false)
}

fn write_text_atomic(path: &Path, content: &str) -> Result<(), KuraError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let tmp = path.with_extension(format!("{}.tmp", Uuid::new_v4().simple()));
    fs::write(&tmp, content.as_bytes())?;
    let _ = set_private_file_permissions(&tmp);
    fs::rename(&tmp, path)?;
    Ok(())
}

fn write_registry(path: &Path, registry: &AccountRegistry) -> Result<(), KuraError> {
    let text = serde_json::to_string_pretty(registry)
        .map_err(|e| KuraError::Storage(format!("账号注册表序列化失败: {e}")))?;
    write_text_atomic(path, &text)
}

fn write_preset(path: &Path, cfg: &Config) -> Result<(), KuraError> {
    let text = dump_config(cfg)?;
    write_text_atomic(path, &text)
}

fn write_overrides(path: &Path, overrides: &Value) -> Result<(), KuraError> {
    let text = serde_json::to_string_pretty(overrides)
        .map_err(|e| KuraError::Storage(format!("账号覆盖配置序列化失败: {e}")))?;
    write_text_atomic(path, &text)
}

fn load_overrides(path: &Path) -> Result<Value, KuraError> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(json!({})),
        Err(_) => return Err(KuraError::Config("无法读取账号的 overrides.json".into())),
    };
    serde_json::from_str::<Value>(raw.trim_start_matches('\u{feff}'))
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| KuraError::Config("账号的 overrides.json 格式不正确".into()))
}

fn materialize_config(
    preset: &Config,
    overrides: &Value,
    platform: Platform,
    account_dir: &Path,
) -> Result<Config, KuraError> {
    let mut base = serde_json::to_value(preset)
        .map_err(|e| KuraError::Config(format!("全局策略序列化失败: {e}")))?;
    // Salary labels, districts and other site filters are not portable. The
    // global platform panel applies only to accounts on the displayed site.
    if platform != preset.platform {
        base["search"]["filters"] = json!({});
    }
    if overrides
        .pointer("/search/city")
        .and_then(Value::as_str)
        .is_some_and(|c| c != preset.search.city)
    {
        if let Some(filters) = base
            .pointer_mut("/search/filters")
            .and_then(Value::as_object_mut)
        {
            filters.remove("工作区域");
        }
    }
    if platform != Platform::Boss {
        base["match"]["business"] = json!({});
    }
    let mut merged = deep_merge_json(&base, overrides);
    if let Some(filters) = merged
        .pointer_mut("/search/filters")
        .and_then(Value::as_object_mut)
    {
        filters.retain(|_, v| !v.as_str().is_some_and(|s| s.trim().is_empty()));
    }
    if let Some(obj) = merged.as_object_mut() {
        obj.insert("platform".into(), json!(platform.as_str()));
        obj.insert(
            "state_dir".into(),
            json!(account_dir.to_string_lossy().to_string()),
        );
    }
    let mut cfg = parse_config_value(merged, true)?;
    cfg.platform = platform;
    // Global presets can cover multiple sites. A materialized account may only
    // retain its own windows, including when upgrading a legacy override.
    cfg.schedule
        .batches
        .retain(|b| b.platform == platform && platform.supports_schedule());
    // These two resume-only paths cannot use the default custom greeting.
    if platform == Platform::Job51 || (platform == Platform::Job58 && !cfg.message.job58_greeting) {
        cfg.message.mode = kura_types::MessageMode::Platform;
    }
    if platform == Platform::Job58
        && cfg.message.job58_greeting
        && cfg.message.mode == kura_types::MessageMode::Platform
    {
        return Err(KuraError::Config(
            "58 同城已启用微聊，请选择自定义模板或 AI 招呼".into(),
        ));
    }
    cfg.state_dir = account_dir.to_string_lossy().to_string();
    cfg.browser.cdp_url = None;
    cfg.browser.headless = false;
    Ok(cfg)
}

/// Detect and migrate a legacy single-account `./data/{desktop.yaml, history.db*, resume.json}`
/// layout into `./data/accounts/default/` and seed `global-preset.yaml` + `accounts.json`.
/// Skips safely if legacy `worker.lock` is currently held.
pub fn migrate_legacy_if_needed(root_dir: &Path) -> Result<bool, KuraError> {
    let registry_path = root_dir.join(ACCOUNTS_REGISTRY_FILE);
    if registry_path.exists() {
        return Ok(false);
    }
    let legacy_cfg = root_dir.join("desktop.yaml");
    let legacy_db = root_dir.join("history.db");
    let legacy_resume = root_dir.join("resume.json");
    if !legacy_cfg.exists() && !legacy_db.exists() && !legacy_resume.exists() {
        return Ok(false);
    }
    if is_active(root_dir) {
        return Err(KuraError::Config(
            "检测到旧版单账号任务正在运行，请先停止旧任务再迁移".into(),
        ));
    }

    let default_dir = root_dir.join(ACCOUNTS_DIR).join("default");
    ensure_private_dir(&default_dir).map_err(|e| KuraError::Storage(e.to_string()))?;

    let migrated_cfg = if legacy_cfg.exists() {
        let cfg = load_config(&legacy_cfg, true)?;
        let target_cfg = default_dir.join(ACCOUNT_CONFIG_FILE);
        if !target_cfg.exists() {
            fs::rename(&legacy_cfg, &target_cfg)?;
        }
        cfg
    } else {
        Config::default()
    };

    for suffix in ["", "-wal", "-shm"] {
        let src = root_dir.join(format!("history.db{suffix}"));
        let dst = default_dir.join(format!("history.db{suffix}"));
        if src.exists() && !dst.exists() {
            fs::rename(&src, &dst)?;
        }
    }

    if legacy_resume.exists() {
        let dst = default_dir.join("resume.json");
        if !dst.exists() {
            fs::rename(&legacy_resume, &dst)?;
        }
    }

    let preset_path = root_dir.join(GLOBAL_PRESET_FILE);
    if !preset_path.exists() {
        write_preset(&preset_path, &migrated_cfg)?;
    }

    let overrides_path = default_dir.join(ACCOUNT_OVERRIDES_FILE);
    if !overrides_path.exists() {
        write_overrides(&overrides_path, &json!({}))?;
    }

    let registry = AccountRegistry {
        version: 1,
        max_concurrent_runs: 6,
        soft_concurrent_warning: 4,
        idle_unload_minutes: 15,
        llm_max_concurrency: 3,
        migrated_from_legacy: true,
        accounts: vec![AccountMeta {
            id: "default".into(),
            alias: "默认账号".into(),
            note: "自动从旧版单账号迁移".into(),
            platform: migrated_cfg.platform,
            created_at: now_rfc3339(),
            login_state: LoginState::Unknown,
        }],
    };
    write_registry(&registry_path, &registry)?;
    Ok(true)
}

/// Move legacy `./data/profiles/<platform>` into `./data/accounts/default/profile/`
/// before WebView2 spawns. Safe/idempotent if already migrated or absent.
pub fn migrate_legacy_profile_dir(root_dir: &Path, platform: Platform) -> Result<bool, KuraError> {
    let src = root_dir.join("profiles").join(platform.as_str());
    let dst = root_dir.join(ACCOUNTS_DIR).join("default").join("profile");
    if !src.exists() || dst.exists() {
        return Ok(false);
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(&src, &dst)?;
    Ok(true)
}

impl AccountManager {
    pub fn open(
        root_dir: impl Into<PathBuf>,
        browser_factory: Option<AccountBrowserFactory>,
        adapters: Option<AdapterFactory>,
        llm_override: Option<Arc<dyn LlmProvider>>,
    ) -> Result<Self, KuraError> {
        let wrapped = adapters.map(|factory| -> AccountAdapterFactory {
            Arc::new(move |_id, platform, _driver| factory(platform))
        });
        Self::open_with_account_adapters(root_dir, browser_factory, wrapped, llm_override)
    }

    pub fn open_with_account_adapters(
        root_dir: impl Into<PathBuf>,
        browser_factory: Option<AccountBrowserFactory>,
        adapters: Option<AccountAdapterFactory>,
        llm_override: Option<Arc<dyn LlmProvider>>,
    ) -> Result<Self, KuraError> {
        let root_dir = root_dir.into();
        ensure_private_dir(&root_dir).map_err(|e| KuraError::Storage(e.to_string()))?;
        let _ = migrate_legacy_if_needed(&root_dir)?;

        let registry_path = root_dir.join(ACCOUNTS_REGISTRY_FILE);
        let preset_path = root_dir.join(GLOBAL_PRESET_FILE);

        let preset = if preset_path.exists() {
            load_config(&preset_path, true).map_err(|_| {
                KuraError::Config("全局配置 global-preset.yaml 无法读取或未通过校验".into())
            })?
        } else {
            let cfg = Config::default();
            write_preset(&preset_path, &cfg)?;
            cfg
        };

        let registry: AccountRegistry = if registry_path.exists() {
            let raw = fs::read_to_string(&registry_path)?;
            serde_json::from_str(raw.trim_start_matches('\u{feff}'))
                .map_err(|_| KuraError::Config("账号注册表 accounts.json 解析失败".into()))?
        } else {
            let reg = AccountRegistry::default();
            write_registry(&registry_path, &reg)?;
            reg
        };

        let keys = KeyStore::new(&root_dir);
        let raw_llm: Arc<dyn LlmProvider> = match llm_override {
            Some(p) => p,
            None => Arc::new(OpenAiCompatClient::new(keys.clone())?),
        };
        let llm = ThrottledLlmProvider::new(raw_llm, registry.llm_max_concurrency);
        let power = RefCountedPowerBlocker::new();
        let (events, _) = broadcast::channel(1024);

        let manager = Self {
            root_dir,
            registry_path,
            preset_path,
            registry: Arc::new(RwLock::new(registry.clone())),
            preset: Arc::new(RwLock::new(preset.clone())),
            global_analysis: AnalysisSlot::default(),
            accounts: Arc::new(RwLock::new(HashMap::new())),
            mount_errors: Default::default(),
            events,
            keys,
            llm,
            power,
            browser_factory,
            adapters,
            runtime_handle: Arc::new(Mutex::new(tokio::runtime::Handle::try_current().ok())),
            start_gate: Default::default(),
        };

        for meta in &registry.accounts {
            if validate_account_id(&meta.id).is_ok() {
                if let Err(err) = manager.mount_account_entry(meta.clone(), &preset) {
                    manager
                        .mount_errors
                        .write()
                        .unwrap()
                        .insert(meta.id.clone(), Self::mount_error_message(&err).into());
                }
            }
        }
        Ok(manager)
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn account_dir(&self, account_id: &str) -> PathBuf {
        self.root_dir.join(ACCOUNTS_DIR).join(account_id)
    }

    /// Attach a Tokio runtime handle (safe to call from synchronous Tauri `setup()`)
    /// and start event forwarders for any mounted accounts that lack one.
    pub fn attach_runtime(&self, handle: tokio::runtime::Handle) {
        *self.runtime_handle.lock().unwrap() = Some(handle.clone());
        let mut map = self.accounts.write().unwrap();
        for entry in map.values_mut() {
            if entry
                .forwarder
                .as_ref()
                .is_none_or(|h| h.is_finished())
            {
                entry.forwarder = Some(spawn_event_forwarder(
                    &handle,
                    entry.meta.id.clone(),
                    entry.service.subscribe(),
                    self.events.clone(),
                ));
            }
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<AccountEvent> {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            self.attach_runtime(handle);
        }
        self.events.subscribe()
    }

    pub fn registry(&self) -> AccountRegistry {
        self.registry.read().unwrap().clone()
    }

    pub fn global_preset(&self) -> Config {
        self.preset.read().unwrap().clone()
    }

    pub fn is_power_blocking(&self) -> bool {
        self.power.is_active()
    }

    pub fn running_count(&self) -> usize {
        self.accounts
            .read()
            .unwrap()
            .values()
            .filter(|e| e.service.is_busy())
            .count()
    }

    pub fn scheduled_count(&self) -> usize {
        self.accounts
            .read()
            .unwrap()
            .values()
            .filter(|e| e.service.is_scheduled())
            .count()
    }

    pub fn is_any_busy_or_scheduled(&self) -> bool {
        self.accounts
            .read()
            .unwrap()
            .values()
            .any(|e| e.service.is_any_active())
    }

    pub fn account_service(&self, account_id: &str) -> Result<Arc<KuraService>, KuraError> {
        if let Some(reason) = self.mount_errors.read().unwrap().get(account_id) {
            return Err(KuraError::Config(reason.clone()));
        }
        self.accounts
            .read()
            .unwrap()
            .get(account_id)
            .map(|e| e.service.clone())
            .ok_or_else(|| KuraError::Config(format!("账号不存在：{account_id}")))
    }

    fn mount_error_message(err: &KuraError) -> &'static str {
        match err {
            KuraError::Config(_) => {
                "请检查账号目录中的 overrides.json 和 config.yaml。未套用全局配置。"
            }
            _ => "无法读取账号数据，请检查目录权限、剩余空间和历史数据库。",
        }
    }

    pub async fn retry_mount(&self, id: &str) -> Result<(), KuraError> {
        let _gate = self.start_gate.lock().await;
        if !self.mount_errors.read().unwrap().contains_key(id) {
            return Err(KuraError::Config("当前账号无需重新加载".into()));
        }
        let meta = self
            .registry()
            .accounts
            .into_iter()
            .find(|m| m.id == id)
            .ok_or_else(|| KuraError::Config("账号已移除".into()))?;
        self.mount_account_entry(meta, &self.global_preset())
            .map_err(|err| KuraError::Config(Self::mount_error_message(&err).into()))?;
        self.mount_errors.write().unwrap().remove(id);
        Ok(())
    }

    fn mount_account_entry(&self, meta: AccountMeta, preset: &Config) -> Result<(), KuraError> {
        let dir = self.account_dir(&meta.id);
        ensure_private_dir(&dir).map_err(|e| KuraError::Storage(e.to_string()))?;
        let overrides_path = dir.join(ACCOUNT_OVERRIDES_FILE);
        let overrides = load_overrides(&overrides_path)?;
        let cfg_path = dir.join(ACCOUNT_CONFIG_FILE);
        let effective = materialize_config(preset, &overrides, meta.platform, &dir)?;
        // This file is a derived cache. Neither source is rewritten during recovery.
        if cfg_path.exists() && load_config(&cfg_path, true).is_err() {
            if !cfg_path.is_file() || kura_storage::lock::is_active(&dir) {
                return Err(KuraError::Config(
                    "账号 config.yaml 不可用或仍在使用".into(),
                ));
            }
            let backup = dir.join(format!("config.invalid-{}.yaml", Uuid::new_v4().simple()));
            fs::copy(&cfg_path, &backup)?;
            write_preset(&cfg_path, &effective)?;
        } else if !cfg_path.exists() {
            write_preset(&cfg_path, &effective)?;
        }

        let browser = self
            .browser_factory
            .as_ref()
            .and_then(|f| f(&meta.id, meta.platform));
        let bound_adapters: Option<AdapterFactory> = self.adapters.as_ref().map(|factory| {
            let f = factory.clone();
            let acct_id = meta.id.clone();
            let br = browser.clone();
            Arc::new(move |platform: Platform| f(&acct_id, platform, br.clone())) as AdapterFactory
        });
        let namespaced_llm = self.llm.for_account(&meta.id);
        let service = Arc::new(KuraService::open_with_shared(
            &dir,
            &cfg_path,
            browser,
            bound_adapters,
            self.keys.clone(),
            namespaced_llm,
            self.power.clone(),
            Some(self.root_dir.clone()),
        )?);
        service.apply_materialized_config(effective, false)?;

        let maybe_handle = tokio::runtime::Handle::try_current()
            .ok()
            .or_else(|| self.runtime_handle.lock().unwrap().clone());
        let forwarder = maybe_handle.map(|handle| {
            spawn_event_forwarder(
                &handle,
                meta.id.clone(),
                service.subscribe(),
                self.events.clone(),
            )
        });

        self.accounts.write().unwrap().insert(
            meta.id.clone(),
            AccountEntry {
                meta,
                service,
                overrides,
                forwarder,
            },
        );
        Ok(())
    }

    fn build_card_snapshot(entry: &AccountEntry) -> Value {
        let cfg = entry.service.config();
        let run = entry.service.store().latest_run().ok().flatten();
        let active = entry.service.is_busy();
        let (scheduled, schedule_paused, schedule_status, schedule_note, next_at) =
            entry.service.schedule_card_state();
        let auto_state = entry.service.auto_reply_status();
        let recent_job = entry.service.store().jobs(1).ok().and_then(|mut v| v.pop());
        let (
            status,
            scanned,
            matched,
            sent,
            skipped,
            errors,
            attempts,
            target,
            note,
            started_at,
            mode,
        ) = match &run {
            Some(r) => {
                let s = if active {
                    r.status.as_str()
                } else if scheduled && schedule_status == "resting" {
                    "resting"
                } else if matches!(
                    r.status.as_str(),
                    "running" | "starting" | "paused" | "stopping"
                ) {
                    "idle"
                } else {
                    r.status.as_str()
                };
                (
                    s.to_string(),
                    r.scanned.max(0) as u64,
                    r.matched.max(0) as u64,
                    r.sent.max(0) as u64,
                    r.skipped.max(0) as u64,
                    r.errors.max(0) as u64,
                    r.attempts.max(0) as u64,
                    if r.target > 0 {
                        r.target as u64
                    } else {
                        cfg.run.max_sends as u64
                    },
                    r.note.clone(),
                    Some(r.started_at.clone()),
                    r.mode.clone(),
                )
            }
            None => (
                if scheduled && schedule_status == "resting" {
                    "resting".to_string()
                } else {
                    "idle".to_string()
                },
                0,
                0,
                0,
                0,
                0,
                0,
                cfg.run.max_sends as u64,
                String::new(),
                None,
                String::new(),
            ),
        };
        let override_keys = collect_override_keys(&entry.overrides);
        let pct = if target > 0 {
            ((sent.min(target) as f64 / target as f64) * 100.0).round() as u64
        } else {
            0
        };
        json!({
            "id": entry.meta.id,
            "alias": entry.meta.alias,
            "note": entry.meta.note,
            "platform": entry.meta.platform,
            "loginState": entry.meta.login_state,
            "createdAt": entry.meta.created_at,
            "active": active,
            "scheduled": scheduled,
            "schedulePaused": schedule_paused,
            "scheduleStatus": schedule_status,
            "scheduleNote": schedule_note,
            "scheduleNextAt": next_at,
            "autoReplyEnabled": entry.service.is_monitor_enabled(),
            "autoReplyStatus": auto_state.status,
            "metrics": entry.service.store().job_metrics(cfg.platform.as_str()).ok(),
            "status": status,
            "mode": mode,
            "runNote": note,
            "startedAt": started_at,
            "progress": {
                "percent": pct,
                "scanned": scanned,
                "matched": matched,
                "sent": sent,
                "skipped": skipped,
                "errors": errors,
                "attempts": attempts,
                "target": target,
            },
            "attemptsToday": entry.service.store().attempts_today().unwrap_or(0),
            "confirmedToday": entry.service.store().confirmed_today().unwrap_or(0),
            "recentJob": recent_job.map(|j| json!({
                "job_id": j.job_id,
                "title": j.title,
                "company": j.company,
                "updated_at": j.updated_at,
            })),
            "overrideKeys": override_keys,
            "overrideCount": override_keys.len(),
            "city": cfg.search.city,
            "keywords": cfg.search.keywords,
            "maxSends": cfg.run.max_sends,
            "dailyLimit": cfg.run.daily_limit,
            "resumeMatch": !cfg.match_config.resume_any.is_empty(),
            "jobDelay": cfg.run.job_delay,
            "runId": run.as_ref().map(|r| &r.run_id),
            "deliveryMode": cfg.message.mode,
            "aiQuestionOnly": cfg.message.ai_question_only,
            "postGreeting": (cfg.platform == Platform::Job51 && cfg.message.job51_greeting)
                || (cfg.platform == Platform::Job58 && cfg.message.job58_greeting),
            "attachResume": cfg.platform == Platform::Yupao && cfg.message.yupao_send_resume,
        })
    }

    pub fn accounts_list(&self) -> Value {
        let reg = self.registry();
        let map = self.accounts.read().unwrap();
        let mut cards = Vec::with_capacity(reg.accounts.len());
        let mut active_count = 0usize;
        let mut scheduled_count = 0usize;
        for meta in &reg.accounts {
            if let Some(entry) = map.get(&meta.id) {
                if entry.service.is_busy() {
                    active_count += 1;
                }
                if entry.service.is_scheduled() {
                    scheduled_count += 1;
                }
                cards.push(Self::build_card_snapshot(entry));
            } else if let Some(issue) = self.mount_errors.read().unwrap().get(&meta.id) {
                cards.push(json!({
                    "id":meta.id, "platform":meta.platform, "alias":meta.alias,
                    "loginState":"unknown", "status":"needs_attention",
                    "active":false, "configIssue":issue
                }));
            }
        }
        json!({
            "accounts": cards,
            "registry": {
                "version": reg.version,
                "maxConcurrentRuns": reg.max_concurrent_runs,
                "softConcurrentWarning": reg.soft_concurrent_warning,
                "idleUnloadMinutes": reg.idle_unload_minutes,
                "llmMaxConcurrency": reg.llm_max_concurrency,
                "migratedFromLegacy": reg.migrated_from_legacy,
            },
            "activeCount": active_count,
            "scheduledCount": scheduled_count,
        })
    }

    pub fn account_create(&self, params: Value) -> Result<Value, KuraError> {
        let platform_raw = params
            .get("platform")
            .and_then(Value::as_str)
            .ok_or_else(|| KuraError::Config("请选择平台".into()))?;
        let platform = Platform::from_str(platform_raw).map_err(KuraError::Config)?;
        let alias = params
            .get("alias")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().count() <= 64)
            .ok_or_else(|| KuraError::Config("账号名称需为 1–64 个字符".into()))?
            .to_string();
        let note = params
            .get("note")
            .and_then(Value::as_str)
            .map(|s| s.trim().chars().take(200).collect::<String>())
            .unwrap_or_default();

        let id = match params.get("id").and_then(Value::as_str) {
            Some(raw) if !raw.trim().is_empty() => validate_account_id(raw.trim())?,
            _ => {
                let short = &Uuid::new_v4().simple().to_string()[..8];
                format!("{}-{short}", platform.as_str())
            }
        };

        {
            let reg = self.registry.read().unwrap();
            if reg.accounts.iter().any(|a| a.id == id) {
                return Err(KuraError::Config(format!("账号标识已存在：{id}")));
            }
        }

        let meta = AccountMeta {
            id: id.clone(),
            alias,
            note,
            platform,
            created_at: now_rfc3339(),
            login_state: LoginState::SignedOut,
        };
        let preset = self.global_preset();
        self.mount_account_entry(meta.clone(), &preset)?;

        {
            let mut reg = self.registry.write().unwrap();
            reg.accounts.push(meta);
            write_registry(&self.registry_path, &reg)?;
        }

        let card = self
            .accounts
            .read()
            .unwrap()
            .get(&id)
            .map(Self::build_card_snapshot)
            .unwrap_or(Value::Null);
        Ok(card)
    }

    pub fn account_update_meta(&self, params: Value) -> Result<AccountMeta, KuraError> {
        let id = get_account_id(&params)?;
        let alias_opt = params
            .get("alias")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(a) = alias_opt {
            if a.chars().count() > 64 {
                return Err(KuraError::Config("账号名称不能超过 64 个字符".into()));
            }
        }
        let note_opt = params
            .get("note")
            .and_then(Value::as_str)
            .map(|s| s.trim().chars().take(200).collect::<String>());

        let updated = {
            let mut reg = self.registry.write().unwrap();
            let meta = reg
                .accounts
                .iter_mut()
                .find(|a| a.id == id)
                .ok_or_else(|| KuraError::Config(format!("账号不存在：{id}")))?;
            if let Some(a) = alias_opt {
                meta.alias = a.to_string();
            }
            if let Some(n) = note_opt {
                meta.note = n;
            }
            let clone = meta.clone();
            write_registry(&self.registry_path, &reg)?;
            clone
        };
        if let Some(entry) = self.accounts.write().unwrap().get_mut(&id) {
            entry.meta = updated.clone();
        }
        Ok(updated)
    }

    /// Reconcile an observed login state for `account_id`, persisting durable transitions
    /// (`Authenticated` / `SignedOut`) into `accounts.json` while keeping transient probes in-memory.
    pub fn set_account_login_state(
        &self,
        account_id: &str,
        observed: LoginState,
        source: LoginProbeSource,
    ) -> Result<LoginTransition, KuraError> {
        let current = self
            .accounts
            .read()
            .unwrap()
            .get(account_id)
            .map(|e| e.meta.login_state)
            .ok_or_else(|| KuraError::Config(format!("账号不存在：{account_id}")))?;
        let transition = reconcile_login_state(current, observed, source);
        if !transition.changed {
            return Ok(transition);
        }
        if let Some(entry) = self.accounts.write().unwrap().get_mut(account_id) {
            entry.meta.login_state = transition.next;
        }
        if transition.should_persist {
            let mut reg = self.registry.write().unwrap();
            if let Some(meta) = reg.accounts.iter_mut().find(|a| a.id == account_id) {
                meta.login_state = transition.next;
                write_registry(&self.registry_path, &reg)?;
            }
        }
        Ok(transition)
    }

    pub async fn account_remove(&self, account_id: &str) -> Result<Value, KuraError> {
        let removed = self.accounts.write().unwrap().remove(account_id);
        let Some(entry) = removed else {
            return Err(KuraError::Config(format!("账号不存在：{account_id}")));
        };
        entry.service.stop_for_removal();
        self.llm.cancel_account(account_id);
        if let Some(forwarder) = entry.forwarder.as_ref() {
            forwarder.abort();
        }
        entry.service.shutdown().await;
        drop(entry);

        {
            let mut reg = self.registry.write().unwrap();
            reg.accounts.retain(|a| a.id != account_id);
            write_registry(&self.registry_path, &reg)?;
        }

        let dir = self.account_dir(account_id);
        if dir.exists() {
            let _ = fs::remove_dir_all(&dir);
        }
        Ok(json!({ "ok": true, "accountId": account_id }))
    }

    pub fn account_snapshot(&self, account_id: &str) -> Result<Value, KuraError> {
        let map = self.accounts.read().unwrap();
        let entry = map
            .get(account_id)
            .ok_or_else(|| KuraError::Config(format!("账号不存在：{account_id}")))?;
        let mut snap = entry.service.snapshot();
        if let Some(obj) = snap.as_object_mut() {
            obj.insert("account".into(), serde_json::to_value(&entry.meta).unwrap_or(Value::Null));
            obj.insert("overrides".into(), entry.overrides.clone());
            obj.insert(
                "overrideKeys".into(),
                json!(collect_override_keys(&entry.overrides)),
            );
        }
        Ok(snap)
    }

    pub async fn account_save_config(&self, params: Value) -> Result<Value, KuraError> {
        let id = get_account_id(&params)?;
        let (service, meta, mut overrides) = {
            let map = self.accounts.read().unwrap();
            let entry = map
                .get(&id)
                .ok_or_else(|| KuraError::Config(format!("账号不存在：{id}")))?;
            (
                entry.service.clone(),
                entry.meta.clone(),
                entry.overrides.clone(),
            )
        };
        if service.is_scheduled() {
            return Err(KuraError::Config(
                "请先停止该账号的定时挂机，再修改配置".into(),
            ));
        }
        if service.is_busy() {
            return Err(KuraError::Config(
                "请先停止该账号的当前任务，再修改配置".into(),
            ));
        }

        let preset = self.global_preset();
        if let Some(patch) = params.get("overrides") {
            if !patch.is_object() {
                return Err(KuraError::Config("overrides 必须是 JSON 对象".into()));
            }
            if patch
                .pointer("/schedule/batches")
                .and_then(Value::as_array)
                .is_some_and(|rows| {
                    rows.iter().any(|b| {
                        b["platform"] != meta.platform.as_str()
                            || !meta.platform.supports_schedule()
                    })
                })
            {
                return Err(KuraError::Config("排程只支持当前账号所属的平台".into()));
            }
            overrides = deep_merge_json(&overrides, patch);
        } else if let Some(full) = params.get("fullConfig").or_else(|| params.get("config")) {
            let base = serde_json::to_value(&preset).unwrap_or(json!({}));
            overrides = diff_json_overrides(&base, full);
        }
        if let Some(reset_keys) = params.get("resetKeys").and_then(Value::as_array) {
            let paths: Vec<String> = reset_keys
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
            remove_json_paths(&mut overrides, &paths);
        }
        // Account platform is owned by AccountMeta, never overridden inside overrides.json.
        if let Some(obj) = overrides.as_object_mut() {
            obj.remove("platform");
            obj.remove("state_dir");
        }

        let dir = self.account_dir(&id);
        let prev_transport = service.config().auto_reply.liepin_transport;
        let effective = materialize_config(&preset, &overrides, meta.platform, &dir)?;
        if params.get("validateOnly").and_then(Value::as_bool) == Some(true) {
            return Ok(json!({"valid":true}));
        }
        let saved = service.apply_materialized_config(effective, true)?;
        if saved.platform == Platform::Liepin && saved.auto_reply.liepin_transport != prev_transport
        {
            service.reset_reply_transport();
        }
        write_overrides(&dir.join(ACCOUNT_OVERRIDES_FILE), &overrides)?;
        if let Some(entry) = self.accounts.write().unwrap().get_mut(&id) {
            entry.overrides = overrides.clone();
        }

        Ok(json!({
            "effectiveConfig": saved,
            "overrides": overrides,
            "overrideKeys": collect_override_keys(&overrides),
        }))
    }

    // A running batch and its enabled schedule consume one slot together.
    fn occupied_slots(&self) -> usize {
        self.accounts
            .read()
            .unwrap()
            .values()
            .filter(|entry| entry.service.is_busy() || entry.service.is_scheduled())
            .count()
    }

    pub async fn account_schedule_action(&self, params: Value) -> Result<Value, KuraError> {
        let id = get_account_id(&params)?;
        let action = params.get("action").and_then(Value::as_str).unwrap_or("");
        if action == "save" {
            let batches = params
                .get("batches")
                .ok_or_else(|| KuraError::Config("请提供时间段".into()))?;
            return self
                .account_save_config(json!({
                    "accountId":id, "overrides":{"schedule":{"batches":batches}}
                }))
                .await;
        }
        let _gate = self.start_gate.lock().await;
        let service = self.account_service(&id)?;
        if matches!(action, "check" | "enable" | "resume") {
            if !self
                .accounts
                .read()
                .unwrap()
                .get(&id)
                .is_some_and(|e| e.meta.login_state == LoginState::Authenticated)
            {
                return Err(KuraError::NeedsAttention(
                    "请先在此账号检测登录状态，确认已登录后开启排程".into(),
                ));
            }
            if action != "resume" && !service.is_scheduled() {
                if service.is_busy() || service.is_monitor_enabled() {
                    return Err(KuraError::Config("请先停止该账号的任务和自动回复".into()));
                }
                let cap = self.registry.read().unwrap().max_concurrent_runs;
                if self.occupied_slots() >= cap {
                    return Err(KuraError::Config(format!(
                        "已达到并发上限（含已开启的排程，共 {cap} 个账号）"
                    )));
                }
            }
        }
        service.schedule_action(params).await
    }

    pub async fn account_start(&self, params: Value) -> Result<Value, KuraError> {
        // Reserve capacity and register the task together, even for mixed single/batch starts.
        let _gate = self.start_gate.lock().await;
        let id = get_account_id(&params)?;
        let svc = self.account_service(&id)?;
        let mode = params.get("mode").and_then(Value::as_str).unwrap_or("");
        let login_state = self
            .accounts
            .read()
            .unwrap()
            .get(&id)
            .map(|entry| entry.meta.login_state);
        if login_state == Some(LoginState::Restricted) {
            return Err(KuraError::NeedsAttention(
                "平台限制访问，已停止。请按网站提示处理，恢复后再检测状态".into(),
            ));
        }
        if matches!(mode, "preview" | "send") && login_state == Some(LoginState::Verification) {
            return Err(KuraError::NeedsAttention(
                "该平台要求验证，请先在账号视口中处理".into(),
            ));
        }
        if matches!(mode, "preview" | "send") && !svc.is_busy() {
            let cap = self.registry.read().unwrap().max_concurrent_runs;
            if self.occupied_slots() >= cap {
                return Err(KuraError::Config(format!(
                    "已达到同时运行上限（{cap} 个账号），请先停止或等待其他账号结束"
                )));
            }
        }
        svc.start_task(params).await
    }

    pub async fn account_control(&self, params: Value) -> Result<Value, KuraError> {
        let id = get_account_id(&params)?;
        let svc = self.account_service(&id)?;
        let action = params.get("action").and_then(Value::as_str).unwrap_or("");
        if action == "stop" {
            self.llm.cancel_account(&id);
        }
        svc.control_task(params).await
    }

    /// Concurrently execute `start` / `pause` / `resume` / `stop` across multiple accounts.
    pub async fn batch_control(&self, params: Value) -> Result<Vec<BatchAccountResult>, KuraError> {
        let raw_ids = params
            .get("accountIds")
            .or_else(|| params.get("account_ids"))
            .and_then(Value::as_array)
            .ok_or_else(|| KuraError::Config("缺少 accountIds 列表".into()))?;
        let action = params
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !matches!(action.as_str(), "start" | "pause" | "resume" | "stop") {
            return Err(KuraError::Config("无效的批量操作".into()));
        }
        let mode = params
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("preview")
            .to_string();
        let cap = self.registry.read().unwrap().max_concurrent_runs;
        let mut remaining_slots = cap.saturating_sub(self.occupied_slots());

        if action == "start"
            && [
                "approvedJobs",
                "allowedJobIds",
                "approved_jobs",
                "allowed_job_ids",
            ]
            .iter()
            .any(|key| params.get(*key).is_some())
        {
            return Err(KuraError::Config(
                "限定职位只能按账号启动，未开始批量投递".into(),
            ));
        }
        let mut seen = std::collections::HashSet::new();
        let mut set = JoinSet::new();
        let mut immediate: Vec<BatchAccountResult> = Vec::new();
        for item in raw_ids {
            let Some(id) = item.as_str().map(str::to_string) else {
                continue;
            };
            if !seen.insert(id.clone()) {
                continue;
            }
            if action == "start" {
                let already_busy = self
                    .account_service(&id)
                    .map(|s| s.is_busy())
                    .unwrap_or(false);
                if !already_busy {
                    if remaining_slots == 0 {
                        immediate.push(BatchAccountResult {
                            account_id: id,
                            ok: false,
                            run_id: None,
                            error: Some(format!("已达到同时运行上限（{cap} 个账号）")),
                        });
                        continue;
                    }
                    remaining_slots -= 1;
                }
            }
            let mgr = self.clone();
            let act = action.clone();
            let m = mode.clone();
            set.spawn(async move {
                let svc = match mgr.account_service(&id) {
                    Ok(s) => s,
                    Err(err) => {
                        return BatchAccountResult {
                            account_id: id,
                            ok: false,
                            run_id: None,
                            error: Some(clean_error_text(&err.to_string())),
                        };
                    }
                };
                match act.as_str() {
                    "start" => match mgr
                        .account_start(json!({ "mode": m, "accountId": id }))
                        .await
                    {
                        Ok(val) => BatchAccountResult {
                            account_id: id,
                            ok: true,
                            run_id: val.get("runId").and_then(Value::as_str).map(str::to_string),
                            error: None,
                        },
                        Err(err) => BatchAccountResult {
                            account_id: id,
                            ok: false,
                            run_id: None,
                            error: Some(clean_error_text(&err.to_string())),
                        },
                    },
                    other => {
                        if other == "stop" {
                            mgr.llm.cancel_account(&id);
                        }
                        match svc.control_task(json!({ "action": other })).await {
                            Ok(_) => BatchAccountResult {
                                account_id: id,
                                ok: true,
                                run_id: None,
                                error: None,
                            },
                            Err(err) => BatchAccountResult {
                                account_id: id,
                                ok: false,
                                run_id: None,
                                error: Some(clean_error_text(&err.to_string())),
                            },
                        }
                    }
                }
            });
        }

        while let Some(res) = set.join_next().await {
            if let Ok(item) = res {
                immediate.push(item);
            }
        }
        Ok(immediate)
    }

    pub fn global_preset_get(&self) -> Value {
        let cfg = self.global_preset();
        let resume = ResumeStore::load(&self.root_dir).snapshot();
        json!({ "config": cfg, "resume": resume })
    }

    fn prepare_preset(&self, preset_value: Value) -> Result<PreparedPreset, KuraError> {
        let mut cfg = parse_config_value(preset_value, true)?;
        cfg.browser.cdp_url = None;
        cfg.browser.headless = false;

        let targets: Vec<(String, Platform, Value, Arc<KuraService>)> = self
            .accounts
            .read()
            .unwrap()
            .values()
            .map(|e| (e.meta.id.clone(), e.meta.platform, e.overrides.clone(), e.service.clone()))
            .collect();

        // Validate every merged configuration before changing the global file.
        let mut prepared = Vec::with_capacity(targets.len());
        for (id, platform, overrides, svc) in targets {
            let effective = materialize_config(&cfg, &overrides, platform, &self.account_dir(&id))
                .map_err(|err| KuraError::Config(format!("账号 {id} 的独立配置与模板冲突：{err}")))?;
            prepared.push((id, svc, effective));
        }
        Ok(PreparedPreset { cfg, prepared })
    }

    /// Validate both the template and account overrides before saving a
    /// concurrently edited resume. This method performs no filesystem writes.
    pub fn validate_global_preset(&self, value: Value) -> Result<(), KuraError> {
        self.prepare_preset(value).map(|_| ())
    }

    /// Running accounts keep their in-memory config until their next task.
    pub fn global_preset_save(&self, preset_value: Value) -> Result<Value, KuraError> {
        let PreparedPreset { cfg, prepared } = self.prepare_preset(preset_value)?;
        write_preset(&self.preset_path, &cfg)?;
        *self.preset.write().unwrap() = cfg.clone();
        for (id, svc, effective) in prepared {
            let prev = svc.config().auto_reply.liepin_transport;
            let result = if svc.is_busy() || svc.is_scheduled() {
                svc.write_config_only(effective)
            } else {
                svc.apply_materialized_config(effective, true).inspect(|saved| {
                    if saved.platform == Platform::Liepin && saved.auto_reply.liepin_transport != prev {
                        svc.reset_reply_transport();
                    }
                })
            };
            result.map_err(|err| KuraError::Storage(format!("模板已保存，账号 {id} 同步失败：{err}")))?;
        }
        serde_json::to_value(cfg).map_err(|e| KuraError::Storage(e.to_string()))
    }

    pub fn global_settings_save(&self, params: Value) -> Result<AccountRegistry, KuraError> {
        let mut reg = self.registry.write().unwrap();
        if let Some(v) = params
            .get("maxConcurrentRuns")
            .or_else(|| params.get("max_concurrent_runs"))
            .and_then(Value::as_u64)
        {
            reg.max_concurrent_runs = v.clamp(1, 16) as usize;
        }
        if let Some(v) = params
            .get("softConcurrentWarning")
            .or_else(|| params.get("soft_concurrent_warning"))
            .and_then(Value::as_u64)
        {
            reg.soft_concurrent_warning = (v as usize).clamp(1, reg.max_concurrent_runs);
        }
        if let Some(v) = params
            .get("idleUnloadMinutes")
            .or_else(|| params.get("idle_unload_minutes"))
            .and_then(Value::as_u64)
        {
            reg.idle_unload_minutes = v.clamp(1, 240);
        }
        if let Some(v) = params
            .get("llmMaxConcurrency")
            .or_else(|| params.get("llm_max_concurrency"))
            .and_then(Value::as_u64)
        {
            let clamped = v.clamp(1, 16) as usize;
            reg.llm_max_concurrency = clamped;
            self.llm.set_max_concurrency(clamped);
        }
        write_registry(&self.registry_path, &reg)?;
        Ok(reg.clone())
    }

    pub async fn global_resume_action(&self, params: Value) -> Result<Value, KuraError> {
        let action = params
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("status");
        if action == "cancelAnalysis" {
            return Ok(json!({"cancelled":self.global_analysis.cancel()}));
        }
        if action != "status" && self.global_analysis.running() {
            return Err(KuraError::Config(
                "请等待简历分析完成，或先取消这次分析".into(),
            ));
        }
        let mut store = ResumeStore::load(&self.root_dir);
        match action {
            "status" => serde_json::to_value(store.snapshot())
                .map_err(|e| KuraError::Storage(e.to_string())),
            "import" => {
                let path = params
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| KuraError::Config("请选择简历文件".into()))?;
                let snap = store
                    .import_file(Path::new(path))
                    .map_err(|e| KuraError::Config(e.to_string()))?;
                serde_json::to_value(snap).map_err(|e| KuraError::Storage(e.to_string()))
            }
            "importBytes" => {
                let name = params
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| KuraError::Config("缺少简历文件名".into()))?;
                let raw_b64 = params
                    .get("dataBase64")
                    .and_then(Value::as_str)
                    .ok_or_else(|| KuraError::Config("缺少简历文件内容".into()))?;
                let bytes = kura_ai::decode_base64_strict(raw_b64)
                    .map_err(|e| KuraError::Config(e.to_string()))?;
                let snap = store
                    .import_bytes(name, &bytes)
                    .map_err(|e| KuraError::Config(e.to_string()))?;
                serde_json::to_value(snap).map_err(|e| KuraError::Storage(e.to_string()))
            }
            "saveAll" => {
                let text = params.get("text").and_then(Value::as_str);
                let profile = match params.get("profile") {
                    Some(v) if !v.is_null() => Some(
                        serde_json::from_value::<AiResumeProfile>(v.clone())
                            .map_err(|e| KuraError::Config(format!("简历特点格式无效: {e}")))?,
                    ),
                    _ => None,
                };
                if let Some(rev) = params.get("revision").and_then(Value::as_str) {
                    store.check_revision(rev).map_err(|e| KuraError::Config(e.to_string()))?;
                }
                let snap = store
                    .save_all(text, profile)
                    .map_err(|e| KuraError::Config(e.to_string()))?;
                serde_json::to_value(snap).map_err(|e| KuraError::Storage(e.to_string()))
            }
            "saveText" => {
                let text = params.get("text").and_then(Value::as_str).unwrap_or("");
                let snap = store
                    .save_text(text)
                    .map_err(|e| KuraError::Config(e.to_string()))?;
                serde_json::to_value(snap).map_err(|e| KuraError::Storage(e.to_string()))
            }
            "saveProfile" => {
                let rev = params.get("revision").and_then(Value::as_str).unwrap_or("");
                let profile_val = params
                    .get("profile")
                    .cloned()
                    .ok_or_else(|| KuraError::Config("缺少 profile".into()))?;
                let profile: AiResumeProfile = serde_json::from_value(profile_val)
                    .map_err(|e| KuraError::Config(format!("简历特点格式无效: {e}")))?;
                let snap = store
                    .save_profile(profile, rev)
                    .map_err(|e| KuraError::Config(e.to_string()))?;
                serde_json::to_value(snap).map_err(|e| KuraError::Storage(e.to_string()))
            }
            "clear" => {
                if let Some(rev) = params.get("revision").and_then(Value::as_str) {
                    store
                        .check_revision(rev)
                        .map_err(|e| KuraError::Config(e.to_string()))?;
                }
                serde_json::to_value(store.clear()).map_err(|e| KuraError::Storage(e.to_string()))
            }
            "analyze" => {
                let (text, revision) = {
                    let doc = store
                        .document
                        .as_ref()
                        .ok_or_else(|| KuraError::Config("请先导入或粘贴简历正文".into()))?;
                    (doc.text.clone(), doc.revision())
                };
                if let Some(expected) = params.get("revision").and_then(Value::as_str) {
                    if expected != revision {
                        return Err(KuraError::Config("简历已变化，请刷新后再操作".into()));
                    }
                }
                let llm_cfg = self.global_preset().llm;
                let lease = self.global_analysis.begin()?;
                let ai_profile = lease.analyze(&self.llm, &llm_cfg, &text).await?;
                // The request may outlive a replacement or removal in the UI.
                let mut store = ResumeStore::load(&self.root_dir);
                let snap = store
                    .apply_analysis(ai_profile, &llm_cfg.model, &revision)
                    .map_err(|e| KuraError::Config(e.to_string()))?;
                serde_json::to_value(snap).map_err(|e| KuraError::Storage(e.to_string()))
            }
            _ => Err(KuraError::Config("无效的简历操作".into())),
        }
    }

    pub async fn llm_action(&self, params: Value) -> Result<Value, KuraError> {
        handle_llm_action(
            &self.keys,
            &self.llm,
            params,
            || self.global_preset(),
            |full| {
                let _ = self.global_preset_save(full)?;
                Ok(self.global_preset())
            },
        )
        .await
    }

    /// Shared by history and CSV. Filter before pagination, including account
    /// aliases and the message body, so both views refer to the same records.
    fn delivery_rows(&self, params: &Value) -> Result<Vec<Map<String, Value>>, KuraError> {
        let account = params.get("accountId").or_else(|| params.get("account_id"))
            .and_then(Value::as_str).filter(|v| !v.is_empty());
        let platform = params["platform"].as_str().filter(|v| !v.is_empty());
        let query = params["query"].as_str().map(|v| v.trim().to_lowercase())
            .filter(|v| !v.is_empty());
        let targets: Vec<_> = self.accounts.read().unwrap().values()
            .filter(|e| account.is_none_or(|a| e.meta.id == a))
            .filter(|e| platform.is_none_or(|p| e.meta.platform.as_str() == p))
            .map(|e| (e.meta.clone(), e.service.clone()))
            .collect();
        let per_account: Result<Vec<_>, KuraError> = targets.par_iter()
            .map(|(meta, svc)| {
                svc.store().history(None, i64::MAX as usize)?.into_iter()
                    .filter(|r| query.as_ref().is_none_or(|q| {
                        [&r.title, &r.company, &r.note, &r.job_id, &r.message, &meta.alias]
                            .iter().any(|v| v.to_lowercase().contains(q))
                    }))
                    .map(|r| {
                        let Value::Object(mut row) = serde_json::to_value(r)
                            .map_err(|e| KuraError::Storage(e.to_string()))? else {
                            return Err(KuraError::Storage("投递记录格式无效".into()));
                        };
                        row.insert("account_id".into(), json!(meta.id));
                        row.insert("account_alias".into(), json!(meta.alias));
                        row.insert("account_platform".into(), json!(meta.platform));
                        Ok(row)
                    })
                    .collect::<Result<Vec<_>, KuraError>>()
            }).collect();
        let mut rows: Vec<_> = per_account?.into_iter().flatten().collect();
        rows.sort_by(|a,b| b["updated_at"].as_str().cmp(&a["updated_at"].as_str())
            .then_with(|| a["account_id"].as_str().cmp(&b["account_id"].as_str()))
            .then_with(|| a["job_id"].as_str().cmp(&b["job_id"].as_str())));
        Ok(rows)
    }

    pub fn all_deliveries(&self, params: Value) -> Result<Value, KuraError> {
        let mut rows = self.delivery_rows(&params)?;
        let mut counts = HashMap::<String,usize>::new();
        for row in &rows {
            *counts.entry(row["status"].as_str().unwrap_or_default().to_owned()).or_default() += 1;
        }
        let scoped_total = rows.len();
        if let Some(status) = params["status"].as_str().filter(|s| !s.is_empty()) {
            rows.retain(|row| row["status"] == status);
        }
        let total = rows.len();
        let offset = (params["offset"].as_u64().unwrap_or(0) as usize).min(total);
        let limit = params["limit"].as_u64().unwrap_or(200).clamp(1, 2000) as usize;
        let items: Vec<_> = rows.into_iter().skip(offset).take(limit).collect();
        let end = offset + items.len();
        Ok(json!({
            "items": items,
            "total": total,
            "scopedTotal": scoped_total,
            "counts": counts,
            "nextOffset": (end < total).then_some(end),
        }))
    }

    pub fn export_deliveries_csv(&self, params: &Value, target: &Path) -> Result<usize, KuraError> {
        use kura_storage::{export::export_rows_with_headers, store::HISTORY_CSV_HEADERS};
        if !target.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("csv")) {
            return Err(KuraError::Config("请选择 .csv 文件".into()));
        }
        let rows = self.delivery_rows(params)?;
        let status = params["status"].as_str().filter(|s| !s.is_empty());
        let filtered: Vec<_> = rows.iter()
            .filter(|row| status.is_none_or(|s| row["status"] == s)).collect();
        let mut headers = vec!["account_id", "account_alias"];
        headers.extend_from_slice(HISTORY_CSV_HEADERS);
        // The save dialog confirms replacement. A failed write must not destroy an existing file.
        let temp = target.with_file_name(format!(".history-{}.csv", Uuid::new_v4().simple()));
        let result = export_rows_with_headers(&temp, &headers, &filtered)
            .map_err(|e| KuraError::Storage(e.to_string()))
            .and_then(|count| {
                fs::rename(&temp, target)?;
                Ok(count)
            });
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }

    pub fn all_replies(&self, params: Value) -> Result<Value, KuraError> {
        let acct_filter = params
            .get("accountId")
            .or_else(|| params.get("account_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let plat_filter = params
            .get("platform")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        let limit = params
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(200)
            .clamp(1, 1000) as usize;

        let targets: Vec<(AccountMeta, Arc<KuraService>)> = self
            .accounts
            .read()
            .unwrap()
            .values()
            .filter(|e| acct_filter.is_none_or(|a| e.meta.id == a))
            .filter(|e| plat_filter.is_none_or(|p| e.meta.platform.as_str() == p))
            .map(|e| (e.meta.clone(), e.service.clone()))
            .collect();

        let mut items: Vec<(String, Value)> = Vec::new();
        let mut contacts: Vec<(String, Value)> = Vec::new();
        let mut events: Vec<(String, Value)> = Vec::new();

        for (meta, svc) in targets {
            let p = meta.platform.as_str();
            for mut row in svc.store().reply_history(500, Some(p)).unwrap_or_default() {
                let ts = row
                    .get("updated_at")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if let Some(obj) = row.as_object_mut() {
                    obj.insert("account_id".into(), json!(meta.id));
                    obj.insert("account_alias".into(), json!(meta.alias));
                    obj.insert("platform".into(), json!(p));
                }
                items.push((ts, row));
            }
            for mut c in svc.store().reply_contacts(Some(p)).unwrap_or_default() {
                let ts = c
                    .get("updated_at")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if let Some(obj) = c.as_object_mut() {
                    obj.insert("account_id".into(), json!(meta.id));
                    obj.insert("account_alias".into(), json!(meta.alias));
                    obj.insert("platform".into(), json!(p));
                }
                contacts.push((ts, c));
            }
            for mut ev in svc.store().reply_events(100, Some(p)).unwrap_or_default() {
                let ts = ev
                    .get("time")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if let Some(obj) = ev.as_object_mut() {
                    obj.insert("account_id".into(), json!(meta.id));
                    obj.insert("account_alias".into(), json!(meta.alias));
                    obj.insert("platform".into(), json!(p));
                }
                events.push((ts, ev));
            }
        }

        items.sort_by(|a, b| b.0.cmp(&a.0));
        contacts.sort_by(|a, b| b.0.cmp(&a.0));
        events.sort_by(|a, b| b.0.cmp(&a.0));
        let total = items.len();
        let paged: Vec<Value> = items
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(_, v)| v)
            .collect();
        let next_offset = if offset + paged.len() < total {
            Some(offset + paged.len())
        } else {
            None
        };
        Ok(json!({
            "items": paged,
            "contacts": contacts.into_iter().take(limit).map(|(_, v)| v).collect::<Vec<_>>(),
            "events": events.into_iter().take(limit).map(|(_, v)| v).collect::<Vec<_>>(),
            "total": total,
            "nextOffset": next_offset,
        }))
    }

    pub fn all_logs(&self, params: Value) -> Result<Value, KuraError> {
        let acct_filter = params
            .get("accountId")
            .or_else(|| params.get("account_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let level_filter = params
            .get("level")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let after_ts = params
            .get("afterTs")
            .or_else(|| params.get("after_ts"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let limit = params
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(300)
            .clamp(1, 2000) as usize;

        let targets: Vec<(AccountMeta, Arc<KuraService>)> = self
            .accounts
            .read()
            .unwrap()
            .values()
            .filter(|e| acct_filter.is_none_or(|a| e.meta.id == a))
            .map(|e| (e.meta.clone(), e.service.clone()))
            .collect();

        let mut rows: Vec<(String, Value)> = Vec::new();
        for (meta, svc) in targets {
            let query = params
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let term = if meta.alias.to_lowercase().contains(&query.to_lowercase()) {
                ""
            } else {
                query
            };
            for ev in svc
                .store()
                .filtered_events(level_filter, after_ts, term, limit)?
            {
                let ts = ev.time.clone();
                let v = json!({
                    "id": ev.id,
                    "time": ev.time,
                    "run_id": ev.run_id,
                    "level": ev.level,
                    "kind": ev.kind,
                    "job_id": ev.job_id,
                    "message": ev.message,
                    "account_id": meta.id,
                    "account_alias": meta.alias,
                    "platform": meta.platform.as_str(),
                });
                rows.push((ts, v));
            }
        }
        rows.sort_by(|a, b| b.0.cmp(&a.0));
        let total = rows.len();
        let items: Vec<Value> = rows.into_iter().take(limit).map(|(_, v)| v).collect();
        Ok(json!({ "items": items, "total": total }))
    }

    /// Concurrently shut down every account service, cancel event forwarders,
    /// and guarantee the shared `RefCountedPowerBlocker` drops back to zero.
    pub async fn shutdown(&self) {
        let entries: Vec<AccountEntry> = self
            .accounts
            .write()
            .unwrap()
            .drain()
            .map(|(_, e)| e)
            .collect();
        let mut set = JoinSet::new();
        for entry in entries {
            let llm = self.llm.clone();
            let id = entry.meta.id;
            if let Some(forwarder) = entry.forwarder.as_ref() {
                forwarder.abort();
            }
            set.spawn(async move {
                llm.cancel_account(&id);
                entry.service.shutdown().await;
            });
        }
        let _ = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while set.join_next().await.is_some() {}
        })
        .await;
    }
}

fn spawn_event_forwarder(
    handle: &tokio::runtime::Handle,
    acct_id: String,
    mut rx: broadcast::Receiver<kura_types::TaskEvent>,
    tx: broadcast::Sender<AccountEvent>,
) -> JoinHandle<()> {
    handle.spawn(async move {
        loop {
            match rx.recv().await {
                Ok(event) => {
                    let _ = tx.send(AccountEvent {
                        account_id: acct_id.clone(),
                        event,
                    });
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    })
}

fn get_account_id(params: &Value) -> Result<String, KuraError> {
    params
        .get("accountId")
        .or_else(|| params.get("account_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string())
        .ok_or_else(|| KuraError::Config("缺少 accountId".into()))
}

/// Compute sparse nested JSON diff relative to `base` (arrays/scalars compared whole).
fn diff_json_overrides(base: &Value, target: &Value) -> Value {
    match (base, target) {
        (Value::Object(b_map), Value::Object(t_map)) => {
            let mut diff = Map::new();
            for (k, tv) in t_map {
                match b_map.get(k) {
                    Some(bv) if bv == tv => {}
                    Some(bv) if bv.is_object() && tv.is_object() => {
                        let sub = diff_json_overrides(bv, tv);
                        if sub.as_object().is_some_and(|m| !m.is_empty()) {
                            diff.insert(k.clone(), sub);
                        }
                    }
                    _ => {
                        diff.insert(k.clone(), tv.clone());
                    }
                }
            }
            Value::Object(diff)
        }
        _ => target.clone(),
    }
}
