//! 鱼泡直聘 (Yupao) adapter: static area/city IDs (`1`=全国), `TOKEN`/`ROLE!="1"` login probe,
//! warm-up dwell (`20s` / visible `3s`), `__NEXT_DATA__` SSR + human wheel bursts (`10` bursts of 3–5 ticks)
//! and `MIN_DETAIL_GAP=6s`, global `RISK_CODES`/`LOGIN_CODES`/`LIMIT_CODES`/`STOP_DIALOGS` immediate halt,
//! strictly free-chat ONLY (`免费聊`, refusing `聊一聊` and any paid/quota dialog),
//! optional `/chat/?ypChatConvId=...` guarded IME text (`<=300` chars, no phones),
//! opt-in `yupao_send_resume`, and `YupaoInboxReader` via `TimReader` dropping `transmitType==2` & `TIPS`.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use url::{form_urlencoded, Url};

use crate::html::unescape_html;
use crate::yupao_areas::{resolve_area, NATIONWIDE};
use crate::yupao_im::{card_job_id, im_messages, outgoing, text_problem, ImTurn};

pub const HOME_URL: &str = "https://www.yupao.com/";
pub const JOBS_URL: &str = "https://www.yupao.com/zhaogong/";
pub const API_HOST: &str = "yupao-prod.yupaowang.com";
pub const DISPOSAL_PATH: &str = "/disposal_center/v1/disposal/queryGlobal";
pub const MESSAGE: &str = "[鱼泡网免费聊；招呼由网站自动发送]";
pub const NO_CONVERSATION: &str =
    "该鱼泡网职位还没有 Kura 记录的会话：免费聊成功后才会建立，请在鱼泡网网页或 App 中查看";
pub const ROLE_ERROR: &str = "鱼泡网当前是招聘者身份，请在网页切换为求职者后重新运行；Kura 不代为切换";
pub const UNCONFIRMED: &str = "；已点击免费聊，结果待核对，不会自动重复发起";
pub const PAID_NOTE: &str = "该联系需要消耗积分/会员次数，Kura 不代为确认";
pub const MANUAL_NOTE: &str = "Kura 不代填、不代为确认，已停止本轮，请在鱼泡网处理后再运行";
pub const STOPPED: &str = "；已停止本轮且不会重试，请人工处理后再运行";
pub const VERIFY_MSG: &str = "鱼泡网要求安全验证（风控拦截）；已停止本轮且不会重试，请人工处理后再运行";
pub const SLIDER_MSG: &str = "鱼泡网要求完成滑块验证（风控）；已停止本轮且不会重试，请人工处理后再运行";
pub const NO_COMPANY: &str = "未提供公司名称";

pub const BURSTS: usize = 10;
pub const MIN_DWELL_SECS: f64 = 20.0;
pub const VISIBLE_DWELL_SECS: f64 = 3.0;
pub const MIN_DETAIL_GAP_SECS: f64 = 6.0;
pub const SETTLE_SECS: f64 = 1.5;
pub const IM_FRESH_SECS: f64 = 1.5;

pub const YUPAO_DISTRICT: &str = "工作区域";
pub const YUPAO_OCCUPATION: &str = "职位类型";
pub const YUPAO_UNSET: &[&str] = &["不限", "全部"];

pub const SALARY_OPTIONS: &[(&str, &str)] = &[
    ("3千以下", "0_3000"),
    ("3千-5千", "3000_5000"),
    ("5千-1万", "5000_10000"),
    ("1万-2万", "10000_20000"),
    ("2万-3万", "20000_30000"),
    ("3万-4万", "30000_40000"),
    ("4万-5万", "40000_50000"),
    ("5万以上", "50000_1"),
];
pub const SETTLEMENT_OPTIONS: &[(&str, &str)] = &[
    ("日结", "3005"),
    ("周结", "3006"),
    ("月结", "3007"),
    ("完工结算", "3336"),
];

pub const CHALLENGE_SELECTOR: &str = concat!(
    r#"iframe[src*="captcha"], iframe[src*="verify"], iframe[src*="geetest"], .geetest_box_wrap, "#,
    r#".geetest_box, .geetest_popup_wrap, .geetest_panel, .geetest_holder, .nc_wrapper, "#,
    r#"#nc_1_wrapper, [id^="aliyunCaptcha"]"#
);
pub const OVERLAY_SELECTOR: &str = concat!(
    r#".ant-modal-wrap, .ant-message, .ant-notification, [role="dialog"], [aria-modal="true"], "#,
    r#"[class*="toast"], [class*="Toast"]"#
);

static WHITESPACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+").expect("whitespace regex"));
static TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<[^<>]{0,300}>").expect("html tag regex"));
static NUMBER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]{1,20}$").expect("number regex"));
static OCC_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[1-9][0-9]{0,7}$").expect("occ regex"));
static OCC_SPLIT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\s,，、c]+").expect("occ split regex"));
static TOPIC_PATH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^/topic/a([0-9]{1,8})((?:c[0-9]{1,8})+)/(?:([^/]+)/)?$").expect("topic path regex")
});
static SEGMENT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:p_([0-9]{1,8}))?(?:s_([0-9]{1,8})_([0-9]{1,8}))?$").expect("segment regex")
});
static CONV_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{4,100}$").expect("conv id regex"));
static INT_STR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^-?[0-9]{1,12}$").expect("int str regex"));
pub static PAID_TEXT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"消耗\s*[0-9]*\s*积分|扣除\s*[0-9]*\s*次|求职会员权益|积分不足|立即充值|购买积分|开通会员")
        .expect("paid text regex")
});
pub static GATE_TEXT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?m)^(?:.*登录暂时受限.*|.*第三方(?:浏览器)?插件.*|.*招聘辅助工具.*|.*外挂.*|安全验证|",
        r"请完成安全验证.{0,40}|请完成验证.{0,40}|请拖动滑块.{0,40}|.*(?:操作|访问|请求)过于频繁.*|",
        r".*查看次数过于频繁.*|.*账号(?:状态)?异常.*|.*您今日聊得太多.*)$"
    ))
    .expect("gate text regex")
});

// ----- Risk / Login / Limit / Dialog constants -----

pub fn risk_code_reason(code: i64) -> Option<&'static str> {
    match code {
        10_010_029 => Some("检测到疑似第三方辅助工具，网页端登录已被限制"),
        10_301 => Some("触发风控拦截，要求完成安全验证"),
        _ => None,
    }
}

pub fn login_code_reason(code: i64) -> Option<&'static str> {
    match code {
        401 | 601 | 10_160_001 => Some("登录已失效"),
        _ => None,
    }
}

pub fn limit_code_reason(code: i64) -> Option<&'static str> {
    match code {
        429 => Some("请求过于频繁（限流）"),
        1_610_002 => Some("操作过于频繁"),
        701 => Some("系统暂停或要求升级"),
        430 => Some("接口签名校验失败，网站可能已更新"),
        _ => None,
    }
}

pub fn risk_dialog_reason(dialog: &str) -> Option<&'static str> {
    match dialog {
        "need_gee_slider" => Some("要求完成极验滑块验证"),
        "app_qr_verify" => Some("要求用鱼泡 App 扫码验证身份"),
        "disposal" => Some("账号处于平台处置状态"),
        _ => None,
    }
}

pub fn account_dialog_reason(dialog: &str) -> Option<&'static str> {
    match dialog {
        "zhanghaoyichang" => Some("提示账号异常"),
        "statusRestrictPublish" => Some("提示账号状态受限"),
        "IM_fengkongtanchuang1" => Some("提示账号状态异常，无法在线聊天"),
        "Face_authentication" | "Face_authentication1" | "Face_authentication_risk_2" => {
            Some("要求人脸认证")
        }
        "member_realname1" => Some("提示今日查看次数过于频繁"),
        _ => None,
    }
}

pub fn dialog_kind_note(dialog: &str) -> Option<(&'static str, String)> {
    if let Some(note) = account_dialog_reason(dialog) {
        return Some(("account", format!("鱼泡网{note}")));
    }
    let pair = match dialog {
        "resume_posting_guide_optional" | "resume_posting_guide_web" => {
            ("resume", "鱼泡网提示先完善简历")
        }
        "resume_posting_guide_required" | "resume_posting_guide" | "resume_refine_guide" => {
            ("resume", "鱼泡网要求先完善简历")
        }
        "resume_modify_guide" => ("resume", "鱼泡网要求先修改简历"),
        "resume_refine_guide_attachment" => ("resume", "鱼泡网要求先上传附件简历"),
        "complete_basic_info" | "basic_information_required" => {
            ("resume", "鱼泡网要求先补充姓名、性别与出生年月")
        }
        "anquanhaosmrz" => ("account", "鱼泡网要求安全号实名认证"),
        "anquanhaocxrz" => ("account", "鱼泡网要求重新进行安全号认证"),
        "to_auth_v3" | "to_auth_v4" | "AcountToAuth" | "to_company_auth_v3" => {
            ("account", "鱼泡网要求实名认证")
        }
        "goback" => ("account", "鱼泡网提示账号状态受限"),
        "chat_limit" => ("limit", "鱼泡网提示今日聊天次数已达上限"),
        "qzqykc" => ("paid", "鱼泡网提示联系需扣除求职会员权益次数"),
        "jobPricingFeesPopV1" | "jobPricingFeesPopV2" | "jobPricingFeesPopV3" => {
            ("paid", "鱼泡网提示联系需消耗积分")
        }
        "chakanyouhuibiaoshi" => ("paid", "鱼泡网提示联系需消耗积分（优惠价）"),
        "jifenbuzutishi" => ("paid", "鱼泡网提示积分不足"),
        "goumaijikajifenchongzhi" => ("paid", "鱼泡网提示需要购买积分"),
        "jobUpgradeRechargePage" => ("paid", "鱼泡网提示需要充值"),
        "jobUpgradeRechargeVip" => ("paid", "鱼泡网提示需要开通会员"),
        "yindaoxiazaiAPP" => ("app", "鱼泡网提示需在 App 中继续"),
        "dhzs_IM_klxtc1" => ("app", "鱼泡网引导使用电话助手"),
        "contactBlockedCorp" => ("blocked", "已屏蔽该公司，鱼泡网不允许联系"),
        "xianzhichakanzhiwei" => ("blocked", "鱼泡网限制查看该职位"),
        "Nocall_popup_1" | "Nocall_popup_2" => ("blocked", "鱼泡网提示暂不可联系"),
        "changeContent" => ("blocked", "鱼泡网未继续联系"),
        _ => return None,
    };
    Some((pair.0, pair.1.to_string()))
}

pub fn dialog_key(value: &str) -> &str {
    value.strip_suffix("_Web").unwrap_or(value)
}

/// Immediate halt predicate for ANY Yupao API response.
pub fn stops(code: Option<i64>, dialog: &str) -> bool {
    let key = dialog_key(dialog);
    if let Some(c) = code {
        if risk_code_reason(c).is_some()
            || login_code_reason(c).is_some()
            || limit_code_reason(c).is_some()
        {
            return true;
        }
    }
    risk_dialog_reason(key).is_some() || account_dialog_reason(key).is_some()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RiskSignal {
    pub path: String,
    pub code: Option<i64>,
    pub dialog: String,
    pub message: String,
    pub release: String,
    pub stop: bool,
}

fn as_int(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Bool(_) => None,
        Value::Number(n) => n.as_i64(),
        Value::String(s) if INT_STR_RE.is_match(s) => s.parse().ok(),
        _ => None,
    }
}

