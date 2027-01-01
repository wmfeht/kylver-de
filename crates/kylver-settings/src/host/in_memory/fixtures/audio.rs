// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_services::{
    AudioDevice, AudioDeviceIdentity, AudioRoutingCapabilities, AudioRoutingSnapshot, AudioStream,
    AudioStreamDirection, AudioStreamRouting, MicPeakSnapshot, ObservedAudioLink, ObservedRoute,
    PipeWireSnapshot,
};

struct DeviceSpec<'a> {
    id: u32,
    name: &'a str,
    description: &'a str,
    port: &'a str,
    profile: &'a str,
    percent: u16,
    muted: bool,
    is_default: bool,
}

struct StreamSpec<'a> {
    id: u32,
    name: &'a str,
    description: &'a str,
    app_name: &'a str,
    direction: AudioStreamDirection,
    percent: u16,
}

struct SnapshotSeed<'a> {
    sinks: &'a [DeviceSpec<'a>],
    sources: &'a [DeviceSpec<'a>],
    streams: &'a [StreamSpec<'a>],
    assignments: &'a [(u32, &'a str, &'a str, u32)],
    active_apps: &'a [&'a str],
    mic_peak: MicPeakSnapshot,
    defaults: (u32, u32),
}

fn assemble_snapshot(seed: SnapshotSeed<'_>) -> PipeWireSnapshot {
    let sinks = make_devices(seed.sinks);
    let sources = make_devices(seed.sources);
    let streams = make_streams(seed.streams);
    let routing = build_routing(&sinks, &sources, seed.assignments, &streams);
    PipeWireSnapshot {
        available: true,
        nodes: Vec::new(),
        active_playback_apps: seed.active_apps.iter().map(|s| (*s).to_owned()).collect(),
        mic_peak: seed.mic_peak,
        sinks,
        sources,
        streams,
        default_sink_id: Some(seed.defaults.0),
        default_source_id: Some(seed.defaults.1),
        routing,
    }
}

pub(super) fn audio() -> PipeWireSnapshot {
    assemble_snapshot(SnapshotSeed {
        sinks: DEFAULT_SINKS,
        sources: DEFAULT_SOURCES,
        streams: DEFAULT_STREAMS,
        assignments: &[
            (61, "org.mozilla.firefox", "Video", 42),
            (62, "com.spotify.Client", "Music", 42),
            (71, "com.obsproject.Studio", "Production", 52),
        ],
        active_apps: &["Firefox", "Spotify"],
        mic_peak: MicPeakSnapshot {
            active: true,
            dbfs: -24.0,
            normalized: 0.7,
            node_id: Some(71),
            recorder_app: Some("OBS Studio".to_owned()),
        },
        defaults: (42, 52),
    })
}

pub(in crate::host::in_memory) fn routing_graph_fixture() -> PipeWireSnapshot {
    assemble_snapshot(SnapshotSeed {
        sinks: GRAPH_SINKS,
        sources: GRAPH_SOURCES,
        streams: GRAPH_STREAMS,
        assignments: &[
            (71, "com.obsproject.Studio", "Production", 51),
            (72, "com.discordapp.Discord", "Communication", 51),
            (61, "com.discordapp.Discord", "Communication", 41),
            (62, "com.spotify.Client", "Music", 41),
            (63, "org.mozilla.firefox", "Video", 42),
        ],
        active_apps: &["Discord", "Firefox", "Spotify"],
        mic_peak: MicPeakSnapshot {
            active: true,
            dbfs: -6.0,
            normalized: 0.85,
            node_id: Some(71),
            recorder_app: Some("OBS Studio".to_owned()),
        },
        defaults: (41, 51),
    })
}

pub(in crate::host::in_memory) fn routing_list_fixture() -> PipeWireSnapshot {
    let mut snap = routing_graph_fixture();
    let extra = make_streams(&[
        StreamSpec {
            id: 64,
            name: "discord-screen",
            description: "Screen share",
            app_name: "Discord",
            direction: AudioStreamDirection::Playback,
            percent: 45,
        },
        StreamSpec {
            id: 73,
            name: "firefox-meet-in",
            description: "Meet \u{00B7} Studio",
            app_name: "Firefox",
            direction: AudioStreamDirection::Record,
            percent: 90,
        },
        StreamSpec {
            id: 65,
            name: "firefox-meet-out",
            description: "Meet \u{00B7} Studio",
            app_name: "Firefox",
            direction: AudioStreamDirection::Playback,
            percent: 90,
        },
        StreamSpec {
            id: 66,
            name: "obs-monitor",
            description: "Monitor",
            app_name: "OBS Studio",
            direction: AudioStreamDirection::Playback,
            percent: 55,
        },
        StreamSpec {
            id: 67,
            name: "firefox-radio",
            description: "Radio",
            app_name: "Firefox",
            direction: AudioStreamDirection::Playback,
            percent: 35,
        },
    ]);
    snap.streams.extend(extra);
    snap.routing = build_routing(
        &snap.sinks,
        &snap.sources,
        &[
            (71, "com.obsproject.Studio", "Production", 51),
            (72, "com.discordapp.Discord", "Communication", 51),
            (61, "com.discordapp.Discord", "Communication", 41),
            (62, "com.spotify.Client", "Music", 41),
            (63, "org.mozilla.firefox", "Video", 42),
            (64, "com.discordapp.Discord", "ScreenShare", 41),
            (73, "org.mozilla.firefox", "Meet", 52),
            (65, "org.mozilla.firefox", "Meet", 41),
            (66, "com.obsproject.Studio", "Monitor", 41),
            (67, "org.mozilla.firefox", "Radio", 42),
        ],
        &snap.streams,
    );
    snap
}

