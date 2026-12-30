// SPDX-License-Identifier: MIT

use kylver_services::{OsdConfig, ShellSnapshot};
use serde_json::{Value, json};

use super::sync::DomainTrackers;

pub const NIGHT_LIGHT_MIN_K: u32 = 1700;
pub const NIGHT_LIGHT_MAX_K: u32 = 6500;
pub const EXIT_ANIMATION_MS: u64 = 180;
pub const IDENTIFY_DEFAULT_TIMEOUT_MS: u32 = 4_000;
const IDENTIFY_MIN_TIMEOUT_MS: u32 = 500;
const IDENTIFY_MAX_TIMEOUT_MS: u32 = 10_000;
const MAX_PAYLOAD_TIMEOUT_MS: u64 = 30_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OsdIcon {
    #[default]
    Volume,
    Mic,
    Brightness,
    KeyboardBrightness,
    KeyboardLayout,
    CapsLock,
    NumLock,
    PowerSaver,
    PowerBalanced,
    PowerPerformance,
    PowerProfile,
    NightLight,
    Display,
    AudioOutput,
    Headphones,
    Media,
    MediaPlay,
    MediaPause,
    MediaNext,
    MediaPrevious,
    Power,
}

impl OsdIcon {
    #[must_use]
    pub fn from_key(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "volume" | "volume-low" | "volume-medium" | "volume-high" | "volume-muted"
            | "volume-mute" | "muted" | "mute" => Some(Self::Volume),
            "mic" | "microphone" | "mic-muted" | "mic-off" => Some(Self::Mic),
            "brightness" => Some(Self::Brightness),
            "keyboard-brightness" => Some(Self::KeyboardBrightness),
            "keyboard" | "keyboard-layout" => Some(Self::KeyboardLayout),
            "caps-lock" => Some(Self::CapsLock),
            "num-lock" => Some(Self::NumLock),
            "power-saver" => Some(Self::PowerSaver),
            "power-balanced" => Some(Self::PowerBalanced),
            "power-performance" => Some(Self::PowerPerformance),
            "power-profile" => Some(Self::PowerProfile),
            "night-light" | "night_light" => Some(Self::NightLight),
            "display" => Some(Self::Display),
            "audio-output" | "speaker" => Some(Self::AudioOutput),
            "headphones" => Some(Self::Headphones),
            "media" => Some(Self::Media),
            "media-play" => Some(Self::MediaPlay),
            "media-pause" => Some(Self::MediaPause),
            "media-next" => Some(Self::MediaNext),
            "media-previous" => Some(Self::MediaPrevious),
            "power" => Some(Self::Power),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Volume => "volume",
            Self::Mic => "mic",
            Self::Brightness => "brightness",
            Self::KeyboardBrightness => "keyboard-brightness",
            Self::KeyboardLayout => "keyboard",
            Self::CapsLock => "caps-lock",
            Self::NumLock => "num-lock",
            Self::PowerSaver => "power-saver",
            Self::PowerBalanced => "power-balanced",
            Self::PowerPerformance => "power-performance",
            Self::PowerProfile => "power-profile",
            Self::NightLight => "night-light",
            Self::Display => "display",
            Self::AudioOutput => "audio-output",
            Self::Headphones => "headphones",
            Self::Media => "media",
            Self::MediaPlay => "media-play",
            Self::MediaPause => "media-pause",
            Self::MediaNext => "media-next",
            Self::MediaPrevious => "media-previous",
            Self::Power => "power",
        }
    }

    #[must_use]
    pub const fn is_volume(self) -> bool {
        matches!(self, Self::Volume)
    }

    #[must_use]
    pub const fn is_mic(self) -> bool {
        matches!(self, Self::Mic)
    }
}

