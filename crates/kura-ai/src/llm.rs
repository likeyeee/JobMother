//! Open-source BYOK OpenAI-compatible AI client (`LlmProvider`).
//!
//! Zero proprietary cloud URLs or hidden keys. Supports DeepSeek, OpenCode Go, OpenAI,
//! OpenRouter, Ollama/LM Studio (localhost HTTP), and any OpenAI-compatible `/v1` or root endpoint.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use kura_types::config::LlmConfig;
use kura_types::error::KuraError;
use kura_types::traits::{LlmModelInfo, LlmProvider, ResumeProfile as TypesResumeProfile};
use regex::Regex;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use crate::greeting::{
    build_greeting_messages, build_reply_messages, parse_zhaopin_greeting_draft,
    reply_request_config, validate_greeting_evidence, validate_zhaopin_greeting,
};
use crate::prompts::{RESUME_ANALYZE_PROMPT, JOB_REVIEW_POLICY};
use crate::resume::{ResumeProfile, MAX_TEXT_CHARS};
use crate::review::{classify_job_with_client, REVIEW_TIMEOUT_SECS};

pub const DEFAULT_BASE_URL: &str = "https://api.deepseek.com";
pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
pub const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 600;
const KEYRING_SERVICE: &str = "open-kura";
const KEYRING_ACCOUNT: &str = "llm-api-key";
const LOCAL_KEY_FILENAME: &str = "llm-key.local";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyStatus {
    pub configured: bool,
    pub source: String,
    pub secure_storage: bool,
}

/// Manages BYOK API keys via env var, OS keyring (Windows/macOS), or portable local file.
#[derive(Clone, Debug)]
pub struct KeyStore {
    data_dir: PathBuf,
    use_keyring: bool,
    override_key: Option<String>,
}

impl KeyStore {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            use_keyring: cfg!(any(windows, target_os = "macos")),
            override_key: None,
        }
    }

    /// Disable OS keyring access (useful for portable mode or unit tests).
    pub fn without_keyring(mut self) -> Self {
        self.use_keyring = false;
        self
    }

    /// Use an in-memory API key directly (useful for CLI overrides or tests).
    pub fn with_override_key(mut self, key: Option<String>) -> Self {
        self.override_key = key;
        self
    }

    fn local_file(&self) -> PathBuf {
        self.data_dir.join(LOCAL_KEY_FILENAME)
    }

    pub fn validate_api_key(value: &str) -> Result<String, KuraError> {
        let trimmed = value.trim();
        let valid = (12..=512).contains(&trimmed.len())
            && trimmed.bytes().all(|b| (0x21..=0x7e).contains(&b));
        if !valid {
            return Err(KuraError::Ai(
                "请填写有效的 API Key（12–512 个非空白字符）".into(),
            ));
        }
        Ok(trimmed.to_string())
    }

    fn read_env(api_key_env: Option<&str>) -> Option<(String, String)> {
        let name = api_key_env
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("KURA_LLM_API_KEY");
        std::env::var(name)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .map(|v| (v, format!("env:{name}")))
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn keyring_get() -> Option<String> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT).ok()?;
        entry
            .get_password()
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    fn keyring_get() -> Option<String> {
        None
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn keyring_set(key: &str) -> Result<(), KuraError> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
            .map_err(|_| KuraError::Ai("系统密钥存储不可用，请解锁系统钥匙串后重试".into()))?;
        entry
            .set_password(key)
            .map_err(|_| KuraError::Ai("API Key 写入系统密钥存储失败".into()))
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    fn keyring_set(_key: &str) -> Result<(), KuraError> {
        Err(KuraError::Ai("当前平台未启用系统钥匙串".into()))
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn keyring_delete() {
        if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT) {
            let _ = entry.delete_credential();
        }
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    fn keyring_delete() {}

    fn read_local_file(&self) -> Option<String> {
        let content = std::fs::read_to_string(self.local_file()).ok()?;
        let trimmed = content.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }

    pub fn load_key(&self, api_key_env: Option<&str>) -> Option<(String, String)> {
        if let Some(k) = &self.override_key {
            let trimmed = k.trim();
            if !trimmed.is_empty() {
                return Some((trimmed.to_string(), "override".into()));
            }
        }
        if let Some(pair) = Self::read_env(api_key_env) {
            return Some(pair);
        }
        if self.use_keyring {
            if let Some(k) = Self::keyring_get() {
                return Some((k, "keyring".into()));
            }
        }
        self.read_local_file().map(|k| (k, "local_file".into()))
    }

    pub fn status(&self, api_key_env: Option<&str>) -> KeyStatus {
        match self.load_key(api_key_env) {
            Some((_, source)) => KeyStatus {
                configured: true,
                secure_storage: matches!(source.as_str(), "keyring") || source.starts_with("env:"),
                source,
            },
            None => KeyStatus {
                configured: false,
                source: "none".into(),
                secure_storage: self.use_keyring,
            },
        }
    }

    pub fn save_key(&self, raw: &str) -> Result<KeyStatus, KuraError> {
        let key = Self::validate_api_key(raw)?;
        if self.use_keyring && Self::keyring_set(&key).is_ok() {
            let _ = std::fs::remove_file(self.local_file());
            return Ok(KeyStatus {
                configured: true,
                source: "keyring".into(),
                secure_storage: true,
            });
        }
        std::fs::create_dir_all(&self.data_dir)
            .map_err(|_| KuraError::Ai("无法创建本地数据目录保存 API Key".into()))?;
        let path = self.local_file();
        let tmp = path.with_extension(format!("{}.tmp", Uuid::new_v4().simple()));
        let write_res = (|| -> std::io::Result<()> {
            std::fs::write(&tmp, key.as_bytes())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
            }
            std::fs::rename(&tmp, &path)?;
            Ok(())
        })();
        if write_res.is_err() {
            let _ = std::fs::remove_file(&tmp);
            return Err(KuraError::Ai("API Key 保存失败，请检查目录权限".into()));
        }
        Ok(KeyStatus {
            configured: true,
            source: "local_file".into(),
            secure_storage: false,
        })
    }

    pub fn remove_key(&self) -> KeyStatus {
        if self.use_keyring {
            Self::keyring_delete();
        }
        let _ = std::fs::remove_file(self.local_file());
        KeyStatus {
            configured: false,
            source: "none".into(),
            secure_storage: self.use_keyring,
        }
    }
}

