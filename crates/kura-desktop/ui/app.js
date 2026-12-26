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
import { renderAccountConfigDrawer, renderGlobalPresetPage, renderPresetSaveStatus } from "./modules/strategy.js";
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
  validateResumeSavePayload,
} from "./modules/resume_core.js";
import { filterDeliveries, renderHistoryDetailModal, renderHistoryPage } from "./modules/history.js";
import { renderRepliesPage } from "./modules/replies.js";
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
        || !!(store.globalPreset && store.globalPresetDraft
          && JSON.stringify(store.globalPresetDraft) !== JSON.stringify(store.globalPreset));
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
  locked: ["is-drag-invalid", "运行中不可替换简历", "请先停止或暂停该账号任务", "alert", 18, ""],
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
  try {
    const res = await invoke(cmd, body);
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
    onError?.();
    toast(`${errPrefix}：${errMsg(err)}`, "error");
    render();
    return null;
  }
}

async function importResumeByPath(scope, filePath, dz) {
  if (dz?.dataset?.locked === "1") return toast("请先停止或暂停该账号任务，再拖入导入简历", "warn");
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
  if (dz?.dataset?.locked === "1") return toast("请先停止或暂停该账号任务，再导入简历", "warn");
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
  if (res) syncResumeDraft(scope, res);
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
    render();
    appEl.querySelector(`[data-resume-skill-input][data-scope="${scope}"]`)?.focus();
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
    saveBtn.disabled = !dirty;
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

const MODAL_RESET = {
  addAccount: () => { store.addAccountOpen = false; },
  removeAccount: () => { store.removeAccountId = null; },
  sendConfirm: () => { store.sendConfirm = null; },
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
  || store.sendConfirm || store.historyDetail || store.sessionImportModal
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

async function loadAccounts() {
  const res = await invoke("accounts_list");
  const nextMap = new Map();
  const order = [];
  for (const raw of (res?.accounts || [])) {
    const card = normalizeCard(raw);
    if (!card.id) continue;
    nextMap.set(card.id, card);
    order.push(card.id);
  }
  store.accounts = nextMap;
  store.accountOrder = order;
  setRegistryFromPayload(store, res?.registry);
  store.lastSavedRegistryJson = JSON.stringify(pickRegistryNums(store.registry));
  for (const id of [...store.selectedIds]) if (!nextMap.has(id)) store.selectedIds.delete(id);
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
  } catch {}
}

async function loadLlmStatus() {
  try {
    const res = await invoke("llm_action", { action: "status" });
    if (res) store.llm = { ...store.llm, ...res };
    if (store.globalPresetDraft?.llm && !isAiDirty(store)) {
      store.llmSavedSnapshot = buildAiSnapshot(store.globalPresetDraft.llm, store.llm);
    }
  } catch {}
}

async function loadDeliveries() {
  try {
    store.deliveriesData = (await invoke("all_deliveries", {
      accountId: store.historyAccountId || undefined,
      platform: store.historyPlatform || undefined,
      status: store.historyStatus || undefined,
      query: store.historySearch || undefined,
      limit: 120,
    })) || { items: [], total: 0 };
  } catch (err) { toast(`加载投递记录失败：${errMsg(err)}`, "error"); }
}

async function loadReplies() {
  try {
    store.repliesData = (await invoke("all_replies", { accountId: store.replyAccountId || undefined, limit: 100 })) || { items: [], contacts: [], events: [], total: 0 };
    const first = store.repliesData.contacts?.[0];
    if (first && !store.replySelectedJobId) {
      store.replySelectedJobId = first.job_id;
      store.replyConversation = await invoke("account_reply_conversation", { accountId: first.account_id, jobId: first.job_id }).catch(() => null);
    }
  } catch (err) { toast(`加载消息失败：${errMsg(err)}`, "error"); }
}

async function loadLogs() {
  try {
    store.logsData = (await invoke("all_logs", { accountId: store.logAccountId || undefined, level: store.logLevel || undefined, limit: 250 })) || { items: [], total: 0 };
  } catch (err) { toast(`加载日志失败：${errMsg(err)}`, "error"); }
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
    store.configDrawerSnapshot = snap;
    store.configDrawerDraft = normalizeConfig(snap?.config || store.globalPreset);
    store.configDrawerOverrides = structuredClone(snap?.overrides || {});
    store.configDrawerOverrideKeys = snap?.overrideKeys || [];
    store.resumeDrafts.account = buildResumeDraft((snap?.resume || store.globalResume)?.document || null);
    store.resumeUi.account = { rawExpanded: false, analyzing: false };
    render();
  } catch (err) {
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
    const counts = { authenticated: 0, "signed-out": 0, verification: 0, unknown: 0, failed: 0 };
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
      if (counts.unknown) parts.push(`${counts.unknown} 个未识别`);
      if (counts.failed) parts.push(`${counts.failed} 个失败`);
      toast(`状态检测完成：${parts.join("，") || "无账号"}`, counts.failed || counts.verification ? "warn" : "ok");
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

const syncOverride = (scope, path, value) => { if (scope === "account") mergeOverride(path, value); };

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
  const additions = String(rawText || "").split(/[，,\n]+/).map((s) => s.trim()).filter(Boolean);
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
    if (res) {
      store.configDrawerDraft = normalizeConfig(res.effectiveConfig);
      store.configDrawerOverrides = res.overrides || {};
      store.configDrawerOverrideKeys = res.overrideKeys || [];
    }
    toast(okMsg);
    await loadAccounts();
    render();
  } catch (err) { toast(`${errPrefix}：${errMsg(err)}`, "error"); }
}