pub fn extract_signal(path: &str, payload: &Value) -> Option<RiskSignal> {
    let obj = payload.as_object()?;
    let code = as_int(obj.get("code"));
    let data = obj.get("data").and_then(|v| v.as_object());
    let popup = data
        .and_then(|d| d.get("dialogData"))
        .and_then(|v| v.as_object());
    let template = data
        .and_then(|d| d.get("template"))
        .and_then(|v| v.as_object())
        .or_else(|| popup.and_then(|p| p.get("template")).and_then(|v| v.as_object()));
    let mut dialog: String = popup
        .and_then(|p| p.get("dialogIdentify"))
        .and_then(|v| v.as_str())
        .map(|s| s.chars().take(80).collect())
        .unwrap_or_default();
    let actions_present = data
        .and_then(|d| d.get("actionCodes"))
        .and_then(|v| v.as_array())
        .is_some_and(|a| !a.is_empty());
    let result_true = data
        .and_then(|d| d.get("result"))
        .and_then(|v| v.as_bool())
        == Some(true);
    if path == DISPOSAL_PATH && code == Some(0) && (result_true || actions_present) {
        dialog = "disposal".to_string();
    }
    if code == Some(0) && dialog.is_empty() {
        return None;
    }
    let release = template
        .and_then(|t| t.get("releaseTime"))
        .and_then(|v| match v {
            Value::String(s) => Some(s.chars().take(40).collect()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .unwrap_or_default();
    let message: String = obj
        .get("message")
        .and_then(|v| v.as_str())
        .map(|s| s.chars().take(200).collect())
        .unwrap_or_default();
    Some(RiskSignal {
        path: path.chars().take(120).collect(),
        code,
        stop: stops(code, &dialog),
        dialog,
        message,
        release,
    })
}

pub fn stop_note(sig: &RiskSignal) -> String {
    let key = dialog_key(&sig.dialog);
    let reason = sig
        .code
        .and_then(risk_code_reason)
        .or_else(|| risk_dialog_reason(key))
        .or_else(|| account_dialog_reason(key))
        .or_else(|| sig.code.and_then(login_code_reason))
        .or_else(|| sig.code.and_then(limit_code_reason))
        .or_else(|| (!sig.message.is_empty()).then_some(sig.message.as_str()))
        .unwrap_or("返回异常");
    let code_str = sig
        .code
        .map(|c| c.to_string())
        .unwrap_or_else(|| "None".to_string());
    let mut head = if sig.dialog.is_empty() {
        format!("鱼泡网接口返回 {code_str}：{reason}")
    } else {
        format!("鱼泡网接口返回 {code_str}（{}）：{reason}", sig.dialog)
    };
    if !sig.release.is_empty() {
        head.push_str(&format!("，预计 {} 解除", sig.release));
    }
    if sig.code.and_then(login_code_reason).is_some() {
        return format!("{head}；请在求职浏览器重新登录后再运行");
    }
    if sig.code.and_then(limit_code_reason).is_some() {
        return format!("{head}；已停止本轮，请稍后再运行并调慢节奏");
    }
    format!(
        "{head}；已停止本轮且不会重试，请暂停自动操作，在鱼泡网 App 或网页人工确认账号状态后再运行"
    )
}

// ----- Strict Free-Chat-Only Guard -----

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FreeChatDecision {
    AllowFreeChat,
    AlreadyContacted,
    RefusePaidOrUnknown(String),
    LayoutError(String),
}

/// Strictly accept ONLY `"免费聊"`. Refuse `"聊一聊"` and anything else that may spend quota/points!
pub fn evaluate_chat_control(
    count: usize,
    button_text: &str,
    titled: bool,
    modal_shown: bool,
    reason: &str,
) -> FreeChatDecision {
    if count == 0 && !reason.is_empty() {
        return FreeChatDecision::LayoutError(format!("{reason}，未沟通"));
    }
    if count == 0 {
        return FreeChatDecision::RefusePaidOrUnknown(
            "鱼泡网职位卡片上没有“免费聊”按钮（可能只能电话联系或为代发职位），未沟通".to_string(),
        );
    }
    if count != 1 {
        return FreeChatDecision::LayoutError(format!("{reason}，未沟通"));
    }
    if button_text == "继续聊" {
        return FreeChatDecision::AlreadyContacted;
    }
    if button_text == "聊一聊" {
        return FreeChatDecision::RefusePaidOrUnknown(
            "鱼泡网职位显示“聊一聊”而不是“免费聊”，联系可能消耗积分，Kura 不点击".to_string(),
        );
    }
    if button_text != "免费聊" {
        return FreeChatDecision::RefusePaidOrUnknown(format!(
            "鱼泡网职位按钮为“{button_text}”，不是“免费聊”，Kura 拒绝点击"
        ));
    }
    if !titled {
        return FreeChatDecision::LayoutError("鱼泡网卡片上的职位名称与目标不一致，未沟通".to_string());
    }
    if modal_shown {
        return FreeChatDecision::LayoutError("鱼泡网页面有未关闭的弹窗，请先在网页处理，未沟通".to_string());
    }
    FreeChatDecision::AllowFreeChat
}

pub fn is_paid_popup_text(text: &str) -> bool {
    PAID_TEXT_RE.is_match(text)
}

// ----- Contact Flow Outcomes -----

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactEvent {
    pub seq: usize,
    pub kind: String,
    #[serde(rename = "jobId", default)]
    pub job_id: String,
    #[serde(rename = "postType", default)]
    pub post_type: Option<i64>,
    pub code: Option<i64>,
    #[serde(default)]
    pub dialog: String,
    #[serde(default)]
    pub message: String,
    #[serde(rename = "callTel", default)]
    pub call_tel: bool,
    #[serde(rename = "conversationId", default)]
    pub conversation_id: String,
    #[serde(default)]
    pub count: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactOutcome {
    pub status: String,
    pub note: String,
    pub stop: bool,
    pub settled: bool,
    pub conversation: String,
}

pub fn refused(event: &ContactEvent) -> ContactOutcome {
    let key = dialog_key(&event.dialog);
    if stops(event.code, key) {
        let sig = RiskSignal {
            path: String::new(),
            code: event.code,
            dialog: event.dialog.clone(),
            message: event.message.clone(),
            release: String::new(),
            stop: true,
        };
        return ContactOutcome {
            status: "not_sent".to_string(),
            note: stop_note(&sig),
            stop: true,
            settled: true,
            conversation: String::new(),
        };
    }
    if let Some((kind, note)) = dialog_kind_note(key) {
        if kind == "paid" {
            return ContactOutcome {
                status: "not_sent".to_string(),
                note: format!("{note}；{PAID_NOTE}"),
                stop: true,
                settled: false,
                conversation: String::new(),
            };
        }
        if matches!(kind, "resume" | "account" | "app" | "limit") {
            let extra = if key == "resume_posting_guide_optional" {
                "（可选引导），Kura 不点击“继续”"
            } else {
                ""
            };
            return ContactOutcome {
                status: "not_sent".to_string(),
                note: format!("{note}{extra}；{MANUAL_NOTE}"),
                stop: true,
                settled: false,
                conversation: String::new(),
            };
        }
        if kind == "blocked" {
            return ContactOutcome {
                status: "not_sent".to_string(),
                note,
                stop: false,
                settled: false,
                conversation: String::new(),
            };
        }
    }
    let reason = if event.message.is_empty() {
        "网站未说明原因"
    } else {
        &event.message
    };
    let dlg = if event.dialog.is_empty() {
        String::new()
    } else {
        format!("，{}", event.dialog)
    };
    ContactOutcome {
        status: "not_sent".to_string(),
        note: format!(
            "鱼泡网未建立沟通（code {:?}{dlg}：{reason}）",
            event.code
        ),
        stop: false,
        settled: false,
        conversation: String::new(),
    }
}

pub fn contact_outcome(
    events: &[ContactEvent],
    job_id: &str,
    resume: bool,
    final_poll: bool,
) -> Option<ContactOutcome> {
    let what = if resume { "发送简历" } else { "免费聊" };
    if final_poll && events.is_empty() {
        return Some(ContactOutcome {
            status: "unknown".to_string(),
            note: format!("已点击{what}，但未读到鱼泡网联系接口的返回"),
            stop: false,
            settled: true,
            conversation: String::new(),
        });
    }
    let ours = |e: &&ContactEvent| {
        if e.job_id != job_id {
            return false;
        }
        match e.kind.as_str() {
            "precheck" | "call" => {
                if resume {
                    e.post_type == Some(1)
                } else {
                    matches!(e.post_type, None | Some(0))
                }
            }
            "init" => !resume && matches!(e.post_type, None | Some(0)),
            "email" => resume,
            _ => false,
        }
    };
    let found: Vec<&ContactEvent> = events.iter().filter(ours).collect();
    if found.is_empty() {
        return final_poll.then(|| ContactOutcome {
            status: "unknown".to_string(),
            note: format!("已点击{what}，但未读到该职位的联系接口返回"),
            stop: false,
            settled: true,
            conversation: String::new(),
        });
    }
    for e in &found {
        if e.kind == "email" {
            if e.code == Some(0) && e.dialog.is_empty() {
                return Some(ContactOutcome {
                    status: "sent".to_string(),
                    note: "鱼泡网确认简历已通过邮件发送给招聘方".to_string(),
                    stop: false,
                    settled: true,
                    conversation: String::new(),
                });
            }
            return Some(refused(e));
        }
    }
    // Session initialization and contact permission alone never prove a
    // resume was sent. Wait for an explicit receipt for this job.
    if resume {
        if let Some(failure) = found
            .iter()
            .rev()
            .find(|e| e.code != Some(0) || !e.dialog.is_empty())
        {
            return Some(refused(failure));
        }
        return final_poll.then(|| ContactOutcome {
            status: "unknown".into(),
            note: "鱼泡网未确认本职位的附件简历已发出，需核对，不能自动重发".into(),
            stop: false,
            settled: true,
            conversation: String::new(),
        });
    }
    let called = found
        .iter()
        .copied()
        .find(|e| e.kind == "call" && e.code == Some(0) && e.call_tel && e.dialog.is_empty());
    let opened: Vec<&ContactEvent> = found
        .iter()
        .copied()
        .filter(|e| e.kind == "init" && called.is_none_or(|c| e.seq > c.seq))
        .collect();
    for e in &opened {
        if e.code == Some(0) && !e.conversation_id.is_empty() && CONV_ID_RE.is_match(&e.conversation_id) {
            let how = if called.is_some() {
                ""
            } else {
                "（未读到联系接口回执）"
            };
            let done = "免费聊已建立会话";
            return Some(ContactOutcome {
                status: "sent".to_string(),
                note: format!("鱼泡网确认{done}{how}"),
                stop: false,
                settled: true,
                conversation: e.conversation_id.clone(),
            });
        }
    }
    if let Some(last) = opened.last() {
        let msg = if last.message.is_empty() {
            "网站未说明原因"
        } else {
            &last.message
        };
        return Some(ContactOutcome {
            status: "unknown".to_string(),
            note: format!(
                "鱼泡网已发起{what}但未返回会话（code {:?}：{msg}）",
                last.code
            ),
            stop: stops(last.code, &last.dialog),
            settled: true,
            conversation: String::new(),
        });
    }
    if called.is_some() {
        return final_poll.then(|| ContactOutcome {
            status: "unknown".to_string(),
            note: format!("鱼泡网已确认{what}，但未读到建立的会话"),
            stop: false,
            settled: true,
            conversation: String::new(),
        });
    }
    let last_attempt = found
        .iter()
        .copied()
        .rfind(|e| e.kind == "precheck" || e.kind == "call");
    if let Some(last) = last_attempt {
        if last.code != Some(0) || !last.dialog.is_empty() {
            return Some(refused(last));
        }
        if last.kind == "call" {
            return Some(ContactOutcome {
                status: "unknown".to_string(),
                note: format!("鱼泡网{what}接口未确认建立沟通（callTel 为空）"),
                stop: false,
                settled: true,
                conversation: String::new(),
            });
        }
    }
    final_poll.then(|| ContactOutcome {
        status: "unknown".to_string(),
        note: format!("已点击{what}，鱼泡网预检通过但未读到联系接口回执"),
        stop: false,
        settled: true,
        conversation: String::new(),
    })
}

pub fn attach_problem(events: &[ContactEvent]) -> &'static str {
    let last_count = events
        .iter()
        .rev()
        .find(|e| e.kind == "attach")
        .and_then(|e| e.count);
    if last_count == Some(0) {
        "鱼泡网账号没有可发送的附件简历，请先在鱼泡上传附件简历"
    } else {
        ""
    }
}

// ----- Search URL / Validators / SSR Text Helpers -----

pub fn norm(value: &str) -> String {
    WHITESPACE_RE.replace_all(value, " ").trim().to_string()
}

pub fn plain(value: &str, limit: usize) -> String {
    let clipped: String = value.chars().take(20000).collect();
    let stripped = TAG_RE.replace_all(&clipped, "");
    norm(&unescape_html(&stripped)).chars().take(limit).collect()
}

pub fn yupao_occupations(value: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for part in OCC_SPLIT_RE.split(value.trim()) {
        if part.is_empty() {
            continue;
        }
        if !OCC_RE.is_match(part) {
            return Err("鱼泡网工种请填写网址中 c 后的编号，如 824；多个以逗号分隔，最多 8 个".to_string());
        }
        let s = part.to_string();
        if !out.contains(&s) {
            out.push(s);
        }
    }
    if out.is_empty() || out.len() > 8 {
        return Err("鱼泡网工种请填写网址中 c 后的编号，如 824；多个以逗号分隔，最多 8 个".to_string());
    }
    Ok(out)
}

pub fn validate_yupao_conditions(
    city: &str,
    message_mode: &str,
    template: &str,
    filters: &HashMap<String, String>,
) -> Result<(), String> {
    let district = filters
        .get(YUPAO_DISTRICT)
        .map(|s| s.trim())
        .filter(|s| !YUPAO_UNSET.contains(s))
        .unwrap_or("");
    resolve_area(city, district).map_err(|e| e.to_string())?;
    if message_mode == "custom" {
        let problem = text_problem(&outgoing(template), None);
        if !problem.is_empty() {
            return Err(format!("鱼泡网自定义招呼不可用：{problem}；请修改模板后再开始任务"));
        }
    }
    for (label, value) in filters {
        let trimmed = value.trim();
        if YUPAO_UNSET.contains(&trimmed) || label == YUPAO_DISTRICT {
            continue;
        }
        if label == YUPAO_OCCUPATION {
            yupao_occupations(trimmed)?;
            continue;
        }
        let options = match label.as_str() {
            "薪资待遇" => SALARY_OPTIONS,
            "结算方式" => SETTLEMENT_OPTIONS,
            "福利待遇" => return Err("鱼泡网暂不支持筛选：福利待遇（职位搜索页没有福利筛选）".to_string()),
            other => return Err(format!("鱼泡网暂不支持筛选：{other}")),
        };
        if !options.iter().any(|(k, _)| *k == trimmed) {
            let valid: Vec<&str> = options.iter().map(|(k, _)| *k).collect();
            return Err(format!(
                "鱼泡网{label}没有“{trimmed}”选项，可选：{}",
                valid.join("、")
            ));
        }
    }
    Ok(())
}

pub fn search_url(area: &str, keyword: &str, occ: &[String], salary: &str, settlement: &str) -> String {
    let occupation = if occ.is_empty() {
        "c0".to_string()
    } else {
        format!("c{}", occ.join("c"))
    };
    let mut seg = String::new();
    if !settlement.is_empty() {
        seg.push_str("p_");
        seg.push_str(settlement);
    }
    if !salary.is_empty() {
        seg.push_str("s_");
        seg.push_str(salary);
    }
    let path = if seg.is_empty() {
        format!("/topic/a{area}{occupation}/")
    } else {
        format!("/topic/a{area}{occupation}/{seg}/")
    };
    let mut url = Url::parse(&format!("https://www.yupao.com{path}")).expect("static base URL");
    url.query_pairs_mut().append_pair("keywords", keyword);
    url.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YupaoSearchState {
    pub area: String,
    pub occ: Vec<String>,
    pub settlement: String,
    pub salary: String,
    pub keyword: String,
}

pub fn search_state(url: &str) -> Option<YupaoSearchState> {
    let parts = Url::parse(url).ok()?;
    let host = parts.host_str()?;
    if parts.scheme() != "https" || !matches!(host, "www.yupao.com" | "yupao.com") || parts.port().is_some() {
        return None;
    }
    let cap = TOPIC_PATH_RE.captures(parts.path())?;
    let seg_str = cap.get(3).map(|m| m.as_str()).unwrap_or("");
    let seg = SEGMENT_RE.captures(seg_str)?;
    let raw_occs: Vec<String> = cap[2]
        .split('c')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();
    let occ = if raw_occs.len() == 1 && raw_occs[0] == "0" {
        Vec::new()
    } else {
        raw_occs
    };
    let mut keyword = String::new();
    if let Some(q) = parts.query() {
        for (k, v) in form_urlencoded::parse(q.as_bytes()) {
            if k == "keywords" {
                keyword = v.into_owned();
            }
        }
    }
    let settlement = seg.get(1).map(|m| m.as_str().to_string()).unwrap_or_default();
    let salary = match (seg.get(2), seg.get(3)) {
        (Some(lo), Some(hi)) => format!("{}_{}", lo.as_str(), hi.as_str()),
        _ => String::new(),
    };
    Some(YupaoSearchState {
        area: cap[1].to_string(),
        occ,
        settlement,
        salary,
        keyword,
    })
}

pub fn request_problem(req: &Value, wanted_keyword: &str, wanted_area: &str, wanted_occ: &[String], wanted_salary: &str, wanted_settlement: &str) -> Option<String> {
    let kw = req.get("keyword").and_then(|v| v.as_str()).unwrap_or("");
    if kw != wanted_keyword {
        return Some("鱼泡网列表接口的搜索关键词与本次任务不一致".to_string());
    }
    let areas: Vec<&str> = req
        .get("areas")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
        .unwrap_or_default();
    if areas != [wanted_area] && !(wanted_area == NATIONWIDE && areas.is_empty()) {
        return Some("鱼泡网列表接口的搜索地区与本次任务不一致".to_string());
    }
    let actual_occ: HashSet<_> = req.get("occ").and_then(Value::as_array)
        .into_iter().flatten().filter_map(Value::as_str).collect();
    if actual_occ != wanted_occ.iter().map(String::as_str).collect() {
        return Some("鱼泡网列表接口的工种条件与本次任务不一致".to_string());
    }
    if req.get("salary").and_then(|v| v.as_str()).unwrap_or("") != wanted_salary {
        return Some("鱼泡网列表接口的薪资条件与本次任务不一致".to_string());
    }
    if req.get("settlement").and_then(|v| v.as_str()).unwrap_or("") != wanted_settlement {
        return Some("鱼泡网列表接口的结算方式与本次任务不一致".to_string());
    }
    if let Some(others) = req.get("others").and_then(|v| v.as_array()).filter(|a| !a.is_empty()) {
        let names: Vec<&str> = others.iter().filter_map(|v| v.as_str()).collect();
        return Some(format!("鱼泡网列表接口带有未设置的筛选：{}", names.join("、")));
    }
    None
}

pub fn same_title(shown: &str, listed: &str) -> bool {
    let s = norm(shown);
    let l = norm(listed);
    let short = s.chars().count().min(l.chars().count());
    s == l || (short >= 4 && (s.starts_with(&l) || l.starts_with(&s)))
}

// ----- Inbox Reader (drops transmitType == 2 & TIPS = {"390.1", "932.0"}) -----

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct YupaoInboxItem {
    pub token: String,
    pub signature: String,
    pub job_id: String,
    pub name: String,
    pub turns: Vec<ImTurn>,
}

pub fn filter_inbox_conversations(
    conversations: &[Value],
    known_contacts: &HashMap<String, String>, // peer -> "yupao:<id>"
    delivered_job_ids: &HashSet<String>,
) -> Vec<YupaoInboxItem> {
    let mut out = Vec::new();
    for conv in conversations {
        let Some(peer) = conv.get("peer").and_then(|v| v.as_str()).filter(|p| !p.is_empty()) else {
            continue;
        };
        let raw_msgs = conv
            .get("messages")
            .and_then(|v| v.as_array())
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        let turns = im_messages(raw_msgs);
        let Some(last) = turns.last() else {
            continue;
        };
        if last.role != "user" {
            continue;
        }
        let job_id = if let Some(known) = known_contacts.get(peer) {
            known.clone()
        } else {
            let cid = card_job_id(raw_msgs);
            if cid.is_empty() || !NUMBER_RE.is_match(&cid) {
                continue;
            }
            let full = format!("yupao:{cid}");
            if !delivered_job_ids.contains(&full) {
                continue;
            }
            full
        };
        let sig = hex::encode(Sha256::digest(
            format!("{}|{}", last.id, last.content).as_bytes(),
        ));
        let nick = conv
            .get("nick")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("招聘方")
            .to_string();
        out.push(YupaoInboxItem {
            token: peer.to_string(),
            signature: sig,
            job_id,
            name: nick,
            turns,
        });
    }
    out
}

// ----- DOM / `__NEXT_DATA__` / Free-Chat / Attachment JS Scripts -----

pub const LOGIN_STATE_SCRIPT: &str = r#"(() => {
  const jar = {};
  for (const part of document.cookie.split(';')) {
    const index = part.indexOf('=');
    if (index > 0) jar[part.slice(0, index).trim()] = part.slice(index + 1).trim();
  }
  let token = jar.TOKEN || '';
  try { token = decodeURIComponent(token); } catch {}
  if (!token.replace(/^"+|"+$/g, '')) return 'signed-out';
  return jar.ROLE === '1' ? 'recruiter' : 'authenticated';
})()"#;

pub fn gate_state_script() -> String {
    let overlays = serde_json::to_string(OVERLAY_SELECTOR).expect("overlays JSON");
    let challenge = serde_json::to_string(CHALLENGE_SELECTOR).expect("challenge JSON");
    format!(
        r#"(() => {{
  const visible = n => !!(n && n.isConnected && n.getClientRects().length
    && getComputedStyle(n).visibility !== 'hidden' && getComputedStyle(n).display !== 'none');
  const overlays = [...document.querySelectorAll({overlays})]
    .filter(n => visible(n) && !n.parentElement?.closest({overlays}));
  return {{
    challenge: [...document.querySelectorAll({challenge})].some(visible),
    text: overlays.map(n => n.innerText || '').join('\n').slice(0, 20000),
  }};
}})()"#
    )
}

