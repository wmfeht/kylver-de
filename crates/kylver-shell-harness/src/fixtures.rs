//! Deterministic offline service fixtures for the headless Kylver shell harness.
//!
//! Populates [`ServiceHub`] in memory without touching D-Bus, Wayland, or user XDG directories
//! so PNG snapshots, `--tree` dumps, and integration tests are bit-reproducible across machines.

use std::path::PathBuf;
use std::str::FromStr;

use chrono::{FixedOffset, TimeZone};
use kylver_protocol::ipc::{
    CaptureAudioMode, CaptureEventPayload, CaptureStatusSnapshot, CaptureTarget,
    CompositorSnapshot, OutputModeSummary, OutputSummary, WindowSummary, WorkspaceSnapshot,
};
use kylver_services::launcher::{RecentFile, build_kylver_menu_tree};
use kylver_services::notifications::{IncomingNotification, NotificationUrgency};
use kylver_services::{
    AppBadge, AudioDevice, AudioStream, AudioStreamDirection, BatterySnapshot, BatteryState,
    ClockSnapshot, ConnectivityState, DesktopApp, HourlyBatteryBucket, LauncherSnapshot,
    MicPeakSnapshot, NetworkDeviceInfo, NetworkKind, NetworkSnapshot, NetworkStats,
    OpenWindowEntry, PinStore, PipeWireSnapshot, PowerProfileSnapshot, PowerSnapshot, ServiceHub,
    TrayItem, TraySnapshot, TrayStatus, WifiAccessPoint, bundled_preset_names,
};

/// Named offline fixture profile populating [`ServiceHub`] with deterministic state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FixtureProfile {
    /// Realistic daily-driver desktop state (multi-workspace, audio, Wi-Fi, battery, tray, notifications).
    #[default]
    Rich,
    /// Minimal empty/idle workstation state (no battery, no notifications, disconnected Wi-Fi).
    Minimal,
    /// Stress-test state (long titles, 9 workspaces, critical battery, muted audio, DND, 12 notifications, 6 tray items).
    Stress,
    /// Active screen-recording state with live microphone meter and recording HUD metadata.
    Recording,
}

impl FixtureProfile {
    /// Canonical lowercase CLI name for this profile.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rich => "rich",
            Self::Minimal => "minimal",
            Self::Stress => "stress",
            Self::Recording => "recording",
        }
    }

    /// All supported fixture profiles.
    pub const ALL: [Self; 4] = [Self::Rich, Self::Minimal, Self::Stress, Self::Recording];
}

impl FromStr for FixtureProfile {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "rich" => Ok(Self::Rich),
            "minimal" => Ok(Self::Minimal),
            "stress" => Ok(Self::Stress),
            "recording" => Ok(Self::Recording),
            other => Err(format!(
                "unknown fixture `{other}` (expected: rich, minimal, stress, recording)"
            )),
        }
    }
}

/// Deterministic wall-clock snapshot (`Thu Dec 10 2026 10:42:00 UTC`) used by offline fixtures.
#[must_use]
pub fn deterministic_clock() -> ClockSnapshot {
    let tz = FixedOffset::east_opt(0).unwrap_or_else(|| FixedOffset::east_opt(0).expect("UTC"));
    let dt = tz
        .with_ymd_and_hms(2026, 12, 10, 10, 42, 0)
        .single()
        .expect("valid fixed fixture date");
    ClockSnapshot::from_datetime(&dt)
}

/// Populates `hub` with deterministic state for `profile` at logical `viewport_size` and `scale`.
pub fn apply_fixture(
    hub: &ServiceHub,
    profile: FixtureProfile,
    viewport_size: (f32, f32),
    scale: f32,
) {
    hub.set_clock_snapshot(deterministic_clock());

    let comp = build_compositor_snapshot(profile, viewport_size, scale);
    hub.update_compositor_snapshot(comp.clone());
    hub.pipewire()
        .set_snapshot(build_pipewire_snapshot(profile));
    hub.network().set_snapshot(build_network_snapshot(profile));
    hub.power().set_snapshot(build_power_snapshot(profile));
    hub.tray().set_snapshot(build_tray_snapshot(profile));
    hub.set_launcher_snapshot(build_launcher_snapshot(&comp));

    apply_notifications_fixture(hub, profile);
    apply_capture_fixture(hub, profile);
    hub.sync_service_snapshots();
}

