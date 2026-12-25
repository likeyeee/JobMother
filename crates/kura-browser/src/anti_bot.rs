//! Anti-bot Chromium stealth emulation for `chromePlatforms` (51job, 58同城, 鱼泡网).
//!
//! Ported from `desktop/job51-env.cjs` and `desktop/job51-env-preload.cjs`:
//! - Exact Chromium GREASE brand ordering (`components/embedder_support/user_agent_utils.cc`).
//! - `Emulation.setUserAgentOverride` payload preserving native machine hints.
//! - Pre-document `window.chrome` (`loadTimes`, `csi`, `app`) with `Function.prototype.toString`
//!   Proxy returning `[native code]`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const GREASE_CHARS: [char; 11] = [' ', '(', ':', '-', '.', '/', ')', ';', '=', '?', '_'];
pub const GREASE_VERSIONS: [&str; 3] = ["8", "99", "24"];
pub const GREASE_ORDERS: [[usize; 3]; 6] = [
    [0, 1, 2],
    [0, 2, 1],
    [1, 0, 2],
    [1, 2, 0],
    [2, 0, 1],
    [2, 1, 0],
];

/// Chromium expands this to `"zh-CN,zh;q=0.9"`; passing q-values directly would duplicate them.
pub const ACCEPT_LANGUAGE: &str = "zh-CN,zh";

/// High-entropy hints that describe the host machine rather than the browser brand.
pub const NATIVE_HINTS: [&str; 6] = [
    "architecture",
    "bitness",
    "formFactors",
    "model",
    "platformVersion",
    "wow64",
];

/// JavaScript snippet querying host native Client Hints metadata.
pub const NATIVE_METADATA_JS: &str = r#"navigator.userAgentData.getHighEntropyValues(["architecture","bitness","formFactors","model","platformVersion","wow64"])"#;

/// One brand entry in `navigator.userAgentData.brands` / `fullVersionList`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrandVersion {
    pub brand: String,
    pub version: String,
}

/// Host machine Client Hints captured from the real WebView2/Chromium renderer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeHints {
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub platform_version: String,
    #[serde(default)]
    pub architecture: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub mobile: bool,
    #[serde(default)]
    pub bitness: String,
    #[serde(default)]
    pub wow64: bool,
    #[serde(default)]
    pub form_factors: Vec<String>,
}

/// Metadata object for CDP `Emulation.setUserAgentOverride`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserAgentMetadata {
    pub brands: Vec<BrandVersion>,
    pub full_version_list: Vec<BrandVersion>,
    pub full_version: String,
    pub platform: String,
    pub platform_version: String,
    pub architecture: String,
    pub model: String,
    pub mobile: bool,
    pub bitness: String,
    pub wow64: bool,
    pub form_factors: Vec<String>,
}

/// Complete payload for CDP `Emulation.setUserAgentOverride`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserAgentOverride {
    pub user_agent: String,
    pub accept_language: String,
    pub user_agent_metadata: UserAgentMetadata,
}

/// Compute Chromium GREASE brand order seeded by the major browser version.
/// Exact parity with `chromeBrands(major)` in `desktop/job51-env.cjs`.
pub fn chrome_brands(major: u32) -> [BrandVersion; 3] {
    let seed = major as usize;
    let order = GREASE_ORDERS[seed % GREASE_ORDERS.len()];
    let mut list: [Option<BrandVersion>; 3] = [None, None, None];
    list[order[0]] = Some(BrandVersion {
        brand: format!(
            "Not{}A{}Brand",
            GREASE_CHARS[seed % 11],
            GREASE_CHARS[(seed + 1) % 11]
        ),
        version: GREASE_VERSIONS[seed % 3].to_string(),
    });
    list[order[1]] = Some(BrandVersion {
        brand: "Chromium".to_string(),
        version: major.to_string(),
    });
    list[order[2]] = Some(BrandVersion {
        brand: "Google Chrome".to_string(),
        version: major.to_string(),
    });
    [
        list[0].take().expect("slot 0 filled"),
        list[1].take().expect("slot 1 filled"),
        list[2].take().expect("slot 2 filled"),
    ]
}

/// Build standard Chrome User-Agent string for the given major version and OS family
/// (`"macos"`, `"linux"`, or `"windows"`).
pub fn chrome_user_agent(major: u32, os: &str) -> String {
    let system = match os {
        "macos" | "darwin" => "Macintosh; Intel Mac OS X 10_15_7",
        "linux" => "X11; Linux x86_64",
        _ => "Windows NT 10.0; Win64; x64",
    };
    format!(
        "Mozilla/5.0 ({system}) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{major}.0.0.0 Safari/537.36"
    )
}

