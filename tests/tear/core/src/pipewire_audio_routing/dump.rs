// SPDX-License-Identifier: MIT

use kylver_services::pipewire::{
    AudioStreamDirection, MIC_MONITOR_NODE_NAME, PipeWireSnapshot, VOLUME_MAX, VOLUME_MIN,
    build_snapshot_from_pw_dump, parse_pactl_devices_json, parse_pactl_streams_json,
    parse_pw_dump_audio,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::Failure;

use super::PwApp;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DumpScenario {
    Standard,
    NoWirePlumber,
    NoDefaultMetadata,
    DuplicateDeviceKeys,
    RecorderAndExternalLinks,
    EmptyNodeNames,
    Empty,
}

struct NodeSpec<'a> {
    id: u32,
    serial: u64,
    name: &'a str,
    media_class: &'a str,
    extra_props: Value,
    vol: Value,
    muted: bool,
}

fn client_wp() -> Value {
    json!({
        "id": 10,
        "type": "PipeWire:Interface:Client",
        "info": { "props": { "application.name": "WirePlumber", "pipewire.sec.pid": 101 }}
    })
}

fn client_app(id: u32, pid: u32, app_id: &str) -> Value {
    json!({
        "id": id,
        "type": "PipeWire:Interface:Client",
        "info": { "props": {
            "application.id": app_id,
            "pipewire.sec.pid": pid,
            "application.process.id": 999_999
        }}
    })
}

fn metadata_default(sink: &str, source: &str) -> Value {
    let sink_val = Value::String(format!("{{\"name\":\"{sink}\"}}"));
    json!({
        "id": 20,
        "type": "PipeWire:Interface:Metadata",
        "props": { "metadata.name": "default" },
        "metadata": [
            { "subject": 0, "key": "default.audio.sink", "value": sink_val },
            { "subject": 0, "key": "default.configured.audio.source", "value": { "name": source } }
        ]
    })
}

fn device_entry(id: u32) -> Value {
    json!({
        "id": id,
        "type": "PipeWire:Interface:Device",
        "info": {
            "props": { "device.name": format!("alsa_card.{id}") },
            "params": {
                "Profile": [{ "description": "Analog Stereo" }],
                "Route": [
                    { "direction": "Output", "description": "Headphones" },
                    { "direction": "Input", "description": "Internal Mic" }
                ]
            }
        }
    })
}

fn audio_node(spec: NodeSpec<'_>) -> Value {
    let mut props = serde_json::Map::new();
    props.insert("node.name".into(), json!(spec.name));
    props.insert(
        "node.description".into(),
        json!(format!("Desc {}", spec.name)),
    );
    props.insert("media.class".into(), json!(spec.media_class));
    props.insert("object.serial".into(), json!(spec.serial));
    if let Value::Object(extra) = spec.extra_props {
        props.extend(extra);
    }
    json!({
        "id": spec.id,
        "type": "PipeWire:Interface:Node",
        "info": {
            "state": "running",
            "props": Value::Object(props),
            "params": { "Props": [{ "mute": spec.muted, "channelVolumes": spec.vol }] }
        }
    })
}

fn link_entry(id: u32, pair: (u32, u32), state: &str) -> Value {
    json!({
        "id": id,
        "type": "PipeWire:Interface:Link",
        "info": { "state": state, "output-node-id": pair.0, "input-node-id": pair.1 }
    })
}

