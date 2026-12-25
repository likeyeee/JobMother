//! Shared passive CDP `Network.*` capture multiplexer across all 6 recruitment platforms.

use kura_types::traits::CaptureEvent;
use serde_json::{json, Value};

use crate::captures::{
    BossCapture, CaptureAction, Job51Capture, Job58Capture, Job58ImCapture, LiepinListCapture,
    YupaoCapture, ZhaopinListCapture,
};
use crate::tim_reader::TimCredentials;

/// Normalized capture channel identifiers accepted by `PageHandle::{reset_capture, read_capture}`.
pub fn normalize_channel(channel: &str) -> &str {
    let trimmed = channel.trim();
    if trimmed.eq_ignore_ascii_case("boss") {
        "boss"
    } else if trimmed.eq_ignore_ascii_case("zhaopin")
        || trimmed.eq_ignore_ascii_case("zhaopin_list")
        || trimmed.eq_ignore_ascii_case("zhaopinlist")
    {
        "zhaopin"
    } else if trimmed.eq_ignore_ascii_case("liepin")
        || trimmed.eq_ignore_ascii_case("liepin_list")
        || trimmed.eq_ignore_ascii_case("liepinlist")
    {
        "liepin"
    } else if trimmed.eq_ignore_ascii_case("job51")
        || trimmed.eq_ignore_ascii_case("job51_capture")
        || trimmed.eq_ignore_ascii_case("job51capture")
    {
        "job51"
    } else if trimmed.eq_ignore_ascii_case("job58")
        || trimmed.eq_ignore_ascii_case("job58_capture")
        || trimmed.eq_ignore_ascii_case("job58capture")
    {
        "job58"
    } else if trimmed.eq_ignore_ascii_case("job58_im") || trimmed.eq_ignore_ascii_case("job58im") {
        "job58_im"
    } else if trimmed.eq_ignore_ascii_case("yupao")
        || trimmed.eq_ignore_ascii_case("yupao_capture")
        || trimmed.eq_ignore_ascii_case("yupaocapture")
    {
        "yupao"
    } else {
        trimmed
    }
}

/// Holds the active passive capture state machines for one browser page/tab.
#[derive(Debug, Default)]
pub struct CaptureHub {
    pub boss: BossCapture,
    pub zhaopin: ZhaopinListCapture,
    pub liepin: LiepinListCapture,
    pub job51: Job51Capture,
    pub job58: Job58Capture,
    pub job58_im: Job58ImCapture,
    pub yupao: YupaoCapture,
    active_channel: Option<String>,
    /// In-process credentials extracted from Yupao's `getImToken` response.
    pub yupao_credentials: Option<TimCredentials>,
}

impl CaptureHub {
    pub fn active_channel(&self) -> Option<&str> {
        self.active_channel.as_deref()
    }

    pub fn reset(&mut self, channel: &str, current_url: &str, frame_id: String) -> bool {
        let ch = normalize_channel(channel);
        let ok = match ch {
            "boss" => {
                self.boss.start(frame_id);
                true
            }
            "zhaopin" => self.zhaopin.start(current_url, frame_id),
            "liepin" => self.liepin.start(current_url, frame_id),
            "job51" => self.job51.start(current_url, frame_id),
            "job58" => self.job58.start(current_url, frame_id),
            "job58_im" => self.job58_im.start(current_url, frame_id),
            "yupao" => self.yupao.start(current_url, frame_id),
            _ => false,
        };
        if ok {
            self.active_channel = Some(ch.to_string());
        }
        ok
    }

    pub fn stop(&mut self, channel: &str) {
        let ch = normalize_channel(channel);
        match ch {
            "boss" => self.boss.stop(),
            "zhaopin" => self.zhaopin.stop(),
            "liepin" => self.liepin.stop(),
            "job51" => self.job51.stop(),
            "job58" => self.job58.stop(),
            "job58_im" => self.job58_im.stop(),
            "yupao" => self.yupao.stop(),
            _ => {}
        }
        if self.active_channel.as_deref() == Some(ch) {
            self.active_channel = None;
        }
    }