/// Validate and normalize an OpenAI-compatible `base_url`.
/// Returns `(normalized_url_without_trailing_slash, is_localhost, host_lowercase)`.
pub fn resolve_base_url(configured: Option<&str>) -> Result<(String, bool, String), KuraError> {
    let env_url = std::env::var("KURA_LLM_BASE_URL").ok();
    let raw = configured
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| env_url.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or(DEFAULT_BASE_URL);
    let parsed = Url::parse(raw)
        .map_err(|_| KuraError::Ai("API Base URL 无效，请填写合法的 HTTPS 地址".into()))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(KuraError::Ai("API Base URL 不能包含用户名或密码".into()));
    }
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let is_localhost = matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1" | "[::1]");
    match parsed.scheme() {
        "https" => {}
        "http" if is_localhost => {}
        "http" => {
            return Err(KuraError::Ai(
                "API Base URL 非本机地址必须使用 HTTPS".into(),
            ));
        }
        _ => {
            return Err(KuraError::Ai(
                "API Base URL 仅支持 HTTPS（本机 Ollama 等可使用 HTTP）".into(),
            ));
        }
    }
    Ok((raw.trim_end_matches('/').to_string(), is_localhost, host))
}

pub fn is_valid_model_id(model: &str) -> bool {
    static MODEL_RE: OnceLock<Regex> = OnceLock::new();
    MODEL_RE
        .get_or_init(|| Regex::new(r"^[a-zA-Z0-9._:/-]{1,100}$").expect("valid model regex"))
        .is_match(model)
}

fn is_opencode_host(host: &str) -> bool {
    host == "opencode.ai" || host.ends_with(".opencode.ai")
}

fn supports_thinking_disabled(provider: &str, host: &str) -> bool {
    provider.eq_ignore_ascii_case("deepseek")
        || host == "api.deepseek.com"
        || is_opencode_host(host)
}