fn standard_devices() -> Vec<Value> {
    vec![
        audio_node(NodeSpec {
            id: 40,
            serial: 1040,
            name: "sink.speakers",
            media_class: "Audio/Sink",
            extra_props: json!({ "device.id": 30, "port.alias": "Speakers" }),
            vol: json!([0.512, 0.512]),
            muted: false,
        }),
        audio_node(NodeSpec {
            id: 41,
            serial: 1041,
            name: "sink.hdmi",
            media_class: "Audio/Sink",
            extra_props: json!({ "port.alias": "HDMI-1" }),
            vol: json!([1.0, 1.0]),
            muted: true,
        }),
        audio_node(NodeSpec {
            id: 50,
            serial: 1050,
            name: "source.usb_mic",
            media_class: "Audio/Source",
            extra_props: json!({ "device.id": 30 }),
            vol: json!([0.729]),
            muted: false,
        }),
        audio_node(NodeSpec {
            id: 51,
            serial: 1051,
            name: "sink.speakers.monitor",
            media_class: "Audio/Source",
            extra_props: json!({}),
            vol: json!([1.0]),
            muted: false,
        }),
    ]
}

fn standard_streams_and_links() -> Vec<Value> {
    vec![
        audio_node(NodeSpec {
            id: 60,
            serial: 1060,
            name: "firefox-audio",
            media_class: "Stream/Output/Audio",
            extra_props: json!({ "client.id": 11, "application.name": "Firefox", "media.role": "Music" }),
            vol: json!([0.125, 0.125]),
            muted: false,
        }),
        audio_node(NodeSpec {
            id: 61,
            serial: 1061,
            name: "mic-capture",
            media_class: "Stream/Input/Audio",
            extra_props: json!({ "client.id": 12, "application.name": "Discord" }),
            vol: json!([1.0]),
            muted: false,
        }),
        audio_node(NodeSpec {
            id: 62,
            serial: 1062,
            name: MIC_MONITOR_NODE_NAME,
            media_class: "Stream/Input/Audio",
            extra_props: json!({ "application.name": "Kylver Mic Meter" }),
            vol: json!([1.0]),
            muted: false,
        }),
        link_entry(70, (60, 40), "active"),
        link_entry(71, (50, 61), "active"),
        link_entry(72, (60, 41), "error"),
        link_entry(73, (50, 62), "active"),
    ]
}

fn standard_entries() -> Vec<Value> {
    let mut entries = vec![
        client_wp(),
        client_app(11, 4242, "org.mozilla.firefox"),
        client_app(12, 4343, "com.obsproject.Studio"),
        metadata_default("sink.speakers", "source.usb_mic"),
        device_entry(30),
    ];
    entries.extend(standard_devices());
    entries.extend(standard_streams_and_links());
    entries
}

fn scenario_entries(scenario: DumpScenario) -> Vec<Value> {
    match scenario {
        DumpScenario::Standard => standard_entries(),
        DumpScenario::NoWirePlumber => standard_entries()
            .into_iter()
            .filter(|v| v.get("id").and_then(Value::as_u64) != Some(10))
            .collect(),
        DumpScenario::NoDefaultMetadata => standard_entries()
            .into_iter()
            .filter(|v| {
                v.get("type").and_then(Value::as_str) != Some("PipeWire:Interface:Metadata")
            })
            .collect(),
        DumpScenario::DuplicateDeviceKeys => {
            let mut entries = standard_entries();
            entries.push(audio_node(NodeSpec {
                id: 42,
                serial: 1042,
                name: "sink.hdmi",
                media_class: "Audio/Sink",
                extra_props: json!({ "port.alias": "HDMI-2" }),
                vol: json!([1.0]),
                muted: false,
            }));
            entries
        }
        DumpScenario::RecorderAndExternalLinks => {
            let mut entries = standard_entries();
            entries.push(audio_node(NodeSpec {
                id: 80,
                serial: 1080,
                name: "effect-filter",
                media_class: "Audio/Filter",
                extra_props: json!({}),
                vol: json!([1.0]),
                muted: false,
            }));
            entries.push(audio_node(NodeSpec {
                id: 63,
                serial: 1063,
                name: "obs-mic",
                media_class: "Stream/Input/Audio",
                extra_props: json!({ "application.name": "obs", "node.dont-reconnect": true }),
                vol: json!([1.0]),
                muted: false,
            }));
            entries.push(link_entry(74, (60, 41), "active"));
            entries.push(link_entry(75, (80, 63), "active"));
            entries
        }
        DumpScenario::EmptyNodeNames => vec![
            client_wp(),
            json!({
                "id": 20,
                "type": "PipeWire:Interface:Metadata",
                "props": { "metadata.name": "default" },
                "metadata": [
                    { "subject": 0, "key": "default.audio.sink", "value": "{\"name\":\"\"}" },
                    { "subject": 0, "key": "default.configured.audio.source", "value": { "name": "   " } }
                ]
            }),
            audio_node(NodeSpec {
                id: 40,
                serial: 1040,
                name: "",
                media_class: "Audio/Sink",
                extra_props: json!({}),
                vol: json!([0.5, 0.5]),
                muted: false,
            }),
            audio_node(NodeSpec {
                id: 41,
                serial: 1041,
                name: "sink.speakers",
                media_class: "Audio/Sink",
                extra_props: json!({}),
                vol: json!([1.0, 1.0]),
                muted: false,
            }),
            audio_node(NodeSpec {
                id: 50,
                serial: 1050,
                name: "   ",
                media_class: "Audio/Source",
                extra_props: json!({}),
                vol: json!([1.0]),
                muted: false,
            }),
        ],
        DumpScenario::Empty => Vec::new(),
    }
}

