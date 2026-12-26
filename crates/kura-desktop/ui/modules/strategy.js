import {
  CITY_REQUIRED_PLATFORMS,
  PLATFORM_MAP,
  SCHEDULE_PLATFORMS,
  esc,
  renderTemplatePreview,
  statusLabel,
  statusTone,
} from "./constants.js";
import { icon } from "./icons.js";
import { PACE_TIERS, currentPaceTier } from "./pace.js";
import {
  renderCityPair,
  renderPlatformFilterGrid,
  renderTagInput,
  renderToggleSwitch,
  summarizeAdvancedRules,
  summarizePlatformFilters,
} from "./filters.js";

const PROFILE_FIELDS = [
  ["summary", "个人概况", 3],
  ["skills", "核心技能（每行一项）", 4],
  ["experiences", "代表经历与成果（每行一项）", 4],
  ["strengths", "岗位优势（每行一项）", 3],
];

const ADVANCED_TAG_ROWS = [
  ["target_roles", "目标同义词", "留空自动跟随职位关键词", "如：React 工程师"],
  ["title_any", "职位名必含词", "标题至少命中一项，留空不限", "如：高级、架构"],
  ["exclude", "排除关键词", "标题或描述命中任意词即跳过", "如：外包、驻场"],
  ["exclude_companies", "排除公司", "命中公司名称直接跳过", "输入公司名回车添加"],
  ["description_all", "JD 必含全部", "含双休冲突校验，留空不限", "如：双休、五险一金"],
];

const GREETING_TOGGLES = {
  job51: ["job51_greeting", "投递成功后打招呼"],
  job58: ["job58_greeting", "投递后在微聊打招呼"],
  yupao: ["yupao_send_resume", "免费聊后发附件简历"],
};

const TICKS = ["00:00", "06:00", "12:00", "18:00", "24:00"];
const pad = (n) => String(n).padStart(2, "0");

function minutesOf(v) {
  const [h, m] = String(v || "").split(":").map(Number);
  return Number.isFinite(h) && Number.isFinite(m) ? h * 60 + m : null;
}

function findOverlaps(batches) {
  const ids = new Set();
  const ranges = batches.map((b) => [b.id, minutesOf(b.start), minutesOf(b.end)]).filter(([, s, e]) => s != null && e != null && e > s);
  for (let i = 0; i < ranges.length; i++) {
    for (let j = i + 1; j < ranges.length; j++) {
      if (ranges[i][1] < ranges[j][2] && ranges[j][1] < ranges[i][2]) {
        ids.add(ranges[i][0]);
        ids.add(ranges[j][0]);
      }
    }
  }
  return ids;
}

function overrideBadge(isAccount, keys, prefix, scope) {
  if (!isAccount) return "";
  const overridden = (keys || []).some((k) => k === prefix || k.startsWith(`${prefix}.`));
  return overridden
    ? `<span class="ov-pill on">已覆盖 <button type="button" class="link-btn" data-reset-section="${prefix}" data-scope="${scope}">恢复</button></span>`
    : `<span class="ov-pill">跟随全局</span>`;
}

function renderUnitInput({ cls, attrs, value, unit, ariaLabel, placeholder = "", dis = "" }) {
  return `<label class="unit-input ${cls}"><input type="number" ${attrs} value="${value}" ${placeholder ? `placeholder="${placeholder}"` : ""} ${ariaLabel ? `aria-label="${ariaLabel}"` : ""} ${dis}><span>${unit}</span></label>`;
}

function renderSubTabs(active, dataAttr, labels) {
  return `
    <div class="segmented" role="tablist">
      ${labels.map(([id, text]) => `<button type="button" class="${active === id ? "active" : ""}" data-${dataAttr}="${id}">${text}</button>`).join("")}
    </div>`;
}

function renderSettingRow({ label, hint = "", badge = "", control, align = "center", extraClass = "" }) {
  return `
    <div class="setting-row setting-row--${align} ${extraClass}">
      <div class="setting-meta">
        <div class="setting-label"><span>${label}</span>${badge}</div>
        ${hint ? `<p class="setting-hint">${hint}</p>` : ""}
      </div>
      <div class="setting-control">${control}</div>
    </div>`;
}

