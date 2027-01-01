// SPDX-License-Identifier: MIT

use super::routing::{
    AudioDeviceIdentity, AudioRoutingCapabilities, AudioStreamRouting, ObservedAudioLink,
    ObservedRoute,
};
use super::{
    AudioDevice, AudioStream, AudioStreamDirection, ParsedPwDump, PipeWireChange, PipeWireNode,
    ServiceError, clamp_volume, is_mic_monitor_stream, is_screen_recorder_app, volume_to_percent,
};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Default)]
struct DeviceRouteMeta {
    profile: Option<String>,
    output_port: Option<String>,
    input_port: Option<String>,
    device_name: Option<String>,
}

#[derive(Default)]
struct DumpIndex {
    default_sink: Option<String>,
    configured_sink: Option<String>,
    default_source: Option<String>,
    configured_source: Option<String>,
    has_default_metadata: bool,
    wireplumber_active: bool,
    devices: HashMap<u32, DeviceRouteMeta>,
    client_sec_pids: HashMap<u32, u32>,
    client_app_ids: HashMap<u32, String>,
    links: BTreeMap<(u32, u32), u16>,
    node_names: HashMap<u32, String>,
    excluded_node_ids: HashSet<u32>,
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
            device_name: entry
                .get("info")
                .and_then(|i| i.get("props"))
                .and_then(|p| p.get("device.name"))
                .and_then(Value::as_str)
                .and_then(nonempty),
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
                Some("PipeWire:Interface:Link") => index.link(entry),
                Some("PipeWire:Interface:Device") => {
                    if let Some(id) = entry_id(entry) {
                        index.devices.insert(id, DeviceRouteMeta::parse(entry));
                    }
                }
                Some("PipeWire:Interface:Node") => index.record_node_name(entry),
                _ => {}
            }
        }
        index.links.retain(|&(out_id, in_id), _| {
            !index.excluded_node_ids.contains(&out_id) && !index.excluded_node_ids.contains(&in_id)
        });
        index.default_sink = index.default_sink.or(index.configured_sink.take());
        index.default_source = index.default_source.or(index.configured_source.take());
        index
    }

    fn record_node_name(&mut self, entry: &Value) {
        let Some(id) = entry_id(entry) else {
            return;
        };
        let props = NodeProperties(entry.get("info").and_then(|i| i.get("props")));
        let name = props.text("node.name").unwrap_or_default();
        let app_name = props
            .text("application.name")
            .or_else(|| props.text("application.process.binary"));
        if is_mic_monitor_stream(&name, app_name.as_deref()) {
            self.excluded_node_ids.insert(id);
            return;
        }
        let label = props
            .text("node.description")
            .or_else(|| props.text("node.name"))
            .unwrap_or_else(|| format!("Node {id}"));
        self.node_names.insert(id, label);
    }

    fn client(&mut self, entry: &Value) {
        let Some(client_id) = entry_id(entry) else {
            return;
        };
        let props = entry
            .get("info")
            .and_then(|i| i.get("props"))
            .or_else(|| entry.get("props"));
        // Strictly trust kernel socket credentials (`pipewire.sec.pid`), never client-supplied
        // `application.process.id`.
        let sec_pid = props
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
        let client_props = NodeProperties(props);
        if let Some(app_id) = client_props
            .text("pipewire.access.portal.app_id")
            .or_else(|| client_props.text("application.id"))
            .or_else(|| client_props.text("application.process.binary"))
        {
            self.client_app_ids.insert(client_id, app_id);
        }
        let app_name = client_props.text("application.name");
        let binary = client_props.text("application.process.binary");
        if app_name
            .as_deref()
            .is_some_and(|n| n.to_ascii_lowercase().contains("wireplumber"))
            || binary
                .as_deref()
                .is_some_and(|b| b.eq_ignore_ascii_case("wireplumber"))
        {
            self.wireplumber_active = true;
        }
    }

    fn link(&mut self, entry: &Value) {
        let Some(info) = entry.get("info") else {
            return;
        };
        if info
            .get("state")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("error"))
        {
            return;
        }
        let props = NodeProperties(info.get("props"));
        let out_id = json_u32(info.get("output-node-id")).or_else(|| props.id("link.output.node"));
        let in_id = json_u32(info.get("input-node-id")).or_else(|| props.id("link.input.node"));
        if let (Some(out_node), Some(in_node)) = (out_id, in_id) {
            let count = self.links.entry((out_node, in_node)).or_insert(0);
            *count = count.saturating_add(1);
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
        self.has_default_metadata = true;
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

pub fn parse_pw_dump_audio(raw: &str) -> Result<ParsedPwDump, ServiceError> {
    let entries: Vec<Value> = serde_json::from_str(raw)?;
    Ok(parse_pw_dump_audio_entries(&entries))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DefaultOutputInfo {
    pub node_id: u32,
    pub device_id: String,
    pub muted: bool,
    pub volume_pct: u32,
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
    dump.sinks.sort_by_key(|s| s.id);
    dump.sources.sort_by_key(|s| s.id);
    dump.streams.sort_by_key(|s| s.id);
    dump.default_sink_id = dump.sinks.iter().find(|s| s.is_default).map(|s| s.id);
    dump.default_source_id = dump.sources.iter().find(|s| s.is_default).map(|s| s.id);
    index.finalize_routing(&mut dump);
    dump
}

fn json_u32(val: Option<&Value>) -> Option<u32> {
    val.and_then(|v| {
        v.as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u32>().ok()))
    })
}