fn status_error_message(status: u16) -> &'static str {
    match status {
        400 => "AI 请求参数无效，请检查模型名称和配置",
        401 => "API Key 无效，请重新配置密钥",
        402 => "账户余额不足，请前往对应模型平台处理",
        403 => "模型服务拒绝访问，请检查账户权限",
        404 => "模型或接口不可用，请刷新模型列表",
        422 => "模型服务无法处理当前参数，请检查模型配置",
        429 => "AI 请求过于频繁，请稍后手动重试",
        500 => "AI 服务异常，请稍后手动重试",
        503 => "AI 服务繁忙，请稍后手动重试",
        _ => "AI 请求失败，请稍后手动重试",
    }
}

pub struct CompletedChat {
    pub message: String,
    pub usage: Map<String, Value>,
    pub finish_reason: String,
}

/// Extract safe token usage counters from an OpenAI-compatible JSON response.
pub fn extract_usage(result: &Value) -> Map<String, Value> {
    let mut usage = Map::new();
    if let Some(obj) = result.get("usage").and_then(Value::as_object) {
        for key in ["prompt_tokens", "completion_tokens", "total_tokens"] {
            if let Some(n) = obj.get(key).and_then(Value::as_u64) {
                usage.insert(key.to_string(), json!(n));
            }
        }
    }
    usage
}

/// Verify an OpenAI-compatible completion stopped cleanly without tool calls or truncation.
pub fn parse_completed_chat(result: &Value, label: &str) -> Result<CompletedChat, KuraError> {
    let choice = result
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_object)
        .ok_or_else(|| {
            KuraError::Ai(format!("AI 返回的{label}数据格式无效，请稍后手动重试"))
        })?;
    let finish_reason = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .unwrap_or("");
    let has_tool_calls = choice
        .get("message")
        .and_then(|m| m.get("tool_calls"))
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    if finish_reason != "stop" || has_tool_calls {
        return Err(KuraError::Ai(format!(
            "AI 未完整结束{label}（可能达到模型服务上限或被中断），全文未发送，请查看日志后重试"
        )));
    }
    let content = choice
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if content.is_empty() {
        return Err(KuraError::Ai(format!(
            "AI {label}为空，请调整内容后重新生成"
        )));
    }
    Ok(CompletedChat {
        message: content.to_string(),
        usage: extract_usage(result),
        finish_reason: finish_reason.to_string(),
    })
}

struct PendingGuard {
    map: Arc<Mutex<HashMap<String, CancellationToken>>>,
    id: String,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.map.lock() {
            guard.remove(&self.id);
        }
    }
}

/// Pure open-source BYOK OpenAI-compatible client implementing [`LlmProvider`].
#[derive(Clone)]
pub struct OpenAiCompatClient {
    http: reqwest::Client,
    keys: KeyStore,
    timeout: Duration,
    pending: Arc<Mutex<HashMap<String, CancellationToken>>>,
}

impl OpenAiCompatClient {
    pub fn new(keys: KeyStore) -> Result<Self, KuraError> {
        Self::with_timeout(keys, Duration::from_secs(DEFAULT_REQUEST_TIMEOUT_SECS))
    }

