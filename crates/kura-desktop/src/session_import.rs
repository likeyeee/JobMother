//! Safe, pluggable browser session import pipeline.
//!
//! Security boundaries:
//! - Loopback-only official CDP (`127.0.0.1` / `localhost` / `[::1]`), scoped strictly to
//!   `platform.jobs_url()`.
//! - Windows `RookieSessionProvider` fallback strictly domain-filtered to `platform.domain()`.
//! - Explicit user clipboard / pasted cURL / Cookie JSON / Playwright `storageState` / header parser.
//! - All imported cookies pass through `ValidatedCookie::try_new` domain allowlist checks.

use crate::window_picker::PickedWindowInfo;
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use kura_types::Platform;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fmt;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use url::Url;

const MAX_COOKIES: usize = 512;
const MAX_PAYLOAD_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CookieSameSite {
    None,
    #[default]
    Lax,
    Strict,
}

impl CookieSameSite {
    pub fn parse_loose(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" | "no_restriction" => Self::None,
            "strict" => Self::Strict,
            _ => Self::Lax,
        }
    }

    pub fn from_chromium_i64(raw: i64) -> Self {
        match raw {
            0 => Self::None,
            2 => Self::Strict,
            _ => Self::Lax,
        }
    }
}

/// Unvalidated cookie descriptor produced by a parser or adapter.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    #[serde(default = "default_path")]
    pub path: String,
    #[serde(default)]
    pub http_only: bool,
    #[serde(default)]
    pub secure: bool,
    #[serde(default)]
    pub same_site: CookieSameSite,
    #[serde(default, alias = "expirationDate")]
    pub expires: Option<f64>,
}

fn default_path() -> String {
    "/".to_string()
}

/// Type-verified cookie guaranteed to belong strictly to the target `Platform`'s domain.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidatedCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub http_only: bool,
    pub secure: bool,
    pub same_site: CookieSameSite,
    pub expires: Option<f64>,
    pub platform: Platform,
}

impl ValidatedCookie {
    pub fn try_new(raw: RawCookie, platform: Platform) -> Result<Self, SessionImportError> {
        let name = raw.name.trim();
        if name.is_empty()
            || name.len() > 256
            || name.chars().any(|c| c.is_control() || c == ';' || c == '=')
        {
            return Err(SessionImportError::InvalidCookie("无效的 Cookie 名称".into()));
        }
        if raw.value.len() > 16 * 1024 || raw.value.chars().any(char::is_control) {
            return Err(SessionImportError::InvalidCookie("无效的 Cookie 值".into()));
        }

        let domain = normalize_and_check_domain(&raw.domain, platform)?;
        let path = match raw.path.trim() {
            "" => "/".to_string(),
            p => p.to_string(),
        };
        if !path.starts_with('/') || path.chars().any(char::is_control) {
            return Err(SessionImportError::InvalidCookie("无效的 Cookie 路径".into()));
        }
        let expires = match raw.expires {
            Some(e) if e.is_finite() && e > 0.0 => Some(e),
            Some(_) => return Err(SessionImportError::InvalidCookie("无效的过期时间".into())),
            None => None,
        };

        Ok(Self {
            name: name.to_string(),
            value: raw.value,
            domain,
            path,
            http_only: raw.http_only,
            secure: raw.secure,
            same_site: raw.same_site,
            expires,
            platform,
        })
    }
}

/// Normalize a cookie domain and verify it strictly matches `platform.domain()` or `*.domain()`.
pub fn normalize_and_check_domain(
    domain: &str,
    platform: Platform,
) -> Result<String, SessionImportError> {
    let trimmed = domain.trim().to_ascii_lowercase();
    let bare = trimmed.trim_start_matches('.');
    let allowed = platform.domain();
    let valid_chars = !bare.is_empty() && !bare.contains(['/', ':', '@']);
    let matches_domain = bare == allowed || bare.ends_with(&format!(".{allowed}"));
    if !valid_chars || !matches_domain {
        return Err(SessionImportError::DomainNotAllowed(domain.to_string()));
    }
    Ok(trimmed)
}