/// Builds a deterministic [`CompositorSnapshot`] for `profile`.
#[must_use]
pub fn build_compositor_snapshot(
    profile: FixtureProfile,
    viewport_size: (f32, f32),
    scale: f32,
) -> CompositorSnapshot {
    let scale_120 = ((scale.clamp(0.5, 4.0) * 120.0).round() as u32).max(60);
    let phys_w = (viewport_size.0 * scale).round().max(320.0) as u32;
    let phys_h = (viewport_size.1 * scale).round().max(240.0) as u32;

    let primary_output = OutputSummary {
        name: "DP-1".to_owned(),
        width: phys_w,
        height: phys_h,
        refresh_mhz: 144_000,
        scale_120,
        focused: true,
        x: 0,
        y: 0,
        transform: 0,
        physical_width_mm: 597,
        physical_height_mm: 336,
        internal: false,
        make: "LG Display".to_owned(),
        model: "UltraGear 27GP850".to_owned(),
        description: "LG UltraGear 27\" (DP-1)".to_owned(),
        mirror_of: None,
        available_modes: vec![
            OutputModeSummary {
                width: phys_w,
                height: phys_h,
                refresh_mhz: 144_000,
            },
            OutputModeSummary {
                width: 1920,
                height: 1080,
                refresh_mhz: 120_000,
            },
            OutputModeSummary {
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
            },
        ],
        ..OutputSummary::default()
    };

    let secondary_output = OutputSummary {
        name: "eDP-1".to_owned(),
        width: 1920,
        height: 1200,
        refresh_mhz: 60_000,
        scale_120: 150,
        focused: false,
        x: viewport_size.0.round() as i32,
        y: 120,
        transform: 0,
        physical_width_mm: 302,
        physical_height_mm: 189,
        internal: true,
        make: "BOE".to_owned(),
        model: "NV140WUM-N61".to_owned(),
        description: "Built-in Laptop Display (eDP-1)".to_owned(),
        mirror_of: None,
        available_modes: vec![
            OutputModeSummary {
                width: 1920,
                height: 1200,
                refresh_mhz: 60_000,
            },
            OutputModeSummary {
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
            },
        ],
        ..OutputSummary::default()
    };

    let layouts = vec![
        "kylver.dwindle".to_owned(),
        "kylver.master".to_owned(),
        "kylver.scroll".to_owned(),
        "kylver.floating".to_owned(),
    ];

    match profile {
        FixtureProfile::Minimal => CompositorSnapshot {
            wayland_display: "kylver-harness-0".to_owned(),
            xwayland_display: None,
            active_workspace: 1,
            active_layout: "kylver.dwindle".to_owned(),
            available_layouts: layouts,
            focused_window_id: None,
            shell_connected: true,
            theme_name: "default".to_owned(),
            roundness_percent: 100,
            workspaces: vec![WorkspaceSnapshot {
                id: 1,
                name: "1".to_owned(),
                layout_id: "kylver.dwindle".to_owned(),
                window_count: 0,
                active: true,
                urgent: false,
            }],
            windows: Vec::new(),
            outputs: vec![primary_output],
            panels: Vec::new(),
            capture: CaptureStatusSnapshot::default(),
            overview: None,
            compositor_fps: 60,
            compositor_cpu_tenths: 6,
            ..CompositorSnapshot::default()
        },
        FixtureProfile::Stress => {
            let mut workspaces = Vec::new();
            for id in 1..=9 {
                workspaces.push(WorkspaceSnapshot {
                    id,
                    name: id.to_string(),
                    layout_id: if id == 2 {
                        "kylver.master".to_owned()
                    } else if id == 4 {
                        "kylver.scroll".to_owned()
                    } else {
                        "kylver.dwindle".to_owned()
                    },
                    window_count: usize::from(id % 3 != 0) + usize::from(id == 1) * 3,
                    active: id == 1,
                    urgent: id == 3 || id == 7,
                });
            }
            let long_title = "crates/kylver-shell-harness/src/fixtures.rs — extremely long focused window title to verify ellipsis truncation and five-zone status bar spacing without clipping";
            let windows = vec![
                WindowSummary {
                    id: 101,
                    app_id: "org.neovim.nvim".to_owned(),
                    title: long_title.to_owned(),
                    workspace_id: 1,
                    focused: true,
                    floating: true,
                    fullscreen: false,
                    maximized: false,
                    urgent: false,
                    geometry: [80, 60, 1200, 760],
                },
                WindowSummary {
                    id: 102,
                    app_id: "foot".to_owned(),
                    title: "cargo test --workspace".to_owned(),
                    workspace_id: 1,
                    focused: false,
                    floating: false,
                    fullscreen: false,
                    maximized: false,
                    urgent: false,
                    geometry: [0, 32, 720, 868],
                },
                WindowSummary {
                    id: 103,
                    app_id: "firefox".to_owned(),
                    title: "Kylver Architecture Docs — Mozilla Firefox".to_owned(),
                    workspace_id: 2,
                    focused: false,
                    floating: false,
                    fullscreen: false,
                    maximized: false,
                    urgent: false,
                    geometry: [0, 32, 1440, 868],
                },
                WindowSummary {
                    id: 104,
                    app_id: "element".to_owned(),
                    title: "Element — #kylver-dev".to_owned(),
                    workspace_id: 3,
                    focused: false,
                    floating: false,
                    fullscreen: false,
                    maximized: false,
                    urgent: false,
                    geometry: [0, 32, 1440, 868],
                },
            ];
            CompositorSnapshot {
                wayland_display: "kylver-harness-0".to_owned(),
                xwayland_display: None,
                active_workspace: 1,
                active_layout: "kylver.dwindle".to_owned(),
                available_layouts: layouts,
                focused_window_id: Some(101),
                shell_connected: true,
                theme_name: "default".to_owned(),
                roundness_percent: 100,
                workspaces,
                windows,
                outputs: vec![primary_output, secondary_output],
                panels: Vec::new(),
                capture: CaptureStatusSnapshot {
                    recording: true,
                    target: Some(CaptureTarget::FullScreen),
                    region: Some([0, 0, viewport_size.0 as i32, viewport_size.1 as i32]),
                    audio: CaptureAudioMode::Both,
                    fps: 60,
                    include_cursor: true,
                    output_path: Some("/tmp/kylver-recording.mp4".to_owned()),
                    encoder: Some("h264_vaapi".to_owned()),
                    started_at_unix_ms: Some(1_796_899_200_000),
                    elapsed_ms: 83_400,
                    ..CaptureStatusSnapshot::default()
                },
                overview: None,
                compositor_fps: 144,
                compositor_cpu_tenths: 148,
                ..CompositorSnapshot::default()
            }
        }
        FixtureProfile::Recording => {
            let mut snap = build_compositor_snapshot(FixtureProfile::Rich, viewport_size, scale);
            snap.capture = CaptureStatusSnapshot {
                recording: true,
                target: Some(CaptureTarget::Region {
                    x: 120,
                    y: 96,
                    width: 1120,
                    height: 680,
                }),
                region: Some([120, 96, 1120, 680]),
                audio: CaptureAudioMode::Mic,
                fps: 60,
                include_cursor: true,
                output_path: Some("/tmp/kylver-capture-demo.mp4".to_owned()),
                encoder: Some("h264_vaapi".to_owned()),
                started_at_unix_ms: Some(1_796_899_278_000),
                elapsed_ms: 42_000,
                ..CaptureStatusSnapshot::default()
            };
            snap
        }
        FixtureProfile::Rich => CompositorSnapshot {
            wayland_display: "kylver-harness-0".to_owned(),
            xwayland_display: None,
            active_workspace: 1,
            active_layout: "kylver.dwindle".to_owned(),
            available_layouts: layouts,
            focused_window_id: Some(101),
            shell_connected: true,
            theme_name: "default".to_owned(),
            roundness_percent: 100,
            workspaces: vec![
                WorkspaceSnapshot {
                    id: 1,
                    name: "1".to_owned(),
                    layout_id: "kylver.dwindle".to_owned(),
                    window_count: 3,
                    active: true,
                    urgent: false,
                },
                WorkspaceSnapshot {
                    id: 2,
                    name: "2".to_owned(),
                    layout_id: "kylver.master".to_owned(),
                    window_count: 1,
                    active: false,
                    urgent: false,
                },
                WorkspaceSnapshot {
                    id: 3,
                    name: "3".to_owned(),
                    layout_id: "kylver.scroll".to_owned(),
                    window_count: 1,
                    active: false,
                    urgent: true,
                },
                WorkspaceSnapshot {
                    id: 4,
                    name: "4".to_owned(),
                    layout_id: "kylver.dwindle".to_owned(),
                    window_count: 0,
                    active: false,
                    urgent: false,
                },
                WorkspaceSnapshot {
                    id: 5,
                    name: "5".to_owned(),
                    layout_id: "kylver.dwindle".to_owned(),
                    window_count: 0,
                    active: false,
                    urgent: false,
                },
            ],
            windows: vec![
                WindowSummary {
                    id: 101,
                    app_id: "foot".to_owned(),
                    title: "crates/kylver-shell-ui — nvim".to_owned(),
                    workspace_id: 1,
                    focused: true,
                    floating: false,
                    fullscreen: false,
                    maximized: false,
                    urgent: false,
                    geometry: [0, 32, 720, 868],
                },
                WindowSummary {
                    id: 102,
                    app_id: "firefox".to_owned(),
                    title: "Rune UI Framework — Docs".to_owned(),
                    workspace_id: 1,
                    focused: false,
                    floating: false,
                    fullscreen: false,
                    maximized: false,
                    urgent: false,
                    geometry: [720, 32, 720, 434],
                },
                WindowSummary {
                    id: 103,
                    app_id: "spotify".to_owned(),
                    title: "Spotify".to_owned(),
                    workspace_id: 1,
                    focused: false,
                    floating: false,
                    fullscreen: false,
                    maximized: false,
                    urgent: false,
                    geometry: [720, 466, 720, 434],
                },
                WindowSummary {
                    id: 104,
                    app_id: "Alacritty".to_owned(),
                    title: "htop".to_owned(),
                    workspace_id: 2,
                    focused: false,
                    floating: false,
                    fullscreen: false,
                    maximized: false,
                    urgent: false,
                    geometry: [0, 32, 1440, 868],
                },
                WindowSummary {
                    id: 105,
                    app_id: "signal".to_owned(),
                    title: "Signal".to_owned(),
                    workspace_id: 3,
                    focused: false,
                    floating: false,
                    fullscreen: false,
                    maximized: false,
                    urgent: false,
                    geometry: [0, 32, 1440, 868],
                },
            ],
            outputs: vec![primary_output, secondary_output],
            panels: Vec::new(),
            capture: CaptureStatusSnapshot::default(),
            overview: None,
            compositor_fps: 144,
            compositor_cpu_tenths: 18,
            ..CompositorSnapshot::default()
        },
    }
}