pub const NEXT_STATE_SCRIPT: &str = r#"(() => {
  const node = document.getElementById('__NEXT_DATA__');
  if (!node) return null;
  let data = null;
  try { data = JSON.parse(node.textContent || 'null'); } catch { return {error: '网页数据无法解析'}; }
  const props = data && data.props && data.props.pageProps;
  if (!props || typeof props !== 'object') return {error: '网页缺少页面数据'};
  const hidden = /tel|mobile|phone|token|sig|avatar|image|icon|hash|id.?user|user.?id|buried|request_id|backend_id|cookie|coord|latitude|longitude|(?:^|_)(?:lat|lng|lon|gps)(?:$|_)/i;
  const clean = (value, depth) => {
    if (depth > 8) return null;
    if (Array.isArray(value)) return value.slice(0, 200).map(v => clean(v, depth + 1));
    if (!value || typeof value !== 'object') return typeof value === 'string' ? value.slice(0, 20000) : value;
    const result = {};
    for (const [key, item] of Object.entries(value)) if (!hidden.test(key)) result[key] = clean(item, depth + 1);
    return result;
  };
  const pick = (source, keys) => Object.fromEntries(keys.filter(k => k in source).map(k => [k, source[k]]));
  const known = ['pageType', 'keywords', 'selAreaId', 'selAreaIds', 'listJob', 'pageSize', 'page', 'total',
    'isLogin', 'isLoadFinished', 'selJobId', 'jobInfo'];
  const named = ['ppJobInfo', 'ppQiYeInfo'];
  const object = value => value && typeof value === 'object' && !Array.isArray(value) ? value : {};
  const projected = pick(props, known);
  if ('ppJobInfo' in props) projected.ppJobInfo = pick(object(props.ppJobInfo), ['id', 'title', 'idCoBizId', 'desc', 'isEnd']);
  if ('ppQiYeInfo' in props) projected.ppQiYeInfo = pick(object(props.ppQiYeInfo), ['coBizId', 'name']);
  let detailIdentity = null;
  if (named.some(key => key in props)) {
    const visible = e => !!e && !!e.getClientRects().length
      && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none';
    const titles = [...document.body.querySelectorAll('h1')].filter(visible);
    const companies = [...document.body.querySelectorAll('.addjf .adead > p.adeae')].filter(visible);
    const path = /^\/zhaogong\/([0-9]+)(?:\/[A-Za-z0-9]+)?\.html$/.exec(location.pathname);
    const ownSite = location.protocol === 'https:' && ['www.yupao.com', 'yupao.com'].includes(location.hostname);
    detailIdentity = {jobId: ownSite && path ? path[1] : '',
      title: titles.length === 1 ? titles[0].innerText.trim() : '',
      company: companies.length === 1 ? companies[0].innerText.trim() : ''};
  }
  const extra = {};
  for (const [key, item] of Object.entries(props)) {
    if (known.includes(key) || named.includes(key) || hidden.test(key) || !item || typeof item !== 'object' || Array.isArray(item)) continue;
    if (('jobId' in item || 'id' in item) && ('title' in item || 'rawTitle' in item)) extra[key] = item;
  }
  const query = data.query && typeof data.query === 'object' ? data.query : {};
  return {
    page: String(data.page || ''),
    query: pick(query, ['keywords', 'urlPageType', 'urlAreaId', 'urlOccIdStr', 'urlPayment', 'urlSalary', 'urlWelfare', 'urlRegion']),
    props: clean(projected, 0),
    extra: clean(extra, 0),
    detailIdentity,
    filters: (Array.isArray(props.listDynamicFilters) ? props.listDynamicFilters : []).slice(0, 30).map(f => ({
      key: String((f && f.titleKey) || '').slice(0, 60),
      value: (Array.isArray(f && f.value) ? f.value : []).slice(0, 30)
        .map(v => v && typeof v === 'object' ? String(v.val ?? v.value ?? '') : String(v ?? '')),
    })),
  };
})()"#;

pub const SCROLL_STATE_SCRIPT: &str = r#"(() => {
  const visible = n => !!(n && n.getClientRects().length && getComputedStyle(n).visibility !== 'hidden');
  const right = document.getElementById('mainR');
  const job = /^\/zhaogong\/[0-9]+\/[A-Za-z0-9]+\.html$/;
  const links = [...document.querySelectorAll('a[href*="/zhaogong/"]')].filter(a => {
    try { return job.test(new URL(a.href).pathname) && !(right && right.contains(a)) && visible(a); }
    catch { return false; }
  });
  const all = links.map(a => a.getBoundingClientRect()).filter(r => r.width > 8 && r.height > 8);
  const boxes = all.filter(r => r.bottom > 8 && r.top < innerHeight - 8);
  const root = document.scrollingElement || document.documentElement;
  let scroller = root;
  for (let n = links[0]?.parentElement; n && n !== document.body && n !== root; n = n.parentElement) {
    const style = getComputedStyle(n);
    if (/(auto|scroll)/.test(style.overflowY) && n.scrollHeight > n.clientHeight + 2) { scroller = n; break; }
  }
  const box = boxes.length ? boxes[Math.floor(boxes.length / 2)] : all[all.length - 1];
  const y = boxes.length ? box.top + box.height / 2 : innerHeight / 2;
  return {
    point: box ? {x: Math.round(Math.max(8, box.left + Math.min(box.width / 2, 160))),
      y: Math.round(Math.max(8, Math.min(innerHeight - 8, y)))} : null,
    top: Math.round(scroller.scrollTop), height: Math.round(scroller.scrollHeight),
    view: Math.round(scroller === root ? innerHeight : scroller.clientHeight),
  };
})()"#;

