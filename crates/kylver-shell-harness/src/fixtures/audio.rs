// SPDX-License-Identifier: MIT

use super::FixtureProfile;
use kylver_services::{
    AudioDevice, AudioStream, AudioStreamDirection, MicPeakSnapshot, PipeWireSnapshot,
};

pub(super) fn build_pipewire_snapshot(profile: FixtureProfile) -> PipeWireSnapshot {
    match profile {
        FixtureProfile::Minimal => PipeWireSnapshot {
            available: true,
            nodes: Vec::new(),
            active_playback_apps: Vec::new(),
            mic_peak: MicPeakSnapshot::default(),
            sinks: vec![built_in_audio("Speakers", 50, "idle")],
            sources: Vec::new(),
            streams: Vec::new(),
            default_sink_id: Some(40),
            default_source_id: None,
            ..PipeWireSnapshot::default()
        },
        FixtureProfile::Stress => studio_audio(),
        FixtureProfile::Rich | FixtureProfile::Recording => desktop_audio(profile),
    }
}

fn studio_audio() -> PipeWireSnapshot {
    PipeWireSnapshot {
        available: true,
        nodes: Vec::new(),
        active_playback_apps: vec![
            "Spotify".to_owned(),
            "Firefox".to_owned(),
            "OBS Studio".to_owned(),
        ],
        mic_peak: MicPeakSnapshot {
            active: true,
            dbfs: -16.5,
            normalized: 0.95,
            node_id: 51.into(),
            recorder_app: Some("kylver-capture".to_owned()),
        },
        sinks: studio_sinks(),
        sources: vec![AudioDevice {
            id: 51,
            name: "alsa_input.usb-Studio_Condenser.mono-fallback".to_owned(),
            description: "Studio USB Condenser Microphone".to_owned(),
            volume: 0.88,
            volume_pct: 88,
            muted: false,
            is_default: true,
            active_port: Some("Microphone".to_owned()),
            profile: None,
            state: "running".to_owned(),
        }],
        streams: playback_streams(true),
        default_sink_id: Some(40),
        default_source_id: Some(51),
        ..PipeWireSnapshot::default()
    }
}

fn studio_sinks() -> Vec<AudioDevice> {
    vec![
        AudioDevice {
            id: 40,
            name: "alsa_output.usb-Focusrite_Scarlett_2i2.analog-stereo".to_owned(),
            description: "Focusrite Scarlett 2i2 Studio Monitor Output".to_owned(),
            volume: 1.0,
            volume_pct: 100,
            muted: true,
            is_default: true,
            active_port: Some("Line Out".to_owned()),
            profile: Some("Pro Audio".to_owned()),
            state: "running".to_owned(),
        },
        display_audio(true),
    ]
}

fn desktop_audio(profile: FixtureProfile) -> PipeWireSnapshot {
    PipeWireSnapshot {
        available: true,
        nodes: Vec::new(),
        active_playback_apps: vec!["Spotify".to_owned(), "Firefox".to_owned()],
        mic_peak: MicPeakSnapshot {
            active: matches!(profile, FixtureProfile::Recording),
            dbfs: if matches!(profile, FixtureProfile::Recording) {
                -21.0
            } else {
                -96.0
            },
            normalized: if matches!(profile, FixtureProfile::Recording) {
                0.78
            } else {
                0.0
            },
            node_id: Some(51),
            recorder_app: matches!(profile, FixtureProfile::Recording)
                .then(|| "kylver-capture".to_owned()),
        },
        sinks: vec![
            built_in_audio("Headphones", 68, "running"),
            display_audio(false),
        ],
        sources: vec![AudioDevice {
            id: 51,
            name: "alsa_input.usb-Rode_NT-USB.mono".to_owned(),
            description: "Rode NT-USB Microphone".to_owned(),
            volume: 0.82,
            volume_pct: 82,
            muted: false,
            is_default: true,
            active_port: Some("Microphone".to_owned()),
            profile: None,
            state: "running".to_owned(),
        }],
        streams: playback_streams(false),
        default_sink_id: Some(40),
        default_source_id: Some(51),
        ..PipeWireSnapshot::default()
    }
}

fn built_in_audio(port: &str, volume_pct: u16, state: &str) -> AudioDevice {
    AudioDevice {
        id: 40,
        name: "alsa_output.pci-0000_00_1f.3.analog-stereo".to_owned(),
        description: "Built-in Audio Analog Stereo".to_owned(),
        volume: f64::from(volume_pct) / 100.0,
        volume_pct,
        muted: false,
        is_default: true,
        active_port: Some(port.to_owned()),
        profile: Some("Analog Stereo Duplex".to_owned()),
        state: state.to_owned(),
    }
}

fn display_audio(studio: bool) -> AudioDevice {
    let (description, port, profile, volume_pct) = if studio {
        (
            "HDMI / DisplayPort — LG UltraGear",
            "HDMI",
            "Digital Stereo (HDMI)",
            45,
        )
    } else {
        (
            "DisplayPort Audio (LG UltraGear)",
            "HDMI / DisplayPort",
            "Digital Stereo",
            55,
        )
    };
    AudioDevice {
        id: 41,
        name: "alsa_output.pci-0000_01_00.1.hdmi-stereo".to_owned(),
        description: description.to_owned(),
        volume: f64::from(volume_pct) / 100.0,
        volume_pct,
        muted: false,
        is_default: false,
        active_port: Some(port.to_owned()),
        profile: Some(profile.to_owned()),
        state: "idle".to_owned(),
    }
}

fn playback_streams(studio: bool) -> Vec<AudioStream> {
    if studio {
        vec![
            playback(70, "Spotify", "Playback", 72),
            playback(71, "Firefox", "YouTube — Ambient Synth", 40),
        ]
    } else {
        vec![
            playback(70, "Spotify", "Music Playback", 80),
            AudioStream {
                state: "idle".to_owned(),
                ..playback(71, "Firefox", "Audio Stream", 50)
            },
        ]
    }
}

fn playback(id: u32, name: &str, description: &str, volume_pct: u16) -> AudioStream {
    AudioStream {
        id,
        name: name.to_owned(),
        description: description.to_owned(),
        app_name: Some(name.to_owned()),
        app_id: None,
        media_role: None,
        sec_pid: None,
        direction: AudioStreamDirection::Playback,
        volume: f64::from(volume_pct) / 100.0,
        volume_pct,
        muted: false,
        state: "running".to_owned(),
    }
}