/// Build the `Emulation.setUserAgentOverride` payload keeping host machine hints intact.
pub fn chrome_override(native: &NativeHints, full_version: &str, os: &str) -> UserAgentOverride {
    let major: u32 = full_version
        .split('.')
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or(130);
    let brands = chrome_brands(major).to_vec();
    let full_version_list = brands
        .iter()
        .map(|b| BrandVersion {
            brand: b.brand.clone(),
            version: if b.brand == "Chromium" || b.brand == "Google Chrome" {
                full_version.to_string()
            } else {
                format!("{}.0.0.0", b.version)
            },
        })
        .collect();
    UserAgentOverride {
        user_agent: chrome_user_agent(major, os),
        accept_language: ACCEPT_LANGUAGE.to_string(),
        user_agent_metadata: UserAgentMetadata {
            brands,
            full_version_list,
            full_version: full_version.to_string(),
            platform: native.platform.clone(),
            platform_version: native.platform_version.clone(),
            architecture: native.architecture.clone(),
            model: native.model.clone(),
            mobile: native.mobile,
            bitness: native.bitness.clone(),
            wow64: native.wow64,
            form_factors: native.form_factors.clone(),
        },
    }
}

/// Pre-document JS injected via CDP `Page.addScriptToExecuteOnDocumentCreated` or
/// WebView2 `AddScriptToExecuteOnDocumentCreated`.
///
/// Exact parity with `chromeEnvironment()` in `desktop/job51-env-preload.cjs`.
pub const CHROME_ENVIRONMENT_JS: &str = r#"(() => {
  if (globalThis.__kuraChromeEnvInstalled) return;
  Object.defineProperty(globalThis, '__kuraChromeEnvInstalled', { value: true });
  const names = new WeakMap();
  const origToString = Function.prototype.toString;
  const proxy = new Proxy(origToString, {
    apply(target, self, args) {
      return names.has(self)
        ? `function ${names.get(self)}() { [native code] }`
        : Reflect.apply(target, self, args);
    },
  });
  names.set(proxy, 'toString');
  const desc = Object.getOwnPropertyDescriptor(Function.prototype, 'toString');
  if (desc) {
    Object.defineProperty(Function.prototype, 'toString', {
      ...desc,
      value: proxy,
    });
  }
  const native = (fn, name) => (names.set(fn, name), fn);

  const chrome = window.chrome || (window.chrome = {});
  const define = (key, value) =>
    Object.defineProperty(chrome, key, {
      value,
      writable: true,
      enumerable: true,
      configurable: true,
    });
  const timing = () => performance.getEntriesByType('navigation')[0];
  if (!chrome.loadTimes)
    define(
      'loadTimes',
      native(function loadTimes() {
        const nav = timing();
        const at = (ms) => (performance.timeOrigin + (ms || 0)) / 1000;
        return {
          requestTime: at(nav?.requestStart),
          startLoadTime: at(nav?.startTime),
          commitLoadTime: at(nav?.responseStart),
          finishDocumentLoadTime: at(nav?.domContentLoadedEventEnd),
          finishLoadTime: at(nav?.loadEventEnd),
          firstPaintTime: at(performance.getEntriesByName('first-paint')[0]?.startTime),
          firstPaintAfterLoadTime: 0,
          navigationType: 'Other',
          wasFetchedViaSpdy: nav?.nextHopProtocol === 'h2',
          wasNpnNegotiated: /^h2|http\/2/.test(nav?.nextHopProtocol || ''),
          npnNegotiatedProtocol: nav?.nextHopProtocol || 'unknown',
          wasAlternateProtocolAvailable: false,
          connectionInfo: nav?.nextHopProtocol || 'http/1.1',
        };
      }, 'loadTimes'),
    );
  if (!chrome.csi)
    define(
      'csi',
      native(function csi() {
        const nav = timing();
        return {
          onloadT: Math.round(performance.timeOrigin + (nav?.loadEventEnd || 0)),
          startE: Math.round(performance.timeOrigin),
          pageT: performance.now(),
          tran: 15,
        };
      }, 'csi'),
    );
  if (!chrome.app) {
    const app = {
      isInstalled: false,
      InstallState: {
        DISABLED: 'disabled',
        INSTALLED: 'installed',
        NOT_INSTALLED: 'not_installed',
      },
      RunningState: {
        CANNOT_RUN: 'cannot_run',
        READY_TO_RUN: 'ready_to_run',
        RUNNING: 'running',
      },
      getDetails: native(() => null, 'getDetails'),
      getIsInstalled: native(() => false, 'getIsInstalled'),
      runningState: native(() => 'cannot_run', 'runningState'),
    };
    define('app', app);
  }
})();"#;

/// Build a JSON payload for CDP `Emulation.setUserAgentOverride`.
pub fn override_cdp_params(
    native: &NativeHints,
    full_version: &str,
    os: &str,
) -> Result<Value, serde_json::Error> {
    serde_json::to_value(chrome_override(native, full_version, os))
}
