// SPDX-License-Identifier: MIT

//! PipeWire devices, streams and microphone activity.

use kylver_services::{
    AudioDevice, AudioStream, AudioStreamDirection, MicPeakSnapshot, PipeWireSnapshot,
};

pub(super) fn audio() -> PipeWireSnapshot {
    PipeWireSnapshot {
        available: true,
        nodes: Vec::new(),
        active_playback_apps: vec!["Firefox".to_owned(), "Spotify".to_owned()],
        mic_peak: MicPeakSnapshot {
            active: true,
            dbfs: -24.0,
            normalized: 0.7,
            node_id: Some(71),
            recorder_app: Some("OBS Studio".to_owned()),
        },

        sinks: sinks(),
        sources: sources(),
        streams: streams(),
        default_sink_id: Some(42),
        default_source_id: Some(52),
    }
}

fn sinks() -> Vec<AudioDevice> {
    vec![
        built_in_device(
            42,
            "alsa_output.pci-0000_00_1f.3.analog-stereo",
            ("Built-in Speakers", "Speakers"),
            65,
        ),
        AudioDevice {
            id: 43,
            name: "bluez_output.11_22_33_44_55_01.1".to_owned(),
            description: "Sony WH-1000XM5".to_owned(),
            volume: 0.80,
            volume_pct: 80,
            muted: false,
            is_default: false,
            active_port: Some("Headphones".to_owned()),
            profile: Some("High Fidelity Playback (A2DP Sink)".to_owned()),
            state: "idle".to_owned(),
        },
    ]
}

fn sources() -> Vec<AudioDevice> {
    vec![
        built_in_device(
            52,
            "alsa_input.pci-0000_00_1f.3.analog-stereo",
            ("Built-in Microphone", "Internal Microphone"),
            75,
        ),
        AudioDevice {
            id: 53,
            name: "alsa_input.usb-shure-mv7.mono-fallback".to_owned(),
            description: "USB Condenser Mic".to_owned(),
            volume: 0.90,
            volume_pct: 90,
            muted: true,
            is_default: false,
            active_port: Some("USB Input".to_owned()),
            profile: Some("Mono Input".to_owned()),
            state: "idle".to_owned(),
        },
    ]
}

fn streams() -> Vec<AudioStream> {
    vec![
        AudioStream {
            id: 61,
            name: "firefox-playback".to_owned(),
            description: "YouTube — Kylver Demo".to_owned(),
            app_name: Some("Firefox".to_owned()),
            sec_pid: None,
            direction: AudioStreamDirection::Playback,
            volume: 1.0,
            volume_pct: 100,
            muted: false,
            state: "running".to_owned(),
        },
        AudioStream {
            id: 62,
            name: "spotify-playback".to_owned(),
            description: "Spotify".to_owned(),
            app_name: Some("Spotify".to_owned()),
            sec_pid: None,
            direction: AudioStreamDirection::Playback,
            volume: 0.70,
            volume_pct: 70,
            muted: false,
            state: "running".to_owned(),
        },
        AudioStream {
            id: 71,
            name: "obs-mic-capture".to_owned(),
            description: "OBS Studio — Mic/Aux".to_owned(),
            app_name: Some("OBS Studio".to_owned()),
            sec_pid: None,
            direction: AudioStreamDirection::Record,
            volume: 1.0,
            volume_pct: 100,
            muted: false,
            state: "running".to_owned(),
        },
    ]
}

fn built_in_device(id: u32, name: &str, labels: (&str, &str), percent: u8) -> AudioDevice {
    let (description, port) = labels;
    AudioDevice {
        id,
        name: name.to_owned(),
        description: description.to_owned(),
        volume: f64::from(percent) / 100.0,
        volume_pct: percent.into(),
        muted: false,
        is_default: true,
        active_port: Some(port.to_owned()),
        profile: Some("Analog Stereo Duplex".to_owned()),
        state: "running".to_owned(),
    }
}
