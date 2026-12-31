// Runs only in a verified job detail or the corresponding existing chat.
// The site nests another .im-message inside each bubble. Only top-level rows count.
args => {
  const shown = n => !!n?.isConnected && n.getClientRects().length > 0 &&
    getComputedStyle(n).visibility !== 'hidden' && getComputedStyle(n).display !== 'none';
  const list = (sel, root = document) => [...root.querySelectorAll(sel)].filter(shown);
  const one = (sel, root = document) => {
    const rows = list(sel, root);
    return rows.length === 1 ? rows[0] : null;
  };
  const text = n => (n?.innerText || '').trim();
  const key = Symbol.for('kura.zhaopin.verifiedChat');
  const guard = Symbol.for('deliverdesk.actionGuard');
  const blocked = () => list('[role=dialog], .el-dialog__wrapper, .im-dialog-root [class*="mask"]').length > 0;
  const arm = (node, valid) => {
    node.scrollIntoView({block:'center',inline:'nearest',behavior:'instant'});
    node[guard] = () => shown(node) && !node.disabled && node.getAttribute('aria-disabled') !== 'true' &&
      !blocked() && valid();
    if (!node[guard]()) return null;
    node.setAttribute('data-kura-target',args.token);
    node[Symbol.for('deliverdesk.clickTarget')] = args.token;
    node.addEventListener('click',e=>{
      if (!node[guard]()) {e.preventDefault(); e.stopImmediatePropagation();}
    }, {capture:true,once:true});
    const r=node.getBoundingClientRect();
    return {x:r.left+r.width/2,y:r.top+r.height/2};
  };
  if (args.op === 'open') {
    const btn = one('.job-summary .summary-planes__action button');
    if (!btn) return null;
    return arm(btn, () => location.origin + location.pathname === args.url &&
      btn === one('.job-summary .summary-planes__action button') && text(btn)==='继续沟通' &&
      text(one('.summary-planes__title'))===args.title && text(one('.company-info__name'))===args.company);
  }
  const current = () => {
    if (location.origin !== 'https://i.zhaopin.com' || location.pathname !== '/im' || blocked()) return null;
    const params = new URL(location.href).searchParams.getAll('sessionId');
    if (params.length!==1 || !/^[0-9a-f]{32}$/i.test(params[0])) return null;
    const root=one('.im-main-panel__chat');
    if (!root) return null;
    const header=one('.im-chat-header',root);
    if (!header || text(one('.im-chat-header__job-title',header)) !== args.title) return null;
    const href=one('a.im-chat-header__detail',header)?.href;
    if (!href) return null;
    const ref=new URL(href);
    if (ref.origin !== 'https://www.zhaopin.com' || !['.htm','.html'].some(ext =>
      ref.pathname === '/jobdetail/'+args.id+ext)) return null;
    const name=text(one('.im-chat-header__name',header));
    const company=text(list('.im-chat-header__meta-text',header)[0]);
    if (!name || !company || (company!==args.company && (company.length<4 || !args.company.startsWith(company)))) return null;
    const history=one('.im-main-panel__timeline-inner',root);
    const editor=one('textarea.im-sender__input',root);
    if (!history || !editor) return null;
    const messages=[];
    for (const row of list(':scope > .im-message',history)) {
      const bubble=one(':scope > .im-message__bubble',row);
      if (!bubble) return null;
      const mine=bubble.classList.contains('im-message__bubble--me');
      const txt=one('.im-msg-text',bubble);
      const body=text(txt);
      const normal=!row.classList.contains('im-message--custom') && !!txt && body.length>0 &&
        body.length<=4000 && !txt.querySelector('a, img, video, button, audio') &&
        !list('[class*="quote"],[class*="fail"],[class*="loading"],[class*="robot"]',bubble).length;
      const avatar=one('.im-message__avatar',bubble);
      const peer=!!avatar && avatar.getBoundingClientRect().left < bubble.getBoundingClientRect().left+bubble.getBoundingClientRect().width/2;
      const supported=normal && (mine || peer);
      const delivered=mine && supported && /^(送达|已送达|已读|未读)$/.test(text(one('.im-message__receipt',bubble)));
      messages.push({role:mine?'assistant':'user',content:supported?body:'[卡片或非文字消息]',supported,delivered});
    }
    const disabled=editor.disabled || editor.readOnly || !!list('.im-main-panel__forbid, .im-sender--disabled',root).length;
    const signature = JSON.stringify([params[0],name,company,args.id,args.title,messages.map(m=>[m.role,m.content,m.supported])]);
    return {root,editor,history,messages,signature,disabled};
  };
  const now=current();
  if (!now) return null;
  if (args.op==='read') {
    if (!now.messages.length) return null;
    window[key]={token:args.token,editor:now.editor,history:now.history,signature:now.signature};
    return {messages:now.messages.slice(-100),draft:!!now.editor.value.trim(),disabled:now.disabled};
  }
  const pin=window[key];
  if (!pin || pin.token!==args.token || now.editor!==pin.editor || pin.history!==now.history) return null;
  if (args.op==='receipt') {
    const original=JSON.parse(pin.signature), latest=JSON.parse(now.signature);
    if (JSON.stringify(original.slice(0,5))!==JSON.stringify(latest.slice(0,5))) return null;
    const saved=original[5], next=latest[5];
    if (now.editor.value || next.length<=saved.length || JSON.stringify(next.slice(0,saved.length))!==JSON.stringify(saved)) return null;
    const first=now.messages[saved.length];
    return {confirmed:first.delivered && first.content===args.text &&
      now.messages.filter(m=>m.role==='assistant' && m.content===args.text).length===1};
  }
  const valid=state=>!!state && state.signature===pin.signature && state.editor===pin.editor &&
    state.history===pin.history && !state.disabled && state.messages.at(-1)?.role==='user' && state.messages.at(-1)?.supported &&
    !state.messages.some(m=>m.role==='assistant' && m.content===args.text);
  if (!valid(now)) return null;
  if (args.op==='focus') {
    if (now.editor.value || (now.editor.maxLength>0 && args.text.length>now.editor.maxLength)) return null;
    now.editor.focus();
    return {focused:document.activeElement===now.editor && valid(current()) && !now.editor.value};
  }
  if (args.op==='submit') {
    if (now.editor.value!==args.text) return null;
    const button=one('button.im-sender__send-btn',now.root);
    if (!button || button.disabled) return {waiting:true};
    return arm(button,()=>{
      const v=current();
      return valid(v) && v.editor.value===args.text && button===one('button.im-sender__send-btn',v.root) && text(button)==='发送';
    });
  }
  return null;
}