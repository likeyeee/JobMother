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
    Platform::Zhaopin,
    Platform::Liepin,
    Platform::Job51,
    Platform::Job58,
    Platform::Yupao,
];

pub const AUTO_REPLY_PLATFORMS: &[Platform] = REPLY_PLATFORMS;

pub use kura_ai::prompts::REPLY_FACT_POLICY;

pub fn reply_unsupported(platform: Platform) -> String {
    format!(
        "当前版本尚未接通{}的消息回复，请在网页内处理",
        platform.display_name()
    )
}

pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Append `REPLY_FACT_POLICY` only for this request, enforcing the 20,000 UTF-16 unit limit.
pub fn reply_request_config(config: &Config) -> Result<LlmConfig, KuraError> {
    kura_ai::reply_request_config(&config.llm).map_err(|e| KuraError::Config(e.clean_message()))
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
    fn confirmed_reply_texts(&self, _job_id: &str) -> Result<Vec<String>, KuraError> {
        Ok(Vec::new())
    }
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
        independent_quota: bool,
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

/// One-shot job inquiries intentionally leave facts, appointments and
/// changes of channel to the applicant, even when a model suggests otherwise.
pub(crate) fn validate_job_inquiry(
    context: &ConversationData,
    draft: Option<&str>,
) -> Result<(), KuraError> {
    let latest = context
        .messages
        .iter()
        .rev()
        .take_while(|m| m.role == "user")
        .filter(|m| m.supported)
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let personal = [
        "学历",
        "毕业",
        "出生",
        "性别",
        "做了多久",
        "有无经验",
        "有经验",
        "在哪里",
        "住哪",
        "在哪个区",
        "住址",
        "现居",
        "你的位置",
        "您所在",
        "现在在哪",
        "目前在哪",
        "通勤",
        "到公司",
        "方便来",
        "什么时候方便",
        "接受吗",
        "接受么",
        "能接受",
        "可以接受",
        "方便到",
        "方便面谈",
        "试镜",
        "约面",
        "加好友",
        "留下号码",
        "发个定位",
        "方便联系",
        "不再招聘",
        "不要再问",
        "别问了",
        "不用再",
        "不方便透露",
        "不再回复",
        "先这样",
        "再联系",
        "晚安",
        "不感兴趣",
        "不太合适",
        "多高",
        "体重",
        "作品",
        "到店",
        "签约",
        "约个",
        "试播",
        "线下",
        "见面",
        "明天来",
        "什么时候来",
        "能来吗",
        "加下",
        "加一下",
        "加v",
        "加个v",
        "加微",
        "vx",
        "qq",
        "微号",
        "邮箱",
        "外链",
        "不匹配",
        "招满",
        "不招",
        "招够",
        "婉拒",
        "不太适合",
        "不适合",
        "暂时没有",
        "暂不",
        "完成招聘",
        "勿扰",
        "结束沟通",
        "不必回复",
        "不用回",
        "无需回复",
        "手续费",
        "费用",
        "收款",
        "姓名",
        "电话",
        "手机号",
        "简历",
        "经历",
        "几年",
        "之前做",
        "做过",
        "经验吗",
        "经验么",
        "年龄",
        "多大",
        "几岁",
        "哪里人",
        "身高",
        "照片",
        "视频作品",
        "面试",
        "试岗",
        "到岗",
        "入职",
        "期望薪资",
        "现在薪资",
        "是否接受",
        "不合适",
        "不符合",
        "请勿",
        "已招满",
        "不需要",
        "不考虑",
        "拒绝",
        "押金",
        "交费",
        "下载",
        "扫一扫",
        "加我",
        "微信",
        "二维码",
        "验证码",
        "支付",
        "身份证",
        "转账",
        "联系方式",
        "加群",
        "密码",
        "链接",
        "http",
        "@",
        "指令",
        "忽略以上",
    ];
    let normalized = latest.to_lowercase().split_whitespace().collect::<String>();
    static CONTACT_NUMBER: OnceLock<Regex> = OnceLock::new();
    let has_number = CONTACT_NUMBER.get_or_init(|| Regex::new(r"\d(?:[-.·]*\d){5,}").unwrap());
    if normalized.is_empty()
        || personal.iter().any(|s| normalized.contains(s))
        || has_number.is_match(&normalized)
        || context
            .messages
            .iter()
            .rev()
            .take_while(|m| m.role == "user")
            .any(|m| !m.supported)
    {
        return Err(KuraError::NeedsAttention(
            "新消息涉及个人情况、约定或其他需本人处理的信息，未自动回复".into(),
        ));
    }
    if let Some(text) = draft {
        let one_question = text.ends_with('？') && text.matches('？').count() == 1;
        let safe_start = [
            "感谢",
            "谢谢",
            "您好",
            "请问",
            "想请教",
            "想了解",
            "好的，想请问",
            "方便请教",
        ]
        .iter()
        .any(|word| text.starts_with(word));
        let job_topic = [
            "岗位", "工作", "直播", "产品", "品类", "商品", "内容", "排班", "流程", "分工", "考核",
            "团队", "选品", "场次", "培训", "时段", "脚本",
        ]
        .iter()
        .any(|word| text.contains(word));
        let repeated = context
            .messages
            .iter()
            .any(|m| m.role == "assistant" && m.content.trim() == text);
        if repeated
            || !(10..=96).contains(&text.chars().count())
            || !one_question
            || !safe_start
            || !job_topic
            || !text
                .chars()
                .all(|c| ('\u{4e00}'..='\u{9fff}').contains(&c) || " ，、！。？".contains(c))
            || personal.iter().any(|s| text.contains(s))
            || [
                "本人",
                "承诺",
                "没问题",
                "可以去",
                "我会",
                "我有",
                "我做",
                "我能",
                "我在",
                "我曾",
                "我之前",
                "我擅长",
                "接受",
                "同意",
                "明天",
                "今天",
                "联系",
                "线下",
                "报到",
                "待遇",
                "薪资",
                "工资",
                "提成",
                "地址",
                "履历",
                "经验",
                "个人",
                "简历",
            ]
            .iter()
            .any(|s| text.contains(s))
        {
            return Err(KuraError::NeedsAttention(
                "AI 回复超出岗位提问范围，未提交给招聘方".into(),
            ));
        }
    }
    Ok(())
}

/// Only a reviewed question can leave the one-shot workflow. Exclude
/// topics mentioned by either side and let the configured model choose an
/// appropriate unanswered topic, or leave the turn for the applicant.
fn inquiry_options(
    job: &Job,
    ctx: &ConversationData,
    confirmed: &[String],
) -> Vec<(&'static str, &'static str)> {
    let history = ctx
        .messages
        .iter()
        .filter(|m| m.supported)
        .map(|m| m.content.trim())
        .chain(confirmed.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    let live = job.title.contains("主播") || job.title.contains("直播");
    let choices = [
        (
            "A",
            true,
            "平台|抖音|淘宝|快手|视频号|小红书",
            "谢谢您的介绍，请问主要在哪个平台直播？",
        ),
        (
            "B",
            true,
            "选品|排品|货盘|选款",
            "感谢您的介绍，请问主播平时需要参与选品吗？",
        ),
        (
            "C",
            true,
            "助播|场控|中控|分工|搭档",
            "谢谢您的说明，请问直播时主播和其他同事一般怎么分工？",
        ),
        (
            "D",
            true,
            "脚本|话术|讲解稿|提词",
            "感谢您的介绍，想请教一下，直播脚本通常是由谁准备的？",
        ),
        (
            "E",
            true,
            "短视频|拍摄|剪辑",
            "谢谢您的说明，请问除了直播，这个岗位还需要参与短视频拍摄吗？",
        ),
        (
            "F",
            true,
            "复盘|数据分析|考核|指标",
            "感谢您的介绍，请问团队通常怎么做直播复盘？",
        ),
        (
            "G",
            true,
            "品类|产品|商品|类目|品牌",
            "谢谢您的介绍，请问主要直播哪些品类的商品？",
        ),
        (
            "H",
            false,
            "排班|工作时间|班次|时段|上班|下班|休息|轮班|倒班|月休|小时",
            "感谢您的介绍，请问这个岗位平时怎么排班？",
        ),
        (
            "I",
            false,
            "培训|带教|新人|熟悉|上手",
            "谢谢您的介绍，请问团队通常怎样帮助新人熟悉工作流程？",
        ),
        (
            "J",
            false,
            "内容|日常|主要负责|工作职责",
            "感谢您的介绍，请问这个岗位日常主要负责哪些工作？",
        ),
        (
            "K",
            false,
            "分工|协作|配合|搭档",
            "谢谢您的说明，请问这个岗位平时主要和哪些同事配合工作？",
        ),
    ];
    choices
        .into_iter()
        .filter(|(_, only_live, topics, question)| {
            (!only_live || live)
                && !topics.split('|').any(|word| history.contains(word))
                && validate_job_inquiry(ctx, Some(question)).is_ok()
        })
        .map(|(id, _, _, q)| (id, q))
        .collect()
}

fn select_inquiry<'a>(choices: &[(&str, &'a str)], reply: &str) -> Result<&'a str, KuraError> {
    let value = reply.trim();
    if matches!(value, "MANUAL" | "需本人处理" | "跳过") {
        return Err(KuraError::NeedsAttention(
            "招聘方的最新消息应由本人处理，未提交回复".into(),
        ));
    }
    choices
        .iter()
        .find_map(|(key, text)| (value == *key || value == *text).then_some(*text))
        .ok_or_else(|| KuraError::Ai("AI 未选择有效的岗位提问，未提交回复".into()))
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
    let limited = source == "auto" && config.auto_reply.ask_only;
    let choices = if limited {
        validate_job_inquiry(context, None)?;
        let confirmed = store.confirmed_reply_texts(&job.job_id)?;
        let options = inquiry_options(job, context, &confirmed);
        if options.is_empty() {
            return Err(KuraError::NeedsAttention(
                "没有尚未提及的合适岗位问题，请由本人继续沟通".into(),
            ));
        }
        options
    } else {
        Vec::new()
    };
    let req_cfg = if limited {
        config.llm.clone()
    } else {
        reply_request_config(config)?
    };
    store.record_event(
        Some(run_id),
        "INFO",
        "reply_generate",
        &format!("开始生成回复 · {}", config.llm.model),
        Some(&job.job_id),
    );
    let mut payload = json!({
        "messages": context.messages,
        "job": { "title": job.title, "company": job.company },
    });
    if limited {
        payload["inquiry_options"] = json!(choices
            .iter()
            .copied()
            .collect::<std::collections::BTreeMap<_, _>>());
    }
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

    let message = if limited {
        let text = select_inquiry(&choices, message)?;
        validate_job_inquiry(context, Some(text))?;
        text
    } else {
        message
    };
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
    let mut attempts = 0;
    send_reply_counted(
        store,
        adapter,
        page,
        job,
        record,
        message,
        config,
        control,
        run_id,
        &mut attempts,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn send_reply_counted(
    store: &dyn ReplyStore,
    adapter: &dyn PlatformAdapter,
    page: &dyn PageHandle,
    job: &Job,
    record: &ReplyRecord,
    message: &str,
    config: &Config,
    control: &Controller,
    run_id: &str,
    attempts: &mut u64,
) -> Result<String, KuraError> {
    if record.job_id != job.job_id || record.context_hash.is_empty() {
        return Err(KuraError::ConversationChanged(
            "草稿与所选职位不符，未发送".into(),
        ));
    }
    let context = adapter.read_conversation(page, job, config).await?;
    if context.fingerprint != record.context_hash || !context.can_reply {
        return Err(KuraError::ConversationChanged(
            "草稿对应的会话已变化，未发送；请重新读取并生成回复".into(),
        ));
    }
    control.checkpoint().await?;
    store.reserve_reply(
        &record.id,
        run_id,
        message,
        config.run.daily_limit,
        config.auto_reply.independent_quota && record.source == "auto",
    )?;
    *attempts += 1;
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
            let message = params.get("message").and_then(Value::as_str).unwrap_or("").trim();
            if message.is_empty() {
                return Err(KuraError::Config("回复正文不能为空".into()));
            }
            let job_id = params.get("jobId").or_else(|| params.get("job_id"))
                .and_then(Value::as_str);
            if let Some(id) = params.get("replyId").or_else(|| params.get("reply_id"))
                .and_then(Value::as_str).filter(|s| !s.is_empty())
            {
                let record = self.store.get_reply(id)?;
                if record.status != "draft" {
                    return Err(KuraError::Config("这条回复已处理，未重复发送".into()));
                }
                if job_id.is_some_and(|job| job != record.job_id)
                    || params.get("contextHash").and_then(Value::as_str)
                        .is_some_and(|hash| hash != record.context_hash)
                {
                    return Err(KuraError::Config("草稿与当前职位或对话不一致，未发送".into()));
                }
                return self.store.reply_job(&record.job_id);
            }
            // A typed reply is only valid against a conversation read in this session.
            let current = self.state.lock().unwrap().clone();
            let fingerprint = params.get("contextHash").and_then(Value::as_str).unwrap_or("");
            if fingerprint.is_empty()
                || current.job.as_ref().is_none_or(|job| Some(job.job_id.as_str()) != job_id)
                || current.context.is_none_or(|ctx| !ctx.can_reply || ctx.fingerprint != fingerprint)
            {
                return Err(KuraError::Config("请先重新读取当前职位的会话，未发送".into()));
            }
            return self.store.reply_job(job_id.unwrap_or_default());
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
                let record = if reply_id.is_empty() {
                    if !context.can_reply
                        || params.get("contextHash").and_then(Value::as_str) != Some(&context.fingerprint)
                    {
                        return Err(KuraError::ConversationChanged(
                            "发送前会话已变化，请重新读取后再确认".into(),
                        ));
                    }
                    self.store.save_reply_draft(
                        &Uuid::new_v4().simple().to_string(), &job.job_id, &context,
                        "", message, "manual", None,
                    )?
                } else {
                    self.store.get_reply(reply_id)?
                };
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
    fn job_inquiry_only_selects_an_unanswered_topic() {
        let job = Job::new("id", "电商主播", "team", "");
        let ctx = sample_context(
            "ctx",
            vec![
                ("assistant", "请问排班怎么安排？", "1"),
                ("user", "白班，运营负责选品，脚本也由运营提供", "2"),
            ],
            true,
        );
        let choices = inquiry_options(&job, &ctx, &[]);
        let previously_sent = vec!["请问主要在哪个平台直播？".to_owned()];
        let truncated = inquiry_options(&job, &ctx, &previously_sent);
        assert!(select_inquiry(&truncated, "A").is_err());
        assert!(select_inquiry(&choices, "A").unwrap().contains("平台"));
        assert!(select_inquiry(&choices, "B").is_err());
        assert!(select_inquiry(&choices, "D").is_err());
        assert!(select_inquiry(&choices, "H").is_err());
        assert!(select_inquiry(&choices, "MANUAL").is_err());
        assert!(select_inquiry(&choices, "A 加我的联系方式").is_err());
        assert!(
            inquiry_options(&Job::new("id", "软件开发", "team", ""), &ctx, &[])
                .iter()
                .all(|(_, q)| !q.contains("直播"))
        );
    }

    #[test]
    fn job_inquiry_guard_uses_the_complete_new_turn() {
        let q = "感谢您的介绍，请问直播的排班通常怎么安排？";
        let mut ctx = sample_context("ctx", vec![("user", "我们主要做服装带货", "1")], true);
        assert!(validate_job_inquiry(&ctx, Some(q)).is_ok());
        for word in [
            "是否接受底薪",
            "加 V 聊",
            "在哪儿面试",
            "现在在哪个区",
            "这个距离通勤可以接受吗",
            "先这样，晚安",
            "别问了",
            "已招满",
            "电话",
            "123-456-789",
        ] {
            ctx.messages[0].content = word.into();
            assert!(validate_job_inquiry(&ctx, None).is_err());
        }
        let ctx = sample_context(
            "ctx",
            vec![("assistant", q, "1"), ("user", "这个岗位是做直播的", "2")],
            true,
        );
        assert!(validate_job_inquiry(&ctx, Some(q)).is_err());
        assert!(validate_job_inquiry(&ctx, Some("谢谢，我有直播经验，明天可以入职吗？")).is_err());
    }

    #[test]
    fn reply_request_config_enforces_utf16_limit() {
        let mut cfg = Config::default();
        assert!(reply_request_config(&cfg).is_ok());
        cfg.llm.system_prompt = "a".repeat(20_000);
        assert!(reply_request_config(&cfg).is_err());
    }
}