    pub fn stop_all(&mut self) {
        self.boss.stop();
        self.zhaopin.stop();
        self.liepin.stop();
        self.job51.stop();
        self.job58.stop();
        self.job58_im.stop();
        self.yupao.stop();
        self.active_channel = None;
        self.yupao_credentials = None;
    }

    /// Notify capture state machines of a main-frame navigation.
    pub fn on_navigation(&mut self, url: &str, in_place: bool) {
        let Some(ch) = self.active_channel.clone() else {
            return;
        };
        match ch.as_str() {
            "zhaopin" => {
                if crate::captures::zhaopin_list_page(url).is_some() {
                    self.zhaopin.reset();
                } else {
                    self.zhaopin.stop();
                    self.active_channel = None;
                }
            }
            "liepin" => {
                if in_place && !crate::captures::liepin_page_url(url, true) {
                    self.liepin.stop();
                    self.active_channel = None;
                } else if !in_place {
                    if url == "about:blank" || crate::captures::liepin_page_url(url, false) {
                        self.liepin.reset();
                    } else {
                        self.liepin.stop();
                        self.active_channel = None;
                    }
                }
            }
            "job51" if !in_place => {
                if crate::captures::job51_site(url) {
                    self.job51.reset();
                } else {
                    self.job51.stop();
                    self.active_channel = None;
                }
            }
            "job58" if !in_place => {
                if crate::captures::job58_site(url) {
                    self.job58.reset();
                } else {
                    self.job58.stop();
                    self.active_channel = None;
                }
            }
            "job58_im" if !in_place => {
                if crate::captures::job58_site(url) {
                    self.job58_im.reset();
                } else {
                    self.job58_im.stop();
                    self.active_channel = None;
                }
            }
            "yupao" if !in_place => {
                if crate::captures::yupao_site(url) {
                    self.yupao.reset();
                } else {
                    self.yupao.stop();
                    self.active_channel = None;
                }
            }
            _ => {}
        }
    }

    /// Feed one CDP `Network.*` event into the active channel state machine.
    pub fn on_cdp_event(&mut self, method: &str, event: &Value, current_url: &str) -> Vec<(String, CaptureAction)> {
        let mut actions = Vec::new();
        let Some(ch) = self.active_channel.clone() else {
            return actions;
        };
        let action = match ch.as_str() {
            "boss" => self.boss.on_event(method, event),
            "zhaopin" => self.zhaopin.on_event(method, event, current_url),
            "liepin" => self.liepin.on_event(method, event, current_url),
            "job51" => self.job51.on_event(method, event, current_url),
            "job58" => self.job58.on_event(method, event, current_url),
            "job58_im" => self.job58_im.on_event(method, event, current_url),
            "yupao" => self.yupao.on_event(method, event, current_url),
            _ => CaptureAction::None,
        };
        if !matches!(action, CaptureAction::None) {
            actions.push((ch, action));
        }
        actions
    }

    pub fn finish_post_data(&mut self, channel: &str, request_id: &str, post_data: &str, current_url: &str) {
        match normalize_channel(channel) {
            "liepin" => self.liepin.finish_post_data(request_id, post_data, current_url),
            "job51" => self.job51.finish_post_data(request_id, post_data),
            "yupao" => self.yupao.finish_post_data(request_id, post_data),
            _ => {}
        }
    }

    pub fn finish_body(
        &mut self,
        channel: &str,
        request_id: &str,
        body: &str,
        base64_encoded: bool,
        current_url: &str,
    ) {
        match normalize_channel(channel) {
            "boss" => self.boss.finish_body(request_id, body, base64_encoded),
            "zhaopin" => self
                .zhaopin
                .finish_body(request_id, body, base64_encoded, current_url),
            "liepin" => self
                .liepin
                .finish_body(request_id, body, base64_encoded, current_url),
            "job51" => self.job51.finish_body(request_id, body, base64_encoded),
            "job58" => self.job58.finish_body(request_id, body, base64_encoded),
            "job58_im" => self.job58_im.finish_body(request_id, body, base64_encoded),
            "yupao" => {
                self.yupao.finish_body(request_id, body, base64_encoded);
                if let Some(creds) = self.yupao.take_credentials() {
                    self.yupao_credentials = Some(creds);
                }
            }
            _ => {}
        }
    }

