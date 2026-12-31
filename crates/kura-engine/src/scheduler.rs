//! Local daily delivery batches. A durable claim precedes every browser task.

use crate::control::ControlGuard;
use crate::event_hub::EventHub;
use crate::power::{PowerLease, RefCountedPowerBlocker};
use chrono::{DateTime, Duration as ChronoDuration, FixedOffset, Local, NaiveDate, NaiveTime, TimeZone};
use kura_types::error::clean_error_text;
use kura_types::{Config, KuraError, MessageMode, Platform, ScheduleBatch};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tokio::task::JoinHandle;
use uuid::Uuid;

pub type ClockFn = Arc<dyn Fn() -> DateTime<FixedOffset> + Send + Sync>;

pub fn local_now() -> DateTime<FixedOffset> {
    let now = Local::now();
    now.with_timezone(now.offset())
}

/// Summary row of a claimed/completed/skipped/interrupted scheduled batch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScheduledBatchRecord {
    pub day: String,
    pub batch_id: String,
    pub batch: ScheduleBatch,
    pub status: String,
    pub run_id: Option<String>,
    pub note: String,
    pub finished_at: Option<f64>,
    pub rest_until: f64,
    #[serde(default)]
    pub attempts: u64,
    #[serde(default)]
    pub sent: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunSummary {
    pub run_id: String,
    pub status: String,
    pub attempts: u64,
    pub sent: u64,
    pub note: String,
}

/// Snapshot returned to desktop UI / CLI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SchedulerSnapshot {
    pub enabled: bool,
    pub paused: bool,
    pub status: String,
    pub note: String,
    #[serde(rename = "nextAt")]
    pub next_at: Option<f64>,
    pub history: Vec<ScheduledBatchRecord>,
    #[serde(rename = "currentRunId")]
    pub current_run_id: Option<String>,
    #[serde(rename = "restUntil")]
    pub rest_until: f64,
    #[serde(rename = "localTime")]
    pub local_time: String,
}

/// Persistence interface for `DeliveryScheduler` backed by `scheduled_batches`.
pub trait ScheduleStore: Send + Sync {
    fn list_batches(&self, status: Option<&str>) -> Result<Vec<ScheduledBatchRecord>, KuraError>;
    fn claimed_ids_for_day(&self, day: &str) -> Result<HashSet<String>, KuraError>;
    fn claim_batch(
        &self,
        day: &str,
        batch: &ScheduleBatch,
        run_id: Option<&str>,
        skipped_note: Option<&str>,
    ) -> Result<bool, KuraError>;
    fn finish_batch(
        &self,
        day: &str,
        batch_id: &str,
        status: &str,
        note: &str,
        finished_at: f64,
        rest_until: f64,
    ) -> Result<(), KuraError>;
    fn max_rest_until(&self) -> Result<f64, KuraError>;
    fn run_summary(&self, run_id: &str) -> Result<Option<RunSummary>, KuraError>;
    fn attempts_today(&self) -> Result<u64, KuraError>;
    fn request_control(&self, run_id: &str, action: &str, reason: &str) -> Result<(), KuraError>;
    fn record_event(&self, run_id: Option<&str>, level: &str, kind: &str, message: &str);
}

pub type BatchLaunchFuture = Pin<Box<dyn Future<Output = Result<RunSummary, KuraError>> + Send>>;
pub type BatchLauncher =
    Arc<dyn Fn(Config, String, f64, ControlGuard) -> BatchLaunchFuture + Send + Sync>;
pub type BusyCheck = Arc<dyn Fn() -> bool + Send + Sync>;

/// Parse a `HH:MM` window bound on `date` in timezone `tz`.
pub fn window(
    batch: &ScheduleBatch,
    date: NaiveDate,
    tz: FixedOffset,
) -> Result<(DateTime<FixedOffset>, DateTime<FixedOffset>), KuraError> {
    let parse_at = |value: &str| -> Result<DateTime<FixedOffset>, KuraError> {
        let time = NaiveTime::parse_from_str(value, "%H:%M")
            .map_err(|_| KuraError::Config(format!("无效的排程时间: {value}")))?;
        let naive = date.and_time(time);
        tz.from_local_datetime(&naive)
            .single()
            .or_else(|| tz.from_local_datetime(&naive).earliest())
            .ok_or_else(|| KuraError::Config(format!("无效的本地时间: {date} {value}")))
    };
    Ok((parse_at(&batch.start)?, parse_at(&batch.end)?))
}

