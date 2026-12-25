//! Pure rainbow gradient animated rounded-box SVG `ActionSpotlight` overlay payload
//! and pre-warm queue controller.
//!
//! Ported from `desktop/action-spotlight.cjs`:
//! - Zero text inside the SVG or overlay DOM.
//! - Fixed `#kura-rainbow-N` animated linearGradient stroke.
//! - `kura-draw` 420ms, `kura-breathe` 950ms, `kura-ripple` 560ms (click mode), `kura-fade` 280ms.
//! - Click-through (`pointer-events: none`), transparent background, pre-warm queue.

use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

/// Target rectangle in host-relative logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SpotlightRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Visual highlight mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpotlightAnimation {
    Hover,
    Click,
}

impl SpotlightAnimation {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Hover => "hover",
            Self::Click => "click",
        }
    }
}

/// Payload passed to `window.__kuraSpotlight(...)` inside the transparent overlay window.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SpotlightPayload {
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
    pub mode: SpotlightAnimation,
}

impl SpotlightPayload {
    pub fn from_rect(rect: SpotlightRect, mode: SpotlightAnimation) -> Self {
        Self {
            x: rect.x.round() as i64,
            y: rect.y.round() as i64,
            width: rect.width.round() as i64,
            height: rect.height.round() as i64,
            mode,
        }
    }
}

/// Exact rainbow gradient animated rounded-box SVG overlay document (zero text).
pub const OVERLAY_HTML: &str = r##"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body {
    margin: 0;
    padding: 0;
    width: 100%;
    height: 100%;
    overflow: hidden;
    background: transparent;
    pointer-events: none;
    user-select: none;
  }
  #stage {
    position: fixed;
    inset: 0;
    pointer-events: none;
  }
  .spot {
    position: fixed;
    left: 0;
    top: 0;
    pointer-events: none;
    transform-origin: center center;
    will-change: transform, opacity;
  }
  .spot svg {
    display: block;
    width: 100%;
    height: 100%;
    overflow: visible;
  }
  .spot .glow {
    fill: none;
    stroke-width: 8;
    stroke-linecap: round;
    stroke-linejoin: round;
    opacity: 0.45;
    filter: blur(5px);
  }
  .spot .ring {
    fill: none;
    stroke-width: 3;
    stroke-linecap: round;
    stroke-linejoin: round;
  }
  .spot .ripple {
    fill: none;
    stroke-width: 2.2;
    opacity: 0;
    transform-box: fill-box;
    transform-origin: center;
  }
  .spot.is-draw .ring,
  .spot.is-draw .glow {
    animation: kura-draw 420ms cubic-bezier(0.22, 1, 0.36, 1) forwards;
  }
  .spot.is-breathe {
    animation: kura-breathe 950ms ease-in-out infinite;
  }
  .spot.is-click .ripple {
    animation: kura-ripple 560ms cubic-bezier(0.16, 1, 0.3, 1) forwards;
  }
  .spot.is-fade {
    opacity: 0;
    transition: opacity 280ms ease-out;
  }
  @keyframes kura-draw {
    from { stroke-dashoffset: var(--perim); }
    to { stroke-dashoffset: 0; }
  }
  @keyframes kura-breathe {
    0%, 100% { transform: scale(1); }
    50% { transform: scale(1.02); }
  }
  @keyframes kura-ripple {
    0% { opacity: 0.72; transform: scale(1); }
    100% { opacity: 0; transform: scale(1.13); }
  }
