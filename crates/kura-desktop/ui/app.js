import {
  AI_PRESETS,
  DEFAULT_SYSTEM_PROMPT,
  PLATFORM_MAP,
  esc,
  normalizeModelNames,
  parseLeadingZeroSafeInt,
  renderTemplatePreview,
} from "./modules/constants.js";
import { invoke, isTauri, listenEvents, listenNativeDragDrop, windowAction } from "./modules/api.js";
import { icon } from "./modules/icons.js";
import { paceTierPreset } from "./modules/pace.js";
import {
  formatBossSizeSummary,
  renderTagPillsMarkup,
  summarizeAdvancedRules,
  summarizePlatformFilters,
} from "./modules/filters.js";
import {
  HOLIDAY_MODE_KEY,
  PRIVACY_KEY,
  SIDEBAR_KEY,
  THEME_KEY,
  applyLoginStateToCard,
  countActiveAccounts,
  createStore,
  formatElapsed,
  formatEta,
  normalizeCard,
  normalizeConfig,
  resolveOpenPreviewPlan,
  setRegistryFromPayload,
  visibleAccounts,
} from "./modules/store.js";
import { normalizeHolidayMode, resolveHolidayState } from "./modules/holiday_core.js";
import { createHolidayEngine } from "./modules/holidays/engine.js";
import { NAV_ITEMS, renderSidebar, renderTitlebar } from "./modules/shell.js";
import { patchAccountCard, renderAccountsPage } from "./modules/accounts.js";
import { hideGlobalTooltip, initGlobalTooltip } from "./modules/tooltip.js";
import { renderPreviewDrawer } from "./modules/preview_drawer.js";
import { renderAccountConfigDrawer, renderGlobalPresetPage, renderPresetSaveStatus, renderScheduleTimeline, renderSkillChips, strategyDirty } from "./modules/strategy.js";
import {
  MAX_PROFILE_ITEMS,
  MAX_RESUME_FILE_BYTES,
  RESUME_EXT_RE,
  appendSkills,
  buildResumeDraft,
  classifyDropPaths,
  fileBaseName,
  hasDraggedFiles,
  isDuplicateDrop,
  isHtml5FileDragAllowed,
  isResumeDraftDirty,
  makeDropStamp,
  pickSupportedResumePath,
  removeListItem,
  resumeDirections,
  validateResumeSavePayload,
} from "./modules/resume_core.js";
import { filterDeliveries, renderHistoryDetailModal, renderHistoryPage } from "./modules/history.js";
import { conversationKey, currentContact, replySession, renderRepliesPage, renderAutoReplyConfirm } from "./modules/replies.js";
import { renderLogsPage } from "./modules/logs.js";
import {
  buildAiSnapshot,
  formatBrowserName,
  formatBytesMb,
  isAiDirty,
  isOllamaConfig,
  renderAddAccountModal,
  renderCommandPalette,
  renderPickerHud,
  renderRemoveAccountModal,
  renderSendConfirmModal,
  renderScheduleConfirmModal,
  renderSessionImportModal,
  renderSessionPreviewMarkup,
  renderSettingsPage,
  renderSettingsStatusMarkup,
  renderUpdateModal,
} from "./modules/modals.js";
import { inspectSessionPayload } from "./modules/session_preview.js";

const appEl = document.getElementById("app");
const toastRoot = document.getElementById("toast-root");
const store = createStore();
const holidayModuleCache = new Map();
const reducedMotionQuery = window.matchMedia?.("(prefers-reduced-motion: reduce)") || null;
const holidayEngine = createHolidayEngine(appEl);

let previewObserver = null;
let lastPreviewKey = "";
let settingsFlashTimer = 0;
let draggedPaths = [];
let html5DragDepth = 0;
let lastResumeDrop = null;
let presetSaveFlashTimer = 0;
let holidaySyncToken = 0;

const errMsg = (e) => e?.message || e;
const setStorage = (k, v) => { try { localStorage.setItem(k, v); } catch {} };

async function loadHolidayModule(themeId) {
  if (holidayModuleCache.has(themeId)) return holidayModuleCache.get(themeId);
  const loaders = {
    christmas: () => import("./modules/holidays/christmas.js"),
    new_year: () => import("./modules/holidays/new_year.js"),
  };
  const mod = loaders[themeId] ? await loaders[themeId]() : null;
  if (mod) holidayModuleCache.set(themeId, mod);
  return mod;
}

async function syncHolidayState({ forceRender = false } = {}) {
  const token = ++holidaySyncToken;
  const next = resolveHolidayState({
    mode: store.holidayMode,
    date: new Date(),
    reducedMotion: Boolean(reducedMotionQuery?.matches),
    windowFocused: store.windowFocused,
    pageVisible: !document.hidden,
    runningAccountCount: countActiveAccounts(store),
  });
  const prevTheme = store.holidayThemeId;
  document.documentElement.dataset.holiday = next.themeId;
  document.documentElement.dataset.holidayPaused = next.renderMotion ? "0" : "1";

  if (!next.shouldLoadModule) {
    store.holidayThemeId = "none";
    store.holidayLogoSvg = "";
    holidayEngine.setModule(null);
    holidayEngine.applyState(next);
    if (forceRender || prevTheme !== "none") render();
    return next;
  }

  const mod = await loadHolidayModule(next.themeId);
  if (token !== holidaySyncToken) return next;
  store.holidayThemeId = next.themeId;
  store.holidayLogoSvg = mod?.logoAccessorySvg || "";
  holidayEngine.setModule(mod);
  holidayEngine.applyState(next);
  if (forceRender || prevTheme !== next.themeId) render();
  return next;
}

function autoGrow(el) {
  if (!el) return;
  el.style.height = "auto";
  el.style.height = `${Math.max(el.scrollHeight, 22)}px`;
}

function fitAutoGrowTextareas(root = appEl) {
  for (const ta of root.querySelectorAll("textarea[data-auto-grow]")) autoGrow(ta);
}

function getResumeSnapshotByScope(scope) {
  return scope === "account"
    ? (store.configDrawerSnapshot?.resume || store.globalResume)
    : store.globalResume;
}

function ensureResumeDraft(scope) {
  if (!store.resumeDrafts[scope]) {
    store.resumeDrafts[scope] = buildResumeDraft(getResumeSnapshotByScope(scope)?.document || null);
  }
  return store.resumeDrafts[scope];
}

function syncResumeDraft(scope, snap, { collapseRaw = false } = {}) {
  if (store.resumeUi[scope]) store.resumeUi[scope].analysisError = "";
  if (scope === "global") store.globalResume = snap || store.globalResume;
  else if (store.configDrawerSnapshot) store.configDrawerSnapshot.resume = snap || store.configDrawerSnapshot.resume;
  store.resumeDrafts[scope] = buildResumeDraft(snap?.document || null);
  if (collapseRaw && store.resumeUi[scope]) store.resumeUi[scope].rawExpanded = false;
}

function syncPresetSaveUi() {
  if (store.activeView === "presets") {
    const slot = appEl.querySelector("[data-preset-save-status]");
    if (slot) slot.innerHTML = renderPresetSaveStatus(store);
    const saveBtn = appEl.querySelector("[data-save-global-preset]");
    if (saveBtn) {
      const dirty = isResumeDraftDirty(store.resumeDrafts.global, store.globalResume?.document)
        || strategyDirty(store);
      saveBtn.classList.toggle("is-dirty-pulse", dirty);
    }
  }
}

function flashPresetSaved() {
  clearTimeout(presetSaveFlashTimer);
  store.presetSaveFlash = "saved";
  syncPresetSaveUi();
  presetSaveFlashTimer = setTimeout(() => {
    store.presetSaveFlash = "";
    syncPresetSaveUi();
  }, 2600);
}

function resolveActiveResumeDropzone() {
  if (store.configDrawerAccountId && store.configDrawerTab === "resume") {
    return appEl.querySelector('.config-drawer [data-resume-dropzone]');
  }
  if (store.activeView === "presets" && store.presetSubTab === "resume") {
    return appEl.querySelector('.preset-page [data-resume-dropzone]');
  }
  return null;
}

function clearDropzoneStates({ includeImporting = false } = {}) {
  for (const dz of appEl.querySelectorAll("[data-resume-dropzone]")) {
    dz.classList.remove("is-drag-over", "is-drag-invalid");
    if (includeImporting) dz.classList.remove("is-importing");
  }
}

const DROPZONE_MODES = {
  valid: ["is-drag-over", "松开鼠标立即导入并更新简历", "支持 PDF / DOCX / MD / TXT", "upload", 18, ""],
  invalid: ["is-drag-invalid", "仅支持 PDF / DOCX / MD / TXT 格式", "不支持该文件类型", "alert", 18, ""],
  locked: ["is-drag-invalid", "运行中不可替换简历", "请先停止该账号任务", "alert", 18, ""],
  importing: ["is-importing", "正在解析简历内容…", "请稍候", "reload", 18, "spin"],
};

function setDropzoneState(dz, mode, subText = "") {
  for (const other of appEl.querySelectorAll("[data-resume-dropzone]")) {
    if (other !== dz) other.classList.remove("is-drag-over", "is-drag-invalid");
  }
  const spec = dz && DROPZONE_MODES[mode];
  if (!spec) return;
  dz.classList.remove("is-drag-over", "is-drag-invalid");
  dz.classList.add(spec[0]);
  const setText = (sel, text) => { const el = dz.querySelector(sel); if (el) el.textContent = text; };
  setText("[data-drop-title]", spec[1]);
  setText("[data-drop-sub]", mode === "locked" ? spec[2] : (subText || spec[2]));
  const iconEl = dz.querySelector("[data-drop-icon]");
  if (iconEl) iconEl.innerHTML = icon(spec[3], spec[4], spec[5]);
}

function updateDropzoneForPaths(dz, paths) {
  if (!dz) return clearDropzoneStates();
  const res = classifyDropPaths(paths, { locked: dz.dataset.locked === "1" });
  setDropzoneState(dz, res.mode, res.baseName);
}

async function runResumeAction(scope, payload, okMsg, { errPrefix = "简历操作失败", onError, collapseRaw = false, silentCancel = false } = {}) {
  const cmd = scope === "account" ? "account_resume_action" : "global_resume_action";
  const body = scope === "account" ? { ...payload, accountId: store.configDrawerAccountId } : payload;
  const requestUi = store.resumeUi[scope];
  const current = () => requestUi === store.resumeUi[scope] &&
    (scope !== "account" || body.accountId === store.configDrawerAccountId);
  try {
    const res = await invoke(cmd, body);
    if (!current()) return null;
    if (res === null || res === undefined) {
      onError?.();
      if (!silentCancel) render();
      return null;
    }
    syncResumeDraft(scope, res, { collapseRaw });
    if (okMsg) toast(okMsg);
    render();
    return res;
  } catch (err) {
    if (!current()) return null;
    onError?.();
    if (payload.action === "analyze" && requestUi.analysisCancelling && String(errMsg(err)).includes("取消")) {
      requestUi.analysisError = "";
      toast("已取消简历分析，未写入新画像");
      return null;
    }
    if (payload.action === "analyze") requestUi.analysisError = String(errMsg(err));
    toast(`${errPrefix}：${errMsg(err)}`, "error");
    render();
    return null;
  }
}

async function importResumeByPath(scope, filePath, dz) {
  if (dz?.dataset?.locked === "1") return toast("请先停止该账号任务，再拖入导入简历", "warn");
  if (!filePath || !RESUME_EXT_RE.test(filePath)) return toast("仅支持拖入 PDF、DOCX、MD 或 TXT 格式的简历文件", "warn");
  const base = fileBaseName(filePath);
  setDropzoneState(dz, "importing", base);
  await runResumeAction(scope, { action: "import", path: filePath }, `已导入简历：${base}`, {
    errPrefix: "导入简历失败",
    collapseRaw: true,
    onError: () => clearDropzoneStates({ includeImporting: true }),
  });
}

async function fileToBase64(file) {
  const buf = await file.arrayBuffer();
  const bytes = new Uint8Array(buf);
  let bin = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    bin += String.fromCharCode.apply(null, bytes.subarray(i, i + chunk));
  }
  return btoa(bin);
}

async function importResumeFromFile(scope, file, dz) {
  if (!file) return;
  if (dz?.dataset?.locked === "1") return toast("请先停止该账号任务，再导入简历", "warn");
  if (file.path && RESUME_EXT_RE.test(file.path)) return importResumeByPath(scope, file.path, dz);
  if (!RESUME_EXT_RE.test(file.name || "")) return toast("仅支持导入 PDF、DOCX、MD 或 TXT 格式的简历文件", "warn");
  if (file.size > MAX_RESUME_FILE_BYTES) return toast("简历文件超过 10 MB 上限", "error");
  setDropzoneState(dz, "importing", file.name);
  try {
    const dataBase64 = await fileToBase64(file);
    await runResumeAction(scope, { action: "importBytes", name: file.name, dataBase64 }, `已导入简历：${file.name}`, {
      errPrefix: "导入简历失败",
      collapseRaw: true,
      onError: () => clearDropzoneStates({ includeImporting: true }),
    });
  } catch (err) {
    clearDropzoneStates({ includeImporting: true });
    toast(`读取简历文件失败：${errMsg(err)}`, "error");
  }
}

async function handleNativeFileDrag(payload) {
  const p = payload || {};
  const dz = resolveActiveResumeDropzone();
  if (p.phase === "enter" || p.phase === "over") {
    if (p.phase === "enter" && Array.isArray(p.paths)) draggedPaths = p.paths;
    updateDropzoneForPaths(dz, draggedPaths);
  } else if (p.phase === "drop") {
    const paths = Array.isArray(p.paths) && p.paths.length ? p.paths : draggedPaths;
    draggedPaths = [];
    clearDropzoneStates();
    if (!dz || !paths.length) return;
    if (isDuplicateDrop(lastResumeDrop, paths, Date.now())) return;
    lastResumeDrop = makeDropStamp(paths, Date.now());
    const targetPath = pickSupportedResumePath(paths) || paths[0] || "";
    await importResumeByPath(dz.dataset.scope || "global", targetPath, dz);
  } else if (p.phase === "leave") {
    draggedPaths = [];
    clearDropzoneStates();
  }
}

async function saveDirtyResume(scope) {
  const snap = getResumeSnapshotByScope(scope);
  const draft = store.resumeDrafts[scope];
  if (!isResumeDraftDirty(draft, snap?.document || null)) return { saved: false, ok: true };
  const check = validateResumeSavePayload(draft, snap?.document || null);
  if (!check.ok) {
    toast(check.error, "warn");
    return { saved: false, ok: false };
  }
  const cmd = scope === "account" ? "account_resume_action" : "global_resume_action";
  const body = scope === "account" ? { ...check.payload, accountId: store.configDrawerAccountId } : check.payload;
  const res = await invoke(cmd, body);
  if (res && (scope === "global" || body.accountId === store.configDrawerAccountId)) syncResumeDraft(scope, res);
  return { saved: true, ok: true };
}

function commitResumeSkills(inputEl) {
  const scope = inputEl.dataset.scope || "global";
  const draft = ensureResumeDraft(scope);
  if (!draft.profile) draft.profile = { summary: "", skills: [], experiences: [], strengths: [] };
  const raw = inputEl.value;
  if (!raw.trim()) return;
  const { items, addedCount, capped } = appendSkills(draft.profile.skills, raw);
  draft.profile.skills = items;
  inputEl.value = "";
  if (capped) toast(`核心技能最多保留 ${MAX_PROFILE_ITEMS} 项`, "warn");
  if (addedCount > 0 || capped) {
    // Keep the focused field and the clicked Save target alive during blur.
    const wall = inputEl.closest(".skill-wall");
    if (wall) {
      wall.querySelectorAll(".skill-chip").forEach(chip => chip.remove());
      inputEl.insertAdjacentHTML("beforebegin", renderSkillChips(items, scope));
      inputEl.hidden = items.length >= MAX_PROFILE_ITEMS;
      const counter = wall.closest(".persona-skills-card")?.querySelector(".persona-count");
      if (counter) counter.textContent = `${items.length} / ${MAX_PROFILE_ITEMS}`;
    }
    syncPresetSaveUi();
  }
}

