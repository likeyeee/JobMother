import { esc } from "./constants.js";
import { icon, jobmotherMark } from "./icons.js";
import { countActiveAccounts } from "./store.js";

export const NAV_ITEMS = [
  { id: "accounts", label: "账号工作台", icon: "grid" },
  { id: "presets", label: "全局策略模板", icon: "sliders" },
  { id: "history", label: "投递记录", icon: "logs" },
  { id: "replies", label: "消息汇总", icon: "message" },
  { id: "logs", label: "日志", icon: "terminal" },
  { id: "settings", label: "设置", icon: "settings" },
];

const VIEW_TITLES = Object.fromEntries(NAV_ITEMS.map((n) => [n.id, n.label]));

export function renderTitlebar(store) {
  const isDark = document.documentElement.dataset.theme === "dark";
  return `
    <header class="titlebar" data-tauri-drag-region>
      <div class="tb-brand" data-tauri-drag-region>
        <span class="tb-logo-wrap" data-tauri-drag-region>${jobmotherMark(24, "tb-logo")}${store.holidayLogoSvg || ""}</span>
        <strong data-tauri-drag-region>JobMother</strong>
        <span class="tb-sep" aria-hidden="true"></span>
        <span class="tb-view-title" data-tauri-drag-region>${esc(VIEW_TITLES[store.activeView] || "账号工作台")}</span>
      </div>
      <div class="tb-drag-spacer" data-tauri-drag-region></div>
      <div class="tb-tools">
        ${store.updateInfo?.hasUpdate ? `
          <button type="button" class="tb-update-pill" data-open-update-modal data-tip="发现新版本，点击查看并更新" data-tip-side="bottom">
            ${icon("download", 12)}<span>新版 v${esc(store.updateInfo.latestVersion)}</span>
          </button>` : ""}
        <button type="button" class="tb-tool-btn ${store.privacyMasked ? "is-on" : ""}" data-toggle-privacy data-tip="${store.privacyMasked ? "关闭隐私遮罩" : "开启隐私遮罩（隐藏账号/邮箱/联系方式）"}" data-tip-side="bottom" aria-label="${store.privacyMasked ? "关闭隐私遮罩" : "开启隐私遮罩"}">
          ${icon(store.privacyMasked ? "eyeOff" : "eye", 14)}
        </button>
        <button type="button" class="tb-tool-btn" data-toggle-theme data-tip="切换浅色 / 深色主题" data-tip-side="bottom" aria-label="切换浅色或深色主题">
          ${icon(isDark ? "sun" : "moon", 14)}
        </button>
        <button type="button" class="tb-tool-btn kbd" data-open-palette data-tip="全局命令面板" data-tip-kbd="Ctrl+K" data-tip-side="bottom" aria-label="全局命令面板">
          ${icon("search", 13)}
          <span>Ctrl+K</span>
        </button>
        <span class="tb-win-divider" aria-hidden="true"></span>
        <button type="button" class="win-btn" data-win-cmd="minimize" data-tip="最小化" data-tip-side="bottom" aria-label="最小化">${icon("minimize", 13)}</button>
        <button type="button" class="win-btn" data-win-cmd="toggleMaximize" data-tip="${store.isMaximized ? "还原窗口" : "最大化"}" data-tip-side="bottom" aria-label="${store.isMaximized ? "还原窗口" : "最大化"}">${icon(store.isMaximized ? "restore" : "maximize", 12)}</button>
        <button type="button" class="win-btn danger" data-win-cmd="close" data-tip="关闭窗口" data-tip-tone="danger" data-tip-side="bottom" aria-label="关闭窗口">${icon("close", 13)}</button>
      </div>
    </header>`;
}

export function renderSidebar(store) {
  const runningCount = countActiveAccounts(store);
  const collapseLabel = store.sidebarCollapsed ? "展开侧栏" : "收起侧栏";
  return `
    <aside class="sidebar ${store.sidebarCollapsed ? "collapsed" : ""}" aria-label="主导航">
      <nav class="side-nav">
        ${NAV_ITEMS.map((item) => `
          <button type="button" class="side-item ${store.activeView === item.id ? "active" : ""}" data-nav="${item.id}" data-tip="${esc(item.label)}" data-tip-side="right" data-tip-when="collapsed" aria-label="${esc(item.label)}">
            ${icon(item.icon, 16)}
            <span class="side-label">${esc(item.label)}</span>
            ${item.id === "accounts" && runningCount > 0 ? `<span class="side-badge ok">${runningCount}</span>` : ""}
            ${item.id === "settings" && store.updateInfo?.hasUpdate ? `<span class="side-badge ok">新</span>` : ""}
          </button>`).join("")}
      </nav>
      <div class="side-foot">
        <button type="button" class="side-item" data-toggle-sidebar data-tip="${collapseLabel}" data-tip-side="right" data-tip-when="collapsed" aria-label="${collapseLabel}">
          ${icon("sidebar", 16)}
          <span class="side-label">${collapseLabel}</span>
        </button>
      </div>
    </aside>`;
}
