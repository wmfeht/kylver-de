// SPDX-License-Identifier: MIT

use std::sync::Arc;
use std::time::Duration;

use kylver_kit::look::KylverLook;
use kylver_protocol::ipc::{KeyboardLayoutSnapshot, KeyboardLockState, NightLightSnapshot};
use kylver_services::{
    AudioDevice, BacklightStatus, KbdBacklightStatus, PipeWireSnapshot, PowerProfileSnapshot,
    ServiceHub, ShellSnapshot,
};
use kylver_shell_core::{
    OSD_HUD_SURFACE_ID, PanelRole, ShellComponent, ShellDispatcher, SurfaceContext,
};
use kylver_tokens::preset_by_name;
use rune::ElementInfo;
use serde_json::json;

use super::*;
use crate::osd_hud::view::render_osd_overlay;

mod edge_cases;
mod identify;

fn sample_pipewire() -> PipeWireSnapshot {
    PipeWireSnapshot {
        available: true,
        sinks: vec![AudioDevice {
            id: 1,
            name: "sink".to_owned(),
            description: "Speakers".to_owned(),
            volume: 0.5,
            volume_pct: 50,
            muted: false,
            is_default: true,
            active_port: None,
            profile: None,
            state: "running".to_owned(),
        }],
        sources: vec![AudioDevice {
            id: 2,
            name: "source".to_owned(),
            description: "Mic".to_owned(),
            volume: 0.7,
            volume_pct: 70,
            muted: false,
            is_default: true,
            active_port: None,
            profile: None,
            state: "running".to_owned(),
        }],
        default_sink_id: Some(1),
        default_source_id: Some(2),
        ..PipeWireSnapshot::default()
    }
}

fn sample_snapshot() -> ShellSnapshot {
    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.pipewire = sample_pipewire();
    snap.monitor.display_backlight = BacklightStatus {
        available: true,
        percent: 60,
        device: Some("intel_backlight".to_owned()),
    };
    snap.monitor.kbd_backlight = KbdBacklightStatus {
        available: true,
        percent: 50,
        device: Some("kbd_backlight".to_owned()),
    };
    snap.power.available = true;
    snap.power.power_profiles = PowerProfileSnapshot {
        available: true,
        active_profile: "balanced".to_owned(),
        profiles: vec![
            "power-saver".to_owned(),
            "balanced".to_owned(),
            "performance".to_owned(),
        ],
    };
    let mut raw = snap.compositor.raw().clone();
    raw.input.keyboard = KeyboardLayoutSnapshot {
        active_index: 0,
        active_short_code: "US".to_owned(),
        active_name: "English (US)".to_owned(),
        ..KeyboardLayoutSnapshot::default()
    };
    raw.keyboard_locks = KeyboardLockState {
        caps_lock: false,
        num_lock: false,
    };
    raw.night_light = Some(NightLightSnapshot {
        enabled: false,
        effective_kelvin: 6500,
        target_night_kelvin: 3800,
        ..NightLightSnapshot::default()
    });
    snap.compositor = kylver_services::KylverCompositorSnapshot::from_protocol(raw);
    snap
}

fn sync(state: &mut OsdState, snap: &ShellSnapshot, now_ms: u64, reduce_motion: bool) {
    let _ = state.reduce(OsdAction::SyncSnapshot {
        snapshot: snap,
        now_ms,
        reduce_motion,
    });
}

fn render_elements(state: &OsdState, size: (f32, f32), look: &KylverLook) -> Vec<ElementInfo> {
    let mut runtime = rune::Runtime::new(
        (state.clone(), size, look.clone()),
        |(s, sz, l), _| render_osd_overlay(s, *sz, l),
        size,
        rune::Env::new(true, 1.0),
    );
    let _ = runtime.frame(0.0);
    runtime.elements()
}

fn part(elements: &[ElementInfo], name: &str) -> [f32; 4] {
    let key = format!("osd-{name}");
    elements
        .iter()
        .find(|el| el.key.as_deref() == Some(&key))
        .unwrap_or_else(|| panic!("missing {key}"))
        .rect
}

fn text_rect(elements: &[ElementInfo], needle: &str) -> [f32; 4] {
    elements
        .iter()
        .find(|el| el.text.as_deref() == Some(needle))
        .unwrap_or_else(|| panic!("missing text `{needle}`"))
        .rect
}

