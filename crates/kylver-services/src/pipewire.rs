//! PipeWire / WirePlumber audio service for `kylver-shell`.
//!
//! Provides:
//! - Structured output sinks, input sources, and playback/record streams parsed from `pw-dump`
//!   and `pactl --format=json` (volume %, mute state, default device, active port & profile).
//! - Active playback stream discovery for MPRIS prioritization and normalized `-45..-15 dBFS`
//!   microphone peak level metering.
//! - Safe argument-array (`Command::new`) `wpctl` volume/mute/default sink & source controls
//!   with volume clamping (`0.0..=1.5`) and coalesced optimistic slider updates.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::ServiceError;
use crate::io_host::{ProcessRunSpec, process_run};

const PW_DUMP_TIMEOUT_MS: u64 = 5_000;
const WPCTL_TIMEOUT_MS: u64 = 5_000;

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

/// Parses `pw-dump` JSON output into structured [`PipeWireNode`] entries.
///
/// # Errors
/// Returns [`ServiceError::Json`] if `raw` is not valid JSON.
pub fn parse_pw_dump_json(raw: &str) -> Result<Vec<PipeWireNode>, ServiceError> {
    Ok(parse_pw_dump_audio(raw)?.nodes)
}

#[derive(Default)]
struct DeviceRouteMeta {
    profile: Option<String>,
    output_port: Option<String>,
    input_port: Option<String>,
}

