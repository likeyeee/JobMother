//! Comprehensive unit tests for 51job, 58同城, and 鱼泡直聘 adapters.

use std::collections::{BTreeMap, HashMap, HashSet};

use async_trait::async_trait;
use hmac::{Hmac, Mac};
use kura_types::{
    CaptureEvent, Config, Job, KuraError, MouseButton, PageHandle, Platform, PlatformAdapter,
    Rect, SendStatus, SpotlightMode,
};
use serde_json::{json, Value};
use sha2::Sha256;

use crate::job51::{
    bind_cards, classify_dialog, filter_inbox_conversations as job51_filter_inbox, plain_text,
    resolve_apply_events, search_snapshot, validate_job51_conditions, ApplyEvent, ApplySuccessItem,
    CardState, DialogReaction, Job51Adapter,
};
use crate::job51_areas::{resolve_area as job51_resolve_area, AreaEntry};
use crate::job51_im::{
    im_messages as job51_im_messages, signed_request_at, Job51FromDomain, Job51ImSecrets,
    ENV_API_KEY, ENV_DOMAIN, ENV_KEY, ENV_SECRET_PATH,
};
use crate::job58::{
    delivery_outcome, is_recommendation_separator, same_title,
    search_state as job58_search_state, search_url as job58_search_url, unwrap_jsonp,
    validate_job58_conditions, Job58Adapter, JsonpEvent,
};
use crate::job58_areas::resolve_city;
use crate::job58_im::{
    filter_inbox_candidates, older_history_page, public_records, text_problem as job58_text_problem,
    PublicMessage, PublicRecordsBatch, PublicSessionItem, RecordShape,
};
use crate::yupao::{
    contact_outcome, evaluate_chat_control, extract_signal, filter_inbox_conversations as yupao_filter_inbox,
    is_paid_popup_text, search_state as yupao_search_state, search_url as yupao_search_url,
    stops, validate_yupao_conditions, yupao_occupations, ContactEvent, FreeChatDecision,
    YupaoAdapter, DISPOSAL_PATH,
};
use crate::yupao_areas::{resolve_area as yupao_resolve_area, NATIONWIDE};
use crate::yupao_im::{im_messages as yupao_im_messages, peer_of, text_problem as yupao_text_problem};

struct MockPage {
    platform: Platform,
    url: String,
    eval_value: Value,
}