/// Derive the effective run config for a scheduled batch (100% parity with `scheduler.py`).
pub fn batch_config(config: &Config, batch: &ScheduleBatch) -> Config {
    let mut result = config.clone();
    result.platform = batch.platform;
    if batch.platform != config.platform {
        result.search.filters = config
            .platform_filters
            .get(&batch.platform)
            .cloned()
            .unwrap_or_default();
    }
    match batch.platform {
        Platform::Job51 => {
            // 51job delivers the online resume, optionally followed by the site default greeting.
            result.message.mode = MessageMode::Platform;
        }
        Platform::Job58 => {
            // Unattended 58 batches only deliver the resume; no greeting is typed into webim.
            result.message.mode = MessageMode::Platform;
            result.message.job58_greeting = false;
        }
        Platform::Yupao => {
            // Unattended yupao batches only initiate free chat.
            result.message.mode = MessageMode::Platform;
            result.message.yupao_send_resume = false;
        }
        _ => {}
    }
    result.run.max_sends = batch.quantity;
    // Scheduled batches use their fixed rest; keep per-job pacing unchanged.
    result.run.cooldown_seconds = (0.0, 0.0);
    result
}

fn validate_schedule_owner(config: &Config) -> Result<(), KuraError> {
    if !config.platform.supports_schedule()
        || config
            .schedule
            .batches
            .iter()
            .any(|b| !b.platform.supports_schedule())
    {
        return Err(KuraError::Config(
            "猎聘暂不支持定时排程，请在账号卡片中手动启动".into(),
        ));
    }
    if config.schedule.batches.is_empty() {
        return Err(KuraError::Config("请先添加至少一个挂机时间段".into()));
    }
    if config
        .schedule
        .batches
        .iter()
        .any(|b| b.platform != config.platform)
    {
        return Err(KuraError::Config(
            "时间段平台与账号不符，请为本账号单独配置排程".into(),
        ));
    }
    Ok(())
}

/// Validates scheduler eligibility rules before enabling or resuming.
pub fn validate_schedule_config(
    config: &Config,
    has_analyzed_resume: bool,
) -> Result<(), KuraError> {
    validate_schedule_owner(config)?;
    let mut validated = config.clone();
    validated.validate()?;
    let configs: Vec<Config> = config
        .schedule
        .batches
        .iter()
        .map(|b| batch_config(config, b))
        .collect();
    for cfg in &configs {
        if cfg.search.city.trim() == "全国" {
            match cfg.platform {
                Platform::Zhaopin => {
                    return Err(KuraError::Config("智联挂机请先在任务工作台选择具体城市".into()));
                }
                Platform::Job51 => {
                    return Err(KuraError::Config(
                        "前程无忧挂机请先在任务工作台选择具体城市".into(),
                    ));
                }
                Platform::Job58 => {
                    return Err(KuraError::Config(
                        "58同城挂机请先在任务工作台选择具体城市".into(),
                    ));
                }
                _ => {}
            }
        }
        kura_types::validate_platform(cfg)?;
    }
    if configs.iter().any(|c| c.message.mode == MessageMode::Ai) && !has_analyzed_resume {
        return Err(KuraError::Config(
            "请先上传并分析简历，再使用 AI 岗位招呼".into(),
        ));
    }
    Ok(())
}

struct SchedulerState {
    enabled: bool,
    paused: bool,
    config: Option<Config>,
    status: String,
    note: String,
    next_at: Option<f64>,
    last_now: Option<DateTime<FixedOffset>>,
    current: Option<(String, ScheduleBatch, String)>, // (day, batch, run_id)
}

