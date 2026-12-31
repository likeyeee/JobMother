//! Exact DOM evaluation scripts ported verbatim from legacy Python adapters.
//! Split out here so adapter logic files stay concise and readable.

// ─────────────────────────── BOSS 直聘 ───────────────────────────

pub const BOSS_DISMISS_POPUP_JS: &str = r#"e => {
  const selector='[role="dialog"], [aria-modal="true"], .dialog-wrap, .dialog-container, .boss-dialog, .modal';
  const dialog=e.closest(selector);
  const label=()=> (e.getAttribute('aria-label') || e.getAttribute('title') || e.innerText || '').trim();
  const safe=()=> !!dialog && dialog.isConnected && e.isConnected && dialog.contains(e)
    && /^(关闭|取消|稍后再说|以后再说|暂不|暂不开启|暂不订阅|暂不需要|close|cancel)$/i.test(label())
    && !dialog.querySelector('input, textarea, select, [contenteditable="true"], .chat-record, .message-item');
  if(!safe()) return false;
  e[Symbol.for('deliverdesk.actionGuard')]=safe;
  e.addEventListener('click',event=>{
    if(!safe()) {event.preventDefault();event.stopImmediatePropagation();}
  },{capture:true,once:true});
  return true;
}"#;

pub const BOSS_CARD_SCRIPT_JS: &str = r#"roots => {
  const results = new Map();
  const jobId = a => a.href.match(/\/job_detail\/([A-Za-z0-9_~\-]+)\.html/)[1];
  const visible = e => !!(e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden');
  const excluded = 'aside, .recommend-job-list, .recommend-list, .similar-job-list, [data-source="recommend"]';
  const visibleRoots = roots.filter(e => visible(e) && !e.closest(excluded));
  const candidates = visibleRoots.filter(e => !visibleRoots.some(other => e !== other && e.contains(other)));
  if (candidates.length !== 1) return {status: candidates.length ? 'ambiguous' : 'missing', rows: []};
  const root = candidates[0];
  const anchors = root.querySelectorAll('a[href*="/job_detail/"]');
  for (const anchor of anchors) {
    if (!visible(anchor) || anchor.closest(excluded) || !/\/job_detail\/[A-Za-z0-9_~\-]+\.html/.test(anchor.href)) continue;
    const id = jobId(anchor);
    if (results.has(id) || !anchor.innerText.trim() || /查看更多信息/.test(anchor.innerText)) continue;
    let card = anchor.parentElement;
    for (let depth = 0; card && depth < 7; depth++, card = card.parentElement) {
      if (card === root || !root.contains(card)) { card = null; break; }
      const links = [...card.querySelectorAll('a[href*="/job_detail/"]')].filter(a => /\/job_detail\/[A-Za-z0-9_~\-]+\.html/.test(a.href));
      if (new Set(links.map(jobId)).size > 1) { card = null; break; }
      if (card.querySelector('a[href*="/gongsi/"]')) break;
    }
    if (!card || card.tagName === 'BODY') continue;
    const txt = card.innerText;
    const company = card.querySelector('a[href*="/gongsi/"]');
    const tags = [...card.querySelectorAll('li, .tag-list span, .job-labels span, .job-tags span')].filter(visible).map(e => e.innerText.trim()).filter(Boolean);
    const benefits = [...card.querySelectorAll('.job-card-footer .info-desc, .job-benefits, .job-welfare')].filter(visible).map(e => e.innerText.trim()).filter(Boolean);
    const salaryNode = card.querySelector('[class*="salary"]');
    const salary = salaryNode?.innerText || (txt.match(/[\d\uE000-\uF8FF]+(?:\.[\d\uE000-\uF8FF]+)?\s*[-~至]\s*[\d\uE000-\uF8FF]+(?:\.[\d\uE000-\uF8FF]+)?\s*(?:[kK千万]|元\/天|元\/时)(?:[·\s][\d\uE000-\uF8FF]+薪)?|面议/) || [''])[0];
    const location = card.querySelector('.company-location, .job-area, .job-location, .area-district, [class*="job-area"]')?.innerText.trim() || '';
    results.set(id, {url: anchor.href, title: anchor.innerText.trim(), company: company?.innerText.trim() || '', company_url: company?.href || '',
      salary, location, experience: tags.find(t=>/经验不限|应届|在校|\d.*年/.test(t)) || '',
      education: tags.find(t=>/学历不限|本科|大专|硕士|博士|高中|初中|中专/.test(t)) || '',
      tags: [...new Set(tags)].join(' / '), benefits: [...new Set(benefits)].join(' / '), contacted: /已沟通|继续沟通/.test(txt)});
  }
  return {status: 'ok', rows: [...results.values()]};
}"#;

pub const BOSS_JOB_SUPPLEMENT_JS: &str = r#"nodes => {
  const excluded = 'aside, nav, footer, .recommend-job-list, .recommend-list, .similar-job-list, .job-list-box, .rec-job-list, .job-card-wrapper, .job-card, [data-source="recommend"], .company-intro, .company-profile';
  const visible = e => !!(e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden');
  const values = nodes.filter(e => visible(e) && !e.closest(excluded))
    .map(e => e.innerText.trim()).filter(Boolean);
  return [...new Set(values)].join(' / ');
}"#;

pub const CSS_PATH_JS: &str = r#"e => {
  const parts=[];
  while(e && e.nodeType===1 && e.tagName!=='HTML') {
    const tag=e.tagName.toLowerCase();
    if(e.id) {parts.unshift('#'+CSS.escape(e.id));break;}
    const siblings=[...e.parentElement.children].filter(n=>n.tagName===e.tagName);
    parts.unshift(tag+':nth-of-type('+(siblings.indexOf(e)+1)+')');e=e.parentElement;
  }
  return parts.join(' > ');
}"#;

