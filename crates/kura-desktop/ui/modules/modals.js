import {
  AI_PRESETS,
  PLATFORMS,
  PLATFORM_MAP,
  THEME_NAMES,
  esc,
  normalizeModelNames,
} from "./constants.js";
import { icon } from "./icons.js";
import { inspectSessionPayload } from "./session_preview.js";

const CONCURRENCY_ROWS = [
  { key: "softConcurrentWarning", title: "软警告阈值", desc: "超过该并发数时提示资源占用", max: 16, def: 4, unit: "个" },
  { key: "maxConcurrentRuns", title: "并发硬上限", desc: "同时运行的后台账号最大数量", max: 16, def: 6, unit: "个" },
  { key: "idleUnloadMinutes", title: "空闲 WebView2 自动卸载", desc: "闲置超时后释放渲染进程内存", max: 240, def: 15, unit: "分钟" },
  { key: "llmMaxConcurrency", title: "AI 并发信号量", desc: "限制并发请求数以防止 429 限流", max: 16, def: 3, unit: "个", last: true },
];

const HOLIDAY_OPTIONS = [
  ["auto", "自动（随日历）"],
  ["christmas", "预览：圣诞落雪"],
  ["new_year", "预览：新年微光"],
  ["off", "关闭"],
];

const STORAGE_BUTTONS = [
  ["open-data", "folder", "打开数据目录"],
  ["import-config", "upload", "导入配置 JSON"],
  ["export-config", "download", "导出配置 JSON"],
];

const BROWSER_NAMES = {
  chrome: "Chrome", edge: "Edge", brave: "Brave", chromium: "Chromium", opera: "Opera", vivaldi: "Vivaldi",
};

function renderRadioSeg({ cls, label, items, active, dataAttr }) {
  return `
    <div class="pace-seg ${cls}" role="radiogroup" aria-label="${label}">
      ${items.map(([id, text]) => `
        <button type="button" role="radio" aria-checked="${active === id}" class="${active === id ? "active" : ""}" data-${dataAttr}="${id}">${text}</button>
      `).join("")}
    </div>`;
}

export function renderModalShell({ name, titleId, title = "", subtitle = "", headHtml = "", body = "", foot = "", modalClass = "", bodyClass = "" }) {
  const head = headHtml || `<h2 id="${titleId}">${title}</h2>${subtitle ? `<p>${subtitle}</p>` : ""}`;
  return `
    <div class="modal-backdrop" data-modal-close="${name}">
      <section class="modal ${modalClass}" role="dialog" aria-modal="true" aria-labelledby="${titleId}">
        <button type="button" class="icon-btn modal-x" data-modal-close="${name}" data-tip="关闭弹窗" data-tip-kbd="Esc" aria-label="关闭">${icon("close", 18)}</button>
        <div class="modal-head">${head}</div>
        ${body ? `<div class="modal-body ${bodyClass}">${body}</div>` : ""}
        ${foot ? `<div class="modal-foot">${foot}</div>` : ""}
      </section>
    </div>`;
}

export function isOllamaConfig(presetLlm, llm) {
  const provider = presetLlm?.provider || llm?.provider || "";
  const url = String(presetLlm?.base_url ?? llm?.baseUrl ?? "");
  return provider === "ollama" || /:11434\b/.test(url);
}

export function buildAiSnapshot(presetLlm, llm) {
  return {
    provider: presetLlm?.provider || llm?.provider || "deepseek",
    base_url: String(presetLlm?.base_url ?? llm?.baseUrl ?? "").trim(),
    api_key_env: String(presetLlm?.api_key_env ?? "").trim(),
    model: String(presetLlm?.model ?? llm?.model ?? "").trim(),
    system_prompt: String(presetLlm?.system_prompt ?? ""),
    temperature: Number(presetLlm?.temperature ?? 0.4),
    context_messages: Number(presetLlm?.context_messages ?? 16),
  };
}

