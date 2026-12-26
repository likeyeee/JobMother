import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { fileURLToPath } from "node:url";

import {
  VALID_LOGIN_STATES,
  applyLoginStateToCard,
  createStore,
  formatEta,
  normalizeCard,
  normalizeCardStatus,
  normalizeLoginState,
  resolveOpenPreviewPlan,
} from "../modules/store.js";
import { renderAccountsPage } from "../modules/accounts.js";
import { renderPreviewDrawer } from "../modules/preview_drawer.js";

const __dirname = path.dirname(fileURLToPath(import.meta.url));

test("normalizeLoginState locks out illegal values and never defaults missing state to signed-out", () => {
  assert.equal(normalizeLoginState("authenticated"), "authenticated");
  assert.equal(normalizeLoginState(" signed-out "), "signed-out");
  assert.equal(normalizeLoginState("VERIFICATION"), "verification");
  assert.equal(normalizeLoginState("unknown"), "unknown");
  assert.equal(normalizeLoginState(undefined, true), "authenticated");
  assert.equal(normalizeLoginState(undefined, false), "signed-out");

  // Property check: missing or garbage values MUST NEVER become signed-out.
  const garbage = [undefined, null, "", "   ", "logged_in", "ok", "pending", 0, 1, {}, [], NaN];
  for (const raw of garbage) {
    const res = normalizeLoginState(raw);
    assert.ok(VALID_LOGIN_STATES.has(res), `unexpected state ${res} for ${String(raw)}`);
    assert.equal(res, "unknown", `missing/garbage (${String(raw)}) must become unknown, not signed-out`);
  }
});

test("authenticated account never renders as 待登录 or 待扫码 and supports live transition", () => {
  const store = createStore();
  const card = normalizeCard({
    id: "boss-1",
    alias: "BOSS直聘",
    platform: "boss",
    status: "idle",
    loginState: "signed-out",
    progress: { target: 5, sent: 0, scanned: 0, matched: 0 },
  });
  store.accounts.set(card.id, card);
  store.accountOrder = [card.id];
  store.previewAccountId = card.id;

  // Before login: card shows 待扫码, drawer shows 待登录.
  assert.equal(card.status, "login_required");
  assert.equal(formatEta(card), "待扫码登录");
  assert.match(renderAccountsPage(store), /待扫码/);
  assert.match(renderPreviewDrawer(store), /待登录/);

  // Live login confirmation flips card and drawer immediately.
  assert.equal(applyLoginStateToCard(card, "authenticated"), true);
  assert.equal(card.loginState, "authenticated");
  assert.equal(card.status, "idle");
  assert.equal(formatEta(card), "未运行");

  const pageHtml = renderAccountsPage(store);
  assert.doesNotMatch(pageHtml, /<span class="ac-pill warn" data-slot="pill">待扫码<\/span>/);
  assert.match(pageHtml, /<span class="ac-pill muted" data-slot="pill">空闲<\/span>/);
  assert.match(pageHtml, /data-check-login-all/);
  assert.match(pageHtml, /data-acct-check-login="boss-1"/);

  const drawerHtml = renderPreviewDrawer(store);
  assert.match(drawerHtml, /data-pv-login-pill>已登录<\/span>/);
  assert.doesNotMatch(drawerHtml, /data-pv-login-pill>待登录<\/span>/);
  assert.match(drawerHtml, /data-pv-check-login="boss-1"/);
});

test("property test: normalizeCardStatus matrix preserves priority invariants", () => {
  const rawStatuses = ["idle", "running", "paused", "resting", "completed", "failed", "needs_attention"];
  const logins = ["authenticated", "signed-out", "verification", "unknown"];
  for (const raw of rawStatuses) {
    for (const login of logins) {
      for (const active of [false, true]) {
        for (const paused of [false, true]) {
          const st = normalizeCardStatus(raw, login, active, paused);
          if (login === "authenticated") {
            assert.notEqual(st, "login_required", `authenticated account must never be login_required (${raw})`);
          }
          if (login === "unknown") {
            assert.notEqual(st, "login_required", `unknown state must never falsely show 待扫码 (${raw})`);
          }
          if (!paused && raw !== "paused" && raw !== "resting" && login === "verification") {
            assert.equal(st, "needs_attention");
          }
        }
      }
    }
  }
});

function extractGuardProbeJs(platform) {
  const guardPath = path.resolve(__dirname, "../../../kura-browser/src/guard.rs");
  const src = fs.readFileSync(guardPath, "utf8");
  const re = new RegExp(`"${platform}" => Some\\(\\s*r#"([\\s\\S]*?)"#\\.into\\(\\)`, "m");
  const match = src.match(re);
  assert.ok(match, `failed to extract login_state_js for ${platform} from guard.rs`);
  return match[1];
}