pub const BOSS_CHAT_BINDING_JS: &str = r#"scope => {
  const options=__OPTIONS__, key=Symbol.for('deliverdesk.chatIdentity');
  const diagnosticKey=Symbol.for('deliverdesk.chatIdentityDiagnostic');
  const editor=document.querySelector(options.editor), control=document.querySelector(options.control);
  if(!editor || !control || !scope.contains(editor) || !scope.contains(control))
    throw Error('核对期间会话结构发生变化');
  const norm=e=>(e.innerText || '').replace(/\s+/g,' ').trim();
  const history='.chat-record, .chat-message, .im-list, .message-list, #messages';
  const dynamic=e=>e.contains(editor) || e.matches(history) || !!e.querySelector(history);
  let card=control;
  while(card && card!==scope && !norm(card).includes(options.title)) card=card.parentElement;
  if(!card || card===scope || dynamic(card)) throw Error('无法单独核对会话职位卡片');
  const companies=[...scope.querySelectorAll('*')].filter(e=>
    e.getClientRects().length && norm(e).includes(options.company) &&
    ![...e.children].some(child=>norm(child).includes(options.company)) &&
    !e.closest(history) && !editor.contains(e));
  if(!companies.length) throw Error('无法单独核对会话公司');
  let roots=[card,...companies].map(e=>{
    while(e.parentElement && e.parentElement!==scope && !dynamic(e.parentElement)) e=e.parentElement;
    return e;
  });
  roots=[...new Set(roots)].filter(e=>!roots.some(other=>other!==e && other.contains(e)));
  let predecessor=null;
  if(options.recheckFrom) {
    predecessor=editor[key];
    if(!predecessor || predecessor.token!==options.recheckFrom || !predecessor.recheckReady())
      throw Error('只读复核期间原会话发生变化');
  } else editor[key]?.dispose();
  let valid=true, checking=true;
  const address=location.href;
  const shown=e=>!!e.getClientRects().length && getComputedStyle(e).visibility!=='hidden';
  const query=(root,selector)=>{try{return [...root.querySelectorAll(selector)];}catch{return [];}};
  const leaves=(root,value)=>[root,...root.querySelectorAll('*')].filter(e=>
    shown(e) && norm(e).includes(value) && ![...e.children].some(c=>norm(c).includes(value)));
  const names=query(scope,options.nameSelector).filter(shown);
  const identities={name:names.length?names:[...scope.querySelectorAll('header strong')].filter(shown),
    company:companies,title:leaves(card,options.title)};
  const snapshots=Object.fromEntries(Object.entries(identities).map(([role,nodes])=>
    [role,nodes.map(node=>({node,text:norm(node)}))]));
  const selectedRows=()=>query(document,options.rowSelector)
    .filter(e=>shown(e) && e.classList.contains('selected'));
  const initialRows=selectedRows(), initialRow=initialRows.length===1?initialRows[0]:null;
  const initialRowToken=initialRow?.dataset.deliverdeskInboxId || '';
  const rowIdentity=row=>JSON.stringify([
    norm(row?.querySelector('.name-text') || document.createElement('span')),
    [...(row?.querySelectorAll('.title-box .name-box > span') || [])]
      .filter(e=>!e.matches('.name-text')).map(norm)]);
  const initialRowIdentity=rowIdentity(initialRow);
  const raw=e=>(e?.innerText || '').trim();
  const rowNames=initialRow?query(initialRow,'.name-text').filter(shown):[];
  const rowCompany=initialRow?query(initialRow,'.title-box .name-box > span')
    .find(e=>!e.matches('.name-text')):null;
  const headerCompanySelector='.user-info .base-info > span:not(.base-title)';
  const headerCompanies=()=>query(scope,headerCompanySelector).filter(shown);
  const initialHeaderCompanies=headerCompanies();
  const companyStructure=(node,headers)=>({
    hasRects:!!node.getClientRects().length,shown:shown(node),
    visibilityHidden:getComputedStyle(node).visibility==='hidden',
    rawExactJobCompany:raw(node)===options.company,
    uniqueHeaderCompany:headers.length===1 && headers[0]===node,
    inHeaderBaseInfo:!!node.closest('.user-info .base-info') &&
      scope.contains(node.closest('.user-info .base-info')),
    inCard:card.contains(node),inSelectedRow:!!initialRow?.contains(node)});
  const companyDiagnosticSnapshots=companies.slice(0,8).map(node=>({
    node,headerBaseInfo:node.closest('.user-info .base-info'),
    initial:companyStructure(node,initialHeaderCompanies)}));
  const rowObjectWitness=!!options.allowRecheck && !!options.allowUntokenedRow &&
    initialRows.length===1 && rowNames.length===1 && !!rowCompany &&
    snapshots.name.length===1 && snapshots.company.length===1 && snapshots.title.length===1 &&
    raw(rowNames[0])===raw(snapshots.name[0].node) &&
    raw(rowCompany)===raw(snapshots.company[0].node) && raw(rowCompany)===options.company &&
    raw(snapshots.title[0].node)===options.title;
  const historyRoots=query(scope,history).filter(e=>
    !query(scope,history).some(other=>other!==e && other.contains(e)));
  const rowIdentityNodes=initialRow?query(initialRow,'.name-text,.title-box .name-box > span'):[];
  const protectedNodes=[scope,editor,control,...roots,...Object.values(identities).flat(),
    ...rowIdentityNodes,...historyRoots,...(initialRow?[initialRow]:[])];
  let continuityIntact=!!options.allowRecheck, recheckStarted=false, recheckClicked=false, recheckBaseline=-1;
  let controlGuardDescriptor=null, recheckClickGuard=null;
  const editorText=()=>String(editor.getAttribute('contenteditable')==='true'
    ? editor.innerText || editor.textContent || '' : editor.value || '').trim();
  const inside=(node,root)=>!!node && (node===root || root.contains(node));
  const selectedClass=value=>(value || '').split(/\s+/).includes('selected');
  const recordContinuity=records=>{
    for(const record of records) {
      const target=record.target.nodeType===1?record.target:record.target.parentElement;
      if(record.type==='childList' && [...record.removedNodes].some(node=>
        protectedNodes.some(anchor=>inside(anchor,node)))) continuityIntact=false;
      if(inside(target,editor)) continuityIntact=false;
      if(rowIdentityNodes.some(node=>inside(target,node)) &&
        (record.type!=='attributes' || !['class','style'].includes(record.attributeName)))
        continuityIntact=false;
      if(historyRoots.some(root=>inside(target,root)) &&
        (record.type!=='attributes' || !['style'].includes(record.attributeName)))
        continuityIntact=false;
      if(record.type==='attributes' && target===initialRow &&
        !['class','style'].includes(record.attributeName)) continuityIntact=false;
      if(record.type==='attributes' && record.attributeName==='class' &&
        target?.matches(options.rowSelector)) {
        const wasSelected=selectedClass(record.oldValue), nowSelected=target.classList.contains('selected');
        if(target===initialRow ? !wasSelected || !nowSelected : wasSelected || nowSelected)
          continuityIntact=false;
      }
    }
  };
  const continuityObserver=options.allowRecheck?new MutationObserver(recordContinuity):null;
  continuityObserver?.observe(document.documentElement,{subtree:true,childList:true,
    characterData:true,attributes:true,attributeOldValue:true});
  const draftInput=event=>{if(inside(event.target,editor)) continuityIntact=false;};
  if(continuityObserver) {
    document.addEventListener('input',draftInput,true);
    document.addEventListener('change',draftInput,true);
  }
  const mutationTypes={childList:0,characterData:0,attributes:0};
  const mutationRoles={name:0,company:0,title:0,control:0,identity_ancestor:0,other:0};
  const outsideInputs={pointerdown:0,keydown:0};
  let relevantMutations=0, ignoredAttributes=0;
  const increment=(counts,key)=>{counts[key]=Math.min(counts[key]+1,1000000);};
  const mutationRole=record=>{
    const target=record.target.nodeType===1?record.target:record.target.parentElement;
    if(target && (target===control || control.contains(target))) return 'control';
    for(const [role,nodes] of Object.entries(identities))
      if(nodes.some(e=>target && (e===target || e.contains(target)))) return role;
    const affected=record.type==='childList'?[...record.addedNodes,...record.removedNodes]:[record.target];
    if([control,...Object.values(identities).flat()].some(identity=>
      affected.some(node=>node===identity || node.contains(identity)))) return 'identity_ancestor';
    return 'other';
  };
  const relevant=records=>records.some(r=>r.type!=='attributes' || !['class','style'].includes(r.attributeName));
  const recordMutations=records=>{
    if(relevant(records)) valid=false;
    for(const record of records) {
      increment(mutationTypes,record.type);
      if(record.type==='attributes' && ['class','style'].includes(record.attributeName)) {
        ignoredAttributes=Math.min(ignoredAttributes+1,1000000);continue;
      }
      relevantMutations=Math.min(relevantMutations+1,1000000);
      increment(mutationRoles,mutationRole(record));
    }
  };
  const observer=new MutationObserver(recordMutations);
  roots.forEach(e=>observer.observe(e,{subtree:true,childList:true,characterData:true,attributes:true}));
  const input=event=>{
    const target=event.target instanceof Element ? event.target : event.target?.parentElement;
    const send=target?.closest('button,a,[role="button"],.send-message');
    if(editor.contains(target) || (checking && control.contains(target)) ||
       (send && scope.contains(send) && norm(send)==='发送')) return;
    valid=false;
    increment(outsideInputs,event.type);
  };
  document.addEventListener('pointerdown',input,true);
  document.addEventListener('keydown',input,true);
  const continuity=()=>{
    recordMutations(observer.takeRecords());
    if(continuityObserver) recordContinuity(continuityObserver.takeRecords());
    const rows=selectedRows();
    const currentNames=query(scope,options.nameSelector).filter(shown);
    const namesNow=currentNames.length?currentNames:query(scope,'header strong').filter(shown);
    const editorsNow=query(scope,options.editorSelector).filter(shown);
    return !!continuityObserver && continuityIntact && location.href===address &&
      protectedNodes.every(node=>node.isConnected && shown(node)) &&
      scope.contains(editor) && scope.contains(control) &&
      document.querySelector(options.editor)===editor && document.querySelector(options.control)===control &&
      editorsNow.length===1 && editorsNow[0]===editor &&
      roots.every(root=>scope.contains(root)) && editorText()==='' &&
      snapshots.name.length===1 && snapshots.company.length===1 && snapshots.title.length===1 &&
      namesNow.length===1 && namesNow[0]===snapshots.name[0].node &&
      Object.values(snapshots).flat().every(s=>scope.contains(s.node) && norm(s.node)===s.text) &&
      initialRows.length===1 && (options.allowUntokenedRow?rowObjectWitness:!!initialRowToken) &&
      rows.length===1 && rows[0]===initialRow &&
      (initialRow.dataset.deliverdeskInboxId || '')===initialRowToken && rowIdentity(initialRow)===initialRowIdentity &&
      historyRoots.length>0 && outsideInputs.pointerdown===0 && outsideInputs.keydown===0 &&
      mutationRoles.name===0 && mutationRoles.company===0 && mutationRoles.title===0 &&
      mutationRoles.control===0 && mutationRoles.identity_ancestor===0;
  };
  const clickRecheck=event=>{
    const target=event.target instanceof Element?event.target:event.target?.parentElement;
    let view=target;
    while(view && view!==document.body && !/^查看职位\s*[\uE000-\uF8FF]*$/.test(norm(view)))
      view=view.parentElement;
    if(!inside(target,control) && (!view || view===document.body)) return;
    if(!inside(target,control) || !event.isTrusted || !recheckClickGuard?.()) {
      continuityIntact=false;event.preventDefault();event.stopImmediatePropagation();return;
    }
    recheckClicked=true;
  };
  const binding={
    token:options.token,
    check() {
      recordMutations(observer.takeRecords());
      const rowOkay = !initialRow || (initialRow.isConnected && selectedRows().length === 1 &&
        selectedRows()[0] === initialRow && rowIdentity(initialRow) === initialRowIdentity);
      const same = Object.values(snapshots).flat().every(s => s.node.isConnected &&
        scope.contains(s.node) && shown(s.node) && norm(s.node)===s.text);
      return valid && rowOkay && same && location.href===address && scope.isConnected && editor.isConnected &&
        control.isConnected && scope.contains(editor) && scope.contains(control) &&
        roots.every(e=>e.isConnected && scope.contains(e)) &&
        (!predecessor || predecessor.recheckReady());
    },
    confirm() {
      checking=false;
      const okay=this.check();
      if(predecessor) {
        if(!okay) valid=false;
        predecessor.dispose();predecessor=null;
      }
      return okay;
    },
    prepareRecheck() {
      if(recheckStarted || valid || !continuity() || relevantMutations===0 ||
        mutationRoles.other!==relevantMutations) return false;
      recheckStarted=true;recheckBaseline=relevantMutations;checking=true;
      const actionKey=Symbol.for('deliverdesk.actionGuard');
      controlGuardDescriptor=Object.getOwnPropertyDescriptor(control,actionKey);
      const priorGuard=control[actionKey];
      recheckClickGuard=()=>!recheckClicked && continuity() && relevantMutations===recheckBaseline &&
        (!priorGuard || priorGuard());
      try {
        Object.defineProperty(control,actionKey,{value:recheckClickGuard,configurable:true,writable:true});
        document.addEventListener('click',clickRecheck,true);
      } catch {continuityIntact=false;return false;}
      return true;
    },
    recheckReady() {
      return recheckStarted && recheckClicked && continuity() && relevantMutations===recheckBaseline;
    },
    diagnostics() {
      recordMutations(observer.takeRecords());
      if(continuityObserver) recordContinuity(continuityObserver.takeRecords());
      const rows=selectedRows();
      const currentHeaderCompanies=headerCompanies();
      const companyNodes=companyDiagnosticSnapshots.map(snapshot=>({
        initial:{...snapshot.initial},
        current:{...companyStructure(snapshot.node,currentHeaderCompanies),
          connected:snapshot.node.isConnected,
          sameHeaderBaseInfo:!!snapshot.headerBaseInfo &&
            snapshot.node.closest('.user-info .base-info')===snapshot.headerBaseInfo}}));
      const state={bindingPresent:true,guardValid:this.check(),sameUrl:location.href===address,
        scopeConnected:scope.isConnected,editorConnected:editor.isConnected,
        controlConnected:control.isConnected,editorContained:scope.contains(editor),
        controlContained:scope.contains(control),
        editorSameAtPath:document.querySelector(options.editor)===editor,
        controlSameAtPath:document.querySelector(options.control)===control,
        rootsConnected:roots.every(e=>e.isConnected && scope.contains(e)),
        selectedRowSameNow:!!initialRow && rows.length===1 && rows[0]===initialRow,
        selectedRowConnected:!!initialRow?.isConnected,
        selectedRowTokenPresent:!!initialRowToken,
        selectedRowTokenSame:!!initialRowToken && initialRow?.dataset.deliverdeskInboxId===initialRowToken,
        selectedRowIdentitySame:!!initialRow && rowIdentity(initialRow)===initialRowIdentity,
        editorEmpty:editorText()==='',continuityIntact,recheckStarted,recheckClicked,
        witnessInstalled:!!continuityObserver,selectedRowObjectWitness:rowObjectWitness,
        nameSame:snapshots.name.length>0 && snapshots.name.every(s=>s.node.isConnected && norm(s.node)===s.text),
        companySame:snapshots.company.every(s=>s.node.isConnected && norm(s.node)===s.text),
        titleSame:snapshots.title.length>0 && snapshots.title.every(s=>s.node.isConnected && norm(s.node)===s.text)};
      const reason=outsideInputs.pointerdown || outsideInputs.keydown?'outside_input':
        !state.sameUrl?'url_changed':!state.scopeConnected?'scope_disconnected':
        !state.editorConnected?'editor_disconnected':!state.controlConnected?'control_disconnected':
        !state.editorContained || !state.controlContained?'containment_changed':
        !state.rootsConnected?'identity_root_disconnected':mutationRoles.control?'control_mutation':
        mutationRoles.name || mutationRoles.company || mutationRoles.title || mutationRoles.identity_ancestor?
          'identity_mutation':relevantMutations?'other_mutation':valid?'none':'invalid';
      return {...state,reason,companyNodes,mutationTypes:{...mutationTypes},mutationRoles:{...mutationRoles},
        outsideInputs:{...outsideInputs},counts:{rootCount:roots.length,nameNodeCount:snapshots.name.length,
          companyNodeCount:snapshots.company.length,titleNodeCount:snapshots.title.length,
          companyNodesCaptured:companyDiagnosticSnapshots.length,
          companyNodesOmitted:Math.max(0,companies.length-companyDiagnosticSnapshots.length),
          headerCompanyNodesBefore:initialHeaderCompanies.length,
          headerCompanyNodesNow:currentHeaderCompanies.length,
          selectedRowsBefore:initialRows.length,selectedRowsNow:rows.length,
          relevantMutations,ignoredAttributes}};
    },
    dispose() {
      observer.disconnect();document.removeEventListener('pointerdown',input,true);
      document.removeEventListener('keydown',input,true);
      continuityObserver?.disconnect();
      document.removeEventListener('input',draftInput,true);document.removeEventListener('change',draftInput,true);
      document.removeEventListener('click',clickRecheck,true);
      const actionKey=Symbol.for('deliverdesk.actionGuard');
      if(recheckClickGuard && control[actionKey]===recheckClickGuard) {
        if(controlGuardDescriptor) Object.defineProperty(control,actionKey,controlGuardDescriptor);
        else delete control[actionKey];
      }
      predecessor?.dispose();predecessor=null;
    }
  };
  Object.defineProperty(editor,key,{value:binding,configurable:true});
  document[diagnosticKey]=binding;
  return binding.check();
}"#;

