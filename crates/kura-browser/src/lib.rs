//! `kura-browser`: embedded browser automation engine for OpenKura.
//!
//! Provides:
//! - [`human_input`]: Cubic Bézier pointer trajectories with single-sided wrist bow & ease-in-out timing.
//! - [`guarded_input`]: `<= 32` UTF-16 char IME chunking & native key events guarded by DOM target re-checks.
//! - [`guard`]: `DOM_QUERY`, `CLICK_POINT`, 2-frame RAF settle, `still_targeted`, zoom fitter (`0.6..=1.0`), URL allowlist & login probes.
//! - [`anti_bot`]: Chromium GREASE `userAgentMetadata` + `Emulation.setUserAgentOverride` + pre-document `window.chrome`.
//! - [`captures`]: Passive CDP `Network.*` state machines for all 6 recruitment platforms + JSONP unwrap + `u128` msg IDs + risk stop gates.
//! - [`capture_hub`]: Unified per-page passive capture multiplexer.
//! - [`spotlight`]: Pure rainbow gradient animated rounded-box SVG overlay payload (zero text) + pre-warm queue controller.
//! - [`tim_reader`]: Read-only ephemeral Tencent IM reader abstraction with system/bot filtering.
//! - [`webview2_cdp`] (`cfg(windows)`): Native in-process WebView2 CDP driver for Tauri v2 child webviews.

pub mod anti_bot;
pub mod capture_hub;
pub mod captures;
pub mod guard;
pub mod guarded_input;
pub mod human_input;
pub mod spotlight;
pub mod tim_reader;

#[cfg(windows)]
pub mod webview2_cdp;

#[cfg(test)]
mod tests;

pub use anti_bot::{chrome_brands, chrome_override, chrome_user_agent, BrandVersion, NativeHints, UserAgentMetadata, UserAgentOverride, CHROME_ENVIRONMENT_JS};
pub use capture_hub::CaptureHub;
pub use captures::{
    unwrap_jsonp, BossCapture, CaptureAction, Job51Capture, Job58Capture, Job58ImCapture,
    LiepinListCapture, YupaoCapture, ZhaopinListCapture, YUPAO_STOP_CODES, YUPAO_STOP_DIALOGS,
};
pub use guard::{
    allowed_url, click_settle_js, fit_measure_js, fit_to_width_zoom, login_state_js,
    platform_id_for_url, still_targeted_js, FitMeasurement, FitState, CLICK_POINT, DOM_QUERY,
    MAX_ZOOM_FACTOR, MIN_ZOOM_FACTOR,
};
pub use guarded_input::{
    dispatch_guarded_key, dispatch_guarded_text, field_state_js, normalize_field_text,
    split_ime_chunks, GuardedInputResult, GuardedKey, MAX_CHUNK,
};
pub use human_input::{between, ease_in_out, initial_pointer, mouse_path, mouse_path_with, MouseStep, Point};
pub use spotlight::{
    spotlight_call_js, NoopSpotlightController, PrewarmSpotlightController, SpotlightAnimation,
    SpotlightController, SpotlightEvent, SpotlightPayload, SpotlightRect, OVERLAY_HTML,
    SPOTLIGHT_CLEAR_JS,
};
pub use tim_reader::{
    filter_job51_peers, filter_yupao_conversations, filter_yupao_peers, is_yupao_recruiter_peer,
    normalize_conversation, normalize_message, TimConversation, TimCredentials, TimMessage,
    TimReadOutput, TimReader, YUPAO_SDK_APP_ID,
};

#[cfg(windows)]
pub use webview2_cdp::{WebView2Backend, WebView2CdpDriver, WebView2Host, WebView2PageHandle};