function runProbeInMockDom(script, { protocol = "https:", hostname, pathname = "/", selectors = {} }) {
  const makeNode = (def) => ({
    innerText: def.text ?? "",
    textContent: def.text ?? "",
    getClientRects: () => (def.hidden ? [] : [{ width: 40, height: 20 }]),
    querySelector: (s) => (def.children?.[s] ? makeNode(def.children[s]) : null),
    _style: { visibility: def.visibility ?? "visible", display: def.display ?? "block" },
  });
  const ctx = {
    location: { protocol, hostname, pathname },
    getComputedStyle: (el) => el._style,
    document: {
      querySelectorAll: (sel) => {
        const hits = [];
        for (const [key, list] of Object.entries(selectors)) {
          if (sel.includes(key)) hits.push(...list.map(makeNode));
        }
        return hits;
      },
    },
  };
  return vm.runInNewContext(script, ctx);
}

test("BOSS guard.rs probe script accurately detects logged-in homepage, jobs page, login page, captcha, and loading shell", () => {
  const bossScript = extractGuardProbeJs("boss");

  // Exact scenario from user's screenshot: logged in on BOSS homepage (消息/简历/热心市... avatar).
  assert.equal(
    runProbeInMockDom(bossScript, {
      hostname: "www.zhipin.com",
      pathname: "/quanzhou/",
      selectors: {
        ".nav-figure": [{ text: "热心市民", children: { img: {} } }],
        "/web/geek/chat": [{ text: "消息" }],
        "/web/geek/resume": [{ text: "简历" }],
      },
    }),
    "authenticated",
  );

  // Logged in on /web/geek/jobs with profile link.
  assert.equal(
    runProbeInMockDom(bossScript, {
      hostname: "www.zhipin.com",
      pathname: "/web/geek/jobs",
      selectors: {
        "/web/geek/recommend": [{ text: "张三" }],
      },
    }),
    "authenticated",
  );

  // Explicit QR login page -> signed-out.
  assert.equal(
    runProbeInMockDom(bossScript, {
      hostname: "www.zhipin.com",
      pathname: "/web/user/",
    }),
    "signed-out",
  );

  // Homepage with visible 登录/注册 button -> signed-out.
  assert.equal(
    runProbeInMockDom(bossScript, {
      hostname: "www.zhipin.com",
      pathname: "/",
      selectors: {
        "a.header-login-btn": [{ text: "登录/注册" }],
      },
    }),
    "signed-out",
  );

  // Empty SPA loading shell (header not mounted yet) -> unknown (NEVER falsely signed-out!).
  assert.equal(
    runProbeInMockDom(bossScript, {
      hostname: "www.zhipin.com",
      pathname: "/web/geek/jobs",
      selectors: {},
    }),
    "unknown",
  );

  // Verification / captcha overlay -> verification.
  assert.equal(
    runProbeInMockDom(bossScript, {
      hostname: "www.zhipin.com",
      pathname: "/web/user/safe/verify",
    }),
    "verification",
  );
});

test("resolveOpenPreviewPlan attaches read-only when running/paused instead of triggering blocked navigate", () => {
  // Running task -> attach directly, never navigate!
  assert.deepEqual(
    resolveOpenPreviewPlan({ active: true, paused: false, status: "running", loginState: "authenticated", browser: { tabs: [] } }),
    { mode: "attach", action: null, navLocked: true },
  );
  // Paused task -> attach directly, never navigate!
  assert.deepEqual(
    resolveOpenPreviewPlan({ active: true, paused: true, status: "paused", loginState: "authenticated", browser: { tabs: [] } }),
    { mode: "attach", action: null, navLocked: true },
  );
  // Idle with existing open tab -> attach directly without reloading
  assert.deepEqual(
    resolveOpenPreviewPlan({ active: false, paused: false, status: "idle", loginState: "authenticated", browser: { tabs: [{ id: "t1" }] } }),
    { mode: "attach", action: null, navLocked: false },
  );
  // Idle signed-out with no tab -> navigate to login
  assert.deepEqual(
    resolveOpenPreviewPlan({ active: false, paused: false, status: "login_required", loginState: "signed-out", browser: { tabs: [] } }),
    { mode: "navigate", action: "login", navLocked: false },
  );
  // Idle authenticated with no tab -> navigate to jobs
  assert.deepEqual(
    resolveOpenPreviewPlan({ active: false, paused: false, status: "idle", loginState: "authenticated", browser: { tabs: [] } }),
    { mode: "navigate", action: "jobs", navLocked: false },
  );

  // Preview drawer during running task locks manual nav buttons and keeps 收起至后台 enabled
  const store = createStore();
  const runningCard = normalizeCard({
    id: "boss-1",
    alias: "BOSS直聘",
    platform: "boss",
    status: "running",
    active: true,
    loginState: "authenticated",
  });
  store.accounts.set("boss-1", runningCard);
  store.previewAccountId = "boss-1";
  const html = renderPreviewDrawer(store);
  assert.ok(html.includes("投递中 · 实时监看"), "running preview should display live watch pill");
  assert.ok(html.includes('data-pv-nav="jobs" disabled'), "manual jobs nav must be disabled while running");
  assert.ok(html.includes('data-pv-nav="reload" disabled'), "manual reload must be disabled while running");
  assert.ok(html.includes("data-close-preview"), "collapse button must remain available");
  assert.ok(!/data-close-preview[^>]*disabled/.test(html), "collapse button must never be disabled");
});
