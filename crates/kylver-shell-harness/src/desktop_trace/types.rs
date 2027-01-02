// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_luau::desktop::DesktopValue;
use serde::{Deserialize, Serialize};

pub const TRACE_FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackStopReason {
    Active,
    Completed,
    Retargeted,
    Removed,
    ReducedMotion,
    Frozen,
    UnsafeTransition,
}

impl TrackStopReason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Completed => "completed",
            Self::Retargeted => "retargeted",
            Self::Removed => "removed",
            Self::ReducedMotion => "reduced_motion",
            Self::Frozen => "frozen",
            Self::UnsafeTransition => "unsafe_transition",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraceThemeConfig {
    pub preset: String,
    pub is_light: bool,
    pub sans: String,
    pub mono: String,
    pub base_size: f32,
    pub roundness: f32,
    pub animations_enabled: bool,
}

impl Default for TraceThemeConfig {
    fn default() -> Self {
        Self {
            preset: "kylver-dark".to_owned(),
            is_light: false,
            sans: "Inter".to_owned(),
            mono: "FiraCode Nerd Font".to_owned(),
            base_size: 12.0,
            roundness: 1.0,
            animations_enabled: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TraceEvent {
    WallClockTick {
        at_ms: u64,
        unix_s: i64,
        time: String,
        weekday: String,
        date: String,
    },
    EveryTick {
        at_ms: u64,
        key: String,
    },
    Activate {
        at_ms: u64,
        node_key: String,
        tag: String,
    },
    ServiceSample {
        at_ms: u64,
        key: String,
        source: String,
        available: bool,
        value: DesktopValue,
    },
    ContextRefresh {
        at_ms: u64,
        #[serde(default)]
        theme: Option<TraceThemeConfig>,
        #[serde(default)]
        bounds: Option<[f32; 4]>,
        #[serde(default)]
        scale: Option<f32>,
    },
    AdvanceTime {
        at_ms: u64,
    },
}

impl TraceEvent {
    #[must_use]
    pub const fn at_ms(&self) -> u64 {
        match self {
            Self::WallClockTick { at_ms, .. }
            | Self::EveryTick { at_ms, .. }
            | Self::Activate { at_ms, .. }
            | Self::ServiceSample { at_ms, .. }
            | Self::ContextRefresh { at_ms, .. }
            | Self::AdvanceTime { at_ms } => *at_ms,
        }
    }

    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::WallClockTick { .. } => "wall_clock_tick",
            Self::EveryTick { .. } => "every_tick",
            Self::Activate { .. } => "activate",
            Self::ServiceSample { .. } => "service_sample",
            Self::ContextRefresh { .. } => "context_refresh",
            Self::AdvanceTime { .. } => "advance_time",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraceTrackSnapshot {
    pub node_key: String,
    pub field: String,
    pub current: String,
    pub target: String,
    pub deadline_ms: Option<u64>,
    pub stop_reason: TrackStopReason,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraceStepRecord {
    pub seq: u64,
    pub at_ms: u64,
    pub event_kind: String,
    pub changed_properties: Vec<String>,
    pub model: DesktopValue,
    pub emitted_effects: Vec<String>,
    pub blocked_effects: Vec<String>,
    pub live_timers: usize,
    pub subscriptions: Vec<String>,
    pub tracks: Vec<TraceTrackSnapshot>,
    pub skipped_samples: u64,
    pub next_deadline_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopTrace {
    pub version: u32,
    pub plugin_id: String,
    pub initial_unix_s: i64,
    #[serde(default)]
    pub timezone: String,
    pub locale: String,
    pub bounds: [f32; 4],
    pub scale: f32,
    pub theme: TraceThemeConfig,
    #[serde(default)]
    pub settings: BTreeMap<String, DesktopValue>,
    #[serde(default)]
    pub initial_snapshots: BTreeMap<String, DesktopValue>,
    #[serde(default)]
    pub events: Vec<TraceEvent>,
    #[serde(default)]
    pub steps: Vec<TraceStepRecord>,
    #[serde(default)]
    pub blocked_external_effects: Vec<String>,
}

impl Default for DesktopTrace {
    fn default() -> Self {
        Self {
            version: TRACE_FORMAT_VERSION,
            plugin_id: String::new(),
            initial_unix_s: 0,
            timezone: "UTC".to_owned(),
            locale: "en-US".to_owned(),
            bounds: [0.0, 0.0, 320.0, 320.0],
            scale: 1.0,
            theme: TraceThemeConfig::default(),
            settings: BTreeMap::new(),
            initial_snapshots: BTreeMap::new(),
            events: Vec::new(),
            steps: Vec::new(),
            blocked_external_effects: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraceReplayReport {
    pub plugin_id: String,
    pub initial_model: DesktopValue,
    pub steps: Vec<TraceStepRecord>,
    pub blocked_external_effects: Vec<String>,
    pub final_live_timers: usize,
    pub final_subscriptions: Vec<String>,
    pub final_tracks: Vec<TraceTrackSnapshot>,
    pub final_scene_texts: BTreeMap<String, String>,
    pub final_scene_buttons: BTreeMap<String, String>,
}