const pickRegistryNums = (reg) => ({
  maxConcurrentRuns: Number(reg?.maxConcurrentRuns ?? 6),
  softConcurrentWarning: Number(reg?.softConcurrentWarning ?? 4),
  idleUnloadMinutes: Number(reg?.idleUnloadMinutes ?? 15),
  llmMaxConcurrency: Number(reg?.llmMaxConcurrency ?? 3),
});

function syncSettingsHeaderState() {
  if (store.activeView !== "settings") return;
  const statusEl = appEl.querySelector("[data-settings-status]");
  if (statusEl) statusEl.innerHTML = renderSettingsStatusMarkup(store);
  const saveBtn = appEl.querySelector("[data-save-all-settings]");
  if (saveBtn) {
    const dirty = isAiDirty(store);
    saveBtn.disabled = !dirty || !!store.llmSaving || !!store.llmTesting;
    saveBtn.classList.toggle("is-dirty", dirty);
  }
  const advEl = appEl.querySelector('[data-summary="settingsAdvanced"]');
  const llm = store.globalPresetDraft?.llm;
  if (advEl && llm) advEl.textContent = `Temp ${llm.temperature ?? 0.4} · ${llm.context_messages ?? 16} 条上下文`;
}

function flashSettingsSaved(kind = "auto") {
  store.settingsSaveFlash = kind;
  if (settingsFlashTimer) clearTimeout(settingsFlashTimer);
  syncSettingsHeaderState();
  settingsFlashTimer = setTimeout(() => {
    settingsFlashTimer = 0;
    store.settingsSaveFlash = "";
    syncSettingsHeaderState();
  }, 2400);
}

function toast(msg, tone = "ok") {
  if (!toastRoot || !msg) return;
  const el = document.createElement("div");
  el.className = `toast ${tone}`;
  el.innerHTML = `${icon(tone === "ok" ? "check" : "alert", 14)}<span>${esc(msg)}</span>`;
  toastRoot.appendChild(el);
  setTimeout(() => el.remove(), 3400);
}

function applyTheme(pref) {
  store.themePref = pref in { light: 1, dark: 1, system: 1 } ? pref : "light";
  const resolved = store.themePref === "system"
    ? (window.matchMedia?.("(prefers-color-scheme: dark)").matches ? "dark" : "light")
    : store.themePref;
  document.documentElement.dataset.theme = resolved;
  setStorage(THEME_KEY, store.themePref);
  invoke("set_theme", { dark: resolved === "dark" }).catch(() => {});
}

function applyPrivacy(on) {
  store.privacyMasked = !!on;
  document.documentElement.classList.toggle("privacy-on", store.privacyMasked);
  setStorage(PRIVACY_KEY, store.privacyMasked ? "1" : "0");
}

function accountAlias(platform, typed) {
  if (typed?.trim()) return typed.trim();
  const name = PLATFORM_MAP[platform]?.name || "账号";
  const used = new Set([...store.accounts.values()].map(card => card.alias));
  let i = 1;
  while (used.has(`${name} · ${i}`)) i++;
  return `${name} · ${i}`;
}

const MODAL_RESET = {
  addAccount: () => {
    if (store.creatingAccount) return;
    store.addAccountOpen = false;
    store.addAccountAlias = "";
    store.addAccountNote = "";
  },
  removeAccount: () => { store.removeAccountId = null; },
  sendConfirm: () => { store.sendConfirm = null; },
  scheduleConfirm: () => { store.scheduleConfirm = null; },
  autoReplyConfirm: () => { store.autoReplyConfirm = null; },
  historyDetail: () => { store.historyDetail = null; },
  sessionImport: () => { store.sessionImportModal = null; },
  update: () => { if (!store.updateApplying) { store.updateModalOpen = false; store.updateError = ""; } },
  palette: () => { store.paletteOpen = false; },
};

function closeModal(name) {
  if (!MODAL_RESET[name]) return;
  MODAL_RESET[name]();
  render();
}

const isBlockingOverlayOpen = () => Boolean(
  store.configDrawerAccountId || store.addAccountOpen || store.removeAccountId
  || store.sendConfirm || store.scheduleConfirm || store.autoReplyConfirm || store.historyDetail || store.sessionImportModal
  || store.updateModalOpen || store.paletteOpen,
);

function clearPickerState() {
  store.pickerActive = false;
  store.pickerHudText = "";
  store.pickerHudTone = "info";
  document.documentElement.classList.remove("is-window-picking");
}

function updatePickerHudInPlace(win) {
  let msg = "请拖至已打开招聘网页的 Chrome / Edge 窗口";
  let tone = "warn";
  if (win && !win.isSelf && win.browser) {
    const bName = formatBrowserName(win.browser);
    const pm = PLATFORM_MAP[win.detectedPlatform || win.detected_platform || ""];
    const rawTitle = String(win.windowTitle || win.window_title || "").trim();
    const titleShort = rawTitle.length > 26 ? `${rawTitle.slice(0, 26)}…` : rawTitle;
    if (pm) {
      msg = `松开导入：${bName} · ${pm.name}${titleShort ? `（${titleShort}）` : ""}`;
      tone = "ready";
    } else {
      msg = `松开选择：${bName}（未识别平台，可手动指定）`;
      tone = "info";
    }
  }
  store.pickerHudText = msg;
  store.pickerHudTone = tone;
  const hud = appEl.querySelector("[data-picker-hud]");
  const txt = hud?.querySelector("[data-picker-hud-text]");
  if (hud && txt) {
    hud.className = `picker-hud tone-${tone}`;
    txt.textContent = msg;
  }
}

function syncPreviewViewport(force = false) {
  const slot = appEl.querySelector("[data-preview-viewport]");
  const acctId = store.previewAccountId;
  const visible = store.activeView === "accounts" && !!acctId && !isBlockingOverlayOpen() && !!slot;
  let payload = { accountId: acctId || null, visible: false, x: 0, y: 0, width: 0, height: 0 };
  if (visible) {
    const r = slot.getBoundingClientRect();
    const x = Math.max(0, Math.round(r.x));
    const y = Math.max(0, Math.round(r.y));
    const w = Math.min(Math.round(window.innerWidth - x), Math.round(r.width));
    const h = Math.min(Math.round(window.innerHeight - y), Math.round(r.height));
    if (w >= 40 && h >= 40) payload = { accountId: acctId, visible: true, x, y, width: w, height: h };
  }
  const key = JSON.stringify(payload);
  if (!force && key === lastPreviewKey) return;
  lastPreviewKey = key;
  invoke("account_preview_viewport", payload).catch(() => {});
}

function watchPreviewViewport() {
  if (previewObserver) { previewObserver.disconnect(); previewObserver = null; }
  const slot = appEl.querySelector("[data-preview-viewport]");
  if (slot) {
    previewObserver = new ResizeObserver(() => syncPreviewViewport(false));
    previewObserver.observe(slot);
  }
  syncPreviewViewport(false);
}

function queueCardPatch(accountId) {
  if (!accountId) return;
  store.dirtyCards.add(accountId);
  if (store.patchRaf) return;
  store.patchRaf = requestAnimationFrame(() => {
    store.patchRaf = 0;
    const ids = [...store.dirtyCards];
    store.dirtyCards.clear();
    if (store.activeView !== "accounts") return;
    for (const id of ids) {
      const card = store.accounts.get(id);
      const el = appEl.querySelector(`[data-account-card="${CSS.escape(id)}"]`);
      if (card && el) patchAccountCard(el, card, store.previewAccountId === id);
    }
  });
}

// A list requested before a control acknowledgement can arrive afterwards.
// Coalesce overlapping reads and discard snapshots that predate a transition.
let accountRefresh = null;
let refreshAgain = false;
function invalidateAccountRead() {
  if (accountRefresh) refreshAgain = true;
}
function loadAccounts() {
  if (accountRefresh) {
    refreshAgain = true;
    return accountRefresh;
  }
  accountRefresh = (async () => {
    do {
      refreshAgain = false;
      const res = await invoke("accounts_list");
      if (!refreshAgain) applyAccountList(res);
    } while (refreshAgain);
  })().finally(() => { accountRefresh = null; });
  return accountRefresh;
}
function applyAccountList(res) {
  const nextMap = new Map();
  const order = [];
  for (const raw of (res?.accounts || [])) {
    const card = normalizeCard(raw);
    if (!card.id) continue;
    nextMap.set(card.id, card);
    order.push(card.id);
  }
  store.accounts = nextMap;
  if (res?.dataDir) store.dataDir = res.dataDir;
  store.customDataDir = !!res?.customDataDir;
  store.accountOrder = order;
  setRegistryFromPayload(store, res?.registry);
  store.lastSavedRegistryJson = JSON.stringify(pickRegistryNums(store.registry));
  for (const id of [...store.selectedIds]) if (!nextMap.has(id)) store.selectedIds.delete(id);
}

async function reconcileControl(ids, action) {
  const pending = () => ids.some(id => {
    const card = store.accounts.get(id);
    if (!card || !(card.active || card.paused || card.scheduled)) return false;
    return action === "stop" || card.paused !== (action === "pause");
  });
  for (const delay of [0, 240, 450, 900, 1400]) {
    if (delay) await new Promise(resolve => setTimeout(resolve, delay));
    await loadAccounts();
    if (!pending()) break;
  }
  if (pending()) toast("控制请求已发出，正在等当前步骤结束。请查看账号状态。", "warn");
  render();
}

async function loadGlobalPreset() {
  try {
    const res = await invoke("global_preset_get");
    if (res?.config) {
      store.globalPreset = normalizeConfig(res.config);
      store.globalPresetDraft = structuredClone(store.globalPreset);
      if (!store.llmSavedSnapshot) store.llmSavedSnapshot = buildAiSnapshot(store.globalPresetDraft.llm, store.llm);
    }
    if (res?.resume) syncResumeDraft("global", res.resume, { collapseRaw: false });
  } catch (err) { toast(`加载全局配置失败：${errMsg(err)}`, "error"); }
}

async function loadLlmStatus() {
  try {
    const res = await invoke("llm_action", { action: "status" });
    if (res) store.llm = { ...store.llm, ...res };
    if (store.globalPresetDraft?.llm && !isAiDirty(store)) {
      store.llmSavedSnapshot = buildAiSnapshot(store.globalPresetDraft.llm, store.llm);
    }
  } catch (err) { toast(`读取 AI 配置失败：${errMsg(err)}`, "error"); }
}

function historyFilters() {
  return {
    accountId: store.historyAccountId || undefined,
    platform: store.historyPlatform || undefined,
    status: store.historyStatus || undefined,
    query: store.historySearch.trim() || undefined,
  };
}

let historyRequest = 0;
async function loadDeliveries(offset = 0) {
  const seq = ++historyRequest;
  try {
    const result = await invoke("all_deliveries", { ...historyFilters(), offset, limit: 120 });
    if (seq !== historyRequest) return;
    store.historyOffset = offset;
    store.deliveriesData = result || { items: [], total: 0 };
  } catch (err) {
    if (seq !== historyRequest) return;
    store.deliveriesData = { items: [], total: 0 };
    toast(`加载投递记录失败：${errMsg(err)}`, "error");
  }
}

let greetingsRequest = 0;
async function loadGreetings() {
  const accountId = store.historyAccountId;
  const seq = ++greetingsRequest;
  store.greetingsData = { items: [], total: 0 };
  if (!accountId) return;
  try {
    const result = await invoke("account_greetings_list", { accountId });
    if (seq === greetingsRequest && accountId === store.historyAccountId) store.greetingsData = result;
  } catch (err) {
    if (seq === greetingsRequest) toast(`读取招呼记录失败：${errMsg(err)}`, "error");
  }
}

async function loadSelectedConversation() {
  const selected = currentContact(store);
  if (!selected) return;
  const { account_id: accountId, job_id: jobId } = selected;
  store.replySelectedKey = conversationKey(accountId, jobId);
  const session = replySession(store, accountId, jobId);
  if (session.fresh || session.busy) return;
  const seq = ++session.sequence;
  const saved = await invoke("account_reply_conversation", { accountId, jobId }).catch(() => null);
  if (session.sequence === seq && saved?.jobId === jobId) session.context = saved.context;
}

let replyRequest = 0;
async function loadReplies() {
  const seq = ++replyRequest;
  try {
    const result = await invoke("all_replies", { accountId: store.replyAccountId || undefined, limit: 100 });
    if (seq !== replyRequest) return;
    store.repliesData = result || { items: [], contacts: [], events: [], total: 0 };
    await loadSelectedConversation();
  } catch (err) {
    if (seq !== replyRequest) return;
    store.repliesData = { items: [], contacts: [], events: [], total: 0 };
    toast(`加载消息失败：${errMsg(err)}`, "error");
  }
}

async function runAutoReply(target, independentQuota) {
  const { accountId, jobId } = target;
  const selected = currentContact(store);
  const session = replySession(store, accountId, jobId);
  store.autoReplyConfirm = null;
  if (!selected?.confirmed || selected.account_id !== accountId || selected.job_id !== jobId ||
      session.busy || session.text?.trim()) {
    render();
    return toast("目标会话或草稿已变化，没有发起回复", "warn");
  }
  const sequence = ++session.sequence;
  session.busy = "正在检查招聘方的最新消息…";
  session.fresh = false;
  session.resultNote = "";
  render();
  try {
    const result = await invoke("account_auto_reply_action", {
      accountId, jobId, action: "reply_job", independentQuota,
    });
    if (sequence !== session.sequence) return;
    session.replyId = null;
    session.resultNote = result?.note || "未收到明确结果，请检查记录";
    const saved = await invoke("account_reply_conversation", { accountId, jobId }).catch(() => null);
    if (sequence === session.sequence && saved?.jobId === jobId) session.context = saved.context;
    await Promise.all([loadAccounts(), loadReplies()]);
    toast(session.resultNote, result?.status === "completed" ? "ok" : "warn");
  } catch (err) {
    session.resultNote = errMsg(err);
    toast("自动回复未完成，" + session.resultNote, "error");
  } finally {
    if (sequence === session.sequence) session.busy = "";
    render();
  }
}

async function runReplyAction(accountId, jobId, action) {
  const selected = currentContact(store);
  if (selected?.account_id !== accountId || selected?.job_id !== jobId) {
    return toast("会话已变化，请重新选择", "warn");
  }
  const session = replySession(store, accountId, jobId);
  if (session.busy) return;
  session.resultNote = "";
  const request = { accountId, jobId, action };
  if (action !== "read" && (!session.fresh || !session.context?.canReply)) {
    return toast("请先读取最新对话", "warn");
  }
  if (action === "send") {
    request.message = session.text.trim();
    if (!request.message) return toast("请输入回复内容", "warn");
    request.replyId = session.replyId || undefined;
    request.contextHash = session.context.fingerprint;
  }
  const seq = ++session.sequence;
  session.busy = { read: "正在读取对话…", generate: "正在生成草稿…", send: "正在核对并发送…" }[action];
  render();
  try {
    const result = await invoke("account_reply_action", request);
    if (session.sequence !== seq) return;
    if (result?.job?.job_id !== jobId || !result.context ||
        result.status !== { read: "ready", generate: "draft", send: "sent" }[action]) {
      throw new Error("未收到本会话的明确结果，请先核对平台记录");
    }
    const changed = session.context?.fingerprint && session.context.fingerprint !== result.context.fingerprint;
    session.context = result.context;
    session.fresh = true;
    session.replyId = result.draft?.id || null;
    if (action === "send") {
      session.text = "";
      toast("平台已确认回复送达");
    } else if (action === "generate" || !session.text) {
      session.text = result.draft?.message || "";
    } else if (changed) {
      session.replyId = null;
      toast("有新消息，请重新核对草稿后再发送", "warn");
    }
    // The "needs my attention" flag belongs to a single incoming turn.
    // A fresh read may change that flag even when there is no outgoing text.
    await loadReplies();
  } catch (err) {
    session.fresh = false;
    toast(`${{ read: "读取失败", generate: "生成失败", send: "发送未确认，已保留草稿" }[action]}：${errMsg(err)}`, "error");
  } finally {
    session.busy = "";
    render();
  }
}