#[derive(Clone)]
pub struct DeliveryScheduler {
    store: Arc<dyn ScheduleStore>,
    launch: BatchLauncher,
    busy: BusyCheck,
    clock: ClockFn,
    events: EventHub,
    power: PowerLease,
    state: Arc<Mutex<SchedulerState>>,
    loop_task: Arc<Mutex<Option<JoinHandle<()>>>>,
    current_task: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl DeliveryScheduler {
    pub fn new(
        store: Arc<dyn ScheduleStore>,
        launch: BatchLauncher,
        busy: BusyCheck,
        events: EventHub,
        clock: Option<ClockFn>,
    ) -> Self {
        Self::new_with_power(
            store,
            launch,
            busy,
            events,
            clock,
            RefCountedPowerBlocker::new().lease(),
        )
    }

    pub fn new_with_power(
        store: Arc<dyn ScheduleStore>,
        launch: BatchLauncher,
        busy: BusyCheck,
        events: EventHub,
        clock: Option<ClockFn>,
        power: PowerLease,
    ) -> Self {
        let mut note = "计划保存在本机，开启后按电脑本地时间每天执行".to_string();
        let clock = clock.unwrap_or_else(|| Arc::new(local_now));
        let now_ts = clock().timestamp_millis() as f64 / 1000.0;

        // Never replay an ambiguous claim after a crash, even if no run was created.
        if let Ok(running) = store.list_batches(Some("running")) {
            for row in running {
                let rest_until = now_ts + row.batch.rest_minutes as f64 * 60.0;
                let _ = store.finish_batch(
                    &row.day,
                    &row.batch_id,
                    "interrupted",
                    "上次运行中断，本批不自动重投；请核对投递记录",
                    now_ts,
                    rest_until,
                );
                store.record_event(
                    row.run_id.as_deref(),
                    "INFO",
                    "schedule_batch_finished",
                    "上次运行中断，本批不自动重投；请核对投递记录",
                );
                note = "上次挂机已中断，记录已保留；检查后可手动开启后续批次".into();
            }
        }

        Self {
            store,
            launch,
            busy,
            clock,
            events,
            power,
            state: Arc::new(Mutex::new(SchedulerState {
                enabled: false,
                paused: false,
                config: None,
                status: "off".into(),
                note,
                next_at: None,
                last_now: None,
                current: None,
            })),
            loop_task: Arc::new(Mutex::new(None)),
            current_task: Arc::new(Mutex::new(None)),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.state.lock().unwrap().enabled
    }

    pub fn is_paused(&self) -> bool {
        self.state.lock().unwrap().paused
    }

    pub fn is_power_blocking(&self) -> bool {
        self.power.is_active()
    }

    pub(crate) fn card_state(&self) -> (bool, bool, String, String, Option<f64>) {
        let st = self.state.lock().unwrap();
        (
            st.enabled,
            st.paused,
            st.status.clone(),
            st.note.clone(),
            st.next_at,
        )
    }

    pub fn snapshot(&self) -> SchedulerSnapshot {
        let mut history = self.store.list_batches(None).unwrap_or_default();
        for row in &mut history {
            if let Some(run_id) = &row.run_id {
                if let Ok(Some(run)) = self.store.run_summary(run_id) {
                    row.attempts = run.attempts;
                    row.sent = run.sent;
                }
            }
        }
        let rest_until = self.store.max_rest_until().unwrap_or(0.0);
        let st = self.state.lock().unwrap();
        SchedulerSnapshot {
            enabled: st.enabled,
            paused: st.paused,
            status: st.status.clone(),
            note: st.note.clone(),
            next_at: st.next_at,
            history,
            current_run_id: st.current.as_ref().map(|(_, _, id)| id.clone()),
            rest_until,
            local_time: (self.clock)().to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
        }
    }

    pub fn snapshot_value(&self) -> Value {
        serde_json::to_value(self.snapshot()).unwrap_or(Value::Null)
    }

    fn emit_changed(&self) {
        let st = self.state.lock().unwrap();
        self.events.schedule_changed(st.enabled, st.paused);
    }

    fn sync_power(&self) {
        let active = {
            let st = self.state.lock().unwrap();
            st.enabled && !st.paused
        };
        self.power.set_active(active);
    }

    /// Guard checked periodically by both scheduler ticks and active task controllers.
    pub fn guard(&self) -> Option<String> {
        let rollback_or_tz = {
            let mut st = self.state.lock().unwrap();
            if !st.enabled {
                return Some("stop".into());
            }
            if st.paused {
                return Some("pause".into());
            }
            let current = (self.clock)();
            if let Some(last) = st.last_now {
                let current_ts = current.timestamp_millis() as f64 / 1000.0;
                let last_ts = last.timestamp_millis() as f64 / 1000.0;
                if current.offset().local_minus_utc() != last.offset().local_minus_utc()
                    || current_ts < last_ts - 2.0
                {
                    true
                } else {
                    st.last_now = Some(current);
                    false
                }
            } else {
                st.last_now = Some(current);
                false
            }
        };
        if rollback_or_tz {
            self.stop("电脑时区或时间发生回拨，请检查排程后重新开启", true);
            return Some("stop".into());
        }
        None
    }

    pub fn guard_fn(&self) -> ControlGuard {
        let sched = self.clone();
        Arc::new(move || sched.guard())
    }

    pub fn enable(&self, config: &Config) -> Result<(), KuraError> {
        {
            let st = self.state.lock().unwrap();
            if st.enabled {
                return Ok(());
            }
        }
        if let Some(task) = self.loop_task.lock().unwrap().as_ref() {
            if !task.is_finished() {
                return Err(KuraError::Config("挂机正在停止，请稍后再开启".into()));
            }
        }
        validate_schedule_owner(config)?;
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|_| KuraError::Config("当前线程未关联异步运行时，无法开启挂机".into()))?;
        if (self.busy)() {
            return Err(KuraError::Config(
                "请先停止当前任务和自动回复，再开启挂机".into(),
            ));
        }
        {
            let mut st = self.state.lock().unwrap();
            st.config = Some(config.clone());
            st.enabled = true;
            st.paused = false;
            st.last_now = Some((self.clock)());
            st.status = "waiting".into();
            st.note = "挂机已开启，正在检查下一批时间".into();
        }
        self.sync_power();
        self.store.record_event(
            None,
            "INFO",
            "schedule_enabled",
            "已开启每日定时挂机；每个时间段一批",
        );
        self.emit_changed();

        let sched = self.clone();
        let join = handle.spawn(async move {
            sched.run_loop().await;
        });
        *self.loop_task.lock().unwrap() = Some(join);
        Ok(())
    }

    pub fn pause(&self) -> Result<(), KuraError> {
        let note = "挂机已暂停；时间段继续计时，错过的批次不补投".to_string();
        {
            let mut st = self.state.lock().unwrap();
            if !st.enabled {
                return Err(KuraError::Config("请先开启挂机".into()));
            }
            st.paused = true;
            st.status = "paused".into();
            st.note = note.clone();
        }
        self.sync_power();
        self.store
            .record_event(None, "INFO", "schedule_paused", &note);
        self.emit_changed();
        Ok(())
    }

    pub fn resume(&self) -> Result<(), KuraError> {
        let note = {
            let mut st = self.state.lock().unwrap();
            if !st.enabled {
                return Err(KuraError::Config("挂机已结束，请重新开启后续批次".into()));
            }
            st.paused = false;
            st.status = if st.current.is_some() {
                "running".into()
            } else {
                "waiting".into()
            };
            st.note = if st.current.is_some() {
                "继续当前批次，仍遵守原定时间段".into()
            } else {
                "挂机已继续，仍遵守原定时间段和休息时间".into()
            };
            st.note.clone()
        };
        self.sync_power();
        self.store
            .record_event(None, "INFO", "schedule_resumed", &note);
        self.emit_changed();
        Ok(())
    }

    pub fn stop(&self, reason: impl Into<String>, attention: bool) {
        let reason = reason.into();
        let loop_running = self
            .loop_task
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|h| !h.is_finished());
        let (was_enabled, current_run_id) = {
            let mut st = self.state.lock().unwrap();
            let was = st.enabled;
            st.enabled = false;
            st.paused = false;
            st.status = if attention {
                "needs_attention".into()
            } else if loop_running {
                "stopping".into()
            } else {
                "off".into()
            };
            st.note = reason.clone();
            st.next_at = None;
            (was, st.current.as_ref().map(|(_, _, id)| id.clone()))
        };
        self.sync_power();
        if let Some(run_id) = current_run_id {
            if let Ok(Some(_)) = self.store.run_summary(&run_id) {
                let _ = self.store.request_control(&run_id, "stop", &reason);
            }
        }
        if was_enabled {
            self.store.record_event(
                None,
                if attention { "WARNING" } else { "INFO" },
                "schedule_stopped",
                &reason,
            );
        }
        self.emit_changed();
    }

