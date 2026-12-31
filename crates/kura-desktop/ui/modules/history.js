import {
  PLATFORMS,
  PLATFORM_MAP,
  esc,
  formatTime,
  renderAccountOptions,
  statusLabel,
  statusTone,
} from "./constants.js";
import { icon } from "./icons.js";
import { renderModalShell } from "./modals.js";

const OVERVIEW = [
  ["", "全部", "muted"],
  ["sent", "已送达", "ok"],
  ["resume_sent", "简历已投递", "ok"],
  ["contacted", "已建立沟通", "ok"],
  ["sending", "发送中", "warn"],
  ["unknown", "待核对", "warn"],
  ["partial", "部分完成", "warn"],
  ["not_sent", "未发送", "danger"],
];

export function filterDeliveries(store, includeStatus = true) {
  const { historyAccountId: aFilter, historyPlatform: pFilter, historyStatus: sFilter } = store;
  const q = (store.historySearch || "").trim().toLowerCase();
  return (store.deliveriesData?.items || []).filter((r) =>
    (!aFilter || r.account_id === aFilter)
    && (!pFilter || (r.platform || "boss") === pFilter)
    && (!includeStatus || !sFilter || r.status === sFilter)
    && (!q || [r.title, r.company, r.message, r.account_alias, r.note, r.job_id].some((v) => v?.toLowerCase().includes(q))),
  );
}

export function renderHistoryPage(store) {
  const sub = store.historySubTab || "deliveries";
  const accounts = [...store.accounts.values()];
  const { historyAccountId: aFilter = "", historyPlatform: pFilter = "", historyStatus: sFilter = "" } = store;
  const scoped = filterDeliveries(store, false);
  const rows = sFilter ? scoped.filter((r) => r.status === sFilter) : scoped;
  const counts = store.deliveriesData?.counts || {};
  if (!store.deliveriesData?.counts) for (const r of scoped) counts[r.status] = (counts[r.status] || 0) + 1;
  const total = store.deliveriesData?.total ?? rows.length;
  const nextOffset = store.deliveriesData?.nextOffset;
  const offset = store.historyOffset || 0;
  const greetings = store.greetingsData?.items || [];

  return `
    <div class="subpage">
      <div class="page-head">
        <div>
          <h1>投递记录</h1>
          <p>已送达按平台回执统计简历或招呼。已建立沟通包含网站原有会话，不计为送达。</p>
        </div>
        <div class="head-actions">
          <div class="segmented" role="tablist" aria-label="记录分类">
            <button type="button" role="tab" aria-selected="${sub === "deliveries"}" class="${sub === "deliveries" ? "active" : ""}" data-history-sub="deliveries">投递明细</button>
            <button type="button" role="tab" aria-selected="${sub === "greetings"}" class="${sub === "greetings" ? "active" : ""}" data-history-sub="greetings">招呼记录</button>
          </div>
          ${sub === "deliveries"
            ? `<button type="button" class="btn sm" data-export-csv>${icon("download", 14)} 导出 CSV</button>`
            : `<button type="button" class="btn sm" data-refresh-greetings>${icon("reload", 13)} 刷新</button>`}
        </div>
      </div>

      ${sub === "deliveries" ? `
        <div class="overview-tiles">
          ${OVERVIEW.filter(([k]) => !["resume_sent", "partial", "sending"].includes(k) || counts[k] || sFilter === k).map(([k, label, tone]) => `
            <button type="button" class="ov-tile ${tone} ${sFilter === k ? "selected" : ""}" data-history-status="${k}">
              <span>${label}</span><strong>${k ? (counts[k] || 0) : (store.deliveriesData?.scopedTotal ?? scoped.length)}</strong>
            </button>`).join("")}
        </div>
        <section class="surface-panel">
          <div class="toolbar">
            <select data-history-account aria-label="筛选账号">${renderAccountOptions(accounts, aFilter)}</select>
            <select data-history-platform aria-label="筛选平台">
              <option value="">全部平台</option>
              ${PLATFORMS.map((p) => `<option value="${p.id}" ${pFilter === p.id ? "selected" : ""}>${p.name}</option>`).join("")}
            </select>
            <div class="search-input">
              ${icon("search", 14)}
              <input data-history-search value="${esc(store.historySearch || "")}" placeholder="搜索职位、公司或消息">
            </div>
            <select data-history-status-select aria-label="筛选状态">
              <option value="">全部状态</option>
              ${OVERVIEW.slice(1).map(([k, l]) => `<option value="${k}" ${sFilter === k ? "selected" : ""}>${l}</option>`).join("")}
            </select>
            <span class="toolbar-count">${total} 条</span>
          </div>
          ${rows.length ? `
            <div class="table-wrap">
              <table>
                <thead><tr><th>职位 / 公司</th><th>账号 / 平台</th><th>状态</th><th>更新时间</th><th>操作</th></tr></thead>
                <tbody>
                  ${rows.map((r, idx) => {
                    const pm = PLATFORM_MAP[r.platform || "boss"] || PLATFORM_MAP.boss;
                    return `
                      <tr class="clickable-row" data-history-idx="${idx}">
                        <td><strong>${esc(r.title || "未命名职位")}</strong><small>${esc(r.company || "")}</small></td>
                        <td><span class="platform-tag" data-mask><img src="${pm.icon}" alt="" width="14" height="14">${esc(r.account_alias || pm.short)}</span></td>
                        <td><span class="badge ${statusTone(r.status)}">${esc(statusLabel(r.status, r.platform))}</span></td>
                        <td class="num">${formatTime(r.updated_at || r.created_at)}</td>
                        <td><button type="button" class="link-btn" data-history-idx="${idx}">详情</button></td>
                      </tr>`;
                  }).join("")}
                </tbody>
              </table>
            </div>` : `<div class="empty-state"><p>没有符合条件的投递记录</p></div>`}
          ${offset || nextOffset != null ? `<div class="toolbar">
            <button class="btn sm" data-history-page="${Math.max(0, offset - 120)}" ${offset ? "" : "disabled"}>上一页</button>
            <span class="toolbar-count">${rows.length ? offset + 1 : 0}–${offset + rows.length} / ${total}</span>
            <button class="btn sm" data-history-page="${nextOffset ?? 0}" ${nextOffset == null ? "disabled" : ""}>下一页</button>
          </div>` : ""}
        </section>` : `
        <section class="surface-panel">
          <div class="toolbar">
            <select data-history-account aria-label="筛选账号">${renderAccountOptions(accounts, aFilter, "选择账号查看招呼")}</select>
            <strong>共 ${store.greetingsData?.total ?? greetings.length} 条招呼记录</strong>
          </div>
          ${greetings.length ? `
            <div class="table-wrap">
              <table>
                <thead><tr><th>职位 / 公司</th><th>模式</th><th>模型</th><th>结果</th><th>时间</th></tr></thead>
                <tbody>
                  ${greetings.map((g) => {
                    const st = g.delivery_status || g.status;
                    return `
                      <tr>
                        <td><strong>${esc(g.title)}</strong><small>${esc(g.company)}</small></td>
                        <td>${g.mode === "preview" ? "预览" : "投递"}</td>
                        <td class="num">${esc(g.model || "-")}</td>
                        <td><span class="badge ${statusTone(st)}">${esc(statusLabel(st))}</span></td>
                        <td class="num">${formatTime(g.created_at)}</td>
                      </tr>`;
                  }).join("")}
                </tbody>
              </table>
            </div>` : `<div class="empty-state"><p>暂无招呼记录。请选择账号后刷新查看。</p></div>`}
        </section>`}
    </div>`;
}

