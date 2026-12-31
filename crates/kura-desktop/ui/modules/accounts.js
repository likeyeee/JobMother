import { PLATFORMS, PLATFORM_MAP, esc } from "./constants.js";
import { icon } from "./icons.js";
import { countActiveAccounts, formatElapsed, formatEta, visibleAccounts } from "./store.js";
import { refreshGlobalTooltip } from "./tooltip.js";

const CARD_STATUS_META = {
  running: { label: "运行中", tone: "ok" },
  paused: { label: "已暂停", tone: "warn" },
  cooldown: { label: "冷却中", tone: "info" },
  waiting: { label: "排程等待中", tone: "info" },
  login_required: { label: "待扫码", tone: "warn" },
  needs_attention: { label: "待处理", tone: "danger" },
  completed: { label: "已完成", tone: "teal" },
  idle: { label: "空闲", tone: "muted" },
};

const SEGMENTS = 24;
const cardLastText = (c) => c.loginState === "restricted" ? "平台已限制访问，请暂停并按网站提示处理" : ((c.scheduled || c.scheduleStatus === "needs_attention") && c.scheduleNote) || c.lastNote || c.lastJobTitle || "待启动任务";
const auxiliary = c => ["login", "verify", "diagnose"].includes(c.mode) || c.mode?.startsWith("reply_");
const scannedLabel = c => auxiliary(c) ? "上轮扫描岗位" : "已扫描岗位";
const matchLabel = c => auxiliary(c) ? "上轮匹配 / 确认" : "匹配 / 确认";
const progressLabel = c => c.mode === "preview" ? "预览进度" : auxiliary(c) ? "今日额度使用" : "投递进度";
const cardRatioText = c => c.mode === "preview" ? `已预览 ${c.scanned} 个` : auxiliary(c)
  ? `今日尝试 ${c.attemptsToday} / ${c.dailyLimit || "不限"}` : `尝试 ${c.attempts} / ${c.target || "-"}`;
const cardTime = card => card.active ? formatElapsed(card.startedAt) : `今日确认 ${card.confirmedToday || 0}`;

export function toggleActionMeta(card) {
  if (card?.scheduled) return card.paused
    ? { icon: "play", tip: "继续排程", tone: "", active: false }
    : { icon: "pause", tip: "暂停排程", tone: "", active: true };
  if (card?.active && !card?.paused) {
    return { icon: "pause", tip: "暂停投递任务", tone: "", active: true };
  }
  if (card?.paused) {
    return { icon: "play", tip: "继续投递任务", tone: "", active: false };
  }
  if (card?.loginState === "restricted") {
    return { icon: "monitor", tip: "平台限制访问，请暂停使用并按网站提示处理", tone: "warn", active: false };
  }
  if (card?.status === "login_required") {
    return { icon: "play", tip: "需先登录 · 点击打开扫码视口", tone: "warn", active: false };
  }
  return { icon: "play", tip: "开始自动投递", tone: "", active: false };
}

function renderSegBar(pct, status) {
  const filled = Math.round((Math.max(0, Math.min(100, pct)) / 100) * SEGMENTS);
  const cls = status === "danger" || status === "needs_attention" ? "is-danger" : status === "paused" ? "is-paused" : status === "cooldown" ? "is-info" : "";
  let html = "";
  for (let i = 0; i < SEGMENTS; i++) html += `<i class="${i < filled ? `on ${cls}` : ""}"></i>`;
  return html;
}

