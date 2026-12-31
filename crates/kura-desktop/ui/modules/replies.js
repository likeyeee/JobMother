import { PLATFORM_MAP, esc, formatTime, renderAccountOptions, statusLabel, statusTone } from "./constants.js";
import { icon } from "./icons.js";
import { isOllamaConfig, renderModalShell } from "./modals.js";

export const conversationKey = (accountId, jobId) => JSON.stringify([accountId, jobId]);

export function replySession(store, accountId, jobId) {
  const key = conversationKey(accountId, jobId);
  if (!store.replySessions.has(key)) {
    store.replySessions.set(key, { text: "", context: null, replyId: null, fresh: false, busy: "", sequence: 0 });
  }
  return store.replySessions.get(key);
}

export function replyContacts(store) {
  const q = (store.replySearch || "").trim().toLowerCase();
  return (store.repliesData?.contacts || []).filter((c) =>
    (!store.replyAccountId || c.account_id === store.replyAccountId)
    && (!q || `${c.title || ""} ${c.company || ""} ${c.recruiter || ""} ${c.account_alias || ""}`.toLowerCase().includes(q)),
  );
}

export function currentContact(store, contacts = replyContacts(store)) {
  return contacts.find((c) => conversationKey(c.account_id, c.job_id) === store.replySelectedKey) || contacts[0] || null;
}

const recruiterText = (row) => String(row?.recruiter || "").split("\n").map((s) => s.trim()).filter(Boolean).join(" · ");
const initialOf = (row) => [...(row?.recruiter?.trim() || row?.company || "聘")][0] || "聘";

export function renderAutoReplyConfirm(store) {
  const target = store.autoReplyConfirm;
  if (!target) return "";
  const name = PLATFORM_MAP[target.platform]?.name || "";
  const identity = name === target.alias ? name : [name,target.alias].filter(Boolean).join(" · ");
  return renderModalShell({
    name: "autoReplyConfirm",
    titleId: "auto-reply-title",
    title: "确认本轮自动回复",
    subtitle: "仅检查下方会话。对方发来新文字时，AI 会结合当前会话，选取一条还没问过的岗位问题并尝试发送。",
    body: `<div class="quote-box" data-mask><strong>${esc(identity)}</strong>
        <p>${esc(target.title)} · ${esc(target.company)}</p></div>
      <p>有草稿、没有新消息或需要本人决定时跳过。本次检查后结束，不会持续监控。</p>
      <label><input type="checkbox" data-auto-independent ${target.independentQuota ? "checked" : ""}> 本次回复单独计数，不使用投递的每日额度</label>`,
    foot: `<button type="button" class="btn sm" data-modal-close="autoReplyConfirm">取消</button>
      <button type="button" class="btn sm primary" data-confirm-auto-reply>检查并自动回复</button>`,
  });
}