export function isAiDirty(store) {
  const presetLlm = store.globalPresetDraft?.llm;
  if (!presetLlm) return false;
  if (!isOllamaConfig(presetLlm, store.llm) && String(store.llmKeyDraft || "").trim() !== "") return true;
  if (!store.llmSavedSnapshot) return false;
  return JSON.stringify(buildAiSnapshot(presetLlm, store.llm)) !== JSON.stringify(store.llmSavedSnapshot);
}

export function renderSettingsStatusMarkup(store) {
  if (isAiDirty(store)) return `<span class="save-flash dirty"><i class="dirty-dot" aria-hidden="true"></i>未保存更改</span>`;
  if (store.settingsSaveFlash === "auto") return `<span class="save-flash ok">${icon("check", 12)} 已自动保存</span>`;
  if (store.settingsSaveFlash === "saved") return `<span class="save-flash ok">${icon("check", 12)} 已保存更改</span>`;
  return "";
}

export function renderSettingsPage(store) {
  const llm = store.llm || {};
  const reg = store.registry || {};
  const presetLlm = store.globalPresetDraft?.llm || {};
  const baseUrl = String(presetLlm.base_url ?? llm.baseUrl ?? "");
  const isOllama = isOllamaConfig(presetLlm, llm);
  const currentModel = String(presetLlm.model ?? llm.model ?? "");
  const modelOpts = normalizeModelNames([currentModel, ...(store.fetchedModels || []), ...(llm.models || [])]);
  const dirty = isAiDirty(store);
  const activePreset = AI_PRESETS.find((p) => p.provider === presetLlm.provider || baseUrl === p.baseUrl)?.id || "";
  const tempVal = presetLlm.temperature ?? 0.4;
  const ctxVal = presetLlm.context_messages ?? 16;
  const status = store.llmTestStatus;
  const testStatusHtml = status
    ? `<div class="conn-status ${status.ok ? "ok" : "error"}"><i class="conn-dot"></i><span>${status.ok
      ? `已连通 · ${status.latencyMs}ms${status.count ? ` · ${status.count} 个模型` : ""}`
      : `连接失败 · ${esc(status.error || "请检查地址与密钥")}`}</span></div>`
    : "";
  const keyPlaceholder = isOllama ? "本地模型无需密钥" : llm.hasKey ? "已安全保存（输入新密钥以替换）" : "输入 API Key（sk-...）";

  return `
    <div class="preset-page">
      <header class="preset-header">
        <div class="preset-header-inner settings-header-inner">
          <div class="preset-title-block">
            <h1>设置</h1>
            <p>BYOK 模型服务、多账号并发资源与便携存储。</p>
          </div>
          <div class="preset-header-actions">
            <span class="settings-status-slot" data-settings-status>${renderSettingsStatusMarkup(store)}</span>
            <button type="button" class="btn-save-ink ${dirty ? "is-dirty" : ""}" data-save-all-settings ${dirty && !store.llmSaving && !store.llmTesting ? "" : "disabled"}>保存更改</button>
          </div>
        </div>
      </header>

      <div class="settings-content">
        <section class="split-section">
          <div class="split-meta">
            <h2><span>AI 模型服务</span>${llm.configured || isOllama ? `<i class="meta-dot" data-tip="AI 模型服务已就绪" aria-hidden="true"></i>` : ""}</h2>
            <p>兼容 OpenAI 接口协议，密钥仅存放在系统凭据库或本地配置。</p>
          </div>
          <div class="split-body">
            <div class="set-block">
              ${renderRadioSeg({ cls: "ai-preset-seg", label: "模型预设", items: AI_PRESETS.map((p) => [p.id, p.label]), active: activePreset, dataAttr: "ai-preset" })}
            </div>

            <div class="set-field">
              <label for="set-base-url">Base URL</label>
              <input id="set-base-url" data-llm-field="base_url" value="${esc(baseUrl)}" placeholder="https://api.deepseek.com/v1" autocomplete="off">
            </div>

            <div class="set-field">
              <div class="set-field-head">
                <label for="set-api-key">API Key</label>
                ${!isOllama && llm.hasKey ? `<button type="button" class="text-link-subtle" data-llm-remove-key>移除</button>` : ""}
              </div>
              <div class="key-input-wrap ${isOllama ? "is-disabled" : ""}">
                <input id="set-api-key" type="${store.llmKeyVisible && !isOllama ? "text" : "password"}" data-llm-key-input value="${isOllama ? "" : esc(store.llmKeyDraft || "")}" placeholder="${esc(keyPlaceholder)}" autocomplete="off" ${isOllama ? "disabled" : ""}>
                <button type="button" class="inline-ico-btn" data-toggle-llm-key-vis data-tip="${store.llmKeyVisible ? "隐藏密钥" : "显示密钥"}" aria-label="${store.llmKeyVisible ? "隐藏密钥" : "显示密钥"}" ${isOllama ? "disabled" : ""}>${icon(store.llmKeyVisible ? "eyeOff" : "eye", 14)}</button>
              </div>
            </div>

            <div class="set-field">
              <div class="set-field-head">
                <label for="set-model">模型（Model）</label>
                <div data-llm-test-slot>${testStatusHtml}</div>
              </div>
              <div class="model-row">
                <div class="model-combo" data-model-combo>
                  <input id="set-model" data-llm-field="model" value="${esc(currentModel)}" placeholder="例如 deepseek-chat" autocomplete="off">
                  <button type="button" class="inline-ico-btn" data-toggle-model-menu data-tip="${store.llmModelMenuOpen ? "收起模型列表" : "展开可用模型列表"}" aria-label="展开模型列表" aria-expanded="${store.llmModelMenuOpen ? "true" : "false"}">${icon("chevronDown", 14)}</button>
                  ${store.llmModelMenuOpen ? `
                    <div class="model-popover" role="listbox" aria-label="可用模型">
                      ${modelOpts.length
                        ? modelOpts.map((m) => `<button type="button" role="option" class="${m === currentModel ? "selected" : ""}" data-pick-model="${esc(m)}">${esc(m)}</button>`).join("")
                        : `<div class="model-empty">暂无列表，可先点击拉取并测试</div>`}
                    </div>` : ""}
                </div>
                <button type="button" class="btn-outline-sm" data-llm-test ${store.llmTesting || store.llmSaving ? "disabled" : ""}>
                  ${icon("reload", 13, store.llmTesting ? "spin" : "")}<span>${store.llmTesting ? "测试中…" : "拉取并测试"}</span>
                </button>
              </div>
            </div>

            <div class="set-field">
              <div class="set-field-head">
                <label for="set-sys-prompt">System Prompt</label>
                <div class="prompt-links">
                  <button type="button" class="text-link-subtle" data-toggle-prompt-expand>${store.llmPromptExpanded ? "收起" : "展开编辑"}</button>
                  <span class="dot-sep" aria-hidden="true">·</span>
                  <button type="button" class="text-link-subtle" data-reset-system-prompt>恢复默认</button>
                </div>
              </div>
              <textarea id="set-sys-prompt" class="prompt-area ${store.llmPromptExpanded ? "is-expanded" : ""}" data-llm-field="system_prompt" placeholder="定义全局求职助手语气与边界约束">${esc(presetLlm.system_prompt || "")}</textarea>
            </div>

            <div class="set-acc ${store.settingsAdvancedOpen ? "is-open" : ""}">
              <button type="button" class="set-acc-trigger" data-toggle-settings-adv aria-expanded="${store.settingsAdvancedOpen ? "true" : "false"}">
                <span class="acc-title"><span class="acc-chev">${icon("chevronRight", 13)}</span><span>高级生成参数</span></span>
                <span class="acc-summary has-value" data-summary="settingsAdvanced">Temp ${tempVal} · ${ctxVal} 条上下文</span>
              </button>
              ${store.settingsAdvancedOpen ? `
                <div class="set-acc-body">
                  ${[
                    ["Temperature", "temperature", tempVal, "0.1", "0", "2", "0-2"],
                    ["上下文条数", "context_messages", ctxVal, "1", "2", "50", "条"],
                  ].map(([label, key, val, step, min, max, unit]) => `
                    <label class="set-inline-num">
                      <span>${label}</span>
                      <div class="unit-input ctrl-adv">
                        <input type="number" step="${step}" min="${min}" max="${max}" data-llm-num="${key}" value="${val}" aria-label="${label}">
                        <span>${unit}</span>
                      </div>
                    </label>`).join("")}
                </div>` : ""}
            </div>
          </div>
        </section>

        <section class="split-section">
          <div class="split-meta">
            <h2>并发与内存控制</h2>
            <p>修改后立即自动保存。每增加 1 个运行中 WebView2 约占用 180–350 MB 内存。</p>
          </div>
          <div class="split-body split-body--rows">
            ${CONCURRENCY_ROWS.map((r) => `
              <div class="compact-row ${r.last ? "compact-row--last" : ""}">
                <div class="compact-meta"><strong>${r.title}</strong><span>${r.desc}</span></div>
                <label class="unit-input ctrl-reg">
                  <input type="number" min="1" max="${r.max}" data-reg-num="${r.key}" value="${reg[r.key] ?? r.def}" aria-label="${r.title}">
                  <span>${r.unit}</span>
                </label>
              </div>`).join("")}
          </div>
        </section>

        <section class="split-section split-section--last">
          <div class="split-meta">
            <h2>外观与便携存储</h2>
            <p>下方为实际数据目录。配置、登录会话和历史记录只供本人使用，请勿随安装包分享。</p>
          </div>
          <div class="split-body split-body--rows">
            <div class="compact-row">
              <div class="compact-meta"><strong>界面主题</strong><span>切换后立即生效并同步至顶栏</span></div>
              ${renderRadioSeg({ cls: "theme-seg", label: "界面主题", items: Object.entries(THEME_NAMES), active: store.themePref, dataAttr: "set-theme" })}
            </div>
            <div class="compact-row holiday-row">
              <div class="compact-meta"><strong>节日氛围彩蛋</strong><span>随日历自动触发，失焦或高并发时自动休眠</span></div>
              ${renderRadioSeg({ cls: "holiday-seg", label: "节日氛围彩蛋", items: HOLIDAY_OPTIONS, active: store.holidayMode, dataAttr: "set-holiday" })}
            </div>
            <div class="compact-row">
              <div class="compact-meta">
                <strong>软件版本与更新</strong>
                <span>${esc(formatUpdateStatusText(store))}</span>
              </div>
              <div class="row-actions">
                ${store.updateInfo?.hasUpdate ? `<button type="button" class="btn sm primary" data-open-update-modal>${icon("download", 13)} 更新至 v${esc(store.updateInfo.latestVersion)}</button>` : ""}
                <button type="button" class="btn-outline-sm" data-check-update ${store.updateChecking ? "disabled" : ""}>${icon("reload", 13, store.updateChecking ? "spin" : "")}<span>${store.updateChecking ? "检查中…" : "检查更新"}</span></button>
              </div>
            </div>
            <div class="storage-block">
              <div class="path-line"><code data-mask data-tip-when="overflow">${esc(store.dataDir || "./data")}</code><span class="portable-pill">${store.customDataDir ? "自定义目录" : "便携模式"}</span></div>
              <div class="storage-actions">
                ${STORAGE_BUTTONS.map(([attr, ico, label]) => `<button type="button" class="btn-outline-sm" data-${attr}>${icon(ico, 13)} ${label}</button>`).join("")}
              </div>
            </div>
          </div>
        </section>
      </div>
    </div>`;
}