fn build_pipewire_snapshot(profile: FixtureProfile) -> PipeWireSnapshot {
    match profile {
        FixtureProfile::Minimal => PipeWireSnapshot {
            available: true,
            nodes: Vec::new(),
            active_playback_apps: Vec::new(),
            mic_peak: MicPeakSnapshot::default(),
            sinks: vec![AudioDevice {
                id: 40,
                name: "alsa_output.pci-0000_00_1f.3.analog-stereo".to_owned(),
                description: "Built-in Audio Analog Stereo".to_owned(),
                volume: 0.50,
                volume_pct: 50,
                muted: false,
                is_default: true,
                active_port: Some("Speakers".to_owned()),
                profile: Some("Analog Stereo Duplex".to_owned()),
                state: "idle".to_owned(),
            }],
            sources: Vec::new(),
            streams: Vec::new(),
            default_sink_id: Some(40),
            default_source_id: None,
        },
        FixtureProfile::Stress => PipeWireSnapshot {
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
            sinks: vec![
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
                AudioDevice {
                    id: 41,
                    name: "alsa_output.pci-0000_01_00.1.hdmi-stereo".to_owned(),
                    description: "HDMI / DisplayPort — LG UltraGear".to_owned(),
                    volume: 0.45,
                    volume_pct: 45,
                    muted: false,
                    is_default: false,
                    active_port: Some("HDMI".to_owned()),
                    profile: Some("Digital Stereo (HDMI)".to_owned()),
                    state: "idle".to_owned(),
                },
            ],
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
            streams: vec![
                AudioStream {
                    id: 70,
                    name: "Spotify".to_owned(),
                    description: "Playback".to_owned(),
                    app_name: Some("Spotify".to_owned()),
                    direction: AudioStreamDirection::Playback,
                    volume: 0.72,
                    volume_pct: 72,
                    muted: false,
                    state: "running".to_owned(),
                },
                AudioStream {
                    id: 71,
                    name: "Firefox".to_owned(),
                    description: "YouTube — Ambient Synth".to_owned(),
                    app_name: Some("Firefox".to_owned()),
                    direction: AudioStreamDirection::Playback,
                    volume: 0.40,
                    volume_pct: 40,
                    muted: false,
                    state: "running".to_owned(),
                },
            ],
            default_sink_id: Some(40),
            default_source_id: Some(51),
        },
        FixtureProfile::Rich | FixtureProfile::Recording => PipeWireSnapshot {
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
                AudioDevice {
                    id: 40,
                    name: "alsa_output.pci-0000_00_1f.3.analog-stereo".to_owned(),
                    description: "Built-in Audio Analog Stereo".to_owned(),
                    volume: 0.68,
                    volume_pct: 68,
                    muted: false,
                    is_default: true,
                    active_port: Some("Headphones".to_owned()),
                    profile: Some("Analog Stereo Duplex".to_owned()),
                    state: "running".to_owned(),
                },
                AudioDevice {
                    id: 41,
                    name: "alsa_output.pci-0000_01_00.1.hdmi-stereo".to_owned(),
                    description: "DisplayPort Audio (LG UltraGear)".to_owned(),
                    volume: 0.55,
                    volume_pct: 55,
                    muted: false,
                    is_default: false,
                    active_port: Some("HDMI / DisplayPort".to_owned()),
                    profile: Some("Digital Stereo".to_owned()),
                    state: "idle".to_owned(),
                },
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
            streams: vec![
                AudioStream {
                    id: 70,
                    name: "Spotify".to_owned(),
                    description: "Music Playback".to_owned(),
                    app_name: Some("Spotify".to_owned()),
                    direction: AudioStreamDirection::Playback,
                    volume: 0.80,
                    volume_pct: 80,
                    muted: false,
                    state: "running".to_owned(),
                },
                AudioStream {
                    id: 71,
                    name: "Firefox".to_owned(),
                    description: "Audio Stream".to_owned(),
                    app_name: Some("Firefox".to_owned()),
                    direction: AudioStreamDirection::Playback,
                    volume: 0.50,
                    volume_pct: 50,
                    muted: false,
                    state: "idle".to_owned(),
                },
            ],
            default_sink_id: Some(40),
            default_source_id: Some(51),
        },
    }
}