fn assert_contained(elements: &[ElementInfo], viewport: f32, readout: &str) {
    let [x, y, w, h] = part(elements, "pill");
    assert!(x >= 16.0 - 0.1 && x + w <= viewport - 16.0 + 0.1);
    let children = elements
        .iter()
        .skip_while(|el| el.key.as_deref() != Some("osd-pill"))
        .skip(1);
    for el in children {
        let [left, top, width, height] = el.rect;
        assert!(
            left >= x - 0.1
                && top >= y - 0.1
                && left + width <= x + w + 0.1
                && top + height <= y + h + 0.1,
            "outside pill: {:?} {:?} {:?}",
            el.key,
            el.text,
            el.rect
        );
    }
    assert!(part(elements, "progress")[2] >= 28.0);
    let [left, _, width, _] = text_rect(elements, readout);
    assert!((x + w - left - width - 18.0).abs() < 0.2);
}

#[test]
fn initial_hydration_stays_hidden_and_all_eight_indicators_fire() {
    let mut state = OsdState::new();
    let mut snap = sample_snapshot();
    sync(&mut state, &snap, 0, true);
    assert!(!state.is_visible());

    // 1. Volume
    snap.pipewire.sinks[0].volume_pct = 65;
    sync(&mut state, &snap, 100, true);
    assert!(state.is_visible());
    assert_eq!(state.icon, OsdIcon::Volume);
    assert_eq!(state.label, "Volume");
    assert_eq!(state.percent, 65);
    assert_eq!(state.next_deadline_ms(), Some(1600));

    // 2. Mic
    snap.pipewire.sources[0].muted = true;
    sync(&mut state, &snap, 200, true);
    assert_eq!(state.icon, OsdIcon::Mic);
    assert_eq!(state.label, "Mic Muted");
    assert!(state.muted);

    // 3. Display brightness
    snap.monitor.display_backlight.percent = 80;
    sync(&mut state, &snap, 300, true);
    assert_eq!(state.icon, OsdIcon::Brightness);
    assert_eq!(state.label, "Brightness");
    assert_eq!(state.percent, 80);

    // 4. Keyboard brightness
    snap.monitor.kbd_backlight.percent = 100;
    sync(&mut state, &snap, 400, true);
    assert_eq!(state.icon, OsdIcon::KeyboardBrightness);
    assert_eq!(state.label, "Keyboard");
    assert_eq!(state.percent, 100);

    // 5. Keyboard layout
    let mut raw = snap.compositor.raw().clone();
    raw.input.keyboard.active_index = 1;
    raw.input.keyboard.active_short_code = "DE".to_owned();
    raw.input.keyboard.active_name = "German".to_owned();
    snap.compositor = kylver_services::KylverCompositorSnapshot::from_protocol(raw.clone());
    sync(&mut state, &snap, 500, true);
    assert_eq!(state.icon, OsdIcon::KeyboardLayout);
    assert_eq!(state.label, "DE \u{00B7} German");
    assert!(!state.has_progress);

    // 6. Lock keys (Caps Lock & Num Lock)
    raw.keyboard_locks.caps_lock = true;
    snap.compositor = kylver_services::KylverCompositorSnapshot::from_protocol(raw.clone());
    sync(&mut state, &snap, 600, true);
    assert_eq!(state.icon, OsdIcon::CapsLock);
    assert_eq!(state.label, "Caps Lock On");

    raw.keyboard_locks.num_lock = true;
    snap.compositor = kylver_services::KylverCompositorSnapshot::from_protocol(raw.clone());
    sync(&mut state, &snap, 650, true);
    assert_eq!(state.icon, OsdIcon::NumLock);
    assert_eq!(state.label, "Num Lock On");

    // 7. Power profile
    snap.power.power_profiles.active_profile = "performance".to_owned();
    sync(&mut state, &snap, 700, true);
    assert_eq!(state.icon, OsdIcon::PowerPerformance);
    assert_eq!(state.label, "Performance");

    // 8. Night light
    if let Some(nl) = raw.night_light.as_mut() {
        nl.enabled = true;
        nl.effective_kelvin = 3500;
    }
    snap.compositor = kylver_services::KylverCompositorSnapshot::from_protocol(raw);
    sync(&mut state, &snap, 800, true);
    assert_eq!(state.icon, OsdIcon::NightLight);
    assert_eq!(state.label, "Night Light");
    assert_eq!(state.progress_text, "3500K");
}

