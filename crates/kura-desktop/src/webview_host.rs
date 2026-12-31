use crate::events;
use crate::session_import::{CookieSameSite, ValidatedCookie};
use crate::spotlight_win::SpotlightRouter;
use kura_browser::anti_bot::CHROME_ENVIRONMENT_JS;
use kura_browser::guard::{fit_measure_js, FitMeasurement, FitState};
#[cfg(windows)]
use kura_browser::guard::login_state_js;
use kura_browser::spotlight::SpotlightRect;
use kura_types::{
    account_webview_prefix, allowed_url, platform_for_url, reconcile_login_state,
    LoginProbeSource, LoginState, Platform,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use tauri::webview::{NewWindowResponse, PageLoadEvent, WebviewBuilder};
use tauri::{
    AppHandle, LogicalPosition, LogicalSize, Manager, Position, Rect, Size, Webview, WebviewUrl,
    Window,
};
use tokio::sync::oneshot;
use url::Url;

pub const MIN_VIEWPORT_DIM: f64 = 40.0;
pub const BG_LOGICAL_WIDTH: f64 = 1024.0;
pub const BG_LOGICAL_HEIGHT: f64 = 720.0;
/// Off-screen child coordinates for `RunningBackground` WebView2 tabs.
/// Kept within [-8000, -8000] logical px so even at 300% Windows DPI scaling (-24000 physical px)
/// it stays safely inside Win32 16-bit signed `WM_MOVE` coordinates while remaining 100% clipped
/// outside the parent client area (`SetIsVisible(true)` keeps live Chromium rendering unthrottled).
pub const BG_PARK_X: f64 = -8000.0;
pub const BG_PARK_Y: f64 = -8000.0;
pub const UNTHROTTLE_BROWSER_ARGS: &str =
    "--disable-background-timer-throttling --disable-renderer-backgrounding --disable-backgrounding-occluded-windows";

static OPEN_JOB_RE: OnceLock<Regex> = OnceLock::new();

/// Exact 6-platform job detail URL allowlist matching legacy `desktop/main.cjs`.
pub fn is_valid_job_url(url: &str) -> bool {
    let re = OPEN_JOB_RE.get_or_init(|| {
        Regex::new(
            r"^https://(?:www\.zhipin\.com/job_detail/[A-Za-z0-9_~\-]+\.html|www\.zhaopin\.com/jobdetail/[A-Za-z0-9_-]+\.htm|www\.liepin\.com/(?:job|a)/[0-9]+\.shtml|jobs\.51job\.com/[a-z0-9-]+/[0-9]+\.html|[a-z0-9]+\.58\.com/[a-z0-9_-]+/[0-9]{6,20}x\.shtml|www\.yupao\.com/zhaogong/[0-9]{1,20}(?:/[A-Za-z0-9]{6,40})?\.html)$",
        )
        .expect("valid job URL regex")
    });
    re.is_match(url)
}

/// 3-state WebView2 visibility & Z-order parking policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParkingState {
    Previewed,
    RunningBackground,
    IdleHidden,
}

/// Deterministic window layout derived from [`ParkingState`] and clamped preview bounds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TabWindowLayout {
    Hidden,
    Shown {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        on_top: bool,
    },
}

/// Compute exact parking state for one tab.
pub fn compute_parking_state(
    is_account_active_tab: bool,
    is_previewed_account: bool,
    preview_visible: bool,
    is_account_running: bool,
) -> ParkingState {
    if is_account_active_tab && is_previewed_account && preview_visible {
        ParkingState::Previewed
    } else if is_account_active_tab && is_account_running {
        ParkingState::RunningBackground
    } else {
        ParkingState::IdleHidden
    }
}