/// Parses `pw-dump` JSON output into nodes, sinks, sources, streams, and default device IDs.
///
/// # Errors
/// Returns [`ServiceError::Json`] if `raw` is not valid JSON.
pub fn parse_pw_dump_audio(raw: &str) -> Result<ParsedPwDump, ServiceError> {
    let entries: Vec<serde_json::Value> = serde_json::from_str(raw)?;

    let mut default_sink_name: Option<String> = None;
    let mut configured_sink_name: Option<String> = None;
    let mut default_source_name: Option<String> = None;
    let mut configured_source_name: Option<String> = None;
    let mut device_meta: HashMap<u32, DeviceRouteMeta> = HashMap::new();
    let mut client_sec_pids: HashMap<u32, u32> = HashMap::new();

    for entry in &entries {
        let Some(kind) = entry.get("type").and_then(serde_json::Value::as_str) else {
            continue;
        };
        if kind == "PipeWire:Interface:Client" {
            let Some(client_id) = entry
                .get("id")
                .and_then(serde_json::Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
            else {
                continue;
            };
            // Strictly trust kernel socket credentials (`pipewire.sec.pid`), never client-supplied
            // `application.process.id`.
            let sec_pid = entry
                .get("info")
                .and_then(|i| i.get("props"))
                .or_else(|| entry.get("props"))
                .and_then(|p| p.get("pipewire.sec.pid"))
                .and_then(|v| {
                    v.as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u32>().ok()))
                })
                .filter(|&pid| pid > 0);
            if let Some(pid) = sec_pid {
                client_sec_pids.insert(client_id, pid);
            }
        } else if kind == "PipeWire:Interface:Metadata" {
            let is_default_meta = entry
                .get("props")
                .and_then(|p| p.get("metadata.name"))
                .and_then(serde_json::Value::as_str)
                == Some("default");
            if !is_default_meta {
                continue;
            }
            if let Some(items) = entry.get("metadata").and_then(serde_json::Value::as_array) {
                for item in items {
                    let Some(key) = item.get("key").and_then(serde_json::Value::as_str) else {
                        continue;
                    };
                    let Some(name) = extract_metadata_name(item.get("value")) else {
                        continue;
                    };
                    match key {
                        "default.audio.sink" => default_sink_name = Some(name),
                        "default.configured.audio.sink" => configured_sink_name = Some(name),
                        "default.audio.source" => default_source_name = Some(name),
                        "default.configured.audio.source" => configured_source_name = Some(name),
                        _ => {}
                    }
                }
            }
        } else if kind == "PipeWire:Interface:Device" {
            let Some(dev_id) = entry
                .get("id")
                .and_then(serde_json::Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
            else {
                continue;
            };
            let params = entry.get("info").and_then(|i| i.get("params"));
            let mut meta = DeviceRouteMeta::default();
            if let Some(profiles) = params
                .and_then(|p| p.get("Profile"))
                .and_then(serde_json::Value::as_array)
                && let Some(first) = profiles.first()
            {
                meta.profile = first
                    .get("description")
                    .or_else(|| first.get("name"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
            }
            if let Some(routes) = params
                .and_then(|p| p.get("Route"))
                .and_then(serde_json::Value::as_array)
            {
                for route in routes {
                    let dir = route
                        .get("direction")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    let desc = route
                        .get("description")
                        .or_else(|| route.get("name"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    if dir.eq_ignore_ascii_case("Output") && meta.output_port.is_none() {
                        meta.output_port = desc;
                    } else if dir.eq_ignore_ascii_case("Input") && meta.input_port.is_none() {
                        meta.input_port = desc;
                    }
                }
            }
            device_meta.insert(dev_id, meta);
        }
    }

    let resolved_default_sink = default_sink_name.or(configured_sink_name);
    let resolved_default_source = default_source_name.or(configured_source_name);

    let mut nodes = Vec::new();
    let mut sinks = Vec::new();
    let mut sources = Vec::new();
    let mut streams = Vec::new();

    for entry in &entries {
        let Some(kind) = entry.get("type").and_then(serde_json::Value::as_str) else {
            continue;
        };
        if kind != "PipeWire:Interface:Node" {
            continue;
        }
        let Some(id_u64) = entry.get("id").and_then(serde_json::Value::as_u64) else {
            continue;
        };
        let Ok(id) = u32::try_from(id_u64) else {
            continue;
        };
        let info = entry.get("info");
        let state = info
            .and_then(|i| i.get("state"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown")
            .to_owned();
        let props = info.and_then(|i| i.get("props"));
        let get_prop = |k: &str| -> Option<String> {
            props
                .and_then(|p| p.get(k))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let get_prop_u32 = |k: &str| -> Option<u32> {
            props.and_then(|p| p.get(k)).and_then(|v| {
                v.as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .or_else(|| v.as_str().and_then(|s| s.parse::<u32>().ok()))
            })
        };

        let name = get_prop("node.name").unwrap_or_default();
        let description = get_prop("node.description")
            .or_else(|| get_prop("node.nick"))
            .unwrap_or_else(|| name.clone());
        let media_class = get_prop("media.class").unwrap_or_default();
        let app_name =
            get_prop("application.name").or_else(|| get_prop("application.process.binary"));
        let sec_pid = get_prop_u32("client.id").and_then(|cid| client_sec_pids.get(&cid).copied());

        let is_running = state.eq_ignore_ascii_case("running");
        let is_playback_stream = media_class.eq_ignore_ascii_case("Stream/Output/Audio")
            || media_class.eq_ignore_ascii_case("Audio/Stream/Output");
        let is_record_stream = media_class.eq_ignore_ascii_case("Stream/Input/Audio")
            || media_class.eq_ignore_ascii_case("Audio/Stream/Input");
        let is_video_stream = media_class.eq_ignore_ascii_case("Stream/Output/Video")
            || media_class.eq_ignore_ascii_case("Stream/Input/Video")
            || media_class.eq_ignore_ascii_case("Video/Stream/Output")
            || media_class.eq_ignore_ascii_case("Video/Stream/Input");
        let is_active_playback = is_running && is_playback_stream;
        let is_active_audio_capture = is_running && is_record_stream;
        let is_active_video_stream = is_running && is_video_stream;
        let is_recording_mic =
            is_active_audio_capture && app_name.as_deref().is_some_and(is_screen_recorder_app);

        nodes.push(PipeWireNode {
            id,
            name: name.clone(),
            description: description.clone(),
            media_class: media_class.clone(),
            app_name: app_name.clone(),
            sec_pid,
            state: state.clone(),
            is_active_playback,
            is_active_audio_capture,
            is_active_video_stream,
            is_recording_mic,
        });

        let (volume, muted) = extract_node_volume_and_mute(info);
        let volume_pct = volume_to_percent(volume);
        let dev_meta = get_prop_u32("device.id").and_then(|did| device_meta.get(&did));
        let profile = get_prop("device.profile.description")
            .or_else(|| dev_meta.and_then(|m| m.profile.clone()));

        if is_sink_class(&media_class) {
            let is_default = resolved_default_sink.as_deref() == Some(name.as_str());
            let active_port =
                get_prop("port.alias").or_else(|| dev_meta.and_then(|m| m.output_port.clone()));
            sinks.push(AudioDevice {
                id,
                name,
                description,
                volume,
                volume_pct,
                muted,
                is_default,
                active_port,
                profile,
                state,
            });
        } else if is_source_class(&media_class) && !name.ends_with(".monitor") {
            let is_default = resolved_default_source.as_deref() == Some(name.as_str());
            let active_port =
                get_prop("port.alias").or_else(|| dev_meta.and_then(|m| m.input_port.clone()));
            sources.push(AudioDevice {
                id,
                name,
                description,
                volume,
                volume_pct,
                muted,
                is_default,
                active_port,
                profile,
                state,
            });
        } else if is_playback_stream {
            streams.push(AudioStream {
                id,
                name,
                description,
                app_name,
                sec_pid,
                direction: AudioStreamDirection::Playback,
                volume,
                volume_pct,
                muted,
                state,
            });
        } else if is_record_stream {
            streams.push(AudioStream {
                id,
                name,
                description,
                app_name,
                sec_pid,
                direction: AudioStreamDirection::Record,
                volume,
                volume_pct,
                muted,
                state,
            });
        }
    }

    nodes.sort_by_key(|n| n.id);
    sinks.sort_by_key(|s| (!s.is_default, s.id));
    sources.sort_by_key(|s| (!s.is_default, s.id));
    streams.sort_by_key(|s| s.id);

    let default_sink_id = sinks.iter().find(|s| s.is_default).map(|s| s.id);
    let default_source_id = sources.iter().find(|s| s.is_default).map(|s| s.id);

    Ok(ParsedPwDump {
        nodes,
        sinks,
        sources,
        streams,
        default_sink_id,
        default_source_id,
    })
}

fn is_sink_class(media_class: &str) -> bool {
    media_class.eq_ignore_ascii_case("Audio/Sink")
        || media_class.eq_ignore_ascii_case("Audio/Sink/Internal")
        || media_class.eq_ignore_ascii_case("Audio/Sink/Virtual")
}

fn is_source_class(media_class: &str) -> bool {
    media_class.eq_ignore_ascii_case("Audio/Source")
        || media_class.eq_ignore_ascii_case("Audio/Source/Virtual")
        || media_class.eq_ignore_ascii_case("Audio/Duplex")
}

fn extract_metadata_name(value: Option<&serde_json::Value>) -> Option<String> {
    let val = value?;
    if let Some(obj) = val.as_object() {
        return obj
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }
    if let Some(s) = val.as_str() {
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(s)
            && let Some(name) = parsed.get("name").and_then(serde_json::Value::as_str)
            && !name.trim().is_empty()
        {
            return Some(name.trim().to_owned());
        }
        if !s.trim().is_empty() {
            return Some(s.trim().to_owned());
        }
    }
    None
}

fn extract_node_volume_and_mute(info: Option<&serde_json::Value>) -> (f64, bool) {
    let Some(props_arr) = info
        .and_then(|i| i.get("params"))
        .and_then(|p| p.get("Props"))
        .and_then(serde_json::Value::as_array)
    else {
        return (1.0, false);
    };

    let mut volume: Option<f64> = None;
    let mut muted = false;

    for prop_obj in props_arr {
        if let Some(m) = prop_obj.get("mute").and_then(serde_json::Value::as_bool) {
            muted = m;
        }
        if let Some(channels) = prop_obj
            .get("channelVolumes")
            .and_then(serde_json::Value::as_array)
        {
            let vals: Vec<f64> = channels
                .iter()
                .filter_map(serde_json::Value::as_f64)
                .filter(|v| v.is_finite() && *v >= 0.0)
                .collect();
            if !vals.is_empty() {
                let sum: f64 = vals.iter().sum();
                let avg_cubic = sum / (vals.len() as f64);
                volume = Some(clamp_volume(avg_cubic.cbrt()));
            }
        } else if volume.is_none()
            && let Some(raw_vol) = prop_obj.get("volume").and_then(serde_json::Value::as_f64)
            && raw_vol.is_finite()
            && raw_vol >= 0.0
        {
            volume = Some(clamp_volume(raw_vol.cbrt()));
        }
    }

    (volume.unwrap_or(1.0), muted)
}

/// Parses `pactl --format=json list sinks` or `list sources` output into [`AudioDevice`] entries.
///
/// # Errors
/// Returns [`ServiceError::Json`] if `raw` is not valid JSON.
pub fn parse_pactl_devices_json(
    raw: &str,
    default_name: Option<&str>,
) -> Result<Vec<AudioDevice>, ServiceError> {
    let entries: Vec<serde_json::Value> = serde_json::from_str(raw)?;
    let mut devices = Vec::with_capacity(entries.len());

    for entry in entries {
        let props = entry.get("properties");
        let id = props
            .and_then(|p| p.get("object.id"))
            .and_then(|v| {
                v.as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .or_else(|| v.as_str().and_then(|s| s.parse::<u32>().ok()))
            })
            .or_else(|| {
                entry
                    .get("index")
                    .and_then(serde_json::Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
            });
        let Some(id) = id else { continue };

        let name = entry
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if name.ends_with(".monitor") {
            continue;
        }
        let description = entry
            .get("description")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&name)
            .to_owned();
        let muted = entry
            .get("mute")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let volume = parse_pactl_volume(entry.get("volume"));
        let volume_pct = volume_to_percent(volume);
        let is_default = default_name == Some(name.as_str());
        let active_port = entry
            .get("active_port")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let profile = props
            .and_then(|p| p.get("device.profile.description"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let state = entry
            .get("state")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown")
            .to_ascii_lowercase();

        devices.push(AudioDevice {
            id,
            name,
            description,
            volume,
            volume_pct,
            muted,
            is_default,
            active_port,
            profile,
            state,
        });
    }

    devices.sort_by_key(|d| (!d.is_default, d.id));
    Ok(devices)
}

/// Parses `pactl --format=json list sink-inputs` or `list source-outputs` into [`AudioStream`]
/// entries.
///
/// # Errors
/// Returns [`ServiceError::Json`] if `raw` is not valid JSON.
pub fn parse_pactl_streams_json(
    raw: &str,
    direction: AudioStreamDirection,
) -> Result<Vec<AudioStream>, ServiceError> {
    let entries: Vec<serde_json::Value> = serde_json::from_str(raw)?;
    let mut streams = Vec::with_capacity(entries.len());

    for entry in entries {
        let props = entry.get("properties");
        let id = props
            .and_then(|p| p.get("object.id"))
            .and_then(|v| {
                v.as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .or_else(|| v.as_str().and_then(|s| s.parse::<u32>().ok()))
            })
            .or_else(|| {
                entry
                    .get("index")
                    .and_then(serde_json::Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
            });
        let Some(id) = id else { continue };

        let get_prop = |k: &str| -> Option<String> {
            props
                .and_then(|p| p.get(k))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };

        let app_name =
            get_prop("application.name").or_else(|| get_prop("application.process.binary"));
        let name = get_prop("node.name")
            .or_else(|| app_name.clone())
            .unwrap_or_else(|| format!("stream-{id}"));
        let description = get_prop("media.name")
            .or_else(|| app_name.clone())
            .unwrap_or_else(|| name.clone());
        let muted = entry
            .get("mute")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let volume = parse_pactl_volume(entry.get("volume"));
        let volume_pct = volume_to_percent(volume);
        let corked = entry
            .get("corked")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);

        streams.push(AudioStream {
            id,
            name,
            description,
            app_name,
            sec_pid: None,
            direction,
            volume,
            volume_pct,
            muted,
            state: if corked { "idle" } else { "running" }.to_owned(),
        });
    }

    streams.sort_by_key(|s| s.id);
    Ok(streams)
}

fn parse_pactl_volume(volume_val: Option<&serde_json::Value>) -> f64 {
    let Some(obj) = volume_val.and_then(serde_json::Value::as_object) else {
        return 1.0;
    };
    let mut sum = 0.0;
    let mut count = 0usize;
    for ch in obj.values() {
        if let Some(pct_str) = ch.get("value_percent").and_then(serde_json::Value::as_str)
            && let Some(num) = pct_str.trim().strip_suffix('%')
            && let Ok(pct) = num.trim().parse::<f64>()
            && pct.is_finite()
        {
            sum += pct / 100.0;
            count += 1;
        }
    }
    if count == 0 {
        return 1.0;
    }
    clamp_volume(sum / (count as f64))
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
    let mut active_apps = BTreeSet::new();
    for node in &parsed.nodes {
        if node.is_active_playback
            && let Some(app) = node.app_name.as_deref()
            && !app.is_empty()
        {
            active_apps.insert(app.to_owned());
        }
    }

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

const VOLUME_SETTLE_DELAY: Duration = Duration::from_millis(150);
const VOLUME_OPTIMISTIC_HOLD: Duration = Duration::from_millis(400);

type ChangeCallback = Arc<dyn Fn(PipeWireSnapshot) + Send + Sync>;

struct PipeWireServiceInner {
    snapshot: RwLock<PipeWireSnapshot>,
    on_change: Mutex<Option<ChangeCallback>>,
    refresh_wake: Notify,
    pw_dump_program: String,
    wpctl_program: String,
    live: AtomicBool,
    pending_volumes: Mutex<HashMap<u32, f64>>,
    volume_holds: Mutex<HashMap<u32, (f64, Instant)>>,
    volume_writer_active: AtomicBool,
}

/// Reactive PipeWire / WirePlumber audio service.
#[derive(Clone)]
pub struct PipeWireService {
    inner: Arc<PipeWireServiceInner>,
}

impl PipeWireService {
    /// Creates an offline [`PipeWireService`] without invoking PipeWire tools.
    #[must_use]
    pub fn offline() -> Self {
        Self::offline_with_programs("pw-dump", "wpctl")
    }

    /// Creates an offline [`PipeWireService`] pinned to custom `pw-dump` / `wpctl` binary paths
    /// (ideal for deterministic mock-script tests).
    #[must_use]
    pub fn offline_with_programs(
        pw_dump_program: impl Into<String>,
        wpctl_program: impl Into<String>,
    ) -> Self {
        Self {
            inner: Arc::new(PipeWireServiceInner {
                snapshot: RwLock::new(PipeWireSnapshot::default()),
                on_change: Mutex::new(None),
                refresh_wake: Notify::new(),
                pw_dump_program: pw_dump_program.into(),
                wpctl_program: wpctl_program.into(),
                live: AtomicBool::new(false),
                pending_volumes: Mutex::new(HashMap::new()),
                volume_holds: Mutex::new(HashMap::new()),
                volume_writer_active: AtomicBool::new(false),
            }),
        }
    }

    /// Returns `true` when the background PipeWire watcher has been started via [`Self::start`].
    #[must_use]
    pub fn is_live(&self) -> bool {
        self.inner.live.load(Ordering::Acquire)
    }

    fn apply_optimistic_volume_to_snapshot(snap: &mut PipeWireSnapshot, node_id: u32, vol: f64) {
        let pct = volume_to_percent(vol);
        for sink in &mut snap.sinks {
            if sink.id == node_id {
                sink.volume = vol;
                sink.volume_pct = pct;
            }
        }
        for source in &mut snap.sources {
            if source.id == node_id {
                source.volume = vol;
                source.volume_pct = pct;
            }
        }
        for stream in &mut snap.streams {
            if stream.id == node_id {
                stream.volume = vol;
                stream.volume_pct = pct;
            }
        }
    }

    fn preserve_active_volume_holds(&self, snap: &mut PipeWireSnapshot) {
        let now = Instant::now();
        let active_holds: Vec<(u32, f64)> = {
            let mut holds = self
                .inner
                .volume_holds
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            holds.retain(|_, (_, at)| now.saturating_duration_since(*at) < VOLUME_OPTIMISTIC_HOLD);
            holds.iter().map(|(&id, &(vol, _))| (id, vol)).collect()
        };
        for (id, vol) in active_holds {
            Self::apply_optimistic_volume_to_snapshot(snap, id, vol);
        }
        let pending: Vec<(u32, f64)> = {
            let pending = self
                .inner
                .pending_volumes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            pending.iter().map(|(&id, &vol)| (id, vol)).collect()
        };
        for (id, vol) in pending {
            Self::apply_optimistic_volume_to_snapshot(snap, id, vol);
        }
    }

    /// Immediately updates `node_id`'s volume in the cached snapshot (non-blocking) and coalesces
    /// `wpctl set-volume` execution onto a single background Tokio task.
    pub fn set_volume_optimistic(
        &self,
        rt: &tokio::runtime::Handle,
        node_id: u32,
        volume: f64,
    ) -> PipeWireSnapshot {
        let clamped = clamp_volume(volume);
        let now = Instant::now();
        self.inner
            .volume_holds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(node_id, (clamped, now));
        self.inner
            .pending_volumes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(node_id, clamped);

        let updated_snap = {
            let mut guard = self
                .inner
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Self::apply_optimistic_volume_to_snapshot(&mut guard, node_id, clamped);
            guard.clone()
        };

        if !self.inner.volume_writer_active.swap(true, Ordering::AcqRel) {
            let service = self.clone();
            rt.spawn(async move {
                loop {
                    let batch: Vec<(u32, f64)> = {
                        let mut pending = service
                            .inner
                            .pending_volumes
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        pending.drain().collect()
                    };

                    if batch.is_empty() {
                        tokio::time::sleep(VOLUME_SETTLE_DELAY).await;
                        let has_more = !service
                            .inner
                            .pending_volumes
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .is_empty();
                        if has_more {
                            continue;
                        }
                        service
                            .inner
                            .volume_writer_active
                            .store(false, Ordering::Release);
                        let raced = !service
                            .inner
                            .pending_volumes
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .is_empty();
                        if raced
                            && !service
                                .inner
                                .volume_writer_active
                                .swap(true, Ordering::AcqRel)
                        {
                            continue;
                        }
                        service
                            .inner
                            .volume_holds
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .clear();
                        let _ = service.refresh_after_mutation().await;
                        break;
                    }

                    for (id, vol) in batch {
                        let id_str = id.to_string();
                        let vol_str = format!("{vol:.4}");
                        if let Err(err) = run_wpctl(
                            &service.inner.wpctl_program,
                            &["set-volume", "-l", "1.5", &id_str, &vol_str],
                        )
                        .await
                        {
                            tracing::debug!(node_id = id, error = %err, "coalesced wpctl set-volume failed");
                        }
                    }
                }
            });
        }

        updated_snap
    }

    /// Returns a cloned copy of the latest [`PipeWireSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> PipeWireSnapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replaces the in-memory snapshot directly (useful for headless tests).
    pub fn set_snapshot(&self, snapshot: PipeWireSnapshot) {
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
    }

    /// Updates the live microphone peak dBFS reading (normalized automatically over `-45..-15 dBFS`).
    pub fn update_mic_peak(
        &self,
        dbfs: f64,
        active: bool,
        node_id: Option<u32>,
        recorder_app: Option<String>,
    ) -> MicPeakSnapshot {
        let peak = MicPeakSnapshot {
            active,
            dbfs,
            normalized: if active { normalize_dbfs(dbfs) } else { 0.0 },
            node_id,
            recorder_app,
        };
        self.inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .mic_peak = peak.clone();
        peak
    }

    /// Immediately queries `pw-dump`, updates the in-memory [`PipeWireSnapshot`], and notifies
    /// any registered `on_change` listener when the snapshot changes.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `pw-dump` fails or outputs invalid JSON.
    pub async fn refresh_now(&self) -> Result<PipeWireSnapshot, ServiceError> {
        let parsed = query_pw_dump_audio(&self.inner.pw_dump_program).await?;
        let current_peak = self.snapshot().mic_peak;
        let mut next = build_snapshot_from_pw_dump(parsed, current_peak, true);
        self.preserve_active_volume_holds(&mut next);
        let changed = {
            let mut guard = self
                .inner
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *guard != next {
                *guard = next.clone();
                true
            } else {
                false
            }
        };
        if changed
            && let Some(cb) = self
                .inner
                .on_change
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        {
            cb(next.clone());
        }
        Ok(next)
    }

    /// Sets the default PipeWire output sink by node `id` via `wpctl set-default <id>` and
    /// immediately refreshes the snapshot.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `wpctl` fails.
    pub async fn set_default_sink(&self, id: u32) -> Result<PipeWireSnapshot, ServiceError> {
        run_wpctl(&self.inner.wpctl_program, &["set-default", &id.to_string()]).await?;
        self.refresh_after_mutation().await
    }

    /// Sets the default PipeWire input source by node `id` via `wpctl set-default <id>` and
    /// immediately refreshes the snapshot.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `wpctl` fails.
    pub async fn set_default_source(&self, id: u32) -> Result<PipeWireSnapshot, ServiceError> {
        run_wpctl(&self.inner.wpctl_program, &["set-default", &id.to_string()]).await?;
        self.refresh_after_mutation().await
    }

    /// Sets volume for `node_id` clamped to `0.0..=1.5` via `wpctl set-volume -l 1.5 <id> <vol>`
    /// and immediately refreshes the snapshot.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `wpctl` fails.
    pub async fn set_volume(
        &self,
        node_id: u32,
        volume: f64,
    ) -> Result<PipeWireSnapshot, ServiceError> {
        let clamped = clamp_volume(volume);
        let id_str = node_id.to_string();
        let vol_str = format!("{clamped:.4}");
        run_wpctl(
            &self.inner.wpctl_program,
            &["set-volume", "-l", "1.5", &id_str, &vol_str],
        )
        .await?;
        self.refresh_after_mutation().await
    }

    /// Sets mute state for `node_id` via `wpctl set-mute <id> <1|0>` and immediately refreshes.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `wpctl` fails.
    pub async fn set_muted(
        &self,
        node_id: u32,
        muted: bool,
    ) -> Result<PipeWireSnapshot, ServiceError> {
        let id_str = node_id.to_string();
        let flag = if muted { "1" } else { "0" };
        run_wpctl(&self.inner.wpctl_program, &["set-mute", &id_str, flag]).await?;
        self.refresh_after_mutation().await
    }

    /// Toggles mute state for `node_id` via `wpctl set-mute <id> toggle` and immediately refreshes.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `wpctl` fails.
    pub async fn toggle_mute(&self, node_id: u32) -> Result<PipeWireSnapshot, ServiceError> {
        let id_str = node_id.to_string();
        run_wpctl(&self.inner.wpctl_program, &["set-mute", &id_str, "toggle"]).await?;
        self.refresh_after_mutation().await
    }

    /// Sets volume for playback/record stream `id` clamped to `0.0..=1.5` and immediately refreshes.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `wpctl` fails.
    pub async fn set_stream_volume(
        &self,
        id: u32,
        volume: f64,
    ) -> Result<PipeWireSnapshot, ServiceError> {
        self.set_volume(id, volume).await
    }

    /// Sets mute state for playback/record stream `id` and immediately refreshes.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `wpctl` fails.
    pub async fn set_stream_muted(
        &self,
        id: u32,
        muted: bool,
    ) -> Result<PipeWireSnapshot, ServiceError> {
        self.set_muted(id, muted).await
    }

    async fn refresh_after_mutation(&self) -> Result<PipeWireSnapshot, ServiceError> {
        self.inner.refresh_wake.notify_one();
        match self.refresh_now().await {
            Ok(snap) => Ok(snap),
            Err(err) => {
                tracing::debug!(error = %err, "post-mutation pw-dump refresh failed; returning cached snapshot");
                Ok(self.snapshot())
            }
        }
    }

    /// Starts the async PipeWire node monitor on `rt`. Fails over gracefully to offline state when
    /// `pw-dump` / PipeWire is unavailable.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_change: impl Fn(PipeWireSnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        self.inner.live.store(true, Ordering::Release);
        let service = self.clone();
        let on_change: ChangeCallback = Arc::new(on_change);
        *self
            .inner
            .on_change
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&on_change));

        rt.spawn(async move {
            let mut poll_delay = Duration::from_secs(3);
            while running.load(Ordering::Acquire) {
                match query_pw_dump_audio(&service.inner.pw_dump_program).await {
                    Ok(parsed) => {
                        let current_peak = service.snapshot().mic_peak;
                        let mut next = build_snapshot_from_pw_dump(parsed, current_peak, true);
                        service.preserve_active_volume_holds(&mut next);
                        let changed = {
                            let mut guard = service
                                .inner
                                .snapshot
                                .write()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if *guard != next {
                                *guard = next.clone();
                                true
                            } else {
                                false
                            }
                        };
                        if changed {
                            poll_delay = Duration::from_secs(3);
                            on_change(next);
                        } else {
                            poll_delay = (poll_delay * 2).min(Duration::from_secs(15));
                        }
                    }
                    Err(err) => {
                        tracing::debug!(error = %err, "PipeWire unavailable; backing off");
                        poll_delay = (poll_delay * 2).min(Duration::from_secs(30));
                    }
                }
                tokio::select! {
                    () = tokio::time::sleep(poll_delay) => {}
                    () = service.inner.refresh_wake.notified() => {
                        poll_delay = Duration::from_secs(3);
                    }
                }
            }
        })
    }
}

async fn query_pw_dump_audio(program: &str) -> Result<ParsedPwDump, ServiceError> {
    let res = process_run(ProcessRunSpec {
        program: program.to_owned(),
        args: Vec::new(),
        stdin: None,
        timeout_ms: Some(PW_DUMP_TIMEOUT_MS),
        cwd: None,
        env: BTreeMap::new(),
    })
    .await?;
    if res.timed_out {
        return Err(ServiceError::Dbus(format!(
            "pw-dump timed out after {PW_DUMP_TIMEOUT_MS}ms"
        )));
    }
    if res.exit_code != 0 {
        return Err(ServiceError::Dbus(format!(
            "pw-dump exited with {}",
            res.exit_code
        )));
    }
    parse_pw_dump_audio(&res.stdout)
}

async fn run_wpctl(program: &str, args: &[&str]) -> Result<(), ServiceError> {
    let res = process_run(ProcessRunSpec {
        program: program.to_owned(),
        args: args.iter().map(|s| (*s).to_owned()).collect(),
        stdin: None,
        timeout_ms: Some(WPCTL_TIMEOUT_MS),
        cwd: None,
        env: BTreeMap::new(),
    })
    .await?;
    if res.timed_out {
        return Err(ServiceError::Dbus(format!(
            "wpctl timed out after {WPCTL_TIMEOUT_MS}ms"
        )));
    }
    if res.exit_code != 0 {
        return Err(ServiceError::Dbus(format!(
            "wpctl exited with {}: {}",
            res.exit_code,
            res.stderr.trim()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_dbfs_and_clamps_volume() {
        assert!((normalize_dbfs(-96.0) - 0.0).abs() < 1e-6);
        assert!((normalize_dbfs(-45.0) - 0.0).abs() < 1e-6);
        assert!((normalize_dbfs(-30.0) - 0.5).abs() < 1e-6);
        assert!((normalize_dbfs(-15.0) - 1.0).abs() < 1e-6);
        assert!((normalize_dbfs(f64::NAN) - 0.0).abs() < 1e-6);

        let loud = 32_767i16.to_le_bytes();
        assert!(pcm_s16le_peak_dbfs(&loud) > -0.1);
        assert!((pcm_s16le_peak_dbfs(&[0, 0, 0, 0]) - DBFS_SILENCE).abs() < 1e-6);

        assert_eq!(volume_to_percent(0.75), 75);
        assert_eq!(volume_to_percent(2.5), 150);
        assert_eq!(volume_to_percent(-1.0), 0);
        assert_eq!(volume_to_percent(f64::NAN), 0);
    }

    #[test]
    fn parses_pw_dump_sinks_sources_streams_and_defaults() {
        let dump = r#"[
            {
                "id": 10,
                "type": "PipeWire:Interface:Metadata",
                "props": { "metadata.name": "default" },
                "metadata": [
                    { "key": "default.audio.sink", "value": { "name": "alsa_output.speakers" } },
                    { "key": "default.audio.source", "value": { "name": "alsa_input.mic" } }
                ]
            },
            {
                "id": 42,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "state": "running",
                    "props": {
                        "node.name": "alsa_output.speakers",
                        "node.description": "Built-in Speakers",
                        "media.class": "Audio/Sink"
                    },
                    "params": {
                        "Props": [{ "mute": false, "channelVolumes": [0.125, 0.125] }]
                    }
                }
            },
            {
                "id": 43,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "state": "idle",
                    "props": {
                        "node.name": "alsa_input.mic",
                        "node.description": "USB Mic",
                        "media.class": "Audio/Source"
                    },
                    "params": {
                        "Props": [{ "mute": true, "channelVolumes": [1.0] }]
                    }
                }
            },
            {
                "id": 44,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "state": "running",
                    "props": {
                        "node.name": "spotify",
                        "media.class": "Stream/Output/Audio",
                        "application.name": "Spotify"
                    }
                }
            }
        ]"#;

        let parsed = parse_pw_dump_audio(dump).expect("parse pw-dump");
        assert_eq!(parsed.sinks.len(), 1);
        assert_eq!(parsed.default_sink_id, Some(42));
        // cbrt(0.125) == 0.5 -> 50%
        assert_eq!(parsed.sinks[0].volume_pct, 50);
        assert!(parsed.sinks[0].is_default);
        assert_eq!(parsed.sources.len(), 1);
        assert_eq!(parsed.default_source_id, Some(43));
        assert!(parsed.sources[0].muted);

        let snap = build_snapshot_from_pw_dump(parsed, MicPeakSnapshot::default(), true);
        assert_eq!(snap.active_playback_apps, vec!["Spotify".to_owned()]);
        assert_eq!(snap.playback_streams().len(), 1);
        assert!(snap.default_sink().is_some());
        assert!(snap.default_source().is_some());
    }

    #[test]
    fn resolves_kernel_sec_pid_via_client_id_ignoring_spoofed_application_pid_and_detects_video_streams()
     {
        let dump = r#"[
            {
                "id": 100,
                "type": "PipeWire:Interface:Client",
                "info": {
                    "props": {
                        "pipewire.sec.pid": 4242,
                        "application.process.id": 9999
                    }
                }
            },
            {
                "id": 101,
                "type": "PipeWire:Interface:Client",
                "info": {
                    "props": {
                        "pipewire.sec.pid": "5150"
                    }
                }
            },
            {
                "id": 200,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "state": "running",
                    "props": {
                        "node.name": "spotify-audio",
                        "media.class": "Stream/Output/Audio",
                        "application.name": "Spotify",
                        "client.id": 100,
                        "application.process.id": 9999
                    }
                }
            },
            {
                "id": 201,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "state": "running",
                    "props": {
                        "node.name": "obs-video-out",
                        "media.class": "Stream/Output/Video",
                        "application.name": "OBS",
                        "client.id": 101
                    }
                }
            },
            {
                "id": 202,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "state": "running",
                    "props": {
                        "node.name": "zoom-cam-in",
                        "media.class": "Stream/Input/Video",
                        "application.name": "Zoom",
                        "client.id": 101
                    }
                }
            },
            {
                "id": 203,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "state": "idle",
                    "props": {
                        "node.name": "idle-video",
                        "media.class": "Stream/Input/Video",
                        "application.name": "IdleCam",
                        "client.id": 101
                    }
                }
            },
            {
                "id": 204,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "state": "running",
                    "props": {
                        "node.name": "unverified-stream",
                        "media.class": "Stream/Output/Audio",
                        "application.name": "Spoofer",
                        "application.process.id": 7777
                    }
                }
            }
        ]"#;

        let parsed = parse_pw_dump_audio(dump).expect("parse pw-dump");
        let n200 = parsed.nodes.iter().find(|n| n.id == 200).expect("node 200");
        assert_eq!(n200.sec_pid, Some(4242));
        assert!(n200.is_active_playback);
        assert!(n200.is_active_media_stream());
        assert!(!n200.is_active_video_stream);

        let s200 = parsed
            .streams
            .iter()
            .find(|s| s.id == 200)
            .expect("stream 200");
        assert_eq!(s200.sec_pid, Some(4242));

        let n201 = parsed.nodes.iter().find(|n| n.id == 201).expect("node 201");
        assert_eq!(n201.sec_pid, Some(5150));
        assert!(n201.is_active_video_stream);
        assert!(n201.is_active_media_stream());

        let n202 = parsed.nodes.iter().find(|n| n.id == 202).expect("node 202");
        assert_eq!(n202.sec_pid, Some(5150));
        assert!(n202.is_active_video_stream);
        assert!(n202.is_active_media_stream());

        let n203 = parsed.nodes.iter().find(|n| n.id == 203).expect("node 203");
        assert_eq!(n203.sec_pid, Some(5150));
        assert!(!n203.is_active_video_stream);
        assert!(!n203.is_active_media_stream());

        // Never falls back to client-supplied application.process.id.
        let n204 = parsed.nodes.iter().find(|n| n.id == 204).expect("node 204");
        assert_eq!(n204.sec_pid, None);
        let s204 = parsed
            .streams
            .iter()
            .find(|s| s.id == 204)
            .expect("stream 204");
        assert_eq!(s204.sec_pid, None);
    }
}
