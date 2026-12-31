export const THEME_KEY = "kura.theme";
export const PRIVACY_KEY = "kura.privacy";
export const SIDEBAR_KEY = "kura.sidebarCollapsed";
export const HOLIDAY_MODE_KEY = "kura.holidayMode";

function readStorage(key, fallback) {
  try { return localStorage.getItem(key) ?? fallback; } catch { return fallback; }
}

export function createStore() {
  return {
    accounts: new Map(),
    accountOrder: [],
    registry: {
      version: 1,
      maxConcurrentRuns: 6,
      softConcurrentWarning: 4,
      idleUnloadMinutes: 15,
      llmMaxConcurrency: 3,
      migratedFromLegacy: false,
    },
    selectedIds: new Set(),
    filters: { q: "", platform: "", status: "" },
    activeView: "accounts",
    privacyMasked: readStorage(PRIVACY_KEY, "0") === "1",
    sidebarCollapsed: readStorage(SIDEBAR_KEY, "0") === "1",
    themePref: readStorage(THEME_KEY, "light") || "light",
    holidayMode: readStorage(HOLIDAY_MODE_KEY, "auto") || "auto",
    holidayThemeId: "none",
    holidayLogoSvg: "",
    windowFocused: true,
    isMaximized: false,
    regions: { provinces: [] },
    dataDir: "./data",
    llm: {
      configured: false,
      provider: "deepseek",
      baseUrl: "https://api.deepseek.com/v1",
      model: "deepseek-chat",
      hasKey: false,
      keySource: "none",
      models: [],
    },
    fetchedModels: [],
    llmKeyDraft: "",
    llmKeyVisible: false,
    llmSavedSnapshot: null,
    llmTesting: false,
    llmTestStatus: null,
    llmPromptExpanded: false,
    llmModelMenuOpen: false,
    settingsAdvancedOpen: false,
    settingsSaveFlash: "",
    lastSavedRegistryJson: "",

    globalPreset: null,
    globalPresetDraft: null,
    globalResume: { document: null, state: {} },
    resumeDrafts: { global: null, account: null },
    resumeUi: {
      global: { rawExpanded: false, analyzing: false },
      account: { rawExpanded: false, analyzing: false },
    },
    presetSaveFlash: "",
    presetSubTab: "filters",
    presetAccordions: { platform: false, advanced: false },
    paceCustomMode: { global: false, account: false },

    previewAccountId: null,
    previewLoading: false,
    configDrawerAccountId: null,
    configDrawerSnapshot: null,
    configDrawerDraft: null,
    configDrawerOverrides: {},
    configDrawerOverrideKeys: [],
    configDrawerTab: "filters",
    drawerAccordions: { platform: false, advanced: false },

    historySubTab: "deliveries",
    historyAccountId: "",
    historyPlatform: "",
    historyStatus: "",
    historySearch: "",
    historyOffset: 0,
    deliveriesData: { items: [], total: 0, nextOffset: null },
    greetingsData: { items: [], total: 0, nextOffset: null },
    historyDetail: null,

    replyAccountId: "",
    replySearch: "",
    replySelectedKey: "",
    replySessions: new Map(),
    repliesData: { items: [], contacts: [], events: [], total: 0, nextOffset: null },


    logAccountId: "",
    logLevel: "",
    logSearch: "",
    logsData: { items: [], total: 0 },

    addAccountOpen: false,
    addAccountAlias: "",
    addAccountNote: "",
    creatingAccount: false,
    addAccountPlatform: "boss",
    removeAccountId: null,
    sendConfirm: null,
    scheduleConfirm: null,
    accountAnalyses: new Map(),
    autoReplyConfirm: null,
    paletteOpen: false,
    paletteQuery: "",
    pickerActive: false,
    pickerHudText: "",
    pickerHudTone: "info",
    sessionImportModal: null,
    updateInfo: null,
    updateChecking: false,
    updateError: "",
    updateModalOpen: false,
    updateApplying: false,
    updateProgress: null,

    dirtyCards: new Set(),
    checkingLoginIds: new Set(),
    checkingAllLogins: false,
    patchRaf: 0,
  };
}