/// Pure layout resolver enforcing the off-screen invariant for background-running tabs.
pub fn compute_tab_window_layout(
    mode: ParkingState,
    clamped: &ViewportBounds,
) -> TabWindowLayout {
    match mode {
        ParkingState::IdleHidden => TabWindowLayout::Hidden,
        ParkingState::RunningBackground => TabWindowLayout::Shown {
            x: BG_PARK_X,
            y: BG_PARK_Y,
            width: clamped.width.max(BG_LOGICAL_WIDTH),
            height: clamped.height.max(BG_LOGICAL_HEIGHT),
            on_top: false,
        },
        ParkingState::Previewed => {
            if clamped.visible
                && clamped.width >= MIN_VIEWPORT_DIM
                && clamped.height >= MIN_VIEWPORT_DIM
            {
                TabWindowLayout::Shown {
                    x: clamped.x,
                    y: clamped.y,
                    width: clamped.width,
                    height: clamped.height,
                    on_top: true,
                }
            } else {
                TabWindowLayout::Hidden
            }
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewportBounds {
    pub visible: bool,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl ViewportBounds {
    fn to_spotlight_rect(&self) -> SpotlightRect {
        SpotlightRect {
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
        }
    }
}

/// Clamp a logical viewport rect strictly inside the main window's logical content area.
/// Forces `visible = false` whenever width or height falls below `MIN_VIEWPORT_DIM`.
pub fn clamp_viewport(bounds: &ViewportBounds, win_w: f64, win_h: f64) -> ViewportBounds {
    let max_w = win_w.max(0.0);
    let max_h = win_h.max(0.0);
    let x = bounds.x.clamp(0.0, max_w);
    let y = bounds.y.clamp(0.0, max_h);
    let width = bounds.width.max(0.0).min((max_w - x).max(0.0));
    let height = bounds.height.max(0.0).min((max_h - y).max(0.0));
    ViewportBounds {
        visible: bounds.visible && width >= MIN_VIEWPORT_DIM && height >= MIN_VIEWPORT_DIM,
        x,
        y,
        width,
        height,
    }
}

/// Resolved navigation action for `WebViewHost::navigate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavTarget {
    OpenNew(String),
    Existing {
        tab_id: String,
        explicit_url: Option<String>,
    },
}

/// Resolve a `browser_navigate` command cleanly, auto-creating a tab for
/// `"login"`, `"jobs"`, `"reload"`, or valid `"goto"` URLs when no tab is open yet.
pub fn resolve_navigation_target(
    active_tab: Option<&str>,
    platform: Platform,
    action: &str,
    url: Option<&str>,
) -> Result<NavTarget, String> {
    let explicit_url = match action {
        "login" => Some(platform.login_url().to_string()),
        "jobs" => Some(platform.jobs_url().to_string()),
        "goto" => {
            let u = url
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "缺少目标 URL".to_string())?;
            if !allowed_url(u, Some(platform)) {
                return Err(format!("禁止跳转到非平台域名: {u}"));
            }
            Some(u.to_string())
        }
        _ => None,
    };

    if let Some(id) = active_tab {
        return Ok(NavTarget::Existing {
            tab_id: id.to_string(),
            explicit_url,
        });
    }

    match action {
        "login" | "jobs" | "goto" => Ok(NavTarget::OpenNew(
            explicit_url.expect("explicit URL resolved for login/jobs/goto"),
        )),
        "reload" => Ok(NavTarget::OpenNew(platform.jobs_url().to_string())),
        "back" | "forward" | "stop" => Err("当前没有打开的浏览器标签页".into()),
        other => Err(format!("未知导航操作: {other}")),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TabMeta {
    pub id: String,
    pub account_id: String,
    pub platform: Platform,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
}

struct AccountBrowserState {
    platform: Platform,
    login_state: LoginState,
    login_probe_seq: u64,
    active_tab: Option<String>,
    tabs: HashMap<String, TabMeta>,
    tab_order: Vec<String>,
    fit_states: HashMap<String, FitState>,
    fit_zooms: HashMap<String, f64>,
    fit_seqs: HashMap<String, u64>,
    last_active_at: Instant,
    #[cfg(windows)]
    driver: Option<Arc<kura_browser::webview2_cdp::WebView2CdpDriver>>,
}

impl AccountBrowserState {
    fn new(platform: Platform) -> Self {
        Self {
            platform,
            login_state: LoginState::Unknown,
            login_probe_seq: 0,
            active_tab: None,
            tabs: HashMap::new(),
            tab_order: Vec::new(),
            fit_states: HashMap::new(),
            fit_zooms: HashMap::new(),
            fit_seqs: HashMap::new(),
            last_active_at: Instant::now(),
            #[cfg(windows)]
            driver: None,
        }
    }

    #[cfg(windows)]
    fn next_fit_zoom(&mut self, tab_id: &str, width: f64, height: f64) -> Option<f64> {
        let zoom = self
            .fit_states
            .get(tab_id)
            .map(|fs| fs.current_zoom(width, height))
            .unwrap_or(1.0);
        let prev = self.fit_zooms.get(tab_id).copied().unwrap_or(1.0);
        if (zoom - prev).abs() > 0.005 {
            self.fit_zooms.insert(tab_id.to_string(), zoom);
            Some(zoom)
        } else {
            None
        }
    }
}

type LoginStateHandler = Arc<dyn Fn(&str, LoginState, LoginProbeSource) -> LoginState + Send + Sync>;

struct Inner {
    preview_account: Option<String>,
    preview_viewport: ViewportBounds,
    preview_watch_seq: u64,
    running_accounts: HashSet<String>,
    accounts: HashMap<String, AccountBrowserState>,
    on_login_state: Option<LoginStateHandler>,
}

/// Manages isolated per-account embedded recruitment WebView2 sessions (`./data/accounts/<id>/profile`)
/// with 3-state HWND Z-order parking:
/// 1. Previewed (`HWND_TOP`, clamped drawer bounds, visible)
/// 2. Running in background (`HWND_BOTTOM`, behind `"ui"`, visible, `>= 1024x720`)
/// 3. Idle / paused / stopped (hidden, eligible for idle unload)
#[derive(Clone)]
pub struct WebViewHost {
    app: AppHandle,
    data_dir: PathBuf,
    spotlight: SpotlightRouter,
    next_id: Arc<AtomicU64>,
    inner: Arc<Mutex<Inner>>,
}

#[derive(Debug, Clone)]
pub struct HydrationResult {
    pub injected_count: usize,
    pub user_agent_applied: bool,
}

fn window_logical_size(win: &Window) -> Option<(f64, f64)> {
    let inner = win.inner_size().ok()?;
    let scale = win.scale_factor().unwrap_or(1.0).max(0.5);
    Some((inner.width as f64 / scale, inner.height as f64 / scale))
}

impl WebViewHost {
    pub fn new(app: AppHandle, data_dir: PathBuf, spotlight: SpotlightRouter) -> Self {
        Self {
            app,
            data_dir,
            spotlight,
            next_id: Arc::new(AtomicU64::new(1)),
            inner: Arc::new(Mutex::new(Inner {
                preview_account: None,
                preview_viewport: ViewportBounds::default(),
                preview_watch_seq: 0,
                running_accounts: HashSet::new(),
                accounts: HashMap::new(),
                on_login_state: None,
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn spotlight_router(&self) -> &SpotlightRouter {
        &self.spotlight
    }

    pub fn set_login_state_handler<F>(&self, handler: F)
    where
        F: Fn(&str, LoginState, LoginProbeSource) -> LoginState + Send + Sync + 'static,
    {
        self.lock().on_login_state = Some(Arc::new(handler));
    }

    pub fn register_account(&self, account_id: &str, platform: Platform) {
        self.lock()
            .accounts
            .entry(account_id.to_string())
            .or_insert_with(|| AccountBrowserState::new(platform))
            .platform = platform;
    }

    pub fn register_account_with_login(
        &self,
        account_id: &str,
        platform: Platform,
        login_state: LoginState,
    ) {
        let mut g = self.lock();
        let st = g
            .accounts
            .entry(account_id.to_string())
            .or_insert_with(|| AccountBrowserState::new(platform));
        st.platform = platform;
        st.login_state = login_state;
    }

    pub fn login_state(&self, account_id: &str) -> Option<LoginState> {
        self.lock().accounts.get(account_id).map(|st| st.login_state)
    }

    fn apply_observed_login_state(
        &self,
        account_id: &str,
        observed: LoginState,
        source: LoginProbeSource,
    ) -> (LoginState, bool) {
        let (prev, platform, handler) = {
            let g = self.lock();
            let Some(st) = g.accounts.get(account_id) else {
                return (LoginState::Unknown, false);
            };
            (st.login_state, st.platform, g.on_login_state.clone())
        };
        let next = match handler {
            Some(cb) => cb(account_id, observed, source),
            None => reconcile_login_state(prev, observed, source).next,
        };
        let changed = next != prev;
        if changed {
            if let Some(st) = self.lock().accounts.get_mut(account_id) {
                st.login_state = next;
            }
            events::emit_browser_login_state(&self.app, account_id, platform, next);
            self.emit_tabs(account_id);
        }
        (next, changed)
    }

    #[cfg(windows)]
    pub fn attach_account_driver(
        &self,
        account_id: &str,
        platform: Platform,
        driver: Arc<kura_browser::webview2_cdp::WebView2CdpDriver>,
    ) {
        let mut g = self.lock();
        let st = g
            .accounts
            .entry(account_id.to_string())
            .or_insert_with(|| AccountBrowserState::new(platform));
        st.platform = platform;
        st.driver = Some(driver);
    }

    pub fn set_account_running(&self, account_id: &str, running: bool) {
        let changed = {
            let mut g = self.lock();
            if let Some(st) = g.accounts.get_mut(account_id) {
                st.last_active_at = Instant::now();
            }
            if running {
                g.running_accounts.insert(account_id.to_string())
            } else {
                g.running_accounts.remove(account_id)
            }
        };
        if changed {
            self.apply_all_states();
        }
    }

    pub fn account_status_json(&self, account_id: &str) -> serde_json::Value {
        let g = self.lock();
        let is_preview =
            g.preview_account.as_deref() == Some(account_id) && g.preview_viewport.visible;
        let is_running = g.running_accounts.contains(account_id);
        let Some(st) = g.accounts.get(account_id) else {
            return json!({
                "accountId": account_id,
                "activeId": null,
                "activeUrl": "",
                "activeTitle": "",
                "loading": false,
                "visible": is_preview,
                "runningInBackground": is_running,
                "tabs": [],
            });
        };
        let tabs: Vec<&TabMeta> = st
            .tab_order
            .iter()
            .filter_map(|id| st.tabs.get(id))
            .collect();
        let active = st.active_tab.as_ref().and_then(|id| st.tabs.get(id));
        json!({
            "accountId": account_id,
            "platform": st.platform,
            "activeId": st.active_tab,
            "activeUrl": active.map(|t| t.url.as_str()).unwrap_or(""),
            "activeTitle": active.map(|t| t.title.as_str()).unwrap_or(""),
            "loading": active.map(|t| t.loading).unwrap_or(false),
            "loginState": st.login_state,
            "visible": is_preview,
            "runningInBackground": is_running && !is_preview,
            "tabs": tabs,
        })
    }

    pub fn emit_tabs(&self, account_id: &str) {
        events::emit_browser_tabs(&self.app, account_id, self.account_status_json(account_id));
    }

    fn main_logical_size(&self) -> Option<(f64, f64)> {
        self.app.get_window("main").and_then(|w| window_logical_size(&w))
    }

    pub fn set_preview_viewport(
        &self,
        account_id: Option<String>,
        bounds: ViewportBounds,
    ) -> (Option<String>, ViewportBounds) {
        let normalized = match self.main_logical_size() {
            Some((w, h)) => clamp_viewport(&bounds, w, h),
            None => ViewportBounds {
                visible: bounds.visible
                    && bounds.width >= MIN_VIEWPORT_DIM
                    && bounds.height >= MIN_VIEWPORT_DIM,
                x: bounds.x.max(0.0),
                y: bounds.y.max(0.0),
                width: bounds.width.max(0.0),
                height: bounds.height.max(0.0),
            },
        };
        let visible_preview = account_id
            .filter(|s| !s.trim().is_empty())
            .filter(|_| normalized.visible);

        let (fit_target, should_fit, watch_target) = {
            let mut g = self.lock();
            let prev_acct = g.preview_account.clone();
            let prev_vp = g.preview_viewport.clone();
            g.preview_account = visible_preview.clone();
            g.preview_viewport = normalized.clone();

            if let Some(ref acct) = visible_preview {
                if let Some(st) = g.accounts.get_mut(acct) {
                    st.last_active_at = Instant::now();
                }
            }
            let resized = (normalized.width - prev_vp.width).abs() >= 12.0
                || (normalized.height - prev_vp.height).abs() >= 24.0
                || (normalized.visible && !prev_vp.visible);
            let fit_target = visible_preview.as_ref().and_then(|acct| {
                g.accounts
                    .get(acct)
                    .and_then(|st| st.active_tab.clone())
                    .map(|tid| (acct.clone(), tid))
            });
            let watch_target = if prev_acct != visible_preview {
                g.preview_watch_seq = g.preview_watch_seq.wrapping_add(1);
                let seq = g.preview_watch_seq;
                visible_preview.as_ref().and_then(|acct| {
                    g.accounts
                        .get(acct)
                        .filter(|st| st.login_state != LoginState::Authenticated)
                        .map(|_| (acct.clone(), seq))
                })
            } else {
                None
            };
            (fit_target, prev_acct != visible_preview || resized, watch_target)
        };

        self.spotlight.set_preview(
            visible_preview.clone(),
            normalized.visible,
            normalized.to_spotlight_rect(),
        );
        self.apply_all_states();
        if should_fit {
            if let Some((acct, tid)) = fit_target {
                self.schedule_fit_tab(acct, tid, false, 120);
            }
        }
        if let Some((acct, seq)) = watch_target {
            self.spawn_preview_login_watcher(acct, seq);
        }
        (visible_preview, normalized)
    }

    pub fn on_window_resized(&self) {
        let (preview_acct, clamped) = {
            let mut g = self.lock();
            if let Some((w, h)) = self.main_logical_size() {
                g.preview_viewport = clamp_viewport(&g.preview_viewport, w, h);
                if !g.preview_viewport.visible {
                    g.preview_account = None;
                }
            }
            (g.preview_account.clone(), g.preview_viewport.clone())
        };
        self.spotlight.set_preview(
            preview_acct.clone(),
            clamped.visible,
            clamped.to_spotlight_rect(),
        );
        self.apply_all_states();
        if let Some(acct) = preview_acct {
            if let Some(tid) = self.active_tab_id(&acct) {
                self.schedule_fit_tab(acct, tid, false, 140);
            }
        }
    }

    pub fn active_tab_id(&self, account_id: &str) -> Option<String> {
        self.lock()
            .accounts
            .get(account_id)
            .and_then(|st| st.active_tab.clone())
    }

    /// Reconcile bounds, visibility, and HWND Z-order for every managed account WebView2.
    pub fn apply_all_states(&self) {
        let (plan, viewport) = {
            let g = self.lock();
            let mut out = Vec::new();
            for (acct_id, st) in &g.accounts {
                let is_preview = g.preview_account.as_deref() == Some(acct_id.as_str());
                let is_running = g.running_accounts.contains(acct_id);
                for tab_id in &st.tab_order {
                    let is_active = st.active_tab.as_deref() == Some(tab_id.as_str());
                    out.push((
                        tab_id.clone(),
                        compute_parking_state(
                            is_active,
                            is_preview,
                            g.preview_viewport.visible,
                            is_running,
                        ),
                    ));
                }
            }
            (out, g.preview_viewport.clone())
        };

        let app = self.app.clone();
        let _ = self.app.run_on_main_thread(move || {
            let clamped = match app.get_window("main").and_then(|w| window_logical_size(&w)) {
                Some((w, h)) => clamp_viewport(&viewport, w, h),
                None => viewport,
            };

            // First hide idle tabs and park background-running tabs strictly off-screen.
            let mut has_previewed = false;
            for (tab_id, mode) in &plan {
                if *mode == ParkingState::Previewed {
                    has_previewed = true;
                    continue;
                }
                let Some(wv) = app.get_webview(tab_id) else {
                    continue;
                };
                match compute_tab_window_layout(*mode, &clamped) {
                    TabWindowLayout::Hidden => {
                        let _ = wv.hide();
                    }
                    TabWindowLayout::Shown {
                        x,
                        y,
                        width,
                        height,
                        on_top,
                    } => {
                        let _ = wv.set_bounds(Rect {
                            position: Position::Logical(LogicalPosition { x, y }),
                            size: Size::Logical(LogicalSize { width, height }),
                        });
                        let _ = wv.show();
                        set_webview_z_order(&wv, on_top);
                    }
                }
            }
            // Keep `"ui"` cleanly above all background tabs before optionally raising the preview tab.
            if let Some(ui_wv) = app.get_webview("ui") {
                set_webview_z_order(&ui_wv, true);
            }
            if has_previewed {
                for (tab_id, mode) in &plan {
                    if *mode != ParkingState::Previewed {
                        continue;
                    }
                    let Some(wv) = app.get_webview(tab_id) else {
                        continue;
                    };
                    match compute_tab_window_layout(*mode, &clamped) {
                        TabWindowLayout::Hidden => {
                            let _ = wv.hide();
                        }
                        TabWindowLayout::Shown {
                            x,
                            y,
                            width,
                            height,
                            on_top,
                        } => {
                            let _ = wv.set_bounds(Rect {
                                position: Position::Logical(LogicalPosition { x, y }),
                                size: Size::Logical(LogicalSize { width, height }),
                            });
                            let _ = wv.show();
                            set_webview_z_order(&wv, on_top);
                        }
                    }
                }
            }
        });
    }

    pub async fn show_or_open(
        &self,
        account_id: &str,
        url: Option<String>,
        fallback_platform: Platform,
    ) -> Result<String, String> {
        let (platform, existing) = {
            let mut g = self.lock();
            let st = g
                .accounts
                .entry(account_id.to_string())
                .or_insert_with(|| AccountBrowserState::new(fallback_platform));
            st.last_active_at = Instant::now();
            (st.platform, st.active_tab.clone().filter(|id| st.tabs.contains_key(id)))
        };

        let target_url = url.unwrap_or_else(|| platform.login_url().to_string());
        match platform_for_url(&target_url) {
            Some(found) if found == platform => {}
            Some(_) => {
                return Err(format!(
                    "URL 不属于当前账号平台 ({}): {target_url}",
                    platform.display_name()
                ));
            }
            None => return Err(format!("URL 不在 6 大招聘平台白名单内: {target_url}")),
        }

        if let Some(id) = existing {
            let current_same = self
                .lock()
                .accounts
                .get(account_id)
                .and_then(|st| st.tabs.get(&id))
                .is_some_and(|t| t.url == target_url);
            if !current_same {
                if let Ok(parsed) = Url::parse(&target_url) {
                    let app = self.app.clone();
                    let nav_id = id.clone();
                    let _ = self.app.run_on_main_thread(move || {
                        if let Some(wv) = app.get_webview(&nav_id) {
                            let _ = wv.navigate(parsed);
                        }
                    });
                }
            }
            self.apply_all_states();
            self.emit_tabs(account_id);
            return Ok(id);
        }

        self.create_tab_inner(account_id, platform, target_url, true)
            .await
    }

    async fn create_tab_inner(
        &self,
        account_id: &str,
        platform: Platform,
        raw_url: String,
        register_in_driver: bool,
    ) -> Result<String, String> {
        if !allowed_url(&raw_url, Some(platform)) {
            return Err(format!("禁止访问非平台域名: {raw_url}"));
        }
        let parsed = Url::parse(&raw_url).map_err(|e| format!("无效的 URL: {e}"))?;
        let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
        let id = format!("{}{seq}", account_webview_prefix(account_id));

        let profile_dir = self.data_dir.join("accounts").join(account_id).join("profile");
        fs::create_dir_all(&profile_dir)
            .map_err(|e| format!("无法创建账号浏览器目录 {}: {e}", profile_dir.display()))?;

        let (viewport, is_preview) = {
            let mut g = self.lock();
            let preview_match = g.preview_account.as_deref() == Some(account_id);
            let vp = g.preview_viewport.clone();
            let st = g
                .accounts
                .entry(account_id.to_string())
                .or_insert_with(|| AccountBrowserState::new(platform));
            st.platform = platform;
            st.active_tab = Some(id.clone());
            st.tab_order.push(id.clone());
            st.last_active_at = Instant::now();
            st.tabs.insert(
                id.clone(),
                TabMeta {
                    id: id.clone(),
                    account_id: account_id.to_string(),
                    platform,
                    url: raw_url,
                    title: platform.display_name().to_string(),
                    loading: true,
                    can_go_back: false,
                    can_go_forward: false,
                },
            );
            (vp, preview_match)
        };

        let (tx, rx) = oneshot::channel::<Result<(), String>>();
        let this = self.clone();
        let acct = account_id.to_string();
        let tab_id = id.clone();
        self.app
            .run_on_main_thread(move || {
                let res = this.build_child_webview(
                    &acct,
                    &tab_id,
                    platform,
                    parsed,
                    profile_dir,
                    &viewport,
                    is_preview,
                );
                let _ = tx.send(res);
            })
            .map_err(|e| format!("派发主线程创建 WebView 失败: {e}"))?;

        match rx.await {
            Ok(Ok(())) => {
                #[cfg(windows)]
                if register_in_driver {
                    let drv = self
                        .lock()
                        .accounts
                        .get(account_id)
                        .and_then(|st| st.driver.clone());
                    if let Some(driver) = drv {
                        let _ = driver.register_tab(&id, platform, self.backend_for_tab(&id));
                    }
                }
                #[cfg(not(windows))]
                let _ = register_in_driver;
                self.apply_all_states();
                self.emit_tabs(account_id);
                Ok(id)
            }
            Ok(Err(err)) => {
                self.remove_tab_record(account_id, &id);
                self.emit_tabs(account_id);
                Err(err)
            }
            Err(_) => {
                self.remove_tab_record(account_id, &id);
                self.emit_tabs(account_id);
                Err("创建内嵌浏览器标签页被中断".into())
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_child_webview(
        &self,
        account_id: &str,
        tab_id: &str,
        platform: Platform,
        url: Url,
        profile_dir: PathBuf,
        viewport: &ViewportBounds,
        is_preview: bool,
    ) -> Result<(), String> {
        let main_win = self
            .app
            .get_window("main")
            .ok_or_else(|| "主窗口不存在".to_string())?;

        let (host_popup, host_title, host_load) = (self.clone(), self.clone(), self.clone());
        let (acct_popup, acct_title, acct_load) = (
            account_id.to_string(),
            account_id.to_string(),
            account_id.to_string(),
        );
        let (tid_title, tid_load) = (tab_id.to_string(), tab_id.to_string());

        let mut builder = WebviewBuilder::new(tab_id, WebviewUrl::External(url))
            .data_directory(profile_dir)
            .additional_browser_args(UNTHROTTLE_BROWSER_ARGS)
            .on_navigation(move |target| {
                let raw = target.as_str();
                raw == "about:blank" || allowed_url(raw, Some(platform))
            })
            .on_new_window(move |target, _features| {
                let raw = target.as_str().to_string();
                if allowed_url(&raw, Some(platform)) {
                    let (host, acct) = (host_popup.clone(), acct_popup.clone());
                    tauri::async_runtime::spawn(async move {
                        let _ = host.create_tab_inner(&acct, platform, raw, true).await;
                    });
                }
                NewWindowResponse::Deny
            })
            .on_document_title_changed(move |_wv, title| {
                host_title.update_tab_meta(&acct_title, &tid_title, |t| t.title = title);
                host_title.schedule_login_probe(
                    acct_title.clone(),
                    tid_title.clone(),
                    LoginProbeSource::PageProbe,
                );
            })
            .on_page_load(move |wv, payload| {
                let loading = payload.event() == PageLoadEvent::Started;
                let url_str = payload.url().to_string();
                host_load.update_tab_meta(&acct_load, &tid_load, |t| {
                    t.loading = loading;
                    if !url_str.is_empty() && url_str != "about:blank" {
                        t.url = url_str;
                    }
                });
                if !loading {
                    host_load.refresh_history_flags(&acct_load, &tid_load, &wv);
                    host_load.schedule_fit_tab(acct_load.clone(), tid_load.clone(), true, 180);
                    host_load.schedule_login_probe(
                        acct_load.clone(),
                        tid_load.clone(),
                        LoginProbeSource::PageProbe,
                    );
                }
            });

        if platform.is_chrome_platform() {
            builder = builder.initialization_script(CHROME_ENVIRONMENT_JS);
        }

        let show_on_spawn = is_preview && viewport.visible;
        let (pos, size) = if show_on_spawn {
            (
                LogicalPosition::new(viewport.x, viewport.y),
                LogicalSize::new(
                    viewport.width.max(MIN_VIEWPORT_DIM),
                    viewport.height.max(MIN_VIEWPORT_DIM),
                ),
            )
        } else {
            (
                LogicalPosition::new(BG_PARK_X, BG_PARK_Y),
                LogicalSize::new(BG_LOGICAL_WIDTH, BG_LOGICAL_HEIGHT),
            )
        };
        let webview = main_win.add_child(builder, pos, size).map_err(|e| {
            tracing::error!(error = %e, account_id, tab_id, %platform, "add_child WebView2 failed");
            format!("挂载内嵌 WebView2 失败: {e}")
        })?;

        enable_clipsiblings(&webview);
        if !show_on_spawn {
            set_webview_z_order(&webview, false);
        }
        self.install_shortcut_hook(&webview);
        Ok(())
    }

    fn update_tab_meta(&self, account_id: &str, tab_id: &str, f: impl FnOnce(&mut TabMeta)) {
        {
            let mut g = self.lock();
            let Some(meta) = g
                .accounts
                .get_mut(account_id)
                .and_then(|st| st.tabs.get_mut(tab_id))
            else {
                return;
            };
            f(meta);
        }
        self.emit_tabs(account_id);
    }

    fn refresh_history_flags(&self, account_id: &str, tab_id: &str, webview: &Webview) {
        #[cfg(windows)]
        {
            let (this, acct, tid) = (self.clone(), account_id.to_string(), tab_id.to_string());
            let _ = webview.with_webview(move |pw| unsafe {
                if let Ok(core) = pw.controller().CoreWebView2() {
                    let (mut back, mut fwd) = (windows::core::BOOL(0), windows::core::BOOL(0));
                    let _ = core.CanGoBack(&mut back);
                    let _ = core.CanGoForward(&mut fwd);
                    this.update_tab_meta(&acct, &tid, |t| {
                        t.can_go_back = back.as_bool();
                        t.can_go_forward = fwd.as_bool();
                    });
                }
            });
        }
        #[cfg(not(windows))]
        let _ = (account_id, tab_id, webview);
    }

    fn install_shortcut_hook(&self, webview: &Webview) {
        #[cfg(windows)]
        {
            let app = self.app.clone();
            let _ = webview.with_webview(move |pw| {
                use webview2_com::AcceleratorKeyPressedEventHandler;
                use webview2_com::Microsoft::Web::WebView2::Win32::{
                    COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN,
                    COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN,
                };
                use windows::Win32::UI::Input::KeyboardAndMouse::{
                    GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT,
                };

                let mut token = 0i64;
                let handler =
                    AcceleratorKeyPressedEventHandler::create(Box::new(move |_ctrl, args| {
                        let Some(args) = args else { return Ok(()); };
                        unsafe {
                            let mut kind = std::mem::zeroed();
                            let mut vk = 0u32;
                            if args.KeyEventKind(&mut kind).is_err()
                                || (kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                                    && kind != COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN)
                                || args.VirtualKey(&mut vk).is_err()
                                || vk != 0x4B
                            {
                                return Ok(());
                            }
                            if GetKeyState(VK_CONTROL.0 as i32) >= 0
                                || GetKeyState(VK_MENU.0 as i32) < 0
                                || GetKeyState(VK_SHIFT.0 as i32) < 0
                            {
                                return Ok(());
                            }
                            let _ = args.SetHandled(true);
                            let mut status = std::mem::zeroed();
                            if args.PhysicalKeyStatus(&mut status).is_ok()
                                && status.WasKeyDown.as_bool()
                            {
                                return Ok(());
                            }
                            events::emit_shortcut(&app, "palette");
                            if let Some(ui) = app.get_webview("ui") {
                                let _ = ui.set_focus();
                            }
                        }
                        Ok(())
                    }));
                let _ = unsafe { pw.controller().add_AcceleratorKeyPressed(&handler, &mut token) };
            });
        }
        #[cfg(not(windows))]
        let _ = webview;
    }

    fn apply_tab_zoom(&self, tab_id: &str, zoom: f64) {
        let z = zoom.clamp(0.6, 1.0);
        let app = self.app.clone();
        let tid = tab_id.to_string();
        let _ = self.app.run_on_main_thread(move || {
            let Some(wv) = app.get_webview(&tid) else {
                return;
            };
            #[cfg(windows)]
            let _ = wv.with_webview(move |pw| unsafe {
                let _ = pw.controller().SetZoomFactor(z);
            });
            #[cfg(not(windows))]
            let _ = wv.set_zoom(z);
        });
    }

    pub fn schedule_fit_tab(&self, account_id: String, tab_id: String, reset: bool, delay_ms: u64) {
        #[cfg(windows)]
        {
            let seq = {
                let mut g = self.lock();
                let Some(st) = g.accounts.get_mut(&account_id) else {
                    return;
                };
                if !st.tabs.contains_key(&tab_id) {
                    return;
                }
                if reset {
                    st.fit_states.entry(tab_id.clone()).or_default().reset();
                }
                let next = st.fit_seqs.get(&tab_id).copied().unwrap_or(0).wrapping_add(1);
                st.fit_seqs.insert(tab_id.clone(), next);
                next
            };
            let this = self.clone();
            tauri::async_runtime::spawn(async move {
                if delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                this.run_fit_tab(account_id, tab_id, seq).await;
            });
        }
        #[cfg(not(windows))]
        let _ = (account_id, tab_id, reset, delay_ms);
    }

    #[cfg(windows)]
    async fn run_fit_tab(&self, account_id: String, tab_id: String, seq: u64) {
        let backend = self.backend_for_tab(&tab_id);
        for _ in 0..4 {
            let (platform, vp, next_zoom) = {
                let mut g = self.lock();
                let is_preview = g.preview_account.as_deref() == Some(account_id.as_str())
                    && g.preview_viewport.visible;
                let vp = g.preview_viewport.clone();
                let Some(st) = g.accounts.get_mut(&account_id) else {
                    return;
                };
                let current = is_preview
                    && vp.width >= MIN_VIEWPORT_DIM
                    && vp.height >= MIN_VIEWPORT_DIM
                    && st.fit_seqs.get(&tab_id).copied() == Some(seq)
                    && st.tabs.contains_key(&tab_id)
                    && st.active_tab.as_deref() == Some(tab_id.as_str());
                if !current {
                    return;
                }
                let next_zoom = st.next_fit_zoom(&tab_id, vp.width, vp.height);
                (st.platform, vp, next_zoom)
            };

            if let Some(zoom) = next_zoom {
                self.apply_tab_zoom(&tab_id, zoom);
                tokio::time::sleep(Duration::from_millis(60)).await;
            }
            let Ok(resp) = backend
                .call_cdp(
                    "Runtime.evaluate",
                    json!({
                        "expression": fit_measure_js(platform.as_str()),
                        "returnByValue": true,
                        "awaitPromise": true,
                    }),
                )
                .await
            else {
                return;
            };
            let Some(m) = resp
                .pointer("/result/value")
                .cloned()
                .and_then(|v| serde_json::from_value::<FitMeasurement>(v).ok())
            else {
                return;
            };
            let (changed, final_zoom) = {
                let mut g = self.lock();
                let Some(st) = g.accounts.get_mut(&account_id) else {
                    return;
                };
                if st.fit_seqs.get(&tab_id).copied() != Some(seq) {
                    return;
                }
                let changed = st
                    .fit_states
                    .entry(tab_id.clone())
                    .or_default()
                    .apply_measurement(m);
                let final_zoom = (!changed)
                    .then(|| st.next_fit_zoom(&tab_id, vp.width, vp.height))
                    .flatten();
                (changed, final_zoom)
            };
            if !changed {
                if let Some(z) = final_zoom {
                    self.apply_tab_zoom(&tab_id, z);
                }
                return;
            }
        }
    }

    pub fn activate_tab(&self, account_id: &str, id: &str) -> Result<serde_json::Value, String> {
        {
            let mut g = self.lock();
            let st = g
                .accounts
                .get_mut(account_id)
                .ok_or_else(|| "未找到指定账号".to_string())?;
            if !st.tabs.contains_key(id) {
                return Err("未找到指定浏览器标签页".into());
            }
            st.active_tab = Some(id.to_string());
            st.last_active_at = Instant::now();
        }
        self.apply_all_states();
        self.emit_tabs(account_id);
        self.schedule_fit_tab(account_id.to_string(), id.to_string(), false, 120);
        Ok(self.account_status_json(account_id))
    }

    pub fn close_tab(&self, account_id: &str, id: &str) -> Result<serde_json::Value, String> {
        #[cfg(windows)]
        if let Some(driver) = self
            .lock()
            .accounts
            .get(account_id)
            .and_then(|st| st.driver.clone())
        {
            driver.unregister_tab(id);
        }
        self.remove_tab_record(account_id, id);
        let app = self.app.clone();
        let tab_id = id.to_string();
        let _ = self.app.run_on_main_thread(move || {
            if let Some(wv) = app.get_webview(&tab_id) {
                let _ = wv.close();
            }
        });
        self.apply_all_states();
        self.emit_tabs(account_id);
        Ok(self.account_status_json(account_id))
    }

    fn remove_tab_record(&self, account_id: &str, id: &str) {
        let mut g = self.lock();
        let Some(st) = g.accounts.get_mut(account_id) else {
            return;
        };
        st.tabs.remove(id);
        st.tab_order.retain(|t| t != id);
        st.fit_states.remove(id);
        st.fit_zooms.remove(id);
        st.fit_seqs.remove(id);
        if st.active_tab.as_deref() == Some(id) {
            st.active_tab = st.tab_order.last().cloned();
        }
    }

    pub async fn navigate(
        &self,
        account_id: &str,
        action: &str,
        url: Option<String>,
        fallback_platform: Platform,
    ) -> Result<serde_json::Value, String> {
        let (active_tab, platform) = {
            let mut g = self.lock();
            let st = g
                .accounts
                .entry(account_id.to_string())
                .or_insert_with(|| AccountBrowserState::new(fallback_platform));
            st.last_active_at = Instant::now();
            (st.active_tab.clone().filter(|id| st.tabs.contains_key(id)), st.platform)
        };

        let (tab_id, explicit_url) = match resolve_navigation_target(
            active_tab.as_deref(),
            platform,
            action,
            url.as_deref(),
        )? {
            NavTarget::OpenNew(target_url) => {
                self.create_tab_inner(account_id, platform, target_url, true)
                    .await?;
                return Ok(self.account_status_json(account_id));
            }
            NavTarget::Existing { tab_id, explicit_url } => (tab_id, explicit_url),
        };

        let app = self.app.clone();
        let tid = tab_id.clone();
        let act = action.to_string();
        let (tx, rx) = oneshot::channel::<Result<(), String>>();
        let _ = self.app.run_on_main_thread(move || {
            let Some(wv) = app.get_webview(&tid) else {
                let _ = tx.send(Err("标签页已关闭".into()));
                return;
            };
            let res: Result<(), String> = match act.as_str() {
                "reload" => wv.reload().map_err(|e| e.to_string()),
                "back" | "forward" | "stop" => invoke_nav_control(&wv, act.as_str()),
                "login" | "jobs" | "goto" => explicit_url
                    .ok_or_else(|| "缺少目标 URL".to_string())
                    .and_then(|u| Url::parse(&u).map_err(|e| e.to_string()))
                    .and_then(|parsed| wv.navigate(parsed).map_err(|e| e.to_string())),
                other => Err(format!("未知导航操作: {other}")),
            };
            let _ = tx.send(res);
        });
        rx.await.map_err(|_| "导航操作被中断".to_string())??;
        self.apply_all_states();
        self.emit_tabs(account_id);
        Ok(self.account_status_json(account_id))
    }

    /// Close all child WebView2 tabs for one account while preserving its on-disk profile.
    pub fn unload_account_webviews(&self, account_id: &str) {
        let ids = {
            let mut g = self.lock();
            let Some(st) = g.accounts.get_mut(account_id) else {
                return;
            };
            st.tabs.clear();
            st.fit_states.clear();
            st.fit_zooms.clear();
            st.fit_seqs.clear();
            st.active_tab = None;
            let ids = std::mem::take(&mut st.tab_order);
            #[cfg(windows)]
            if let Some(driver) = st.driver.clone() {
                for id in &ids {
                    driver.unregister_tab(id);
                }
            }
            ids
        };
        if ids.is_empty() {
            return;
        }
        let app = self.app.clone();
        let _ = self.app.run_on_main_thread(move || {
            for id in ids {
                if let Some(wv) = app.get_webview(&id) {
                    let _ = wv.close();
                }
            }
        });
        self.emit_tabs(account_id);
    }

    pub fn destroy_account(&self, account_id: &str) {
        self.unload_account_webviews(account_id);
        let cleared_preview = {
            let mut g = self.lock();
            g.running_accounts.remove(account_id);
            g.accounts.remove(account_id);
            if g.preview_account.as_deref() == Some(account_id) {
                g.preview_account = None;
                true
            } else {
                false
            }
        };
        if cleared_preview {
            self.spotlight
                .set_preview(None, false, ViewportBounds::default().to_spotlight_rect());
        }
    }

    pub fn destroy_all(&self) {
        let acct_ids: Vec<String> = self.lock().accounts.keys().cloned().collect();
        for id in acct_ids {
            self.destroy_account(&id);
        }
    }

    /// Background reaper closing WebView2 processes for idle, unpreviewed accounts.
    pub fn spawn_idle_reaper<F>(&self, get_idle_minutes: F)
    where
        F: Fn() -> u64 + Send + Sync + 'static,
    {
        let this = self.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let idle_mins = get_idle_minutes();
                if idle_mins == 0 {
                    continue;
                }
                let threshold = Duration::from_secs(idle_mins.saturating_mul(60));
                let to_unload: Vec<String> = {
                    let g = this.lock();
                    g.accounts
                        .iter()
                        .filter(|(id, st)| {
                            !st.tab_order.is_empty()
                                && g.preview_account.as_deref() != Some(id.as_str())
                                && !g.running_accounts.contains(*id)
                                && st.last_active_at.elapsed() >= threshold
                        })
                        .map(|(id, _)| id.clone())
                        .collect()
                };
                for id in to_unload {
                    tracing::info!(account_id = %id, idle_mins, "unloading idle account WebView2");
                    this.unload_account_webviews(&id);
                }
            }
        });
    }

    #[cfg(windows)]
    pub fn with_core_webview2<F>(&self, tab_id: &str, f: F) -> Result<(), String>
    where
        F: FnOnce(webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2) + Send + 'static,
    {
        let app = self.app.clone();
        let tid = tab_id.to_string();
        self.app
            .run_on_main_thread(move || {
                if let Some(wv) = app.get_webview(&tid) {
                    let _ = wv.with_webview(move |pw| unsafe {
                        if let Ok(core) = pw.controller().CoreWebView2() {
                            f(core);
                        }
                    });
                }
            })
            .map_err(|e| format!("派发 WebView2 COM 调用失败: {e}"))
    }

    #[cfg(windows)]
    pub fn backend_for_tab(
        &self,
        tab_id: &str,
    ) -> Arc<dyn kura_browser::webview2_cdp::WebView2Backend> {
        let (host, tid) = (self.clone(), tab_id.to_string());
        Arc::new(
            kura_browser::webview2_cdp::native::NativeWebView2Backend::with_dispatcher(move |f| {
                host.with_core_webview2(&tid, f)
                    .map_err(kura_types::KuraError::Browser)
            }),
        )
    }

    /// Hydrate an isolated account WebView2 profile via native `ICoreWebView2CookieManager`
    /// and optional `ICoreWebView2Settings2::SetUserAgent`, then navigate to `platform.jobs_url()`.
    pub async fn hydrate_account_session(
        &self,
        account_id: &str,
        platform: Platform,
        cookies: Vec<ValidatedCookie>,
        user_agent: Option<String>,
    ) -> Result<HydrationResult, String> {
        self.register_account(account_id, platform);
        let tab_id = match self.active_tab_id(account_id) {
            Some(id) => id,
            None => {
                self.create_tab_inner(account_id, platform, platform.jobs_url().to_string(), false)
                    .await?
            }
        };

        #[cfg(windows)]
        {
            let target_url = platform.jobs_url().to_string();
            let (tx, rx) = oneshot::channel::<Result<(usize, bool), String>>();
            self.with_core_webview2(&tab_id, move |core| {
                use webview2_com::Microsoft::Web::WebView2::Win32::{
                    ICoreWebView2Settings2, ICoreWebView2_2,
                    COREWEBVIEW2_COOKIE_SAME_SITE_KIND_LAX,
                    COREWEBVIEW2_COOKIE_SAME_SITE_KIND_NONE,
                    COREWEBVIEW2_COOKIE_SAME_SITE_KIND_STRICT,
                };
                use windows::core::{Interface, HSTRING};

                let res: Result<(usize, bool), String> = (|| unsafe {
                    let core2: ICoreWebView2_2 = core
                        .cast()
                        .map_err(|e| format!("不支持 ICoreWebView2_2 CookieManager: {e}"))?;
                    let manager = core2
                        .CookieManager()
                        .map_err(|e| format!("获取 CookieManager 失败: {e}"))?;

                    let mut injected = 0usize;
                    for c in &cookies {
                        let Ok(wv_cookie) = manager.CreateCookie(
                            &HSTRING::from(&c.name),
                            &HSTRING::from(&c.value),
                            &HSTRING::from(&c.domain),
                            &HSTRING::from(&c.path),
                        ) else {
                            continue;
                        };
                        let _ = wv_cookie.SetIsHttpOnly(c.http_only);
                        let _ = wv_cookie.SetIsSecure(c.secure);
                        let _ = wv_cookie.SetSameSite(match c.same_site {
                            CookieSameSite::None => COREWEBVIEW2_COOKIE_SAME_SITE_KIND_NONE,
                            CookieSameSite::Lax => COREWEBVIEW2_COOKIE_SAME_SITE_KIND_LAX,
                            CookieSameSite::Strict => COREWEBVIEW2_COOKIE_SAME_SITE_KIND_STRICT,
                        });
                        if let Some(exp) = c.expires {
                            let _ = wv_cookie.SetExpires(exp);
                        }
                        if manager.AddOrUpdateCookie(&wv_cookie).is_ok() {
                            injected += 1;
                        }
                    }

                    let ua_applied = user_agent
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .and_then(|ua| {
                            let s2: ICoreWebView2Settings2 = core.Settings().ok()?.cast().ok()?;
                            Some(s2.SetUserAgent(&HSTRING::from(ua)).is_ok())
                        })
                        .unwrap_or(false);

                    let _ = core.Navigate(&HSTRING::from(target_url));
                    Ok((injected, ua_applied))
                })();
                let _ = tx.send(res);
            })?;

            let (injected_count, user_agent_applied) = rx
                .await
                .map_err(|_| "注入 WebView2 登录态被中断".to_string())??;
            if injected_count > 0 {
                self.apply_observed_login_state(
                    account_id,
                    LoginState::Unknown,
                    LoginProbeSource::SessionHydrated,
                );
            }
            self.apply_all_states();
            self.emit_tabs(account_id);
            self.schedule_login_probe(
                account_id.to_string(),
                tab_id,
                LoginProbeSource::SessionHydrated,
            );
            Ok(HydrationResult {
                injected_count,
                user_agent_applied,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = (tab_id, cookies, user_agent);
            Err("当前系统暂不支持 WebView2 CookieManager 注入。".into())
        }
    }

    #[cfg(windows)]
    async fn probe_tab_login_state(&self, tab_id: &str, platform: Platform) -> LoginState {
        let Some(expr) = login_state_js(platform.as_str(), None) else {
            return LoginState::Unknown;
        };
        let backend = self.backend_for_tab(tab_id);
        let resp = tokio::time::timeout(
            Duration::from_millis(2500),
            backend.call_cdp(
                "Runtime.evaluate",
                json!({ "expression": expr, "returnByValue": true }),
            ),
        )
        .await;
        match resp {
            Ok(Ok(val)) => val
                .pointer("/result/value")
                .and_then(|v| v.as_str())
                .map(LoginState::from_probe_str)
                .unwrap_or(LoginState::Unknown),
            _ => LoginState::Unknown,
        }
    }

    #[cfg(not(windows))]
    async fn probe_tab_login_state(&self, _tab_id: &str, _platform: Platform) -> LoginState {
        LoginState::Unknown
    }

    /// Schedule a debounced multi-attempt DOM login probe (250ms -> 1000ms -> 2500ms) for SPA hydration.
    pub fn schedule_login_probe(
        &self,
        account_id: String,
        tab_id: String,
        source: LoginProbeSource,
    ) {
        let (seq, platform) = {
            let mut g = self.lock();
            let Some(st) = g.accounts.get_mut(&account_id) else {
                return;
            };
            if !st.tabs.contains_key(&tab_id) {
                return;
            }
            st.login_probe_seq = st.login_probe_seq.wrapping_add(1);
            (st.login_probe_seq, st.platform)
        };
        let this = self.clone();
        tauri::async_runtime::spawn(async move {
            let mut last = LoginState::Unknown;
            for delay_ms in [250u64, 850, 1500] {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                let still_current = this
                    .lock()
                    .accounts
                    .get(&account_id)
                    .is_some_and(|st| st.login_probe_seq == seq && st.tabs.contains_key(&tab_id));
                if !still_current {
                    return;
                }
                let observed = this.probe_tab_login_state(&tab_id, platform).await;
                // Account headers often render a temporary login link while
                // loading. A challenge or a confirmed profile takes priority.
                if !this
                    .lock()
                    .accounts
                    .get(&account_id)
                    .is_some_and(|st| st.login_probe_seq == seq && st.tabs.contains_key(&tab_id))
                {
                    return;
                }
                if observed == LoginState::SignedOut && (last != observed || delay_ms < 1500) {
                    last = observed;
                    continue;
                }
                last = observed;
                if observed != LoginState::Unknown {
                    this.apply_observed_login_state(&account_id, observed, source);
                    // The callback shell may load before the refusal notice.
                    if platform != Platform::Job58 || observed != LoginState::Verification {
                        return;
                    }
                }
            }
        });
    }

    /// Lightweight QR-scan watcher active ONLY while preview is open on a non-authenticated account.
    /// Exits immediately once `Authenticated` or preview closes (0% CPU when idle/logged-in).
    fn spawn_preview_login_watcher(&self, account_id: String, watch_seq: u64) {
        let this = self.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(1600)).await;
                let probe_target = {
                    let g = this.lock();
                    if g.preview_watch_seq != watch_seq
                        || g.preview_account.as_deref() != Some(account_id.as_str())
                        || !g.preview_viewport.visible
                    {
                        return;
                    }
                    let Some(st) = g.accounts.get(&account_id) else {
                        return;
                    };
                    if matches!(
                        st.login_state,
                        LoginState::Authenticated | LoginState::Restricted
                    ) {
                        return;
                    }
                    st.active_tab.clone().map(|tid| (tid, st.platform))
                };
                if let Some((tab_id, platform)) = probe_target {
                    let observed = this.probe_tab_login_state(&tab_id, platform).await;
                    if observed != LoginState::Unknown {
                        let (next, _) = this.apply_observed_login_state(
                            &account_id,
                            observed,
                            LoginProbeSource::PageProbe,
                        );
                        if next == LoginState::Authenticated {
                            return;
                        }
                    }
                }
            }
        });
    }

    /// Explicitly verify an account's live login state. Uses the existing tab read-only when open;
    /// otherwise spins up a hidden WebView2 on `jobs_url`, probes, persists, and frees the temp tab.
    pub async fn check_account_login_state(
        &self,
        account_id: &str,
        platform: Platform,
        source: LoginProbeSource,
    ) -> Result<(LoginState, bool), String> {
        self.register_account(account_id, platform);
        let existing_tab = self.active_tab_id(account_id);
        let (tab_id, created_temp) = match existing_tab {
            Some(tid) => (tid, false),
            None => (
                self.create_tab_inner(account_id, platform, platform.jobs_url().to_string(), false)
                    .await?,
                true,
            ),
        };

        let mut observed = LoginState::Unknown;
        let max_attempts = if created_temp { 20 } else { 6 };
        let mut negatives = 0;
        for attempt in 0..max_attempts {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(450)).await;
            }
            let loading = self
                .lock()
                .accounts
                .get(account_id)
                .and_then(|st| st.tabs.get(&tab_id))
                .is_some_and(|t| t.loading);
            if created_temp && loading && attempt < 6 {
                continue;
            }
            observed = self.probe_tab_login_state(&tab_id, platform).await;
            if observed == LoginState::SignedOut {
                negatives += 1;
                if negatives < 3 || (created_temp && attempt < 5) {
                    observed = LoginState::Unknown;
                    continue;
                }
            } else {
                negatives = 0;
            }
            if observed != LoginState::Unknown {
                break;
            }
        }

        let result = self.apply_observed_login_state(account_id, observed, source);

        if created_temp {
            let should_unload = {
                let g = self.lock();
                g.preview_account.as_deref() != Some(account_id)
                    && !g.running_accounts.contains(account_id)
            };
            if should_unload {
                self.unload_account_webviews(account_id);
            }
        }

        Ok(result)
    }
}

fn invoke_nav_control(wv: &Webview, action: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        let act = action.to_string();
        let _ = wv.with_webview(move |pw| unsafe {
            if let Ok(core) = pw.controller().CoreWebView2() {
                let _ = match act.as_str() {
                    "back" => core.GoBack(),
                    "forward" => core.GoForward(),
                    _ => core.Stop(),
                };
            }
        });
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let js = match action {
            "back" => "history.back()",
            "forward" => "history.forward()",
            _ => "window.stop()",
        };
        wv.eval(js).map_err(|e| e.to_string())
    }
}

#[cfg(windows)]
fn with_parent_hwnd(
    webview: &Webview,
    f: impl FnOnce(windows::Win32::Foundation::HWND) + Send + 'static,
) {
    let _ = webview.with_webview(move |pw| unsafe {
        let mut hwnd = windows::Win32::Foundation::HWND::default();
        if pw.controller().ParentWindow(&mut hwnd).is_ok() && !hwnd.0.is_null() {
            f(hwnd);
        }
    });
}

/// Enable `WS_CLIPSIBLINGS` on a child WebView2 wrapper HWND so background-running
/// views never paint over `"ui"` during repaint/scroll.
pub fn enable_clipsiblings(webview: &Webview) {
    #[cfg(windows)]
    with_parent_hwnd(webview, |hwnd| unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowLongPtrW, SetWindowLongPtrW, GWL_STYLE, WS_CLIPSIBLINGS,
        };
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let next = style | (WS_CLIPSIBLINGS.0 as isize);
        if next != style {
            SetWindowLongPtrW(hwnd, GWL_STYLE, next);
        }
    });
    #[cfg(not(windows))]
    let _ = webview;
}

fn set_webview_z_order(webview: &Webview, top: bool) {
    #[cfg(windows)]
    with_parent_hwnd(webview, move |hwnd| unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            SetWindowPos, HWND_BOTTOM, HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER,
            SWP_NOSIZE,
        };
        let _ = SetWindowPos(
            hwnd,
            Some(if top { HWND_TOP } else { HWND_BOTTOM }),
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOOWNERZORDER | SWP_NOSIZE,
        );
    });
    #[cfg(not(windows))]
    let _ = (webview, top);
}