</style>
</head>
<body>
<div id="stage"></div>
<script>
(() => {
  const stage = document.getElementById('stage');
  let fadeTimer = null;
  let clearTimer = null;
  let seq = 0;

  window.__kuraSpotlight = ({ x, y, width, height, mode }) => {
    clearTimeout(fadeTimer);
    clearTimeout(clearTimer);
    const pad = 6;
    const w = Math.max(28, Math.round(width) + pad * 2);
    const h = Math.max(24, Math.round(height) + pad * 2);
    const left = Math.round(x) - pad;
    const top = Math.round(y) - pad;
    const rx = Math.min(14, Math.max(8, Math.round(Math.min(w, h) * 0.28)));
    const perim = Math.ceil(2 * (w + h));
    const id = 'kura-rainbow-' + (++seq);

    stage.innerHTML = '';
    const el = document.createElement('div');
    el.className = 'spot is-draw' + (mode === 'click' ? ' is-click' : '');
    el.style.left = left + 'px';
    el.style.top = top + 'px';
    el.style.width = w + 'px';
    el.style.height = h + 'px';
    el.style.setProperty('--perim', String(perim));
    el.innerHTML =
      '<svg viewBox="0 0 ' + w + ' ' + h + '" xmlns="http://www.w3.org/2000/svg">' +
      '<defs>' +
      '<linearGradient id="' + id + '" x1="0%" y1="0%" x2="100%" y2="100%">' +
      '<stop offset="0%" stop-color="#38bdf8">' +
      '<animate attributeName="stop-color" values="#38bdf8;#818cf8;#e879f9;#fb7185;#f59e0b;#34d399;#38bdf8" dur="2s" repeatCount="indefinite"/></stop>' +
      '<stop offset="50%" stop-color="#a855f7">' +
      '<animate attributeName="stop-color" values="#a855f7;#ec4899;#f59e0b;#34d399;#38bdf8;#818cf8;#a855f7" dur="2s" repeatCount="indefinite"/></stop>' +
      '<stop offset="100%" stop-color="#34d399">' +
      '<animate attributeName="stop-color" values="#34d399;#38bdf8;#818cf8;#e879f9;#fb7185;#f59e0b;#34d399" dur="2s" repeatCount="indefinite"/></stop>' +
      '</linearGradient>' +
      '</defs>' +
      '<rect class="glow" x="1.5" y="1.5" width="' + (w - 3) + '" height="' + (h - 3) + '" rx="' + rx + '" ry="' + rx + '" stroke="url(#' + id + ')" stroke-dasharray="' + perim + '" stroke-dashoffset="' + perim + '"/>' +
      '<rect class="ring" x="1.5" y="1.5" width="' + (w - 3) + '" height="' + (h - 3) + '" rx="' + rx + '" ry="' + rx + '" stroke="url(#' + id + ')" stroke-dasharray="' + perim + '" stroke-dashoffset="' + perim + '"/>' +
      '<rect class="ripple" x="1.5" y="1.5" width="' + (w - 3) + '" height="' + (h - 3) + '" rx="' + rx + '" ry="' + rx + '" stroke="url(#' + id + ')"/>' +
      '</svg>';
    stage.appendChild(el);
    setTimeout(() => el.classList.add('is-breathe'), 420);
    const hold = mode === 'click' ? 1300 : 950;
    fadeTimer = setTimeout(() => el.classList.add('is-fade'), hold);
    clearTimer = setTimeout(() => { stage.innerHTML = ''; }, hold + 300);
  };
  window.__kuraSpotlightClear = () => {
    clearTimeout(fadeTimer);
    clearTimeout(clearTimer);
    stage.innerHTML = '';
  };
})();
</script>
</body>
</html>"##;

/// Build the JS call driving `window.__kuraSpotlight`.
pub fn spotlight_call_js(rect: SpotlightRect, mode: SpotlightAnimation) -> String {
    let payload = SpotlightPayload::from_rect(rect, mode);
    let json = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into());
    format!("window.__kuraSpotlight?.({json})")
}

/// JS call clearing any visible spotlight animation.
pub const SPOTLIGHT_CLEAR_JS: &str = "window.__kuraSpotlightClear?.()";

/// Host overlay event emitted by a `SpotlightController`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SpotlightEvent {
    Highlight {
        rect: SpotlightRect,
        mode: SpotlightAnimation,
    },
    Clear,
    UpdateViewport {
        visible: bool,
        bounds: SpotlightRect,
    },
}

/// Platform-agnostic overlay controller implemented by the desktop shell (`spotlight_win.rs`)
/// or event-forwarding/test adapters.
pub trait SpotlightController: Send + Sync {
    fn highlight(&self, rect: SpotlightRect, mode: SpotlightAnimation);
    fn clear(&self);
    fn update_viewport(&self, visible: bool, bounds: SpotlightRect);
}