function renderCardHtml(card, selected, previewOpen, checking = false) {
  const pm = PLATFORM_MAP[card.platform] || PLATFORM_MAP.boss;
  const sm = card.loginState === "restricted" ? { label: "平台限制访问", tone: "danger" } : CARD_STATUS_META[card.status] || CARD_STATUS_META.idle;
  if (card.configIssue) return `
    <article class="acct-card status-needs_attention" data-account-card="${esc(card.id)}" data-config-warning>
      <div class="ac-head"><img class="ac-logo" src="${pm.icon}" alt="" width="24" height="24">
        <div class="ac-ident"><strong data-mask>${esc(card.alias)}</strong><small>${esc(pm.name)}</small></div>
        <span class="ac-pill danger">账号未加载</span>
      </div>
      <p class="muted">${esc(card.configIssue)} 修复文件后可重新加载，其他账号可继续使用。</p>
      <div class="row-actions">
        <button type="button" class="btn sm" data-config-folder="${esc(card.id)}">打开账号目录</button>
        <button type="button" class="btn sm primary" data-retry-mount="${esc(card.id)}">重新加载</button>
      </div>
    </article>`;
  const ovCount = card.overrideKeys?.length || 0;
  const toggle = toggleActionMeta(card);
  const lastTxt = cardLastText(card);
  const subtitleTxt = `${card.note || pm.name}${ovCount ? ` · ${ovCount}项覆盖` : ""}`;
  const actions = [
    ["acct-toggle", toggle.icon, toggle.tip, toggle.active ? "is-active" : "", false, toggle.tone],
    ["acct-preview", "monitor", "打开实时网页视口（扫码 / 查看现场）", previewOpen ? "is-preview" : "", false, ""],
    ["acct-check-login", checking ? "reload" : "shield", checking ? "正在检测登录状态…" : "检测账号登录状态", checking ? "is-active" : "", checking, ""],
    ["acct-config", "sliders", "当前账号独立投递策略（覆盖全局模板）", "", false, ""],
    ["acct-logs", "terminal", "查看该账号运行日志", "", false, ""],
    card.active || card.paused || card.scheduled
      ? ["acct-stop", "stop", card.scheduled ? "停止排程和当前批次" : "停止当前任务", "danger", false, "danger"]
      : ["acct-remove", "trash", "移除该账号及隔离缓存", "danger", false, "danger"],
  ];

  return `
    <article class="acct-card status-${esc(card.status)} ${previewOpen ? "is-previewed" : ""}" data-account-card="${esc(card.id)}">
      <div class="ac-head">
        <label class="ac-check" data-tip="勾选此账号用于批量操作">
          <input type="checkbox" data-select-account="${esc(card.id)}" ${selected ? "checked" : ""}>
        </label>
        <img class="ac-logo" src="${pm.icon}" alt="" width="24" height="24">
        <div class="ac-ident">
          <strong data-mask data-tip="${esc(card.alias)}" data-tip-when="overflow">${esc(card.alias)}</strong>
          <small data-mask data-tip="${esc(subtitleTxt)}" data-tip-when="overflow">${esc(subtitleTxt)}</small>
        </div>
        <span class="ac-pill ${sm.tone}" data-slot="pill">${sm.label}</span>
      </div>
      <div class="ac-progress">
        <div class="ac-pct-row">
          <strong class="ac-pct num" data-slot="pct">${card.pct}%</strong>
          <span class="ac-pct-sub" data-slot="progressLabel">${progressLabel(card)}</span>
        </div>
        <div class="seg-bar" data-slot="bar" aria-label="${progressLabel(card)} ${card.pct}%">${renderSegBar(card.pct, card.status)}</div>
        <div class="ac-ratio-row">
          <span class="num" data-slot="ratio">${cardRatioText(card)}</span>
          <span data-slot="eta">${esc(formatEta(card))}</span>
        </div>
      </div>
      <ul class="ac-metrics">
        <li><span class="ac-dot"></span><span data-slot="scannedLabel">${scannedLabel(card)}</span><strong class="num" data-slot="scanned">${card.scanned}</strong></li>
        <li><span class="ac-dot ok"></span><span data-slot="matchLabel">${matchLabel(card)}</span><strong class="num" data-slot="matchedSent">${card.matched} / ${card.sent}</strong></li>
        <li class="ac-last"><span class="ac-dot subtle"></span><span data-slot="last" data-mask data-tip="${esc(lastTxt)}" data-tip-when="overflow">${esc(lastTxt)}</span></li>
      </ul>
      <div class="ac-foot">
        <span class="ac-runtime num" data-tip="运行中显示本次用时，空闲时显示今日尝试中已核实送达的数量">${icon("clock", 13)} <span data-slot="runtime">${cardTime(card)}</span></span>
        <div class="ac-actions">
          ${actions.map(([attr, ico, tip, cls, spin, tone]) => `<button type="button" class="ac-icon-btn ${cls}" data-${attr}="${esc(card.id)}" data-tip="${esc(tip)}" ${tone ? `data-tip-tone="${tone}"` : ""} aria-label="${esc(tip)}" ${spin ? "disabled" : ""}>${icon(ico, 14, spin ? "spin" : "")}</button>`).join("")}
        </div>
      </div>
    </article>`;
}