    pub fn with_timeout(keys: KeyStore, timeout: Duration) -> Result<Self, KuraError> {
        let http = reqwest::Client::builder()
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| KuraError::Ai("无法初始化 HTTP 客户端".into()))?;
        Ok(Self {
            http,
            keys,
            timeout,
            pending: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub fn key_store(&self) -> &KeyStore {
        &self.keys
    }

    /// Execute an HTTP GET or POST against `{base_url}{route}` with streaming 16 MiB cap,
    /// request-scoped cancellation, redirect refusal, and zero upstream error-body leakage.
    pub async fn request_json(
        &self,
        llm_config: &LlmConfig,
        request_id: &str,
        route: &str,
        body: Option<&Value>,
        timeout_override: Option<Duration>,
    ) -> Result<Value, KuraError> {
        let (base_url, is_localhost, host) = resolve_base_url(llm_config.base_url.as_deref())?;
        let key_opt = self.keys.load_key(llm_config.api_key_env.as_deref());
        if key_opt.is_none() && !is_localhost {
            return Err(KuraError::Ai(
                "请先在模型配置中保存 API Key 或设置环境变量 KURA_LLM_API_KEY".into(),
            ));
        }

        let token = CancellationToken::new();
        let id = if request_id.is_empty() {
            Uuid::new_v4().simple().to_string()
        } else {
            request_id.to_string()
        };
        if let Ok(mut map) = self.pending.lock() {
            map.insert(id.clone(), token.clone());
        }
        let _guard = PendingGuard {
            map: Arc::clone(&self.pending),
            id: id.clone(),
        };

        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some((key, _)) = key_opt {
            let auth_val = HeaderValue::from_str(&format!("Bearer {key}"))
                .map_err(|_| KuraError::Ai("API Key 包含非法请求头字符".into()))?;
            headers.insert(AUTHORIZATION, auth_val);
        }
        if is_opencode_host(&host) {
            if let Ok(v) = HeaderValue::from_str(&format!("ses_{id}")) {
                headers.insert("x-opencode-session", v);
            }
            if let Ok(v) = HeaderValue::from_str(&format!("req_{}", Uuid::new_v4())) {
                headers.insert("x-opencode-request", v);
            }
        }

        let endpoint = format!("{base_url}{route}");
        let builder = match body {
            Some(payload) => self.http.post(&endpoint).headers(headers).json(payload),
            None => self.http.get(&endpoint).headers(headers),
        };
        let timeout = timeout_override.unwrap_or(self.timeout);

        let fut = async {
            let mut resp = builder
                .send()
                .await
                .map_err(|_| KuraError::Ai("无法连接 AI 服务，请检查网络与 Base URL 后重试".into()))?;
            let status = resp.status();
            if !status.is_success() {
                return Err(KuraError::Ai(status_error_message(status.as_u16()).into()));
            }
            let mut buf = Vec::new();
            while let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|_| KuraError::Ai("读取 AI 响应失败，请稍后手动重试".into()))?
            {
                if buf.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                    return Err(KuraError::Ai("AI 响应过大，请减少上下文后重试".into()));
                }
                buf.extend_from_slice(&chunk);
            }
            serde_json::from_slice::<Value>(&buf)
                .map_err(|_| KuraError::Ai("AI 返回了无效数据，请稍后手动重试".into()))
        };

        tokio::select! {
            _ = token.cancelled() => {
                Err(KuraError::StopRequested("AI 请求已取消".into()))
            }
            res = tokio::time::timeout(timeout, fut) => {
                match res {
                    Ok(inner) => inner,
                    Err(_) => Err(KuraError::Ai("AI 分析或生成超时，请稍后手动重试".into())),
                }
            }
        }
    }

    pub fn build_chat_body(
        &self,
        llm_config: &LlmConfig,
        messages: Value,
        temperature: f64,
        json_mode: bool,
    ) -> Result<Value, KuraError> {
        let (_, _, host) = resolve_base_url(llm_config.base_url.as_deref())?;
        let mut body = Map::new();
        body.insert("model".into(), json!(llm_config.model));
        body.insert("messages".into(), messages);
        body.insert("temperature".into(), json!(temperature));
        body.insert("stream".into(), json!(false));
        if json_mode {
            body.insert("response_format".into(), json!({ "type": "json_object" }));
        }
        if supports_thinking_disabled(&llm_config.provider, &host) {
            body.insert("thinking".into(), json!({ "type": "disabled" }));
        }
        Ok(Value::Object(body))
    }

    /// Analyze resume text returning the strict 4-field legacy [`ResumeProfile`] and token usage.
    pub async fn analyze_resume_strict(
        &self,
        llm_config: &LlmConfig,
        resume_text: &str,
        request_id: &str,
    ) -> Result<(ResumeProfile, Map<String, Value>), KuraError> {
        validate_model_params(llm_config)?;
        if resume_text.trim().is_empty() || resume_text.chars().count() > MAX_TEXT_CHARS {
            return Err(KuraError::Ai("模型配置或简历正文无效".into()));
        }
        let user_content = serde_json::to_string(&json!({ "resumeText": resume_text }))
            .map_err(|_| KuraError::Ai("简历正文序列化失败".into()))?;
        let messages = json!([
            { "role": "system", "content": RESUME_ANALYZE_PROMPT },
            { "role": "user", "content": user_content },
        ]);
        let body = self.build_chat_body(llm_config, messages, 0.2, true)?;
        let raw = self
            .request_json(llm_config, request_id, "/chat/completions", Some(&body), None)
            .await?;
        let done = parse_completed_chat(&raw, "简历分析")?;
        let mut profile = ResumeProfile::from_model_json(&done.message)
            .map_err(|e| KuraError::Ai(e.to_string()))?;
        profile.ground_suggestions(resume_text);
        Ok((profile, done.usage))
    }
}

