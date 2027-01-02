// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use super::subscription::DesktopSubscription;
use super::theme::DesktopThemeSnapshot;
use super::value::DesktopValue;

pub const MAX_QUEUE_CAPACITY: usize = 32;
pub const FAULT_QUARANTINE_LIMIT: usize = 3;
pub const FAULT_QUARANTINE_WINDOW_MS: u64 = 30_000;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CorrelationId {
    pub id: String,
    pub generation: u64,
    pub key: String,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopClock {
    pub unix_s: i64,
    pub time: String,
    pub weekday: String,
    pub date: String,
    pub timezone: Option<String>,
}

impl DesktopClock {
    #[must_use]
    pub fn to_value(&self) -> DesktopValue {
        let mut map = BTreeMap::new();
        map.insert(
            "unix_s".to_owned(),
            DesktopValue::Number(self.unix_s as f64),
        );
        map.insert("time".to_owned(), DesktopValue::String(self.time.clone()));
        map.insert(
            "weekday".to_owned(),
            DesktopValue::String(self.weekday.clone()),
        );
        map.insert("date".to_owned(), DesktopValue::String(self.date.clone()));
        if let Some(tz) = &self.timezone {
            map.insert("timezone".to_owned(), DesktopValue::String(tz.clone()));
        }
        DesktopValue::Record(map)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DesktopContext {
    pub clock: DesktopClock,
    pub theme: DesktopThemeSnapshot,
    pub settings: BTreeMap<String, DesktopValue>,
    pub bounds: [f32; 4],
    pub scale: f32,
    pub locale: String,
    pub permissions: BTreeMap<String, String>,
    pub snapshots: BTreeMap<String, DesktopValue>,
}

impl DesktopContext {
    #[must_use]
    pub fn to_value(&self) -> DesktopValue {
        let mut map = BTreeMap::new();
        map.insert("clock".to_owned(), self.clock.to_value());
        map.insert("theme".to_owned(), self.theme.to_value());
        map.insert(
            "settings".to_owned(),
            DesktopValue::Record(self.settings.clone()),
        );
        map.insert(
            "bounds".to_owned(),
            DesktopValue::Array(
                self.bounds
                    .into_iter()
                    .map(|n| DesktopValue::Number(f64::from(n)))
                    .collect(),
            ),
        );
        map.insert(
            "scale".to_owned(),
            DesktopValue::Number(f64::from(self.scale)),
        );
        map.insert(
            "locale".to_owned(),
            DesktopValue::String(self.locale.clone()),
        );
        map.insert(
            "permissions".to_owned(),
            DesktopValue::Record(
                self.permissions
                    .iter()
                    .map(|(k, v)| (k.clone(), DesktopValue::String(v.clone())))
                    .collect(),
            ),
        );
        map.insert(
            "snapshots".to_owned(),
            DesktopValue::Record(self.snapshots.clone()),
        );
        DesktopValue::Record(map)
    }

    #[must_use]
    pub fn changed_fields(&self, next: &Self) -> Vec<String> {
        let mut changed = Vec::new();
        if self.theme != next.theme {
            changed.push("theme".to_owned());
        }
        if self.bounds != next.bounds {
            changed.push("bounds".to_owned());
        }
        if (self.scale - next.scale).abs() > f32::EPSILON {
            changed.push("scale".to_owned());
        }
        if self.locale != next.locale {
            changed.push("locale".to_owned());
        }
        if self.settings != next.settings {
            changed.push("settings".to_owned());
        }
        if self.permissions != next.permissions {
            changed.push("permissions".to_owned());
        }
        if self.clock.timezone != next.clock.timezone {
            changed.push("timezone".to_owned());
        }
        changed
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReconciledSubscription {
    pub subscription: DesktopSubscription,
    pub revision: u64,
    pub anchor_ms: u64,
    pub next_due_ms: u64,
    pub tick_index: u64,
    pub last_frame_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OneShotTimer {
    pub key: String,
    pub tag: String,
    pub revision: u64,
    pub deadline_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveRequest {
    pub correlation: CorrelationId,
    pub tag: String,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum QueuedEvent {
    WallClockTick {
        key: String,
        revision: u64,
        clock: DesktopClock,
    },
    EveryTick {
        key: String,
        revision: u64,
        now_ms: u64,
    },
    FrameSample {
        key: String,
        revision: u64,
        now_ms: u64,
    },
    ServiceSample {
        key: String,
        revision: u64,
        source: String,
        value: DesktopValue,
        available: bool,
        sample_ms: u64,
    },
    PointerMove {
        key: String,
        revision: u64,
        x: f32,
        y: f32,
    },
    PointerDiscrete {
        key: String,
        revision: u64,
        kind: &'static str,
        x: f32,
        y: f32,
    },
    Activate {
        node_key: String,
        tag: String,
    },
    Change {
        node_key: String,
        tag: String,
        include: Option<String>,
        value: DesktopValue,
    },
    IpcReceive {
        rule: String,
        args: Vec<DesktopValue>,
    },
    ContextRefresh {
        context: Box<DesktopContext>,
    },
    OneShot {
        key: String,
        revision: u64,
        tag: String,
    },
    EffectResult {
        correlation: CorrelationId,
        ok: bool,
        value: Option<DesktopValue>,
        error: Option<String>,
    },
}

impl QueuedEvent {
    #[must_use]
    pub fn replaceable_key(&self) -> Option<String> {
        match self {
            Self::FrameSample { key, .. } => Some(format!("frame:{key}")),
            Self::ServiceSample { key, .. } => Some(format!("service:{key}")),
            Self::PointerMove { key, .. } => Some(format!("pointer_move:{key}")),
            Self::ContextRefresh { .. } => Some("context_refresh".to_owned()),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_discrete_release(&self) -> bool {
        matches!(
            self,
            Self::PointerDiscrete {
                kind: "release" | "leave" | "cancel",
                ..
            }
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TurnOutcome {
    pub generation: u64,
    pub revision: u64,
    pub emitted_effects: Vec<super::effect::DesktopEffect>,
    pub scene_changed: bool,
}
