import { PLATFORM_MAP, esc, formatTime, renderAccountOptions } from "./constants.js";
import { icon } from "./icons.js";

const LOG_LEVELS = [["info", "Info"], ["ok", "OK"], ["warn", "Warn"], ["error", "Error"]];

export function normalizeLevel(level) {
  const value = String(level || "info").toLowerCase();
  return value === "warning" ? "warn" : value;
}

export function renderLogsPage(store) {
  const accounts = [...store.accounts.values()];
  const q = (store.logSearch || "").trim().toLowerCase();
  const items = (store.logsData?.items || []).filter((l) =>
    (!store.logAccountId || l.account_id === store.logAccountId)
    && (!store.logLevel || normalizeLevel(l.level) === store.logLevel)
    && (!q || `${l.message || ""} ${l.kind || ""} ${l.account_alias || ""} ${l.run_id || ""} ${l.job_id || ""}`.toLowerCase().includes(q)),
  );

  return `
    <div class="subpage">
      <div class="page-head">
        <div>
          <h1>运行日志与诊断</h1>
          <p>汇总所有账号的实时事件流、跳过原因与运行诊断报告。</p>
        </div>
        <div class="head-actions">
          <button type="button" class="btn sm" data-refresh-logs>${icon("reload", 13)} 刷新</button>
          <button type="button" class="btn sm" data-export-diag>${icon("download", 14)} 导出诊断 JSON</button>
        </div>
      </div>
      <section class="surface-panel">
        <div class="toolbar">
          <select data-log-account aria-label="筛选账号">${renderAccountOptions(accounts, store.logAccountId)}</select>
          <select data-log-level aria-label="筛选级别">
            <option value="">全部级别</option>
            ${LOG_LEVELS.map(([k, l]) => `<option value="${k}" ${store.logLevel === k ? "selected" : ""}>${l}</option>`).join("")}
          </select>
          <div class="search-input">
            ${icon("search", 14)}
            <input data-log-search value="${esc(store.logSearch)}" placeholder="搜索内容、任务或职位编号">
          </div>
          <span class="toolbar-count">${items.length >= 250 ? "最近 " : ""}${items.length} 条</span>
        </div>
        <div class="log-stream" data-log-stream>
          ${items.length ? items.map((l) => {
            const pm = PLATFORM_MAP[l.platform] || PLATFORM_MAP.boss;
            return `
              <div class="log-row ${esc(normalizeLevel(l.level))}">
                <time class="num">${formatTime(l.time)}</time>
                <span class="log-acct" data-mask data-tip-when="overflow"><img src="${pm.icon}" alt="" width="13" height="13">${esc(l.account_alias || l.account_id || "-")}</span>
                <span class="log-kind">${esc(l.kind || "info")}</span>
                <span class="log-msg">${esc(l.message || "")}</span>
              </div>`;
          }).join("") : `<div class="empty-state"><p>暂无日志记录。</p></div>`}
        </div>
      </section>
    </div>`;
}
