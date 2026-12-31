//! DOM querying, target pinning, hit testing, zoom fitting, URL allowlisting,
//! and platform login-state probes.
//!
//! Ported from:
//! - `src/boss_cli/rpc_browser.py` (`DOM_QUERY`, `CLICK_POINT`)
//! - `desktop/browser.cjs` (`stillTargeted`, `fitToWidth`, click 2-frame RAF settle, login states)
//! - `desktop/platforms.cjs` (`allowedURL`)

use serde::{Deserialize, Serialize};
use url::Url;

/// Exact `DOM_QUERY` JavaScript helper from `src/boss_cli/rpc_browser.py`.
pub const DOM_QUERY: &str = r#"
const norm = v => String(v ?? '').replace(/\s+/g, ' ').trim();
const visible = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
const match = (v, p) => p.regex ? new RegExp(p.value, p.flags || '').test(norm(v)) : (p.exact ? norm(v) === norm(p.value) : norm(v).includes(norm(p.value)));
const unique = list => [...new Set(list)];
function query(q) {
  if (!q) return [document];
  if (q.kind === 'or') return unique([...query(q.left), ...query(q.right)]).sort((a,b) => a===b ? 0 : a.compareDocumentPosition(b)&Node.DOCUMENT_POSITION_FOLLOWING ? -1 : 1);
  if (q.kind === 'nth') return query(q.parent).slice(q.index, q.index + 1);
  if (q.kind === 'filter') {
    const has = q.has ? query(q.has) : null;
    return query(q.parent).filter(e => (!q.text || match(e.innerText, q.text)) && (!has || has.some(n => e.contains(n))));
  }
  const roots = query(q.parent);
  if (q.kind === 'css') {
    if (q.selector === '..') return unique(roots.map(e => e.parentElement).filter(Boolean));
    if (q.selector.startsWith('xpath=')) {
      return unique(roots.map(e => document.evaluate(q.selector.slice(6), e, null, XPathResult.FIRST_ORDERED_NODE_TYPE, null).singleNodeValue).filter(Boolean));
    }
    const requireVisible = q.selector.includes(':visible');
    const selector = q.selector.replaceAll(':visible', '');
    return unique(roots.flatMap(e => [...e.querySelectorAll(selector)])).filter(e => !requireVisible || visible(e));
  }
  const all = unique(roots.flatMap(e => [...e.querySelectorAll('*')])).filter(e => !['SCRIPT','STYLE','NOSCRIPT'].includes(e.tagName));
  if (q.kind === 'text') return all.filter(e => match(e.innerText || e.textContent, q.text) && ![...e.children].some(c => match(c.innerText || c.textContent, q.text)));
  if (q.kind === 'role') {
    const roles = {link:'a[href], [role="link"]', button:'button, input[type="button"], input[type="submit"], [role="button"]', heading:'h1,h2,h3,h4,h5,h6,[role="heading"]'};
    return all.filter(e => e.matches(roles[q.role] || `[role="${q.role}"]`) && (!q.name || match(e.getAttribute('aria-label') || e.innerText || e.value || '', q.name)));
  }
  throw Error('不支持的网页定位类型');
}
"#;

/// Exact `CLICK_POINT` JavaScript snippet from `src/boss_cli/rpc_browser.py`
/// (5×5 `elementFromPoint` grid + `Symbol.for('deliverdesk.clickTarget')` + `actionGuard`).
pub const CLICK_POINT: &str = r#"
if(e[Symbol.for('deliverdesk.actionGuard')] && !e[Symbol.for('deliverdesk.actionGuard')]())
  throw Error('点击前职位身份发生变化，未提交');
if(!visible(e) || e.disabled || e.getAttribute('aria-disabled')==='true')
  throw Error('目标控件不可操作');
const describe = e => e ? {tag:e.tagName,id:(e.id||'').slice(0,100),class:String(e.className||'').slice(0,200),role:e.getAttribute('role')} : null;
const blockers = [];
let inViewport = false;
for(const rect of e.getClientRects()) {
  const left=Math.max(0,rect.left), top=Math.max(0,rect.top);
  const right=Math.min(innerWidth,rect.right), bottom=Math.min(innerHeight,rect.bottom);
  if(right-left<2 || bottom-top<2) continue;
  inViewport = true;
  for(const fy of [0.5,0.25,0.75,0.1,0.9]) {
    for(const fx of [0.5,0.25,0.75,0.1,0.9]) {
      const x=Math.round(left+(right-left-1)*fx), y=Math.round(top+(bottom-top-1)*fy);
      const hit=document.elementFromPoint(x,y);
      if(hit && (hit===e || e.contains(hit))) {
        const target=crypto.randomUUID();
        Object.defineProperty(e,Symbol.for('deliverdesk.clickTarget'),{value:target,configurable:true});
        return {x,y,target};
      }
      if(hit && blockers.length<6 && !blockers.some(b => b.el===hit)) blockers.push({el:hit,info:describe(hit)});
    }
  }
}
return {blocked:true,inViewport,reason:inViewport?'目标控件被其他内容遮挡':'目标控件位于网页可视区域之外',targetElement:describe(e),blockers:blockers.map(b => b.info),viewport:{width:innerWidth,height:innerHeight}};
"#;