export function patchAccountCard(cardEl, card, previewOpen) {
  if (!cardEl || !card) return;
  const sm = card.loginState === "restricted" ? { label: "平台限制访问", tone: "danger" } : CARD_STATUS_META[card.status] || CARD_STATUS_META.idle;
  const slot = (name) => cardEl.querySelector(`[data-slot="${name}"]`);
  const setText = (name, val) => { const el = slot(name); if (el) el.textContent = val; return el; };

  cardEl.className = `acct-card status-${card.status}${previewOpen ? " is-previewed" : ""}`;
  const pill = setText("pill", sm.label);
  if (pill) pill.className = `ac-pill ${sm.tone}`;
  setText("pct", `${card.pct}%`);
  const bar = slot("bar");
  if (bar) { bar.innerHTML = renderSegBar(card.pct, card.status); bar.setAttribute("aria-label", `${progressLabel(card)} ${card.pct}%`); }
  setText("progressLabel", progressLabel(card));
  setText("ratio", cardRatioText(card));
  setText("eta", formatEta(card));
  setText("scannedLabel", scannedLabel(card));
  setText("matchLabel", matchLabel(card));
  setText("scanned", String(card.scanned));
  setText("matchedSent", `${card.matched} / ${card.sent}`);
  const lastTxt = cardLastText(card);
  const last = setText("last", lastTxt);
  if (last) last.dataset.tip = lastTxt;
  setText("runtime", cardTime(card));

  const toggleBtn = cardEl.querySelector("[data-acct-toggle]");
  if (toggleBtn) {
    const toggle = toggleActionMeta(card);
    toggleBtn.classList.toggle("is-active", toggle.active);
    toggleBtn.dataset.tip = toggle.tip;
    if (toggle.tone) toggleBtn.dataset.tipTone = toggle.tone;
    else delete toggleBtn.dataset.tipTone;
    toggleBtn.setAttribute("aria-label", toggle.tip);
    toggleBtn.innerHTML = icon(toggle.icon, 14);
  }
  refreshGlobalTooltip();
}

export function renderAccountsPage(store) {
  const list = visibleAccounts(store);
  const available = list.filter(c => !c.configIssue);
  const allVisibleSelected = available.length > 0 && available.every((a) => store.selectedIds.has(a.id));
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
              ${list.some(c => c.paused && store.selectedIds.has(c.id)) ? `<button type="button" class="btn sm" data-batch-action="resume">${icon("play", 13)} 继续</button>` : ""}
              <button type="button" class="btn sm danger" data-batch-action="stop">${icon("stop", 12)} 停止</button>
            </div>` : ""}
          <button type="button" class="btn sm ${store.privacyMasked ? "is-on" : ""}" data-toggle-privacy data-tip="${store.privacyMasked ? "关闭隐私遮罩" : "开启隐私遮罩（隐藏账号与联系方式）"}">
            ${icon(store.privacyMasked ? "eyeOff" : "eye", 14)}<span>遮罩</span>
          </button>
          <button type="button" class="btn sm" data-check-login-all ${store.checkingAllLogins || store.accounts.size === 0 ? "disabled" : ""} data-tip="${selectedCount > 0 ? "检测已选账号登录状态" : "检测全部账号登录状态"}">
            ${icon(store.checkingAllLogins ? "reload" : "shield", 14, store.checkingAllLogins ? "spin" : "")}<span>${store.checkingAllLogins ? "检测中…" : "检测状态"}</span>
          </button>
          <button type="button" class="btn sm picker-btn ${store.pickerActive ? "is-picking" : ""}" data-window-picker data-tip="按住拖拽吸取 Chrome / Edge 登录态" aria-label="按住拖拽吸取 Chrome / Edge 登录态">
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