fn reorder(entries: &mut [Value], shuffle_mode: u8) {
    match shuffle_mode % 3 {
        1 => entries.reverse(),
        2 if !entries.is_empty() => entries.rotate_left(entries.len() / 2),
        _ => {}
    }
}

pub(super) fn apply_scenario(app: &mut PwApp, scenario: DumpScenario, shuffle_mode: u8) {
    let mut entries = scenario_entries(scenario);
    let raw_orig = serde_json::to_string(&entries).unwrap_or_default();
    let parsed_orig = match parse_pw_dump_audio(&raw_orig) {
        Ok(parsed) => parsed,
        Err(e) => {
            app.err = Some(("pw-dump-parse-valid".to_owned(), format!("{e}")));
            return;
        }
    };

    reorder(&mut entries, shuffle_mode);
    let raw_reordered = serde_json::to_string(&entries).unwrap_or_default();
    let parsed_reordered = match parse_pw_dump_audio(&raw_reordered) {
        Ok(parsed) => parsed,
        Err(e) => {
            app.err = Some(("pw-dump-parse-reordered".to_owned(), format!("{e}")));
            return;
        }
    };

    if parsed_orig != parsed_reordered {
        app.err = Some((
            "pw-dump-order-invariant".to_owned(),
            format!("reordering dump entries changed parsed output for {scenario:?}"),
        ));
        return;
    }

    if scenario == DumpScenario::EmptyNodeNames
        && (parsed_orig.default_sink_id.is_some() || parsed_orig.default_source_id.is_some())
    {
        app.err = Some((
            "empty-default-name-rejected".to_owned(),
            format!(
                "empty default metadata was not rejected: sink={:?} source={:?}",
                parsed_orig.default_sink_id, parsed_orig.default_source_id
            ),
        ));
        return;
    }

    let mut snap = build_snapshot_from_pw_dump(parsed_orig, app.service.snapshot().mic_peak, true);
    snap.routing.generation = app.service.generation();
    snap.routing.saved_routes = app.service.saved_routes();
    snap.routing.capabilities.remember_routes = true;
    if scenario == DumpScenario::Standard && !check_standard_stream_meta(&snap) {
        app.err = Some((
            "standard-stream-app-id-and-role".to_owned(),
            format!(
                "unexpected app_id/media_role in Standard streams: {:?}",
                snap.streams
            ),
        ));
        return;
    }
    if scenario == DumpScenario::EmptyNodeNames
        && snap.sinks.iter().chain(&snap.sources).any(|d| d.is_default)
    {
        app.err = Some((
            "empty-name-never-default".to_owned(),
            "empty default metadata matched a device".to_owned(),
        ));
        return;
    }
    if scenario == DumpScenario::EmptyNodeNames {
        for bad_key in ["", "   "] {
            let target = kylver_services::pipewire::SavedAudioDeviceTarget {
                device_key: bad_key.to_owned(),
                port: None,
                last_known_label: String::new(),
            };
            let res = kylver_services::pipewire::resolve_saved_device_target(
                &snap,
                AudioStreamDirection::Playback,
                &target,
            );
            if !matches!(
                res,
                kylver_services::pipewire::DeviceTargetResolution::Missing
            ) {
                app.err = Some((
                    "empty-device-key-never-resolves".to_owned(),
                    format!(
                        "resolve_saved_device_target({bad_key:?}) matched unnamed device: {res:?}"
                    ),
                ));
                return;
            }
        }
    }
    app.service.set_snapshot(snap);
}