async function persistLlmDraftKey(llmCfg) {
  const draftKey = String(store.llmKeyDraft || "").trim();
  if (isOllamaConfig(llmCfg, store.llm) || !draftKey) return;
  const keyRes = await invoke("llm_action", {
    action: "save_key",
    apiKey: draftKey,
    baseUrl: llmCfg.base_url,
    apiKeyEnv: llmCfg.api_key_env,
  });
  if (keyRes) store.llm = { ...store.llm, ...keyRes };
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

function render() {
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
  if (ds.pickAddPlatform) { store.addAccountPlatform = ds.pickAddPlatform; return render(); }
  if (ds.confirmAddAccount !== undefined) {
    try {
      const alias = appEl.querySelector("[data-add-alias]")?.value?.trim() || "";
      const note = appEl.querySelector("[data-add-note]")?.value?.trim() || "";
      const created = await invoke("account_create", { platform: store.addAccountPlatform, alias: alias || undefined, note });
      store.addAccountOpen = false;
      toast(`已创建账号：${created?.alias || store.addAccountPlatform}`);
      await loadAccounts();
      render();
    } catch (err) { toast(`创建失败：${errMsg(err)}`, "error"); }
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
  if (ds.acctToggle) {
    const card = store.accounts.get(ds.acctToggle);
    if (!card) return;
    if ((card.active && !card.paused) || card.paused) {
      const action = card.paused ? "resume" : "pause";
      await invoke("account_control", { accountId: card.id, action }).catch((e) => toast(`${card.paused ? "恢复" : "暂停"}失败：${e}`, "error"));
      await loadAccounts();
      return render();
    }
    if (card.status === "login_required") return openPreview(card.id);
    store.sendConfirm = { mode: "single", accountIds: [card.id] };
    return render();
  }
  if (ds.batchAction) {
    const ids = [...store.selectedIds].filter((id) => store.accounts.has(id));
    if (!ids.length) return;
    if (ds.batchAction === "start") { store.sendConfirm = { mode: "batch", accountIds: ids }; return render(); }
    try {
      const results = await invoke("batch_control", { accountIds: ids, action: ds.batchAction });
      const okCount = (results || []).filter((r) => r.ok).length;
      toast(`批量${ds.batchAction === "pause" ? "暂停" : "停止"}完成：${okCount}/${ids.length} 成功`);
      await loadAccounts();
      render();
    } catch (err) { toast(`批量操作失败：${errMsg(err)}`, "error"); }
    return;
  }
  if (ds.confirmStartSend !== undefined && store.sendConfirm) {
    const ids = store.sendConfirm.accountIds;
    store.sendConfirm = null;
    render();
    try {
      if (ids.length === 1) {
        await invoke("account_start", { accountId: ids[0], mode: "send" });
        toast("已启动后台投递");
      } else {
        const res = await invoke("batch_control", { accountIds: ids, action: "start", mode: "send" });
        const okCount = (res || []).filter((r) => r.ok).length;
        toast(`批量启动：${okCount}/${ids.length} 成功`, okCount === ids.length ? "ok" : "warn");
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
    try {
      const resumeRes = await saveDirtyResume("global");
      if (!resumeRes.ok) return;
      await invoke("global_preset_save", { config: store.globalPresetDraft });
      store.globalPreset = structuredClone(store.globalPresetDraft);
      toast(resumeRes.saved ? "全局策略模板与简历画像已保存" : "全局策略模板已保存并同步至空闲账号");
      render();
      flashPresetSaved();
    } catch (err) { toast(`保存失败：${errMsg(err)}`, "error"); }
    return;
  }
  if (ds.saveAccountConfig !== undefined && store.configDrawerAccountId) {
    try {
      const resumeRes = await saveDirtyResume("account");
      if (!resumeRes.ok) return;
      await applyAccountConfigSave(
        store.configDrawerAccountId,
        { overrides: store.configDrawerOverrides },
        resumeRes.saved ? "已保存账号独立配置与简历画像" : "已保存此账号独立配置",
      );
    } catch (err) { toast(`保存失败：${errMsg(err)}`, "error"); }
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
    syncOverride(scope, "run", preset);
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
        cfg.schedule.batches.push({ id: `b-${Date.now()}`, start: "09:00", end: "10:00", platform: cfg.platform === "liepin" ? "boss" : cfg.platform, quantity: 20, rest_minutes: 30 });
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
      if (!String(draft.text || "").trim()) return toast("请先拖入简历文件或粘贴简历正文", "warn");
      store.resumeUi[scope].analyzing = true;
      render();
      try {
        if (draft.text !== (snap?.document?.text || "")) {
          const saved = await invoke(
            scope === "account" ? "account_resume_action" : "global_resume_action",
            scope === "account"
              ? { action: "saveAll", accountId: store.configDrawerAccountId, text: draft.text }
              : { action: "saveAll", text: draft.text },
          );
          if (saved) syncResumeDraft(scope, saved);
        }
        const latestRev = getResumeSnapshotByScope(scope)?.document?.revision;
        await runResumeAction(
          scope,
          { action: "analyze", ...(latestRev ? { revision: latestRev } : {}) },
          "已完成 AI 人才画像提取",
          { errPrefix: "AI 提取画像失败", collapseRaw: true },
        );
      } catch (err) {
        toast(`AI 提取画像失败：${errMsg(err)}`, "error");
      } finally {
        store.resumeUi[scope].analyzing = false;
        render();
      }
      return;
    }
    return;
  }

  // History actions
  if (ds.historySub) {
    store.historySubTab = ds.historySub;
    if (ds.historySub === "greetings" && store.historyAccountId) {
      store.greetingsData = await invoke("account_greetings_list", { accountId: store.historyAccountId }).catch(() => ({ items: [], total: 0 }));
    }
    return render();
  }
  if (ds.historyStatus !== undefined) { store.historyStatus = store.historyStatus === ds.historyStatus ? "" : ds.historyStatus; return render(); }
  if (ds.historyIdx !== undefined) { store.historyDetail = filterDeliveries(store, true)[Number(ds.historyIdx)] || null; return render(); }
  if (ds.exportCsv !== undefined) { const saved = await invoke("export_history_csv", { accountId: store.historyAccountId || undefined }).catch(() => null); if (saved) toast(`已导出：${saved}`); return; }
  if (ds.refreshGreetings !== undefined && store.historyAccountId) {
    store.greetingsData = await invoke("account_greetings_list", { accountId: store.historyAccountId }).catch(() => ({ items: [], total: 0 }));
    return render();
  }
  if (ds.resolveStatus) {
    const note = appEl.querySelector("[data-resolve-note]")?.value?.trim() || "";
    if (!note) return toast("请填写人工核对说明", "warn");
    await invoke("account_resolve_delivery", { accountId: ds.resolveAccount, jobId: ds.resolveJob, status: ds.resolveStatus, note }).catch((e) => toast(`登记失败：${e}`, "error"));
    store.historyDetail = null;
    await loadDeliveries();
    return render();
  }
  if (ds.verifyJob) {
    await invoke("account_start", { accountId: ds.verifyAccount, mode: "verify", jobId: ds.verifyJob }).catch((e) => toast(`核对失败：${e}`, "error"));
    store.historyDetail = null;
    await loadAccounts();
    return openPreview(ds.verifyAccount, { attachOnly: true });
  }
  if (ds.openJobUrl && ds.openJobAccount) {
    store.historyDetail = null;
    await openPreview(ds.openJobAccount);
    await invoke("account_open_job", { accountId: ds.openJobAccount, url: ds.openJobUrl }).catch((e) => toast(`打开失败：${e}`, "error"));
    return;
  }

  // Replies
  if (ds.replySelect) {
    store.replySelectedJobId = ds.replySelect;
    store.replyConversation = await invoke("account_reply_conversation", { accountId: ds.replyAcct, jobId: ds.replySelect }).catch(() => null);
    return render();
  }
  if (ds.replyRead) {
    await invoke("account_reply_action", { accountId: ds.replyAcct, action: "read", jobId: ds.replyRead }).catch((e) => toast(`读取失败：${e}`, "error"));
    store.replyConversation = await invoke("account_reply_conversation", { accountId: ds.replyAcct, jobId: ds.replyRead }).catch(() => null);
    return render();
  }
  if (ds.replyGenerate) {
    const res = await invoke("account_reply_action", { accountId: ds.replyAcct, action: "generate", jobId: ds.replyGenerate }).catch((e) => { toast(`生成失败：${e}`, "error"); return null; });
    if (res?.draft?.message) store.replyDraftText = res.draft.message;
    return render();
  }
  if (ds.replySend) {
    const msg = appEl.querySelector("[data-reply-draft]")?.value?.trim() || "";
    if (!msg) return toast("请输入回复内容", "warn");
    await invoke("account_reply_action", { accountId: ds.replyAcct, action: "send", jobId: ds.replySend, message: msg }).catch((e) => toast(`发送失败：${e}`, "error"));
    store.replyDraftText = "";
    toast("回复已提交");
    await loadReplies();
    return render();
  }

  // Logs & Settings
  if (ds.refreshLogs !== undefined) { await loadLogs(); return render(); }
  if (ds.exportDiag !== undefined) { const saved = await invoke("export_diagnostics_json", { accountId: store.logAccountId || undefined }).catch(() => null); if (saved) toast(`已导出诊断：${saved}`); return; }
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
    if (store.llmTesting || !store.globalPresetDraft) return;
    const llmCfg = store.globalPresetDraft.llm;
    store.llmTesting = true;
    store.llmTestStatus = null;
    store.llmModelMenuOpen = false;
    render();
    try {
      await persistLlmDraftKey(llmCfg);
      if (!isOllamaConfig(llmCfg, store.llm)) store.llmKeyDraft = "";
      const t0 = performance.now();
      const res = await invoke("llm_action", {
        action: "test_models",
        provider: llmCfg.provider,
        baseUrl: llmCfg.base_url,
        apiKeyEnv: llmCfg.api_key_env,
        model: llmCfg.model,
      });
      const models = normalizeModelNames(res?.models);
      store.fetchedModels = models;
      store.llmTestStatus = { ok: true, latencyMs: Math.max(1, Math.round(performance.now() - t0)), count: models.length };
    } catch (e) {
      const rawMsg = String(errMsg(e) || "请求失败").replace(/^Error:\s*/i, "");
      store.llmTestStatus = { ok: false, error: rawMsg.length > 52 ? `${rawMsg.slice(0, 52)}…` : rawMsg };
    } finally {
      store.llmTesting = false;
      render();
    }
    return;
  }
  if (ds.saveAllSettings !== undefined && store.globalPresetDraft) {
    const llmCfg = store.globalPresetDraft.llm;
    try {
      await persistLlmDraftKey(llmCfg);
      const res = await invoke("llm_action", {
        action: "save_settings",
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
      store.llmKeyDraft = "";
      store.llmSavedSnapshot = buildAiSnapshot(llmCfg, store.llm);
      render();
      flashSettingsSaved("saved");
    } catch (e) { toast(`保存失败：${errMsg(e)}`, "error"); }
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
        alias: (m.alias || "").trim() || undefined,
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
  if (ds.openData !== undefined) { await invoke("open_data_dir").catch(() => {}); return toast("已打开 ./data 目录"); }
  if (ds.openUpdateModal !== undefined && store.updateInfo) { store.updateError = ""; store.updateModalOpen = true; return render(); }
  if (ds.checkUpdate !== undefined) return checkAppUpdate({ silent: false });
  if (ds.applyUpdate !== undefined) return applyAppUpdate({ openOnly: false });
  if (ds.openReleasePage !== undefined) return applyAppUpdate({ openOnly: true });
  if (ds.exportConfig !== undefined) { const p = await invoke("export_config_json").catch(() => null); if (p) toast(`已导出：${p}`); return; }
  if (ds.importConfig !== undefined) {
    const c = await invoke("import_config_json").catch(() => null);
    if (c) { store.globalPresetDraft = normalizeConfig(c); toast("配置已导入"); render(); }
  }
});

// Input handler (preserves focus during typing)
appEl.addEventListener("input", (ev) => {
  const el = ev.target;
  const ds = el.dataset || {};
  if (ds.paletteInput !== undefined) { store.paletteQuery = el.value; return render(); }
  if (ds.filterQ !== undefined) { store.filters.q = el.value; return; }
  if (ds.historySearch !== undefined) { store.historySearch = el.value; return; }
  if (ds.replySearch !== undefined) { store.replySearch = el.value; return; }
  if (ds.replyDraft !== undefined) { store.replyDraftText = el.value; return; }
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
    if (el.value !== "") store.globalPresetDraft.llm[ds.llmNum] = Number(el.value);
    return syncSettingsHeaderState();
  }

  const scope = ds.scope || (el.closest(".config-drawer") ? "account" : "global");
  if (ds.stratResumeText !== undefined) {
    const draft = ensureResumeDraft(scope);
    draft.text = el.value;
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
    if (!ev.isComposing && /[，,\n]/.test(el.value)) {
      const parts = el.value.split(/[，,\n]/);
      const tail = parts.pop() || "";
      commitTagsFromText(el, parts.join(","), { remainder: tail });
    }
    return;
  }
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
  if (ds.stratRun) {
    const v = el.value === "" ? null : parseLeadingZeroSafeInt(el.value, 0);
    cfg.run[ds.stratRun] = v;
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
    cfg.search.filters[ds.filterKey] = el.value;
    syncOverride(scope, `search.filters.${ds.filterKey}`, el.value);
    updateRuleSummaries(scope);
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
  if (ev.key === "Enter" || ev.key === "," || ev.key === "，") {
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
  if (ds.filterQ !== undefined || ds.historySearch !== undefined || ds.replySearch !== undefined || ds.logSearch !== undefined) return render();
  if (ds.filterPlatform !== undefined) { store.filters.platform = el.value; return render(); }
  if (ds.filterStatus !== undefined) { store.filters.status = el.value; return render(); }
  if (ds.selectAll !== undefined) {
    for (const a of visibleAccounts(store)) { if (el.checked) store.selectedIds.add(a.id); else store.selectedIds.delete(a.id); }
    return render();
  }
  if (ds.selectAccount) { if (el.checked) store.selectedIds.add(ds.selectAccount); else store.selectedIds.delete(ds.selectAccount); return render(); }
  if (ds.historyAccount !== undefined) {
    store.historyAccountId = el.value;
    if (store.historySubTab === "greetings") {
      store.greetingsData = el.value ? (await invoke("account_greetings_list", { accountId: el.value }).catch(() => ({ items: [], total: 0 }))) : { items: [], total: 0 };
    } else await loadDeliveries();
    return render();
  }
  if (ds.historyPlatform !== undefined) { store.historyPlatform = el.value; await loadDeliveries(); return render(); }
  if (ds.historyStatusSelect !== undefined) { store.historyStatus = el.value; return render(); }
  if (ds.replyAccount !== undefined) { store.replyAccountId = el.value; store.replySelectedJobId = ""; await loadReplies(); return render(); }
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
    if (el.value === "全国") cfg.search.city = "全国";
    else {
      const f = (store.regions.provinces || []).find((p) => p.name === el.value);
      if (f?.cities?.length) cfg.search.city = f.cities[0];
    }
    syncOverride(scope, "search.city", cfg.search.city);
    return render();
  }
  if (ds.cityValue !== undefined) { cfg.search.city = el.value; syncOverride(scope, "search.city", el.value); return render(); }
  if (ds.stratMsgMode !== undefined) { cfg.message.mode = el.value; syncOverride(scope, "message.mode", el.value); return render(); }
  if (ds.stratMsgToggle) { cfg.message[ds.stratMsgToggle] = el.checked; syncOverride(scope, `message.${ds.stratMsgToggle}`, el.checked); return render(); }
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
    cfg.search.filters[ds.filterKey] = el.value;
    syncOverride(scope, `search.filters.${ds.filterKey}`, el.value);
    return updateRuleSummaries(scope);
  }
  if (ds.stratBatchId && ds.batchKey) {
    const b = cfg.schedule.batches.find((x) => x.id === ds.stratBatchId);
    if (b) {
      b[ds.batchKey] = ["quantity", "rest_minutes"].includes(ds.batchKey) ? parseLeadingZeroSafeInt(el.value, 0) : el.value;
      syncOverride(scope, "schedule.batches", cfg.schedule.batches);
      render();
    }
  }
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
  if (ev.type === "accounts_changed") { await loadAccounts(); await syncHolidayState(); return render(); }
  if (ev.type === "browser_state" && acctId) {
    const card = store.accounts.get(acctId);
    const nextLogin = ev.payload?.loginState ?? ev.payload?.login_state;
    if (card && nextLogin !== undefined) {
      const changed = applyLoginStateToCard(card, nextLogin);
      if (changed) {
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
        if (loginChanged) queueCardPatch(acctId);
      }
    }
    if (store.previewAccountId === acctId || loginChanged) render();
    return;
  }
  if (ev.type === "task_event" && acctId) {
    const p = ev.payload?.event || ev.payload || {};
    const card = store.accounts.get(acctId);
    if (!card) return;
    if (p.type === "run_started") {
      card.active = true; card.paused = false; card.status = "running"; card.startedAt = ev.ts || new Date().toISOString();
    } else if (p.type === "run_updated") {
      card.scanned = p.scanned ?? card.scanned;
      card.matched = p.matched ?? card.matched;
      card.sent = p.sent ?? card.sent;
      card.lastNote = p.note ?? card.lastNote;
      card.paused = p.status === "paused";
      card.active = ["running", "starting"].includes(p.status);
      card.status = p.status === "completed" ? "completed" : card.paused ? "paused" : card.active ? "running" : card.status;
      if (card.target > 0) card.pct = Math.min(100, Math.round((card.sent / card.target) * 100));
    } else if (p.type === "run_finished") {
      card.active = false; card.paused = false;
      card.status = p.status === "completed" ? "completed" : p.status === "needs_attention" ? "needs_attention" : "idle";
      card.lastNote = p.note ?? card.lastNote;
    } else if (p.type === "log" && p.message) {
      store.logsData.items.unshift({ id: `live-${Date.now()}`, account_id: acctId, account_alias: card.alias, platform: card.platform, time: p.time || ev.ts, level: p.level || "info", kind: p.kind || "task", message: p.message });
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
  try { const r = await fetch("./data/regions.json"); if (r.ok) store.regions = await r.json(); } catch {}
  await Promise.all([loadAccounts(), loadGlobalPreset(), loadLlmStatus()]);
  if (store.globalPresetDraft?.llm) store.llmSavedSnapshot = buildAiSnapshot(store.globalPresetDraft.llm, store.llm);
  if (isTauri()) store.isMaximized = await windowAction("isMaximized").catch(() => false);

  await listenEvents(handleAppEvent);
  await listenNativeDragDrop(handleNativeFileDrag);
  if (isTauri()) setTimeout(() => checkAppUpdate({ silent: true }), 3000);

  setInterval(() => {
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
    if (dz.dataset.locked === "1") return toast("请先停止或暂停该账号任务，再拖入导入简历", "warn");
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