export function renderAddAccountModal(store) {
  if (!store.addAccountOpen) return "";
  const chosen = store.addAccountPlatform || "boss";
  const pm = PLATFORM_MAP[chosen] || PLATFORM_MAP.boss;
  return renderModalShell({
    name: "addAccount",
    titleId: "aa-title",
    title: "添加平台账号",
    subtitle: "每个账号拥有独立隔离的 WebView2 会话目录与投递历史数据库，支持同平台多开。",
    body: `
      <div class="field">
        <span>选择招聘平台</span>
        <div class="platform-pick-grid">
          ${PLATFORMS.map((p) => `
            <button type="button" class="pp-card ${p.id === chosen ? "selected" : ""}" data-pick-add-platform="${p.id}" ${store.creatingAccount ? "disabled" : ""}>
              <img src="${p.icon}" alt="" width="20" height="20"><span>${esc(p.name)}</span>
            </button>`).join("")}
        </div>
      </div>
      <label class="field"><span>账号别名（可选）</span><input data-add-alias maxlength="64" value="${esc(store.addAccountAlias || "")}" placeholder="留空自动使用${esc(pm.name)}和序号" ${store.creatingAccount ? "disabled" : ""}></label>
      <label class="field"><span>备注（可选，支持隐私遮罩）</span><input data-add-note maxlength="200" value="${esc(store.addAccountNote || "")}" placeholder="例如：求职方向" ${store.creatingAccount ? "disabled" : ""}></label>`,
    foot: `
      <button type="button" class="btn sm" data-modal-close="addAccount" ${store.creatingAccount ? "disabled" : ""}>取消</button>
      <button type="button" class="btn sm primary" data-confirm-add-account ${store.creatingAccount ? "disabled" : ""}>${icon("plus", 13)} ${store.creatingAccount ? "创建中…" : "创建账号"}</button>`,
  });
}