/// Convert raw cookies through `ValidatedCookie::try_new`, returning `(accepted, skipped_count)`.
pub fn convert_raw_cookies(raw: Vec<RawCookie>, platform: Platform) -> (Vec<ValidatedCookie>, usize) {
    let mut accepted = Vec::new();
    let mut skipped = 0usize;
    for cookie in raw.into_iter().take(MAX_COOKIES * 2) {
        if accepted.len() < MAX_COOKIES {
            if let Ok(valid) = ValidatedCookie::try_new(cookie, platform) {
                accepted.push(valid);
                continue;
            }
        }
        skipped += 1;
    }
    (accepted, skipped)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionSource {
    Cdp,
    CustomAdapter,
    Clipboard,
    ManualPaste,
    StoreSnapshot,
}

impl SessionSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cdp => "cdp",
            Self::CustomAdapter => "custom_adapter",
            Self::Clipboard => "clipboard",
            Self::ManualPaste => "manual_paste",
            Self::StoreSnapshot => "store_snapshot",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedSession {
    pub platform: Platform,
    pub cookies: Vec<ValidatedCookie>,
    pub user_agent: Option<String>,
    pub source: SessionSource,
    pub skipped_count: usize,
    /// Rows that could not be read because of Chrome App-Bound (`v20`) encryption.
    #[serde(default)]
    pub blocked_v20: usize,
}

#[derive(Debug)]
pub enum SessionImportError {
    NonLoopbackEndpoint(String),
    CdpUnavailable(String),
    CdpProtocol(String),
    AdapterNotConfigured,
    AdapterFailed(String),
    ProfileNotFound(String),
    NoCookies,
    AppBoundLocked { blocked: usize },
    DecryptFailed(String),
    StoreFailed(String),
    DomainNotAllowed(String),
    InvalidCookie(String),
    UnrecognizedPayload,
    NoValidCookies(usize),
}

impl fmt::Display for SessionImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonLoopbackEndpoint(ep) => write!(f, "非本机回环调试地址，已拒绝连接: {ep}"),
            Self::CdpUnavailable(msg) => write!(f, "未检测到本机 CDP 调试端口: {msg}"),
            Self::CdpProtocol(msg) => write!(f, "CDP 协议错误: {msg}"),
            Self::AdapterNotConfigured => f.write_str("未配置自定义会话适配插件"),
            Self::AdapterFailed(msg) => write!(f, "浏览器 Cookie 适配器读取失败: {msg}"),
            Self::ProfileNotFound(msg) => write!(f, "未找到可用的浏览器 Profile: {msg}"),
            Self::NoCookies => f.write_str("目标浏览器的 Profile 中没有该招聘平台的 Cookie"),
            Self::AppBoundLocked { blocked } => write!(
                f,
                "检测到 Chrome App-Bound (v20) 加密，{blocked} 条 Cookie 无法由外部进程直接解密"
            ),
            Self::DecryptFailed(msg) => write!(f, "Cookie 解密失败: {msg}"),
            Self::StoreFailed(msg) => write!(f, "Cookie 数据库读取失败: {msg}"),
            Self::DomainNotAllowed(d) => write!(f, "Cookie 域名不在目标平台白名单内: {d}"),
            Self::InvalidCookie(msg) => write!(f, "Cookie 格式无效: {msg}"),
            Self::UnrecognizedPayload => {
                f.write_str("导入内容为空或无法识别为 cURL / Cookie JSON / Cookie 请求头")
            }
            Self::NoValidCookies(skipped) => write!(
                f,
                "未解析出属于目标平台的有效 Cookie（已忽略 {skipped} 条非目标域名或无效项）"
            ),
        }
    }
}

impl std::error::Error for SessionImportError {}

fn cdp_err(e: impl fmt::Display) -> SessionImportError {
    SessionImportError::CdpProtocol(e.to_string())
}

/// Pluggable session provider interface.
#[async_trait]
pub trait BrowserSessionProvider: Send + Sync {
    async fn fetch_session(
        &self,
        window: &PickedWindowInfo,
        platform: Platform,
    ) -> Result<ImportedSession, SessionImportError>;
}

