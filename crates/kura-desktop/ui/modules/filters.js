import {
  BOSS_CHOICES,
  BOSS_SIZES,
  CITY_REQUIRED_PLATFORMS,
  JOB51_CATEGORIES,
  JOB51_CHOICES,
  JOB58_CHOICES,
  LIEPIN_CHOICES,
  YUPAO_CHOICES,
  ZHAOPIN_CHOICES,
  esc,
} from "./constants.js";

const sizeLabel = (v) => (v === "10000以上" ? "10000人以上" : `${v}人`);
const cleanList = (arr) => (Array.isArray(arr) ? arr : []).map((s) => String(s).trim()).filter(Boolean);
const parseSizes = (s = "") =>
  String(s)
    .normalize("NFKC")
    .split(/[,，、;；\n]+/)
    .map((v) => v.replace(/\s/g, "").replace(/[~～–—至]/g, "-").replace(/人/g, ""))
    .filter((v) => v && v !== "不限");

export function formatBossSizeSummary(raw) {
  const selected = parseSizes(raw);
  return selected.length ? selected.map((v) => (BOSS_SIZES.includes(v) ? sizeLabel(v) : v)).join("、") : "不限";
}

export function renderTagPillsMarkup(fieldKey, values, disabled = false, scope = "global") {
  return cleanList(values)
    .map((v, i) => `
      <span class="tag-pill">
        <span>${esc(v)}</span>
        ${disabled ? "" : `<button type="button" class="tag-x" data-tag-remove="${esc(fieldKey)}" data-tag-idx="${i}" data-scope="${scope}" data-tip="移除标签" aria-label="移除 ${esc(v)}">×</button>`}
      </span>`)
    .join("");
}

export function renderTagInput(fieldKey, values, { placeholder = "回车添加", disabled = false, scope = "global", ariaLabel = "" } = {}) {
  const list = cleanList(values);
  return `
    <div class="tag-input ${disabled ? "is-disabled" : ""}" data-tag-box="${esc(fieldKey)}" data-scope="${scope}" data-holiday-input data-holiday-ledge="top">
      ${renderTagPillsMarkup(fieldKey, list, disabled, scope)}
      <input type="text" class="tag-entry" data-tag-input="${esc(fieldKey)}" data-scope="${scope}" data-placeholder="${esc(placeholder)}" placeholder="${list.length ? "" : esc(placeholder)}" aria-label="${esc(ariaLabel || fieldKey)}" ${disabled ? "disabled" : ""}>
    </div>`;
}

export function renderToggleSwitch(attrName, checked, ariaLabel, disabled = false, scope = "global") {
  return `
    <label class="switch ${disabled ? "is-disabled" : ""}" aria-label="${esc(ariaLabel)}">
      <input type="checkbox" ${attrName} data-scope="${scope}" ${checked ? "checked" : ""} ${disabled ? "disabled" : ""}>
      <span class="switch-track"></span>
    </label>`;
}

export function renderCityPair(city, platform, regions, disabled = false, scope = "global") {
  const provinces = [
    ...(!CITY_REQUIRED_PLATFORMS.has(platform) ? [{ name: "全国", cities: ["全国"] }] : []),
    ...(regions?.provinces || []),
  ];
  const province = provinces.find((item) => item.cities.includes(city));
  const cities = province?.cities || [city || "北京"];
  return `
    <div class="city-pair">
      <select class="ctrl-city-sel" data-city-province data-scope="${scope}" ${disabled ? "disabled" : ""} aria-label="省份 / 地区">
        ${!province ? `<option value="__saved" selected>${city === "全国" ? "请选择具体城市" : esc(city)}</option>` : ""}
        ${provinces.map((p) => `<option value="${esc(p.name)}" ${p === province ? "selected" : ""}>${esc(p.name)}</option>`).join("")}
      </select>
      <select class="ctrl-city-sel" data-city-value data-scope="${scope}" ${disabled || province?.name === "全国" ? "disabled" : ""} aria-label="工作城市">
        ${cities.map((c) => `<option value="${esc(c)}" ${c === city ? "selected" : ""}>${esc(c)}</option>`).join("")}
      </select>
    </div>`;
}