    /// Project the current capture state as `Vec<CaptureEvent>` matching `PageHandle::read_capture`.
    pub fn read(&self, channel: &str, after_seq: u64, current_url: &str) -> Vec<CaptureEvent> {
        match normalize_channel(channel) {
            "boss" => self
                .boss
                .signals
                .iter()
                .filter(|s| s.seq > after_seq)
                .map(|s| CaptureEvent {
                    seq: s.seq,
                    req: 0,
                    doc: 0,
                    kind: "risk".into(),
                    payload: serde_json::to_value(s).unwrap_or(Value::Null),
                })
                .collect(),
            "zhaopin" => {
                let rows = self.zhaopin.rows(current_url, current_url);
                if rows.is_empty() {
                    Vec::new()
                } else {
                    vec![CaptureEvent {
                        seq: 1,
                        req: 0,
                        doc: 0,
                        kind: "rows".into(),
                        payload: serde_json::to_value(rows).unwrap_or(Value::Null),
                    }]
                }
            }
            "liepin" => match self.liepin.read(after_seq, current_url) {
                Some(res) => vec![CaptureEvent {
                    seq: res.seq,
                    req: res.reqs,
                    doc: res.doc,
                    kind: "liepin_list".into(),
                    payload: serde_json::to_value(res).unwrap_or(Value::Null),
                }],
                None => Vec::new(),
            },
            "job51" => {
                let mut out = Vec::new();
                if let Some(rows) = self.job51.rows(if after_seq > 0 { Some(after_seq) } else { None }) {
                    let seq = rows.get("seq").and_then(Value::as_u64).unwrap_or(0);
                    out.push(CaptureEvent {
                        seq,
                        req: 0,
                        doc: 0,
                        kind: "search".into(),
                        payload: rows,
                    });
                }
                let results = self.job51.results();
                if !results.applies.is_empty() || !results.checks.is_empty() {
                    let max_seq = results
                        .applies
                        .iter()
                        .map(|a| a.seq)
                        .chain(results.checks.iter().map(|c| c.seq))
                        .max()
                        .unwrap_or(0);
                    if max_seq > after_seq {
                        out.push(CaptureEvent {
                            seq: max_seq,
                            req: 0,
                            doc: 0,
                            kind: "apply_results".into(),
                            payload: serde_json::to_value(results).unwrap_or(Value::Null),
                        });
                    }
                }
                out
            }
            "job58" => self
                .job58
                .results()
                .into_iter()
                .filter(|e| e.seq > after_seq)
                .map(|e| CaptureEvent {
                    seq: e.seq,
                    req: 0,
                    doc: 0,
                    kind: e.kind.clone(),
                    payload: serde_json::to_value(e).unwrap_or(Value::Null),
                })
                .collect(),
            "job58_im" => {
                let val = self.job58_im.read(after_seq);
                let seq = val.get("seq").and_then(Value::as_u64).unwrap_or(0);
                let req = val.get("reqs").and_then(Value::as_u64).unwrap_or(0);
                let doc = val.get("doc").and_then(Value::as_u64).unwrap_or(0);
                vec![CaptureEvent {
                    seq,
                    req,
                    doc,
                    kind: "job58_im".into(),
                    payload: val,
                }]
            }
            "yupao" => {
                let val = self.yupao.read(after_seq);
                let seq = val.get("seq").and_then(Value::as_u64).unwrap_or(0);
                vec![CaptureEvent {
                    seq,
                    req: 0,
                    doc: 0,
                    kind: "yupao".into(),
                    payload: val,
                }]
            }
            _ => vec![CaptureEvent {
                seq: 0,
                req: 0,
                doc: 0,
                kind: "unsupported".into(),
                payload: json!({}),
            }],
        }
    }
}