/// No-op controller for headless CLI and automated tests.
#[derive(Debug, Default)]
pub struct NoopSpotlightController;

impl SpotlightController for NoopSpotlightController {
    fn highlight(&self, _rect: SpotlightRect, _mode: SpotlightAnimation) {}
    fn clear(&self) {}
    fn update_viewport(&self, _visible: bool, _bounds: SpotlightRect) {}
}

#[derive(Debug, Default)]
struct PrewarmInner {
    enabled: bool,
    visible: bool,
    ready: bool,
    bounds: Option<SpotlightRect>,
    pending: Option<(SpotlightRect, SpotlightAnimation)>,
}

/// Pre-warming state machine mirroring `ActionSpotlight`'s `ready` / `pending` queue in
/// `desktop/action-spotlight.cjs`. Holds the latest highlight until the transparent overlay
/// webview finishes loading, then flushes it once `mark_ready()` is called.
#[derive(Clone)]
pub struct PrewarmSpotlightController {
    inner: Arc<Mutex<PrewarmInner>>,
    sink: Arc<dyn Fn(SpotlightEvent) + Send + Sync>,
}

impl PrewarmSpotlightController {
    pub fn new(sink: impl Fn(SpotlightEvent) + Send + Sync + 'static) -> Self {
        Self {
            inner: Arc::new(Mutex::new(PrewarmInner {
                enabled: true,
                visible: false,
                ready: false,
                bounds: None,
                pending: None,
            })),
            sink: Arc::new(sink),
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.enabled = enabled;
        if !enabled {
            g.pending = None;
            drop(g);
            (self.sink)(SpotlightEvent::Clear);
        }
    }

    /// Mark the overlay webview as loaded and flush any queued highlight.
    pub fn mark_ready(&self) {
        let flushed = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.ready = true;
            if g.enabled && g.visible {
                g.pending.take()
            } else {
                g.pending = None;
                None
            }
        };
        if let Some((rect, mode)) = flushed {
            (self.sink)(SpotlightEvent::Highlight { rect, mode });
        }
    }

    /// Mark overlay as destroyed/reloading so future calls queue until `mark_ready()`.
    pub fn mark_unready(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.ready = false;
        g.pending = None;
    }
}

impl SpotlightController for PrewarmSpotlightController {
    fn highlight(&self, rect: SpotlightRect, mode: SpotlightAnimation) {
        let should_emit = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let has_area = g
                .bounds
                .map(|b| b.width > 0.0 && b.height > 0.0)
                .unwrap_or(true);
            if !g.enabled || !g.visible || !has_area {
                return;
            }
            if !g.ready {
                g.pending = Some((rect, mode));
                return;
            }
            true
        };
        if should_emit {
            (self.sink)(SpotlightEvent::Highlight { rect, mode });
        }
    }

    fn clear(&self) {
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.pending = None;
        }
        (self.sink)(SpotlightEvent::Clear);
    }

    fn update_viewport(&self, visible: bool, bounds: SpotlightRect) {
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.visible = visible;
            g.bounds = Some(bounds);
            if !visible || bounds.width <= 0.0 || bounds.height <= 0.0 {
                g.pending = None;
            }
        }
        (self.sink)(SpotlightEvent::UpdateViewport { visible, bounds });
    }
}

pub(crate) fn forward_spotlight(
    ctrl: &dyn SpotlightController,
    mode: kura_types::traits::SpotlightMode,
    rect: Option<kura_types::traits::Rect>,
    point: Option<(f64, f64)>,
) {
    use kura_types::traits::SpotlightMode;
    let anim = match mode {
        SpotlightMode::Clear | SpotlightMode::Idle => return ctrl.clear(),
        SpotlightMode::Click | SpotlightMode::Pulse => SpotlightAnimation::Click,
        SpotlightMode::Target => SpotlightAnimation::Hover,
    };
    let bounds = rect
        .map(|r| SpotlightRect { x: r.x, y: r.y, width: r.width, height: r.height })
        .or_else(|| point.map(|(x, y)| SpotlightRect { x: x - 18.0, y: y - 18.0, width: 36.0, height: 36.0 }));
    if let Some(b) = bounds {
        ctrl.highlight(b, anim);
    }
}
