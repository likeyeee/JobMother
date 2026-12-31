//! Select visible BOSS filters without treating a closed menu as a missing option.
//! Ported from `src/boss_cli/boss_filters.py`.

use crate::common::parse_query_map;
use crate::js_scripts::{BOSS_FILTER_STATE_JS, CSS_PATH_JS};
use kura_types::config::Config;
use kura_types::error::KuraError;
use kura_types::traits::PageHandle;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashSet, LinkedList};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use unicode_normalization::UnicodeNormalization;

pub const FILTER_ROOT_SELECTOR: &str = ".condition-filter-select";

/// Exact mapping from `browser.py::FILTER_PARAMS`.
pub fn filter_params(label: &str) -> (&'static str, &'static str) {
    match label {
        "薪资待遇" => ("salary", "sel-job-rec-salary-"),
        "工作经验" => ("experience", "sel-job-rec-exp-"),
        "学历要求" => ("degree", "sel-job-rec-degree-"),
        "公司规模" => ("scale", "sel-job-rec-scale-"),
        "公司行业" => ("industry", "sel-industry-"),
        "求职类型" => ("jobType", ""),
        _ => ("", ""),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FilterKey {
    Text(String),
    /// Exact scaled integer salary bounds (value * 1_000_000 in RMB).
    Salary(i128, i128),
}

fn parse_decimal_scaled(raw: &str) -> Option<i128> {
    let (int_part, frac_part) = match raw.split_once('.') {
        Some((i, f)) => (i, f),
        None => (raw, ""),
    };
    if int_part.is_empty() && frac_part.is_empty() {
        return None;
    }
    if !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let scale = 6usize;
    let mut frac = frac_part.to_string();
    if frac.len() > scale {
        // Exact precision truncation is avoided; support up to 6 decimal places or scale dynamically.
        frac.truncate(scale);
    }
    while frac.len() < scale {
        frac.push('0');
    }
    let int_val: i128 = if int_part.is_empty() {
        0
    } else {
        int_part.parse().ok()?
    };
    let frac_val: i128 = frac.parse().ok()?;
    Some(int_val * 1_000_000 + frac_val)
}

/// Port of `boss_filters.py::filter_value`.
/// Preserves whole-label equality: `"在校生 应届生"` is never an alias for `"应届生"`.
pub fn filter_value(label: &str, value: &str) -> FilterKey {
    static WS_RE: OnceLock<Regex> = OnceLock::new();
    static DASH_RE: OnceLock<Regex> = OnceLock::new();
    static PUA_RE: OnceLock<Regex> = OnceLock::new();
    static SAL_RE: OnceLock<Regex> = OnceLock::new();

    let ws_re = WS_RE.get_or_init(|| Regex::new(r"[\s\u{200b}-\u{200d}\u{feff}]+").unwrap());
    let dash_re = DASH_RE.get_or_init(|| Regex::new(r"[~～–—至]").unwrap());
    let pua_re = PUA_RE.get_or_init(|| Regex::new(r"[\u{E000}-\u{F8FF}]").unwrap());

    let nfkc: String = value.nfkc().collect();
    let text = ws_re.replace_all(&nfkc, "").to_lowercase();
    let text = dash_re.replace_all(&text, "-");
    let text = pua_re.replace_all(&text, "").into_owned();

    if label == "公司规模" {
        let stripped = text
            .strip_suffix('人')
            .unwrap_or(&text)
            .replace("人以上", "以上");
        return FilterKey::Text(stripped);
    }
    if label == "薪资待遇" {
        let sal_re = SAL_RE.get_or_init(|| {
            Regex::new(r"^(\d+(?:\.\d+)?)([k千万元]?)-(\d+(?:\.\d+)?)([k千万]|元)$").unwrap()
        });
        if let Some(caps) = sal_re.captures(&text) {
            let factor = |u: &str| -> i128 {
                match u {
                    "k" | "千" => 1_000,
                    "万" => 10_000,
                    "元" => 1,
                    _ => 1,
                }
            };
            let high_unit = &caps[4];
            let low_unit = caps
                .get(2)
                .map(|m| m.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(high_unit);
            if let (Some(l), Some(h)) = (
                parse_decimal_scaled(&caps[1]),
                parse_decimal_scaled(&caps[3]),
            ) {
                let low = l * factor(low_unit);
                let high = h * factor(high_unit);
                if low <= high {
                    return FilterKey::Salary(low, high);
                }
            }
        }
    }
    FilterKey::Text(text)
}

/// Split and validate multi-select company sizes (`boss_filters.py::company_sizes`).
pub fn company_sizes(value: &str) -> Result<Vec<String>, KuraError> {
    static SPLIT_RE: OnceLock<Regex> = OnceLock::new();
    let re = SPLIT_RE.get_or_init(|| Regex::new(r"[,，、;；\n]+").unwrap());

    let mut seen = HashSet::new();
    let mut values = Vec::new();
    for part in re.split(value) {
        if part.trim().is_empty() {
            continue;
        }
        let FilterKey::Text(key) = filter_value("公司规模", part) else {
            continue;
        };
        if seen.insert(key.clone()) {
            values.push(key);
        }
    }
    if values.iter().any(|v| v == "不限") && values.len() > 1 {
        return Err(KuraError::Config(
            "公司规模不能同时选择不限和具体规模".to_string(),
        ));
    }
    Ok(values)
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FilterOption {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub visible: bool,
    #[serde(default)]
    pub ka: String,
    #[serde(default)]
    pub selected: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FilterSnapshot {
    #[serde(default)]
    pub anchor: String,
    #[serde(default)]
    pub root: String,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default, rename = "rootClass")]
    pub root_class: String,
    #[serde(default, rename = "currentText")]
    pub current_text: String,
    #[serde(default, rename = "selectedTexts")]
    pub selected_texts: Vec<String>,
    #[serde(default)]
    pub expanded: bool,
    #[serde(default)]
    pub options: Vec<FilterOption>,
    #[serde(default)]
    pub truncated: bool,
}

/// Extract option URL code from a `ka` attribute.
pub fn option_code(param: &str, prefix: &str, option: Option<&FilterOption>) -> String {
    let Some(opt) = option else {
        return String::new();
    };
    if !prefix.is_empty() {
        return opt
            .ka
            .strip_prefix(prefix)
            .unwrap_or("")
            .to_string();
    }
    static SEL_RE: OnceLock<Regex> = OnceLock::new();
    let re = SEL_RE.get_or_init(|| Regex::new(r"^sel-.*-(\d+)$").unwrap());
    if param.is_empty() {
        return String::new();
    }
    re.captures(&opt.ka)
        .map(|c| c[1].to_string())
        .unwrap_or_default()
}

/// Extract comma-separated values for query param `param` from `url`.
pub fn url_param_values(url: &str, param: &str) -> HashSet<String> {
    if param.is_empty() {
        return HashSet::new();
    }
    let query = parse_query_map(url);
    let Some(list) = query.get(param) else {
        return HashSet::new();
    };
    let mut values = HashSet::new();
    for entry in list {
        for part in entry.split(',') {
            if !part.is_empty() {
                values.insert(part.to_string());
            }
        }
    }
    values
}

pub struct BossFilterPicker<'a> {
    pub label: String,
    pub value: String,
    pub key: FilterKey,
    pub param: &'static str,
    pub prefix: &'static str,
    pub root_selector: String,
    pub additive: bool,
    pub anchor: Option<String>,
    pub state: Option<FilterSnapshot>,
    pub attempt: u32,
    pub stage: &'static str,
    pub last_action_error: String,
    pub config: &'a Config,
    pub events: Vec<String>,
}

impl<'a> BossFilterPicker<'a> {
    pub fn new(label: &str, value: &str, config: &'a Config, additive: bool) -> Self {
        let (param, prefix) = filter_params(label);
        Self {
            label: label.to_string(),
            value: value.to_string(),
            key: filter_value(label, value),
            param,
            prefix,
            root_selector: config
                .selectors
                .get("filter_root")
                .cloned()
                .unwrap_or_else(|| FILTER_ROOT_SELECTOR.to_string()),
            additive,
            anchor: None,
            state: None,
            attempt: 0,
            stage: "locate",
            last_action_error: String::new(),
            config,
            events: Vec::new(),
        }
    }

    pub fn equivalent(&self, text: &str) -> bool {
        filter_value(&self.label, text) == self.key
    }

    fn log(&mut self, msg: String) {
        tracing::info!(target: "kura::boss::filter", "{msg}");
        self.events.push(msg);
    }

    fn fail(&self, reason: &str) -> KuraError {
        let mut available = Vec::new();
        let mut seen = HashSet::new();
        if let Some(st) = &self.state {
            for o in &st.options {
                if o.visible && seen.insert(o.text.clone()) {
                    available.push(o.text.chars().take(40).collect::<String>());
                    if available.len() >= 8 {
                        break;
                    }
                }
            }
        }
        let mut message = format!("未能设置{}“{}”：{}。", self.label, self.value, reason);
        if !available.is_empty() {
            message.push_str("当前可见选项：");
            message.push_str(&available.join("、"));
            message.push('。');
        }
        message.push_str(
            "已保留原筛选要求并停止投递；请在内置浏览器检查该筛选，重新预览，或导出任务诊断。",
        );
        KuraError::LayoutChanged(message)
    }

    pub async fn snapshot(&mut self, page: &dyn PageHandle) -> Result<Option<FilterSnapshot>, KuraError> {
        let script = format!(
            r#"args => {{
  const pathFn = {CSS_PATH_JS};
  const filterState = {BOSS_FILTER_STATE_JS};
  const norm = s => (s || '').replace(/\s+/g, ' ').trim();
  const vis = e => !!(e && e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden' && getComputedStyle(e).display !== 'none');
  const exact = [...document.querySelectorAll('*')].filter(e =>
    vis(e) && !e.children.length && norm(e.innerText || e.textContent) === args.label);
  if (exact.length > 1) return {{ error: '筛选入口不唯一，未猜测点击目标' }};
  let anchor = exact.length === 1 ? exact[0] : null;
  if (!anchor && args.anchor) {{
    const found = document.querySelectorAll(args.anchor);
    if (found.length === 1) anchor = found[0];
  }}
  if (!anchor && args.prefix) {{
    const roots = [...document.querySelectorAll(args.rootSelector)].filter(r =>
      vis(r) && r.querySelector('[ka^="' + args.prefix + '"]'));
    if (roots.length === 1) {{
      const currents = roots[0].querySelectorAll('.current-select');
      if (currents.length === 1) anchor = currents[0];
    }}
  }}
  if (!anchor) return null;
  return filterState(anchor, args, pathFn);
}}"#
        );
        let arg = json!({
            "rootSelector": self.root_selector,
            "prefix": self.prefix,
            "label": self.label,
            "anchor": self.anchor,
        });
        let val = page.evaluate_with_arg(&script, arg).await?;
        if val.is_null() {
            return Ok(None);
        }
        if let Some(err) = val.get("error").and_then(Value::as_str) {
            return Err(self.fail(err));
        }
        let snap: FilterSnapshot = serde_json::from_value(val)
            .map_err(|e| self.fail(&format!("筛选快照解析失败：{e}")))?;
        self.anchor = Some(snap.anchor.clone());
        self.state = Some(snap.clone());
        Ok(Some(snap))
    }

    pub fn choice<'s>(&self, state: &'s FilterSnapshot, visible_only: bool) -> Result<Option<&'s FilterOption>, KuraError> {
        let matches: Vec<&FilterOption> = state
            .options
            .iter()
            .filter(|o| self.equivalent(&o.text) && (o.visible || !visible_only))
            .collect();
        if matches.len() > 1 {
            return Err(self.fail("匹配到多个等价选项，未猜测点击目标"));
        }
        Ok(matches.first().copied())
    }

    pub fn applied(&self, state: &FilterSnapshot, page_url: &str, option: Option<&FilterOption>) -> bool {
        let resolved = option.or_else(|| {
            let matches: Vec<&FilterOption> = state
                .options
                .iter()
                .filter(|o| self.equivalent(&o.text))
                .collect();
            let visible: Vec<&FilterOption> =
                matches.iter().copied().filter(|o| o.visible).collect();
            let identifiers: HashSet<&str> = matches.iter().map(|o| o.ka.as_str()).collect();
            if visible.len() == 1 {
                Some(visible[0])
            } else if matches.len() == 1
                || (identifiers.len() == 1 && !identifiers.contains(""))
            {
                matches.first().copied()
            } else {
                None
            }
        });
        let code = option_code(self.param, self.prefix, resolved);
        if !code.is_empty() && code.bytes().all(|b| b.is_ascii_digit()) {
            let values = url_param_values(page_url, self.param);
            let matched = if self.additive {
                values.contains(&code)
            } else {
                values.len() == 1 && values.contains(&code)
            };
            return matched || (code == "0" && values.is_empty());
        }
        self.equivalent(&state.current_text)
            || state.selected_texts.iter().any(|t| self.equivalent(t))
            || resolved.map(|o| o.selected).unwrap_or(false)
    }

    async fn wait_option(&mut self, page: &dyn PageHandle, deadline: Instant) -> Result<Option<FilterOption>, KuraError> {
        loop {
            if let Some(st) = self.snapshot(page).await? {
                if let Some(opt) = self.choice(&st, true)? {
                    return Ok(Some(opt.clone()));
                }
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }

    pub async fn select(&mut self, page: &dyn PageHandle) -> Result<(), KuraError> {
        let budget = Duration::from_secs_f64((self.config.browser.timeout_seconds as f64 / 3.0).max(0.5));
        for attempt in 1..=3 {
            self.attempt = attempt;
            self.stage = "locate";
            let deadline = Instant::now() + budget;
            let state = self.snapshot(page).await?;
            let cur_url = page.url().await?;
            if let Some(st) = &state {
                if self.applied(st, &cur_url, None) {
                    return Ok(());
                }
            }
            if attempt > 1 {
                self.log(format!(
                    "{}筛选尚未就绪，正在重新展开并检查（重试 {}/2）",
                    self.label,
                    attempt - 1
                ));
            }
            let mut option = match &state {
                Some(st) => self.choice(st, true)?.cloned(),
                None => None,
            };
            if option.is_none() && state.is_some() {
                self.stage = "open";
                let anchor_sel = self.anchor.clone().unwrap_or_default();
                let center_val = page
                    .evaluate_with_arg(
                        r#"sel => {
  const e = document.querySelector(sel);
  if (!e) return null;
  e.scrollIntoView({block:'center',inline:'nearest',behavior:'instant'});
  const r = e.getBoundingClientRect();
  return { x: r.left + r.width / 2, y: r.top + r.height / 2, ok: r.width > 0 && r.height > 0 };
}"#,
                        json!(anchor_sel),
                    )
                    .await;
                let (ax, ay) = match center_val {
                    Ok(v) if v.get("ok").and_then(Value::as_bool) == Some(true) => (
                        v.get("x").and_then(Value::as_f64).unwrap_or(0.0),
                        v.get("y").and_then(Value::as_f64).unwrap_or(0.0),
                    ),
                    _ => {
                        self.last_action_error = "筛选入口在操作时移动、被遮挡或尚未就绪".into();
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        continue;
                    }
                };
                // Hover menus must be inspected before clicking: clicking an open menu can close it.
                let _ = page.hover(1.0, 1.0).await;
                if page.hover(ax, ay).await.is_err() {
                    self.last_action_error = "筛选入口在操作时移动、被遮挡或尚未就绪".into();
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
                let hover_deadline = std::cmp::min(deadline, Instant::now() + Duration::from_millis(700));
                option = self.wait_option(page, hover_deadline).await?;
                let expanded = self.state.as_ref().map(|s| s.expanded).unwrap_or(false);
                if option.is_none()
                    && !expanded
                    && page
                        .click(ax, ay, kura_types::traits::MouseButton::Left)
                        .await
                        .is_err()
                {
                    self.last_action_error = "筛选入口在点击时移动、被遮挡或尚未就绪".into();
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
            }
            if option.is_none() {
                option = self.wait_option(page, deadline).await?;
            }
            let Some(opt) = option else {
                continue;
            };
            self.stage = "select";
            let scopes = self
                .state
                .as_ref()
                .map(|s| s.scopes.clone())
                .unwrap_or_default();
            let guard_res = page
                .evaluate_with_arg(
                    r#"args => {
  const e = document.querySelector(args.path);
  if (!e) return null;
  const scopes = args.scopes.map(s => document.querySelector(s)).filter(Boolean);
  const safe = () => e.isConnected && scopes.some(s => s.isConnected && s.contains(e))
    && (!args.ka || e.closest('[ka]')?.getAttribute('ka') === args.ka)
    && (e.innerText || e.textContent || '').replace(/\s+/g,' ').trim() === args.text;
  e[Symbol.for('deliverdesk.actionGuard')] = safe;
  const token = 'kura-filter-' + Math.random().toString(36).slice(2);
  e.setAttribute('data-kura-target', token); e[Symbol.for('deliverdesk.clickTarget')] = token;
  e.addEventListener('click', event => { if (!safe()) { event.preventDefault(); event.stopImmediatePropagation(); } }, { capture: true, once: true });
  e.scrollIntoView({block:'nearest',inline:'nearest',behavior:'instant'});
  const r = e.getBoundingClientRect();
  return { token, x: r.left + r.width / 2, y: r.top + r.height / 2, ok: r.width > 0 && r.height > 0 };
}"#,
                    json!({
                        "path": opt.path,
                        "scopes": scopes,
                        "ka": opt.ka,
                        "text": opt.text,
                    }),
                )
                .await?;
            if guard_res.get("ok").and_then(Value::as_bool) != Some(true) {
                return Err(self.fail("目标筛选选项不可点击或已变化"));
            }
            let target_token = guard_res
                .get("token")
                .and_then(Value::as_str)
                .unwrap_or("");
            let tx = guard_res.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let ty = guard_res.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            page.click_guarded(target_token, tx, ty).await?;

            self.stage = "verify";
            let verify_deadline = Instant::now() + Duration::from_secs(self.config.browser.timeout_seconds as u64);
            loop {
                let st = self.snapshot(page).await?;
                let cur_url = page.url().await?;
                if let Some(snap) = st {
                    if self.applied(&snap, &cur_url, Some(&opt)) {
                        if attempt > 1 || opt.text != self.value {
                            self.log(format!(
                                "已确认{}“{}”生效（网页选项：{}）",
                                self.label, self.value, opt.text
                            ));
                        }
                        return Ok(());
                    }
                }
                if Instant::now() >= verify_deadline {
                    return Err(self.fail("点击后无法确认筛选生效"));
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        }
        let expanded = self.state.as_ref().map(|s| s.expanded).unwrap_or(false);
        let reason = if !expanded {
            "菜单未展开或选项尚未加载"
        } else {
            self.stage = "options";
            "当前菜单没有对应选项"
        };
        Err(self.fail(reason))
    }
}

/// BOSS's native `公司规模` multi-select is a union; verify the exact complete set of URL codes.
pub async fn select_company_sizes(
    page: &dyn PageHandle,
    value: &str,
    config: &Config,
) -> Result<(), KuraError> {
    let values = company_sizes(value)?;
    if values.is_empty() {
        return Err(KuraError::Config(
            "请至少选择一个公司规模，或选择不限".to_string(),
        ));
    }
    let (param, prefix) = filter_params("公司规模");
    let mut first = BossFilterPicker::new("公司规模", &values[0], config, true);
    let initial_state = first.snapshot(page).await?;

    let compute_codes = |snapshot: Option<&FilterSnapshot>| -> Option<HashSet<String>> {
        let snap = snapshot?;
        let mut out = HashSet::new();
        for item in &values {
            let key = filter_value("公司规模", item);
            let ids: HashSet<String> = snap
                .options
                .iter()
                .filter(|o| filter_value("公司规模", &o.text) == key)
                .map(|o| option_code(param, prefix, Some(o)))
                .collect();
            if ids.len() != 1 || ids.contains("") {
                return None;
            }
            out.extend(ids);
        }
        Some(out)
    };

    let selected_codes = |url: &str| -> HashSet<String> {
        url_param_values(url, param)
            .into_iter()
            .filter(|v| !v.is_empty() && v != "0")
            .collect()
    };

    let cur_url = page.url().await?;
    if let Some(desired) = compute_codes(initial_state.as_ref()) {
        let desired_nonzero: HashSet<String> = desired
            .iter()
            .filter(|v| v.as_str() != "0")
            .cloned()
            .collect();
        if selected_codes(&cur_url) == desired_nonzero {
            return Ok(());
        }
    }

    if !selected_codes(&cur_url).is_empty() {
        let mut reset = BossFilterPicker::new("公司规模", "不限", config, false);
        reset.select(page).await?;
    }

    for item in &values {
        let mut picker = BossFilterPicker::new("公司规模", item, config, true);
        picker.select(page).await?;
    }

    let final_state = first.snapshot(page).await?;
    let final_url = page.url().await?;
    let Some(desired) = compute_codes(final_state.as_ref()) else {
        return Err(first.fail("公司规模多选未全部生效，未放宽所选范围"));
    };
    let desired_nonzero: HashSet<String> = desired
        .iter()
        .filter(|v| v.as_str() != "0")
        .cloned()
        .collect();
    if selected_codes(&final_url) != desired_nonzero {
        return Err(first.fail("公司规模多选未全部生效，未放宽所选范围"));
    }
    first.log(format!(
        "已确认公司规模：{}（符合任一规模）",
        values.join("、")
    ));
    let _ = LinkedList::<()>::new(); // keep module self-contained
    Ok(())
}
