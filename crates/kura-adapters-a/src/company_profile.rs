//! Read visible company information from the current BOSS employer only.
//! Ported from `src/boss_cli/company_profile.py`.

use regex::Regex;
use std::sync::OnceLock;
use url::Url;

/// Strict HTTPS canonicalizer for BOSS company profile URLs (`/gongsi/<id>.html`).
/// Returns `""` if the URL does not match exactly (no port, no userinfo, query/fragment stripped).
pub fn company_url(value: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^/gongsi/[A-Za-z0-9_~-]+\.html$").unwrap());

    let Ok(parts) = Url::parse(value) else {
        return String::new();
    };
    if parts.scheme() != "https"
        || parts.host_str() != Some("www.zhipin.com")
        || parts.port().is_some()
        || !parts.username().is_empty()
        || parts.password().is_some()
        || !re.is_match(parts.path())
    {
        return String::new();
    }
    format!("https://www.zhipin.com{}", parts.path())
}

/// Build the DOM evaluation script that reads company profile fields strictly owned by `company`.
pub fn profile_script(company: &str, expected_company_url: &str, standalone: bool) -> String {
    let options = serde_json::json!({
        "company": company,
        "url": expected_company_url,
        "standalone": standalone,
    });
    format!(
        "(() => {{ const nodes = [document.body]; const expected = {}; {} }})()",
        options, PROFILE_SCRIPT
    )
}

/// Exact JS script from `company_profile.py` (with `nodes[0]` as document body).
pub const PROFILE_SCRIPT: &str = r#"
const body = nodes[0];
if (!body) return null;
const norm = s => (s || '').replace(/\s+/g, '').trim();
const visible = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden');
const unrelated = '.recommend-job-list,.recommend-list,.similar-job-list,.job-list-box,.job-card-wrapper,.job-card,[data-source="recommend"],nav,footer';
const usable = e => visible(e) && !e.closest(unrelated);
const cleanURL = value => {
  try { const u = new URL(value);
    return u.protocol === 'https:' && u.hostname === 'www.zhipin.com' && !u.port && !u.username && !u.password && /^\/gongsi\/[A-Za-z0-9_~-]+\.html$/.test(u.pathname) ? u.origin + u.pathname : '';
  } catch { return ''; }
};
const links = [...body.querySelectorAll('a[href*="/gongsi/"]')].filter(e => usable(e) && norm(e.innerText) === norm(expected.company));
const urls = [...new Set(links.map(e => cleanURL(e.href)).filter(Boolean))];
if (urls.length > 1 || (urls[0] && expected.url && urls[0] !== expected.url)) return null;
const url = urls[0] || expected.url;
const owned = e => usable(e) && (!e.closest('aside') || links.some(a => e.closest('aside').contains(a)));
const readText = root => {
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const parts = [];
  while (walker.nextNode()) { const n = walker.currentNode;
    if (n.parentElement && owned(n.parentElement) && n.textContent.trim()) parts.push(n.textContent.trim());
  }
  return parts.join('\n');
};
if (expected.standalone) {
  if (!url || cleanURL(location.href) !== url) return null;
  const names = [...body.querySelectorAll('h1,.company-name,.company-full-name')].filter(usable);
  if (!names.some(e => norm(e.innerText).includes(norm(expected.company)))) return null;
}
const roots = [...body.querySelectorAll('.job-sec,.company-intro,.company-profile,.company-introduction,.company-info,.company-business,.company-desc')].filter(owned);
const texts = [];
for (const root of roots) {
  const heading = root.querySelector('h2,h3,h4,.title');
  const isIntro = root.matches('.company-intro,.company-profile,.company-introduction,.company-business,.company-desc') || (heading && /公司介绍|公司简介|企业介绍|主营业务|公司业务/.test(heading.innerText));
  if (!isIntro) continue;
  const contents = [...root.querySelectorAll('.text,.text-fold,.job-sec-text,.intro-text,.company-intro-text,.content')].filter(usable);
  const values = contents.length ? contents : [root];
  for (const node of values) { const value = readText(node); if (value) texts.push(value); }
}
const industries = [...body.querySelectorAll('.company-industry,.industry-label,.company-info .industry,.sider-company .industry,.company-info .company-type')].filter(owned).map(e => e.innerText.trim()).filter(Boolean);
for (const icon of body.querySelectorAll('.sider-company .icon-industry,.company-info .icon-industry')) {
  const line = icon.closest('p,li');
  if (line && owned(line)) industries.push(readText(line));
}
return {url, description:[...new Set(texts)].join('\n').slice(0,15000), industry:[...new Set(industries)].join(' / ').slice(0,500)};
"#;