/// Validate that a CDP debugger WebSocket URL strictly targets loopback (`127.0.0.1` / `localhost` / `[::1]`).
pub fn validate_loopback_ws_url(raw: &str) -> Result<Url, SessionImportError> {
    let reject = || SessionImportError::NonLoopbackEndpoint(raw.to_string());
    let url = Url::parse(raw).map_err(|_| reject())?;
    let is_loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if url.scheme() != "ws"
        || !is_loopback
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_none()
    {
        return Err(reject());
    }
    Ok(url)
}

/// Official loopback CDP session provider (`http://127.0.0.1:<port>/json/version`
/// followed by strictly scoped `Network.getCookies` for `platform.jobs_url()`).
pub struct CdpSessionProvider {
    pub port: u16,
}

impl CdpSessionProvider {
    pub fn new(port: u16) -> Self {
        Self { port }
    }
}

#[async_trait]
impl BrowserSessionProvider for CdpSessionProvider {
    async fn fetch_session(
        &self,
        _window: &PickedWindowInfo,
        platform: Platform,
    ) -> Result<ImportedSession, SessionImportError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(700))
            .no_proxy()
            .build()
            .map_err(|e| SessionImportError::CdpUnavailable(e.to_string()))?;

        let meta: Value = client
            .get(format!("http://127.0.0.1:{}/json/version", self.port))
            .send()
            .await
            .map_err(|e| SessionImportError::CdpUnavailable(e.to_string()))?
            .json()
            .await
            .map_err(cdp_err)?;

        let ws_raw = meta
            .get("webSocketDebuggerUrl")
            .and_then(Value::as_str)
            .ok_or_else(|| SessionImportError::CdpProtocol("缺少 webSocketDebuggerUrl".into()))?;
        let ws_url = validate_loopback_ws_url(ws_raw)?;
        let user_agent = meta
            .get("User-Agent")
            .and_then(Value::as_str)
            .map(str::to_string);

        let reply = cdp_get_cookies_loopback(&ws_url, platform.jobs_url()).await?;
        let raw_list = reply
            .pointer("/result/cookies")
            .and_then(Value::as_array)
            .ok_or_else(|| SessionImportError::CdpProtocol("CDP 未返回 cookies 数组".into()))?;

        let raw_cookies = raw_list
            .iter()
            .filter_map(|item| raw_cookie_from_json(item, platform))
            .collect();
        let (cookies, skipped_count) = convert_raw_cookies(raw_cookies, platform);
        if cookies.is_empty() {
            return Err(SessionImportError::NoValidCookies(skipped_count));
        }
        Ok(ImportedSession {
            platform,
            cookies,
            user_agent,
            source: SessionSource::Cdp,
            skipped_count,
            blocked_v20: 0,
        })
    }
}

#[cfg(windows)]
fn sanitize_adapter_domains(
    platform: Platform,
    domains: &[&str],
) -> Result<Vec<String>, SessionImportError> {
    if domains.is_empty() {
        return Ok(vec![platform.domain().to_string()]);
    }
    domains
        .iter()
        .map(|raw| {
            let normalized = normalize_and_check_domain(raw, platform)?;
            let bare = normalized.trim_start_matches('.');
            if !bare
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
            {
                return Err(SessionImportError::DomainNotAllowed((*raw).to_string()));
            }
            Ok(bare.to_string())
        })
        .collect()
}

#[cfg(windows)]
fn rookie_cookie_to_raw(cookie: rookie::enums::Cookie) -> RawCookie {
    RawCookie {
        name: cookie.name,
        value: cookie.value,
        domain: cookie.domain,
        path: if cookie.path.trim().is_empty() {
            "/".to_string()
        } else {
            cookie.path
        },
        http_only: cookie.http_only,
        secure: cookie.secure,
        same_site: CookieSameSite::from_chromium_i64(cookie.same_site),
        expires: cookie.expires.filter(|&ts| ts > 0).map(|ts| ts as f64),
    }
}