export function renderRemoveAccountModal(store) {
  const card = store.removeAccountId ? store.accounts.get(store.removeAccountId) : null;
  if (!card) return "";
  return renderModalShell({
    name: "removeAccount",
    titleId: "ra-title",
    title: `移除账号「${esc(card.alias)}」？`,
    subtitle: "将停止该账号的后台任务、销毁独立 WebView2，并移除其本地会话目录与配置。",
    foot: `
      <button type="button" class="btn sm" data-modal-close="removeAccount">取消</button>
      <button type="button" class="btn sm danger" data-confirm-remove-account="${esc(card.id)}">${icon("trash", 13)} 确认移除</button>`,
  });
}

export function renderScheduleConfirmModal(store) {
  const entry = store.scheduleConfirm;
  const card = entry && store.accounts.get(entry.id);
  if (!card) return "";
  const pm = PLATFORM_MAP[card.platform];
  const mode = card.platform === "yupao" ? "仅发起免费聊，不发送文字或附件" :
    card.platform === "job58" ? "仅投递在线简历，不发送微聊" :
    card.platform === "job51" ? (card.postGreeting ? "投递在线简历并尝试平台招呼" : "投递在线简历") :
    (card.platform === "zhaopin" ? "投递在线简历并发送" : "发起沟通并发送") +
    (card.deliveryMode === "ai" ? (card.aiQuestionOnly ? "AI 岗位提问" : "AI 招呼") : card.deliveryMode === "custom" ? "模板招呼" : "平台招呼");
  return renderModalShell({
    name: "scheduleConfirm", titleId: "schedule-title", title: "开启每日自动投递排程？",
    subtitle: "开启后会真实联系招聘方。若现在处于时间段内，可能立即投递。退出软件后排程停止。",
    body: `<p><strong data-mask>${esc(card.alias)}</strong> · ${esc(pm.name)} · ${esc(card.city)} · ${esc(card.keywords.join("、"))}</p>
      <p>${esc(mode)}。每段按下表的尝试次数执行，${card.dailyLimit ? `每日最多 ${card.dailyLimit} 次，今天已尝试 ${card.attemptsToday} 次` : "未设每日上限"}。</p>
      <ul class="confirm-acct-list">${entry.batches.map(b => `<li>${esc(b.start)} – ${esc(b.end)} · 最多尝试 ${esc(b.quantity)} 次 · 随后休息 ${esc(b.rest_minutes)} 分钟</li>`).join("")}</ul>
      <p>按电脑本地时间执行。错过时段不补投，已登记的批次不会因暂停或重新开启而重投。</p>`,
    foot: `<button type="button" class="btn sm" data-modal-close="scheduleConfirm">取消</button>
      <button type="button" class="btn sm primary" data-confirm-schedule>确认开启每日投递</button>`,
  });
}

