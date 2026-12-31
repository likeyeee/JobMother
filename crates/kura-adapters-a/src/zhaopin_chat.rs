//! Existing Zhaopin sessions are reachable from the "继续沟通" action.
//! Only accept a session after matching its original outgoing receipt.
use super::ZhaopinAdapter;
use crate::common::{build_conversation, sha256_hex, ConversationMessage};
use kura_types::{
    ChatMessage, Config, ConversationData, Job, KuraError, PageHandle, Platform, SendResult,
    SendStatus,
};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tokio::time::sleep;
use uuid::Uuid;

const CHAT_JS: &str = include_str!("zhaopin_chat.js");

#[derive(Clone, Debug)]
pub(super) struct ChatBinding {
    job: String,
    page: String,
    token: String,
}

fn args(job: &Job, token: &str, op: &str) -> Value {
    json!({"op":op,"url":job.url,"id":job.job_id.trim_start_matches("zhaopin:"),
        "title":job.title,"company":job.company,"token":token})
}

fn point(v: &Value) -> Option<(f64, f64)> {
    Some((v["x"].as_f64()?, v["y"].as_f64()?))
}

impl ZhaopinAdapter {
    pub(super) async fn read_existing_chat(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<ConversationData, KuraError> {
        let (expected_id, canonical) = kura_types::models::canonical_job_url(&job.url)?;
        let Some(proof) = job
            .extra
            .get("originalGreetingDigest")
            .and_then(Value::as_str)
            .filter(|h| h.len() == 64)
        else {
            return Err(KuraError::ConversationChanged(
                "智联缺少原投递招呼记录，未打开会话".into(),
            ));
        };
        if job.platform != Platform::Zhaopin
            || job.job_id != expected_id
            || job.url != canonical
            || job.company.is_empty()
            || job.title.is_empty()
        {
            return Err(KuraError::ConversationChanged(
                "智联历史职位身份不完整，未打开会话".into(),
            ));
        }
        let timeout = Duration::from_secs(config.browser.timeout_seconds.min(16) as u64);
        let token = Uuid::new_v4().simple().to_string();
        let bound = self.state.lock().unwrap().chat.take();
        if bound
            .as_ref()
            .is_none_or(|p| p.page != page.id() || p.job != job.job_id)
        {
            let draft = page
                .evaluate(
                    "Boolean(document.querySelector('textarea.im-sender__input')?.value?.trim())",
                )
                .await?;
            if draft != false {
                return Err(KuraError::ConversationChanged(
                    "当前页面有未发送草稿或状态不明，未切换".into(),
                ));
            }
            page.goto(&job.url).await?;
            let deadline = Instant::now() + timeout;
            loop {
                self.gate(page, false).await?;
                let target = page
                    .evaluate_with_arg(CHAT_JS, args(job, &token, "open"))
                    .await?;
                if let Some((x, y)) = point(&target) {
                    page.click_guarded(&token, x, y).await?;
                    break;
                }
                if Instant::now() >= deadline {
                    return Err(KuraError::ConversationChanged(
                        "智联原职位未显示可核对的继续沟通入口，未建立新联系".into(),
                    ));
                }
                sleep(Duration::from_millis(250)).await;
            }
        }
        let deadline = Instant::now() + timeout;
        let mut seen = false;
        let mut previous = None;
        loop {
            self.gate(page, false).await?;
            let raw = page
                .evaluate_with_arg(CHAT_JS, args(job, &token, "read"))
                .await?;
            if let Some(rows) = raw["messages"].as_array() {
                seen = true;
                let confirmed = rows
                    .iter()
                    .filter(|m| {
                        m["role"] == "assistant"
                            && m["delivered"] == true
                            && m["content"]
                                .as_str()
                                .is_some_and(|s| sha256_hex(s.trim().as_bytes()) == proof)
                    })
                    .count()
                    == 1;
                if confirmed && previous.as_ref() == Some(&raw) {
                    let items: Vec<ConversationMessage> =
                        serde_json::from_value(raw["messages"].clone()).map_err(|_| {
                            KuraError::LayoutChanged("智联消息格式已变化，未回复".into())
                        })?;
                    let context = build_conversation(&items, config.llm.context_messages as usize);
                    let reason = if raw["draft"] != false {
                        "智联输入框有草稿，已保留".into()
                    } else if raw["disabled"] != false {
                        "智联会话当前不可发送".into()
                    } else {
                        context.reason
                    };
                    self.state.lock().unwrap().chat = Some(ChatBinding {
                        job: job.job_id.clone(),
                        page: page.id().to_owned(),
                        token,
                    });
                    let scoped = |s: &str| sha256_hex(format!("{}|{s}", job.job_id).as_bytes());
                    return Ok(ConversationData {
                        fingerprint: scoped(&context.fingerprint),
                        reply_key: scoped(&context.reply_key),
                        messages: context
                            .messages
                            .into_iter()
                            .map(|m| ChatMessage {
                                content: m.content,
                                role: m.role,
                                supported: m.supported,
                                id: m.id,
                            })
                            .collect(),
                        can_reply: context.can_reply && reason.is_empty(),
                        reason,
                        extra: Default::default(),
                    });
                }
                previous = Some(raw);
            } else {
                previous = None;
            }
            if Instant::now() >= deadline {
                return Err(KuraError::ConversationChanged(
                    if seen {
                        "智联会话中未确认唯一的原招呼和送达标记，未回复"
                    } else {
                        "智联聊天页未能核对会话、职位链接、标题和公司，未回复"
                    }
                    .into(),
                ));
            }
            sleep(Duration::from_millis(380)).await;
        }
    }

    pub(super) async fn reply_in_chat(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        text: &str,
        config: &Config,
    ) -> Result<SendResult, KuraError> {
        let pin = self
            .state
            .lock()
            .unwrap()
            .chat
            .take()
            .filter(|x| x.page == page.id() && x.job == job.job_id)
            .ok_or_else(|| {
                KuraError::ConversationChanged("智联会话未绑定原职位，请重新读取".into())
            })?;
        if text.trim().is_empty()
            || text.encode_utf16().count() > 500
            || text.chars().any(char::is_control)
        {
            return Err(KuraError::ContactNotStarted(
                "智联回复限单行 1 至 500 字".into(),
            ));
        }
        let mut input = args(job, &pin.token, "focus");
        input["text"] = json!(text);
        self.gate(page, false).await?;
        if page.evaluate_with_arg(CHAT_JS, input.clone()).await?["focused"] != true {
            return Err(KuraError::ConversationChanged(
                "智联最新消息、输入框或对话对象变化，未发送".into(),
            ));
        }
        page.insert_text(text).await?;
        input["op"] = json!("submit");
        let end = Instant::now() + Duration::from_secs(4);
        loop {
            self.gate(page, false).await?;
            let ready = page.evaluate_with_arg(CHAT_JS, input.clone()).await?;
            if let Some((x, y)) = point(&ready) {
                page.click_guarded(&pin.token, x, y).await?;
                break;
            }
            if ready["waiting"] != true || Instant::now() >= end {
                return Err(KuraError::ConversationChanged(
                    "智联会话或草稿变化，未点击发送".into(),
                ));
            }
            sleep(Duration::from_millis(160)).await;
        }
        self.state.lock().unwrap().chat = Some(pin);
        input["op"] = json!("receipt");
        let end =
            Instant::now() + Duration::from_secs(config.browser.timeout_seconds.min(12) as u64);
        while Instant::now() < end {
            self.gate(page, false).await?;
            if page.evaluate_with_arg(CHAT_JS, input.clone()).await?["confirmed"] == true {
                return Ok(SendResult::new(
                    SendStatus::Sent,
                    "智联当前会话新增本人回复，唯一原文和送达状态一致",
                    Some(text.to_owned()),
                ));
            }
            sleep(Duration::from_millis(280)).await;
        }
        Ok(SendResult::new(
            SendStatus::Unknown,
            "智联未取得明确回复回执，请核对网页，不会自动重发",
            None,
        ))
    }
}