/// JavaScript check confirming a pinned target is still under `(x, y)` right before
/// `mousePressed` (exact parity with `stillTargeted` in `desktop/browser.cjs`).
pub fn still_targeted_js(token: &str, x: f64, y: f64) -> String {
    let token_json = serde_json::to_string(token).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(() => {{
  const key=Symbol.for('deliverdesk.clickTarget'), guard=Symbol.for('deliverdesk.actionGuard');
  const e=[...document.querySelectorAll('*')].find(n=>n[key]==={token_json});
  const hit=document.elementFromPoint({x},{y});
  return !!(e && hit && (hit===e || e.contains(hit)) && !e.disabled && (!e[guard] || e[guard]()));
}})()"#
    )
}

/// JavaScript waiting for 2 consecutive RAF frames where a hit-tested point on the pinned
/// DOM node remains stable, using the 5×5 `elementFromPoint` grid fallback and optional
/// human-like spread inside the element box (exact parity with `desktop/browser.cjs`).
pub fn click_settle_js(token: &str, x: i32, y: i32, human_spread: bool) -> String {
    let token_json = serde_json::to_string(token).unwrap_or_else(|_| "\"\"".into());
    let spread = if human_spread { 1 } else { 0 };
    format!(
        r#"new Promise(resolve => {{
  const token={token_json}, key=Symbol.for('deliverdesk.clickTarget');
  const matches=[...document.querySelectorAll('*')].filter(e=>e[key]===token);
  if(matches.length!==1){{resolve(null);return;}}
  const e=matches[0], box=e.getBoundingClientRect(), spread={spread};
  const aim={{x:Math.round({x}+spread*(Math.random()-0.5)*Math.min(box.width*0.4,16)),
    y:Math.round({y}+spread*(Math.random()-0.5)*Math.min(box.height*0.4,8))}};
  let previous=null, frame, finished=false;
  const finish=value=>{{
    if(finished)return;finished=true;clearTimeout(timer);
    cancelAnimationFrame(frame);resolve(value);
  }};
  const timer=setTimeout(()=>finish(null),1500);
  const hitPoint=(px,py)=>{{
    const hit=document.elementFromPoint(px,py);
    return hit && (hit===e || e.contains(hit)) ? {{x:px,y:py}} : null;
  }};
  const inspect=()=>{{
    if(!e.isConnected || e[key]!==token || e.disabled || e.getAttribute('aria-disabled')==='true'
      || (e[Symbol.for('deliverdesk.actionGuard')] && !e[Symbol.for('deliverdesk.actionGuard')]() )){{
      finish(null);return;
    }}
    let point=null;
    const style=getComputedStyle(e);
    if(style.visibility!=='hidden' && style.display!=='none'){{
      point=hitPoint(aim.x,aim.y)||hitPoint({x},{y});
      for(const rect of e.getClientRects()){{
        if(point)break;
        const left=Math.max(0,rect.left),top=Math.max(0,rect.top);
        const right=Math.min(innerWidth,rect.right),bottom=Math.min(innerHeight,rect.bottom);
        if(right-left<2 || bottom-top<2)continue;
        for(const fy of [0.5,0.25,0.75,0.1,0.9]){{
          for(const fx of [0.5,0.25,0.75,0.1,0.9]){{
            point=hitPoint(Math.round(left+(right-left-1)*fx),Math.round(top+(bottom-top-1)*fy));
            if(point)break;
          }}
          if(point)break;
        }}
      }}
    }}
    if(point && previous && point.x===previous.x && point.y===previous.y){{
      const r=e.getBoundingClientRect();
      finish({{x:point.x,y:point.y,rect:{{x:r.left,y:r.top,width:r.width,height:r.height}}}});
      return;
    }}
    previous=point;frame=requestAnimationFrame(inspect);
  }};
  inspect();
}})"#
    )
}

