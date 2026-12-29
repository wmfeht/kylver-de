// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::KeyboardLayoutSnapshot;
use kylver_services::{AudioDevice, PipeWireSnapshot, PowerSnapshot, ShellSnapshot};

use super::state::{NIGHT_LIGHT_MAX_K, NIGHT_LIGHT_MIN_K, OsdEffect, OsdPayload, OsdState};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct DomainTracker {
    hydrated: bool,
    was_available: bool,
    fingerprint: String,
}

impl DomainTracker {
    fn update(&mut self, available: bool, fingerprint: String) -> bool {
        if !available {
            self.was_available = false;
            return false;
        }
        if !self.hydrated || !self.was_available {
            self.hydrated = true;
            self.was_available = true;
            self.fingerprint = fingerprint;
            return false;
        }
        if self.fingerprint == fingerprint {
            return false;
        }
        self.fingerprint = fingerprint;
        true
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct DomainTrackers {
    volume: DomainTracker,
    mic: DomainTracker,
    brightness: DomainTracker,
    kbd_brightness: DomainTracker,
    kbd_layout: DomainTracker,
    caps_lock: DomainTracker,
    num_lock: DomainTracker,
    power_profile: DomainTracker,
    night_light: DomainTracker,
}

#[derive(Clone, Copy)]
struct SyncTime(u64);

struct NightLightReading {
    enabled: bool,
    kelvin: u32,
}

struct BacklightReading {
    icon: &'static str,
    label: &'static str,
    available: bool,
    percent: u32,
    enabled: bool,
    is_display: bool,
}

struct LockKeySpec {
    icon: &'static str,
    on_label: &'static str,
    off_label: &'static str,
    on: bool,
    is_caps: bool,
}

struct AudioReading<'a> {
    icon: &'static str,
    label_active: &'static str,
    label_muted: &'static str,
    enabled: bool,
    is_volume: bool,
    device: Option<&'a AudioDevice>,
}

impl OsdState {
    pub(super) fn sync_snapshot_domains(
        &mut self,
        snapshot: &ShellSnapshot,
        now_ms: u64,
    ) -> Vec<OsdEffect> {
        let now = SyncTime(now_ms);
        let mut effects = Vec::new();
        effects.extend(self.sync_pipewire(&snapshot.pipewire, now));
        effects.extend(self.sync_monitor(snapshot, now));
        effects.extend(self.sync_compositor(snapshot, now));
        effects.extend(self.sync_power(&snapshot.power, now));
        effects
    }

    fn sync_pipewire(&mut self, pw: &PipeWireSnapshot, now: SyncTime) -> Vec<OsdEffect> {
        if !pw.available {
            self.trackers.volume.update(false, String::new());
            self.trackers.mic.update(false, String::new());
            return Vec::new();
        }
        let mut effects = self.sync_audio_domain(
            AudioReading {
                icon: "volume",
                label_active: "Volume",
                label_muted: "Muted",
                enabled: self.config.show_volume,
                is_volume: true,
                device: pw.default_sink(),
            },
            now,
        );
        effects.extend(self.sync_audio_domain(
            AudioReading {
                icon: "mic",
                label_active: "Microphone",
                label_muted: "Mic Muted",
                enabled: self.config.show_mic,
                is_volume: false,
                device: pw.default_source(),
            },
            now,
        ));
        effects
    }

    fn sync_audio_domain(&mut self, reading: AudioReading<'_>, now: SyncTime) -> Vec<OsdEffect> {
        let tracker = if reading.is_volume {
            &mut self.trackers.volume
        } else {
            &mut self.trackers.mic
        };
        let Some(dev) = reading.device else {
            tracker.update(false, String::new());
            return Vec::new();
        };
        let pct = u32::from(dev.volume_pct).min(150);
        let fp = format!("{pct}:{}", u8::from(dev.muted));
        if !tracker.update(true, fp) || !reading.enabled {
            return Vec::new();
        }
        let label = if dev.muted {
            reading.label_muted
        } else {
            reading.label_active
        };
        self.emit_payload(
            OsdPayload {
                icon: Some(reading.icon.to_owned()),
                label: Some(label.to_owned()),
                percent: Some(pct),
                muted: Some(dev.muted),
                ..OsdPayload::default()
            },
            reading.icon,
            now.0,
        )
    }

