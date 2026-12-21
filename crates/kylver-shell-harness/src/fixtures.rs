// SPDX-License-Identifier: MIT

//! Deterministic offline service fixtures for the headless Kylver shell harness.
//!
//! Populates [`ServiceHub`] in memory without touching D-Bus, Wayland, or user XDG directories
//! so PNG snapshots, `--tree` dumps, and integration tests are bit-reproducible across machines.

use std::io::Cursor;
use std::str::FromStr;

use chrono::{FixedOffset, TimeZone};
use image::{ImageFormat, Rgba, RgbaImage};
use kylver_protocol::ipc::CaptureEventPayload;
use kylver_services::{
    BrightnessBackend, ClockSnapshot, DisplayBrightnessInfo, Fcitx5Group, Fcitx5InputMethod,
    Fcitx5Snapshot, ServiceHub, TrayItem, TraySnapshot, TrayStatus,
};

mod audio;
mod bluetooth;
mod compositor;
mod launcher;
mod media;
mod network;
mod notifications;
mod power;

use audio::build_pipewire_snapshot;
use bluetooth::build_bluetooth_snapshot;
pub use compositor::build_compositor_snapshot;
use launcher::build_launcher_snapshot;
use media::build_media_players;
use network::build_network_snapshot;
use notifications::apply_notifications_fixture;
use power::build_power_snapshot;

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
    hub.bluetooth()
        .set_snapshot(build_bluetooth_snapshot(profile));
    let _ = hub.media().set_players(build_media_players(profile), true);
    hub.fcitx5().set_snapshot(build_fcitx5_snapshot(profile));
    hub.set_launcher_snapshot(build_launcher_snapshot(&comp));

    apply_monitor_fixture(hub, profile);
    apply_idle_fixture(hub, profile);
    apply_clipboard_fixture(hub, profile);
    apply_notifications_fixture(hub, profile);
    apply_capture_fixture(hub, profile);
    hub.sync_service_snapshots();
}

fn build_fcitx5_snapshot(profile: FixtureProfile) -> Fcitx5Snapshot {
    let us = Fcitx5InputMethod {
        name: "keyboard-us".to_owned(),
        layout: "us".to_owned(),
        short_label: "US".to_owned(),
        is_keyboard: true,
    };
    let mozc = Fcitx5InputMethod {
        name: "mozc".to_owned(),
        layout: String::new(),
        short_label: "あ".to_owned(),
        is_keyboard: false,
    };
    let hangul = Fcitx5InputMethod {
        name: "hangul".to_owned(),
        layout: String::new(),
        short_label: "한".to_owned(),
        is_keyboard: false,
    };

    match profile {
        FixtureProfile::Minimal => Fcitx5Snapshot::default(),
        FixtureProfile::Rich | FixtureProfile::Recording => {
            let items = vec![us, mozc];
            Fcitx5Snapshot {
                available: true,
                active_im: "keyboard-us".to_owned(),
                short_label: "US".to_owned(),
                is_ime_active: false,
                groups: vec![Fcitx5Group {
                    name: "Default".to_owned(),
                    default_layout: "us".to_owned(),
                    default_im: "keyboard-us".to_owned(),
                    items: items.clone(),
                }],
                input_methods: items,
            }
        }
        FixtureProfile::Stress => {
            let items = vec![us, mozc, hangul];
            Fcitx5Snapshot {
                available: true,
                active_im: "mozc".to_owned(),
                short_label: "あ".to_owned(),
                is_ime_active: true,
                groups: vec![Fcitx5Group {
                    name: "Default".to_owned(),
                    default_layout: "us".to_owned(),
                    default_im: "keyboard-us".to_owned(),
                    items: items.clone(),
                }],
                input_methods: items,
            }
        }
    }
}