/// Read cookies for `platform` from the picked local Chromium-based browser via `rookie`.
#[cfg(windows)]
pub fn fetch_via_provider_adapter(
    browser: crate::window_picker::BrowserKind,
    platform: Platform,
    domains: &[&str],
) -> Result<Vec<RawCookie>, SessionImportError> {
    use crate::window_picker::BrowserKind;
    let domain_filter = Some(sanitize_adapter_domains(platform, domains)?);
    let cookies = match browser {
        BrowserKind::Chrome => rookie::chrome(domain_filter),
        BrowserKind::Edge => rookie::edge(domain_filter),
        BrowserKind::Brave => rookie::brave(domain_filter),
        BrowserKind::Chromium => rookie::chromium(domain_filter),
        BrowserKind::Opera => rookie::opera(domain_filter),
        BrowserKind::Vivaldi => rookie::vivaldi(domain_filter),
    }
    .map_err(|err| {
        tracing::warn!(
            error = %err,
            browser = browser.display_name(),
            platform = platform.as_str(),
            "rookie cookie adapter failed"
        );
        SessionImportError::AdapterFailed(err.to_string())
    })?;
    Ok(cookies.into_iter().map(rookie_cookie_to_raw).collect())
}

/// Fallback session provider backed by `rookie` (legacy v10/v11 Windows profiles).
#[cfg(windows)]
pub struct RookieSessionProvider;

#[cfg(windows)]
#[async_trait]
impl BrowserSessionProvider for RookieSessionProvider {
    async fn fetch_session(
        &self,
        window: &PickedWindowInfo,
        platform: Platform,
    ) -> Result<ImportedSession, SessionImportError> {
        let browser = window
            .browser
            .ok_or(SessionImportError::AdapterNotConfigured)?;
        let domain = platform.domain();
        let raw = tokio::task::spawn_blocking(move || {
            fetch_via_provider_adapter(browser, platform, &[domain])
        })
        .await
        .map_err(|e| SessionImportError::AdapterFailed(format!("适配器任务异常: {e}")))??;
        let (cookies, skipped_count) = convert_raw_cookies(raw, platform);
        if cookies.is_empty() {
            return Err(SessionImportError::NoValidCookies(skipped_count));
        }
        Ok(ImportedSession {
            platform,
            cookies,
            user_agent: None,
            source: SessionSource::CustomAdapter,
            skipped_count,
            blocked_v20: 0,
        })
    }
}

// ---------- Pure Headless Session Payload Parser ----------

/// Parse an explicit user-supplied session payload (`Copy as cURL`, Cookie JSON array,
/// Playwright `storageState`, or raw `Cookie:` header) and validate strictly against `platform`.
pub fn parse_session_payload(
    text: &str,
    platform: Platform,
    source: SessionSource,
) -> Result<ImportedSession, SessionImportError> {
    if text.len() > MAX_PAYLOAD_BYTES {
        return Err(SessionImportError::InvalidCookie("粘贴内容超过 2 MiB 限制".into()));
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(SessionImportError::UnrecognizedPayload);
    }

    let (raw_cookies, user_agent) = if trimmed.starts_with('{') || trimmed.starts_with('[') {
        parse_json_cookies(trimmed, platform)?
    } else if looks_like_curl(trimmed) {
        parse_curl_command(trimmed, platform)?
    } else {
        (parse_cookie_header_str(trimmed, platform.domain())?, None)
    };

    let (cookies, skipped_count) = convert_raw_cookies(raw_cookies, platform);
    if cookies.is_empty() {
        return Err(SessionImportError::NoValidCookies(skipped_count));
    }
    Ok(ImportedSession {
        platform,
        cookies,
        user_agent,
        source,
        skipped_count,
        blocked_v20: 0,
    })
}

fn looks_like_curl(s: &str) -> bool {
    let head = s.lines().next().unwrap_or(s).trim_start();
    head.starts_with("curl ") || head.starts_with("curl\t") || head.eq_ignore_ascii_case("curl")
}

fn parse_json_cookies(
    text: &str,
    platform: Platform,
) -> Result<(Vec<RawCookie>, Option<String>), SessionImportError> {
    let val: Value =
        serde_json::from_str(text).map_err(|_| SessionImportError::UnrecognizedPayload)?;
    let arr = match &val {
        Value::Array(items) => items,
        Value::Object(map) => map
            .get("cookies")
            .and_then(Value::as_array)
            .ok_or(SessionImportError::UnrecognizedPayload)?,
        _ => return Err(SessionImportError::UnrecognizedPayload),
    };
    Ok((
        arr.iter()
            .filter_map(|item| raw_cookie_from_json(item, platform))
            .collect(),
        None,
    ))
}

