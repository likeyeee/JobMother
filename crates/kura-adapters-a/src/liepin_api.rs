//! Async Liepin C chat API client and strict allowlisted browser fetch transport.
//! Ported from `src/boss_cli/liepin_api/liepin_chat_client.py` and `transports.py`.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use thiserror::Error;
use url::Url;
use uuid::Uuid;

pub const API_C: &str = "https://api-c.liepin.com/api/";
pub const IM_USER_INFO_URL: &str = "https://api-im.liepin.com/api/com.liepin.cbp.im.get-user-info";
pub const CONTENT_TYPE: &str = "application/x-www-form-urlencoded";
pub const FSCP_CLIENT_ID: &str = "11156";
pub const FSCP_FE_VERSION: &str = "1.0.0";

const ALLOWED_C_PREFIX: &str = "https://api-c.liepin.com/api/com.liepin.";
const ALLOWED_IM_PREFIX: &str = "https://api-im.liepin.com/api/com.liepin.";

/// Exact route allowlist: returns `Some((method, is_mutating_required))`.
pub fn allowed_route(url: &str) -> Option<(&'static str, bool)> {
    let routes: [(&str, bool, &str); 11] = [
        ("im.c.contact.get-contact-list", false, ALLOWED_C_PREFIX),
        (
            "im.c.contact.get-single-user-info",
            false,
            ALLOWED_C_PREFIX,
        ),
        ("im.c.contact.my-contact-list-ext", false, ALLOWED_C_PREFIX),
        ("im.c.chat.chat-list", false, ALLOWED_C_PREFIX),
        ("im.c.chat.unread-count", false, ALLOWED_C_PREFIX),
        ("im.c.chat.job-preview", false, ALLOWED_C_PREFIX),
        ("im.c.chat.readed-msg", true, ALLOWED_C_PREFIX),
        ("im.c.chat.send-common-msg", true, ALLOWED_C_PREFIX),
        ("cresume.get-current-userinfo", false, ALLOWED_C_PREFIX),
        ("cbp.im.get-user-info", false, ALLOWED_IM_PREFIX),
        ("cbp.socket.get-socket-conf", false, ALLOWED_IM_PREFIX),
    ];
    for (suffix, mutating, prefix) in routes {
        if let Some(rest) = url.strip_prefix(prefix) {
            if rest == suffix {
                return Some(("POST", mutating));
            }
        }
    }
    None
}