pub const APPROVED_BOSS_PUBLIC_JS: &str = r#"
const visible = e => !!e && !!e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden';
const unrelated = 'nav,footer,.recommend-job-list,.recommend-list,.similar-job-list,.job-list-box,.rec-job-list,.job-card-wrapper,.job-card,[data-source="recommend"]';
const usable = e => visible(e) && !e.closest(unrelated);
const text = e => (e?.innerText || '').trim();
const readApproved = () => {
  const titles = [...document.querySelectorAll('h1')].filter(usable).map(text).filter(Boolean);
  const companyInfos = [...document.querySelectorAll('.sider-company .company-info')].filter(usable);
  const brandLinks = companyInfos.length === 1
    ? [...companyInfos[0].querySelectorAll('a')].filter(a => usable(a) && text(a)) : [];
  const companies = brandLinks.length === 1 ? [text(brandLinks[0])] : [];
  const descriptions = [...document.querySelectorAll(descriptionSelector)].filter(e => usable(e) && text(e));
  const isDescHeading = e => {
    if (!usable(e)) return false;
    const own = [...e.childNodes].filter(n => n.nodeType === 3).map(n => n.textContent || '').join('').trim();
    if (own === '职位描述') return true;
    const raw = text(e);
    return raw === '职位描述' || /^职位描述(?:\s|$)/.test(raw);
  };
  const headings = [...document.querySelectorAll('h2,h3,h4')].filter(isDescHeading);
  return {url: location.href, titles: [...new Set(titles)], companies,
    description: descriptions.length ? text(descriptions[0]) : headings.length === 1 ? text(headings[0].parentElement) : ''};
};
"#;