fn apply_monitor_fixture(hub: &ServiceHub, profile: FixtureProfile) {
    match profile {
        FixtureProfile::Minimal => {
            let _ = hub.set_night_light(false, 6500);
            hub.monitors()
                .set_connector_info(DisplayBrightnessInfo::unavailable("DP-1"));
        }
        FixtureProfile::Rich => {
            let _ = hub.set_night_light(false, 4200);
            hub.monitors().set_connector_info(DisplayBrightnessInfo {
                connector: "eDP-1".to_owned(),
                available: true,
                percent: 82,
                backend: BrightnessBackend::Sysfs {
                    device: "intel_backlight".to_owned(),
                },
            });
            hub.monitors().set_connector_info(DisplayBrightnessInfo {
                connector: "DP-1".to_owned(),
                available: true,
                percent: 72,
                backend: BrightnessBackend::DdcCi { bus: 7 },
            });
        }
        FixtureProfile::Recording => {
            let _ = hub.set_night_light(true, 4200);
            hub.monitors().set_connector_info(DisplayBrightnessInfo {
                connector: "eDP-1".to_owned(),
                available: true,
                percent: 82,
                backend: BrightnessBackend::Sysfs {
                    device: "intel_backlight".to_owned(),
                },
            });
            hub.monitors().set_connector_info(DisplayBrightnessInfo {
                connector: "DP-1".to_owned(),
                available: true,
                percent: 72,
                backend: BrightnessBackend::DdcCi { bus: 7 },
            });
        }
        FixtureProfile::Stress => {
            let _ = hub.set_night_light(true, 3200);
            hub.monitors().set_connector_info(DisplayBrightnessInfo {
                connector: "eDP-1".to_owned(),
                available: true,
                percent: 60,
                backend: BrightnessBackend::Sysfs {
                    device: "intel_backlight".to_owned(),
                },
            });
            hub.monitors().set_connector_info(DisplayBrightnessInfo {
                connector: "DP-1".to_owned(),
                available: true,
                percent: 45,
                backend: BrightnessBackend::DdcCi { bus: 7 },
            });
        }
    }
}

fn apply_idle_fixture(hub: &ServiceHub, profile: FixtureProfile) {
    let stay_awake = matches!(profile, FixtureProfile::Stress | FixtureProfile::Recording);
    let _ = hub.set_stay_awake(stay_awake);
}

fn fixture_png_bytes(r: u8, g: u8, b: u8) -> Vec<u8> {
    let img = RgbaImage::from_pixel(16, 12, Rgba([r, g, b, 255]));
    let mut bytes = Vec::new();
    let _ = img.write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png);
    bytes
}

fn apply_clipboard_fixture(hub: &ServiceHub, profile: FixtureProfile) {
    let clip = hub.clipboard();
    let _ = clip.clear_with_options(true);

    let text_mimes = ["text/plain;charset=utf-8"];
    let png_mimes = ["image/png"];

    let pin_text = |text: &str| {
        if let Ok(Some(entry)) = clip.record_text(text, &text_mimes) {
            let _ = clip.set_pinned(&entry.id, true);
        }
    };
    let record_png = |png: &[u8]| {
        if !png.is_empty() {
            let _ = clip.record_image("image/png", png, &png_mimes);
        }
    };
    match profile {
        FixtureProfile::Minimal => {}
        FixtureProfile::Rich | FixtureProfile::Recording => {
            pin_text("cargo test --workspace");
            let _ = clip.record_text("https://kylver.dev/docs/extensions", &text_mimes);
            let _ = clip.record_text(
                "feat(WP-08-18): default bar layout & harness scenes",
                &text_mimes,
            );
            let png = fixture_png_bytes(92, 148, 224);
            record_png(&png);
        }
        FixtureProfile::Stress => {
            pin_text("RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps");
            pin_text("kylverctl modal toggle clipboard");
            for idx in 1..=8 {
                let _ = clip.record_text(
                    &format!(
                        "Stress clipboard snippet #{idx}: verifying virtualized preview rendering and search filtering"
                    ),
                    &text_mimes,
                );
            }
            let png_a = fixture_png_bytes(235, 110, 130);
            let png_b = fixture_png_bytes(110, 210, 145);
            record_png(&png_a);
            record_png(&png_b);
        }
    }
}

fn build_tray_snapshot(profile: FixtureProfile) -> TraySnapshot {
    let make_item = |id: &str, title: &str, status: TrayStatus| TrayItem {
        service_key: format!(":1.42/org/ayatana/NotificationItem/{id}"),
        bus_name: format!("org.kylver.fixture.{id}"),
        owner_pid: None,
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

fn apply_capture_fixture(hub: &ServiceHub, profile: FixtureProfile) {
    if matches!(
        profile,
        FixtureProfile::Rich | FixtureProfile::Stress | FixtureProfile::Recording
    ) {
        hub.record_capture_event(CaptureEventPayload::ScreenshotSaved {
            path: "/tmp/kylver-shot-1040.png".to_owned(),
            hdr_path: None,
            width: 2560,
            height: 1440,
            copied_to_clipboard: true,
            annotate: false,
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