pub(in crate::host::in_memory) fn routing_devices_muted_fixture() -> PipeWireSnapshot {
    let mut snap = routing_graph_fixture();
    if let Some(mic) = snap.sources.iter_mut().find(|s| s.id == 52) {
        mic.muted = true;
    }
    snap
}

const GRAPH_SINKS: &[DeviceSpec<'static>] = &[
    DeviceSpec {
        id: 41,
        name: "alsa_output.usb-Focusrite_Scarlett_2i2.pro-output-0",
        description: "HD 600",
        port: "Scarlett 2i2 \u{00B7} Phones",
        profile: "Pro Audio",
        percent: 65,
        muted: false,
        is_default: true,
    },
    DeviceSpec {
        id: 42,
        name: "alsa_output.pci-0000_00_1f.3.analog-stereo",
        description: "Desk speakers",
        port: "Line out",
        profile: "Analog stereo",
        percent: 40,
        muted: false,
        is_default: false,
    },
];

const GRAPH_SOURCES: &[DeviceSpec<'static>] = &[
    DeviceSpec {
        id: 51,
        name: "alsa_input.usb-Focusrite_Scarlett_2i2.pro-input-0",
        description: "Scarlett 2i2",
        port: "USB \u{00B7} Input 1",
        profile: "Pro Audio",
        percent: 75,
        muted: false,
        is_default: true,
    },
    DeviceSpec {
        id: 52,
        name: "alsa_input.pci-0000_00_1f.3.analog-stereo",
        description: "Built-in mic",
        port: "Internal",
        profile: "Stereo",
        percent: 60,
        muted: false,
        is_default: false,
    },
];

const GRAPH_STREAMS: &[StreamSpec<'static>] = &[
    StreamSpec {
        id: 71,
        name: "obs-mic",
        description: "Recording \u{00B7} Mic/Aux",
        app_name: "OBS Studio",
        direction: AudioStreamDirection::Record,
        percent: 100,
    },
    StreamSpec {
        id: 72,
        name: "discord-capture",
        description: "Voice call",
        app_name: "Discord",
        direction: AudioStreamDirection::Record,
        percent: 80,
    },
    StreamSpec {
        id: 61,
        name: "discord-playback",
        description: "Voice call",
        app_name: "Discord",
        direction: AudioStreamDirection::Playback,
        percent: 80,
    },
    StreamSpec {
        id: 62,
        name: "spotify-playback",
        description: "Music",
        app_name: "Spotify",
        direction: AudioStreamDirection::Playback,
        percent: 70,
    },
    StreamSpec {
        id: 63,
        name: "firefox-playback",
        description: "Video playback",
        app_name: "Firefox",
        direction: AudioStreamDirection::Playback,
        percent: 50,
    },
];

const DEFAULT_SINKS: &[DeviceSpec<'static>] = &[
    DeviceSpec {
        id: 42,
        name: "alsa_output.pci-0000_00_1f.3.analog-stereo",
        description: "Built-in Speakers",
        port: "Speakers",
        profile: "Analog Stereo Duplex",
        percent: 65,
        muted: false,
        is_default: true,
    },
    DeviceSpec {
        id: 43,
        name: "bluez_output.11_22_33_44_55_01.1",
        description: "Sony WH-1000XM5",
        port: "Headphones",
        profile: "High Fidelity Playback (A2DP Sink)",
        percent: 80,
        muted: false,
        is_default: false,
    },
];

const DEFAULT_SOURCES: &[DeviceSpec<'static>] = &[
    DeviceSpec {
        id: 52,
        name: "alsa_input.pci-0000_00_1f.3.analog-stereo",
        description: "Built-in Microphone",
        port: "Internal Microphone",
        profile: "Analog Stereo Duplex",
        percent: 75,
        muted: false,
        is_default: true,
    },
    DeviceSpec {
        id: 53,
        name: "alsa_input.usb-shure-mv7.mono-fallback",
        description: "USB Condenser Mic",
        port: "USB Input",
        profile: "Mono Input",
        percent: 90,
        muted: true,
        is_default: false,
    },
];