pub const BOSS_INBOX_ROWS_JS: &str = r#"rows => {
  const text = e => (e?.innerText || '').replace(/\s+/g, ' ').trim();
  const visible = e => {
    const r=e.getBoundingClientRect(), box=e.closest('.user-list-content')?.getBoundingClientRect();
    return !!e.getClientRects().length && getComputedStyle(e).display !== 'none'
      && (!box || (r.bottom > box.top + 2 && r.top < box.bottom - 2));
  };
  return rows.filter(visible).map(row => {
    if (!row.dataset.deliverdeskInboxId) row.dataset.deliverdeskInboxId = crypto.randomUUID();
    const spans = [...row.querySelectorAll('.title-box .name-box > span')];
    const name = text(row.querySelector('.name-text'));
    const company = text(spans.find(e => !e.matches('.name-text')));
    const preview = text(row.querySelector('.last-msg-text'));
    const hasDraft = !!row.querySelector('.last-msg .draft');
    return {token: row.dataset.deliverdeskInboxId, name, company, preview, hasDraft,
      unread: !!text(row.querySelector('.notice-badge')),
      signature: JSON.stringify([name, company, preview, hasDraft])};
  }).filter(row => row.name && row.company);
}"#;

pub const BOSS_FILTER_STATE_JS: &str = r#"(anchor, args, path) => {
  const norm = s => (s || '').replace(/\s+/g, ' ').trim();
  const visible = e => !!(e?.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  const current = anchor.closest('.current-select, [role="combobox"]') || anchor;
  let root = anchor.closest(args.rootSelector);
  if (!root) {
    const labels = ['薪资待遇','工作经验','学历要求','公司规模','公司行业','工作区域','职位类型','求职类型','融资阶段','公司性质'];
    for (let p=anchor.parentElement, depth=0; p && depth<4; p=p.parentElement, depth++) {
      if (p === document.body || p === document.documentElement || p.querySelector('a[href*="/job_detail/"]')) break;
      if ([...p.querySelectorAll('*')].some(e=>!e.children.length && labels.includes(norm(e.innerText)) && norm(e.innerText)!==args.label)) break;
      if (p.querySelector('.filter-select-dropdown, [role="listbox"], [role="menu"]')
          || (args.prefix && p.querySelector('[ka^="'+args.prefix+'"]'))) { root=p; break; }
    }
    root ||= anchor.closest('.current-select')?.parentElement || anchor.parentElement;
  }
  if (!root || root === document.body || root === document.documentElement
      || root.querySelector('a[href*="/job_detail/"], textarea, [contenteditable="true"]')
      || root.querySelectorAll('.current-select').length > 1) return null;
  let menus = [...root.querySelectorAll('.filter-select-dropdown, [role="listbox"], [role="menu"]')];
  for (const e of [anchor, current, root]) {
    for (const id of (e.getAttribute('aria-controls') || '').split(/\s+/).filter(Boolean)) {
      const menu = document.getElementById(id);
      if (menu && menu !== root && !menu.contains(root) && !menus.includes(menu)) menus.push(menu);
    }
  }
  menus = menus.filter(e => !menus.some(other => other !== e && other.contains(e)));
  const scopes = menus.length ? menus : [root];
  const options = [];
  const seen = new Set();
  for (const scope of scopes) {
    for (const e of scope.querySelectorAll('*')) {
      if (['SCRIPT','STYLE','NOSCRIPT'].includes(e.tagName) || current.contains(e) || seen.has(e)) continue;
      const text = norm(e.innerText || e.textContent);
      if (!text || text.length > 80 || [...e.children].some(c => norm(c.innerText || c.textContent) === text)) continue;
      const owner = e.closest('[ka], [role="option"], li') || e;
      const ka = owner.getAttribute('ka') || '';
      if (ka.startsWith('sel-') && args.prefix && !ka.startsWith(args.prefix)) continue;
      seen.add(e);
      options.push({path:path(e), text, visible:visible(e), ka:ka.startsWith(args.prefix) ? ka : '',
        selected:owner.getAttribute('aria-selected') === 'true' || /(?:^|\s)(?:selected|is-selected)(?:\s|$)/.test(owner.className || '')});
    }
  }
  const selectedTexts = menus.length ? [...root.querySelectorAll('*')].filter(e =>
    visible(e) && !menus.some(menu => menu.contains(e)) && !e.children.length
  ).map(e => norm(e.innerText)).filter(s => s && s.length <= 80).slice(0, 20) : [];
  return {anchor:path(anchor), root:path(root), scopes:scopes.map(path), rootClass:String(root.className).slice(0,240),
    currentText:norm(current.innerText).slice(0,80), selectedTexts,
    expanded:current.getAttribute('aria-expanded') === 'true' || options.some(o => o.visible),
    options:options.slice(0,100), truncated:options.length > 100};
}"#;

// ─────────────────────────── 智联招聘 ───────────────────────────

pub const ZHAOPIN_GREETING_ROWS_JS: &str = r#"nodes=>nodes.filter(e=>e.getClientRects().length).map(e=>({
  id:e.id,text:e.querySelector('.greeting-list__content')?.innerText.trim()||'',
  selected:!!e.querySelector('.greeting-list__radio-icon[src*="/radio-active-icon."]'),
  editable:!!e.querySelector('.greeting-list__action-icon[src*="/edit-icon."]')
}))"#;

pub const ZHAOPIN_PANE_STATE_JS: &str = r#"e => {
  const visible=n=>!!(n.getClientRects().length && getComputedStyle(n).visibility!=='hidden');
  const first=s=>[...e.querySelectorAll(s)].find(visible);
  const text=s=>(first(s)?.innerText||'').trim();
  const active=[...document.querySelectorAll('.job-list-panel .job-card--active')].filter(visible);
  return {title:text('.job-detail-summary__title-text'),
    company:text('.job-detail-summary__company-name'),
    urls:[...e.querySelectorAll('.job-company-info__view-all, .job-detail-view-more')]
      .filter(visible).map(n=>n.getAttribute('href')?.trim()?n.href||'':''),
    loading:!!first('.job-detail-modules__scroll--loading'),
    description:text('.job-detail-description'),
    token:active.length===1?active[0].getAttribute('data-deliverdesk-zhaopin-card')||'':''};
}"#;

pub const ZHAOPIN_DETAIL_STATE_JS: &str = r#"e => {
  const text=s=>{const n=e.querySelector(s);return n?.getClientRects().length?(n.innerText||'').trim():'';};
  const benefits=[...e.querySelectorAll('.seo-card')].find(n=>n.getClientRects().length &&
    n.querySelector('.seo-card__title')?.innerText.trim()==='薪资福利');
  return {url:location.href,title:text('.summary-planes__title'),company:text('.company-info__name'),
    salary:text('.summary-planes__salary'),description:text('.describtion-card'),
    tags:text('.describtion-card__skills'),benefits:benefits?.innerText.trim()||'',
    summary:text('.summary-planes__left'),
    action:text('.summary-planes__action button'),
    receipt:text('.deliver-greeting-modal__title'),greeting:text('.deliver-greeting-modal__content-text')};
}"#;

// ─────────────────────────── 猎聘 ───────────────────────────

