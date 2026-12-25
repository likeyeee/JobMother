use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use url::Url;

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    #[default]
    Boss,
    Zhaopin,
    Liepin,
    Job51,
    Job58,
    Yupao,
}

impl Platform {
    pub const ALL: [Platform; 6] = [
        Platform::Boss,
        Platform::Zhaopin,
        Platform::Liepin,
        Platform::Job51,
        Platform::Job58,
        Platform::Yupao,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Platform::Boss => "boss",
            Platform::Zhaopin => "zhaopin",
            Platform::Liepin => "liepin",
            Platform::Job51 => "job51",
            Platform::Job58 => "job58",
            Platform::Yupao => "yupao",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Platform::Boss => "BOSS 直聘",
            Platform::Zhaopin => "智联招聘",
            Platform::Liepin => "猎聘",
            Platform::Job51 => "前程无忧",
            Platform::Job58 => "58同城",
            Platform::Yupao => "鱼泡网",
        }
    }

    pub const fn domain(self) -> &'static str {
        match self {
            Platform::Boss => "zhipin.com",
            Platform::Zhaopin => "zhaopin.com",
            Platform::Liepin => "liepin.com",
            Platform::Job51 => "51job.com",
            Platform::Job58 => "58.com",
            Platform::Yupao => "yupao.com",
        }
    }

    pub const fn login_url(self) -> &'static str {
        match self {
            Platform::Boss => "https://www.zhipin.com/web/user/?ka=header-login",
            Platform::Zhaopin => "https://passport.zhaopin.com/login",
            Platform::Liepin => "https://www.liepin.com/",
            Platform::Job51 => "https://login.51job.com/login.php?lang=c&url=https%3A%2F%2Fwe.51job.com%2Fpc%2Fsearch",
            Platform::Job58 => "https://passport.58.com/login/?path=https%3A%2F%2Fjianli.58.com%2Fresumecommon%2Fjobsearch",
            Platform::Yupao => "https://www.yupao.com/",
        }
    }

    pub const fn jobs_url(self) -> &'static str {
        match self {
            Platform::Boss => "https://www.zhipin.com/web/geek/jobs",
            Platform::Zhaopin => "https://www.zhaopin.com/jobs/?pageMode=search",
            Platform::Liepin => "https://www.liepin.com/zhaopin/",
            Platform::Job51 => "https://we.51job.com/pc/search?searchType=2",
            Platform::Job58 => "https://bj.58.com/job/",
            Platform::Yupao => "https://www.yupao.com/zhaogong/",
        }
    }

    pub const fn is_chrome_platform(self) -> bool {
        is_chrome_platform(self)
    }

    pub const fn supports_reply(self) -> bool {
        !matches!(self, Platform::Zhaopin)
    }

    pub const fn supports_auto_reply(self) -> bool {
        !matches!(self, Platform::Zhaopin)
    }

    pub const fn supports_schedule(self) -> bool {
        !matches!(self, Platform::Liepin)
    }

    pub const fn info(self) -> PlatformInfo {
        PlatformInfo {
            id: self,
            name: self.display_name(),
            domain: self.domain(),
            login: self.login_url(),
            jobs: self.jobs_url(),
            chrome_platform: self.is_chrome_platform(),
        }
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Platform {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "boss" => Ok(Platform::Boss),
            "zhaopin" => Ok(Platform::Zhaopin),
            "liepin" => Ok(Platform::Liepin),
            "job51" => Ok(Platform::Job51),
            "job58" => Ok(Platform::Job58),
            "yupao" => Ok(Platform::Yupao),
            other => Err(format!("不支持的招聘平台: {other}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PlatformInfo {
    pub id: Platform,
    pub name: &'static str,
    pub domain: &'static str,
    pub login: &'static str,
    pub jobs: &'static str,
    pub chrome_platform: bool,
}

/// Returns true for sessions presenting standard Chrome identity and humanlike input.
pub const fn is_chrome_platform(platform: Platform) -> bool {
    matches!(platform, Platform::Job51 | Platform::Job58 | Platform::Yupao)
}

/// Matches an HTTPS URL (without credentials) to one of the 6 supported platforms.
pub fn platform_for_url(value: &str) -> Option<Platform> {
    let url = Url::parse(value).ok()?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    Platform::ALL.into_iter().find(|platform| {
        let domain = platform.domain();
        host == domain || host.ends_with(&format!(".{domain}"))
    })
}

pub fn allowed_url(value: &str, platform: Option<Platform>) -> bool {
    match platform_for_url(value) {
        Some(found) => platform.is_none_or(|expected| expected == found),
        None => false,
    }
}
