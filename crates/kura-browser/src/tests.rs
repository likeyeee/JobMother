//! Comprehensive unit tests for `kura-browser` pure logic, anti-bot metadata,
//! zoom fitting, guarded input, spotlight SVG overlay, Tencent IM normalization,
//! and all 6 platform CDP `Network.*` passive capture state machines.

use serde_json::json;

use crate::anti_bot::{
    chrome_brands, chrome_override, chrome_user_agent, NativeHints, ACCEPT_LANGUAGE,
    CHROME_ENVIRONMENT_JS,
};
use crate::captures::*;
use crate::guard::{
    allowed_url, click_settle_js, fit_to_width_zoom, login_state_js, platform_id_for_url,
    still_targeted_js, FitMeasurement, FitState, CLICK_POINT, DOM_QUERY,
};
use crate::guarded_input::{
    dispatch_guarded_key, dispatch_guarded_text, field_state_js, normalize_field_text,
    split_ime_chunks, GuardedKey, MAX_CHUNK,
};
use crate::human_input::{ease_in_out, initial_pointer_with, mouse_path_with, Point};
use crate::spotlight::{
    spotlight_call_js, PrewarmSpotlightController, SpotlightAnimation, SpotlightController,
    SpotlightEvent, SpotlightRect, OVERLAY_HTML,
};
use crate::tim_reader::{
    filter_job51_peers, filter_yupao_conversations, filter_yupao_peers, normalize_conversation,
    normalize_message, TimCredentials,
};

#[test]
fn mouse_path_short_distance_returns_single_step() {
    let steps = mouse_path_with(Point::new(10.0, 10.0), Point::new(11.5, 11.0), || 0.5);
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].x, 11.5);
    assert_eq!(steps[0].y, 11.0);
    assert_eq!(steps[0].wait_ms, 0.0);
}

#[test]
fn mouse_path_respects_steps_duration_ease_and_single_sided_bow() {
    assert_eq!(ease_in_out(0.0), 0.0);
    assert_eq!(ease_in_out(0.5), 0.5);
    assert_eq!(ease_in_out(1.0), 1.0);

    // Deterministic RNG returning 0.9 -> strong positive bow + duration * (0.85 + 0.3 * 0.9)
    let from = Point::new(100.0, 200.0);
    let to = Point::new(500.0, 200.0); // distance = 400
    let steps = mouse_path_with(from, to, || 0.9);
    // round(400 / 22) = 18, clamped in 6..=28
    assert_eq!(steps.len(), 18);
    let last = steps.last().unwrap();
    assert_eq!((last.x, last.y), (to.x, to.y));

    let total_ms: f64 = steps.iter().map(|s| s.wait_ms).sum();
    let expected_base = (140.0 + 400.0 * 0.55_f64).clamp(160.0, 650.0);
    assert!(
        total_ms >= expected_base * 0.85 - 0.1 && total_ms <= expected_base * 1.15 + 0.1,
        "unexpected duration {total_ms} for base {expected_base}"
    );
    // Single-sided wrist bow: all intermediate points bow to the same side (y >= 200)
    for step in &steps[..steps.len() - 1] {
        assert!(step.y >= 200.0, "expected single-sided positive bow, got y={}", step.y);
        assert!(step.y - 200.0 <= 120.0, "bow exceeded 120px cap: {}", step.y - 200.0);
    }

    // Clamp minimum 6 steps and maximum 28 steps
    let near = mouse_path_with(Point::new(0.0, 0.0), Point::new(20.0, 0.0), || 0.5);
    assert_eq!(near.len(), 6);
    let far = mouse_path_with(Point::new(0.0, 0.0), Point::new(2000.0, 0.0), || 0.5);
    assert_eq!(far.len(), 28);
    let far_ms: f64 = far.iter().map(|s| s.wait_ms).sum();
    assert!((650.0 * 0.85 - 0.1..=650.0 * 1.15 + 0.1).contains(&far_ms));

    let init = initial_pointer_with(Point::new(200.0, 300.0), 800.0, 600.0, 0.8, || 0.5);
    assert!(init.x >= 4.0 && init.x <= 800.0 / 0.8 - 4.0);
    assert!(init.y >= 4.0 && init.y <= 600.0 / 0.8 - 4.0);
}