fn check_standard_stream_meta(snap: &PipeWireSnapshot) -> bool {
    let ff = snap.streams.iter().find(|s| s.id == 60);
    let mic = snap.streams.iter().find(|s| s.id == 61);
    ff.is_some_and(|s| {
        s.app_id.as_deref() == Some("org.mozilla.firefox")
            && s.media_role.as_deref() == Some("Music")
    }) && mic.is_some_and(|s| {
        s.app_id.as_deref() == Some("com.obsproject.Studio") && s.media_role.is_none()
    })
}

pub(super) fn check_malformed(app: &mut PwApp, raw: &str) {
    let before = app.service.snapshot();
    if parse_pw_dump_audio(raw).is_ok() {
        app.err = Some((
            "pw-dump-malformed-rejected".to_owned(),
            format!("expected parse failure for malformed dump {raw:?}"),
        ));
        return;
    }
    if app.service.snapshot() != before {
        app.err = Some((
            "pw-dump-malformed-preserves-state".to_owned(),
            "malformed dump mutated prior service snapshot".to_owned(),
        ));
    }
}

pub(super) fn check_pactl(app: &mut PwApp, variant: u8) {
    app.err = match variant % 3 {
        0 => check_pactl_devices(),
        1 => check_pactl_streams(),
        _ => check_pactl_malformed(),
    }
    .err();
}

fn check_pactl_devices() -> Result<(), (String, String)> {
    let raw = r#"[
        {"index": 2, "name": "alsa_hdmi", "description": "HDMI", "mute": false,
         "volume": {"front-left": {"value_percent": "100%"}},
         "state": "IDLE", "properties": {"object.id": "52"}},
        {"index": 1, "name": "alsa_out", "description": "Speakers", "mute": false,
         "volume": {"front-left": {"value_percent": "80%"}, "front-right": {"value_percent": "120%"}},
         "active_port": "analog-output", "state": "RUNNING",
         "properties": {"object.id": "44"}},
        {"index": 3, "name": "alsa_out.monitor", "description": "Monitor", "mute": false,
         "volume": {"mono": {"value_percent": "100%"}}}
    ]"#;
    let devs = parse_pactl_devices_json(raw, Some("alsa_hdmi"))
        .map_err(|e| ("pactl-devices-parse".to_owned(), format!("{e}")))?;
    let expected = devs.len() == 2
        && devs[0].id == 44
        && !devs[0].is_default
        && devs[1].id == 52
        && devs[1].is_default;
    if !expected {
        return Err((
            "pactl-devices-parse".to_owned(),
            format!("unexpected pactl devices result: {devs:?}"),
        ));
    }
    Ok(())
}