/// Account-scoped wrapper implementing `kura_browser::webview2_cdp::WebView2Host`.
#[derive(Clone)]
pub struct AccountWebViewHost {
    pub parent: WebViewHost,
    pub account_id: String,
}

#[cfg(windows)]
#[async_trait::async_trait]
impl kura_browser::webview2_cdp::WebView2Host for AccountWebViewHost {
    fn report_authenticated(&self, tab_id: &str) {
        {
            let mut state = self.parent.lock();
            let Some(account) = state.accounts.get_mut(&self.account_id) else {
                return;
            };
            if !account.tabs.contains_key(tab_id)
                || matches!(
                    account.login_state,
                    LoginState::Verification | LoginState::Restricted
                )
            {
                return;
            }
            // Discard stale page-load observations, including in-flight CDP reads.
            account.login_probe_seq = account.login_probe_seq.wrapping_add(1);
        }
        self.parent.apply_observed_login_state(
            &self.account_id,
            LoginState::Authenticated,
            LoginProbeSource::TaskAdapter,
        );
    }

    async fn open_tab(
        &self,
        platform: Platform,
    ) -> Result<(String, Arc<dyn kura_browser::webview2_cdp::WebView2Backend>), kura_types::KuraError>
    {
        let tab_id = self
            .parent
            .create_tab_inner(&self.account_id, platform, platform.jobs_url().to_string(), false)
            .await
            .map_err(kura_types::KuraError::Browser)?;
        // Native WebView2 creation precedes the first navigation. Let the site
        // settle before adapters decide whether a saved login has expired.
        for _ in 0..32 {
            let loading = self.parent.lock().accounts.get(&self.account_id)
                .and_then(|s| s.tabs.get(&tab_id)).is_some_and(|tab| tab.loading);
            if !loading {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Ok((tab_id.clone(), self.parent.backend_for_tab(&tab_id)))
    }

    async fn activate_tab(&self, tab_id: &str) -> Result<(), kura_types::KuraError> {
        self.parent
            .activate_tab(&self.account_id, tab_id)
            .map(|_| ())
            .map_err(kura_types::KuraError::Browser)
    }

    async fn set_viewport(&self, _rect: kura_types::Rect) -> Result<(), kura_types::KuraError> {
        // Preview drawer geometry is strictly owned by UI `account_preview_viewport` IPC;
        // background delivery adapters must never mutate or re-show the on-screen preview rect.
        self.parent.apply_all_states();
        Ok(())
    }

    async fn close_tab(&self, tab_id: &str) -> Result<(), kura_types::KuraError> {
        self.parent
            .close_tab(&self.account_id, tab_id)
            .map(|_| ())
            .map_err(kura_types::KuraError::Browser)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        clamp_viewport, compute_parking_state, compute_tab_window_layout, is_valid_job_url,
        resolve_navigation_target, NavTarget, ParkingState, TabWindowLayout, ViewportBounds,
        BG_LOGICAL_HEIGHT, BG_LOGICAL_WIDTH,
    };
    use kura_types::{account_webview_prefix, Platform};

    #[test]
    fn validates_all_six_platform_job_urls_and_rejects_others() {
        for ok in [
            "https://www.zhipin.com/job_detail/abc_123~x-y.html",
            "https://www.zhaopin.com/jobdetail/CC123456_789.htm",
            "https://www.liepin.com/job/19654321.shtml",
            "https://www.liepin.com/a/123456.shtml",
            "https://jobs.51job.com/shanghai-pdxq/123456789.html",
            "https://bj.58.com/tech/1234567890x.shtml",
            "https://www.yupao.com/zhaogong/12345678/abc123XYZ.html",
            "https://www.yupao.com/zhaogong/12345678.html",
        ] {
            assert!(is_valid_job_url(ok), "expected valid: {ok}");
        }
        for bad in [
            "http://www.zhipin.com/job_detail/abc.html",
            "https://evil.example.com/job_detail/abc.html",
            "https://www.zhipin.com/web/geek/jobs",
            "javascript:alert(1)",
        ] {
            assert!(!is_valid_job_url(bad), "expected invalid: {bad}");
        }
    }

    #[test]
    fn clamps_viewport_inside_window_and_hides_tiny_slots() {
        let clamped = clamp_viewport(
            &ViewportBounds {
                visible: true,
                x: -20.0,
                y: 120.0,
                width: 980.0,
                height: 800.0,
            },
            900.0,
            640.0,
        );
        assert!(clamped.visible);
        assert_eq!((clamped.x, clamped.y, clamped.width, clamped.height), (0.0, 120.0, 900.0, 520.0));

        let tiny = clamp_viewport(
            &ViewportBounds {
                visible: true,
                x: 870.0,
                y: 100.0,
                width: 200.0,
                height: 400.0,
            },
            900.0,
            640.0,
        );
        assert!(!tiny.visible);
        assert_eq!(tiny.width, 30.0);
    }

    #[test]
    fn auto_creates_tab_when_navigating_without_active_tab() {
        assert_eq!(
            resolve_navigation_target(None, Platform::Boss, "login", None).unwrap(),
            NavTarget::OpenNew(Platform::Boss.login_url().to_string())
        );
        assert_eq!(
            resolve_navigation_target(None, Platform::Boss, "jobs", None).unwrap(),
            NavTarget::OpenNew(Platform::Boss.jobs_url().to_string())
        );
        assert_eq!(
            resolve_navigation_target(None, Platform::Boss, "reload", None).unwrap(),
            NavTarget::OpenNew(Platform::Boss.jobs_url().to_string())
        );
        assert!(resolve_navigation_target(None, Platform::Boss, "goto", Some("https://evil.example.com/")).is_err());
        assert!(resolve_navigation_target(None, Platform::Boss, "back", None).is_err());
        assert_eq!(
            resolve_navigation_target(Some("acct-boss-tab-1"), Platform::Boss, "login", None).unwrap(),
            NavTarget::Existing {
                tab_id: "acct-boss-tab-1".to_string(),
                explicit_url: Some(Platform::Boss.login_url().to_string()),
            }
        );
    }

    #[test]
    fn parking_state_machine_matches_three_state_policy() {
        assert_eq!(compute_parking_state(true, true, true, false), ParkingState::Previewed);
        assert_eq!(compute_parking_state(true, true, true, true), ParkingState::Previewed);
        assert_eq!(compute_parking_state(true, false, true, true), ParkingState::RunningBackground);
        assert_eq!(compute_parking_state(true, true, false, true), ParkingState::RunningBackground);
        assert_eq!(compute_parking_state(true, false, false, false), ParkingState::IdleHidden);
        assert_eq!(compute_parking_state(false, true, true, true), ParkingState::IdleHidden);
    }

    #[test]
    fn tab_window_layout_parks_background_tabs_strictly_offscreen_and_clamps_preview() {
        let vp = ViewportBounds {
            visible: true,
            x: 240.0,
            y: 82.0,
            width: 940.0,
            height: 680.0,
        };
        // RunningBackground must NEVER intersect visible client area [0..win_w, 0..win_h]
        for hidden_vp in [
            ViewportBounds::default(),
            ViewportBounds { visible: false, x: 240.0, y: 82.0, width: 940.0, height: 680.0 },
            vp.clone(),
        ] {
            match compute_tab_window_layout(ParkingState::RunningBackground, &hidden_vp) {
                TabWindowLayout::Shown { x, y, width, height, on_top } => {
                    assert!(x + width < 0.0, "background tab must stay completely left of visible client area");
                    assert!(y + height < 0.0, "background tab must stay completely above visible client area");
                    assert!(width >= BG_LOGICAL_WIDTH && height >= BG_LOGICAL_HEIGHT);
                    assert!(!on_top, "background tab must never request HWND_TOP");
                }
                TabWindowLayout::Hidden => panic!("RunningBackground must stay alive off-screen"),
            }
        }
        // Previewed mounts at exact drawer slot on top
        assert_eq!(
            compute_tab_window_layout(ParkingState::Previewed, &vp),
            TabWindowLayout::Shown {
                x: 240.0,
                y: 82.0,
                width: 940.0,
                height: 680.0,
                on_top: true,
            }
        );
        // Collapsed/invisible viewport hides previewed tab instead of leaking it on screen
        assert_eq!(
            compute_tab_window_layout(ParkingState::Previewed, &ViewportBounds::default()),
            TabWindowLayout::Hidden
        );
        assert_eq!(
            compute_tab_window_layout(ParkingState::IdleHidden, &vp),
            TabWindowLayout::Hidden
        );
    }

    #[test]
    fn uses_kura_types_account_webview_prefix() {
        assert_eq!(account_webview_prefix("boss_1"), "acct-boss-1-tab-");
        assert_eq!(account_webview_prefix("default"), "acct-default-tab-");
    }
}
