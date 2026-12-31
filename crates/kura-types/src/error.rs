use crate::platforms::Platform;
use crate::traits::{Rect, SpotlightMode};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use std::sync::OnceLock;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum KuraError {
    #[error("{0}")]
    NeedsAttention(String),
    #[error("{0}")]
    LayoutChanged(String),
    #[error("{0}")]
    ClickNotDispatched(String),
    #[error("{0}")]
    ContactNotStarted(String),
    #[error("{0}")]
    ConversationChanged(String),
    #[error("{0}")]
    StopRequested(String),
    #[error("{0}")]
    WindowEnded(String),
    #[error("{0}")]
    Config(String),
    #[error("{0}")]
    Storage(String),
    #[error("{0}")]
    Browser(String),
    #[error("{0}")]
    Ai(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

impl KuraError {
    pub fn is_stop(&self) -> bool {
        matches!(self, KuraError::StopRequested(_) | KuraError::WindowEnded(_))
    }

    pub fn is_layout(&self) -> bool {
        matches!(
            self,
            KuraError::LayoutChanged(_)
                | KuraError::ClickNotDispatched(_)
                | KuraError::ContactNotStarted(_)
                | KuraError::ConversationChanged(_)
        )
    }

    pub fn is_not_dispatched(&self) -> bool {
        matches!(
            self,
            KuraError::ClickNotDispatched(_) | KuraError::ContactNotStarted(_)
        )
    }

    pub fn clean_message(&self) -> String {
        clean_error_text(&self.to_string())
    }
}

/// Strips Playwright/browser call logs, hides query strings, drops control chars, caps at 700 chars.
pub fn clean_error_text(raw: &str) -> String {
    static QUERY_RE: OnceLock<Regex> = OnceLock::new();
    let re = QUERY_RE.get_or_init(|| Regex::new(r"(https?://[^\s?]+)\?[^\s]+").unwrap());
    let first = raw.split("Call log:").next().unwrap_or(raw);
    let redacted = re.replace_all(first, "$1?[已隐藏参数]");
    redacted
        .chars()
        .filter(|c| {
            let code = *c as u32;
            !(code <= 0x08 || code == 0x0B || code == 0x0C || (0x0E..=0x1F).contains(&code) || code == 0x7F)
        })
        .take(700)
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendStatus {
    Sending,
    Sent,
    ResumeSent,
    Unknown,
    Partial,
    Contacted,
    NotSent,
}

impl SendStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            SendStatus::Sending => "sending",
            SendStatus::Sent => "sent",
            SendStatus::ResumeSent => "resume_sent",
            SendStatus::Unknown => "unknown",
            SendStatus::Partial => "partial",
            SendStatus::Contacted => "contacted",
            SendStatus::NotSent => "not_sent",
        }
    }

    pub const fn is_success(self) -> bool {
        matches!(self, SendStatus::Sent | SendStatus::ResumeSent)
    }

    pub const fn blocks_retry(self) -> bool {
        !matches!(self, SendStatus::NotSent)
    }
}