export function renderRepliesPage(store) {
  const accounts = [...store.accounts.values()];
  const aFilter = store.replyAccountId || "";
  const activeAccount = aFilter ? store.accounts.get(aFilter) : null;
  const contacts = replyContacts(store);
  const selected = currentContact(store, contacts);
  const selectedPm = selected ? (PLATFORM_MAP[selected.platform] || PLATFORM_MAP.boss) : null;
  const selectedAcct = selected ? store.accounts.get(selected.account_id) : activeAccount;
  const session = selected ? replySession(store, selected.account_id, selected.job_id) : null;
  const context = session?.context;
  const draftText = session?.text || "";
  const ready = !!(session?.fresh && context?.canReply && context?.fingerprint && !session?.busy && !selectedAcct?.active && !selectedAcct?.scheduled);
  const aiReady = store.llm?.configured || isOllamaConfig(store.globalPreset?.llm, store.llm);
  const canGenerate = ready && aiReady;
  const autoAvailable = !!(selected?.confirmed && selectedAcct && ["boss","zhaopin","liepin","job58","yupao"].includes(selected.platform));
  const disabledAuto = !aiReady || session?.busy || session?.text?.trim() || selectedAcct?.active || selectedAcct?.scheduled || selectedAcct?.autoReplyEnabled;
  const replies = (store.repliesData?.items || []).filter((r) => !aFilter || r.account_id === aFilter);

  return `
    <div class="subpage">
      <div class="page-head">
        <div>
          <h1>消息汇总</h1>
          <p>跨账号查看招聘方对话、生成草稿并确认回复。</p>
        </div>
        <div class="head-actions">
          <select data-reply-account aria-label="筛选账号">${renderAccountOptions(accounts, aFilter)}</select>
          <button type="button" class="btn sm" data-nav="settings">${icon("sparkles", 14)} AI 配置</button>
        </div>
      </div>

      ${activeAccount?.platform === "zhaopin" ? `
        <div class="inline-banner warn">
          ${icon("info", 15)}
          <span>智联仅处理已确认投递且能核对原招呼的会话，不扫描整个收件箱。</span>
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
                <button type="button" class="contact-item ${c === selected ? "selected" : ""}" data-reply-select="${esc(c.job_id)}" data-reply-acct="${esc(c.account_id || "")}">
                  <span class="avatar">${esc(initialOf(c))}</span>
                  <span class="contact-main">
                    <strong data-tip-when="overflow">${esc(c.title)}</strong>
                    <small data-mask data-tip-when="overflow"><img class="inline-site-ico" src="${pm.icon}" alt="" width="12" height="12">${esc(c.account_alias || pm.short)} · ${esc(c.company)}</small>
                  </span>
                  <span class="contact-meta">
                    ${c.check_status === "manual" ? '<span class="badge warn" data-manual-turn>本人处理</span>' : c.check_status === "pending" ? '<span class="badge accent">待回复</span>' : `<time>${formatTime(c.updated_at).slice(0, 5)}</time>`}
                  </span>
                </button>`;
            }).join("") : `<div class="empty-state small"><p>暂无已沟通会话。</p></div>`}
          </div>
        </section>

        <section class="surface-panel reply-chat-pane">
          ${selected ? `
            <div class="chat-head">
              <div>
                <h2>${esc(selected.title)}</h2>
                <p data-mask>${esc(selected.account_alias || selected.account_id)} · ${esc(selected.company)}${recruiterText(selected) ? ` · ${esc(recruiterText(selected))}` : ""} · ${esc(selectedPm?.name || "")}</p>
              </div>
              <div class="row-actions">
                ${selectedAcct ? `<button type="button" class="btn sm" data-acct-preview="${esc(selectedAcct.id)}">${icon("monitor", 13)} 视口</button>` : ""}
                ${selected.platform === "job51" && selected.url ? `<button type="button" class="btn sm" data-open-job-account="${esc(selected.account_id)}" data-open-job-url="${esc(selected.url)}" ${selectedAcct?.active || selectedAcct?.scheduled ? "disabled" : ""}>打开原职位</button>` : ""}
                <button type="button" class="btn sm" data-reply-read="${esc(selected.job_id)}" ${session.busy || selectedAcct?.active || selectedAcct?.scheduled || selected.platform === "job51" ? "disabled" : ""} data-reply-acct="${esc(selected.account_id || "")}">${icon("reload", 13)} 读取</button>
              </div>
            </div>
            ${selected.platform === "job51" ? '<div class="inline-banner warn">前程无忧此版本未接通站内 IM。请打开原职位，按平台提示用手机沟通。已投递的岗位无需再次点击投递，申请结果见「投递记录」。</div>' : ""}
            ${selected.check_status === "manual" ? '<div class="inline-banner warn" data-manual-reason>上次检查已留给本人处理。请先读取最新对话，再自行决定是否回复。</div>' : ""}
            <div class="chat-scroll">
              ${context?.messages?.length ? context.messages.map((m) => `
                <div class="bubble ${m.role === "user" ? "them" : "me"}">
                  <small>${m.role === "user" ? "招聘方" : "我"}</small>
                  <p data-mask>${esc(m.content)}</p>
                </div>`).join("") : `<div class="empty-state small"><p>${selected.platform === "job51" ? "当前没有可读取的网页会话。" : "点击「读取」同步最新对话。"}</p></div>`}
            </div>
            <div class="chat-composer">
              <textarea data-reply-draft data-reply-acct="${esc(selected.account_id)}" data-reply-job="${esc(selected.job_id)}" rows="3" ${session.busy || selected.platform === "job51" ? "disabled" : ""} placeholder="${selected.platform === "job51" ? "此平台请在手机端回复" : "先读取对话，再生成草稿或输入回复"}">${esc(draftText)}</textarea>
              <div class="composer-bar">
                <span class="muted" data-reply-status>${esc(session.busy || session.resultNote || (selected.platform === "job51" ? "网页端不支持回复" : !session.fresh ? "请先读取当前对话。" : context?.reason || "发送前将复核会话，单次发送不重试。"))}</span>
                <div class="row-actions">
                  ${autoAvailable ? `<button type="button" class="btn sm" data-reply-auto="${esc(selected.job_id)}" data-reply-acct="${esc(selected.account_id)}" ${disabledAuto ? "disabled" : ""} data-tip="检查此职位的新消息，仅在需要时自动提问一次">本轮自动回复</button>` : ""}
                  <button type="button" class="btn sm" data-reply-generate="${esc(selected.job_id)}" data-reply-acct="${esc(selected.account_id || "")}" ${!canGenerate ? "disabled" : ""}>${icon("sparkles", 13)} 生成草稿</button>
                  <button type="button" class="btn sm primary" data-reply-send="${esc(selected.job_id)}" data-reply-acct="${esc(selected.account_id || "")}" ${!ready || !draftText.trim() ? "disabled" : ""}>${icon("send", 13)} 发送回复</button>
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
                    <td><strong>${esc(r.title)}</strong><small>${r.source === "auto" ? "自动回复" : "手动回复"} · ${esc(r.company)}</small></td>
                    <td class="msg-cell" data-mask>${esc(r.message)}</td>
                    <td><span class="badge ${statusTone(r.status)}">${esc(statusLabel(r.status))}</span></td>
                  </tr>`).join("")}
              </tbody>
            </table>
          </div>` : `<div class="empty-state small"><p>暂无回复记录。</p></div>`}
      </section>
    </div>`;
}