const DEFAULT_STREAMS: &[StreamSpec<'static>] = &[
    StreamSpec {
        id: 61,
        name: "firefox-playback",
        description: "YouTube — Kylver Demo",
        app_name: "Firefox",
        direction: AudioStreamDirection::Playback,
        percent: 100,
    },
    StreamSpec {
        id: 62,
        name: "spotify-playback",
        description: "Spotify",
        app_name: "Spotify",
        direction: AudioStreamDirection::Playback,
        percent: 70,
    },
    StreamSpec {
        id: 71,
        name: "obs-mic-capture",
        description: "OBS Studio — Mic/Aux",
        app_name: "OBS Studio",
        direction: AudioStreamDirection::Record,
        percent: 100,
    },
];

fn make_devices(specs: &[DeviceSpec<'_>]) -> Vec<AudioDevice> {
    specs.iter().map(make_device).collect()
}

fn make_streams(specs: &[StreamSpec<'_>]) -> Vec<AudioStream> {
    specs.iter().map(make_stream).collect()
}

fn build_routing(
    sinks: &[AudioDevice],
    sources: &[AudioDevice],
    assignments: &[(u32, &str, &str, u32)],
    streams: &[AudioStream],
) -> AudioRoutingSnapshot {
    let device_meta = build_device_meta(sinks, sources);
    let (stream_meta, links) = build_stream_routes(assignments, streams, &device_meta);
    AudioRoutingSnapshot {
        generation: 1,
        capabilities: AudioRoutingCapabilities {
            stream_routing: true,
            targeted_test_sound: true,
            remember_routes: true,
            wireplumber_active: true,
            unavailable_reason: None,
        },
        has_link_topology: true,
        links,
        device_meta,
        stream_meta,
        saved_routes: Vec::new(),
    }
}

fn build_device_meta(
    sinks: &[AudioDevice],
    sources: &[AudioDevice],
) -> BTreeMap<u32, AudioDeviceIdentity> {
    let mut map = BTreeMap::new();
    for (dev, can_test_sound) in sinks
        .iter()
        .map(|d| (d, true))
        .chain(sources.iter().map(|d| (d, false)))
    {
        map.insert(
            dev.id,
            AudioDeviceIdentity {
                object_serial: Some(u64::from(dev.id) * 10),
                device_key: dev.name.clone(),
                port_key: dev.active_port.clone(),
                can_test_sound,
            },
        );
    }
    map
}

fn build_stream_routes(
    assignments: &[(u32, &str, &str, u32)],
    streams: &[AudioStream],
    device_meta: &BTreeMap<u32, AudioDeviceIdentity>,
) -> (BTreeMap<u32, AudioStreamRouting>, Vec<ObservedAudioLink>) {
    let mut stream_meta = BTreeMap::new();
    let mut links = Vec::new();
    for &(stream_id, app_id, role, target_device_id) in assignments {
        let Some(st) = streams.iter().find(|s| s.id == stream_id) else {
            continue;
        };
        let target_serial = device_meta
            .get(&target_device_id)
            .and_then(|m| m.object_serial);
        stream_meta.insert(
            stream_id,
            AudioStreamRouting {
                object_serial: Some(u64::from(stream_id) * 10),
                app_id: Some(app_id.to_owned()),
                media_role: Some(role.to_owned()),
                stream_discriminator: Some(role.to_owned()),
                explicit_target: false,
                immovable_reason: None,
                observed_route: ObservedRoute::Direct {
                    device_id: target_device_id,
                    device_serial: target_serial,
                },
            },
        );
        let (out_id, in_id) = match st.direction {
            AudioStreamDirection::Playback => (stream_id, target_device_id),
            AudioStreamDirection::Record => (target_device_id, stream_id),
        };
        links.push(ObservedAudioLink {
            output_node_id: out_id,
            input_node_id: in_id,
            channel_count: 2,
        });
    }
    (stream_meta, links)
}

fn make_device(spec: &DeviceSpec<'_>) -> AudioDevice {
    AudioDevice {
        id: spec.id,
        name: spec.name.to_owned(),
        description: spec.description.to_owned(),
        volume: f64::from(spec.percent) / 100.0,
        volume_pct: spec.percent,
        muted: spec.muted,
        is_default: spec.is_default,
        active_port: Some(spec.port.to_owned()),
        profile: Some(spec.profile.to_owned()),
        state: if spec.is_default { "running" } else { "idle" }.to_owned(),
    }
}

fn make_stream(spec: &StreamSpec<'_>) -> AudioStream {
    AudioStream {
        id: spec.id,
        name: spec.name.to_owned(),
        description: spec.description.to_owned(),
        app_name: Some(spec.app_name.to_owned()),
        app_id: None,
        media_role: None,
        sec_pid: None,
        direction: spec.direction,
        volume: f64::from(spec.percent) / 100.0,
        volume_pct: spec.percent,
        muted: false,
        state: "running".to_owned(),
    }
}