impl fmt::Display for SendStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SendStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "sending" => Ok(SendStatus::Sending),
            "sent" => Ok(SendStatus::Sent),
            "resume_sent" => Ok(SendStatus::ResumeSent),
            "unknown" => Ok(SendStatus::Unknown),
            "partial" => Ok(SendStatus::Partial),
            "contacted" => Ok(SendStatus::Contacted),
            "not_sent" => Ok(SendStatus::NotSent),
            other => Err(format!("未知投递状态: {other}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendResult {
    pub status: SendStatus,
    pub note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Account-local key for a read-only conversation recheck. Never export in events.
    #[serde(skip)]
    pub conversation_id: Option<String>,
}

impl SendResult {
    pub fn new(status: SendStatus, note: impl Into<String>, message: Option<String>) -> Self {
        Self {
            status,
            note: note.into(),
            message,
            conversation_id: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipCode {
    TitleMismatch,
    CompanyExcluded,
    KeywordExcluded,
    DescriptionMissing,
    SalaryUnreadable,
    SalaryBelow,
    SalaryAbove,
    HistoryBlocked,
    SiteContacted,
    DailyLimit,
    PageInterference,
    DeliveryUnconfirmed,
    RoleMismatch,
    RoleUncertain,
    RoleReviewFailed,
    BusinessMismatch,
    BusinessUncertain,
    EmploymentMismatch,
    EmploymentUncertain,
    Other,
}

impl SkipCode {
    pub const ALL: [SkipCode; 20] = [
        SkipCode::TitleMismatch,
        SkipCode::CompanyExcluded,
        SkipCode::KeywordExcluded,
        SkipCode::DescriptionMissing,
        SkipCode::SalaryUnreadable,
        SkipCode::SalaryBelow,
        SkipCode::SalaryAbove,
        SkipCode::HistoryBlocked,
        SkipCode::SiteContacted,
        SkipCode::DailyLimit,
        SkipCode::PageInterference,
        SkipCode::DeliveryUnconfirmed,
        SkipCode::RoleMismatch,
        SkipCode::RoleUncertain,
        SkipCode::RoleReviewFailed,
        SkipCode::BusinessMismatch,
        SkipCode::BusinessUncertain,
        SkipCode::EmploymentMismatch,
        SkipCode::EmploymentUncertain,
        SkipCode::Other,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            SkipCode::TitleMismatch => "title_mismatch",
            SkipCode::CompanyExcluded => "company_excluded",
            SkipCode::KeywordExcluded => "keyword_excluded",
            SkipCode::DescriptionMissing => "description_missing",
            SkipCode::SalaryUnreadable => "salary_unreadable",
            SkipCode::SalaryBelow => "salary_below",
            SkipCode::SalaryAbove => "salary_above",
            SkipCode::HistoryBlocked => "history_blocked",
            SkipCode::SiteContacted => "site_contacted",
            SkipCode::DailyLimit => "daily_limit",
            SkipCode::PageInterference => "page_interference",
            SkipCode::DeliveryUnconfirmed => "delivery_unconfirmed",
            SkipCode::RoleMismatch => "role_mismatch",
            SkipCode::RoleUncertain => "role_uncertain",
            SkipCode::RoleReviewFailed => "role_review_failed",
            SkipCode::BusinessMismatch => "business_mismatch",
            SkipCode::BusinessUncertain => "business_uncertain",
            SkipCode::EmploymentMismatch => "employment_mismatch",
            SkipCode::EmploymentUncertain => "employment_uncertain",
            SkipCode::Other => "other",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            SkipCode::TitleMismatch => "职位名称不匹配",
            SkipCode::CompanyExcluded => "公司在排除列表",
            SkipCode::KeywordExcluded => "命中排除关键词",
            SkipCode::DescriptionMissing => "未确认必需关键词",
            SkipCode::SalaryUnreadable => "月薪无法可靠读取",
            SkipCode::SalaryBelow => "薪资区间低于要求",
            SkipCode::SalaryAbove => "薪资区间高于要求",
            SkipCode::HistoryBlocked => "历史记录防止重复沟通",
            SkipCode::SiteContacted => "网页显示已沟通",
            SkipCode::DailyLimit => "今日发送上限",
            SkipCode::PageInterference => "页面异常或弹窗干扰",
            SkipCode::DeliveryUnconfirmed => "发送结果待核对",
            SkipCode::RoleMismatch => "岗位方向或职责不匹配",
            SkipCode::RoleUncertain => "岗位职责信息不足",
            SkipCode::RoleReviewFailed => "岗位复核失败，未投递",
            SkipCode::BusinessMismatch => "公司业务方向不匹配",
            SkipCode::BusinessUncertain => "公司业务待核对",
            SkipCode::EmploymentMismatch => "求职类型不匹配",
            SkipCode::EmploymentUncertain => "未确认是实习岗位",
            SkipCode::Other => "其他原因",
        }
    }

    pub const fn is_filter_code(self) -> bool {
        matches!(
            self,
            SkipCode::TitleMismatch
                | SkipCode::CompanyExcluded
                | SkipCode::KeywordExcluded
                | SkipCode::DescriptionMissing
                | SkipCode::SalaryUnreadable
                | SkipCode::SalaryBelow
                | SkipCode::SalaryAbove
                | SkipCode::RoleMismatch
                | SkipCode::RoleUncertain
                | SkipCode::BusinessMismatch
                | SkipCode::BusinessUncertain
                | SkipCode::EmploymentMismatch
                | SkipCode::EmploymentUncertain
        )
    }
}

impl fmt::Display for SkipCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SkipCode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        SkipCode::ALL
            .into_iter()
            .find(|c| c.as_str() == s.trim())
            .ok_or_else(|| format!("未知跳过原因: {s}"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    Login,
    Preview,
    Send,
    Diagnose,
    Verify,
    Reply,
    AutoReply,
}

impl RunMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            RunMode::Login => "login",
            RunMode::Preview => "preview",
            RunMode::Send => "send",
            RunMode::Diagnose => "diagnose",
            RunMode::Verify => "verify",
            RunMode::Reply => "reply",
            RunMode::AutoReply => "auto_reply",
        }
    }
}

impl fmt::Display for RunMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RunMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "login" => Ok(RunMode::Login),
            "preview" => Ok(RunMode::Preview),
            "send" => Ok(RunMode::Send),
            "diagnose" => Ok(RunMode::Diagnose),
            "verify" => Ok(RunMode::Verify),
            "reply" => Ok(RunMode::Reply),
            "auto_reply" => Ok(RunMode::AutoReply),
            other => Err(format!("未知运行模式: {other}")),
        }
    }
}

/// Real-time event pushed over Tokio broadcast channels to UI / CLI listeners.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TaskEvent {
    RunStarted {
        run_id: String,
        mode: RunMode,
        platform: Platform,
    },
    RunUpdated {
        run_id: String,
        status: String,
        scanned: u64,
        matched: u64,
        sent: u64,
        skipped: u64,
        errors: u64,
        note: String,
    },
    RunFinished {
        run_id: String,
        status: String,
        note: String,
    },
    Log {
        time: String,
        run_id: Option<String>,
        level: String,
        kind: String,
        job_id: Option<String>,
        message: String,
    },
    Progress {
        run_id: String,
        phase: String,
        current: u64,
        total: Option<u64>,
        message: String,
    },
    ScheduleChanged {
        enabled: bool,
        paused: bool,
    },
    AutoReplyChanged {
        enabled: bool,
        platform: Platform,
        status: String,
        note: String,
    },
    ReplyUpdated {
        job_id: String,
        status: String,
        note: String,
    },
    Spotlight {
        mode: SpotlightMode,
        rect: Option<Rect>,
        point: Option<(f64, f64)>,
    },
    BrowserState {
        platform: Platform,
        tab_id: String,
        url: String,
        title: String,
        login_state: crate::accounts::LoginState,
    },
    ConfigSaved {
        platform: Platform,
    },
    ResumeUpdated {
        revision: String,
    },
}