/// Exact JS executed inside the authenticated Liepin document (`transports.py`).
pub const FETCH_FUNCTION_JS: &str = r#"async (request) => {
  let dispatched = false;
  const localReject = (code) => ({ok:true,envelope:{
    flag:0,code,msg:'Browser session does not match this request',
    _transport:{dispatched:false,source:'local-preflight'}
  }});
  if (!['https://www.liepin.com','https://c.liepin.com'].includes(location.origin)) {
    return localReject('LOCAL_LIEPIN_PAGE_REQUIRED');
  }
  const cookie = (name) => {
    const part=document.cookie.split(';').map(p=>p.trim()).find(p=>p.startsWith(name+'='));
    try { return decodeURIComponent(part?.slice(name.length+1)||''); }
    catch { return ''; }
  };
  const fields = request.fields;
  const bootstrap = request.url.endsWith('/com.liepin.cbp.im.get-user-info');
  if (!bootstrap && fields.imId !== undefined && fields.imUserType !== undefined) {
    const currentId = cookie('imId_'+fields.imUserType);
    const currentApp = cookie('imApp_'+fields.imUserType)||'1';
    if (!currentId || currentId !== String(fields.imId) ||
        (fields.imApp !== undefined && currentApp !== String(fields.imApp))) {
      return localReject('LOCAL_IM_IDENTITY_CHANGED');
    }
    const currentClient=cookie('imClientId_'+fields.imUserType);
    if(fields.imClientId !== undefined && currentClient !== String(fields.imClientId)) {
      return localReject('LOCAL_IM_CLIENT_CHANGED');
    }
  }
  const headers = {
    'Accept':'application/json, text/plain, */*',
    'X-Requested-With':'XMLHttpRequest',
    'X-Client-Type':'web',
    'X-Fscp-Fe-Version':'1.0.0',
    'X-Fscp-Version':'1.1',
    'X-Fscp-Std-Info':JSON.stringify({client_id:'11156'}),
    'X-Fscp-Bi-Stat':JSON.stringify({location:location.href}),
    'X-Fscp-Trace-Id':request.traceId
  };
  const xsrf=cookie('XSRF-TOKEN');
  if(xsrf)headers['X-XSRF-TOKEN']=xsrf;
  const encoded=new URLSearchParams();
  for(const [key,value] of Object.entries(fields)) {
    if(value!==null && value!==undefined)encoded.append(key,String(value));
  }
  const query=new URLSearchParams();
  for(const [key,value] of Object.entries(request.query||{})) {
    if(value!==null && value!==undefined)query.append(key,String(value));
  }
  const controller=new AbortController();
  const timer=setTimeout(()=>controller.abort(),request.timeoutMs);
  try {
    let url=request.url;
    if(query.toString())url+='?'+query.toString();
    const options={method:request.method,credentials:'include',headers,
      signal:controller.signal,redirect:'error'};
    if(request.method==='GET') {
      const q=encoded.toString();
      if(q)url+=(url.includes('?')?'&':'?')+q;
    } else {
      headers['Content-Type']='application/x-www-form-urlencoded';
      options.body=encoded.toString();
    }
    if(request.sendGuardToken !== undefined && request.sendGuardToken !== null) {
      const key=Symbol.for('kura.liepin.chat.api.sendGuard');
      const guard=document[key];
      if (!guard || guard.token!==request.sendGuardToken || !guard.valid(fields))
        return localReject('LOCAL_CONVERSATION_CHANGED');
      delete document[key];
    }
    dispatched=true;
    const response=await fetch(url,options);
    const text=await response.text();
    let envelope;
    try{envelope=JSON.parse(text,(key,value,context)=>{
      if(typeof value==='number' && /^(?:msgId|sortValue|oppositeImId|oppositeUserId|imId|imClientId|jobId|userId)$/.test(key)) {
        if(context?.source && /^\d+$/.test(context.source)) return context.source;
        if(!Number.isSafeInteger(value)) throw Error('Unsafe integer ID');
        return String(value);
      }
      return value;
    });}catch{
      return {ok:false,code:'NON_JSON_RESPONSE',dispatched};
    }
    if(envelope===null || Array.isArray(envelope) || typeof envelope!=='object') {
      return {ok:false,code:'INVALID_ENVELOPE',dispatched};
    }
    if(!response.ok) {
      return {ok:false,code:'HTTP_'+response.status,dispatched};
    }
    if(!bootstrap && fields.imId !== undefined && cookie('imId_'+fields.imUserType)!==String(fields.imId))
      return {ok:false,code:'LOCAL_IM_IDENTITY_CHANGED',dispatched};
    if(bootstrap && envelope.flag===1 && envelope.data) {
      const identity={};
      for(const key of ['imId','userId','imClientId','imUserType'])
        if(Object.hasOwn(envelope.data,key))identity[key]=envelope.data[key];
      envelope.data=identity;
    }
    delete envelope._transport;
    return {ok:true,envelope};
  } catch(error) {
    return {ok:false,code:error?.name==='AbortError'?'TIMEOUT':'FETCH_FAILED',dispatched};
  } finally {clearTimeout(timer);}
}"#;