#[async_trait]
impl PageHandle for MockPage {
    fn id(&self) -> &str {
        "mock-1"
    }
    fn platform(&self) -> Platform {
        self.platform
    }
    async fn url(&self) -> Result<String, KuraError> {
        Ok(self.url.clone())
    }
    async fn title(&self) -> Result<String, KuraError> {
        Ok("mock".into())
    }
    async fn is_closed(&self) -> bool {
        false
    }
    async fn goto(&self, _url: &str) -> Result<(), KuraError> {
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
    async fn evaluate(&self, _script: &str) -> Result<Value, KuraError> {
        Ok(self.eval_value.clone())
    }
    async fn evaluate_with_arg(&self, _script: &str, _arg: Value) -> Result<Value, KuraError> {
        Ok(self.eval_value.clone())
    }
    async fn click(&self, _x: f64, _y: f64, _button: MouseButton) -> Result<(), KuraError> {
        Ok(())
    }
    async fn click_guarded(&self, _tok: &str, _x: f64, _y: f64) -> Result<(), KuraError> {
        Ok(())
    }
    async fn hover(&self, _x: f64, _y: f64) -> Result<(), KuraError> {
        Ok(())
    }
    async fn wheel(&self, _x: f64, _y: f64, _dx: f64, _dy: f64) -> Result<(), KuraError> {
        Ok(())
    }
    async fn insert_text(&self, _text: &str) -> Result<(), KuraError> {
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
        Ok(())
    }
    async fn set_viewport(&self, _rect: Rect) -> Result<(), KuraError> {
        Ok(())
    }
    async fn set_zoom(&self, _factor: f64) -> Result<(), KuraError> {
        Ok(())
    }
    async fn highlight(&self, _m: SpotlightMode, _r: Option<Rect>, _p: Option<(f64, f64)>) -> Result<(), KuraError> {
        Ok(())
    }
    async fn cookies(&self, _urls: &[String]) -> Result<Value, KuraError> {
        Ok(json!([]))
    }
    async fn reset_capture(&self, _channel: &str) -> Result<bool, KuraError> {
        Ok(true)
    }
    async fn read_capture(&self, _channel: &str, _after_seq: u64) -> Result<Vec<CaptureEvent>, KuraError> {
        Ok(Vec::new())
    }
}

// =====================================================================
// 51job Tests
// =====================================================================

#[test]
fn job51_area_province_tie_break_and_validation() {
    let entries = vec![
        AreaEntry {
            code: "240000".into(),
            value: "吉林省".into(),
            code_type: "1".into(),
            parent_province_code: "".into(),
            parent_city_code: "".into(),
            child_cities: 9,
        },
        AreaEntry {
            code: "240200".into(),
            value: "吉林".into(),
            code_type: "2".into(),
            parent_province_code: "240000".into(),
            parent_city_code: "".into(),
            child_cities: 0,
        },
        AreaEntry {
            code: "100000".into(),
            value: "广东".into(),
            code_type: "1".into(),
            parent_province_code: "".into(),
            parent_city_code: "".into(),
            child_cities: 21,
        },
        AreaEntry {
            code: "100200".into(),
            value: "深圳".into(),
            code_type: "2".into(),
            parent_province_code: "100000".into(),
            parent_city_code: "".into(),
            child_cities: 0,
        },
        // Same-named area in another province should be filtered out by province tie-break.
        AreaEntry {
            code: "990200".into(),
            value: "深圳".into(),
            code_type: "2".into(),
            parent_province_code: "990000".into(),
            parent_city_code: "".into(),
            child_cities: 0,
        },
        // Invalid code
        AreaEntry {
            code: "000000".into(),
            value: "测试市".into(),
            code_type: "2".into(),
            parent_province_code: "".into(),
            parent_city_code: "".into(),
            child_cities: 0,
        },
    ];
    assert_eq!(job51_resolve_area(&entries, "吉林").unwrap(), ("240200".into(), "吉林".into()));
    assert_eq!(job51_resolve_area(&entries, "深圳").unwrap(), ("100200".into(), "深圳".into()));
    assert!(job51_resolve_area(&entries, "全国").is_err());
    assert!(job51_resolve_area(&entries, "测试市").is_err());
}

#[test]
fn job51_html_unescape_and_card_binding() {
    assert_eq!(
        plain_text("Rust &amp; Go&#xb;福利&nbsp;双休&mdash;高薪"),
        "Rust & Go\n福利 双休—高薪"
    );

    let payload = json!({
        "status": "1",
        "resultbody": {
            "job": {
                "totalCount": 1,
                "items": [{
                    "jobId": 123456,
                    "jobHref": "https://jobs.51job.com/shenzhen/123456.html?track=secret",
                    "jobName": "Rust工程师",
                    "fullCompanyName": "示例科技有限公司",
                    "companyName": "示例科技",
                    "provideSalaryString": "2-3万",
                    "jobAreaString": "深圳·南山",
                    "jobDescribe": "要求&nbsp;Rust&amp;Tokio&#11;双休",
                    "hrUid": "998877",
                    "ctmId": 445566,
                    "isAllowChat": true,
                    "allowChatOnline": true
                }]
            }
        }
    });
    let snap = search_snapshot(
        "https://we.51job.com/api/job/search-pc?keyword=Rust&jobArea=040000&pageNum=1&accountId=drop",
        &payload,
        1,
    )
    .expect("valid snapshot");
    assert_eq!(snap.items[0].job_href, "https://jobs.51job.com/shenzhen/123456.html");
    assert_eq!(snap.items[0].job_describe, "要求 Rust&Tokio\n双休");
    assert!(!snap.params.contains_key("accountId"));

    let mut cards = vec![CardState {
        token: "tok-1".into(),
        job_id: "123456".into(),
        identity_error: String::new(),
        sensor_title: "Rust工程师".into(),
        page_num: "1".into(),
        title: "Rust工程师".into(),
        company: "示例科技有限公司".into(),
        salary: "2-3万".into(),
        location: "深圳".into(),
        tags: vec![],
        apply: "投递".into(),
        apply_count: 1,
        apply_disabled: false,
        signature: "sig".into(),
        item: None,
    }];
    bind_cards(&mut cards, Some(&snap));
    assert!(cards[0].item.is_some());

    // Mismatched company fails closed.
    cards[0].company = "冒名公司".into();
    bind_cards(&mut cards, Some(&snap));
    assert!(cards[0].item.is_none());
    assert!(cards[0].identity_error.contains("公司"));

    // Duplicate jobId fails closed.
    cards[0].company = "示例科技".into();
    let dup = cards[0].clone();
    cards.push(dup);
    bind_cards(&mut cards, Some(&snap));
    assert!(cards[0].item.is_none());
    assert!(cards[1].item.is_none());
}

#[test]
fn job51_validators_dialogs_apply_and_inbox() {
    let mut filters = HashMap::new();
    filters.insert("职位类型".into(), "后端开发 > 系统开发 > Rust".into());
    filters.insert("薪资待遇".into(), "2-3万".into());
    assert!(validate_job51_conditions("深圳", "platform", &filters).is_ok());
    assert!(validate_job51_conditions("全国", "platform", &filters).is_err());
    assert!(validate_job51_conditions("深圳", "custom", &filters).is_err());

    filters.insert("职位类型".into(), "A > B > C > D".into());
    assert!(validate_job51_conditions("深圳", "platform", &filters).is_err());

    assert_eq!(classify_dialog("attachment", "同步发送的附件简历"), DialogReaction::CloseAttachmentWithoutSending);
    assert_eq!(classify_dialog("resume", "请选择需要投递的简历"), DialogReaction::ConfirmDefaultResume);
    assert_eq!(classify_dialog("success", "投递成功"), DialogReaction::CloseSuccessPopup);

    let events = vec![ApplyEvent {
        seq: 5,
        job_ids: vec!["123456".into()],
        ok: true,
        status: "1".into(),
        message: "ok".into(),
        success: vec![ApplySuccessItem {
            job_id: "123456".into(),
            job_name: "Rust".into(),
            company_name: "示例科技".into(),
        }],
        failed: vec![],
    }];
    assert_eq!(resolve_apply_events(&events, "123456", 4).unwrap().0, "sent");
    assert!(resolve_apply_events(&events, "123456", 5).is_none());

    // Inbox drops custom type "8" status notice so it never triggers a reply.
    let turns = job51_im_messages(&[
        json!({"id": "1", "kind": "text", "mine": false, "text": "您好"}),
        json!({"id": "2", "kind": "custom", "mine": false, "data": r#"{"type":8}"#}),
        json!({"id": "3", "kind": "custom", "mine": true, "data": r#"{"type":"8"}"#}),
    ]);
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].content, "您好");

    let convs = vec![
        json!({
            "peer": "hr_1",
            "nick": "张HR",
            "messages": [
                {"id": "10", "kind": "text", "mine": false, "text": "方便面试吗"},
                {"id": "11", "kind": "custom", "mine": false, "data": r#"{"type":8}"#}
            ]
        }),
        json!({
            "peer": "hr_2",
            "nick": "李HR",
            "messages": [
                {"id": "12", "kind": "text", "mine": true, "text": "已投递"},
                {"id": "13", "kind": "custom", "mine": false, "data": r#"{"type":"8"}"#}
            ]
        }),
    ];
    let mut known = HashMap::new();
    known.insert("hr_1".into(), "job51:123".into());
    known.insert("hr_2".into(), "job51:456".into());
    let items = job51_filter_inbox(&convs, &known, &HashSet::new());
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].token, "hr_1");
}

#[tokio::test]
async fn job51_hmac_and_graceful_missing_im_secrets() {
    let secrets = Job51ImSecrets {
        domain: "https://example.invalid".into(),
        key: "unit-test-hmac-key".into(),
        api_key: "unit-test-api-key".into(),
        from_domain: Some(Job51FromDomain::Single("test_domain".into())),
    };
    let req = signed_request_at(
        &secrets,
        "POST",
        "imchat/open/common/msg/send",
        &json!({"jobId": "123"}),
        1_700_000_000,
    );
    let expected_base = r#"/imchat/open/common/msg/send?api_key=unit-test-api-key&timestamp=1700000000{"jobId":"123"}"#;
    let mut mac = Hmac::<Sha256>::new_from_slice(b"unit-test-hmac-key").unwrap();
    mac.update(expected_base.as_bytes());
    let expected_sig = hex::encode(mac.finalize().into_bytes());
    assert_eq!(req.sign, expected_sig);

    // Ensure missing secrets cleanly disable IM greeting without failing resume apply.
    std::env::remove_var(ENV_SECRET_PATH);
    std::env::remove_var(ENV_DOMAIN);
    std::env::remove_var(ENV_KEY);
    std::env::remove_var(ENV_API_KEY);
    let adapter = Job51Adapter::new(None).with_im_secrets(None);
    assert!(adapter.is_list_bound());
    assert_eq!(adapter.platform(), Platform::Job51);
    assert!(!adapter.has_im_secrets());
    let mut job = Job::new("job51:123456", "Rust工程师", "示例科技", "https://jobs.51job.com/shenzhen/123456.html");
    job.extra.insert("isAllowChat".into(), Value::Bool(true));
    job.extra.insert("hrUid".into(), Value::String("9988".into()));
    let res = adapter.try_im_greeting(&job, Some("你好"), &Config::default()).await;
    assert_eq!(res.status, SendStatus::NotSent);
    assert!(res.note.contains("缺少前程无忧 IM 本地配置"));
}

// =====================================================================
// 58同城 Tests
// =====================================================================

#[test]
fn job58_city_url_injection_and_separator() {
    assert_eq!(resolve_city("北京").unwrap(), ("bj", "1"));
    assert_eq!(resolve_city("深圳市").unwrap(), ("sz", "4"));
    assert!(resolve_city("全国").is_err());

    let non_final = "https://bj.58.com/job/?key=Rust";
    assert!(!job58_search_state(non_final).unwrap().final_page);
    assert!(job58_search_url(non_final, "", &BTreeMap::new(), "").is_err());

    let final_url = "https://bj.58.com/job/?key=Rust&final=1&search_uuid=abc&classpolicy=displocalid_1,foo";
    let st = job58_search_state(final_url).unwrap();
    assert!(st.final_page);
    assert_eq!(st.city, "bj");
    assert_eq!(st.displocal, "1");

    let mut filters = BTreeMap::new();
    filters.insert("5354".into(), "5000_7999".into());
    filters.insert("5356".into(), "5".into());
    let injected = job58_search_url(final_url, "chaoyang", &filters, "20261201_20261225").unwrap();
    assert!(injected.starts_with("https://bj.58.com/chaoyang/job/pve_5354_5000_7999_pve_5356_5/"));
    assert!(injected.contains("postdate=20261201_20261225"));

    assert!(is_recommendation_separator(false, "暂无相关职位，为您提供以下职位"));
    assert!(!is_recommendation_separator(true, "为您推荐工程师"));
}

#[test]
fn job58_same_title_jsonp_and_phone_guard() {
    assert!(same_title("Rust系统工程师", "房补：Rust系统工程师能月入20k"));
    assert!(same_title("后端开发工程师（分布式）", "『望京』后端开发工程师…"));
    assert!(!same_title("Java工程师", "Python工程师"));

    // JSONP unwrapping
    let wrapped = r#"/**/jQuery12345({"code":12000011,"msg":"申请成功"});"#;
    let obj = unwrap_jsonp(wrapped).unwrap();
    assert_eq!(obj["code"], 12000011);

    // JSONP check/process resolution
    let no_resume = vec![JsonpEvent {
        seq: 1, kind: "check".into(), info_id: "1234567".into(), state: "done".into(),
        code: Some(12000002), msg: "".into(), guide: false, tips: "".into(), chat: None,
    }];
    let o = delivery_outcome(&no_resume, "1234567", false, false, false).unwrap();
    assert_eq!(o.status, "no_resume");
    assert!(o.stop);

    let sent = vec![JsonpEvent {
        seq: 2, kind: "process".into(), info_id: "1234567".into(), state: "done".into(),
        code: Some(12000011), msg: "成功".into(), guide: false, tips: "".into(), chat: None,
    }];
    assert_eq!(delivery_outcome(&sent, "1234567", false, false, false).unwrap().status, "sent");

    let merge_sent = vec![JsonpEvent {
        seq: 3, kind: "process".into(), info_id: "1234567".into(), state: "done".into(),
        code: Some(13000060), msg: "合并".into(), guide: false, tips: "".into(), chat: None,
    }];
    assert_eq!(delivery_outcome(&merge_sent, "1234567", false, false, false).unwrap().status, "sent");

    let sms_stop = vec![JsonpEvent {
        seq: 4, kind: "process".into(), info_id: "1234567".into(), state: "done".into(),
        code: Some(12000005), msg: "".into(), guide: false, tips: "".into(), chat: None,
    }];
    let s = delivery_outcome(&sms_stop, "1234567", false, false, false).unwrap();
    assert_eq!(s.status, "unknown");
    assert!(s.stop);

    let limit_stop = vec![JsonpEvent {
        seq: 5, kind: "process".into(), info_id: "1234567".into(), state: "done".into(),
        code: Some(12000009), msg: "".into(), guide: false, tips: "".into(), chat: None,
    }];
    let l = delivery_outcome(&limit_stop, "1234567", false, false, false).unwrap();
    assert_eq!(l.status, "not_sent");
    assert!(l.stop);

    // Phone number & 500-char guards
    assert_eq!(job58_text_problem(""), "正文为空");
    assert!(job58_text_problem(&"a".repeat(501)).contains("500"));
    assert!(job58_text_problem("联系我 13812345678").contains("手机号"));
    assert!(job58_text_problem("微信/电话139-8765-4321").contains("手机号"));
    assert!(job58_text_problem("电话 137 1111 2222 谢谢").contains("手机号"));
    assert_eq!(job58_text_problem("您好，期待交流（编号123456789012）"), "");

    assert!(validate_job58_conditions("北京", "custom", "13812345678", true, &HashMap::new()).is_err());
    assert!(validate_job58_conditions("北京", "custom", "你好", false, &HashMap::new()).is_err());
    assert!(validate_job58_conditions("北京", "custom", "你好", true, &HashMap::new()).is_ok());

    // Inbox drops 智能客服
    let items = vec![
        PublicSessionItem {
            peer: "ZP_abc12345".into(),
            name: "帮帮智能客服".into(),
            infoid: "1234567".into(),
            last: PublicMessage {
                id: "100".into(), time: Some(10), mine: false, peer: "".into(),
                name: "".into(), infoid: "1234567".into(), kind: "text".into(), text: "欢迎".into(), long: false,
            },
        },
        PublicSessionItem {
            peer: "ZP_xyz67890".into(),
            name: "王女士".into(),
            infoid: "1234567".into(),
            last: PublicMessage {
                id: "101".into(), time: Some(20), mine: false, peer: "".into(),
                name: "".into(), infoid: "1234567".into(), kind: "text".into(), text: "何时入职".into(), long: false,
            },
        },
    ];
    let kept = filter_inbox_candidates(&items, &BTreeMap::new());
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].1, "王女士");

    // older_history_page check
    let mk_batch = |id: &str, more: bool| PublicRecordsBatch {
        seq: 1, req: 1, error: Some(0), more, peer: "ZP_xyz67890".into(),
        name: "王女士".into(), infoid: "1234567".into(), dropped: 0,
        shape: RecordShape { raw_count: 1, truncated: false, peer_count: 1, job_count: 1 },
        messages: vec![PublicMessage {
            id: id.into(), time: Some(10), mine: false, peer: "".into(),
            name: "".into(), infoid: "1234567".into(), kind: "text".into(), text: "hi".into(), long: false,
        }],
    };
    assert!(older_history_page(&mk_batch("200", true), &mk_batch("100", false)));
    assert!(!older_history_page(&mk_batch("200", false), &mk_batch("100", false)));
    assert!(!older_history_page(&mk_batch("100", true), &mk_batch("200", false)));
    let _ = public_records(&json!({"error_code": 0, "data": {"msg_list": []}}));
    let adp = Job58Adapter::new();
    assert_eq!(adp.platform(), Platform::Job58);
    assert!(!adp.is_list_bound());
}

// =====================================================================
// 鱼泡直聘 (Yupao) Tests
// =====================================================================

#[test]
fn yupao_areas_urls_and_risk_codes() {
    assert_eq!(yupao_resolve_area("全国", "").unwrap(), (NATIONWIDE.into(), "全国".into()));
    assert!(yupao_resolve_area("全国", "朝阳区").is_err());
    assert_eq!(yupao_resolve_area("北京", "朝阳").unwrap(), ("503".into(), "北京·朝阳区".into()));
    assert_eq!(yupao_resolve_area("上海", "浦东新区").unwrap(), ("2707".into(), "上海·浦东新区".into()));
    assert_eq!(yupao_occupations("c824, 825，824").unwrap(), vec!["824".to_string(), "825".to_string()]);
    assert!(yupao_occupations("0").is_err());

    let url = yupao_search_url("503", "电工", &["824".into()], "5000_10000", "3005");
    let st = yupao_search_state(&url).unwrap();
    assert_eq!(st.area, "503");
    assert_eq!(st.occ, vec!["824"]);
    assert_eq!(st.settlement, "3005");
    assert_eq!(st.salary, "5000_10000");
    assert_eq!(st.keyword, "电工");

    // Global risk/login/limit/dialog immediate halts
    for code in [10_010_029, 10_301, 401, 601, 10_160_001, 429, 1_610_002, 701, 430] {
        assert!(stops(Some(code), ""), "code {code} must halt");
    }
    for dlg in ["need_gee_slider", "need_gee_slider_Web", "app_qr_verify", "disposal", "Face_authentication", "zhanghaoyichang"] {
        assert!(stops(Some(0), dlg), "dialog {dlg} must halt");
    }
    let disp = extract_signal(DISPOSAL_PATH, &json!({"code": 0, "data": {"result": true}})).unwrap();
    assert!(disp.stop);
    assert_eq!(disp.dialog, "disposal");
}

#[test]
fn yupao_free_chat_only_phone_guard_and_inbox() {
    assert_eq!(evaluate_chat_control(1, "免费聊", true, false, ""), FreeChatDecision::AllowFreeChat);
    assert_eq!(evaluate_chat_control(1, "继续聊", true, false, ""), FreeChatDecision::AlreadyContacted);
    // STRICTLY refuse 聊一聊 and any paid/unknown control!
    match evaluate_chat_control(1, "聊一聊", true, false, "") {
        FreeChatDecision::RefusePaidOrUnknown(msg) => assert!(msg.contains("聊一聊")),
        other => panic!("expected refuse for 聊一聊, got {other:?}"),
    }
    match evaluate_chat_control(1, "免费聊", true, true, "") {
        FreeChatDecision::LayoutError(_) => {}
        other => panic!("expected modal refusal, got {other:?}"),
    }
    assert!(is_paid_popup_text("本次联系将消耗 5 积分"));
    assert!(is_paid_popup_text("扣除 1 次求职会员权益"));
    assert!(!is_paid_popup_text("免费聊已建立会话"));

    // Paid dialog in contact_outcome stops immediately with not_sent.
    let paid_ev = vec![ContactEvent {
        seq: 1, kind: "precheck".into(), job_id: "99".into(), post_type: Some(0),
        code: Some(0), dialog: "qzqykc".into(), message: "".into(),
        call_tel: false, conversation_id: String::new(), count: None,
    }];
    let paid_out = contact_outcome(&paid_ev, "99", false, false).unwrap();
    assert_eq!(paid_out.status, "not_sent");
    assert!(paid_out.stop);

    // Free chat success needs call + init
    let ok_ev = vec![
        ContactEvent {
            seq: 1, kind: "call".into(), job_id: "99".into(), post_type: Some(0),
            code: Some(0), dialog: String::new(), message: String::new(),
            call_tel: true, conversation_id: String::new(), count: None,
        },
        ContactEvent {
            seq: 2, kind: "init".into(), job_id: "99".into(), post_type: Some(0),
            code: Some(0), dialog: String::new(), message: String::new(),
            call_tel: false, conversation_id: "11_1_22_2".into(), count: None,
        },
    ];
    let ok_out = contact_outcome(&ok_ev, "99", false, false).unwrap();
    assert_eq!(ok_out.status, "sent");
    assert_eq!(ok_out.conversation, "11_1_22_2");
    assert_eq!(peer_of("11_1_22_2"), "11_1");

    // A pre-existing conversation cannot prove an optional attachment.
    assert!(contact_outcome(&ok_ev, "99", true, false).is_none());
    assert_eq!(
        contact_outcome(&ok_ev, "99", true, true).unwrap().status,
        "unknown"
    );
    assert!(contact_outcome(&ok_ev, "100", false, false).is_none());

    // 300-char & phone guards
    assert!(yupao_text_problem(&"a".repeat(301), None).contains("300"));
    assert!(yupao_text_problem("我电话13800138000", None).contains("手机号"));
    assert_eq!(yupao_text_problem("您好，我方便去面试", None), "");
    assert!(validate_yupao_conditions("全国", "custom", "13800138000", &HashMap::new()).is_err());

    // Inbox drops transmitType == 2 & TIPS {"390.1", "932.0"}
    let turns = yupao_im_messages(&[
        json!({"id": "1", "kind": "text", "mine": false, "text": "明天能来吗"}),
        json!({"id": "2", "kind": "custom", "mine": false, "data": r#"{"type":"10","transmitType":2}"#}),
        json!({"id": "3", "kind": "custom", "mine": false, "data": r#"{"type":"390.1"}"#}),
        json!({"id": "4", "kind": "custom", "mine": false, "data": r#"{"type":"932.0"}"#}),
    ]);
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].content, "明天能来吗");

    let convs = vec![json!({
        "peer": "11_1",
        "nick": "陈老板",
        "messages": [
            {"id": "1", "kind": "custom", "mine": false, "data": r#"{"type":"1","content":"{\"job_id\":\"888\"}"}"#},
            {"id": "2", "kind": "text", "mine": false, "text": "方便沟通吗"},
            {"id": "3", "kind": "custom", "mine": false, "data": r#"{"type":"932.0"}"#}
        ]
    })];
    let mut delivered = HashSet::new();
    delivered.insert("yupao:888".into());
    let inbox = yupao_filter_inbox(&convs, &HashMap::new(), &delivered);
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].job_id, "yupao:888");

    let adapter = YupaoAdapter::new(None);
    assert_eq!(adapter.platform(), Platform::Yupao);
    assert!(adapter.is_list_bound());
}

#[tokio::test]
async fn mock_page_preflight_guards_work() {
    // 51job preflight rejects non-platform mode cleanly
    let j51 = Job51Adapter::new(None);
    let p51 = MockPage {
        platform: Platform::Job51,
        url: "https://we.51job.com/pc/search".into(),
        eval_value: json!({"challenge": false, "text": "", "dialogs": [], "toasts": []}),
    };
    let mut cfg = Config::default();
    cfg.message.mode = kura_types::MessageMode::Custom;
    let job51 = Job::new("job51:1", "Rust", "Co", "https://jobs.51job.com/sz/1.html");
    assert!(j51.preflight(&p51, &job51, &cfg).await.is_err());

    // Yupao preflight strictly refuses 聊一聊 on mock card
    let yp = YupaoAdapter::new(None);
    let pyp = MockPage {
        platform: Platform::Yupao,
        url: "https://www.yupao.com/topic/a503c0/?keywords=Rust".into(),
        eval_value: json!({"count": 1, "text": "聊一聊", "titled": true, "modal": false, "reason": ""}),
    };
    let jobyp = Job::new("yupao:1", "Rust", "Co", "https://www.yupao.com/zhaogong/1.html");
    let err = yp.preflight(&pyp, &jobyp, &Config::default()).await.unwrap_err();
    assert!(err.to_string().contains("聊一聊"));
}