let logsRequest = 0;
async function loadLogs() {
  const seq = ++logsRequest;
  try {
    const rows = await invoke("all_logs", { accountId: store.logAccountId || undefined, level: store.logLevel || undefined, query: store.logSearch.trim() || undefined, limit: 250 });
    if (seq === logsRequest) store.logsData = rows || { items: [], total: 0 };
  } catch (err) {
    if (seq !== logsRequest) return;
    store.logsData = { items: [], total: 0 };
    toast(`加载日志失败：${errMsg(err)}`, "error");
  }
}

function closePreview({ doRender = true } = {}) {
  store.previewAccountId = null;
  store.previewLoading = false;
  syncPreviewViewport(true);
  if (doRender) render();
}

async function navigatePreview(accountId, action, errPrefix) {
  store.previewLoading = true;
  render();
  syncPreviewViewport(true);
  try {
    await invoke("account_browser_navigate", { accountId, action });
    if (store.previewAccountId !== accountId) return;
    store.previewLoading = false;
    syncPreviewViewport(true);
    await loadAccounts();
    if (store.previewAccountId !== accountId) return;
    render();
    syncPreviewViewport(true);
  } catch (err) {
    if (store.previewAccountId !== accountId) return;
    store.previewLoading = false;
    toast(`${errPrefix}：${errMsg(err)}`, "error");
    render();
  }
}

async function openPreview(accountId, { attachOnly = false } = {}) {
  store.activeView = "accounts";
  store.configDrawerAccountId = null;
  store.previewAccountId = accountId;
  const card = store.accounts.get(accountId);
  const plan = attachOnly ? { mode: "attach", action: null, navLocked: true } : resolveOpenPreviewPlan(card);
  if (plan.mode === "attach") {
    store.previewLoading = false;
    render();
    syncPreviewViewport(true);
    return;
  }
  await navigatePreview(accountId, plan.action, "打开预览失败");
}

async function openConfigDrawer(accountId) {
  closePreview({ doRender: false });
  store.configDrawerAccountId = accountId;
  store.configDrawerTab = "filters";
  store.drawerAccordions = { platform: false, advanced: false };
  store.paceCustomMode.account = false;
  try {
    const snap = await invoke("account_snapshot", { accountId });
    if (store.configDrawerAccountId !== accountId) return;
    store.configDrawerSnapshot = snap;
    store.configDrawerDraft = normalizeConfig(snap?.config || store.globalPreset);
    store.configDrawerOverrides = structuredClone(snap?.overrides || {});
    store.configDrawerOverrideKeys = snap?.overrideKeys || [];
    store.resumeDrafts.account = buildResumeDraft((snap?.resume || store.globalResume)?.document || null);
    store.resumeUi.account = store.accountAnalyses.get(accountId) || { rawExpanded: false, analyzing: false };
    render();
  } catch (err) {
    if (store.configDrawerAccountId !== accountId) return;
    store.configDrawerAccountId = null;
    toast(`读取账号配置失败：${errMsg(err)}`, "error");
    render();
  }
}

async function switchView(view) {
  if (view !== "accounts" && store.previewAccountId) {
    closePreview({ doRender: false });
  }
  store.activeView = view;
  if (view === "presets" && !store.globalPresetDraft) await loadGlobalPreset();
  else if (view === "history") await loadDeliveries();
  else if (view === "replies") await loadReplies();
  else if (view === "logs") await loadLogs();
  else if (view === "settings") {
    store.llmModelMenuOpen = false;
    await loadLlmStatus();
    if (!store.globalPresetDraft) await loadGlobalPreset();
    if (store.globalPresetDraft?.llm && !store.llmSavedSnapshot) {
      store.llmSavedSnapshot = buildAiSnapshot(store.globalPresetDraft.llm, store.llm);
    }
  }
  render();
}

const LOGIN_STATE_LABELS = {
  authenticated: "已登录",
  "signed-out": "待扫码登录",
  verification: "需要安全验证",
  restricted: "平台限制访问，请暂停使用并按网站提示处理",
  unknown: "暂未识别（请打开预览确认）",
};

async function checkAccountLogins(accountIds) {
  const ids = (Array.isArray(accountIds) && accountIds.length ? accountIds : store.accountOrder)
    .filter((id) => store.accounts.has(id) && !store.checkingLoginIds.has(id));
  if (!ids.length) return;
  const isBatch = ids.length > 1 || !Array.isArray(accountIds);
  for (const id of ids) store.checkingLoginIds.add(id);
  if (isBatch) store.checkingAllLogins = true;
  render();
  try {
    const payload = ids.length === 1 ? { accountId: ids[0] } : { accountIds: ids };
    const res = await invoke("account_check_login", payload);
    const items = Array.isArray(res?.results) ? res.results : [];
    const counts = { authenticated: 0, "signed-out": 0, verification: 0, restricted: 0, unknown: 0, failed: 0 };
    for (const item of items) {
      if (!item?.ok) { counts.failed++; continue; }
      const card = store.accounts.get(item.accountId);
      if (card) applyLoginStateToCard(card, item.loginState);
      const st = card?.loginState || "unknown";
      counts[st] = (counts[st] || 0) + 1;
    }
    if (ids.length === 1 && items[0]) {
      const card = store.accounts.get(ids[0]);
      const name = card?.alias || ids[0];
      if (!items[0].ok) {
        toast(`检测「${name}」失败：${items[0].error || "未知错误"}`, "error");
      } else {
        const st = card?.loginState || "unknown";
        toast(`「${name}」状态：${LOGIN_STATE_LABELS[st] || st}`, st === "authenticated" ? "ok" : st === "unknown" ? "info" : "warn");
      }
    } else {
      const parts = [];
      if (counts.authenticated) parts.push(`${counts.authenticated} 个已登录`);
      if (counts["signed-out"]) parts.push(`${counts["signed-out"]} 个待登录`);
      if (counts.verification) parts.push(`${counts.verification} 个需验证`);
      if (counts.restricted) parts.push(`${counts.restricted} 个平台限制访问`);
      if (counts.unknown) parts.push(`${counts.unknown} 个未识别`);
      if (counts.failed) parts.push(`${counts.failed} 个失败`);
      toast(`状态检测完成：${parts.join("，") || "无账号"}`, counts.failed || counts.verification || counts.restricted ? "warn" : "ok");
    }
  } catch (err) {
    toast(`检测账号状态失败：${errMsg(err)}`, "error");
  } finally {
    for (const id of ids) store.checkingLoginIds.delete(id);
    if (isBatch) store.checkingAllLogins = false;
    render();
  }
}

function buildCommands() {
  return [
    ...NAV_ITEMS.map((n) => ({ id: `v-${n.id}`, title: n.label, group: "导航", icon: n.icon, run: () => switchView(n.id) })),
    { id: "act-add", title: "添加平台账号", group: "操作", icon: "plus", run: () => { store.addAccountOpen = true; render(); } },
    { id: "act-check-login", title: "检测全部账号登录状态", group: "操作", icon: "shield", run: () => checkAccountLogins(null) },
    { id: "act-update", title: "检查软件更新", group: "操作", icon: "download", run: () => checkAppUpdate({ silent: false }) },
    { id: "act-privacy", title: store.privacyMasked ? "关闭隐私遮罩" : "开启隐私遮罩", group: "操作", icon: "eye", run: () => { applyPrivacy(!store.privacyMasked); render(); } },
    { id: "act-theme", title: "切换深浅色主题", group: "操作", icon: "sun", run: () => { applyTheme(document.documentElement.dataset.theme === "dark" ? "light" : "dark"); render(); } },
    ...[...store.accounts.values()].map((a) => ({
      id: `pv-${a.id}`, title: `预览视口：${a.alias}`, group: "账号", icon: "monitor", keywords: a.platform, run: () => openPreview(a.id),
    })),
  ];
}

const getCfgByScope = (scope) => (scope === "account" ? store.configDrawerDraft : store.globalPresetDraft);

function mergeOverride(path, value) {
  const parts = path.split(".");
  let cur = store.configDrawerOverrides;
  for (let i = 0; i < parts.length - 1; i++) {
    cur[parts[i]] ||= {};
    cur = cur[parts[i]];
  }
  cur[parts[parts.length - 1]] = structuredClone(value);
}

function syncOverride(scope, path, value) {
  if (scope === "account") {
    mergeOverride(path, value);
    return;
  }
  clearTimeout(presetSaveFlashTimer);
  store.presetSaveFlash = "";
  syncPresetSaveUi();
}

function editBatch(el, scope, cfg) {
  const { stratBatchId, batchKey } = el.dataset;
  const row = cfg.schedule?.batches?.find(b => b.id === stratBatchId);
  if (!row || !["quantity", "rest_minutes", "start", "end", "platform"].includes(batchKey)) return;
  const numeric = ["quantity", "rest_minutes"].includes(batchKey);
  row[batchKey] = numeric && el.value !== "" ? Number(el.value) : el.value;
  syncOverride(scope, "schedule.batches", cfg.schedule.batches);
  // Replacing a focused input during blur drops the subsequent Save click.
  const preview = el.closest(".flush-section")?.querySelector(".timeline-box");
  if (preview) preview.outerHTML = renderScheduleTimeline(cfg.schedule.batches);
}

function setPlatformFilter(cfg, scope, key, raw) {
  const value = raw.trim();
  if (value) cfg.search.filters[key] = value;
  else delete cfg.search.filters[key];
  // An explicit blank in an account cancels an inherited site-specific filter.
  syncOverride(scope, `search.filters.${key}`, value);
  updateRuleSummaries(scope);
}

function setCity(scope, cfg, city) {
  if (city && city !== cfg.search.city) {
    cfg.search.city = city;
    syncOverride(scope, "search.city", city);
    if (cfg.search.filters?.["工作区域"]) {
      setPlatformFilter(cfg, scope, "工作区域", "");
      toast("城市已切换，请按需重新选择工作区域");
    }
  }
  render();
}

function strategyProblem(cfg) {
  const integer = (n, min, max) => Number.isSafeInteger(n) && n >= min && n <= max;
  if (!integer(cfg.run.max_sends, 1, 2000)) return "单次目标请填写 1 至 2000 的整数";
  if (cfg.run.daily_limit != null && !integer(cfg.run.daily_limit, 1, 2000)) return "每日上限请留空或填写 1 至 2000 的整数";
  if (cfg.search.max_jobs != null && !integer(cfg.search.max_jobs, 1, Number.MAX_SAFE_INTEGER)) return "新增浏览上限请留空或填写正整数";
  if (cfg.search.max_scrolls != null && !integer(cfg.search.max_scrolls, 0, Number.MAX_SAFE_INTEGER)) return "追加加载次数请留空或填写非负整数";
  const { salary_min: lo, salary_max: hi } = cfg.match;
  if ([lo, hi].some(v => v != null && !integer(v, 0, Number.MAX_SAFE_INTEGER))) return "月薪请填写非负整数，留空表示不限";
  if (lo != null && hi != null && lo > hi) return "月薪下限不能高于上限";
  for (const [idx,b] of (cfg.schedule?.batches || []).entries()) {
    const prefix = `排程第 ${idx + 1} 段`;
    if (!integer(b.quantity, 1, 2000)) return prefix + "的数量需为 1 至 2000 的整数";
    if (!integer(b.rest_minutes, 0, 1440)) return prefix + "的休息分钟数需为 0 至 1440 的整数";
    if (!b.start || !b.end || b.end <= b.start) return prefix + "的结束时间须晚于开始时间";
  }
  return "";
}

function getTagListAccessor(cfg, field) {
  if (!cfg) return null;
  if (field === "search.keywords") {
    return { get: () => cfg.search.keywords || [], set: (next) => { cfg.search.keywords = next; }, overridePath: field };
  }
  if (field.startsWith("match.business.")) {
    const sub = field.slice("match.business.".length);
    return {
      get: () => cfg.match?.business?.[sub] || [],
      set: (next) => { cfg.match.business ||= { enabled: true, include_any: [], exclude: [] }; cfg.match.business[sub] = next; },
      overridePath: field,
    };
  }
  if (field.startsWith("match.")) {
    const sub = field.slice("match.".length);
    return { get: () => cfg.match?.[sub] || [], set: (next) => { cfg.match[sub] = next; }, overridePath: field };
  }
  return null;
}

function updateRuleSummaries(scope) {
  const cfg = getCfgByScope(scope);
  if (!cfg) return;
  const pfEl = appEl.querySelector(`[data-summary="platform"][data-scope="${scope}"]`);
  if (pfEl) {
    const pfSum = summarizePlatformFilters(cfg.platform || "boss", cfg.search.filters);
    pfEl.textContent = pfSum.text || "默认跟随网页条件";
    pfEl.classList.toggle("has-value", pfSum.count > 0);
  }
  const advEl = appEl.querySelector(`[data-summary="advanced"][data-scope="${scope}"]`);
  if (advEl) {
    const advSum = summarizeAdvancedRules(cfg);
    advEl.textContent = advSum.text;
    advEl.classList.toggle("has-value", advSum.activeCount > 0);
  }
}

function syncTagBoxDOM(box, field, scope, list) {
  const input = box?.querySelector("[data-tag-input]");
  if (!input) return;
  for (const pill of [...box.querySelectorAll(".tag-pill")]) pill.remove();
  input.insertAdjacentHTML("beforebegin", renderTagPillsMarkup(field, list, input.disabled, scope));
  input.placeholder = list.length ? "" : (input.dataset.placeholder || "");
}

function commitTagsFromText(inputEl, rawText, { remainder = "" } = {}) {
  const field = inputEl?.dataset?.tagInput;
  const scope = inputEl?.dataset?.scope || "global";
  const acc = getTagListAccessor(getCfgByScope(scope), field);
  if (!acc) return false;
  const additions = String(rawText || "").split(/[，,、；;\n]+/).map((s) => s.trim()).filter(Boolean);
  inputEl.value = remainder;
  if (!additions.length) return false;
  const current = [...acc.get()].map((s) => String(s).trim()).filter(Boolean);
  let changed = false;
  for (const item of additions) {
    if (!current.includes(item)) { current.push(item); changed = true; }
  }
  if (changed) {
    acc.set(current);
    syncOverride(scope, acc.overridePath, current);
    syncTagBoxDOM(inputEl.closest("[data-tag-box]"), field, scope, current);
    updateRuleSummaries(scope);
  }
  return changed;
}

async function applyAccountConfigSave(accountId, payload, okMsg, errPrefix = "保存失败") {
  try {
    const res = await invoke("account_save_config", { accountId, ...payload });
    if (res && store.configDrawerAccountId === accountId) {
      store.configDrawerDraft = normalizeConfig(res.effectiveConfig);
      store.configDrawerSnapshot.config = structuredClone(res.effectiveConfig);
      store.configDrawerSnapshot.overrides = structuredClone(res.overrides || {});
      store.configDrawerOverrides = res.overrides || {};
      store.configDrawerOverrideKeys = res.overrideKeys || [];
    }
    toast(okMsg);
    await loadAccounts();
    render();
  } catch (err) { toast(`${errPrefix}：${errMsg(err)}`, "error"); }
}