const PAGE_PRELUDE: &str = r#"
const norm = v => String(v ?? '').replace(/[\u200b\ufeff]/g, '').replace(/\s+/g, ' ').trim();
const visible = n => {
  if (!n || !n.isConnected) return false;
  const style = getComputedStyle(n), rect = n.getBoundingClientRect();
  return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 1 && rect.height > 1;
};
const jobPath = /^\/zhaogong\/([0-9]+)(?:\/[A-Za-z0-9]+)?\.html$/;
const idOf = a => { try { return (jobPath.exec(new URL(a.href, location.href).pathname) || [])[1] || ''; } catch { return ''; } };
const editable = 'textarea, [contenteditable="true"], [contenteditable=""]';
const modalShown = () => [...document.querySelectorAll('.ant-modal-wrap, [aria-modal="true"]')]
  .some(n => visible(n) && !n.querySelector(editable));
const guard = Symbol.for('deliverdesk.actionGuard');
const block = (n) => n.addEventListener('click', event => {
  if (!n[guard]()) { event.preventDefault(); event.stopImmediatePropagation(); }
}, {capture: true, once: true});
"#;

// The server's initial payload can contain jobs no longer in the hydrated
// left column. Only return cards the user can still select on this search.
fn visible_card_ids_script() -> String {
    format!(
        r#"(() => {{
{PAGE_PRELUDE}
const right = document.getElementById('mainR');
if (!right || !visible(right) || !location.pathname.startsWith('/topic/')) return [];
return [...document.querySelectorAll('a[href*="/zhaogong/"]')]
  .filter(a => a.origin === location.origin && visible(a) && !right.contains(a))
  .map(idOf).filter(Boolean);
}})()"#
    )
}

// Modern two-column search keeps a single contact button in #mainR. Pin both
// the visible result and the selected detail. Never click a nearby result's CTA.
const SEARCH_CARD: &str = r#"
const right = document.getElementById('mainR');
const links = () => [...document.querySelectorAll('a[href*="/zhaogong/"]')]
  .filter(a => a.origin === location.origin && idOf(a) && visible(a));
const onList = () => location.protocol === 'https:' && location.hostname === 'www.yupao.com'
  && location.pathname.startsWith('/topic/') && right?.isConnected && visible(right);
const fail = reason => ({count:0,reason});
if (!onList() || !x.jobId || !x.title || !x.company) return fail('未能核对鱼泡网搜索结果及详情栏');
const exact = (n, value) => !!n && visible(n) && norm(n.innerText) === value;
const listLinks = () => links().filter(a => !right.contains(a) && idOf(a) === x.jobId);
const hits = listLinks();
if (hits.length === 0 && links().some(a => !right.contains(a))) {
  return {count:0,missing:true,reason:'鱼泡网列表更新后已不含此职位，未发起联系'};
}
if (hits.length !== 1) return fail('当前鱼泡网列表中没有唯一的目标职位卡片');
const anchor = hits[0], card = anchor.parentElement;
const company = box => [...box.querySelectorAll('a[href*="/qiye/"]')].some(a => a.origin === location.origin && exact(a,x.company));
const listOK = () => anchor.isConnected && listLinks()[0] === anchor && listLinks().length === 1
  && card?.contains(anchor) && !links().some(a => card.contains(a) && idOf(a)!==x.jobId)
  && [anchor,...anchor.querySelectorAll('*')].some(t => exact(t,x.title)) && company(card);
if (!listOK()) return fail('鱼泡网左侧卡片标题或公司与目标不符');
const selected = () => {
  const detail = links().filter(a => right.contains(a));
  const titles = [...right.querySelectorAll('h1')].filter(visible);
  return detail.length === 1 && idOf(detail[0]) === x.jobId
    && titles.length === 1 && exact(titles[0],x.title) && company(right);
};
if (!selected()) {
  if (!x.select) return fail('鱼泡网右侧详情的编号、标题或公司未对应目标卡片');
  if (modalShown() || card.tagName !== 'DIV' || !card.onclick
      || card.querySelector('button,[role="button"],textarea,input')
      || /免费聊|继续聊|聊一聊|电话联系|发送简历|立即申请/.test(norm(card.innerText)))
    return fail('无法安全选择鱼泡网左侧职位');
  // The title is a link to a separate public page. The surrounding row selects
  // the right-hand pane without navigating or initiating contact.
  card.click();
  return {selecting:true};
}
const labels = /^(免费聊|继续聊|聊一聊)$/;
const controls = () => [...right.querySelectorAll('*')].filter(n => visible(n) &&
  labels.test(norm(n.innerText)) && ![...n.children].some(c => labels.test(norm(c.innerText))));
const found = controls();
const info = links().find(a => right.contains(a) && idOf(a)===x.jobId)?.parentElement;
const paragraphs = [...(info?.children || [])].filter(n => visible(n) && !n.children.length &&
  n.tagName==='DIV' && norm(n.innerText).length>=40);
const description = paragraphs.length === 1 ? paragraphs[0].innerText.slice(0,20000) : '';
if (found.length!==1) return {shown:true,count:found.length,reason:found.length?'鱼泡网详情栏出现多个联系按钮':'',description};
const button=found[0];
const safe=()=>onList() && listOK() && selected() && controls().length===1 && controls()[0]===button
  && exact(button,'免费聊') && !modalShown() && !button.closest('a[href], [disabled], [aria-disabled="true"]');
if(x.arm && safe()){
  button[guard]=safe;
  const attempt = {token:x.token,clicked:false};
  window[Symbol.for('kura.yupao.freeChatAttempt')] = attempt;
  button.addEventListener('click', ev => {
    if (!safe()) { ev.preventDefault(); ev.stopImmediatePropagation(); return; }
    attempt.clicked=true;
  },{capture:true,once:true});
  button.setAttribute('data-kura-yupao-chat', x.token);
}
return {shown:true,count:1,text:norm(button.innerText),titled:true,modal:modalShown(),panel:true,description};
"#;

pub fn card_script(target: &Value) -> String {
    format!("(() => {{\n{PAGE_PRELUDE}\nconst x = {target};\n{SEARCH_CARD}\n}})()")
}

pub fn select_card_script(target: &Value) -> String {
    let mut x = target.clone();
    x["select"] = json!(true);
    card_script(&x)
}

fn resume_button_script(job: &Job, token: &str) -> String {
    let t = serde_json::to_string(&json!({
        "jobId": job.job_id.trim_start_matches("yupao:"), "token":token,
        "title":norm(&job.title), "company":norm(&job.company)
    }))
    .expect("target JSON");
    format!(
        "(() => {{\n{PAGE_PRELUDE}\nconst x = {t};\nconst here = () => location.origin === 'https://www.yupao.com' && (jobPath.exec(location.pathname) || [])[1] === x.jobId && [...document.querySelectorAll('h1')].filter(e=>visible(e) && norm(e.innerText)===x.title).length===1 && [...document.querySelectorAll('a[href*=\"/qiye/\"]')].some(a=>visible(a) && a.origin===location.origin && norm(a.innerText)===x.company);\nconst found = [...document.querySelectorAll('*')].filter(n => visible(n) && norm(n.innerText) === '发送简历' && ![...n.children].some(c => norm(c.innerText) === '发送简历')).filter(n => {{ const a = n.closest('a[href*=\"/zhaogong/\"]'); return !a || idOf(a) === x.jobId; }});\nif (found.length !== 1 || !here()) return {{count: here() ? found.length : 0, modal: modalShown()}};\nconst button = found[0];\nbutton[guard] = () => button.isConnected && visible(button) && norm(button.innerText) === '发送简历' && here() && !modalShown();\nblock(button);\nbutton.setAttribute('data-kura-yupao-resume', x.token);\nreturn {{count: 1, modal: modalShown()}};\n}})()"
    )
}

pub fn arm_attachment_script(token: &str) -> String {
    let t = serde_json::to_string(&json!({ "token": token })).expect("target JSON");
    format!(
        "(() => {{\n{PAGE_PRELUDE}\nconst x = {t};\nconst shells = '.ant-modal-wrap, [role=\"dialog\"], [aria-modal=\"true\"]';\nconst found = [...document.querySelectorAll(shells)].filter(d => visible(d) && !d.parentElement?.closest(shells) && /附件简历|选择简历/.test(norm(d.innerText)));\nif (found.length !== 1) return {{ok: false, shown: found.length > 0, reason: '没有唯一的选择附件简历窗口'}};\nconst w = found[0];\nconst chosen = n => /(^|\\s)(is-checked|is-active|active|selected|checked|ant-radio-wrapper-checked|ant-radio-checked)(\\s|$)/.test(n.className || '') || n.getAttribute('aria-checked') === 'true' || n.checked === true;\nconst candidates = [...w.querySelectorAll('.ant-radio-wrapper, [role=\"radio\"], input[type=\"radio\"], [class*=\"resume-item\"], [class*=\"resumeItem\"], [class*=\"file-item\"], [class*=\"fileItem\"]')];\nconst top = list => list.filter(n => !list.some(o => o !== n && o.contains(n)));\nconst items = top(candidates), selected = top(candidates.filter(chosen));\nif (selected.length !== 1) return {{ok: false, shown: true, reason: '未识别到唯一选中的附件简历'}};\nlet row = selected[0];\nwhile (row.parentElement && row.parentElement !== w && !items.some(item => !item.contains(selected[0]) && row.parentElement.contains(item))) row = row.parentElement;\nif (items.length !== 1 && !norm(row.innerText).includes('默认')) return {{ok: false, shown: true, reason: '选中的附件简历不是网站标记的默认简历'}};\nconst buttons = [...w.querySelectorAll('button, [role=\"button\"]')].filter(n => visible(n) && /^(确\\s*定|确\\s*认|发\\s*送|确认发送)$/.test(norm(n.innerText)));\nif (buttons.length !== 1) return {{ok: false, shown: true, reason: '没有唯一的确认按钮'}};\nconst marked = selected[0], button = buttons[0];\nbutton[guard] = () => w.isConnected && visible(w) && marked.isConnected && chosen(marked) && top(candidates.filter(n => n.isConnected && chosen(n))).length === 1;\nblock(button);\nbutton.setAttribute('data-kura-yupao-attachment', x.token);\nreturn {{ok: true, shown: true, reason: ''}};\n}})()"
    )
}

pub const CLOSE_DRAWER_SCRIPT: &str = r#"(() => {
  const visible = n => { if (!n || !n.isConnected) return false; const style = getComputedStyle(n), rect = n.getBoundingClientRect(); return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 1 && rect.height > 1; };
  const editable = 'textarea, [contenteditable="true"], [contenteditable=""]';
  const guard = Symbol.for('deliverdesk.actionGuard');
  const editors = root => [...root.querySelectorAll(editable)].filter(visible);
  const drawers = [...document.querySelectorAll('.ant-drawer-open, .ant-drawer-content-wrapper, [class*="drawer"]')].filter(d => visible(d) && editors(d).length);
  const top = drawers.filter(d => !drawers.some(o => o !== d && o.contains(d)));
  if (top.length !== 1) return {found: top.length > 0, token: ''};
  const root = top[0];
  const closeButtons = () => [...new Set([...root.querySelectorAll(
    '.ant-drawer-close, [aria-label="Close"], [aria-label="关闭"], [class*="close"]'
  )].map(n => n.closest('button,[role="button"],.ant-drawer-close') || n)
    .filter(n => root.contains(n) && visible(n) && !n.closest('a[href], [disabled], [aria-disabled=true]')
      && n.getBoundingClientRect().width < 80 && n.getBoundingClientRect().height < 80))];
  const found = closeButtons();
  if (found.length !== 1) return {found: true, token: '', count:found.length};
  const intact=()=>editors(root).length === 1 && ![...root.querySelectorAll(editable)]
    .some(e => String(e.value ?? e.innerText ?? '').replace(/[\u200b\ufeff]/g,'').trim());
  if(!intact()) return {found:true,token:'',draft:true};
  const token = crypto.randomUUID();
  found[0][guard] = () => found[0].isConnected && visible(found[0]) && top[0].contains(found[0])
    && closeButtons().length === 1 && closeButtons()[0] === found[0] && intact();
  found[0].setAttribute('data-kura-yupao-close', token);
  return {found: true, token};
})()"#;

// ----- PlatformAdapter Implementation -----

use std::sync::Arc;

use async_trait::async_trait;
use kura_types::{
    BrowserDriver, CaptureEvent, ChatMessage, Config, ConversationData, InboxEntry, Job,
    KuraError, MessageMode, PageHandle, Platform, PlatformAdapter, SendResult,
    SendStatus,
};
use rand::Rng;
use tokio::sync::Mutex;

use crate::job58_im::input_ready_script;
use crate::yupao_im::{
    arm_editor_script, arm_send_script, chat_url, editor_text_script, identity_script,
    peer_of,
};

pub const CAPTURE_CHANNEL: &str = "yupao";

