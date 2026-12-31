use async_trait::async_trait;
use chrono::{Local, TimeZone};
use kura_adapters_a::boss::{
    check_security_redirect, check_wapi_risk_code, gate_text_match, requested_employment_type,
    sanitize_chat_binding_diagnostic, BossAdapter,
};
use kura_adapters_a::boss_filters::{
    company_sizes, filter_value, option_code, select_company_sizes, BossFilterPicker, FilterKey,
    FilterOption,
};
use kura_adapters_a::common::{build_conversation, clean_error, utf16_len, ConversationMessage};
use kura_adapters_a::company_profile::company_url;
use kura_adapters_a::liepin::{city_matches, is_site_opening, liepin_identity, LiepinAdapter};
use kura_adapters_a::liepin_api::{
    allowed_route, ApiRequest, ApiSendStatus, ChatClientError, LiepinChatClient,
    LiepinTransport as ApiTransport, Peer, API_C, IM_USER_INFO_URL,
};
use kura_adapters_a::liepin_chat::{
    history_messages, same_visible_turn, LiepinChatBinding,
};
use kura_adapters_a::liepin_search::{
    canonical_query_url, parse_search_request, parse_search_response, query_hash,
    validate_capture_state,
};
use kura_adapters_a::zhaopin::{list_identity, normalize_filter_value, ZhaopinAdapter};
use kura_adapters_a::zhaopin_greetings::{
    box_settled, validate_greeting, GreetingSettingsState, GreetingStore, SavedGreetingRef,
    ZhaopinGreetings,
};
use kura_adapters_a::zhaopin_list::{bind_response_rows, identity_diagnostics, CardRow};
use kura_types::config::{Config, LiepinTransport};
use kura_types::error::{KuraError, SendStatus};
use kura_types::models::Job;
use kura_types::platforms::Platform;
use kura_types::traits::{
    CaptureEvent, MouseButton, PageHandle, PlatformAdapter, Rect, SpotlightMode,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

// ─────────────────────────── Mock PageHandle ───────────────────────────

type EvalHandler = Arc<dyn Fn(&str, Option<&Value>) -> Value + Send + Sync>;

struct MockPage {
    id: String,
    platform: Platform,
    url: Mutex<String>,
    closed: Mutex<bool>,
    eval: EvalHandler,
    clicks: Mutex<Vec<(String, f64, f64)>>,
    hovers: Mutex<Vec<(f64, f64)>>,
    inserts: Mutex<Vec<String>>,
    captures: Mutex<BTreeMap<String, Vec<CaptureEvent>>>,
}

impl MockPage {
    fn new(platform: Platform, url: &str, eval: EvalHandler) -> Self {
        Self {
            id: "mock-page-1".to_string(),
            platform,
            url: Mutex::new(url.to_string()),
            closed: Mutex::new(false),
            eval,
            clicks: Mutex::new(Vec::new()),
            hovers: Mutex::new(Vec::new()),
            inserts: Mutex::new(Vec::new()),
            captures: Mutex::new(BTreeMap::new()),
        }
    }

    fn push_capture(&self, channel: &str, ev: CaptureEvent) {
        self.captures
            .lock()
            .unwrap()
            .entry(channel.to_string())
            .or_default()
            .push(ev);
    }
}

#[async_trait]
impl PageHandle for MockPage {
    fn id(&self) -> &str {
        &self.id
    }
    fn platform(&self) -> Platform {
        self.platform
    }
    async fn url(&self) -> Result<String, KuraError> {
        Ok(self.url.lock().unwrap().clone())
    }
    async fn title(&self) -> Result<String, KuraError> {
        Ok("Mock".to_string())
    }
    async fn is_closed(&self) -> bool {
        *self.closed.lock().unwrap()
    }
    async fn goto(&self, url: &str) -> Result<(), KuraError> {
        *self.url.lock().unwrap() = url.to_string();
        Ok(())
    }
    async fn reload(&self) -> Result<(), KuraError> {
        Ok(())
    }
    async fn go_back(&self) -> Result<(), KuraError> {
        Ok(())
    }
    async fn go_forward(&self) -> Result<(), KuraError> {
        Ok(())
    }
    async fn evaluate(&self, script: &str) -> Result<Value, KuraError> {
        Ok((self.eval)(script, None))
    }
    async fn evaluate_with_arg(&self, script: &str, arg: Value) -> Result<Value, KuraError> {
        Ok((self.eval)(script, Some(&arg)))
    }
    async fn click(&self, x: f64, y: f64, _button: MouseButton) -> Result<(), KuraError> {
        self.clicks.lock().unwrap().push(("raw".into(), x, y));
        Ok(())
    }
    async fn click_guarded(&self, target_token: &str, x: f64, y: f64) -> Result<(), KuraError> {
        self.clicks
            .lock()
            .unwrap()
            .push((target_token.to_string(), x, y));
        Ok(())
    }
    async fn hover(&self, x: f64, y: f64) -> Result<(), KuraError> {
        self.hovers.lock().unwrap().push((x, y));
        Ok(())
    }
    async fn wheel(&self, _x: f64, _y: f64, _dx: f64, _dy: f64) -> Result<(), KuraError> {
        Ok(())
    }
    async fn insert_text(&self, text: &str) -> Result<(), KuraError> {
        self.inserts.lock().unwrap().push(text.to_string());
        Ok(())
    }
    async fn press_key(&self, _key: &str, _modifiers: &[&str]) -> Result<(), KuraError> {
        Ok(())
    }
    async fn screenshot(&self) -> Result<Vec<u8>, KuraError> {
        Ok(Vec::new())
    }
    async fn show(&self) -> Result<(), KuraError> {
        Ok(())
    }
    async fn close(&self) -> Result<(), KuraError> {
        *self.closed.lock().unwrap() = true;
        Ok(())
    }
    async fn set_viewport(&self, _rect: Rect) -> Result<(), KuraError> {
        Ok(())
    }
    async fn set_zoom(&self, _factor: f64) -> Result<(), KuraError> {
        Ok(())
    }
    async fn highlight(
        &self,
        _mode: SpotlightMode,
        _rect: Option<Rect>,
        _point: Option<(f64, f64)>,
    ) -> Result<(), KuraError> {
        Ok(())
    }
    async fn cookies(&self, _urls: &[String]) -> Result<Value, KuraError> {
        Ok(json!([]))
    }
    async fn reset_capture(&self, channel: &str) -> Result<bool, KuraError> {
        self.captures.lock().unwrap().remove(channel);
        Ok(true)
    }
    async fn read_capture(
        &self,
        channel: &str,
        after_seq: u64,
    ) -> Result<Vec<CaptureEvent>, KuraError> {
        let list = self
            .captures
            .lock()
            .unwrap()
            .get(channel)
            .cloned()
            .unwrap_or_default();
        Ok(list.into_iter().filter(|e| e.seq > after_seq).collect())
    }
}

// ─────────────────────────── Mock Liepin API Transport ───────────────────────────

struct MockLiepinTransport {
    responses: Mutex<VecDeque<Result<Value, ChatClientError>>>,
    requests: Mutex<Vec<ApiRequest>>,
    guard: Mutex<Option<String>>,
}

impl MockLiepinTransport {
    fn new(responses: Vec<Result<Value, ChatClientError>>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            requests: Mutex::new(Vec::new()),
            guard: Mutex::new(None),
        }
    }
}

