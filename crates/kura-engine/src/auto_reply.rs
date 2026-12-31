//! Serialized inbox scan & opt-in auto-reply workflow. Never auto-resumes on restart.

use crate::control::Controller;
use crate::event_hub::EventHub;
use crate::replies::{generate_reply, send_reply_counted, ReplyStore};
use chrono::Utc;
use kura_types::error::clean_error_text;
use kura_types::{
    Config, ConversationData, InboxEntry, Job, KuraError, LlmProvider, Platform, PlatformAdapter,
    PageHandle,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AutoReplyState {
    pub status: String,
    pub note: String,
    pub platform: Platform,
    #[serde(rename = "lastScanAt")]
    pub last_scan_at: Option<String>,
    #[serde(rename = "nextScanAt")]
    pub next_scan_at: Option<String>,
    pub scanned: u64,
    pub pending: u64,
    pub sent: u64,
    pub errors: u64,
    #[serde(rename = "totalSent")]
    pub total_sent: u64,
    pub job: Option<Job>,
}

impl Default for AutoReplyState {
    fn default() -> Self {
        Self {
            status: "off".into(),
            note: "未开启".into(),
            platform: Platform::Boss,
            last_scan_at: None,
            next_scan_at: None,
            scanned: 0,
            pending: 0,
            sent: 0,
            errors: 0,
            total_sent: 0,
            job: None,
        }
    }
}

/// Extended store hook for auto-reply deduplication and counters.
pub trait AutoReplyStore: ReplyStore {
    fn reply_record_exists(
        &self,
        job_id: &str,
        fingerprint: &str,
        key: &str,
    ) -> Result<bool, KuraError>;
    fn auto_reply_check(
        &self,
        job_id: &str,
        key: &str,
    ) -> Result<Option<(String, String)>, KuraError>;
    fn reset_auto_failures(&self, platform: Platform) -> Result<(), KuraError>;
    fn attempts_today(&self) -> Result<u64, KuraError>;
    #[allow(clippy::too_many_arguments)]
    fn update_run_counts(
        &self,
        run_id: &str,
        scanned: u64,
        matched: u64,
        sent: u64,
        skipped: u64,
        errors: u64,
        attempts: u64,
        note: &str,
    ) -> Result<(), KuraError>;
    #[allow(clippy::too_many_arguments)]
    fn finish_run(
        &self,
        run_id: &str,
        status: &str,
        note: &str,
        scanned: u64,
        matched: u64,
        sent: u64,
        skipped: u64,
        errors: u64,
    ) -> Result<(), KuraError>;
}

#[derive(Clone, Debug, Default)]
pub struct CycleSummary {
    pub status: String,
    pub note: String,
    pub scanned: u64,
    pub matched: u64,
    pub sent: u64,
    pub skipped: u64,
    pub errors: u64,
    pub attempts: u64,
}

#[derive(Clone)]
pub struct AutoReplyWorkflow {
    store: Arc<dyn AutoReplyStore>,
    llm: Arc<dyn LlmProvider>,
    events: EventHub,
    state: Arc<Mutex<AutoReplyState>>,
    layout_skips: Arc<Mutex<HashMap<(String, String), String>>>,
}

impl AutoReplyWorkflow {
    pub fn new(
        store: Arc<dyn AutoReplyStore>,
        llm: Arc<dyn LlmProvider>,
        events: EventHub,
    ) -> Self {
        Self {
            store,
            llm,
            events,
            state: Arc::new(Mutex::new(AutoReplyState::default())),
            layout_skips: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn state(&self, platform: Platform) -> AutoReplyState {
        let st = self.state.lock().unwrap().clone();
        if st.platform != platform {
            return AutoReplyState {
                platform,
                ..Default::default()
            };
        }
        st
    }

    pub fn set_status(&self, enabled: bool, platform: Platform, status: &str, note: &str, next_scan_at: Option<String>) {
        {
            let mut st = self.state.lock().unwrap();
            st.platform = platform;
            st.status = status.into();
            st.note = note.into();
            st.next_scan_at = next_scan_at;
        }
        self.events.auto_reply_changed(enabled, platform, status, note);
    }

    pub fn prepare(&self, platform: Platform) {
        {
            let mut st = self.state.lock().unwrap();
            if st.platform != platform {
                st.last_scan_at = None;
                st.scanned = 0;
                st.pending = 0;
                st.sent = 0;
            }
            st.platform = platform;
            st.total_sent = 0;
            st.errors = 0;
            st.job = None;
        }
        self.layout_skips.lock().unwrap().clear();
        let _ = self.store.reset_auto_failures(platform);
    }

    pub fn clear_layout_skips(&self) {
        self.layout_skips.lock().unwrap().clear();
    }

    fn record_check(
        &self,
        run_id: &str,
        job: &Job,
        context: &ConversationData,
        status: &str,
        note: &str,
        level: &str,
    ) {
        let key = if context.reply_key.is_empty() {
            &context.fingerprint
        } else {
            &context.reply_key
        };
        let prev = self.store.auto_reply_check(&job.job_id, key).ok().flatten();
        let _ = self.store.record_auto_check(&job.job_id, context, status, note);
        let prev_matches = prev
            .as_ref()
            .is_some_and(|(s, n)| s == status && n == note);
        if !prev_matches {
            self.store.record_event(
                Some(run_id),
                level,
                &format!("auto_{status}"),
                note,
                Some(&job.job_id),
            );
        }
    }

    fn entry_key(entry: &InboxEntry) -> (String, String) {
        let sig = entry
            .extra
            .get("signature")
            .and_then(|v| v.as_str())
            .unwrap_or(&entry.preview)
            .to_string();
        let token = if !entry.contact_id.is_empty() {
            entry.contact_id.clone()
        } else {
            entry.job_id.clone()
        };
        (token, sig)
    }

    fn entry_has_draft(entry: &InboxEntry) -> bool {
        entry
            .extra
            .get("hasDraft")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    fn entry_job(platform: Platform, entry: &InboxEntry) -> Option<Job> {
        if let Some(job) = &entry.job {
            return Some(job.clone());
        }
        if entry.job_id.is_empty() {
            return None;
        }
        let mut job = Job::new(&entry.job_id, &entry.title, &entry.company, "");
        job.platform = platform;
        job.recruiter = entry.recruiter.clone();
        job.reply_contact_id = entry.contact_id.clone();
        Some(job)
    }

    pub async fn cycle(
        &self,
        config: &Config,
        adapter: &dyn PlatformAdapter,
        page: &dyn PageHandle,
        control: &Controller,
        run_id: &str,
        scan_only: bool,
    ) -> CycleSummary {
        self.cycle_for(config, adapter, page, control, run_id, scan_only, None)
            .await
    }

    /// A selected, confirmed application may be reopened even when the site's
    /// inbox supplies a contact token but no public posting ID.
    #[allow(clippy::too_many_arguments)]
    pub async fn cycle_for(
        &self,
        config: &Config,
        adapter: &dyn PlatformAdapter,
        page: &dyn PageHandle,
        control: &Controller,
        run_id: &str,
        scan_only: bool,
        target: Option<&Job>,
    ) -> CycleSummary {
        let mut summary = CycleSummary::default();
        let mut current: Option<(Job, ConversationData)> = None;
        let mut detail = String::new();

        {
            let mut st = self.state.lock().unwrap();
            if st.platform != config.platform {
                st.total_sent = 0;
                st.last_scan_at = None;
                self.layout_skips.lock().unwrap().clear();
            }
            st.platform = config.platform;
            st.status = "scanning".into();
            st.note = "正在扫描网站会话…".into();
            st.next_scan_at = None;
            st.scanned = 0;
            st.pending = 0;
            st.sent = 0;
            st.errors = 0;
            st.job = None;
        }
        self.events.auto_reply_changed(
            !scan_only,
            config.platform,
            "scanning",
            "正在扫描网站会话…",
        );
        self.store.record_event(
            Some(run_id),
            "INFO",
            "auto_scan",
            if scan_only {
                "开始只读扫描待回复会话"
            } else {
                "开始检查待回复会话"
            },
            None,
        );

        let result: Result<(), KuraError> = async {
            control.checkpoint().await?;
            let entries = if let Some(job) = target {
                if job.platform != config.platform || job.job_id.is_empty() || job.title.is_empty()
                {
                    return Err(KuraError::Config("当前会话与所选账号或职位不符".into()));
                }
                vec![InboxEntry {
                    job_id: job.job_id.clone(),
                    title: job.title.clone(),
                    company: job.company.clone(),
                    recruiter: job.recruiter.clone(),
                    job: Some(job.clone()),
                    ..Default::default()
                }]
            } else {
                adapter.inbox_scan(page, config, 100).await?
            };
            let mut visited: HashSet<(String, String)> = HashSet::new();

            for entry in entries {
                control.checkpoint().await?;
                let key = Self::entry_key(&entry);
                if !visited.insert(key.clone()) {
                    continue;
                }
                summary.scanned += 1;
                let check_note = format!("正在检查 {} · {}", entry.company, entry.recruiter);
                {
                    let mut st = self.state.lock().unwrap();
                    st.scanned = summary.scanned;
                    st.note = check_note.clone();
                }
                let _ = self.store.update_run_counts(
                    run_id,
                    summary.scanned,
                    summary.matched,
                    summary.sent,
                    summary.skipped,
                    summary.errors,
                    summary.attempts,
                    &check_note,
                );

                if self.layout_skips.lock().unwrap().contains_key(&key) {
                    summary.skipped += 1;
                    continue;
                }
                if Self::entry_has_draft(&entry) {
                    let note = format!("{} · {}：网页已有草稿，保留给本人处理", entry.company, entry.recruiter);
                    self.layout_skips.lock().unwrap().insert(key, note.clone());
                    self.store.record_event(Some(run_id), "INFO", "auto_skipped", &note, None);
                    summary.skipped += 1;
                    continue;
                }

                let Some(job) = Self::entry_job(config.platform, &entry) else {
                    summary.skipped += 1;
                    continue;
                };
                let context = match adapter.read_conversation(page, &job, config).await {
                    Ok(ctx) => ctx,
                    Err(err @ KuraError::NeedsAttention(_)) => return Err(err),
                    Err(err @ KuraError::StopRequested(_)) => return Err(err),
                    Err(err) if target.is_some() => return Err(err),
                    Err(err) => {
                        let cleaned = clean_error_text(&err.to_string());
                        let note = format!("{} · {}：{cleaned}", entry.company, entry.recruiter);
                        if !cleaned.contains("列表已更新") {
                            self.layout_skips.lock().unwrap().insert(key, note.clone());
                        }
                        self.store.record_event(Some(run_id), "WARNING", "auto_skipped", &note, Some(&job.job_id));
                        summary.errors += 1;
                        summary.skipped += 1;
                        continue;
                    }
                };

                self.store.mark_reply_contact(&job)?;
                self.store.save_reply_conversation(&job, &context)?;
                current = Some((job.clone(), context.clone()));
                self.state.lock().unwrap().job = Some(job.clone());

                if !context.can_reply {
                    detail = context.reason.clone();
                    self.record_check(run_id, &job, &context, "skipped", &context.reason, "INFO");
                    summary.skipped += 1;
                    current = None;
                    continue;
                }
                if let Err(err) = self.store.check_reply_pending(&job.job_id) {
                    if !matches!(err, KuraError::Config(_)) {
                        return Err(err);
                    }
                    detail = err.clean_message();
                    self.record_check(
                        run_id,
                        &job,
                        &context,
                        "skipped",
                        &clean_error_text(&err.to_string()),
                        "WARNING",
                    );
                    summary.skipped += 1;
                    current = None;
                    continue;
                }
                let dedupe_key = if context.reply_key.is_empty() {
                    &context.fingerprint
                } else {
                    &context.reply_key
                };
                if let Some((status, _)) = self.store.auto_reply_check(&job.job_id, dedupe_key)? {
                    if status == "manual" {
                        detail = "这轮消息需要本人处理，未重新生成或发送".into();
                        summary.skipped += 1;
                        current = None;
                        continue;
                    }
                    let retry_generation = status == "failed"
                        && target.is_some()
                        && !self.store.reply_record_exists(
                            &job.job_id,
                            &context.fingerprint,
                            dedupe_key,
                        )?;
                    if !retry_generation
                        && matches!(status.as_str(), "generating" | "sent" | "failed")
                    {
                        detail = match status.as_str() {
                            "sent" => "同一轮消息已有送达记录，未重复回复",
                            "generating" => "这轮消息正在处理，未重复生成",
                            _ => "这轮消息需要本人处理，请核对之前的记录",
                        }
                        .into();
                        summary.skipped += 1;
                        current = None;
                        continue;
                    }
                }

                if config.auto_reply.ask_only {
                    if let Err(err) = crate::replies::validate_job_inquiry(&context, None) {
                        detail = err.clean_message();
                        self.record_check(run_id, &job, &context, "manual", &detail, "INFO");
                        summary.skipped += 1;
                        current = None;
                        continue;
                    }
                }
                summary.matched += 1;
                self.state.lock().unwrap().pending = summary.matched;
                self.record_check(
                    run_id,
                    &job,
                    &context,
                    "pending",
                    "发现招聘方发来、本人尚未回复的消息",
                    "INFO",
                );
                if scan_only {
                    current = None;
                    continue;
                }

                if self
                    .store
                    .find_draft_reply(&job.job_id, &context.fingerprint)?
                    .is_some()
                {
                    detail = "此会话已有本地草稿，未覆盖或发送".into();
                    self.record_check(run_id, &job, &context, "skipped", &detail, "INFO");
                    summary.skipped += 1;
                    current = None;
                    continue;
                }
                if let Some(limit) = config
                    .run
                    .daily_limit
                    .filter(|_| !config.auto_reply.independent_quota)
                {
                    if self.store.attempts_today()? >= limit as u64 {
                        // Keep the unprocessed turn pending for a later explicit check.
                        current = None;
                        return Err(KuraError::NeedsAttention(
                            "今日发送上限（含投递和回复）已达到，自动回复已停止".into(),
                        ));
                    }
                }

                // Burst settle: wait so back-to-back recruiter messages arrive as one turn.
                control.sleep(config.auto_reply.settle_seconds).await?;
                let stable = adapter.read_conversation(page, &job, config).await?;
                if stable.fingerprint != context.fingerprint || !stable.can_reply {
                    detail = "会话已变化，未生成或发送，请重新检查".into();
                    self.record_check(run_id, &job, &context, "superseded", &detail, "INFO");
                    summary.skipped += 1;
                    self.store.record_event(
                        Some(run_id),
                        "INFO",
                        "auto_waiting_messages",
                        "收到连续新消息，留待下轮稳定后生成",
                        Some(&job.job_id),
                    );
                    current = None;
                    continue;
                }

                self.record_check(run_id, &job, &context, "generating", "正在生成完整回复", "INFO");
                self.set_status(
                    true,
                    config.platform,
                    "generating",
                    &format!("正在为 {} 生成回复", job.company),
                    None,
                );
                let record = match generate_reply(
                    self.store.as_ref(),
                    self.llm.as_ref(),
                    adapter,
                    page,
                    &job,
                    &context,
                    config,
                    control,
                    run_id,
                    "auto",
                )
                .await
                {
                    Ok(rec) => rec,
                    Err(KuraError::NeedsAttention(note))
                        if config.auto_reply.ask_only && note.contains("本人") =>
                    {
                        // A deliberate handoff must not be retried as a failed model call.
                        detail = note;
                        self.record_check(run_id, &job, &context, "manual", &detail, "INFO");
                        summary.skipped += 1;
                        current = None;
                        continue;
                    }
                    Err(KuraError::ConversationChanged(msg)) => {
                        detail = msg.clone();
                        summary.skipped += 1;
                        self.record_check(run_id, &job, &context, "superseded", &msg, "INFO");
                        current = None;
                        continue;
                    }
                    Err(err @ KuraError::StopRequested(_)) => return Err(err),
                    Err(err) => {
                        let cleaned = clean_error_text(&err.to_string());
                        self.record_check(run_id, &job, &context, "failed", &cleaned, "WARNING");
                        current = None;
                        return Err(KuraError::NeedsAttention(cleaned));
                    }
                };

                control.checkpoint().await?;
                self.set_status(
                    true,
                    config.platform,
                    "sending",
                    &format!("正在核对并回复 {}", job.company),
                    None,
                );
                match send_reply_counted(
                    self.store.as_ref(),
                    adapter,
                    page,
                    &job,
                    &record,
                    &record.message,
                    config,
                    control,
                    run_id,
                    &mut summary.attempts,
                )
                .await
                {
                    Ok(_) => {}
                    Err(KuraError::ConversationChanged(msg)) => {
                        detail = msg.clone();
                        summary.skipped += 1;
                        self.record_check(run_id, &job, &context, "superseded", &msg, "INFO");
                        current = None;
                        continue;
                    }
                    Err(err @ KuraError::StopRequested(_)) => return Err(err),
                    Err(err @ KuraError::NeedsAttention(_)) => return Err(err),
                    Err(err) if target.is_some() => return Err(err),
                    Err(err) => {
                        let cleaned = clean_error_text(&err.to_string());
                        self.record_check(run_id, &job, &context, "failed", &cleaned, "WARNING");
                        summary.errors += 1;
                        current = None;
                        continue;
                    }
                }
                self.record_check(run_id, &job, &context, "sent", "完整回复已确认送达", "INFO");
                summary.sent += 1;
                {
                    let mut st = self.state.lock().unwrap();
                    st.sent = summary.sent;
                    st.total_sent += 1;
                }
                current = None;
                if target.is_some() {
                    // Keep the newly sent text in the same, verified conversation.
                    // A refresh failure must never downgrade a confirmed receipt.
                    if let Ok(latest) = adapter.read_conversation(page, &job, config).await {
                        if latest
                            .messages
                            .iter()
                            .any(|m| m.role == "assistant" && m.content == record.message)
                        {
                            let _ = self.store.save_reply_conversation(&job, &latest);
                        }
                    }
                } else {
                    control.delay(config.run.action_delay).await?;
                }
            }
            Ok(())
        }
        .await;

        let _ = self.store.update_run_counts(
            run_id,
            summary.scanned,
            summary.matched,
            summary.sent,
            summary.skipped,
            summary.errors,
            summary.attempts,
            &summary.note,
        );
        match result {
            Ok(()) => {
                let mut note = format!(
                    "本轮检查 {} 个会话，发现 {} 轮待回复消息{}",
                    summary.scanned,
                    summary.matched,
                    if scan_only {
                        "；只读扫描已完成".to_string()
                    } else {
                        format!("，已送达 {} 条", summary.sent)
                    }
                );
                if target.is_some() && !detail.trim().is_empty() {
                    note.push('。');
                    note.push_str(&detail);
                }
                summary.status = "completed".into();
                summary.note = note.clone();
                {
                    let mut st = self.state.lock().unwrap();
                    st.status = if scan_only { "ready" } else { "waiting" }.into();
                    st.note = note.clone();
                    st.last_scan_at = Some(Utc::now().to_rfc3339());
                    st.errors = summary.errors;
                    st.job = None;
                }
                let _ = self.store.finish_run(
                    run_id,
                    "completed",
                    &note,
                    summary.scanned,
                    summary.matched,
                    summary.sent,
                    summary.skipped,
                    summary.errors,
                );
                self.store.record_event(Some(run_id), "INFO", "auto_scan_complete", &note, None);
                self.events.auto_reply_changed(
                    !scan_only,
                    config.platform,
                    if scan_only { "ready" } else { "waiting" },
                    &note,
                );
            }
            Err(KuraError::StopRequested(_)) | Err(KuraError::WindowEnded(_)) => {
                let note = "自动回复操作已停止；已提交但回执不明的消息不会自动重发".to_string();
                summary.status = "stopped".into();
                summary.note = note.clone();
                if let Some((job, ctx)) = current {
                    self.record_check(
                        run_id,
                        &job,
                        &ctx,
                        "failed",
                        "操作已停止，后续未继续发送",
                        "INFO",
                    );
                }
                self.set_status(false, config.platform, "off", &note, None);
                let _ = self.store.finish_run(
                    run_id,
                    "stopped",
                    &note,
                    summary.scanned,
                    summary.matched,
                    summary.sent,
                    summary.skipped,
                    summary.errors,
                );
            }
            Err(err) => {
                let note = clean_error_text(&err.to_string());
                summary.errors += 1;
                summary.status = "needs_attention".into();
                summary.note = note.clone();
                if let Some((job, ctx)) = current {
                    self.record_check(run_id, &job, &ctx, "failed", &note, "WARNING");
                }
                {
                    let mut st = self.state.lock().unwrap();
                    st.status = "needs_attention".into();
                    st.note = note.clone();
                    st.errors = summary.errors;
                    st.next_scan_at = None;
                }
                let _ = self.store.finish_run(
                    run_id,
                    "needs_attention",
                    &note,
                    summary.scanned,
                    summary.matched,
                    summary.sent,
                    summary.skipped,
                    summary.errors,
                );
                self.store.record_event(Some(run_id), "WARNING", "auto_error", &note, None);
                self.events
                    .auto_reply_changed(false, config.platform, "needs_attention", &note);
            }
        }
        summary
    }
}
