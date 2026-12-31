use crate::config::{Config, LlmConfig};
use crate::error::{KuraError, SendResult};
use crate::models::Job;
use crate::platforms::Platform;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpotlightMode {
    Idle,
    Target,
    Click,
    Pulse,
    Clear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CaptureEvent {
    pub seq: u64,
    pub req: u64,
    pub doc: u64,
    pub kind: String,
    pub payload: Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserTabInfo {
    pub id: String,
    pub platform: Platform,
    pub url: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
    #[serde(default = "default_supported")]
    pub supported: bool,
    #[serde(default)]
    pub id: String,
}

fn default_supported() -> bool {
    true
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ConversationData {
    pub fingerprint: String,
    #[serde(rename = "replyKey")]
    pub reply_key: String,
    pub messages: Vec<ChatMessage>,
    #[serde(rename = "canReply")]
    pub can_reply: bool,
    pub reason: String,
    #[serde(default)]
    pub extra: serde_json::Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct InboxEntry {
    pub job_id: String,
    pub contact_id: String,
    pub title: String,
    pub company: String,
    pub recruiter: String,
    #[serde(default)]
    pub preview: String,
    #[serde(default)]
    pub unread: bool,
    #[serde(default)]
    pub job: Option<Job>,
    #[serde(default)]
    pub extra: serde_json::Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmModelInfo {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owned_by: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeProfile {
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub target_roles: Vec<String>,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub highlights: Vec<String>,
    #[serde(default)]
    pub extra: serde_json::Map<String, Value>,
}

#[async_trait]
pub trait PageHandle: Send + Sync {
    fn id(&self) -> &str;
    fn platform(&self) -> Platform;
    /// Called only after the platform adapter has verified this live page.
    fn report_authenticated(&self) {}
    async fn url(&self) -> Result<String, KuraError>;
    async fn title(&self) -> Result<String, KuraError>;
    async fn is_closed(&self) -> bool;
    async fn goto(&self, url: &str) -> Result<(), KuraError>;
    async fn reload(&self) -> Result<(), KuraError>;
    async fn go_back(&self) -> Result<(), KuraError>;
    async fn go_forward(&self) -> Result<(), KuraError>;
    async fn evaluate(&self, script: &str) -> Result<Value, KuraError>;
    async fn evaluate_with_arg(&self, script: &str, arg: Value) -> Result<Value, KuraError>;
    async fn click(&self, x: f64, y: f64, button: MouseButton) -> Result<(), KuraError>;
    async fn click_guarded(&self, target_token: &str, x: f64, y: f64) -> Result<(), KuraError>;
    async fn hover(&self, x: f64, y: f64) -> Result<(), KuraError>;
    async fn wheel(&self, x: f64, y: f64, delta_x: f64, delta_y: f64) -> Result<(), KuraError>;
    async fn insert_text(&self, text: &str) -> Result<(), KuraError>;
    async fn press_key(&self, key: &str, modifiers: &[&str]) -> Result<(), KuraError>;
    async fn screenshot(&self) -> Result<Vec<u8>, KuraError>;
    async fn show(&self) -> Result<(), KuraError>;
    async fn close(&self) -> Result<(), KuraError>;
    async fn set_viewport(&self, rect: Rect) -> Result<(), KuraError>;
    async fn set_zoom(&self, factor: f64) -> Result<(), KuraError>;
    async fn highlight(
        &self,
        mode: SpotlightMode,
        rect: Option<Rect>,
        point: Option<(f64, f64)>,
    ) -> Result<(), KuraError>;
    async fn cookies(&self, urls: &[String]) -> Result<Value, KuraError>;
    async fn reset_capture(&self, channel: &str) -> Result<bool, KuraError>;
    async fn read_capture(&self, channel: &str, after_seq: u64) -> Result<Vec<CaptureEvent>, KuraError>;
}

#[async_trait]
pub trait BrowserDriver: Send + Sync {
    async fn primary(&self, platform: Platform) -> Result<Arc<dyn PageHandle>, KuraError>;
    async fn new_page(&self, platform: Platform) -> Result<Arc<dyn PageHandle>, KuraError>;
    async fn active_page(&self) -> Option<Arc<dyn PageHandle>>;
    async fn set_viewport(&self, rect: Rect) -> Result<(), KuraError>;
    async fn list_tabs(&self) -> Result<Vec<BrowserTabInfo>, KuraError>;
    async fn highlight(
        &self,
        mode: SpotlightMode,
        rect: Option<Rect>,
        point: Option<(f64, f64)>,
    ) -> Result<(), KuraError>;
    async fn im_read(
        &self,
        platform: Platform,
        action: &str,
        params: Value,
    ) -> Result<Value, KuraError>;
    async fn im_greet(&self, platform: Platform, params: Value) -> Result<Value, KuraError>;
    async fn im_reply(&self, platform: Platform, params: Value) -> Result<Value, KuraError>;
    async fn close_all(&self) -> Result<(), KuraError>;
}

#[async_trait]
pub trait LlmProvider: Send + Sync {
    async fn test_models(
        &self,
        llm_config: &LlmConfig,
        request_id: &str,
    ) -> Result<Vec<LlmModelInfo>, KuraError>;

    async fn analyze_resume(
        &self,
        llm_config: &LlmConfig,
        resume_text: &str,
        request_id: &str,
    ) -> Result<ResumeProfile, KuraError>;

    async fn generate_greeting(
        &self,
        llm_config: &LlmConfig,
        payload: Value,
        request_id: &str,
    ) -> Result<Value, KuraError>;

    async fn classify_job(
        &self,
        llm_config: &LlmConfig,
        payload: Value,
        request_id: &str,
    ) -> Result<Value, KuraError>;

    async fn generate_reply(
        &self,
        llm_config: &LlmConfig,
        payload: Value,
        request_id: &str,
    ) -> Result<Value, KuraError>;

    fn cancel(&self, request_id: &str);
}

#[async_trait]
pub trait PlatformAdapter: Send + Sync {
    fn platform(&self) -> Platform;

    fn is_list_bound(&self) -> bool {
        false
    }

    async fn ensure_logged_in(
        &self,
        page: &dyn PageHandle,
        timeout_secs: u32,
    ) -> Result<(), KuraError>;

    async fn search(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        keyword: &str,
    ) -> Result<(), KuraError>;

    async fn iter_jobs(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        keyword: &str,
    ) -> Result<Vec<Job>, KuraError>;

    /// Advance only if the site can verify another result set without contacting anyone.
    async fn next_results(
        &self,
        _page: &dyn PageHandle,
        _config: &Config,
    ) -> Result<bool, KuraError> {
        Ok(false)
    }

    async fn inspect_job(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<Job, KuraError>;

    async fn preflight(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<(), KuraError>;

    async fn greet(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        message: Option<&str>,
        config: &Config,
    ) -> Result<SendResult, KuraError>;

    /// Optional operation after the primary result is durably recorded.
    async fn post_delivery(
        &self, _page: &dyn PageHandle, _job: &Job, _config: &Config,
    ) -> Result<SendResult, KuraError> {
        Err(KuraError::ContactNotStarted("平台未配置投递后操作".into()))
    }

    async fn verify_approved_job(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<(), KuraError>;

    async fn delivery_receipt(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        expected: Option<&str>,
        config: &Config,
    ) -> Result<SendResult, KuraError>;

    async fn read_conversation(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<ConversationData, KuraError>;

    async fn send_custom(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        text: &str,
        config: &Config,
    ) -> Result<SendResult, KuraError>;

    async fn inbox_scan(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        limit: usize,
    ) -> Result<Vec<InboxEntry>, KuraError>;

    async fn diagnostics(&self, page: &dyn PageHandle) -> Result<Value, KuraError>;

    async fn cleanup(&self, page: &dyn PageHandle) -> Result<(), KuraError>;
}
