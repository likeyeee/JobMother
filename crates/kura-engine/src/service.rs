//! Unified in-process `KuraService` facade shared by `kura-desktop` (Tauri IPC) and `kura-cli`.
//!
//! Eliminates Python subprocesses and stdio NDJSON framing; emits live `TaskEvent`
//! updates over a Tokio broadcast channel.

use crate::approved_jobs::{prepare_approved_jobs, validate_allowed_job_ids};
use crate::auto_reply::AutoReplyWorkflow;
use crate::control::Controller;
use crate::event_hub::EventHub;
use crate::power::RefCountedPowerBlocker;
use crate::replies::{reply_unsupported, ReplyWorkflow};
use crate::runner::{run_task, RunOptions};
use crate::scheduler::{validate_schedule_config, DeliveryScheduler, RunSummary};
use crate::store_adapter::StorageBackend;
use chrono::{Duration as ChronoDuration, Local};
use kura_ai::llm::{from_types_profile, KeyStore, OpenAiCompatClient};
use kura_ai::resume::{ResumeProfile as AiResumeProfile, ResumeStore};
use kura_ai::review::validate_targets;
use kura_storage::export::{export_rows_with_headers, RowFilter};
use kura_storage::lock::{is_active, task_lock};
use kura_storage::store::JOBS_CSV_HEADERS;
use kura_storage::{ensure_private_dir, set_private_file_permissions, Store};
use kura_types::error::clean_error_text;
use kura_types::{
    dump_config, load_config, parse_config_value, validate_platform, BrowserDriver, Config,
    KuraError, LlmConfig, LlmProvider, Platform, PlatformAdapter, RunMode, TaskEvent,
};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Factory returning the platform adapter implementation for a given `Platform`.
pub type AdapterFactory = Arc<dyn Fn(Platform) -> Option<Arc<dyn PlatformAdapter>> + Send + Sync>;
type DriverPair = (Arc<dyn BrowserDriver>, Arc<dyn PlatformAdapter>);

/// One cancellable analysis per resume. The caller holds the lease until the
/// revision check and save finish. A failed request cannot keep the UI locked.
#[derive(Clone, Default)]
pub(crate) struct AnalysisSlot(Arc<Mutex<Option<CancellationToken>>>);

pub(crate) struct AnalysisLease {
    owner: AnalysisSlot,
    cancel: CancellationToken,
}

impl AnalysisSlot {
    pub(crate) fn begin(&self) -> Result<AnalysisLease, KuraError> {
        let mut active = self.0.lock().unwrap();
        if active.is_some() {
            return Err(KuraError::Config(
                "该简历正在分析，请等待完成或取消本次分析".into(),
            ));
        }
        let cancel = CancellationToken::new();
        *active = Some(cancel.clone());
        Ok(AnalysisLease {
            owner: self.clone(),
            cancel,
        })
    }

    pub(crate) fn cancel(&self) -> bool {
        if let Some(token) = self.0.lock().unwrap().as_ref() {
            token.cancel();
            true
        } else {
            false
        }
    }

    pub(crate) fn running(&self) -> bool {
        self.0.lock().unwrap().is_some()
    }
}

impl Drop for AnalysisLease {
    fn drop(&mut self) {
        self.owner.0.lock().unwrap().take();
    }
}

impl AnalysisLease {
    pub(crate) async fn analyze(
        &self,
        llm: &dyn LlmProvider,
        cfg: &LlmConfig,
        text: &str,
    ) -> Result<AiResumeProfile, KuraError> {
        let id = Uuid::new_v4().simple().to_string();
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => {
                llm.cancel(&id);
                Err(KuraError::StopRequested("已取消简历分析，未写入新画像".into()))
            }
            result = llm.analyze_resume(cfg, text, &id) => from_types_profile(&result?),
        }
    }
}

struct ActiveTask {
    run_id: String,
    cancel: CancellationToken,
    handle: JoinHandle<()>,
}

/// Core in-process service orchestrating storage, AI, browser automation, replies, and scheduling.
#[derive(Clone)]
pub struct KuraService {
    directory: PathBuf,
    config_path: PathBuf,
    config: Arc<Mutex<Config>>,
    pending_config: Arc<Mutex<Option<Config>>>,
    store: Arc<Store>,
    events: EventHub,
    keys: KeyStore,
    llm: Arc<dyn LlmProvider>,
    browser: Option<Arc<dyn BrowserDriver>>,
    adapters: Option<AdapterFactory>,
    resume: Arc<Mutex<ResumeStore>>,
    analysis: AnalysisSlot,
    fallback_resume_dir: Option<PathBuf>,
    replies: ReplyWorkflow,
    auto_replies: AutoReplyWorkflow,
    scheduler: DeliveryScheduler,
    active_task: Arc<Mutex<Option<ActiveTask>>>,
    monitor_enabled: Arc<Mutex<bool>>,
    monitor_task: Arc<Mutex<Option<JoinHandle<()>>>>,
    app_version: String,
}