function pendingKey(llmCfg) {
  return isOllamaConfig(llmCfg, store.llm) ? "" : String(store.llmKeyDraft || "").trim();
}

async function runSessionImport(extraArgs, formatOkMsg, fallbackErr) {
  const m = store.sessionImportModal;
  if (!m) return;
  m.busy = true;
  m.error = "";
  render();
  try {
    const res = await invoke("session_import_and_create", {
      platform: m.platform,
      alias: (m.alias || "").trim() || undefined,
      ...extraArgs,
    });
    const pm = PLATFORM_MAP[m.platform] || PLATFORM_MAP.boss;
    store.sessionImportModal = null;
    await loadAccounts();
    toast(formatOkMsg(pm, res));
    render();
  } catch (e) {
    m.busy = false;
    m.error = String(errMsg(e) || fallbackErr);
    render();
  }
}

async function checkAppUpdate({ silent = false } = {}) {
  if (store.updateChecking) return;
  store.updateChecking = true;
  if (!silent) store.updateError = "";
  render();
  try {
    const info = await invoke("app_check_update");
    store.updateInfo = info || null;
    store.updateError = "";
    if (info?.hasUpdate) {
      if (silent) toast(`发现新版本 v${info.latestVersion}，点击顶栏即可更新`, "info");
      else store.updateModalOpen = true;
    } else if (!silent && info) {
      toast(`当前已是最新版本（v${info.currentVersion}）`);
    }
  } catch (err) {
    if (!silent) {
      store.updateError = String(errMsg(err) || "无法连接 GitHub");
      toast(`检查更新失败：${store.updateError}`, "error");
    }
  } finally {
    store.updateChecking = false;
    render();
  }
}

async function applyAppUpdate({ openOnly = false } = {}) {
  const info = store.updateInfo;
  if (!info || store.updateApplying) return;
  if (openOnly) {
    return invoke("app_apply_update", { openOnly: true, releaseUrl: info.releaseUrl })
      .catch((e) => toast(`打开页面失败：${errMsg(e)}`, "error"));
  }
  store.updateApplying = true;
  store.updateError = "";
  store.updateProgress = { downloaded: 0, total: info.assetSize || null, phase: "downloading" };
  render();
  try {
    await invoke("app_apply_update", {
      downloadUrl: info.downloadUrl,
      expectedSha256: info.expectedSha256 || undefined,
      releaseUrl: info.releaseUrl,
    });
    toast("更新完成，正在重启 JobMother…");
  } catch (err) {
    store.updateApplying = false;
    store.updateProgress = null;
    store.updateError = String(errMsg(err) || "更新失败");
    render();
  }
}

const VIEW_RENDERERS = {
  accounts: renderAccountsPage,
  presets: renderGlobalPresetPage,
  history: renderHistoryPage,
  replies: renderRepliesPage,
  logs: renderLogsPage,
  settings: renderSettingsPage,
};

// A full render replaces the conversation pane even for an unrelated modal.
let renderedChat = null;
function render() {
  const prevChat = appEl.querySelector(".chat-scroll");
  const prevChatTop = prevChat?.scrollTop || 0;
  const prevAtEnd = !prevChat || prevChat.scrollHeight - prevChat.clientHeight - prevChatTop <= 2;
  const prevMainScroll = appEl.querySelector(".main-area")?.scrollTop ?? 0;
  const prevDrawerScroll = appEl.querySelector(".drawer-body")?.scrollTop ?? 0;
  const prevView = appEl.dataset.view || "";
  const prevDrawerId = appEl.dataset.drawerId || "";

  const body = VIEW_RENDERERS[store.activeView]?.(store) || "";
  const overlays = [
    renderPreviewDrawer(store),
    renderAccountConfigDrawer(store),
    renderHistoryDetailModal(store.historyDetail),
    renderAddAccountModal(store),
    renderRemoveAccountModal(store),
    renderSendConfirmModal(store),
    renderScheduleConfirmModal(store),
    renderAutoReplyConfirm(store),
    renderSessionImportModal(store),
    renderUpdateModal(store),
    renderCommandPalette(buildCommands(), store),
    renderPickerHud(store),
  ].join("");

  const flushCls = (store.activeView === "presets" || store.activeView === "settings") ? " main-area--flush" : "";
  hideGlobalTooltip({ resetHandoff: true });
  appEl.innerHTML = `${renderTitlebar(store)}<div class="app-body">${renderSidebar(store)}<main class="main-area${flushCls}">${body}</main></div>${overlays}`;
  appEl.dataset.view = store.activeView;
  appEl.dataset.drawerId = store.configDrawerAccountId || "";

  if (prevView === store.activeView && prevMainScroll > 0) {
    const main = appEl.querySelector(".main-area");
    if (main) main.scrollTop = prevMainScroll;
  }
  if (prevDrawerId && prevDrawerId === (store.configDrawerAccountId || "") && prevDrawerScroll > 0) {
    const db = appEl.querySelector(".drawer-body");
    if (db) db.scrollTop = prevDrawerScroll;
  }
  const chat = appEl.querySelector(".chat-scroll");
  const contact = chat && currentContact(store);
  if (contact) {
    const session = replySession(store, contact.account_id, contact.job_id);
    const same = renderedChat?.session === session && renderedChat.context === session.context;
    chat.scrollTop = same && !prevAtEnd ? prevChatTop : chat.scrollHeight;
    renderedChat = { session, context: session.context };
  } else {
    renderedChat = null;
  }
  if (store.paletteOpen) {
    const inp = appEl.querySelector("[data-palette-input]");
    if (inp) { inp.focus(); inp.setSelectionRange(inp.value.length, inp.value.length); }
  }
  holidayEngine.resyncAfterRender();
  fitAutoGrowTextareas();
  watchPreviewViewport();
}

