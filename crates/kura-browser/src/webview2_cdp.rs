//! Windows native in-process WebView2 CDP driver.
//!
//! Designed to attach directly to `kura-desktop`'s Tauri v2 WebView2 child webviews via
//! `CallDevToolsProtocolMethod`, `GetDevToolsProtocolEventReceiver`, and
//! `AddScriptToExecuteOnDocumentCreated` — zero open TCP ports, zero separate Chrome process.
//!
//! Enable Cargo feature `webview2-native` to pull in `NativeWebView2Backend::from_core(ICoreWebView2)`
//! matching `webview2-com 0.39` / `windows 0.62`.

use async_trait::async_trait;
use kura_types::error::KuraError;
use kura_types::platforms::{allowed_url, Platform};
use kura_types::traits::{
    BrowserDriver, BrowserTabInfo, CaptureEvent, MouseButton, PageHandle, Rect, SpotlightMode,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;

use crate::anti_bot::{override_cdp_params, NativeHints, CHROME_ENVIRONMENT_JS, NATIVE_METADATA_JS};
use crate::capture_hub::CaptureHub;
use crate::captures::{decode_base64, CaptureAction};
use crate::guard::{
    click_settle_js, fit_measure_js, still_targeted_js, FitMeasurement, FitState, TWO_RAF_JS,
};
use crate::human_input::{hover_settle_ms, initial_pointer, mouse_path, press_hold_ms, Point};
use crate::spotlight::{forward_spotlight, SpotlightAnimation, SpotlightController, SpotlightRect};
use crate::tim_reader::{TimCredentials, TimReader, DEFAULT_READ_TIMEOUT_MS};

/// Incoming DevTools Protocol event forwarded from WebView2 `GetDevToolsProtocolEventReceiver`.
#[derive(Debug, Clone)]
pub struct WebView2CdpEvent {
    pub method: String,
    pub params: Value,
}

/// Abstract bridge around one Windows `ICoreWebView2` instance.
/// Implemented by `NativeWebView2Backend` (when feature `webview2-native` is enabled)
/// or custom host/test bridges.
#[async_trait]
pub trait WebView2Backend: Send + Sync {
    async fn call_cdp(&self, method: &str, params: Value) -> Result<Value, KuraError>;
    async fn add_script_on_document_created(&self, source: &str) -> Result<String, KuraError>;
    fn subscribe_cdp_event(&self, event_name: &str) -> Result<broadcast::Receiver<Value>, KuraError>;
    async fn navigate(&self, url: &str) -> Result<(), KuraError>;
    async fn reload(&self) -> Result<(), KuraError>;
    async fn go_back(&self) -> Result<(), KuraError>;
    async fn go_forward(&self) -> Result<(), KuraError>;
    async fn current_url(&self) -> Result<String, KuraError>;
    async fn current_title(&self) -> Result<String, KuraError>;
    async fn set_zoom(&self, factor: f64) -> Result<(), KuraError>;
    async fn close(&self) -> Result<(), KuraError>;
}

/// Host callback interface allowing `kura-desktop`'s `webview_host.rs` to own child WebView2
/// tab creation/visibility/viewport bounds while `WebView2CdpDriver` owns CDP automation.
#[async_trait]
pub trait WebView2Host: Send + Sync {
    fn report_authenticated(&self, _tab_id: &str) {}
    async fn open_tab(&self, platform: Platform) -> Result<(String, Arc<dyn WebView2Backend>), KuraError>;
    async fn activate_tab(&self, tab_id: &str) -> Result<(), KuraError>;
    async fn set_viewport(&self, rect: Rect) -> Result<(), KuraError>;
    async fn close_tab(&self, tab_id: &str) -> Result<(), KuraError>;
}

#[derive(Debug)]
struct WebView2PageState {
    closed: bool,
    zoom: f64,
    viewport: Rect,
    pointer: Option<Point>,
    fit: FitState,
    captures: CaptureHub,
    stealth_applied: bool,
    network_subscribed: bool,
}

/// `PageHandle` implementation over one `WebView2Backend`.
pub struct WebView2PageHandle {
    id: String,
    platform: Platform,
    backend: Arc<dyn WebView2Backend>,
    spotlight: Arc<dyn SpotlightController>,
    host: Option<Arc<dyn WebView2Host>>,
    state: Arc<Mutex<WebView2PageState>>,
    native_hints: Arc<Mutex<Option<NativeHints>>>,
    chromium_version: String,
}

impl WebView2PageHandle {
    pub fn new(
        id: String,
        platform: Platform,
        backend: Arc<dyn WebView2Backend>,
        spotlight: Arc<dyn SpotlightController>,
        host: Option<Arc<dyn WebView2Host>>,
        native_hints: Arc<Mutex<Option<NativeHints>>>,
        chromium_version: String,
    ) -> Self {
        Self {
            id,
            platform,
            backend,
            spotlight,
            host,
            state: Arc::new(Mutex::new(WebView2PageState {
                zoom: 1.0,
                viewport: Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 1280.0,
                    height: 800.0,
                },
                closed: false,
                pointer: None,
                fit: FitState::default(),
                captures: CaptureHub::default(),
                stealth_applied: false,
                network_subscribed: false,
            })),
            native_hints,
            chromium_version,
        }
    }

    /// Take Yupao IM credentials captured passively from `getImToken` (strictly in-process).
    pub fn take_yupao_credentials(&self) -> Option<TimCredentials> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .captures
            .yupao_credentials
            .take()
    }

    async fn eval_raw(&self, expression: &str) -> Result<Value, KuraError> {
        let resp = self
            .backend
            .call_cdp(
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "returnByValue": true,
                    "awaitPromise": true,
                }),
            )
            .await?;
        if let Some(desc) = resp
            .pointer("/exceptionDetails/exception/description")
            .or_else(|| resp.pointer("/exceptionDetails/text"))
            .and_then(Value::as_str)
        {
            return Err(KuraError::Browser(desc.to_string()));
        }
        Ok(resp.pointer("/result/value").cloned().unwrap_or(Value::Null))
    }

    /// Install pre-document `window.chrome` and `Emulation.setUserAgentOverride` on `chromePlatforms`.
    pub async fn ensure_chrome_environment(&self) -> Result<(), KuraError> {
        if !self.platform.is_chrome_platform() {
            return Ok(());
        }
        let already = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stealth_applied;
        if already {
            return Ok(());
        }
        let _ = self
            .backend
            .add_script_on_document_created(CHROME_ENVIRONMENT_JS)
            .await;

        let cached = self
            .native_hints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let hints = match cached {
            Some(h) => Some(h),
            None => self
                .eval_raw(NATIVE_METADATA_JS)
                .await
                .ok()
                .and_then(|v| serde_json::from_value::<NativeHints>(v).ok())
                .map(|mut h| {
                    if h.platform.is_empty() {
                        h.platform = "Windows".into();
                    }
                    *self.native_hints.lock().unwrap_or_else(|e| e.into_inner()) = Some(h.clone());
                    h
                }),
        };
        if let Some(h) = hints {
            if let Ok(params) = override_cdp_params(&h, &self.chromium_version, "windows") {
                let _ = self
                    .backend
                    .call_cdp("Emulation.setUserAgentOverride", params)
                    .await;
            }
        }
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stealth_applied = true;
        Ok(())
    }

    fn ensure_network_listeners(&self) {
        let should_sub = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.network_subscribed {
                false
            } else {
                st.network_subscribed = true;
                true
            }
        };
        if !should_sub {
            return;
        }
        const NETWORK_EVENTS: [&str; 4] = [
            "Network.requestWillBeSent",
            "Network.responseReceived",
            "Network.loadingFailed",
            "Network.loadingFinished",
        ];
        for ev_name in NETWORK_EVENTS {
            let Ok(mut rx) = self.backend.subscribe_cdp_event(ev_name) else {
                continue;
            };
            let backend = self.backend.clone();
            let state = self.state.clone();
            let method = ev_name.to_string();
            tokio::spawn(async move {
                while let Ok(params) = rx.recv().await {
                    let current_url = backend.current_url().await.unwrap_or_default();
                    let actions = state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .captures
                        .on_cdp_event(&method, &params, &current_url);
                    for (channel, action) in actions {
                        match action {
                            CaptureAction::None => {}
                            CaptureAction::FetchPostData { request_id } => {
                                if let Ok(resp) = backend
                                    .call_cdp(
                                        "Network.getRequestPostData",
                                        json!({ "requestId": request_id }),
                                    )
                                    .await
                                {
                                    if let Some(pd) = resp.get("postData").and_then(Value::as_str) {
                                        state
                                            .lock()
                                            .unwrap_or_else(|e| e.into_inner())
                                            .captures
                                            .finish_post_data(&channel, &request_id, pd, &current_url);
                                    }
                                }
                            }
                            CaptureAction::FetchResponseBody {
                                request_id,
                                max_bytes: _,
                            } => {
                                if let Ok(resp) = backend
                                    .call_cdp(
                                        "Network.getResponseBody",
                                        json!({ "requestId": request_id }),
                                    )
                                    .await
                                {
                                    let body =
                                        resp.get("body").and_then(Value::as_str).unwrap_or("");
                                    let b64 = resp
                                        .get("base64Encoded")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false);
                                    state
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .captures
                                        .finish_body(&channel, &request_id, body, b64, &current_url);
                                }
                            }
                        }
                    }
                }
            });
        }
    }

    async fn dispatch_human_move(&self, target: Point) -> Result<(), KuraError> {
        let (from, vp, zoom) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (st.pointer, st.viewport, st.zoom)
        };
        let start = from.unwrap_or_else(|| initial_pointer(target, vp.width, vp.height, zoom));
        for step in mouse_path(start, target) {
            self.backend
                .call_cdp(
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mouseMoved", "x": step.x, "y": step.y }),
                )
                .await?;
            if step.wait_ms > 0.0 {
                tokio::time::sleep(std::time::Duration::from_millis(step.wait_ms.round() as u64))
                    .await;
            }
        }
        self.state.lock().unwrap_or_else(|e| e.into_inner()).pointer = Some(target);
        Ok(())
    }

    async fn fit_to_width(&self) -> Result<(), KuraError> {
        let measure_js = fit_measure_js(self.platform.as_str());
        for _ in 0..4 {
            let (vp, zoom) = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let z = st.fit.current_zoom(st.viewport.width, st.viewport.height);
                st.fit.dirty = false;
                (st.viewport, z)
            };
            if vp.width <= 0.0 || vp.height <= 0.0 {
                break;
            }
            if (self.state.lock().unwrap_or_else(|e| e.into_inner()).zoom - zoom).abs() > 0.0001 {
                let _ = self.set_zoom(zoom).await;
            }
            let Ok(val) = self.eval_raw(&measure_js).await else {
                break;
            };
            let Ok(m) = serde_json::from_value::<FitMeasurement>(val) else {
                break;
            };
            let changed = self
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .fit
                .apply_measurement(m);
            if !changed {
                break;
            }
        }
        Ok(())
    }
}

