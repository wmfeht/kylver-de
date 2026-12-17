// SPDX-License-Identifier: MIT

//! Audio graph, signal levels and snapshot construction.
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Lower floor of normalized microphone peak metering in dBFS.
pub const DBFS_FLOOR: f64 = -45.0;
/// Upper ceiling of normalized microphone peak metering in dBFS.
pub const DBFS_CEIL: f64 = -15.0;
/// Silence floor returned for zero-amplitude PCM buffers in dBFS.
pub const DBFS_SILENCE: f64 = -96.0;

/// Minimum clamped linear audio volume (`0%`).
pub const VOLUME_MIN: f64 = 0.0;
/// Maximum clamped linear audio volume (`150%`).
pub const VOLUME_MAX: f64 = 1.5;

/// Metadata for a single discovered PipeWire audio/video node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipeWireNode {
    /// PipeWire numeric object ID.
    pub id: u32,
    /// PipeWire `node.name`.
    pub name: String,
    /// Human-readable `node.description` or `node.nick`.
    pub description: String,
    /// PipeWire `media.class` (e.g. `"Audio/Sink"`, `"Stream/Output/Audio"`).
    pub media_class: String,
    /// Owning application name or process binary, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    /// Kernel-verified process ID (`pipewire.sec.pid`) resolved from the owning
    /// `PipeWire:Interface:Client` via `client.id` (never populated from client-supplied
    /// `application.process.id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sec_pid: Option<u32>,
    /// PipeWire node state (`"running"`, `"idle"`, `"suspended"`, ...).
    pub state: String,
    /// `true` when this node is a running audio playback stream.
    pub is_active_playback: bool,
    /// `true` when this node is a running audio capture/input stream (`Stream/Input/Audio`).
    #[serde(default)]
    pub is_active_audio_capture: bool,
    /// `true` when this node is a running video playback or capture stream
    /// (`Stream/Output/Video` or `Stream/Input/Video`).
    #[serde(default)]
    pub is_active_video_stream: bool,
    /// `true` when this node is a running microphone capture stream from a known screen recorder.
    pub is_recording_mic: bool,
}

impl PipeWireNode {
    /// Returns `true` when this node is any running audio or video stream (playback or capture).
    #[must_use]
    pub const fn is_active_media_stream(&self) -> bool {
        self.is_active_playback || self.is_active_audio_capture || self.is_active_video_stream
    }
}

/// Direction of an active PipeWire audio stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AudioStreamDirection {
    /// Application audio playback stream (`Stream/Output/Audio`).
    Playback,
    /// Application audio capture/recording stream (`Stream/Input/Audio`).
    Record,
}

/// Rich audio sink or source entry for audio mixer panels and bar indicators.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioDevice {
    /// PipeWire numeric node ID.
    pub id: u32,
    /// PipeWire `node.name`.
    pub name: String,
    /// Human-readable device description.
    pub description: String,
    /// Linear perceptual volume in `0.0..=1.5` (`1.0` == `100%`).
    pub volume: f64,
    /// Rounded integer volume percentage (`0..=150`).
    pub volume_pct: u16,
    /// Whether the device is muted.
    pub muted: bool,
    /// Whether this device is the WirePlumber default sink or source.
    pub is_default: bool,
    /// Active physical or virtual route/port alias, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_port: Option<String>,
    /// Active PipeWire card profile description, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// PipeWire node state (`"running"`, `"idle"`, `"suspended"`).
    pub state: String,
}

/// Rich active playback or recording stream entry for per-application volume control.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioStream {
    /// PipeWire numeric node ID.
    pub id: u32,
    /// PipeWire `node.name`.
    pub name: String,
    /// Stream description or media name.
    pub description: String,
    /// Application name owning this stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    /// Kernel-verified process ID (`pipewire.sec.pid`) resolved via the owning
    /// `PipeWire:Interface:Client`, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sec_pid: Option<u32>,
    /// Stream direction (`Playback` or `Record`).
    pub direction: AudioStreamDirection,
    /// Linear perceptual volume in `0.0..=1.5` (`1.0` == `100%`).
    pub volume: f64,
    /// Rounded integer volume percentage (`0..=150`).
    pub volume_pct: u16,
    /// Whether this stream is muted.
    pub muted: bool,
    /// PipeWire node state (`"running"`, `"idle"`).
    pub state: String,
}

/// Normalized live microphone peak level for recording indicators.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MicPeakSnapshot {
    /// Whether an active microphone capture stream is detected.
    pub active: bool,
    /// Measured peak level in dBFS (`-96.0..=0.0`).
    pub dbfs: f64,
    /// Normalized `0.0..=1.0` over `-45.0..=-15.0 dBFS`.
    pub normalized: f64,
    /// PipeWire node ID of the active capture stream, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<u32>,
    /// Recorder application name, if known.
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