pub(crate) fn validate_model_params(llm_config: &LlmConfig) -> Result<(), KuraError> {
    if !is_valid_model_id(&llm_config.model)
        || !llm_config.temperature.is_finite()
        || !(0.0..=2.0).contains(&llm_config.temperature)
    {
        return Err(KuraError::Ai("模型名称或温度配置无效".into()));
    }
    Ok(())
}

/// Losslessly convert [`ResumeProfile`] into `kura_types::traits::ResumeProfile`.
pub fn to_types_profile(profile: &ResumeProfile) -> TypesResumeProfile {
    let mut extra = Map::new();
    extra.insert("experiences".into(), json!(profile.experiences));
    extra.insert("strengths".into(), json!(profile.strengths));
    extra.insert("match_terms".into(), json!(profile.match_terms));
    let mut highlights = profile.experiences.clone();
    highlights.extend(profile.strengths.iter().cloned());
    TypesResumeProfile {
        summary: profile.summary.clone(),
        target_roles: profile.target_roles.clone(),
        skills: profile.skills.clone(),
        highlights,
        extra,
    }
}

/// Convert `kura_types::traits::ResumeProfile` back into [`ResumeProfile`].
pub fn from_types_profile(profile: &TypesResumeProfile) -> Result<ResumeProfile, KuraError> {
    let experiences = profile
        .extra
        .get("experiences")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_else(|| profile.highlights.clone());
    let strengths = profile
        .extra
        .get("strengths")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    ResumeProfile {
        summary: profile.summary.clone(),
        skills: profile.skills.clone(),
        target_roles: profile.target_roles.clone(),
        match_terms: profile.extra.get("match_terms").and_then(Value::as_array).into_iter()
            .flatten().filter_map(Value::as_str).map(str::to_owned).collect(),
        experiences,
        strengths,
    }
    .validate_and_normalize()
    .map_err(|e| KuraError::Ai(e.to_string()))
}