export const VALID_LOGIN_STATES = new Set(["authenticated", "signed-out", "verification", "restricted", "unknown"]);

export function normalizeLoginState(raw, legacyLoggedIn = undefined) {
  if (typeof raw === "string") {
    const s = raw.trim().toLowerCase();
    if (VALID_LOGIN_STATES.has(s)) return s;
  }
  if (legacyLoggedIn === true) return "authenticated";
  if (legacyLoggedIn === false) return "signed-out";
  return "unknown";
}

export function countActiveAccounts(store) {
  let n = 0;
  for (const a of store.accounts.values()) if (a.active) n++;
  return n;
}

export function normalizeCardStatus(raw, loginState, active, paused) {
  if (paused || raw === "paused") return "paused";
  if (raw === "resting" || raw === "cooldown") return "cooldown";
  if (raw === "waiting") return "waiting";
  if (loginState === "verification" || loginState === "restricted") return "needs_attention";
  if (active || raw === "running" || raw === "starting") return "running";
  if (loginState === "signed-out") return "login_required";
  if (["needs_attention", "failed", "interrupted"].includes(raw)) return "needs_attention";
  if (raw === "completed") return "completed";
  return "idle";
}

export function applyLoginStateToCard(card, nextLoginState) {
  if (!card) return false;
  const normalized = normalizeLoginState(nextLoginState);
  const changed = card.loginState !== normalized;
  card.loginState = normalized;
  card.status = card.configIssue ? "needs_attention" : normalizeCardStatus(card.rawStatus || "idle", card.loginState, card.active, card.paused);
  return changed;
}

/**
 * Pure preview-open decision:
 * - Running or paused accounts ALWAYS attach read-only to the live viewport without calling
 *   `account_browser_navigate` (which is blocked during active runs).
 * - Idle accounts that already have an open tab also attach directly to avoid disrupting page state.
 * - Idle accounts with no open tab navigate to `login` (when signed-out) or `jobs`.
 */
export function resolveOpenPreviewPlan(card) {
  const isBusy = !!(card?.active || card?.paused || card?.scheduled || card?.status === "running" || card?.status === "paused" || card?.status === "cooldown");
  if (isBusy) {
    return { mode: "attach", action: null, navLocked: true };
  }
  const hasOpenTab = Array.isArray(card?.browser?.tabs) && card.browser.tabs.length > 0;
  if (hasOpenTab) {
    return { mode: "attach", action: null, navLocked: false };
  }
  return {
    mode: "navigate",
    action: card?.loginState === "signed-out" ? "login" : "jobs",
    navLocked: false,
  };
}