#[test]
fn guarded_input_chunking_normalization_and_recheck() {
    assert_eq!(normalize_field_text("  你好\u{200b}\t 世界 \u{feff}\n "), "你好 世界");
    let long = "a".repeat(70);
    let chunks = split_ime_chunks(&long);
    assert_eq!(chunks.len(), 3);
    assert_eq!(chunks[0].encode_utf16().count(), MAX_CHUNK);
    assert_eq!(chunks[1].encode_utf16().count(), MAX_CHUNK);
    assert_eq!(chunks[2].encode_utf16().count(), 6);

    // Surrogate-pair safe emoji chunking (each emoji = 2 UTF-16 units)
    let emojis = "😀".repeat(20); // 40 UTF-16 units
    let e_chunks = split_ime_chunks(&emojis);
    assert_eq!(e_chunks.len(), 2);
    assert_eq!(e_chunks[0].encode_utf16().count(), 32);
    assert_eq!(e_chunks[1].encode_utf16().count(), 8);

    let js = field_state_js("tok-1", "hi");
    assert!(js.contains("Symbol.for('deliverdesk.inputTarget')"));
    assert!(js.contains("Symbol.for('deliverdesk.actionGuard')"));
    assert!(js.contains("Symbol.for('deliverdesk.inputText')"));

    let enter = GuardedKey::Enter.key_spec(false);
    assert_eq!(enter.down_params()["type"], "keyDown");
    assert_eq!(enter.down_params()["windowsVirtualKeyCode"], 13);
    let select_win = GuardedKey::SelectAll.key_spec(false);
    assert_eq!(select_win.down_params()["modifiers"], 2);
    assert_eq!(select_win.down_params()["commands"], json!(["selectAll"]));
    let select_mac = GuardedKey::SelectAll.key_spec(true);
    assert_eq!(select_mac.down_params()["modifiers"], 4);
}

#[tokio::test]
async fn guarded_input_aborts_before_dispatch_when_check_fails() {
    let mut cdp_calls = Vec::new();
    let res = dispatch_guarded_text(
        "tok",
        "",
        "hello",
        |_js| async { Ok(json!({ "ok": false, "reason": "目标会话已变化" })) },
        |method, params| {
            cdp_calls.push((method, params));
            async { Ok(json!({})) }
        },
    )
    .await
    .unwrap();
    assert!(!res.ok);
    assert_eq!(res.reason.as_deref(), Some("目标会话已变化"));
    assert!(cdp_calls.is_empty());

    let res_ok = dispatch_guarded_text(
        "tok",
        "prefix",
        &"x".repeat(40),
        |_js| async { Ok(json!({ "ok": true })) },
        |method, params| {
            cdp_calls.push((method, params));
            async { Ok(json!({})) }
        },
    )
    .await
    .unwrap();
    assert!(res_ok.ok);
    assert_eq!(cdp_calls.len(), 2);
    assert_eq!(cdp_calls[0].0, "Input.insertText");
    assert_eq!(cdp_calls[0].1["text"].as_str().unwrap().len(), 32);
    assert_eq!(cdp_calls[1].1["text"].as_str().unwrap().len(), 8);

    let mut key_calls = Vec::new();
    let key_res = dispatch_guarded_key(
        "tok",
        "abc",
        GuardedKey::Backspace,
        |_js| async { Ok(json!({ "ok": true })) },
        |method, params| {
            key_calls.push((method, params));
            async { Ok(json!({})) }
        },
    )
    .await
    .unwrap();
    assert!(key_res.ok);
    assert_eq!(key_calls.len(), 2);
    assert_eq!(key_calls[0].1["type"], "rawKeyDown");
    assert_eq!(key_calls[1].1["type"], "keyUp");
}