pub(crate) fn raw_cookie_from_json(item: &Value, default_platform: Platform) -> Option<RawCookie> {
    let obj = item.as_object()?;
    let name = obj.get("name").and_then(Value::as_str)?.to_string();
    Some(RawCookie {
        name,
        value: obj
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        domain: obj
            .get("domain")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!(".{}", default_platform.domain())),
        path: obj
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("/")
            .to_string(),
        http_only: obj
            .get("httpOnly")
            .or_else(|| obj.get("http_only"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        secure: obj.get("secure").and_then(Value::as_bool).unwrap_or(false),
        same_site: obj
            .get("sameSite")
            .or_else(|| obj.get("same_site"))
            .and_then(Value::as_str)
            .map(CookieSameSite::parse_loose)
            .unwrap_or_default(),
        expires: obj
            .get("expirationDate")
            .or_else(|| obj.get("expires"))
            .and_then(Value::as_f64)
            .filter(|e| *e > 0.0 && e.is_finite()),
    })
}

fn normalize_cmd_escapes(input: &str) -> String {
    if !(input.contains("^\"") || input.contains("^\r\n") || input.contains("^\n")) {
        return input.to_string();
    }
    let joined = input.replace("^\r\n", " ").replace("^\n", " ");
    let mut out = String::with_capacity(joined.len());
    let mut chars = joined.chars();
    while let Some(ch) = chars.next() {
        if ch == '^' {
            if let Some(next) = chars.next() {
                out.push(next);
                continue;
            }
        }
        out.push(ch);
    }
    out
}

fn shell_tokenize(input: &str) -> Vec<String> {
    let cleaned = input.replace("\\\r\n", " ").replace("\\\n", " ");
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = cleaned.chars();
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some('"') if ch == '\\' => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            Some(_) => cur.push(ch),
            None => match ch {
                '\'' | '"' => quote = Some(ch),
                ' ' | '\t' | '\r' | '\n' if !cur.is_empty() => {
                    tokens.push(std::mem::take(&mut cur));
                }
                ' ' | '\t' | '\r' | '\n' => {}
                '\\' => {
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    }
                }
                _ => cur.push(ch),
            },
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn parse_curl_command(
    raw: &str,
    platform: Platform,
) -> Result<(Vec<RawCookie>, Option<String>), SessionImportError> {
    let tokens = shell_tokenize(&normalize_cmd_escapes(raw));
    let mut cookie_header: Option<String> = None;
    let mut user_agent: Option<String> = None;
    let mut inferred_domain: Option<String> = None;

    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if matches!(tok, "-b" | "--cookie") && i + 1 < tokens.len() {
            cookie_header = Some(tokens[i + 1].clone());
            i += 2;
            continue;
        }
        if matches!(tok, "-H" | "--header") && i + 1 < tokens.len() {
            if let Some((k, v)) = tokens[i + 1].split_once(':') {
                match k.trim().to_ascii_lowercase().as_str() {
                    "cookie" => cookie_header = Some(v.trim().to_string()),
                    "user-agent" => user_agent = Some(v.trim().to_string()),
                    _ => {}
                }
            }
            i += 2;
            continue;
        }
        if tok.starts_with("https://") || tok.starts_with("http://") {
            if let Ok(u) = Url::parse(tok) {
                if let Some(h) = u.host_str() {
                    inferred_domain = Some(h.to_string());
                }
            }
        }
        i += 1;
    }

    let cookie_str = cookie_header.ok_or(SessionImportError::UnrecognizedPayload)?;
    let domain = inferred_domain
        .filter(|d| normalize_and_check_domain(d, platform).is_ok())
        .unwrap_or_else(|| format!(".{}", platform.domain()));
    Ok((parse_cookie_header_str(&cookie_str, &domain)?, user_agent))
}

