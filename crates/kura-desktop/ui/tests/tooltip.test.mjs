import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import {
  TOOLTIP_HANDOFF_WINDOW_MS,
  TOOLTIP_OPEN_DELAY_MS,
  TOOLTIP_VIEWPORT_PAD,
  computeTooltipPosition,
  resolveTooltipDelay,
  resolveTooltipSpec,
} from "../modules/tooltip.js";
import { toggleActionMeta } from "../modules/accounts.js";

const UI_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

function walkUiFiles(dir, out = []) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      if (entry.name === "tests") continue;
      walkUiFiles(full, out);
    } else if (/\.(js|mjs|html)$/.test(entry.name)) {
      out.push(full);
    }
  }
  return out;
}

test("resolveTooltipDelay enforces 220ms cold start and 0ms instant handoff within 300ms", () => {
  assert.equal(resolveTooltipDelay({ isOpen: false, lastClosedAt: 0, now: 10_000 }), TOOLTIP_OPEN_DELAY_MS);
  assert.equal(resolveTooltipDelay({ isOpen: true, lastClosedAt: 0, now: 10_000 }), 0);

  for (const elapsed of [0, 1, 50, 150, TOOLTIP_HANDOFF_WINDOW_MS]) {
    assert.equal(
      resolveTooltipDelay({ isOpen: false, lastClosedAt: 10_000, now: 10_000 + elapsed }),
      0,
      `elapsed=${elapsed}ms should hand off instantaneously`,
    );
  }
  for (const elapsed of [TOOLTIP_HANDOFF_WINDOW_MS + 1, 500, 5000]) {
    assert.equal(
      resolveTooltipDelay({ isOpen: false, lastClosedAt: 10_000, now: 10_000 + elapsed }),
      TOOLTIP_OPEN_DELAY_MS,
      `elapsed=${elapsed}ms should cool back down to ${TOOLTIP_OPEN_DELAY_MS}ms`,
    );
  }
  // Clock skew / negative elapsed never falsely triggers 0ms handoff
  assert.equal(resolveTooltipDelay({ isOpen: false, lastClosedAt: 10_000, now: 9_999 }), TOOLTIP_OPEN_DELAY_MS);
});

test("computeTooltipPosition auto-flips at viewport edges and always clamps within padding", () => {
  const vp = { width: 1280, height: 800 };
  const tip = { width: 140, height: 26 };

  // Topbar icon near top-right (close button): preferred top flips to bottom and clamps horizontally
  const topRight = { left: 1244, right: 1276, top: 4, bottom: 34, width: 32, height: 30 };
  const posTR = computeTooltipPosition(topRight, tip, vp, "top");
  assert.equal(posTR.side, "bottom");
  assert.ok(posTR.x >= TOOLTIP_VIEWPORT_PAD && posTR.x + tip.width <= vp.width - TOOLTIP_VIEWPORT_PAD);
  assert.ok(posTR.y >= TOOLTIP_VIEWPORT_PAD && posTR.y + tip.height <= vp.height - TOOLTIP_VIEWPORT_PAD);

  // Collapsed sidebar icon at left edge: stays on right
  const leftNav = { left: 8, right: 48, top: 96, bottom: 132, width: 40, height: 36 };
  const posLeft = computeTooltipPosition(leftNav, { width: 88, height: 26 }, vp, "right");
  assert.equal(posLeft.side, "right");
  assert.equal(posLeft.x, 48 + 6);

  // Exhaustive grid property test across corners, edges, viewports, and all 4 preferred sides
  const viewports = [
    { width: 640, height: 480 },
    { width: 1024, height: 768 },
    { width: 1440, height: 900 },
  ];
  const sides = ["top", "bottom", "left", "right"];
  for (const v of viewports) {
    for (const side of sides) {
      for (const rx of [0, 0.02, 0.25, 0.5, 0.95, 0.99]) {
        for (const ry of [0, 0.02, 0.5, 0.96, 0.99]) {
          const ax = Math.round(rx * (v.width - 28));
          const ay = Math.round(ry * (v.height - 28));
          const anchor = { left: ax, right: ax + 28, top: ay, bottom: ay + 28, width: 28, height: 28 };
          const out = computeTooltipPosition(anchor, tip, v, side);
          assert.ok(out.x >= TOOLTIP_VIEWPORT_PAD, `x=${out.x} clipped left for ${side} @ (${ax},${ay})`);
          assert.ok(out.y >= TOOLTIP_VIEWPORT_PAD, `y=${out.y} clipped top for ${side} @ (${ax},${ay})`);
          assert.ok(
            out.x + tip.width <= v.width - TOOLTIP_VIEWPORT_PAD,
            `x+w=${out.x + tip.width} clipped right for ${side} @ (${ax},${ay})`,
          );
          assert.ok(
            out.y + tip.height <= v.height - TOOLTIP_VIEWPORT_PAD,
            `y+h=${out.y + tip.height} clipped bottom for ${side} @ (${ax},${ay})`,
          );
        }
      }
    }
  }
});

