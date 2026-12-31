//! Core task runner supporting `login`, `preview`, `send`, `diagnose`, and `verify` modes.

use crate::approved_jobs::{
    assert_approved_metadata, prepare_approved_jobs, validate_allowed_job_ids, ApprovedJob,
};
use crate::control::{controlled_request, ControlGuard, Controller};
use crate::event_hub::EventHub;
use crate::store_adapter::StorageBackend;
use kura_ai::employment::employment_rejection;
use kura_ai::greeting::{
    greeting_input_hash, validate_greeting_evidence, validate_zhaopin_greeting,
};
use kura_ai::llm::to_types_profile;
use kura_ai::matching::evaluate_match;
use kura_ai::resume::ResumeDocument;
use kura_ai::review::{
    build_review_request_payload, business_enabled, failure_reason, targets, title_rejection,
    validate_business_decision, validate_targets, BusinessRuleInput, JobDecision,
};
use kura_ai::source_text::{compact, readable};
use kura_storage::lock::task_lock;
use kura_storage::store::{RunPatch, RunRecord};
use kura_storage::{ensure_private_dir, set_private_file_permissions, Store};
use kura_types::error::clean_error_text;
use kura_types::{
    readable_salary, render_message, validate_platform, BrowserDriver, Config, Job, KuraError,
    LlmProvider, MatchMode, MessageMode, PageHandle, Platform, PlatformAdapter, RunMode,
    SendResult, SendStatus, SkipCode,
};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub const JOB51_MESSAGE: &str = "[前程无忧在线简历投递；网页端不发送招呼正文]";
pub const JOB51_NO_CHAT: &str = "该前程无忧职位不支持在线沟通";
pub const JOB58_MESSAGE: &str = "[58同城简历投递；不发送招呼]";
pub const JOB58_GREETING: &str = "[58同城简历投递；投递成功后经微聊打招呼]";
pub const YUPAO_MESSAGE: &str = "[鱼泡网免费聊；默认招呼以平台回执为准]";
pub const ZHAOPIN_PLATFORM_MESSAGE: &str = "[智联在线简历投递；网站同时发送平台招呼]";
pub const PLATFORM_DEFAULT_MESSAGE: &str = "[仅发起平台沟通；不发送配置模板]";

pub struct RunOptions {
    pub mode: RunMode,
    pub verify_job_id: Option<String>,
    pub run_id: Option<String>,
    pub restart_scan: bool,
    pub deadline: Option<f64>,
    pub control_guard: Option<ControlGuard>,
    pub allowed_job_ids: Option<Vec<String>>,
    pub approved_jobs: Option<Value>,
    pub resume: Option<ResumeDocument>,
    pub app_version: String,
    pub cancel: CancellationToken,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            mode: RunMode::Preview,
            verify_job_id: None,
            run_id: None,
            restart_scan: false,
            deadline: None,
            control_guard: None,
            allowed_job_ids: None,
            approved_jobs: None,
            resume: None,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            cancel: CancellationToken::new(),
        }
    }
}

#[derive(Default)]
struct RunCounts {
    scanned: u64,
    matched: u64,
    sent: u64,
    skipped: u64,
    errors: u64,
}

pub struct Runner {
    config: Config,
    store: Arc<Store>,
    events: EventHub,
    llm: Option<Arc<dyn LlmProvider>>,
    resume: Option<ResumeDocument>,
    run_id: String,
    send: bool,
    control: Controller,
    restart_scan: bool,
    allowed_job_ids: Option<HashSet<String>>,
    approved_jobs: Option<HashMap<String, ApprovedJob>>,
    checked_allowed_ids: HashSet<String>,
    scan_id: String,
    known_ids: HashSet<String>,
    new_scans: u64,
    review_errors: u32,
    counts: RunCounts,
    attempts: u64,
    reserved_job: Option<String>,
    filter_warning_logged: bool,
    consecutive_errors: u32,
    unconfirmed: u64,
    phase: &'static str,
    greeting_unavailable: bool,
}

fn yupao_outgoing(message: &str) -> String {
    static NL_RE: OnceLock<Regex> = OnceLock::new();
    let re = NL_RE.get_or_init(|| Regex::new(r"\s*[\r\n]+\s*").unwrap());
    re.replace_all(message, " ").trim().to_string()
}

fn yupao_text_problem(text: &str) -> Option<String> {
    static PHONE_RE: OnceLock<Regex> = OnceLock::new();
    if text.is_empty() {
        return Some("正文为空".into());
    }
    if text.chars().count() > 300 {
        return Some("超过鱼泡网单条消息 300 字的限制".into());
    }
    let phone = PHONE_RE.get_or_init(|| Regex::new(r"1[3-9][0-9]{9}").unwrap());
    for m in phone.find_iter(text) {
        let before_ok = text[..m.start()]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_digit());
        let after_ok = text[m.end()..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_digit());
        if before_ok && after_ok {
            return Some("正文含手机号，鱼泡网会拦截并改为交换电话".into());
        }
    }
    None
}

fn validate_grounded_decision(
    raw: &Value,
    roles: &[String],
    job: &Job,
    biz: Option<&kura_types::BusinessConfig>,
) -> Result<JobDecision, String> {
    let obj = raw
        .as_object()
        .ok_or_else(|| "岗位复核返回格式无效".to_string())?;
    let decision = obj
        .get("decision")
        .and_then(Value::as_str)
        .filter(|d| matches!(*d, "matched" | "rejected" | "uncertain"))
        .ok_or_else(|| "岗位复核返回格式无效".to_string())?;
    let reason = obj
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 500)
        .ok_or_else(|| "岗位复核缺少原因".to_string())?;
    let matched_role = obj
        .get("matched_role")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if decision == "matched" && !roles.contains(&matched_role) {
        return Err("岗位复核返回了未选择的求职方向".into());
    }
    if decision != "matched" && !matched_role.is_empty() {
        return Err("未匹配的岗位不能指定匹配方向".into());
    }
    let evidence: Vec<String> = obj
        .get("evidence")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if evidence.len() > 3 || (decision != "uncertain" && evidence.is_empty()) {
        return Err("岗位复核缺少可核对的职责依据，本岗位未投递".into());
    }
    let jd_compact = compact(&job.description);
    for quote in &evidence {
        let q_len = quote.trim().chars().count();
        if !(5..=500).contains(&q_len) || !jd_compact.contains(&compact(quote)) {
            return Err("岗位复核缺少可核对的职责依据，本岗位未投递".into());
        }
    }
    let business = if let Some(b_cfg) = biz {
        let b_val = obj
            .get("business")
            .ok_or_else(|| "业务复核缺少可核对的来源依据，本岗位未投递".to_string())?;
        let mut pos = serde_json::Map::new();
        pos.insert("title".into(), json!(readable(&job.title)));
        pos.insert("company".into(), json!(readable(&job.company)));
        pos.insert("tags".into(), json!(readable(&job.tags)));
        pos.insert("description".into(), json!(readable(&job.description)));
        pos.insert("company_industry".into(), json!(readable(&job.company_industry)));
        pos.insert("company_description".into(), json!(readable(&job.company_description)));
        let rule = BusinessRuleInput {
            include_any: b_cfg.include_any.clone(),
            exclude: b_cfg.exclude.clone(),
        };
        Some(validate_business_decision(b_val, &pos, &rule).map_err(|e| e.to_string())?)
    } else {
        None
    };
    Ok(JobDecision {
        decision: decision.to_string(),
        matched_role,
        reason: reason.to_string(),
        evidence,
        business,
    })
}

