/**
 * Pure headless holiday resolution, throttling, and snow-cap heightfield physics core.
 * ZERO DOM, window, document, or side-effect dependencies.
 */

export const HOLIDAY_MODES = Object.freeze(["auto", "christmas", "new_year", "off"]);
export const HOLIDAY_THEMES = Object.freeze(["none", "christmas", "new_year"]);
export const MAX_PARTICLES_CAP = 35;
const DEFAULT_PARTICLES = 24;
export const HIGH_LOAD_ACCOUNT_THRESHOLD = 2;
export const MAX_SNOW_HEIGHT = 4.4;
// Largest float32 value strictly <= MAX_SNOW_HEIGHT so Float32Array reads never exceed 4.4 in f64.
const MAX_SNOW_F32 = Math.fround(MAX_SNOW_HEIGHT) > MAX_SNOW_HEIGHT
  ? Math.fround(4.399999618530273)
  : Math.fround(MAX_SNOW_HEIGHT);

export const THEME_PARTICLE_BUDGETS = Object.freeze({
  christmas: 30,
  new_year: 26,
});

// Spring Festival Eve through Day 7 (inclusive) lookup table, 2025-2030.
const SPRING_FESTIVAL_WINDOWS = Object.freeze({
  2025: Object.freeze([128, 204]), // 2025-01-28 .. 2025-02-04
  2026: Object.freeze([216, 223]), // 2026-02-16 .. 2026-02-23
  2027: Object.freeze([205, 212]), // 2027-02-05 .. 2027-02-12
  2028: Object.freeze([125, 201]), // 2028-01-25 .. 2028-02-01 (leap year)
  2029: Object.freeze([212, 219]), // 2029-02-12 .. 2029-02-19
  2030: Object.freeze([202, 209]), // 2030-02-02 .. 2030-02-09
});

const clamp = (v, lo, hi) => (v < lo ? lo : v > hi ? hi : v);

function cornerTaper(idx, n) {
  if (idx <= 0 || idx >= n - 1) return 0;
  const edgeBins = Math.min(5, Math.max(2, Math.floor(n * 0.1)));
  const dist = Math.min(idx, n - 1 - idx);
  if (dist >= edgeBins) return 1;
  const t = dist / edgeBins;
  return t * t * (3 - 2 * t); // smoothstep
}

/**
 * Creates a Float32Array snow heightfield initialized with an organic whisper-thin
 * pre-settled frost/powder ridge (0.5-1.5px) tapering to 0 at rounded corners.
 */
export function createSnowHeightfield(bins = 48) {
  const n = Math.max(8, Math.floor(Number(bins) || 48));
  const heights = new Float32Array(n);
  for (let i = 0; i < n; i++) {
    const u = i / (n - 1);
    const wave =
      1.35
      + 0.48 * Math.sin(u * Math.PI * 2.1 + 0.45)
      + 0.28 * Math.sin(u * Math.PI * 5.3 + 1.2)
      + 0.12 * Math.cos(u * Math.PI * 9.0 + 0.3);
    const h = clamp(wave * cornerTaper(i, n), 0, MAX_SNOW_F32);
    heights[i] = Number.isFinite(h) ? h : 0;
  }
  heights[0] = 0;
  heights[n - 1] = 0;
  return heights;
}

/**
 * Deposits Gaussian-weighted snow at normalized horizontal position normX ∈ [0.04, 0.96],
 * blends neighbors softly, clamps strictly to [0, MAX_SNOW_HEIGHT], and keeps corners tapered to 0.
 */
export function depositSnowFlake(heights, normX, amount = 0.34) {
  if (!(heights instanceof Float32Array) || heights.length < 4) return heights;
  const n = heights.length;
  const safeX = Number.isFinite(Number(normX)) ? clamp(Number(normX), 0.04, 0.96) : 0.5;
  const safeAmt = Number.isFinite(Number(amount)) ? clamp(Number(amount), 0, MAX_SNOW_F32) : 0;
  if (safeAmt <= 0) return heights;

  const center = safeX * (n - 1);
  const sigma = Math.max(1.5, n * 0.042);
  const invTwoVar = 1 / (2 * sigma * sigma);

  for (let i = 1; i < n - 1; i++) {
    const dx = i - center;
    if (Math.abs(dx) > sigma * 3.2) continue;
    const w = Math.exp(-dx * dx * invTwoVar);
    const add = safeAmt * w * cornerTaper(i, n);
    const next = heights[i] + add;
    heights[i] = Number.isFinite(next) ? clamp(next, 0, MAX_SNOW_F32) : 0;
  }

  // Light local smoothing pass around impact keeps mounds plush
  const lo = Math.max(1, Math.floor(center - sigma * 3));
  const hi = Math.min(n - 2, Math.ceil(center + sigma * 3));
  const snapshot = new Float32Array(heights);
  for (let i = lo; i <= hi; i++) {
    const avg = (snapshot[i - 1] + snapshot[i] * 2 + snapshot[i + 1]) * 0.25;
    heights[i] = clamp(avg * (cornerTaper(i, n) > 0 ? 1 : 0), 0, MAX_SNOW_F32);
  }
  heights[0] = 0;
  heights[n - 1] = 0;
  return heights;
}

