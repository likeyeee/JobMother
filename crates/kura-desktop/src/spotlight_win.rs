use kura_browser::spotlight::{
    spotlight_call_js, PrewarmSpotlightController, SpotlightAnimation, SpotlightController,
    SpotlightEvent, SpotlightRect, SPOTLIGHT_CLEAR_JS,
};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use tauri::webview::{PageLoadEvent, WebviewWindowBuilder};
use tauri::{
    AppHandle, Manager, PhysicalPosition, PhysicalSize, Position, Size, WebviewUrl, WindowEvent,
};

pub const SPOTLIGHT_LABEL: &str = "spotlight";
pub const SPOTLIGHT_SCHEME: &str = "kura-spotlight";
pub const SPOTLIGHT_URL: &str = "kura-spotlight://overlay";

fn is_valid_viewport(visible: bool, b: SpotlightRect) -> bool {
    visible && b.width >= 40.0 && b.height >= 40.0
}

struct SpotlightState {
    visible: bool,
    bounds: SpotlightRect,
    creating: bool,
}

impl Default for SpotlightState {
    fn default() -> Self {
        Self {
            visible: false,
            bounds: SpotlightRect {
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 0.0,
            },
            creating: false,
        }
    }
}

/// Manages the single shared borderless, transparent, non-focusable, click-through
/// child window rendering `kura_browser::spotlight::OVERLAY_HTML`.
#[derive(Clone)]
pub struct SpotlightWindow {
    app: AppHandle,
    data_dir: PathBuf,
    state: Arc<Mutex<SpotlightState>>,
    controller: Arc<OnceLock<PrewarmSpotlightController>>,
}

impl SpotlightWindow {
    pub fn new(app: AppHandle, data_dir: PathBuf) -> Self {
        let this = Self {
            app,
            data_dir,
            state: Arc::new(Mutex::new(SpotlightState::default())),
            controller: Arc::new(OnceLock::new()),
        };
        let sink_this = this.clone();
        let _ = this
            .controller
            .set(PrewarmSpotlightController::new(move |ev| sink_this.handle_event(ev)));
        this
    }

    fn lock_state(&self) -> MutexGuard<'_, SpotlightState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn controller(&self) -> PrewarmSpotlightController {
        self.controller
            .get()
            .expect("spotlight controller initialized")
            .clone()
    }

    pub fn bind_main_window(&self, main_window: &tauri::Window) {
        let this = self.clone();
        main_window.on_window_event(move |event| match event {
            WindowEvent::Moved(_)
            | WindowEvent::Resized(_)
            | WindowEvent::ScaleFactorChanged { .. } => this.sync_bounds(),
            WindowEvent::Destroyed => this.destroy(),
            _ => {}
        });
    }

    pub fn update_viewport(&self, visible: bool, bounds: SpotlightRect) {
        self.controller().update_viewport(visible, bounds);
    }

    pub fn clear(&self) {
        self.controller().clear();
    }

    pub fn destroy(&self) {
        self.controller().mark_unready();
        let app = self.app.clone();
        let _ = self.app.run_on_main_thread(move || {
            if let Some(win) = app.get_webview_window(SPOTLIGHT_LABEL) {
                let _ = win.close();
            }
        });
    }

    fn eval_overlay(&self, js: String) {
        let app = self.app.clone();
        let _ = self.app.run_on_main_thread(move || {
            if let Some(win) = app.get_webview_window(SPOTLIGHT_LABEL) {
                let _ = win.eval(&js);
            }
        });
    }

    fn handle_event(&self, event: SpotlightEvent) {
        match event {
            SpotlightEvent::UpdateViewport { visible, bounds } => {
                let should_create = {
                    let mut st = self.lock_state();
                    st.visible = visible;
                    st.bounds = bounds;
                    is_valid_viewport(visible, bounds)
                };
                if should_create {
                    self.ensure_window();
                }
                self.sync_bounds();
            }
            SpotlightEvent::Highlight { rect, mode } => {
                self.ensure_window();
                self.sync_bounds();
                self.eval_overlay(spotlight_call_js(rect, mode));
            }
            SpotlightEvent::Clear => self.eval_overlay(SPOTLIGHT_CLEAR_JS.to_string()),
        }
    }

    fn ensure_window(&self) {
        if self.app.get_webview_window(SPOTLIGHT_LABEL).is_some() {
            return;
        }
        {
            let mut st = self.lock_state();
            if st.creating {
                return;
            }
            st.creating = true;
        }
        let this = self.clone();
        let app = self.app.clone();
        let _ = self.app.run_on_main_thread(move || {
            let result = this.create_window_on_main_thread(&app);
            this.lock_state().creating = false;
            match result {
                Err(err) => tracing::warn!(%err, "failed to create spotlight overlay window"),
                Ok(()) => this.sync_bounds(),
            }
        });
    }

    fn create_window_on_main_thread(&self, app: &AppHandle) -> tauri::Result<()> {
        if app.get_webview_window(SPOTLIGHT_LABEL).is_some() {
            return Ok(());
        }
        let Some(main_win) = app.get_window("main") else {
            return Ok(());
        };
        let url: url::Url = SPOTLIGHT_URL.parse().expect("valid spotlight URL");
        let (controller_ready, controller_destroy) = (self.controller(), self.controller());

        let builder =
            WebviewWindowBuilder::new(app, SPOTLIGHT_LABEL, WebviewUrl::CustomProtocol(url))
                .title("JobMother Spotlight")
                .decorations(false)
                .transparent(true)
                .focused(false)
                .focusable(false)
                .skip_taskbar(true)
                .shadow(false)
                .resizable(false)
                .visible(false)
                .data_directory(self.data_dir.join("ui-webview"))
                .on_page_load(move |_win, payload| {
                    if payload.event() == PageLoadEvent::Finished {
                        controller_ready.mark_ready();
                    }
                });

        #[cfg(windows)]
        let builder = builder.parent_raw(main_win.hwnd()?);

        let win = builder.build()?;
        let _ = win.set_ignore_cursor_events(true);
        win.on_window_event(move |ev| {
            if matches!(ev, WindowEvent::Destroyed) {
                controller_destroy.mark_unready();
            }
        });
        Ok(())
    }

    pub fn sync_bounds(&self) {
        let (visible, bounds) = {
            let st = self.lock_state();
            (st.visible, st.bounds)
        };
        let app = self.app.clone();
        let _ = self.app.run_on_main_thread(move || {
            let Some(spot) = app.get_webview_window(SPOTLIGHT_LABEL) else {
                return;
            };
            let Some(main_win) = app.get_window("main") else {
                let _ = spot.hide();
                return;
            };
            if !is_valid_viewport(visible, bounds)
                || main_win.is_minimized().unwrap_or(false)
                || !main_win.is_visible().unwrap_or(true)
            {
                let _ = spot.hide();
                return;
            }
            let Ok(origin) = main_win.inner_position() else {
                return;
            };
            let scale = main_win.scale_factor().unwrap_or(1.0);
            let _ = spot.set_position(Position::Physical(PhysicalPosition {
                x: origin.x + (bounds.x * scale).round() as i32,
                y: origin.y + (bounds.y * scale).round() as i32,
            }));
            let _ = spot.set_size(Size::Physical(PhysicalSize {
                width: (bounds.width * scale).round().max(1.0) as u32,
                height: (bounds.height * scale).round().max(1.0) as u32,
            }));
            if !spot.is_visible().unwrap_or(false) {
                let _ = spot.show();
            }
        });
    }
}