#[test]
fn guard_zoom_floor_liepin_fit_and_url_allowlist() {
    assert_eq!(fit_to_width_zoom(1200.0, 800.0, 0.0, 0.0), 1.0);
    // Overflow width 1500 in 1200 viewport -> 0.8
    assert_eq!(fit_to_width_zoom(1200.0, 800.0, 1500.0, 0.0), 0.8);
    // Floor at 0.6
    assert_eq!(fit_to_width_zoom(600.0, 400.0, 1600.0, 1000.0), 0.6);
    // Liepin sidebar vertical fit dominates
    let mut state = FitState::default();
    assert!(state.apply_measurement(FitMeasurement {
        viewport: 1000.0,
        width: 1000.0,
        gutter: 0.0,
        minimum_height: 800.0,
    }));
    assert_eq!(state.current_zoom(1000.0, 600.0), 0.75);

    assert!(DOM_QUERY.contains("function query(q)"));
    assert!(CLICK_POINT.contains("Symbol.for('deliverdesk.clickTarget')"));
    assert!(still_targeted_js("t1", 10.0, 20.0).contains("deliverdesk.actionGuard"));
    assert!(click_settle_js("t1", 10, 20, true).contains("requestAnimationFrame"));

    assert_eq!(platform_id_for_url("https://www.zhipin.com/web/geek/jobs"), Some("boss"));
    assert_eq!(platform_id_for_url("https://we.51job.com/pc/search"), Some("job51"));
    assert_eq!(platform_id_for_url("https://bj.58.com/job/"), Some("job58"));
    assert_eq!(platform_id_for_url("https://www.yupao.com/zhaogong/"), Some("yupao"));
    assert_eq!(platform_id_for_url("http://www.zhipin.com/"), None);
    assert_eq!(platform_id_for_url("https://user:pass@www.zhipin.com/"), None);
    assert!(allowed_url("https://c.liepin.com/dashboard", Some("liepin")));
    assert!(!allowed_url("https://c.liepin.com/dashboard", Some("boss")));
    assert!(login_state_js("zhaopin", None).unwrap().contains("c-login__top__name"));
    assert!(login_state_js("yupao", None).unwrap().contains("jar.ROLE === '1'"));
    for plat in ["boss", "zhaopin", "liepin", "job51", "job58", "yupao"] {
        let js = login_state_js(plat, None).expect("all 6 platforms have login probe");
        assert!(js.contains("'authenticated'") && js.contains("'signed-out'") && js.contains("'unknown'"));
    }
    let boss_js = login_state_js("boss", None).unwrap();
    assert!(boss_js.contains(".nav-figure") && boss_js.contains("/web/geek/chat") && boss_js.contains("'verification'"));
    assert!(login_state_js("invalid", None).is_none());
}

#[test]
fn anti_bot_grease_metadata_and_native_code_proxy() {
    let b130 = chrome_brands(130);
    // seed 130: 130 % 6 = 4 -> [2, 0, 1], 130 % 11 = 9 ('?'), 131 % 11 = 10 ('_'), 130 % 3 = 1 ("99")
    assert_eq!(b130[2].brand, "Not?A_Brand");
    assert_eq!(b130[2].version, "99");
    assert_eq!(b130[0].brand, "Chromium");
    assert_eq!(b130[1].brand, "Google Chrome");

    let native = NativeHints {
        platform: "Windows".into(),
        platform_version: "15.0.0".into(),
        architecture: "x86".into(),
        model: String::new(),
        mobile: false,
        bitness: "64".into(),
        wow64: false,
        form_factors: vec!["Desktop".into()],
    };
    let ov = chrome_override(&native, "130.0.6723.92", "windows");
    assert_eq!(ov.accept_language, ACCEPT_LANGUAGE);
    assert_eq!(
        ov.user_agent,
        chrome_user_agent(130, "windows")
    );
    assert_eq!(ov.user_agent_metadata.full_version_list[0].version, "130.0.6723.92");
    assert_eq!(ov.user_agent_metadata.full_version_list[2].version, "99.0.0.0");
    assert!(CHROME_ENVIRONMENT_JS.contains("[native code]"));
    assert!(CHROME_ENVIRONMENT_JS.contains("loadTimes"));
    assert!(CHROME_ENVIRONMENT_JS.contains("csi"));
    assert!(CHROME_ENVIRONMENT_JS.contains("runningState"));
}