/**
 * Gently relaxes & diffuses the heightfield so snow settles organically without jagged spikes.
 */
export function relaxSnowHeightfield(heights, dtSec) {
  if (!(heights instanceof Float32Array) || heights.length < 4) return heights;
  const rawDt = Number(dtSec);
  const dt = Number.isFinite(rawDt) ? clamp(rawDt, 0, 0.25) : 0;
  if (dt <= 0) {
    heights[0] = 0;
    heights[heights.length - 1] = 0;
    return heights;
  }

  const n = heights.length;
  const diffAlpha = clamp(dt * 0.65, 0, 0.18);
  const meltFactor = clamp(1 - dt * 0.018, 0.9, 1);
  const snap = new Float32Array(heights);

  for (let i = 1; i < n - 1; i++) {
    const cur = Number.isFinite(snap[i]) ? snap[i] : 0;
    const left = Number.isFinite(snap[i - 1]) ? snap[i - 1] : 0;
    const right = Number.isFinite(snap[i + 1]) ? snap[i + 1] : 0;
    const lap = (left + right) * 0.5 - cur;
    const baseline = 0.65 * cornerTaper(i, n);
    let next = (cur + lap * diffAlpha) * meltFactor;
    if (next < baseline) next = baseline;
    heights[i] = clamp(next, 0, MAX_SNOW_F32);
  }
  heights[0] = 0;
  heights[n - 1] = 0;
  return heights;
}

export function normalizeHolidayMode(raw) {
  if (typeof raw !== "string") return "auto";
  const v = raw.trim().toLowerCase();
  return HOLIDAY_MODES.includes(v) ? v : "auto";
}

export function resolveCalendarHoliday(date = new Date()) {
  const d = date instanceof Date && !Number.isNaN(date.getTime()) ? date : new Date();
  const year = d.getFullYear();
  const mmdd = (d.getMonth() + 1) * 100 + d.getDate();

  if (mmdd >= 1223 && mmdd <= 1226) return "christmas";
  if (mmdd >= 1231 || mmdd <= 103) return "new_year";

  const sf = SPRING_FESTIVAL_WINDOWS[year];
  if (sf && mmdd >= sf[0] && mmdd <= sf[1]) return "new_year";

  return "none";
}

export function resolveHolidayState(input = {}) {
  const mode = normalizeHolidayMode(input.mode);
  const date = input.date instanceof Date ? input.date : new Date();
  const reducedMotion = Boolean(input.reducedMotion);
  const windowFocused = input.windowFocused !== false;
  const pageVisible = input.pageVisible !== false;
  const runningAccountCount = Math.max(0, Math.floor(Number(input.runningAccountCount) || 0));

  let themeId = "none";
  if (mode === "christmas") themeId = "christmas";
  else if (mode === "new_year") themeId = "new_year";
  else if (mode === "auto") themeId = resolveCalendarHoliday(date);

  if (themeId === "none") {
    return Object.freeze({
      mode,
      themeId: "none",
      shouldLoadModule: false,
      renderMotion: false,
      throttleReason: "none",
      particleBudget: 0,
    });
  }

  let throttleReason = "";
  if (reducedMotion) throttleReason = "reduced_motion";
  else if (!pageVisible) throttleReason = "hidden";
  else if (!windowFocused) throttleReason = "unfocused";
  else if (runningAccountCount >= HIGH_LOAD_ACCOUNT_THRESHOLD) throttleReason = "high_load";

  if (throttleReason) {
    return Object.freeze({
      mode,
      themeId,
      shouldLoadModule: true,
      renderMotion: false,
      throttleReason,
      particleBudget: 0,
    });
  }

  const rawBudget = THEME_PARTICLE_BUDGETS[themeId] ?? DEFAULT_PARTICLES;
  const budget = Math.max(1, Math.min(MAX_PARTICLES_CAP, rawBudget));
  return Object.freeze({
    mode,
    themeId,
    shouldLoadModule: true,
    renderMotion: true,
    throttleReason: "",
    particleBudget: budget,
  });
}