    fn sync_monitor(&mut self, snapshot: &ShellSnapshot, now: SyncTime) -> Vec<OsdEffect> {
        let mon = &snapshot.monitor;
        let mut effects = self.sync_backlight_domain(
            BacklightReading {
                icon: "brightness",
                label: "Brightness",
                available: mon.display_backlight.available,
                percent: mon.display_backlight.percent.clamp(1, 100),
                enabled: self.config.show_brightness,
                is_display: true,
            },
            now,
        );
        effects.extend(self.sync_backlight_domain(
            BacklightReading {
                icon: "keyboard-brightness",
                label: "Keyboard",
                available: mon.kbd_backlight.available,
                percent: mon.kbd_backlight.percent.min(100),
                enabled: self.config.show_kbd_brightness,
                is_display: false,
            },
            now,
        ));
        effects.extend(self.sync_night_light(night_light_reading(snapshot), now));
        effects
    }

    fn sync_backlight_domain(
        &mut self,
        reading: BacklightReading,
        now: SyncTime,
    ) -> Vec<OsdEffect> {
        let tracker = if reading.is_display {
            &mut self.trackers.brightness
        } else {
            &mut self.trackers.kbd_brightness
        };
        if !reading.available {
            tracker.update(false, String::new());
            return Vec::new();
        }
        let changed = tracker.update(true, reading.percent.to_string());
        if !changed || !reading.enabled {
            return Vec::new();
        }
        self.emit_payload(
            OsdPayload {
                icon: Some(reading.icon.to_owned()),
                label: Some(reading.label.to_owned()),
                percent: Some(reading.percent),
                muted: Some(false),
                ..OsdPayload::default()
            },
            reading.icon,
            now.0,
        )
    }

    fn sync_night_light(&mut self, reading: NightLightReading, now: SyncTime) -> Vec<OsdEffect> {
        let kelvin = reading.kelvin.clamp(NIGHT_LIGHT_MIN_K, NIGHT_LIGHT_MAX_K);
        let fp = if reading.enabled {
            format!("on:{kelvin}")
        } else {
            "off".to_owned()
        };
        let changed = self.trackers.night_light.update(true, fp);
        if !changed || !self.config.show_night_light {
            return Vec::new();
        }
        self.emit_payload(
            night_light_payload(reading.enabled, kelvin),
            "night-light",
            now.0,
        )
    }

    fn sync_compositor(&mut self, snapshot: &ShellSnapshot, now: SyncTime) -> Vec<OsdEffect> {
        let comp = snapshot.compositor.raw();
        let mut effects = self.sync_kbd_layout(&comp.input.keyboard, now);
        effects.extend(self.sync_lock_key(
            LockKeySpec {
                icon: "caps-lock",
                on_label: "Caps Lock On",
                off_label: "Caps Lock Off",
                on: comp.keyboard_locks.caps_lock,
                is_caps: true,
            },
            now,
        ));
        effects.extend(self.sync_lock_key(
            LockKeySpec {
                icon: "num-lock",
                on_label: "Num Lock On",
                off_label: "Num Lock Off",
                on: comp.keyboard_locks.num_lock,
                is_caps: false,
            },
            now,
        ));
        effects
    }

    fn sync_kbd_layout(&mut self, kb: &KeyboardLayoutSnapshot, now: SyncTime) -> Vec<OsdEffect> {
        let short = kb.active_short_code.trim();
        let name = kb.active_name.trim();
        if short.is_empty() && name.is_empty() {
            self.trackers.kbd_layout.update(false, String::new());
            return Vec::new();
        }
        let fp = format!("{}|{short}|{name}", kb.active_index);
        let changed = self.trackers.kbd_layout.update(true, fp);
        if !changed || !self.config.show_kbd_layout {
            return Vec::new();
        }
        self.emit_payload(
            OsdPayload {
                icon: Some("keyboard".to_owned()),
                label: Some(format_layout_label(short, name)),
                muted: Some(false),
                ..OsdPayload::default()
            },
            "keyboard",
            now.0,
        )
    }