#[async_trait]
impl ApiTransport for MockLiepinTransport {
    async fn request(&self, mut req: ApiRequest) -> Result<Value, ChatClientError> {
        if req.url.ends_with("chat.send-common-msg") {
            req.send_guard_token = self.guard.lock().unwrap().clone();
        }
        // Validate strict route allowlist on every request.
        let _ = req.to_browser_payload()?;
        self.requests.lock().unwrap().push(req);
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(ChatClientError::ProtocolError("No mock response".into())))
    }

    fn set_send_guard(&self, token: Option<String>) {
        *self.guard.lock().unwrap() = token;
    }
}

// ─────────────────────────── BOSS TESTS ───────────────────────────

#[test]
fn boss_filter_value_and_company_sizes() {
    // Whole-label equality preserved (no alias confusion).
    assert_ne!(
        filter_value("工作经验", "在校生 应届生"),
        filter_value("工作经验", "应届生")
    );
    // PUA + zero-width stripping + NFKC.
    assert_eq!(
        filter_value("学历要求", "本\u{200b}科\u{e001}"),
        FilterKey::Text("本科".to_string())
    );
    // Company size suffix normalization.
    assert_eq!(
        filter_value("公司规模", "100-499人"),
        filter_value("公司规模", "100~499")
    );
    assert_eq!(
        filter_value("公司规模", "10000人以上"),
        FilterKey::Text("10000以上".to_string())
    );
    // Salary decimal scaling equivalence.
    assert_eq!(
        filter_value("薪资待遇", "1-2万"),
        filter_value("薪资待遇", "10k-20k")
    );
    assert_eq!(
        filter_value("薪资待遇", "1.5万至3万"),
        filter_value("薪资待遇", "15千-30千")
    );
    // Union multi-select validation.
    let sizes = company_sizes("20-99人，100-499人、20-99人").unwrap();
    assert_eq!(sizes, vec!["20-99", "100-499"]);
    assert!(company_sizes("不限, 20-99人").is_err());
    // JobType ka code extraction.
    let opt = FilterOption {
        path: "li".into(),
        text: "实习".into(),
        visible: true,
        ka: "sel-job-rec-jobtype-2".into(),
        selected: false,
    };
    assert_eq!(option_code("jobType", "", Some(&opt)), "2");
}

