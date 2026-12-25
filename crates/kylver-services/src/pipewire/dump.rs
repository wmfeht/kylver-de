// SPDX-License-Identifier: MIT

//! Two-pass PipeWire dump decoding: index clients and routes before resolving nodes.
use super::{
    AudioDevice, AudioStream, AudioStreamDirection, ParsedPwDump, PipeWireChange, PipeWireNode,
    ServiceError, clamp_volume, is_screen_recorder_app, volume_to_percent,
};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Default)]
struct DeviceRouteMeta {
    profile: Option<String>,
    output_port: Option<String>,
    input_port: Option<String>,
}

#[derive(Default)]
struct DumpIndex {
    default_sink: Option<String>,
    configured_sink: Option<String>,
    default_source: Option<String>,
    configured_source: Option<String>,
    devices: HashMap<u32, DeviceRouteMeta>,
    client_sec_pids: HashMap<u32, u32>,
}

fn entry_id(entry: &Value) -> Option<u32> {
    entry.get("id")?.as_u64()?.try_into().ok()
}

fn description(value: &Value) -> Option<String> {
    value
        .get("description")
        .or_else(|| value.get("name"))?
        .as_str()
        .and_then(nonempty)
}

fn nonempty(s: &str) -> Option<String> {
    Some(s.trim()).filter(|s| !s.is_empty()).map(str::to_owned)
}

impl DeviceRouteMeta {
    fn parse(entry: &Value) -> Self {
        let params = entry.get("info").and_then(|i| i.get("params"));
        let list = |key: &str| {
            params
                .and_then(|p| p.get(key))
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice)
        };
        let mut meta = Self {
            profile: list("Profile").first().and_then(description),
            ..Self::default()
        };
        for route in list("Route") {
            let dir = route
                .get("direction")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let desc = description(route);
            if dir.eq_ignore_ascii_case("Output") && meta.output_port.is_none() {
                meta.output_port = desc;
            } else if dir.eq_ignore_ascii_case("Input") && meta.input_port.is_none() {
                meta.input_port = desc;
            }
        }
        meta
    }
}

impl DumpIndex {
    fn collect<'a>(entries: impl Iterator<Item = &'a Value>) -> Self {
        let mut index = Self::default();
        for entry in entries {
            match entry.get("type").and_then(Value::as_str) {
                Some("PipeWire:Interface:Client") => index.client(entry),
                Some("PipeWire:Interface:Metadata") => index.metadata(entry),
                Some("PipeWire:Interface:Device") => {
                    if let Some(id) = entry_id(entry) {
                        index.devices.insert(id, DeviceRouteMeta::parse(entry));
                    }
                }
                _ => {}
            }
        }
        index.default_sink = index.default_sink.or(index.configured_sink.take());
        index.default_source = index.default_source.or(index.configured_source.take());
        index
    }

    fn client(&mut self, entry: &Value) {
        let Some(client_id) = entry_id(entry) else {
            return;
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
            self.client_sec_pids.insert(client_id, pid);
        }
    }

    fn metadata(&mut self, entry: &Value) {
        let is_default_meta = entry
            .get("props")
            .and_then(|p| p.get("metadata.name"))
            .and_then(Value::as_str)
            == Some("default");
        if !is_default_meta {
            return;
        }
        let Some(items) = entry.get("metadata").and_then(Value::as_array) else {
            return;
        };
        for item in items {
            let Some(key) = item.get("key").and_then(Value::as_str) else {
                continue;
            };
            let Some(name) = extract_metadata_name(item.get("value")) else {
                continue;
            };
            match key {
                "default.audio.sink" => self.default_sink = Some(name),
                "default.configured.audio.sink" => self.configured_sink = Some(name),
                "default.audio.source" => self.default_source = Some(name),
                "default.configured.audio.source" => self.configured_source = Some(name),
                _ => {}
            }
        }
    }
}

