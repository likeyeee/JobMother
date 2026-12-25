//! Single-conversation draft/review/send workflow with post-generation fingerprint recheck.

use crate::control::{controlled_request, Controller};
use crate::event_hub::EventHub;
use kura_types::error::clean_error_text;
use kura_types::{
    Config, ConversationData, Job, KuraError, LlmConfig, LlmProvider, Platform, PlatformAdapter,
    PageHandle, SendStatus,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex, OnceLock};
use uuid::Uuid;

pub const REPLY_PLATFORMS: &[Platform] = &[
    Platform::Boss,
    Platform::Liepin,
    Platform::Job51,
    Platform::Job58,
    Platform::Yupao,
];

pub const AUTO_REPLY_PLATFORMS: &[Platform] = REPLY_PLATFORMS;

pub const REPLY_FACT_POLICY: &str = concat!(
    "回复中的个人事实边界：未提供的信息表示未知，不等于没有、不足、不会、不符合或不愿意。",
    "招聘方的提问、追问、招聘条件以及职位说明（JD）都不是我的个人事实，",
    "不能根据问题的措辞或我尚未回答，推断我具备或缺少某项条件。",
    "历史中的 AI 生成回复、模板招呼或未经我本人确认的推断，不自动视为我已确认的个人资料。",
    "只有我已明确提供的个人事实，才可用于肯定或否定陈述。",
    "未提供工作年限、行业经历、学历、现薪或期望薪资、面试或到岗时间、联系信息时，",
    "不得自行填写数值、日期或联系方式，不得替我回答有或没有、是或不是，也不得擅自承诺。",
    "例如，对方问是否有一年以上经验而我未提供年限，既不能答有，也不能答暂时没有或不足一年。",
    "资料不足时明确保留待我本人补充；可以礼貌说明该项待本人确认，或提出不含个人事实断言的澄清问题。",
    "对方明确拒绝、婉拒、因岗位不匹配而致歉，或表示招聘或沟通已经结束时，",
    "尊重对方的结束意愿，仅礼貌简短致谢收尾，不再追问是否在招、工作时间、薪资构成或其他岗位信息，",
    "不重复跟进或尝试说服对方。这条收尾规则优先于前述继续澄清或了解岗位的建议。",
    "可以简短回复了解并感谢对方说明，不附加问题。",
    "不得根据对方描述的岗位类型臆测我本人的性别或资格，",
    "也不自发承诺换岗、改行或添加平台外联系方式。"
);

pub fn reply_unsupported(platform: Platform) -> String {
    format!(
        "消息回复支持 BOSS 直聘、猎聘、前程无忧、58同城和鱼泡网（当前平台：{}）",
        platform.display_name()
    )
}

pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Append `REPLY_FACT_POLICY` only for this request, enforcing the 20,000 UTF-16 unit limit.
pub fn reply_request_config(config: &Config) -> Result<LlmConfig, KuraError> {
    let mut effective = config.llm.clone();
    let prompt = format!("{}\n\n{REPLY_FACT_POLICY}", effective.system_prompt);
    if utf16_len(&prompt) > 20_000 {
        return Err(KuraError::Config(
            "个人提示词与回复事实边界合计超过 20,000 字，请缩短个人提示词后重新生成；未截断或调用模型"
                .into(),
        ));
    }
    effective.system_prompt = prompt;
    Ok(effective)
}