    fn sync_lock_key(&mut self, spec: LockKeySpec, now: SyncTime) -> Vec<OsdEffect> {
        let tracker = if spec.is_caps {
            &mut self.trackers.caps_lock
        } else {
            &mut self.trackers.num_lock
        };
        let fp = if spec.on { "1" } else { "0" };
        let changed = tracker.update(true, fp.to_owned());
        if !changed || !self.config.show_lock_keys {
            return Vec::new();
        }
        let label = if spec.on {
            spec.on_label
        } else {
            spec.off_label
        };
        self.emit_payload(
            OsdPayload {
                icon: Some(spec.icon.to_owned()),
                label: Some(label.to_owned()),
                muted: Some(!spec.on),
                ..OsdPayload::default()
            },
            spec.icon,
            now.0,
        )
    }

    fn sync_power(&mut self, power: &PowerSnapshot, now: SyncTime) -> Vec<OsdEffect> {
        let pp = &power.power_profiles;
        let active = pp.active_profile.trim();
        let unavailable = !power.available || !pp.available || active.is_empty();
        if unavailable {
            self.trackers.power_profile.update(false, String::new());
            return Vec::new();
        }
        let changed = self
            .trackers
            .power_profile
            .update(true, active.to_ascii_lowercase());
        if !changed || !self.config.show_power_profile {
            return Vec::new();
        }
        let (icon, label) = resolve_power_profile_display(active);
        self.emit_payload(
            OsdPayload {
                icon: Some(icon.to_owned()),
                label: Some(label),
                muted: Some(false),
                ..OsdPayload::default()
            },
            icon,
            now.0,
        )
    }
}

fn night_light_reading(snapshot: &ShellSnapshot) -> NightLightReading {
    if let Some(nl) = snapshot.compositor.raw().night_light.as_ref() {
        let kelvin = if nl.enabled {
            nl.effective_kelvin
        } else {
            nl.target_night_kelvin
        };
        return NightLightReading {
            enabled: nl.enabled,
            kelvin,
        };
    }
    NightLightReading {
        enabled: snapshot.monitor.night_light_enabled,
        kelvin: snapshot.monitor.night_light_kelvin,
    }
}

fn night_light_payload(enabled: bool, kelvin: u32) -> OsdPayload {
    if !enabled {
        return OsdPayload {
            icon: Some("night-light".to_owned()),
            label: Some("Night Light Off".to_owned()),
            muted: Some(true),
            ..OsdPayload::default()
        };
    }
    let frac =
        f64::from(kelvin - NIGHT_LIGHT_MIN_K) / f64::from(NIGHT_LIGHT_MAX_K - NIGHT_LIGHT_MIN_K);
    OsdPayload {
        icon: Some("night-light".to_owned()),
        label: Some("Night Light".to_owned()),
        percent: Some((frac * 100.0).round().clamp(0.0, 100.0) as u32),
        progress_text: Some(format!("{kelvin}K")),
        muted: Some(false),
        ..OsdPayload::default()
    }
}

fn format_layout_label(short: &str, name: &str) -> String {
    if short.is_empty() {
        return name.to_owned();
    }
    if name.is_empty() || short.eq_ignore_ascii_case(name) {
        return short.to_owned();
    }
    format!("{short} \u{00B7} {name}")
}

fn resolve_power_profile_display(profile: &str) -> (&'static str, String) {
    match profile.to_ascii_lowercase().as_str() {
        "power-saver" => ("power-saver", "Power Saver".to_owned()),
        "balanced" => ("power-balanced", "Balanced".to_owned()),
        "performance" => ("power-performance", "Performance".to_owned()),
        _ => ("power-profile", profile.to_owned()),
    }
}