#[async_trait]
impl LlmProvider for OpenAiCompatClient {
    async fn test_models(
        &self,
        llm_config: &LlmConfig,
        request_id: &str,
    ) -> Result<Vec<LlmModelInfo>, KuraError> {
        let raw = self
            .request_json(
                llm_config,
                request_id,
                "/models",
                None,
                Some(Duration::from_secs(30)),
            )
            .await?;
        let data = raw
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| KuraError::Ai("模型列表格式不正确".into()))?;
        let mut seen = HashSet::new();
        let mut models = Vec::new();
        for item in data {
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            if is_valid_model_id(id) && seen.insert(id.to_string()) {
                models.push(LlmModelInfo {
                    id: id.to_string(),
                    owned_by: item
                        .get("owned_by")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                });
            }
        }
        if models.is_empty() {
            return Err(KuraError::Ai("服务未返回可用模型".into()));
        }
        Ok(models)
    }

    async fn analyze_resume(
        &self,
        llm_config: &LlmConfig,
        resume_text: &str,
        request_id: &str,
    ) -> Result<TypesResumeProfile, KuraError> {
        let (profile, _) = self
            .analyze_resume_strict(llm_config, resume_text, request_id)
            .await?;
        Ok(to_types_profile(&profile))
    }

    async fn generate_greeting(
        &self,
        llm_config: &LlmConfig,
        payload: Value,
        request_id: &str,
    ) -> Result<Value, KuraError> {
        validate_model_params(llm_config)?;
        let job = payload
            .get("job")
            .ok_or_else(|| KuraError::Ai("缺少岗位资料，未生成招呼".into()))?;
        if payload["question_only"] == true {
            let instructions = payload["instructions"].as_str().unwrap_or_default();
            let mut messages = crate::greeting::question_messages(job, instructions)?;
            for attempt in 0..2 {
                let body = self.build_chat_body(llm_config, messages.clone(), 0.2, true)?;
                let raw = self
                    .request_json(
                        llm_config,
                        request_id,
                        "/chat/completions",
                        Some(&body),
                        None,
                    )
                    .await?;
                let done = parse_completed_chat(&raw, "岗位提问")?;
                let choice = serde_json::from_str::<Value>(&done.message).unwrap_or(Value::Null);
                match crate::greeting::job_question(job["description"].as_str().unwrap_or_default(), &choice) {
                    Ok(msg) => return Ok(json!({"message":msg,
                        "evidence":{"topic":choice["topic"],"angle":choice["angle"]},
                        "usage":done.usage, "finishReason":done.finish_reason})),
                    Err(e) if attempt==1 => return Err(e),
                    Err(_) => messages.as_array_mut().expect("question messages").insert(1,
                        json!({"role":"system","content":"上次没有匹配原文，请直接选取 literalTopics 中的原词。如为空，再选取职位原文中的连续短语。"})),
                }
            }
            return Err(KuraError::Ai("岗位提问未获得有效依据".into()));
        }
        let resume_obj = payload
            .get("resume")
            .ok_or_else(|| KuraError::Ai("请先分析简历并检查模型与招呼配置".into()))?;
        let resume_text = resume_obj
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| KuraError::Ai("缺少简历正文".into()))?;
        let profile_val = resume_obj
            .get("profile")
            .ok_or_else(|| KuraError::Ai("请先分析简历并检查模型与招呼配置".into()))?;
        let profile = ResumeProfile::from_model_json(&profile_val.to_string())
            .map_err(|e| KuraError::Ai(e.to_string()))?;
        let instructions = payload
            .get("instructions")
            .and_then(Value::as_str)
            .unwrap_or("");
        let platform = job.get("platform").and_then(Value::as_str).unwrap_or("boss");
        let grounded = platform == "zhaopin";

        let messages = build_greeting_messages(
            &llm_config.system_prompt,
            job,
            resume_text,
            &profile,
            instructions,
            grounded,
        )?;
        let temp = if grounded {
            llm_config.temperature.min(0.3)
        } else {
            llm_config.temperature
        };
        let body = self.build_chat_body(llm_config, messages, temp, grounded)?;
        let raw = self
            .request_json(llm_config, request_id, "/chat/completions", Some(&body), None)
            .await?;
        let done = parse_completed_chat(&raw, "岗位招呼")?;

        if !grounded {
            return Ok(json!({
                "message": done.message,
                "usage": done.usage,
                "finishReason": done.finish_reason,
            }));
        }
        let (draft_msg, evidence) = parse_zhaopin_greeting_draft(&done.message)?;
        let checked_msg = validate_zhaopin_greeting(&draft_msg)?;
        let job_title = job.get("title").and_then(Value::as_str).unwrap_or("");
        let job_company = job.get("company").and_then(Value::as_str).unwrap_or("");
        validate_greeting_evidence(&checked_msg, &evidence, resume_text, job_title, job_company)?;
        Ok(json!({
            "message": checked_msg,
            "evidence": evidence,
            "usage": done.usage,
            "finishReason": done.finish_reason,
        }))
    }

    async fn classify_job(
        &self,
        llm_config: &LlmConfig,
        payload: Value,
        request_id: &str,
    ) -> Result<Value, KuraError> {
        let (review, usage) = classify_job_with_client(
            self,
            llm_config,
            &payload,
            request_id,
            Duration::from_secs(REVIEW_TIMEOUT_SECS),
        )
        .await?;
        Ok(json!({
            "review": review,
            "usage": usage,
            "policy": JOB_REVIEW_POLICY,
        }))
    }

    async fn generate_reply(
        &self,
        llm_config: &LlmConfig,
        payload: Value,
        request_id: &str,
    ) -> Result<Value, KuraError> {
        validate_model_params(llm_config)?;
        let messages_val = payload
            .get("messages")
            .and_then(Value::as_array)
            .ok_or_else(|| KuraError::Ai("模型配置或会话内容无效，请重新读取对话".into()))?;
        let job = payload.get("job").unwrap_or(&Value::Null);
        if let Some(options) = payload.get("inquiry_options") {
            let messages = crate::greeting::build_inquiry_selection(
                &llm_config.system_prompt,
                messages_val,
                job,
                options,
            )?;
            let body = self.build_chat_body(llm_config, messages, 0.1, true)?;
            let raw = self
                .request_json(
                    llm_config,
                    request_id,
                    "/chat/completions",
                    Some(&body),
                    None,
                )
                .await?;
            let done = parse_completed_chat(&raw, "岗位提问选择")?;
            let result = serde_json::from_str::<Value>(&done.message).unwrap_or(Value::Null);
            let code = result["choice"]
                .as_str()
                .filter(|s| *s == "MANUAL" || options.get(*s).is_some())
                .ok_or_else(|| KuraError::Ai("AI 未选择有效的岗位提问，未提交回复".into()))?;
            return Ok(
                json!({"message":code, "usage":done.usage,"finishReason":done.finish_reason}),
            );
        }
        let effective = reply_request_config(llm_config)?;
        let built = build_reply_messages(&effective.system_prompt, messages_val, job)?;
        let body = self.build_chat_body(&effective, built, effective.temperature, false)?;
        let raw = self
            .request_json(&effective, request_id, "/chat/completions", Some(&body), None)
            .await?;
        let done = parse_completed_chat(&raw, "回复")?;
        Ok(json!({
            "message": done.message,
            "usage": done.usage,
            "finishReason": done.finish_reason,
        }))
    }

    fn cancel(&self, request_id: &str) {
        if let Ok(map) = self.pending.lock() {
            if let Some(token) = map.get(request_id) {
                token.cancel();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_mock_server(responses: Vec<(u16, String)>) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let mut captured = Vec::new();
            for (status, body) in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut req_buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let header_end;
                loop {
                    let n = socket.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        header_end = req_buf.len();
                        break;
                    }
                    req_buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = pos + 4;
                        break;
                    }
                }
                let headers_str = String::from_utf8_lossy(&req_buf[..header_end]).to_string();
                let content_len: usize = headers_str
                    .lines()
                    .find_map(|l| {
                        let lower = l.to_ascii_lowercase();
                        lower
                            .strip_prefix("content-length:")
                            .and_then(|v| v.trim().parse().ok())
                    })
                    .unwrap_or(0);
                while req_buf.len() - header_end < content_len {
                    let n = socket.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    req_buf.extend_from_slice(&tmp[..n]);
                }
                captured.push(String::from_utf8_lossy(&req_buf).to_string());
                let resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(resp.as_bytes()).await.unwrap();
            }
            captured
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn resolve_base_url_enforces_https_except_localhost() {
        assert!(resolve_base_url(Some("https://api.openai.com/v1/")).is_ok());
        assert_eq!(
            resolve_base_url(Some("https://api.openai.com/v1/")).unwrap().0,
            "https://api.openai.com/v1"
        );
        assert!(resolve_base_url(Some("http://localhost:11434/v1")).unwrap().1);
        assert!(resolve_base_url(Some("http://127.0.0.1:8080/v1")).unwrap().1);
        assert!(resolve_base_url(Some("http://api.example.com/v1")).is_err());
        assert!(resolve_base_url(Some("https://user:pass@api.example.com/v1")).is_err());
    }

    #[tokio::test]
    async fn mock_openai_compat_models_and_reply_and_cancel() {
        let models_json = json!({
            "data": [
                { "id": "qwen2.5:7b", "owned_by": "ollama" },
                { "id": "deepseek-chat", "owned_by": "deepseek" },
                { "id": "bad model id!", "owned_by": "x" }
            ]
        })
        .to_string();
        let reply_json = json!({
            "choices": [{
                "finish_reason": "stop",
                "message": { "role": "assistant", "content": "您好，该项信息待我本人确认。" }
            }],
            "usage": { "prompt_tokens": 10, "completion_tokens": 8, "total_tokens": 18 }
        })
        .to_string();
        let (base_url, server) = spawn_mock_server(vec![(200, models_json), (200, reply_json)]).await;

        let dir = std::env::temp_dir().join(format!("kura-llm-test-{}", Uuid::new_v4().simple()));
        let keys = KeyStore::new(&dir).without_keyring().with_override_key(None);
        let client = OpenAiCompatClient::new(keys).unwrap();
        let cfg = LlmConfig {
            provider: "ollama".into(),
            base_url: Some(base_url),
            api_key_env: None,
            model: "qwen2.5:7b".into(),
            ..Default::default()
        };

        // Localhost works without an API key!
        let models = client.test_models(&cfg, "req-1").await.unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "qwen2.5:7b");

        let reply = client
            .generate_reply(
                &cfg,
                json!({
                    "messages": [{ "role": "user", "content": "有一年以上经验吗？" }],
                    "job": { "title": "Rust 开发", "company": "测试公司" }
                }),
                "req-2",
            )
            .await
            .unwrap();
        assert_eq!(reply["message"], "您好，该项信息待我本人确认。");
        assert_eq!(reply["usage"]["total_tokens"], 18);

        let captured = server.await.unwrap();
        assert!(captured[0].starts_with("GET /models "));
        assert!(captured[1].starts_with("POST /chat/completions "));
        // Non-deepseek provider must NOT receive DeepSeek-specific `thinking` param.
        assert!(!captured[1].contains("\"thinking\""));
        assert!(captured[1].contains("回复中的个人事实边界"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn mock_classify_job_retries_once_on_invalid_evidence() {
        let bad_resp = json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {
                    "role": "assistant",
                    "content": json!({
                        "decision": "matched",
                        "matched_role": "运维工程师",
                        "reason": "负责运维",
                        "evidence": ["编造的原文不在描述中"]
                    }).to_string()
                }
            }],
            "usage": { "prompt_tokens": 50, "completion_tokens": 20, "total_tokens": 70 }
        })
        .to_string();
        let good_resp = json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {
                    "role": "assistant",
                    "content": json!({
                        "decision": "matched",
                        "matched_role": "运维工程师",
                        "reason": "职责明确为服务器监控与部署",
                        "evidence": ["负责Linux服务器日常监控与自动化部署"]
                    }).to_string()
                }
            }],
            "usage": { "prompt_tokens": 60, "completion_tokens": 25, "total_tokens": 85 }
        })
        .to_string();

        let (base_url, server) = spawn_mock_server(vec![(200, bad_resp), (200, good_resp)]).await;
        let dir = std::env::temp_dir().join(format!("kura-review-test-{}", Uuid::new_v4().simple()));
        let keys = KeyStore::new(&dir).without_keyring().with_override_key(None);
        let client = OpenAiCompatClient::new(keys).unwrap();
        let cfg = LlmConfig {
            provider: "openai-compat".into(),
            base_url: Some(base_url),
            api_key_env: None,
            model: "gpt-4o-mini".into(),
            ..Default::default()
        };
        let out = client
            .classify_job(
                &cfg,
                json!({
                    "roles": ["运维工程师"],
                    "job": {
                        "title": "系统运维",
                        "company": "示例科技",
                        "description": "负责Linux服务器日常监控与自动化部署，无销售指标。",
                        "platform": "boss"
                    }
                }),
                "rev-1",
            )
            .await
            .unwrap();
        assert_eq!(out["review"]["decision"], "matched");
        assert_eq!(out["usage"]["total_tokens"], 155);
        let captured = server.await.unwrap();
        assert_eq!(captured.len(), 2);
        assert!(captured[1].contains("上次响应未通过格式或原文依据校验"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn mock_cancel_aborts_inflight_request() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _server = tokio::spawn(async move {
            if let Ok((_socket, _)) = listener.accept().await {
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        });
        let dir = std::env::temp_dir().join(format!("kura-cancel-test-{}", Uuid::new_v4().simple()));
        let keys = KeyStore::new(&dir).without_keyring().with_override_key(None);
        let client = OpenAiCompatClient::new(keys).unwrap();
        let cfg = LlmConfig {
            base_url: Some(format!("http://{addr}")),
            api_key_env: None,
            ..Default::default()
        };
        let client_clone = client.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            client_clone.cancel("cancel-me");
        });
        let err = client.test_models(&cfg, "cancel-me").await.unwrap_err();
        assert!(matches!(err, KuraError::StopRequested(_)), "got: {err:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn mock_http_401_never_leaks_body() {
        let secret_body = r#"{"error":"super-secret-internal-token-123"}"#.to_string();
        let (base_url, _server) = spawn_mock_server(vec![(401, secret_body)]).await;
        let dir = std::env::temp_dir().join(format!("kura-err-test-{}", Uuid::new_v4().simple()));
        let keys = KeyStore::new(&dir).without_keyring().with_override_key(None);
        let client = OpenAiCompatClient::new(keys).unwrap();
        let cfg = LlmConfig {
            base_url: Some(base_url),
            api_key_env: None,
            ..Default::default()
        };
        let err = client.test_models(&cfg, "req-401").await.unwrap_err().to_string();
        assert!(err.contains("API Key 无效"));
        assert!(!err.contains("super-secret-internal-token-123"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