test("resolveTooltipSpec enforces overflow and collapsed-sidebar gates and sanitizes attributes", () => {
  // Non-overflowing element stays silent
  assert.equal(
    resolveTooltipSpec({
      dataset: { tipWhen: "overflow", tip: "完整来源信息" },
      scrollWidth: 120,
      clientWidth: 120,
      textContent: "完整来源信息",
    }),
    null,
  );
  // Overflowing element surfaces full text (even if data-tip omitted)
  const truncated = resolveTooltipSpec({
    dataset: { tipWhen: "overflow" },
    scrollWidth: 260,
    clientWidth: 120,
    textContent: "来源：chrome.exe 跨窗口拾取 (store_boss_primary_profile)",
  });
  assert.ok(truncated);
  assert.equal(truncated.text, "来源：chrome.exe 跨窗口拾取 (store_boss_primary_profile)");
  assert.equal(truncated.multiline, true);

  // Collapsed sidebar gate: silent when expanded, active when collapsed or responsive narrow rail
  const expandedNav = {
    dataset: { tip: "账号工作台", tipSide: "right", tipWhen: "collapsed" },
    closest: () => null,
    querySelector: () => ({ offsetWidth: 80, offsetHeight: 18 }),
  };
  assert.equal(resolveTooltipSpec(expandedNav), null);

  const collapsedNav = {
    dataset: { tip: "账号工作台", tipSide: "right", tipWhen: "collapsed" },
    closest: (sel) => (sel === ".sidebar.collapsed" ? {} : null),
  };
  assert.deepEqual(resolveTooltipSpec(collapsedNav), {
    text: "账号工作台",
    kbd: "",
    side: "right",
    tone: "default",
    multiline: false,
  });

  const responsiveNarrowNav = {
    dataset: { tip: "全局策略模板", tipSide: "right", tipWhen: "collapsed" },
    closest: () => null,
    querySelector: () => ({ offsetWidth: 0, offsetHeight: 0 }),
  };
  assert.equal(resolveTooltipSpec(responsiveNarrowNav)?.text, "全局策略模板");

  // Unknown side/tone fall back to safe defaults; kbd preserved
  const kbdSpec = resolveTooltipSpec({
    dataset: { tip: "全局命令面板", tipKbd: "Ctrl+K", tipSide: "diagonal", tipTone: "purple" },
  });
  assert.deepEqual(kbdSpec, {
    text: "全局命令面板",
    kbd: "Ctrl+K",
    side: "top",
    tone: "default",
    multiline: false,
  });
});

test("toggleActionMeta returns accurate context-aware copy for every card state", () => {
  assert.deepEqual(toggleActionMeta({ status: "login_required", active: false, paused: false }), {
    icon: "play",
    tip: "需先登录 · 点击打开扫码视口",
    tone: "warn",
    active: false,
  });
  assert.deepEqual(toggleActionMeta({ status: "idle", active: false, paused: false }), {
    icon: "play",
    tip: "开始自动投递",
    tone: "",
    active: false,
  });
  assert.deepEqual(toggleActionMeta({ status: "running", active: true, paused: false }), {
    icon: "pause",
    tip: "暂停投递任务",
    tone: "",
    active: true,
  });
  assert.deepEqual(toggleActionMeta({ status: "paused", active: true, paused: true }), {
    icon: "play",
    tip: "继续投递任务",
    tone: "",
    active: false,
  });
});

test("static UI invariant: zero native HTML title attributes or .title DOM assignments remain", () => {
  const violations = [];
  for (const file of walkUiFiles(UI_ROOT)) {
    const rel = path.relative(UI_ROOT, file);
    const lines = fs.readFileSync(file, "utf8").split(/\r?\n/);
    lines.forEach((line, idx) => {
      // Match HTML attribute ` title="..."` or ` title='...'` (ignoring JS destructuring `{ title = "" }`)
      if (/<[^>]*\btitle\s*=\s*["']/.test(line) || /\bdata-[^\n]*\btitle\s*=\s*["']/.test(line)) {
        violations.push(`${rel}:${idx + 1}: native HTML title attribute -> ${line.trim()}`);
      }
      if (/\.\btitle\s*=[^=]/.test(line)) {
        violations.push(`${rel}:${idx + 1}: DOM .title assignment -> ${line.trim()}`);
      }
    });
  }
  assert.deepEqual(violations, [], `Found forbidden native title usages:\n${violations.join("\n")}`);
});
