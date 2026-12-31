import { PLATFORM_MAP, esc } from "./constants.js";
import { icon } from "./icons.js";

const LOGIN_PILL_META = {
  authenticated: { label: "已登录", tone: "ok" },
  "signed-out": { label: "待登录", tone: "warn" },
  verification: { label: "需验证", tone: "danger" },
  restricted: { label: "平台限制访问", tone: "danger" },
  unknown: { label: "未检测", tone: "muted" },
};

export function renderPreviewDrawer(store) {
  const card = store.previewAccountId ? store.accounts.get(store.previewAccountId) : null;
  if (!card) return "";
  const pm = PLATFORM_MAP[card.platform] || PLATFORM_MAP.boss;
  const pill = LOGIN_PILL_META[card.loginState] || LOGIN_PILL_META.unknown;
  const isLoggedIn = card.loginState === "authenticated";
  const isRunning = !!(card.active && !card.paused);
  const isPaused = !!card.paused;
  const navLocked = card.scheduled || isRunning || isPaused || card.status === "running" || card.status === "paused" || card.status === "cooldown";
  const lockTip = "任务运行或暂停期间锁定手动跳转，任务结束后可操作";
  const operation = card.mode === "preview" ? "匹配预览中" : card.mode === "verify" ? "回执核对中"
    : card.mode?.startsWith("reply_") ? "会话处理中" : card.mode === "login" ? "登录检测中" : "投递中";
  const checking = store.checkingLoginIds?.has(card.id);
  const tab = (card.browser?.tabs || []).find((t) => t.id === card.browser?.activeId) || card.browser?.tabs?.[0];

  return `
    <div class="drawer-backdrop soft" data-close-preview>
      <aside class="preview-drawer" role="dialog" aria-modal="true" aria-label="实时视口预览">
        <div class="pv-bar">
          <div class="pv-ident" data-tip="${esc(tab?.url || pm.jobsUrl)}" data-tip-side="top">
            <img src="${pm.icon}" alt="" width="18" height="18">
            <strong data-mask>${esc(card.alias)}</strong>
            <span class="ac-pill ${pill.tone}" data-pv-login-pill>${pill.label}</span>
            ${isRunning ? `<span class="ac-pill ok">${operation} · 实时监看</span>` : isPaused ? `<span class="ac-pill warn">已暂停</span>` : ""}
          </div>
          <div class="pv-actions">
            <button type="button" class="btn sm" data-pv-check-login="${esc(card.id)}" ${checking || navLocked ? "disabled" : ""} data-tip="${navLocked ? lockTip : "立即检测当前网页登录状态"}" data-tip-side="top">
              ${icon(checking ? "reload" : "shield", 13, checking ? "spin" : "")} ${checking ? "检测中…" : "检测状态"}
            </button>
            <button type="button" class="btn sm ${!navLocked && card.loginState === "signed-out" ? "primary" : ""}" data-pv-nav="login" ${navLocked ? "disabled" : ""} ${navLocked ? `data-tip="${lockTip}" data-tip-side="top"` : ""}>${icon("qr", 13)} 扫码登录</button>
            <button type="button" class="btn sm ${!navLocked && isLoggedIn ? "primary" : ""}" data-pv-nav="jobs" ${navLocked ? "disabled" : ""} ${navLocked ? `data-tip="${lockTip}" data-tip-side="top"` : ""}>${icon("search", 13)} 职位搜索</button>
            <button type="button" class="icon-btn sm bordered" data-pv-nav="reload" ${navLocked ? "disabled" : ""} data-tip="${navLocked ? lockTip : "刷新当前网页"}" data-tip-side="top" aria-label="刷新当前网页">${icon("reload", 13)}</button>
            <button type="button" class="btn sm ${navLocked ? "primary" : ""}" data-close-preview data-tip="收起预览，后台任务继续运行" data-tip-side="top">${icon("collapse", 13)} 收起至后台</button>
          </div>
        </div>
        <div class="pv-slot" data-preview-viewport>
          <div class="viewport-placeholder">
            <img src="${pm.icon}" alt="" width="30" height="30">
            <p>${esc(store.previewLoading ? `正在加载 ${pm.name}…` : navLocked ? `${pm.name} · 正在同步后台实时画面…` : `${pm.name} · 独立会话视口就绪`)}</p>
            <small>${navLocked ? "任务期间可以点击右上角「收起至后台」隐藏视口" : "点击「扫码登录」或「职位搜索」挂载此账号专属 WebView2"}</small>
          </div>
        </div>
      </aside>
    </div>`;
}