impl Runner {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: Config,
        store: Arc<Store>,
        events: EventHub,
        llm: Option<Arc<dyn LlmProvider>>,
        run_id: String,
        send: bool,
        opts: &RunOptions,
    ) -> Result<Self, KuraError> {
        if opts.allowed_job_ids.is_some() && !send {
            return Err(KuraError::Config("批准职位范围仅用于真实投递任务".into()));
        }
        if opts.approved_jobs.is_some() && opts.allowed_job_ids.is_none() {
            return Err(KuraError::Config(
                "批准职位快照必须同时指定批准编号范围".into(),
            ));
        }
        let (allowed_set, approved_map) = if let Some(raw_ids) = &opts.allowed_job_ids {
            let validated = validate_allowed_job_ids(config.platform, raw_ids)?;
            let prepared = prepare_approved_jobs(
                config.platform,
                &validated,
                opts.approved_jobs.as_ref(),
                |id| store.get_job(id),
            )?;
            (Some(validated.into_iter().collect()), Some(prepared))
        } else {
            (None, None)
        };

        let backend = Arc::new(StorageBackend::with_events(store.clone(), events.clone()));
        let control = Controller::new(
            backend,
            run_id.clone(),
            opts.deadline,
            opts.control_guard.clone(),
            opts.cancel.clone(),
        );

        Ok(Self {
            config,
            store,
            events,
            llm,
            resume: opts.resume.clone(),
            run_id,
            send,
            control,
            restart_scan: opts.restart_scan,
            allowed_job_ids: allowed_set,
            approved_jobs: approved_map,
            checked_allowed_ids: HashSet::new(),
            scan_id: String::new(),
            known_ids: HashSet::new(),
            new_scans: 0,
            review_errors: 0,
            counts: RunCounts::default(),
            attempts: 0,
            reserved_job: None,
            filter_warning_logged: false,
            consecutive_errors: 0,
            unconfirmed: 0,
            phase: "list",
            greeting_unavailable: false,
        })
    }

    pub fn controller(&self) -> &Controller {
        &self.control
    }

    fn log(&self, kind: &str, message: impl Into<String>, job: Option<&Job>, level: &str) {
        let msg = message.into();
        let job_id = job.map(|j| j.job_id.as_str());
        let _ = self
            .store
            .record_event(Some(&self.run_id), level, kind, &msg, job_id);
        self.events.log(Some(&self.run_id), level, kind, job_id, msg);
    }

    fn update_run(&self) {
        let _ = self.store.update_run(
            &self.run_id,
            &RunPatch {
                scanned: Some(self.counts.scanned as i64),
                matched: Some(self.counts.matched as i64),
                sent: Some(self.counts.sent as i64),
                skipped: Some(self.counts.skipped as i64),
                errors: Some(self.counts.errors as i64),
                attempts: Some(self.attempts as i64),
                ..Default::default()
            },
        );
        self.events.run_updated(
            &self.run_id,
            if self.control.is_paused() {
                "paused"
            } else {
                "running"
            },
            self.counts.scanned,
            self.counts.matched,
            self.counts.sent,
            self.counts.skipped,
            self.counts.errors,
            "",
        );
        self.events.progress(
            &self.run_id,
            self.phase,
            if self.send {
                self.attempts
            } else {
                self.counts.scanned
            },
            if self.send {
                Some(self.config.run.max_sends as u64)
            } else {
                self.config.search.max_jobs
            },
            "",
        );
    }

    fn skip(&mut self, job: &Job, reason: &str, code: SkipCode, rule: Value) {
        let _ = self
            .store
            .record_skip(&self.run_id, job, code.as_str(), reason, &rule);
        let _ = self.store.skip_greeting(&self.run_id, &job.job_id, reason);
        self.counts.skipped += 1;
        self.log(
            "skip",
            format!("{} · {}：{reason}", job.company, job.title),
            Some(job),
            "INFO",
        );
        self.update_run();

        if !self.filter_warning_logged
            && code.is_filter_code()
            && self.counts.scanned >= 20
            && self.counts.matched == 0
            && self.counts.skipped == self.counts.scanned
        {
            if let Ok(summary) = self.store.skip_summary(&self.run_id) {
                if summary.len() == 1 {
                    self.filter_warning_logged = true;
                    let condition = if code == SkipCode::DescriptionMissing {
                        format!(
                            "当前要求全部满足：{}；",
                            self.config.match_config.description_all.join("、")
                        )
                    } else {
                        String::new()
                    };
                    self.log(
                        "filter_warning",
                        format!(
                            "前 {} 个职位均因“{}”被跳过；{condition}可在工作台检查生效条件，当前仍按原条件继续",
                            self.counts.scanned,
                            code.label()
                        ),
                        None,
                        "WARNING",
                    );
                }
            }
        }
    }

    fn contacted_note(&self, note: &str) -> String {
        match self.config.platform {
            Platform::Job51 | Platform::Job58 => {
                format!("{}，未重复投递", note.replace("已沟通", "已申请"))
            }
            Platform::Yupao => format!("{note}（继续聊），未重复发起免费聊"),
            _ => note.to_string(),
        }
    }

    fn assert_approved_identity(&self, job: &Job, selected_id: &str) -> Result<(), KuraError> {
        if job.job_id != selected_id || job.platform != self.config.platform {
            return Err(KuraError::NeedsAttention(
                "职位详情与搜索结果的编号或平台不一致，已停止任务，未投递该职位".into(),
            ));
        }
        if let Some(allowed) = &self.allowed_job_ids {
            if !allowed.contains(&job.job_id) {
                return Err(KuraError::NeedsAttention(
                    "详情职位编号或平台与批准目标不一致，未投递其他职位".into(),
                ));
            }
        }
        if let Some(approved_map) = &self.approved_jobs {
            let approved = approved_map.get(selected_id).ok_or_else(|| {
                KuraError::NeedsAttention("批准职位快照缺失，未投递其他职位".into())
            })?;
            assert_approved_metadata(job, approved)?;
        }
        Ok(())
    }

    fn record_review(
        &self,
        job: &Job,
        decision: &JobDecision,
        stage: &str,
        input_hash: &str,
        reused: bool,
    ) {
        let mut review_json = serde_json::to_value(decision).unwrap_or_else(|_| json!({}));
        if let Some(obj) = review_json.as_object_mut() {
            obj.insert("stage".into(), json!(stage));
            obj.insert("reused".into(), json!(reused));
            obj.insert(
                "model".into(),
                json!(if stage == "ai" {
                    self.config.llm.model.as_str()
                } else {
                    ""
                }),
            );
            obj.insert("target_roles".into(), json!(targets(&self.config)));
            if business_enabled(&self.config) {
                obj.insert("business_rule".into(), json!(self.config.match_config.business));
            }
        }
        let _ = self
            .store
            .record_match(&self.run_id, job, &review_json, input_hash);
        let label = match decision.decision.as_str() {
            "matched" => "职责匹配",
            "rejected" => "方向不匹配",
            _ => "未确认匹配",
        };
        let evidence = decision.evidence.join("；");
        let suffix = if evidence.is_empty() {
            String::new()
        } else {
            format!("；依据：{evidence}")
        };
        self.log(
            "job_match",
            format!(
                "{} · {}：{label}；{}{suffix}",
                job.company, job.title, decision.reason
            ),
            Some(job),
            "INFO",
        );
    }

    async fn review(&mut self, job: &Job) -> Result<bool, KuraError> {
        if self.config.match_config.mode != MatchMode::Precise {
            return Ok(true);
        }
        if job.description.trim().is_empty() {
            let decision = JobDecision {
                decision: "uncertain".into(),
                matched_role: String::new(),
                reason: "未读取到职位职责描述，无法确认是否符合求职方向".into(),
                evidence: Vec::new(),
                business: None,
            };
            self.record_review(job, &decision, "missing_jd", "", false);
            self.skip(job, &decision.reason, SkipCode::RoleUncertain, json!({}));
            return Ok(false);
        }
        let Some(llm) = &self.llm else {
            return Err(KuraError::NeedsAttention(
                "精准匹配需要 AI 岗位复核，请在设置中配置 AI 模型或切换为规则模式".into(),
            ));
        };

        self.log(
            "job_review",
            "正在复核岗位职责；通过后才会生成招呼或投递",
            Some(job),
            "INFO",
        );
        let (req_payload, input_hash) = build_review_request_payload(&self.config, job);
        let biz_opt = if business_enabled(&self.config) {
            Some(&self.config.match_config.business)
        } else {
            None
        };
        let roles = targets(&self.config);

        // Reuse valid 3-day cached decision when available.
        let (decision, reused) = if let Ok(Some(cached)) = self.store.cached_match(&input_hash) {
            match validate_grounded_decision(&cached, &roles, job, biz_opt) {
                Ok(valid) => (valid, true),
                Err(_) => match self.call_review(llm.as_ref(), req_payload, &roles, job, biz_opt).await {
                    Ok(valid) => (valid, false),
                    Err((invalid, reason)) => return self.handle_review_error(job, invalid, &reason),
                },
            }
        } else {
            match self.call_review(llm.as_ref(), req_payload, &roles, job, biz_opt).await {
                Ok(valid) => (valid, false),
                Err((invalid, reason)) => return self.handle_review_error(job, invalid, &reason),
            }
        };

        self.review_errors = 0;
        self.record_review(job, &decision, "ai", &input_hash, reused);
        if decision.decision != "matched" {
            let code = if decision.decision == "rejected" {
                SkipCode::RoleMismatch
            } else {
                SkipCode::RoleUncertain
            };
            self.skip(
                job,
                &decision.reason,
                code,
                json!({
                    "target_roles": roles,
                    "evidence": decision.evidence,
                }),
            );
            return Ok(false);
        }

        if business_enabled(&self.config) {
            let Some(business) = &decision.business else {
                return self.handle_review_error(
                    job,
                    true,
                    "AI 未返回业务方向复核结果，本岗位未投递",
                );
            };
            let resolution = if business.decision == "uncertain" {
                self.store.business_resolution(&input_hash).ok().flatten()
            } else {
                None
            };
            if resolution
                .as_ref()
                .is_some_and(|r| r.decision == "approved")
            {
                self.log(
                    "business_manual",
                    "采用本人对相同岗位资料与求职条件的业务确认；其他条件仍需通过",
                    Some(job),
                    "INFO",
                );
            } else if business.decision != "matched" {
                let dismissed = resolution
                    .as_ref()
                    .is_some_and(|r| r.decision == "dismissed");
                let reason = if dismissed {
                    "本人已标记暂不考虑此业务岗位"
                } else {
                    &business.reason
                };
                let code = if dismissed || business.decision == "rejected" {
                    SkipCode::BusinessMismatch
                } else {
                    SkipCode::BusinessUncertain
                };
                self.skip(
                    job,
                    reason,
                    code,
                    json!({
                        "business_any": self.config.match_config.business.include_any,
                        "business_exclude": self.config.match_config.business.exclude,
                    }),
                );
                return Ok(false);
            } else {
                self.log(
                    "business_match",
                    format!("业务方向符合：{}", business.reason),
                    Some(job),
                    "INFO",
                );
            }
        }
        Ok(true)
    }

    async fn call_review(
        &self,
        llm: &dyn LlmProvider,
        payload: Value,
        roles: &[String],
        job: &Job,
        biz: Option<&kura_types::BusinessConfig>,
    ) -> Result<JobDecision, (bool, String)> {
        let req_id = Uuid::new_v4().simple().to_string();
        let raw = controlled_request(llm.classify_job(&self.config.llm, payload, &req_id), &self.control)
            .await
            .map_err(|err| {
                llm.cancel(&req_id);
                let msg = clean_error_text(&err.to_string());
                let is_stop = err.is_stop();
                if is_stop {
                    return (true, format!("__STOP__:{msg}"));
                }
                let is_timeout = msg.contains("超时");
                (false, failure_reason(&msg, is_timeout, false).to_string())
            })?;
        let review_val = raw.get("review").unwrap_or(&raw);
        validate_grounded_decision(review_val, roles, job, biz)
            .map_err(|e| (true, failure_reason(&e, false, true).to_string()))
    }

    fn handle_review_error(
        &mut self,
        job: &Job,
        result_invalid: bool,
        reason: &str,
    ) -> Result<bool, KuraError> {
        if let Some(stop_msg) = reason.strip_prefix("__STOP__:") {
            return Err(KuraError::StopRequested(stop_msg.to_string()));
        }
        self.review_errors = if result_invalid {
            0
        } else {
            self.review_errors + 1
        };
        self.counts.errors += 1;
        let decision = JobDecision {
            decision: "uncertain".into(),
            matched_role: String::new(),
            reason: reason.to_string(),
            evidence: Vec::new(),
            business: None,
        };
        self.record_review(job, &decision, "error", "", false);
        self.skip(
            job,
            reason,
            SkipCode::RoleReviewFailed,
            json!({
                "failure_kind": if result_invalid { "invalid_result" } else { "service_unavailable" }
            }),
        );
        if self.review_errors >= 3 {
            return Err(KuraError::NeedsAttention(
                "连续 3 次无法完成 AI 职责复核，已停止投递；请检查网络或模型配置后继续。扫描记录已保留，未确认匹配的岗位不会投递"
                    .into(),
            ));
        }
        Ok(false)
    }

    async fn generate_ai_greeting(&self, job: &Job) -> Result<String, KuraError> {
        self.control.checkpoint().await?;
        if job.platform == Platform::Job51 {
            return Err(KuraError::NeedsAttention(
                "前程无忧暂不支持逐岗 AI 招呼；可通过独立开关在投递成功后打招呼".into(),
            ));
        }
        if job.platform == Platform::Job58 && !self.config.message.job58_greeting {
            return Err(KuraError::NeedsAttention(
                "58同城未开启投递后打招呼，只投递简历，不生成 AI 招呼".into(),
            ));
        }
        let Some(resume) = &self.resume else {
            return Err(KuraError::NeedsAttention(
                "请先上传并分析简历，再使用 AI 岗位招呼".into(),
            ));
        };
        let Some(profile) = &resume.profile else {
            return Err(KuraError::NeedsAttention(
                "请先上传并分析简历，再使用 AI 岗位招呼".into(),
            ));
        };
        let Some(llm) = &self.llm else {
            return Err(KuraError::NeedsAttention(
                "请先配置 AI 模型，再使用 AI 岗位招呼".into(),
            ));
        };

        let input_hash = greeting_input_hash(job, resume, &self.config);
        let greeting_id = Uuid::new_v4().simple().to_string();
        let mode_str = if self.send { "send" } else { "preview" };
        let types_profile = to_types_profile(profile);
        let _ = self.store.record_greeting(
            &greeting_id,
            &self.run_id,
            job,
            mode_str,
            &resume.revision(),
            &resume.source_name,
            &types_profile,
            &self.config,
            &input_hash,
        );
        self.log(
            "greeting_generate",
            format!(
                "开始生成岗位招呼 · {} · 简历版本 {}",
                self.config.llm.model,
                &resume.revision()[..12]
            ),
            Some(job),
            "INFO",
        );

        type GreetingOutcome = (String, Option<Value>, Option<Value>, Option<String>);
        let result: Result<GreetingOutcome, KuraError> = async {
            if job.description.trim().is_empty() {
                return Err(KuraError::Ai(
                    "未读取到岗位 JD，请确认职位详情可以正常打开".into(),
                ));
            }
            if let Ok(Some(cached)) = self.store.cached_greeting(&job.job_id, &input_hash) {
                let msg = cached
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let evidence = cached.get("evidence_json").cloned();
                let reused_id = cached
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if self.config.message.ai_question_only {
                    let checked = kura_ai::greeting::job_question(
                        &job.description,
                        evidence.as_ref().unwrap_or(&Value::Null),
                    )?;
                    if checked != msg {
                        return Err(KuraError::Ai("岗位提问缓存与职位依据不一致".into()));
                    }
                } else if job.platform == Platform::Zhaopin {
                    validate_zhaopin_greeting(&msg)?;
                    validate_greeting_evidence(
                        &msg,
                        evidence.as_ref().unwrap_or(&json!([])),
                        &resume.text,
                        &job.title,
                        &job.company,
                    )?;
                }
                return Ok((msg, None, evidence, reused_id));
            }
            let payload = if self.config.message.ai_question_only {
                json!({
                    "job":{"title":job.title,"description":job.description},
                    "instructions": self.config.message.instructions,
                    "question_only": true
                })
            } else {
                json!({
                    "job": job,
                    "resume": {
                        "text": resume.text,
                        "profile": profile,
                    },
                    "instructions": self.config.message.instructions,
                })
            };
            let req_id = Uuid::new_v4().simple().to_string();
            let raw = controlled_request(
                llm.generate_greeting(&self.config.llm, payload, &req_id),
                &self.control,
            )
            .await
            .inspect_err(|_| llm.cancel(&req_id))?;
            let msg = raw
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| KuraError::Ai("模型未返回有效的完整招呼".into()))?
                .to_string();
            let evidence = raw.get("evidence").cloned();
            if self.config.message.ai_question_only {
                let checked = kura_ai::greeting::job_question(
                    &job.description,
                    evidence.as_ref().unwrap_or(&Value::Null),
                )?;
                if checked != msg {
                    return Err(KuraError::Ai("岗位提问与职位依据不一致".into()));
                }
            } else if job.platform == Platform::Zhaopin {
                validate_zhaopin_greeting(&msg)?;
                validate_greeting_evidence(
                    &msg,
                    evidence.as_ref().unwrap_or(&json!([])),
                    &resume.text,
                    &job.title,
                    &job.company,
                )?;
            }
            Ok((msg, raw.get("usage").cloned(), evidence, None))
        }
        .await;

        match result {
            Ok((msg, usage, evidence, reused_from)) => {
                let note = if reused_from.is_some() {
                    "岗位 JD、简历和表达要求未变，沿用已生成的招呼"
                } else {
                    ""
                };
                let _ = self.store.finish_greeting(
                    &greeting_id,
                    "generated",
                    &msg,
                    usage.as_ref(),
                    note,
                    reused_from.as_deref().unwrap_or(""),
                    evidence.as_ref(),
                );
                self.log(
                    if reused_from.is_some() {
                        "greeting_reused"
                    } else {
                        "greeting_generated"
                    },
                    if reused_from.is_some() {
                        "已自动沿用招呼并留存记录".to_string()
                    } else {
                        format!(
                            "已完整生成 {} 字；简历版本 {}",
                            msg.chars().count(),
                            &resume.revision()[..12]
                        )
                    },
                    Some(job),
                    "INFO",
                );
                Ok(msg)
            }
            Err(err) if err.is_stop() => {
                let _ = self.store.finish_greeting(
                    &greeting_id,
                    "stopped",
                    "",
                    None,
                    "生成已停止，未发起沟通",
                    "",
                    None,
                );
                Err(err)
            }
            Err(err) => {
                let cleaned = clean_error_text(&err.to_string());
                let _ = self.store.finish_greeting(
                    &greeting_id,
                    "failed",
                    "",
                    None,
                    &cleaned,
                    "",
                    None,
                );
                Err(KuraError::NeedsAttention(format!(
                    "AI 岗位招呼生成失败，未发起沟通：{cleaned}"
                )))
            }
        }
    }

    async fn process_job(
        &mut self,
        adapter: &dyn PlatformAdapter,
        page: &dyn PageHandle,
        initial_job: Job,
    ) -> Result<(), KuraError> {
        if let Some(allowed) = &self.allowed_job_ids {
            if !allowed.contains(&initial_job.job_id) {
                return Ok(());
            }
        }
        let outcome = self.process_inner(adapter, page, initial_job.clone()).await;
        let _ = self.store.sync_scan_job(&self.run_id, &initial_job.job_id);
        outcome
    }

    async fn process_inner(
        &mut self,
        adapter: &dyn PlatformAdapter,
        page: &dyn PageHandle,
        initial_job: Job,
    ) -> Result<(), KuraError> {
        self.phase = "list";
        self.control.checkpoint().await?;
        let selected_id = initial_job.job_id.clone();
        if let Some(allowed) = &self.allowed_job_ids {
            if !allowed.contains(&selected_id) {
                return Ok(());
            }
            if initial_job.platform != self.config.platform {
                return Err(KuraError::NeedsAttention(
                    "批准职位的平台已变化，未投递其他职位".into(),
                ));
            }
            self.checked_allowed_ids.insert(selected_id.clone());
        }
        self.counts.scanned += 1;
        if self.known_ids.insert(initial_job.job_id.clone()) {
            self.new_scans += 1;
        }
        let blocked = self.store.blocked(&initial_job.job_id)?;
        // A later listing is often incomplete. Keep the original posting,
        // recruiter and receipt identity unchanged when skipping a repeat.
        if blocked.is_none() {
            self.store.upsert_job(&initial_job)?;
        }
        self.store
            .track_job(&self.run_id, &initial_job, false, false)?;
        if let Some(blocked) = blocked {
            self.skip(
                &initial_job,
                &format!("历史状态 {blocked}，防止重复沟通"),
                SkipCode::HistoryBlocked,
                json!({ "status": blocked }),
            );
            return Ok(());
        }

        if let Some(rej) = employment_rejection(&initial_job, &self.config, false)
            .or_else(|| evaluate_match(&initial_job, &self.config.match_config, false))
        {
            self.skip(&initial_job, &rej.message(), rej.code, rej.rule);
            return Ok(());
        }

        if initial_job.contacted {
            let _ = self.store.mark_contacted(&initial_job, &self.run_id);
            let note = self.contacted_note("网页显示已沟通");
            self.skip(
                &initial_job,
                &note,
                SkipCode::SiteContacted,
                json!({ "stage": "list" }),
            );
            return Ok(());
        }

        let title_truncated = initial_job
            .extra
            .get("titleTruncated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if self.config.match_config.mode == MatchMode::Precise && !title_truncated {
            let roles = targets(&self.config);
            if let Some(rejection) = title_rejection(&initial_job, &roles) {
                self.record_review(&initial_job, &rejection, "title", "", false);
                self.skip(
                    &initial_job,
                    &rejection.reason,
                    SkipCode::RoleMismatch,
                    json!({ "target_roles": roles, "evidence": rejection.evidence }),
                );
                return Ok(());
            }
        }

        self.control.delay(self.config.run.action_delay).await?;
        self.phase = "detail";
        let job = match controlled_request(
            adapter.inspect_job(page, &initial_job, &self.config),
            &self.control,
        )
        .await
        {
            Ok(job) => job,
            Err(KuraError::ContactNotStarted(note))
                if matches!(initial_job.platform, Platform::Liepin | Platform::Yupao)
                    && self.allowed_job_ids.is_none() =>
            {
                self.skip(
                    &initial_job,
                    &note,
                    SkipCode::Other,
                    json!({"stage":"detail"}),
                );
                return Ok(());
            }
            Err(err) => return Err(err),
        };
        self.assert_approved_identity(&job, &selected_id)?;
        self.store.upsert_job(&job)?;
        self.store.track_job(&self.run_id, &job, false, false)?;

        if job.contacted {
            let _ = self.store.mark_contacted(&job, &self.run_id);
            let note = self.contacted_note("详情显示已沟通");
            self.skip(
                &job,
                &note,
                SkipCode::SiteContacted,
                json!({ "stage": "detail" }),
            );
            self.consecutive_errors = 0;
            return Ok(());
        }

        if let Some(rej) = employment_rejection(&job, &self.config, true)
            .or_else(|| evaluate_match(&job, &self.config.match_config, true))
        {
            self.skip(&job, &rej.message(), rej.code, rej.rule);
            return Ok(());
        }

        self.phase = "review";
        if !self.config.match_config.resume_any.is_empty() {
            let terms = kura_ai::matching::matched_resume_terms(&job, &self.config.match_config);
            self.log("resume_match",format!("简历与岗位共同命中 {} 个筛选词",terms.len()),Some(&job),"INFO");
        }
        if !self.review(&job).await? {
            return Ok(());
        }
        self.assert_approved_identity(&job, &selected_id)?;
        self.counts.matched += 1;
        let _ = self.store.track_job(&self.run_id, &job, true, false);

        let mut message = match self.config.platform {
            Platform::Job51 => JOB51_MESSAGE.to_string(),
            Platform::Job58 if !self.config.message.job58_greeting => JOB58_MESSAGE.to_string(),
            Platform::Yupao if self.config.message.mode == MessageMode::Platform => {
                YUPAO_MESSAGE.to_string()
            }
            _ if self.config.message.mode == MessageMode::Ai => {
                self.phase = "greeting";
                self.generate_ai_greeting(&job).await?
            }
            _ if self.config.message.mode == MessageMode::Custom => {
                render_message(&self.config.message, &job)?
            }
            _ => PLATFORM_DEFAULT_MESSAGE.to_string(),
        };

        if self.config.platform == Platform::Zhaopin {
            if self.config.message.mode == MessageMode::Platform {
                message = ZHAOPIN_PLATFORM_MESSAGE.to_string();
            } else {
                message = validate_zhaopin_greeting(&message)?;
            }
        }
        if self.config.platform == Platform::Yupao
            && self.config.message.mode != MessageMode::Platform
        {
            if let Some(problem) = yupao_text_problem(&yupao_outgoing(&message)) {
                self.skip(
                    &job,
                    &format!("鱼泡网招呼不可用：{problem}，未发起免费聊"),
                    SkipCode::Other,
                    json!({}),
                );
                return Ok(());
            }
        }

        let greeting_text =
            if self.config.platform == Platform::Job58 && self.config.message.job58_greeting {
                let g = message;
                message = JOB58_GREETING.to_string();
                Some(g)
            } else {
                None
            };

        let displayed = greeting_text.as_deref().unwrap_or(&message);
        let _ = self.store.track_message(&self.run_id, &job.job_id, displayed);
        self.log(
            "candidate",
            format!(
                "{} · {} · {}\n  {}\n  {displayed}",
                job.company,
                job.title,
                readable_salary(&job.salary),
                job.url
            ),
            Some(&job),
            "INFO",
        );
        self.update_run();

        if !self.send {
            self.log("preview", "预览完成，未点击投递或沟通", Some(&job), "INFO");
            self.consecutive_errors = 0;
            return Ok(());
        }

        self.phase = "preflight";
        self.assert_approved_identity(&job, &selected_id)?;
        match controlled_request(adapter.preflight(page, &job, &self.config), &self.control).await {
            Ok(()) => {}
            Err(KuraError::ContactNotStarted(msg))
                if msg.contains("免费聊")
                    || (job.platform == Platform::Job58 && !msg.contains("已申请")) =>
            {
                self.skip(
                    &job,
                    &clean_error_text(&msg),
                    SkipCode::Other,
                    json!({ "stage": "preflight" }),
                );
                self.consecutive_errors = 0;
                return Ok(());
            }
            Err(KuraError::ContactNotStarted(msg)) if msg.contains("已沟通") || msg.contains("已申请") => {
                let _ = self.store.mark_contacted(&job, &self.run_id);
                let note = self.contacted_note("发送前检测到已沟通");
                self.skip(
                    &job,
                    &note,
                    SkipCode::SiteContacted,
                    json!({ "stage": "preflight" }),
                );
                self.consecutive_errors = 0;
                return Ok(());
            }
            Err(err) => return Err(err),
        }

        self.assert_approved_identity(&job, &selected_id)?;
        self.control.checkpoint().await?;
        self.assert_approved_identity(&job, &selected_id)?;
        if self.approved_jobs.is_some() {
            adapter.verify_approved_job(page, &job, &self.config).await?;
            self.assert_approved_identity(&job, &selected_id)?;
        }

        let expected_msg = if matches!(self.config.platform, Platform::Zhaopin | Platform::Liepin | Platform::Boss | Platform::Yupao)
            && self.config.message.mode != MessageMode::Platform
        {
            Some(message.as_str())
        } else {
            None
        };
        if let Some(denied) = self.store.reserve(
            &job,
            &self.run_id,
            &message,
            self.config.run.daily_limit.map(|v| v as usize),
            expected_msg,
        )? {
            let code = if denied == "今日发送上限" {
                SkipCode::DailyLimit
            } else {
                SkipCode::HistoryBlocked
            };
            self.skip(&job, &denied, code, json!({}));
            return Ok(());
        }

        self.reserved_job = Some(job.job_id.clone());
        self.attempts += 1;
        self.update_run();
        self.log("sending", "开始沟通，发送状态已落盘", Some(&job), "INFO");
        self.phase = "delivery";

        let _finish_guard = match self.control.begin_delivery().await {
            Ok(g) => g,
            Err(err @ KuraError::WindowEnded(_)) => {
                let _ = self.store.settle_delivery(
                    &job.job_id,
                    "not_sent",
                    &format!("{err}；尚未发出投递点击"),
                    None,
                );
                self.reserved_job = None;
                return Err(err);
            }
            Err(err) => {
                let _ = self.store.settle_delivery(
                    &job.job_id,
                    "not_sent",
                    &clean_error_text(&err.to_string()),
                    None,
                );
                self.reserved_job = None;
                return Err(err);
            }
        };

        let send_result = adapter
            .greet(
                page,
                &job,
                if matches!(self.config.platform, Platform::Job51 | Platform::Job58) {
                    None
                } else {
                    Some(message.as_str())
                },
                &self.config,
            )
            .await;

        drop(_finish_guard);
        let result = match send_result {
            Ok(res) => {
                self.store.settle_delivery(
                    &job.job_id,
                    res.status.as_str(),
                    &res.note,
                    res.message.as_deref(),
                ).map_err(|_| KuraError::NeedsAttention(
                    "已尝试投递但回执保存失败，请先核对网站和本地记录".into(),
                ))?;
                self.reserved_job = None;
                if let Some(id) = res.conversation_id.as_ref().filter(|_| job.platform == Platform::Yupao) {
                    let mut linked = job.clone();
                    linked.extra.insert("conversationId".into(), json!(id));
                    self.store.upsert_job(&linked)?;
                }
                res
            }
            Err(err @ KuraError::WindowEnded(_)) => {
                let _ = self.store.settle_delivery(
                    &job.job_id,
                    "not_sent",
                    &format!("{err}；尚未发出投递点击"),
                    None,
                );
                self.reserved_job = None;
                return Err(err);
            }
            Err(err) if err.is_not_dispatched() => {
                let _ = self.store.settle_delivery(
                    &job.job_id,
                    "not_sent",
                    &clean_error_text(&err.to_string()),
                    None,
                );
                self.reserved_job = None;
                return Err(err);
            }
            Err(err) => {
                let _ = self.store.settle_delivery(
                    &job.job_id,
                    "unknown",
                    "发送期间中断或异常，请到网站核对；不会自动重发",
                    None,
                );
                self.reserved_job = None;
                return Err(err);
            }
        };

        self.log(
            result.status.as_str(),
            &result.note,
            Some(&job),
            if result.status.is_success() {
                "INFO"
            } else {
                "WARNING"
            },
        );

        match result.status {
            SendStatus::Sent | SendStatus::ResumeSent => {
                self.counts.sent += 1;
                let _ = self.store.track_job(&self.run_id, &job, true, true);
                self.consecutive_errors = 0;
                if result.status == SendStatus::Sent {
                    match self.config.platform {
                        Platform::Job51 => {
                            self.post_job51_greeting(adapter, page, &job, &result.note)
                                .await?;
                        }
                        Platform::Job58 => {
                            self.post_job58_greeting(
                                adapter,
                                page,
                                &job,
                                &result.note,
                                greeting_text.as_deref(),
                            )
                            .await?;
                        }
                        Platform::Yupao => {
                            if self.config.message.yupao_send_resume {
                                self.post_yupao_resume(adapter, page, &job, &result).await?;
                            }
                            if !self.limit_reached() {
                                adapter.cleanup(page).await?;
                            }
                        }
                        _ => {}
                    }
                }
            }
            SendStatus::Contacted
                if job.platform == Platform::Yupao
                    && self.config.message.mode == MessageMode::Platform
                    && result.conversation_id.is_some()
                    && self.config.message.yupao_send_resume =>
            {
                self.post_yupao_resume(adapter, page, &job, &result).await?;
                self.counts.sent += 1;
                self.store.track_job(&self.run_id, &job, true, true)?;
                self.consecutive_errors = 0;
                if !self.limit_reached() {
                    adapter.cleanup(page).await?;
                }
            }
            SendStatus::Contacted => {
                if job.platform == Platform::Yupao
                    && result.conversation_id.is_some()
                    && !self.limit_reached()
                {
                    adapter.cleanup(page).await?;
                }
                self.skip(
                    &job,
                    &result.note,
                    SkipCode::SiteContacted,
                    json!({ "stage": "delivery" }),
                );
                self.consecutive_errors = 0;
            }
            _ => {
                if self.config.platform == Platform::Zhaopin
                    && self.config.message.mode != MessageMode::Platform
                {
                    self.counts.errors += 1;
                    self.update_run();
                    return Err(KuraError::NeedsAttention(
                        "智联投递回执或招呼未完全确认，已停止任务；请核对历史记录".into(),
                    ));
                }
                self.handle_job_error(adapter, page, &job, &result.note, None)
                    .await?;
            }
        }
        self.update_run();
        self.wait_after_job(true).await
    }

    async fn post_job51_greeting(
        &mut self,
        adapter: &dyn PlatformAdapter,
        page: &dyn PageHandle,
        job: &Job,
        delivered: &str,
    ) -> Result<(), KuraError> {
        if !self.config.message.job51_greeting || self.greeting_unavailable {
            return Ok(());
        }
        let allow_chat = job
            .extra
            .get("isAllowChat")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !allow_chat {
            self.log(
                "greeting_skipped",
                format!("{JOB51_NO_CHAT}，仅投递在线简历"),
                Some(job),
                "INFO",
            );
            return Ok(());
        }
        self.control.checkpoint().await?;
        self.phase = "greeting";
        self.store.settle_delivery(
            &job.job_id,
            "sent",
            &format!("{delivered}；前程无忧招呼发送中，未确认前不会重发"),
            None,
        )?;
        let res = match adapter.post_delivery(page, job, &self.config).await {
            Ok(r) => r,
            Err(err) if err.is_stop() => {
                let _ = self.store.settle_delivery(
                    &job.job_id,
                    "sent",
                    &format!("{delivered}；任务已停止，未发送前程无忧招呼"),
                    None,
                );
                return Err(err);
            }
            Err(err @ KuraError::ContactNotStarted(_)) => {
                let msg = clean_error_text(&err.to_string());
                if msg.contains("不可用") || msg.contains("未配置") {
                    self.greeting_unavailable = true;
                }
                SendResult::new(SendStatus::NotSent, msg, None)
            }
            Err(err) => SendResult::new(
                SendStatus::Unknown,
                format!(
                    "前程无忧招呼结果未确认：{}；不会自动重发",
                    clean_error_text(&err.to_string())
                ),
                None,
            ),
        };
        if res.status == SendStatus::Sent {
            let _ = self.store.upsert_job(job);
        }
        let _ = self.store.settle_delivery(
            &job.job_id,
            "sent",
            &format!("{delivered}；{}", res.note),
            res.message.as_deref(),
        );
        let note = if self.greeting_unavailable {
            format!("{}；本次任务后续职位仅投递在线简历", res.note)
        } else {
            res.note
        };
        self.log(
            &format!("greeting_{}", res.status.as_str()),
            note,
            Some(job),
            if res.status == SendStatus::Sent {
                "INFO"
            } else {
                "WARNING"
            },
        );
        Ok(())
    }

    async fn post_job58_greeting(
        &mut self,
        adapter: &dyn PlatformAdapter,
        page: &dyn PageHandle,
        job: &Job,
        delivered: &str,
        text: Option<&str>,
    ) -> Result<(), KuraError> {
        let Some(text) = text else { return Ok(()) };
        if !self.config.message.job58_greeting {
            return Ok(());
        }
        if self.greeting_unavailable {
            self.log(
                "greeting_skipped",
                "本次任务已停用 58同城微聊招呼，仅投递简历",
                Some(job),
                "INFO",
            );
            return Ok(());
        }
        self.control.checkpoint().await?;
        self.phase = "greeting";
        self.store.settle_delivery(
            &job.job_id,
            "sent",
            &format!("{delivered}；58同城微聊招呼发送中，未确认前不会重发"),
            None,
        )?;
        let res = match adapter.send_custom(page, job, text, &self.config).await {
            Ok(r) => r,
            Err(err) if err.is_stop() || matches!(err, KuraError::NeedsAttention(_)) => {
                let status = if err.is_not_dispatched() {
                    "not_sent"
                } else {
                    "unknown"
                };
                let note = format!(
                    "{}{}",
                    if status == "not_sent" {
                        "58同城招呼未发送："
                    } else {
                        "58同城招呼结果未确认，不会自动重发："
                    },
                    clean_error_text(&err.to_string())
                );
                let _ = self.store.settle_delivery(
                    &job.job_id,
                    "sent",
                    &format!("{delivered}；{note}"),
                    None,
                );
                let _ = self
                    .store
                    .settle_greeting(&self.run_id, &job.job_id, status, &note);
                return Err(err);
            }
            Err(err @ KuraError::ContactNotStarted(_)) => {
                let msg = clean_error_text(&err.to_string());
                if msg.contains("不可用") || msg.contains("停用") {
                    self.greeting_unavailable = true;
                }
                SendResult::new(SendStatus::NotSent, msg, None)
            }
            Err(err) => SendResult::new(
                SendStatus::Unknown,
                format!(
                    "58同城招呼结果未确认：{}；不会自动重发",
                    clean_error_text(&err.to_string())
                ),
                None,
            ),
        };
        let _ = self.store.upsert_job(job);
        let _ = self.store.settle_delivery(
            &job.job_id,
            "sent",
            &format!("{delivered}；{}", res.note),
            if res.status == SendStatus::Sent {
                res.message.as_deref()
            } else {
                None
            },
        );
        let greeting_status = match res.status {
            SendStatus::Sent => "sent",
            SendStatus::NotSent => "not_sent",
            _ => "unknown",
        };
        let _ = self
            .store
            .settle_greeting(&self.run_id, &job.job_id, greeting_status, &res.note);
        self.log(
            &format!("greeting_{}", res.status.as_str()),
            if self.greeting_unavailable {
                format!("{}；本次任务后续职位仅投递简历", res.note)
            } else {
                res.note
            },
            Some(job),
            if res.status == SendStatus::Sent {
                "INFO"
            } else {
                "WARNING"
            },
        );
        Ok(())
    }

    async fn post_yupao_resume(
        &mut self,
        adapter: &dyn PlatformAdapter,
        page: &dyn PageHandle,
        job: &Job,
        chat: &SendResult,
    ) -> Result<(), KuraError> {
        if !self.config.message.yupao_send_resume {
            return Ok(());
        }
        let Some(id) = chat.conversation_id.as_deref().filter(|s| !s.is_empty()) else {
            return Err(KuraError::NeedsAttention(
                "未确认鱼泡新建会话，附件未发送".into(),
            ));
        };
        self.control.checkpoint().await?;
        let mut linked = job.clone();
        linked.extra.insert("conversationId".into(), json!(id));
        let primary = chat.status.as_str();
        let chatted = &chat.note;
        self.phase = "resume";
        self.store.settle_delivery(
            &job.job_id,
            primary,
            &format!("{chatted}；正在提交附件，未确认前不会重发"),
            None,
        )?;
        let result = adapter.post_delivery(page, &linked, &self.config).await;
        let (status, note) = match &result {
            Ok(r) => (r.status, r.note.clone()),
            Err(err) if err.is_not_dispatched() => (SendStatus::NotSent, err.clean_message()),
            Err(err) => (
                SendStatus::Unknown,
                format!("附件结果未确认，不会自动重发。{}", err.clean_message()),
            ),
        };
        // Do not turn a successful textual greeting into a failed delivery
        // if only the optional attachment was blocked. Likewise a contact
        // alone never counts as a sent resume.
        let saved = if status.is_success() && chat.status == SendStatus::Contacted {
            SendStatus::ResumeSent.as_str()
        } else {
            primary
        };
        self.store.settle_delivery(
            &job.job_id,
            saved,
            &format!("{chatted}；附件简历：{note}"),
            None,
        )?;
        self.log(
            &format!("resume_{}", status.as_str()),
            note.as_str(),
            Some(job),
            if status.is_success() {
                "INFO"
            } else {
                "WARNING"
            },
        );
        if let Err(err) = result {
            if err.is_stop() {
                return Err(err);
            }
        }
        if !status.is_success() {
            self.counts.errors += 1;
            self.update_run();
            return Err(KuraError::NeedsAttention(format!(
                "鱼泡附件未确认，已保留原沟通结果并停止本批。{note}"
            )));
        }
        Ok(())
    }

    async fn handle_job_error(
        &mut self,
        adapter: &dyn PlatformAdapter,
        page: &dyn PageHandle,
        job: &Job,
        reason: &str,
        error: Option<&KuraError>,
    ) -> Result<(), KuraError> {
        self.counts.errors += 1;
        self.consecutive_errors += 1;
        let blocked = self.store.blocked(&job.job_id).ok().flatten();
        let pending = matches!(
            blocked.as_deref(),
            Some("unknown" | "partial" | "sending")
        );
        if pending {
            self.unconfirmed += 1;
        }
        let status_label = if matches!(error, Some(e) if e.is_not_dispatched()) {
            "not_sent"
        } else {
            blocked.as_deref().unwrap_or("")
        };
        let sequence = self
            .store
            .record_job_failure(&self.run_id, job, self.phase, reason, status_label, None)
            .unwrap_or(1);

        let skip_reason = if pending {
            format!("{reason}；已保留待核对记录，不会自动重发")
        } else {
            format!("{reason}；本职位未投递")
        };
        self.skip(
            job,
            &skip_reason,
            if pending {
                SkipCode::DeliveryUnconfirmed
            } else {
                SkipCode::PageInterference
            },
            json!({
                "consecutive_errors": self.consecutive_errors,
                "stage": self.phase,
            }),
        );

        if pending {
            return Err(KuraError::NeedsAttention(
                "投递回执不明确，已暂停后续投递，请先在网站核对该职位".into(),
            ));
        }
        let rebuild = self.consecutive_errors >= self.config.run.max_errors;
        if rebuild {
            self.log(
                "job_recovery",
                format!(
                    "连续 {} 个职位异常，正在重建搜索页并重新核对筛选条件",
                    self.consecutive_errors
                ),
                Some(job),
                "WARNING",
            );
        }
        for attempt in 1..=2 {
            self.control.checkpoint().await?;
            match adapter.cleanup(page).await {
                Ok(()) => {
                    if rebuild || attempt > 1 {
                        let kw = if job.search_keyword.is_empty() {
                            self.config.search.keywords.first().map(String::as_str).unwrap_or("")
                        } else {
                            job.search_keyword.as_str()
                        };
                        if !kw.is_empty() {
                            if let Err(err) = adapter.search(page, &self.config, kw).await {
                                let cleaned = clean_error_text(&err.to_string());
                                let _ = self.store.record_job_recovery(
                                    &self.run_id,
                                    sequence,
                                    "failed",
                                    attempt,
                                    &cleaned,
                                );
                                if attempt == 2 {
                                    return Err(KuraError::NeedsAttention(format!(
                                        "已跳过异常职位，但搜索页连续两次恢复失败；请处理浏览器页面后继续。待核对职位不会重发。恢复失败原因：{cleaned}"
                                    )));
                                }
                                self.control.sleep(2.0).await?;
                                continue;
                            }
                            self.consecutive_errors = 0;
                        }
                    }
                    let _ = self.store.record_job_recovery(
                        &self.run_id,
                        sequence,
                        if rebuild || attempt > 1 {
                            "rebuilt"
                        } else {
                            "recovered"
                        },
                        attempt,
                        "",
                    );
                    break;
                }
                Err(err @ KuraError::NeedsAttention(_)) => {
                    let _ = self.store.record_job_recovery(
                        &self.run_id,
                        sequence,
                        "needs_attention",
                        attempt,
                        &clean_error_text(&err.to_string()),
                    );
                    return Err(err);
                }
                Err(err) => {
                    let cleaned = clean_error_text(&err.to_string());
                    let _ = self.store.record_job_recovery(
                        &self.run_id,
                        sequence,
                        "failed",
                        attempt,
                        &cleaned,
                    );
                    if attempt == 2 {
                        return Err(KuraError::NeedsAttention(format!(
                            "已跳过异常职位，但搜索页连续两次恢复失败；请处理浏览器页面后继续。待核对职位不会重发。恢复失败原因：{cleaned}"
                        )));
                    }
                    self.log(
                        "job_recovery_retry",
                        "页面恢复尚未成功，稍后重建搜索页再检查一次；不重试发送",
                        Some(job),
                        "WARNING",
                    );
                    self.control.sleep(2.0).await?;
                }
            }
        }
        self.log(
            "job_recovery",
            "搜索页已恢复，已跳过异常职位，按配置间隔继续；待核对职位不会重发",
            Some(job),
            "WARNING",
        );
        Ok(())
    }

    async fn wait_after_job(&self, attempted: bool) -> Result<(), KuraError> {
        if self.limit_reached() {
            return Ok(());
        }
        if attempted
            && self.config.run.cooldown_every > 0
            && self.attempts.is_multiple_of(self.config.run.cooldown_every as u64)
            && self.config.run.cooldown_seconds != (0.0, 0.0)
        {
            let (low, high) = self.config.run.cooldown_seconds;
            self.log(
                "cooldown",
                format!("进入配置的批次休息间隔：{low}–{high} 秒后自动继续"),
                None,
                "INFO",
            );
            self.control.delay(self.config.run.cooldown_seconds).await?;
            self.log("cooldown_complete", "批次休息结束，继续处理下一个职位", None, "INFO");
        } else {
            let (low, high) = self.config.run.job_delay;
            self.log(
                "interval",
                format!("等待 {low}–{high} 秒后继续下一个职位"),
                None,
                "INFO",
            );
            self.control.delay(self.config.run.job_delay).await?;
        }
        Ok(())
    }

    fn limit_reached(&self) -> bool {
        self.limit_reason().is_some()
    }

    fn limit_reason(&self) -> Option<String> {
        if self.send && self.attempts >= self.config.run.max_sends as u64 {
            return Some(format!(
                "已达到本次目标：尝试 {} 次，确认送达 {} 次",
                self.attempts, self.counts.sent
            ));
        }
        if let Some(allowed) = &self.allowed_job_ids {
            if allowed.is_subset(&self.checked_allowed_ids) {
                return Some("已核对本次全部批准职位；未发送的目标不会用其他职位替代".into());
            }
        }
        if self.send {
            if let Some(daily) = self.config.run.daily_limit {
                if self.store.attempts_today().unwrap_or(0) >= daily as usize {
                    return Some(format!("已达到每日尝试上限 {daily} 次"));
                }
            }
        }
        if let Some(max_jobs) = self.config.search.max_jobs {
            if self.new_scans >= max_jobs {
                return Some(format!(
                    "已达到本次新增浏览上限 {max_jobs} 个职位；继续扫描会保留累计结果"
                ));
            }
        }
        None
    }

    fn task_completion_note(&self) -> String {
        if let Some(allowed) = &self.allowed_job_ids {
            let missing = allowed.difference(&self.checked_allowed_ids).count();
            let mut note = format!(
                "本次仅限批准的 {} 个职位，已核对 {} 个；尝试 {} 次，确认送达 {} 次；未投递其他职位",
                allowed.len(),
                self.checked_allowed_ids.len(),
                self.attempts,
                self.counts.sent
            );
            if missing > 0 {
                note.push_str(&format!("；{missing} 个批准目标未在当前结果中找到，未使用替代职位"));
            }
            if self.unconfirmed > 0 {
                note.push_str(&format!("；{} 个结果待核对，不会自动重发", self.unconfirmed));
            }
            return note;
        }
        if self.counts.scanned == 0 && self.limit_reason().is_none() {
            let mut note = if self.send {
                "本次没有发现新的可处理职位，未发起投递".to_string()
            } else {
                "本次没有新增可处理职位".to_string()
            };
            if !self.scan_id.is_empty() {
                if let Ok(progress) = self.store.scan_progress(&self.scan_id) {
                    if progress.scanned > 0 {
                        note.push_str(&format!(
                            "；历史累计 {} 个岗位，待投递 {} 个、待重新核对 {} 个、确认送达 {} 个、已跳过 {} 个",
                            progress.scanned, progress.ready, progress.retry, progress.sent, progress.skipped
                        ));
                        if let Ok(summary) = self.store.scan_skip_summary(&self.scan_id) {
                            if !summary.is_empty() {
                                let joined = summary
                                    .iter()
                                    .take(4)
                                    .map(|r| format!("{} {} 个", r.label, r.count))
                                    .collect::<Vec<_>>()
                                    .join("、");
                                note.push_str(&format!("；历史跳过原因：{joined}"));
                            }
                        }
                        note.push_str("；可查看累计岗位明细，调整关键词或筛选后再预览；已沟通岗位不会重复发送");
                        return note;
                    }
                }
            }
            note.push_str("；请检查当前搜索结果、关键词和筛选后再预览");
            return note;
        }
        if self.counts.scanned > 0 && self.counts.matched == 0 {
            let summary = self.store.skip_summary(&self.run_id).unwrap_or_default();
            let mut note = format!("已扫描 {} 个职位，没有符合条件的候选", self.counts.scanned);
            if !summary.is_empty() {
                let reasons = summary
                    .iter()
                    .map(|r| format!("{} {} 个", r.label, r.count))
                    .collect::<Vec<_>>()
                    .join("、");
                note.push_str(&format!("；跳过原因：{reasons}"));
            }
            if self.counts.errors > 0 {
                note.push_str(&format!("；处理异常 {} 次", self.counts.errors));
            }
            if summary.iter().any(|r| r.code == "title_mismatch") {
                note.push_str(&format!(
                    "；该任务职位名称需包含：{}",
                    self.config.match_config.title_any.join(" / ")
                ));
            }
            if summary.iter().any(|r| r.code == "description_missing") {
                note.push_str(&format!(
                    "；本次必需关键词：{}；未明确说明或存在冲突的条件不会默认满足",
                    self.config.match_config.description_all.join("、")
                ));
            }
            note.push_str("；可查看跳过明细并检查生效条件");
            return note;
        }
        let mut note = self.limit_reason().unwrap_or_else(|| {
            format!(
                "本轮已加载职位处理完成：尝试 {} 次，确认送达 {} 次；可调整关键词、筛选或翻页范围后继续",
                self.attempts, self.counts.sent
            )
        });
        if self.counts.errors > 0 {
            note.push_str(&format!("；异常跳过 {} 个", self.counts.errors));
        }
        if self.unconfirmed > 0 {
            note.push_str(&format!(
                "，待核对 {} 个，请在投递记录查看（不会自动重发）",
                self.unconfirmed
            ));
        }
        note
    }

    fn completion_note(&self) -> String {
        let mut note = self.task_completion_note();
        if !self.scan_id.is_empty() {
            if let Ok(progress) = self.store.scan_progress(&self.scan_id) {
                note.push_str(&format!(
                    "；本次新增 {} 个，当前条件累计 {} 个不同岗位",
                    self.new_scans, progress.scanned
                ));
            }
        }
        note
    }

    pub async fn execute(
        &mut self,
        adapter: &dyn PlatformAdapter,
        page: &dyn PageHandle,
    ) -> Result<(), KuraError> {
        self.scan_id = self.store.open_scan(&self.config, self.restart_scan)?;
        let _ = self.store.update_run(
            &self.run_id,
            &RunPatch {
                scan_id: Some(self.scan_id.clone()),
                ..Default::default()
            },
        );
        let states = self.store.scan_states(&self.scan_id).unwrap_or_default();
        self.known_ids = states.keys().cloned().collect();
        let mut pending = self
            .store
            .scan_pending(&self.scan_id, self.send)
            .unwrap_or_default();

        if let Some(allowed) = &self.allowed_job_ids {
            pending.retain(|j| allowed.contains(&j.job_id));
            self.log(
                "allowed_targets",
                format!(
                    "本次仅核对并投递批准的 {} 个职位；已投递、失效或不符合条件的目标不会用其他职位替代",
                    allowed.len()
                ),
                None,
                "INFO",
            );
        }

        let deferred: HashSet<String> = if adapter.is_list_bound() {
            let set = pending.iter().map(|j| j.job_id.clone()).collect();
            pending.clear();
            set
        } else {
            HashSet::new()
        };
        let resume_count = if deferred.is_empty() {
            pending.len()
        } else {
            deferred.len()
        };
        self.log(
            "scan_resume",
            format!(
                "当前条件已累计扫描 {} 个不同岗位；继续核对 {resume_count} 个已保存岗位，{}",
                states.len(),
                if deferred.is_empty() {
                    "已处理岗位跳过重复扫描，投递前重新读取详情"
                } else {
                    "这些岗位在结果列表中再次出现时重新读取并核对"
                }
            ),
            None,
            "INFO",
        );

        let mut seen: HashSet<String> = HashSet::new();
        let first_kw = self
            .config
            .search
            .keywords
            .first()
            .cloned()
            .unwrap_or_default();

        for keyword in self.config.search.keywords.clone() {
            self.control.checkpoint().await?;
            if self.limit_reached() {
                return Ok(());
            }
            self.log(
                "search",
                format!("搜索：{keyword}；城市：{}", self.config.search.city),
                None,
                "INFO",
            );
            // Only wrap reversible browsing. Never drop an in-flight
            // submission in response to a pause or stop request.
            controlled_request(adapter.search(page, &self.config, &keyword), &self.control).await?;

            // Capture the verified result list before inspecting any saved job.
            // Opening a pending detail can navigate the only tab away from search.
            let mut jobs = controlled_request(
                adapter.iter_jobs(page, &self.config, &keyword),
                &self.control,
            )
            .await?;

            // Process resumed pending candidates belonging to this keyword first.
            let kw_pending: Vec<Job> = pending
                .iter()
                .filter(|j| {
                    let target_kw = if j.search_keyword.is_empty() {
                        &first_kw
                    } else {
                        &j.search_keyword
                    };
                    target_kw == &keyword
                })
                .cloned()
                .collect();
            for job in kw_pending {
                self.control.checkpoint().await?;
                if self.limit_reached() {
                    return Ok(());
                }
                if seen.insert(job.job_id.clone()) {
                    self.run_single_isolated(adapter, page, job).await?;
                }
            }

            let mut page_signatures = HashSet::new();
            let mut turns = 0u64;
            loop {
                let mut ids = jobs.iter().map(|j| j.job_id.clone()).collect::<Vec<_>>();
                ids.sort_unstable();
                if ids.is_empty() || !page_signatures.insert(ids) {
                    break;
                }
                self.log(
                    "search_results",
                    format!(
                        "关键词 {keyword} 第 {} 组核对到 {} 个职位",
                        turns + 1,
                        jobs.len()
                    ),
                    None,
                    "INFO",
                );
                for mut job in jobs {
                    if self.limit_reached() {
                        return Ok(());
                    }
                    if !seen.insert(job.job_id.clone()) {
                        continue;
                    }
                    if states.contains_key(&job.job_id)
                        && !deferred.contains(&job.job_id)
                        && self.allowed_job_ids.is_none()
                    {
                        continue;
                    }
                    job.search_keyword = keyword.clone();
                    if job.source.is_empty() {
                        job.source = "已验证搜索结果".into();
                    }
                    self.run_single_isolated(adapter, page, job).await?;
                }
                if self.limit_reached() {
                    return Ok(());
                }
                if turns >= self.config.search.max_scrolls.unwrap_or(0) {
                    break;
                }
                self.control.checkpoint().await?;
                if !controlled_request(adapter.next_results(page, &self.config), &self.control)
                    .await?
                {
                    break;
                }
                turns += 1;
                jobs = controlled_request(
                    adapter.iter_jobs(page, &self.config, &keyword),
                    &self.control,
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn run_single_isolated(
        &mut self,
        adapter: &dyn PlatformAdapter,
        page: &dyn PageHandle,
        job: Job,
    ) -> Result<(), KuraError> {
        let attempts_before = self.attempts;
        match self.process_job(adapter, page, job.clone()).await {
            Ok(()) => Ok(()),
            Err(err) if err.is_stop() || matches!(err, KuraError::NeedsAttention(_)) => Err(err),
            Err(err) => {
                let cleaned = clean_error_text(&err.to_string());
                self.log("error", &cleaned, Some(&job), "ERROR");
                if self.allowed_job_ids.is_some() {
                    return Err(KuraError::NeedsAttention(format!(
                        "批准职位核对或发送未完成，任务已停止，不投递替代职位：{cleaned}"
                    )));
                }
                self.handle_job_error(adapter, page, &job, &cleaned, Some(&err))
                    .await?;
                let _ = self.store.sync_scan_job(&self.run_id, &job.job_id);
                self.wait_after_job(self.attempts > attempts_before).await
            }
        }
    }
}

/// Execute a full run across any of the 5 task modes (`login`/`preview`/`send`/`diagnose`/`verify`).
#[allow(clippy::too_many_arguments)]
pub async fn run_task(
    mut config: Config,
    directory: &Path,
    store: Arc<Store>,
    browser: Arc<dyn BrowserDriver>,
    adapter: Arc<dyn PlatformAdapter>,
    llm: Option<Arc<dyn LlmProvider>>,
    events: EventHub,
    opts: RunOptions,
) -> Result<RunRecord, KuraError> {
    if opts.approved_jobs.is_some() && opts.allowed_job_ids.is_none() {
        return Err(KuraError::Config(
            "批准职位快照必须同时指定批准编号范围".into(),
        ));
    }
    if opts.restart_scan && opts.mode != RunMode::Preview {
        return Err(KuraError::Config(
            "仅预览可以重新扫描；投递会保留扫描成果与去重记录".into(),
        ));
    }
    if matches!(opts.mode, RunMode::Preview | RunMode::Send) {
        kura_ai::matching::bind_resume_terms(&mut config, opts.resume.as_ref())?;
    }
    let run_id = opts
        .run_id
        .clone()
        .unwrap_or_else(|| Uuid::new_v4().simple().to_string()[..12].to_string());
    ensure_private_dir(directory).map_err(|e| KuraError::Storage(e.to_string()))?;

    if opts.mode == RunMode::Verify {
        let verify_id = opts.verify_job_id.as_deref().unwrap_or("");
        let (pending_job, _) = store.verification_target(verify_id)?;
        config.platform = pending_job.platform;
    }

    let _lock = task_lock(directory)
        .map_err(|_| KuraError::Config("同一数据目录已有浏览器任务，请先停止当前任务".into()))?;
    store.recover()?;
    store.start_run(&run_id, opts.mode.as_str())?;
    store.save_run_config(&run_id, &config, &opts.app_version)?;

    let mut runner = Runner::new(
        config.clone(),
        store.clone(),
        events.clone(),
        llm,
        run_id.clone(),
        opts.mode == RunMode::Send,
        &opts,
    )?;

    let _ = store.update_run(
        &run_id,
        &RunPatch {
            status: Some("running".into()),
            platform: Some(config.platform.as_str().into()),
            pid: Some(std::process::id() as i64),
            target: Some(if opts.mode == RunMode::Send {
                config.run.max_sends as i64
            } else {
                0
            }),
            ..Default::default()
        },
    );
    events.run_started(&run_id, opts.mode, config.platform);
    runner.log(
        "start",
        format!("任务 {run_id} 已启动，模式：{}", opts.mode.as_str()),
        None,
        "INFO",
    );

    let outcome: Result<(), KuraError> = async {
        runner.controller().checkpoint().await?;
        if matches!(opts.mode, RunMode::Preview | RunMode::Send) {
            validate_targets(&config)?;
            validate_platform(&config)?;
            if config.match_config.mode == MatchMode::Precise && runner.llm.is_none() {
                return Err(KuraError::NeedsAttention(
                    "精准匹配需要 AI 岗位复核，请在设置中配置 AI 模型或切换为规则模式".into(),
                ));
            }
        }
        let page = browser.primary(config.platform).await?;
        match opts.mode {
            RunMode::Login => {
                runner.log(
                    "login",
                    "请在打开的浏览器中完成登录，检测成功后会保存登录状态并退出",
                    None,
                    "INFO",
                );
                controlled_request(
                    adapter.ensure_logged_in(page.as_ref(), config.browser.login_timeout_seconds),
                    &runner.control,
                )
                .await?;
                page.report_authenticated();
                runner.log(
                    "login",
                    "已检测到登录状态；后续任务将复用此浏览器目录",
                    None,
                    "INFO",
                );
            }
            RunMode::Diagnose => {
                let current_url = page.url().await.unwrap_or_default();
                if current_url.is_empty() || current_url == "about:blank" {
                    let _ = page.goto(config.platform.jobs_url()).await;
                }
                let data = adapter.diagnostics(page.as_ref()).await?;
                let report = directory.join("diagnostics.json");
                let text = serde_json::to_string_pretty(&data)
                    .map_err(|e| KuraError::Storage(e.to_string()))?;
                fs::write(&report, text)?;
                let _ = set_private_file_permissions(&report);
                runner.log(
                    "diagnose",
                    format!("选择器报告：{}", report.display()),
                    None,
                    "INFO",
                );
            }
            RunMode::Verify => {
                let verify_id = opts.verify_job_id.as_deref().unwrap_or("");
                let (job, planned) = store.verification_target(verify_id)?;
                let expected = store.expected_delivery_message(verify_id)?.or_else(|| {
                    let label = matches!(planned.as_str(), PLATFORM_DEFAULT_MESSAGE | YUPAO_MESSAGE
                        | JOB51_MESSAGE | JOB58_MESSAGE | JOB58_GREETING | ZHAOPIN_PLATFORM_MESSAGE);
                    (!label && !planned.trim().is_empty()).then_some(planned)
                });
                runner.log(
                    "verify",
                    "正在重新核对历史消息的职位、原文与送达回执",
                    Some(&job),
                    "INFO",
                );
                if config.platform != Platform::Liepin {
                    controlled_request(
                        adapter
                            .ensure_logged_in(page.as_ref(), config.browser.login_timeout_seconds),
                        &runner.control,
                    )
                    .await?;
                    page.report_authenticated();
                    if !matches!(
                        config.platform,
                        Platform::Job51 | Platform::Job58 | Platform::Yupao
                    ) {
                        adapter.inspect_job(page.as_ref(), &job, &config).await?;
                    }
                }
                let receipt = controlled_request(
                    adapter.delivery_receipt(page.as_ref(), &job, expected.as_deref(), &config),
                    &runner.control,
                )
                .await?;
                if !receipt.status.is_success() {
                    return Err(KuraError::NeedsAttention(format!("{}，原状态保留", receipt.note)));
                }
                let confirmed = matches!(
                    store.blocked(&job.job_id)?.as_deref(),
                    Some("sent" | "resume_sent")
                );
                if !confirmed {
                    store.settle_delivery(
                        &job.job_id,
                        receipt.status.as_str(),
                        &receipt.note,
                        receipt.message.as_deref(),
                    )?;
                }
                if let Some(conv) = receipt
                    .conversation_id
                    .filter(|_| job.platform == Platform::Yupao)
                {
                    let mut linked = job.clone();
                    linked.extra.insert("conversationId".into(), json!(conv));
                    store.upsert_job(&linked)?;
                }
                runner.log(
                    if confirmed {
                        "receipt_reconfirmed"
                    } else {
                        "receipt_verified"
                    },
                    receipt.note,
                    Some(&job),
                    "INFO",
                );
            }
            RunMode::Preview | RunMode::Send => {
                runner.log(
                    "login",
                    "正在校验专用浏览器登录；若出现二维码，请在该窗口扫码，登录后自动继续",
                    None,
                    "INFO",
                );
                controlled_request(
                    adapter.ensure_logged_in(page.as_ref(), config.browser.login_timeout_seconds),
                    &runner.control,
                )
                .await?;
                page.report_authenticated();
                let exec_res = runner.execute(adapter.as_ref(), page.as_ref()).await;
                // The last confirmed message is durable. Closing an empty chat
                // pane is optional at the end, but mandatory before another job.
                // Do not issue a second close on a failed or interrupted cleanup.
                if config.platform != Platform::Yupao {
                    let _ = adapter.cleanup(page.as_ref()).await;
                } else if exec_res.is_ok() && runner.attempts > 0 {
                    if let Err(err) = adapter.cleanup(page.as_ref()).await {
                        runner.log(
                            "drawer_retained",
                            format!(
                                "本轮投递已结束，保留聊天窗口和原回执。{}",
                                err.clean_message()
                            ),
                            None,
                            "WARNING",
                        );
                    }
                }
                exec_res?;
            }
            other => {
                return Err(KuraError::Config(format!(
                    "无效的运行模式：{}",
                    other.as_str()
                )));
            }
        }
        Ok(())
    }
    .await;

    let (final_status, final_note, level, event_kind) = match outcome {
        Ok(()) => {
            let note = if matches!(opts.mode, RunMode::Preview | RunMode::Send) {
                runner.completion_note()
            } else {
                "任务完成".to_string()
            };
            if opts.mode == RunMode::Send && runner.counts.sent == 0 && runner.counts.errors > 0 {
                ("needs_attention", note, "WARNING", "needs_attention")
            } else {
                ("completed", note, "INFO", "complete")
            }
        }
        Err(KuraError::WindowEnded(msg)) => ("completed", msg, "INFO", "window_ended"),
        Err(KuraError::StopRequested(reason)) => {
            let msg = if reason.is_empty() {
                "任务已停止".to_string()
            } else {
                format!("任务已停止：{reason}")
            };
            (
                "stopped",
                format!("{msg}；已登记的发送状态保留"),
                "INFO",
                "stopped",
            )
        }
        Err(err @ (KuraError::NeedsAttention(_) | KuraError::LayoutChanged(_) | KuraError::ClickNotDispatched(_) | KuraError::ContactNotStarted(_) | KuraError::ConversationChanged(_))) => {
            (
                "needs_attention",
                clean_error_text(&err.to_string()),
                "WARNING",
                "needs_attention",
            )
        }
        Err(err) => (
            "failed",
            clean_error_text(&err.to_string()),
            "ERROR",
            "failed",
        ),
    };

    let _ = store.update_run(
        &run_id,
        &RunPatch {
            scanned: Some(runner.counts.scanned as i64),
            matched: Some(runner.counts.matched as i64),
            sent: Some(runner.counts.sent as i64),
            skipped: Some(runner.counts.skipped as i64),
            errors: Some(runner.counts.errors as i64),
            attempts: Some(runner.attempts as i64),
            ..Default::default()
        },
    );
    let _ = store.finish_run(&run_id, final_status, &final_note);
    let _ = store.finish_greetings(
        Some(&run_id),
        if final_note.is_empty() {
            "任务已结束，未发起沟通"
        } else {
            &final_note
        },
    );
    runner.log(event_kind, &final_note, None, level);
    events.run_finished(&run_id, final_status, &final_note);

    store
        .run(&run_id)?
        .ok_or_else(|| KuraError::Storage("任务记录未找到".into()))
}