function renderAccordion({ key, open, title, summary, hasValue, badge, scope, panelClass = "", body }) {
  return `
    <section class="acc-item ${open ? "is-open" : ""}">
      <div class="acc-head">
        <button type="button" class="acc-trigger" data-acc-toggle="${key}" data-scope="${scope}" aria-expanded="${open ? "true" : "false"}">
          <span class="acc-title"><span class="acc-chev">${icon("chevronRight", 14)}</span><span>${title}</span></span>
          <span class="acc-summary ${hasValue ? "has-value" : ""}" data-summary="${key}" data-scope="${scope}">${esc(summary)}</span>
        </button>
        ${badge}
      </div>
      ${open ? `<div class="acc-panel ${panelClass}">${body}</div>` : ""}
    </section>`;
}

function renderScheduleTimeline(batches, overlaps) {
  const clock = new Date();
  const pct = (m) => `${(m / 1440) * 100}%`;
  return `
    <div class="timeline-box">
      <div class="timeline-track">
        ${TICKS.slice(1, -1).map((t) => `<span class="tl-grid" style="left:${pct(minutesOf(t))}"></span>`).join("")}
        ${batches.map((b, idx) => {
          const [s, e] = [minutesOf(b.start), minutesOf(b.end)];
          if (s == null || e == null || e <= s) return "";
          const rest = Math.min(Number(b.rest_minutes) || 0, 1440 - e);
          return `<span class="tl-block ${overlaps.has(b.id) ? "overlap" : ""}" data-site="${esc(b.platform)}" style="left:${pct(s)};width:${pct(e - s)}">${idx + 1}</span>`
            + (rest > 0 ? `<span class="tl-rest" style="left:${pct(e)};width:${pct(rest)}"></span>` : "");
        }).join("")}
        ${batches.length === 0
          ? `<span class="tl-empty">添加时间段后在此显示 24 小时排程预览</span>`
          : `<span class="tl-now" style="left:${pct(clock.getHours() * 60 + clock.getMinutes())}"><em>${pad(clock.getHours())}:${pad(clock.getMinutes())}</em></span>`}
      </div>
      <div class="tl-ticks">${TICKS.map((t) => `<span>${t}</span>`).join("")}</div>
    </div>`;
}