#[test]
fn boss_company_profile_and_security_guards() {
    assert_eq!(
        company_url("https://www.zhipin.com/gongsi/abc_123.html?ka=foo#bar"),
        "https://www.zhipin.com/gongsi/abc_123.html"
    );
    assert_eq!(company_url("http://www.zhipin.com/gongsi/abc.html"), "");
    assert_eq!(company_url("https://evil.com/gongsi/abc.html"), "");
    assert_eq!(
        company_url("https://www.zhipin.com:8443/gongsi/abc.html"),
        ""
    );

    assert!(check_wapi_risk_code(&json!(36)).is_some());
    assert!(check_wapi_risk_code(&json!("37")).is_some());
    assert!(check_wapi_risk_code(&json!(0)).is_none());
    assert!(check_security_redirect(
        "https://www.zhipin.com/web/passport/zp/security?code=37"
    )
    .unwrap()
    .contains("code=37"));
    assert!(gate_text_match("今日沟通次数已用完").is_some());
    assert!(gate_text_match("正常岗位描述").is_none());

    let mut cfg = Config::default();
    cfg.search.keywords = vec!["AI产品实习".into()];
    assert_eq!(requested_employment_type(&cfg, "AI产品实习").as_deref(), Some("实习"));
    assert_eq!(requested_employment_type(&cfg, "要求有实习经验的工程师"), None);

    // Diagnostics sanitizer drops unknown keys and clamps counts.
    let diag = sanitize_chat_binding_diagnostic(&json!({
        "reason": "unknown_leak",
        "secretText": "must_be_dropped",
        "counts": { "relevantMutations": 99999999 }
    }));
    assert_eq!(diag["reason"], "diagnostic_unavailable");
    assert!(diag.get("secretText").is_none());
    assert_eq!(diag["counts"]["relevantMutations"], 1_000_000);
}

#[tokio::test]
async fn boss_picker_ka_url_and_union_scale_multiselect() {
    let mut cfg = Config::default();
    cfg.browser.timeout_seconds = 3;

    // 1. Single-select verifies URL `ka` code even when menu closes.
    let state = Arc::new(Mutex::new("https://www.zhipin.com/web/geek/jobs?query=rust&scale=301".to_string()));
    let state_eval = state.clone();
    let page = Arc::new(MockPage::new(
        Platform::Boss,
        "https://www.zhipin.com/web/geek/jobs?query=rust&scale=301",
        Arc::new(move |script, arg| {
            if script.contains("BOSS_FILTER") || script.contains("filterState") {
                return json!({
                    "anchor": "#scale",
                    "root": ".scale-root",
                    "scopes": [".scale-menu"],
                    "rootClass": "condition-filter-select",
                    "currentText": "公司规模",
                    "selectedTexts": [],
                    "expanded": true,
                    "options": [
                        { "path": "#opt-0", "text": "不限", "visible": true, "ka": "sel-job-rec-scale-0", "selected": false },
                        { "path": "#opt-302", "text": "20-99人", "visible": true, "ka": "sel-job-rec-scale-302", "selected": false },
                        { "path": "#opt-303", "text": "100-499人", "visible": true, "ka": "sel-job-rec-scale-303", "selected": false },
                        { "path": "#opt-303-hidden", "text": "100-499人", "visible": false, "ka": "sel-job-rec-scale-303", "selected": false }
                    ],
                    "truncated": false
                });
            }
            if let Some(a) = arg {
                if let Some(p) = a.get("path").and_then(Value::as_str) {
                    let cur = state_eval.lock().unwrap().clone();
                    let next = match p {
                        "#opt-0" => "https://www.zhipin.com/web/geek/jobs?query=rust".to_string(),
                        "#opt-302" => "https://www.zhipin.com/web/geek/jobs?query=rust&scale=302".to_string(),
                        "#opt-303" => "https://www.zhipin.com/web/geek/jobs?query=rust&scale=302,303".to_string(),
                        _ => cur,
                    };
                    *state_eval.lock().unwrap() = next;
                    return json!({ "ok": true, "token": format!("tok-{p}"), "x": 10.0, "y": 20.0 });
                }
            }
            json!({ "ok": true, "x": 5.0, "y": 5.0 })
        }),
    ));
    // Keep MockPage::url synchronized with state mutations during guarded clicks.
    struct SyncBossPage {
        inner: Arc<MockPage>,
        url_state: Arc<Mutex<String>>,
    }
    #[async_trait]
    impl PageHandle for SyncBossPage {
        fn id(&self) -> &str { self.inner.id() }
        fn platform(&self) -> Platform { self.inner.platform() }
        async fn url(&self) -> Result<String, KuraError> { Ok(self.url_state.lock().unwrap().clone()) }
        async fn title(&self) -> Result<String, KuraError> { self.inner.title().await }
        async fn is_closed(&self) -> bool { false }
        async fn goto(&self, u: &str) -> Result<(), KuraError> { *self.url_state.lock().unwrap() = u.into(); Ok(()) }
        async fn reload(&self) -> Result<(), KuraError> { Ok(()) }
        async fn go_back(&self) -> Result<(), KuraError> { Ok(()) }
        async fn go_forward(&self) -> Result<(), KuraError> { Ok(()) }
        async fn evaluate(&self, s: &str) -> Result<Value, KuraError> { self.inner.evaluate(s).await }
        async fn evaluate_with_arg(&self, s: &str, a: Value) -> Result<Value, KuraError> { self.inner.evaluate_with_arg(s, a).await }
        async fn click(&self, x: f64, y: f64, b: MouseButton) -> Result<(), KuraError> { self.inner.click(x, y, b).await }
        async fn click_guarded(&self, t: &str, x: f64, y: f64) -> Result<(), KuraError> { self.inner.click_guarded(t, x, y).await }
        async fn hover(&self, x: f64, y: f64) -> Result<(), KuraError> { self.inner.hover(x, y).await }
        async fn wheel(&self, x: f64, y: f64, dx: f64, dy: f64) -> Result<(), KuraError> { self.inner.wheel(x, y, dx, dy).await }
        async fn insert_text(&self, t: &str) -> Result<(), KuraError> { self.inner.insert_text(t).await }
        async fn press_key(&self, k: &str, m: &[&str]) -> Result<(), KuraError> { self.inner.press_key(k, m).await }
        async fn screenshot(&self) -> Result<Vec<u8>, KuraError> { Ok(vec![]) }
        async fn show(&self) -> Result<(), KuraError> { Ok(()) }
        async fn close(&self) -> Result<(), KuraError> { Ok(()) }
        async fn set_viewport(&self, _r: Rect) -> Result<(), KuraError> { Ok(()) }
        async fn set_zoom(&self, _f: f64) -> Result<(), KuraError> { Ok(()) }
        async fn highlight(&self, _m: SpotlightMode, _r: Option<Rect>, _p: Option<(f64, f64)>) -> Result<(), KuraError> { Ok(()) }
        async fn cookies(&self, _u: &[String]) -> Result<Value, KuraError> { Ok(json!([])) }
        async fn reset_capture(&self, c: &str) -> Result<bool, KuraError> { self.inner.reset_capture(c).await }
        async fn read_capture(&self, c: &str, a: u64) -> Result<Vec<CaptureEvent>, KuraError> { self.inner.read_capture(c, a).await }
    }

    let sync_page = SyncBossPage {
        inner: page.clone(),
        url_state: state.clone(),
    };
    select_company_sizes(&sync_page, "20-99人, 100-499人", &cfg)
        .await
        .unwrap();
    assert_eq!(
        *state.lock().unwrap(),
        "https://www.zhipin.com/web/geek/jobs?query=rust&scale=302,303"
    );
    let clicked_tokens: Vec<String> = page
        .clicks
        .lock()
        .unwrap()
        .iter()
        .map(|(t, _, _)| t.clone())
        .collect();
    assert_eq!(
        clicked_tokens,
        vec!["tok-#opt-0", "tok-#opt-302", "tok-#opt-303"]
    );

    // Picker rejects hidden duplicate ambiguity only when visible match missing/ambiguous.
    let picker = BossFilterPicker::new("公司规模", "20-99人", &cfg, true);
    assert!(picker.equivalent("20～99"));
}