#[test]
fn spotlight_svg_is_pure_rainbow_zero_text_and_prewarms() {
    assert!(OVERLAY_HTML.contains("kura-rainbow-"));
    assert!(OVERLAY_HTML.contains("kura-draw 420ms"));
    assert!(OVERLAY_HTML.contains("kura-breathe 950ms"));
    assert!(OVERLAY_HTML.contains("kura-ripple 560ms"));
    assert!(OVERLAY_HTML.contains("pointer-events: none"));
    assert!(!OVERLAY_HTML.contains("<text"));

    let call = spotlight_call_js(
        SpotlightRect {
            x: 10.4,
            y: 20.6,
            width: 100.0,
            height: 40.0,
        },
        SpotlightAnimation::Click,
    );
    assert!(call.contains("\"x\":10"));
    assert!(call.contains("\"y\":21"));
    assert!(call.contains("\"mode\":\"click\""));

    let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let ev_sink = events.clone();
    let ctrl = PrewarmSpotlightController::new(move |ev| ev_sink.lock().unwrap().push(ev));
    ctrl.update_viewport(
        true,
        SpotlightRect {
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 600.0,
        },
    );
    ctrl.highlight(
        SpotlightRect {
            x: 1.0,
            y: 2.0,
            width: 30.0,
            height: 40.0,
        },
        SpotlightAnimation::Hover,
    );
    ctrl.highlight(
        SpotlightRect {
            x: 5.0,
            y: 6.0,
            width: 70.0,
            height: 80.0,
        },
        SpotlightAnimation::Click,
    );
    // Still unready: only UpdateViewport emitted, pending holds latest Click
    assert_eq!(events.lock().unwrap().len(), 1);
    ctrl.mark_ready();
    let list = events.lock().unwrap();
    assert_eq!(list.len(), 2);
    assert!(matches!(
        &list[1],
        SpotlightEvent::Highlight {
            mode: SpotlightAnimation::Click,
            ..
        }
    ));
}

#[test]
fn tim_reader_normalizes_and_filters_system_and_bot_peers() {
    let creds = TimCredentials {
        sdk_app_id: 1600019200,
        user_id: "12345_2".into(),
        user_sig: "super-secret-signature-token".into(),
    };
    let dbg = format!("{creds:?}");
    assert!(dbg.contains("[REDACTED]"));
    assert!(!dbg.contains("super-secret"));

    let m = normalize_message(
        &json!({
            "id": "m1",
            "from": "999_1",
            "flow": "in",
            "time": 100,
            "type": "TIMCustomElem",
            "description": "岗位卡片",
            "data": "{\"x\":1}",
            "revoked": false
        }),
        "12345_2",
    );
    assert_eq!(m.kind, "custom");
    assert!(!m.mine);
    assert_eq!(m.text, "岗位卡片");

    let conv = normalize_conversation(
        &json!({
            "conversationID": "C2C999_1",
            "nick": "张经理",
            "unread": 2,
            "messages": [
                { "id": "2", "from": "999_1", "flow": "in", "time": 200, "type": "TIMTextElem", "text": "您好" },
                { "id": "1", "from": "12345_2", "flow": "out", "time": 100, "type": "TIMTextElem", "text": "你好" },
                { "id": "3", "from": "999_1", "flow": "in", "time": 300, "type": "TIMTextElem", "text": "撤回", "revoked": true }
            ]
        }),
        "12345_2",
    );
    assert_eq!(conv.peer, "999_1");
    assert_eq!(conv.messages.len(), 2);
    assert_eq!(conv.messages[0].id, "1");
    assert!(conv.awaiting_reply);

    assert_eq!(
        filter_yupao_peers(["12345_1", "12345_2", "agent_01", "12345_1"]),
        vec!["12345_1"]
    );
    assert_eq!(
        filter_job51_peers(["hr_abc.1@co", "bad space", "hr_abc.1@co"]),
        vec!["hr_abc.1@co"]
    );
    let kept = filter_yupao_conversations(vec![
        normalize_conversation(&json!({ "conversationID": "C2C100_1" }), "me"),
        normalize_conversation(&json!({ "conversationID": "C2Cyupao_notice" }), "me"),
        normalize_conversation(&json!({ "conversationID": "C2Cagent_helper" }), "me"),
    ]);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].peer, "100_1");
}

