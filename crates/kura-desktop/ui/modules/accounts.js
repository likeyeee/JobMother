import { PLATFORMS, PLATFORM_MAP, esc } from "./constants.js";
import { icon } from "./icons.js";
import { countActiveAccounts, formatElapsed, formatEta, visibleAccounts } from "./store.js";

const CARD_STATUS_META = {
  running: { label: "运行中", tone: "ok" },
  paused: { label: "已暂停", tone: "warn" },
  cooldown: { label: "冷却中", tone: "info" },
  login_required: { label: "待扫码", tone: "warn" },
  needs_attention: { label: "待处理", tone: "danger" },
  completed: { label: "已完成", tone: "teal" },
  idle: { label: "空闲", tone: "muted" },
};

const SEGMENTS = 24;
const cardLastText = (c) => c.lastJobTitle || c.lastNote || "待启动任务";
const cardRatioText = (c) => `${c.sent} / ${c.target || "-"}`;

function renderSegBar(pct, status) {
  const filled = Math.round((Math.max(0, Math.min(100, pct)) / 100) * SEGMENTS);
  const cls = status === "danger" || status === "needs_attention" ? "is-danger" : status === "paused" ? "is-paused" : status === "cooldown" ? "is-info" : "";
  let html = "";
  for (let i = 0; i < SEGMENTS; i++) html += `<i class="${i < filled ? `on ${cls}` : ""}"></i>`;
  return html;
}

function renderCardHtml(card, selected, previewOpen, checking = false) {
  const pm = PLATFORM_MAP[card.platform] || PLATFORM_MAP.boss;
  const sm = CARD_STATUS_META[card.status] || CARD_STATUS_META.idle;
  const ovCount = card.overrideKeys?.length || 0;
  const isRunning = card.active && !card.paused;
  const lastTxt = cardLastText(card);
  const actions = [
    ["acct-toggle", isRunning ? "pause" : "play", isRunning ? "暂停投递" : "开始/继续投递", isRunning ? "is-active" : "", false],
    ["acct-preview", "monitor", "打开实时视口预览", previewOpen ? "is-preview" : "", false],
    ["acct-check-login", checking ? "reload" : "shield", checking ? "正在检测登录状态…" : "检测账号登录状态", checking ? "is-active" : "", checking],
    ["acct-config", "sliders", "独立投递配置", "", false],
    ["acct-logs", "terminal", "查看单号运行日志", "", false],
    ["acct-remove", "trash", "移除账号", "danger", false],
  ];

  return `
    <article class="acct-card status-${esc(card.status)} ${previewOpen ? "is-previewed" : ""}" data-account-card="${esc(card.id)}">
      <div class="ac-head">
        <label class="ac-check" title="勾选此账号用于批量操作">
          <input type="checkbox" data-select-account="${esc(card.id)}" ${selected ? "checked" : ""}>
        </label>
        <img class="ac-logo" src="${pm.icon}" alt="" width="24" height="24">
        <div class="ac-ident">
          <strong data-mask title="${esc(card.alias)}">${esc(card.alias)}</strong>
          <small data-mask>${esc(card.note || pm.name)}${ovCount ? ` · ${ovCount}项覆盖` : ""}</small>
        </div>
        <span class="ac-pill ${sm.tone}" data-slot="pill">${sm.label}</span>
      </div>
      <div class="ac-progress">
        <div class="ac-pct-row">
          <strong class="ac-pct num" data-slot="pct">${card.pct}%</strong>
          <span class="ac-pct-sub">${card.mode === "preview" ? "预览" : "投递"}进度</span>
        </div>
        <div class="seg-bar" data-slot="bar" aria-label="投递进度 ${card.pct}%">${renderSegBar(card.pct, card.status)}</div>
        <div class="ac-ratio-row">
          <span class="num" data-slot="ratio">${cardRatioText(card)}</span>
          <span data-slot="eta">${esc(formatEta(card))}</span>
        </div>
      </div>
      <ul class="ac-metrics">
        <li><span class="ac-dot"></span><span>已扫描岗位</span><strong class="num" data-slot="scanned">${card.scanned}</strong></li>
        <li><span class="ac-dot ok"></span><span>匹配并送达</span><strong class="num" data-slot="matchedSent">${card.matched} / ${card.sent}</strong></li>
        <li class="ac-last"><span class="ac-dot subtle"></span><span data-slot="last" data-mask title="${esc(card.lastJobTitle || card.lastNote || "")}">${esc(lastTxt)}</span></li>
      </ul>
      <div class="ac-foot">
        <span class="ac-runtime num" title="运行时长">${icon("clock", 13)} <span data-slot="runtime">${formatElapsed(card.startedAt)}</span></span>
        <div class="ac-actions">
          ${actions.map(([attr, ico, title, cls, spin]) => `<button type="button" class="ac-icon-btn ${cls}" data-${attr}="${esc(card.id)}" title="${title}" ${spin ? "disabled" : ""}>${icon(ico, 14, spin ? "spin" : "")}</button>`).join("")}
        </div>
      </div>
    </article>`;
}