/// Parses `pw-dump` JSON output into nodes, sinks, sources, streams, and default device IDs.
///
/// # Errors
/// Returns [`ServiceError::Json`] if `raw` is not valid JSON.
pub fn parse_pw_dump_audio(raw: &str) -> Result<ParsedPwDump, ServiceError> {
    let entries: Vec<Value> = serde_json::from_str(raw)?;
    Ok(parse_pw_dump_audio_entries(&entries))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DefaultOutputInfo {
    pub(crate) node_id: u32,
    pub(crate) device_id: String,
    pub(crate) muted: bool,
    pub(crate) volume_pct: u32,
}

pub(super) fn inspect_default_output_detail(raw: &str) -> Option<DefaultOutputInfo> {
    let entries: Vec<Value> = serde_json::from_str(raw).ok()?;
    let defaults = entries
        .iter()
        .filter(|entry| {
            entry["type"] == "PipeWire:Interface:Metadata"
                && entry["props"]["metadata.name"] == "default"
        })
        .flat_map(|entry| entry["metadata"].as_array().into_iter().flatten())
        .filter(|item| item["subject"] == 0 && item["key"] == "default.audio.sink");
    let default = observed_sink_name(&unique(defaults)?["value"])?;
    let sinks = entries.iter().filter(|entry| {
        let props = &entry["info"]["props"];
        entry["type"] == "PipeWire:Interface:Node"
            && props["node.name"] == default
            && props["media.class"].as_str().is_some_and(is_sink_class)
    });
    let sink = unique(sinks)?;
    let node_id = entry_id(sink)?;
    unique(
        entries
            .iter()
            .filter(|entry| entry_id(entry) == Some(node_id)),
    )?;
    let props = sink["info"]["params"]["Props"].as_array()?;
    let (muted, volume) = observed_props(props)?;
    Some(DefaultOutputInfo {
        node_id,
        device_id: format!("{node_id}:{default}"),
        muted,
        volume_pct: u32::from(volume_to_percent(volume)),
    })
}

fn observed_props(props: &[Value]) -> Option<(bool, f64)> {
    if !props.iter().all(Value::is_object) {
        return None;
    }
    let mute_props = unique(props.iter().filter(|prop| prop.get("mute").is_some()))?;
    let muted = mute_props["mute"].as_bool()?;
    let volume_props = unique(
        props
            .iter()
            .filter(|prop| prop.get("channelVolumes").is_some() || prop.get("volume").is_some()),
    )?;
    let volume = observed_volume(volume_props)?;
    Some((muted, volume))
}

#[cfg(all(test, debug_assertions))]
pub(super) fn inspect_default_output(raw: &str) -> Option<(bool, u32)> {
    let detail = inspect_default_output_detail(raw)?;
    Some((detail.muted, detail.volume_pct))
}

fn observed_sink_name(value: &Value) -> Option<String> {
    let name = match value.as_str() {
        Some(raw) => match serde_json::from_str::<Value>(raw) {
            Ok(decoded) => decoded["name"].as_str()?.to_owned(),
            Err(_) => raw.to_owned(),
        },
        None => value["name"].as_str()?.to_owned(),
    };
    (!name.trim().is_empty()).then_some(name)
}

fn unique<T>(mut items: impl Iterator<Item = T>) -> Option<T> {
    let first = items.next()?;
    items.next().is_none().then_some(first)
}

fn observed_volume(props: &Value) -> Option<f64> {
    let Some(channels) = props.get("channelVolumes") else {
        return scalar_volume(props);
    };
    let channels = channels.as_array()?;
    if channels
        .iter()
        .any(|value| !value.as_f64().is_some_and(|v| v.is_finite() && v >= 0.0))
    {
        return None;
    }
    channel_volume(channels)
}

pub(super) fn parse_setting(
    raw: &str,
    node_id: u32,
    change: PipeWireChange,
) -> Result<(ParsedPwDump, bool), ServiceError> {
    let entries: Vec<Value> = serde_json::from_str(raw)?;
    let parsed = parse_pw_dump_audio_entries(&entries);
    let info = entries
        .iter()
        .find(|entry| {
            entry_id(entry) == Some(node_id) && entry["type"] == "PipeWire:Interface:Node"
        })
        .and_then(|node| node.get("info"));
    let (volume, muted) = extract_node_volume_and_mute(info);
    let observed = match change {
        PipeWireChange::Volume(_) => volume.is_some(),
        PipeWireChange::Muted(_) => muted.is_some(),
        PipeWireChange::Default { sink: true } => parsed.default_sink_id.is_some(),
        PipeWireChange::Default { sink: false } => parsed.default_source_id.is_some(),
    };
    Ok((parsed, observed))
}

pub(super) fn parse_pw_dump_audio_values<'a>(
    entries: impl Iterator<Item = &'a Value> + Clone,
) -> ParsedPwDump {
    let index = DumpIndex::collect(entries.clone());
    let mut dump = ParsedPwDump::default();
    for entry in entries {
        if entry.get("type").and_then(Value::as_str) == Some("PipeWire:Interface:Node")
            && let Some(id) = entry_id(entry)
        {
            index.add_node(&mut dump, id, entry.get("info"));
        }
    }
    dump.nodes.sort_by_key(|n| n.id);
    dump.sinks.sort_by_key(|s| (!s.is_default, s.id));
    dump.sources.sort_by_key(|s| (!s.is_default, s.id));
    dump.streams.sort_by_key(|s| s.id);
    dump.default_sink_id = dump.sinks.iter().find(|s| s.is_default).map(|s| s.id);
    dump.default_source_id = dump.sources.iter().find(|s| s.is_default).map(|s| s.id);
    dump
}