function renderSelectCell(key, label, options, currentVal, blankLabel, scope, dis) {
  const val = currentVal === "不限" && blankLabel === "不限" ? "" : (currentVal || "");
  const extra = val && !options.includes(val) ? `<option value="${esc(val)}" selected>${esc(val)}（旧配置）</option>` : "";
  return `
    <label class="pf-field">
      <span>${esc(label)}</span>
      <select data-filter-key="${esc(key)}" data-scope="${scope}" ${dis}>
        <option value="">${esc(blankLabel)}</option>
        ${extra}
        ${options.filter(Boolean).map((opt) => `<option value="${esc(opt)}" ${opt === val ? "selected" : ""}>${esc(opt)}</option>`).join("")}
      </select>
    </label>`;
}

function renderTextCell(key, label, currentVal, placeholder, scope, dis, hint = "") {
  return `
    <label class="pf-field">
      <span>${esc(label)}</span>
      <input data-filter-key="${esc(key)}" data-scope="${scope}" value="${esc(currentVal || "")}" placeholder="${esc(placeholder)}" ${dis}>
      ${hint ? `<small>${esc(hint)}</small>` : ""}
    </label>`;
}

const PLATFORM_FILTER_SCHEMAS = {
  zhaopin: {
    choices: ZHAOPIN_CHOICES,
    blank: (k) => (k === "求职类型" ? "按关键词" : "默认网页"),
    afterText: ["公司行业", "融资阶段", "职位类型", "工作区域", "公司性质"],
  },
  liepin: { choices: LIEPIN_CHOICES, salaryLabel: "年薪（万元）", blank: () => "不限" },
  job51: {
    choices: JOB51_CHOICES,
    salaryLabel: "月薪范围",
    blank: () => "不限",
    afterCustom: (f, scope, dis) => Object.entries(JOB51_CATEGORIES).map(([k, ph]) => renderTextCell(k, k, f[k], ph, scope, dis, "格式：大类 > 子类")),
  },
  job58: {
    before: [["工作区域", "区县", "全市（留空）"]],
    choices: JOB58_CHOICES,
    salaryLabel: "月薪范围",
    blank: () => "不限",
  },
  yupao: {
    before: [["工作区域", "区县", "全市（留空）"], ["职位类型", "工种编号", "如 c824 填 824"]],
    choices: YUPAO_CHOICES,
    salaryLabel: "月薪范围",
    blank: () => "不限",
  },
};

function renderPlatformFilters(platform, filters, keywords, dis, scope) {
  const schema = PLATFORM_FILTER_SCHEMAS[platform];
  if (schema) {
    const parts = [
      ...(schema.before || []).map(([k, l, ph]) => renderTextCell(k, l, filters[k], ph, scope, dis)),
      ...Object.entries(schema.choices).map(([k, opts]) =>
        renderSelectCell(k, k === "薪资待遇" && schema.salaryLabel ? schema.salaryLabel : k, opts, filters[k], schema.blank(k), scope, dis)),
      ...(schema.afterCustom ? schema.afterCustom(filters, scope, dis) : []),
      ...(schema.afterText || []).map((k) => renderTextCell(k, k, filters[k], "与网页选项一致", scope, dis)),
    ];
    return parts.join("");
  }

  // BOSS 直聘
  const kwList = cleanList(keywords);
  const inferredIntern = kwList.length && kwList.every((s) => s.includes("实习") && !/不.*实习|实习经历|实习经验/.test(s));
  const selectedSizes = parseSizes(filters["公司规模"]);
  const sizeOptions = [...new Set([...BOSS_SIZES, ...selectedSizes])];
  return `
    <label class="pf-field">
      <span>求职类型</span>
      <select data-filter-key="求职类型" data-scope="${scope}" ${dis}>
        <option value="">${inferredIntern ? "按关键词 · 实习" : "按关键词识别"}</option>
        ${["不限", "全职", "实习", "兼职"].map((v) => `<option value="${v}" ${filters["求职类型"] === v ? "selected" : ""}>${v}</option>`).join("")}
      </select>
    </label>
    ${Object.entries(BOSS_CHOICES).map(([k, opts]) => renderSelectCell(k, k, opts, filters[k], "默认网页", scope, dis)).join("")}
    <div class="pf-field">
      <span>公司规模（多选）</span>
      <details class="company-size-picker">
        <summary data-boss-size-summary data-scope="${scope}">${esc(formatBossSizeSummary(filters["公司规模"]))}</summary>
        <div class="company-size-options" role="group" aria-label="公司规模">
          <label><input type="checkbox" data-boss-size="__clear" data-scope="${scope}" ${selectedSizes.length ? "" : "checked"} ${dis}> 不限</label>
          ${sizeOptions.map((v) => `<label><input type="checkbox" data-boss-size="${esc(v)}" data-scope="${scope}" ${selectedSizes.includes(v) ? "checked" : ""} ${dis}> ${BOSS_SIZES.includes(v) ? sizeLabel(v) : esc(v)}</label>`).join("")}
        </div>
      </details>
    </div>
    ${["公司行业", "融资阶段", "职位类型", "工作区域"].map((k) => renderTextCell(k, k, filters[k], "与网页选项一致", scope, dis)).join("")}`;
}