fn parse_cookie_header_str(text: &str, domain: &str) -> Result<Vec<RawCookie>, SessionImportError> {
    let s = text
        .trim()
        .strip_prefix("Cookie:")
        .or_else(|| text.trim().strip_prefix("cookie:"))
        .map(str::trim)
        .unwrap_or_else(|| text.trim());
    let cookies: Vec<RawCookie> = s
        .split(';')
        .filter_map(|pair| {
            let (k, v) = pair.trim().split_once('=')?;
            let name = k.trim();
            (!name.is_empty()).then(|| RawCookie {
                name: name.to_string(),
                value: v.trim().to_string(),
                domain: domain.to_string(),
                path: "/".to_string(),
                http_only: false,
                secure: true,
                same_site: CookieSameSite::Lax,
                expires: None,
            })
        })
        .collect();
    if cookies.is_empty() {
        return Err(SessionImportError::UnrecognizedPayload);
    }
    Ok(cookies)
}

// ---------- Minimal RFC 6455 Loopback WebSocket Client ----------

async fn ws_send_text_masked(stream: &mut TcpStream, text: &str) -> Result<(), SessionImportError> {
    let payload = text.as_bytes();
    let mut frame = Vec::with_capacity(14 + payload.len());
    frame.push(0x81);
    if payload.len() <= 125 {
        frame.push(0x80 | (payload.len() as u8));
    } else if payload.len() <= 65535 {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    let mut mask = [0u8; 4];
    rand::thread_rng().fill_bytes(&mut mask);
    frame.extend_from_slice(&mask);
    frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i & 3]));
    stream.write_all(&frame).await.map_err(cdp_err)
}

async fn ws_read_text_frame(stream: &mut TcpStream) -> Result<String, SessionImportError> {
    let mut header = [0u8; 2];
    loop {
        stream.read_exact(&mut header).await.map_err(cdp_err)?;
        let opcode = header[0] & 0x0F;
        let masked = (header[1] & 0x80) != 0;
        let len = match header[1] & 0x7F {
            126 => {
                let mut b = [0u8; 2];
                stream.read_exact(&mut b).await.map_err(cdp_err)?;
                u16::from_be_bytes(b) as u64
            }
            127 => {
                let mut b = [0u8; 8];
                stream.read_exact(&mut b).await.map_err(cdp_err)?;
                u64::from_be_bytes(b)
            }
            n => n as u64,
        };
        if len > 4 * 1024 * 1024 {
            return Err(SessionImportError::CdpProtocol("CDP 响应帧过大".into()));
        }
        let mut mask = [0u8; 4];
        if masked {
            stream.read_exact(&mut mask).await.map_err(cdp_err)?;
        }
        let mut data = vec![0u8; len as usize];
        stream.read_exact(&mut data).await.map_err(cdp_err)?;
        if masked {
            for (i, b) in data.iter_mut().enumerate() {
                *b ^= mask[i & 3];
            }
        }
        match opcode {
            0x01 => return String::from_utf8(data).map_err(cdp_err),
            0x08 => return Err(SessionImportError::CdpProtocol("CDP WebSocket 已关闭".into())),
            _ => {}
        }
    }
}