#[async_trait]
impl PageHandle for WebView2PageHandle {
    fn id(&self) -> &str {
        &self.id
    }

    fn platform(&self) -> Platform {
        self.platform
    }

    fn report_authenticated(&self) {
        if let Some(host) = &self.host {
            host.report_authenticated(&self.id);
        }
    }

    async fn url(&self) -> Result<String, KuraError> {
        self.backend.current_url().await
    }

    async fn title(&self) -> Result<String, KuraError> {
        self.backend.current_title().await
    }

    async fn is_closed(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).closed
    }

    async fn goto(&self, url: &str) -> Result<(), KuraError> {
        if url != "about:blank" && !allowed_url(url, Some(self.platform)) {
            return Err(KuraError::Browser("只能在对应平台的会话中打开招聘网页".into()));
        }
        self.ensure_chrome_environment().await?;
        // Navigate() returns as soon as WebView2 accepts the request. Keep the
        // old page out of detail checks and never clear a newly arrived result.
        const DOCUMENT: &str = "({origin:performance.timeOrigin,ready:document.readyState,href:location.href})";
        let before = self.eval_raw(DOCUMENT).await.ok();
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .captures
            .on_navigation(url, false);
        self.backend.navigate(url).await?;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            if let Ok(doc) = self.eval_raw(DOCUMENT).await {
                let href = doc["href"].as_str().unwrap_or("");
                let committed = before.as_ref().map_or(href == url, |previous| {
                    previous["origin"] != doc["origin"]
                        || (href == url && previous["href"] != doc["href"])
                });
                if committed && (url == "about:blank" || href != "about:blank")
                    && matches!(doc["ready"].as_str(), Some("interactive" | "complete"))
                {
                    break;
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(KuraError::LayoutChanged(
                    "等待新页面加载超时，已停止读取上一页内容".into(),
                ));
            }
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        }
        let _ = self.fit_to_width().await;
        Ok(())
    }

    async fn reload(&self) -> Result<(), KuraError> {
        self.backend.reload().await
    }

    async fn go_back(&self) -> Result<(), KuraError> {
        self.backend.go_back().await
    }

    async fn go_forward(&self) -> Result<(), KuraError> {
        self.backend.go_forward().await
    }

    async fn evaluate(&self, script: &str) -> Result<Value, KuraError> {
        // Callers provide expressions (including IIFEs and Promises). CDP returns
        // their completion value and exception details directly. A function-body
        // wrapper discards the result and makes every expression look like null.
        self.eval_raw(script).await
    }

    async fn evaluate_with_arg(&self, script: &str, arg: Value) -> Result<Value, KuraError> {
        let arg_json = serde_json::to_string(&arg).unwrap_or_else(|_| "null".into());
        self.eval_raw(&format!("(({script}))({arg_json})")).await
    }

    async fn click(&self, x: f64, y: f64, button: MouseButton) -> Result<(), KuraError> {
        let btn = match button {
            MouseButton::Left => "left",
            MouseButton::Right => "right",
            MouseButton::Middle => "middle",
        };
        let zoom = self.state.lock().unwrap_or_else(|e| e.into_inner()).zoom;
        self.spotlight.highlight(
            SpotlightRect {
                x: x * zoom - 18.0,
                y: y * zoom - 18.0,
                width: 36.0,
                height: 36.0,
            },
            SpotlightAnimation::Click,
        );
        if self.platform.is_chrome_platform() {
            self.dispatch_human_move(Point::new(x, y)).await?;
            tokio::time::sleep(std::time::Duration::from_millis(hover_settle_ms().round() as u64))
                .await;
        } else {
            self.backend
                .call_cdp(
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mouseMoved", "x": x, "y": y }),
                )
                .await?;
        }
        self.backend
            .call_cdp(
                "Input.dispatchMouseEvent",
                json!({ "type": "mousePressed", "x": x, "y": y, "button": btn, "buttons": 1, "clickCount": 1 }),
            )
            .await?;
        if self.platform.is_chrome_platform() {
            tokio::time::sleep(std::time::Duration::from_millis(press_hold_ms().round() as u64))
                .await;
        }
        self.backend
            .call_cdp(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseReleased", "x": x, "y": y, "button": btn, "buttons": 0, "clickCount": 1 }),
            )
            .await?;
        Ok(())
    }

    async fn click_guarded(&self, target_token: &str, x: f64, y: f64) -> Result<(), KuraError> {
        let _ = self.eval_raw(TWO_RAF_JS).await;
        let settled = self
            .eval_raw(&click_settle_js(
                target_token,
                x.round() as i32,
                y.round() as i32,
                self.platform.is_chrome_platform(),
            ))
            .await?;
        if settled.is_null() {
            return Err(KuraError::ClickNotDispatched(
                "等待点击期间目标控件位置发生变化，未点击".into(),
            ));
        }
        let px = settled.get("x").and_then(Value::as_f64).unwrap_or(x);
        let py = settled.get("y").and_then(Value::as_f64).unwrap_or(y);
        let zoom = self.state.lock().unwrap_or_else(|e| e.into_inner()).zoom;
        if let Some(rect) = settled.get("rect") {
            let rx = rect.get("x").and_then(Value::as_f64).unwrap_or(px);
            let ry = rect.get("y").and_then(Value::as_f64).unwrap_or(py);
            let rw = rect.get("width").and_then(Value::as_f64).unwrap_or(0.0);
            let rh = rect.get("height").and_then(Value::as_f64).unwrap_or(0.0);
            if rw > 0.0 && rh > 0.0 {
                self.spotlight.highlight(
                    SpotlightRect {
                        x: rx * zoom,
                        y: ry * zoom,
                        width: rw * zoom,
                        height: rh * zoom,
                    },
                    SpotlightAnimation::Click,
                );
            }
        }
        if self.platform.is_chrome_platform() {
            self.dispatch_human_move(Point::new(px, py)).await?;
            tokio::time::sleep(std::time::Duration::from_millis(hover_settle_ms().round() as u64))
                .await;
            let still = self
                .eval_raw(&still_targeted_js(target_token, px, py))
                .await?;
            if still.as_bool() != Some(true) {
                return Err(KuraError::ClickNotDispatched(
                    "等待点击期间目标控件位置发生变化，未点击".into(),
                ));
            }
        }
        self.backend
            .call_cdp(
                "Input.dispatchMouseEvent",
                json!({ "type": "mousePressed", "x": px, "y": py, "button": "left", "buttons": 1, "clickCount": 1 }),
            )
            .await?;
        if self.platform.is_chrome_platform() {
            tokio::time::sleep(std::time::Duration::from_millis(press_hold_ms().round() as u64))
                .await;
        }
        self.backend
            .call_cdp(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseReleased", "x": px, "y": py, "button": "left", "buttons": 0, "clickCount": 1 }),
            )
            .await?;
        Ok(())
    }

    async fn hover(&self, x: f64, y: f64) -> Result<(), KuraError> {
        let zoom = self.state.lock().unwrap_or_else(|e| e.into_inner()).zoom;
        self.spotlight.highlight(
            SpotlightRect {
                x: x * zoom - 18.0,
                y: y * zoom - 18.0,
                width: 36.0,
                height: 36.0,
            },
            SpotlightAnimation::Hover,
        );
        if self.platform.is_chrome_platform() {
            self.dispatch_human_move(Point::new(x, y)).await
        } else {
            self.backend
                .call_cdp(
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mouseMoved", "x": x, "y": y }),
                )
                .await?;
            Ok(())
        }
    }

    async fn wheel(&self, x: f64, y: f64, delta_x: f64, delta_y: f64) -> Result<(), KuraError> {
        if self.platform.is_chrome_platform() {
            self.dispatch_human_move(Point::new(x, y)).await?;
        }
        self.backend
            .call_cdp(
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mouseWheel",
                    "x": x,
                    "y": y,
                    "deltaX": delta_x.round(),
                    "deltaY": delta_y.round(),
                }),
            )
            .await?;
        Ok(())
    }

    async fn insert_text(&self, text: &str) -> Result<(), KuraError> {
        self.backend
            .call_cdp("Input.insertText", json!({ "text": text }))
            .await?;
        Ok(())
    }

    async fn press_key(&self, key: &str, modifiers: &[&str]) -> Result<(), KuraError> {
        let mut mod_bits = 0i32;
        for m in modifiers {
            match m.to_ascii_lowercase().as_str() {
                "alt" => mod_bits |= 1,
                "ctrl" | "control" => mod_bits |= 2,
                "meta" | "cmd" | "command" => mod_bits |= 4,
                "shift" => mod_bits |= 8,
                _ => {}
            }
        }
        let (down, up) = if let Some(gk) = crate::guarded_input::GuardedKey::from_name(key) {
            let ks = gk.key_spec(false);
            (ks.down_params(), ks.up_params())
        } else {
            (
                json!({ "type": "keyDown", "key": key, "modifiers": mod_bits }),
                json!({ "type": "keyUp", "key": key, "modifiers": mod_bits }),
            )
        };
        self.backend.call_cdp("Input.dispatchKeyEvent", down).await?;
        self.backend.call_cdp("Input.dispatchKeyEvent", up).await?;
        Ok(())
    }

    async fn screenshot(&self) -> Result<Vec<u8>, KuraError> {
        let resp = self
            .backend
            .call_cdp("Page.captureScreenshot", json!({ "format": "png" }))
            .await?;
        let data = resp
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| KuraError::Browser("截图响应缺少 data".into()))?;
        decode_base64(data).map_err(KuraError::Browser)
    }

    async fn show(&self) -> Result<(), KuraError> {
        if let Some(ref host) = self.host {
            host.activate_tab(&self.id).await?;
        }
        let _ = self.fit_to_width().await;
        Ok(())
    }

    async fn close(&self) -> Result<(), KuraError> {
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.closed = true;
            st.captures.stop_all();
        }
        if let Some(ref host) = self.host {
            host.close_tab(&self.id).await?;
        } else {
            self.backend.close().await?;
        }
        Ok(())
    }

    async fn set_viewport(&self, rect: Rect) -> Result<(), KuraError> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).viewport = rect;
        if let Some(ref host) = self.host {
            host.set_viewport(rect).await?;
        }
        let _ = self.fit_to_width().await;
        Ok(())
    }

    async fn set_zoom(&self, factor: f64) -> Result<(), KuraError> {
        let clamped = factor.clamp(0.6, 1.0);
        self.state.lock().unwrap_or_else(|e| e.into_inner()).zoom = clamped;
        self.backend.set_zoom(clamped).await
    }

    async fn highlight(
        &self,
        mode: SpotlightMode,
        rect: Option<Rect>,
        point: Option<(f64, f64)>,
    ) -> Result<(), KuraError> {
        forward_spotlight(&*self.spotlight, mode, rect, point);
        Ok(())
    }

    async fn cookies(&self, urls: &[String]) -> Result<Value, KuraError> {
        let resp = self
            .backend
            .call_cdp("Network.getCookies", json!({ "urls": urls }))
            .await?;
        Ok(resp.get("cookies").cloned().unwrap_or_else(|| json!([])))
    }

    async fn reset_capture(&self, channel: &str) -> Result<bool, KuraError> {
        self.ensure_network_listeners();
        let tree = self
            .backend
            .call_cdp("Page.getFrameTree", json!({}))
            .await?;
        let frame_id = tree
            .pointer("/frameTree/frame/id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if frame_id.is_empty() {
            return Ok(false);
        }
        let current_url = self.backend.current_url().await.unwrap_or_default();
        let ok = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .captures
            .reset(channel, &current_url, frame_id);
        if ok {
            let _ = self
                .backend
                .call_cdp(
                    "Network.enable",
                    json!({
                        "maxTotalBufferSize": 8 * 1024 * 1024,
                        "maxResourceBufferSize": 2 * 1024 * 1024,
                    }),
                )
                .await;
        }
        Ok(ok)
    }

    async fn read_capture(&self, channel: &str, after_seq: u64) -> Result<Vec<CaptureEvent>, KuraError> {
        let current_url = self.backend.current_url().await.unwrap_or_default();
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st.captures.read(channel, after_seq, &current_url))
    }
}