/// Fixed-label, hash-only diagnostic snapshot for post-generation rechecks.
pub fn reply_context_diagnostic(context: &ConversationData) -> Value {
    static HEX64_RE: OnceLock<Regex> = OnceLock::new();
    let re = HEX64_RE.get_or_init(|| Regex::new(r"^[0-9a-f]{64}$").unwrap());
    let known_reasons = [
        "",
        "当前会话没有可读取的消息，请先在浏览器确认聊天记录已加载",
        "最后一条消息是你发送的，等待招聘方回复后再生成",
        "最新消息不是可识别的纯文字，请到浏览器查看并手动处理",
        "招聘方已拒绝沟通，请人工处理",
        "58同城会话中有无法核对发送方的消息，请到浏览器查看",
        "58同城网页的最新消息尚未同步，请稍后重新读取",
        "58同城输入框已有草稿，请先在网页处理",
        "猎聘当前会话已无法继续沟通，请在网页处理",
        "猎聘输入框已有草稿，请在网页处理",
        "猎聘会话受限或输入框有草稿，请在网页处理",
        "猎聘网页和接口的最新消息尚未同步，请稍后重新读取",
        "猎聘会话有草稿，请到网页处理",
    ];
    let last_role = context
        .messages
        .last()
        .map(|m| m.role.as_str())
        .filter(|r| matches!(*r, "user" | "assistant" | "system"))
        .unwrap_or("unknown");
    let fp = if re.is_match(&context.fingerprint) {
        Value::String(context.fingerprint.clone())
    } else {
        Value::Null
    };
    let reason = if known_reasons.contains(&context.reason.as_str()) {
        context.reason.as_str()
    } else {
        "未知会话状态"
    };
    json!({
        "fingerprint": fp,
        "messageCount": context.messages.len(),
        "lastRole": last_role,
        "canReply": context.can_reply,
        "reason": reason,
    })
}