#[tokio::test]
async fn boss_gate_blocks_wapi_36_and_chat_binding_script_builds() {
    let adapter = BossAdapter::new();
    let cfg = Config::default();
    let page = MockPage::new(
        Platform::Boss,
        "https://www.zhipin.com/web/geek/jobs?query=rust",
        Arc::new(|_, _| json!({ "text": "正常职位", "challenge": false })),
    );
    page.push_capture(
        "boss",
        CaptureEvent {
            seq: 1,
            req: 1,
            doc: 1,
            kind: "wapi".into(),
            payload: json!({ "code": 36 }),
        },
    );
    let err = adapter.gate(&page, &cfg).await.unwrap_err();
    assert!(err.to_string().contains("code=36"));

    let script = BossAdapter::build_chat_binding_script(&json!({ "token": "abc", "allowRecheck": true }));
    assert!(script.contains("continuityObserver"));
    assert!(script.contains("\"allowRecheck\":true"));
    assert!(clean_error("boom https://www.zhipin.com/x?a=secret Call log: ignored").contains("[已隐藏参数]"));

    let msgs = vec![
        ConversationMessage { role: "assistant".into(), content: "你好".into(), supported: true, id: "1".into() },
        ConversationMessage { role: "user".into(), content: "方便聊吗".into(), supported: true, id: "2".into() },
    ];
    let conv = build_conversation(&msgs, 10);
    assert!(conv.can_reply);
    assert_eq!(conv.fingerprint.len(), 64);
    assert_eq!(conv.reply_key.len(), 64);
}

#[tokio::test]
async fn boss_city_switching_enforces_beijing_url_code_and_ignores_unselected_chips() {
    use kura_adapters_a::boss::{boss_city_code, with_boss_city_param};

    assert_eq!(boss_city_code("北京"), Some("101010100"));
    assert_eq!(boss_city_code("北京市"), Some("101010100"));
    assert_eq!(boss_city_code("泉州"), Some("101230500"));
    assert_eq!(boss_city_code("全国"), Some("100010000"));
    assert_eq!(
        with_boss_city_param("https://www.zhipin.com/web/geek/jobs?query=AI&city=101230500", "101010100"),
        "https://www.zhipin.com/web/geek/jobs?query=AI&city=101010100"
    );

    // Start on Quanzhou (`city=101230500`); selecting Beijing MUST navigate to `city=101010100`
    // and never falsely accept unselected `.city-label` chips.
    let adapter = BossAdapter::new();
    let mut cfg = Config::default();
    cfg.browser.timeout_seconds = 3;
    cfg.search.city = "北京".to_string();

    let page = MockPage::new(
        Platform::Boss,
        "https://www.zhipin.com/web/geek/jobs?query=AI%E5%BA%94%E7%94%A8&city=101230500",
        Arc::new(|script, _| {
            if kura_browser::login_state_js("boss", None).as_deref() == Some(script) {
                json!("authenticated")
            } else if script.contains("challenge") {
                json!({ "text": "正常搜索结果", "challenge": false })
            } else if script.contains("isActiveCityEl") {
                json!(false)
            } else if script.contains("/job_detail/") {
                json!({
                    "status": "ok",
                    "rows": [{
                        "url": "https://www.zhipin.com/job_detail/a1.html",
                        "title": "AI应用开发",
                        "company": "北京某科技"
                    }]
                })
            } else if script.contains("t !== '推荐'") || script.contains("document.querySelector(sel)") {
                json!(true)
            } else {
                json!(false)
            }
        }),
    );

    adapter.select_city(&page, &cfg, "北京").await.unwrap();
    let final_url = page.url().await.unwrap();
    assert!(
        final_url.contains("city=101010100"),
        "expected Beijing city code in URL, got: {final_url}"
    );
    assert!(
        adapter.confirm_search_filter_receipts(&final_url, "采集").is_ok(),
        "city receipt must accept Beijing URL"
    );
    assert!(
        adapter
            .confirm_search_filter_receipts(
                "https://www.zhipin.com/web/geek/jobs?query=AI&city=101230500",
                "采集"
            )
            .is_err(),
        "city receipt must reject silent drift back to Quanzhou"
    );
}