/// Wait for 2 animation frames before dispatching pointer input.
pub const TWO_RAF_JS: &str =
    "new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))))";

/// Minimum zoom floor enforced by `fit_to_width_zoom`.
pub const MIN_ZOOM_FACTOR: f64 = 0.6;
/// Maximum zoom ceiling enforced by `fit_to_width_zoom`.
pub const MAX_ZOOM_FACTOR: f64 = 1.0;
/// Maximum auto-detected horizontal layout width before capping.
pub const MAX_MINIMUM_WIDTH: f64 = 1600.0;

/// Compute the fit-to-width/height zoom factor (`0.6..=1.0`, floored to 0.001 precision).
/// Exact parity with `fitToWidth` in `desktop/browser.cjs`.
pub fn fit_to_width_zoom(
    view_width: f64,
    view_height: f64,
    minimum_width: f64,
    minimum_height: f64,
) -> f64 {
    if !view_width.is_finite() || !view_height.is_finite() || view_width <= 0.0 || view_height <= 0.0
    {
        return MAX_ZOOM_FACTOR;
    }
    let mw = if minimum_width > 0.0 {
        minimum_width
    } else {
        view_width
    };
    let mh = if minimum_height > 0.0 {
        minimum_height
    } else {
        view_height
    };
    let by_width = (1000.0 * view_width / mw).floor() / 1000.0;
    let by_height = (1000.0 * view_height / mh).floor() / 1000.0;
    by_width
        .min(by_height)
        .clamp(MIN_ZOOM_FACTOR, MAX_ZOOM_FACTOR)
}

/// Snapshot returned by `fit_measure_js`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FitMeasurement {
    pub viewport: f64,
    pub width: f64,
    pub gutter: f64,
    #[serde(default)]
    pub minimum_height: f64,
}

/// Per-page zoom fitting state tracking observed overflow width and vertical sidebar fit.
#[derive(Debug, Clone, Default)]
pub struct FitState {
    pub minimum_width: f64,
    pub minimum_height: f64,
    pub revision: u64,
    pub dirty: bool,
}

impl FitState {
    pub fn reset(&mut self) {
        self.minimum_width = 0.0;
        self.minimum_height = 0.0;
        self.revision = self.revision.wrapping_add(1);
        self.dirty = true;
    }

    pub fn current_zoom(&self, view_width: f64, view_height: f64) -> f64 {
        fit_to_width_zoom(view_width, view_height, self.minimum_width, self.minimum_height)
    }

    /// Update cached bounds from a DOM measurement; returns `true` if another pass is needed.
    pub fn apply_measurement(&mut self, m: FitMeasurement) -> bool {
        let mut changed = false;
        if m.width > m.viewport + 1.0 {
            let minimum = (m.width + m.gutter + 1.0).min(MAX_MINIMUM_WIDTH);
            if minimum > self.minimum_width {
                self.minimum_width = minimum;
                self.dirty = true;
                changed = true;
            }
        }
        if m.minimum_height > self.minimum_height {
            self.minimum_height = m.minimum_height;
            self.dirty = true;
            changed = true;
        }
        changed
    }
}

/// JavaScript measuring page overflow and Liepin's fixed-height sidebar inbox entry.
/// Exact parity with `fitToWidth` measurement script in `desktop/browser.cjs`.
pub fn fit_measure_js(platform: &str) -> String {
    let plat_json = serde_json::to_string(platform).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"new Promise(resolve => {{
  let timer;
  const read = () => {{
    clearTimeout(timer);
    const root = document.documentElement;
    let minimumHeight = 0;
    if ({plat_json} === 'liepin') {{
      const sidebar = document.querySelector('#framework-sider-bar-container');
      const entry = sidebar?.querySelector('.im-ui-basic-entry-c');
      if (entry?.getClientRects().length && sidebar.getClientRects().length
          && getComputedStyle(sidebar).position === 'fixed') {{
        const rect = entry.getBoundingClientRect();
        if (rect.height > 0 && rect.bottom + 8 > innerHeight)
          minimumHeight = Math.ceil(rect.bottom + 8);
      }}
    }}
    resolve(root ? {{ viewport: root.clientWidth,
      width: Math.max(root.scrollWidth, document.body?.scrollWidth || 0),
      gutter: innerWidth - root.clientWidth, minimumHeight }} : null);
  }};
  timer = setTimeout(read, 150);
  requestAnimationFrame(() => requestAnimationFrame(read));
}})"#
    )
}