export function renderSendConfirmModal(store) {
  const sc = store.sendConfirm;
  if (!sc?.accountIds?.length) return "";
  const cards = sc.accountIds.map((id) => store.accounts.get(id)).filter(Boolean);
  return renderModalShell({
    name: "sendConfirm",
    titleId: "sc-title",
    title: `启动 ${cards.length} 个账号的任务`,
    subtitle: "自动投递会向真实招聘方提交在线简历或发起沟通。只预览会自动搜索并筛选，不投递、不发送招呼。",
    body: `
      <ul class="confirm-acct-list">
        ${cards.map((c) => {
          const pm = PLATFORM_MAP[c.platform] || PLATFORM_MAP.boss;
          const greeting = c.deliveryMode === "ai" ? (c.aiQuestionOnly ? "AI 岗位提问" : "AI 招呼") : c.deliveryMode === "custom" ? "模板招呼" : "平台招呼";
          const how = ["job51", "job58"].includes(c.platform) ? (c.postGreeting ? "在线简历并尝试招呼" : "在线简历")
            : c.platform === "zhaopin" ? "在线简历和" + greeting
            : c.platform === "yupao" ? "免费聊" + (c.deliveryMode === "platform" ? "" : "和" + greeting)
            : greeting;
          const daily = c.dailyLimit ? `，今日已尝试 ${c.attemptsToday}/${c.dailyLimit}` : "";
          return `<li><img src="${pm.icon}" alt="" width="16" height="16"><div><strong data-mask>${esc(c.alias)}</strong>
            <div class="muted">${esc(c.city)} · ${esc((c.keywords || []).join("、"))}${c.resumeMatch ? " · 简历匹配" : ""}</div>
            <div class="muted">${how}${c.attachResume ? "，另发附件简历" : ""} · 最多尝试 ${c.maxSends || c.target} 次${daily}</div></div></li>`;
        }).join("")}
      </ul>`,
    foot: `
      <button type="button" class="btn sm" data-modal-close="sendConfirm">取消</button>
      <button type="button" class="btn sm" data-confirm-preview>${icon("search", 13)} 只预览匹配</button>
      <button type="button" class="btn sm primary" data-confirm-start-send>${icon("play", 13)} 确认自动投递</button>`,
  });
}