function renderStrategyBody(cfg, resume, overrideKeys, regions, scope, subTab, locked, accordions, customPaceOpen = false) {
  const platform = cfg.platform || "boss";
  const pm = PLATFORM_MAP[platform] || PLATFORM_MAP.boss;
  const isAccount = scope === "account";
  const dis = locked ? "disabled" : "";
  const doc = resume?.document;

  if (subTab === "resume") {
    const p = doc?.profile || {};
    return `
      <div class="flush-section">
        <div class="flush-section-head">
          <div>
            <h2>个人简历（${isAccount ? "独立或回退全局" : "全局默认"}）</h2>
            <p class="setting-hint">${doc ? `${esc(doc.source_name || "简历")} · ${(doc.text || "").length.toLocaleString()} 字 · ${doc.profile ? "已完成画像分析" : "待 AI 分析"} · 可直接拖入新文件替换` : "支持拖入或点击导入 PDF / DOCX / TXT，用于 AI 定制招呼"}</p>
          </div>
          <div class="row-actions">
            <button type="button" class="btn sm" data-strat-resume="import" data-scope="${scope}" ${dis}>${icon("upload", 14)} 导入简历</button>
            ${doc ? `<button type="button" class="btn sm danger" data-strat-resume="clear" data-scope="${scope}" ${dis}>${icon("trash", 13)} 移除</button>` : ""}
          </div>
        </div>
        <label class="field">
          <span>简历正文（上限 60,000 字）</span>
          <div class="resume-dropzone" data-resume-dropzone data-scope="${scope}" data-locked="${locked ? "1" : "0"}">
            <textarea rows="8" maxlength="60000" data-strat-resume-text data-scope="${scope}" placeholder="粘贴简历正文，或直接将 PDF / DOCX / TXT 简历文件拖入此处…" ${dis}>${esc(doc?.text || "")}</textarea>
            <div class="resume-drop-overlay" aria-hidden="true">
              <div class="resume-drop-content">
                <span data-drop-icon>${icon("upload", 20)}</span>
                <strong data-drop-title>松开导入简历文件</strong>
                <small data-drop-sub>PDF / DOCX / TXT</small>
              </div>
            </div>
          </div>
        </label>
        <div class="row-actions end">
          <button type="button" class="btn sm" data-strat-resume="saveText" data-scope="${scope}" ${dis}>${icon("save", 13)} 保存正文</button>
          <button type="button" class="btn sm primary" data-strat-resume="analyze" data-scope="${scope}" ${dis}>${icon("sparkles", 13)} AI 分析简历</button>
        </div>
      </div>
      <div class="flush-section">
        <div class="flush-section-head">
          <div>
            <h2>简历特征画像</h2>
            <p class="setting-hint">用于精准匹配与 AI 招呼语生成，可手动微调</p>
          </div>
          <button type="button" class="btn sm primary" data-strat-resume="saveProfile" data-scope="${scope}" ${dis || !doc ? "disabled" : ""}>${icon("save", 13)} 保存 4 项画像</button>
        </div>
        <div class="form-grid-2">
          ${PROFILE_FIELDS.map(([k, label, rows]) => `
            <label class="field">
              <span>${label}</span>
              <textarea rows="${rows}" data-strat-profile="${k}" data-scope="${scope}" ${dis || !doc ? "disabled" : ""}>${esc(Array.isArray(p[k]) ? p[k].join("\n") : (p[k] || ""))}</textarea>
            </label>`).join("")}
        </div>
      </div>`;
  }

  if (subTab === "schedule") {
    const batches = cfg.schedule?.batches || [];
    const overlaps = findOverlaps(batches);
    return `
      <div class="flush-section">
        <div class="flush-section-head">
          <div>
            <h2 class="inline-flex-gap">24 小时定时排程 ${overrideBadge(isAccount, overrideKeys, "schedule", scope)}</h2>
            <p class="setting-hint">最多 24 个时间段 · 错过窗口不补跑 · 猎聘暂不支持排程</p>
          </div>
          <button type="button" class="btn sm" data-strat-batch-add data-scope="${scope}" ${dis || batches.length >= 24 ? "disabled" : ""}>${icon("plus", 13)} 添加时间段</button>
        </div>
        ${renderScheduleTimeline(batches, overlaps)}
        ${batches.length ? `
          <div class="batch-list">
            ${batches.map((b, i) => `
              <div class="batch-row">
                <span class="batch-idx">${i + 1}</span>
                <input type="time" data-strat-batch-id="${esc(b.id)}" data-batch-key="start" data-scope="${scope}" value="${esc(b.start)}" ${dis}>
                <span class="muted">至</span>
                <input type="time" data-strat-batch-id="${esc(b.id)}" data-batch-key="end" data-scope="${scope}" value="${esc(b.end)}" ${dis}>
                <select data-strat-batch-id="${esc(b.id)}" data-batch-key="platform" data-scope="${scope}" ${dis}>
                  ${SCHEDULE_PLATFORMS.map((p) => `<option value="${p.id}" ${b.platform === p.id ? "selected" : ""}>${p.name}</option>`).join("")}
                </select>
                ${renderUnitInput({ cls: "sm", attrs: `min="1" max="2000" data-strat-batch-id="${esc(b.id)}" data-batch-key="quantity" data-scope="${scope}"`, value: b.quantity, unit: "次", dis })}
                ${renderUnitInput({ cls: "sm", attrs: `min="0" max="1440" data-strat-batch-id="${esc(b.id)}" data-batch-key="rest_minutes" data-scope="${scope}"`, value: b.rest_minutes, unit: "分休", dis })}
                <button type="button" class="icon-btn sm" data-strat-batch-del="${esc(b.id)}" data-scope="${scope}" data-tip="删除此排程时间段" data-tip-tone="danger" aria-label="删除此排程时间段" ${dis}>${icon("trash", 14)}</button>
              </div>`).join("")}
          </div>` : `<div class="empty-state small"><p>暂未配置排程批次，点击右上角添加时间段。</p></div>`}
      </div>`;
  }

  const msg = cfg.message || {};
  const isJob51 = platform === "job51";
  const isJob58 = platform === "job58";
  const isYupao = platform === "yupao";
  const mode = isJob51 || (isJob58 && !msg.job58_greeting) ? "platform" : (msg.mode || "ai");
  const activeTier = customPaceOpen ? "custom" : currentPaceTier(cfg.run);
  const showCustomPace = activeTier === "custom";
  const jobDelay = Array.isArray(cfg.run.job_delay) ? cfg.run.job_delay : [10, 18];
  const cooldownSec = Array.isArray(cfg.run.cooldown_seconds) ? cfg.run.cooldown_seconds : [45, 90];
  const needsCity = CITY_REQUIRED_PLATFORMS.has(platform) && cfg.search.city === "全国";
  const acc = accordions || { platform: false, advanced: false };
  const pfSum = summarizePlatformFilters(platform, cfg.search.filters);
  const advSum = summarizeAdvancedRules(cfg);
  const biz = cfg.match.business || { enabled: false, include_any: [], exclude: [] };
  const gt = GREETING_TOGGLES[platform];
  const greetingToggle = gt
    ? `<div class="inline-switch-line"><span>${gt[1]}</span>${renderToggleSwitch(`data-strat-msg-toggle="${gt[0]}"`, !!msg[gt[0]], gt[1], locked, scope)}</div>`
    : "";

  const greetingExtra = (mode === "custom" || (isJob51 && msg.job51_greeting))
    ? `
      <div class="greeting-input-wrap" data-holiday-input data-holiday-ledge="top">
        <textarea rows="2" class="subtle-textarea" maxlength="${pm.greetingMax}" data-strat-template data-scope="${scope}" placeholder="输入自定义招呼模板，支持变量插入" ${dis}>${esc(msg.template || "")}</textarea>
      </div>
      <div class="var-row">
        <span class="var-label">变量</span>
        ${[["title", "职位"], ["company", "公司"], ["city", "城市"], ["recruiter", "招聘者"]]
          .map(([v, l]) => `<button type="button" class="var-chip" data-strat-var="{${v}}" data-scope="${scope}" ${dis}>${l}</button>`).join("")}
      </div>
      <div class="template-line" data-strat-preview data-scope="${scope}" data-tip-when="overflow">预览：${esc(renderTemplatePreview(msg.template, { city: cfg.search.city }))}</div>`
    : mode === "ai"
      ? `<div class="greeting-input-wrap" data-holiday-input data-holiday-ledge="top"><textarea rows="2" class="subtle-textarea" data-strat-instructions data-scope="${scope}" placeholder="可选：补充 AI 招呼重点与语气要求（如简洁务实、突出架构经验）" ${dis}>${esc(msg.instructions || "")}</textarea></div>`
      : "";

  const advancedBody = `
    ${renderSettingRow({
      label: "匹配模式",
      hint: "精准模式由 AI 核对岗位职责",
      control: `
        <div class="mini-seg">
          <button type="button" class="${cfg.match.mode !== "broad" ? "active" : ""}" data-strat-match-mode="precise" data-scope="${scope}" ${dis}>精准 AI</button>
          <button type="button" class="${cfg.match.mode === "broad" ? "active" : ""}" data-strat-match-mode="broad" data-scope="${scope}" ${dis}>本地规则</button>
        </div>`,
    })}
    ${platform === "boss" ? renderSettingRow({
      label: "同时筛选公司业务方向",
      hint: "分别核对岗位职责与公司实际业务",
      align: biz.enabled ? "start" : "center",
      control: `
        <div class="control-stack">
          <div class="switch-align-end">${renderToggleSwitch("data-biz-enabled", !!biz.enabled, "同时筛选公司业务方向", locked, scope)}</div>
          ${biz.enabled ? `
            <div class="biz-tags">
              <div class="biz-tag-field"><span>希望的业务（任一）</span>${renderTagInput("match.business.include_any", biz.include_any, { placeholder: "如：AI应用、SaaS", disabled: locked, scope, ariaLabel: "希望的业务" })}</div>
              <div class="biz-tag-field"><span>不考虑的业务</span>${renderTagInput("match.business.exclude", biz.exclude, { placeholder: "如：游戏、纯外包", disabled: locked, scope, ariaLabel: "不考虑的业务" })}</div>
            </div>` : ""}
        </div>`,
    }) : ""}
    ${ADVANCED_TAG_ROWS.map(([key, label, hint, placeholder]) => renderSettingRow({
      label, hint, align: "start",
      control: renderTagInput(`match.${key}`, cfg.match[key], { placeholder, disabled: locked, scope, ariaLabel: label }),
    })).join("")}
    ${renderSettingRow({
      label: "月薪范围与未知处理",
      hint: "单位：元 / 月，留空表示不限",
      extraClass: "setting-row--noborder",
      control: `
        <div class="salary-combo">
          <input type="number" min="0" class="ctrl-sal" data-strat-match-num="salary_min" data-scope="${scope}" value="${cfg.match.salary_min ?? ""}" placeholder="下限" aria-label="月薪下限" ${dis}>
          <span class="sal-sep">~</span>
          <input type="number" min="0" class="ctrl-sal" data-strat-match-num="salary_max" data-scope="${scope}" value="${cfg.match.salary_max ?? ""}" placeholder="上限" aria-label="月薪上限" ${dis}>
          <select class="ctrl-sal-mode" data-strat-match-unknown data-scope="${scope}" aria-label="薪资未知处理" ${dis}>
            <option value="skip" ${cfg.match.unknown_salary === "skip" ? "selected" : ""}>未知跳过</option>
            <option value="allow" ${cfg.match.unknown_salary !== "skip" ? "selected" : ""}>未知允许</option>
          </select>
        </div>`,
    })}`;

  return `
    <div class="core-rows" data-strat-scope="${scope}">
      ${renderSettingRow({
        label: "职位关键词", hint: "回车或逗号分隔，匹配搜索词", align: "start",
        badge: overrideBadge(isAccount, overrideKeys, "search.keywords", scope),
        control: renderTagInput("search.keywords", cfg.search.keywords, { placeholder: "如：前端开发、React", disabled: locked, scope, ariaLabel: "职位关键词" }),
      })}
      ${renderSettingRow({
        label: "目标城市",
        hint: needsCity ? `${esc(pm.name)}需选择具体城市` : "搜索职位时优先定位该城市",
        badge: needsCity ? `<span class="badge warn">需具体城市</span>` : overrideBadge(isAccount, overrideKeys, "search.city", scope),
        control: renderCityPair(cfg.search.city, platform, regions, locked, scope),
      })}
      ${renderSettingRow({
        label: "单次目标与每日上限", hint: "达到任一上限即停止本批次",
        badge: overrideBadge(isAccount, overrideKeys, "run", scope),
        control: `
          <div class="target-pair">
            ${renderUnitInput({ cls: "ctrl-num", attrs: `min="1" max="2000" data-strat-run="max_sends" data-scope="${scope}"`, value: cfg.run.max_sends ?? 20, unit: "次/批", ariaLabel: "单次目标投递数", dis })}
            ${renderUnitInput({ cls: "ctrl-num", attrs: `min="1" max="2000" data-strat-run="daily_limit" data-scope="${scope}"`, value: cfg.run.daily_limit ?? "", placeholder: "不限", unit: "次/日", ariaLabel: "每日尝试上限", dis })}
          </div>`,
      })}
      ${renderSettingRow({
        label: "投递节奏", hint: "控制岗位间浏览间隔与冷却频率", align: showCustomPace ? "start" : "center",
        control: `
          <div class="control-stack pace-stack">
            <div class="pace-seg" role="radiogroup" aria-label="投递节奏">
              ${PACE_TIERS.map((t) => `<button type="button" role="radio" aria-checked="${activeTier === t.id}" class="${activeTier === t.id ? "active" : ""}" data-pace-tier="${t.id}" data-scope="${scope}" ${dis}>${t.label} <span>(${t.range})</span></button>`).join("")}
              <button type="button" role="radio" aria-checked="${showCustomPace}" class="${showCustomPace ? "active" : ""}" data-pace-tier="custom" data-scope="${scope}" ${dis}>自定义</button>
            </div>
            ${showCustomPace ? `
              <div class="pace-custom-grid" data-pace-custom-panel data-scope="${scope}">
                <div class="pace-custom-row">
                  <span class="pace-custom-label">岗位间隔</span>
                  <div class="pace-pair">
                    ${renderUnitInput({ cls: "ctrl-pace", attrs: `min="0" max="3600" step="1" data-pace-delay="job_delay:0" data-scope="${scope}"`, value: jobDelay[0] ?? 10, unit: "秒", ariaLabel: "岗位最小间隔秒数", dis })}
                    <span class="sal-sep">~</span>
                    ${renderUnitInput({ cls: "ctrl-pace", attrs: `min="0" max="3600" step="1" data-pace-delay="job_delay:1" data-scope="${scope}"`, value: jobDelay[1] ?? 18, unit: "秒", ariaLabel: "岗位最大间隔秒数", dis })}
                  </div>
                </div>
                <div class="pace-custom-row">
                  <span class="pace-custom-label">批次冷却</span>
                  <div class="pace-pair">
                    <span class="pace-inline-txt">每投</span>
                    ${renderUnitInput({ cls: "ctrl-pace-every", attrs: `min="1" max="100" step="1" data-pace-cooldown-every data-scope="${scope}"`, value: cfg.run.cooldown_every ?? 5, unit: "个", ariaLabel: "每投递多少个触发冷却", dis })}
                    <span class="pace-inline-txt">冷却</span>
                    ${renderUnitInput({ cls: "ctrl-pace-cd", attrs: `min="0" max="3600" step="1" data-pace-delay="cooldown_seconds:0" data-scope="${scope}"`, value: cooldownSec[0] ?? 45, unit: "秒", ariaLabel: "批次最小冷却秒数", dis })}
                    <span class="sal-sep">~</span>
                    ${renderUnitInput({ cls: "ctrl-pace-cd", attrs: `min="0" max="3600" step="1" data-pace-delay="cooldown_seconds:1" data-scope="${scope}"`, value: cooldownSec[1] ?? 90, unit: "秒", ariaLabel: "批次最大冷却秒数", dis })}
                  </div>
                </div>
              </div>` : ""}
          </div>`,
      })}
      ${renderSettingRow({
        label: "招呼模式与模板",
        hint: isJob51 ? "前程无忧默认直接投递在线简历" : "支持 AI 定制或自定义变量模板",
        badge: overrideBadge(isAccount, overrideKeys, "message", scope),
        align: "start",
        extraClass: "setting-row--last-core",
        control: `
          <div class="control-stack">
            <div class="greeting-top">
              <select class="ctrl-sel" data-strat-msg-mode data-scope="${scope}" aria-label="招呼模式" ${dis || isJob51 || (isJob58 && !msg.job58_greeting) ? "disabled" : ""}>
                ${isJob51
                  ? `<option value="platform">${msg.job51_greeting ? "投递简历后打招呼" : "仅投递在线简历"}</option>`
                  : isJob58 && !msg.job58_greeting
                    ? `<option value="platform">仅投递简历</option>`
                    : `<option value="ai" ${mode === "ai" ? "selected" : ""}>AI 定制招呼</option>
                       <option value="custom" ${mode === "custom" ? "selected" : ""}>自定义模板</option>
                       <option value="platform" ${mode === "platform" ? "selected" : ""}>${isYupao ? "仅免费聊（默认）" : "平台默认招呼"}</option>`}
              </select>
              ${greetingToggle}
            </div>
            ${greetingExtra}
          </div>`,
      })}
    </div>
    <div class="acc-group" data-strat-scope="${scope}">
      ${renderAccordion({
        key: "platform", open: acc.platform, title: `平台专属筛选（${esc(pm.name)}）`,
        summary: pfSum.text || "默认跟随网页条件", hasValue: pfSum.count > 0,
        badge: overrideBadge(isAccount, overrideKeys, "search.filters", scope), scope,
        body: renderPlatformFilterGrid(platform, cfg.search.filters, cfg.search.keywords, locked, scope),
      })}
      ${renderAccordion({
        key: "advanced", open: acc.advanced, title: "高阶匹配规则与薪资过滤",
        summary: advSum.text, hasValue: advSum.activeCount > 0,
        badge: overrideBadge(isAccount, overrideKeys, "match", scope), scope,
        panelClass: "acc-panel--rows", body: advancedBody,
      })}
    </div>`;
}

