import { PLATFORM_MAP, esc, formatTime, renderAccountOptions, statusLabel, statusTone } from "./constants.js";
import { icon } from "./icons.js";

const recruiterText = (row) => String(row?.recruiter || "").split("\n").map((s) => s.trim()).filter(Boolean).join(" · ");
const initialOf = (row) => [...(row?.recruiter?.trim() || row?.company || "聘")][0] || "聘";

export function renderRepliesPage(store) {
  const accounts = [...store.accounts.values()];
  const aFilter = store.replyAccountId || "";
  const activeAccount = aFilter ? store.accounts.get(aFilter) : null;
  const q = (store.replySearch || "").trim().toLowerCase();
  const contacts = (store.repliesData?.contacts || []).filter((c) =>
    (!aFilter || c.account_id === aFilter)
    && (!q || `${c.title || ""} ${c.company || ""} ${c.recruiter || ""} ${c.account_alias || ""}`.toLowerCase().includes(q)),
  );
  const selected = contacts.find((c) => c.job_id === store.replySelectedJobId) || contacts[0] || null;
  const selectedPm = selected ? (PLATFORM_MAP[selected.platform] || PLATFORM_MAP.boss) : null;
  const selectedAcct = selected ? store.accounts.get(selected.account_id) : activeAccount;
  const context = store.replyConversation?.jobId === selected?.job_id ? store.replyConversation?.context : null;
  const draftText = store.replyDraftText ?? "";
  const replies = (store.repliesData?.items || []).filter((r) => !aFilter || r.account_id === aFilter);

  return `
    <div class="subpage">
      <div class="page-head">
        <div>
          <h1>消息汇总</h1>
          <p>跨账号集中管理招聘方对话、AI 草稿回复与自动回复开关。</p>
        </div>
        <div class="head-actions">
          <select data-reply-account aria-label="筛选账号">${renderAccountOptions(accounts, aFilter)}</select>
          <button type="button" class="btn sm" data-nav="settings">${icon("sparkles", 14)} AI 配置</button>
        </div>
      </div>

      ${activeAccount?.platform === "zhaopin" ? `
        <div class="inline-banner warn">
          ${icon("info", 15)}
          <span>智联招聘受平台限制不支持应用内消息读写，请打开该账号实时视口预览或使用智联 App 回复。</span>
        </div>` : ""}

      <div class="reply-split">
        <section class="surface-panel">
          <div class="toolbar">
            <div class="search-input grow">
              ${icon("search", 14)}
              <input data-reply-search value="${esc(store.replySearch || "")}" placeholder="搜索职位或公司">
            </div>
            <span class="toolbar-count">${contacts.length}</span>
          </div>
          <div class="contact-list">
            ${contacts.length ? contacts.map((c) => {
              const pm = PLATFORM_MAP[c.platform] || PLATFORM_MAP.boss;
              return `
                <button type="button" class="contact-item ${c.job_id === selected?.job_id ? "selected" : ""}" data-reply-select="${esc(c.job_id)}" data-reply-acct="${esc(c.account_id || "")}">
                  <span class="avatar">${esc(initialOf(c))}</span>
                  <span class="contact-main">
                    <strong data-tip-when="overflow">${esc(c.title)}</strong>
                    <small data-mask data-tip-when="overflow"><img class="inline-site-ico" src="${pm.icon}" alt="" width="12" height="12">${esc(c.account_alias || pm.short)} · ${esc(c.company)}</small>
                  </span>
                  <span class="contact-meta"><time>${formatTime(c.updated_at).slice(0, 5)}</time></span>
                </button>`;
            }).join("") : `<div class="empty-state small"><p>暂无已沟通会话。</p></div>`}
          </div>
        </section>

        <section class="surface-panel reply-chat-pane">
          ${selected ? `
            <div class="chat-head">
              <div>
                <h2>${esc(selected.title)}</h2>
                <p data-mask>${esc(selected.company)}${recruiterText(selected) ? ` · ${esc(recruiterText(selected))}` : ""} · ${esc(selectedPm?.name || "")}</p>
              </div>
              <div class="row-actions">
                ${selectedAcct ? `<button type="button" class="btn sm" data-acct-preview="${esc(selectedAcct.id)}">${icon("monitor", 13)} 视口</button>` : ""}
                <button type="button" class="btn sm" data-reply-read="${esc(selected.job_id)}" data-reply-acct="${esc(selected.account_id || "")}">${icon("reload", 13)} 读取</button>
              </div>
            </div>
            <div class="chat-scroll">
              ${context?.messages?.length ? context.messages.map((m) => `
                <div class="bubble ${m.role === "user" ? "them" : "me"}">
                  <small>${m.role === "user" ? "招聘方" : "我"}</small>
                  <p>${esc(m.content)}</p>
                </div>`).join("") : `<div class="empty-state small"><p>点击「读取」同步最新对话。</p></div>`}
            </div>
            <div class="chat-composer">
              <textarea data-reply-draft rows="3" placeholder="点击「生成草稿」由本地 AI 起草，或直接输入回复">${esc(draftText)}</textarea>
              <div class="composer-bar">
                <span class="muted">发送前将复核会话指纹，单次发送不重试。</span>
                <div class="row-actions">
                  <button type="button" class="btn sm" data-reply-generate="${esc(selected.job_id)}" data-reply-acct="${esc(selected.account_id || "")}" ${!store.llm?.configured ? "disabled" : ""}>${icon("sparkles", 13)} 生成草稿</button>
                  <button type="button" class="btn sm primary" data-reply-send="${esc(selected.job_id)}" data-reply-acct="${esc(selected.account_id || "")}" ${!draftText.trim() ? "disabled" : ""}>${icon("send", 13)} 发送回复</button>
                </div>
              </div>
            </div>` : `<div class="empty-state"><p>从左侧选择会话查看详情。</p></div>`}
        </section>
      </div>

      <section class="surface-panel">
        <div class="panel-head">
          <h2>近期回复记录</h2>
          <span class="toolbar-count">${replies.length} 条</span>
        </div>
        ${replies.length ? `
          <div class="table-wrap">
            <table>
              <thead><tr><th>账号</th><th>职位 / 公司</th><th>回复正文</th><th>状态</th></tr></thead>
              <tbody>
                ${replies.map((r) => `
                  <tr>
                    <td data-mask>${esc(r.account_alias || r.account_id || "-")}</td>
                    <td><strong>${esc(r.title)}</strong><small>${esc(r.company)}</small></td>
                    <td class="msg-cell">${esc(r.message)}</td>
                    <td><span class="badge ${statusTone(r.status)}">${esc(statusLabel(r.status))}</span></td>
                  </tr>`).join("")}
              </tbody>
            </table>
          </div>` : `<div class="empty-state small"><p>暂无回复记录。</p></div>`}
      </section>
    </div>`;
}