fn build_network_snapshot(profile: FixtureProfile) -> NetworkSnapshot {
    match profile {
        FixtureProfile::Minimal => NetworkSnapshot {
            available: true,
            wireless_enabled: true,
            connectivity: ConnectivityState::None,
            active_kind: NetworkKind::Disconnected,
            active_iface: None,
            active_ssid: None,
            signal_strength: 0,
            ethernet_speed_mbps: None,
            ipv4_address: None,
            gateway: None,
            devices: vec![NetworkDeviceInfo {
                object_path: "/org/freedesktop/NetworkManager/Devices/2".to_owned(),
                iface: "wlan0".to_owned(),
                kind: NetworkKind::Wifi,
                state: 30,
                connected: false,
                ipv4_address: None,
                gateway: None,
                speed_mbps: None,
            }],
            access_points: Vec::new(),
            stats: None,
            ..NetworkSnapshot::default()
        },
        FixtureProfile::Rich | FixtureProfile::Stress | FixtureProfile::Recording => {
            NetworkSnapshot {
                available: true,
                wireless_enabled: true,
                connectivity: ConnectivityState::Full,
                active_kind: NetworkKind::Wifi,
                active_iface: Some("wlan0".to_owned()),
                active_ssid: Some("Studio-5G".to_owned()),
                signal_strength: 84,
                ethernet_speed_mbps: None,
                ipv4_address: Some("192.168.1.42".to_owned()),
                gateway: Some("192.168.1.1".to_owned()),
                devices: vec![
                    NetworkDeviceInfo {
                        object_path: "/org/freedesktop/NetworkManager/Devices/2".to_owned(),
                        iface: "wlan0".to_owned(),
                        kind: NetworkKind::Wifi,
                        state: 100,
                        connected: true,
                        ipv4_address: Some("192.168.1.42".to_owned()),
                        gateway: Some("192.168.1.1".to_owned()),
                        speed_mbps: None,
                    },
                    NetworkDeviceInfo {
                        object_path: "/org/freedesktop/NetworkManager/Devices/1".to_owned(),
                        iface: "enp4s0".to_owned(),
                        kind: NetworkKind::Ethernet,
                        state: 20,
                        connected: false,
                        ipv4_address: None,
                        gateway: None,
                        speed_mbps: Some(2500),
                    },
                ],
                access_points: vec![
                    WifiAccessPoint {
                        ssid: "Studio-5G".to_owned(),
                        bssid: "AA:BB:CC:11:22:01".to_owned(),
                        strength: 84,
                        frequency_mhz: 5180,
                        band: "5ghz".to_owned(),
                        secured: true,
                        active: true,
                    },
                    WifiAccessPoint {
                        ssid: "Studio-6E".to_owned(),
                        bssid: "AA:BB:CC:11:22:02".to_owned(),
                        strength: 76,
                        frequency_mhz: 6115,
                        band: "6ghz".to_owned(),
                        secured: true,
                        active: false,
                    },
                    WifiAccessPoint {
                        ssid: "Lab-Guest".to_owned(),
                        bssid: "AA:BB:CC:11:22:03".to_owned(),
                        strength: 58,
                        frequency_mhz: 2437,
                        band: "2.4ghz".to_owned(),
                        secured: false,
                        active: false,
                    },
                    WifiAccessPoint {
                        ssid: "NeighborMesh".to_owned(),
                        bssid: "AA:BB:CC:11:22:04".to_owned(),
                        strength: 34,
                        frequency_mhz: 5745,
                        band: "5ghz".to_owned(),
                        secured: true,
                        active: false,
                    },
                ],
                stats: Some(NetworkStats {
                    iface: "wlan0".to_owned(),
                    rx_bytes_per_sec: 1_840_000.0,
                    tx_bytes_per_sec: 420_000.0,
                    rx_bytes: 1_450_000_000,
                    tx_bytes: 310_000_000,
                }),
                ..NetworkSnapshot::default()
            }
        }
    }
}