#[test]
fn zhaopin_capture_endpoints_and_identities() {
    let search_url = "https://www.zhaopin.com/jobs/?pageMode=search&kw=Rust";
    assert!(zhaopin_list_page(search_url).is_some());
    assert!(zhaopin_list_endpoint("https://fe-api.zhaopin.com/c/i/search/positions", search_url));
    assert!(!zhaopin_list_endpoint("https://fe-api.zhaopin.com/c/i/position/recommend-tag", search_url));
    let rec_url = "https://www.zhaopin.com/jobs/";
    assert!(zhaopin_list_endpoint("https://fe-api.zhaopin.com/c/i/position/recommend-tag-newest", rec_url));

    let body = json!({
        "data": { "list": [
            { "name": "Rust Engineer", "companyName": "Acme", "number": "CC1", "jobId": 123, "positionUrl": "https://jobs.zhaopin.com/CC1.htm?x=1" },
            { "name": "Evil Link", "companyName": "Acme", "positionUrl": "https://evil.com/x" }
        ]}
    }).to_string();
    let rows = zhaopin_identities(&body);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].position_url, "https://jobs.zhaopin.com/CC1.htm");
    assert_eq!(rows[1].position_url, "invalid:");
}

#[test]
fn liepin_capture_validates_ckid_and_empty_envelope() {
    let ck = "ABCDEFGHIJKLMNOPQRSTUVWXYZ123456";
    let req_json = json!({
        "data": {
            "mainSearchPcConditionForm": {
                "key": "Rust",
                "city": "010",
                "salaryCode": "20$40",
                "currentPage": 0,
                "pageSize": 40
            },
            "passThroughForm": { "ckId": ck }
        }
    })
    .to_string();
    let req = liepin_parse_request(&req_json).expect("valid liepin request");
    assert_eq!(req.query["dq"], "010");
    assert_eq!(req.query["salaryLow"], "20");
    assert_eq!(req.query["salaryHigh"], "40");
    assert_eq!(req.query["salaryCode"], "");

    // Valid empty envelope omitting jobCardList
    let empty_resp = json!({
        "flag": 1,
        "data": {
            "passThroughData": { "ckId": ck },
            "pagination": { "currentPage": 0, "pageSize": 40, "totalPage": 0, "totalCounts": 0, "hasNext": false },
            "data": {
                "jobSubscribeInfo": { "keyword": "Rust", "qrUrl": "https://x", "dqCode": "010", "dqName": "北京", "id": "1" }
            }
        }
    });
    let parsed_empty = liepin_parse_response(&empty_resp, &req).expect("valid empty envelope");
    assert!(parsed_empty.empty);

    // Mismatched ckId MUST be rejected
    let mut bad_ck = empty_resp.clone();
    bad_ck["data"]["passThroughData"]["ckId"] = json!("00000000000000000000000000000000");
    assert!(liepin_parse_response(&bad_ck, &req).is_none());

    // Valid non-empty job with URL-encoded dataInfo matching ckId
    let data_info = format!(
        "%7B%22jobId%22%3A%2298765%22%2C%22jobKind%22%3A%222%22%2C%22ckId%22%3A%22{ck}%22%7D"
    );
    let resp = json!({
        "flag": 1,
        "data": {
            "passThroughData": { "ckId": ck },
            "pagination": { "currentPage": 0, "pageSize": 40, "totalPage": 1, "totalCounts": 1, "hasNext": false },
            "data": {
                "jobCardList": [{ "job": { "jobId": "98765", "jobKind": 2 }, "dataInfo": data_info }]
            }
        }
    });
    let parsed = liepin_parse_response(&resp, &req).expect("valid job response");
    assert_eq!(parsed.count, 1);
    assert_eq!(parsed.jobs[0].id, "98765");
    assert_eq!(parsed.jobs[0].kind, "2");
}