fn is_muted_icon_key(key: &str) -> bool {
    matches!(
        key,
        "volume-muted" | "volume-mute" | "muted" | "mute" | "mic-muted" | "mic-off"
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OsdPhase {
    #[default]
    Hidden,
    Showing {
        dismiss_at_ms: Option<u64>,
    },
    Exiting {
        done_at_ms: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OsdIdentify {
    pub number: u32,
    pub label: String,
    pub output: String,
    pub detail: Option<String>,
}

impl OsdIdentify {
    pub fn from_json(raw: &Value) -> Result<(Self, Option<u32>), String> {
        let map = raw
            .as_object()
            .ok_or_else(|| "identify payload must be a JSON object".to_owned())?;
        let output = opt_nonempty_str(map.get("output"))
            .ok_or_else(|| "identify payload missing non-empty `output`".to_owned())?;
        let number = map
            .get("number")
            .and_then(parse_f64)
            .filter(|n| *n >= 1.0 && *n <= f64::from(u32::MAX))
            .map(|n| n.round() as u32)
            .ok_or_else(|| "identify payload missing valid `number` (>= 1)".to_owned())?;
        let label = opt_nonempty_str(map.get("label")).unwrap_or_else(|| output.clone());
        let detail = opt_nonempty_str(map.get("detail"));
        let timeout_ms = map
            .get("timeout_ms")
            .or_else(|| map.get("duration"))
            .and_then(parse_timeout_ms);
        Ok((
            Self {
                number,
                label,
                output,
                detail,
            },
            timeout_ms,
        ))
    }

    #[must_use]
    pub fn display_summary(&self) -> String {
        format!(
            "{} \u{00B7} {} \u{00B7} {}",
            self.number, self.label, self.output
        )
    }

    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "number": self.number,
            "label": self.label,
            "output": self.output,
            "detail": self.detail,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OsdPayload {
    pub icon: Option<String>,
    pub glyph: Option<String>,
    pub label: Option<String>,
    pub percent: Option<u32>,
    pub progress_text: Option<String>,
    pub muted: Option<bool>,
    pub timeout_ms: Option<u32>,
    pub output: Option<String>,
}

impl OsdPayload {
    #[must_use]
    pub fn from_json(raw: &Value) -> Self {
        match raw {
            Value::Object(map) => Self::from_object(map),
            Value::String(s) if !s.is_empty() => Self {
                label: Some(s.clone()),
                ..Self::default()
            },
            Value::Number(n) => Self {
                percent: parse_percent_f64(n.as_f64()),
                ..Self::default()
            },
            _ => Self::default(),
        }
    }

    fn from_object(map: &serde_json::Map<String, Value>) -> Self {
        let icon = opt_nonempty_str(map.get("icon"));
        let glyph = opt_nonempty_str(map.get("glyph"));
        let label = map
            .get("title")
            .or_else(|| map.get("label"))
            .or_else(|| map.get("message"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let progress_text = map
            .get("progress_text")
            .or_else(|| map.get("progressText"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let percent = extract_percent(map);
        let muted = map.get("muted").and_then(Value::as_bool);
        let timeout_ms = map
            .get("timeout_ms")
            .or_else(|| map.get("duration"))
            .and_then(parse_timeout_ms);
        let output = opt_nonempty_str(map.get("output"));

        Self {
            icon,
            glyph,
            label,
            percent,
            progress_text,
            muted,
            timeout_ms,
            output,
        }
    }
}

fn opt_nonempty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn parse_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite()),
        Value::String(s) if !s.is_empty() => s.trim().parse::<f64>().ok().filter(|x| x.is_finite()),
        _ => None,
    }
}

fn parse_timeout_ms(v: &Value) -> Option<u32> {
    let n = parse_f64(v)?;
    if n < 0.0 {
        return None;
    }
    if n == 0.0 {
        return Some(0);
    }
    Some((n.round() as u64).clamp(1, MAX_PAYLOAD_TIMEOUT_MS) as u32)
}

fn parse_percent_f64(v: Option<f64>) -> Option<u32> {
    v.filter(|x| x.is_finite())
        .map(|x| x.round().clamp(0.0, 150.0) as u32)
}

fn extract_percent(map: &serde_json::Map<String, Value>) -> Option<u32> {
    if let Some(pct) = map.get("percent").and_then(parse_f64) {
        return Some(pct.round().clamp(0.0, 150.0) as u32);
    }
    if let Some(vol) = map.get("volume").and_then(parse_f64) {
        let scaled = if vol <= 1.5 { vol * 100.0 } else { vol };
        return Some(scaled.round().clamp(0.0, 150.0) as u32);
    }
    let val = map.get("value").and_then(parse_f64)?;
    let max = map
        .get("max")
        .and_then(parse_f64)
        .filter(|m| *m > 0.0)
        .unwrap_or(100.0);
    Some((val * 100.0 / max).round().clamp(0.0, 150.0) as u32)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OsdEffect {
    VisibilityChanged(bool),
    ScheduleTick,
}

#[derive(Clone, Debug)]
pub enum OsdAction<'a> {
    SyncSnapshot {
        snapshot: &'a ShellSnapshot,
        now_ms: u64,
        reduce_motion: bool,
    },
    Show {
        payload: OsdPayload,
        default_icon: Option<&'a str>,
        now_ms: u64,
    },
    Identify {
        identify: OsdIdentify,
        timeout_ms: Option<u32>,
        now_ms: u64,
    },
    ClearIdentify {
        now_ms: u64,
    },
    Hide {
        now_ms: u64,
        reduce_motion: bool,
    },
    Tick {
        now_ms: u64,
    },
    SetReduceMotion(bool),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OsdState {
    pub config: OsdConfig,
    pub phase: OsdPhase,
    pub reduce_motion: bool,
    pub icon: OsdIcon,
    pub icon_key: String,
    pub custom_glyph: Option<String>,
    pub label: String,
    pub has_progress: bool,
    pub percent: u32,
    pub progress_text: String,
    pub muted: bool,
    pub timeout_ms: u32,
    pub output: Option<String>,
    pub identify: Option<OsdIdentify>,
    pub(super) trackers: DomainTrackers,
}

impl Default for OsdState {
    fn default() -> Self {
        Self {
            config: OsdConfig::default(),
            phase: OsdPhase::Hidden,
            reduce_motion: false,
            icon: OsdIcon::Volume,
            icon_key: "volume".to_owned(),
            custom_glyph: None,
            label: String::new(),
            has_progress: false,
            percent: 0,
            progress_text: String::new(),
            muted: false,
            timeout_ms: OsdConfig::default().timeout_ms,
            output: None,
            identify: None,
            trackers: DomainTrackers::default(),
        }
    }
}

impl OsdState {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub const fn is_visible(&self) -> bool {
        !matches!(self.phase, OsdPhase::Hidden)
    }

    #[must_use]
    pub const fn is_exiting(&self) -> bool {
        matches!(self.phase, OsdPhase::Exiting { .. })
    }

    #[must_use]
    pub const fn is_showing(&self) -> bool {
        matches!(self.phase, OsdPhase::Showing { .. })
    }

    #[must_use]
    pub const fn next_deadline_ms(&self) -> Option<u64> {
        match self.phase {
            OsdPhase::Hidden => None,
            OsdPhase::Showing { dismiss_at_ms } => dismiss_at_ms,
            OsdPhase::Exiting { done_at_ms } => Some(done_at_ms),
        }
    }

    pub fn reduce(&mut self, action: OsdAction<'_>) -> Vec<OsdEffect> {
        match action {
            OsdAction::SyncSnapshot {
                snapshot,
                now_ms,
                reduce_motion,
            } => {
                self.config = snapshot.config.osd.clone().normalized();
                self.reduce_motion = reduce_motion;
                self.sync_snapshot_domains(snapshot, now_ms)
            }
            OsdAction::Show {
                payload,
                default_icon,
                now_ms,
            } => self.emit_payload(payload, default_icon.unwrap_or("volume"), now_ms),
            OsdAction::Identify {
                identify,
                timeout_ms,
                now_ms,
            } => self.emit_identify(identify, timeout_ms, now_ms),
            OsdAction::ClearIdentify { .. } => self.clear_identify(),
            OsdAction::Hide {
                now_ms,
                reduce_motion,
            } => {
                self.reduce_motion = reduce_motion;
                self.hide(now_ms)
            }
            OsdAction::Tick { now_ms } => self.tick(now_ms),
            OsdAction::SetReduceMotion(reduce) => {
                self.reduce_motion = reduce;
                Vec::new()
            }
        }
    }

    #[must_use]
    pub fn to_ipc_state_json(&self) -> Value {
        json!({
            "visible": self.is_visible(),
            "exiting": self.is_exiting(),
            "icon": self.icon_key,
            "glyph": self.custom_glyph,
            "label": self.label,
            "has_progress": self.has_progress,
            "percent": self.percent,
            "progress_text": self.progress_text,
            "muted": self.muted,
            "timeout_ms": self.timeout_ms,
            "output": self.output,
            "identify": self.identify.as_ref().map(OsdIdentify::to_json),
        })
    }

    fn emit_identify(
        &mut self,
        identify: OsdIdentify,
        timeout_ms: Option<u32>,
        now_ms: u64,
    ) -> Vec<OsdEffect> {
        let was_visible = self.is_visible();
        let resolved_timeout = timeout_ms
            .filter(|&ms| ms > 0)
            .unwrap_or(IDENTIFY_DEFAULT_TIMEOUT_MS)
            .clamp(IDENTIFY_MIN_TIMEOUT_MS, IDENTIFY_MAX_TIMEOUT_MS);
        let dismiss_at_ms = now_ms.saturating_add(u64::from(resolved_timeout));

        self.icon = OsdIcon::Display;
        self.icon_key = OsdIcon::Display.as_key().to_owned();
        self.custom_glyph = None;
        self.label = identify.display_summary();
        self.has_progress = false;
        self.percent = 0;
        self.progress_text.clear();
        self.muted = false;
        self.timeout_ms = resolved_timeout;
        self.output = Some(identify.output.clone());
        self.identify = Some(identify);
        self.phase = OsdPhase::Showing {
            dismiss_at_ms: Some(dismiss_at_ms),
        };

        let mut effects = Vec::new();
        if !was_visible {
            effects.push(OsdEffect::VisibilityChanged(true));
        }
        effects.push(OsdEffect::ScheduleTick);
        effects
    }

    fn clear_identify(&mut self) -> Vec<OsdEffect> {
        if self.identify.is_none() {
            return Vec::new();
        }
        self.identify = None;
        self.output = None;
        let was_visible = self.is_visible();
        self.phase = OsdPhase::Hidden;
        if was_visible {
            vec![OsdEffect::VisibilityChanged(false)]
        } else {
            Vec::new()
        }
    }

    pub(super) fn emit_payload(
        &mut self,
        payload: OsdPayload,
        default_icon: &str,
        now_ms: u64,
    ) -> Vec<OsdEffect> {
        let was_visible = self.is_visible();
        let raw_icon = payload
            .icon
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(default_icon);
        let icon_key = raw_icon.trim().to_ascii_lowercase();
        let icon = OsdIcon::from_key(&icon_key).unwrap_or(OsdIcon::Volume);
        let muted = payload
            .muted
            .unwrap_or_else(|| is_muted_icon_key(&icon_key));
        let label = normalize_muted_label(icon, muted, payload.label.unwrap_or_default());
        let timeout_ms = payload.timeout_ms.unwrap_or(self.config.timeout_ms);
        let dismiss_at_ms = (timeout_ms > 0).then(|| now_ms.saturating_add(u64::from(timeout_ms)));

        self.icon = icon;
        self.icon_key = icon_key;
        self.custom_glyph = payload.glyph;
        self.label = label;
        self.has_progress = payload.percent.is_some();
        self.percent = payload.percent.unwrap_or(0).min(150);
        self.progress_text = payload.progress_text.unwrap_or_default();
        self.muted = muted;
        self.timeout_ms = timeout_ms;
        self.output = payload.output;
        self.identify = None;
        self.phase = OsdPhase::Showing { dismiss_at_ms };

        let mut effects = Vec::new();
        if !was_visible {
            effects.push(OsdEffect::VisibilityChanged(true));
        }
        if dismiss_at_ms.is_some() {
            effects.push(OsdEffect::ScheduleTick);
        }
        effects
    }

    fn hide(&mut self, now_ms: u64) -> Vec<OsdEffect> {
        match self.phase {
            OsdPhase::Hidden => Vec::new(),
            OsdPhase::Showing { .. } if !self.reduce_motion => {
                self.phase = OsdPhase::Exiting {
                    done_at_ms: now_ms.saturating_add(EXIT_ANIMATION_MS),
                };
                vec![OsdEffect::ScheduleTick]
            }
            OsdPhase::Showing { .. } | OsdPhase::Exiting { .. } => {
                self.phase = OsdPhase::Hidden;
                self.identify = None;
                self.output = None;
                vec![OsdEffect::VisibilityChanged(false)]
            }
        }
    }

    fn tick(&mut self, now_ms: u64) -> Vec<OsdEffect> {
        match self.phase {
            OsdPhase::Hidden => Vec::new(),
            OsdPhase::Showing {
                dismiss_at_ms: Some(deadline),
            } if now_ms >= deadline => self.hide(now_ms),
            OsdPhase::Exiting { done_at_ms } if now_ms >= done_at_ms => {
                self.phase = OsdPhase::Hidden;
                self.identify = None;
                self.output = None;
                vec![OsdEffect::VisibilityChanged(false)]
            }
            OsdPhase::Showing { .. } | OsdPhase::Exiting { .. } => Vec::new(),
        }
    }
}

fn normalize_muted_label(icon: OsdIcon, muted: bool, label: String) -> String {
    if !muted {
        return label;
    }
    let lower = label.to_ascii_lowercase();
    let is_default_volume = icon.is_volume() && matches!(lower.as_str(), "" | "volume");
    if is_default_volume {
        return "Muted".to_owned();
    }
    let is_default_mic = icon.is_mic() && matches!(lower.as_str(), "" | "microphone");
    if is_default_mic {
        return "Mic Muted".to_owned();
    }
    label
}