export function renderHistoryDetailModal(row) {
  if (!row) return "";
  const pm = PLATFORM_MAP[row.platform || "boss"] || PLATFORM_MAP.boss;
  const resolvable = ["unknown", "partial"].includes(row.status);
  const statusHelp = row.status === "partial"
    ? "平台只确认了部分步骤。建联或简历提交后，所选招呼可能还没有发出，或没有取得一致的文字回执。请先只读核对，软件不会自动补发。"
    : row.status === "unknown"
      ? "平台结果尚未核实。请先只读核对，软件不会自动补发。"
      : "";
  const pending = resolvable || ["not_sent", "sending", "contacted"].includes(row.status);
  const label = row.status === "not_sent" ? "原计划内容（未发送）" : pending ? "计划内容（未确认送达）" : "投递内容";
  return renderModalShell({
    name: "historyDetail",
    titleId: "hd-title",
    headHtml: `
      <span class="badge ${statusTone(row.status)}">${esc(statusLabel(row.status, row.platform))}</span>
      <h2 id="hd-title">${esc(row.title)}</h2>
      <p>${esc(row.company)} · <span class="platform-tag inline" data-mask><img src="${pm.icon}" alt="" width="13" height="13">${esc(row.account_alias || pm.name)}</span> · ${formatTime(row.created_at)}</p>`,
    body: `
      ${statusHelp ? `<p class="inline-banner warn" data-delivery-explanation>${statusHelp}</p>` : ""}
      <h3>${label}</h3>
      <div class="quote-box">${esc(row.message || "未发送自定义消息")}</div>
      <h3>核对说明</h3>
      <p class="muted">${esc(row.note || "无")}</p>
      ${row.platform === "job51" && ["sent", "resume_sent"].includes(row.status) ? `
        <div class="verify-box">
          <p class="muted">可按原关键词在当前城市搜索并复核已申请标记。保留原回执，不会再次投递。</p>
          <button type="button" class="btn sm" ${row.busy ? "disabled" : ""} data-verify-account="${esc(row.account_id)}" data-verify-job="${esc(row.job_id)}">${icon("shield", 14)} 只读复核申请</button>
        </div>` : ""}
      ${resolvable ? `
        <div class="verify-box">
          <div class="verify-head">
            <strong>记录尚未确认送达</strong>
            <button type="button" class="btn sm" ${row.busy ? "disabled" : ""} data-verify-account="${esc(row.account_id || "")}" data-verify-job="${esc(row.job_id)}">${icon("shield", 14)} 只读核对</button>
          </div>
          <label class="field">
            <span>人工核对说明</span>
            <input data-resolve-note value="${esc(row.reviewDraft || "")}" ${row.busy ? "disabled" : ""} placeholder="请先在网站确认实际结果后填写说明">
          </label>
          <p class="muted">登记为未发送后，此岗位可能再次进入投递。已建联或回执不明时，请先只读核对。</p>
          <div class="row-actions">
            <button type="button" class="btn sm" ${row.busy ? "disabled" : ""} data-resolve-status="not_sent" data-resolve-account="${esc(row.account_id || "")}" data-resolve-job="${esc(row.job_id)}">登记为未发送</button>
            <button type="button" class="btn sm primary" ${row.busy ? "disabled" : ""} data-resolve-status="sent" data-resolve-account="${esc(row.account_id || "")}" data-resolve-job="${esc(row.job_id)}">登记为已发送</button>
          </div>
        </div>` : ""}`,
    foot: `
      ${row.url ? `<button type="button" class="btn sm" data-open-job-account="${esc(row.account_id || "")}" data-open-job-url="${esc(row.url)}">${icon("external", 13)} 在此账号预览打开</button>` : ""}
      <button type="button" class="btn sm" data-modal-close="historyDetail">关闭</button>`,
  });
}