export function formatBrowserName(browser) {
  if (!browser) return "浏览器";
  if (typeof browser === "object") return browser.displayName || browser.name || browser.id || "浏览器";
  return BROWSER_NAMES[String(browser).toLowerCase()] || String(browser);
}

export function renderSessionPreviewMarkup(preview) {
  if (!preview || preview.format === "empty") {
    return `<span class="sp-muted">支持 Copy as cURL、Cookie JSON 数组、Playwright storageState 或 Cookie 请求头</span>`;
  }
  if (!preview.valid) {
    return `<span class="sp-warn">${icon("alert", 12)} 已识别：${esc(preview.formatLabel)}，但未提取到有效 Cookie</span>`;
  }
  return `<span class="sp-ok">${icon("check", 12)} 已识别 <strong>${esc(preview.formatLabel)}</strong> · ${preview.cookieCount} 条 Cookie${preview.hasUserAgent ? " · 含 User-Agent" : ""}</span>`;
}

export function renderPickerHud(store) {
  if (!store.pickerActive) return "";
  return `
    <div class="picker-hud tone-${esc(store.pickerHudTone || "info")}" data-picker-hud role="status" aria-live="polite">
      ${icon("crosshair", 14)}
      <span data-picker-hud-text>${esc(store.pickerHudText || "按住拖动至已打开招聘网页的 Chrome / Edge 窗口")}</span>
    </div>`;
}