/// Windows native in-process `BrowserDriver` managing embedded Tauri WebView2 child tabs.
pub struct WebView2CdpDriver {
    host: Option<Arc<dyn WebView2Host>>,
    spotlight: Arc<dyn SpotlightController>,
    tim_reader: Option<Arc<dyn TimReader>>,
    pages: Mutex<HashMap<String, Arc<WebView2PageHandle>>>,
    active_id: Mutex<Option<String>>,
    native_hints: Arc<Mutex<Option<NativeHints>>>,
    chromium_version: String,
}

impl WebView2CdpDriver {
    /// Construct a `WebView2CdpDriver`. Pass `Some(host)` so `primary`/`new_page` can open
    /// embedded Tauri child WebView2 tabs on demand, or register pre-created tabs with
    /// [`Self::register_tab`].
    pub fn new(
        host: Option<Arc<dyn WebView2Host>>,
        spotlight: Arc<dyn SpotlightController>,
        tim_reader: Option<Arc<dyn TimReader>>,
    ) -> Self {
        Self {
            host,
            spotlight,
            tim_reader,
            pages: Mutex::new(HashMap::new()),
            active_id: Mutex::new(None),
            native_hints: Arc::new(Mutex::new(None)),
            chromium_version: "130.0.0.0".into(),
        }
    }