pub const LIEPIN_DOM_JS: &str = r#"
const shown=e=>!!e&&!!e.getClientRects().length&&getComputedStyle(e).visibility!=='hidden';
const text=e=>(e?.innerText||'').trim();
const contactId=e=>{try{return String(JSON.parse(decodeURIComponent(e?.getAttribute('data-tlg-ext')||'{}')).to_imid||'');}catch{return '';}};
const contactRows=()=>[...document.querySelectorAll('#im-basic-contact .im-ui-contact-list-item')].filter(shown);
const view=(requireContact=true)=>{
 const roots=[...document.querySelectorAll('.im-ui-chat-container')].filter(shown);
 if(roots.length!==1)return null;
 const root=roots[0],header=root.firstElementChild;
 if(!header)return null;
 const icons=[...header.querySelectorAll('.anticon-work')].filter(shown);
 const editors=[...root.querySelectorAll('.im-ui-chat-input textarea.im-ui-textarea')].filter(shown);
 const active=contactRows().filter(e=>e.classList.contains('active'));
 if(icons.length!==1||editors.length!==1||active.length>1||(requireContact&&active.length!==1))return null;
 const button=icons[0].parentElement,bar=button.parentElement?.parentElement;
 const user=bar?.previousElementSibling;
 const name=text(user?.firstElementChild?.querySelector(':scope > span'));
 const title=text(bar?.firstElementChild?.querySelector('span[title]'));
 const company=text(button.previousElementSibling?.querySelector('span[title]'));
 if(!name||!title||!company||(active.length&&text(active[0].querySelector('.im-ui-contact-title-name'))!==name))return null;
 const id=contactId(active[0]); if((active.length&&!id)||id.length>200)return null;
 return {root,header,button,editor:editors[0],row:active[0],id,name,title,company};
};
const messages=root=>[...root.querySelectorAll('.im-ui-message-item')].filter(shown).flatMap(row=>{
 const body=row.querySelector('.im-ui-message-item-send,.im-ui-message-item-receive');
 if(!body)return [];
 const content=body.querySelector('.im-ui-message-item-normal-message-wrapper > div:first-child');
 const nodes=content?[...content.querySelectorAll('.im-ui-txt-content')].filter(shown):[];
 const value=nodes.length===1?text(nodes[0]):'';
 const supported=nodes.length===1&&!!value&&value.length<=4000&&!content.querySelector('img,video,audio,a,button,.im-ui-message-card-wrapper')&&!text(row.querySelector('.im-ui-message-item-quote-wrap'));
 return [{role:body.matches('.im-ui-message-item-send')?'assistant':'user',
   content:supported?value:'[非文字或过长消息，需到浏览器查看]',supported,
   id:(row.getAttribute('data-message-id')||row.getAttribute('data-mid')||'').slice(0,200)}];
}).slice(-100);
const blocked=root=>[...root.querySelectorAll('.im-ui-system-tip')].some(e=>shown(e)&&/已拒绝沟通|无法继续沟通|对方已将你|账号已注销|该用户已注销/.test(text(e)));
const snapshot=root=>JSON.stringify(messages(root).slice(-50));
const same=(a,b)=>!!a&&a.id===b.id&&a.name===b.name&&a.title===b.title&&a.company===b.company;
const deliveredText=row=>{
 const content=row.querySelector('.im-ui-message-item-normal-message-wrapper > div:first-child');
 const nodes=content?[...content.querySelectorAll('.im-ui-txt-content')].filter(shown):[];
 if(!shown(row)||nodes.length!==1||content.querySelector('img,video,audio,a,button')||text(row.querySelector('.im-ui-message-item-quote-wrap')))return '';
 const receipt=[...row.querySelectorAll('.im-ui-message-read-status')].some(n=>shown(n)&&/^(已读|未读|已送达)$/.test(text(n)));
 const pending=[...row.querySelectorAll('[class*="loadingicon"],[class*="failed-icon"]')].some(shown);
 return receipt&&!pending?text(nodes[0]):'';
};
"#;

pub const LIEPIN_CITY_DIAGNOSTIC_JS: &str = r#"(body,args)=>{
  const key=Symbol.for('kura.liepin.cityDiagnostic');
  const saved=body[key]||=(new Map());
  const shown=n=>!!(n?.getClientRects().length&&getComputedStyle(n).visibility==='visible');
  const norm=s=>String(s||'').replace(/\s+/g,' ').trim();
  const path=node=>{const result=[];for(let n=node;n&&n!==body;n=n.parentElement){
    let index=0;for(let p=n.previousElementSibling;p;p=p.previousElementSibling)index++;
    result.push([n.tagName,index]);}return JSON.stringify(result);};
  const current=[...body.querySelectorAll('#filter-option-other-city')].filter(shown);
  if(args.mode==='capture'){
    const original=current.length===1?current[0]:null;
    saved.set(args.token,{original,path:original?path(original):null});return null;
  }
  if(args.mode==='release'){saved.delete(args.token);if(!saved.size)delete body[key];return null;}
  const before=saved.get(args.token),original=before?.original;
  const panels=[...body.querySelectorAll('.ant-modal,.ant-popover,[role="dialog"],[data-kura-liepin-city-dialog]')].filter(shown);
  const independent=panels.filter(n=>!panels.some(other=>other!==n&&other.contains(n)));
  const inside=selector=>[...new Set(panels.flatMap(p=>[...p.querySelectorAll(selector)]))].filter(shown);
  const leaves=value=>inside('*').filter(n=>norm(n.innerText)===norm(value)
    &&![...n.children].some(c=>shown(c)&&norm(c.innerText)===norm(value)));
  const candidates=leaves(args.city);
  const historical=node=>{
    for(let p=node.parentElement;p&&!panels.includes(p)&&p!==body;p=p.parentElement){
      if(/history/i.test(String(p.className||'')))return true;
      if([...p.children].some(child=>['历史浏览城市','历史城市'].includes(norm(child.innerText))))return true;
    }
    return false;
  };
  const province=node=>{const parts=norm(node.parentElement?.innerText).replace(/\s+/g,'').split('·');
    return parts.length===2&&!!parts[0]&&parts[1]===norm(args.city).replace(/\s+/g,'');};
  const inputs=inside('input[placeholder*="城市"],input[placeholder*="搜索"]');
  const selected=[...body.querySelectorAll('[data-key="dq"].selected,#filter-option-other-city')].filter(shown);
  const matching=selected.filter(n=>norm(n.innerText)===norm(args.city));
  return {
    available:true,popupVisibleCount:panels.length,popupIndependentCount:independent.length,
    searchFieldCount:inputs.length,searchEmpty:inputs.length===1&&!inputs[0].value.trim(),
    searchMatchesTarget:inputs.length===1&&norm(inputs[0].value)===norm(args.city),
    candidateCount:candidates.length,historyCandidateCount:candidates.filter(historical).length,
    provinceCandidateCount:candidates.filter(province).length,wholeCityCount:leaves('全'+args.city).length,
    confirmButtonCount:inside('button,[role="button"]').filter(n=>norm(n.innerText)==='确定').length,
    currentCityCount:selected.length,matchingCurrentCityCount:matching.length,currentCityMatchesTarget:!!matching.length,
    currentControlCount:current.length,originalCaptured:!!original,originalConnected:!!original?.isConnected,
    originalSamePath:!!original?.isConnected&&path(original)===before.path,
    originalIsCurrentControl:current.length===1&&current[0]===original
  };
}"#;