// Click delegation
appEl.addEventListener("click", async (ev) => {
  const target = ev.target;
  if (target.dataset?.modalClose && target.classList.contains("modal-backdrop")) return closeModal(target.dataset.modalClose);
  if (target.dataset?.closePreview !== undefined && target.classList.contains("drawer-backdrop")) {
    return closePreview();
  }
  if (target.dataset?.closeConfigDrawer !== undefined && target.classList.contains("drawer-backdrop")) {
    store.configDrawerAccountId = null;
    return render();
  }
  if (store.llmModelMenuOpen && !target.closest?.("[data-model-combo]")) {
    store.llmModelMenuOpen = false;
    render();
    if (!target.closest("button")) return;
  }

  const tagBox = target.closest?.("[data-tag-box]");
  if (tagBox && !target.closest("[data-tag-remove]") && target.tagName !== "INPUT") {
    const inp = tagBox.querySelector("[data-tag-input]");
    if (inp && !inp.disabled) inp.focus();
    return;
  }

  const btn = target.closest("button, [data-history-idx]");
  if (!btn) return;
  const ds = btn.dataset;

  if (ds.configFolder || ds.retryMount) {
    btn.disabled = true;
    try {
      if (ds.configFolder) await invoke("open_data_dir", {accountId:ds.configFolder});
      else {
        await invoke("account_retry_mount", {accountId:ds.retryMount});
        await loadAccounts();
        render();
        toast("账号已重新加载，请核对独立配置");
      }
    } catch (err) { toast(`操作失败：${errMsg(err)}`, "error"); }
    finally { btn.disabled = false; }
    return;
  }
  if (ds.modalClose) return closeModal(ds.modalClose);
  if (ds.windowPicker !== undefined) return;
  if (ds.winCmd) {
    await windowAction(ds.winCmd);
    if (ds.winCmd === "toggleMaximize") {
      store.isMaximized = await windowAction("isMaximized").catch(() => !store.isMaximized);
      render();
    }
    return;
  }
  if (ds.togglePrivacy !== undefined) { applyPrivacy(!store.privacyMasked); return render(); }
  if (ds.toggleTheme !== undefined) { applyTheme(document.documentElement.dataset.theme === "dark" ? "light" : "dark"); return render(); }
  if (ds.toggleSidebar !== undefined) {
    store.sidebarCollapsed = !store.sidebarCollapsed;
    setStorage(SIDEBAR_KEY, store.sidebarCollapsed ? "1" : "0");
    return render();
  }
  if (ds.nav) return switchView(ds.nav);
  if (ds.openPalette !== undefined) { store.paletteOpen = true; store.paletteQuery = ""; return render(); }
  if (ds.paletteCmd) {
    const cmd = buildCommands().find((c) => c.id === ds.paletteCmd);
    store.paletteOpen = false;
    render();
    return cmd?.run();
  }

  // Account Matrix actions
  if (ds.openAddAccount !== undefined) { store.addAccountOpen = true; return render(); }
  if (ds.pickAddPlatform && !store.creatingAccount) { store.addAccountPlatform = ds.pickAddPlatform; return render(); }
  if (ds.confirmAddAccount !== undefined) {
    if (store.creatingAccount) return;
    store.creatingAccount = true;
    const platform = store.addAccountPlatform;
    const alias = accountAlias(platform, store.addAccountAlias);
    const note = store.addAccountNote.trim();
    render();
    try {
      const created = await invoke("account_create", { platform, alias, note });
      store.addAccountOpen = false;
      store.addAccountAlias = "";
      store.addAccountNote = "";
      toast(`已创建账号：${created?.alias || alias}`);
      await loadAccounts();
    } catch (err) { toast(`创建失败：${errMsg(err)}`, "error"); }
    finally { store.creatingAccount = false; render(); }
    return;
  }
  if (ds.acctRemove) { store.removeAccountId = ds.acctRemove; return render(); }
  if (ds.confirmRemoveAccount) {
    try {
      await invoke("account_remove", { accountId: ds.confirmRemoveAccount });
      if (store.previewAccountId === ds.confirmRemoveAccount) closePreview({ doRender: false });
      store.removeAccountId = null;
      store.selectedIds.delete(ds.confirmRemoveAccount);
      toast("已移除账号");
      await loadAccounts();
      render();
    } catch (err) { toast(`移除失败：${errMsg(err)}`, "error"); }
    return;
  }
  if (ds.scheduleReview !== undefined || ds.confirmSchedule !== undefined || ds.scheduleControl) {
    const accountId = store.configDrawerAccountId;
    const card = store.accounts.get(accountId);
    if (!card || store.scheduleBusy) return;
    const review = ds.scheduleReview !== undefined;
    const enable = ds.confirmSchedule !== undefined;
    if (enable && store.scheduleConfirm?.id !== accountId) return;
    const action = review ? "check" : enable ? "enable" : ds.scheduleControl;
    if (review || enable) {
      if (store.savingAccountConfig ||
          JSON.stringify(store.configDrawerSnapshot?.overrides || {}) !== JSON.stringify(store.configDrawerOverrides || {}) ||
          isResumeDraftDirty(store.resumeDrafts.account, getResumeSnapshotByScope("account")?.document)) {
        return toast("请先保存独立配置和简历，再检查排程", "warn");
      }
    }
    const expectedBatches = enable ? store.scheduleConfirm.batches : store.configDrawerDraft.schedule.batches;
    store.scheduleBusy = true;
    if (enable) store.scheduleConfirm = null;
    try {
      await invoke("account_schedule_action", {accountId, action, expectedBatches});
      await loadAccounts();
      if (review) {
        if (store.configDrawerAccountId === accountId) {
          store.scheduleConfirm = {id:accountId, batches: structuredClone(expectedBatches)};
        }
      } else {
        toast(({ enable:"已开启排程", pause:"已暂停排程，时段继续计时", resume:"已继续排程", disable:"已停止排程" })[action]);
        if (action === "disable" && store.configDrawerAccountId === accountId) store.configDrawerAccountId = null;
      }
    } catch (err) { toast(`排程操作失败：${errMsg(err)}`, "error"); }
    finally { store.scheduleBusy = false; render(); }
    return;
  }
  if (ds.acctStop) {
    try {
      await invoke("account_control", { accountId: ds.acctStop, action: "stop" });
      toast("已请求停止，正在核对最后一次操作");
      await reconcileControl([ds.acctStop], "stop");
    } catch (err) { toast(`停止失败：${errMsg(err)}`, "error"); }
    return;
  }
  if (ds.acctToggle) {
    const card = store.accounts.get(ds.acctToggle);
    if (!card) return;
    if (card.active || card.paused || card.scheduled) {
      const action = card.paused ? "resume" : "pause";
      try {
        await invoke("account_control", { accountId: card.id, action });
        await reconcileControl([card.id], action);
      } catch (e) { toast(`${action === "resume" ? "恢复" : "暂停"}失败：${errMsg(e)}`, "error"); }
      return;
    }
    if (card.loginState === "restricted") return toast(LOGIN_STATE_LABELS.restricted, "warn");
    if (card.loginState === "signed-out" || card.loginState === "verification") return openPreview(card.id);
    store.sendConfirm = { mode: "single", accountIds: [card.id] };
    return render();
  }
  if (ds.batchAction) {
    const action = ds.batchAction;
    const selected = visibleAccounts(store).filter(card => !card.configIssue && store.selectedIds.has(card.id));
    const ids = selected.filter(card => {
      const busy = card.active || card.scheduled || card.paused;
      if (action === "start") return !busy && !card.autoReplyEnabled;
      if (action === "pause") return busy && !card.paused;
      if (action === "resume") return card.paused;
      return busy || card.autoReplyEnabled;
    }).map(card => card.id);
    if (!ids.length) return toast("所选账号中没有可执行此操作的任务", "warn");
    if (action === "start") { store.sendConfirm = { mode: "batch", accountIds: ids }; return render(); }
    try {
      const results = await invoke("batch_control", { accountIds: ids, action });
      const accepted = (results || []).filter(r => r.ok).map(r => r.account_id);
      const errors = (results || []).filter(r => !r.ok).map(r => `${store.accounts.get(r.account_id)?.alias || r.account_id} ${r.error}`);
      const label = { pause: "暂停", resume: "继续", stop: "停止" }[action];
      toast(`批量${label}请求已受理 ${accepted.length}/${ids.length} ${errors.join("；")}`, errors.length ? "warn" : "ok");
      await reconcileControl(accepted, action);
    } catch (err) { toast(`批量操作失败：${errMsg(err)}`, "error"); }
    return;
  }
  if ((ds.confirmStartSend !== undefined || ds.confirmPreview !== undefined) && store.sendConfirm) {
    const mode = ds.confirmPreview !== undefined ? "preview" : "send";
    const label = mode === "send" ? "自动投递" : "匹配预览";
    const ids = store.sendConfirm.accountIds;
    store.sendConfirm = null;
    render();
    try {
      if (ids.length === 1) {
        await invoke("account_start", { accountId: ids[0], mode });
        toast(`已启动${label}`);
      } else {
        const res = await invoke("batch_control", { accountIds: ids, action: "start", mode });
        const okCount = (res || []).filter((r) => r.ok).length;
        const errors = (res || []).filter((r) => !r.ok).map((r) => `${store.accounts.get(r.account_id)?.alias || r.account_id} ${r.error}`);
        toast(`${label}启动 ${okCount}/${ids.length} ${errors.join("；")}`, okCount === ids.length ? "ok" : "warn");
      }
      await loadAccounts();
      render();
    } catch (err) { toast(`启动失败：${errMsg(err)}`, "error"); }
    return;
  }
  if (ds.acctPreview) return openPreview(ds.acctPreview);
  if (ds.acctCheckLogin) return checkAccountLogins([ds.acctCheckLogin]);
  if (ds.pvCheckLogin) return checkAccountLogins([ds.pvCheckLogin]);
  if (ds.checkLoginAll !== undefined) {
    const selected = [...store.selectedIds].filter((id) => store.accounts.has(id));
    return checkAccountLogins(selected.length ? selected : null);
  }
  if (ds.closePreview !== undefined) return closePreview();
  if (ds.pvNav && store.previewAccountId) return navigatePreview(store.previewAccountId, ds.pvNav, "操作失败");
  if (ds.acctConfig) return openConfigDrawer(ds.acctConfig);
  if (ds.closeConfigDrawer !== undefined) { store.configDrawerAccountId = null; return render(); }
  if (ds.acctLogs) { store.logAccountId = ds.acctLogs; return switchView("logs"); }

  // Strategy & Override Drawer actions
  if (ds.presetSub) { store.presetSubTab = ds.presetSub; return render(); }
  if (ds.cdSub) { store.configDrawerTab = ds.cdSub; return render(); }
  if (ds.saveGlobalPreset !== undefined) {
    if (store.savingGlobalPreset) return;
    clearTimeout(presetSaveFlashTimer);
    store.presetSaveFlash = "";
    syncPresetSaveUi();
    const problem = strategyProblem(store.globalPresetDraft);
    if (problem) return toast(problem, "error");
    store.savingGlobalPreset = true;
    btn.disabled = true;
    try {
      const submitted = structuredClone(store.globalPresetDraft);
      const config = { ...submitted, llm: structuredClone(store.globalPreset.llm) };
      if (isResumeDraftDirty(store.resumeDrafts.global, store.globalResume?.document)) {
        await invoke("global_preset_save", { config, validateOnly: true });
      }
      const resumeRes = await saveDirtyResume("global");
      if (!resumeRes.ok) return;
      const saved = await invoke("global_preset_save", { config });
      store.globalPreset = normalizeConfig(saved || config);
      if (JSON.stringify(submitted) === JSON.stringify(store.globalPresetDraft)) {
        store.globalPresetDraft = { ...structuredClone(store.globalPreset), llm: submitted.llm };
      }
      await loadAccounts();
      toast(resumeRes.saved ? "全局策略模板与简历画像已保存" : "全局策略模板已保存并同步至空闲账号");
      render();
      flashPresetSaved();
    } catch (err) { syncPresetSaveUi(); toast(`保存失败：${errMsg(err)}`, "error"); }
    finally { store.savingGlobalPreset = false; btn.disabled = false; }
    return;
  }
  if (ds.saveAccountConfig !== undefined && store.configDrawerAccountId) {
    const problem = strategyProblem(store.configDrawerDraft);
    if (problem) return toast(problem, "error");
    const accountId = store.configDrawerAccountId;
    const overrides = structuredClone(store.configDrawerOverrides);
    if (store.savingAccountConfig) return;
    store.savingAccountConfig = true;
    btn.disabled = true;
    try {
      if (isResumeDraftDirty(store.resumeDrafts.account, getResumeSnapshotByScope("account")?.document)) {
        await invoke("account_save_config", { accountId, overrides, validateOnly: true });
        if (store.configDrawerAccountId !== accountId) return;
      }
      const resumeRes = await saveDirtyResume("account");
      if (!resumeRes.ok || accountId !== store.configDrawerAccountId) return;
      await applyAccountConfigSave(
        accountId,
        { overrides },
        resumeRes.saved ? "已保存账号独立配置与简历画像" : "已保存此账号独立配置",
      );
    } catch (err) { toast(`保存失败：${errMsg(err)}`, "error"); }
    finally { store.savingAccountConfig = false; btn.disabled = false; }
    return;
  }
  if (ds.resetSection && store.configDrawerAccountId) {
    const keys = store.configDrawerOverrideKeys.filter((k) => k === ds.resetSection || k.startsWith(`${ds.resetSection}.`));
    return applyAccountConfigSave(store.configDrawerAccountId, { resetKeys: keys.length ? keys : [ds.resetSection] }, "已恢复跟随全局策略", "重置失败");
  }
  if (ds.resetAllOverrides) {
    return applyAccountConfigSave(ds.resetAllOverrides, { resetKeys: store.configDrawerOverrideKeys }, "已全部恢复跟随全局模板", "重置失败");
  }
  if (ds.tagRemove !== undefined) {
    const scope = ds.scope || "global";
    const field = ds.tagRemove;
    const idx = Number(ds.tagIdx);
    const acc = getTagListAccessor(getCfgByScope(scope), field);
    if (acc && Number.isInteger(idx)) {
      const next = [...acc.get()].filter((_, i) => i !== idx);
      acc.set(next);
      syncOverride(scope, acc.overridePath, next);
      const box = btn.closest("[data-tag-box]");
      syncTagBoxDOM(box, field, scope, next);
      updateRuleSummaries(scope);
      box?.querySelector("[data-tag-input]")?.focus();
    }
    return;
  }
  if (ds.paceTier) {
    const scope = ds.scope || "global";
    const cfg = getCfgByScope(scope);
    if (!cfg) return;
    if (ds.paceTier === "custom") {
      store.paceCustomMode[scope] = true;
      render();
      const firstInp = appEl.querySelector(`[data-pace-delay="job_delay:0"][data-scope="${scope}"]`);
      if (firstInp && !firstInp.disabled) { firstInp.focus(); try { firstInp.select(); } catch {} }
      return;
    }
    store.paceCustomMode[scope] = false;
    const preset = paceTierPreset(ds.paceTier);
    cfg.run = { ...cfg.run, ...preset };
    for (const [key, value] of Object.entries(preset)) syncOverride(scope, `run.${key}`, value);
    return render();
  }
  if (ds.accToggle) {
    const state = (ds.scope || "global") === "account" ? store.drawerAccordions : store.presetAccordions;
    state[ds.accToggle] = !state[ds.accToggle];
    return render();
  }
  if (ds.stratVar) {
    const cfg = getCfgByScope(ds.scope);
    if (cfg) {
      cfg.message.template = (cfg.message.template || "") + ds.stratVar;
      syncOverride(ds.scope, "message.template", cfg.message.template);
      render();
    }
    return;
  }
  if (ds.stratMatchMode) {
    const scope = ds.scope || "global";
    const cfg = getCfgByScope(scope);
    if (cfg) {
      cfg.match.mode = ds.stratMatchMode;
      syncOverride(scope, "match.mode", ds.stratMatchMode);
      const seg = btn.closest(".mini-seg");
      for (const b of seg?.querySelectorAll("[data-strat-match-mode]") || []) {
        b.classList.toggle("active", b.dataset.stratMatchMode === ds.stratMatchMode);
      }
      updateRuleSummaries(scope);
    }
    return;
  }
  if (ds.stratBatchAdd !== undefined || ds.stratBatchDel) {
    const cfg = getCfgByScope(ds.scope);
    if (cfg) {
      if (ds.stratBatchAdd !== undefined) {
        if (ds.scope === "account" && !PLATFORM_MAP[cfg.platform]?.supportsSchedule) return;
        cfg.schedule.batches.push({ id: `b-${Date.now()}`, start: "09:00", end: "10:00", platform: cfg.platform === "liepin" ? "boss" : cfg.platform, quantity: cfg.run?.max_sends || 1, rest_minutes: 30 });
      } else {
        cfg.schedule.batches = cfg.schedule.batches.filter((b) => b.id !== ds.stratBatchDel);
      }
      syncOverride(ds.scope, "schedule.batches", cfg.schedule.batches);
      render();
    }
    return;
  }
  if (ds.toggleResumeRaw !== undefined) {
    const scope = ds.scope || "global";
    store.resumeUi[scope].rawExpanded = !store.resumeUi[scope].rawExpanded;
    return render();
  }
  if (ds.resumeInitProfile !== undefined) {
    const scope = ds.scope || "global";
    const draft = ensureResumeDraft(scope);
    if (!draft.profile) draft.profile = { summary: "", skills: [], experiences: [], strengths: [] };
    render();
    appEl.querySelector(`[data-resume-summary][data-scope="${scope}"]`)?.focus();
    return;
  }
  if (ds.resumeSkillRemove !== undefined) {
    const scope = ds.scope || "global";
    const draft = ensureResumeDraft(scope);
    if (draft.profile) draft.profile.skills = removeListItem(draft.profile.skills, Number(ds.resumeSkillRemove));
    return render();
  }
  if (ds.resumeBulletAdd) {
    const scope = ds.scope || "global";
    const field = ds.resumeBulletAdd;
    const draft = ensureResumeDraft(scope);
    if (!draft.profile) draft.profile = { summary: "", skills: [], experiences: [], strengths: [] };
    const list = draft.profile[field] || [];
    if (list.length >= MAX_PROFILE_ITEMS) return toast(`每栏最多 ${MAX_PROFILE_ITEMS} 条`, "warn");
    draft.profile[field] = [...list, ""];
    const nextIdx = draft.profile[field].length - 1;
    render();
    appEl.querySelector(`[data-resume-bullet-field="${field}"][data-resume-bullet-idx="${nextIdx}"][data-scope="${scope}"]`)?.focus();
    return;
  }
  if (ds.resumeBulletRemove) {
    const scope = ds.scope || "global";
    const field = ds.resumeBulletRemove;
    const draft = ensureResumeDraft(scope);
    if (draft.profile) draft.profile[field] = removeListItem(draft.profile[field], Number(ds.resumeBulletIdx));
    return render();
  }
  if (ds.applyDirection !== undefined) {
    const scope = ds.scope || "global";
    const doc = getResumeSnapshotByScope(scope)?.document;
    const draft = ensureResumeDraft(scope);
    const direction = resumeDirections(doc)[Number(ds.applyDirection)];
    const cfg = getCfgByScope(scope);
    if (!cfg || !direction || draft.text !== doc?.text || store.resumeUi[scope]?.analyzing) {
      return toast("简历已变化，请重新分析后选择方向", "warn");
    }
    const changes = {
      "search.keywords": direction.keywords,
      "match.target_roles": [direction.role],
      "match.title_any": direction.keywords,
      "match.resume_any": direction.terms,
    };
    for (const [path, items] of Object.entries(changes)) {
      getTagListAccessor(cfg, path).set([...items]);
      syncOverride(scope, path, items);
    }
    if (scope === "account") {
      store.configDrawerTab = "filters";
      store.drawerAccordions.advanced = true;
    } else {
      store.presetSubTab = "filters";
      store.presetAccordions.advanced = true;
    }
    render();
    return toast("已填入「" + direction.role + "」，请核对筛选条件并保存");
  }
  if (ds.cancelAnalysis) {
    const scope = ds.cancelAnalysis;
    const ui = store.resumeUi[scope];
    if (!ui?.analyzing || ui.analysisCancelling) return;
    ui.analysisCancelling = true;
    const cmd = scope === "account" ? "account_resume_action" : "global_resume_action";
    const accountId = scope === "account" ? store.configDrawerAccountId : undefined;
    render();
    try {
      const result = await invoke(cmd, {action:"cancelAnalysis", accountId});
      if (result?.cancelled === false && ui.analyzing && ui.analysisDispatched) {
        ui.analysisCancelling = false;
        if (ui === store.resumeUi[scope]) render();
      }
    } catch (e) {
      ui.analysisCancelling = false;
      if (ui === store.resumeUi[scope]) { toast(`取消失败：${errMsg(e)}`, "error"); render(); }
    }
    return;
  }
  if (ds.stratResume) {
    const scope = ds.scope || "global";
    if (ds.stratResume === "import") {
      if (!isTauri()) {
        appEl.querySelector(`[data-resume-file-input][data-scope="${scope}"]`)?.click();
        return;
      }
      return runResumeAction(scope, { action: "import" }, "已导入简历文件", {
        errPrefix: "导入简历失败",
        collapseRaw: true,
        silentCancel: true,
      });
    }
    if (ds.stratResume === "clear") {
      return runResumeAction(scope, { action: "clear" }, "已移除当前简历", { collapseRaw: true });
    }
    if (ds.stratResume === "analyze") {
      const draft = ensureResumeDraft(scope);
      const snap = getResumeSnapshotByScope(scope);
      const editingAccount = scope === "account" ? store.configDrawerAccountId : null;
      const ui = store.resumeUi[scope];
      if (ui.analyzing) return;
      ui.analysisError = "";
      if (!String(draft.text || "").trim()) {
        ui.analysisError = "简历正文不能为空，请先导入文件或粘贴正文";
        return render();
      }
      ui.analyzing = true;
      ui.analysisCancelling = false;
      ui.analysisDispatched = false;
      ui.analysisStartedAt = Date.now();
      if (editingAccount) store.accountAnalyses.set(editingAccount, ui);
      render();
      try {
        if (draft.text !== (snap?.document?.text || "")) {
          const saved = await invoke(
            scope === "account" ? "account_resume_action" : "global_resume_action",
            scope === "account"
              ? { action: "saveAll", accountId: editingAccount, text: draft.text, revision: snap?.document?.revision }
              : { action: "saveAll", text: draft.text, revision: snap?.document?.revision },
          );
          if (scope === "account" && (editingAccount !== store.configDrawerAccountId || ui !== store.resumeUi[scope])) return;
          if (saved) syncResumeDraft(scope, saved);
        }
        if (ui.analysisCancelling) return;
        ui.analysisDispatched = true;
        const latestRev = getResumeSnapshotByScope(scope)?.document?.revision;
        await runResumeAction(
          scope,
          { action: "analyze", ...(latestRev ? { revision: latestRev } : {}) },
          "已完成 AI 人才画像提取",
          { errPrefix: "AI 提取画像失败", collapseRaw: true },
        );
      } catch (err) {
        if (scope === "global" || (editingAccount === store.configDrawerAccountId && ui === store.resumeUi[scope])) {
          ui.analysisError = String(errMsg(err));
          toast(`AI 提取画像失败：${errMsg(err)}`, "error");
        }
      } finally {
        ui.analyzing = false;
        ui.analysisDispatched = false;
        ui.analysisCancelling = false;
        if (editingAccount) {
          if (store.accountAnalyses.get(editingAccount) === ui) store.accountAnalyses.delete(editingAccount);
          await loadAccounts();
        }
        if (ui === store.resumeUi[scope] || store.activeView === "accounts") render();
      }
      return;
    }
    return;
  }

  // History actions
  if (ds.historySub) {
    store.historySubTab = ds.historySub;
    if (ds.historySub === "deliveries") await loadDeliveries();
    if (ds.historySub === "greetings") await loadGreetings();
    return render();
  }
  if (ds.historyPage !== undefined) { await loadDeliveries(Number(ds.historyPage)); return render(); }
  if (ds.historyStatus !== undefined) { store.historyStatus = store.historyStatus === ds.historyStatus ? "" : ds.historyStatus; await loadDeliveries(); return render(); }
  if (ds.historyIdx !== undefined) { store.historyDetail = structuredClone(filterDeliveries(store, true)[Number(ds.historyIdx)] || null); return render(); }
  if (ds.exportCsv !== undefined) {
    try {
      const saved = await invoke("export_history_csv", historyFilters());
      if (saved) toast(`已导出：${saved}`);
    } catch (err) { toast(`导出投递记录失败：${errMsg(err)}`, "error"); }
    return;
  }
  if (ds.refreshGreetings !== undefined && store.historyAccountId) {
    await loadGreetings();
    return render();
  }
  if (ds.resolveStatus || ds.verifyJob) {
    const target = store.historyDetail;
    if (!target || target.busy) return;
    const { account_id: accountId, job_id: jobId } = target;
    const resolving = !!ds.resolveStatus;
    if (jobId !== (ds.resolveJob || ds.verifyJob) || accountId !== (ds.resolveAccount || ds.verifyAccount)) {
      return toast("记录已变化，请重新打开详情", "warn");
    }
    const note = target.reviewDraft?.trim() || "";
    if (resolving && !note) return toast("请填写人工核对说明", "warn");
    target.busy = true;
    render();
    try {
      if (resolving) {
        await invoke("account_resolve_delivery", { accountId, jobId, status: ds.resolveStatus, note });
        if (store.historyDetail === target) store.historyDetail = null;
        toast("已记录人工核对结果");
        await Promise.all([loadDeliveries(store.historyOffset), loadAccounts()]);
        if (!store.deliveriesData.items?.length && store.historyOffset) await loadDeliveries(0);
      } else {
        await invoke("account_start", { accountId, mode: "verify", jobId });
        await loadAccounts();
        if (store.historyDetail === target) {
          store.historyDetail = null;
          await openPreview(accountId, { attachOnly: true });
        }
      }
    } catch (err) {
      toast(`${resolving ? "登记" : "核对"}失败：${errMsg(err)}`, "error");
    } finally {
      target.busy = false;
      render();
    }
    return;
  }
  if (ds.openJobUrl && ds.openJobAccount) {
    store.historyDetail = null;
    await openPreview(ds.openJobAccount);
    await invoke("account_open_job", { accountId: ds.openJobAccount, url: ds.openJobUrl }).catch((e) => toast(`打开失败：${e}`, "error"));
    return;
  }

  // Replies
  if (ds.replySelect) {
    store.replySelectedKey = conversationKey(ds.replyAcct, ds.replySelect);
    render();
    await loadSelectedConversation();
    return render();
  }
  if (ds.replyAuto) {
    const c = currentContact(store);
    if (!c?.confirmed || c.account_id !== ds.replyAcct || c.job_id !== ds.replyAuto) {
      return toast("当前会话已变化，请重新选择", "warn");
    }
    store.autoReplyConfirm = { accountId: c.account_id, jobId: c.job_id, alias: c.account_alias,
      title: c.title, company: c.company, platform: c.platform };
    return render();
  }
  if (ds.confirmAutoReply !== undefined && store.autoReplyConfirm) {
    return runAutoReply(store.autoReplyConfirm, !!appEl.querySelector("[data-auto-independent]")?.checked);
  }
  if (ds.replyRead) return runReplyAction(ds.replyAcct, ds.replyRead, "read");
  if (ds.replyGenerate) return runReplyAction(ds.replyAcct, ds.replyGenerate, "generate");
  if (ds.replySend) return runReplyAction(ds.replyAcct, ds.replySend, "send");

  // Logs & Settings
  if (ds.refreshLogs !== undefined) { await loadLogs(); return render(); }
  if (ds.exportDiag !== undefined) {
    const account = store.accounts.get(store.logAccountId);
    const latest = (store.logsData?.items || []).find((row) =>
      row.run_id && row.account_id && (!store.logAccountId || row.account_id === store.logAccountId));
    const runId = account?.runId || latest?.run_id;
    const accountId = account?.id || latest?.account_id;
    if (!accountId || !runId) return toast("暂无可导出的任务记录，请选择有运行记录的账号", "warn");
    try {
      const saved = await invoke("export_diagnostics_json", { accountId, runId });
      if (saved) toast(`已导出任务 ${runId} 的诊断：${saved}`);
    } catch (err) { toast(`导出诊断失败：${errMsg(err)}`, "error"); }
    return;
  }
  if (ds.aiPreset) {
    const p = AI_PRESETS.find((x) => x.id === ds.aiPreset);
    if (p && store.globalPresetDraft) {
      const llmCfg = store.globalPresetDraft.llm;
      const prevDefaults = new Set(AI_PRESETS.map((x) => x.defaultModel));
      llmCfg.provider = p.provider;
      llmCfg.base_url = p.baseUrl;
      llmCfg.api_key_env = p.envHint || "";
      if (!llmCfg.model || prevDefaults.has(llmCfg.model)) llmCfg.model = p.defaultModel;
      if (p.provider === "ollama") { store.llmKeyDraft = ""; store.llmKeyVisible = false; }
      store.llmTestStatus = null;
      store.llmModelMenuOpen = false;
      render();
    }
    return;
  }
  if (ds.toggleLlmKeyVis !== undefined) {
    store.llmKeyVisible = !store.llmKeyVisible;
    const inp = appEl.querySelector("[data-llm-key-input]");
    if (inp) {
      const pos = inp.selectionStart;
      inp.type = store.llmKeyVisible ? "text" : "password";
      inp.focus();
      if (pos != null) try { inp.setSelectionRange(pos, pos); } catch {}
    }
    btn.setAttribute("aria-label", store.llmKeyVisible ? "隐藏密钥" : "显示密钥");
    btn.innerHTML = icon(store.llmKeyVisible ? "eyeOff" : "eye", 14);
    return;
  }
  if (ds.toggleModelMenu !== undefined) { store.llmModelMenuOpen = !store.llmModelMenuOpen; return render(); }
  if (ds.pickModel !== undefined && store.globalPresetDraft) { store.globalPresetDraft.llm.model = ds.pickModel; store.llmModelMenuOpen = false; return render(); }
  if (ds.togglePromptExpand !== undefined) {
    store.llmPromptExpanded = !store.llmPromptExpanded;
    appEl.querySelector("#set-sys-prompt")?.classList.toggle("is-expanded", store.llmPromptExpanded);
    btn.textContent = store.llmPromptExpanded ? "收起" : "展开编辑";
    return;
  }
  if (ds.resetSystemPrompt !== undefined && store.globalPresetDraft) {
    store.globalPresetDraft.llm.system_prompt = DEFAULT_SYSTEM_PROMPT;
    const ta = appEl.querySelector("#set-sys-prompt");
    if (ta) ta.value = DEFAULT_SYSTEM_PROMPT;
    return syncSettingsHeaderState();
  }
  if (ds.toggleSettingsAdv !== undefined) { store.settingsAdvancedOpen = !store.settingsAdvancedOpen; return render(); }
  if (ds.llmRemoveKey !== undefined) {
    try {
      const res = await invoke("llm_action", { action: "remove_key" });
      if (res) store.llm = { ...store.llm, ...res };
      store.llmKeyDraft = "";
      store.llmTestStatus = null;
      toast("已移除 API Key");
      render();
    } catch (e) { toast(`移除失败：${errMsg(e)}`, "error"); }
    return;
  }
  if (ds.llmTest !== undefined) {
    if (store.llmTesting || store.llmSaving || !store.globalPresetDraft) return;
    const llmCfg = structuredClone(store.globalPresetDraft.llm);
    const key = pendingKey(llmCfg);
    const stillCurrent = () => store.globalPresetDraft?.llm &&
      JSON.stringify(llmCfg) === JSON.stringify(store.globalPresetDraft.llm) && key === pendingKey(llmCfg);
    store.llmTesting = true;
    store.llmTestStatus = null;
    store.llmModelMenuOpen = false;
    render();
    try {
      const t0 = performance.now();
      const res = await invoke("llm_action", {
        action: "test_models",
        apiKey: key || undefined,
        provider: llmCfg.provider,
        baseUrl: llmCfg.base_url,
        apiKeyEnv: llmCfg.api_key_env,
        model: llmCfg.model,
      });
      if (!stillCurrent()) return;
      const models = normalizeModelNames(res?.models);
      store.fetchedModels = models;
      store.llmTestStatus = { ok: true, latencyMs: Math.max(1, Math.round(performance.now() - t0)), count: models.length };
    } catch (e) {
      if (!stillCurrent()) return;
      const rawMsg = String(errMsg(e) || "请求失败").replace(/^Error:\s*/i, "");
      store.llmTestStatus = { ok: false, error: rawMsg.length > 52 ? `${rawMsg.slice(0, 52)}…` : rawMsg };
    } finally {
      store.llmTesting = false;
      render();
    }
    return;
  }
  if (ds.saveAllSettings !== undefined && store.globalPresetDraft) {
    if (store.llmSaving || store.llmTesting || store.configFileBusy) return;
    const llmCfg = structuredClone(store.globalPresetDraft.llm);
    if (!Number.isInteger(llmCfg.context_messages) || llmCfg.context_messages < 2 || llmCfg.context_messages > 50) {
      return toast("上下文条数请填写 2 至 50 的整数", "error");
    }
    if (!Number.isFinite(llmCfg.temperature) || llmCfg.temperature < 0 || llmCfg.temperature > 2) {
      return toast("Temperature 请填写 0 至 2 的数字", "error");
    }
    const key = pendingKey(llmCfg);
    store.llmSaving = true;
    syncSettingsHeaderState();
    try {
      const res = await invoke("llm_action", {
        action: "save_settings",
        apiKey: key || undefined,
        provider: llmCfg.provider,
        baseUrl: llmCfg.base_url,
        apiKeyEnv: llmCfg.api_key_env,
        model: llmCfg.model,
        systemPrompt: llmCfg.system_prompt,
        temperature: Number(llmCfg.temperature),
        contextMessages: Number(llmCfg.context_messages),
      });
      if (res) store.llm = { ...store.llm, ...res };
      if (store.globalPreset) store.globalPreset.llm = structuredClone(llmCfg);
      if (pendingKey(llmCfg) === key) store.llmKeyDraft = "";
      store.llmSavedSnapshot = buildAiSnapshot(llmCfg, store.llm);
      render();
      flashSettingsSaved("saved");
    } catch (e) { toast(`保存失败：${errMsg(e)}`, "error"); }
    finally { store.llmSaving = false; syncSettingsHeaderState(); }
    return;
  }
  if (ds.setTheme) { applyTheme(ds.setTheme); render(); return flashSettingsSaved("auto"); }
  if (ds.setHoliday) {
    store.holidayMode = normalizeHolidayMode(ds.setHoliday);
    setStorage(HOLIDAY_MODE_KEY, store.holidayMode);
    await syncHolidayState({ forceRender: true });
    return flashSettingsSaved("auto");
  }
  if (ds.sessionImportClipboard !== undefined) {
    return runSessionImport(
      { useClipboard: true },
      (pm, res) => `已从剪贴板导入 ${pm.name} 登录态（${res?.injectedCount ?? 0} 条 Cookie）`,
      "剪贴板未包含可导入的登录态",
    );
  }
  if (ds.sessionImportSubmit !== undefined && store.sessionImportModal) {
    if (!inspectSessionPayload(store.sessionImportModal.payload || "").valid) return;
    return runSessionImport(
      { rawPayload: store.sessionImportModal.payload },
      (pm, res) => `已导入 ${pm.name} 登录态（${res?.injectedCount ?? 0} 条 Cookie${res?.skippedCount ? `，过滤 ${res.skippedCount} 条非目标域` : ""}）`,
      "导入失败，请检查粘贴内容",
    );
  }
  if (ds.sessionRetryCdp !== undefined && store.sessionImportModal) {
    const m = store.sessionImportModal;
    const port = Math.max(1, Math.min(65535, parseLeadingZeroSafeInt(m.cdpPort, 9222)));
    m.cdpPort = port;
    m.cdpOpen = true;
    return runSessionImport(
      { cdpPort: port },
      (pm, res) => `已通过 CDP 导入 ${pm.name} 登录态（${res?.injectedCount ?? 0} 条 Cookie）`,
      `无法连接 127.0.0.1:${port}`,
    );
  }
  if (ds.sessionFallbackQr !== undefined && store.sessionImportModal) {
    const m = store.sessionImportModal;
    m.busy = true;
    m.error = "";
    render();
    try {
      const created = await invoke("account_create", {
        platform: m.platform,
        alias: accountAlias(m.platform, m.alias),
        note: "内置视口扫码登录",
      });
      store.sessionImportModal = null;
      await loadAccounts();
      if (created?.id) return openPreview(created.id);
      render();
    } catch (e) {
      m.busy = false;
      m.error = String(errMsg(e) || "创建账号失败");
      render();
    }
    return;
  }
  if (ds.openData !== undefined) {
    try { await invoke("open_data_dir"); toast("已打开数据目录"); }
    catch (err) { toast(`打开数据目录失败：${errMsg(err)}`, "error"); }
    return;
  }
  if (ds.openUpdateModal !== undefined && store.updateInfo) { store.updateError = ""; store.updateModalOpen = true; return render(); }
  if (ds.checkUpdate !== undefined) return checkAppUpdate({ silent: false });
  if (ds.applyUpdate !== undefined) return applyAppUpdate({ openOnly: false });
  if (ds.openReleasePage !== undefined) return applyAppUpdate({ openOnly: true });
  if (ds.exportConfig !== undefined || ds.importConfig !== undefined) {
    if (store.configFileBusy) return;
    const importing = ds.importConfig !== undefined;
    if (importing && (store.savingGlobalPreset || store.llmTesting || store.llmSaving)) {
      return toast("请等保存或 AI 测试完成后再导入", "warn");
    }
    store.configFileBusy = true;
    try {
      if (!importing) {
        const path = await invoke("export_config_json");
        if (path) toast(`已导出：${path}`);
        return;
      }
      const keepDraft = isAiDirty(store);
      const draft = store.globalPresetDraft?.llm;
      const c = await invoke("import_config_json");
      if (!c) return;
      store.globalPreset = normalizeConfig(c);
      store.globalPresetDraft = structuredClone(store.globalPreset);
      store.llmTestStatus = null;
      store.llmModelMenuOpen = false;
      await Promise.all([loadAccounts(), loadLlmStatus()]);
      store.llmSavedSnapshot = buildAiSnapshot(store.globalPreset.llm, store.llm);
      if (keepDraft && draft) store.globalPresetDraft.llm = draft;
      toast(keepDraft ? "配置已导入，未保存的 AI 草稿已保留" : "配置已导入");
      render();
    } catch (err) {
      toast(`配置${importing ? "导入" : "导出"}失败：${errMsg(err)}`, "error");
    } finally {
      store.configFileBusy = false;
    }
    return;
  }
});