pub(crate) async fn cdp_get_cookies_loopback(
    ws_url: &Url,
    target_url: &str,
) -> Result<Value, SessionImportError> {
    let host = ws_url
        .host_str()
        .ok_or_else(|| SessionImportError::NonLoopbackEndpoint(ws_url.to_string()))?;
    let port = ws_url
        .port()
        .ok_or_else(|| SessionImportError::NonLoopbackEndpoint(ws_url.to_string()))?;
    let connect_host = host.trim_matches(['[', ']']);
    let path = match ws_url.query() {
        Some(q) => format!("{}?{q}", ws_url.path()),
        None => ws_url.path().to_string(),
    };

    let mut stream = tokio::time::timeout(
        Duration::from_millis(1200),
        TcpStream::connect((connect_host, port)),
    )
    .await
    .map_err(|_| SessionImportError::CdpUnavailable("连接 CDP 端口超时".into()))?
    .map_err(|e| SessionImportError::CdpUnavailable(e.to_string()))?;

    let mut key_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut key_bytes);
    let ws_key = B64.encode(key_bytes);

    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {ws_key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.map_err(cdp_err)?;

    let mut resp_buf = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];
    tokio::time::timeout(Duration::from_millis(1500), async {
        while resp_buf.len() < 8192 {
            stream.read_exact(&mut byte).await.map_err(cdp_err)?;
            resp_buf.push(byte[0]);
            if resp_buf.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        Ok::<(), SessionImportError>(())
    })
    .await
    .map_err(|_| SessionImportError::CdpProtocol("WebSocket 握手超时".into()))??;

    let hdrs = String::from_utf8_lossy(&resp_buf);
    if !hdrs.starts_with("HTTP/1.1 101") && !hdrs.starts_with("HTTP/1.0 101") {
        return Err(SessionImportError::CdpProtocol("WebSocket 升级被拒绝".into()));
    }
    if !hdrs.to_ascii_lowercase().contains("sec-websocket-accept:") {
        return Err(SessionImportError::CdpProtocol("缺少 Sec-WebSocket-Accept".into()));
    }

    let cmd = json!({
        "id": 1,
        "method": "Network.getCookies",
        "params": { "urls": [target_url] }
    });
    ws_send_text_masked(&mut stream, &cmd.to_string()).await?;

    tokio::time::timeout(Duration::from_millis(2000), async {
        loop {
            let text = ws_read_text_frame(&mut stream).await?;
            let val: Value = serde_json::from_str(&text).map_err(cdp_err)?;
            if val.get("id").and_then(Value::as_u64) == Some(1) {
                return Ok(val);
            }
        }
    })
    .await
    .map_err(|_| SessionImportError::CdpProtocol("等待 Network.getCookies 超时".into()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(name: &str, value: &str, domain: &str) -> RawCookie {
        RawCookie {
            name: name.into(),
            value: value.into(),
            domain: domain.into(),
            path: "/".into(),
            http_only: false,
            secure: true,
            same_site: CookieSameSite::Lax,
            expires: None,
        }
    }

    #[test]
    fn validates_cookie_domains_and_rejects_spoofs_and_bad_chars() {
        assert!(ValidatedCookie::try_new(
            RawCookie {
                http_only: true,
                expires: Some(1_900_000_000.0),
                ..raw("wt2", "abc123", "zhipin.com")
            },
            Platform::Boss
        )
        .is_ok());
        assert!(ValidatedCookie::try_new(
            RawCookie {
                path: "/web".into(),
                same_site: CookieSameSite::None,
                ..raw("__zp_stoken__", "tok", ".www.zhipin.com")
            },
            Platform::Boss
        )
        .is_ok());

        for bad_domain in [
            "evil-zhipin.com",
            "zhipin.com.evil.com",
            "google.com",
            "zhaopin.com",
            "zhipin.com:8080",
            "",
        ] {
            assert!(
                ValidatedCookie::try_new(raw("wt2", "v", bad_domain), Platform::Boss).is_err(),
                "expected reject for domain={bad_domain}"
            );
        }
        assert!(ValidatedCookie::try_new(raw("", "v", ".zhipin.com"), Platform::Boss).is_err());
        assert!(ValidatedCookie::try_new(raw("k\r\nInjected", "v", ".zhipin.com"), Platform::Boss).is_err());
        assert!(ValidatedCookie::try_new(
            RawCookie {
                expires: Some(f64::NAN),
                ..raw("k", "v", ".zhipin.com")
            },
            Platform::Boss
        )
        .is_err());
    }

    #[test]
    fn enforces_loopback_only_cdp_urls() {
        for ok in [
            "ws://127.0.0.1:9222/devtools/browser/abc",
            "ws://localhost:9222/devtools/browser/abc",
            "ws://[::1]:9222/devtools/browser/abc",
        ] {
            assert!(validate_loopback_ws_url(ok).is_ok());
        }
        for bad in [
            "ws://192.168.1.5:9222/devtools/browser/abc",
            "ws://evil.example.com:9222/devtools",
            "wss://127.0.0.1:9222/devtools",
            "ws://user:pass@127.0.0.1:9222/devtools",
            "ws://127.0.0.1/devtools",
        ] {
            assert!(validate_loopback_ws_url(bad).is_err());
        }
    }

    #[test]
    fn parses_bash_and_cmd_curl_json_playwright_and_header_payloads() {
        let bash_curl = r#"curl 'https://www.zhipin.com/wapi/zpgeek/search/joblist.json' \
  -H 'user-agent: Mozilla/5.0 TestUA' \
  -H 'cookie: wt2=abc123; __zp_stoken__=xyz789'"#;
        let s1 = parse_session_payload(bash_curl, Platform::Boss, SessionSource::ManualPaste).unwrap();
        assert_eq!(s1.cookies.len(), 2);
        assert_eq!(s1.user_agent.as_deref(), Some("Mozilla/5.0 TestUA"));

        let cmd_curl = "curl ^\"https://www.liepin.com/zhaopin/^\" ^\r\n  -H ^\"Cookie: lt_auth=token1; c_flag=1^\" ^\r\n  -H ^\"User-Agent: WinEdgeUA^\"";
        let s2 = parse_session_payload(cmd_curl, Platform::Liepin, SessionSource::Clipboard).unwrap();
        assert_eq!(s2.cookies.len(), 2);
        assert_eq!(s2.user_agent.as_deref(), Some("WinEdgeUA"));

        let json_arr = r#"[
          {"name":"wt2","value":"keep","domain":".zhipin.com","path":"/","httpOnly":true,"secure":true,"sameSite":"lax","expirationDate":1900000000},
          {"name":"SID","value":"drop","domain":".google.com","path":"/"},
          {"name":"bad","value":"drop","domain":"zhipin.com.evil.com","path":"/"}
        ]"#;
        let s3 = parse_session_payload(json_arr, Platform::Boss, SessionSource::ManualPaste).unwrap();
        assert_eq!((s3.cookies.len(), s3.skipped_count), (1, 2));
        assert_eq!(s3.cookies[0].name, "wt2");

        let storage = r#"{"cookies":[{"name":"ZP_TOKEN","value":"ok","domain":".zhaopin.com","path":"/","expires":1900000000}]}"#;
        let s4 = parse_session_payload(storage, Platform::Zhaopin, SessionSource::ManualPaste).unwrap();
        assert_eq!(s4.cookies[0].name, "ZP_TOKEN");

        let s5 = parse_session_payload("Cookie: job51_sid=hello; _uab_collina=world", Platform::Job51, SessionSource::Clipboard).unwrap();
        assert_eq!(s5.cookies.len(), 2);

        assert!(parse_session_payload("not a cookie", Platform::Boss, SessionSource::ManualPaste).is_err());
        assert!(parse_session_payload("   ", Platform::Boss, SessionSource::ManualPaste).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn custom_adapter_enforces_domain_allowlist_and_converts_rookie_cookies_safely() {
        use crate::window_picker::BrowserKind;

        assert!(matches!(
            fetch_via_provider_adapter(BrowserKind::Chrome, Platform::Boss, &["evil.com"]),
            Err(SessionImportError::DomainNotAllowed(_))
        ));
        assert!(matches!(
            fetch_via_provider_adapter(BrowserKind::Edge, Platform::Boss, &["zhipin.com' OR '1'='1"]),
            Err(SessionImportError::DomainNotAllowed(_))
        ));
        assert_eq!(sanitize_adapter_domains(Platform::Boss, &[]).unwrap(), vec!["zhipin.com"]);
        assert_eq!(
            sanitize_adapter_domains(Platform::Boss, &[".www.zhipin.com"]).unwrap(),
            vec!["www.zhipin.com"]
        );

        let converted = rookie_cookie_to_raw(rookie::enums::Cookie {
            domain: ".zhipin.com".into(),
            path: String::new(),
            secure: true,
            expires: Some(1_900_000_000),
            name: "wt2".into(),
            value: "tok".into(),
            http_only: true,
            same_site: 2,
        });
        assert_eq!(converted.path, "/");
        assert_eq!(converted.same_site, CookieSameSite::Strict);
        assert_eq!(converted.expires, Some(1_900_000_000.0));
        assert!(ValidatedCookie::try_new(converted, Platform::Boss).is_ok());

        let (valid, skipped) = convert_raw_cookies(
            vec![raw("a", "1", ".58.com"), raw("b", "2", ".evil.com")],
            Platform::Job58,
        );
        assert_eq!((valid.len(), skipped), (1, 1));
    }
}