fn json_u64(val: Option<&Value>) -> Option<u64> {
    val.and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
    })
}

fn json_bool(val: Option<&Value>) -> Option<bool> {
    val.and_then(|v| {
        v.as_bool().or_else(|| {
            v.as_str()
                .and_then(|s| match s.trim().to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" => Some(true),
                    "false" | "0" | "no" => Some(false),
                    _ => None,
                })
        })
    })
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
        json_u32(self.0.and_then(|p| p.get(k)))
    }

    fn serial(&self, k: &str) -> Option<u64> {
        json_u64(self.0.and_then(|p| p.get(k)))
    }

    fn flag(&self, k: &str) -> bool {
        json_bool(self.0.and_then(|p| p.get(k))).unwrap_or(false)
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
        if is_mic_monitor_stream(&name, app_name.as_deref()) {
            return;
        }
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
        let (volume, muted) = extract_node_volume_and_mute(audio.info);
        let volume = volume.unwrap_or(1.0);
        let muted = muted.unwrap_or(false);
        let volume_pct = volume_to_percent(volume);
        let object_serial = audio.props.serial("object.serial");

        if is_sink_class(&node.media_class) {
            self.push_device(
                dump,
                DeviceNodeInput {
                    node,
                    props: audio.props,
                    slot: DeviceSlot::Sink,
                    volume,
                    volume_pct,
                    muted,
                    object_serial,
                },
            );
        } else if is_source_class(&node.media_class) && !node.name.ends_with(".monitor") {
            self.push_device(
                dump,
                DeviceNodeInput {
                    node,
                    props: audio.props,
                    slot: DeviceSlot::Source,
                    volume,
                    volume_pct,
                    muted,
                    object_serial,
                },
            );
        } else if let Some(direction) = audio.direction {
            let stream_routing = self.build_stream_routing(&audio.props, object_serial, &node.name);
            let app_id = stream_routing.app_id.clone();
            let media_role = stream_routing.media_role.clone();
            dump.routing.stream_meta.insert(node.id, stream_routing);
            dump.streams.push(AudioStream {
                id: node.id,
                name: node.name,
                description: node.description,
                app_name: node.app_name,
                app_id,
                media_role,
                sec_pid: node.sec_pid,
                direction,
                volume,
                volume_pct,
                muted,
                state: node.state,
            });
        }
    }

    fn push_device(&self, dump: &mut ParsedPwDump, input: DeviceNodeInput<'_>) {
        let DeviceNodeInput {
            node,
            props,
            slot,
            volume,
            volume_pct,
            muted,
            object_serial,
        } = input;
        let dev_meta = props.id("device.id").and_then(|did| self.devices.get(&did));
        let profile = props
            .text("device.profile.description")
            .or_else(|| dev_meta.and_then(|m| m.profile.clone()));
        let (devices, default, active_port, can_test_sound) = match slot {
            DeviceSlot::Sink => (
                &mut dump.sinks,
                self.default_sink.as_deref(),
                props
                    .text("port.alias")
                    .or_else(|| dev_meta.and_then(|m| m.output_port.clone())),
                true,
            ),
            DeviceSlot::Source => (
                &mut dump.sources,
                self.default_source.as_deref(),
                props
                    .text("port.alias")
                    .or_else(|| dev_meta.and_then(|m| m.input_port.clone())),
                false,
            ),
        };
        dump.routing.device_meta.insert(
            node.id,
            AudioDeviceIdentity {
                object_serial,
                device_key: build_device_key(&props, dev_meta, &node.name),
                port_key: active_port.clone(),
                can_test_sound,
            },
        );
        devices.push(AudioDevice {
            is_default: default == Some(node.name.as_str()),
            id: node.id,
            name: node.name,
            description: node.description,
            volume,
            volume_pct,
            muted,
            active_port,
            profile,
            state: node.state,
        });
    }

    fn build_stream_routing(
        &self,
        props: &NodeProperties<'_>,
        object_serial: Option<u64>,
        node_name: &str,
    ) -> AudioStreamRouting {
        let client_app_id = props
            .id("client.id")
            .and_then(|cid| self.client_app_ids.get(&cid).cloned());
        let app_id = props
            .text("pipewire.access.portal.app_id")
            .or_else(|| props.text("application.id"))
            .or(client_app_id)
            .or_else(|| props.text("application.process.binary"));
        let media_role = props.text("media.role");
        let stream_discriminator = media_role.clone().or_else(|| {
            let candidate = node_name.trim();
            (!candidate.is_empty() && !candidate.chars().all(|c| c.is_ascii_digit()))
                .then(|| candidate.to_owned())
        });
        let explicit_target =
            props.text("target.object").is_some() || props.text("node.target").is_some();
        let immovable_reason = if props.flag("node.dont-reconnect") {
            Some("This stream prevents reconnection (node.dont-reconnect)".to_owned())
        } else {
            None
        };
        AudioStreamRouting {
            object_serial,
            app_id,
            media_role,
            stream_discriminator,
            explicit_target,
            immovable_reason,
            observed_route: ObservedRoute::Unknown,
        }
    }

    fn finalize_routing(&self, dump: &mut ParsedPwDump) {
        dump.routing.has_link_topology = true;
        dump.routing.links = self
            .links
            .iter()
            .map(
                |(&(output_node_id, input_node_id), &channel_count)| ObservedAudioLink {
                    output_node_id,
                    input_node_id,
                    channel_count,
                },
            )
            .collect();

        let sink_ids: HashMap<u32, Option<u64>> = dump
            .sinks
            .iter()
            .map(|s| {
                let serial = dump
                    .routing
                    .device_meta
                    .get(&s.id)
                    .and_then(|m| m.object_serial);
                (s.id, serial)
            })
            .collect();
        let source_ids: HashMap<u32, Option<u64>> = dump
            .sources
            .iter()
            .map(|s| {
                let serial = dump
                    .routing
                    .device_meta
                    .get(&s.id)
                    .and_then(|m| m.object_serial);
                (s.id, serial)
            })
            .collect();

        for stream in &dump.streams {
            let route = self.derive_stream_route(stream, &sink_ids, &source_ids);
            dump.routing
                .stream_meta
                .entry(stream.id)
                .or_default()
                .observed_route = route;
        }

        let unavailable_reason = if !self.has_default_metadata {
            Some("PipeWire default metadata store is unavailable".to_owned())
        } else if !self.wireplumber_active {
            Some("WirePlumber session manager is not running".to_owned())
        } else {
            None
        };
        dump.routing.capabilities = AudioRoutingCapabilities {
            stream_routing: unavailable_reason.is_none(),
            targeted_test_sound: false,
            remember_routes: false,
            wireplumber_active: self.wireplumber_active,
            unavailable_reason,
        };
    }

    fn derive_stream_route(
        &self,
        stream: &AudioStream,
        sink_ids: &HashMap<u32, Option<u64>>,
        source_ids: &HashMap<u32, Option<u64>>,
    ) -> ObservedRoute {
        let known_devices = match stream.direction {
            AudioStreamDirection::Playback => sink_ids,
            AudioStreamDirection::Record => source_ids,
        };
        let (matched_devices, external_target) =
            self.collect_stream_peers(stream.id, stream.direction, known_devices);
        self.classify_stream_route(matched_devices, external_target, known_devices)
    }

    fn collect_stream_peers(
        &self,
        stream_id: u32,
        direction: AudioStreamDirection,
        known_devices: &HashMap<u32, Option<u64>>,
    ) -> (Vec<u32>, Vec<u32>) {
        let mut matched_devices = Vec::new();
        let mut external_targets = Vec::new();
        for peer_id in self.linked_peer_ids(stream_id, direction) {
            if known_devices.contains_key(&peer_id) {
                if !matched_devices.contains(&peer_id) {
                    matched_devices.push(peer_id);
                }
            } else if !external_targets.contains(&peer_id) {
                external_targets.push(peer_id);
            }
        }
        (matched_devices, external_targets)
    }

    fn linked_peer_ids(&self, stream_id: u32, direction: AudioStreamDirection) -> Vec<u32> {
        self.links
            .keys()
            .filter_map(|&(out_id, in_id)| match direction {
                AudioStreamDirection::Playback if out_id == stream_id => Some(in_id),
                AudioStreamDirection::Record if in_id == stream_id => Some(out_id),
                _ => None,
            })
            .collect()
    }

    fn classify_stream_route(
        &self,
        mut matched_devices: Vec<u32>,
        external_targets: Vec<u32>,
        known_devices: &HashMap<u32, Option<u64>>,
    ) -> ObservedRoute {
        match (matched_devices.as_slice(), external_targets.as_slice()) {
            ([single], []) => ObservedRoute::Direct {
                device_id: *single,
                device_serial: known_devices.get(single).copied().flatten(),
            },
            ([], []) => ObservedRoute::Unlinked,
            ([], [ext_id]) => ObservedRoute::External {
                target_node_id: *ext_id,
                target_name: self
                    .node_names
                    .get(ext_id)
                    .cloned()
                    .unwrap_or_else(|| format!("Node {ext_id}")),
            },
            _ => {
                for ext_id in external_targets {
                    if !matched_devices.contains(&ext_id) {
                        matched_devices.push(ext_id);
                    }
                }
                matched_devices.sort_unstable();
                ObservedRoute::Multiple {
                    device_ids: matched_devices,
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
enum DeviceSlot {
    Sink,
    Source,
}

struct DeviceNodeInput<'a> {
    node: PipeWireNode,
    props: NodeProperties<'a>,
    slot: DeviceSlot,
    volume: f64,
    volume_pct: u16,
    muted: bool,
    object_serial: Option<u64>,
}

fn build_device_key(
    props: &NodeProperties<'_>,
    dev_meta: Option<&DeviceRouteMeta>,
    node_name: &str,
) -> String {
    if !node_name.trim().is_empty() {
        return node_name.trim().to_owned();
    }
    props
        .text("device.bus-path")
        .or_else(|| props.text("device.serial"))
        .or_else(|| dev_meta.and_then(|m| m.device_name.clone()))
        .unwrap_or_default()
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

pub(super) fn extract_metadata_name(value: Option<&Value>) -> Option<String> {
    let val = value?;
    let name = |v: &Value| v.get("name").and_then(Value::as_str).and_then(nonempty);
    if val.is_object() {
        return name(val);
    }
    let s = val.as_str()?;
    match serde_json::from_str::<Value>(s) {
        Ok(decoded) => name(&decoded),
        Err(_) => nonempty(s),
    }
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