#[test]
fn per_indicator_visibility_toggles_suppress_each_domain() {
    let mut state = OsdState::new();
    let mut snap = sample_snapshot();
    snap.config.osd.show_volume = false;
    snap.config.osd.show_mic = false;
    snap.config.osd.show_brightness = false;
    snap.config.osd.show_kbd_brightness = false;
    snap.config.osd.show_kbd_layout = false;
    snap.config.osd.show_lock_keys = false;
    snap.config.osd.show_power_profile = false;
    snap.config.osd.show_night_light = false;
    sync(&mut state, &snap, 0, true);

    snap.pipewire.sinks[0].volume_pct = 90;
    snap.pipewire.sources[0].muted = true;
    snap.monitor.display_backlight.percent = 10;
    snap.monitor.kbd_backlight.percent = 0;
    snap.power.power_profiles.active_profile = "power-saver".to_owned();
    let mut raw = snap.compositor.raw().clone();
    raw.input.keyboard.active_index = 1;
    raw.input.keyboard.active_short_code = "FR".to_owned();
    raw.keyboard_locks.caps_lock = true;
    raw.keyboard_locks.num_lock = true;
    if let Some(nl) = raw.night_light.as_mut() {
        nl.enabled = true;
        nl.effective_kelvin = 2700;
    }
    snap.compositor = kylver_services::KylverCompositorSnapshot::from_protocol(raw);

    sync(&mut state, &snap, 500, true);
    assert!(!state.is_visible());
}

#[test]
fn timeout_and_exit_transition_respect_reduce_motion() {
    let mut animated = OsdState::new();
    let _ = animated.reduce(OsdAction::Show {
        payload: OsdPayload::from_json(&json!({
            "icon": "volume",
            "label": "Volume",
            "percent": 40,
            "timeout_ms": 1000
        })),
        default_icon: None,
        now_ms: 100,
    });
    assert!(animated.is_visible());
    assert!(!animated.is_exiting());
    assert_eq!(animated.next_deadline_ms(), Some(1100));

    let _ = animated.reduce(OsdAction::Tick { now_ms: 1099 });
    assert!(!animated.is_exiting());

    let _ = animated.reduce(OsdAction::Tick { now_ms: 1100 });
    assert!(animated.is_visible());
    assert!(animated.is_exiting());
    assert_eq!(animated.next_deadline_ms(), Some(1100 + EXIT_ANIMATION_MS));

    let _ = animated.reduce(OsdAction::Tick {
        now_ms: 1100 + EXIT_ANIMATION_MS,
    });
    assert!(!animated.is_visible());
    assert!(!animated.is_exiting());
    assert_eq!(animated.next_deadline_ms(), None);

    // Reduced motion skips the exit window entirely.
    let mut instant = OsdState::new();
    let _ = instant.reduce(OsdAction::SetReduceMotion(true));
    let _ = instant.reduce(OsdAction::Show {
        payload: OsdPayload::from_json(&json!({ "label": "Volume", "percent": 50 })),
        default_icon: Some("volume"),
        now_ms: 0,
    });
    let _ = instant.reduce(OsdAction::Tick { now_ms: 1500 });
    assert!(!instant.is_visible());
    assert!(!instant.is_exiting());
}

#[test]
fn osd_respects_bottom_margin_and_compact_large_type_layout() {
    let mut state = OsdState::new();
    state.config.bottom_margin = 92;
    let _ = state.reduce(OsdAction::SetReduceMotion(true));
    let _ = state.reduce(OsdAction::Show {
        payload: OsdPayload::from_json(&json!({
            "icon": "night-light",
            "label": "Night Light",
            "percent": 6,
            "progress_text": "2000K"
        })),
        default_icon: None,
        now_ms: 0,
    });

    let normal_look = KylverLook::default();
    let normal = render_elements(&state, (1440.0, 900.0), &normal_look);
    let pill = part(&normal, "pill");
    assert!((900.0 - (pill[1] + pill[3]) - 92.0).abs() < 0.5);

    let large_look = KylverLook {
        base_font_size: 12.0 * 2.5,
        ..KylverLook::default()
    };
    let wide = render_elements(&state, (1440.0, 640.0), &large_look);
    let narrow = render_elements(&state, (240.0, 640.0), &large_look);
    let natural_w = text_rect(&wide, "2000K")[2];
    assert!(text_rect(&narrow, "2000K")[2] >= natural_w - 0.2);
    assert_contained(&narrow, 240.0, "2000K");
    let label = part(&narrow, "label");
    assert!(label[1] + label[3] <= part(&narrow, "progress")[1] + 0.1);
}

