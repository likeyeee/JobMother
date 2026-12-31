//! Thin adapter bridging `Arc<kura_storage::Store>` to engine workflow traits.

use crate::auto_reply::AutoReplyStore;
use crate::control::ControlBackend;
use crate::event_hub::EventHub;
use crate::replies::{ReplyRecord, ReplyStore};
use crate::scheduler::{RunSummary, ScheduleStore, ScheduledBatchRecord};
use kura_storage::store::{RunPatch, ScheduledBatchRow};
use kura_storage::Store;
use kura_types::{ConversationData, Job, KuraError, Platform, ScheduleBatch};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::Arc;

#[derive(Clone)]
pub struct StorageBackend {
    store: Arc<Store>,
    events: Option<EventHub>,
}

impl StorageBackend {
    pub fn new(store: Arc<Store>) -> Self {
        Self {
            store,
            events: None,
        }
    }

    pub(crate) fn with_events(store: Arc<Store>, events: EventHub) -> Self {
        Self {
            store,
            events: Some(events),
        }
    }

    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    fn value_to_reply_record(value: &Value) -> Result<ReplyRecord, KuraError> {
        let get_str = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let id = get_str("id");
        if id.is_empty() {
            return Err(KuraError::Storage("回复记录缺少 id".into()));
        }
        Ok(ReplyRecord {
            id,
            job_id: get_str("job_id"),
            context_hash: get_str("context_hash"),
            status: get_str("status"),
            model: get_str("model"),
            message: get_str("message"),
            source: get_str("source"),
            note: get_str("note"),
        })
    }

    fn row_to_scheduled_record(row: ScheduledBatchRow) -> Option<ScheduledBatchRecord> {
        let batch: ScheduleBatch = serde_json::from_value(row.batch).ok()?;
        Some(ScheduledBatchRecord {
            day: row.day,
            batch_id: row.batch_id,
            batch,
            status: row.status,
            run_id: row.run_id,
            note: row.note,
            finished_at: row.finished_at,
            rest_until: row.rest_until,
            attempts: 0,
            sent: 0,
        })
    }
}

impl ControlBackend for StorageBackend {
    fn control_signal(&self, run_id: &str) -> Result<String, KuraError> {
        self.store.control(run_id)
    }

    fn run_note(&self, run_id: &str) -> Result<String, KuraError> {
        Ok(self
            .store
            .run(run_id)?
            .map(|r| r.note)
            .unwrap_or_default())
    }

    fn set_run_status(&self, run_id: &str, status: &str) -> Result<(), KuraError> {
        let prior = if self.events.is_some() {
            self.store.run(run_id)?
        } else {
            None
        };
        self.store.update_run(
            run_id,
            &RunPatch {
                status: Some(status.to_string()),
                ..Default::default()
            },
        )?;
        // A paused task has no next job event to refresh the UI. Emit the
        // transition at the checkpoint that actually acknowledged the request.
        if let (Some(events), Some(run)) = (&self.events, prior.filter(|r| r.status != status)) {
            events.run_updated(
                run_id,
                status,
                run.scanned.max(0) as u64,
                run.matched.max(0) as u64,
                run.sent.max(0) as u64,
                run.skipped.max(0) as u64,
                run.errors.max(0) as u64,
                if status == "paused" {
                    "任务已暂停"
                } else {
                    "任务已继续"
                },
            );
        }
        Ok(())
    }
}

impl ScheduleStore for StorageBackend {
    fn list_batches(&self, status: Option<&str>) -> Result<Vec<ScheduledBatchRecord>, KuraError> {
        let rows = self.store.scheduled_batches(status, 100)?;
        Ok(rows
            .into_iter()
            .filter_map(Self::row_to_scheduled_record)
            .collect())
    }

    fn claimed_ids_for_day(&self, day: &str) -> Result<HashSet<String>, KuraError> {
        Ok(self
            .store
            .scheduled_batches_for_day(day)?
            .into_iter()
            .collect())
    }

    fn claim_batch(
        &self,
        day: &str,
        batch: &ScheduleBatch,
        run_id: Option<&str>,
        skipped_note: Option<&str>,
    ) -> Result<bool, KuraError> {
        let data = serde_json::to_value(batch)
            .map_err(|e| KuraError::Storage(format!("批次序列化失败: {e}")))?;
        Ok(self
            .store
            .scheduled_batch_claim(day, &batch.id, &data, run_id, skipped_note)?
            .is_some())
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
        self.store
            .scheduled_batch_finish(day, batch_id, status, note, finished_at, rest_until)
    }

    fn max_rest_until(&self) -> Result<f64, KuraError> {
        self.store.scheduled_batch_rest_until()
    }

    fn run_summary(&self, run_id: &str) -> Result<Option<RunSummary>, KuraError> {
        Ok(self.store.run(run_id)?.map(|r| RunSummary {
            run_id: r.run_id,
            status: r.status,
            attempts: r.attempts.max(0) as u64,
            sent: r.sent.max(0) as u64,
            note: r.note,
        }))
    }

    fn attempts_today(&self) -> Result<u64, KuraError> {
        Ok(self.store.attempts_today()? as u64)
    }

    fn request_control(&self, run_id: &str, action: &str, reason: &str) -> Result<(), KuraError> {
        self.store.request_control(run_id, action, reason)
    }

