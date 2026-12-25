//! Broadcast event hub for pushing live `TaskEvent` updates to desktop UI / CLI listeners.

use chrono::Utc;
use kura_types::{Platform, RunMode, TaskEvent};
use tokio::sync::broadcast;

const DEFAULT_CAPACITY: usize = 512;

/// Cheaply cloneable Tokio broadcast hub eliminating UI polling.
#[derive(Clone)]
pub struct EventHub {
    tx: broadcast::Sender<TaskEvent>,
}

impl Default for EventHub {
    fn default() -> Self {
        Self::new(DEFAULT_CAPACITY)
    }
}

impl EventHub {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(16));
        Self { tx }
    }

    pub fn sender(&self) -> broadcast::Sender<TaskEvent> {
        self.tx.clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<TaskEvent> {
        self.tx.subscribe()
    }

    pub fn emit(&self, event: TaskEvent) {
        // Ignore SendError when no subscriber is currently attached.
        let _ = self.tx.send(event);
    }

    pub fn log(
        &self,
        run_id: Option<&str>,
        level: &str,
        kind: &str,
        job_id: Option<&str>,
        message: impl Into<String>,
    ) {
        self.emit(TaskEvent::Log {
            time: Utc::now().to_rfc3339(),
            run_id: run_id.map(str::to_string),
            level: level.to_string(),
            kind: kind.to_string(),
            job_id: job_id.map(str::to_string),
            message: message.into(),
        });
    }

    pub fn run_started(&self, run_id: &str, mode: RunMode, platform: Platform) {
        self.emit(TaskEvent::RunStarted {
            run_id: run_id.to_string(),
            mode,
            platform,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run_updated(
        &self,
        run_id: &str,
        status: &str,
        scanned: u64,
        matched: u64,
        sent: u64,
        skipped: u64,
        errors: u64,
        note: impl Into<String>,
    ) {
        self.emit(TaskEvent::RunUpdated {
            run_id: run_id.to_string(),
            status: status.to_string(),
            scanned,
            matched,
            sent,
            skipped,
            errors,
            note: note.into(),
        });
    }

    pub fn run_finished(&self, run_id: &str, status: &str, note: impl Into<String>) {
        self.emit(TaskEvent::RunFinished {
            run_id: run_id.to_string(),
            status: status.to_string(),
            note: note.into(),
        });
    }

    pub fn progress(
        &self,
        run_id: &str,
        phase: &str,
        current: u64,
        total: Option<u64>,
        message: impl Into<String>,
    ) {
        self.emit(TaskEvent::Progress {
            run_id: run_id.to_string(),
            phase: phase.to_string(),
            current,
            total,
            message: message.into(),
        });
    }

    pub fn schedule_changed(&self, enabled: bool, paused: bool) {
        self.emit(TaskEvent::ScheduleChanged { enabled, paused });
    }

    pub fn auto_reply_changed(
        &self,
        enabled: bool,
        platform: Platform,
        status: &str,
        note: impl Into<String>,
    ) {
        self.emit(TaskEvent::AutoReplyChanged {
            enabled,
            platform,
            status: status.to_string(),
            note: note.into(),
        });
    }

    pub fn reply_updated(&self, job_id: &str, status: &str, note: impl Into<String>) {
        self.emit(TaskEvent::ReplyUpdated {
            job_id: job_id.to_string(),
            status: status.to_string(),
            note: note.into(),
        });
    }

    pub fn config_saved(&self, platform: Platform) {
        self.emit(TaskEvent::ConfigSaved { platform });
    }

    pub fn resume_updated(&self, revision: impl Into<String>) {
        self.emit(TaskEvent::ResumeUpdated {
            revision: revision.into(),
        });
    }
}