#[derive(Debug, Error)]
pub enum ChatClientError {
    #[error("Call initialize() first: {0}")]
    IdentityRequired(String),
    #[error("Protocol error: {0}")]
    ProtocolError(String),
    #[error("Identity changed: {0}")]
    IdentityChanged(String),
    #[error("Invalid preparation: {0}")]
    InvalidPreparation(String),
    #[error("Duplicate send: {0}")]
    DuplicateSend(String),
    #[error("API rejected ({code}): {message}")]
    ApiRejected { code: String, message: String },
    #[error("Liepin browser transport ({code}, dispatched={dispatched})")]
    BrowserFetchError { code: String, dispatched: bool },
    #[error("Invalid argument: {0}")]
    InvalidArgument(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiRequest {
    pub method: String,
    pub url: String,
    pub fields: BTreeMap<String, String>,
    pub timeout_ms: u32,
    pub is_mutating: bool,
    pub query: BTreeMap<String, String>,
    pub send_guard_token: Option<String>,
}

impl ApiRequest {
    pub fn new(
        method: impl Into<String>,
        url: impl Into<String>,
        fields: BTreeMap<String, String>,
        timeout_ms: u32,
        is_mutating: bool,
    ) -> Self {
        Self {
            method: method.into(),
            url: url.into(),
            fields,
            timeout_ms,
            is_mutating,
            query: BTreeMap::new(),
            send_guard_token: None,
        }
    }

    /// Strict route/method/mutating/URL/timeout validation matching `_payload()` in `transports.py`.
    pub fn to_browser_payload(&self) -> Result<Value, ChatClientError> {
        let Some((expected_method, requires_mutating)) = allowed_route(&self.url) else {
            return Err(ChatClientError::InvalidArgument(
                "Unsupported Liepin API route or method".to_string(),
            ));
        };
        if self.method.to_ascii_uppercase() != expected_method {
            return Err(ChatClientError::InvalidArgument(
                "Unsupported Liepin API route or method".to_string(),
            ));
        }
        if requires_mutating && !self.is_mutating {
            return Err(ChatClientError::InvalidArgument(
                "State-changing route must be explicitly marked mutating".to_string(),
            ));
        }
        let parsed = Url::parse(&self.url).map_err(|_| {
            ChatClientError::InvalidArgument("API URL invalid".to_string())
        })?;
        if parsed.query().is_some()
            || parsed.fragment().is_some()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return Err(ChatClientError::InvalidArgument(
                "API URL must not contain credentials, query or fragment".to_string(),
            ));
        }
        if self.timeout_ms == 0 || self.timeout_ms > 60_000 {
            return Err(ChatClientError::InvalidArgument(
                "timeout_ms must be between 1 and 60000".to_string(),
            ));
        }
        let mut payload = json!({
            "method": self.method.to_ascii_uppercase(),
            "url": self.url,
            "fields": self.fields,
            "query": self.query,
            "timeoutMs": self.timeout_ms,
            "traceId": Uuid::new_v4().to_string(),
        });
        if self.url.ends_with("chat.send-common-msg") {
            if let Some(tok) = &self.send_guard_token {
                payload["sendGuardToken"] = Value::String(tok.clone());
            }
        }
        Ok(payload)
    }
}

/// Unwrap the JS bridge result `{ ok: true, envelope: { ... } }` matching `_unwrap()`.
pub fn unwrap_transport_result(result: &Value) -> Result<Value, ChatClientError> {
    let Some(obj) = result.as_object() else {
        return Err(ChatClientError::BrowserFetchError {
            code: "BRIDGE_RESULT_MISSING".to_string(),
            dispatched: true,
        });
    };
    if obj.get("ok").and_then(Value::as_bool) != Some(true) {
        let code = obj
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("UNKNOWN_TRANSPORT_FAILURE")
            .to_string();
        let dispatched = obj.get("dispatched").and_then(Value::as_bool) != Some(false);
        return Err(ChatClientError::BrowserFetchError { code, dispatched });
    }
    let Some(envelope) = obj.get("envelope") else {
        return Err(ChatClientError::BrowserFetchError {
            code: "INVALID_ENVELOPE".to_string(),
            dispatched: true,
        });
    };
    if !envelope.is_object() {
        return Err(ChatClientError::BrowserFetchError {
            code: "INVALID_ENVELOPE".to_string(),
            dispatched: true,
        });
    }
    Ok(envelope.clone())
}

#[async_trait]
pub trait LiepinTransport: Send + Sync {
    /// Send once without automatic retries; return the raw JSON envelope.
    async fn request(&self, request: ApiRequest) -> Result<Value, ChatClientError>;
    /// Attach or clear the one-shot DOM send guard token for `send-common-msg`.
    fn set_send_guard(&self, _token: Option<String>) {}
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub im_id: String,
    pub user_id: String,
    pub im_client_id: String,
    pub im_app: String,
    pub im_user_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    pub im_id: String,
    pub user_id: String,
    pub im_user_type: String,
}

impl Peer {
    pub fn new(
        im_id: impl Into<String>,
        user_id: impl Into<String>,
        im_user_type: impl Into<String>,
    ) -> Result<Self, ChatClientError> {
        let im_id = im_id.into();
        let user_id = user_id.into();
        let im_user_type = im_user_type.into();
        if im_id.trim().is_empty() || user_id.trim().is_empty() || im_user_type.trim().is_empty() {
            return Err(ChatClientError::InvalidArgument(
                "Peer fields must be nonempty strings".to_string(),
            ));
        }
        Ok(Self {
            im_id,
            user_id,
            im_user_type,
        })
    }
}

#[derive(Debug, Clone)]
pub struct ContactsPage {
    pub items: Vec<Map<String, Value>>,
    pub has_more: bool,
    pub next_sort_value: String,
    pub cur_page: u64,
}

#[derive(Debug, Clone)]
pub struct HistoryPage {
    pub items: Vec<Map<String, Value>>,
    pub has_more: bool,
    pub next_max_message_id: String,
}

#[derive(Debug, Clone)]
pub struct PreparedText {
    pub preparation_id: String,
    pub identity: Identity,
    pub peer: Peer,
    pub text: String,
    pub msg_time: u64,
    pub request: ApiRequest,
    generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiSendStatus {
    Success,
    Rejected,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct ApiSendResult {
    pub status: ApiSendStatus,
    pub preparation_id: String,
    pub code: Option<String>,
    pub message: String,
    pub data: Option<Value>,
    pub dispatched: bool,
}

fn wire_id_val(value: Option<&Value>, name: &str, optional: bool) -> Result<String, ChatClientError> {
    match value {
        None | Some(Value::Null) if optional => Ok(String::new()),
        Some(Value::String(s)) if optional && s.is_empty() => Ok(String::new()),
        Some(Value::String(s)) => {
            if s.trim().is_empty() {
                Err(ChatClientError::ProtocolError(format!("{name} is missing")))
            } else {
                Ok(s.clone())
            }
        }
        Some(Value::Number(n)) => {
            let s = n.to_string();
            if s.trim().is_empty() {
                Err(ChatClientError::ProtocolError(format!("{name} is missing")))
            } else {
                Ok(s)
            }
        }
        _ => Err(ChatClientError::ProtocolError(format!(
            "{name} must be a string or integer"
        ))),
    }
}

pub fn wire_id_opt(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() && trimmed.len() <= 200 {
                trimmed.to_string()
            } else {
                String::new()
            }
        }
        Some(Value::Number(n)) if !n.is_f64() => {
            let s = n.to_string();
            if !s.is_empty() && s.len() <= 200 {
                s
            } else {
                String::new()
            }
        }
        _ => String::new(),
    }
}

fn extract_data(envelope: &Value) -> Result<&Value, ChatClientError> {
    let Some(obj) = envelope.as_object() else {
        return Err(ChatClientError::ProtocolError(
            "Expected a JSON object envelope".to_string(),
        ));
    };
    let flag = obj.get("flag").and_then(|v| {
        if v.is_boolean() {
            None
        } else {
            v.as_i64()
        }
    });
    match flag {
        Some(0) => {
            let code = obj
                .get("code")
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .unwrap_or_default();
            let message = obj
                .get("msg")
                .and_then(Value::as_str)
                .unwrap_or("Request rejected")
                .to_string();
            Err(ChatClientError::ApiRejected { code, message })
        }
        Some(1) => Ok(obj.get("data").unwrap_or(&Value::Null)),
        _ => Err(ChatClientError::ProtocolError(
            "Missing or unknown business flag".to_string(),
        )),
    }
}

fn extract_object_data(envelope: &Value) -> Result<&Map<String, Value>, ChatClientError> {
    extract_data(envelope)?.as_object().ok_or_else(|| {
        ChatClientError::ProtocolError("Expected response.data to be an object".to_string())
    })
}

fn extract_items(data: &Map<String, Value>) -> Result<Vec<Map<String, Value>>, ChatClientError> {
    let arr = data.get("list").and_then(Value::as_array).ok_or_else(|| {
        ChatClientError::ProtocolError("Expected response.data.list to contain objects".to_string())
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item.as_object().ok_or_else(|| {
            ChatClientError::ProtocolError(
                "Expected response.data.list to contain objects".to_string(),
            )
        })?;
        out.push(obj.clone());
    }
    Ok(out)
}

#[derive(Default)]
struct ClientState {
    identity: Option<Identity>,
    generation: u64,
    prepared: HashMap<String, PreparedText>,
    attempted: HashSet<String>,
}

pub struct LiepinChatClient {
    transport: Arc<dyn LiepinTransport>,
    im_app: String,
    state: Mutex<ClientState>,
    clock_ms: Arc<dyn Fn() -> u64 + Send + Sync>,
    next_guard: AtomicU64,
}

impl LiepinChatClient {
    pub fn new(transport: Arc<dyn LiepinTransport>) -> Self {
        Self::with_options(
            transport,
            "1",
            Arc::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0)
            }),
        )
    }

    pub fn with_options(
        transport: Arc<dyn LiepinTransport>,
        im_app: impl Into<String>,
        clock_ms: Arc<dyn Fn() -> u64 + Send + Sync>,
    ) -> Self {
        Self {
            transport,
            im_app: im_app.into(),
            state: Mutex::new(ClientState::default()),
            clock_ms,
            next_guard: AtomicU64::new(1),
        }
    }

    pub fn identity(&self) -> Option<Identity> {
        self.state.lock().unwrap().identity.clone()
    }

    pub fn set_send_guard(&self, token: Option<String>) {
        self.transport.set_send_guard(token);
    }

    pub fn next_trace_seq(&self) -> u64 {
        self.next_guard.fetch_add(1, Ordering::Relaxed)
    }

    fn require_identity(&self, for_send: bool) -> Result<(u64, Identity), ChatClientError> {
        let guard = self.state.lock().unwrap();
        let identity = guard
            .identity
            .clone()
            .ok_or_else(|| ChatClientError::IdentityRequired("Call initialize() first".into()))?;
        if for_send && identity.im_client_id.is_empty() {
            return Err(ChatClientError::IdentityRequired(
                "Initialization did not return imClientId; sending is unavailable".into(),
            ));
        }
        Ok((guard.generation, identity))
    }

    fn self_fields(identity: &Identity) -> BTreeMap<String, String> {
        let mut fields = BTreeMap::new();
        fields.insert("imUserType".to_string(), "0".to_string());
        fields.insert("imId".to_string(), identity.im_id.clone());
        fields.insert("imApp".to_string(), identity.im_app.clone());
        fields
    }

    fn check_binding(&self, generation: u64, identity: &Identity) -> Result<(), ChatClientError> {
        let guard = self.state.lock().unwrap();
        if guard.generation != generation || guard.identity.as_ref() != Some(identity) {
            return Err(ChatClientError::IdentityChanged(
                "Identity changed while the operation was in progress".into(),
            ));
        }
        Ok(())
    }

    async fn bound_post(
        &self,
        endpoint: &str,
        fields: BTreeMap<String, String>,
        mutating: bool,
    ) -> Result<Value, ChatClientError> {
        let (generation, identity) = self.require_identity(false)?;
        let url = if endpoint.starts_with("https://") {
            endpoint.to_string()
        } else {
            format!("{API_C}{endpoint}")
        };
        let req = ApiRequest::new("POST", url, fields, 30_000, mutating);
        let result = self.transport.request(req).await;
        self.check_binding(generation, &identity)?;
        result
    }

    /// Fetch CURRENT-user IM metadata; even same-account refresh invalidates drafts.
    pub async fn initialize(&self) -> Result<Identity, ChatClientError> {
        let generation = {
            let mut guard = self.state.lock().unwrap();
            guard.generation += 1;
            guard.identity = None;
            guard.generation
        };
        let mut fields = BTreeMap::new();
        fields.insert("imUserType".to_string(), "0".to_string());
        fields.insert("imApp".to_string(), self.im_app.clone());
        fields.insert("deviceType".to_string(), "0".to_string());
        let req = ApiRequest::new("POST", IM_USER_INFO_URL, fields, 30_000, true);
        let envelope = self.transport.request(req).await?;
        let data = extract_object_data(&envelope)?;
        if let Some(ut) = data.get("imUserType") {
            let s = match ut {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            if s != "0" {
                return Err(ChatClientError::ProtocolError(
                    "The initialization returned a different user type".into(),
                ));
            }
        }
        let identity = Identity {
            im_id: wire_id_val(data.get("imId"), "data.imId", false)?,
            user_id: wire_id_val(data.get("userId"), "data.userId", true)?,
            im_client_id: wire_id_val(data.get("imClientId"), "data.imClientId", true)?,
            im_app: self.im_app.clone(),
            im_user_type: "0".to_string(),
        };
        let mut guard = self.state.lock().unwrap();
        if guard.generation != generation {
            return Err(ChatClientError::IdentityChanged(
                "A later initialization replaced this attempt".into(),
            ));
        }
        guard.identity = Some(identity.clone());
        Ok(identity)
    }

    pub async fn contacts(
        &self,
        sort_value: &str,
        cur_page: u64,
        page_size: u64,
    ) -> Result<ContactsPage, ChatClientError> {
        if page_size == 0 {
            return Err(ChatClientError::InvalidArgument(
                "page_size must be a positive integer".into(),
            ));
        }
        let (_, identity) = self.require_identity(false)?;
        let mut fields = Self::self_fields(&identity);
        fields.insert("sortValue".to_string(), sort_value.to_string());
        fields.insert("pageSize".to_string(), page_size.to_string());
        fields.insert("curPage".to_string(), cur_page.to_string());
        let env = self
            .bound_post("com.liepin.im.c.contact.get-contact-list", fields, false)
            .await?;
        let data = extract_object_data(&env)?;
        let items = extract_items(data)?;
        let has_more = match data.get("hasMore") {
            None => false,
            Some(Value::Bool(b)) => *b,
            _ => {
                return Err(ChatClientError::ProtocolError(
                    "Expected response.data.hasMore to be boolean".into(),
                ))
            }
        };
        let cursor = if let Some(last) = items.last() {
            wire_id_val(last.get("sortValue"), "contact.sortValue", true)?
        } else {
            String::new()
        };
        Ok(ContactsPage {
            items,
            has_more,
            next_sort_value: cursor,
            cur_page,
        })
    }

    pub async fn history(
        &self,
        opposite_im_id: &str,
        max_message_id: &str,
        page_size: u64,
    ) -> Result<HistoryPage, ChatClientError> {
        if opposite_im_id.trim().is_empty() {
            return Err(ChatClientError::InvalidArgument(
                "opposite_im_id must be nonempty".into(),
            ));
        }
        if page_size == 0 {
            return Err(ChatClientError::InvalidArgument(
                "page_size must be positive".into(),
            ));
        }
        let (_, identity) = self.require_identity(false)?;
        let mut fields = Self::self_fields(&identity);
        fields.insert("oppositeImId".to_string(), opposite_im_id.to_string());
        fields.insert("maxMessageId".to_string(), max_message_id.to_string());
        fields.insert("pageSize".to_string(), page_size.to_string());
        let env = self
            .bound_post("com.liepin.im.c.chat.chat-list", fields, false)
            .await?;
        let data = extract_object_data(&env)?;
        let items = extract_items(data)?;
        let cursor = if let Some(last) = items.last() {
            wire_id_val(last.get("msgId"), "message.msgId", true)?
        } else {
            String::new()
        };
        let has_more = items.len() >= page_size as usize;
        Ok(HistoryPage {
            items,
            has_more,
            next_max_message_id: cursor,
        })
    }

    pub async fn unread(&self) -> Result<u64, ChatClientError> {
        let (_, identity) = self.require_identity(false)?;
        if identity.user_id.is_empty() {
            return Err(ChatClientError::IdentityRequired(
                "Initialization did not return userId".into(),
            ));
        }
        let mut fields = Self::self_fields(&identity);
        fields.insert("userId".to_string(), identity.user_id.clone());
        let env = self
            .bound_post("com.liepin.im.c.chat.unread-count", fields, false)
            .await?;
        let data = extract_object_data(&env)?;
        match data.get("count") {
            None => Ok(0),
            Some(Value::Number(n)) if !n.is_f64() => n.as_u64().ok_or_else(|| {
                ChatClientError::ProtocolError("Expected nonnegative unread count".into())
            }),
            _ => Err(ChatClientError::ProtocolError(
                "Expected nonnegative unread count".into(),
            )),
        }
    }

    pub async fn job_preview(&self, opposite_im_id: &str) -> Result<Map<String, Value>, ChatClientError> {
        if opposite_im_id.trim().is_empty() {
            return Err(ChatClientError::InvalidArgument(
                "opposite_im_id must be nonempty".into(),
            ));
        }
        let (_, identity) = self.require_identity(false)?;
        let mut fields = Self::self_fields(&identity);
        fields.insert("oppositeImId".to_string(), opposite_im_id.to_string());
        let env = self
            .bound_post("com.liepin.im.c.chat.job-preview", fields, false)
            .await?;
        Ok(extract_object_data(&env)?.clone())
    }

    pub async fn single_contact(
        &self,
        opposite_im_id: &str,
    ) -> Result<Map<String, Value>, ChatClientError> {
        let _ = self.require_identity(false)?;
        if opposite_im_id.trim().is_empty() {
            return Err(ChatClientError::InvalidArgument(
                "opposite_im_id must be nonempty".into(),
            ));
        }
        let mut fields = BTreeMap::new();
        fields.insert("imApp".to_string(), "1".to_string());
        fields.insert("oppositeImId".to_string(), opposite_im_id.to_string());
        let env = self
            .bound_post("com.liepin.im.c.contact.get-single-user-info", fields, false)
            .await?;
        Ok(extract_object_data(&env)?.clone())
    }

    /// Explicit state change; never called by `history()` or other reads.
    pub async fn mark_read(
        &self,
        opposite_im_id: &str,
        opposite_im_user_type: Option<&str>,
    ) -> Result<Value, ChatClientError> {
        if opposite_im_id.trim().is_empty() {
            return Err(ChatClientError::InvalidArgument(
                "opposite_im_id must be nonempty".into(),
            ));
        }
        let (_, identity) = self.require_identity(opposite_im_user_type == Some("7"))?;
        let mut fields = Self::self_fields(&identity);
        fields.insert("oppositeImId".to_string(), opposite_im_id.to_string());
        if opposite_im_user_type == Some("7") {
            fields.insert("imClientId".to_string(), identity.im_client_id.clone());
        }
        let env = self
            .bound_post("com.liepin.im.c.chat.readed-msg", fields, true)
            .await?;
        Ok(extract_data(&env)?.clone())
    }

    /// Freeze identity, all three peer fields, and exact body without I/O.
    pub fn prepare_text(&self, peer: &Peer, text: &str) -> Result<PreparedText, ChatClientError> {
        if text.trim().is_empty() {
            return Err(ChatClientError::InvalidArgument(
                "text must be a nonempty string".into(),
            ));
        }
        let (generation, identity) = self.require_identity(true)?;
        let now = (self.clock_ms)();
        let payload = json!({
            "ext": {
                "extType": 1,
                "extBody": { "bizType": "1", "bizData": { "quote": {} }, "bsData": {} },
            },
            "bodies": [{ "msg": text, "type": "txt" }],
            "push": "1",
        });
        let mut fields = Self::self_fields(&identity);
        fields.insert("imClientId".to_string(), identity.im_client_id.clone());
        fields.insert("oppositeImId".to_string(), peer.im_id.clone());
        fields.insert("oppositeUserId".to_string(), peer.user_id.clone());
        fields.insert("oppositeImUserType".to_string(), peer.im_user_type.clone());
        fields.insert("chatType".to_string(), "0".to_string());
        fields.insert("save".to_string(), String::new());
        fields.insert("count".to_string(), "1".to_string());
        fields.insert("msgTime".to_string(), now.to_string());
        fields.insert("msgType".to_string(), "txt".to_string());
        fields.insert("payload".to_string(), serde_json::to_string(&payload).unwrap());
        let request = ApiRequest::new(
            "POST",
            format!("{API_C}com.liepin.im.c.chat.send-common-msg"),
            fields,
            3_000,
            true,
        );
        let preparation_id = Uuid::new_v4().simple().to_string();
        let prepared = PreparedText {
            preparation_id: preparation_id.clone(),
            identity,
            peer: peer.clone(),
            text: text.to_string(),
            msg_time: now,
            request,
            generation,
        };
        self.state
            .lock()
            .unwrap()
            .prepared
            .insert(preparation_id, prepared.clone());
        Ok(prepared)
    }

    /// Attempt once. Timeout/disconnect/unrecognized result means `Unknown`.
    pub async fn send_text(&self, prepared: &PreparedText) -> Result<ApiSendResult, ChatClientError> {
        let (generation, identity) = self.require_identity(true)?;
        {
            let mut guard = self.state.lock().unwrap();
            let stored = guard.prepared.get(&prepared.preparation_id).ok_or_else(|| {
                ChatClientError::InvalidPreparation(
                    "Use the unchanged object returned by this client's prepare_text()".into(),
                )
            })?;
            if stored.request != prepared.request || stored.generation != prepared.generation {
                return Err(ChatClientError::InvalidPreparation(
                    "Prepared message does not match stored preparation".into(),
                ));
            }
            if prepared.generation != generation || prepared.identity != identity {
                return Err(ChatClientError::IdentityChanged(
                    "Prepared message belongs to an earlier identity initialization".into(),
                ));
            }
            if !guard.attempted.insert(prepared.preparation_id.clone()) {
                return Err(ChatClientError::DuplicateSend(
                    "This preparation was already attempted; reconcile its outcome".into(),
                ));
            }
        }

        let key = prepared.preparation_id.clone();
        let envelope = match self.transport.request(prepared.request.clone()).await {
            Ok(env) => env,
            Err(_) => {
                return Ok(ApiSendResult {
                    status: ApiSendStatus::Unknown,
                    preparation_id: key,
                    code: None,
                    message: "Transport did not return a confirmed outcome".to_string(),
                    data: None,
                    dispatched: true,
                });
            }
        };
        let Some(obj) = envelope.as_object() else {
            return Ok(ApiSendResult {
                status: ApiSendStatus::Unknown,
                preparation_id: key,
                code: None,
                message: "Unrecognized response envelope".to_string(),
                data: None,
                dispatched: true,
            });
        };
        let flag = obj.get("flag").and_then(|v| {
            if v.is_boolean() {
                None
            } else {
                v.as_i64()
            }
        });
        let code = obj.get("code").map(|v| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        });
        let message = obj
            .get("msg")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let data = obj.get("data").cloned();
        match flag {
            Some(1) => Ok(ApiSendResult {
                status: ApiSendStatus::Success,
                preparation_id: key,
                code,
                message,
                data,
                dispatched: true,
            }),
            Some(0) => {
                let not_dispatched = obj
                    .get("_transport")
                    .and_then(Value::as_object)
                    .map(|t| {
                        t.get("dispatched").and_then(Value::as_bool) == Some(false)
                            && t.get("source").and_then(Value::as_str) == Some("local-preflight")
                    })
                    .unwrap_or(false);
                Ok(ApiSendResult {
                    status: ApiSendStatus::Rejected,
                    preparation_id: key,
                    code,
                    message: if message.is_empty() {
                        "Request rejected".to_string()
                    } else {
                        message
                    },
                    data,
                    dispatched: !not_dispatched,
                })
            }
            _ => Ok(ApiSendResult {
                status: ApiSendStatus::Unknown,
                preparation_id: key,
                code,
                message: "Missing or unknown business flag".to_string(),
                data: None,
                dispatched: true,
            }),
        }
    }
}