fn build_power_snapshot(profile: FixtureProfile) -> PowerSnapshot {
    let base_hour = 1_796_812_800u64;
    let usage_24h: Vec<HourlyBatteryBucket> = (0u64..24)
        .map(|i| {
            let charging = i < 6 || i == 15;
            let pct = if charging {
                (58.0 + (i as f64) * 6.5).min(100.0)
            } else {
                (98.0 - ((i.saturating_sub(5)) as f64) * 2.1).clamp(12.0, 100.0)
            };
            HourlyBatteryBucket {
                hour_epoch: base_hour + i * 3600,
                avg_percentage: pct,
                min_percentage: (pct - 2.0).max(0.0),
                max_percentage: (pct + 2.0).min(100.0),
                charging,
                sample_count: 12,
            }
        })
        .collect();

    let profiles = PowerProfileSnapshot {
        available: true,
        active_profile: match profile {
            FixtureProfile::Stress => "power-saver".to_owned(),
            _ => "balanced".to_owned(),
        },
        profiles: vec![
            "power-saver".to_owned(),
            "balanced".to_owned(),
            "performance".to_owned(),
        ],
    };

    match profile {
        FixtureProfile::Minimal => PowerSnapshot {
            available: true,
            on_battery: false,
            battery: BatterySnapshot {
                is_present: false,
                percentage: 0.0,
                state: BatteryState::Unknown,
                time_to_empty: 0,
                time_to_full: 0,
                energy: 0.0,
                energy_rate: 0.0,
                energy_full: 0.0,
                energy_full_design: 0.0,
                capacity: 0.0,
            },
            power_profiles: profiles,
            usage_24h: Vec::new(),
            ..PowerSnapshot::default()
        },
        FixtureProfile::Stress => PowerSnapshot {
            available: true,
            on_battery: true,
            battery: BatterySnapshot {
                is_present: true,
                percentage: 12.0,
                state: BatteryState::Discharging,
                time_to_empty: 24 * 60,
                time_to_full: 0,
                energy: 7.4,
                energy_rate: 18.5,
                energy_full: 62.0,
                energy_full_design: 66.0,
                capacity: 93.9,
            },
            power_profiles: profiles,
            usage_24h,
            ..PowerSnapshot::default()
        },
        FixtureProfile::Rich | FixtureProfile::Recording => PowerSnapshot {
            available: true,
            on_battery: true,
            battery: BatterySnapshot {
                is_present: true,
                percentage: 74.0,
                state: BatteryState::Discharging,
                time_to_empty: 4 * 3600 + 12 * 60,
                time_to_full: 0,
                energy: 46.2,
                energy_rate: 11.0,
                energy_full: 62.4,
                energy_full_design: 66.0,
                capacity: 94.5,
            },
            power_profiles: profiles,
            usage_24h,
            ..PowerSnapshot::default()
        },
    }
}