// Input handler (preserves focus during typing)
appEl.addEventListener("input", (ev) => {
  const el = ev.target;
  const ds = el.dataset || {};
  if (ds.resolveNote !== undefined && store.historyDetail) { store.historyDetail.reviewDraft = el.value; return; }
  if (ds.addAlias !== undefined) { store.addAccountAlias = el.value; return; }
  if (ds.addNote !== undefined) { store.addAccountNote = el.value; return; }
  if (ds.paletteInput !== undefined) { store.paletteQuery = el.value; return render(); }
  if (ds.filterQ !== undefined) { store.filters.q = el.value; return; }
  if (ds.historySearch !== undefined) { store.historySearch = el.value; return; }
  if (ds.replySearch !== undefined) { store.replySearch = el.value; return; }
  if (ds.replyDraft !== undefined) {
    const session = replySession(store, ds.replyAcct, ds.replyJob);
    session.text = el.value;
    const auto = el.closest(".chat-composer")?.querySelector("[data-reply-auto]");
    if (auto) auto.disabled = !!session.busy || !!session.text.trim() || !(store.llm?.configured || isOllamaConfig(store.globalPreset?.llm,store.llm)) || !!store.accounts.get(ds.replyAcct)?.active || !!store.accounts.get(ds.replyAcct)?.autoReplyEnabled;
    const send = el.closest(".chat-composer")?.querySelector("[data-reply-send]");
    if (send) send.disabled = !!session.busy || !session.fresh || !session.context?.canReply
      || !session.context?.fingerprint || !session.text.trim();
    return;
  }
  if (ds.logSearch !== undefined) { store.logSearch = el.value; return; }
  if (ds.sessionAlias !== undefined && store.sessionImportModal) { store.sessionImportModal.alias = el.value; return; }
  if (ds.sessionCdpPort !== undefined && store.sessionImportModal) { store.sessionImportModal.cdpPort = el.value; return; }
  if (ds.sessionPayload !== undefined && store.sessionImportModal) {
    store.sessionImportModal.payload = el.value;
    store.sessionImportModal.error = "";
    const preview = inspectSessionPayload(el.value);
    const pvEl = appEl.querySelector("[data-session-preview]");
    if (pvEl) pvEl.innerHTML = renderSessionPreviewMarkup(preview);
    const subBtn = appEl.querySelector("[data-session-import-submit]");
    if (subBtn) subBtn.disabled = !preview.valid || !!store.sessionImportModal.busy;
    return;
  }
  if (ds.regNum) { if (el.value !== "") store.registry[ds.regNum] = parseLeadingZeroSafeInt(el.value, 1); return; }
  if (ds.llmKeyInput !== undefined) { store.llmKeyDraft = el.value; return syncSettingsHeaderState(); }
  if (ds.llmField && store.globalPresetDraft) { store.globalPresetDraft.llm[ds.llmField] = el.value; return syncSettingsHeaderState(); }
  if (ds.llmNum && store.globalPresetDraft) {
    store.globalPresetDraft.llm[ds.llmNum] = el.value === "" ? "" : Number(el.value);
    return syncSettingsHeaderState();
  }

  const scope = ds.scope || (el.closest(".config-drawer") ? "account" : "global");
  if (ds.stratResumeText !== undefined) {
    const draft = ensureResumeDraft(scope);
    draft.text = el.value;
    if (store.resumeUi[scope].analysisError) {
      store.resumeUi[scope].analysisError = "";
      el.closest("[data-resume-workspace]")?.querySelector("[data-resume-error]")?.remove();
    }
    const counter = el.closest(".resume-raw-drawer")?.querySelector(".rrd-label em");
    if (counter) counter.textContent = `${el.value.length.toLocaleString()} / 60,000 字`;
    return syncPresetSaveUi();
  }
  if (ds.resumeSummary !== undefined) {
    const draft = ensureResumeDraft(scope);
    if (!draft.profile) draft.profile = { summary: "", skills: [], experiences: [], strengths: [] };
    draft.profile.summary = el.value;
    autoGrow(el);
    const counter = el.closest(".persona-summary-card")?.querySelector(".persona-count");
    if (counter) counter.textContent = `${el.value.length} / 4,000`;
    return syncPresetSaveUi();
  }
  if (ds.resumeBulletField) {
    const draft = ensureResumeDraft(scope);
    if (!draft.profile) draft.profile = { summary: "", skills: [], experiences: [], strengths: [] };
    const field = ds.resumeBulletField;
    const idx = Number(ds.resumeBulletIdx);
    const list = Array.isArray(draft.profile[field]) ? [...draft.profile[field]] : [];
    if (Number.isInteger(idx) && idx >= 0 && idx < list.length) {
      list[idx] = el.value;
      draft.profile[field] = list;
    }
    autoGrow(el);
    return syncPresetSaveUi();
  }
  if (ds.resumeSkillInput !== undefined) {
    if (!ev.isComposing && /[,，、;；\n]/.test(el.value)) commitResumeSkills(el);
    return;
  }
  const cfg = getCfgByScope(scope);
  if (!cfg) return;
  if (ds.tagInput !== undefined) {
    if (!ev.isComposing && /[，,、；;\n]/.test(el.value)) {
      const parts = el.value.split(/[，,、；;\n]/);
      const tail = parts.pop() || "";
      commitTagsFromText(el, parts.join(","), { remainder: tail });
    }
    return;
  }
  if (ds.stratBatchId && ds.batchKey) return editBatch(el, scope, cfg);
  if (ds.paceDelay && el.value !== "") {
    const [field, idxStr] = ds.paceDelay.split(":");
    const num = Number(el.value);
    if (Number.isFinite(num)) {
      cfg.run[field] = Array.isArray(cfg.run[field]) ? [...cfg.run[field]] : [0, 0];
      cfg.run[field][Number(idxStr)] = num;
      syncOverride(scope, `run.${field}`, cfg.run[field]);
    }
    return;
  }
  if (ds.paceCooldownEvery !== undefined && el.value !== "") {
    cfg.run.cooldown_every = parseLeadingZeroSafeInt(el.value, 1);
    return syncOverride(scope, "run.cooldown_every", cfg.run.cooldown_every);
  }
  if (["max_jobs", "max_scrolls"].includes(ds.searchLimit)) {
    const v = el.value === "" ? null : Number(el.value);
    cfg.search[ds.searchLimit] = v;
    syncOverride(scope, `search.${ds.searchLimit}`, v);
    return;
  }
  if (ds.stratRun) {
    const v = el.value === "" ? null : Number(el.value);
    cfg.run[ds.stratRun] = v;
    if (ds.stratRun === "daily_limit") {
      cfg.run.daily_limit_custom = v != null;
      syncOverride(scope, "run.daily_limit_custom", cfg.run.daily_limit_custom);
    }
    syncOverride(scope, `run.${ds.stratRun}`, v);
  }
  if (ds.stratTemplate !== undefined) {
    cfg.message.template = el.value;
    syncOverride(scope, "message.template", el.value);
    const pv = appEl.querySelector(`[data-strat-preview][data-scope="${scope}"]`);
    if (pv) pv.textContent = `预览：${renderTemplatePreview(el.value, { city: cfg.search.city })}`;
  }
  if (ds.stratInstructions !== undefined) {
    cfg.message.instructions = el.value;
    syncOverride(scope, "message.instructions", el.value);
  }
  if (ds.stratMatchNum) {
    const v = el.value === "" ? null : Number(el.value);
    cfg.match[ds.stratMatchNum] = v;
    syncOverride(scope, `match.${ds.stratMatchNum}`, v);
    updateRuleSummaries(scope);
  }
  if (ds.filterKey) {
    setPlatformFilter(cfg, scope, ds.filterKey, el.value);
  }
});

