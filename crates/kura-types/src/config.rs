use crate::error::KuraError;
use crate::models::Job;
use crate::platforms::Platform;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use url::Url;

pub const LEGACY_TITLE_WORDS: &[&str] = &["AI", "人工智能", "大模型", "AIGC", "智能体"];

pub const ALLOWED_FILTER_KEYS: &[&str] = &[
    "工作区域",
    "职位类型",
    "职位来源",
    "求职类型",
    "薪资待遇",
    "工作经验",
    "学历要求",
    "公司行业",
    "公司规模",
    "公司性质",
    "融资阶段",
    "福利待遇",
    "发布时间",
    "结算方式",
];

pub const PREVIOUS_SYSTEM_PROMPT: &str = concat!(
    "你以我的身份与招聘者交流，使用自然、礼貌、简洁的中文。",
    "只依据我提供的个人背景和对话事实回答，不编造工作经历、技能、薪资、",
    "联系方式或可面试时间；信息不足时向对方澄清或保留待我补充。",
    "只输出可以直接发送的回复正文，不附解释、分析、标题或引号。",
    "优先完整回答实际问题，长度随内容决定，不为凑字数重复，也不为缩短而遗漏要点。"
);

pub const DEFAULT_SYSTEM_PROMPT: &str = concat!(
    "你以我的身份与招聘者交流，使用自然、礼貌、简洁的中文。",
    "只依据我提供的个人背景和对话事实回答，不编造工作经历、技能、薪资、",
    "联系方式或可面试时间；信息不足时向对方澄清或保留待我补充。",
    "不主动提出、也不答应添加微信、QQ 等平台外联系方式或到平台外沟通；",
    "对方要求时礼貌说明先在平台内沟通，联系方式由我本人决定。",
    "只输出可以直接发送的回复正文，不附解释、分析、标题或引号。",
    "优先完整回答实际问题，长度随内容决定，不为凑字数重复，也不为缩短而遗漏要点。"
);

pub const DEFAULT_MESSAGE_TEMPLATE: &str =
    "您好，我对贵公司的{title}岗位很感兴趣，希望进一步了解岗位要求和团队情况，方便交流吗？";

pub const DEFAULT_MESSAGE_INSTRUCTIONS: &str =
    "结合这个岗位最相关的真实经历或技能，简洁说明匹配点，表达应聘意愿并邀请交流。";