export function renderPlatformFilterGrid(platform, filters = {}, keywords = [], disabled = false, scope = "global") {
  return `<div class="pf-grid">${renderPlatformFilters(platform, filters, keywords, disabled ? "disabled" : "", scope)}</div>`;
}

export function summarizePlatformFilters(platform, filters = {}) {
  if (!filters || typeof filters !== "object") return { count: 0, text: "" };
  const active = [];
  for (const [k, raw] of Object.entries(filters)) {
    const val = String(raw ?? "").trim();
    if (!val || val === "不限" || val === "使用网站当前条件") continue;
    if (k === "公司规模" && platform === "boss") {
      const sz = parseSizes(val);
      if (sz.length) active.push(sz.length === 1 ? sizeLabel(sz[0]) : `${sz.length}档规模`);
      continue;
    }
    active.push(val);
  }
  if (!active.length) return { count: 0, text: "" };
  const shown = active.slice(0, 3).join(" · ");
  return { count: active.length, text: active.length > 3 ? `${shown} +${active.length - 3} 项` : shown };
}

function fmtSalaryK(n) {
  const v = Number(n);
  if (!Number.isFinite(v) || v <= 0) return "";
  if (v < 1000) return String(v);
  const k = v / 1000;
  return `${Number.isInteger(k) ? k : k.toFixed(1).replace(/\.0$/, "")}k`;
}

export function summarizeAdvancedRules(cfg) {
  const m = cfg?.match || {};
  const parts = [m.mode === "broad" ? "本地规则" : "精准AI"];
  let extraCount = 0;

  const excl = cleanList(m.exclude);
  if (excl.length) {
    extraCount++;
    parts.push(`排除: ${excl.slice(0, 2).join(",")}${excl.length > 2 ? "…" : ""}`);
  }

  const sMin = m.salary_min != null && m.salary_min !== "" ? fmtSalaryK(m.salary_min) : "";
  const sMax = m.salary_max != null && m.salary_max !== "" ? fmtSalaryK(m.salary_max) : "";
  if (sMin || sMax) {
    extraCount++;
    parts.push(sMin && sMax ? `${sMin}-${sMax}` : sMin ? `${sMin}+` : `≤${sMax}`);
  }
  if (m.unknown_salary === "skip") { extraCount++; parts.push("薪资未知跳过"); }

  const exclCo = cleanList(m.exclude_companies);
  extraCount += Number(cleanList(m.title_exclude).length > 0) + Number(cleanList(m.resume_any).length > 0);
  extraCount += Number(exclCo.length > 0) + Number(cleanList(m.title_any).length > 0) + Number(cleanList(m.description_all).length > 0);
  if (cfg?.platform === "boss" && m.business?.enabled) {
    extraCount++;
    if (parts.length < 4) parts.push("业务筛选已开");
  }
  if (parts.length < 4 && exclCo.length) parts.push(`排除${exclCo.length}司`);

  return { activeCount: extraCount, text: parts.join(" · ") };
}