export function patchAccountCard(cardEl, card, previewOpen) {
  if (!cardEl || !card) return;
  const sm = CARD_STATUS_META[card.status] || CARD_STATUS_META.idle;
  const slot = (name) => cardEl.querySelector(`[data-slot="${name}"]`);
  const setText = (name, val) => { const el = slot(name); if (el) el.textContent = val; return el; };

  cardEl.className = `acct-card status-${card.status}${previewOpen ? " is-previewed" : ""}`;
  const pill = setText("pill", sm.label);
  if (pill) pill.className = `ac-pill ${sm.tone}`;
  setText("pct", `${card.pct}%`);
  const bar = slot("bar");
  if (bar) { bar.innerHTML = renderSegBar(card.pct, card.status); bar.setAttribute("aria-label", `投递进度 ${card.pct}%`); }
  setText("ratio", cardRatioText(card));
  setText("eta", formatEta(card));
  setText("scanned", String(card.scanned));
  setText("matchedSent", `${card.matched} / ${card.sent}`);
  const lastTxt = cardLastText(card);
  const last = setText("last", lastTxt);
  if (last) last.title = lastTxt;
  setText("runtime", formatElapsed(card.startedAt));

  const toggleBtn = cardEl.querySelector("[data-acct-toggle]");
  if (toggleBtn) {
    const isRunning = card.active && !card.paused;
    toggleBtn.classList.toggle("is-active", isRunning);
    toggleBtn.title = isRunning ? "暂停投递" : "开始/继续投递";
    toggleBtn.innerHTML = icon(isRunning ? "pause" : "play", 14);
  }
}

export function renderAccountsPage(store) {
  const list = visibleAccounts(store);
  const allVisibleSelected = list.length > 0 && list.every((a) => store.selectedIds.has(a.id));
  const selectedCount = list.filter((a) => store.selectedIds.has(a.id)).length;
  const runningCount = countActiveAccounts(store);
  const softCap = store.registry.softConcurrentWarning || 4;
  const hardCap = store.registry.maxConcurrentRuns || 6;

  return `
    <div class="matrix-page">
      <div class="batch-toolbar">
        <div class="bt-left">
          <div class="search-input" data-holiday-input data-holiday-ledge="top">
            ${icon("search", 14)}
            <input data-filter-q value="${esc(store.filters.q)}" placeholder="搜索账号、备注或平台">
          </div>
          <select data-filter-platform aria-label="筛选平台">
            <option value="">全部平台</option>
            ${PLATFORMS.map((p) => `<option value="${p.id}" ${store.filters.platform === p.id ? "selected" : ""}>${p.name}</option>`).join("")}
          </select>
          <select data-filter-status aria-label="筛选状态">
            <option value="">全部状态</option>
            ${Object.entries(CARD_STATUS_META).map(([k, m]) => `<option value="${k}" ${store.filters.status === k ? "selected" : ""}>${m.label}</option>`).join("")}
          </select>
        </div>
        <div class="bt-right">
          <label class="select-all-pill">
            <input type="checkbox" data-select-all ${allVisibleSelected ? "checked" : ""}>
            <span>全选</span>
          </label>
          ${selectedCount > 0 ? `
            <div class="batch-group">
              <span class="batch-count">已选 ${selectedCount}</span>
              <button type="button" class="btn sm" data-batch-action="start">${icon("play", 13)} 批量开始</button>
              <button type="button" class="btn sm" data-batch-action="pause">${icon("pause", 13)} 批量暂停</button>
              <button type="button" class="btn sm danger" data-batch-action="stop">${icon("stop", 12)} 停止</button>
            </div>` : ""}
          <button type="button" class="btn sm ${store.privacyMasked ? "is-on" : ""}" data-toggle-privacy title="隐私遮罩">
            ${icon(store.privacyMasked ? "eyeOff" : "eye", 14)}<span>遮罩</span>
          </button>
          <button type="button" class="btn sm" data-check-login-all ${store.checkingAllLogins || store.accounts.size === 0 ? "disabled" : ""} title="${selectedCount > 0 ? "检测已选账号的登录状态" : "检测全部账号的登录状态"}">
            ${icon(store.checkingAllLogins ? "reload" : "shield", 14, store.checkingAllLogins ? "spin" : "")}<span>${store.checkingAllLogins ? "检测中…" : "检测状态"}</span>
          </button>
          <button type="button" class="btn sm picker-btn ${store.pickerActive ? "is-picking" : ""}" data-window-picker title="拖拽吸取浏览器登录态" aria-label="拖拽吸取浏览器登录态">
            ${icon("handPointer", 15)}<span>吸取登录</span>
          </button>
          <button type="button" class="btn sm primary" data-open-add-account>
            ${icon("plus", 14)}<span>添加平台账号</span>
          </button>
        </div>
      </div>

      ${runningCount >= softCap ? `
        <div class="inline-banner warn">
          ${icon("alert", 14)}
          <span>当前并发运行 ${runningCount} 个账号（建议上限 ${softCap}，硬上限 ${hardCap}）。多开 WebView2 会占用更多内存，请在需要时收起预览视口。</span>
        </div>` : ""}

      <div class="matrix-summary">
        <span>共 <strong>${store.accounts.size}</strong> 个账号</span><span>·</span>
        <span>运行中 <strong class="text-ok">${runningCount}</strong> / ${hardCap}</span>
        ${store.registry.migratedFromLegacy ? `<span>·</span><span class="muted">已自动迁移旧版单账号数据</span>` : ""}
      </div>

      <div class="card-grid" data-card-grid>
        ${list.map((card) => renderCardHtml(card, store.selectedIds.has(card.id), store.previewAccountId === card.id, store.checkingLoginIds?.has(card.id))).join("")}
        <button type="button" class="acct-card ghost-add" data-open-add-account data-holiday-input data-holiday-ledge="inset">
          <span class="ghost-plus">${icon("plus", 22)}</span>
          <strong>添加账号</strong>
          <small>选择平台登录并独立保活运行</small>
        </button>
      </div>
    </div>`;
}