/// Check if `platform_id` belongs to `chromePlatforms` (51job, 58同城, 鱼泡网).
pub fn is_chrome_platform_id(platform_id: &str) -> bool {
    matches!(platform_id, "job51" | "job58" | "yupao")
}

/// Match an HTTPS URL (no username/password) to its platform ID.
pub fn platform_id_for_url(value: &str) -> Option<&'static str> {
    let url = Url::parse(value).ok()?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str()?;
    const DOMAINS: [(&str, &str); 6] = [
        ("boss", "zhipin.com"),
        ("zhaopin", "zhaopin.com"),
        ("liepin", "liepin.com"),
        ("job51", "51job.com"),
        ("job58", "58.com"),
        ("yupao", "yupao.com"),
    ];
    for (id, domain) in DOMAINS {
        if host == domain || host.ends_with(&format!(".{domain}")) {
            return Some(id);
        }
    }
    None
}

/// Verify that `value` is an allowed HTTPS URL for `platform` (or any supported platform if `None`).
pub fn allowed_url(value: &str, platform: Option<&str>) -> bool {
    match platform_id_for_url(value) {
        Some(found) => platform.is_none_or(|expected| found == expected),
        None => false,
    }
}

/// Platform-specific login state probe scripts ported from `desktop/browser.cjs`.
pub fn login_state_js(platform: &str, profile_selector: Option<&str>) -> Option<String> {
    match platform {
        "zhaopin" => {
            let sel = profile_selector.unwrap_or(".c-login__top__name");
            let sel_json = serde_json::to_string(sel).unwrap_or_else(|_| "\".c-login__top__name\"".into());
            Some(format!(
                r#"((profileSelector) => {{
  const {{ origin, pathname }} = location;
  if (!['https://www.zhaopin.com','https://i.zhaopin.com','https://passport.zhaopin.com'].includes(origin)) return 'unknown';
  const visible = (selector) => [...document.querySelectorAll(selector)].filter((e) => e.getClientRects().length && getComputedStyle(e).visibility === 'visible');
  if (visible('iframe[src*="captcha"], iframe[src*="verify"], .nc_wrapper').length) return 'verification';
  if (origin === 'https://passport.zhaopin.com') return pathname === '/login' ? 'signed-out' : 'unknown';
  if (visible(profileSelector).some((e) => {{ const name = e.innerText.trim(); return name && !/^(?:请)?登录(?:\s*[/／|]\s*注册)?$|^注册$/.test(name); }})) return 'authenticated';
  if (visible('a[href^="https://passport.zhaopin.com/login"]').some((e) => e.innerText.includes('登录'))) return 'signed-out';
  if (origin === 'https://i.zhaopin.com' && /^\/resume\/?$/.test(pathname) && visible('.resume-tabs-item').some((e) => e.innerText.trim() === '在线简历') && visible('.online-resume__left, .zp-resume-info-oprate').length) return 'authenticated';
  return 'unknown';
}})({sel_json})"#
            ))
        }
        "job51" => Some(
            r#"(() => {
  const { hostname } = location;
  if (location.protocol !== 'https:') return 'unknown';
  if (hostname === 'login.51job.com') return 'signed-out';
  if (!['we.51job.com', 'www.51job.com'].includes(hostname)) return 'unknown';
  const visible = (selector) => [...document.querySelectorAll(selector)].filter((e) => e.getClientRects().length && getComputedStyle(e).visibility === 'visible');
  if (visible('iframe[src*="captcha"], iframe[src*="verify"], iframe[src*="geetest"], .nc_wrapper, #nc_1_wrapper, .geetest_panel, .geetest_holder, [id^="aliyunCaptcha"]').length) return 'verification';
  if (visible('.user-info').some((e) => { const name = e.innerText.trim(); return name && !/^(?:登录|注册)(?:\s*[/／|]\s*(?:登录|注册))?$/.test(name); })) return 'authenticated';
  if (visible('a[href*="login.51job.com"], .login-btn, .header-login').some((e) => /登录|注册/.test(e.innerText))) return 'signed-out';
  return 'unknown';
})()"#.into(),
        ),
        "job58" => Some(
            r#"(() => {
  const { hostname, pathname } = location;
  if (location.protocol !== 'https:') return 'unknown';
  if (hostname === 'passport.58.com') return pathname.startsWith('/login') ? 'signed-out' : 'unknown';
  if (hostname === 'callback.58.com') {
    const notice = String(document.body?.innerText || '').slice(0, 2000).replace(/\s+/g, '');
    return notice.includes('疑似使用网页抓取工具') ? 'restricted' : 'verification';
  }
  const visible = (e) => !!e && e.getClientRects().length > 0 && getComputedStyle(e).visibility === 'visible';
  if ([...document.querySelectorAll('iframe[src*="captcha"], iframe[src*="verify"], .geetest_panel, .nc_wrapper')].some(visible)) return 'verification';
  const bar = document.querySelector('#commonTopbar');
  if (!visible(bar)) return 'unknown';
  const links = [...bar.querySelectorAll('a')];
  if (links.some((a) => a.textContent.trim() === '退出' || /logout/i.test(a.getAttribute('href') || ''))) return 'authenticated';
  if (links.some((a) => visible(a) && /^(?:登录|请登录|注册)$/.test(a.textContent.trim()))) return 'signed-out';
  return 'unknown';
})()"#.into(),
        ),
        "yupao" => Some(
            r#"(() => {
  const { hostname, pathname } = location;
  if (location.protocol !== 'https:') return 'unknown';
  if (!['www.yupao.com', 'yupao.com'].includes(hostname)) return 'unknown';
  if (pathname.startsWith('/safe/verify')) return 'verification';
  const visible = (e) => !!e && e.getClientRects().length > 0 && getComputedStyle(e).visibility === 'visible';
  if ([...document.querySelectorAll('iframe[src*="geetest"], iframe[src*="captcha"], .geetest_box_wrap, .geetest_popup_wrap, .geetest_panel')].some(visible)) return 'verification';
  const jar = {};
  for (const part of document.cookie.split(';')) {
    const index = part.indexOf('=');
    if (index > 0) jar[part.slice(0, index).trim()] = part.slice(index + 1).trim();
  }
  let token = jar.TOKEN || '';
  try { token = decodeURIComponent(token); } catch {}
  if (!token.replace(/^"+|"+$/g, '')) return 'signed-out';
  return jar.ROLE === '1' ? 'unknown' : 'authenticated';
})()"#.into(),
        ),
        "liepin" => Some(
            r#"(() => {
  const { hostname, pathname } = location;
  if (location.protocol !== 'https:') return 'unknown';
  if (hostname === 'safe.liepin.com') return 'verification';
  if (hostname === 'passport.liepin.com' || pathname.startsWith('/login')) return 'signed-out';
  if (!['www.liepin.com', 'c.liepin.com'].includes(hostname)) return 'unknown';
  const visible = (sel) => [...document.querySelectorAll(sel)].filter((e) => e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  if (visible('iframe[src*="captcha"], iframe[src*="verify"], .geetest_panel, .nc_wrapper').length) return 'verification';
  if (visible('#header-quick-menu-user-info .header-quick-menu-username, .header-quick-menu-user-info .header-quick-menu-username, .user-name, .header-user .name').some((e) => e.innerText.trim())) return 'authenticated';
  if (visible('a[href*="passport.liepin.com"], .header-quick-menu-login, #header-quick-menu-login').some((e) => /登录|注册/.test(e.innerText || ''))) return 'signed-out';
  return 'unknown';
})()"#.into(),
        ),
        "boss" => Some(
            r#"(() => {
  const { hostname, pathname } = location;
  if (location.protocol !== 'https:') return 'unknown';
  if (hostname !== 'www.zhipin.com') {
    return hostname.endsWith('.zhipin.com') && /login|user/i.test(pathname) ? 'signed-out' : 'unknown';
  }
  const visible = (sel) => [...document.querySelectorAll(sel)].filter((e) => e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  if (pathname.startsWith('/web/user/safe/verify') || visible('iframe[src*="captcha"], iframe[src*="verify"], .geetest_panel, .geetest_box_wrap, #wrap-verify').length) return 'verification';
  if (pathname.startsWith('/web/user')) return 'signed-out';
  if (visible('a[href*="/web/geek/recommend"]').some((e) => { const t = (e.innerText || '').trim(); return !!t && t !== '推荐'; })) return 'authenticated';
  if (visible('.nav-figure').some((e) => !!(e.innerText || '').trim() || !!e.querySelector('img'))) return 'authenticated';
  if (visible('.user-nav a[href*="/web/geek/chat"], .user-nav a[href*="/web/geek/resume"], #header a[href*="/web/geek/chat"], #header a[href*="/web/geek/resume"]').length) return 'authenticated';
  if (visible('a.header-login-btn, .user-nav a[href*="/web/user"], a[href*="/web/user/"].btn').some((e) => /登录|注册/.test(e.innerText || ''))) return 'signed-out';
  return 'unknown';
})()"#.into(),
        ),
        _ => None,
    }
}
