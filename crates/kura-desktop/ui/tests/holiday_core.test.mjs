import test from "node:test";
import assert from "node:assert/strict";
import {
  HIGH_LOAD_ACCOUNT_THRESHOLD,
  HOLIDAY_MODES,
  HOLIDAY_THEMES,
  MAX_PARTICLES_CAP,
  MAX_SNOW_HEIGHT,
  THEME_PARTICLE_BUDGETS,
  createSnowHeightfield,
  depositSnowFlake,
  normalizeHolidayMode,
  relaxSnowHeightfield,
  resolveCalendarHoliday,
  resolveHolidayState,
} from "../modules/holiday_core.js";

const localDate = (y, m, d) => new Date(y, m - 1, d, 12, 0, 0);

test("normalizeHolidayMode falls back to auto on invalid/garbage input", () => {
  for (const good of HOLIDAY_MODES) assert.equal(normalizeHolidayMode(good), good);
  assert.equal(normalizeHolidayMode("CHRISTMAS "), "christmas");
  for (const bad of ["", null, undefined, 123, {}, "halloween", "__proto__", "constructor"]) {
    assert.equal(normalizeHolidayMode(bad), "auto");
  }
});

test("resolveCalendarHoliday covers exact Christmas and New Year boundaries", () => {
  assert.equal(resolveCalendarHoliday(localDate(2026, 12, 22)), "none");
  assert.equal(resolveCalendarHoliday(localDate(2026, 12, 23)), "christmas");
  assert.equal(resolveCalendarHoliday(localDate(2026, 12, 25)), "christmas");
  assert.equal(resolveCalendarHoliday(localDate(2026, 12, 26)), "christmas");
  assert.equal(resolveCalendarHoliday(localDate(2026, 12, 27)), "none");

  assert.equal(resolveCalendarHoliday(localDate(2026, 12, 30)), "none");
  assert.equal(resolveCalendarHoliday(localDate(2026, 12, 31)), "new_year");
  assert.equal(resolveCalendarHoliday(localDate(2027, 1, 1)), "new_year");
  assert.equal(resolveCalendarHoliday(localDate(2027, 1, 3)), "new_year");
  assert.equal(resolveCalendarHoliday(localDate(2027, 1, 4)), "none");
});

test("resolveCalendarHoliday covers Spring Festival windows 2025-2030 including leap year 2028", () => {
  const expected = [
    [2025, 1, 27, 1, 28, 2, 4, 2, 5],
    [2026, 2, 15, 2, 16, 2, 23, 2, 24],
    [2027, 2, 4, 2, 5, 2, 12, 2, 13],
    [2028, 1, 24, 1, 25, 2, 1, 2, 2],
    [2029, 2, 11, 2, 12, 2, 19, 2, 20],
    [2030, 2, 1, 2, 2, 2, 9, 2, 10],
  ];
  for (const [y, bm, bd, sm, sd, em, ed, am, ad] of expected) {
    assert.equal(resolveCalendarHoliday(localDate(y, bm, bd)), "none", `before ${y}`);
    assert.equal(resolveCalendarHoliday(localDate(y, sm, sd)), "new_year", `start ${y}`);
    assert.equal(resolveCalendarHoliday(localDate(y, em, ed)), "new_year", `end ${y}`);
    assert.equal(resolveCalendarHoliday(localDate(y, am, ad)), "none", `after ${y}`);
  }
  assert.equal(resolveCalendarHoliday(localDate(2028, 2, 29)), "none");
});

test("resolveHolidayState enforces theme budgets and throttling invariants", () => {
  const xmas = resolveHolidayState({ mode: "christmas", date: localDate(2026, 12, 25), runningAccountCount: 0 });
  assert.equal(xmas.themeId, "christmas");
  assert.equal(xmas.particleBudget, 30);
  assert.ok(xmas.particleBudget <= MAX_PARTICLES_CAP);

  const ny = resolveHolidayState({ mode: "new_year", date: localDate(2026, 6, 1), runningAccountCount: 0 });
  assert.equal(ny.themeId, "new_year");
  assert.equal(ny.particleBudget, 26);
  assert.ok(ny.particleBudget <= MAX_PARTICLES_CAP);
  assert.equal(THEME_PARTICLE_BUDGETS.christmas, 30);
  assert.equal(THEME_PARTICLE_BUDGETS.new_year, 26);

  assert.equal(resolveHolidayState({ mode: "off", date: localDate(2026, 12, 25) }).shouldLoadModule, false);
  assert.equal(resolveHolidayState({ mode: "christmas", reducedMotion: true, windowFocused: false }).throttleReason, "reduced_motion");
  assert.equal(resolveHolidayState({ mode: "new_year", pageVisible: false, windowFocused: false }).throttleReason, "hidden");
  assert.equal(resolveHolidayState({ mode: "new_year", windowFocused: false }).throttleReason, "unfocused");
  assert.equal(resolveHolidayState({ mode: "christmas", runningAccountCount: HIGH_LOAD_ACCOUNT_THRESHOLD }).throttleReason, "high_load");
  assert.equal(resolveHolidayState({ mode: "christmas", runningAccountCount: HIGH_LOAD_ACCOUNT_THRESHOLD }).particleBudget, 0);
});