fn build_tray_snapshot(profile: FixtureProfile) -> TraySnapshot {
    let make_item = |id: &str, title: &str, status: TrayStatus| TrayItem {
        service_key: format!(":1.42/org/ayatana/NotificationItem/{id}"),
        bus_name: format!("org.kylver.fixture.{id}"),
        object_path: "/StatusNotifierItem".to_owned(),
        id: id.to_owned(),
        title: title.to_owned(),
        status,
        icon_name: Some(id.to_owned()),
        icon_theme_path: None,
        icon_path: None,
        is_symbolic: false,
        pixmap: None,
        tooltip_title: Some(title.to_owned()),
        tooltip_description: Some(format!("{title} running in background")),
        item_is_menu: false,
        menu_path: Some("/MenuBar".to_owned()),
    };

    let items = match profile {
        FixtureProfile::Minimal => Vec::new(),
        FixtureProfile::Rich | FixtureProfile::Recording => vec![
            make_item("discord", "Discord", TrayStatus::Active),
            make_item("obs", "OBS Studio", TrayStatus::Active),
            make_item("syncthing", "Syncthing", TrayStatus::Active),
        ],
        FixtureProfile::Stress => vec![
            make_item("discord", "Discord", TrayStatus::NeedsAttention),
            make_item("obs", "OBS Studio", TrayStatus::Active),
            make_item("steam", "Steam", TrayStatus::Active),
            make_item("syncthing", "Syncthing", TrayStatus::Active),
            make_item("tailscale", "Tailscale", TrayStatus::Active),
            make_item("dropbox", "Dropbox", TrayStatus::Active),
        ],
    };

    TraySnapshot {
        available: true,
        watcher_hosted: true,
        items,
    }
}