    pub async fn tick(&self) {
        if self.guard().is_some() {
            return;
        }
        let Some(config) = self.state.lock().unwrap().config.clone() else {
            return;
        };
        let now = (self.clock)();
        let now_ts = now.timestamp_millis() as f64 / 1000.0;
        let day = now.date_naive().to_string();
        let (Ok(done), Ok(rest)) = (
            self.store.claimed_ids_for_day(&day),
            self.store.max_rest_until(),
        ) else {
            self.stop("读取历史批次或休息时间失败，已停止排程，请先检查记录", true);
            return;
        };

        let mut batches = config.schedule.batches.clone();
        batches.sort_by(|a, b| a.start.cmp(&b.start));

        let mut choices: Vec<(f64, ScheduleBatch, DateTime<FixedOffset>)> = Vec::new();
        for batch in &batches {
            if done.contains(&batch.id) {
                continue;
            }
            let Ok((start, end)) = window(batch, now.date_naive(), *now.offset()) else {
                let _ = self.store.claim_batch(
                    &day,
                    batch,
                    None,
                    Some("时间段格式无效，本批不补投"),
                );
                continue;
            };
            if now >= end {
                let _ = self.store.claim_batch(
                    &day,
                    batch,
                    None,
                    Some("时间段已错过，本批不补投"),
                );
                continue;
            }
            let start_ts = start.timestamp_millis() as f64 / 1000.0;
            let end_ts = end.timestamp_millis() as f64 / 1000.0;
            let eligible = start_ts.max(rest);
            if eligible >= end_ts {
                let _ = self.store.claim_batch(
                    &day,
                    batch,
                    None,
                    Some("固定休息覆盖本时间段，本批不补投"),
                );
                continue;
            }
            choices.push((eligible, batch.clone(), end));
        }

        if choices.is_empty() {
            let mut upcoming: Vec<f64> = Vec::new();
            for offset in [1i64, 2i64] {
                let target_date = now.date_naive() + ChronoDuration::days(offset);
                for future in &config.schedule.batches {
                    if let Ok((start, end)) = window(future, target_date, *now.offset()) {
                        let eligible = (start.timestamp_millis() as f64 / 1000.0).max(rest);
                        if eligible < end.timestamp_millis() as f64 / 1000.0 {
                            upcoming.push(eligible);
                        }
                    }
                }
            }
            let resting = rest > now_ts;
            let mut st = self.state.lock().unwrap();
            if st.enabled {
                st.status = if resting { "resting" } else { "waiting" }.into();
                st.note = if resting {
                    "今日批次已结束，固定休息中"
                } else {
                    "今日批次已结束，等待明日计划"
                }
                .into();
                st.next_at = upcoming.into_iter().reduce(f64::min);
            }
            return;
        }

        let (eligible, batch, end) = choices
            .into_iter()
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .unwrap();
        {
            let mut st = self.state.lock().unwrap();
            st.next_at = Some(eligible);
        }
        if now_ts < eligible {
            let resting = rest > now_ts;
            let mut st = self.state.lock().unwrap();
            if st.enabled {
                st.status = if resting { "resting" } else { "waiting" }.into();
                st.note = if resting {
                    "批次已结束，固定休息中"
                } else {
                    "等待下一时间段"
                }
                .into();
            }
            return;
        }

        if let Some(limit) = config.run.daily_limit {
            let Ok(used) = self.store.attempts_today() else {
                self.stop("无法核对今日投递次数，已停止排程", true);
                return;
            };
            if used >= limit as u64 {
                let _ = self.store.claim_batch(
                    &day,
                    &batch,
                    None,
                    Some("已达到自设每日尝试上限"),
                );
                let mut st = self.state.lock().unwrap();
                if st.enabled {
                    st.status = "waiting".into();
                    st.note = "已达到每日尝试上限，今日后续批次不投递".into();
                }
                return;
            }
        }

        if (self.busy)() {
            let mut st = self.state.lock().unwrap();
            if st.enabled {
                st.status = "waiting".into();
                st.note = "等待当前操作结束；超过时间段则跳过".into();
            }
            return;
        }

        if self.guard().is_some() {
            return;
        }
        if batch.platform != config.platform {
            self.stop("时间段平台与账号不符，未启动批次", true);
            return;
        }
        let run_id = Uuid::new_v4().simple().to_string()[..12].to_string();
        match self.store.claim_batch(&day, &batch, Some(&run_id), None) {
            Ok(true) => {}
            Ok(false) => return,
            Err(_) => {
                self.stop("无法登记排程批次，已停止排程，请先检查记录", true);
                return;
            }
        }

        {
            let mut st = self.state.lock().unwrap();
            st.current = Some((day.clone(), batch.clone(), run_id.clone()));
            st.status = "running".into();
            st.note = "正在执行当前批次".into();
            st.next_at = None;
        }
        self.emit_changed();

        let effective_cfg = batch_config(&config, &batch);
        let end_ts = end.timestamp_millis() as f64 / 1000.0;
        let fut = (self.launch)(effective_cfg, run_id.clone(), end_ts, self.guard_fn());
        let outcome = fut.await;

        let finished_ts = (self.clock)().timestamp_millis() as f64 / 1000.0;
        let rest_until = finished_ts + batch.rest_minutes as f64 * 60.0;
        match outcome {
            Ok(run) => {
                let completed = run.status == "completed";
                let note = format!(
                    "尝试 {}/{} 次，确认送达 {} 次；{}",
                    run.attempts, batch.quantity, run.sent, run.note
                );
                let _ = self.store.finish_batch(
                    &day,
                    &batch.id,
                    if completed { "completed" } else { "interrupted" },
                    &note,
                    finished_ts,
                    rest_until,
                );
                self.store.record_event(
                    Some(&run_id),
                    "INFO",
                    "schedule_batch_finished",
                    &note,
                );
                if !completed && self.is_enabled() {
                    self.stop(format!("本批需要处理，已停止后续挂机：{note}"), true);
                }
            }
            Err(err) => {
                let cleaned = clean_error_text(&err.to_string());
                let note = if cleaned.is_empty() {
                    "批次执行被中断，请核对投递记录".to_string()
                } else {
                    cleaned
                };
                let _ = self.store.finish_batch(
                    &day,
                    &batch.id,
                    "interrupted",
                    &note,
                    finished_ts,
                    rest_until,
                );
                self.store.record_event(
                    Some(&run_id),
                    "INFO",
                    "schedule_batch_finished",
                    &note,
                );
                self.stop(note, true);
            }
        }

        {
            let mut st = self.state.lock().unwrap();
            st.current = None;
        }
        self.emit_changed();
    }