impl KuraService {
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        data_dir: impl Into<PathBuf>,
        config_path: impl Into<PathBuf>,
        browser: Option<Arc<dyn BrowserDriver>>,
        adapters: Option<AdapterFactory>,
        llm_override: Option<Arc<dyn LlmProvider>>,
    ) -> Result<Self, KuraError> {
        let dir = data_dir.into();
        let keys = KeyStore::new(&dir);
        let llm: Arc<dyn LlmProvider> = match llm_override {
            Some(provider) => provider,
            None => Arc::new(OpenAiCompatClient::new(keys.clone())?),
        };
        Self::open_with_shared(
            dir,
            config_path,
            browser,
            adapters,
            keys,
            llm,
            RefCountedPowerBlocker::new(),
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_with_shared(
        data_dir: impl Into<PathBuf>,
        config_path: impl Into<PathBuf>,
        browser: Option<Arc<dyn BrowserDriver>>,
        adapters: Option<AdapterFactory>,
        keys: KeyStore,
        llm: Arc<dyn LlmProvider>,
        power: RefCountedPowerBlocker,
        fallback_resume_dir: Option<PathBuf>,
    ) -> Result<Self, KuraError> {
        let directory = data_dir.into();
        let config_path = config_path.into();
        ensure_private_dir(&directory).map_err(|e| KuraError::Storage(e.to_string()))?;

        let store = Arc::new(Store::open(&directory)?);
        if !is_active(&directory) {
            if let Ok(_lock) = task_lock(&directory) {
                let _ = store.recover();
            }
        }

        let mut cfg = if config_path.exists() {
            load_config(&config_path, true)?
        } else {
            Config::default()
        };
        cfg.state_dir = directory.to_string_lossy().to_string();
        cfg.browser.cdp_url = None;
        cfg.browser.headless = false;
        if !config_path.exists() {
            Self::write_config_atomic(&config_path, &cfg)?;
        }

        let events = EventHub::default();
        let backend = Arc::new(StorageBackend::new(store.clone()));
        let resume = Arc::new(Mutex::new(ResumeStore::load(&directory)));
        let replies = ReplyWorkflow::new(backend.clone(), llm.clone(), events.clone());
        let auto_replies = AutoReplyWorkflow::new(backend.clone(), llm.clone(), events.clone());

        let active_task: Arc<Mutex<Option<ActiveTask>>> = Arc::new(Mutex::new(None));
        let monitor_enabled = Arc::new(Mutex::new(false));
        let app_version = env!("CARGO_PKG_VERSION").to_string();

        // Scheduler callbacks wired to self-contained Arcs so it can launch tasks cleanly.
        let busy_check = {
            let dir = directory.clone();
            let mon = monitor_enabled.clone();
            let act = active_task.clone();
            Arc::new(move || {
                *mon.lock().unwrap()
                    || is_active(&dir)
                    || act
                        .lock()
                        .unwrap()
                        .as_ref()
                        .is_some_and(|t| !t.handle.is_finished())
            })
        };

        let launcher: crate::scheduler::BatchLauncher = {
            let dir = directory.clone();
            let st = store.clone();
            let ev = events.clone();
            let br = browser.clone();
            let ad = adapters.clone();
            let l = llm.clone();
            let res = resume.clone();
            let fb_res = fallback_resume_dir.clone();
            let ver = app_version.clone();
            Arc::new(move |batch_cfg: Config, run_id: String, deadline: f64, guard| {
                let dir = dir.clone();
                let st = st.clone();
                let ev = ev.clone();
                let br = br.clone();
                let ad = ad.clone();
                let l = l.clone();
                let res = res.clone();
                let fb_res = fb_res.clone();
                let ver = ver.clone();
                Box::pin(async move {
                    let (Some(browser), Some(factory)) = (br, ad) else {
                        return Err(KuraError::Config("未挂载浏览器驱动，无法执行定时批次".into()));
                    };
                    let adapter = factory(batch_cfg.platform)
                        .ok_or_else(|| KuraError::Config("当前平台适配器未注册".into()))?;
                    let resume_doc = load_effective_resume_doc(&res, fb_res.as_deref());
                    let opts = RunOptions {
                        mode: RunMode::Send,
                        run_id: Some(run_id.clone()),
                        deadline: Some(deadline),
                        control_guard: Some(guard),
                        resume: resume_doc,
                        app_version: ver,
                        cancel: CancellationToken::new(),
                        ..Default::default()
                    };
                    let record =
                        run_task(batch_cfg, &dir, st, browser, adapter, Some(l), ev, opts).await?;
                    Ok(RunSummary {
                        run_id: record.run_id,
                        status: record.status,
                        attempts: record.attempts.max(0) as u64,
                        sent: record.sent.max(0) as u64,
                        note: record.note,
                    })
                })
            })
        };

        let scheduler = DeliveryScheduler::new_with_power(
            backend,
            launcher,
            busy_check,
            events.clone(),
            None,
            power.lease(),
        );

        Ok(Self {
            directory,
            config_path,
            config: Arc::new(Mutex::new(cfg)),
            pending_config: Default::default(),
            store,
            events,
            keys,
            llm,
            browser,
            adapters,
            resume,
            analysis: AnalysisSlot::default(),
            fallback_resume_dir,
            replies,
            auto_replies,
            scheduler,
            active_task,
            monitor_enabled,
            monitor_task: Arc::new(Mutex::new(None)),
            app_version,
        })
    }

    /// Lightweight headless constructor for CLI inspection/config/export commands.
    pub fn open_headless(
        data_dir: impl Into<PathBuf>,
        config_path: impl Into<PathBuf>,
    ) -> Result<Self, KuraError> {
        Self::open(data_dir, config_path, None, None, None)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<TaskEvent> {
        self.events.subscribe()
    }

    pub fn event_hub(&self) -> &EventHub {
        &self.events
    }

    pub fn data_dir(&self) -> &Path {
        &self.directory
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    pub fn config(&self) -> Config {
        let mut pending = self.pending_config.lock().unwrap();
        if pending.is_some() && !self.is_busy() && !self.is_scheduled() {
            if let Some(next) = pending.take() {
                let mut config = self.config.lock().unwrap();
                if next.auto_reply.liepin_transport != config.auto_reply.liepin_transport {
                    self.reset_reply_transport();
                }
                *config = next;
            }
        }
        self.config.lock().unwrap().clone()
    }

    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    pub fn llm(&self) -> &Arc<dyn LlmProvider> {
        &self.llm
    }

    pub fn is_busy(&self) -> bool {
        let task_running = self
            .active_task
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|t| !t.handle.is_finished());
        is_active(&self.directory) || task_running
    }

    pub fn is_scheduled(&self) -> bool {
        self.scheduler.is_enabled()
    }

    pub fn is_monitor_enabled(&self) -> bool {
        *self.monitor_enabled.lock().unwrap()
    }

    pub fn is_any_active(&self) -> bool {
        self.is_busy() || self.is_scheduled() || self.is_monitor_enabled()
    }

    pub fn keys(&self) -> &KeyStore {
        &self.keys
    }

    pub fn effective_resume_document(&self) -> Option<kura_ai::resume::ResumeDocument> {
        load_effective_resume_doc(&self.resume, self.fallback_resume_dir.as_deref())
    }

    /// Persist and hot-reload an updated effective config into this service (used by `AccountManager`).
    pub fn apply_materialized_config(
        &self,
        mut cfg: Config,
        emit_event: bool,
    ) -> Result<Config, KuraError> {
        cfg.state_dir = self.directory.to_string_lossy().to_string();
        cfg.browser.cdp_url = None;
        cfg.browser.headless = false;
        cfg.validate()?;
        Self::write_config_atomic(&self.config_path, &cfg)?;
        *self.pending_config.lock().unwrap() = None;
        *self.config.lock().unwrap() = cfg.clone();
        if emit_event {
            self.events.config_saved(cfg.platform);
        }
        Ok(cfg)
    }

    /// Keep the active task's copy intact and promote this preset once the account is idle.
    pub fn write_config_only(&self, mut cfg: Config) -> Result<Config, KuraError> {
        cfg.state_dir = self.directory.to_string_lossy().to_string();
        cfg.browser.cdp_url = None;
        cfg.browser.headless = false;
        cfg.validate()?;
        Self::write_config_atomic(&self.config_path, &cfg)?;
        *self.pending_config.lock().unwrap() = Some(cfg.clone());
        Ok(cfg)
    }

    pub fn reset_reply_transport(&self) {
        self.replies.reset_for_transport_change();
    }

    pub fn schedule_status(&self) -> String {
        self.scheduler.card_state().2
    }

    pub(crate) fn schedule_card_state(&self) -> (bool, bool, String, String, Option<f64>) {
        self.scheduler.card_state()
    }

    pub fn auto_reply_status(&self) -> crate::auto_reply::AutoReplyState {
        self.auto_replies.state(self.config().platform)
    }

    pub fn stop_for_removal(&self) {
        self.analysis.cancel();
        self.scheduler.stop("账号已移除，停止定时挂机", false);
        self.stop_monitor();
        if let Some(active) = self.active_task.lock().unwrap().as_ref() {
            active.cancel.cancel();
        }
    }

    fn write_config_atomic(path: &Path, config: &Config) -> Result<(), KuraError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let tmp = path.with_extension(format!("{}.tmp", Uuid::new_v4().simple()));
        let text = dump_config(config)?;
        fs::write(&tmp, text.as_bytes())?;
        let _ = set_private_file_permissions(&tmp);
        fs::rename(&tmp, path)?;
        Ok(())
    }

    fn save_config_inner(&self, raw: Value, desktop_mode: bool) -> Result<Config, KuraError> {
        let mut parsed = parse_config_value(raw, desktop_mode)?;
        parsed.state_dir = self.directory.to_string_lossy().to_string();
        if desktop_mode {
            parsed.browser.cdp_url = None;
            parsed.browser.headless = false;
        }
        Self::write_config_atomic(&self.config_path, &parsed)?;
        *self.pending_config.lock().unwrap() = None;
        *self.config.lock().unwrap() = parsed.clone();
        self.events.config_saved(parsed.platform);
        Ok(parsed)
    }

    fn ensure_not_scheduled(&self) -> Result<(), KuraError> {
        if self.scheduler.is_enabled() {
            return Err(KuraError::Config(
                "请先停止定时挂机，再修改配置或执行其他任务".into(),
            ));
        }
        Ok(())
    }

    fn require_browser_adapter(&self, platform: Platform) -> Result<DriverPair, KuraError> {
        let browser = self
            .browser
            .clone()
            .ok_or_else(|| KuraError::Config("当前模式需要浏览器驱动".into()))?;
        let factory = self
            .adapters
            .clone()
            .ok_or_else(|| KuraError::Config("当前模式需要平台适配器".into()))?;
        let adapter = factory(platform)
            .ok_or_else(|| KuraError::Config(format!("未找到平台 {} 的适配器", platform.as_str())))?;
        Ok((browser, adapter))
    }

    pub fn snapshot(&self) -> Value {
        let cfg = self.config();
        let platform = cfg.platform;
        let run = self.store.latest_run().ok().flatten();
        let active = self.is_busy();
        let run_diag = run
            .as_ref()
            .and_then(|r| self.store.diagnostics_detail(&r.run_id).ok());
        let scan = self.store.current_scan(&cfg).ok().flatten();
        let reply_state = self.replies.state(platform);
        let auto_state = self.auto_replies.state(platform);
        let key_status = self.keys.status(cfg.llm.api_key_env.as_deref());
        let resume_snap = self.resume.lock().unwrap().snapshot();
        let (attempts, sent, scanned, matched, skipped, errors, mode, paused) = run
            .as_ref()
            .map(|r| {
                (
                    r.attempts,
                    r.sent,
                    r.scanned,
                    r.matched,
                    r.skipped,
                    r.errors,
                    r.mode.clone(),
                    r.status == "paused",
                )
            })
            .unwrap_or((0, 0, 0, 0, 0, 0, String::new(), false));

        let auto_reply_val = json!({
            "enabled": self.is_monitor_enabled(),
            "intervalSeconds": cfg.auto_reply.interval_seconds,
            "status": auto_state.status,
            "note": auto_state.note,
            "platform": auto_state.platform,
            "lastScanAt": auto_state.last_scan_at,
            "nextScanAt": auto_state.next_scan_at,
            "scanned": auto_state.scanned,
            "pending": auto_state.pending,
            "sent": auto_state.sent,
            "errors": auto_state.errors,
            "totalSent": auto_state.total_sent,
            "job": auto_state.job,
        });
        let llm_val = json!({
            "configured": key_status.configured,
            "hasKey": key_status.configured,
            "keySource": key_status.source,
            "secureStorage": key_status.secure_storage,
            "provider": cfg.llm.provider,
            "baseUrl": cfg.llm.base_url,
            "apiKeyEnv": cfg.llm.api_key_env,
            "model": cfg.llm.model,
            "systemPrompt": cfg.llm.system_prompt,
            "temperature": cfg.llm.temperature,
            "contextMessages": cfg.llm.context_messages,
        });
        let metrics_val = json!({
            "scanned": scanned,
            "matched": matched,
            "sent": sent,
            "skipped": skipped,
            "errors": errors,
            "attempts": attempts,
        });
        json!({
            "version": self.app_version,
            "dataDir": self.directory.to_string_lossy(),
            "directory": self.directory.to_string_lossy(),
            "config": cfg,
            "taskCapabilities": {
                "allowedJobIds": true,
                "approvedJobMetadata": true,
                "scopeVersion": 3,
            },
            "active": active,
            "paused": paused,
            "mode": mode,
            "run": run,
            "metricRun": self.store.latest_job_run(platform.as_str()).ok().flatten(),
            "progress": metrics_val.clone(),
            "metrics": metrics_val,
            "scan": scan,
            "scanProgress": scan,
            "runDiagnostics": run_diag,
            "legacyTitleFilter": cfg.match_config.legacy_title_pending(),
            "history": self.store.history(None, 500).unwrap_or_default(),
            "recentJobs": self.store.jobs(500).unwrap_or_default(),
            "jobs": self.store.jobs(500).unwrap_or_default(),
            "events": self.store.recent_events(150).unwrap_or_default(),
            "attemptsToday": self.store.attempts_today().unwrap_or(0),
            "replyState": reply_state,
            "schedule": self.scheduler.snapshot(),
            "resume": resume_snap,
            "greetings": self.store.greetings_overview().ok(),
            "replies": self.store.reply_history(500, Some(platform.as_str())).unwrap_or_default(),
            "replyContacts": self.store.reply_contacts(Some(platform.as_str())).unwrap_or_default(),
            "replyEvents": self.store.reply_events(100, Some(platform.as_str())).unwrap_or_default(),
            "autoReply": auto_reply_val,
            "llm": llm_val,
        })
    }

    pub async fn save_config(&self, config_value: Value) -> Result<Value, KuraError> {
        self.ensure_not_scheduled()?;
        if self.is_busy() {
            return Err(KuraError::Config("请先停止当前任务，再修改配置".into()));
        }
        let current = self.config();
        let next_platform = config_value
            .get("platform")
            .and_then(Value::as_str)
            .unwrap_or(current.platform.as_str());
        if self.is_monitor_enabled() && next_platform != current.platform.as_str() {
            return Err(KuraError::Config("请先关闭自动回复，再切换平台".into()));
        }
        let prev_transport = current.auto_reply.liepin_transport;
        let saved = self.save_config_inner(config_value, true)?;
        if saved.platform == Platform::Liepin
            && self.is_monitor_enabled()
            && saved.auto_reply.liepin_transport != prev_transport
        {
            // Keep parity with legacy rule.
            let _ = self.save_config_inner(serde_json::to_value(&current).unwrap(), true);
            return Err(KuraError::Config(
                "请先关闭自动回复，再切换猎聘消息读写方式".into(),
            ));
        }
        if saved.platform == Platform::Liepin && saved.auto_reply.liepin_transport != prev_transport
        {
            self.replies.reset_for_transport_change();
        }
        serde_json::to_value(saved).map_err(|e| KuraError::Storage(e.to_string()))
    }

    pub async fn start_task(&self, params: Value) -> Result<Value, KuraError> {
        self.ensure_not_scheduled()?;
        let mode_str = params.get("mode").and_then(Value::as_str).unwrap_or("");
        let mode = match mode_str {
            "login" => RunMode::Login,
            "preview" => RunMode::Preview,
            "send" => RunMode::Send,
            "diagnose" => RunMode::Diagnose,
            "verify" => RunMode::Verify,
            _ => return Err(KuraError::Config("无效的运行模式".into())),
        };
        if params.get("allowed_job_ids").is_some() || params.get("approved_jobs").is_some() {
            return Err(KuraError::Config(
                "批准职位请使用 allowedJobIds / approvedJobs 参数，未启动投递".into(),
            ));
        }

        let mut cfg = self.config();
        let mut allowed_ids = None;
        let mut approved_jobs = None;
        if let Some(raw_allowed) = params.get("allowedJobIds") {
            if mode != RunMode::Send {
                return Err(KuraError::Config("批准职位范围仅用于真实投递任务".into()));
            }
            let list: Vec<String> = serde_json::from_value(raw_allowed.clone())
                .map_err(|_| KuraError::Config("批准职位编号格式无效".into()))?;
            let validated = validate_allowed_job_ids(cfg.platform, &list)?;
            if params.get("approvedJobs").is_some_and(Value::is_null) {
                return Err(KuraError::Config("批准职位快照不能为空，未启动投递".into()));
            }
            let prepared = prepare_approved_jobs(
                cfg.platform,
                &validated,
                params.get("approvedJobs"),
                |id| self.store.get_job(id),
            )?;
            approved_jobs = Some(serde_json::to_value(prepared).unwrap_or(Value::Null));
            allowed_ids = Some(validated);
        } else if params.get("approvedJobs").is_some() {
            return Err(KuraError::Config(
                "批准职位快照必须同时指定批准编号范围".into(),
            ));
        }

        let restart_scan = params
            .get("restartScan")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if restart_scan && mode != RunMode::Preview {
            return Err(KuraError::Config(
                "仅预览可以重新扫描；投递会保留扫描成果与去重记录".into(),
            ));
        }
        if self.is_busy() {
            return Err(KuraError::Config("已有任务在运行".into()));
        }

        let verify_job_id = params
            .get("jobId")
            .or_else(|| params.get("job_id"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if mode == RunMode::Verify {
            let (pending_job, _) = self
                .store
                .verification_target(verify_job_id.as_deref().unwrap_or(""))?;
            cfg.platform = pending_job.platform;
        }
        let resume_doc = self.effective_resume_document();
        if matches!(mode, RunMode::Preview | RunMode::Send) {
            kura_ai::matching::bind_resume_terms(&mut cfg, resume_doc.as_ref())?;
            validate_targets(&cfg)?;
            validate_platform(&cfg)?;
            if cfg.message.mode == kura_types::MessageMode::Ai {
                let has_profile = resume_doc.as_ref().and_then(|d| d.profile.as_ref()).is_some();
                if !has_profile {
                    return Err(KuraError::Config(
                        "请先上传并分析简历，再使用 AI 岗位招呼".into(),
                    ));
                }
            }
        }

        let (browser, adapter) = self.require_browser_adapter(cfg.platform)?;
        let run_id = Uuid::new_v4().simple().to_string()[..12].to_string();
        let cancel = CancellationToken::new();
        let opts = RunOptions {
            mode,
            verify_job_id,
            run_id: Some(run_id.clone()),
            restart_scan,
            deadline: None,
            control_guard: None,
            allowed_job_ids: allowed_ids,
            approved_jobs,
            resume: resume_doc,
            app_version: self.app_version.clone(),
            cancel: cancel.clone(),
        };
        let dir = self.directory.clone();
        let store = self.store.clone();
        let llm = self.llm.clone();
        let events = self.events.clone();
        let handle = tokio::spawn(async move {
            if let Err(err) =
                run_task(cfg, &dir, store, browser, adapter, Some(llm), events.clone(), opts).await
            {
                events.log(None, "ERROR", "task_error", None, clean_error_text(&err.to_string()));
            }
        });
        *self.active_task.lock().unwrap() = Some(ActiveTask {
            run_id: run_id.clone(),
            cancel,
            handle,
        });
        Ok(json!({ "runId": run_id }))
    }

    pub async fn control_task(&self, params: Value) -> Result<Value, KuraError> {
        let raw_action = params.get("action").and_then(Value::as_str).unwrap_or("");
        let action = match raw_action {
            "resume" => "run",
            "pause" | "run" | "stop" => raw_action,
            _ => return Err(KuraError::Config("无效的任务操作".into())),
        };
        if action == "stop" && self.analysis.cancel() {
            return Ok(self.snapshot());
        }
        let reason = params
            .get("reason")
            .and_then(Value::as_str)
            .map(clean_error_text)
            .unwrap_or_default();

        if self.scheduler.is_enabled() {
            match action {
                "stop" => {
                    self.scheduler.stop(
                        if reason.is_empty() {
                            "用户停止任务，后续挂机一并停止"
                        } else {
                            &reason
                        },
                        false,
                    );
                }
                "pause" => {
                    self.scheduler.pause()?;
                    return Ok(self.snapshot());
                }
                "run" => {
                    self.scheduler.resume()?;
                    return Ok(self.snapshot());
                }
                _ => {}
            }
        }

        if self.is_busy() {
            let active_id = self
                .active_task
                .lock()
                .unwrap()
                .as_ref()
                .filter(|task| !task.handle.is_finished())
                .map(|task| task.run_id.clone());
            if let Some(latest) = self.store.latest_run()?.filter(|run| {
                active_id.as_ref().is_none_or(|id| id == &run.run_id)
                    && matches!(
                        run.status.as_str(),
                        "starting" | "running" | "paused" | "stopping"
                    )
            }) {
                self.store
                    .request_control(&latest.run_id, action, &reason)?;
            } else if action != "stop" {
                return Err(KuraError::Config("任务正在启动或收尾，请稍后再试".into()));
            }
        } else if action != "stop" {
            return Err(KuraError::Config("没有运行中的任务".into()));
        }
        if action == "stop" {
            if let Some(active) = self.active_task.lock().unwrap().as_ref() {
                active.cancel.cancel();
            }
            if self.is_monitor_enabled() {
                self.stop_monitor();
            }
        }
        Ok(self.snapshot())
    }

    pub async fn resolve_delivery(&self, params: Value) -> Result<Value, KuraError> {
        self.ensure_not_scheduled()?;
        let job_id = params
            .get("jobId")
            .or_else(|| params.get("job_id"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let status = params.get("status").and_then(Value::as_str).unwrap_or("");
        let note = params
            .get("note")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if note.is_empty() {
            return Err(KuraError::Config("请填写人工核对说明".into()));
        }
        let _lock = task_lock(&self.directory)
            .map_err(|_| KuraError::Config("任务运行时不能修改发送结果".into()))?;
        self.store.resolve_delivery(job_id, status, note)?;
        Ok(self.snapshot())
    }

    pub async fn reply_conversation(&self, params: Value) -> Result<Value, KuraError> {
        let job_id = params
            .get("jobId")
            .or_else(|| params.get("job_id"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let platform = self.config().platform;
        let conv = self.store.reply_conversation(job_id, platform.as_str())?;
        Ok(conv.unwrap_or(Value::Null))
    }

    pub async fn reply_action(&self, params: Value) -> Result<Value, KuraError> {
        self.ensure_not_scheduled()?;
        let cfg = self.config();
        if !cfg.platform.supports_reply() {
            return Err(KuraError::Config(reply_unsupported(cfg.platform)));
        }
        if self.is_busy() {
            return Err(KuraError::Config("请先停止当前任务，再处理回复".into()));
        }
        let action = params
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let job = self.replies.validate(&action, &params)?;
        if job.platform != cfg.platform {
            return Err(KuraError::Config("所选会话与当前平台不一致，请重新选择".into()));
        }
        let (browser, adapter) = self.require_browser_adapter(cfg.platform)?;
        let run_id = Uuid::new_v4().simple().to_string()[..12].to_string();
        let task_run_id = run_id.clone();
        let cancel = CancellationToken::new();
        let task_cancel = cancel.clone();
        let dir = self.directory.clone();
        let store = self.store.clone();
        let replies = self.replies.clone();
        let events = self.events.clone();
        let app_ver = self.app_version.clone();
        // The UI needs the terminal state, including any draft and receipt.
        // Keep the task registered so that shutdown and stop can still cancel it.
        let (tx, rx) = tokio::sync::oneshot::channel();
        let handle = tokio::spawn(async move {
            let res: Result<crate::replies::ReplyState, KuraError> = async {
                let _lock = task_lock(&dir)
                    .map_err(|_| KuraError::Config("已有任务正在运行".into()))?;
                store.recover()?;
                store.start_run(&task_run_id, &format!("reply_{action}"))?;
                store.save_run_config(&task_run_id, &cfg, &app_ver)?;
                let backend = Arc::new(StorageBackend::new(store.clone()));
                let control = Controller::new(backend, task_run_id.clone(), None, None, task_cancel);
                let page = browser.primary(cfg.platform).await?;
                let state = replies
                    .run(
                        &cfg,
                        adapter.as_ref(),
                        page.as_ref(),
                        &action,
                        &params,
                        &control,
                        &task_run_id,
                    )
                    .await?;
                store.finish_run(&task_run_id, "completed", &state.note)?;
                Ok(state)
            }
            .await;
            if let Err(err) = &res {
                let note = clean_error_text(&err.to_string());
                let status = if err.is_stop() {
                    "stopped"
                } else {
                    "needs_attention"
                };
                let _ = store.finish_run(&task_run_id, status, &note);
                events.log(Some(&task_run_id), "WARNING", "reply_error", None, note);
            }
            let _ = tx.send(res);
        });
        *self.active_task.lock().unwrap() = Some(ActiveTask {
            run_id: run_id.clone(),
            cancel,
            handle,
        });
        let state = rx.await.map_err(|_| {
            KuraError::NeedsAttention("回复任务中断，请核对对话，未自动重试".into())
        })??;
        let mut value = serde_json::to_value(state).map_err(|e| KuraError::Storage(e.to_string()))?;
        value["runId"] = json!(run_id);
        Ok(value)
    }

    pub async fn resolve_reply(&self, params: Value) -> Result<Value, KuraError> {
        self.ensure_not_scheduled()?;
        if self.is_busy() {
            return Err(KuraError::Config("请先停止任务，再核对回复".into()));
        }
        let reply_id = params
            .get("replyId")
            .or_else(|| params.get("reply_id"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let status = params.get("status").and_then(Value::as_str).unwrap_or("");
        let note = params.get("note").and_then(Value::as_str).unwrap_or("");
        let _lock = task_lock(&self.directory)
            .map_err(|_| KuraError::Config("任务运行时不能修改回复结果".into()))?;
        self.replies
            .resolve_reply(self.config().platform, reply_id, status, note)?;
        Ok(self.snapshot())
    }

    /// Process one explicitly selected, already confirmed job. This never
    /// searches for substitute recipients and never starts a polling loop.
    pub async fn check_job_reply(
        &self,
        id: &str,
        send: bool,
        independent_quota: bool,
    ) -> Result<Value, KuraError> {
        self.ensure_not_scheduled()?;
        if self.is_busy() || self.is_monitor_enabled() {
            return Err(KuraError::Config("请先结束当前账号的任务再检查回复".into()));
        }
        let cfg = self.config();
        if !cfg.platform.supports_auto_reply() {
            return Err(KuraError::Config(reply_unsupported(cfg.platform)));
        }
        let mut cfg = cfg;
        cfg.auto_reply.independent_quota = independent_quota;
        cfg.auto_reply.ask_only = true;
        let job = self.store.reply_job(id)?;
        if job.platform != cfg.platform
            || !matches!(
                self.store.blocked(id)?.as_deref(),
                Some("sent" | "resume_sent")
            )
        {
            return Err(KuraError::Config(
                "单次自动回复仅处理本账号已确认投递的职位".into(),
            ));
        }
        let (browser, adapter) = self.require_browser_adapter(cfg.platform)?;
        let run_id = Uuid::new_v4().simple().to_string()[..12].to_string();
        let cancel = CancellationToken::new();
        let task_cancel = cancel.clone();
        let task_id = run_id.clone();
        let svc = self.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let handle = tokio::spawn(async move {
            let result: Result<Value, KuraError> = async {
                let _lock = task_lock(&svc.directory)
                    .map_err(|_| KuraError::Config("当前账号有其他任务正在运行".into()))?;
                svc.store.recover()?;
                svc.store
                    .start_run(&task_id, if send { "reply_auto" } else { "reply_scan" })?;
                svc.store
                    .save_run_config(&task_id, &cfg, &svc.app_version)?;
                let control = Controller::new(
                    Arc::new(StorageBackend::new(svc.store.clone())),
                    task_id.clone(),
                    None,
                    None,
                    task_cancel,
                );
                let page = browser.new_page(cfg.platform).await?;
                let checked = async {
                    adapter
                        .ensure_logged_in(page.as_ref(), cfg.browser.login_timeout_seconds)
                        .await?;
                    page.report_authenticated();
                    svc.auto_replies.clear_layout_skips();
                    let summary = svc
                        .auto_replies
                        .cycle_for(
                            &cfg,
                            adapter.as_ref(),
                            page.as_ref(),
                            &control,
                            &task_id,
                            !send,
                            Some(&job),
                        )
                        .await;
                    let status = if summary.status == "completed" {
                        "ready"
                    } else {
                        &summary.status
                    };
                    svc.auto_replies
                        .set_status(false, cfg.platform, status, &summary.note, None);
                    Ok(
                        json!({"runId":task_id,"status":summary.status,"scanned":summary.scanned,
                        "pending":summary.matched,"attempts":summary.attempts,"sent":summary.sent,
                        "skipped":summary.skipped,"errors":summary.errors,"note":summary.note}),
                    )
                }
                .await;
                if checked
                    .as_ref()
                    .is_ok_and(|r: &Value| r["status"] == "completed")
                {
                    let _ = page.close().await;
                }
                checked
            }
            .await;
            if let Err(err) = &result {
                let note = err.clean_message();
                let _ = svc.store.finish_run(
                    &task_id,
                    if err.is_stop() {
                        "stopped"
                    } else {
                        "needs_attention"
                    },
                    &note,
                );
                svc.auto_replies
                    .set_status(false, cfg.platform, "needs_attention", &note, None);
            }
            let _ = tx.send(result);
        });
        *self.active_task.lock().unwrap() = Some(ActiveTask {
            run_id,
            cancel,
            handle,
        });
        rx.await
            .map_err(|_| KuraError::NeedsAttention("检查中断，未自动重试".into()))?
    }

    pub async fn auto_reply_action(&self, params: Value) -> Result<Value, KuraError> {
        let action = params.get("action").and_then(Value::as_str).unwrap_or("");
        if action == "status" {
            return Ok(self.snapshot()["autoReply"].clone());
        }
        if matches!(action, "check_job" | "reply_job") {
            let job_id = params
                .get("jobId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            return self
                .check_job_reply(
                    job_id,
                    action == "reply_job",
                    params["independentQuota"].as_bool().unwrap_or(false),
                )
                .await;
        }
        if action == "disable" {
            self.stop_monitor();
            return Ok(self.snapshot());
        }
        self.ensure_not_scheduled()?;
        let cfg = self.config();
        if !cfg.platform.supports_auto_reply() {
            return Err(KuraError::Config(reply_unsupported(cfg.platform)));
        }
        if cfg.platform == Platform::Zhaopin {
            return Err(KuraError::Config(
                "智联请从已确认投递的职位进入单个会话，不支持全收件箱扫描".into(),
            ));
        }
        match action {
            "enable" => {
                if self.is_monitor_enabled() {
                    return Ok(self.snapshot());
                }
                if self
                    .monitor_task
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|h| !h.is_finished())
                {
                    return Err(KuraError::Config("自动回复正在停止，请稍后再开启".into()));
                }
                self.auto_replies.prepare(cfg.platform);
                *self.monitor_enabled.lock().unwrap() = true;
                self.auto_replies.set_status(
                    true,
                    cfg.platform,
                    "waiting",
                    "自动回复已开启，准备检查会话",
                    None,
                );
                let _ = self.store.record_event(
                    None,
                    "INFO",
                    &format!("auto_enabled_{}", cfg.platform.as_str()),
                    "已开启自动回复；应用退出后停止",
                    None,
                );
                let svc = self.clone();
                let handle = tokio::spawn(async move { svc.run_monitor_loop().await });
                *self.monitor_task.lock().unwrap() = Some(handle);
                Ok(self.snapshot())
            }
            "scan" => {
                if self.is_monitor_enabled() || self.is_busy() {
                    return Err(KuraError::Config("请先停止当前操作，再扫描会话".into()));
                }
                let (browser, adapter) = self.require_browser_adapter(cfg.platform)?;
                self.auto_replies.clear_layout_skips();
                let run_id = Uuid::new_v4().simple().to_string()[..12].to_string();
                let cancel = CancellationToken::new();
                let dir = self.directory.clone();
                let store = self.store.clone();
                let auto = self.auto_replies.clone();
                let app_ver = self.app_version.clone();
                let c_tok = cancel.clone();
                let task_run_id = run_id.clone();
                let handle = tokio::spawn(async move {
                    if let Ok(_lock) = task_lock(&dir) {
                        let _ = store.recover();
                        let _ = store.start_run(&task_run_id, "reply_scan");
                        let _ = store.save_run_config(&task_run_id, &cfg, &app_ver);
                        let backend = Arc::new(StorageBackend::new(store.clone()));
                        let control = Controller::new(backend, task_run_id.clone(), None, None, c_tok);
                        if let Ok(page) = browser.primary(cfg.platform).await {
                            auto.cycle(&cfg, adapter.as_ref(), page.as_ref(), &control, &task_run_id, true)
                                .await;
                        }
                    }
                });
                *self.active_task.lock().unwrap() = Some(ActiveTask {
                    run_id: run_id.clone(),
                    cancel,
                    handle,
                });
                Ok(json!({ "runId": run_id }))
            }
            _ => Err(KuraError::Config("无效的自动回复操作".into())),
        }
    }

    fn stop_monitor(&self) {
        let was_enabled = {
            let mut flag = self.monitor_enabled.lock().unwrap();
            let prev = *flag;
            *flag = false;
            prev
        };
        if let Some(handle) = self.monitor_task.lock().unwrap().as_ref() {
            handle.abort();
        }
        let platform = self.config().platform;
        self.auto_replies
            .set_status(false, platform, "off", "自动回复已关闭", None);
        if was_enabled {
            let _ = self.store.record_event(
                None,
                "INFO",
                &format!("auto_disabled_{}", platform.as_str()),
                "已关闭自动回复，停止后续检查和发送",
                None,
            );
        }
    }

    async fn run_monitor_loop(&self) {
        while self.is_monitor_enabled() {
            if self.is_busy() {
                self.auto_replies.set_status(
                    true,
                    self.config().platform,
                    "waiting_task",
                    "等待当前投递或手动操作结束后继续检查",
                    None,
                );
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                continue;
            }
            let cfg = self.config();
            let Ok((browser, adapter)) = self.require_browser_adapter(cfg.platform) else {
                self.auto_replies.set_status(
                    false,
                    cfg.platform,
                    "needs_attention",
                    "未挂载浏览器驱动，自动回复已停止",
                    None,
                );
                break;
            };
            let run_id = Uuid::new_v4().simple().to_string()[..12].to_string();
            let summary = if let Ok(_lock) = task_lock(&self.directory) {
                let _ = self.store.recover();
                let _ = self.store.start_run(&run_id, "reply_auto");
                let _ = self.store.save_run_config(&run_id, &cfg, &self.app_version);
                let backend = Arc::new(StorageBackend::new(self.store.clone()));
                let control = Controller::new(
                    backend,
                    run_id.clone(),
                    None,
                    None,
                    CancellationToken::new(),
                );
                match browser.primary(cfg.platform).await {
                    Ok(page) => {
                        self.auto_replies
                            .cycle(&cfg, adapter.as_ref(), page.as_ref(), &control, &run_id, false)
                            .await
                    }
                    Err(err) => {
                        self.auto_replies.set_status(
                            false,
                            cfg.platform,
                            "needs_attention",
                            &clean_error_text(&err.to_string()),
                            None,
                        );
                        break;
                    }
                }
            } else {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                continue;
            };
            if !self.is_monitor_enabled() || matches!(summary.status.as_str(), "needs_attention" | "stopped") {
                break;
            }
            let interval = cfg.auto_reply.interval_seconds;
            let next_scan = (Local::now() + ChronoDuration::seconds(interval as i64))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
            self.auto_replies.set_status(
                true,
                cfg.platform,
                "waiting",
                &summary.note,
                Some(next_scan),
            );
            tokio::time::sleep(std::time::Duration::from_secs(interval as u64)).await;
        }
        *self.monitor_enabled.lock().unwrap() = false;
    }

    pub async fn schedule_action(&self, params: Value) -> Result<Value, KuraError> {
        let action = params.get("action").and_then(Value::as_str).unwrap_or("");
        match action {
            "check" | "enable" | "resume" => {
                let mut cfg = self.config();
                if let Some(expected) = params.get("expectedBatches") {
                    if expected != &json!(cfg.schedule.batches) {
                        return Err(KuraError::Config(
                            "排程已变化，请重新打开账号配置后确认".into(),
                        ));
                    }
                }
                let doc = self.effective_resume_document();
                let has_profile = doc.as_ref().and_then(|d| d.profile.as_ref()).is_some();
                validate_schedule_config(&cfg, has_profile)?;
                kura_ai::matching::bind_resume_terms(&mut cfg, doc.as_ref())?;
                validate_targets(&cfg)?;
                if action == "check" {
                    return Ok(json!({"valid":true}));
                }
                if action == "enable" {
                    self.scheduler.enable(&cfg)?;
                } else {
                    self.scheduler.resume()?;
                }
            }
            "pause" => self.scheduler.pause()?,
            "disable" => {
                let reason = params
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(clean_error_text)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "已停止挂机；本批不自动重投".into());
                self.scheduler.stop(reason, false);
            }
            "save" => {
                self.ensure_not_scheduled()?;
                let batches = params
                    .get("batches")
                    .cloned()
                    .ok_or_else(|| KuraError::Config("缺少 batches 字段".into()))?;
                let config = self.config();
                if self.is_busy() || self.is_monitor_enabled() {
                    return Err(KuraError::Config("请先停止当前任务再保存排程".into()));
                }
                if batches.as_array().is_some_and(|rows| {
                    rows.iter()
                        .any(|b| b["platform"] != config.platform.as_str())
                }) {
                    return Err(KuraError::Config("排程只支持当前账号所属的平台".into()));
                }
                let mut val = serde_json::to_value(config).unwrap();
                val["schedule"] = json!({ "batches": batches });
                let _ = self.save_config_inner(val, true)?;
            }
            _ => return Err(KuraError::Config("无效的挂机操作".into())),
        }
        Ok(self.snapshot())
    }

    pub async fn greetings_list(&self, params: Value) -> Result<Value, KuraError> {
        if let Some(id) = params.get("id").and_then(Value::as_str) {
            let rec = self.store.greeting(id)?;
            return serde_json::to_value(rec).map_err(|e| KuraError::Storage(e.to_string()));
        }
        let cursor = params
            .get("cursor")
            .or_else(|| params.get("offset"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let limit = params
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(50)
            .clamp(1, 200) as usize;
        let page = self.store.greeting_history(cursor, limit)?;
        serde_json::to_value(page).map_err(|e| KuraError::Storage(e.to_string()))
    }

    pub async fn diagnostics_query(&self, params: Value) -> Result<Value, KuraError> {
        let action = params
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("detail");
        let cursor = params.get("cursor").and_then(Value::as_i64).unwrap_or(0).max(0);
        let limit = params
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(50)
            .clamp(1, 200) as usize;
        match action {
            "runs" => {
                let page = self.store.diagnostics_runs(cursor, limit)?;
                serde_json::to_value(page).map_err(|e| KuraError::Storage(e.to_string()))
            }
            "scanMetrics" => {
                let scan_id = params
                    .get("scanId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| KuraError::Config("无效的累计扫描记录".into()))?;
                let category = params
                    .get("category")
                    .and_then(Value::as_str)
                    .unwrap_or("scanned");
                let page = self.store.scan_jobs_page(scan_id, category, cursor, limit)?;
                serde_json::to_value(page).map_err(|e| KuraError::Storage(e.to_string()))
            }
            other => {
                let run_id = params
                    .get("runId")
                    .or_else(|| params.get("run_id"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| KuraError::Config("缺少 runId".into()))?;
                match other {
                    "detail" => serde_json::to_value(self.store.diagnostics_detail(run_id)?)
                        .map_err(|e| KuraError::Storage(e.to_string())),
                    "events" => serde_json::to_value(self.store.diagnostics_events(run_id, cursor, limit)?)
                        .map_err(|e| KuraError::Storage(e.to_string())),
                    "metrics" => {
                        let category = params
                            .get("category")
                            .and_then(Value::as_str)
                            .unwrap_or("scanned");
                        serde_json::to_value(self.store.run_jobs_page(run_id, category, cursor, limit)?)
                            .map_err(|e| KuraError::Storage(e.to_string()))
                    }
                    "matches" => serde_json::to_value(
                        self.store.diagnostics_matches(run_id, cursor, limit, false)?,
                    )
                    .map_err(|e| KuraError::Storage(e.to_string())),
                    "businessPending" => serde_json::to_value(
                        self.store.diagnostics_matches(run_id, cursor, limit, true)?,
                    )
                    .map_err(|e| KuraError::Storage(e.to_string())),
                    "businessResolve" => {
                        if self.is_monitor_enabled() || self.is_busy() {
                            return Err(KuraError::Config(
                                "请先停止任务和自动回复，再确认业务方向".into(),
                            ));
                        }
                        let match_id = params
                            .get("matchId")
                            .and_then(Value::as_i64)
                            .ok_or_else(|| KuraError::Config("缺少 matchId".into()))?;
                        let decision = params
                            .get("decision")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let res = self.store.resolve_business(run_id, match_id, decision)?;
                        serde_json::to_value(res).map_err(|e| KuraError::Storage(e.to_string()))
                    }
                    "skips" => {
                        let code = params.get("code").and_then(Value::as_str).unwrap_or("");
                        serde_json::to_value(
                            self.store.diagnostics_skips(run_id, code, cursor, limit)?,
                        )
                        .map_err(|e| KuraError::Storage(e.to_string()))
                    }
                    "export" => self.store.export_diagnostics(run_id, &self.app_version),
                    _ => Err(KuraError::Config("无效的诊断操作".into())),
                }
            }
        }
    }

    pub async fn resume_action(&self, params: Value) -> Result<Value, KuraError> {
        let action = params
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("status");
        if action == "cancelAnalysis" {
            return Ok(json!({"cancelled":self.analysis.cancel()}));
        }
        if action == "status" {
            let snap = self.resume.lock().unwrap().snapshot();
            return serde_json::to_value(snap).map_err(|e| KuraError::Storage(e.to_string()));
        }
        self.ensure_not_scheduled()?;
        if self.is_monitor_enabled() || self.is_busy() {
            return Err(KuraError::Config("请先停止当前任务和自动回复，再处理简历".into()));
        }
        match action {
            "import" => {
                let path = params
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| KuraError::Config("请选择简历文件".into()))?;
                let snap = self
                    .resume
                    .lock()
                    .unwrap()
                    .import_file(Path::new(path))
                    .map_err(|e| KuraError::Config(e.to_string()))?;
                if let Some(rev) = snap
                    .document
                    .as_ref()
                    .and_then(|d| d.get("revision"))
                    .and_then(Value::as_str)
                {
                    self.events.resume_updated(rev);
                }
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
                let snap = self
                    .resume
                    .lock()
                    .unwrap()
                    .import_bytes(name, &bytes)
                    .map_err(|e| KuraError::Config(e.to_string()))?;
                if let Some(rev) = snap
                    .document
                    .as_ref()
                    .and_then(|d| d.get("revision"))
                    .and_then(Value::as_str)
                {
                    self.events.resume_updated(rev);
                }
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
                let mut resume = self.resume.lock().unwrap();
                if let Some(rev) = params.get("revision").and_then(Value::as_str) {
                    resume.check_revision(rev).map_err(|e| KuraError::Config(e.to_string()))?;
                }
                let snap = resume
                    .save_all(text, profile)
                    .map_err(|e| KuraError::Config(e.to_string()))?;
                if let Some(rev) = snap
                    .document
                    .as_ref()
                    .and_then(|d| d.get("revision"))
                    .and_then(Value::as_str)
                {
                    self.events.resume_updated(rev);
                }
                serde_json::to_value(snap).map_err(|e| KuraError::Storage(e.to_string()))
            }
            "saveText" => {
                let text = params.get("text").and_then(Value::as_str).unwrap_or("");
                let snap = self
                    .resume
                    .lock()
                    .unwrap()
                    .save_text(text)
                    .map_err(|e| KuraError::Config(e.to_string()))?;
                serde_json::to_value(snap).map_err(|e| KuraError::Storage(e.to_string()))
            }
            "saveProfile" => {
                let revision = params
                    .get("revision")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let profile_val = params
                    .get("profile")
                    .cloned()
                    .ok_or_else(|| KuraError::Config("缺少 profile".into()))?;
                let profile: AiResumeProfile = serde_json::from_value(profile_val)
                    .map_err(|e| KuraError::Config(format!("简历特点格式无效: {e}")))?;
                let snap = self
                    .resume
                    .lock()
                    .unwrap()
                    .save_profile(profile, revision)
                    .map_err(|e| KuraError::Config(e.to_string()))?;
                serde_json::to_value(snap).map_err(|e| KuraError::Storage(e.to_string()))
            }
            "clear" => {
                if let Some(rev) = params.get("revision").and_then(Value::as_str) {
                    self.resume
                        .lock()
                        .unwrap()
                        .check_revision(rev)
                        .map_err(|e| KuraError::Config(e.to_string()))?;
                }
                let snap = self.resume.lock().unwrap().clear();
                self.events.resume_updated("");
                serde_json::to_value(snap).map_err(|e| KuraError::Storage(e.to_string()))
            }
            "analyze" => {
                let (text, revision) = {
                    let guard = self.resume.lock().unwrap();
                    let doc = guard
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
                let cfg = self.config();
                let run_id = Uuid::new_v4().simple().to_string()[..12].to_string();
                let lease = self.analysis.begin()?;
                let _lock = task_lock(&self.directory)
                    .map_err(|_| KuraError::Config("当前账号已有任务，请稍后分析简历".into()))?;
                self.store.start_run(&run_id, "resume_analyze")?;
                let _ = self.store.record_event(
                    Some(&run_id),
                    "INFO",
                    "resume_analyze",
                    &format!("开始分析简历 · {}", cfg.llm.model),
                    None,
                );
                let snap = lease
                    .analyze(self.llm.as_ref(), &cfg.llm, &text)
                    .await
                    .and_then(|profile| {
                        self.resume
                            .lock()
                            .unwrap()
                            .apply_analysis(profile, &cfg.llm.model, &revision)
                            .map_err(|e| KuraError::Config(e.to_string()))
                    })
                    .inspect_err(|err| {
                        let status = if err.is_stop() { "stopped" } else { "failed" };
                        let _ = self.store.finish_run(
                            &run_id,
                            status,
                            &clean_error_text(&err.to_string()),
                        );
                    })?;
                let _ = self.store.finish_run(&run_id, "completed", "简历特点已保存至本机");
                self.events.resume_updated(&revision);
                serde_json::to_value(snap).map_err(|e| KuraError::Storage(e.to_string()))
            }
            _ => Err(KuraError::Config("无效的简历操作".into())),
        }
    }

    pub async fn llm_action(&self, params: Value) -> Result<Value, KuraError> {
        handle_llm_action(
            &self.keys,
            self.llm.as_ref(),
            params,
            || self.config(),
            |full| self.save_config_inner(full, true),
        )
        .await
    }

    pub fn export_history_csv(
        &self,
        path: &Path,
        filter: Option<RowFilter>,
    ) -> Result<usize, KuraError> {
        let f = filter.unwrap_or_default();
        self.store
            .export_history(path, &f, 100_000)
            .map_err(|e| KuraError::Io(std::io::Error::other(e.to_string())))
    }

    pub fn export_jobs(
        &self,
        path: &Path,
        filter: Option<RowFilter>,
    ) -> Result<usize, KuraError> {
        let f = filter.unwrap_or_default();
        if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("csv"))
        {
            let rows = self.store.jobs(100_000)?;
            let maps: Vec<serde_json::Map<String, Value>> = rows
                .into_iter()
                .filter_map(|r| serde_json::to_value(r).ok().and_then(|v| v.as_object().cloned()))
                .collect();
            let filtered = kura_storage::export::filter_rows_parallel(&maps, &f);
            return export_rows_with_headers(path, JOBS_CSV_HEADERS, &filtered)
                .map_err(|e| KuraError::Io(std::io::Error::other(e.to_string())));
        }
        self.store
            .export_jobs(path, &f, 100_000)
            .map_err(|e| KuraError::Io(std::io::Error::other(e.to_string())))
    }

    pub fn export_diagnostics_json(&self, run_id: &str, path: &Path) -> Result<(), KuraError> {
        let data = self.store.export_diagnostics(run_id, &self.app_version)?;
        let content = serde_json::to_string_pretty(&data)
            .map_err(|e| KuraError::Storage(e.to_string()))?;
        fs::write(path, content)?;
        let _ = set_private_file_permissions(path);
        Ok(())
    }

    pub fn export_config_json(&self, path: &Path) -> Result<(), KuraError> {
        let content = serde_json::to_string_pretty(&self.config())
            .map_err(|e| KuraError::Storage(e.to_string()))?;
        fs::write(path, content)?;
        let _ = set_private_file_permissions(path);
        Ok(())
    }

    pub fn import_config_json(&self, path: &Path) -> Result<Value, KuraError> {
        self.ensure_not_scheduled()?;
        if self.is_busy() {
            return Err(KuraError::Config("请先停止当前任务，再导入配置".into()));
        }
        let meta = fs::metadata(path)?;
        if meta.len() > 1024 * 1024 {
            return Err(KuraError::Config("配置文件超过 1 MiB 限制".into()));
        }
        let raw = fs::read_to_string(path)?;
        let value: Value = serde_json::from_str(&raw)
            .map_err(|e| KuraError::Config(format!("配置 JSON 解析失败: {e}")))?;
        let saved = self.save_config_inner(value, true)?;
        serde_json::to_value(saved).map_err(|e| KuraError::Storage(e.to_string()))
    }

    /// Run a foreground CLI task synchronously in the current process.
    pub async fn run_foreground(
        &self,
        mode: RunMode,
        max_jobs: Option<u64>,
        max_sends: Option<u32>,
    ) -> Result<kura_storage::store::RunRecord, KuraError> {
        let mut cfg = self.config();
        if let Some(mj) = max_jobs {
            cfg.search.max_jobs = Some(mj.min(cfg.search.max_jobs.unwrap_or(mj)));
        }
        if let Some(ms) = max_sends {
            cfg.run.max_sends = ms.min(cfg.run.max_sends);
        }
        cfg.validate()?;
        let (browser, adapter) = self.require_browser_adapter(cfg.platform)?;
        let resume_doc = self.effective_resume_document();
        let opts = RunOptions {
            mode,
            resume: resume_doc,
            app_version: self.app_version.clone(),
            ..Default::default()
        };
        run_task(
            cfg,
            &self.directory,
            self.store.clone(),
            browser,
            adapter,
            Some(self.llm.clone()),
            self.events.clone(),
            opts,
        )
        .await
    }

    pub async fn shutdown(&self) {
        self.scheduler.close().await;
        self.stop_monitor();
        let monitor = self.monitor_task.lock().unwrap().take();
        if let Some(monitor) = monitor {
            let _ = monitor.await;
        }
        let active = self.active_task.lock().unwrap().take();
        if let Some(active) = active {
            if !active.handle.is_finished()
                && self
                    .store
                    .run(&active.run_id)
                    .ok()
                    .flatten()
                    .is_some_and(|r| matches!(r.status.as_str(), "running" | "paused" | "starting"))
            {
                let _ =
                    self.store
                        .request_control(&active.run_id, "stop", "应用退出，停止当前任务");
                active.cancel.cancel();
            }
            let _ = active.handle.await;
        }
    }
}

fn llm_key_status_json(status: &kura_ai::llm::KeyStatus) -> Value {
    json!({
        "configured": status.configured,
        "hasKey": status.configured,
        "keySource": status.source,
        "secureStorage": status.secure_storage,
    })
}

fn llm_full_status_json(keys: &KeyStore, cfg: &LlmConfig) -> Value {
    let status = keys.status(cfg.api_key_env.as_deref());
    json!({
        "configured": status.configured,
        "hasKey": status.configured,
        "keySource": status.source,
        "secureStorage": status.secure_storage,
        "provider": cfg.provider,
        "baseUrl": cfg.base_url,
        "apiKeyEnv": cfg.api_key_env,
        "model": cfg.model,
        "systemPrompt": cfg.system_prompt,
        "temperature": cfg.temperature,
        "contextMessages": cfg.context_messages,
    })
}

fn opt_trimmed(v: &Value) -> Option<String> {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Shared BYOK LLM settings/key/model-probe handler used by both `KuraService` and `AccountManager`.
pub(crate) async fn handle_llm_action(
    keys: &KeyStore,
    llm: &dyn LlmProvider,
    params: Value,
    get_cfg: impl Fn() -> Config,
    save_full: impl FnOnce(Value) -> Result<Config, KuraError>,
) -> Result<Value, KuraError> {
    let pick = |camel: &str, snake: &str| params.get(camel).or_else(|| params.get(snake));
    match params.get("action").and_then(Value::as_str).unwrap_or("status") {
        "status" => Ok(llm_full_status_json(keys, &get_cfg().llm)),
        "save_key" => {
            let key = pick("apiKey", "api_key").and_then(Value::as_str).unwrap_or("");
            Ok(llm_key_status_json(&keys.save_key(key)?))
        }
        "remove_key" => Ok(llm_key_status_json(&keys.remove_key())),
        "test_models" => {
            let mut config = get_cfg();
            let cfg = &mut config.llm;
            if let Some(v) = pick("baseUrl", "base_url") {
                cfg.base_url = opt_trimmed(v);
            }
            if let Some(v) = pick("apiKeyEnv", "api_key_env") {
                cfg.api_key_env = opt_trimmed(v);
            }
            if let Some(provider) = params.get("provider").and_then(Value::as_str) {
                cfg.provider = provider.trim().to_string();
            }
            let req_id = Uuid::new_v4().simple().to_string();
            config.validate()?;
            // A connection test must never replace the key used by active accounts.
            let models = if let Some(value) = pick("apiKey", "api_key").and_then(opt_trimmed) {
                let draft = KeyStore::validate_api_key(&value)?;
                let probe = OpenAiCompatClient::new(keys.clone().with_override_key(Some(draft)))?;
                probe.test_models(&config.llm, &req_id).await?
            } else {
                llm.test_models(&config.llm, &req_id).await?
            };
            Ok(json!({ "models": models }))
        }
        "save_settings" => {
            let mut full = serde_json::to_value(get_cfg()).unwrap();
            let mut llm_cfg: LlmConfig = serde_json::from_value(full["llm"].clone()).unwrap();
            if let Some(v) = params.get("provider").and_then(Value::as_str) {
                llm_cfg.provider = v.trim().to_string();
            }
            if let Some(v) = pick("baseUrl", "base_url") {
                llm_cfg.base_url = opt_trimmed(v);
            }
            if let Some(v) = pick("apiKeyEnv", "api_key_env") {
                llm_cfg.api_key_env = opt_trimmed(v);
            }
            if let Some(v) = params.get("model").and_then(Value::as_str) {
                llm_cfg.model = v.trim().to_string();
            }
            if let Some(v) = pick("systemPrompt", "system_prompt").and_then(Value::as_str) {
                llm_cfg.system_prompt = v.to_string();
            }
            if let Some(v) = params.get("temperature").and_then(Value::as_f64) {
                llm_cfg.temperature = v;
            }
            if let Some(v) = pick("contextMessages", "context_messages") {
                llm_cfg.context_messages = v.as_u64().and_then(|n| u32::try_from(n).ok())
                    .filter(|n| (2..=50).contains(n))
                    .ok_or_else(|| KuraError::Config("上下文条数请填写 2 至 50 的整数".into()))?;
            }
            full["llm"] = serde_json::to_value(llm_cfg).unwrap();
            let key = pick("apiKey", "api_key")
                .and_then(opt_trimmed)
                .map(|raw| KeyStore::validate_api_key(&raw))
                .transpose()?;
            let saved = save_full(full)?;
            if let Some(key) = key {
                keys.save_key(&key).map_err(|_| {
                    KuraError::Config(
                        "模型配置已保存，但新密钥未能保存，请检查本机凭据存储后重试".into(),
                    )
                })?;
            }
            Ok(llm_full_status_json(keys, &saved.llm))
        }
        _ => Err(KuraError::Config("无效的 AI 设置操作".into())),
    }
}

fn load_effective_resume_doc(
    local: &Arc<Mutex<ResumeStore>>,
    fallback_dir: Option<&Path>,
) -> Option<kura_ai::resume::ResumeDocument> {
    if let Some(doc) = local.lock().unwrap().document.clone() {
        return Some(doc);
    }
    let dir = fallback_dir?;
    ResumeStore::load(dir).document
}