fn apply_notifications_fixture(hub: &ServiceHub, profile: FixtureProfile) {
    let svc = hub.notifications();
    let _ = svc.dismiss_all();
    svc.clear_history();
    let _ = svc.set_dnd(false);

    match profile {
        FixtureProfile::Minimal => {}
        FixtureProfile::Rich | FixtureProfile::Recording => {
            let entries = [
                IncomingNotification {
                    app_name: "Signal".to_owned(),
                    replaces_id: 0,
                    app_icon: "signal".to_owned(),
                    summary: "Alex Rivera".to_owned(),
                    body: "Pushed the updated shader pipeline — ready for review.".to_owned(),
                    actions: vec![
                        "default".to_owned(),
                        "Open".to_owned(),
                        "reply".to_owned(),
                        "Mark Read".to_owned(),
                    ],
                    expire_timeout: 0,
                    urgency: NotificationUrgency::Normal,
                    value: None,
                    sync_tag: None,
                    transient: false,
                    resident: false,
                    desktop_entry: Some("signal".to_owned()),
                    category: Some("im.received".to_owned()),
                    action_icons: false,
                    image_data: None,
                    image_path: None,
                    sender_pid: None,
                    sound_file: None,
                    sound_name: None,
                    suppress_sound: true,
                },
                IncomingNotification {
                    app_name: "Cargo".to_owned(),
                    replaces_id: 0,
                    app_icon: "utilities-terminal".to_owned(),
                    summary: "Workspace build finished".to_owned(),
                    body: "<b>kylver-de</b> compiled cleanly in 4.2s.".to_owned(),
                    actions: vec!["default".to_owned(), "Inspect".to_owned()],
                    expire_timeout: 0,
                    urgency: NotificationUrgency::Low,
                    value: Some(100),
                    sync_tag: None,
                    transient: false,
                    resident: false,
                    desktop_entry: Some("foot".to_owned()),
                    category: Some("transfer.complete".to_owned()),
                    action_icons: false,
                    image_data: None,
                    image_path: None,
                    sender_pid: None,
                    sound_file: None,
                    sound_name: None,
                    suppress_sound: true,
                },
                IncomingNotification {
                    app_name: "UPower".to_owned(),
                    replaces_id: 0,
                    app_icon: "battery-caution".to_owned(),
                    summary: "Battery calibration reminder".to_owned(),
                    body: "Charge limit currently set to 80% for longevity.".to_owned(),
                    actions: Vec::new(),
                    expire_timeout: 0,
                    urgency: NotificationUrgency::Critical,
                    value: None,
                    sync_tag: None,
                    transient: false,
                    resident: false,
                    desktop_entry: None,
                    category: Some("device".to_owned()),
                    action_icons: false,
                    image_data: None,
                    image_path: None,
                    sender_pid: None,
                    sound_file: None,
                    sound_name: None,
                    suppress_sound: true,
                },
            ];
            for item in entries {
                let _ = svc.ingest(item);
            }
        }
        FixtureProfile::Stress => {
            for idx in 1..=10 {
                let urgency = if idx % 4 == 0 {
                    NotificationUrgency::Critical
                } else if idx % 3 == 0 {
                    NotificationUrgency::Low
                } else {
                    NotificationUrgency::Normal
                };
                let _ = svc.ingest(IncomingNotification {
                    app_name: if idx % 2 == 0 {
                        "Element".to_owned()
                    } else {
                        "GitHub".to_owned()
                    },
                    replaces_id: 0,
                    app_icon: String::new(),
                    summary: format!("Stress notification #{idx} with extended headline"),
                    body: format!(
                        "Detailed body line for notification #{idx} checking wrapping and scroll behavior."
                    ),
                    actions: vec!["default".to_owned(), "Open".to_owned()],
                    expire_timeout: 0,
                    urgency,
                    value: (idx == 2).then_some(64),
                    sync_tag: None,
                    transient: false,
                    resident: false,
                    desktop_entry: None,
                    category: None,
                    action_icons: false,
                    image_data: None,
                    image_path: None,
                    sender_pid: None,
                    sound_file: None,
                    sound_name: None,
                    suppress_sound: true,
                });
            }
            let _ = svc.set_dnd(true);
        }
    }
}