/// Aggregated PipeWire state exposed through [`crate::ShellSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PipeWireSnapshot {
    /// Whether PipeWire (`pw-dump`) is reachable.
    pub available: bool,
    /// All parsed PipeWire audio nodes.
    pub nodes: Vec<PipeWireNode>,
    /// Distinct application names currently outputting running playback streams.
    pub active_playback_apps: Vec<String>,
    /// Live microphone peak metering snapshot.
    pub mic_peak: MicPeakSnapshot,
    /// Output sinks (default sink sorted first).
    #[serde(default)]
    pub sinks: Vec<AudioDevice>,
    /// Input sources (default source sorted first, excluding `.monitor` nodes).
    #[serde(default)]
    pub sources: Vec<AudioDevice>,
    /// Active playback and recording application streams.
    #[serde(default)]
    pub streams: Vec<AudioStream>,
    /// Node ID of the default output sink, if resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_sink_id: Option<u32>,
    /// Node ID of the default input source, if resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_source_id: Option<u32>,
}

impl PipeWireSnapshot {
    /// Returns the default output sink if present.
    #[must_use]
    pub fn default_sink(&self) -> Option<&AudioDevice> {
        self.default_sink_id
            .and_then(|id| self.sinks.iter().find(|s| s.id == id))
            .or_else(|| self.sinks.iter().find(|s| s.is_default))
    }

    /// Returns the default input source if present.
    #[must_use]
    pub fn default_source(&self) -> Option<&AudioDevice> {
        self.default_source_id
            .and_then(|id| self.sources.iter().find(|s| s.id == id))
            .or_else(|| self.sources.iter().find(|s| s.is_default))
    }

    /// Returns all active audio playback streams.
    #[must_use]
    pub fn playback_streams(&self) -> Vec<&AudioStream> {
        self.streams
            .iter()
            .filter(|s| s.direction == AudioStreamDirection::Playback)
            .collect()
    }

    /// Returns all active audio recording streams.
    #[must_use]
    pub fn record_streams(&self) -> Vec<&AudioStream> {
        self.streams
            .iter()
            .filter(|s| s.direction == AudioStreamDirection::Record)
            .collect()
    }
}

/// Complete structured parse result of a single `pw-dump` JSON output.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedPwDump {
    /// All discovered PipeWire nodes.
    pub nodes: Vec<PipeWireNode>,
    /// Output sinks.
    pub sinks: Vec<AudioDevice>,
    /// Input sources.
    pub sources: Vec<AudioDevice>,
    /// Playback and recording streams.
    pub streams: Vec<AudioStream>,
    /// Resolved default sink node ID.
    pub default_sink_id: Option<u32>,
    /// Resolved default source node ID.
    pub default_source_id: Option<u32>,
}

/// Clamps a linear audio volume to `0.0..=1.5` (mapping non-finite values to `0.0`).
#[must_use]
pub fn clamp_volume(volume: f64) -> f64 {
    if !volume.is_finite() {
        return VOLUME_MIN;
    }
    volume.clamp(VOLUME_MIN, VOLUME_MAX)
}

/// Converts a linear volume (`0.0..=1.5`) into a rounded integer percentage (`0..=150`).
#[must_use]
pub fn volume_to_percent(volume: f64) -> u16 {
    let pct = (clamp_volume(volume) * 100.0).round();
    pct as u16
}

/// Normalizes a decibel full-scale (`dBFS`) reading over `[-45.0, -15.0]` into `[0.0, 1.0]`.
#[must_use]
pub fn normalize_dbfs(dbfs: f64) -> f64 {
    if !dbfs.is_finite() {
        return 0.0;
    }
    ((dbfs - DBFS_FLOOR) / (DBFS_CEIL - DBFS_FLOOR)).clamp(0.0, 1.0)
}

/// Converts a linear normalized RMS/peak amplitude (`0.0..=1.0`) to `dBFS`, floored at `-96.0`.
#[must_use]
pub fn linear_to_dbfs(amplitude: f64) -> f64 {
    if !amplitude.is_finite() || amplitude <= 1e-5 {
        return DBFS_SILENCE;
    }
    (20.0 * amplitude.log10()).clamp(DBFS_SILENCE, 0.0)
}

/// Computes the peak `dBFS` level of a signed 16-bit little-endian PCM byte buffer.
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

/// Returns `true` if `app` is a known screen recorder capturing a microphone stream.
#[must_use]
pub fn is_screen_recorder_app(app: &str) -> bool {
    let lower = app.trim().to_ascii_lowercase();
    lower.contains("gpu-screen-recorder")
        || lower.contains("wf-recorder")
        || lower.contains("wl-screenrec")
        || lower == "obs"
}

/// Builds a [`PipeWireSnapshot`] from parsed nodes and current mic peak reading.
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

/// Builds a full [`PipeWireSnapshot`] from a [`ParsedPwDump`] (nodes, sinks, sources, streams,
/// defaults) and current mic peak reading.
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
    }
}