fn parse_pw_dump_audio_entries(entries: &[Value]) -> ParsedPwDump {
    parse_pw_dump_audio_values(entries.iter())
}

struct NodeProperties<'a>(Option<&'a Value>);
impl NodeProperties<'_> {
    fn text(&self, k: &str) -> Option<String> {
        self.0?.get(k)?.as_str().and_then(nonempty)
    }

    fn id(&self, k: &str) -> Option<u32> {
        self.0.and_then(|p| p.get(k)).and_then(|v| {
            v.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .or_else(|| v.as_str().and_then(|s| s.parse::<u32>().ok()))
        })
    }
}

fn video_class(media_class: &str) -> bool {
    media_class.eq_ignore_ascii_case("Stream/Output/Video")
        || media_class.eq_ignore_ascii_case("Stream/Input/Video")
        || media_class.eq_ignore_ascii_case("Video/Stream/Output")
        || media_class.eq_ignore_ascii_case("Video/Stream/Input")
}

fn audio_direction(media_class: &str) -> Option<AudioStreamDirection> {
    let playback = media_class.eq_ignore_ascii_case("Stream/Output/Audio")
        || media_class.eq_ignore_ascii_case("Audio/Stream/Output");
    let record = media_class.eq_ignore_ascii_case("Stream/Input/Audio")
        || media_class.eq_ignore_ascii_case("Audio/Stream/Input");
    if playback {
        Some(AudioStreamDirection::Playback)
    } else if record {
        Some(AudioStreamDirection::Record)
    } else {
        None
    }
}

impl DumpIndex {
    fn add_node(&self, dump: &mut ParsedPwDump, id: u32, info: Option<&Value>) {
        let state = info
            .and_then(|i| i.get("state"))
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned();
        let props = NodeProperties(info.and_then(|i| i.get("props")));
        let name = props.text("node.name").unwrap_or_default();
        let description = props
            .text("node.description")
            .or_else(|| props.text("node.nick"))
            .unwrap_or_else(|| name.clone());
        let media_class = props.text("media.class").unwrap_or_default();
        let app_name = props
            .text("application.name")
            .or_else(|| props.text("application.process.binary"));
        let sec_pid = props
            .id("client.id")
            .and_then(|cid| self.client_sec_pids.get(&cid).copied());

        let is_running = state.eq_ignore_ascii_case("running");
        let direction = audio_direction(&media_class);
        let is_video_stream = video_class(&media_class);
        let is_active_playback = is_running && direction == Some(AudioStreamDirection::Playback);
        let is_active_audio_capture = is_running && direction == Some(AudioStreamDirection::Record);
        let is_active_video_stream = is_running && is_video_stream;
        let is_recording_mic =
            is_active_audio_capture && app_name.as_deref().is_some_and(is_screen_recorder_app);

        let node = PipeWireNode {
            id,
            name,
            description,
            media_class,
            app_name,
            sec_pid,
            state,
            is_active_playback,
            is_active_audio_capture,
            is_active_video_stream,
            is_recording_mic,
        };
        dump.nodes.push(node.clone());
        self.add_audio(
            dump,
            node,
            NodeAudio {
                info,
                props,
                direction,
            },
        );
    }