#[test]
fn job51_capture_parses_search_and_apply() {
    assert_eq!(job51_endpoint("https://we.51job.com/api/job/search-pc?keyword=rust"), Some("search"));
    assert_eq!(job51_endpoint("https://cupid.51job.com/open/user-apply/open/user-apply/light-apply-job"), Some("apply"));
    assert_eq!(job51_endpoint("https://cupid.51job.com/open/user/apply-chat/check?jobId=123"), Some("check"));

    let body = json!({
        "status": "1",
        "resultbody": {
            "job": {
                "totalCount": 2,
                "items": [{
                    "jobId": 1001,
                    "jobHref": "https://jobs.51job.com/beijing/1001.html?s=1",
                    "jobName": "Rust开发",
                    "companyName": "示例公司",
                    "hrUid": "8888",
                    "ctmId": 7777,
                    "isAllowChat": true,
                    "jobTags": ["五险一金", "双休"]
                }]
            }
        }
    })
    .to_string();
    let snap = job51_search_snapshot("https://we.51job.com/api/job/search-pc?keyword=Rust&pageNum=1", &body, 1).unwrap();
    assert_eq!(snap.params["keyword"], "Rust");
    assert_eq!(snap.items[0].job_href, "https://jobs.51job.com/beijing/1001.html");
    assert_eq!(snap.items[0].hr_uid, "8888");
    assert_eq!(snap.items[0].ctm_id, "7777");

    let apply_body = json!({
        "status": "1",
        "message": "ok",
        "resultbody": { "applyJobResult": { "applySuccessJobList": [{ "jobId": "1001", "jobName": "Rust", "companyName": "Co" }], "applyFailJobIdList": [] } }
    })
    .to_string();
    let ev = job51_apply_outcome(&apply_body, 200, vec!["1001".into()], 2);
    assert!(ev.ok);
    assert_eq!(ev.success.len(), 1);
}