    async fn run_loop(&self) {
        while self.is_enabled() {
            let before = self.card_state();
            self.tick().await;
            if self.card_state() != before {
                self.emit_changed();
            }
            if self.is_enabled() {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        }
        {
            let mut st = self.state.lock().unwrap();
            if st.status == "stopping" {
                st.status = "off".into();
            }
        }
        self.sync_power();
        self.emit_changed();
    }

    pub async fn close(&self) {
        self.stop("应用退出，挂机已停止；下次打开需手动开启", false);
        let current = self.current_task.lock().unwrap().take();
        if let Some(current) = current {
            current.abort();
        }
        let handle = self.loop_task.lock().unwrap().take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
        self.power.disable();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MemScheduleStore {
        rows: Mutex<HashMap<(String, String), ScheduledBatchRecord>>,
        attempts: Mutex<u64>,
        events: Mutex<Vec<String>>,
    }

    impl MemScheduleStore {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                rows: Mutex::new(HashMap::new()),
                attempts: Mutex::new(0),
                events: Mutex::new(Vec::new()),
            })
        }
    }

    impl ScheduleStore for MemScheduleStore {
        fn list_batches(&self, status: Option<&str>) -> Result<Vec<ScheduledBatchRecord>, KuraError> {
            Ok(self
                .rows
                .lock()
                .unwrap()
                .values()
                .filter(|r| status.is_none_or(|s| r.status == s))
                .cloned()
                .collect())
        }
        fn claimed_ids_for_day(&self, day: &str) -> Result<HashSet<String>, KuraError> {
            Ok(self
                .rows
                .lock()
                .unwrap()
                .values()
                .filter(|r| r.day == day)
                .map(|r| r.batch_id.clone())
                .collect())
        }
        fn claim_batch(
            &self,
            day: &str,
            batch: &ScheduleBatch,
            run_id: Option<&str>,
            skipped_note: Option<&str>,
        ) -> Result<bool, KuraError> {
            let mut rows = self.rows.lock().unwrap();
            let key = (day.to_string(), batch.id.clone());
            if rows.contains_key(&key) {
                return Ok(false);
            }
            rows.insert(
                key,
                ScheduledBatchRecord {
                    day: day.to_string(),
                    batch_id: batch.id.clone(),
                    batch: batch.clone(),
                    status: if skipped_note.is_some() {
                        "skipped".into()
                    } else {
                        "running".into()
                    },
                    run_id: run_id.map(str::to_string),
                    note: skipped_note.unwrap_or("").into(),
                    finished_at: None,
                    rest_until: 0.0,
                    attempts: 0,
                    sent: 0,
                },
            );
            Ok(true)
        }
        fn finish_batch(
            &self,
            day: &str,
            batch_id: &str,
            status: &str,
            note: &str,
            finished_at: f64,
            rest_until: f64,
        ) -> Result<(), KuraError> {
            if let Some(row) = self
                .rows
                .lock()
                .unwrap()
                .get_mut(&(day.to_string(), batch_id.to_string()))
            {
                row.status = status.into();
                row.note = note.into();
                row.finished_at = Some(finished_at);
                row.rest_until = rest_until;
            }
            Ok(())
        }
        fn max_rest_until(&self) -> Result<f64, KuraError> {
            Ok(self
                .rows
                .lock()
                .unwrap()
                .values()
                .map(|r| r.rest_until)
                .fold(0.0, f64::max))
        }
        fn run_summary(&self, _run_id: &str) -> Result<Option<RunSummary>, KuraError> {
            Ok(None)
        }
        fn attempts_today(&self) -> Result<u64, KuraError> {
            Ok(*self.attempts.lock().unwrap())
        }
        fn request_control(&self, _run_id: &str, _action: &str, _reason: &str) -> Result<(), KuraError> {
            Ok(())
        }
        fn record_event(&self, _run_id: Option<&str>, _level: &str, kind: &str, message: &str) {
            self.events
                .lock()
                .unwrap()
                .push(format!("{kind}:{message}"));
        }
    }

    fn make_time(hour: u32, min: u32, sec: u32, offset_secs: i32) -> DateTime<FixedOffset> {
        let tz = FixedOffset::east_opt(offset_secs).unwrap();
        let date = NaiveDate::from_ymd_opt(2026, 12, 25).unwrap();
        let time = NaiveTime::from_hms_opt(hour, min, sec).unwrap();
        tz.from_local_datetime(&date.and_time(time)).unwrap()
    }

    #[test]
    fn batch_config_overrides_platform_modes() {
        let mut cfg = Config::default();
        cfg.message.mode = MessageMode::Ai;
        cfg.message.job58_greeting = true;
        cfg.run.cooldown_seconds = (30.0, 60.0);

        let b58 = ScheduleBatch {
            id: "b58".into(),
            start: "09:00".into(),
            end: "10:00".into(),
            platform: Platform::Job58,
            quantity: 12,
            rest_minutes: 30,
        };
        let derived = batch_config(&cfg, &b58);
        assert_eq!(derived.platform, Platform::Job58);
        assert_eq!(derived.message.mode, MessageMode::Platform);
        assert!(!derived.message.job58_greeting);
        assert_eq!(derived.run.max_sends, 12);
        assert_eq!(derived.run.cooldown_seconds, (0.0, 0.0));
    }

    #[test]
    fn yupao_schedule_never_inherits_an_interactive_resume_attachment() {
        let mut cfg = Config {
            platform: Platform::Yupao,
            ..Config::default()
        };
        cfg.message.yupao_send_resume = true;
        let batch = ScheduleBatch {
            id: "fish".into(),
            start: "10:00".into(),
            end: "11:00".into(),
            platform: Platform::Yupao,
            quantity: 2,
            rest_minutes: 1,
        };
        let result = batch_config(&cfg, &batch);
        assert!(!result.message.yupao_send_resume);
        assert_eq!(result.message.mode, MessageMode::Platform);
        assert!(cfg.message.yupao_send_resume);
    }

    #[test]
    fn validate_blocks_liepin_and_nationwide_cities() {
        let mut cfg = Config::default();
        cfg.schedule.batches.push(ScheduleBatch {
            id: "lp".into(),
            start: "09:00".into(),
            end: "10:00".into(),
            platform: Platform::Liepin,
            quantity: 5,
            rest_minutes: 10,
        });
        assert!(validate_schedule_config(&cfg, true)
            .unwrap_err()
            .to_string()
            .contains("猎聘"));

        cfg.schedule.batches[0].platform = Platform::Zhaopin;
        cfg.search.city = "南京".into();
        assert!(validate_schedule_config(&cfg, true)
            .unwrap_err()
            .to_string()
            .contains("平台与账号不符"));
        cfg.platform = Platform::Zhaopin;
        cfg.search.city = "全国".into();
        assert!(validate_schedule_config(&cfg, true).is_err());
        cfg.search.city = "南京".into();
        assert!(validate_schedule_config(&cfg, true).is_ok());
    }

    #[tokio::test]
    async fn clock_rollback_and_tz_change_halt_scheduler_and_release_power() {
        let clock_val = Arc::new(Mutex::new(make_time(9, 0, 10, 8 * 3600)));
        let clock: ClockFn = {
            let cv = clock_val.clone();
            Arc::new(move || *cv.lock().unwrap())
        };
        let store = MemScheduleStore::new();
        let launch: BatchLauncher = Arc::new(|_, run_id, _, _| {
            Box::pin(async move {
                Ok(RunSummary {
                    run_id,
                    status: "completed".into(),
                    attempts: 1,
                    sent: 1,
                    note: "ok".into(),
                })
            })
        });
        let sched = DeliveryScheduler::new(
            store,
            launch,
            Arc::new(|| false),
            EventHub::default(),
            Some(clock),
        );
        let mut cfg = Config::default();
        cfg.schedule.batches.push(ScheduleBatch {
            id: "b1".into(),
            start: "11:00".into(),
            end: "12:00".into(),
            platform: Platform::Boss,
            quantity: 5,
            rest_minutes: 15,
        });
        sched.enable(&cfg).unwrap();
        assert!(sched.is_power_blocking());
        sched.pause().unwrap();
        assert!(!sched.is_power_blocking());
        sched.resume().unwrap();
        assert!(sched.is_power_blocking());

        // Roll clock back >2s -> must halt and drop power blocker.
        *clock_val.lock().unwrap() = make_time(9, 0, 5, 8 * 3600);
        assert_eq!(sched.guard().as_deref(), Some("stop"));
        assert!(!sched.is_enabled());
        assert!(!sched.is_power_blocking());
        assert_eq!(sched.snapshot().status, "needs_attention");
        sched.close().await;

        // Timezone offset change must also halt.
        *clock_val.lock().unwrap() = make_time(9, 0, 10, 8 * 3600);
        sched.enable(&cfg).unwrap();
        *clock_val.lock().unwrap() = make_time(9, 0, 15, 9 * 3600);
        assert_eq!(sched.guard().as_deref(), Some("stop"));
        assert_eq!(sched.snapshot().status, "needs_attention");
        sched.close().await;
    }

    #[tokio::test]
    async fn missed_window_is_skipped_without_replay_and_rest_prevents_overlap() {
        let clock_val = Arc::new(Mutex::new(make_time(10, 5, 0, 8 * 3600)));
        let clock: ClockFn = {
            let cv = clock_val.clone();
            Arc::new(move || *cv.lock().unwrap())
        };
        let launches = Arc::new(AtomicUsize::new(0));
        let store = MemScheduleStore::new();
        let launch: BatchLauncher = {
            let l = launches.clone();
            Arc::new(move |_, run_id, _, _| {
                l.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    Ok(RunSummary {
                        run_id,
                        status: "completed".into(),
                        attempts: 2,
                        sent: 2,
                        note: "完成".into(),
                    })
                })
            })
        };
        let sched = DeliveryScheduler::new(
            store.clone(),
            launch,
            Arc::new(|| false),
            EventHub::default(),
            Some(clock),
        );
        let mut cfg = Config::default();
        cfg.schedule.batches = vec![
            ScheduleBatch {
                id: "missed".into(),
                start: "08:00".into(),
                end: "09:00".into(),
                platform: Platform::Boss,
                quantity: 5,
                rest_minutes: 30,
            },
            ScheduleBatch {
                id: "active".into(),
                start: "10:00".into(),
                end: "11:00".into(),
                platform: Platform::Boss,
                quantity: 5,
                rest_minutes: 60,
            },
        ];
        {
            let mut st = sched.state.lock().unwrap();
            st.config = Some(cfg);
            st.enabled = true;
            st.last_now = Some(make_time(10, 5, 0, 8 * 3600));
        }
        sched.tick().await;
        assert_eq!(launches.load(Ordering::SeqCst), 1);
        let rows = store.list_batches(None).unwrap();
        let missed = rows.iter().find(|r| r.batch_id == "missed").unwrap();
        assert_eq!(missed.status, "skipped");
        let active = rows.iter().find(|r| r.batch_id == "active").unwrap();
        assert_eq!(active.status, "completed");
        assert!(active.rest_until > make_time(10, 5, 0, 8 * 3600).timestamp() as f64);

        // Second tick on same day never replays claimed batches.
        sched.tick().await;
        assert_eq!(launches.load(Ordering::SeqCst), 1);
        sched.close().await;
    }

    #[test]
    fn crash_recovery_marks_running_batches_interrupted() {
        let store = MemScheduleStore::new();
        let batch = ScheduleBatch {
            id: "b1".into(),
            start: "09:00".into(),
            end: "10:00".into(),
            platform: Platform::Boss,
            quantity: 5,
            rest_minutes: 10,
        };
        store.claim_batch("2026-12-25", &batch, Some("oldrun"), None).unwrap();
        let _sched = DeliveryScheduler::new(
            store.clone(),
            Arc::new(|_, id, _, _| {
                Box::pin(async move {
                    Ok(RunSummary {
                        run_id: id,
                        status: "completed".into(),
                        attempts: 0,
                        sent: 0,
                        note: String::new(),
                    })
                })
            }),
            Arc::new(|| false),
            EventHub::default(),
            None,
        );
        let rows = store.list_batches(None).unwrap();
        assert_eq!(rows[0].status, "interrupted");
    }
}
