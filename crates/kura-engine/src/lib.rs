//! `kura-engine`: Async Tokio orchestration engine for OpenKura.
//!
//! Includes cooperative cancellation/pause/deadline control, approved-job scoping,
//! full multi-mode task runner, daily batch scheduler with OS power-save blocking,
//! manual & auto-reply workflows, broadcast event hub, and the unified in-process
//! `KuraService` facade used by both `kura-desktop` and `kura-cli`.

pub mod accounts;
pub mod approved_jobs;
pub mod auto_reply;
pub mod control;
pub mod event_hub;
pub mod power;
pub mod replies;
pub mod runner;
pub mod scheduler;
pub mod service;
pub mod store_adapter;

pub use accounts::{
    migrate_legacy_if_needed, migrate_legacy_profile_dir, AccountAdapterFactory,
    AccountBrowserFactory, AccountManager, ThrottledLlmProvider,
};
pub use approved_jobs::{
    assert_approved_metadata, description_hash, prepare_approved_jobs, public_job_url,
    validate_allowed_job_ids, ApprovedJob,
};
pub use auto_reply::{AutoReplyState, AutoReplyStore, AutoReplyWorkflow, CycleSummary};
pub use control::{controlled_request, ControlBackend, ControlGuard, Controller, DeliveryFinishGuard};
pub use event_hub::EventHub;
pub use power::{PowerBlocker, PowerLease, RefCountedPowerBlocker};
pub use replies::{
    generate_reply, reply_context_diagnostic, reply_message_relation, reply_request_config,
    reply_unsupported, send_reply, ReplyRecord, ReplyState, ReplyStore, ReplyWorkflow,
    AUTO_REPLY_PLATFORMS, REPLY_FACT_POLICY, REPLY_PLATFORMS,
};
pub use runner::{run_task, RunOptions, Runner};
pub use scheduler::{
    batch_config, local_now, validate_schedule_config, window, BatchLauncher, BusyCheck, ClockFn,
    DeliveryScheduler, RunSummary, ScheduleStore, ScheduledBatchRecord, SchedulerSnapshot,
};
pub use service::{AdapterFactory, KuraService};
pub use store_adapter::StorageBackend;