    /// Override the detected Chromium version string used for GREASE `userAgentMetadata`.
    pub fn set_chromium_version(&mut self, version: impl Into<String>) {
        self.chromium_version = version.into();
    }

    /// Pre-seed native machine Client Hints captured from the main shell WebView2.
    pub fn set_native_hints(&self, hints: NativeHints) {
        *self.native_hints.lock().unwrap_or_else(|e| e.into_inner()) = Some(hints);
    }

    /// Register an already-created child WebView2 tab (called from `webview_host.rs`).
    pub fn register_tab(
        &self,
        tab_id: impl Into<String>,
        platform: Platform,
        backend: Arc<dyn WebView2Backend>,
    ) -> Arc<WebView2PageHandle> {
        let id = tab_id.into();
        let handle = Arc::new(WebView2PageHandle::new(
            id.clone(),
            platform,
            backend,
            self.spotlight.clone(),
            self.host.clone(),
            self.native_hints.clone(),
            self.chromium_version.clone(),
        ));
        self.pages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.clone(), handle.clone());
        *self.active_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(id);
        handle
    }

    /// Remove a closed child tab from internal tracking.
    pub fn unregister_tab(&self, tab_id: &str) {
        self.pages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(tab_id);
        let mut active = self.active_id.lock().unwrap_or_else(|e| e.into_inner());
        if active.as_deref() == Some(tab_id) {
            *active = None;
        }
    }

    /// Lookup a registered tab by ID.
    pub fn get_tab(&self, tab_id: &str) -> Option<Arc<WebView2PageHandle>> {
        self.pages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(tab_id)
            .cloned()
    }
}