pub const LIEPIN_CITY_SEARCH_JS: &str = r#"(scope,args)=>{
  const body=document.body,key=Symbol.for('kura.liepin.citySearch');
  const states=body[key]||=(new Map()),shown=n=>!!(n?.getClientRects().length&&getComputedStyle(n).visibility==='visible');
  const norm=s=>String(s||'').replace(/\s+/g,'').trim();
  const popupSelector='.ant-modal,.ant-popover,[role="dialog"],[data-kura-liepin-city-dialog]';
  const inputSelector='input[placeholder*="城市"],input[placeholder*="搜索"]';
  const visible=(root,selector)=>[...root.querySelectorAll(selector)].filter(shown);
  const history=n=>!!n.closest('.antd-lp-city-history,.ant-lp-city-history,[class*="city-history"]');
  const controls=()=>visible(body,'#filter-option-other-city');
  const applied=()=>visible(body,'[data-key="dq"].selected,#filter-option-other-city').some(n=>norm(n.innerText)===norm(args.city));
  let state=states.get(args.token);
  const validControl=()=>!!state?.control.isConnected&&shown(state.control)&&controls().length===1&&controls()[0]===state.control;
  const validPopup=()=>validControl()&&!!state.popup?.isConnected&&shown(state.popup)
    &&visible(body,popupSelector).length===1&&visible(body,popupSelector)[0]===state.popup;
  const validInput=()=>validPopup()&&!!state.field?.isConnected&&shown(state.field)&&!!state.box?.isConnected
    &&state.field.closest('.filter-box.clearfix')===state.box&&state.popup.contains(state.box)
    &&visible(state.popup,inputSelector).length===1&&visible(state.popup,inputSelector)[0]===state.field;
  function arm(node,part,check,events=['click']){
    const guardKey=Symbol.for('deliverdesk.actionGuard'),previous=node[guardKey];
    const guard=()=>check()&&(typeof previous!=='function'||previous());
    const listener=event=>{if(!guard()){event.preventDefault();event.stopImmediatePropagation();}};
    node[guardKey]=guard;node.setAttribute('data-kura-liepin-city-action',args.token+'-'+part);
    node[Symbol.for('deliverdesk.clickTarget')]=args.token+'-'+part;
    for(const event of events)node.addEventListener(event,listener,{capture:true});
    state.guards.push({node,guard,previous,listener,events});
  }
  function rows(){
    const containers=[...state.box.children].filter(n=>n.tagName==='DIV'&&!n.contains(state.field));
    if(containers.length!==1)return {error:'城市搜索结果区域缺失或不唯一'};
    const root=containers[0],lists=visible(root,':scope > .suggest-list');
    if(!lists.length)return {pending:true};
    if(lists.length!==1)return {error:'城市搜索结果列表不唯一'};
    const list=lists[0],matches=visible(list,':scope > ul > li').filter(row=>{
      if(history(row))return false;
      const paragraphs=[...row.children].filter(n=>n.tagName==='P'&&shown(n));
      if(paragraphs.length!==1||norm(row.innerText)!==norm(paragraphs[0].innerText))return false;
      const parts=norm(paragraphs[0].innerText).split('·');
      return parts.length===2&&!!parts[0]&&parts[1]===norm(args.city);
    });
    if(matches.length>1)return {error:'城市搜索结果存在多个完整同名城市'};
    return matches.length?{root,list,row:matches[0]}:{pending:true};
  }
  if(args.mode==='start'){
    state={control:scope,guards:[]};states.set(args.token,state);
    if(!validControl())return {error:'原城市入口已变化或不唯一'};
    arm(scope,'control',validControl);return {ready:true};
  }
  if(args.mode==='release'){
    if(state)for(const item of state.guards){
      for(const event of item.events)item.node.removeEventListener(event,item.listener,{capture:true});
      if(item.node[Symbol.for('deliverdesk.actionGuard')]===item.guard){
        if(item.previous)item.node[Symbol.for('deliverdesk.actionGuard')]=item.previous;
        else delete item.node[Symbol.for('deliverdesk.actionGuard')];
      }
      if(item.node.getAttribute('data-kura-liepin-city-action')?.startsWith(args.token+'-')){
        item.node.removeAttribute('data-kura-liepin-city-action');
        delete item.node[Symbol.for('deliverdesk.clickTarget')];
      }
    }
    states.delete(args.token);if(!states.size)delete body[key];return {ready:true};
  }
  if(!state)return {error:'城市选择绑定缺失'};
  if(args.mode==='bind'){
    state.popup=scope;
    if(!validPopup())return {error:'原城市选择窗口已变化或不唯一'};
    const inputs=visible(scope,inputSelector);
    if(inputs.length>1)return {error:'城市搜索框不唯一'};
    if(!inputs.length)return {search:false};
    state.field=inputs[0];state.box=state.field.closest('.filter-box.clearfix');
    if(!state.box||!validInput())return {error:'城市搜索框缺少明确的结果归属'};
    arm(state.field,'input',validInput,['beforeinput','input','change']);
    return {search:true,prefilled:norm(state.field.value)===norm(args.city)};
  }
  if(args.mode==='ready'){
    if(!validInput()||norm(state.field.value)!==norm(args.city))return {error:'原城市搜索框或目标搜索词已变化'};
    const result=rows();if(result.error||result.pending)return result;
    state.result=result;
    arm(result.row,'row',()=>{
      if(!validInput()||norm(state.field.value)!==norm(args.city))return false;
      const current=rows();
      return current.root===result.root&&current.list===result.list&&current.row===result.row;
    });return {ready:true};
  }
  if(args.mode==='legacy'){
    if(!validPopup()||!shown(scope)||!state.popup.contains(scope)||history(scope))return {error:'原城市候选已变化或属于历史区域'};
    const parent=scope.parentElement,parts=norm(parent?.innerText).split('·');
    arm(scope,'row',()=>validPopup()&&scope.isConnected&&shown(scope)&&state.popup.contains(scope)&&!history(scope)
      &&norm(scope.innerText)===norm(args.city)&&parent===scope.parentElement&&norm(parent?.innerText).split('·').join('·')===parts.join('·'));
    return {ready:true};
  }
  if(applied())return {applied:true};
  if(!validPopup()){
    if((!state.popup?.isConnected||!shown(state.popup))&&!visible(body,popupSelector).length)return {pending:true};
    return {error:'原城市选择窗口或入口已变化，未继续选择地区'};
  }
  const options=()=>visible(state.popup,args.mode==='confirm'?'button,[role="button"]':'*')
    .filter(n=>norm(n.innerText)===norm(args.mode==='confirm'?'确定':'全'+args.city)
      &&![...n.children].some(child=>shown(child)&&norm(child.innerText)===norm(n.innerText))&&!history(n));
  const found=options();
  if(found.length>1)return {error:'城市确认或全市选项不唯一'};
  if(!found.length)return {pending:true};
  const option=found[0];
  arm(option,args.mode,()=>validPopup()&&options().length===1&&options()[0]===option);
  return {ready:true};
}"#;