#[test]
fn osd_muted_fits_narrow_and_scaled_without_overlap() {
    let mut state = OsdState::new();
    let _ = state.reduce(OsdAction::SetReduceMotion(true));
    let _ = state.reduce(OsdAction::Show {
        payload: OsdPayload::from_json(&json!({
            "icon": "volume",
            "label": "Volume",
            "percent": 100,
            "muted": true,
        })),
        default_icon: None,
        now_ms: 0,
    });

    let wide_look = KylverLook::default();
    let wide = render_elements(&state, (1440.0, 900.0), &wide_look);
    let wide_label = text_rect(&wide, "Muted");
    let wide_saved = text_rect(&wide, "Saved: 100%");
    assert!(wide_label[0] + wide_label[2] < wide_saved[0]);
    assert_contained(&wide, 1440.0, "Saved: 100%");

    let narrow_look = KylverLook {
        base_font_size: 12.0 * 1.25,
        ..KylverLook::default()
    };
    let narrow = render_elements(&state, (240.0, 640.0), &narrow_look);
    let [px, py, pw, ph] = part(&narrow, "pill");
    assert!(px >= 16.0 - 0.1 && px + pw <= 224.0 + 0.1);
    let label = part(&narrow, "label");
    let saved = part(&narrow, "percent");
    assert!(label[0] + label[2] <= saved[0] + 0.2);
    let progress = part(&narrow, "progress");
    assert!(progress[0] >= px - 0.1 && progress[0] + progress[2] <= px + pw + 0.1);
    assert!(progress[1] >= py - 0.1 && progress[1] + progress[3] <= py + ph + 0.1);
    assert!(label[1] + label[3] <= progress[1] + 0.1);
}

#[test]
fn osd_surface_handles_ipc_click_through_and_virtual_clock() {
    let mut surface = OsdHudSurface::new_virtual();
    assert_eq!(surface.spec().panel_id, OSD_HUD_SURFACE_ID);
    assert_eq!(surface.spec().role, PanelRole::Hud);
    assert_eq!(surface.preferred_visibility(), Some(false));

    let disp = ShellDispatcher::noop();
    assert_eq!(
        surface.on_command("ping", &[], &disp).expect("ping ok")["pong"],
        true
    );
    let shown = surface
        .on_command(
            "show",
            &[json!({ "icon": "volume", "percent": 75, "timeout_ms": 500 }).to_string()],
            &disp,
        )
        .expect("show ok");
    assert_eq!(shown["visible"], true);
    assert_eq!(surface.preferred_visibility(), Some(true));

    let state_json = surface.on_command("state", &[], &disp).expect("state ok");
    assert_eq!(state_json["percent"], 75);
    assert_eq!(state_json["label"], "");

    let ctx = SurfaceContext::new(
        OSD_HUD_SURFACE_ID,
        Arc::new(sample_snapshot()),
        None,
        (1440.0, 900.0),
        1.0,
        true,
    );
    assert_eq!(surface.input_region(&ctx, &[]), Some(Vec::new()));

    // Advance past timeout + exit window.
    assert!(surface.advance_virtual_ms(500));
    assert!(surface.state().is_exiting());
    assert!(surface.advance_virtual_ms(500 + EXIT_ANIMATION_MS));
    assert!(!surface.is_visible());
    assert_eq!(surface.preferred_visibility(), Some(false));

    // Verify component compiles & renders across dark and light presets with zero radius.
    for preset in ["kylver", "kylver-light"] {
        let mut tokens = preset_by_name(preset).expect("preset");
        tokens.roundness = 0.0;
        let mut active_state = OsdState::new();
        let _ = active_state.reduce(OsdAction::SetReduceMotion(true));
        let _ = active_state.reduce(OsdAction::Show {
            payload: OsdPayload::from_json(&json!({ "label": "Volume", "percent": 120 })),
            default_icon: Some("volume"),
            now_ms: 0,
        });
        let look = KylverLook::from_tokens(&tokens);
        let elements = render_elements(&active_state, (1440.0, 900.0), &look);
        assert!(part(&elements, "pill")[2] > 100.0, "{preset}: pill width");
    }
    assert!(Duration::from_millis(EXIT_ANIMATION_MS) > Duration::ZERO);
}

#[test]
fn osd_show_clamps_direct_payload_percent_to_150() {
    let mut state = OsdState::new();
    for (input, expected_pct, expected_has_progress) in [
        (Some(250), 150, true),
        (Some(150), 150, true),
        (Some(0), 0, true),
        (None, 0, false),
    ] {
        let _ = state.reduce(OsdAction::Show {
            payload: OsdPayload {
                percent: input,
                ..OsdPayload::default()
            },
            default_icon: Some("volume"),
            now_ms: 10,
        });
        assert_eq!(state.percent, expected_pct, "input={input:?}");
        assert_eq!(state.has_progress, expected_has_progress, "input={input:?}");
    }
}