export function normalizeCard(raw) {
  const r = raw || {};
  const m = r.mode === "send" || r.mode === "preview" ? (r.progress || r.run || r.metrics || {}) : (r.metrics || r.progress || r.run || {});
  const p = r.progress || r.run || {};
  const target = Number(p.target ?? r.target ?? r.max_sends ?? m.target ?? 0) || 0;
  const attempts = Number(p.attempts ?? p.current ?? r.attempts ?? m.attempts ?? 0) || 0;
  const sent = Number(m.sent ?? r.sent ?? 0) || 0;
  const scanned = Number(m.scanned ?? r.scanned ?? 0) || 0;
  const matched = Number(m.matched ?? r.matched ?? 0) || 0;
  const scheduleState = r.scheduled ? r.scheduleStatus || "waiting" : "";
  const rawStatus = scheduleState || (r.scheduleStatus === "needs_attention" && !r.active ? "needs_attention" : r.status || r.run?.status || (r.active ? "running" : "idle"));
  const active = !!(r.active || ["running", "starting"].includes(rawStatus) || (!r.scheduled && rawStatus === "paused"));
  const paused = !!(r.paused || r.schedulePaused || rawStatus === "paused");
  const loginState = normalizeLoginState(r.loginState ?? r.login_state ?? r.browser?.loginState, r.loggedIn);
  const status = r.configIssue ? "needs_attention" : normalizeCardStatus(rawStatus, loginState, active, paused);
  const mode = r.mode || r.run?.mode || "send";
  const auxiliary = ["login", "verify", "diagnose"].includes(mode) || mode.startsWith("reply_");
  const dailyPct = r.dailyLimit > 0 ? Math.min(100, Math.round(100 * Number(r.attemptsToday || 0) / r.dailyLimit)) : 0;
  const pct = auxiliary ? dailyPct : mode === "preview" ? (status === "completed" ? 100 : 0) : target > 0
    ? Math.min(100, Math.round(Math.max(sent, attempts) / target * 100))
    : (status === "completed" ? 100 : 0);

  return {
    id: r.id || r.account_id || r.accountId || "",
    alias: r.alias || r.name || r.id || "未命名账号",
    note: r.note || "",
    platform: r.platform || "boss",
    rawStatus,
    status,
    active,
    paused,
    loginState,
    mode,
    startedAt: r.startedAt || r.started_at || r.run?.started_at || null,
    target,
    attempts,
    sent,
    scanned,
    matched,
    pct,
    jobDelay: r.jobDelay || r.job_delay || [10, 20],
    lastJobTitle: r.lastJobTitle || r.last_job_title || r.recentJob?.title || "",
    configIssue: r.configIssue || "",
    scheduled: !!r.scheduled,
    scheduleStatus: r.scheduleStatus || "off",
    schedulePaused: !!r.schedulePaused,
    scheduleNote: r.scheduleNote || "",
    scheduleNextAt: r.scheduleNextAt || null,
    autoReplyEnabled: !!r.autoReplyEnabled,
    runId: r.runId || r.run?.run_id || "",
    deliveryMode: r.deliveryMode,
    aiQuestionOnly: !!r.aiQuestionOnly,
    postGreeting: !!r.postGreeting,
    attachResume: !!r.attachResume,
    maxSends: Number(r.maxSends ?? r.max_sends ?? target),
    dailyLimit: r.dailyLimit ?? null,
    attemptsToday: Number(r.attemptsToday || 0),
    confirmedToday: Number(r.confirmedToday || 0),
    city: r.city || "",
    keywords: r.keywords || [],
    resumeMatch: !!r.resumeMatch,
    lastNote: r.runNote || r.noteText || r.lastNote || r.last_note || r.run?.note || "",
    overrideKeys: r.overrideKeys || r.override_keys || [],
    browser: r.browser || { activeId: "", tabs: [] },
  };
}

export function formatElapsed(startedAt) {
  if (!startedAt) return "-";
  const startMs = typeof startedAt === "number" ? (startedAt < 1e12 ? startedAt * 1000 : startedAt) : Date.parse(startedAt);
  if (Number.isNaN(startMs)) return "-";
  const sec = Math.max(0, Math.floor((Date.now() - startMs) / 1000));
  const h = Math.floor(sec / 3600);
  const m = Math.floor((sec % 3600) / 60);
  const pad2 = (n) => String(n).padStart(2, "0");
  return h > 0 ? `${h}h${pad2(m)}m` : `${m}m${pad2(sec % 60)}s`;
}

const STATIC_ETA = {
  completed: "已完成",
  paused: "已暂停",
  login_required: "待扫码登录",
  needs_attention: "需人工处理",
  cooldown: "批次冷却中",
  waiting: "等待下一时段",
};

