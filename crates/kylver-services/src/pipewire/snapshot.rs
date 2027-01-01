// SPDX-License-Identifier: MIT

use super::routing::AudioRoutingSnapshot;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const DBFS_FLOOR: f64 = -45.0;
pub const DBFS_CEIL: f64 = -15.0;
pub const DBFS_SILENCE: f64 = -96.0;

pub const MIC_MONITOR_NODE_NAME: &str = "kylver.mic-meter";
pub const MIC_MONITOR_APP_NAME: &str = "Kylver Mic Meter";

pub const VOLUME_MIN: f64 = 0.0;
pub const VOLUME_MAX: f64 = 1.5;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipeWireNode {
    pub id: u32,
    pub name: String,
    pub description: String,
    pub media_class: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sec_pid: Option<u32>,
    pub state: String,
    pub is_active_playback: bool,
    #[serde(default)]
    pub is_active_audio_capture: bool,
    #[serde(default)]
    pub is_active_video_stream: bool,
    pub is_recording_mic: bool,
}

impl PipeWireNode {
    #[must_use]
    pub const fn is_active_media_stream(&self) -> bool {
        self.is_active_playback || self.is_active_audio_capture || self.is_active_video_stream
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AudioStreamDirection {
    Playback,
    Record,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioDevice {
    pub id: u32,
    pub name: String,
    pub description: String,
    pub volume: f64,
    pub volume_pct: u16,
    pub muted: bool,
    pub is_default: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_port: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    pub state: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioStream {
    pub id: u32,
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sec_pid: Option<u32>,
    pub direction: AudioStreamDirection,
    pub volume: f64,
    pub volume_pct: u16,
    pub muted: bool,
    pub state: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MicPeakSnapshot {
    pub active: bool,
    pub dbfs: f64,
    pub normalized: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorder_app: Option<String>,
}

impl Default for MicPeakSnapshot {
    fn default() -> Self {
        Self {
            active: false,
            dbfs: DBFS_SILENCE,
            normalized: 0.0,
            node_id: None,
            recorder_app: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PipeWireSnapshot {
    pub available: bool,
    pub nodes: Vec<PipeWireNode>,
    pub active_playback_apps: Vec<String>,
    pub mic_peak: MicPeakSnapshot,
    #[serde(default)]
    pub sinks: Vec<AudioDevice>,
    #[serde(default)]
    pub sources: Vec<AudioDevice>,
    #[serde(default)]
    pub streams: Vec<AudioStream>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_sink_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_source_id: Option<u32>,
    #[serde(default)]
    pub routing: AudioRoutingSnapshot,
}

impl PipeWireSnapshot {
    #[must_use]
    pub fn default_sink(&self) -> Option<&AudioDevice> {
        self.default_sink_id
            .and_then(|id| self.sinks.iter().find(|s| s.id == id))
            .or_else(|| self.sinks.iter().find(|s| s.is_default))
    }

    #[must_use]
    pub fn default_source(&self) -> Option<&AudioDevice> {
        self.default_source_id
            .and_then(|id| self.sources.iter().find(|s| s.id == id))
            .or_else(|| self.sources.iter().find(|s| s.is_default))
    }

    #[must_use]
    pub fn playback_streams(&self) -> Vec<&AudioStream> {
        self.streams
            .iter()
            .filter(|s| s.direction == AudioStreamDirection::Playback)
            .collect()
    }

    #[must_use]
    pub fn record_streams(&self) -> Vec<&AudioStream> {
        self.streams
            .iter()
            .filter(|s| s.direction == AudioStreamDirection::Record)
            .collect()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedPwDump {
    pub nodes: Vec<PipeWireNode>,
    pub sinks: Vec<AudioDevice>,
    pub sources: Vec<AudioDevice>,
    pub streams: Vec<AudioStream>,
    pub default_sink_id: Option<u32>,
    pub default_source_id: Option<u32>,
    pub routing: AudioRoutingSnapshot,
}

#[must_use]
pub fn clamp_volume(volume: f64) -> f64 {
    if !volume.is_finite() {
        return VOLUME_MIN;
    }
    volume.clamp(VOLUME_MIN, VOLUME_MAX)
}

#[must_use]
pub fn volume_to_percent(volume: f64) -> u16 {
    let pct = (clamp_volume(volume) * 100.0).round();
    pct as u16
}

#[must_use]
pub fn normalize_dbfs(dbfs: f64) -> f64 {
    if !dbfs.is_finite() {
        return 0.0;
    }
    ((dbfs - DBFS_FLOOR) / (DBFS_CEIL - DBFS_FLOOR)).clamp(0.0, 1.0)
}

#[must_use]
pub fn linear_to_dbfs(amplitude: f64) -> f64 {
    if !amplitude.is_finite() || amplitude <= 1e-5 {
        return DBFS_SILENCE;
    }
    (20.0 * amplitude.log10()).clamp(DBFS_SILENCE, 0.0)
}

#[must_use]
pub fn pcm_s16le_peak_dbfs(bytes: &[u8]) -> f64 {
    if bytes.len() < 2 {
        return DBFS_SILENCE;
    }
    let mut max_abs: i32 = 0;
    for &[lo, hi] in bytes.as_chunks::<2>().0 {
        let sample = i16::from_le_bytes([lo, hi]);
        let abs = i32::from(sample).abs();
        if abs > max_abs {
            max_abs = abs;
        }
    }
    let linear = f64::from(max_abs) / 32_768.0;
    linear_to_dbfs(linear)
}

#[must_use]
pub fn pcm_f32le_peak(bytes: &[u8]) -> f32 {
    let mut max_abs = 0.0_f32;
    for &[b0, b1, b2, b3] in bytes.as_chunks::<4>().0 {
        let sample = f32::from_le_bytes([b0, b1, b2, b3]);
        if sample.is_finite() {
            let abs = sample.abs().min(1.0);
            if abs > max_abs {
                max_abs = abs;
            }
        }
    }
    max_abs
}

#[must_use]
pub fn pcm_f32le_peak_dbfs(bytes: &[u8]) -> f64 {
    linear_to_dbfs(f64::from(pcm_f32le_peak(bytes)))
}

#[must_use]
pub fn is_mic_monitor_stream(node_name: &str, app_name: Option<&str>) -> bool {
    node_name.trim().eq_ignore_ascii_case(MIC_MONITOR_NODE_NAME)
        || app_name
            .map(str::trim)
            .is_some_and(|app| app.eq_ignore_ascii_case(MIC_MONITOR_APP_NAME))
}

#[must_use]
pub fn is_screen_recorder_app(app: &str) -> bool {
    let lower = app.trim().to_ascii_lowercase();
    lower.contains("gpu-screen-recorder")
        || lower.contains("wf-recorder")
        || lower.contains("wl-screenrec")
        || lower == "obs"
}

#[must_use]
pub fn build_snapshot_from_nodes(
    nodes: Vec<PipeWireNode>,
    mic_peak: MicPeakSnapshot,
    available: bool,
) -> PipeWireSnapshot {
    build_snapshot_from_pw_dump(
        ParsedPwDump {
            nodes,
            ..ParsedPwDump::default()
        },
        mic_peak,
        available,
    )
}

#[must_use]
pub fn build_snapshot_from_pw_dump(
    parsed: ParsedPwDump,
    mut mic_peak: MicPeakSnapshot,
    available: bool,
) -> PipeWireSnapshot {
    let active_apps: BTreeSet<_> = parsed
        .nodes
        .iter()
        .filter(|n| n.is_active_playback)
        .filter_map(|n| n.app_name.as_ref())
        .filter(|app| !app.is_empty())
        .cloned()
        .collect();

    if let Some(rec) = parsed.nodes.iter().find(|n| n.is_recording_mic) {
        mic_peak.active = true;
        mic_peak.node_id = Some(rec.id);
        mic_peak.recorder_app = rec.app_name.clone();
    } else {
        mic_peak.active = false;
        mic_peak.dbfs = DBFS_SILENCE;
        mic_peak.normalized = 0.0;
        mic_peak.node_id = None;
        mic_peak.recorder_app = None;
    }

    PipeWireSnapshot {
        available,
        nodes: parsed.nodes,
        active_playback_apps: active_apps.into_iter().collect(),
        mic_peak,
        sinks: parsed.sinks,
        sources: parsed.sources,
        streams: parsed.streams,
        default_sink_id: parsed.default_sink_id,
        default_source_id: parsed.default_source_id,
        routing: parsed.routing,
    }
}
