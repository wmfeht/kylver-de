// SPDX-License-Identifier: MIT

use std::collections::HashSet;

use super::scene_paint::RecordView;
use super::value::DesktopValue;
use crate::ext_manifest::{DesktopPermissionTable, DesktopRuleKind};

pub const WALL_CLOCK_STEPS_MS: &[u64] = &[1_000, 60_000, 3_600_000];
pub const MIN_EVERY_MS: u64 = 1_000;
pub const MIN_AFTER_MS: u64 = 50;
pub const MAX_TIMER_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
pub const MAX_LIVE_TIMERS: usize = 8;
pub const MAX_FRAME_HZ: u32 = 60;
pub const NORMAL_FRAME_HZ_CAP: u32 = 30;
pub const MAX_FRAME_DT_MS: u64 = 50;

const ALLOWED_SERVICE_SOURCES: &[&str] = &["system.cpu", "power.battery", "media.now_playing"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FramePurpose {
    Decorative,
    Simulation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PointerEventKind {
    Enter,
    Leave,
    Move,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DesktopSubscription {
    WallClock {
        key: String,
        step_ms: u64,
        tag: String,
    },
    Every {
        key: String,
        interval_ms: u64,
        tag: String,
    },
    Frames {
        key: String,
        max_hz: u32,
        purpose: FramePurpose,
        tag: String,
    },
    Service {
        key: String,
        source: String,
        tag: String,
    },
    Pointer {
        key: String,
        node: String,
        events: Vec<PointerEventKind>,
        tag: String,
    },
    IpcReceive {
        key: String,
        rule: String,
        tag: String,
    },
    ContextChanged {
        key: String,
        fields: Vec<String>,
        tag: String,
    },
}

impl DesktopSubscription {
    #[must_use]
    pub fn key(&self) -> &str {
        match self {
            Self::WallClock { key, .. }
            | Self::Every { key, .. }
            | Self::Frames { key, .. }
            | Self::Service { key, .. }
            | Self::Pointer { key, .. }
            | Self::IpcReceive { key, .. }
            | Self::ContextChanged { key, .. } => key,
        }
    }

    #[must_use]
    pub const fn is_timer(&self) -> bool {
        matches!(self, Self::WallClock { .. } | Self::Every { .. })
    }
}

struct SubListTracker {
    seen_keys: HashSet<String>,
    frame_subs: usize,
    timer_subs: usize,
}

impl SubListTracker {
    fn new() -> Self {
        Self {
            seen_keys: HashSet::new(),
            frame_subs: 0,
            timer_subs: 0,
        }
    }

    fn record(&mut self, sub: &DesktopSubscription, path: &str) -> Result<(), String> {
        if !self.seen_keys.insert(sub.key().to_owned()) {
            return Err(format!(
                "{path}.key: duplicate subscription key '{}'",
                sub.key()
            ));
        }
        if matches!(sub, DesktopSubscription::Frames { .. }) {
            self.frame_subs += 1;
            if self.frame_subs > 1 {
                return Err(format!("{path}: at most one frame subscription is allowed"));
            }
        }
        if sub.is_timer() {
            self.timer_subs += 1;
            if self.timer_subs > MAX_LIVE_TIMERS {
                return Err(format!(
                    "{path}: exceeded maximum live timers ({MAX_LIVE_TIMERS})"
                ));
            }
        }
        Ok(())
    }
}

pub fn parse_subscriptions(
    value: &DesktopValue,
    permissions: Option<&DesktopPermissionTable>,
) -> Result<Vec<DesktopSubscription>, String> {
    let items = match value {
        DesktopValue::Array(arr) => arr.as_slice(),
        DesktopValue::Record(map) if map.is_empty() => return Ok(Vec::new()),
        _ => return Err("subscriptions: expected array of subscription descriptors".to_owned()),
    };
    let mut out = Vec::with_capacity(items.len());
    let mut tracker = SubListTracker::new();
    for (idx, item) in items.iter().enumerate() {
        let path = format!("subscriptions[{idx}]");
        let sub = parse_one_subscription(item, &path, permissions)?;
        tracker.record(&sub, &path)?;
        out.push(sub);
    }
    Ok(out)
}

struct SubParser<'a> {
    rec: RecordView<'a>,
    permissions: &'a DesktopPermissionTable,
}

impl<'a> SubParser<'a> {
    fn key_tag(&self) -> Result<(String, String), String> {
        Ok((
            self.rec.req_non_empty("key")?,
            self.rec.req_non_empty("tag")?,
        ))
    }

    fn wall_clock(&self) -> Result<DesktopSubscription, String> {
        let (key, tag) = self.key_tag()?;
        let step_ms = req_u64(self.rec, "step_ms")?;
        if !WALL_CLOCK_STEPS_MS.contains(&step_ms) {
            return Err(format!(
                "{}.step_ms: unsupported step {step_ms} (allowed: 1000, 60000, 3600000)",
                self.rec.path
            ));
        }
        Ok(DesktopSubscription::WallClock { key, step_ms, tag })
    }

    fn every(&self) -> Result<DesktopSubscription, String> {
        let (key, tag) = self.key_tag()?;
        let interval_ms = req_u64(self.rec, "interval_ms")?;
        if !(MIN_EVERY_MS..=MAX_TIMER_MS).contains(&interval_ms) {
            return Err(format!(
                "{}.interval_ms: must be in {MIN_EVERY_MS}..={MAX_TIMER_MS}, got {interval_ms}",
                self.rec.path
            ));
        }
        Ok(DesktopSubscription::Every {
            key,
            interval_ms,
            tag,
        })
    }

    fn frames(&self) -> Result<DesktopSubscription, String> {
        let (key, tag) = self.key_tag()?;
        let hz = req_u64(self.rec, "max_hz")?;
        if hz == 0 || hz > u64::from(MAX_FRAME_HZ) {
            return Err(format!(
                "{}.max_hz: must be in 1..={MAX_FRAME_HZ}, got {hz}",
                self.rec.path
            ));
        }
        let purpose = match self.rec.opt_str("purpose")? {
            None | Some("decorative") => FramePurpose::Decorative,
            Some("simulation") => FramePurpose::Simulation,
            Some(other) => {
                return Err(format!(
                    "{}.purpose: invalid value '{other}'",
                    self.rec.path
                ));
            }
        };
        Ok(DesktopSubscription::Frames {
            key,
            max_hz: hz as u32,
            purpose,
            tag,
        })
    }

    fn service(&self) -> Result<DesktopSubscription, String> {
        let (key, tag) = self.key_tag()?;
        let source = self.rec.req_non_empty("source")?;
        if !ALLOWED_SERVICE_SOURCES.contains(&source.as_str()) {
            return Err(format!(
                "{}.source: unsupported service '{source}'",
                self.rec.path
            ));
        }
        if !self.permissions.allows_service(&source) {
            return Err(format!(
                "{}.source: service '{source}' is not declared in manifest permissions",
                self.rec.path
            ));
        }
        Ok(DesktopSubscription::Service { key, source, tag })
    }

    fn pointer(&self) -> Result<DesktopSubscription, String> {
        let (key, tag) = self.key_tag()?;
        let node = self.rec.req_non_empty("node")?;
        let events = parse_pointer_events(self.rec)?;
        Ok(DesktopSubscription::Pointer {
            key,
            node,
            events,
            tag,
        })
    }

    fn ipc_receive(&self) -> Result<DesktopSubscription, String> {
        let (key, tag) = self.key_tag()?;
        let rule = self.rec.req_non_empty("rule")?;
        let valid = self
            .permissions
            .get(&rule)
            .is_some_and(|entry| entry.descriptor.kind() == DesktopRuleKind::IpcReceive);
        if !valid {
            return Err(format!(
                "{}.rule: undeclared ipc.receive rule '{rule}'",
                self.rec.path
            ));
        }
        Ok(DesktopSubscription::IpcReceive { key, rule, tag })
    }

    fn context_changed(&self) -> Result<DesktopSubscription, String> {
        let (key, tag) = self.key_tag()?;
        let fields_val = self.rec.req("fields")?;
        let fields = parse_string_list(fields_val, &format!("{}.fields", self.rec.path))?;
        if fields.is_empty() {
            return Err(format!("{}.fields: must not be empty", self.rec.path));
        }
        Ok(DesktopSubscription::ContextChanged { key, fields, tag })
    }
}

fn parse_one_subscription(
    value: &DesktopValue,
    path: &str,
    permissions: Option<&DesktopPermissionTable>,
) -> Result<DesktopSubscription, String> {
    let rec = RecordView::from_value(value, path)?;
    let kind = rec.req_str("kind")?;
    let deny_all = DesktopPermissionTable::default();
    let p = SubParser {
        rec,
        permissions: permissions.unwrap_or(&deny_all),
    };
    match kind {
        "wall_clock" => p.wall_clock(),
        "every" => p.every(),
        "frames" => p.frames(),
        "service" => p.service(),
        "pointer" => p.pointer(),
        "ipc.receive" => p.ipc_receive(),
        "context_changed" => p.context_changed(),
        other => Err(format!(
            "{path}.kind: unsupported subscription kind '{other}'"
        )),
    }
}

fn parse_pointer_events(rec: RecordView<'_>) -> Result<Vec<PointerEventKind>, String> {
    let Some(val) = rec.opt("events") else {
        return Ok(vec![PointerEventKind::Enter, PointerEventKind::Leave]);
    };
    let items = match val {
        DesktopValue::Array(arr) => arr.as_slice(),
        DesktopValue::Record(r) if r.is_empty() => return Ok(Vec::new()),
        _ => return Err(format!("{}.events: expected array", rec.path)),
    };
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let ev = match item.as_str() {
            Some("enter") => PointerEventKind::Enter,
            Some("leave") => PointerEventKind::Leave,
            Some("move") => PointerEventKind::Move,
            _ => {
                return Err(format!(
                    "{}.events[{i}]: expected enter, leave, or move",
                    rec.path
                ));
            }
        };
        if !out.contains(&ev) {
            out.push(ev);
        }
    }
    Ok(out)
}

fn parse_string_list(value: &DesktopValue, path: &str) -> Result<Vec<String>, String> {
    let items = value
        .as_array()
        .ok_or_else(|| format!("{path}: expected array of strings"))?;
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let s = item
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("{path}[{i}]: expected non-empty string"))?;
        out.push(s.to_owned());
    }
    Ok(out)
}

fn is_non_neg_int(n: f64) -> bool {
    n.is_finite() && n.fract() == 0.0 && n >= 0.0
}

pub(super) fn req_u64(rec: RecordView<'_>, key: &str) -> Result<u64, String> {
    let n = rec
        .req(key)?
        .as_f64()
        .filter(|v| is_non_neg_int(*v))
        .ok_or_else(|| format!("{}.{key}: expected non-negative integer", rec.path))?;
    Ok(n as u64)
}
