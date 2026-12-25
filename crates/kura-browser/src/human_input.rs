//! Human-like mouse trajectory and timing generator.
//!
//! Ported with exact math parity from `desktop/human-input.cjs`:
//! - Cubic Bézier curve with single-sided wrist bow up to `min(0.35 * dist, 120)` px.
//! - Quadratic ease-in-out timing curve.
//! - 6–28 steps scaled by `round(distance / 22)`.
//! - Total duration 160–650 ms (scaled from `140 + distance * 0.55`) jittered by ±15%.
//! - Pure coordinate/timing generation; dispatches no events.

use serde::{Deserialize, Serialize};

/// 2D point in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// One step along a human-like pointer path.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MouseStep {
    pub x: f64,
    pub y: f64,
    /// Delay to wait after dispatching `mouseMoved` at `(x, y)`, in milliseconds.
    pub wait_ms: f64,
}

/// Uniform sample in `[low, high)` using caller-supplied `[0, 1)` generator.
pub fn between_with<F: FnMut() -> f64>(low: f64, high: f64, mut random: F) -> f64 {
    low + random() * (high - low)
}

/// Uniform sample in `[low, high)` using thread-local RNG.
pub fn between(low: f64, high: f64) -> f64 {
    between_with(low, high, rand::random::<f64>)
}

/// Quadratic ease-in-out curve on `[0, 1]`.
pub fn ease_in_out(t: f64) -> f64 {
    if t < 0.5 {
        2.0 * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(2) / 2.0
    }
}

#[inline]
fn cubic_bezier(a: f64, b: f64, c: f64, d: f64, t: f64) -> f64 {
    let u = 1.0 - t;
    u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d
}

/// Generate a cubic Bézier pointer trajectory from `from` to `to` using a deterministic
/// or custom RNG returning values in `[0.0, 1.0)`.
pub fn mouse_path_with<F: FnMut() -> f64>(from: Point, to: Point, mut random: F) -> Vec<MouseStep> {
    let dx = to.x - from.x;
    let dy = to.y - from.y;
    let distance = dx.hypot(dy);
    if distance < 3.0 {
        return vec![MouseStep {
            x: to.x,
            y: to.y,
            wait_ms: 0.0,
        }];
    }

    let steps = (distance / 22.0).round().clamp(6.0, 28.0) as usize;
    let base_duration = (140.0 + distance * 0.55).clamp(160.0, 650.0);
    let duration = base_duration * between_with(0.85, 1.15, &mut random);

    // Both control points bow to the same side, like a wrist turning.
    let bow = between_with(-0.5, 0.5, &mut random) * (distance * 0.35).min(120.0);
    let nx = -dy / distance;
    let ny = dx / distance;
    let c1 = Point::new(from.x + dx * 0.3 + nx * bow, from.y + dy * 0.3 + ny * bow);
    let c2 = Point::new(
        from.x + dx * 0.7 + nx * bow * 0.6,
        from.y + dy * 0.7 + ny * bow * 0.6,
    );

    let wait_ms = duration / steps as f64;
    let mut points = Vec::with_capacity(steps);
    for i in 1..=steps {
        let t = ease_in_out(i as f64 / steps as f64);
        if i == steps {
            points.push(MouseStep {
                x: to.x,
                y: to.y,
                wait_ms,
            });
        } else {
            points.push(MouseStep {
                x: cubic_bezier(from.x, c1.x, c2.x, to.x, t).round(),
                y: cubic_bezier(from.y, c1.y, c2.y, to.y, t).round(),
                wait_ms,
            });
        }
    }
    points
}

/// Generate a cubic Bézier pointer trajectory from `from` to `to` using thread-local RNG.
pub fn mouse_path(from: Point, to: Point) -> Vec<MouseStep> {
    mouse_path_with(from, to, rand::random::<f64>)
}

/// Choose a realistic starting point inside the viewport bounds when no prior pointer
/// position is recorded for a page (parity with `browser.cjs` `humanInput`).
pub fn initial_pointer_with<F: FnMut() -> f64>(
    target: Point,
    viewport_width: f64,
    viewport_height: f64,
    zoom: f64,
    mut random: F,
) -> Point {
    let safe_zoom = if zoom.is_finite() && zoom > 0.0 {
        zoom
    } else {
        1.0
    };
    let inside = |value: f64, size: f64| -> f64 {
        let max_coord = (size / safe_zoom - 4.0).max(4.0);
        value.clamp(4.0, max_coord)
    };
    Point::new(
        inside(target.x + between_with(-240.0, 240.0, &mut random), viewport_width),
        inside(target.y + between_with(80.0, 260.0, &mut random), viewport_height),
    )
}

/// Choose a realistic initial pointer point using thread-local RNG.
pub fn initial_pointer(
    target: Point,
    viewport_width: f64,
    viewport_height: f64,
    zoom: f64,
) -> Point {
    initial_pointer_with(target, viewport_width, viewport_height, zoom, rand::random::<f64>)
}

/// Random pre-click hover settle delay in ms (parity with `between(40, 120)`).
pub fn hover_settle_ms() -> f64 {
    between(40.0, 120.0)
}

/// Random button hold duration in ms (parity with `between(50, 130)`).
pub fn press_hold_ms() -> f64 {
    between(50.0, 130.0)
}

/// Random delay between wheel ticks in ms (parity with `between(60, 180)`).
pub fn wheel_tick_wait_ms() -> f64 {
    between(60.0, 180.0)
}