fn apply_capture_fixture(hub: &ServiceHub, profile: FixtureProfile) {
    if matches!(
        profile,
        FixtureProfile::Rich | FixtureProfile::Stress | FixtureProfile::Recording
    ) {
        hub.record_capture_event(CaptureEventPayload::ScreenshotSaved {
            path: "/tmp/kylver-shot-1040.png".to_owned(),
            width: 2560,
            height: 1440,
            copied_to_clipboard: true,
        });
        hub.record_capture_event(CaptureEventPayload::RecordingStopped {
            path: "/tmp/kylver-demo-1035.mp4".to_owned(),
            duration_ms: 18_500,
            frames: 1110,
            width: 1920,
            height: 1080,
        });
    }
}

fn build_launcher_snapshot(comp: &CompositorSnapshot) -> LauncherSnapshot {
    let apps = vec![
        fixture_app(
            "foot",
            "Foot Terminal",
            "Fast Wayland terminal",
            "foot",
            true,
            AppBadge::Tui,
        ),
        fixture_app(
            "firefox",
            "Firefox",
            "Web Browser",
            "firefox",
            false,
            AppBadge::None,
        ),
        fixture_app(
            "nvim",
            "Neovim",
            "Hyperextensible Vim-based text editor",
            "nvim",
            true,
            AppBadge::Tui,
        ),
        fixture_app(
            "spotify",
            "Spotify",
            "Music streaming",
            "spotify",
            false,
            AppBadge::None,
        ),
        fixture_app(
            "files",
            "Files",
            "Browse local files",
            "nautilus",
            false,
            AppBadge::None,
        ),
        fixture_app(
            "settings",
            "Kylver Settings",
            "Desktop appearance and inputs",
            "kylverctl",
            false,
            AppBadge::None,
        ),
        fixture_app(
            "btop",
            "Btop Monitor",
            "Interactive system resource monitor",
            "btop",
            true,
            AppBadge::Tui,
        ),
        fixture_app(
            "docs",
            "Kylver Docs",
            "Desktop architecture and Luau extension guide",
            "xdg-open https://kylver.dev/docs",
            false,
            AppBadge::WebApp,
        ),
    ];

    let menu_tree = build_kylver_menu_tree(&apps, bundled_preset_names());

    let open_windows: Vec<OpenWindowEntry> = comp
        .windows
        .iter()
        .map(|w| OpenWindowEntry {
            window_id: w.id,
            app_id: w.app_id.clone(),
            title: w.title.clone(),
            workspace_id: w.workspace_id,
            focused: w.focused,
            floating: w.floating,
            fullscreen: w.fullscreen,
        })
        .collect();

    let recent_files = vec![
        RecentFile {
            path: PathBuf::from(
                "/home/kylver/dev/kylver-de/crates/kylver-shell-ui/src/bar/status_bar.rs",
            ),
            name: "status_bar.rs".to_owned(),
            parent_display: "~/dev/kylver-de/crates/kylver-shell-ui/src/bar".to_owned(),
            is_dir: false,
            modified_unix: 1_796_899_100,
            relative_time: "4 min ago".to_owned(),
        },
        RecentFile {
            path: PathBuf::from("/home/kylver/notes/architecture-plan.md"),
            name: "architecture-plan.md".to_owned(),
            parent_display: "~/notes".to_owned(),
            is_dir: false,
            modified_unix: 1_796_898_200,
            relative_time: "19 min ago".to_owned(),
        },
        RecentFile {
            path: PathBuf::from("/home/kylver/.config/kylver/config.toml"),
            name: "config.toml".to_owned(),
            parent_display: "~/.config/kylver".to_owned(),
            is_dir: false,
            modified_unix: 1_796_895_600,
            relative_time: "1 hr ago".to_owned(),
        },
    ];

    let mut pins = PinStore::default();
    for app in apps.iter().take(6) {
        let _ = pins.pin(&app.id);
    }

    LauncherSnapshot {
        apps,
        open_windows,
        recent_files,
        pins,
        menu_tree,
    }
}

fn fixture_app(
    id: &str,
    name: &str,
    comment: &str,
    exec: &str,
    terminal: bool,
    badge: AppBadge,
) -> DesktopApp {
    DesktopApp {
        id: format!("apps.{id}"),
        desktop_id: id.to_owned(),
        name: name.to_owned(),
        generic_name: comment.to_owned(),
        comment: comment.to_owned(),
        exec: exec.to_owned(),
        raw_exec: exec.to_owned(),
        icon_name: id.to_owned(),
        icon_path: None,
        keywords: vec![id.to_owned(), name.to_ascii_lowercase()],
        categories: vec!["Utility".to_owned()],
        terminal,
        startup_wm_class: None,
        badge,
        desktop_file: PathBuf::from(format!("/usr/share/applications/{id}.desktop")),
    }
}