export function renderSessionImportModal(store) {
  const m = store.sessionImportModal;
  if (!m) return "";
  const pm = PLATFORM_MAP[m.platform] || PLATFORM_MAP.boss;
  const browserLabel = formatBrowserName(m.browser);
  const preview = inspectSessionPayload(m.payload || "");
  const busyDis = m.busy ? "disabled" : "";
  const appBound = m.reason === "app_bound_locked";
  const tip = appBound
    ? `检测到 Chrome App-Bound (v20) 加密，外部进程无法直接读取该浏览器的 Cookie（已拦截 ${m.blockedV20 ?? 0} 条）。请在下方按 Ctrl+V 粘贴 Cookie / cURL：浏览器 DevTools → Network → 右键请求 → Copy as cURL，或复制 Cookie 请求头，再点「导入并创建账号」。`
    : (m.message || "未检测到本机 CDP 调试端口。请在浏览器 DevTools 网络面板右键请求「Copy as cURL」或复制 Cookie JSON 后一键导入。");

  return renderModalShell({
    name: "sessionImport",
    titleId: "si-title",
    modalClass: "session-modal",
    bodyClass: "session-modal-body",
    headHtml: `
      <div class="si-head-row">
        <h2 id="si-title">导入浏览器登录态</h2>
        <span class="si-source-pill"><img src="${pm.icon}" alt="" width="13" height="13"><span>${esc(browserLabel)} · ${esc(pm.name)}</span></span>
      </div>
      <p class="si-tip">${esc(tip)}</p>`,
    body: `
      ${appBound ? `<div class="si-guide" role="note">${icon("alert", 13)} <span>App-Bound 兜底：<b>Ctrl+V</b> 粘贴 <b>Copy as cURL</b>、Cookie JSON（如 EditThisCookie 导出）或 <code>Cookie:</code> 请求头；也可在目标浏览器地址栏打开该招聘页面后按 F12 复制请求。</span></div>` : ""}
      <div class="form-grid-2">
        <label class="si-field">
          <span>目标平台</span>
          <select data-session-platform ${busyDis}>
            ${PLATFORMS.map((p) => `<option value="${p.id}" ${p.id === m.platform ? "selected" : ""}>${esc(p.name)}</option>`).join("")}
          </select>
        </label>
        <label class="si-field">
          <span>账号别名（可选）</span>
          <input data-session-alias value="${esc(m.alias || "")}" placeholder="如：${esc(pm.name)} · ${esc(browserLabel)}" ${busyDis}>
        </label>
      </div>
      <div class="session-actions-row">
        <button type="button" class="btn sm si-clip-btn" data-session-import-clipboard ${busyDis}>${icon("copy", 13)}<span>从剪贴板一键导入</span></button>
        <button type="button" class="btn-outline-sm" data-session-fallback-qr ${busyDis}>${icon("qr", 13)}<span>改用内置视口扫码登录</span></button>
      </div>
      <div class="si-field">
        <textarea rows="5" class="session-payload-area" data-session-payload placeholder="或直接 Ctrl+V 粘贴 Copy as cURL / Cookie JSON / Cookie 请求头…" spellcheck="false" ${busyDis}>${esc(m.payload || "")}</textarea>
        <div class="session-preview-bar" data-session-preview>${renderSessionPreviewMarkup(preview)}</div>
      </div>
      <details class="cdp-details" ${m.cdpOpen ? "open" : ""}>
        <summary>连接本机 CDP 调试端口</summary>
        <div class="cdp-row">
          <span class="cdp-host">127.0.0.1 :</span>
          <input type="number" min="1" max="65535" class="cdp-port-input" data-session-cdp-port value="${esc(m.cdpPort ?? 9222)}" aria-label="CDP 调试端口" ${busyDis}>
          <button type="button" class="btn-outline-sm" data-session-retry-cdp ${busyDis}>${icon("reload", 13)} 重新检测</button>
        </div>
      </details>
      ${m.error ? `<p class="si-error" role="alert">${icon("alert", 13)} <span>${esc(m.error)}</span></p>` : ""}`,
    foot: `
      <button type="button" class="btn sm" data-modal-close="sessionImport" ${busyDis}>取消</button>
      <button type="button" class="btn sm primary" data-session-import-submit ${!preview.valid || m.busy ? "disabled" : ""}>${m.busy ? "正在导入…" : "导入并创建账号"}</button>`,
  });
}