#[test]
fn job58_jsonp_unwrap_precheck_u128_and_older_history_page() {
    let wrapped = r#"/**/jQuery123({"code": 0, "msg": "ok", "data": {"resumeCreateGuide": 0, "eUserId": "ZP_abc12345", "invitation": {"id": "99887766"}}});"#;
    let obj = unwrap_jsonp(wrapped).expect("unwrap JSONP");
    assert_eq!(obj["code"], 0);
    assert!(unwrap_jsonp("[1,2,3]").is_none());
    assert_eq!(unwrap_jsonp(r#"{"code": 1}"#).unwrap()["code"], 1);

    let chat = job58_chat_data(&obj["data"]).expect("valid chat data");
    assert_eq!(chat.e_user_id, "ZP_abc12345");
    // Plain numeric viewer ID rejected as peer
    assert!(job58_chat_data(&json!({ "resumeCreateGuide": 0, "eUserId": "123456789" })).is_none());

    // BigInt (> 2^53) decimal message IDs preserved & compared via u128
    let b1 = job58_public_records(&json!({
        "error_code": 0,
        "data": {
            "have_more": 1,
            "msg_list": [
                { "msg_id": "1844674407370955161600", "sender_id": "ZP_recruiter1", "to_id": "12345", "send_time": 200, "content": "{\"type\":\"text\",\"msg\":\"hi\"}", "refer": "{\"invitation\":{\"id\":\"123456\"}}" },
                { "msg_id": "1844674407370955161601", "sender_id": "12345", "to_id": "ZP_recruiter1", "send_time": 201, "content": "{\"type\":\"text\",\"msg\":\"hello\"}", "refer": "{\"invitation\":{\"id\":\"123456\"}}" }
            ]
        }
    }));
    let older = job58_public_records(&json!({
        "error_code": 0,
        "data": {
            "have_more": 0,
            "msg_list": [
                { "msg_id": "1844674407370955161500", "sender_id": "ZP_recruiter1", "to_id": "12345", "send_time": 100, "content": "{\"type\":\"text\",\"msg\":\"old\"}", "refer": "{\"invitation\":{\"id\":\"123456\"}}" }
            ]
        }
    }));
    assert!(parse_msg_id_u128("1844674407370955161601").unwrap() > parse_msg_id_u128("1844674407370955161500").unwrap());
    assert!(older_history_page(&b1, &older));
    let (selected, ignored) = select_record_batch(&[(1, 1, &b1), (2, 2, &older)]);
    assert_eq!(selected, Some(1));
    assert!(ignored.contains(&2));
}

#[test]
fn yupao_risk_codes_dialogs_disposal_and_credentials_isolation() {
    for code in YUPAO_STOP_CODES {
        let sig = yupao_signal("/job/v2/search/job/search", &json!({ "code": code, "message": "blocked" }))
            .expect("signal");
        assert!(sig.stop, "code {code} must trigger stop");
    }
    for dialog in YUPAO_STOP_DIALOGS {
        let with_web = format!("{dialog}_Web");
        let sig = yupao_signal("/any", &json!({ "code": 0, "data": { "dialogData": { "dialogIdentify": with_web } } }))
            .expect("dialog signal");
        assert!(sig.stop, "dialog {with_web} must trigger stop");
    }
    let disposal = yupao_signal(YUPAO_DISPOSAL_PATH, &json!({ "code": 0, "data": { "result": true } })).unwrap();
    assert_eq!(disposal.dialog, "disposal");
    assert!(disposal.stop);

    let mut cap = YupaoCapture::default();
    assert!(cap.start("https://www.yupao.com/zhaogong/", "f1".into()));
    cap.record_payload(
        "token",
        "/reach/v2/im/account/getImToken",
        None,
        serde_json::Map::new(),
        &json!({ "code": 0, "data": { "imAccount": "12345_2", "imToken": "abcdefghijklmnopqrstuvwx", "imAppid": 1600019200 } }),
    );
    // Token never appears in read() output
    let snapshot = cap.read(0);
    assert!(!snapshot.to_string().contains("abcdefghijklmnopqrstuvwx"));
    // Available strictly via take_credentials()
    let creds = cap.take_credentials().expect("credentials captured");
    assert_eq!(creds.user_id, "12345_2");
    assert!(cap.take_credentials().is_none());

    // Risk survives document reset()
    cap.record_payload(
        "api",
        "/job/v3/detail/info",
        None,
        serde_json::Map::new(),
        &json!({ "code": 10010029, "message": "risk" }),
    );
    cap.reset();
    assert_eq!(cap.read(0)["risk"]["code"], 10010029);

    // BOSS risk code gate
    let mut boss = BossCapture::default();
    boss.start("f1".into());
    boss.on_event(
        "Network.requestWillBeSent",
        &json!({ "requestId": "r1", "frameId": "f1", "type": "XHR", "request": { "url": "https://www.zhipin.com/wapi/zpgeek/search/joblist.json" } }),
    );
    boss.on_event(
        "Network.responseReceived",
        &json!({ "requestId": "r1", "response": { "status": 200, "mimeType": "application/json" } }),
    );
    let act = boss.on_event(
        "Network.loadingFinished",
        &json!({ "requestId": "r1", "encodedDataLength": 100 }),
    );
    assert!(matches!(act, CaptureAction::FetchResponseBody { .. }));
    boss.finish_body("r1", r#"{"code":37,"message":"verify"}"#, false);
    assert_eq!(boss.risk.as_ref().unwrap().code, 37);
}