/// Filter specs: (kura_label, site_control_name, param_key, allowed_options_or_none_for_cascader).
pub type Job51FilterSpec = (&'static str, &'static str, &'static str, Option<&'static [&'static str]>);
pub type Job58FilterOption = (&'static str, Option<&'static str>);
pub type Job58FilterSpec = (&'static str, &'static str, &'static str, &'static [Job58FilterOption]);
pub type YupaoFilterOption = (&'static str, &'static str);
pub type YupaoFilterSpec = (&'static str, &'static str, &'static [YupaoFilterOption]);

pub const JOB51_FILTERS: &[Job51FilterSpec] = &[
    (
        "薪资待遇",
        "月薪范围",
        "salary",
        Some(&[
            "8千以下", "0.8-1万", "1-1.5万", "1.5-2万", "2-3万", "3-4万", "4-5万", "5万以上",
        ]),
    ),
    (
        "工作经验",
        "工作年限",
        "workYear",
        Some(&["在校生/应届生", "1-3年", "3-5年", "5-10年", "10年以上", "无需经验"]),
    ),
    (
        "学历要求",
        "学历要求",
        "degree",
        Some(&["初中及以下", "高中/中技/中专", "大专", "本科", "硕士", "博士", "无学历要求"]),
    ),
    (
        "公司规模",
        "公司规模",
        "companySize",
        Some(&[
            "少于50人",
            "50-150人",
            "150-500人",
            "500-1000人",
            "1000-5000人",
            "5000-10000人",
            "10000人以上",
        ]),
    ),
    ("求职类型", "工作类型", "jobType", Some(&["全职", "兼职", "实习"])),
    (
        "公司性质",
        "公司性质",
        "companyType",
        Some(&[
            "国企",
            "外资（欧美）",
            "外资（非欧美）",
            "已上市",
            "合资",
            "民营",
            "外企代表处",
            "政府机关",
            "事业单位",
            "非营利组织",
            "创业公司",
        ]),
    ),
    ("公司行业", "行业领域", "industry", None),
    ("职位类型", "工作职能", "function", None),
];

/// Filter specs: (kura_label, site_filter_name, url_code, options: (label, Option<code_value>)).
pub const JOB58_FILTERS: &[Job58FilterSpec] = &[
    (
        "薪资待遇",
        "薪资",
        "5354",
        &[
            ("1000元以下", Some("0_999")),
            ("1000-2000元", Some("1000_1999")),
            ("2000-3000元", Some("2000_2999")),
            ("3000-5000元", Some("3000_4999")),
            ("5000-8000元", Some("5000_7999")),
            ("8000-12000元", Some("8000_11999")),
            ("12000-20000元", Some("12000_19999")),
            ("20000-25000元", Some("20000_24999")),
            ("25000元以上", Some("25000_999999")),
        ],
    ),
    (
        "学历要求",
        "学历",
        "5356",
        &[
            ("高中", Some("2")),
            ("技校", Some("3")),
            ("中专", Some("4")),
            ("大专", Some("5")),
            ("本科", Some("6")),
            ("硕士", Some("7")),
            ("博士", Some("8")),
        ],
    ),
    (
        "工作经验",
        "经验",
        "5357",
        &[
            ("1年以下", Some("4")),
            ("1-2年", Some("5")),
            ("3-5年", Some("6")),
            ("6-7年", Some("7")),
            ("8-10年", Some("8")),
            ("10年以上", Some("9")),
        ],
    ),
    (
        "福利待遇",
        "福利",
        "6693",
        &[
            ("五险一金", None),
            ("五险", None),
            ("包住", None),
            ("包吃", None),
            ("年底双薪", None),
            ("周末双休", None),
            ("交通补助", None),
            ("加班补助", None),
            ("饭补", None),
            ("话补", None),
            ("房补", None),
        ],
    ),
    (
        "发布时间",
        "发布时间",
        "postdate",
        &[
            ("一天以内", None),
            ("三天以内", None),
            ("七天以内", None),
            ("十五天以内", None),
            ("一个月以内", None),
        ],
    ),
];

/// Filter specs: (kura_label, site_filter_name, options: (label, value)).
pub const YUPAO_FILTERS: &[YupaoFilterSpec] = &[
    (
        "薪资待遇",
        "薪资",
        &[
            ("3千以下", "0_3000"),
            ("3千-5千", "3000_5000"),
            ("5千-1万", "5000_10000"),
            ("1万-2万", "10000_20000"),
            ("2万-3万", "20000_30000"),
            ("3万-4万", "30000_40000"),
            ("4万-5万", "40000_50000"),
            ("5万以上", "50000_1"),
        ],
    ),
    (
        "结算方式",
        "结算方式",
        &[
            ("日结", "3005"),
            ("周结", "3006"),
            ("月结", "3007"),
            ("完工结算", "3336"),
        ],
    ),
];

fn dedup_trimmed(items: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let trimmed = item.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserChannel {
    #[default]
    Chrome,
    Chromium,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MatchMode {
    #[default]
    Precise,
    Broad,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UnknownSalaryPolicy {
    #[default]
    Skip,
    Allow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageMode {
    Platform,
    #[default]
    Custom,
    Ai,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LiepinTransport {
    #[default]
    Hybrid,
    Api,
    Web,
}

fn default_timeout_seconds() -> u32 {
    20
}
fn default_login_timeout_seconds() -> u32 {
    300
}
fn default_keywords() -> Vec<String> {
    vec!["AI应用".into(), "AI产品经理".into(), "大模型".into()]
}
fn default_city() -> String {
    "全国".into()
}
fn default_limits_version() -> u8 {
    1
}
fn default_template() -> String {
    DEFAULT_MESSAGE_TEMPLATE.into()
}
fn default_instructions() -> String {
    DEFAULT_MESSAGE_INSTRUCTIONS.into()
}
fn default_max_sends() -> u32 {
    5
}
fn default_action_delay() -> (f64, f64) {
    (0.6, 1.4)
}
fn default_job_delay() -> (f64, f64) {
    (8.0, 16.0)
}
fn default_cooldown_every() -> u32 {
    5
}
fn default_cooldown_seconds() -> (f64, f64) {
    (30.0, 60.0)
}
fn default_max_errors() -> u32 {
    3
}
fn default_llm_provider() -> String {
    "openai-compat".into()
}
fn default_llm_model() -> String {
    "deepseek-chat".into()
}
fn default_system_prompt() -> String {
    DEFAULT_SYSTEM_PROMPT.into()
}
fn default_temperature() -> f64 {
    0.7
}
fn default_context_messages() -> u32 {
    20
}
fn default_interval_seconds() -> u32 {
    30
}
fn default_settle_seconds() -> f64 {
    2.0
}
fn default_batch_quantity() -> u32 {
    20
}
fn default_rest_minutes() -> u32 {
    30
}
fn default_state_dir() -> String {
    "./data".into()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserConfig {
    #[serde(default)]
    pub channel: BrowserChannel,
    #[serde(default)]
    pub cdp_url: Option<String>,
    #[serde(default)]
    pub headless: bool,
    #[serde(default = "default_timeout_seconds")]
    pub timeout_seconds: u32,
    #[serde(default = "default_login_timeout_seconds")]
    pub login_timeout_seconds: u32,
}

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            channel: BrowserChannel::Chrome,
            cdp_url: None,
            headless: false,
            timeout_seconds: default_timeout_seconds(),
            login_timeout_seconds: default_login_timeout_seconds(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchConfig {
    #[serde(default = "default_keywords")]
    pub keywords: Vec<String>,
    #[serde(default = "default_city")]
    pub city: String,
    #[serde(default)]
    pub filters: BTreeMap<String, String>,
    #[serde(default)]
    pub max_jobs: Option<u64>,
    #[serde(default)]
    pub max_scrolls: Option<u64>,
    #[serde(default = "default_limits_version")]
    pub limits_version: u8,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            keywords: default_keywords(),
            city: default_city(),
            filters: BTreeMap::new(),
            max_jobs: None,
            max_scrolls: None,
            limits_version: 1,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BusinessConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub include_any: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MatchConfig {
    #[serde(default)]
    pub mode: MatchMode,
    #[serde(default)]
    pub target_roles: Vec<String>,
    #[serde(default)]
    pub title_any: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub title_exclude: Vec<String>,
    /// Optional, user-selected terms that must occur in both the resume and the job.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resume_any: Vec<String>,
    #[serde(default)]
    pub legacy_title_reviewed: bool,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub exclude_companies: Vec<String>,
    #[serde(default)]
    pub description_all: Vec<String>,
    #[serde(default)]
    pub salary_min: Option<i64>,
    #[serde(default)]
    pub salary_max: Option<i64>,
    #[serde(default)]
    pub unknown_salary: UnknownSalaryPolicy,
    #[serde(default)]
    pub business: BusinessConfig,
}

impl MatchConfig {
    pub fn legacy_title_pending(&self) -> bool {
        if self.legacy_title_reviewed {
            return false;
        }
        let current: HashSet<String> = self.title_any.iter().map(|s| s.to_lowercase()).collect();
        let legacy: HashSet<String> = LEGACY_TITLE_WORDS
            .iter()
            .map(|s| s.to_lowercase())
            .collect();
        current == legacy
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageConfig {
    #[serde(default)]
    pub mode: MessageMode,
    #[serde(default = "default_template")]
    pub template: String,
    #[serde(default = "default_instructions")]
    pub instructions: String,
    /// AI selects a work topic from the job description without making
    /// applicant claims or including resume contents in the greeting request.
    #[serde(default)]
    pub ai_question_only: bool,
    #[serde(default)]
    pub job51_greeting: bool,
    #[serde(default)]
    pub job58_greeting: bool,
    #[serde(default)]
    pub yupao_send_resume: bool,
}

impl Default for MessageConfig {
    fn default() -> Self {
        Self {
            mode: MessageMode::Custom,
            template: default_template(),
            instructions: default_instructions(),
            ai_question_only: false,
            job51_greeting: false,
            job58_greeting: false,
            yupao_send_resume: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunConfig {
    #[serde(default = "default_max_sends")]
    pub max_sends: u32,
    #[serde(default)]
    pub daily_limit: Option<u32>,
    #[serde(default)]
    pub daily_limit_custom: bool,
    #[serde(default = "default_action_delay")]
    pub action_delay: (f64, f64),
    #[serde(default = "default_job_delay")]
    pub job_delay: (f64, f64),
    #[serde(default = "default_cooldown_every")]
    pub cooldown_every: u32,
    #[serde(default = "default_cooldown_seconds")]
    pub cooldown_seconds: (f64, f64),
    #[serde(default = "default_max_errors")]
    pub max_errors: u32,
}

impl Default for RunConfig {
    fn default() -> Self {
        Self {
            max_sends: default_max_sends(),
            daily_limit: None,
            daily_limit_custom: false,
            action_delay: default_action_delay(),
            job_delay: default_job_delay(),
            cooldown_every: default_cooldown_every(),
            cooldown_seconds: default_cooldown_seconds(),
            max_errors: default_max_errors(),
        }
    }
}

/// Relaxed BYOK LLM configuration supporting any OpenAI-compatible provider.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmConfig {
    #[serde(default = "default_llm_provider")]
    pub provider: String,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default = "default_llm_model")]
    pub model: String,
    #[serde(default = "default_system_prompt")]
    pub system_prompt: String,
    #[serde(default = "default_temperature")]
    pub temperature: f64,
    #[serde(default = "default_context_messages")]
    pub context_messages: u32,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            provider: default_llm_provider(),
            base_url: None,
            api_key_env: Some("KURA_LLM_API_KEY".into()),
            model: default_llm_model(),
            system_prompt: default_system_prompt(),
            temperature: default_temperature(),
            context_messages: default_context_messages(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutoReplyConfig {
    /// Runtime choices for a confirmed, single-conversation check only.
    #[serde(skip)]
    pub independent_quota: bool,
    #[serde(skip)]
    pub ask_only: bool,
    #[serde(default)]
    pub liepin_transport: LiepinTransport,
    #[serde(default = "default_interval_seconds")]
    pub interval_seconds: u32,
    #[serde(default = "default_settle_seconds")]
    pub settle_seconds: f64,
}

impl Default for AutoReplyConfig {
    fn default() -> Self {
        Self {
            independent_quota: false,
            ask_only: false,
            liepin_transport: LiepinTransport::Hybrid,
            interval_seconds: default_interval_seconds(),
            settle_seconds: default_settle_seconds(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleBatch {
    pub id: String,
    pub start: String,
    pub end: String,
    #[serde(default)]
    pub platform: Platform,
    #[serde(default = "default_batch_quantity")]
    pub quantity: u32,
    #[serde(default = "default_rest_minutes")]
    pub rest_minutes: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleConfig {
    #[serde(default)]
    pub batches: Vec<ScheduleBatch>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub platform: Platform,
    #[serde(default)]
    pub platform_filters: BTreeMap<Platform, BTreeMap<String, String>>,
    #[serde(default = "default_state_dir")]
    pub state_dir: String,
    #[serde(default)]
    pub browser: BrowserConfig,
    #[serde(default)]
    pub search: SearchConfig,
    #[serde(default, rename = "match")]
    pub match_config: MatchConfig,
    #[serde(default)]
    pub message: MessageConfig,
    #[serde(default)]
    pub run: RunConfig,
    #[serde(default)]
    pub llm: LlmConfig,
    #[serde(default)]
    pub auto_reply: AutoReplyConfig,
    #[serde(default)]
    pub schedule: ScheduleConfig,
    #[serde(default)]
    pub selectors: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job51_im_secret_path: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            platform: Platform::Boss,
            platform_filters: BTreeMap::new(),
            state_dir: default_state_dir(),
            browser: BrowserConfig::default(),
            search: SearchConfig::default(),
            match_config: MatchConfig::default(),
            message: MessageConfig::default(),
            run: RunConfig::default(),
            llm: LlmConfig::default(),
            auto_reply: AutoReplyConfig::default(),
            schedule: ScheduleConfig::default(),
            selectors: BTreeMap::new(),
            job51_im_secret_path: None,
        }
    }
}

impl Config {
    pub fn directory(&self, config_path: &Path) -> PathBuf {
        let raw = PathBuf::from(&self.state_dir);
        if raw.is_absolute() {
            raw
        } else {
            config_path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(raw)
        }
    }

    pub fn validate(&mut self) -> Result<(), KuraError> {
        // Browser
        if let Some(cdp) = self.browser.cdp_url.as_deref() {
            if !cdp.is_empty() {
                let parsed = Url::parse(cdp).map_err(|_| {
                    KuraError::Config("CDP 仅支持本机 localhost / 127.0.0.1 / ::1 地址".into())
                })?;
                let host = parsed.host_str().unwrap_or("");
                if !matches!(parsed.scheme(), "http" | "ws")
                    || !matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]")
                    || !parsed.username().is_empty()
                    || parsed.password().is_some()
                {
                    return Err(KuraError::Config(
                        "CDP 仅支持本机 localhost / 127.0.0.1 / ::1 地址".into(),
                    ));
                }
            }
        }
        if !(3..=120).contains(&self.browser.timeout_seconds) {
            return Err(KuraError::Config("browser.timeout_seconds 需在 3–120 秒之间".into()));
        }
        if !(10..=1800).contains(&self.browser.login_timeout_seconds) {
            return Err(KuraError::Config(
                "browser.login_timeout_seconds 需在 10–1800 秒之间".into(),
            ));
        }

        // Search
        self.search.keywords = dedup_trimmed(std::mem::take(&mut self.search.keywords));
        if self.search.keywords.is_empty()
            || self.search.keywords.len() > 20
            || self.search.keywords.iter().any(|s| s.chars().count() > 100)
        {
            return Err(KuraError::Config(
                "填写 1–20 个非空职位关键词，每个不超过 100 字".into(),
            ));
        }
        self.search.city = self.search.city.trim().to_string();
        if self.search.city.is_empty() {
            return Err(KuraError::Config("city 不能为空".into()));
        }
        for (k, v) in &self.search.filters {
            if !ALLOWED_FILTER_KEYS.contains(&k.as_str()) || v.trim().is_empty() {
                return Err(KuraError::Config("filters 需使用网页筛选名称及非空选项文字".into()));
            }
        }
        if self.search.max_jobs == Some(0) {
            return Err(KuraError::Config("search.max_jobs 须大于等于 1".into()));
        }
        if self.search.limits_version != 1 {
            return Err(KuraError::Config("search.limits_version 必须为 1".into()));
        }

        // Match & Business
        self.match_config.business.include_any =
            dedup_trimmed(std::mem::take(&mut self.match_config.business.include_any));
        self.match_config.business.exclude =
            dedup_trimmed(std::mem::take(&mut self.match_config.business.exclude));
        if self.match_config.business.include_any.len() > 20
            || self.match_config.business.exclude.len() > 20
            || self
                .match_config
                .business
                .include_any
                .iter()
                .chain(self.match_config.business.exclude.iter())
                .any(|w| w.chars().count() > 100)
        {
            return Err(KuraError::Config("业务方向最多 20 项，每项不超过 100 字".into()));
        }
        self.match_config.target_roles =
            dedup_trimmed(std::mem::take(&mut self.match_config.target_roles));
        if self.match_config.target_roles.len() > 20
            || self
                .match_config
                .target_roles
                .iter()
                .any(|w| w.chars().count() > 100)
        {
            return Err(KuraError::Config("目标岗位最多 20 项，每项不超过 100 字".into()));
        }
        self.match_config.title_any =
            dedup_trimmed(std::mem::take(&mut self.match_config.title_any));
        for terms in [&mut self.match_config.title_exclude, &mut self.match_config.resume_any] {
            *terms = dedup_trimmed(std::mem::take(terms));
            if terms.len() > 50 || terms.iter().any(|term| term.chars().count() > 100) {
                return Err(KuraError::Config(
                    "职位名排除词和简历匹配词各最多 50 项，每项不超过 100 字".into(),
                ));
            }
        }
        self.match_config.exclude = dedup_trimmed(std::mem::take(&mut self.match_config.exclude));
        self.match_config.exclude_companies =
            dedup_trimmed(std::mem::take(&mut self.match_config.exclude_companies));
        self.match_config.description_all =
            dedup_trimmed(std::mem::take(&mut self.match_config.description_all));
        if self.match_config.salary_min.is_some_and(|v| v < 0)
            || self.match_config.salary_max.is_some_and(|v| v < 0)
        {
            return Err(KuraError::Config("薪资区间不能为负数".into()));
        }
        if let (Some(min), Some(max)) = (self.match_config.salary_min, self.match_config.salary_max)
        {
            if min > max {
                return Err(KuraError::Config("salary_min 不得高于 salary_max".into()));
            }
        }

        // Message
        validate_template(&self.message.template)?;
        if self.message.instructions.chars().count() > 4000 {
            return Err(KuraError::Config("message.instructions 不得超过 4000 字".into()));
        }

        // Run
        if !(1..=2000).contains(&self.run.max_sends) {
            return Err(KuraError::Config("run.max_sends 需在 1–2000 之间".into()));
        }
        if let Some(limit) = self.run.daily_limit {
            if !(1..=2000).contains(&limit) {
                return Err(KuraError::Config("run.daily_limit 需在 1–2000 之间".into()));
            }
        }
        validate_delay(self.run.action_delay)?;
        validate_delay(self.run.job_delay)?;
        validate_delay(self.run.cooldown_seconds)?;
        if !(1..=100).contains(&self.run.cooldown_every) {
            return Err(KuraError::Config("run.cooldown_every 需在 1–100 之间".into()));
        }
        if !(1..=20).contains(&self.run.max_errors) {
            return Err(KuraError::Config("run.max_errors 需在 1–20 之间".into()));
        }

        // LLM (BYOK)
        self.llm.provider = self.llm.provider.trim().to_string();
        if self.llm.provider.is_empty() {
            self.llm.provider = default_llm_provider();
        }
        if let Some(base) = self.llm.base_url.as_deref() {
            let trimmed = base.trim();
            if trimmed.is_empty() {
                self.llm.base_url = None;
            } else {
                validate_llm_base_url(trimmed)?;
                self.llm.base_url = Some(trimmed.trim_end_matches('/').to_string());
            }
        }
        if let Some(env_name) = self.llm.api_key_env.as_deref() {
            let trimmed = env_name.trim();
            if trimmed.is_empty() {
                self.llm.api_key_env = None;
            } else {
                static ENV_RE: OnceLock<Regex> = OnceLock::new();
                let re = ENV_RE.get_or_init(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").unwrap());
                if !re.is_match(trimmed) {
                    return Err(KuraError::Config("llm.api_key_env 必须是合法环境变量名".into()));
                }
                self.llm.api_key_env = Some(trimmed.to_string());
            }
        }
        self.llm.model = self.llm.model.trim().to_string();
        static MODEL_RE: OnceLock<Regex> = OnceLock::new();
        let model_re =
            MODEL_RE.get_or_init(|| Regex::new(r"^[a-zA-Z0-9._:/-]{1,100}$").unwrap());
        if !model_re.is_match(&self.llm.model) {
            return Err(KuraError::Config("模型名称不能为空且须为 1–100 个安全字符".into()));
        }
        self.llm.system_prompt = self.llm.system_prompt.trim().to_string();
        if self.llm.system_prompt.is_empty() || self.llm.system_prompt.chars().count() > 20_000 {
            return Err(KuraError::Config("系统提示词需为 1–20000 字".into()));
        }
        if self.llm.system_prompt == PREVIOUS_SYSTEM_PROMPT {
            self.llm.system_prompt = DEFAULT_SYSTEM_PROMPT.into();
        }
        if !self.llm.temperature.is_finite() || !(0.0..=2.0).contains(&self.llm.temperature) {
            return Err(KuraError::Config("llm.temperature 需在 0–2 之间".into()));
        }
        if !(2..=50).contains(&self.llm.context_messages) {
            return Err(KuraError::Config("llm.context_messages 需在 2–50 之间".into()));
        }

        // Auto-reply
        if !(10..=3600).contains(&self.auto_reply.interval_seconds) {
            return Err(KuraError::Config(
                "auto_reply.interval_seconds 需在 10–3600 之间".into(),
            ));
        }
        if !self.auto_reply.settle_seconds.is_finite()
            || !(0.0..=10.0).contains(&self.auto_reply.settle_seconds)
        {
            return Err(KuraError::Config(
                "auto_reply.settle_seconds 需在 0–10 秒之间".into(),
            ));
        }

        // Schedule
        if self.schedule.batches.len() > 24 {
            return Err(KuraError::Config("每日定时挂机最多支持 24 个时间段".into()));
        }
        static BATCH_ID_RE: OnceLock<Regex> = OnceLock::new();
        static TIME_RE: OnceLock<Regex> = OnceLock::new();
        let id_re = BATCH_ID_RE.get_or_init(|| Regex::new(r"^[a-zA-Z0-9_-]{1,64}$").unwrap());
        let time_re = TIME_RE.get_or_init(|| Regex::new(r"^(?:[01]\d|2[0-3]):[0-5]\d$").unwrap());
        let mut seen_ids = HashSet::new();
        for batch in &self.schedule.batches {
            if !id_re.is_match(&batch.id) {
                return Err(KuraError::Config("批次标识需为 1–64 位字母、数字、_ 或 -".into()));
            }
            if !seen_ids.insert(&batch.id) {
                return Err(KuraError::Config("批次标识不能重复".into()));
            }
            if !time_re.is_match(&batch.start) || !time_re.is_match(&batch.end) {
                return Err(KuraError::Config("时间格式需为 HH:MM".into()));
            }
            if batch.end <= batch.start {
                return Err(KuraError::Config(
                    "结束时间须晚于开始时间；跨午夜请拆成两个时间段".into(),
                ));
            }
            if !(1..=2000).contains(&batch.quantity) {
                return Err(KuraError::Config("批次数量需在 1–2000 之间".into()));
            }
            if batch.rest_minutes > 1440 {
                return Err(KuraError::Config("批次冷却时间不得超过 1440 分钟".into()));
            }
        }
        let mut ordered: Vec<&ScheduleBatch> = self.schedule.batches.iter().collect();
        ordered.sort_by(|a, b| a.start.cmp(&b.start));
        if ordered.windows(2).any(|w| w[0].end > w[1].start) {
            return Err(KuraError::Config(
                "挂机时间段不能重叠；请为各平台分别安排时间".into(),
            ));
        }
        Ok(())
    }
}

fn validate_delay(bounds: (f64, f64)) -> Result<(), KuraError> {
    if !bounds.0.is_finite()
        || !bounds.1.is_finite()
        || !(0.0..=3600.0).contains(&bounds.0)
        || !(bounds.0..=3600.0).contains(&bounds.1)
    {
        return Err(KuraError::Config(
            "延时需为 [最小秒数, 最大秒数]，范围 0–3600".into(),
        ));
    }
    Ok(())
}

fn validate_llm_base_url(value: &str) -> Result<(), KuraError> {
    let parsed = Url::parse(value)
        .map_err(|_| KuraError::Config("llm.base_url 必须是合法的 HTTP(S) 地址".into()))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(KuraError::Config("llm.base_url 不能包含用户名或密码".into()));
    }
    match parsed.scheme() {
        "https" => Ok(()),
        "http" => {
            let host = parsed.host_str().unwrap_or("");
            if matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]") {
                Ok(())
            } else {
                Err(KuraError::Config(
                    "llm.base_url 非本机地址必须使用 https://".into(),
                ))
            }
        }
        _ => Err(KuraError::Config(
            "llm.base_url 仅支持 https:// 或本机 http://".into(),
        )),
    }
}

/// Strict Python `string.Formatter` parity: allows `{{`, `}}`, `{title}`, `{company}`, `{city}`, `{recruiter}`.
fn format_template(template: &str, job: Option<&Job>) -> Result<String, KuraError> {
    let mut out = String::with_capacity(template.len());
    let mut chars = template.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '{' => {
                if chars.peek() == Some(&'{') {
                    chars.next();
                    out.push('{');
                    continue;
                }
                let mut field = String::new();
                let mut closed = false;
                for inner in chars.by_ref() {
                    if inner == '}' {
                        closed = true;
                        break;
                    }
                    if inner == ':' || inner == '!' || inner == '{' {
                        return Err(KuraError::Config(
                            "模板仅支持 {title} {company} {city} {recruiter}，不支持格式表达式"
                                .into(),
                        ));
                    }
                    field.push(inner);
                }
                if !closed {
                    return Err(KuraError::Config(
                        "模板仅支持 {title} {company} {city} {recruiter}，不支持格式表达式".into(),
                    ));
                }
                let replacement = match field.as_str() {
                    "title" => job.map(|j| j.title.as_str()).unwrap_or(""),
                    "company" => job.map(|j| j.company.as_str()).unwrap_or(""),
                    "city" => job.map(|j| j.location.as_str()).unwrap_or(""),
                    "recruiter" => job.map(|j| j.recruiter.as_str()).unwrap_or(""),
                    _ => {
                        return Err(KuraError::Config(
                            "模板仅支持 {title} {company} {city} {recruiter}，不支持格式表达式"
                                .into(),
                        ));
                    }
                };
                out.push_str(replacement);
            }
            '}' => {
                if chars.peek() == Some(&'}') {
                    chars.next();
                    out.push('}');
                } else {
                    return Err(KuraError::Config(
                        "模板仅支持 {title} {company} {city} {recruiter}，不支持格式表达式".into(),
                    ));
                }
            }
            other => out.push(other),
        }
    }
    Ok(out)
}

fn validate_template(template: &str) -> Result<(), KuraError> {
    if template.trim().is_empty() || template.chars().count() > 1000 {
        return Err(KuraError::Config("打招呼模板需为 1–1000 字".into()));
    }
    let _ = format_template(template, None)?;
    Ok(())
}

pub fn render_message(config: &MessageConfig, job: &Job) -> Result<String, KuraError> {
    let rendered = format_template(&config.template, Some(job))?;
    if rendered.trim().is_empty() || rendered.chars().count() > 1000 {
        return Err(KuraError::Config("生成的消息为空或超过 1000 字".into()));
    }
    Ok(rendered)
}

pub fn filter_path(value: &str) -> Vec<String> {
    value
        .replace('＞', ">")
        .split('>')
        .map(|s| s.trim().to_string())
        .collect()
}

pub fn yupao_occupations(value: &str) -> Result<Vec<String>, KuraError> {
    static PART_RE: OnceLock<Regex> = OnceLock::new();
    static SEP_RE: OnceLock<Regex> = OnceLock::new();
    let sep = SEP_RE.get_or_init(|| Regex::new(r"[\s,，、c]+").unwrap());
    let part_re = PART_RE.get_or_init(|| Regex::new(r"^[1-9][0-9]{0,7}$").unwrap());
    let parts: Vec<String> = sep
        .split(value.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();
    if parts.is_empty() || parts.len() > 8 || parts.iter().any(|p| !part_re.is_match(p)) {
        return Err(KuraError::Config(
            "鱼泡网工种请填写网址中 c 后的编号，如 824；多个以逗号分隔，最多 8 个".into(),
        ));
    }
    Ok(dedup_trimmed(parts))
}

fn contains_mobile_phone(text: &str) -> bool {
    static PHONE_RE: OnceLock<Regex> = OnceLock::new();
    let re = PHONE_RE.get_or_init(|| Regex::new(r"1[3-9][0-9]{9}").unwrap());
    for m in re.find_iter(text) {
        let before_ok = text[..m.start()]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_digit());
        let after_ok = text[m.end()..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_digit());
        if before_ok && after_ok {
            return true;
        }
    }
    false
}

fn normalize_im_outgoing(message: &str) -> String {
    static NL_RE: OnceLock<Regex> = OnceLock::new();
    let re = NL_RE.get_or_init(|| Regex::new(r"\s*[\r\n]+\s*").unwrap());
    re.replace_all(message, " ").trim().to_string()
}

fn validate_im_template(text: &str, max_chars: usize, label: &str, check_compact_phone: bool) -> Result<(), KuraError> {
    let outgoing = normalize_im_outgoing(text);
    if outgoing.is_empty() {
        return Err(KuraError::Config(format!("{label}自定义招呼不可用：正文为空；请修改模板后再开始任务")));
    }
    if outgoing.chars().count() > max_chars {
        return Err(KuraError::Config(format!(
            "{label}自定义招呼不可用：超过单条消息 {max_chars} 字的限制；请修改模板后再开始任务"
        )));
    }
    let compact: String = outgoing
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    if contains_mobile_phone(&outgoing) || (check_compact_phone && contains_mobile_phone(&compact)) {
        return Err(KuraError::Config(format!(
            "{label}自定义招呼不可用：正文含手机号；请修改模板后再开始任务"
        )));
    }
    Ok(())
}

/// Platform-specific checks that apply when launching a task (switching platforms stays free).
/// Full static area resolution for job58/yupao districts is also enforced inside kura-adapters-b.
pub fn validate_platform(config: &Config) -> Result<(), KuraError> {
    let is_unset = |v: &str| matches!(v.trim(), "不限" | "全部");
    match config.platform {
        Platform::Job58 => {
            let city = config.search.city.trim();
            if city.is_empty() || city == "全国" {
                return Err(KuraError::Config(
                    "58同城按城市分站搜索，不支持“全国”，请在任务工作台选择具体城市".into(),
                ));
            }
            if config.message.job58_greeting {
                if !matches!(config.message.mode, MessageMode::Custom | MessageMode::Ai) {
                    return Err(KuraError::Config(
                        "58同城投递后打招呼请选择“自定义招呼”或“AI 岗位招呼”作为招呼内容，未开始任务"
                            .into(),
                    ));
                }
                if config.message.mode == MessageMode::Custom {
                    validate_im_template(&config.message.template, 500, "58同城", true)?;
                }
            } else if config.message.mode != MessageMode::Platform {
                return Err(KuraError::Config(
                    "58同城未开启投递后打招呼时只投递简历，消息方式请选择“仅投递简历”；自定义与 AI 招呼不会发送，未开始任务"
                        .into(),
                ));
            }
            for (label, value) in &config.search.filters {
                let v = value.trim();
                if is_unset(v) || label == "工作区域" {
                    continue;
                }
                let Some((_, name, _, options)) =
                    JOB58_FILTERS.iter().find(|(k, _, _, _)| k == &label.as_str())
                else {
                    return Err(KuraError::Config(format!("58同城暂不支持筛选：{label}")));
                };
                if !options.iter().any(|(opt, _)| opt == &v) {
                    let choices = options
                        .iter()
                        .map(|(opt, _)| *opt)
                        .collect::<Vec<_>>()
                        .join("、");
                    return Err(KuraError::Config(format!(
                        "58同城{name}没有“{v}”选项，可选：{choices}"
                    )));
                }
            }
            Ok(())
        }
        Platform::Yupao => {
            if config.message.mode == MessageMode::Custom {
                validate_im_template(&config.message.template, 300, "鱼泡网", false)?;
            }
            for (label, value) in &config.search.filters {
                let v = value.trim();
                if is_unset(v) || label == "工作区域" {
                    continue;
                }
                if label == "职位类型" {
                    let _ = yupao_occupations(v)?;
                    continue;
                }
                let Some((_, name, options)) =
                    YUPAO_FILTERS.iter().find(|(k, _, _)| k == &label.as_str())
                else {
                    let suffix = if label == "福利待遇" {
                        "（职位搜索页没有福利筛选）"
                    } else {
                        ""
                    };
                    return Err(KuraError::Config(format!(
                        "鱼泡网暂不支持筛选：{label}{suffix}"
                    )));
                };
                if !options.iter().any(|(opt, _)| opt == &v) {
                    let choices = options
                        .iter()
                        .map(|(opt, _)| *opt)
                        .collect::<Vec<_>>()
                        .join("、");
                    return Err(KuraError::Config(format!(
                        "鱼泡网{name}没有“{v}”选项，可选：{choices}"
                    )));
                }
            }
            Ok(())
        }
        Platform::Job51 => {
            let city = config.search.city.trim();
            if city.is_empty() || city == "全国" {
                return Err(KuraError::Config(
                    "前程无忧需要选择具体城市（网站不支持“全国”搜索），请在任务工作台选择城市"
                        .into(),
                ));
            }
            if config.message.mode != MessageMode::Platform {
                return Err(KuraError::Config(
                    "前程无忧请使用平台投递方式；投递后招呼由“投递成功后打招呼”开关控制，自定义与 AI 招呼模式不可用，未开始任务"
                        .into(),
                ));
            }
            for (label, value) in &config.search.filters {
                let v = value.trim();
                if is_unset(v) {
                    continue;
                }
                let Some((_, name, _, options)) =
                    JOB51_FILTERS.iter().find(|(k, _, _, _)| k == &label.as_str())
                else {
                    return Err(KuraError::Config(format!("前程无忧暂不支持筛选：{label}")));
                };
                match options {
                    None => {
                        let path = filter_path(v);
                        if path.iter().any(|p| p.is_empty()) || path.len() > 3 {
                            return Err(KuraError::Config(format!(
                                "前程无忧{name}请按“大类 > 子类”填写网页上的选项文字"
                            )));
                        }
                    }
                    Some(opts) if !opts.contains(&v) => {
                        return Err(KuraError::Config(format!(
                            "前程无忧{name}没有“{v}”选项，可选：{}",
                            opts.join("、")
                        )));
                    }
                    Some(_) => {}
                }
            }
            Ok(())
        }
        Platform::Zhaopin if config.search.city.trim() == "全国" => Err(KuraError::Config(
            "智联招聘需要具体城市，请在全局策略或账号设置中选择城市".into(),
        )),
        Platform::Boss | Platform::Zhaopin | Platform::Liepin => Ok(()),
    }
}

/// Remove unversioned legacy desktop scan caps and legacy llm.max_tokens.
pub fn migrate_desktop_config(data: &mut Value) {
    let Some(obj) = data.as_object_mut() else {
        return;
    };
    if let Some(search) = obj.get_mut("search").and_then(Value::as_object_mut) {
        if !search.contains_key("limits_version") {
            search.insert("max_jobs".into(), Value::Null);
            search.insert("max_scrolls".into(), Value::Null);
            search.insert("limits_version".into(), Value::from(1));
        }
    }
    if let Some(llm) = obj.get_mut("llm").and_then(Value::as_object_mut) {
        llm.remove("max_tokens");
    }
}

pub fn parse_config_value(mut value: Value, desktop: bool) -> Result<Config, KuraError> {
    if !value.is_object() {
        return Err(KuraError::Config("配置必须是 YAML/JSON 对象".into()));
    }
    if let Some(llm) = value.get_mut("llm").and_then(Value::as_object_mut) {
        llm.remove("max_tokens");
    }
    if desktop {
        migrate_desktop_config(&mut value);
    }
    let mut config: Config = serde_json::from_value(value)
        .map_err(|e| KuraError::Config(format!("配置校验失败：{e}")))?;
    config.validate()?;
    Ok(config)
}

pub fn load_config(path: &Path, desktop: bool) -> Result<Config, KuraError> {
    let raw = fs::read_to_string(path)?;
    let mut value: Value = serde_yml::from_str(&raw)
        .map_err(|e| KuraError::Config(format!("配置 YAML 解析失败：{e}")))?;
    if !value.is_object() {
        return Err(KuraError::Config("配置必须是 YAML 对象".into()));
    }
    let is_desktop_file = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == "desktop.yaml");
    if is_desktop_file {
        if let Some(run) = value.get_mut("run").and_then(Value::as_object_mut) {
            let is_legacy_20 = run.get("daily_limit").and_then(Value::as_u64) == Some(20);
            let custom = run
                .get("daily_limit_custom")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if is_legacy_20 && !custom {
                run.insert("daily_limit".into(), Value::Null);
            }
        }
    }
    parse_config_value(value, desktop || is_desktop_file)
}

pub fn dump_config(config: &Config) -> Result<String, KuraError> {
    serde_yml::to_string(config)
        .map_err(|e| KuraError::Config(format!("配置 YAML 序列化失败：{e}")))
}

/// Portable relative `./data` resolver (sibling of executable), overridden by `KURA_DATA_DIR`.
pub fn data_dir() -> PathBuf {
    if let Some(override_dir) = std::env::var_os("KURA_DATA_DIR") {
        if !override_dir.is_empty() {
            return PathBuf::from(override_dir);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            return parent.join("data");
        }
    }
    PathBuf::from("data")
}