function formatUpdateStatusText(store) {
  if (store.updateChecking) return "正在连接 GitHub Releases 检查新版本…";
  if (store.updateError) return `检查失败：${store.updateError}`;
  const info = store.updateInfo;
  if (!info) return "自动检测 GitHub Releases 新版本";
  if (info.hasUpdate) return `当前 v${info.currentVersion} · 发现新版本 v${info.latestVersion}`;
  return `当前 v${info.currentVersion} · 已是最新版本`;
}

export function formatBytesMb(bytes) {
  const n = Number(bytes);
  return Number.isFinite(n) && n > 0 ? `${(n / (1024 * 1024)).toFixed(1)} MB` : "";
}

export function renderUpdateModal(store) {
  const info = store.updateInfo;
  if (!store.updateModalOpen || !info) return "";
  const prog = store.updateProgress;
  const pct = prog?.total > 0 ? Math.min(100, Math.round((prog.downloaded / prog.total) * 100)) : 0;
  const progText = prog?.phase === "verifying"
    ? "正在校验 SHA-256 并替换新版程序…"
    : prog
      ? `正在下载… ${pct ? `${pct}%` : ""}${prog.downloaded ? `（${formatBytesMb(prog.downloaded)}${prog.total ? ` / ${formatBytesMb(prog.total)}` : ""}）` : ""}`
      : "正在连接 GitHub 下载更新…";
  const busyDis = store.updateApplying ? "disabled" : "";
  const sizeLabel = info.assetSize ? ` · ${formatBytesMb(info.assetSize)}` : "";

  return renderModalShell({
    name: "update",
    titleId: "upd-title",
    modalClass: "update-modal",
    title: `发现新版本 v${esc(info.latestVersion)}`,
    subtitle: `当前版本 v${esc(info.currentVersion)} → 最新版本 v${esc(info.latestVersion)}${sizeLabel}`,
    body: `
      ${info.notes ? `<pre class="update-notes">${esc(info.notes)}</pre>` : ""}
      ${store.updateApplying ? `
        <div class="update-progress" data-update-progress>
          <div class="update-progress-text" data-update-progress-text>${esc(progText)}</div>
          <div class="update-progress-track"><div class="update-progress-bar" data-update-progress-bar style="width:${pct}%"></div></div>
        </div>` : ""}
      ${store.updateError ? `<p class="si-error" role="alert">${icon("alert", 13)} <span>${esc(store.updateError)}</span></p>` : ""}`,
    foot: `
      <button type="button" class="btn sm" data-modal-close="update" ${busyDis}>稍后提醒</button>
      <button type="button" class="btn sm" data-open-release-page ${busyDis}>${icon("external", 13)} 打开发布页</button>
      ${info.canSelfUpdate ? `<button type="button" class="btn sm primary" data-apply-update ${busyDis}>${icon("download", 13)} ${store.updateApplying ? "更新中…" : "一键更新并重启"}</button>` : ""}`,
  });
}

export function renderCommandPalette(commands, store) {
  if (!store.paletteOpen) return "";
  const q = (store.paletteQuery || "").trim().toLowerCase();
  const list = commands.filter((c) => !q || `${c.title} ${c.group} ${c.keywords || ""}`.toLowerCase().includes(q));
  return `
    <div class="modal-backdrop top" data-modal-close="palette">
      <section class="palette" role="dialog" aria-modal="true" aria-label="命令面板">
        <div class="palette-input" data-holiday-input data-holiday-ledge="inset">
          ${icon("search", 15)}
          <input data-palette-input value="${esc(store.paletteQuery || "")}" placeholder="搜索页面、账号或快捷操作…" autocomplete="off">
          <kbd>Esc</kbd>
        </div>
        <div class="palette-list" role="listbox">
          ${list.length ? list.map((c, i) => `
            <button type="button" role="option" aria-selected="${i === 0}" class="palette-item ${i === 0 ? "active" : ""}" data-palette-cmd="${esc(c.id)}">
              <span>${icon(c.icon || "command", 14)} ${esc(c.title)}</span><small>${esc(c.group)}</small>
            </button>`).join("") : `<div class="empty-state small"><p>未找到匹配指令</p></div>`}
        </div>
      </section>
    </div>`;
}