export function renderGlobalPresetPage(store) {
  const cfg = store.globalPresetDraft || store.globalPreset;
  if (!cfg) return `<div class="preset-page"><div class="preset-content"><div class="empty-state"><p>正在加载全局策略模板…</p></div></div></div>`;
  const sub = store.presetSubTab || "filters";
  return `
    <div class="preset-page">
      <header class="preset-header">
        <div class="preset-header-inner">
          <div class="preset-title-block">
            <h1>全局策略模板</h1>
            <p>未单独覆盖的账号将继承此模板，保存后热更新至空闲账号。</p>
          </div>
          <div class="preset-header-actions">
            ${renderSubTabs(sub, "preset-sub", [["filters", "筛选与招呼"], ["resume", "默认简历"], ["schedule", "默认排程"]])}
            <button type="button" class="btn primary sm" data-save-global-preset>${icon("save", 14)} 保存全局模板</button>
          </div>
        </div>
      </header>
      <div class="preset-content">
        ${renderStrategyBody(cfg, store.globalResume, [], store.regions, "global", sub, false, store.presetAccordions, !!store.paceCustomMode?.global)}
      </div>
    </div>`;
}

export function renderAccountConfigDrawer(store) {
  const id = store.configDrawerAccountId;
  const card = id ? store.accounts.get(id) : null;
  const cfg = store.configDrawerDraft;
  if (!card || !cfg) return "";
  const pm = PLATFORM_MAP[card.platform] || PLATFORM_MAP.boss;
  const sub = store.configDrawerTab || "filters";
  const ovKeys = store.configDrawerOverrideKeys || [];
  const locked = !!(card.active && !card.paused);

  return `
    <div class="drawer-backdrop" data-close-config-drawer>
      <aside class="config-drawer" role="dialog" aria-modal="true" aria-label="独立投递配置">
        <div class="drawer-head">
          <div>
            <div class="ar-title">
              <img src="${pm.icon}" alt="" width="18" height="18">
              <h2 data-mask>${esc(card.alias)}</h2>
              <span class="badge ${ovKeys.length ? "accent" : "muted"}">${ovKeys.length ? `${ovKeys.length} 项覆盖` : "全部跟随全局"}</span>
            </div>
            <p>${esc(pm.name)} · ${locked ? "运行中，停止或暂停后可编辑覆盖项" : "修改仅覆盖此账号，不影响其他账号"}</p>
          </div>
          <button type="button" class="icon-btn" data-close-config-drawer data-tip="关闭配置抽屉" data-tip-kbd="Esc" aria-label="关闭">${icon("close", 18)}</button>
        </div>
        <div class="cd-tabs">
          ${renderSubTabs(sub, "cd-sub", [["filters", "筛选与招呼"], ["resume", "简历"], ["schedule", "排程"]])}
          ${ovKeys.length ? `<button type="button" class="link-btn" data-reset-all-overrides="${esc(id)}" ${locked ? "disabled" : ""}>全部恢复跟随全局</button>` : ""}
        </div>
        <div class="drawer-body drawer-body--flush">
          ${renderStrategyBody(cfg, store.configDrawerSnapshot?.resume || store.globalResume, ovKeys, store.regions, "account", sub, locked, store.drawerAccordions, !!store.paceCustomMode?.account)}
        </div>
        <div class="drawer-foot">
          <span class="badge ${statusTone(locked ? "warn" : "ok")}">${locked ? "只读（运行中）" : statusLabel("ok")}</span>
          <div class="row-actions">
            <button type="button" class="btn sm" data-close-config-drawer>关闭</button>
            <button type="button" class="btn sm primary" data-save-account-config ${locked ? "disabled" : ""}>${icon("save", 13)} 保存独立配置</button>
          </div>
        </div>
      </aside>
    </div>`;
}