#[async_trait]
impl BrowserDriver for WebView2CdpDriver {
    async fn primary(&self, platform: Platform) -> Result<Arc<dyn PageHandle>, KuraError> {
        let existing = self
            .pages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .find(|p| p.platform() == platform)
            .cloned();
        if let Some(p) = existing {
            if let Some(ref host) = self.host {
                host.activate_tab(p.id()).await?;
            }
            *self.active_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(p.id().to_string());
            return Ok(p);
        }
        self.new_page(platform).await
    }

    async fn new_page(&self, platform: Platform) -> Result<Arc<dyn PageHandle>, KuraError> {
        let host = self
            .host
            .as_ref()
            .ok_or_else(|| KuraError::Browser("WebView2 宿主尚未就绪".into()))?;
        let (tab_id, backend) = host.open_tab(platform).await?;
        let handle = self.register_tab(tab_id, platform, backend);
        let _ = handle.ensure_chrome_environment().await;
        Ok(handle)
    }

    async fn active_page(&self) -> Option<Arc<dyn PageHandle>> {
        let active = self
            .active_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        self.pages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&active)
            .cloned()
            .map(|p| p as Arc<dyn PageHandle>)
    }

    async fn set_viewport(&self, rect: Rect) -> Result<(), KuraError> {
        self.spotlight.update_viewport(
            rect.width > 0.0 && rect.height > 0.0,
            SpotlightRect {
                x: rect.x,
                y: rect.y,
                width: rect.width,
                height: rect.height,
            },
        );
        if let Some(ref host) = self.host {
            host.set_viewport(rect).await?;
        }
        if let Some(active) = self.active_page().await {
            let _ = active.set_viewport(rect).await;
        }
        Ok(())
    }

    async fn list_tabs(&self) -> Result<Vec<BrowserTabInfo>, KuraError> {
        let pages: Vec<Arc<WebView2PageHandle>> = self
            .pages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        let mut out = Vec::with_capacity(pages.len());
        for p in pages {
            if !p.is_closed().await {
                out.push(BrowserTabInfo {
                    id: p.id().to_string(),
                    platform: p.platform(),
                    url: p.url().await.unwrap_or_default(),
                    title: p.title().await.unwrap_or_default(),
                });
            }
        }
        Ok(out)
    }

    async fn highlight(
        &self,
        mode: SpotlightMode,
        rect: Option<Rect>,
        point: Option<(f64, f64)>,
    ) -> Result<(), KuraError> {
        forward_spotlight(&*self.spotlight, mode, rect, point);
        Ok(())
    }

    async fn im_read(
        &self,
        platform: Platform,
        _action: &str,
        params: Value,
    ) -> Result<Value, KuraError> {
        if platform == Platform::Yupao {
            let creds = self
                .pages
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .values()
                .find(|p| p.platform() == Platform::Yupao)
                .and_then(|p| p.take_yupao_credentials());
            if let (Some(reader), Some(creds)) = (&self.tim_reader, creds) {
                let raw_peers: Vec<String> = params
                    .get("peers")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let peer_refs: Vec<&str> = raw_peers.iter().map(String::as_str).collect();
                let filtered = crate::tim_reader::filter_yupao_peers(peer_refs);
                return match reader
                    .read("yupao", &creds, &filtered, 20, DEFAULT_READ_TIMEOUT_MS)
                    .await
                {
                    Ok(res) => Ok(json!({
                        "ok": true,
                        "reason": "",
                        "conversations": crate::tim_reader::filter_yupao_conversations(res.conversations),
                    })),
                    Err(reason) => Ok(json!({
                        "ok": false,
                        "reason": reason,
                        "conversations": [],
                    })),
                };
            }
        }
        Ok(json!({
            "ok": false,
            "reason": format!("{} 当前尚未取得只读 IM 通道凭据", platform.display_name()),
            "conversations": [],
        }))
    }

    async fn im_greet(&self, platform: Platform, _params: Value) -> Result<Value, KuraError> {
        Ok(json!({
            "ok": false,
            "dispatched": false,
            "reason": format!("{} 未配置本地 IM 发送凭据", platform.display_name()),
        }))
    }

    async fn im_reply(&self, platform: Platform, _params: Value) -> Result<Value, KuraError> {
        Ok(json!({
            "ok": false,
            "dispatched": false,
            "reason": format!("{} 未配置本地 IM 发送凭据", platform.display_name()),
        }))
    }

    async fn close_all(&self) -> Result<(), KuraError> {
        let pages: Vec<Arc<WebView2PageHandle>> = {
            *self.active_id.lock().unwrap_or_else(|e| e.into_inner()) = None;
            self.pages
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .drain()
                .map(|(_, p)| p)
                .collect()
        };
        for p in pages {
            let _ = p.close().await;
        }
        Ok(())
    }
}