// Tag & Skill input keyboard & blur handling
appEl.addEventListener("keydown", (ev) => {
  const el = ev.target;
  if (el?.dataset?.resumeSkillInput !== undefined && !ev.isComposing) {
    if (ev.key === "Enter" || ev.key === "," || ev.key === "，" || ev.key === "、") {
      ev.preventDefault();
      commitResumeSkills(el);
      return;
    }
    if (ev.key === "Backspace" && el.value === "") {
      const scope = el.dataset.scope || "global";
      const draft = ensureResumeDraft(scope);
      if (draft.profile?.skills?.length) {
        draft.profile.skills = draft.profile.skills.slice(0, -1);
        render();
        appEl.querySelector(`[data-resume-skill-input][data-scope="${scope}"]`)?.focus();
      }
    }
    return;
  }
  if (el?.dataset?.tagInput === undefined || ev.isComposing) return;
  if (["Enter", ",", "，", "、", ";", "；"].includes(ev.key)) {
    ev.preventDefault();
    commitTagsFromText(el, el.value);
    return;
  }
  if (ev.key === "Backspace" && el.value === "") {
    const field = el.dataset.tagInput;
    const scope = el.dataset.scope || "global";
    const acc = getTagListAccessor(getCfgByScope(scope), field);
    if (!acc) return;
    const cur = [...acc.get()].map((s) => String(s).trim()).filter(Boolean);
    if (!cur.length) return;
    cur.pop();
    acc.set(cur);
    syncOverride(scope, acc.overridePath, cur);
    syncTagBoxDOM(el.closest("[data-tag-box]"), field, scope, cur);
    updateRuleSummaries(scope);
  }
});

appEl.addEventListener("blur", (ev) => {
  const el = ev.target;
  if (el?.dataset?.tagInput !== undefined && el.value.trim()) commitTagsFromText(el, el.value);
  if (el?.dataset?.resumeSkillInput !== undefined && el.value.trim()) commitResumeSkills(el);
}, true);

// Change handler
appEl.addEventListener("change", async (ev) => {
  const el = ev.target;
  const ds = el.dataset || {};
  if (ds.autoIndependent !== undefined && store.autoReplyConfirm) {
    store.autoReplyConfirm.independentQuota = el.checked;
    return;
  }
  if (ds.resumeFileInput !== undefined) {
    const file = el.files?.[0];
    el.value = "";
    if (file) await importResumeFromFile(ds.scope || "global", file, el.closest("[data-resume-dropzone]"));
    return;
  }
  if (ds.regNum) {
    store.registry[ds.regNum] = parseLeadingZeroSafeInt(el.value, 1);
    const payload = pickRegistryNums(store.registry);
    if (JSON.stringify(payload) === store.lastSavedRegistryJson) return;
    try {
      const reg = await invoke("global_settings_save", payload);
      setRegistryFromPayload(store, reg);
      const saved = pickRegistryNums(store.registry);
      store.lastSavedRegistryJson = JSON.stringify(saved);
      for (const [k, v] of Object.entries(saved)) {
        const inp = appEl.querySelector(`[data-reg-num="${k}"]`);
        if (inp) inp.value = String(v);
      }
      flashSettingsSaved("auto");
    } catch (e) { toast(`自动保存失败：${errMsg(e)}`, "error"); }
    return;
  }
  if (ds.llmField === "base_url" && store.globalPresetDraft) {
    store.globalPresetDraft.llm.base_url = el.value;
    const isOllama = isOllamaConfig(store.globalPresetDraft.llm, store.llm);
    const keyInp = appEl.querySelector("[data-llm-key-input]");
    if (keyInp && keyInp.disabled !== isOllama) {
      if (isOllama) { store.llmKeyDraft = ""; store.llmKeyVisible = false; }
      return render();
    }
    return syncSettingsHeaderState();
  }
  if (ds.historySearch !== undefined) { await loadDeliveries(); return render(); }
  if (ds.replySearch !== undefined) { await loadSelectedConversation(); return render(); }
  if (ds.logSearch !== undefined) { await loadLogs(); return render(); }
  if (ds.filterQ !== undefined) return render();
  if (ds.filterPlatform !== undefined) { store.filters.platform = el.value; return render(); }
  if (ds.filterStatus !== undefined) { store.filters.status = el.value; return render(); }
  if (ds.selectAll !== undefined) {
    for (const a of visibleAccounts(store)) { if (el.checked && !a.configIssue) store.selectedIds.add(a.id); else store.selectedIds.delete(a.id); }
    return render();
  }
  if (ds.selectAccount) { if (el.checked) store.selectedIds.add(ds.selectAccount); else store.selectedIds.delete(ds.selectAccount); return render(); }
  if (ds.historyAccount !== undefined) {
    store.historyAccountId = el.value;
    if (store.historySubTab === "greetings") {
      await loadGreetings();
    } else await loadDeliveries();
    return render();
  }
  if (ds.historyPlatform !== undefined) { store.historyPlatform = el.value; await loadDeliveries(); return render(); }
  if (ds.historyStatusSelect !== undefined) { store.historyStatus = el.value; await loadDeliveries(); return render(); }
  if (ds.replyAccount !== undefined) { store.replyAccountId = el.value; store.replySelectedKey = ""; await loadReplies(); return render(); }
  if (ds.logAccount !== undefined) { store.logAccountId = el.value; await loadLogs(); return render(); }
  if (ds.logLevel !== undefined) { store.logLevel = el.value; await loadLogs(); return render(); }
  if (ds.sessionPlatform !== undefined && store.sessionImportModal) { store.sessionImportModal.platform = el.value; return render(); }

  const scope = (ds.scope === "account" || !!el.closest(".config-drawer")) ? "account" : "global";
  const cfg = getCfgByScope(scope);
  if (!cfg) return;
  if (ds.paceDelay) {
    const [field, idxStr] = ds.paceDelay.split(":");
    const idx = Number(idxStr);
    const clampSec = (v) => Math.max(0, Math.min(3600, Number.isFinite(v) ? v : 0));
    const pair = Array.isArray(cfg.run[field]) ? [...cfg.run[field]] : (field === "job_delay" ? [10, 18] : [45, 90]);
    pair[idx] = clampSec(el.value === "" ? pair[idx] : Number(el.value));
    pair[0] = clampSec(pair[0]);
    pair[1] = Math.max(pair[0], clampSec(pair[1]));
    cfg.run[field] = pair;
    store.paceCustomMode[scope] = true;
    syncOverride(scope, `run.${field}`, pair);
    for (const i of [0, 1]) {
      const inp = appEl.querySelector(`[data-pace-delay="${field}:${i}"][data-scope="${scope}"]`);
      if (inp) inp.value = String(pair[i]);
    }
    return;
  }
  if (ds.paceCooldownEvery !== undefined) {
    const val = Math.max(1, Math.min(100, parseLeadingZeroSafeInt(el.value, 5)));
    cfg.run.cooldown_every = val;
    store.paceCustomMode[scope] = true;
    el.value = String(val);
    return syncOverride(scope, "run.cooldown_every", val);
  }
  if (ds.cityProvince !== undefined) {
    const province = (store.regions.provinces || []).find(p => p.name === el.value);
    return setCity(scope, cfg, el.value === "全国" ? "全国" : province?.cities?.[0]);
  }
  if (ds.cityValue !== undefined) return setCity(scope, cfg, el.value);
  if (ds.stratMsgMode !== undefined) {
    if (el.value !== "custom" && !cfg.message.template?.trim()) {
      const previous = scope === "account" ? store.configDrawerSnapshot?.effectiveConfig : store.globalPreset;
      cfg.message.template = previous?.message?.template || store.globalPreset?.message?.template || "";
      syncOverride(scope, "message.template", cfg.message.template);
      toast("未使用空模板，已保留上次保存的招呼模板");
    }
    cfg.message.mode = el.value;
    syncOverride(scope, "message.mode", el.value);
    return render();
  }
  if (ds.stratMsgToggle) {
    cfg.message[ds.stratMsgToggle] = el.checked;
    syncOverride(scope, `message.${ds.stratMsgToggle}`, el.checked);
    if (ds.stratMsgToggle === "job58_greeting" && el.checked && cfg.message.mode === "platform") {
      cfg.message.mode = "custom";
      syncOverride(scope, "message.mode", "custom");
    }
    return render();
  }
  if (ds.stratMatchUnknown !== undefined) { cfg.match.unknown_salary = el.value; syncOverride(scope, "match.unknown_salary", el.value); return updateRuleSummaries(scope); }
  if (ds.bizEnabled !== undefined) {
    cfg.match.business ||= { enabled: false, include_any: [], exclude: [] };
    cfg.match.business.enabled = el.checked;
    syncOverride(scope, "match.business.enabled", el.checked);
    return render();
  }
  if (ds.bossSize) {
    const scopeEl = el.closest(".company-size-options") || el.closest(".config-drawer") || appEl;
    if (ds.bossSize === "__clear") {
      cfg.search.filters["公司规模"] = "不限";
      for (const b of scopeEl.querySelectorAll("[data-boss-size]")) b.checked = b.dataset.bossSize === "__clear";
    } else {
      const boxes = [...scopeEl.querySelectorAll("[data-boss-size]")].filter((b) => b.dataset.bossSize !== "__clear" && b.checked);
      cfg.search.filters["公司规模"] = boxes.map((b) => (b.dataset.bossSize === "10000以上" ? "10000人以上" : `${b.dataset.bossSize}人`)).join("，") || "不限";
      const clearBox = scopeEl.querySelector('[data-boss-size="__clear"]');
      if (clearBox) clearBox.checked = boxes.length === 0;
    }
    syncOverride(scope, "search.filters.公司规模", cfg.search.filters["公司规模"]);
    const sumEl = el.closest(".company-size-picker")?.querySelector("[data-boss-size-summary]");
    if (sumEl) sumEl.textContent = formatBossSizeSummary(cfg.search.filters["公司规模"]);
    return updateRuleSummaries(scope);
  }
  if (ds.filterKey && el.tagName === "SELECT") {
    return setPlatformFilter(cfg, scope, ds.filterKey, el.value);
  }
  if (ds.stratBatchId && ds.batchKey) return editBatch(el, scope, cfg);
});