    fn add_audio(&self, dump: &mut ParsedPwDump, node: PipeWireNode, audio: NodeAudio<'_>) {
        let NodeAudio {
            info,
            props,
            direction,
        } = audio;
        let PipeWireNode {
            id,
            name,
            description,
            media_class,
            app_name,
            sec_pid,
            state,
            ..
        } = node;
        let (volume, muted) = extract_node_volume_and_mute(info);
        let volume = volume.unwrap_or(1.0);
        let muted = muted.unwrap_or(false);
        let volume_pct = volume_to_percent(volume);
        let dev_meta = props.id("device.id").and_then(|did| self.devices.get(&did));
        let profile = props
            .text("device.profile.description")
            .or_else(|| dev_meta.and_then(|m| m.profile.clone()));

        let (devices, default, active_port) = if is_sink_class(&media_class) {
            let port = props
                .text("port.alias")
                .or_else(|| dev_meta.and_then(|m| m.output_port.clone()));
            (&mut dump.sinks, self.default_sink.as_deref(), port)
        } else if is_source_class(&media_class) && !name.ends_with(".monitor") {
            let port = props
                .text("port.alias")
                .or_else(|| dev_meta.and_then(|m| m.input_port.clone()));
            (&mut dump.sources, self.default_source.as_deref(), port)
        } else {
            let Some(direction) = direction else { return };
            dump.streams.push(AudioStream {
                id,
                name,
                description,
                app_name,
                sec_pid,
                direction,
                volume,
                volume_pct,
                muted,
                state,
            });
            return;
        };
        devices.push(AudioDevice {
            is_default: default == Some(name.as_str()),
            id,
            name,
            description,
            volume,
            volume_pct,
            muted,
            active_port,
            profile,
            state,
        });
    }
}

struct NodeAudio<'a> {
    info: Option<&'a Value>,
    props: NodeProperties<'a>,
    direction: Option<AudioStreamDirection>,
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

fn extract_metadata_name(value: Option<&Value>) -> Option<String> {
    let val = value?;
    let name = |v: &Value| v.get("name").and_then(Value::as_str).and_then(nonempty);
    if val.is_object() {
        return name(val);
    }
    let s = val.as_str()?;
    serde_json::from_str::<Value>(s)
        .ok()
        .as_ref()
        .and_then(name)
        .or_else(|| nonempty(s))
}

fn channel_volume(channels: &[Value]) -> Option<f64> {
    let vals: Vec<f64> = channels
        .iter()
        .filter_map(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .collect();
    if vals.is_empty() {
        return None;
    }
    let sum: f64 = vals.iter().sum();
    let avg_cubic = sum / (vals.len() as f64);
    if !avg_cubic.is_finite() {
        return None;
    }
    Some(clamp_volume(avg_cubic.cbrt()))
}

fn scalar_volume(prop: &Value) -> Option<f64> {
    prop.get("volume")?
        .as_f64()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|v| clamp_volume(v.cbrt()))
}

fn extract_node_volume_and_mute(info: Option<&Value>) -> (Option<f64>, Option<bool>) {
    let Some(props_arr) = info
        .and_then(|i| i.get("params"))
        .and_then(|p| p.get("Props"))
        .and_then(Value::as_array)
    else {
        return (None, None);
    };

    let mut volume: Option<f64> = None;
    let mut muted = None;

    for prop_obj in props_arr {
        if let Some(m) = prop_obj.get("mute").and_then(Value::as_bool) {
            muted = Some(m);
        }
        if let Some(channels) = prop_obj.get("channelVolumes").and_then(Value::as_array) {
            volume = channel_volume(channels).or(volume);
        } else if volume.is_none() {
            volume = scalar_volume(prop_obj);
        }
    }

    (volume, muted)
}
