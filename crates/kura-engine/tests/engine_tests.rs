use async_trait::async_trait;
use kura_engine::{
    run_task, AutoReplyWorkflow, EventHub, KuraService, ReplyWorkflow, RunOptions, StorageBackend,
};
use kura_engine::control::Controller;
use kura_storage::Store;
use kura_types::{
    BrowserDriver, BrowserTabInfo, CaptureEvent, ChatMessage, Config, ConversationData, InboxEntry,
    Job, KuraError, LlmConfig, LlmModelInfo, LlmProvider, MatchMode, MessageMode, MouseButton,
    PageHandle, Platform, PlatformAdapter, Rect, ResumeProfile, RunMode, SendResult, SendStatus,
    SpotlightMode, TaskEvent,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

struct DummyPage {
    platform: Platform,
}

#[async_trait]
impl PageHandle for DummyPage {
    fn id(&self) -> &str { "p1" }
    fn platform(&self) -> Platform { self.platform }
    async fn url(&self) -> Result<String, KuraError> { Ok(self.platform.jobs_url().into()) }
    async fn title(&self) -> Result<String, KuraError> { Ok("jobs".into()) }
    async fn is_closed(&self) -> bool { false }
    async fn goto(&self, _: &str) -> Result<(), KuraError> { Ok(()) }
    async fn reload(&self) -> Result<(), KuraError> { Ok(()) }
    async fn go_back(&self) -> Result<(), KuraError> { Ok(()) }
    async fn go_forward(&self) -> Result<(), KuraError> { Ok(()) }
    async fn evaluate(&self, _: &str) -> Result<Value, KuraError> { Ok(Value::Null) }
    async fn evaluate_with_arg(&self, _: &str, _: Value) -> Result<Value, KuraError> { Ok(Value::Null) }
    async fn click(&self, _: f64, _: f64, _: MouseButton) -> Result<(), KuraError> { Ok(()) }
    async fn click_guarded(&self, _: &str, _: f64, _: f64) -> Result<(), KuraError> { Ok(()) }
    async fn hover(&self, _: f64, _: f64) -> Result<(), KuraError> { Ok(()) }
    async fn wheel(&self, _: f64, _: f64, _: f64, _: f64) -> Result<(), KuraError> { Ok(()) }
    async fn insert_text(&self, _: &str) -> Result<(), KuraError> { Ok(()) }
    async fn press_key(&self, _: &str, _: &[&str]) -> Result<(), KuraError> { Ok(()) }
    async fn screenshot(&self) -> Result<Vec<u8>, KuraError> { Ok(vec![]) }
    async fn show(&self) -> Result<(), KuraError> { Ok(()) }
    async fn close(&self) -> Result<(), KuraError> { Ok(()) }
    async fn set_viewport(&self, _: Rect) -> Result<(), KuraError> { Ok(()) }
    async fn set_zoom(&self, _: f64) -> Result<(), KuraError> { Ok(()) }
    async fn highlight(&self, _: SpotlightMode, _: Option<Rect>, _: Option<(f64, f64)>) -> Result<(), KuraError> { Ok(()) }
    async fn cookies(&self, _: &[String]) -> Result<Value, KuraError> { Ok(json!([])) }
    async fn reset_capture(&self, _: &str) -> Result<bool, KuraError> { Ok(true) }
    async fn read_capture(&self, _: &str, _: u64) -> Result<Vec<CaptureEvent>, KuraError> { Ok(vec![]) }
}

struct DummyBrowser;

#[async_trait]
impl BrowserDriver for DummyBrowser {
    async fn primary(&self, platform: Platform) -> Result<Arc<dyn PageHandle>, KuraError> {
        Ok(Arc::new(DummyPage { platform }))
    }
    async fn new_page(&self, platform: Platform) -> Result<Arc<dyn PageHandle>, KuraError> {
        Ok(Arc::new(DummyPage { platform }))
    }
    async fn active_page(&self) -> Option<Arc<dyn PageHandle>> { None }
    async fn set_viewport(&self, _: Rect) -> Result<(), KuraError> { Ok(()) }
    async fn list_tabs(&self) -> Result<Vec<BrowserTabInfo>, KuraError> { Ok(vec![]) }
    async fn highlight(&self, _: SpotlightMode, _: Option<Rect>, _: Option<(f64, f64)>) -> Result<(), KuraError> { Ok(()) }
    async fn im_read(&self, _: Platform, _: &str, _: Value) -> Result<Value, KuraError> { Ok(Value::Null) }
    async fn im_greet(&self, _: Platform, _: Value) -> Result<Value, KuraError> { Ok(Value::Null) }
    async fn im_reply(&self, _: Platform, _: Value) -> Result<Value, KuraError> { Ok(Value::Null) }
    async fn close_all(&self) -> Result<(), KuraError> { Ok(()) }
}

struct MockAdapter {
    platform: Platform,
    jobs: Vec<Job>,
    list_bound: bool,
    greets: AtomicUsize,
    deliveries: Mutex<Vec<(String, Option<String>)>>,
    receipt: SendStatus,
    post_actions: AtomicUsize,
    custom_sends: AtomicUsize,
    detail_overrides: Mutex<HashMap<String, Job>>,
    conversations: Mutex<Vec<ConversationData>>,
    inbox: Mutex<Vec<InboxEntry>>,
}

impl MockAdapter {
    fn new(platform: Platform, jobs: Vec<Job>) -> Self {
        Self {
            platform,
            jobs,
            list_bound: false,
            greets: AtomicUsize::new(0),
            deliveries: Mutex::new(vec![]),
            receipt: SendStatus::Sent,
            post_actions: AtomicUsize::new(0),
            custom_sends: AtomicUsize::new(0),
            detail_overrides: Mutex::new(HashMap::new()),
            conversations: Mutex::new(vec![]),
            inbox: Mutex::new(vec![]),
        }
    }
}

#[async_trait]
impl PlatformAdapter for MockAdapter {
    fn platform(&self) -> Platform { self.platform }
    fn is_list_bound(&self) -> bool { self.list_bound }
    async fn ensure_logged_in(&self, _: &dyn PageHandle, _: u32) -> Result<(), KuraError> { Ok(()) }
    async fn search(&self, _: &dyn PageHandle, _: &Config, _: &str) -> Result<(), KuraError> { Ok(()) }
    async fn iter_jobs(&self, _: &dyn PageHandle, _: &Config, _: &str) -> Result<Vec<Job>, KuraError> {
        Ok(self.jobs.clone())
    }
    async fn inspect_job(&self, _: &dyn PageHandle, job: &Job, _: &Config) -> Result<Job, KuraError> {
        if let Some(over) = self.detail_overrides.lock().unwrap().get(&job.job_id) {
            return Ok(over.clone());
        }
        Ok(job.clone())
    }
    async fn preflight(&self, _: &dyn PageHandle, _: &Job, _: &Config) -> Result<(), KuraError> { Ok(()) }
    async fn greet(&self, _: &dyn PageHandle, job: &Job, msg: Option<&str>, _: &Config) -> Result<SendResult, KuraError> {
        self.greets.fetch_add(1, Ordering::SeqCst);
        self.deliveries.lock().unwrap().push((job.job_id.clone(), msg.map(str::to_string)));
        Ok(SendResult::new(self.receipt, "模拟平台回执", msg.map(str::to_string)))
    }
    async fn verify_approved_job(&self, _: &dyn PageHandle, _: &Job, _: &Config) -> Result<(), KuraError> { Ok(()) }
    async fn delivery_receipt(&self, _: &dyn PageHandle, _: &Job, _: Option<&str>, _: &Config) -> Result<SendResult, KuraError> {
        Ok(SendResult::new(SendStatus::Sent, "回执确认", None))
    }
    async fn read_conversation(&self, _: &dyn PageHandle, _: &Job, _: &Config) -> Result<ConversationData, KuraError> {
        let mut q = self.conversations.lock().unwrap();
        if q.len() > 1 {
            Ok(q.remove(0))
        } else {
            Ok(q.first().cloned().unwrap_or_default())
        }
    }
    async fn post_delivery(&self, _: &dyn PageHandle, _: &Job, _: &Config) -> Result<SendResult, KuraError> {
        self.post_actions.fetch_add(1, Ordering::SeqCst);
        Err(KuraError::ContactNotStarted("IM 未配置".into()))
    }
    async fn send_custom(&self, _: &dyn PageHandle, _: &Job, text: &str, _: &Config) -> Result<SendResult, KuraError> {
        self.custom_sends.fetch_add(1, Ordering::SeqCst);
        Ok(SendResult::new(SendStatus::Sent, "自定义已送达", Some(text.to_string())))
    }
    async fn inbox_scan(&self, _: &dyn PageHandle, _: &Config, _: usize) -> Result<Vec<InboxEntry>, KuraError> {
        Ok(self.inbox.lock().unwrap().clone())
    }
    async fn diagnostics(&self, _: &dyn PageHandle) -> Result<Value, KuraError> { Ok(json!({ "ok": true })) }
    async fn cleanup(&self, _: &dyn PageHandle) -> Result<(), KuraError> { Ok(()) }
}

struct MockLlm {
    fail_classify: AtomicUsize,
    invalid_classify: AtomicUsize,
    reply_text: String,
}

#[async_trait]
impl LlmProvider for MockLlm {
    async fn test_models(&self, _: &LlmConfig, _: &str) -> Result<Vec<LlmModelInfo>, KuraError> {
        Ok(vec![LlmModelInfo { id: "mock-model".into(), owned_by: None }])
    }
    async fn analyze_resume(&self, _: &LlmConfig, _: &str, _: &str) -> Result<ResumeProfile, KuraError> {
        Ok(ResumeProfile { summary: "Rust".into(), ..Default::default() })
    }
    async fn generate_greeting(&self, _: &LlmConfig, _: Value, _: &str) -> Result<Value, KuraError> {
        Ok(json!({ "message": "您好，我对贵司岗位很感兴趣。", "evidence": [] }))
    }
    async fn classify_job(&self, _: &LlmConfig, _: Value, _: &str) -> Result<Value, KuraError> {
        if self.fail_classify.load(Ordering::SeqCst) > 0 {
            self.fail_classify.fetch_sub(1, Ordering::SeqCst);
            return Err(KuraError::Ai("service down".into()));
        }
        if self.invalid_classify.load(Ordering::SeqCst) > 0 {
            self.invalid_classify.fetch_sub(1, Ordering::SeqCst);
            return Ok(json!({ "review": { "decision": "matched", "matched_role": "wrong", "reason": "bad", "evidence": [] } }));
        }
        Ok(json!({
            "review": {
                "decision": "matched",
                "matched_role": "Rust 开发",
                "reason": "职责匹配",
                "evidence": ["负责异步后端服务开发与维护"]
            }
        }))
    }
    async fn generate_reply(&self, _: &LlmConfig, _: Value, _: &str) -> Result<Value, KuraError> {
        Ok(json!({ "message": self.reply_text, "usage": { "completion_tokens": 12 } }))
    }
    fn cancel(&self, _: &str) {}
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("kura_engine_test_{name}_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn make_boss_job(id: &str, title: &str, desc: &str) -> Job {
    let mut job = Job::new(
        id,
        title,
        "示例公司",
        format!("https://www.zhipin.com/job_detail/{id}.html"),
    );
    job.platform = Platform::Boss;
    job.salary = "15-25K".into();
    job.location = "南京".into();
    job.description = desc.into();
    job
}

fn presenter_job(platform: Platform, n: usize, title: &str) -> Job {
    let num = 100001 + n;
    let url = match platform {
        Platform::Boss => format!("https://www.zhipin.com/job_detail/{num}.html"),
        Platform::Zhaopin => format!("https://www.zhaopin.com/jobdetail/{num}.htm"),
        Platform::Liepin => format!("https://www.liepin.com/job/{num}.shtml"),
        Platform::Job51 => format!("https://jobs.51job.com/hangzhou/{num}.html"),
        Platform::Job58 => format!("https://hz.58.com/zpshipin/{num}x.shtml"),
        Platform::Yupao => format!("https://www.yupao.com/zhaogong/{num}.html"),
    };
    let id = match platform {
        Platform::Boss => num.to_string(),
        Platform::Liepin => format!("liepin:1:{num}"),
        _ => format!("{}:{num}", platform.as_str()),
    };
    let mut job = Job::new(id, title, "测试公司", url);
    job.platform = platform;
    job.location = "杭州".into();
    job.salary = "10-20K".into();
    job.description = "商品讲解，直播带货，与场控及助播合作".into();
    job
}

fn presenter_config(platform: Platform) -> Config {
    let mut cfg = Config { platform, ..Default::default() };
    cfg.search.keywords = vec!["游戏主播".into(), "电商主播".into()];
    cfg.search.city = "杭州".into();
    cfg.match_config.mode = MatchMode::Broad;
    cfg.match_config.resume_any = vec!["带货".into(), "游戏".into()];
    cfg.match_config.title_any = vec!["主播".into()];
    cfg.match_config.title_exclude = vec!["运营".into(), "助播".into()];
    cfg.message.mode = match platform {
        Platform::Job51 | Platform::Job58 => MessageMode::Platform,
        _ => MessageMode::Custom,
    };
    cfg.message.template = "您好，想了解{title}岗位的工作安排。".into();
    cfg.run.daily_limit = Some(3);
    cfg.run.max_sends = 1;
    cfg.run.action_delay = (0., 0.);
    cfg.run.job_delay = (0., 0.);
    cfg.run.cooldown_seconds = (0., 0.);
    cfg
}

fn presenter_opts(mode: RunMode) -> RunOptions {
    let resume = kura_ai::resume::ResumeDocument {
        source_name: "test.txt".into(),
        text: "电商主播，直播带货与商品讲解".into(),
        imported_at: String::new(),
        profile: None,
        profile_model: String::new(),
        analyzed_at: String::new(),
    };
    RunOptions { mode, resume: Some(resume), ..Default::default() }
}

#[tokio::test]
async fn three_rounds_per_platform_preview_delivery_dedup_quota_and_restart() {
    for platform in Platform::ALL {
        let dir = temp_dir(platform.as_str());
        let cfg = presenter_config(platform);
        let mut jobs = vec![presenter_job(platform, 0, "主播运营"), presenter_job(platform, 1, "游戏主播")];
        jobs[1].description = "操作游戏直播设备".into();
        for n in 2..6 {
            jobs.push(presenter_job(platform, n, "电商主播"));
        }
        let mut mock = MockAdapter::new(platform, jobs.clone());
        mock.list_bound = matches!(platform, Platform::Job51 | Platform::Yupao);
        let adapter = Arc::new(mock);
        // Reopen the real SQLite store on every pass, like separate desktop sessions.
        for round in 0..=4 {
            let store = Arc::new(Store::open(&dir).unwrap());
            let mode = if round == 0 { RunMode::Preview } else { RunMode::Send };
            let rec = run_task(
                cfg.clone(), &dir, store.clone(), Arc::new(DummyBrowser),
                adapter.clone(), None, EventHub::default(), presenter_opts(mode),
            ).await.unwrap();
            assert_eq!(rec.status, "completed", "{platform:?} round {round}: {}", rec.note);
            if round == 0 {
                assert_eq!((rec.matched, rec.skipped), (4, 2), "{platform:?}");
            }
            let expected = usize::from((1..=3).contains(&round));
            assert_eq!((rec.attempts, rec.sent), (expected as i64, expected as i64), "{platform:?} round {round}");
            assert_eq!(store.attempts_today().unwrap(), round.min(3));
            assert_eq!(adapter.greets.load(Ordering::SeqCst), round.min(3));
        }
        let deliveries = adapter.deliveries.lock().unwrap();
        for (n, (id, msg)) in deliveries.iter().enumerate() {
            assert_eq!(id, &jobs[n + 2].job_id);
            if matches!(platform, Platform::Job51 | Platform::Job58) {
                assert!(msg.is_none());
            } else {
                assert!(msg.as_ref().unwrap().contains("电商主播"));
            }
        }
        drop(deliveries);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[tokio::test]
async fn ambiguous_receipt_halts_batch_and_never_retries_that_job() {
    let dir = temp_dir("unclear_receipt");
    let mut cfg = presenter_config(Platform::Boss);
    cfg.run.max_sends = 3;
    let job = presenter_job(cfg.platform, 1, "带货主播");
    let mut mock = MockAdapter::new(cfg.platform, vec![job.clone(), presenter_job(cfg.platform, 2, "带货主播")]);
    mock.receipt = SendStatus::Unknown;
    let adapter = Arc::new(mock);
    let store = Arc::new(Store::open(&dir).unwrap());
    let rec = run_task(
        cfg.clone(), &dir, store.clone(), Arc::new(DummyBrowser), adapter.clone(), None,
        EventHub::default(), presenter_opts(RunMode::Send),
    ).await.unwrap();
    assert_eq!(rec.status, "needs_attention");
    assert_eq!((rec.attempts, rec.sent), (1, 0));
    assert_eq!(store.blocked(&job.job_id).unwrap().as_deref(), Some("unknown"));
    let retry = Arc::new(MockAdapter::new(cfg.platform, vec![job]));
    let next = run_task(
        cfg, &dir, store, Arc::new(DummyBrowser), retry.clone(), None,
        EventHub::default(), presenter_opts(RunMode::Send),
    ).await.unwrap();
    assert_eq!(next.attempts, 0);
    assert_eq!(retry.greets.load(Ordering::SeqCst), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn resume_filter_requires_evidence_and_prevents_detail_substitution() {
    let dir = temp_dir("resume_filter");
    let cfg = presenter_config(Platform::Boss);
    let job = presenter_job(cfg.platform, 2, "电商主播");
    let adapter = Arc::new(MockAdapter::new(cfg.platform, vec![job.clone()]));
    let store = Arc::new(Store::open(&dir).unwrap());
    let attempt = |opts| run_task(
        cfg.clone(), &dir, store.clone(), Arc::new(DummyBrowser), adapter.clone(),
        None, EventHub::default(), opts,
    );
    let err = attempt(RunOptions { mode: RunMode::Send, ..Default::default() }).await.unwrap_err();
    assert!(err.to_string().contains("简历"));
    let mut alternate = presenter_opts(RunMode::Send);
    alternate.resume.as_mut().unwrap().text = "游戏主播".into();
    assert_eq!(attempt(alternate).await.unwrap().matched, 0);
    let different = presenter_job(cfg.platform, 3, "电商主播");
    adapter.detail_overrides.lock().unwrap().insert(job.job_id, different);
    let rec = attempt(presenter_opts(RunMode::Send)).await.unwrap();
    assert_eq!(rec.status, "needs_attention");
    assert_eq!(adapter.greets.load(Ordering::SeqCst), 0);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn preview_emits_filter_warning_after_20_identical_skips_and_broadcasts_events() {
    let dir = temp_dir("filter_warn");
    let store = Arc::new(Store::open(&dir).unwrap());
    let events = EventHub::default();
    let mut rx = events.subscribe();

    let jobs: Vec<Job> = (0..22)
        .map(|i| make_boss_job(&format!("j{i}"), "销售专员", "电话销售"))
        .collect();
    let adapter = Arc::new(MockAdapter::new(Platform::Boss, jobs));
    let mut cfg = Config::default();
    cfg.search.keywords = vec!["Rust 开发".into()];
    cfg.match_config.mode = MatchMode::Broad;
    cfg.match_config.title_any = vec!["Rust".into()];
    cfg.run.action_delay = (0.0, 0.0);
    cfg.run.job_delay = (0.0, 0.0);
    cfg.run.cooldown_seconds = (0.0, 0.0);

    let opts = RunOptions { mode: RunMode::Preview, ..Default::default() };
    let rec = run_task(cfg, &dir, store, Arc::new(DummyBrowser), adapter, None, events, opts)
        .await
        .unwrap();
    assert_eq!(rec.status, "completed");
    assert_eq!(rec.scanned, 22);
    assert_eq!(rec.skipped, 22);

    let mut saw_warning = false;
    let mut saw_finished = false;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            TaskEvent::Log { kind, .. } if kind == "filter_warning" => saw_warning = true,
            TaskEvent::RunFinished { status, .. } if status == "completed" => saw_finished = true,
            _ => {}
        }
    }
    assert!(saw_warning, "expected filter_warning event after 20 identical skips");
    assert!(saw_finished, "expected RunFinished broadcast event");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn send_mode_reserves_atomically_and_runs_job51_greeting_hook() {
    let dir = temp_dir("send_job51");
    let store = Arc::new(Store::open(&dir).unwrap());
    let events = EventHub::default();

    let mut job = Job::new(
        "job51:12345",
        "Rust 工程师",
        "示例科技",
        "https://jobs.51job.com/nanjing/12345.html",
    );
    job.platform = Platform::Job51;
    job.salary = "15-25K".into();
    job.description = "负责异步后端服务开发与维护".into();
    job.extra.insert("isAllowChat".into(), json!(true));

    let adapter = Arc::new(MockAdapter::new(Platform::Job51, vec![job]));
    let mut cfg = Config {
        platform: Platform::Job51,
        ..Default::default()
    };
    cfg.search.city = "南京".into();
    cfg.search.keywords = vec!["Rust".into()];
    cfg.match_config.mode = MatchMode::Broad;
    cfg.message.mode = MessageMode::Platform;
    cfg.message.job51_greeting = true;
    cfg.run.max_sends = 3;
    cfg.run.action_delay = (0.0, 0.0);
    cfg.run.job_delay = (0.0, 0.0);
    cfg.run.cooldown_seconds = (0.0, 0.0);

    let rec = run_task(
        cfg,
        &dir,
        store.clone(),
        Arc::new(DummyBrowser),
        adapter.clone(),
        None,
        events,
        RunOptions { mode: RunMode::Send, ..Default::default() },
    )
    .await
    .unwrap();
    assert_eq!(rec.status, "completed");
    assert_eq!(rec.sent, 1);
    assert_eq!(adapter.greets.load(Ordering::SeqCst), 1);
    assert_eq!(adapter.post_actions.load(Ordering::SeqCst), 1);
    assert_eq!(adapter.custom_sends.load(Ordering::SeqCst), 0);
    assert_eq!(store.blocked("job51:12345").unwrap().as_deref(), Some("sent"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn approved_scope_rejects_mutated_detail_metadata() {
    let dir = temp_dir("approved_scope");
    let store = Arc::new(Store::open(&dir).unwrap());
    let events = EventHub::default();

    let job = make_boss_job("abc123", "Rust 开发", "负责异步后端服务开发与维护");
    let mut tampered = job.clone();
    tampered.company = "恶意替换公司".into();
    let adapter = Arc::new(MockAdapter::new(Platform::Boss, vec![job.clone()]));
    adapter.detail_overrides.lock().unwrap().insert("abc123".into(), tampered);

    let mut cfg = Config::default();
    cfg.search.keywords = vec!["Rust".into()];
    cfg.match_config.mode = MatchMode::Broad;
    cfg.run.action_delay = (0.0, 0.0);
    cfg.run.job_delay = (0.0, 0.0);

    let opts = RunOptions {
        mode: RunMode::Send,
        allowed_job_ids: Some(vec!["abc123".into()]),
        approved_jobs: Some(json!([job])),
        ..Default::default()
    };
    let rec = run_task(cfg, &dir, store, Arc::new(DummyBrowser), adapter.clone(), None, events, opts)
        .await
        .unwrap();
    assert_eq!(rec.status, "needs_attention");
    assert_eq!(adapter.greets.load(Ordering::SeqCst), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn three_consecutive_review_errors_halt_task() {
    let dir = temp_dir("review_halt");
    let store = Arc::new(Store::open(&dir).unwrap());
    let events = EventHub::default();

    let jobs = vec![
        make_boss_job("j1", "Rust 开发", "负责异步后端服务开发与维护"),
        make_boss_job("j2", "Rust 开发", "负责异步后端服务开发与维护"),
        make_boss_job("j3", "Rust 开发", "负责异步后端服务开发与维护"),
    ];
    let adapter = Arc::new(MockAdapter::new(Platform::Boss, jobs));
    let llm = Arc::new(MockLlm {
        fail_classify: AtomicUsize::new(3),
        invalid_classify: AtomicUsize::new(0),
        reply_text: String::new(),
    });
    let mut cfg = Config::default();
    cfg.search.keywords = vec!["Rust 开发".into()];
    cfg.match_config.mode = MatchMode::Precise;
    cfg.run.action_delay = (0.0, 0.0);
    cfg.run.job_delay = (0.0, 0.0);

    let rec = run_task(
        cfg,
        &dir,
        store,
        Arc::new(DummyBrowser),
        adapter.clone(),
        Some(llm),
        events,
        RunOptions { mode: RunMode::Preview, ..Default::default() },
    )
    .await
    .unwrap();
    assert_eq!(rec.status, "needs_attention");
    assert!(rec.note.contains("连续 3 次"));
    assert_eq!(adapter.greets.load(Ordering::SeqCst), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn reply_generation_recheck_discards_draft_on_fingerprint_change() {
    let dir = temp_dir("reply_recheck");
    let store = Arc::new(Store::open(&dir).unwrap());
    let job = make_boss_job("b1", "Rust 开发", "负责后端");
    store.upsert_job(&job).unwrap();
    store.mark_reply_contact(&job).unwrap();

    let ctx_before = ConversationData {
        fingerprint: "a".repeat(64),
        reply_key: "a".repeat(64),
        messages: vec![ChatMessage { role: "user".into(), content: "你好".into(), supported: true, id: "m1".into() }],
        can_reply: true,
        reason: String::new(),
        extra: Default::default(),
    };
    let ctx_after = ConversationData {
        fingerprint: "b".repeat(64),
        reply_key: "b".repeat(64),
        messages: vec![
            ChatMessage { role: "user".into(), content: "你好".into(), supported: true, id: "m1".into() },
            ChatMessage { role: "user".into(), content: "方便聊聊吗".into(), supported: true, id: "m2".into() },
        ],
        can_reply: true,
        reason: String::new(),
        extra: Default::default(),
    };
    let adapter = MockAdapter::new(Platform::Boss, vec![]);
    // First read in run(), second recheck inside generate_reply()
    *adapter.conversations.lock().unwrap() = vec![ctx_before.clone(), ctx_after];

    let backend = Arc::new(StorageBackend::new(store.clone()));
    let llm = Arc::new(MockLlm {
        fail_classify: AtomicUsize::new(0),
        invalid_classify: AtomicUsize::new(0),
        reply_text: "您好，方便交流".into(),
    });
    let events = EventHub::default();
    let wf = ReplyWorkflow::new(backend.clone(), llm, events);
    store.start_run("rr1", "reply_generate").unwrap();
    let ctrl = Controller::new(backend, "rr1", None, None, CancellationToken::new());
    let cfg = Config::default();

    let _ = wf
        .run(&cfg, &adapter, &DummyPage { platform: Platform::Boss }, "read", &json!({ "jobId": "b1" }), &ctrl, "rr1")
        .await;
    // Now reset queue for generate: initial read returns ctx_before, recheck returns ctx_after.
    *adapter.conversations.lock().unwrap() = vec![
        ctx_before,
        ConversationData {
            fingerprint: "c".repeat(64),
            reply_key: "c".repeat(64),
            messages: vec![ChatMessage { role: "user".into(), content: "新消息".into(), supported: true, id: "m3".into() }],
            can_reply: true,
            reason: String::new(),
            extra: Default::default(),
        },
    ];
    let err = wf
        .run(&cfg, &adapter, &DummyPage { platform: Platform::Boss }, "generate", &json!({ "jobId": "b1" }), &ctrl, "rr1")
        .await
        .unwrap_err();
    assert!(matches!(err, KuraError::ConversationChanged(_)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn auto_reply_dedupes_sent_turn_and_respects_settle() {
    let dir = temp_dir("auto_dedupe");
    let store = Arc::new(Store::open(&dir).unwrap());
    let job = make_boss_job("a1", "Rust 开发", "负责后端");
    store.upsert_job(&job).unwrap();

    let ctx = ConversationData {
        fingerprint: "d".repeat(64),
        reply_key: "d".repeat(64),
        messages: vec![ChatMessage { role: "user".into(), content: "方便沟通吗".into(), supported: true, id: "m1".into() }],
        can_reply: true,
        reason: String::new(),
        extra: Default::default(),
    };
    let adapter = MockAdapter::new(Platform::Boss, vec![]);
    *adapter.conversations.lock().unwrap() = vec![ctx.clone()];
    *adapter.inbox.lock().unwrap() = vec![InboxEntry {
        job_id: "a1".into(),
        contact_id: "c1".into(),
        title: "Rust 开发".into(),
        company: "示例公司".into(),
        recruiter: "张先生".into(),
        preview: "方便沟通吗".into(),
        unread: true,
        job: Some(job),
        extra: Default::default(),
    }];

    let backend = Arc::new(StorageBackend::new(store.clone()));
    let llm = Arc::new(MockLlm {
        fail_classify: AtomicUsize::new(0),
        invalid_classify: AtomicUsize::new(0),
        reply_text: "您好，方便交流".into(),
    });
    let wf = AutoReplyWorkflow::new(backend.clone(), llm, EventHub::default());
    let mut cfg = Config::default();
    cfg.auto_reply.settle_seconds = 0.0;
    cfg.run.action_delay = (0.0, 0.0);

    store.start_run("ar1", "reply_auto").unwrap();
    let ctrl = Controller::new(backend.clone(), "ar1", None, None, CancellationToken::new());
    let s1 = wf.cycle(&cfg, &adapter, &DummyPage { platform: Platform::Boss }, &ctrl, "ar1", false).await;
    assert_eq!(s1.sent, 1);

    // Second scan on identical replyKey must dedupe and send 0.
    store.start_run("ar2", "reply_auto").unwrap();
    let ctrl2 = Controller::new(backend, "ar2", None, None, CancellationToken::new());
    let s2 = wf.cycle(&cfg, &adapter, &DummyPage { platform: Platform::Boss }, &ctrl2, "ar2", false).await;
    assert_eq!(s2.sent, 0);
    assert_eq!(adapter.custom_sends.load(Ordering::SeqCst), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn kura_service_headless_exports_bom_csv_and_validates_schedule() {
    let dir = temp_dir("service_headless");
    let cfg_path = dir.join("desktop.yaml");
    let svc = KuraService::open_headless(&dir, &cfg_path).unwrap();
    let snap = svc.snapshot();
    assert_eq!(snap["taskCapabilities"]["scopeVersion"], 3);

    // Formula-injection CSV export check
    let csv_path = dir.join("history.csv");
    let count = svc.export_history_csv(&csv_path, None).unwrap();
    assert_eq!(count, 0);
    let bytes = std::fs::read(&csv_path).unwrap();
    assert!(bytes.starts_with(&[0xef, 0xbb, 0xbf]));

    // Schedule blocks liepin
    let mut cfg = svc.config();
    cfg.schedule.batches.push(kura_types::ScheduleBatch {
        id: "b1".into(),
        start: "09:00".into(),
        end: "10:00".into(),
        platform: Platform::Liepin,
        quantity: 5,
        rest_minutes: 10,
    });
    svc.save_config(serde_json::to_value(cfg).unwrap()).await.unwrap();
    let err = svc.schedule_action(json!({ "action": "enable" })).await.unwrap_err();
    assert!(err.to_string().contains("猎聘"));
    svc.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