/// Optional native COM adapter around `webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2`.
/// Enabled via Cargo feature `webview2-native` (matches Tauri v2's `webview2-com 0.39` / `windows 0.62`).
#[cfg(feature = "webview2-native")]
pub mod native {
    use super::*;
    use tokio::sync::oneshot;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2, ICoreWebView2AddScriptToExecuteOnDocumentCreatedCompletedHandler,
        ICoreWebView2CallDevToolsProtocolMethodCompletedHandler,
        ICoreWebView2DevToolsProtocolEventReceivedEventHandler,
    };
    use webview2_com::{
        AddScriptToExecuteOnDocumentCreatedCompletedHandler,
        CallDevToolsProtocolMethodCompletedHandler,
        DevToolsProtocolEventReceivedEventHandler,
    };
    use windows::Win32::Foundation::E_FAIL;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows_core::{HSTRING, PWSTR};

    unsafe fn take_pwstr(pw: PWSTR) -> Result<String, KuraError> {
        if pw.is_null() {
            return Ok(String::new());
        }
        let result = pw
            .to_string()
            .map_err(|_| KuraError::Browser(format!("{E_FAIL:?}")));
        CoTaskMemFree(Some(pw.0 as *const _));
        result
    }

    type WebView2Dispatch =
        Arc<dyn Fn(Box<dyn FnOnce(ICoreWebView2) + Send>) -> Result<(), KuraError> + Send + Sync>;

    /// Wraps an `ICoreWebView2` COM pointer as a `Send + Sync` `WebView2Backend`.
    /// Callers must ensure WebView2 calls are dispatched safely on the UI thread when required;
    /// this wrapper stores the raw COM interface address for `kura-desktop`'s dispatcher.
    pub struct NativeWebView2Backend {
        webview: usize,
        dispatch: WebView2Dispatch,
        event_channels: Mutex<HashMap<String, broadcast::Sender<Value>>>,
    }

    impl NativeWebView2Backend {
        /// Create a backend bound to a Tauri UI-thread dispatcher that invokes the closure
        /// with the tab's `ICoreWebView2`.
        ///
        /// # Safety
        /// `dispatch` must execute the provided closure on the WebView2 STA/UI thread.
        pub fn with_dispatcher(
            dispatch: impl Fn(Box<dyn FnOnce(ICoreWebView2) + Send>) -> Result<(), KuraError>
                + Send
                + Sync
                + 'static,
        ) -> Self {
            Self {
                webview: 0,
                dispatch: Arc::new(dispatch),
                event_channels: Mutex::new(HashMap::new()),
            }
        }

        /// Direct handle accessor placeholder (unused when `dispatch` resolves the view).
        pub fn _raw_hint(&self) -> usize {
            self.webview
        }
    }

    #[async_trait]
    impl WebView2Backend for NativeWebView2Backend {
        async fn call_cdp(&self, method: &str, params: Value) -> Result<Value, KuraError> {
            let method = method.to_string();
            let params_str = serde_json::to_string(&params)
                .map_err(|e| KuraError::Browser(format!("CDP 参数序列化失败: {e}")))?;
            let (tx, rx) = oneshot::channel::<Result<String, KuraError>>();
            let tx_cell = Arc::new(Mutex::new(Some(tx)));
            (self.dispatch)(Box::new(move |wv: ICoreWebView2| {
                let m = HSTRING::from(method);
                let p = HSTRING::from(params_str);
                let tx_done = tx_cell.clone();
                let handler: ICoreWebView2CallDevToolsProtocolMethodCompletedHandler =
                    CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                        move |hr, result| {
                            let res = if hr.is_ok() {
                                Ok(result)
                            } else {
                                Err(KuraError::Browser(format!(
                                    "WebView2 CallDevToolsProtocolMethod 失败: {hr:?}"
                                )))
                            };
                            if let Some(sender) =
                                tx_done.lock().unwrap_or_else(|e| e.into_inner()).take()
                            {
                                let _ = sender.send(res);
                            }
                            Ok(())
                        },
                    ));
                let hr = unsafe { wv.CallDevToolsProtocolMethod(&m, &p, &handler) };
                if let Err(err) = hr {
                    if let Some(sender) = tx_cell.lock().unwrap_or_else(|e| e.into_inner()).take() {
                        let _ = sender.send(Err(KuraError::Browser(format!(
                            "WebView2 CDP 调用失败: {err}"
                        ))));
                    }
                }
            }))?;
            let raw = rx
                .await
                .map_err(|_| KuraError::Browser("WebView2 CDP 响应通道关闭".into()))??;
            if raw.trim().is_empty() {
                return Ok(Value::Null);
            }
            serde_json::from_str(&raw)
                .map_err(|e| KuraError::Browser(format!("WebView2 CDP 响应解析失败: {e}")))
        }

        async fn add_script_on_document_created(&self, source: &str) -> Result<String, KuraError> {
            let source = source.to_string();
            let (tx, rx) = oneshot::channel::<Result<String, KuraError>>();
            let tx_cell = Arc::new(Mutex::new(Some(tx)));
            (self.dispatch)(Box::new(move |wv: ICoreWebView2| {
                let js = HSTRING::from(source);
                let tx_done = tx_cell.clone();
                let handler: ICoreWebView2AddScriptToExecuteOnDocumentCreatedCompletedHandler =
                    AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(
                        move |hr, id| {
                            let res = if hr.is_ok() {
                                Ok(id)
                            } else {
                                Err(KuraError::Browser(format!(
                                    "AddScriptToExecuteOnDocumentCreated 失败: {hr:?}"
                                )))
                            };
                            if let Some(sender) =
                                tx_done.lock().unwrap_or_else(|e| e.into_inner()).take()
                            {
                                let _ = sender.send(res);
                            }
                            Ok(())
                        },
                    ));
                let hr = unsafe { wv.AddScriptToExecuteOnDocumentCreated(&js, &handler) };
                if let Err(err) = hr {
                    if let Some(sender) = tx_cell.lock().unwrap_or_else(|e| e.into_inner()).take() {
                        let _ = sender.send(Err(KuraError::Browser(format!(
                            "AddScriptToExecuteOnDocumentCreated 调用失败: {err}"
                        ))));
                    }
                }
            }))?;
            rx.await
                .map_err(|_| KuraError::Browser("WebView2 脚本注入通道关闭".into()))?
        }

        fn subscribe_cdp_event(
            &self,
            event_name: &str,
        ) -> Result<broadcast::Receiver<Value>, KuraError> {
            {
                let map = self.event_channels.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(tx) = map.get(event_name) {
                    return Ok(tx.subscribe());
                }
            }
            let (tx, rx) = broadcast::channel(256);
            self.event_channels
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(event_name.to_string(), tx.clone());
            let name = event_name.to_string();
            (self.dispatch)(Box::new(move |wv: ICoreWebView2| {
                let ev_name = HSTRING::from(name);
                if let Ok(receiver) = unsafe { wv.GetDevToolsProtocolEventReceiver(&ev_name) } {
                    let tx_ev = tx;
                    let handler: ICoreWebView2DevToolsProtocolEventReceivedEventHandler =
                        DevToolsProtocolEventReceivedEventHandler::create(Box::new(
                            move |_sender, args| {
                                let Some(args) = args else {
                                    return Ok(());
                                };
                                let mut pw = PWSTR::null();
                                if unsafe { args.ParameterObjectAsJson(&mut pw) }.is_ok()
                                    && !pw.is_null()
                                {
                                    if let Ok(s) = unsafe { take_pwstr(pw) } {
                                        if let Ok(v) = serde_json::from_str::<Value>(&s) {
                                            let _ = tx_ev.send(v);
                                        }
                                    }
                                }
                                Ok(())
                            },
                        ));
                    let mut token = 0i64;
                    let _ =
                        unsafe { receiver.add_DevToolsProtocolEventReceived(&handler, &mut token) };
                }
            }))?;
            Ok(rx)
        }

        async fn navigate(&self, url: &str) -> Result<(), KuraError> {
            let url = url.to_string();
            let (tx, rx) = oneshot::channel();
            (self.dispatch)(Box::new(move |wv: ICoreWebView2| {
                let hr = unsafe { wv.Navigate(&HSTRING::from(url)) };
                let _ = tx.send(hr.map_err(|e| KuraError::Browser(format!("Navigate 失败: {e}"))));
            }))?;
            rx.await
                .map_err(|_| KuraError::Browser("Navigate 通道关闭".into()))?
        }

        async fn reload(&self) -> Result<(), KuraError> {
            let (tx, rx) = oneshot::channel();
            (self.dispatch)(Box::new(move |wv: ICoreWebView2| {
                let hr = unsafe { wv.Reload() };
                let _ = tx.send(hr.map_err(|e| KuraError::Browser(format!("Reload 失败: {e}"))));
            }))?;
            rx.await
                .map_err(|_| KuraError::Browser("Reload 通道关闭".into()))?
        }

        async fn go_back(&self) -> Result<(), KuraError> {
            let (tx, rx) = oneshot::channel();
            (self.dispatch)(Box::new(move |wv: ICoreWebView2| {
                let hr = unsafe { wv.GoBack() };
                let _ = tx.send(hr.map_err(|e| KuraError::Browser(format!("GoBack 失败: {e}"))));
            }))?;
            rx.await
                .map_err(|_| KuraError::Browser("GoBack 通道关闭".into()))?
        }

        async fn go_forward(&self) -> Result<(), KuraError> {
            let (tx, rx) = oneshot::channel();
            (self.dispatch)(Box::new(move |wv: ICoreWebView2| {
                let hr = unsafe { wv.GoForward() };
                let _ = tx.send(hr.map_err(|e| KuraError::Browser(format!("GoForward 失败: {e}"))));
            }))?;
            rx.await
                .map_err(|_| KuraError::Browser("GoForward 通道关闭".into()))?
        }

        async fn current_url(&self) -> Result<String, KuraError> {
            let (tx, rx) = oneshot::channel();
            (self.dispatch)(Box::new(move |wv: ICoreWebView2| {
                let mut pw = PWSTR::null();
                let res = unsafe { wv.Source(&mut pw) }
                    .map_err(|e| KuraError::Browser(format!("Source 失败: {e}")))
                    .and_then(|_| unsafe { take_pwstr(pw) });
                let _ = tx.send(res);
            }))?;
            rx.await
                .map_err(|_| KuraError::Browser("Source 通道关闭".into()))?
        }

        async fn current_title(&self) -> Result<String, KuraError> {
            let (tx, rx) = oneshot::channel();
            (self.dispatch)(Box::new(move |wv: ICoreWebView2| {
                let mut pw = PWSTR::null();
                let res = unsafe { wv.DocumentTitle(&mut pw) }
                    .map_err(|e| KuraError::Browser(format!("DocumentTitle 失败: {e}")))
                    .and_then(|_| unsafe { take_pwstr(pw) });
                let _ = tx.send(res);
            }))?;
            rx.await
                .map_err(|_| KuraError::Browser("DocumentTitle 通道关闭".into()))?
        }

        async fn set_zoom(&self, factor: f64) -> Result<(), KuraError> {
            let _ = self
                .call_cdp(
                    "Emulation.setPageScaleFactor",
                    json!({ "pageScaleFactor": factor.clamp(0.6, 1.0) }),
                )
                .await;
            Ok(())
        }

        async fn close(&self) -> Result<(), KuraError> {
            self.event_channels
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            Ok(())
        }
    }
}