export function formatEta(card) {
  if (!card) return "-";
  if (STATIC_ETA[card.status]) return STATIC_ETA[card.status];
  if (!card.active || card.target <= 0) return "未运行";
  const remaining = Math.max(0, card.target - Math.max(card.sent, card.attempts));
  if (remaining === 0) return "即将收尾";
  const avgSec = Array.isArray(card.jobDelay)
    ? ((Number(card.jobDelay[0]) || 8) + (Number(card.jobDelay[1]) || 18)) / 2
    : 14;
  const etaSec = Math.round(remaining * avgSec);
  const m = Math.floor(etaSec / 60);
  return m > 0 ? `约 ${m}m${String(etaSec % 60).padStart(2, "0")}s` : `约 ${etaSec}s`;
}

export function visibleAccounts(store) {
  const q = (store.filters.q || "").trim().toLowerCase();
  const { platform: pf, status: sf } = store.filters;
  const out = [];
  for (const id of store.accountOrder) {
    const a = store.accounts.get(id);
    if (!a || (pf && a.platform !== pf) || (sf && a.status !== sf)) continue;
    if (q && !`${a.alias} ${a.note} ${a.platform} ${a.id} ${a.lastJobTitle}`.toLowerCase().includes(q)) continue;
    out.push(a);
  }
  return out;
}

export function setRegistryFromPayload(store, reg) {
  if (!reg || typeof reg !== "object") return;
  const r = store.registry;
  store.registry = {
    version: reg.version ?? r.version,
    maxConcurrentRuns: reg.maxConcurrentRuns ?? reg.max_concurrent_runs ?? r.maxConcurrentRuns,
    softConcurrentWarning: reg.softConcurrentWarning ?? reg.soft_concurrent_warning ?? r.softConcurrentWarning,
    idleUnloadMinutes: reg.idleUnloadMinutes ?? reg.idle_unload_minutes ?? r.idleUnloadMinutes,
    llmMaxConcurrency: reg.llmMaxConcurrency ?? reg.llm_max_concurrency ?? r.llmMaxConcurrency,
    migratedFromLegacy: !!(reg.migratedFromLegacy ?? reg.migrated_from_legacy ?? r.migratedFromLegacy),
  };
}

export function normalizeConfig(raw) {
  const cfg = raw ? structuredClone(raw) : {};
  cfg.platform ||= "boss";
  cfg.search = { keywords: [], city: "上海", filters: {}, max_jobs: null, max_scrolls: null, ...cfg.search };
  cfg.search.keywords ||= [];
  cfg.search.filters ||= {};
  cfg.match = {
    mode: "precise", target_roles: [], title_any: [], title_exclude: [], resume_any: [], exclude: [], exclude_companies: [], description_all: [],
    salary_min: null, salary_max: null, unknown_salary: "allow",
    ...cfg.match,
    business: { enabled: false, include_any: [], exclude: [], ...cfg.match?.business },
  };
  cfg.message = {
    mode: "ai",
    template: "您好，我对贵司 {company} 的 {title}（{city}）很感兴趣，方便沟通吗？",
    instructions: "",
    ...cfg.message,
    ai_question_only: !!cfg.message?.ai_question_only,
    job51_greeting: !!cfg.message?.job51_greeting,
    job58_greeting: !!cfg.message?.job58_greeting,
    yupao_send_resume: !!cfg.message?.yupao_send_resume,
  };
  cfg.run = {
    max_sends: 20, daily_limit: null, action_delay: [1, 2], job_delay: [12, 22],
    cooldown_every: 5, cooldown_seconds: [45, 90], max_errors: 3,
    ...cfg.run,
  };
  cfg.browser ||= { login_timeout_seconds: 180, timeout_seconds: 30 };
  cfg.llm ||= { provider: "deepseek", base_url: "https://api.deepseek.com/v1", api_key_env: "DEEPSEEK_API_KEY", model: "deepseek-chat", system_prompt: "", temperature: 0.4, context_messages: 16 };
  cfg.auto_reply ||= { interval_seconds: 30, settle_seconds: 8, liepin_transport: "hybrid" };
  delete cfg.auto_reply.enabled;
  cfg.schedule = { batches: [], ...cfg.schedule };
  cfg.schedule.batches ||= [];
  return cfg;
}