test("property test: all 2,191 days of 2025-2030 x throttling matrix preserve invariants", () => {
  let dayCount = 0;
  const cursor = new Date(2025, 0, 1, 12, 0, 0);
  const end = new Date(2030, 11, 31, 12, 0, 0);
  const modes = [...HOLIDAY_MODES, "invalid"];

  while (cursor <= end) {
    dayCount++;
    for (const mode of modes) {
      const s = resolveHolidayState({ mode, date: cursor, reducedMotion: false, windowFocused: true, pageVisible: true, runningAccountCount: 0 });
      assert.ok(Object.isFrozen(s));
      assert.ok(HOLIDAY_MODES.includes(s.mode));
      assert.ok(HOLIDAY_THEMES.includes(s.themeId));
      if (s.themeId === "none") {
        assert.equal(s.shouldLoadModule, false);
        assert.equal(s.renderMotion, false);
        assert.equal(s.particleBudget, 0);
      } else {
        assert.equal(s.shouldLoadModule, true);
        assert.equal(s.renderMotion, true);
        assert.ok(s.particleBudget >= 1 && s.particleBudget <= MAX_PARTICLES_CAP);
      }
      const t = resolveHolidayState({
        mode,
        date: cursor,
        windowFocused: dayCount % 2 === 0,
        pageVisible: dayCount % 3 !== 0,
        runningAccountCount: dayCount % 5 === 0 ? 2 : 0,
      });
      if (!t.renderMotion) assert.equal(t.particleBudget, 0);
    }
    cursor.setDate(cursor.getDate() + 1);
  }
  assert.equal(dayCount, 2191);
});

test("property test: snow heightfield survives 1,000 random depositions, edge landings & extreme dt", () => {
  const heights = createSnowHeightfield(48);
  assert.ok(heights instanceof Float32Array);
  assert.equal(heights.length, 48);
  assert.equal(heights[0], 0);
  assert.equal(heights[heights.length - 1], 0);
  for (const h of heights) {
    assert.ok(Number.isFinite(h) && h >= 0 && h <= MAX_SNOW_HEIGHT);
  }

  // Deterministic PRNG for reproducible fuzz
  let seed = 0x5f3759df;
  const rand = () => {
    seed = (seed * 1664525 + 1013904223) >>> 0;
    return seed / 0x100000000;
  };

  for (let i = 0; i < 1000; i++) {
    const x = i % 11 === 0 ? 0 : i % 13 === 0 ? 1 : i % 17 === 0 ? NaN : rand();
    const amt = i % 19 === 0 ? 999 : i % 23 === 0 ? -5 : rand() * 0.7;
    depositSnowFlake(heights, x, amt);
    if (i % 5 === 0) {
      const dt = i % 25 === 0 ? 10 : i % 30 === 0 ? -1 : i % 35 === 0 ? Infinity : 0.016;
      relaxSnowHeightfield(heights, dt);
    }
    assert.equal(heights[0], 0, `left taper at step ${i}`);
    assert.equal(heights[heights.length - 1], 0, `right taper at step ${i}`);
    for (let j = 0; j < heights.length; j++) {
      assert.ok(Number.isFinite(heights[j]), `finite at ${i}:${j}`);
      assert.ok(heights[j] >= 0 && heights[j] <= MAX_SNOW_HEIGHT, `bounded at ${i}:${j}: ${heights[j]}`);
    }
  }
  // Confirm interior snow genuinely accumulated above zero
  const mid = heights[Math.floor(heights.length / 2)];
  assert.ok(mid > 0.5 && mid <= MAX_SNOW_HEIGHT);
});