/// Routes highlight/clear events from multiple concurrent accounts onto the single
/// shared `SpotlightWindow` so only the currently previewed account renders highlights.
#[derive(Clone)]
pub struct SpotlightRouter {
    window: SpotlightWindow,
    preview_account: Arc<Mutex<Option<String>>>,
}

impl SpotlightRouter {
    pub fn new(window: SpotlightWindow) -> Self {
        Self {
            window,
            preview_account: Arc::new(Mutex::new(None)),
        }
    }

    pub fn bind_main_window(&self, main_window: &tauri::Window) {
        self.window.bind_main_window(main_window);
    }

    pub fn destroy(&self) {
        self.window.destroy();
    }

    pub fn set_preview(&self, account_id: Option<String>, visible: bool, bounds: SpotlightRect) {
        let valid = is_valid_viewport(visible, bounds);
        let changed = {
            let mut active = self.preview_account.lock().unwrap_or_else(|e| e.into_inner());
            let next = valid.then_some(account_id).flatten();
            let diff = *active != next;
            *active = next;
            diff
        };
        if changed {
            self.window.clear();
        }
        self.window.update_viewport(valid, bounds);
    }

    pub fn sink_for(&self, account_id: impl Into<String>) -> Arc<dyn SpotlightController> {
        Arc::new(AccountSpotlightSink {
            account_id: account_id.into(),
            router: self.clone(),
        })
    }

    fn is_active(&self, account_id: &str) -> bool {
        self.preview_account
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_deref()
            == Some(account_id)
    }
}

struct AccountSpotlightSink {
    account_id: String,
    router: SpotlightRouter,
}

impl SpotlightController for AccountSpotlightSink {
    fn highlight(&self, rect: SpotlightRect, mode: SpotlightAnimation) {
        if self.router.is_active(&self.account_id) {
            self.router.window.controller().highlight(rect, mode);
        }
    }

    fn clear(&self) {
        if self.router.is_active(&self.account_id) {
            self.router.window.clear();
        }
    }

    fn update_viewport(&self, _visible: bool, _bounds: SpotlightRect) {}
}

#[cfg(test)]
mod tests {
    #[test]
    fn router_label_constant_matches_overlay() {
        assert_eq!(super::SPOTLIGHT_SCHEME, "kura-spotlight");
        assert_eq!(super::SPOTLIGHT_LABEL, "spotlight");
    }
}