// Keyboard shortcuts
window.addEventListener("keydown", (ev) => {
  if ((ev.ctrlKey || ev.metaKey) && ev.key.toLowerCase() === "k") {
    ev.preventDefault();
    store.paletteOpen = !store.paletteOpen;
    if (store.paletteOpen) store.paletteQuery = "";
    return render();
  }
  if (ev.key !== "Escape") return;
  if (store.pickerActive) { clearPickerState(); invoke("window_picker_cancel").catch(() => {}); return render(); }
  for (const [open, name] of [
    [store.updateModalOpen, "update"],
    [store.sessionImportModal, "sessionImport"],
    [store.paletteOpen, "palette"],
    [store.addAccountOpen, "addAccount"],
    [store.removeAccountId, "removeAccount"],
    [store.sendConfirm, "sendConfirm"],
    [store.scheduleConfirm, "scheduleConfirm"],
    [store.autoReplyConfirm, "autoReplyConfirm"],
    [store.historyDetail, "historyDetail"],
  ]) {
    if (open) return closeModal(name);
  }
  if (store.llmModelMenuOpen) { store.llmModelMenuOpen = false; return render(); }
  if (store.configDrawerAccountId) { store.configDrawerAccountId = null; return render(); }
  if (store.previewAccountId) return closePreview();
});

// Cross-process Win32 window picker drag gesture
appEl.addEventListener("mousedown", (ev) => {
  if (ev.button !== 0 || !ev.target.closest?.("[data-window-picker]")) return;
  ev.preventDefault();
  store.pickerActive = true;
  store.pickerHudText = "按住拖动至已打开招聘网页的 Chrome / Edge 窗口";
  store.pickerHudTone = "info";
  document.documentElement.classList.add("is-window-picking");
  render();
  invoke("window_picker_start").catch((err) => {
    clearPickerState();
    toast(`启动拾取器失败：${errMsg(err)}`, "error");
    render();
  });
});

// Double-click titlebar to maximize/restore
appEl.addEventListener("dblclick", async (ev) => {
  if (ev.target.closest(".titlebar") && !ev.target.closest("button")) {
    await windowAction("toggleMaximize");
    store.isMaximized = await windowAction("isMaximized").catch(() => !store.isMaximized);
    render();
  }
});

async function handleAppEvent(ev) {
  if (!ev || typeof ev !== "object") return;
  const acctId = ev.account_id || ev.payload?.account_id || null;
  if (ev.type === "shortcut" && ev.payload?.name === "palette") {
    store.paletteOpen = !store.paletteOpen;
    return render();
  }
  if (ev.type === "file_drag") {
    await handleNativeFileDrag(ev.payload);
    return;
  }
  if (ev.type === "window_focus") { store.windowFocused = Boolean(ev.payload?.focused); return syncHolidayState(); }
  if (ev.type === "update_progress") {
    const p = ev.payload || {};
    store.updateProgress = { downloaded: Number(p.downloaded) || 0, total: Number(p.total) || null, phase: p.phase || "downloading" };
    const bar = appEl.querySelector("[data-update-progress-bar]");
    const txt = appEl.querySelector("[data-update-progress-text]");
    if (bar && txt) {
      const pct = store.updateProgress.total ? Math.min(100, Math.round((store.updateProgress.downloaded / store.updateProgress.total) * 100)) : 0;
      bar.style.width = `${pct}%`;
      txt.textContent = store.updateProgress.phase === "verifying"
        ? "正在校验 SHA-256 并替换新版程序…"
        : `正在下载… ${pct ? `${pct}%` : ""}（${formatBytesMb(store.updateProgress.downloaded)}${store.updateProgress.total ? ` / ${formatBytesMb(store.updateProgress.total)}` : ""}）`;
    }
    return;
  }
  if (ev.type === "window_picker") {
    const p = ev.payload || {};
    if (p.phase === "hover") {
      if (!store.pickerActive) { store.pickerActive = true; document.documentElement.classList.add("is-window-picking"); render(); }
      return updatePickerHudInPlace(p.window);
    }
    clearPickerState();
    render();
    if (p.phase !== "dropped") return;
    const win = p.window || null;
    if (!p.dragged) return toast("请按住此图标，拖动到正在运行 BOSS 直聘等招聘网页的浏览器窗口上松开", "info");
    if (!win?.browser || win.isSelf) return toast("未检测到浏览器窗口，请拖至已打开招聘网页的 Chrome / Edge 窗口", "warn");
    try {
      const res = await invoke("session_probe_picked", { window: win });
      if (res?.status === "hydrated") {
        const pm = PLATFORM_MAP[res.account?.platform || win.detectedPlatform || win.detected_platform || "boss"] || PLATFORM_MAP.boss;
        await loadAccounts();
        await syncHolidayState();
        const blockedNote = Number(res.blockedV20) > 0 ? `，另有 ${res.blockedV20} 条 v20 未解` : "";
        const nick = res.identity?.nickname ? ` · ${res.identity.nickname}` : "";
        toast(`${res.refreshed ? "已刷新" : "已自动导入"} ${pm.name} 登录态（${res.injectedCount ?? 0} 条 Cookie${blockedNote}）${nick}`);
      } else {
        store.sessionImportModal = {
          window: win,
          platform: res?.platform || win.detectedPlatform || win.detected_platform || "boss",
          browser: res?.browser || win.browser,
          windowTitle: res?.windowTitle || win.windowTitle || win.window_title || "",
          alias: "",
          payload: "",
          cdpPort: 9222,
          cdpOpen: false,
          busy: false,
          error: "",
          reason: res?.reason || "",
          message: res?.message || "",
          blockedV20: Number(res?.blockedV20) || 0,
        };
      }
      render();
    } catch (err) { toast(`探测浏览器窗口失败：${errMsg(err)}`, "error"); }
    return;
  }
  if (ev.type === "task_event" && ev.payload?.type === "lagged") { await loadAccounts(); return render(); }
  if (ev.type === "schedule" || ev.type === "auto_reply") {
    await loadAccounts();
    if (store.activeView === "accounts" || store.configDrawerAccountId === acctId) render();
    return;
  }
  if (ev.type === "accounts_changed") { await loadAccounts(); await syncHolidayState(); return render(); }
  if (ev.type === "browser_state" && acctId) {
    const card = store.accounts.get(acctId);
    const nextLogin = ev.payload?.loginState ?? ev.payload?.login_state;
    if (card && nextLogin !== undefined) {
      const changed = applyLoginStateToCard(card, nextLogin);
      if (changed) {
        invalidateAccountRead();
        queueCardPatch(acctId);
        if (store.previewAccountId === acctId) render();
      }
    }
    return;
  }
  if (ev.type === "browser_tabs" && acctId) {
    const card = store.accounts.get(acctId);
    let loginChanged = false;
    if (card) {
      card.browser = { ...card.browser, ...ev.payload };
      if (ev.payload?.loginState !== undefined) {
        loginChanged = applyLoginStateToCard(card, ev.payload.loginState);
        if (loginChanged) { invalidateAccountRead(); queueCardPatch(acctId); }
      }
    }
    if (store.previewAccountId === acctId || loginChanged) render();
    return;
  }
  if (ev.type === "task_event" && acctId) {
    const p = ev.payload?.event || ev.payload || {};
    const card = store.accounts.get(acctId);
    if (!card) return;
    if (p.type === "run_started" || p.type === "run_finished" ||
        (p.type === "run_updated" && card.rawStatus !== p.status)) invalidateAccountRead();
    if (p.type === "run_started") {
      const jobs = ["send","preview"].includes(p.mode);
      Object.assign(card, {
        active: true, paused: false, status: "running", rawStatus: "running",
        runId: p.run_id, mode: p.mode, startedAt: ev.ts || new Date().toISOString(),
        target: p.mode === "preview" ? 0 : card.maxSends,
        ...(jobs ? {sent:0, matched:0, scanned:0, attempts:0, pct:0} : {}),
        lastNote: "任务已启动",
      });
      if (store.activeView === "accounts") render();
    } else if (p.type === "run_updated") {
      if (["send","preview"].includes(card.mode)) {
        card.scanned = p.scanned ?? card.scanned;
        card.matched = p.matched ?? card.matched;
        card.sent = p.sent ?? card.sent;
      }
      card.lastNote = p.note || card.lastNote;
      card.rawStatus = p.status;
      const wasPaused = card.paused;
      card.paused = p.status === "paused";
      card.active = ["running", "starting", "paused"].includes(p.status);
      card.status = p.status === "completed" ? "completed" : card.paused ? "paused" : card.active ? "running" : card.status;
      if (wasPaused !== card.paused && (store.previewAccountId === acctId || store.activeView === "accounts")) render();
    } else if (p.type === "progress") {
      if (!["send", "preview"].includes(card.mode)) return;
      if (card.mode === "send") card.attempts = p.current;
      if (p.total) card.target = p.total;
      if (card.target > 0) card.pct = Math.min(100, Math.round((p.current / card.target) * 100));
    } else if (p.type === "run_finished") {
      card.active = false; card.paused = false;
      card.rawStatus = p.status;
      card.status = p.status === "completed" ? "completed" : ["needs_attention", "failed"].includes(p.status) ? "needs_attention" : "idle";
      card.lastNote = p.note ?? card.lastNote;
      if (card.mode === "preview" && p.status === "completed") card.pct = 100;
      if (card.status === "needs_attention") toast(`${card.alias}：${card.lastNote}`, "warn");
      if (store.activeView === "history") await loadDeliveries();
      await loadAccounts();
      if (["accounts", "history"].includes(store.activeView)) render();
    } else if (p.type === "log" && p.message) {
      if (store.logAccountId && store.logAccountId !== acctId) return;
      store.logsData.items.unshift({ id: `live-${Date.now()}`, run_id: p.run_id, account_id: acctId, account_alias: card.alias, platform: card.platform, job_id: p.job_id, time: p.time || ev.ts, level: p.level || "info", kind: p.kind || "task", message: p.message });
      if (store.logsData.items.length > 300) store.logsData.items.length = 300;
      if (store.activeView === "logs") render();
      return;
    }
    queueCardPatch(acctId);
    syncHolidayState();
  }
}

async function boot() {
  initGlobalTooltip();
  applyTheme(store.themePref);
  applyPrivacy(store.privacyMasked);
  const issue = isTauri() ? await invoke("startup_issue") : null;
  if (issue) {
    appEl.innerHTML = `<main class="subpage" data-startup-error>
      <section class="surface-panel">
        <div class="empty-state">
          <h2>未能打开本地工作台</h2>
          <p>${esc(issue)}</p>
          <p>未启动投递。请先备份数据目录，检查相应文件或恢复可用副本后重新启动。</p>
          <div class="row-actions">
            <button type="button" class="btn sm" data-open-data>打开数据目录</button>
            <button type="button" class="btn sm primary" data-win-cmd="close" data-exit-recovery>关闭</button>
          </div>
        </div>
      </section></main>`;
    await invoke("close_splashscreen");
    return;
  }
  try { const r = await fetch("./data/regions.json"); if (r.ok) store.regions = await r.json(); } catch {}
  await Promise.all([loadAccounts(), loadGlobalPreset(), loadLlmStatus()]);
  if (store.globalPresetDraft?.llm) store.llmSavedSnapshot = buildAiSnapshot(store.globalPresetDraft.llm, store.llm);
  if (isTauri()) store.isMaximized = await windowAction("isMaximized").catch(() => false);

  await listenEvents(handleAppEvent);
  await listenNativeDragDrop(handleNativeFileDrag);
  if (isTauri()) setTimeout(() => checkAppUpdate({ silent: true }), 3000);

  // The store counts reservations by the machine's local calendar day.
  // Refresh after midnight or sleep even when no task event is emitted.
  let displayedDay = new Date().toDateString();
  let refreshingDay = false;
  let retryDayAfter = 0;
  async function refreshLocalDay() {
    const current = new Date().toDateString();
    if (current === displayedDay || refreshingDay || Date.now() < retryDayAfter) return;
    refreshingDay = true;
    try {
      await loadAccounts();
      displayedDay = current;
      retryDayAfter = 0;
      if (store.sendConfirm || store.scheduleConfirm) render();
      else if (store.activeView === "accounts") {
        for (const id of store.accounts.keys()) queueCardPatch(id);
      }
    } catch (err) {
      retryDayAfter = Date.now() + 30000;
      toast(`跨日刷新额度失败，将自动重试：${errMsg(err)}`, "warn");
    } finally { refreshingDay = false; }
  }
  window.addEventListener("focus", refreshLocalDay);
  document.addEventListener("visibilitychange", () => { if (!document.hidden) refreshLocalDay(); });
  setInterval(() => {
    refreshLocalDay();
    for (const elem of appEl.querySelectorAll("[data-analysis-elapsed]")) {
      const started = store.resumeUi[elem.dataset.analysisElapsed]?.analysisStartedAt;
      if (started) elem.textContent = formatElapsed(started);
    }
    if (store.activeView !== "accounts") return;
    for (const card of store.accounts.values()) {
      if (!card.active || card.paused) continue;
      const el = appEl.querySelector(`[data-account-card="${CSS.escape(card.id)}"]`);
      if (!el) continue;
      const rt = el.querySelector('[data-slot="runtime"]');
      if (rt) rt.textContent = formatElapsed(card.startedAt);
      const eta = el.querySelector('[data-slot="eta"]');
      if (eta) eta.textContent = formatEta(card);
    }
  }, 1000);

  window.addEventListener("resize", () => syncPreviewViewport(false));

  const applyHtml5FileDrag = (ev) => {
    if (!hasDraggedFiles(ev.dataTransfer)) return;
    ev.preventDefault();
    const dz = resolveActiveResumeDropzone();
    if (!dz) {
      if (ev.dataTransfer) ev.dataTransfer.dropEffect = "none";
      clearDropzoneStates();
      return;
    }
    const locked = dz.dataset.locked === "1";
    const allowed = !locked && isHtml5FileDragAllowed(ev.dataTransfer);
    if (ev.dataTransfer) ev.dataTransfer.dropEffect = allowed ? "copy" : "none";
    setDropzoneState(dz, locked ? "locked" : (allowed ? "valid" : "invalid"));
  };
  window.addEventListener("dragenter", (ev) => {
    if (!hasDraggedFiles(ev.dataTransfer)) return;
    html5DragDepth++;
    applyHtml5FileDrag(ev);
  }, true);
  window.addEventListener("dragover", applyHtml5FileDrag, true);
  window.addEventListener("dragleave", (ev) => {
    if (html5DragDepth > 0) html5DragDepth--;
    const leftViewport = ev.clientX <= 0 || ev.clientY <= 0
      || ev.clientX >= window.innerWidth || ev.clientY >= window.innerHeight;
    if (html5DragDepth <= 0 || leftViewport) {
      html5DragDepth = 0;
      clearDropzoneStates();
    }
  }, true);
  window.addEventListener("drop", async (ev) => {
    if (!hasDraggedFiles(ev.dataTransfer)) return;
    ev.preventDefault();
    ev.stopPropagation();
    html5DragDepth = 0;
    const dz = resolveActiveResumeDropzone();
    clearDropzoneStates();
    if (!dz) return;
    if (dz.dataset.locked === "1") return toast("请先停止该账号任务，再拖入导入简历", "warn");
    const files = [...(ev.dataTransfer?.files || [])];
    if (!files.length) return;
    const picked = files.find((f) => RESUME_EXT_RE.test(f.name || ""));
    if (!picked) return toast("仅支持拖入 PDF、DOCX、MD 或 TXT 格式的简历文件", "warn");
    const stampKey = [picked.path || picked.name];
    if (isDuplicateDrop(lastResumeDrop, stampKey, Date.now())) return;
    lastResumeDrop = makeDropStamp(stampKey, Date.now());
    await importResumeFromFile(dz.dataset.scope || "global", picked, dz);
  }, true);

  document.addEventListener("visibilitychange", () => syncHolidayState());
  window.addEventListener("focus", () => { store.windowFocused = true; syncHolidayState(); });
  window.addEventListener("blur", () => {
    store.windowFocused = false;
    html5DragDepth = 0;
    clearDropzoneStates();
    syncHolidayState();
  });
  reducedMotionQuery?.addEventListener?.("change", () => syncHolidayState());

  await syncHolidayState({ forceRender: false });
  render();
}

boot();