/// Compare message hashes in memory without emitting raw message text or IDs.
pub fn reply_message_relation(before: &ConversationData, after: &ConversationData) -> Value {
    type MsgHash = [[u8; 32]; 3];
    let hash_field = |field: &str, value: &str| -> [u8; 32] {
        let mut h = Sha256::new();
        let encoded = serde_json::to_string(&[field, value]).unwrap_or_default();
        h.update(encoded.as_bytes());
        h.finalize().into()
    };
    let hash_list = |ctx: &ConversationData| -> Option<Vec<MsgHash>> {
        if ctx.messages.is_empty() {
            return None;
        }
        Some(
            ctx.messages
                .iter()
                .map(|m| {
                    [
                        hash_field("role", &m.role),
                        hash_field("content", &m.content),
                        hash_field("id", &m.id),
                    ]
                })
                .collect(),
        )
    };
    let (prev, curr) = (hash_list(before), hash_list(after));
    let comparable = prev.is_some() && curr.is_some();
    if let (Some(previous), Some(current)) = (prev, curr) {
        let mut matched = 0usize;
        for msg in &previous {
            if matched < current.len() && *msg == current[matched] {
                matched += 1;
            }
        }
        let after_is_tail = current.len() <= previous.len()
            && current == previous[previous.len() - current.len()..];
        let last_prev = previous.last().unwrap();
        let last_curr = current.last().unwrap();
        let ids_present = !before.messages.last().unwrap().id.is_empty()
            && !after.messages.last().unwrap().id.is_empty();
        json!({
            "messagesComparable": comparable,
            "afterIsOrderedSubset": matched == current.len(),
            "afterIsTail": after_is_tail,
            "lastMessageRoleEqual": last_curr[0] == last_prev[0],
            "lastMessageContentEqual": last_curr[1] == last_prev[1],
            "lastMessageIdEqual": last_curr[2] == last_prev[2],
            "lastMessageIdsPresent": ids_present,
        })
    } else {
        json!({
            "messagesComparable": false,
            "afterIsOrderedSubset": false,
            "afterIsTail": false,
            "lastMessageRoleEqual": false,
            "lastMessageContentEqual": false,
            "lastMessageIdEqual": false,
            "lastMessageIdsPresent": false,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReplyRecord {
    pub id: String,
    pub job_id: String,
    pub context_hash: String,
    pub status: String,
    pub model: String,
    pub message: String,
    pub source: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReplyState {
    pub status: String,
    pub note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<Job>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<ConversationData>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<ReplyRecord>,
    #[serde(rename = "savedAt", default, skip_serializing_if = "Option::is_none")]
    pub saved_at: Option<String>,
}

/// Narrow storage trait for manual and automated reply workflows.
pub trait ReplyStore: Send + Sync {
    fn check_reply_pending(&self, job_id: &str) -> Result<(), KuraError>;
    fn reply_job(&self, job_id: &str) -> Result<Job, KuraError>;
    fn get_reply(&self, reply_id: &str) -> Result<ReplyRecord, KuraError>;
    fn find_draft_reply(&self, job_id: &str, context_hash: &str) -> Result<Option<ReplyRecord>, KuraError>;
    #[allow(clippy::too_many_arguments)]
    fn save_reply_draft(
        &self,
        reply_id: &str,
        job_id: &str,
        context: &ConversationData,
        model: &str,
        message: &str,
        source: &str,
        usage: Option<&Value>,
    ) -> Result<ReplyRecord, KuraError>;
    fn reserve_reply(
        &self,
        reply_id: &str,
        run_id: &str,
        message: &str,
        daily_limit: Option<u32>,
    ) -> Result<(), KuraError>;
    fn settle_reply(&self, reply_id: &str, status: &str, note: &str) -> Result<(), KuraError>;
    fn resolve_reply(&self, reply_id: &str, status: &str, note: &str) -> Result<(), KuraError>;
    fn mark_reply_contact(&self, job: &Job) -> Result<(), KuraError>;
    fn save_reply_conversation(
        &self,
        job: &Job,
        context: &ConversationData,
    ) -> Result<String, KuraError>;
    fn record_auto_check(
        &self,
        job_id: &str,
        context: &ConversationData,
        status: &str,
        note: &str,
    ) -> Result<(), KuraError>;
    fn record_event(
        &self,
        run_id: Option<&str>,
        level: &str,
        kind: &str,
        message: &str,
        job_id: Option<&str>,
    );
}

#[allow(clippy::too_many_arguments)]
pub async fn generate_reply(
    store: &dyn ReplyStore,
    llm: &dyn LlmProvider,
    adapter: &dyn PlatformAdapter,
    page: &dyn PageHandle,
    job: &Job,
    context: &ConversationData,
    config: &Config,
    control: &Controller,
    run_id: &str,
    source: &str,
) -> Result<ReplyRecord, KuraError> {
    store.check_reply_pending(&job.job_id)?;
    if !context.can_reply {
        return Err(KuraError::Config(context.reason.clone()));
    }
    let req_cfg = reply_request_config(config)?;
    store.record_event(
        Some(run_id),
        "INFO",
        "reply_generate",
        &format!("开始生成回复 · {}", config.llm.model),
        Some(&job.job_id),
    );
    let payload = json!({
        "messages": context.messages,
        "job": { "title": job.title, "company": job.company },
    });
    let request_id = Uuid::new_v4().simple().to_string();
    let result = controlled_request(llm.generate_reply(&req_cfg, payload, &request_id), control)
        .await
        .inspect_err(|_| llm.cancel(&request_id))?;

    control.checkpoint().await?;
    let current = adapter.read_conversation(page, job, config).await?;
    if current.fingerprint != context.fingerprint || !current.can_reply {
        let changed = current.fingerprint != context.fingerprint;
        let diag = json!({
            "classification": if changed { "fingerprint_changed" } else { "reply_became_unavailable" },
            "fingerprintChanged": changed,
            "replyBecameUnavailable": !current.can_reply,
            "before": reply_context_diagnostic(context),
            "after": reply_context_diagnostic(&current),
            "messageRelation": reply_message_relation(context, &current),
        });
        store.record_event(
            Some(run_id),
            "WARNING",
            "reply_generation_recheck",
            &diag.to_string(),
            Some(&job.job_id),
        );
        return Err(KuraError::ConversationChanged(
            "生成期间会话已变化，已丢弃草稿；重新读取后再生成".into(),
        ));
    }

    let message = result
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| KuraError::Ai("模型未返回有效的完整回复".into()))?;

    let reply_id = Uuid::new_v4().simple().to_string();
    let record = store.save_reply_draft(
        &reply_id,
        &job.job_id,
        context,
        &config.llm.model,
        message,
        source,
        result.get("usage"),
    )?;
    let token_note = result
        .get("usage")
        .and_then(|u| u.get("completion_tokens"))
        .and_then(Value::as_u64)
        .map(|n| format!("，输出 {n} Token"))
        .unwrap_or_default();
    store.record_event(
        Some(run_id),
        "INFO",
        "reply_generated",
        &format!("已完整生成 {} 字{token_note}；正文和对话已保存在回复记录", message.chars().count()),
        Some(&job.job_id),
    );
    Ok(record)
}

#[allow(clippy::too_many_arguments)]
pub async fn send_reply(
    store: &dyn ReplyStore,
    adapter: &dyn PlatformAdapter,
    page: &dyn PageHandle,
    job: &Job,
    record: &ReplyRecord,
    message: &str,
    config: &Config,
    control: &Controller,
    run_id: &str,
) -> Result<String, KuraError> {
    let context = adapter.read_conversation(page, job, config).await?;
    if context.fingerprint != record.context_hash || !context.can_reply {
        return Err(KuraError::ConversationChanged(
            "草稿对应的会话已变化，未发送；请重新读取并生成回复".into(),
        ));
    }
    control.checkpoint().await?;
    store.reserve_reply(&record.id, run_id, message, config.run.daily_limit)?;
    store.record_event(
        Some(run_id),
        "INFO",
        "reply_send",
        "已登记发送，正在核对目标并提交完整正文",
        Some(&job.job_id),
    );

    match adapter.send_custom(page, job, message, config).await {
        Ok(result) => {
            let status = if result.status == SendStatus::Sent {
                "sent"
            } else {
                "unknown"
            };
            store.settle_reply(&record.id, status, &result.note)?;
            if status == "sent" {
                let _ = store.record_auto_check(&job.job_id, &context, "sent", &result.note);
            }
            store.record_event(
                Some(run_id),
                if status == "sent" { "INFO" } else { "WARNING" },
                &format!("reply_{status}"),
                &result.note,
                Some(&job.job_id),
            );
            if status != "sent" {
                return Err(KuraError::LayoutChanged(result.note));
            }
            Ok(result.note)
        }
        Err(err) => {
            let clean = clean_error_text(&err.to_string());
            match &err {
                KuraError::ConversationChanged(_) => {
                    let _ = store.settle_reply(&record.id, "not_sent", &clean);
                    store.record_event(
                        Some(run_id),
                        "INFO",
                        "reply_superseded",
                        &clean,
                        Some(&job.job_id),
                    );
                }
                KuraError::ContactNotStarted(_) | KuraError::ClickNotDispatched(_) => {
                    let _ = store.settle_reply(&record.id, "not_sent", &clean);
                    store.record_event(
                        Some(run_id),
                        "WARNING",
                        "reply_not_sent",
                        &clean,
                        Some(&job.job_id),
                    );
                }
                _ => {
                    let note = "回复期间中断或异常，请到网站核对；不会自动重发";
                    let _ = store.settle_reply(&record.id, "unknown", note);
                    store.record_event(
                        Some(run_id),
                        "WARNING",
                        "reply_unknown",
                        note,
                        Some(&job.job_id),
                    );
                }
            }
            Err(err)
        }
    }
}

/// Stateful manual single-conversation reply workflow.
#[derive(Clone)]
pub struct ReplyWorkflow {
    store: Arc<dyn ReplyStore>,
    llm: Arc<dyn LlmProvider>,
    events: EventHub,
    state: Arc<Mutex<ReplyState>>,
}

impl ReplyWorkflow {
    pub fn new(store: Arc<dyn ReplyStore>, llm: Arc<dyn LlmProvider>, events: EventHub) -> Self {
        Self {
            store,
            llm,
            events,
            state: Arc::new(Mutex::new(ReplyState {
                status: "idle".into(),
                note: "选择一个已经沟通过的职位，读取近期对话".into(),
                ..Default::default()
            })),
        }
    }

    pub fn state(&self, platform: Platform) -> ReplyState {
        let st = self.state.lock().unwrap().clone();
        if st
            .job
            .as_ref()
            .is_some_and(|j| j.platform != platform)
        {
            return ReplyState {
                status: "idle".into(),
                note: "请选择当前平台的会话，读取近期对话".into(),
                ..Default::default()
            };
        }
        st
    }

    pub fn reset_for_transport_change(&self) {
        *self.state.lock().unwrap() = ReplyState {
            status: "idle".into(),
            note: "读写方式已切换，请重新读取对话".into(),
            ..Default::default()
        };
    }

    pub fn validate(&self, action: &str, params: &Value) -> Result<Job, KuraError> {
        if !matches!(action, "read" | "generate" | "send") {
            return Err(KuraError::Config("无效的回复操作".into()));
        }
        if action == "send" {
            let reply_id = params
                .get("replyId")
                .or_else(|| params.get("reply_id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let record = self.store.get_reply(reply_id)?;
            if record.status != "draft" {
                return Err(KuraError::Config("这条回复已处理，未重复发送".into()));
            }
            let message = params
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if message.is_empty() {
                return Err(KuraError::Config("回复正文不能为空".into()));
            }
            return self.store.reply_job(&record.job_id);
        }
        let job_id = params
            .get("jobId")
            .or_else(|| params.get("job_id"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let job = self.store.reply_job(job_id)?;
        if action == "generate" {
            let st = self.state.lock().unwrap();
            let same_job = st.job.as_ref().is_some_and(|j| j.job_id == job.job_id);
            if !same_job || st.context.is_none() {
                return Err(KuraError::Config("请先读取这个职位的对话".into()));
            }
        }
        Ok(job)
    }

    pub fn resolve_reply(
        &self,
        platform: Platform,
        reply_id: &str,
        status: &str,
        note: &str,
    ) -> Result<(), KuraError> {
        let record = self.store.get_reply(reply_id)?;
        let job = self.store.reply_job(&record.job_id)?;
        if job.platform != platform {
            return Err(KuraError::Config("请切换到这条回复所属的平台后再核实".into()));
        }
        self.store.resolve_reply(reply_id, status, note)?;
        self.events.reply_updated(&job.job_id, status, note);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn run(
        &self,
        config: &Config,
        adapter: &dyn PlatformAdapter,
        page: &dyn PageHandle,
        action: &str,
        params: &Value,
        control: &Controller,
        run_id: &str,
    ) -> Result<ReplyState, KuraError> {
        if !config.platform.supports_reply() {
            return Err(KuraError::Config(reply_unsupported(config.platform)));
        }
        let job = self.validate(action, params)?;
        if job.platform != config.platform {
            return Err(KuraError::Config("所选会话与当前平台不一致，请重新选择".into()));
        }
        control.checkpoint().await?;

        {
            let mut st = self.state.lock().unwrap();
            if action == "read" {
                *st = ReplyState {
                    job: Some(job.clone()),
                    status: "read".into(),
                    note: "正在读取并核对会话…".into(),
                    ..Default::default()
                };
            } else {
                st.status = action.into();
                st.note = match action {
                    "generate" => "正在生成回复…".into(),
                    _ => "正在核对会话并发送回复…".into(),
                };
            }
        }
        self.events
            .reply_updated(&job.job_id, action, "正在处理会话回复");

        let context = adapter.read_conversation(page, &job, config).await?;
        self.store.mark_reply_contact(&job)?;
        let saved_at = self.store.save_reply_conversation(&job, &context)?;

        let result_state = match action {
            "read" => {
                let existing_draft = self
                    .store
                    .find_draft_reply(&job.job_id, &context.fingerprint)
                    .ok()
                    .flatten();
                let note = if context.reason.is_empty() {
                    "对话已读取，可生成回复".to_string()
                } else {
                    context.reason.clone()
                };
                ReplyState {
                    status: "ready".into(),
                    note,
                    job: Some(job.clone()),
                    context: Some(context),
                    draft: existing_draft,
                    saved_at: Some(saved_at),
                }
            }
            "generate" => {
                let draft = generate_reply(
                    self.store.as_ref(),
                    self.llm.as_ref(),
                    adapter,
                    page,
                    &job,
                    &context,
                    config,
                    control,
                    run_id,
                    "manual",
                )
                .await?;
                ReplyState {
                    status: "draft".into(),
                    note: "草稿已生成，请编辑确认后发送".into(),
                    job: Some(job.clone()),
                    context: Some(context),
                    draft: Some(draft),
                    saved_at: Some(saved_at),
                }
            }
            "send" => {
                let reply_id = params
                    .get("replyId")
                    .or_else(|| params.get("reply_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let message = params
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let record = self.store.get_reply(reply_id)?;
                if context.fingerprint != record.context_hash || !context.can_reply {
                    let mut st = self.state.lock().unwrap();
                    st.context = Some(context);
                    st.draft = None;
                    return Err(KuraError::LayoutChanged(
                        "草稿对应的会话已变化，请重新读取并生成回复".into(),
                    ));
                }
                let sent_note = send_reply(
                    self.store.as_ref(),
                    adapter,
                    page,
                    &job,
                    &record,
                    message,
                    config,
                    control,
                    run_id,
                )
                .await?;
                let mut messages = context.messages.clone();
                messages.push(kura_types::ChatMessage {
                    role: "assistant".into(),
                    content: message.to_string(),
                    supported: true,
                    id: String::new(),
                });
                let cap = config.llm.context_messages as usize;
                if messages.len() > cap {
                    messages.drain(..messages.len() - cap);
                }
                ReplyState {
                    status: "sent".into(),
                    note: sent_note,
                    job: Some(job.clone()),
                    context: Some(ConversationData {
                        messages,
                        can_reply: false,
                        reason: "等待招聘方新消息，再读取对话回复".into(),
                        ..context
                    }),
                    draft: None,
                    saved_at: Some(saved_at),
                }
            }
            _ => unreachable!(),
        };

        *self.state.lock().unwrap() = result_state.clone();
        self.store.record_event(
            Some(run_id),
            "INFO",
            &format!("reply_{action}"),
            &result_state.note,
            Some(&job.job_id),
        );
        self.events
            .reply_updated(&job.job_id, &result_state.status, &result_state.note);
        Ok(result_state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kura_types::ChatMessage;

    fn sample_context(fp: &str, msgs: Vec<(&str, &str, &str)>, can_reply: bool) -> ConversationData {
        ConversationData {
            fingerprint: fp.into(),
            reply_key: fp.into(),
            messages: msgs
                .into_iter()
                .map(|(r, c, id)| ChatMessage {
                    role: r.into(),
                    content: c.into(),
                    supported: true,
                    id: id.into(),
                })
                .collect(),
            can_reply,
            reason: String::new(),
            extra: Default::default(),
        }
    }

    #[test]
    fn message_relation_never_leaks_raw_text() {
        let before = sample_context(
            &"a".repeat(64),
            vec![("user", "秘密薪资123", "m1")],
            true,
        );
        let after = sample_context(
            &"b".repeat(64),
            vec![
                ("user", "秘密薪资123", "m1"),
                ("user", "方便面试吗", "m2"),
            ],
            true,
        );
        let rel = reply_message_relation(&before, &after);
        let text = rel.to_string();
        assert!(!text.contains("秘密薪资"));
        assert!(!text.contains("方便面试"));
        assert!(!text.contains("m1"));
        assert_eq!(rel["messagesComparable"], true);
        assert_eq!(rel["lastMessageIdEqual"], false);
    }

    #[test]
    fn reply_request_config_enforces_utf16_limit() {
        let mut cfg = Config::default();
        assert!(reply_request_config(&cfg).is_ok());
        cfg.llm.system_prompt = "a".repeat(20_000);
        assert!(reply_request_config(&cfg).is_err());
    }
}