    fn record_event(&self, run_id: Option<&str>, level: &str, kind: &str, message: &str) {
        let _ = self.store.record_event(run_id, level, kind, message, None);
    }
}

impl ReplyStore for StorageBackend {
    fn confirmed_reply_texts(&self, job_id: &str) -> Result<Vec<String>, KuraError> {
        self.store.confirmed_reply_texts(job_id)
    }

    fn check_reply_pending(&self, job_id: &str) -> Result<(), KuraError> {
        self.store.check_reply_pending(job_id)
    }

    fn reply_job(&self, job_id: &str) -> Result<Job, KuraError> {
        self.store.reply_job(job_id)
    }

    fn get_reply(&self, reply_id: &str) -> Result<ReplyRecord, KuraError> {
        let val = self.store.reply(reply_id)?;
        Self::value_to_reply_record(&val)
    }

    fn find_draft_reply(
        &self,
        job_id: &str,
        context_hash: &str,
    ) -> Result<Option<ReplyRecord>, KuraError> {
        self.store.draft_reply(job_id, context_hash)?
            .as_ref()
            .map(Self::value_to_reply_record)
            .transpose()
    }

    fn save_reply_draft(
        &self,
        reply_id: &str,
        job_id: &str,
        context: &ConversationData,
        model: &str,
        message: &str,
        source: &str,
        usage: Option<&Value>,
    ) -> Result<ReplyRecord, KuraError> {
        let ctx_val = serde_json::to_value(context)
            .map_err(|e| KuraError::Storage(format!("会话序列化失败: {e}")))?;
        let val = self
            .store
            .save_reply(reply_id, job_id, &ctx_val, model, message, source, usage)?;
        Self::value_to_reply_record(&val)
    }

    fn reserve_reply(
        &self,
        reply_id: &str,
        run_id: &str,
        message: &str,
        daily_limit: Option<u32>,
        independent_quota: bool,
    ) -> Result<(), KuraError> {
        self.store.reserve_reply_with_quota(
            reply_id,
            run_id,
            message,
            daily_limit.map(|v| v as usize),
            independent_quota,
        )
    }

    fn settle_reply(&self, reply_id: &str, status: &str, note: &str) -> Result<(), KuraError> {
        self.store.settle_reply(reply_id, status, note)
    }

    fn resolve_reply(&self, reply_id: &str, status: &str, note: &str) -> Result<(), KuraError> {
        self.store.resolve_reply(reply_id, status, note)
    }

    fn mark_reply_contact(&self, job: &Job) -> Result<(), KuraError> {
        self.store.mark_reply_contact(job)
    }

    fn save_reply_conversation(
        &self,
        job: &Job,
        context: &ConversationData,
    ) -> Result<String, KuraError> {
        let ctx_val = serde_json::to_value(context)
            .map_err(|e| KuraError::Storage(format!("会话序列化失败: {e}")))?;
        Ok(self
            .store
            .save_reply_conversation(job, &ctx_val)?
            .unwrap_or_default())
    }

    fn record_auto_check(
        &self,
        job_id: &str,
        context: &ConversationData,
        status: &str,
        note: &str,
    ) -> Result<(), KuraError> {
        let ctx_val = serde_json::to_value(context)
            .map_err(|e| KuraError::Storage(format!("会话序列化失败: {e}")))?;
        self.store.record_auto_check(job_id, &ctx_val, status, note)
    }

    fn record_event(
        &self,
        run_id: Option<&str>,
        level: &str,
        kind: &str,
        message: &str,
        job_id: Option<&str>,
    ) {
        let _ = self.store.record_event(run_id, level, kind, message, job_id);
    }
}

impl AutoReplyStore for StorageBackend {
    fn reply_record_exists(
        &self,
        job_id: &str,
        fingerprint: &str,
        key: &str,
    ) -> Result<bool, KuraError> {
        self.store.reply_record_exists(job_id, fingerprint, key)
    }

    fn auto_reply_check(
        &self,
        job_id: &str,
        key: &str,
    ) -> Result<Option<(String, String)>, KuraError> {
        let Some(val) = self.store.auto_reply_check(job_id, key)? else {
            return Ok(None);
        };
        let status = val
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let note = val
            .get("note")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        Ok(Some((status, note)))
    }

    fn reset_auto_failures(&self, platform: Platform) -> Result<(), KuraError> {
        self.store.reset_auto_failures(Some(platform.as_str()))
    }

    fn attempts_today(&self) -> Result<u64, KuraError> {
        Ok(self.store.attempts_today()? as u64)
    }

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
    ) -> Result<(), KuraError> {
        self.store.update_run(
            run_id,
            &RunPatch {
                scanned: Some(scanned as i64),
                matched: Some(matched as i64),
                sent: Some(sent as i64),
                skipped: Some(skipped as i64),
                errors: Some(errors as i64),
                attempts: Some(attempts as i64),
                note: Some(note.to_string()),
                ..Default::default()
            },
        )
    }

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
    ) -> Result<(), KuraError> {
        let _ = self.store.update_run(
            run_id,
            &RunPatch {
                scanned: Some(scanned as i64),
                matched: Some(matched as i64),
                sent: Some(sent as i64),
                skipped: Some(skipped as i64),
                errors: Some(errors as i64),
                ..Default::default()
            },
        );
        self.store.finish_run(run_id, status, note)
    }
}