#[derive(Debug, Clone, Default)]
struct YupaoRow {
    job_id: String,
    biz_id: String,
    title: String,
    company: String,
    salary: String,
    location: String,
    experience: String,
    education: String,
    tags: Vec<String>,
    benefits: Vec<String>,
    description: String,
    recruiter: String,
    ended: bool,
    posted: bool,
    is_im: bool,
    is_look: bool,
}

#[derive(Default)]
struct YupaoRuntime {
    search_keyword: String,
    expected_area: String,
    expected_occ: Vec<String>,
    expected_salary: String,
    expected_settlement: String,
    target_url: String,
    rows: Vec<YupaoRow>,
    row_index: HashMap<String, usize>,
    details: HashMap<String, Value>,
    contacts: Vec<ContactEvent>,
    risk: Option<RiskSignal>,
    halted_reason: Option<String>,
    detail_opened_at: Option<tokio::time::Instant>,
    seq: usize,
    pages_seen: usize,
    pinned_reply: Option<(String, String, String)>,
}

/// 鱼泡直聘 (Yupao) adapter implementing `PlatformAdapter` (`is_list_bound = true`, free-chat ONLY).
pub struct YupaoAdapter {
    driver: Option<Arc<dyn BrowserDriver>>,
    state: Mutex<YupaoRuntime>,
}

impl Default for YupaoAdapter {
    fn default() -> Self {
        Self::new(None)
    }
}

impl YupaoAdapter {
    pub fn new(driver: Option<Arc<dyn BrowserDriver>>) -> Self {
        Self {
            driver,
            state: Mutex::new(YupaoRuntime::default()),
        }
    }