pub const LIEPIN_FILTER_CONTROL_JS: &str = r#"(body, args) => {
  const norm=s=>String(s||'').replace(/\s+/g,'').trim();
  const shown=n=>!!(n?.getClientRects().length&&getComputedStyle(n).visibility==='visible');
  const rowSelector='.options-row,[class*="filter-item"]';
  const labels='.row-title,[class*="label"],.ant-select-selection-placeholder';
  const ownerOf=n=>n.closest('.ant-select')||n.parentElement?.closest(rowSelector);
  const safe=n=>shown(n)&&!n.closest('div[class*="jobCardPcContainer"],div[class*="job-card-pc-container"],.im-ui-chat-container,.ant-select-dropdown')
    &&!n.querySelector('a[href*="/job/"],a[href*="/a/"],textarea,[contenteditable="true"]');
  function owners(label){
    const found=[];
    for(const text of body.querySelectorAll(labels)){
      if(shown(text)&&norm(text.innerText)===norm(label)){
        const owner=ownerOf(text);if(owner&&safe(owner))found.push(owner);
      }
    }
    for(const owner of body.querySelectorAll('[data-kura-liepin-filter-row]')){
      if(owner.getAttribute('data-kura-liepin-filter-row')!==label||!safe(owner))continue;
      const live=[...owner.querySelectorAll(labels)].filter(n=>shown(n)&&ownerOf(n)===owner&&norm(n.innerText));
      if(!live.length||live.every(n=>norm(n.innerText)===norm(label)))found.push(owner);
    }
    const unique=[...new Set(found)];
    return unique.filter(n=>!unique.some(other=>other!==n&&n.contains(other)));
  }
  function ids(owner){
    const controls=[owner,...owner.querySelectorAll('[role="combobox"],.ant-select-selector')]
      .filter(n=>n===owner||n.closest('.ant-select')===owner);
    return [...new Set(controls.flatMap(n=>['aria-controls','aria-owns'].flatMap(a=>(n.getAttribute(a)||'').split(/\s+/).filter(Boolean))))].sort();
  }
  const same=(a,b)=>JSON.stringify(a)===JSON.stringify(b);
  const key=Symbol.for('kura.liepin.filterBindings');
  const bindings=body[key]||=(new Map());
  function valid(binding){
    if(!binding?.owner.isConnected||!safe(binding.owner))return false;
    const found=owners(binding.label);
    const marked=[...body.querySelectorAll('[data-kura-liepin-filter-token]')]
      .filter(n=>n.getAttribute('data-kura-liepin-filter-token')===binding.token);
    return found.length===1&&found[0]===binding.owner&&marked.length===1&&marked[0]===binding.owner
      &&(!binding.ids.length||same(ids(binding.owner),binding.ids));
  }
  function selected(owner,value){
    const nodes=owner.matches('.ant-select')
      ?owner.querySelectorAll('.ant-select-selection-item')
      :owner.querySelectorAll('.selected,.active,.checked,[aria-selected="true"],#filter-option-other-city');
    const matches=[...nodes].filter(n=>shown(n)&&ownerOf(n)===owner&&norm(n.innerText)===norm(value));
    return matches.length===1;
  }
  function arm(node,token,check){
    node.setAttribute('data-kura-liepin-filter-action',token);
    node[Symbol.for('deliverdesk.clickTarget')]=token;
    node[Symbol.for('deliverdesk.actionGuard')]=check;
    const listenerKey=Symbol.for('kura.liepin.filterClickListener');
    if(!node[listenerKey]){
      node[listenerKey]=event=>{
        const guard=node[Symbol.for('deliverdesk.actionGuard')];
        if(typeof guard==='function'&&!guard()){event.preventDefault();event.stopImmediatePropagation();}
      };
      node.addEventListener('click',node[listenerKey],{capture:true});
    }
  }
  function popup(binding){
    const current=ids(binding.owner);
    if(!current.length)return {pending:true};
    if(binding.ids.length&&!same(current,binding.ids))return {error:'下拉菜单关联已变化'};
    const popups=[];
    for(const id of current){
      const nodes=body.querySelectorAll('#'+CSS.escape(id));
      if(nodes.length>1)return {error:'下拉菜单关联编号不唯一'};
      if(!nodes.length)return {pending:true};
      const parent=nodes[0].closest('.ant-select-dropdown');
      if(!parent)return {error:'下拉菜单关联缺少明确弹层'};
      popups.push(parent);
    }
    const unique=[...new Set(popups)];
    if(unique.length!==1)return {error:'下拉菜单关联多个弹层'};
    if([...body.querySelectorAll('.ant-select')].some(other=>other!==binding.owner&&shown(other)&&ids(other).some(id=>current.includes(id))))
      return {error:'下拉菜单同时关联其他控件'};
    if(!shown(unique[0]))return {pending:true};
    if(binding.popup&&binding.popup!==unique[0])return {error:'下拉菜单弹层已变化'};
    binding.ids=current;binding.popup=unique[0];
    return {node:unique[0]};
  }
  if(args.mode==='locate'){
    const found=owners(args.label);
    if(found.length>1)return {error:'存在多个独立同名筛选控件'};
    if(!found.length)return {found:false};
    const owner=found[0],binding={owner,label:args.label,token:args.token,ids:ids(owner),popup:null};
    owner.setAttribute('data-kura-liepin-filter-row',args.label);
    owner.setAttribute('data-kura-liepin-filter-token',args.token);
    bindings.set(args.token,binding);
    if(selected(owner,args.value))return {found:true,selected:true};
    if(owner.matches('.ant-select')){
      const controls=[...owner.querySelectorAll('.ant-select-selector')].filter(n=>shown(n)&&n.closest('.ant-select')===owner);
      if(controls.length!==1)return {error:'筛选入口不唯一'};
      const control=controls[0];
      arm(control,args.token+'-open',()=>valid(binding)&&control.isConnected&&control.closest('.ant-select')===owner);
      return {found:true,open:true};
    }
    const options=[...owner.querySelectorAll('li,a,button,span')]
      .filter(n=>shown(n)&&ownerOf(n)===owner&&norm(n.innerText)===norm(args.value));
    const leaves=options.filter(n=>!options.some(other=>other!==n&&n.contains(other)));
    if(!leaves.length&&args.label==='城市')return {found:false};
    if(leaves.length!==1)return {error:'筛选选项缺失或不唯一'};
    const option=leaves[0];
    arm(option,args.token+'-option',()=>valid(binding)&&option.isConnected&&shown(option)&&ownerOf(option)===owner&&norm(option.innerText)===norm(args.value));
    return {found:true};
  }
  const binding=bindings.get(args.token);
  if(args.mode==='selected'){
    if(args.token)return {selected:valid(binding)&&selected(binding.owner,args.value)};
    const found=owners(args.label);
    return {selected:found.length===1&&selected(found[0],args.value)};
  }
  if(!valid(binding))return {error:'筛选控件已变化或不唯一'};
  const result=popup(binding);
  if(result.error||result.pending)return result;
  const options=()=>[...result.node.querySelectorAll('.ant-select-item-option')]
    .filter(n=>shown(n)&&n.closest('.ant-select-dropdown')===result.node&&norm(n.innerText)===norm(args.value));
  const found=options();
  if(found.length>1)return {error:'下拉菜单存在多个同名选项'};
  if(!found.length)return {pending:true};
  const option=found[0];
  arm(option,args.token+'-option',()=>{
    if(!valid(binding))return false;
    const current=popup(binding),matches=options();
    return current.node===result.node&&matches.length===1&&matches[0]===option;
  });
  return {ready:true};
}"#;

pub const LIEPIN_CARD_SCRIPT_JS: &str = r#"nodes => nodes.map(e=>{
 const text=s=>(e.querySelector(s)?.innerText||'').trim();
 const a=e.querySelector('a[href*="/job/"],a[href*="/a/"]');
 let id='',kind='';
 for(const n of [e,...e.querySelectorAll('[data-tlg-ext]')]) {
   try {const d=JSON.parse(decodeURIComponent(n.getAttribute('data-tlg-ext')||''));
     if(d.jobId){id=String(d.jobId);kind=String(d.jobKind||kind);}}
   catch {}
 }
 return {url:a?.href||'',id,kind,
 title:text('.jobTitleBox > .ellipsis-1, .job-title-box > .ellipsis-1')||text('.job-title, h3'),
 company:text('[class*="company-name"], [class*="companyName"], [class*="comp-name"]'),
 salary:text('[class*="salary"]'),
 location:text('.jobTitleBox > div > .ellipsis-1, .job-dq-box > .ellipsis-1')||text('[class*="area"], [class*="dq"]'),
 recruiter:text('[class*="recruiter-name"], [class*="recruiterName"]'),
 tags:text('[class*="labels"], [class*="job-label"]'),contacted:/继续聊|继续沟通/.test(e.innerText)};
})"#;

