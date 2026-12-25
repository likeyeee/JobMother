pub mod accounts;
pub mod config;
pub mod error;
pub mod models;
pub mod platforms;
pub mod traits;

pub use accounts::{
    account_webview_prefix, collect_override_keys, deep_merge_json, reconcile_login_state,
    remove_json_paths, validate_account_id, AccountEvent, AccountId, AccountMeta, AccountRegistry,
    BatchAccountResult, LoginProbeSource, LoginState, LoginTransition, DEFAULT_IDLE_UNLOAD_MINUTES,
    DEFAULT_LLM_MAX_CONCURRENCY, DEFAULT_MAX_CONCURRENT_RUNS, DEFAULT_REGISTRY_VERSION,
    DEFAULT_SOFT_CONCURRENT_WARNING,
};

pub use config::{
    data_dir, dump_config, filter_path, load_config, migrate_desktop_config, parse_config_value,
    render_message, validate_platform, yupao_occupations, AutoReplyConfig, BrowserChannel,
    BrowserConfig, BusinessConfig, Config, LiepinTransport, LlmConfig, MatchConfig, MatchMode,
    MessageConfig, MessageMode, RunConfig, ScheduleBatch, ScheduleConfig, SearchConfig,
    UnknownSalaryPolicy, ALLOWED_FILTER_KEYS, DEFAULT_SYSTEM_PROMPT, JOB51_FILTERS, JOB58_FILTERS,
    LEGACY_TITLE_WORDS, PREVIOUS_SYSTEM_PROMPT, YUPAO_FILTERS,
};
pub use error::{KuraError, RunMode, SendResult, SendStatus, SkipCode, TaskEvent};
pub use models::{canonical_job_url, has_pua_glyphs, readable_salary, salary_range, Job};
pub use platforms::{allowed_url, is_chrome_platform, platform_for_url, Platform, PlatformInfo};
pub use traits::{
    BrowserDriver, BrowserTabInfo, CaptureEvent, ChatMessage, ConversationData, InboxEntry,
    LlmModelInfo, LlmProvider, MouseButton, PageHandle, PlatformAdapter, Rect, ResumeProfile,
    SpotlightMode,
};