fn check_pactl_streams() -> Result<(), (String, String)> {
    let raw = r#"[
        {"index": 5, "mute": true, "corked": true,
         "volume": {"front-left": {"value_percent": "999%"}},
         "properties": {"application.name": "VLC", "media.name": "Movie"}}
    ]"#;
    let streams = parse_pactl_streams_json(raw, AudioStreamDirection::Playback)
        .map_err(|e| ("pactl-streams-parse".to_owned(), format!("{e}")))?;
    let valid = streams.len() == 1
        && streams[0].volume <= VOLUME_MAX
        && streams[0].state == "idle"
        && streams[0].app_id.is_none()
        && streams[0].media_role.is_none();
    if !valid {
        return Err((
            "pactl-streams-parse".to_owned(),
            format!("unexpected pactl streams result: {streams:?}"),
        ));
    }
    Ok(())
}

fn check_pactl_malformed() -> Result<(), (String, String)> {
    if parse_pactl_devices_json("{not-array", None).is_ok()
        || parse_pactl_streams_json("broken", AudioStreamDirection::Record).is_ok()
    {
        return Err((
            "pactl-malformed-rejected".to_owned(),
            "malformed pactl JSON was unexpectedly accepted".to_owned(),
        ));
    }
    Ok(())
}

fn check_volume_bounded(kind: &str, volume: f64, volume_pct: u16) -> Result<(), Failure> {
    if !(VOLUME_MIN..=VOLUME_MAX).contains(&volume) || volume_pct > 150 {
        return Err(Failure::assert(
            format!("{kind}-volume-bounded"),
            format!("out-of-bounds {kind} volume: {volume} ({volume_pct}%)"),
        ));
    }
    Ok(())
}

fn check_exclusions(snap: &PipeWireSnapshot) -> Result<(), Failure> {
    if snap.nodes.iter().any(|n| n.name == MIC_MONITOR_NODE_NAME) {
        return Err(Failure::assert(
            "mic-monitor-excluded",
            "mic monitor stream leaked into nodes",
        ));
    }
    if snap.sources.iter().any(|s| s.name.ends_with(".monitor")) {
        return Err(Failure::assert(
            "monitor-source-excluded",
            ".monitor source leaked into sources",
        ));
    }
    if snap.nodes.iter().any(|n| n.sec_pid == Some(999_999)) {
        return Err(Failure::assert(
            "sec-pid-never-client-spoofed",
            "untrusted client application.process.id leaked into sec_pid",
        ));
    }
    Ok(())
}

pub(super) fn check_snapshot_invariants(snap: &PipeWireSnapshot) -> Result<(), Failure> {
    check_exclusions(snap)?;
    for dev in snap.sinks.iter().chain(&snap.sources) {
        check_volume_bounded("device", dev.volume, dev.volume_pct)?;
    }
    for stream in &snap.streams {
        check_volume_bounded("stream", stream.volume, stream.volume_pct)?;
        if let Some(meta) = snap.routing.stream_meta.get(&stream.id)
            && (stream.app_id != meta.app_id || stream.media_role != meta.media_role)
        {
            return Err(Failure::assert(
                "stream-identity-matches-routing-meta",
                format!(
                    "stream {} app_id/media_role ({:?}, {:?}) != stream_meta ({:?}, {:?})",
                    stream.id, stream.app_id, stream.media_role, meta.app_id, meta.media_role
                ),
            ));
        }
    }
    if !snap.nodes.windows(2).all(|w| w[0].id <= w[1].id) {
        return Err(Failure::assert(
            "nodes-sorted",
            "PipeWireSnapshot nodes not sorted by id",
        ));
    }
    if !snap.sinks.windows(2).all(|w| w[0].id <= w[1].id) {
        return Err(Failure::assert(
            "sinks-sorted-by-id",
            "PipeWireSnapshot sinks not sorted by id",
        ));
    }
    if !snap.sources.windows(2).all(|w| w[0].id <= w[1].id) {
        return Err(Failure::assert(
            "sources-sorted-by-id",
            "PipeWireSnapshot sources not sorted by id",
        ));
    }
    if !snap.streams.windows(2).all(|w| w[0].id <= w[1].id) {
        return Err(Failure::assert(
            "streams-sorted-by-id",
            "PipeWireSnapshot streams not sorted by id",
        ));
    }
    Ok(())
}