pub fn liepin_result_batch_js() -> String {
    r#"(body,args)=>{
 const shown=n=>!!(n?.getClientRects().length&&getComputedStyle(n).visibility==='visible');
 const norm=s=>String(s||'').replace(/\s+/g,' ').trim();
 const key=Symbol.for('kura.liepin.resultBatch'),emptyKey=Symbol.for('kura.liepin.resultEmpty');
 if(args.mode==='release'){
   if(body[key]?.token===args.token)delete body[key];
   if(body[emptyKey]?.call===args.call)delete body[emptyKey];return {released:true};
 }
 const roots=[...document.querySelectorAll('#lp-search-job-box')].filter(shown);
 const sections=roots.length===1?[...roots[0].querySelectorAll('.content-left-section')].filter(shown):[];
 if(roots.length===1&&!sections.length){
   sections.push(...[...roots[0].querySelectorAll('.search-jobs-redesign-split #lp-search-job-list.job-list-box')].filter(shown));
 }
 const diagnostic={rootCount:roots.length,mainCount:sections.length,cardCount:0,visibleCardCount:0,
   matchingCityCount:0,missingCityCount:0,emptyCount:0,responseJobCount:args.receipt?.count||0,
   loading:false,queryMatches:false,batchChanged:false,receiptReady:!!args.receipt};
 const pending=reason=>{
   if(!['empty_settling','previous_batch'].includes(reason))delete body[emptyKey];
   return {ready:false,reason,diagnostic};
 };
 if(new URL(location.href).searchParams.getAll('key').length!==1
   ||new URL(location.href).searchParams.get('key')!==args.keyword)return {error:'keyword_changed',diagnostic};
 if(args.address&&location.href!==args.address)return {error:'query_changed',diagnostic};
 for(const receipt of args.receipts){
   if(!FILTER_CHECK(body,{mode:'selected',...receipt}).selected)return {error:'filter_changed',diagnostic};
 }
 diagnostic.queryMatches=true;
 if(roots.length!==1||sections.length!==1)return pending('main_not_unique');
 const main=sections[0],all=[...main.querySelectorAll(args.cards)],cards=all.filter(shown);
 const empty=[...main.querySelectorAll('.ant-empty')].filter(shown);
 diagnostic.cardCount=all.length;diagnostic.visibleCardCount=cards.length;diagnostic.emptyCount=empty.length;
 diagnostic.loading=[...main.querySelectorAll('.ant-spin-spinning,.ant-skeleton-active,[aria-busy="true"],[role="progressbar"]')].some(shown)
   ||main.getAttribute('aria-busy')==='true';
 if(diagnostic.loading)return pending('loading');
 let rows=[],signature='',generation='',kind='';
 if(all.length){
   delete body[emptyKey];
   if(!cards.length||empty.length)return pending('cards_not_ready');
   rows=READ_CARDS(cards);
   if(main.id==='lp-search-job-list' && args.receipt){
     const publicJobs=new Map();
     for(const job of args.receipt.jobs){
       const k=job.kind+':'+job.id;
       publicJobs.set(k,publicJobs.has(k)?null:job);
     }
     for(let i=0;i<rows.length;i++){
       const row=rows[i],item=publicJobs.get(row.kind+':'+row.id);
       if(!item?.url||!item.title||!item.company||!item.location)continue;
       const cardText=norm(cards[i].innerText).replace(/\s/g,'');
       const matches=text=>cardText.includes(norm(text).replace(/\s/g,''));
       if(!matches(item.title)||!matches(item.company))continue;
       if(row.url&&new URL(row.url).pathname!==new URL(item.url).pathname)return pending('card_url_changed');
       Object.assign(row,{url:item.url,title:item.title,company:item.company,company_id:item.company_id||"",location:item.location,salary:item.salary});
     }
     if(rows.length&&!rows.some(row=>row.url))return pending('missing_public_card');
   }
   const city=args.receipts.find(r=>r.label==='城市')?.value;
   if(city&&!['全国','不限'].includes(norm(city))){
     const matches=value=>{const text=norm(value);return text===norm(city)
       ||text.startsWith(norm(city)+'-')||text.startsWith(norm(city)+'·')||text.startsWith(norm(city)+' ');};
     diagnostic.matchingCityCount=rows.filter(row=>matches(row.location)).length;
     diagnostic.missingCityCount=rows.filter(row=>!norm(row.location)).length;
     if(diagnostic.matchingCityCount!==rows.length)return pending('city_results_pending');
   }
   kind='cards';
   const clean=rows.map(row=>{const copy={...row};try{const url=new URL(copy.url);copy.url=url.origin+url.pathname;}catch{}return copy;});
   signature=JSON.stringify(clean);
   generation=JSON.stringify(clean.map(row=>[row.kind,row.id,row.url]));
 }else{
   if(body.querySelectorAll(args.cards).length||empty.length!==1)return pending('empty_not_unique');
   const descriptions=[...empty[0].children].filter(n=>n.matches('.ant-empty-description')&&shown(n));
   if(descriptions.length!==1)return pending('empty_not_explicit');
   const description=descriptions[0],text=description.innerText.trim();
   if(!['暂无相关职位','非常抱歉！暂时没有合适的职位'].includes(text)||empty[0].innerText.trim()!==text)return pending('empty_not_explicit');
   const before=body[emptyKey];
   if(!before||before.call!==args.call||before.main!==main||before.empty!==empty[0]||before.description!==description||before.text!==text){
     body[emptyKey]={call:args.call,main,empty:empty[0],description,text,since:performance.now()};return pending('empty_settling');
   }
   if(performance.now()-before.since<300)return pending('empty_settling');
   kind='empty';signature=generation=JSON.stringify(['empty',text]);
 }
 if(args.requireReceipt){
   if(!args.receipt)return pending('query_receipt_pending');
   const members=new Set(args.receipt.jobs.map(job=>job.kind+':'+job.id));
   if(kind==='empty'?!args.receipt.empty||args.receipt.count!==0:
     args.receipt.empty||!rows.every(row=>members.has(row.kind+':'+row.id)))return pending('response_membership_pending');
 }
 diagnostic.batchChanged=args.requireReceipt||args.after===null||generation!==args.after;
 if(!diagnostic.batchChanged)return pending('previous_batch');
 const query=location.pathname+location.search;
 if(args.mode==='bind')body[key]={token:args.token,main,cards,signature,query,receipt:args.receiptKey};
 if(args.mode==='check'){
   const before=body[key];
   if(!before||before.token!==args.token||before.main!==main||before.signature!==signature||before.query!==query
     ||before.receipt!==args.receiptKey
     ||before.cards.length!==cards.length||before.cards.some((node,index)=>node!==cards[index]))return {error:'batch_changed',diagnostic};
 }
 return {ready:true,rows,signature,generation,kind,diagnostic};
}"#
        .replace("FILTER_CHECK", &format!("({LIEPIN_FILTER_CONTROL_JS})"))
        .replace("READ_CARDS", &format!("({LIEPIN_CARD_SCRIPT_JS})"))
}

pub const LIEPIN_DETAIL_SCRIPT_JS: &str = r#"e => {
 const c=window.$CONFIG||{};
 const text=s=>(e.querySelector(s)?.innerText||'').trim();
 const id=String(c.jobId||''),displayKind=String(c.jobKind||'');
 const stop=e.querySelector('.stop-apply-header .apply-stop-title');
 if(stop?.getClientRects().length && /暂停招聘|停止招聘|职位已下线|已下架/.test(stop.innerText||''))
   return {id,unavailable:true};
 const companyID=String(c.compId||'');
 const companyLinks=[...e.querySelectorAll('.recruiter-container a[href*="/company/"]')].filter(n=>n.getClientRects().length);
 const samePublicCompany=companyLinks.length===1 && /^[1-9]\d{0,19}$/.test(companyID) &&
   companyLinks[0].origin===location.origin && companyLinks[0].pathname.replace(/\/$/,'')==='/company/'+companyID;
 let kind=displayKind,identityConflict=false;
 const routes=new Set();
 const primary=e.querySelectorAll('.recruiter-container [data-selector="chat-chat"][data-params], .job-apply-container [data-selector="chat-chat"][data-params]');
 const controls=primary.length?primary:e.querySelectorAll('[data-selector="chat-chat"][data-params]');
 for(const button of controls){
   if(!button.getClientRects().length||getComputedStyle(button).visibility!=='visible')continue;
   try {
     const params=JSON.parse(button.getAttribute('data-params'));
     const targetId=String(params.jobId||''),targetKind=String(params.jobKind||'');
     if(targetId!==id||!['1','2'].includes(targetKind))identityConflict=true;
     else routes.add(targetKind);
   } catch {identityConflict=true;}
 }
 if(routes.size>1)identityConflict=true;
 if(routes.size===1){
   const chatKind=[...routes][0];
   if(displayKind===chatKind||(displayKind==='6'&&chatKind==='2'))kind=chatKind;
   else identityConflict=true;
 }
 if(identityConflict)kind='';
 return {id,kind,identityConflict,company_id:samePublicCompany?companyID:"",
 title:text('.job-title')||String(c.jobTitle||''),company:String(c.compName||'')||text('.company-name'),
 description:text('.job-description, .job-intro-content, [data-selector="job-intro-content"]'),
 salary:text('.salary'),recruiter:text('.recruiter-name, .recruiter-container .name'),
 external:!!(c.pcOuterLink||c.h5OuterLink)};
}"#;