#[tokio::test]
async fn boss_detail_inspection_recognizes_heading_with_share_and_report_buttons() {
    let adapter = BossAdapter::new();
    let mut cfg = Config::default();
    cfg.browser.timeout_seconds = 3;
    let job = Job::new(
        "job_fde_123",
        "AI FDE 渠道合伙人（企业落地 / 培训）",
        "温州欢腾软件有限公司",
        "https://www.zhipin.com/job_detail/job_fde_123.html",
    );

    let saw_desc_sel_in_wait = Arc::new(Mutex::new(false));
    let saw_flag = saw_desc_sel_in_wait.clone();
    let page = MockPage::new(
        Platform::Boss,
        "https://www.zhipin.com/web/geek/jobs?query=AI",
        Arc::new(move |script, arg| {
            if script.contains("challenge") {
                json!({ "text": "正常详情页", "challenge": false })
            } else if script.contains("hasDesc") && script.contains("isDescHeading") {
                if arg
                    .and_then(|v| v.get("descSel"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .contains(".job-sec-text")
                {
                    *saw_flag.lock().unwrap() = true;
                }
                json!(true)
            } else if script.contains("bodyText") && script.contains("isDescHeading") {
                json!({
                    "bodyText": "AI FDE 渠道合伙人（企业落地 / 培训） 温州欢腾软件有限公司 职位描述 微信扫码分享 举报 我们在做 AI FDE",
                    "description": "我们在做 AI FDE（前沿部署工程师）方向的落地服务与人才培养。",
                    "benefits": "生日福利 / 节日福利",
                    "tags": "泉州 / 经验不限 / 学历不限",
                    "salary": "50-80K",
                    "recruiter": "张总"
                })
            } else {
                json!(null)
            }
        }),
    );

    let inspected = adapter.inspect_job(&page, &job, &cfg).await.unwrap();
    assert!(*saw_desc_sel_in_wait.lock().unwrap(), "wait loop must probe .job-sec-text alongside heading");
    assert!(inspected.description.contains("AI FDE"));
    assert_eq!(inspected.salary, "50-80K");

    // Verify approved public script also allows <h3>职位描述 微信扫码分享 举报</h3>
    let approved_js = BossAdapter::build_approved_public_script(".job-sec-text");
    assert!(approved_js.contains("isDescHeading"));
    assert!(approved_js.contains("nodeType === 3"));
}

// ─────────────────────────── ZHAOPIN TESTS ───────────────────────────

#[test]
fn zhaopin_list_binding_and_diagnostics() {
    let mut rows = vec![
        CardRow {
            token: "t1".into(),
            title: "Rust工程师".into(),
            company: "甲公司".into(),
            ..CardRow::default()
        },
        CardRow {
            token: "t2".into(),
            title: "后端工程师".into(),
            company: "乙公司".into(),
            ..CardRow::default()
        },
        CardRow {
            token: "t3".into(),
            title: "后端工程师".into(),
            company: "乙公司".into(),
            ..CardRow::default()
        },
    ];
    let positions = vec![
        json!({ "name": "Rust工程师", "companyName": "甲公司", "number": "CC123J456" }),
        json!({ "name": "后端工程师", "companyName": "乙公司", "number": "CC999J001" }),
        json!({ "name": "后端工程师", "companyName": "乙公司", "number": "CC999J002" }),
    ];
    let diag = identity_diagnostics(&rows, &positions);
    assert_eq!(diag["dom_cards"], 3);
    assert_eq!(diag["api_rows"], 3);

    bind_response_rows(&mut rows, &positions);
    assert_eq!(
        list_identity(&rows[0]).unwrap(),
        Some((
            "zhaopin:CC123J456".into(),
            "https://www.zhaopin.com/jobdetail/CC123J456.htm".into()
        ))
    );
    // Ambiguous duplicate (title, company) cards MUST refuse binding.
    assert!(list_identity(&rows[1]).is_err());
    assert!(list_identity(&rows[2]).is_err());
}

#[tokio::test]
async fn zhaopin_city_rejects_quanguo_and_buxian_fallback() {
    let adapter = ZhaopinAdapter::new();
    let cfg = Config::default();
    let page = MockPage::new(
        Platform::Zhaopin,
        "https://www.zhaopin.com/jobs/?pageMode=search",
        Arc::new(|_, _| json!({})),
    );
    let err = adapter.select_city(&page, &cfg, "全国").await.unwrap_err();
    assert!(err.to_string().contains("全国"));

    // Verify normalization rules.
    assert_eq!(normalize_filter_value("经验", "不限"), "全部");
    assert_eq!(normalize_filter_value("工作性质", "兼职"), "兼职/临时");

    // Case 1: Single-level "不限" missing from menu, currentLabel == "学历" -> clean skip (Ok).
    let skip_page = MockPage::new(
        Platform::Zhaopin,
        "https://www.zhaopin.com/jobs/?pageMode=search",
        Arc::new(|script, arg| {
            if script.contains("data-deliverdesk-filter") && arg.and_then(|a| a.get("name")).is_some() {
                return json!({ "status": "not_found", "currentLabel": "学历" });
            }
            if script.contains("filter-select-box__label") {
                return json!({ "count": 1, "token": "f1", "x": 10.0, "y": 10.0 });
            }
            json!({})
        }),
    );
    adapter
        .select_filter(&skip_page, &cfg, "学历要求", "不限")
        .await
        .unwrap();
    // Clicked trigger twice: open + close cleanly.
    assert_eq!(skip_page.clicks.lock().unwrap().len(), 2);

    // Case 2: Single-level "不限" missing, but currentLabel != "学历" (already filtered!) -> NeedsAttention.
    let fail_page = MockPage::new(
        Platform::Zhaopin,
        "https://www.zhaopin.com/jobs/?pageMode=search",
        Arc::new(|script, arg| {
            if script.contains("data-deliverdesk-filter") && arg.and_then(|a| a.get("name")).is_some() {
                return json!({ "status": "not_found", "currentLabel": "本科" });
            }
            if script.contains("filter-select-box__label") {
                return json!({ "count": 1, "token": "f1", "x": 10.0, "y": 10.0 });
            }
            json!({})
        }),
    );
    let err = adapter
        .select_filter(&fail_page, &cfg, "学历要求", "不限")
        .await
        .unwrap_err();
    assert!(matches!(err, KuraError::NeedsAttention(_)));

    // Only an existing application with an original receipt can open a conversation.
    let mut job = Job::new(
        "zhaopin:CC1J2",
        "Rust",
        "甲",
        "https://www.zhaopin.com/jobdetail/CC1J2.htm",
    );
    job.platform = Platform::Zhaopin;
    let original = page.url().await.unwrap();
    assert!(matches!(
        adapter.read_conversation(&page, &job, &cfg).await,
        Err(KuraError::ConversationChanged(note)) if note.contains("缺少原投递招呼记录")
    ));
    assert!(matches!(
        adapter.send_custom(&page, &job, "hi", &cfg).await,
        Err(KuraError::ConversationChanged(note)) if note.contains("未绑定原职位")
    ));
    assert_eq!(page.url().await.unwrap(), original);
    assert!(page.clicks.lock().unwrap().is_empty());
    assert!(page.inserts.lock().unwrap().is_empty());
    assert!(matches!(
        adapter.inbox_scan(&page, &cfg, 10).await,
        Err(KuraError::NeedsAttention(_))
    ));
}

struct TestGreetingStore(Mutex<GreetingSettingsState>);
impl GreetingStore for TestGreetingStore {
    fn load(&self) -> GreetingSettingsState {
        self.0.lock().unwrap().clone()
    }
    fn save(&self, state: &GreetingSettingsState) {
        *self.0.lock().unwrap() = state.clone();
    }
}

#[tokio::test]
async fn zhaopin_greetings_utf16_settle_and_restore() {
    // UTF-16 limit checks emoji surrogate pairs (2 code units each).
    let exact_500 = "😀".repeat(250);
    assert_eq!(utf16_len(&exact_500), 500);
    assert!(validate_greeting(&exact_500).is_ok());
    let over_500 = format!("{}a", "😀".repeat(250));
    assert_eq!(utf16_len(&over_500), 501);
    assert!(validate_greeting(&over_500).is_err());

    // <= 1.0px sub-pixel settle tolerance.
    assert!(box_settled(&[10.0, 20.0, 100.0, 40.0], &[11.0, 19.0, 100.5, 39.5]));
    assert!(!box_settled(&[10.0, 20.0, 100.0, 40.0], &[11.1, 20.0, 100.0, 40.0]));

    // Restore preserves user-chosen default when it differs from managed row.
    let store = Arc::new(TestGreetingStore(Mutex::new(GreetingSettingsState {
        restore: Some(SavedGreetingRef {
            id: "greeting-item-orig".into(),
            text: "原始默认招呼".into(),
            category: "常用".into(),
        }),
        managed: Some(kura_adapters_a::zhaopin_greetings::ManagedGreeting {
            id: "greeting-item-app".into(),
            text: "应用招呼".into(),
        }),
        pending: None,
    })));
    let greetings = ZhaopinGreetings::new(None, store.clone());
    let page = MockPage::new(
        Platform::Zhaopin,
        "https://i.zhaopin.com/im/greeting/setting",
        Arc::new(|script, _| {
            if script.contains("actionGuard") {
                return json!(true);
            }
            if script.contains("elementFromPoint") {
                return json!({ "box": [10.0, 10.0, 80.0, 30.0], "ready": true, "blocker": "", "x": 50.0, "y": 25.0 });
            }
            if script.contains("greeting-left-nav__item") && script.contains("some(") {
                return json!(true);
            }
            if script.contains("greeting-panel__tab--active") && script.contains("getClientRects") {
                return json!(true);
            }
            if script.contains("greeting-panel__tab--active") {
                return json!("常用");
            }
            if script.contains("greeting-list__content") {
                // User switched default to a third row -> must NOT overwrite it!
                return json!([
                    { "id": "greeting-item-user", "text": "用户新选", "selected": true, "editable": true }
                ]);
            }
            json!(true)
        }),
    );
    let note = greetings.restore_on_page(&page, 5).await.unwrap();
    assert!(note.contains("保留当前网站设置"));
    assert!(store.load().restore.is_none());
}

// ─────────────────────────── LIEPIN TESTS ───────────────────────────

#[test]
fn liepin_ckid_search_validation_and_site_opening() {
    let ck_id = "abcdefghijklmnopqrstuvwxyz012345"; // 32 ASCII chars
    let req_raw = json!({
        "data": {
            "passThroughForm": { "ckId": ck_id },
            "mainSearchPcConditionForm": {
                "key": "Rust",
                "dq": "010",
                "salaryCode": "15$30",
                "currentPage": 0,
                "pageSize": 40
            }
        }
    })
    .to_string();
    let req = parse_search_request(&req_raw).unwrap();
    assert_eq!(req.query.get("salaryLow").map(String::as_str), Some("15"));
    assert_eq!(req.query.get("salaryHigh").map(String::as_str), Some("30"));

    // URL projection drops tracking fields like ckId/skId.
    let url_q = canonical_query_url(
        "https://www.liepin.com/zhaopin/?key=Rust&dq=010&salaryLow=15&salaryHigh=30&ckId=abc&currentPage=0&pageSize=40",
    )
    .unwrap();
    assert_eq!(url_q, req.query);
    assert_eq!(query_hash(&url_q).len(), 64);

    // Omitted jobCardList empty envelope accepted ONLY with exact jobSubscribeInfo & zero pagination.
    let empty_ok = json!({
        "flag": 1,
        "data": {
            "passThroughData": { "ckId": ck_id },
            "pagination": { "currentPage": 0, "pageSize": 40, "totalPage": 0, "totalCounts": 0, "hasNext": false },
            "data": {
                "jobSubscribeInfo": {
                    "keyword": "Rust",
                    "qrUrl": "https://example.com/q",
                    "dqCode": "010",
                    "dqName": "北京",
                    "id": "sub1"
                }
            }
        }
    });
    let rcp = parse_search_response(&empty_ok, &req).unwrap();
    assert!(rcp.empty && rcp.count == 0);

    // Mismatched ckId rejected.
    let mut bad = empty_ok.clone();
    bad["data"]["passThroughData"]["ckId"] = json!("00000000000000000000000000000000");
    assert!(parse_search_response(&bad, &req).is_none());

    // Capture state validator rejects pending+receipt combo.
    assert!(validate_capture_state(&json!({
        "version": 1, "doc": 1, "epoch": 1, "seq": 1, "reqs": 1, "latestRequest": 1,
        "pending": true,
        "receipt": { "seq": 1, "request": 1, "count": 0, "empty": true, "jobs": [], "query": {} }
    }))
    .is_none());

    // City boundary & site opening checks.
    assert!(city_matches("北京-海淀区", "北京"));
    assert!(city_matches("北京·朝阳", "北京"));
    assert!(!city_matches("北京市郊", "北京"));
    assert_eq!(liepin_identity("2", "789012").unwrap(), "liepin:2:789012");
    assert!(liepin_identity("6", "789012").is_err());

    let opened = Local.with_ymd_and_hms(2026, 12, 25, 10, 0, 0).unwrap();
    let now = Local.with_ymd_and_hms(2026, 12, 25, 10, 5, 0).unwrap();
    assert!(is_site_opening("Rust工程师", "请问Rust工程师岗位还在招人吗？", "", opened, now));
    assert!(is_site_opening("Rust工程师", "自定义开场", "10:02", opened, now));
    assert!(!is_site_opening("Rust工程师", "自定义开场", "09:50", opened, now));
}

#[tokio::test]
async fn liepin_chat_client_allowlist_and_three_transports() {
    // Route allowlist check.
    assert_eq!(allowed_route(IM_USER_INFO_URL), Some(("POST", false)));
    assert_eq!(
        allowed_route(&format!("{API_C}com.liepin.im.c.chat.send-common-msg")),
        Some(("POST", true))
    );
    assert!(allowed_route("https://evil.example.com/api").is_none());

    // LiepinChatClient single-attempt duplicate protection.
    let transport = Arc::new(MockLiepinTransport::new(vec![
        Ok(json!({ "flag": 1, "data": { "imId": "100", "userId": "200", "imClientId": "cli1" } })),
        Ok(json!({ "flag": 1, "data": { "msgId": "9001" } })),
    ]));
    let client = LiepinChatClient::new(transport.clone());
    let id = client.initialize().await.unwrap();
    assert_eq!(id.im_id, "100");
    let peer = Peer::new("300", "400", "7").unwrap();
    let prep = client.prepare_text(&peer, "你好").unwrap();
    let first = client.send_text(&prep).await.unwrap();
    assert_eq!(first.status, ApiSendStatus::Success);
    assert!(matches!(
        client.send_text(&prep).await,
        Err(ChatClientError::DuplicateSend(_))
    ));

    // history_messages validates oppositeImId & rejects LP_WEBIM_ optimistic IDs.
    let mut row = Map::new();
    row.insert("oppositeImId".into(), json!("300"));
    row.insert("direction".into(), json!("1"));
    row.insert("msgId".into(), json!("5001"));
    row.insert(
        "payload".into(),
        json!(json!({
            "ext": { "extType": 1, "extBody": { "bizData": { "quote": {} } } },
            "bodies": [{ "type": "txt", "msg": "请问方便吗" }]
        })
        .to_string()),
    );
    let parsed = history_messages(&[row.clone()], "300").unwrap();
    assert_eq!(parsed.len(), 1);
    assert!(parsed[0].supported && parsed[0].role == "user");
    assert!(same_visible_turn(&parsed, &parsed));
    let mut bad_row = row.clone();
    bad_row.insert("msgId".into(), json!("LP_WEBIM_123"));
    assert!(history_messages(&[bad_row], "300").is_err());

    // API transport send_custom verifies server msgId in subsequent history read.
    let mut msg_row_in = row.clone();
    msg_row_in.insert("msgId".into(), json!("5001"));
    let mut msg_row_out = Map::new();
    msg_row_out.insert("oppositeImId".into(), json!("300"));
    msg_row_out.insert("direction".into(), json!("0"));
    msg_row_out.insert("msgId".into(), json!("9002"));
    msg_row_out.insert(
        "payload".into(),
        json!(json!({
            "ext": { "extType": 1, "extBody": { "bizData": { "quote": {} } } },
            "bodies": [{ "type": "txt", "msg": "方便交流" }]
        })
        .to_string()),
    );

    let api_mock = Arc::new(MockLiepinTransport::new(vec![
        Ok(json!({ "flag": 1, "data": { "imId": "100", "userId": "200", "imClientId": "cli1" } })),
        Ok(json!({ "flag": 1, "data": { "jobKind": "2", "jobId": "777", "jobTitle": "Rust", "jobCompany": "丙公司" } })),
        Ok(json!({ "flag": 1, "data": { "list": [msg_row_in] } })),
        Ok(json!({ "flag": 1, "data": { "msgId": "9002" } })),
        Ok(json!({ "flag": 1, "data": { "jobKind": "2", "jobId": "777", "jobTitle": "Rust", "jobCompany": "丙公司" } })),
        Ok(json!({ "flag": 1, "data": { "list": [msg_row_out, msg_row_in] } })),
    ]));
    let api_adapter = LiepinAdapter::with_api_transport(api_mock.clone());
    let mut job = Job::new(
        "liepin:2:777",
        "Rust",
        "丙公司",
        "https://www.liepin.com/job/12345.shtml",
    );
    job.platform = Platform::Liepin;
    job.reply_contact_id = "300".into();
    api_adapter.register_chat_binding(
        "mock-page-1",
        LiepinChatBinding {
            job_id: job.job_id.clone(),
            token: "bind-tok".into(),
            contact_id: "300".into(),
            require_contact: true,
            api_owner: Some("100".into()),
            api_peer: None,
            api_only: false,
        },
    );
    let mut contact = Map::new();
    contact.insert("oppositeImId".into(), json!("300"));
    contact.insert("oppositeUserId".into(), json!("400"));
    contact.insert("oppositeImUserType".into(), json!("7"));
    api_adapter.register_contact("300", contact);

    let dom_page = MockPage::new(
        Platform::Liepin,
        "https://c.liepin.com/",
        Arc::new(|script, _| {
            if script.contains("kura.liepin.chat.api.sendGuard") {
                return json!(true);
            }
            json!({
                "changed": false,
                "messages": [{ "role": "user", "content": "请问方便吗", "supported": true, "id": "5001" }],
                "draft": "",
                "blocked": false,
                "matching": 0,
                "snapshot": "snap1",
                "send": true,
                "limit": 500
            })
        }),
    );

    let mut cfg = Config::default();
    cfg.auto_reply.liepin_transport = LiepinTransport::Api;
    let res = api_adapter
        .send_custom(&dom_page, &job, "方便交流", &cfg)
        .await
        .unwrap();
    assert_eq!(res.status, SendStatus::Sent);
    assert!(res.note.contains("服务器消息 ID"));

    // Verify `verify_approved_job` rejects external links (`pcOuterLink`).
    let ext_page = MockPage::new(
        Platform::Liepin,
        "https://www.liepin.com/job/12345.shtml",
        Arc::new(|_, _| {
            json!({
                "id": "777", "kind": "2", "identityConflict": false,
                "title": "Rust", "company": "丙公司", "description": "JD",
                "external": true
            })
        }),
    );
    cfg.platform = Platform::Liepin;
    assert!(matches!(
        api_adapter.verify_approved_job(&ext_page, &job, &cfg).await,
        Err(KuraError::NeedsAttention(_))
    ));
}