    async fn sync_captures(&self, page: &dyn PageHandle) -> Result<(), KuraError> {
        let after = { self.state.lock().await.seq as u64 };
        let events: Vec<CaptureEvent> = page.read_capture(CAPTURE_CHANNEL, after).await?;
        let mut st = self.state.lock().await;
        for ev in events {
            let seq = ev.seq as usize;
            if seq > st.seq {
                st.seq = seq;
            }
            if ev.kind == "yupao" {
                // CaptureHub supplies normalized pages and receipts together in a single event.
                if let Some(risk) = ev.payload.get("risk").filter(|v| !v.is_null()) {
                    let signal: RiskSignal = serde_json::from_value(risk.clone())
                        .map_err(|_| KuraError::NeedsAttention("鱼泡网安全状态无法确认，已停止".into()))?;
                    if signal.stop {
                        st.halted_reason = Some(stop_note(&signal));
                        st.risk = Some(signal);
                        return Err(KuraError::NeedsAttention(st.halted_reason.clone().unwrap_or_default()));
                    }
                }
                for detail in ev.payload["details"].as_array().into_iter().flatten() {
                    if let Some(id) = detail["jobId"].as_str() {
                        st.details.insert(format!("yupao:{id}"), detail.clone());
                    }
                }
                for item in ev.payload["contacts"].as_array().into_iter().flatten() {
                    let receipt: ContactEvent = serde_json::from_value(item.clone())
                        .map_err(|_| KuraError::LayoutChanged("鱼泡网沟通回执格式不正确".into()))?;
                    if receipt.seq > after as usize {
                        st.contacts.push(receipt);
                    }
                }
                let excess = st.contacts.len().saturating_sub(200);
                st.contacts.drain(..excess);
                for batch in ev.payload["pages"].as_array().into_iter().flatten() {
                    if batch["code"].as_i64() != Some(0) {
                        continue;
                    }
                    if request_problem(&batch["conditions"], &st.search_keyword, &st.expected_area,
                        &st.expected_occ, &st.expected_salary, &st.expected_settlement).is_some() {
                        continue;
                    }
                    st.pages_seen += 1;
                    for item in batch["items"].as_array().into_iter().flatten() {
                        let string = |key: &str| item[key].as_str().unwrap_or_default().to_owned();
                        let job_id = string("jobId");
                        if job_id.is_empty() || !job_id.bytes().all(|b| b.is_ascii_digit()) {
                            continue;
                        }
                        let key = format!("yupao:{job_id}");
                        let row = YupaoRow {
                            job_id,
                            biz_id: string("bizId"),
                            title: plain(&string("title"), 500),
                            company: norm(&string("company")),
                            salary: string("salary"),
                            location: string("address"),
                            description: plain(&string("description"), 20000),
                            recruiter: string("recruiter"),
                            ended: item["ended"].as_bool().unwrap_or_default(),
                            is_im: item["isIm"].as_bool().unwrap_or_default(),
                            is_look: item["isLook"].as_bool().unwrap_or_default(),
                            tags: item["tags"].as_array().into_iter().flatten()
                                .filter_map(|t| t["name"].as_str().map(norm)).collect(),
                            ..Default::default()
                        };
                        if let Some(&idx) = st.row_index.get(&key) {
                            st.rows[idx] = row;
                        } else {
                            let idx = st.rows.len();
                            st.row_index.insert(key, idx);
                            st.rows.push(row);
                        }
                    }
                }
                continue;
            }
            let path = ev
                .payload
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if let Some(sig) = extract_signal(path, &ev.payload) {
                if sig.stop && st.risk.is_none() {
                    st.halted_reason = Some(stop_note(&sig));
                    st.risk = Some(sig);
                }
            }
            match ev.kind.as_str() {
                "search" | "list" => {
                    st.pages_seen += 1;
                    if let Some(items) = ev
                        .payload
                        .get("data")
                        .and_then(|d| d.get("list"))
                        .and_then(|l| l.as_array())
                    {
                        for raw in items {
                            let jid = raw
                                .get("jobId")
                                .map(|v| match v {
                                    Value::String(s) => s.clone(),
                                    Value::Number(n) => n.to_string(),
                                    _ => String::new(),
                                })
                                .unwrap_or_default();
                            if jid.is_empty() {
                                continue;
                            }
                            let biz = raw
                                .get("jobBizId")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let title = plain(raw.get("title").and_then(|v| v.as_str()).unwrap_or(""), 500);
                            let company = norm(
                                raw.get("companyInfo")
                                    .and_then(|c| c.get("enterpriseName").or_else(|| c.get("brandName")))
                                    .and_then(|v| v.as_str())
                                    .unwrap_or(""),
                            );
                            let description = raw
                                .get("seo")
                                .and_then(|s| s.get("detail"))
                                .or_else(|| raw.get("detail"))
                                .and_then(|v| v.as_str())
                                .map(|s| plain(s, 20000))
                                .unwrap_or_default();
                            let row = YupaoRow {
                                job_id: jid.clone(),
                                biz_id: biz,
                                title,
                                company,
                                salary: raw
                                    .get("showPerfect")
                                    .and_then(|s| s.get("salary"))
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string(),
                                location: raw
                                    .get("address")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string(),
                                description,
                                ended: raw
                                    .get("isEnd")
                                    .and_then(|e| e.get("code"))
                                    .and_then(|v| v.as_i64())
                                    == Some(2),
                                is_im: raw.get("isIm").and_then(|v| v.as_bool()) == Some(true),
                                is_look: raw.get("isLook").and_then(|v| v.as_bool()) == Some(true),
                                ..Default::default()
                            };
                            let key = format!("yupao:{jid}");
                            if let Some(&idx) = st.row_index.get(&key) {
                                if !row.description.is_empty() && st.rows[idx].description.is_empty() {
                                    st.rows[idx] = row;
                                }
                            } else {
                                let idx = st.rows.len();
                                st.row_index.insert(key, idx);
                                st.rows.push(row);
                            }
                        }
                    }
                }
                "precheck" | "call" | "init" | "email" | "attach" => {
                    let job_id = ev
                        .payload
                        .get("jobId")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let data = ev.payload.get("data");
                    let dialog = data
                        .and_then(|d| d.get("dialogData"))
                        .and_then(|dd| dd.get("dialogIdentify"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let contact = ContactEvent {
                        seq,
                        kind: ev.kind,
                        job_id,
                        post_type: ev.payload.get("postType").and_then(|v| v.as_i64()),
                        code: ev.payload.get("code").and_then(|v| v.as_i64()),
                        dialog,
                        message: ev
                            .payload
                            .get("message")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        call_tel: data
                            .and_then(|d| d.get("callTel"))
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                        conversation_id: data
                            .and_then(|d| d.get("conversationId"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        count: ev.payload.get("count").and_then(|v| v.as_i64()),
                    };
                    st.contacts.push(contact);
                    if st.contacts.len() > 200 {
                        let drop_n = st.contacts.len() - 200;
                        st.contacts.drain(0..drop_n);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    async fn check_risk(&self, page: &dyn PageHandle) -> Result<(), KuraError> {
        self.sync_captures(page).await?;
        let st = self.state.lock().await;
        if let Some(ref reason) = st.halted_reason {
            return Err(KuraError::NeedsAttention(reason.clone()));
        }
        Ok(())
    }

    async fn gate(&self, page: &dyn PageHandle, allow_login: bool) -> Result<Value, KuraError> {
        if page.is_closed().await {
            return Err(KuraError::NeedsAttention(
                "鱼泡网页面已关闭，请打开求职浏览器".into(),
            ));
        }
        let url_str = page.url().await?;
        if let Ok(url) = Url::parse(&url_str) {
            let host = url.host_str().unwrap_or("");
            if !host.is_empty() && !matches!(host, "www.yupao.com" | "yupao.com") {
                return Err(KuraError::NeedsAttention(
                    "页面已离开鱼泡网，请检查求职浏览器".into(),
                ));
            }
            if url.path().starts_with("/safe/verify") {
                return Err(KuraError::NeedsAttention(VERIFY_MSG.into()));
            }
        }
        self.check_risk(page).await?;
        if allow_login {
            return Ok(json!({}));
        }
        let state = page.evaluate(&gate_state_script()).await?;
        if state.get("challenge").and_then(|v| v.as_bool()) == Some(true) {
            return Err(KuraError::NeedsAttention(SLIDER_MSG.into()));
        }
        let text = state.get("text").and_then(|v| v.as_str()).unwrap_or("");
        if let Some(m) = GATE_TEXT_RE.find(text) {
            let clip: String = m.as_str().chars().take(100).collect();
            return Err(KuraError::NeedsAttention(format!(
                "鱼泡网暂停操作：{clip}{STOPPED}"
            )));
        }
        Ok(state)
    }

    async fn warm_up(&self, page: &dyn PageHandle, config: &Config) -> Result<(), KuraError> {
        let (low, high) = config.run.job_delay;
        if high <= 0.0 {
            return Ok(());
        }
        let cur = page.url().await?;
        let on_yupao = Url::parse(&cur)
            .ok()
            .and_then(|u| u.host_str().map(|s| s.to_string()))
            .is_some_and(|h| matches!(h.as_str(), "www.yupao.com" | "yupao.com"));
        if !on_yupao {
            page.goto(HOME_URL).await?;
        }
        page.show().await?;
        let shown = page
            .evaluate("(performance.now() / 1000)")
            .await?
            .as_f64()
            .unwrap_or(0.0);
        let target_dwell = MIN_DWELL_SECS.max(rand::thread_rng().gen_range(low..=high));
        let remaining = (target_dwell - shown).max(VISIBLE_DWELL_SECS);
        tokio::time::sleep(std::time::Duration::from_secs_f64(remaining)).await;
        let _ = self.gate(page, false).await?;
        Ok(())
    }

    /// Perform up to `BURSTS` (10) human wheel bursts of 3–5 ticks over the list.
    pub async fn scroll_next_bursts(&self, page: &dyn PageHandle) -> Result<bool, KuraError> {
        let initial_pages = self.state.lock().await.pages_seen;
        for _ in 0..BURSTS {
            let scroll = page.evaluate(SCROLL_STATE_SCRIPT).await?;
            let (Some(x), Some(y)) = (
                scroll.get("point").and_then(|p| p.get("x")).and_then(|v| v.as_f64()),
                scroll.get("point").and_then(|p| p.get("y")).and_then(|v| v.as_f64()),
            ) else {
                return Err(KuraError::LayoutChanged(
                    "鱼泡网结果列表不在可视区域，无法滚动加载下一页".into(),
                ));
            };
            let ticks = rand::thread_rng().gen_range(3..=5);
            for _ in 0..ticks {
                let delta = [100.0, 100.0, 120.0, 125.0][rand::thread_rng().gen_range(0..4)];
                page.wheel(x, y, 0.0, delta).await?;
                let pause_ms = rand::thread_rng().gen_range(60..=180);
                tokio::time::sleep(std::time::Duration::from_millis(pause_ms)).await;
            }
            self.sync_captures(page).await?;
            if self.state.lock().await.pages_seen > initial_pages {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn enforce_detail_gap(&self, config: &Config) -> Result<(), KuraError> {
        let (low, high) = config.run.job_delay;
        if high <= 0.0 {
            return Ok(());
        }
        let min_gap = MIN_DETAIL_GAP_SECS.max(low);
        let max_gap = MIN_DETAIL_GAP_SECS.max(high);
        let gap = rand::thread_rng().gen_range(min_gap..=max_gap);
        let last = self.state.lock().await.detail_opened_at;
        if let Some(prev) = last {
            let elapsed = prev.elapsed().as_secs_f64();
            if elapsed < gap {
                tokio::time::sleep(std::time::Duration::from_secs_f64(gap - elapsed)).await;
            }
        }
        self.state.lock().await.detail_opened_at = Some(tokio::time::Instant::now());
        Ok(())
    }

    /// Opt-in `发送简历` after an established free chat (single or preselected default attachment only).
    async fn send_resume_opt_in(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<SendResult, KuraError> {
        if !config.message.yupao_send_resume
            || job.platform != Platform::Yupao
            || job.company.trim().is_empty()
            || job.company == NO_COMPANY
            || job.title.trim().is_empty()
            || !job
                .extra
                .get("conversationId")
                .and_then(Value::as_str)
                .is_some_and(|s| !peer_of(s).is_empty())
            || !kura_types::models::canonical_job_url(&job.url)
                .is_ok_and(|(id, _)| id == job.job_id)
        {
            return Err(KuraError::ContactNotStarted(
                "鱼泡网未确认附件授权或新建会话，未发送附件".into(),
            ));
        }
        if !page.reset_capture(CAPTURE_CHANNEL).await? {
            return Err(KuraError::ContactNotStarted(
                "鱼泡网无法读取附件回执，未发送".into(),
            ));
        }
        page.goto(&job.url).await?;
        let job_num = job.job_id.trim_start_matches("yupao:");
        let tok = uuid::Uuid::new_v4().simple().to_string();
        let until = tokio::time::Instant::now()
            + std::time::Duration::from_secs(config.browser.timeout_seconds.min(8) as u64);
        let btn = loop {
            self.gate(page, false).await?;
            if let Some(detail) = self.state.lock().await.details.get(&job.job_id) {
                if detail["posted"] == true || detail["ended"] == true {
                    return Err(KuraError::ContactNotStarted(
                        "鱼泡网职位已投递或已结束，未发送附件".into(),
                    ));
                }
            }
            let state = page.evaluate(&resume_button_script(job, &tok)).await?;
            if state["count"] == 1 || state["modal"] == true || tokio::time::Instant::now() >= until
            {
                break state;
            }
            tokio::time::sleep(std::time::Duration::from_millis(220)).await;
        };
        if btn.get("count").and_then(|v| v.as_u64()) != Some(1) {
            return Err(KuraError::ContactNotStarted(
                "鱼泡网详情页没有唯一可用的“发送简历”按钮，未发送简历".into(),
            ));
        }
        if btn.get("modal").and_then(|v| v.as_bool()) == Some(true) {
            return Err(KuraError::ContactNotStarted(
                "鱼泡网详情页有未关闭的弹窗，未发送简历".into(),
            ));
        }
        let mark = self.state.lock().await.seq;
        crate::click_selector(page, &format!("[data-kura-yupao-resume=\"{tok}\"]"))
            .await?;

        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs(config.browser.timeout_seconds as u64);
        let mut chosen = false;
        while tokio::time::Instant::now() < deadline {
            self.sync_captures(page).await?;
            let final_poll = tokio::time::Instant::now() >= deadline;
            let (problem, outcome, attach_count) = {
                let st = self.state.lock().await;
                let evs: Vec<ContactEvent> = st
                    .contacts
                    .iter()
                    .filter(|c| c.seq > mark)
                    .cloned()
                    .collect();
                let count = evs
                    .iter()
                    .rev()
                    .find(|e| e.kind == "attach")
                    .and_then(|e| e.count);
                (
                    attach_problem(&evs),
                    contact_outcome(&evs, job_num, true, final_poll),
                    count,
                )
            };
            if !problem.is_empty() {
                return Ok(SendResult::new(
                    SendStatus::NotSent,
                    format!("{problem}；Kura 未处理网站的上传窗口"),
                    None,
                ));
            }
            if let Some(o) = outcome {
                if o.stop {
                    return Err(KuraError::NeedsAttention(o.note));
                }
                let status = o
                    .status
                    .parse::<SendStatus>()
                    .unwrap_or(SendStatus::Unknown);
                return Ok(SendResult::new(status, o.note, None));
            }
            let gstate = self.gate(page, false).await?;
            if is_paid_popup_text(gstate.get("text").and_then(|v| v.as_str()).unwrap_or("")) {
                return Err(KuraError::NeedsAttention(format!(
                    "鱼泡网弹出付费或扣次确认窗口；{PAID_NOTE}"
                )));
            }
            if !chosen && attach_count.is_some_and(|c| c >= 1) {
                let atok = uuid::Uuid::new_v4().simple().to_string();
                let armed = page.evaluate(&arm_attachment_script(&atok)).await?;
                if armed.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                    crate::click_selector(page, &format!("[data-kura-yupao-attachment=\"{atok}\"]"))
                        .await?;
                    chosen = true;
                } else if armed["shown"] == true {
                    let reason = armed
                        .get("reason")
                        .and_then(|v| v.as_str())
                        .unwrap_or("未识别到默认附件简历");
                    return Ok(SendResult::new(
                        SendStatus::NotSent,
                        format!("鱼泡网附件选择受阻，{reason}，未代为选择或确认"),
                        None,
                    ));
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        Ok(SendResult::new(
            SendStatus::Unknown,
            "已点击发送简历，但未读到明确回执；结果待核对，不会自动重发",
            None,
        ))
    }

    async fn open_chat(
        &self, page: &dyn PageHandle, job: &Job, conv: &str, config: &Config, sending: bool,
    ) -> Result<Value,KuraError> {
        if peer_of(conv).is_empty() {
            return Err(KuraError::ConversationChanged("无法核对鱼泡会话".into()));
        }
        let pinned = self.state.lock().await.pinned_reply.clone();
        let reuse = pinned
            .as_ref()
            .is_some_and(|(id, p, _)| id == &job.job_id && p == page.id());
        if !reuse {
            if !page.reset_capture(CAPTURE_CHANNEL).await? {
                return Err(KuraError::ConversationChanged("无法核对鱼泡会话".into()));
            }
            page.goto(&chat_url(conv))
                .await
                .map_err(|_| KuraError::LayoutChanged("鱼泡网会话加载失败".into()))?;
        }
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs(config.browser.timeout_seconds.min(15) as u64);
        let mut issue = "未取得该职位的会话信息".to_owned();
        loop {
            self.gate(page, false).await?;
            let data = page.read_capture(CAPTURE_CHANNEL, 0).await?;
            let last = data
                .iter()
                .flat_map(|ev| ev.payload["contacts"].as_array().into_iter().flatten())
                .rfind(|r| r["kind"] == "chat");
            if let Some(info) = last {
                if info["conversationId"] != conv || info["code"] != 0 ||
                    info["jobId"] != job.job_id.trim_start_matches("yupao:") {
                    return Err(KuraError::ConversationChanged("鱼泡会话与目标职位编号不一致".into()));
                }
                if sending && info["send"] != true {
                    return Err(KuraError::ConversationChanged("平台未确认此会话可以发送文字".into()));
                }
                let names: Vec<&str> = [info["name"].as_str().unwrap_or_default(),info["remark"].as_str().unwrap_or_default(),
                    job.recruiter.split(" · ").next().unwrap_or_default()].into_iter()
                    .filter(|s| s.trim().chars().count() >= 2).collect();
                let target = json!({"conversation":conv,"names":names,"title":norm(&job.title)});
                let identity = page.evaluate(&identity_script(&target)).await?;
                if identity["reason"] == "" {
                    return Ok(target);
                }
                issue = identity["reason"].as_str().unwrap_or("会话未就绪").to_owned();
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(KuraError::ConversationChanged(format!("鱼泡网{issue}")));
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    }

    /// If the process stopped between a contact click and saving its receipt,
    /// inspect the site's own conversation list. Names alone never identify a job.
    async fn find_existing_conversation(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<Option<String>, KuraError> {
        if !page.reset_capture(CAPTURE_CHANNEL).await? {
            return Ok(None);
        }
        page.goto("https://www.yupao.com/chat/").await?;
        let end = tokio::time::Instant::now()
            + std::time::Duration::from_secs(config.browser.timeout_seconds.min(7) as u64);
        let num = job.job_id.trim_start_matches("yupao:");
        loop {
            self.gate(page, false).await?;
            let mut ids = HashSet::new();
            let mut loaded = false;
            for event in page.read_capture(CAPTURE_CHANNEL, 0).await? {
                for list in event.payload["contacts"].as_array().into_iter().flatten() {
                    if list["kind"] != "convs" || list["code"] != 0 {
                        continue;
                    }
                    loaded = true;
                    for item in list["items"].as_array().into_iter().flatten() {
                        if item["jobId"] != num {
                            continue;
                        }
                        if let Some(id) = item["conversationId"].as_str() {
                            let peer = peer_of(id);
                            if !peer.is_empty() && item["peer"] == peer {
                                ids.insert(id.to_owned());
                            }
                        }
                    }
                }
            }
            if loaded {
                return Ok(if ids.len() == 1 {
                    ids.into_iter().next()
                } else {
                    None
                });
            }
            if tokio::time::Instant::now() >= end {
                return Ok(None);
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    }

    async fn verify_chat(
        &self, page: &dyn PageHandle, job: &Job, conv: &str, text: &str, config: &Config,
    ) -> Result<SendResult, KuraError> {
        let mut target = self.open_chat(page, job, conv, config, false).await?;
        target["text"] = json!(outgoing(text));
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs(config.browser.timeout_seconds.min(8) as u64);
        while tokio::time::Instant::now() < deadline {
            self.gate(page, false).await?;
            let result = page.evaluate(&crate::yupao_im::receipt_script(&target)).await?;
            if result["matching"] == 1 && result["saved"] == true {
                return Ok(SendResult::new(
                    SendStatus::Sent,
                    "鱼泡网重新打开同一职位会话，确认己方文字原文和送达回执",
                    Some(outgoing(text)),
                ));
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        Ok(SendResult::new(SendStatus::Partial,
            "已建立会话，未核实鱼泡网招呼原文与送达回执，不会自动重发", None))
    }

    fn ingest_next_data(&self, state: &Value, rt: &mut YupaoRuntime) {
        let Some(listed) = state
            .get("props")
            .and_then(|p| p.get("listJob"))
            .and_then(|v| v.as_array())
        else {
            return;
        };
        for item in listed {
            let jid = item
                .get("id")
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => String::new(),
                })
                .unwrap_or_default();
            if jid.is_empty() {
                continue;
            }
            let biz = item
                .get("jobBizId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let tags: Vec<String> = item
                .get("tags")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|t| t.as_str().map(norm))
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let ended = item.get("isEnd").and_then(|v| v.as_bool()) == Some(true);
            let row = YupaoRow {
                job_id: jid.clone(),
                biz_id: biz,
                title: plain(item.get("title").and_then(|v| v.as_str()).unwrap_or(""), 500),
                company: plain(
                    item.get("username").and_then(|v| v.as_str()).unwrap_or(""),
                    250,
                ),
                salary: plain(item.get("salary").and_then(|v| v.as_str()).unwrap_or(""), 100),
                location: plain(
                    item.get("address").and_then(|v| v.as_str()).unwrap_or(""),
                    200,
                ),
                tags,
                ended,
                ..Default::default()
            };
            let key = format!("yupao:{jid}");
            if !rt.row_index.contains_key(&key) {
                let idx = rt.rows.len();
                rt.row_index.insert(key, idx);
                rt.rows.push(row);
            }
        }
    }
}

#[async_trait]
impl PlatformAdapter for YupaoAdapter {
    fn platform(&self) -> Platform {
        Platform::Yupao
    }

    fn is_list_bound(&self) -> bool {
        true
    }

    async fn ensure_logged_in(
        &self,
        page: &dyn PageHandle,
        timeout_secs: u32,
    ) -> Result<(), KuraError> {
        let check = |s: &str| match s {
            "authenticated" => Ok(true),
            "recruiter" => Err(KuraError::NeedsAttention(ROLE_ERROR.into())),
            _ => Ok(false),
        };
        let state = page.evaluate(LOGIN_STATE_SCRIPT).await?;
        if check(state.as_str().unwrap_or("unknown"))? {
            return Ok(());
        }
        page.goto(HOME_URL).await?;
        for _ in 0..12 {
            let s = page.evaluate(LOGIN_STATE_SCRIPT).await?;
            if check(s.as_str().unwrap_or("unknown"))? {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        page.show().await?;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(timeout_secs as u64);
        while tokio::time::Instant::now() < deadline {
            self.gate(page, true).await?;
            let s = page.evaluate(LOGIN_STATE_SCRIPT).await?;
            if check(s.as_str().unwrap_or("unknown"))? {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        Err(KuraError::NeedsAttention(
            "等待鱼泡网登录超时，请在求职浏览器点击“登录”，使用微信扫码或手机验证码登录".into(),
        ))
    }

    async fn search(
        &self,
        page: &dyn PageHandle,
        config: &Config,
        keyword: &str,
    ) -> Result<(), KuraError> {
        let filters: HashMap<String, String> = config
            .search
            .filters
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mode_str = match config.message.mode {
            MessageMode::Platform => "platform",
            MessageMode::Custom => "custom",
            MessageMode::Ai => "ai",
        };
        validate_yupao_conditions(
            &config.search.city,
            mode_str,
            &config.message.template,
            &filters,
        )
        .map_err(KuraError::Config)?;
        let district = filters
            .get(YUPAO_DISTRICT)
            .map(|s| s.trim())
            .filter(|s| !YUPAO_UNSET.contains(s))
            .unwrap_or("");
        let (area, _) =
            resolve_area(&config.search.city, district).map_err(|e| KuraError::NeedsAttention(e.to_string()))?;
        let occ = filters
            .get(YUPAO_OCCUPATION)
            .filter(|v| !YUPAO_UNSET.contains(&v.trim()))
            .map(|v| yupao_occupations(v))
            .transpose()
            .map_err(KuraError::Config)?
            .unwrap_or_default();
        let salary = filters
            .get("薪资待遇")
            .and_then(|v| SALARY_OPTIONS.iter().find(|(k, _)| *k == v.trim()).map(|(_, c)| *c))
            .unwrap_or("");
        let settlement = filters
            .get("结算方式")
            .and_then(|v| SETTLEMENT_OPTIONS.iter().find(|(k, _)| *k == v.trim()).map(|(_, c)| *c))
            .unwrap_or("");
        let target = search_url(&area, keyword, &occ, salary, settlement);
        self.warm_up(page, config).await?;
        if !page.reset_capture(CAPTURE_CHANNEL).await? {
            return Err(KuraError::LayoutChanged(
                "无法读取鱼泡网接口数据，未开始搜索；请重新打开求职浏览器后重试".into(),
            ));
        }
        {
            let mut st = self.state.lock().await;
            st.search_keyword = keyword.to_string();
            st.expected_area = area;
            st.expected_occ = occ;
            st.expected_salary = salary.to_string();
            st.expected_settlement = settlement.to_string();
            st.target_url = target.clone();
            st.rows.clear();
            st.row_index.clear();
            st.details.clear();
            st.contacts.clear();
            st.pages_seen = 0;
            st.seq = 0;
        }
        page.goto(&target).await?;
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs(config.browser.timeout_seconds as u64);
        loop {
            self.gate(page, false).await?;
            let current = page.url().await?;
            if search_state(&current).is_some() && search_state(&current) == search_state(&target) {
                let next = page.evaluate(NEXT_STATE_SCRIPT).await?;
                let mut st = self.state.lock().await;
                if st.pages_seen == 0 && next.pointer("/props/keywords").or_else(|| next.pointer("/query/keywords"))
                    .and_then(Value::as_str) == Some(keyword)
                    && next.pointer("/props/listJob").is_some_and(Value::is_array)
                {
                    self.ingest_next_data(&next, &mut st);
                    st.pages_seen = st.pages_seen.max(1);
                }
                if st.pages_seen > 0 {
                    return Ok(());
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged("鱼泡网列表与关键词、地区未能匹配，未投递".into()));
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    }

    async fn next_results(
        &self,
        page: &dyn PageHandle,
        _config: &Config,
    ) -> Result<bool, KuraError> {
        self.gate(page, false).await?;
        let wanted = self.state.lock().await.target_url.clone();
        if search_state(&wanted).is_none()
            || search_state(&page.url().await?) != search_state(&wanted)
        {
            return Ok(false);
        }
        let more = self.scroll_next_bursts(page).await?;
        self.gate(page, false).await?;
        Ok(more && search_state(&page.url().await?) == search_state(&wanted))
    }

    async fn iter_jobs(
        &self,
        page: &dyn PageHandle,
        _config: &Config,
        keyword: &str,
    ) -> Result<Vec<Job>, KuraError> {
        self.gate(page, false).await?;
        self.sync_captures(page).await?;
        let wanted = self.state.lock().await.target_url.clone();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut previous = Vec::new();
        let listed = loop {
            if search_state(&wanted).is_none()
                || search_state(&page.url().await?) != search_state(&wanted)
            {
                return Err(KuraError::LayoutChanged(
                    "鱼泡网列表搜索条件已变化，未采集".into(),
                ));
            }
            self.sync_captures(page).await?;
            let current: Vec<String> =
                serde_json::from_value(page.evaluate(&visible_card_ids_script()).await?)
                    .map_err(|_| KuraError::LayoutChanged("鱼泡网职位列表格式发生变化".into()))?;
            if !current.is_empty() && current == previous {
                let st = self.state.lock().await;
                if st.rows.iter().any(|r| current.contains(&r.job_id)) {
                    break current;
                }
            }
            if tokio::time::Instant::now() >= deadline {
                self.gate(page, false).await?;
                if current.is_empty() && self.state.lock().await.rows.is_empty() {
                    return Ok(Vec::new());
                }
                return Err(KuraError::LayoutChanged(
                    "鱼泡网未能核对当前列表与搜索结果，未投递".into(),
                ));
            }
            previous = current;
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            self.gate(page, false).await?;
        };
        let st = self.state.lock().await;
        let mut jobs = Vec::new();
        for row in &st.rows {
            if row.ended || row.title.is_empty() || !listed.contains(&row.job_id) {
                continue;
            }
            let url = if row.biz_id.is_empty() {
                format!("https://www.yupao.com/zhaogong/{}.html", row.job_id)
            } else {
                format!(
                    "https://www.yupao.com/zhaogong/{}/{}.html",
                    row.job_id, row.biz_id
                )
            };
            let company = if row.company.is_empty() {
                NO_COMPANY.to_string()
            } else {
                row.company.clone()
            };
            let mut job = Job::new(format!("yupao:{}", row.job_id), row.title.clone(), company, url);
            job.platform = Platform::Yupao;
            job.source = "鱼泡网搜索结果".to_string();
            job.search_keyword = keyword.to_string();
            job.salary = row.salary.clone();
            job.location = row.location.clone();
            job.experience = row.experience.clone();
            job.education = row.education.clone();
            job.tags = row.tags.join(" / ");
            job.benefits = row.benefits.join(" / ");
            job.description = row.description.clone();
            job.recruiter = row.recruiter.clone();
            job.contacted = row.posted || row.is_im || row.is_look;
            job.extra
                .insert("jobBizId".to_string(), Value::String(row.biz_id.clone()));
            job.extra.insert("isIm".to_string(), Value::Bool(row.is_im));
            job.extra
                .insert("isLook".to_string(), Value::Bool(row.is_look));
            jobs.push(job);
        }
        Ok(jobs)
    }

    async fn inspect_job(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<Job, KuraError> {
        self.gate(page, false).await?;
        let num = job.job_id.trim_start_matches("yupao:");
        let target = json!({
            "jobId":num, "title":norm(&job.title), "company":norm(&job.company), "arm":false
        });
        let wanted = self.state.lock().await.target_url.clone();
        if job.company == NO_COMPANY || job.company.trim().is_empty()
            || search_state(&wanted).is_none()
            || search_state(&page.url().await?) != search_state(&wanted) {
            return Err(KuraError::LayoutChanged("鱼泡网搜索条件或公司身份无法核对".into()));
        }
        self.enforce_detail_gap(config).await?;
        // Select only the non-action part of the left-hand card. Reading the
        // public standalone page in this tab used to destroy the results list.
        let mut panel = page.evaluate(&select_card_script(&target)).await?;
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs(config.browser.timeout_seconds.min(8) as u64);
        if panel["selecting"] == true {
            loop {
                self.gate(page, false).await?;
                panel = page.evaluate(&card_script(&target)).await?;
                if panel["shown"] == true || tokio::time::Instant::now() >= deadline {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(180)).await;
            }
        }
        if panel["missing"] == true {
            self.gate(page, false).await?;
            if search_state(&page.url().await?) == search_state(&wanted) {
                return Err(KuraError::ContactNotStarted(
                    "鱼泡网列表更新后已不含此职位，未发起联系".into(),
                ));
            }
        }
        if panel["shown"] != true {
            return Err(KuraError::LayoutChanged(panel["reason"].as_str()
                .unwrap_or("未能核对鱼泡网职位详情").to_string()));
        }
        self.gate(page, false).await?;
        let mut updated = job.clone();
        if let Some(detail) = self.state.lock().await.details.get(&job.job_id).cloned() {
            let field = |name: &str| detail[name].as_str().unwrap_or("").trim();
            if (!field("title").is_empty() && !same_title(field("title"), &job.title))
                || (!field("company").is_empty() && norm(field("company")) != norm(&job.company))
                || detail["ended"] == true {
                return Err(KuraError::LayoutChanged("鱼泡网详情与左侧职位不一致或已下架".into()));
            }
            updated.contacted |= detail["isIm"] == true || detail["posted"] == true;
            if !field("recruiter").is_empty() {
                updated.recruiter = field("recruiter").to_owned();
            }
            if !field("description").is_empty() {
                updated.description = plain(field("description"), 20000);
            }
        }
        if updated.description.trim().is_empty() {
            updated.description = plain(panel["description"].as_str().unwrap_or_default(),20000);
        }
        updated.contacted |= panel["text"] == "继续聊";
        Ok(updated)
    }

    async fn preflight(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        _config: &Config,
    ) -> Result<(), KuraError> {
        self.gate(page, false).await?;
        let job_num = job.job_id.trim_start_matches("yupao:");
        let token = uuid::Uuid::new_v4().simple().to_string();
        let card = page
            .evaluate(&card_script(&json!({
                "jobId": job_num,
                "title": norm(&job.title),
                "company": norm(&job.company),
                "token": token,
                "arm": false,
            })))
            .await?;
        let count = card.get("count").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let text = card.get("text").and_then(|v| v.as_str()).unwrap_or("");
        let titled = card.get("titled").and_then(|v| v.as_bool()).unwrap_or(false);
        let modal = card.get("modal").and_then(|v| v.as_bool()).unwrap_or(false);
        let reason = card.get("reason").and_then(|v| v.as_str()).unwrap_or("");
        match evaluate_chat_control(count, text, titled, modal, reason) {
            FreeChatDecision::AllowFreeChat => Ok(()),
            FreeChatDecision::AlreadyContacted => Err(KuraError::ContactNotStarted("鱼泡网目标职位已沟通".into())),
            FreeChatDecision::RefusePaidOrUnknown(msg) => Err(KuraError::ContactNotStarted(msg)),
            FreeChatDecision::LayoutError(msg) => Err(KuraError::LayoutChanged(msg)),
        }
    }

    async fn greet(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        message: Option<&str>,
        config: &Config,
    ) -> Result<SendResult, KuraError> {
        self.gate(page, false).await?;
        if config.message.mode != MessageMode::Platform {
            let problem = text_problem(&outgoing(message.unwrap_or_default()), None);
            if !problem.is_empty() {
                return Err(KuraError::ContactNotStarted(format!("鱼泡网招呼{problem}，未发起免费聊")));
            }
        }
        let job_num = job.job_id.trim_start_matches("yupao:");
        let token = uuid::Uuid::new_v4().simple().to_string();
        let card = page
            .evaluate(&card_script(&json!({
                "jobId": job_num,
                "title": norm(&job.title),
                "company": norm(&job.company),
                "token": token,
                "arm": true,
            })))
            .await?;
        let count = card.get("count").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let text = card.get("text").and_then(|v| v.as_str()).unwrap_or("");
        let titled = card.get("titled").and_then(|v| v.as_bool()).unwrap_or(false);
        let modal = card.get("modal").and_then(|v| v.as_bool()).unwrap_or(false);
        let reason = card.get("reason").and_then(|v| v.as_str()).unwrap_or("");
        match evaluate_chat_control(count, text, titled, modal, reason) {
            FreeChatDecision::AlreadyContacted => {
                return Ok(SendResult::new(
                    SendStatus::Contacted,
                    "鱼泡网卡片显示“继续聊”，此前已沟通，未重复发起免费聊",
                    None,
                ));
            }
            FreeChatDecision::RefusePaidOrUnknown(msg) => {
                return Err(KuraError::ContactNotStarted(msg));
            }
            FreeChatDecision::LayoutError(msg) => {
                return Err(KuraError::LayoutChanged(msg));
            }
            FreeChatDecision::AllowFreeChat => {}
        }
        self.gate(page,false).await?;
        let mark = self.state.lock().await.seq;
        crate::click_selector(page, &format!("[data-kura-yupao-chat=\"{token}\"]"))
            .await?;

        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs(config.browser.timeout_seconds as u64);
        let outcome = loop {
            self.sync_captures(page).await?;
            let final_poll = tokio::time::Instant::now() >= deadline;
            let o = {
                let st = self.state.lock().await;
                let evs: Vec<ContactEvent> = st
                    .contacts
                    .iter()
                    .filter(|c| c.seq > mark)
                    .cloned()
                    .collect();
                contact_outcome(&evs, job_num, false, final_poll)
            };
            if let Some(found) = o {
                break found;
            }
            let gstate = self.gate(page, false).await?;
            if is_paid_popup_text(gstate.get("text").and_then(|v| v.as_str()).unwrap_or("")) {
                return Err(KuraError::NeedsAttention(format!(
                    "鱼泡网弹出付费或扣次确认窗口；{PAID_NOTE}"
                )));
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        };

        if outcome.stop {
            return Err(KuraError::NeedsAttention(outcome.note));
        }
        let status = outcome
            .status
            .parse::<SendStatus>()
            .unwrap_or(SendStatus::Unknown);
        let mut note = outcome.note;
        if status == SendStatus::Unknown {
            let click_observed = page.evaluate_with_arg(
                "t => { const a=window[Symbol.for('kura.yupao.freeChatAttempt')]; return a?.token===t && a.clicked; }",
                json!(token)).await.unwrap_or(Value::Null);
            if click_observed != true {
                note = "鱼泡网未捕获目标按钮的点击事件，也没收到平台回执，需核对".into();
            }
        }
        if status == SendStatus::Sent {
            if config.message.mode == MessageMode::Platform {
                let mut receipt = SendResult::new(SendStatus::Contacted,
                    format!("{note}；仅确认建联，未确认平台自动招呼送达"), None);
                receipt.conversation_id = Some(outcome.conversation);
                return Ok(receipt);
            }
            let mut bound = job.clone();
            if peer_of(&outcome.conversation).is_empty() {
                return Ok(SendResult::new(SendStatus::Partial,
                    format!("{note}；无法核对会话，未发送配置文字"), None));
            }
            bound.extra.insert("conversationId".into(), json!(outcome.conversation));
            let result = self.send_custom(page, &bound, message.unwrap_or_default(), config).await;
            let mut receipt = match result {
                Ok(mut r) => {
                    if !r.status.is_success() { r.status = SendStatus::Partial; }
                    r.note = format!("{note}；{}", r.note);
                    r
                }
                Err(err) => SendResult::new(SendStatus::Partial,
                    format!("{note}；文字未确认：{}", err.clean_message()),None)
            };
            receipt.conversation_id = Some(outcome.conversation);
            return Ok(receipt);
        } else if status == SendStatus::Unknown {
            note.push_str("，不会自动重复发起");
        }
        Ok(SendResult::new(status, note, None))
    }

    async fn post_delivery(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<SendResult, KuraError> {
        if !config.message.yupao_send_resume {
            return Err(KuraError::ContactNotStarted("未启用鱼泡附件简历".into()));
        }
        let driver = self.driver.as_ref().ok_or_else(|| {
            KuraError::ContactNotStarted("无法为鱼泡附件打开独立职位页，未发送".into())
        })?;
        self.enforce_detail_gap(config).await?;
        let tab = driver.new_page(Platform::Yupao).await?;
        let isolated = YupaoAdapter::new(None);
        let result = isolated.send_resume_opt_in(tab.as_ref(), job, config).await;
        if result.as_ref().is_ok_and(|r| r.status.is_success())
            || result.as_ref().is_err_and(|e| e.is_not_dispatched())
        {
            let _ = tab.close().await;
            let _ = page.show().await;
        }
        result
    }

    async fn verify_approved_job(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<(), KuraError> {
        self.preflight(page,job,config).await
    }

    async fn delivery_receipt(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        expected: Option<&str>,
        config: &Config,
    ) -> Result<SendResult, KuraError> {
        if let (Some(text), Some(conv)) = (expected, job.extra.get("conversationId").and_then(Value::as_str)) {
            if !peer_of(conv).is_empty() {
                return self.verify_chat(page,job,conv,text,config).await;
            }
        }
        self.gate(page, false).await?;
        let panel = page.evaluate(&card_script(&json!({
            "jobId":job.job_id.trim_start_matches("yupao:"), "title":norm(&job.title),
            "company":norm(&job.company), "arm":false
        }))).await?;
        if panel["count"] == 1 && panel["text"] == "继续聊" && panel["titled"] == true {
            return Ok(SendResult::new(SendStatus::Contacted,
                "只读核验：鱼泡网同一职位显示继续聊，仅确认建联，未确认招呼文字", None));
        }
        if let Some(text) = expected.filter(|t| !t.trim().is_empty()) {
            if let Some(conv) = self.find_existing_conversation(page, job, config).await? {
                let mut receipt = self.verify_chat(page, job, &conv, text, config).await?;
                receipt.conversation_id = Some(conv);
                return Ok(receipt);
            }
        }
        Ok(SendResult::new(
            SendStatus::Unknown,
            "鱼泡网没有找到与原职位唯一对应的送达记录，未重新联系",
            None,
        ))
    }

    async fn read_conversation(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        config: &Config,
    ) -> Result<ConversationData, KuraError> {
        if let Some(ref reason) = self.state.lock().await.halted_reason {
            return Err(KuraError::NeedsAttention(reason.clone()));
        }
        let conv_id = job
            .extra
            .get("conversationId")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let peer = peer_of(conv_id);
        if peer.is_empty() {
            return Err(KuraError::NeedsAttention(NO_CONVERSATION.into()));
        }
        let mut target = self.open_chat(page, job, conv_id, config, false).await?;
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        target["pin"] = json!(nonce);
        // A fresh page has to hydrate the message list after the chat header.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(7);
        let snap = loop {
            let data = page
                .evaluate(&crate::yupao_im::conversation_script(&target))
                .await?;
            if data["ready"] == true {
                break data;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(KuraError::ConversationChanged(
                    "鱼泡网聊天记录尚未加载或会话已切换".into(),
                ));
            }
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        };
        let mut messages: Vec<ChatMessage> = serde_json::from_value(snap["messages"].clone())
            .map_err(|_| KuraError::LayoutChanged("鱼泡网消息结构无法核对".into()))?;
        self.state.lock().await.pinned_reply =
            Some((job.job_id.clone(), page.id().to_owned(), nonce));
        let n = messages
            .len()
            .saturating_sub(config.llm.context_messages as usize);
        messages.drain(..n);
        let can_reply = snap["draft"] == false
            && messages
                .last()
                .is_some_and(|m| m.role == "user" && m.supported);
        let fp = hex::encode(Sha256::digest(
            format!("{}|{}|{}", job.job_id, peer, serde_json::to_string(&messages).unwrap_or_default()).as_bytes(),
        ));
        Ok(ConversationData {
            fingerprint: fp.clone(),
            reply_key: fp,
            messages,
            can_reply,
            reason: if can_reply {
                String::new()
            } else {
                "当前没有需要回复的招聘方文字消息".to_string()
            },
            extra: serde_json::Map::new(),
        })
    }

    async fn send_custom(
        &self,
        page: &dyn PageHandle,
        job: &Job,
        text: &str,
        config: &Config,
    ) -> Result<SendResult, KuraError> {
        if let Some(ref reason) = self.state.lock().await.halted_reason {
            return Err(KuraError::NeedsAttention(reason.clone()));
        }
        let cleaned = outgoing(text);
        let problem = text_problem(&cleaned, None);
        if !problem.is_empty() {
            return Err(KuraError::ConversationChanged(format!(
                "鱼泡网消息{problem}，请修改后重新生成；未发送"
            )));
        }
        let conv_id = job
            .extra
            .get("conversationId")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if conv_id.is_empty() {
            return Err(KuraError::ConversationChanged(NO_CONVERSATION.into()));
        }
        let driver = self.driver.as_ref().ok_or_else(|| KuraError::ConversationChanged("无法打开鱼泡独立会话页".into()))?;
        let pin = self.state.lock().await.pinned_reply.clone();
        if pin
            .as_ref()
            .is_some_and(|(id, p, _)| id != &job.job_id || p != page.id())
        {
            return Err(KuraError::ConversationChanged(
                "鱼泡网当前页面与已读取的会话不一致".into(),
            ));
        }
        let tab = if pin.is_some() {
            None
        } else {
            Some(driver.new_page(Platform::Yupao).await?)
        };
        let list_page = page;
        let page = tab.as_deref().unwrap_or(page);
        let token = uuid::Uuid::new_v4().simple().to_string();
        // Capture sequence numbers belong to a single tab. The chat page must
        // never advance or consume the search page's receipt cursor.
        let isolated = YupaoAdapter::new(None);
        let chat = if pin.is_some() { self } else { &isolated };
        let mut target = chat.open_chat(page, job, conv_id, config, true).await?;
        if let Some((_, _, token)) = pin {
            target["pinned"] = json!(token);
        }
        target["text"] = json!(cleaned);
        target["token"] = json!(token);
        let before = page.evaluate(&crate::yupao_im::receipt_script(&target)).await?;
        if before["matching"] != 0 {
            return Err(KuraError::ConversationChanged("已有同样的文字或无法核对会话，本次未发送".into()));
        }
        let armed = page.evaluate(&arm_editor_script(&target)).await?;
        let reason = armed.get("reason").and_then(|v| v.as_str()).unwrap_or("");
        if !reason.is_empty() {
            return Err(KuraError::ConversationChanged(format!(
                "鱼泡网{reason}；未发送"
            )));
        }
        if armed["draft"] != "" {
            return Err(KuraError::ConversationChanged("鱼泡网输入框已有草稿，本次未发送".into()));
        }
        let mut typed = String::new();
        for ch in cleaned.chars() {
            let check = page.evaluate(&input_ready_script(&token, &typed)).await?;
            if check.get("ok").and_then(|v| v.as_bool()) != Some(true) {
                return Err(KuraError::ConversationChanged(
                    "鱼泡网输入期间输入框状态变化；未发送".into(),
                ));
            }
            let chunk = ch.to_string();
            page.insert_text(&chunk).await?;
            typed.push(ch);
        }
        let sender = page.evaluate(&arm_send_script(&target)).await?;
        let sreason = sender.get("reason").and_then(|v| v.as_str()).unwrap_or("");
        if !sreason.is_empty() {
            return Err(KuraError::ConversationChanged(format!(
                "鱼泡网{sreason}；未发送"
            )));
        }
        if sender.get("mode").and_then(|v| v.as_str()) == Some("button") {
            crate::click_selector(page, &format!("[data-kura-yupao-send=\"{token}\"]"))
                .await?;
        } else {
            return Err(KuraError::ConversationChanged("鱼泡网发送按钮不唯一，未提交".into()));
        }
        target["pinned"] = Value::Null;
        self.state.lock().await.pinned_reply = None;
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs(config.browser.timeout_seconds.min(10) as u64);
        while tokio::time::Instant::now() < deadline {
            chat.gate(page,false).await?;
            if page.evaluate(&editor_text_script()).await? == "" {
                let state = page.evaluate(&crate::yupao_im::receipt_script(&target)).await?;
                if state["matching"] == 1 {
                    let result = chat.verify_chat(page,job,conv_id,&cleaned,config).await?;
                    if result.status.is_success() {
                        if let Some(tab) = &tab {
                            let _ = tab.close().await;
                            let _ = list_page.show().await;
                        }
                    }
                    return Ok(result);
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        Ok(SendResult::new(SendStatus::Unknown,
            "已提交鱼泡网消息，未取得送达回执，不会自动重发", None))
    }

    async fn inbox_scan(
        &self,
        _page: &dyn PageHandle,
        _config: &Config,
        limit: usize,
    ) -> Result<Vec<InboxEntry>, KuraError> {
        let Some(ref driver) = self.driver else {
            return Err(KuraError::NeedsAttention(
                "鱼泡网消息需要在 Kura 桌面端的求职浏览器中读取与回复".into(),
            ));
        };
        let res = driver.im_read(Platform::Yupao, "read", json!({})).await?;
        if res.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            let reason = res
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("消息通道未就绪");
            return Err(KuraError::NeedsAttention(format!(
                "读取鱼泡网消息失败：{reason}"
            )));
        }
        let convs = res
            .get("conversations")
            .and_then(|v| v.as_array())
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        let items = filter_inbox_conversations(convs, &HashMap::new(), &HashSet::new());
        Ok(items
            .into_iter()
            .take(limit)
            .map(|it| InboxEntry {
                job_id: it.job_id,
                contact_id: it.token,
                title: String::new(),
                company: String::new(),
                recruiter: it.name,
                preview: it.turns.last().map(|t| t.content.clone()).unwrap_or_default(),
                unread: true,
                job: None,
                extra: serde_json::Map::new(),
            })
            .collect())
    }

    async fn diagnostics(&self, page: &dyn PageHandle) -> Result<Value, KuraError> {
        self.sync_captures(page).await?;
        let st = self.state.lock().await;
        Ok(json!({
            "platform": "yupao",
            "listBound": true,
            "rows": st.rows.len(),
            "pages": st.pages_seen,
            "halted": st.halted_reason,
            "risk": st.risk,
        }))
    }

    async fn cleanup(&self, page: &dyn PageHandle) -> Result<(), KuraError> {
        let found = page.evaluate(CLOSE_DRAWER_SCRIPT).await?;
        if found["found"] != true {
            return Ok(());
        }
        let token = found["token"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                let reason = if found["draft"] == true {
                    "鱼泡聊天窗口仍有草稿或多个输入框，请本人核对"
                } else {
                    "未能定位唯一的鱼泡聊天关闭按钮，请在网页视口检查"
                };
                KuraError::NeedsAttention(reason.into())
            })?;
        crate::click_selector(page, &format!("[data-kura-yupao-close=\"{token}\"]")).await?;
        for _ in 0..10 {
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            if page.evaluate(CLOSE_DRAWER_SCRIPT).await?["found"] == false {
                return Ok(());
            }
        }
        Err(KuraError::NeedsAttention(
            "鱼泡聊天抽屉未能关闭，已暂停后续职位".into(),
        ))
    }
}

