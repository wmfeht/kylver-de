// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kylver_core::night_light::{MAX_NIGHT_LIGHT_TEMP_K as MAX_K, MIN_NIGHT_LIGHT_TEMP_K as MIN_K};
use kylver_luau::{
    ExtensionCapability, ExtensionKind, ExtensionManager, ExtensionStatus, HostBridge, HostResult,
    IconSource, OverlayCtx, ServiceDomain, UiCommand, ViewNode,
};
use serde_json::{Value, json};

#[path = "ext_kylver_osd_tests/muted.rs"]
mod muted;
use muted::assert_muted_card;

enum Startup {
    Offline,
    Seeded,
}

impl Startup {
    fn snapshot(&self, domain: ServiceDomain, method: &str) -> HostResult<Value> {
        if matches!(self, Self::Offline) {
            return match (domain, method) {
                (ServiceDomain::PipeWire, "audio_status" | "snapshot" | "state") => Ok(json!({
                    "available": false,
                    "sinks": [],
                    "sources": [],
                })),
                (ServiceDomain::Compositor, "brightness_get" | "kbd_brightness_get") => {
                    Ok(json!({ "available": false, "percent": 0 }))
                }
                (ServiceDomain::Compositor, "night_light_get") => Ok(json!({
                    "enabled": false,
                    "active": false,
                    "mode": "off",
                    "effective_kelvin": 6500,
                    "target_night_kelvin": 4000,
                })),
                (ServiceDomain::Compositor, "snapshot") => Ok(json!({
                    "connected": false,
                })),
                (ServiceDomain::Power, "state") => Ok(json!({
                    "available": false,
                    "power_profiles": {
                        "available": false,
                        "active_profile": "",
                        "profiles": [],
                    }
                })),
                _ => Ok(Value::Null),
            };
        }

        match (domain, method) {
            (ServiceDomain::PipeWire, "audio_status" | "snapshot" | "state") => {
                Ok(sample_pipewire(65, false, 75, false))
            }
            (ServiceDomain::Compositor, "brightness_get") => {
                Ok(json!({ "available": true, "percent": 70, "device": "intel_backlight" }))
            }
            (ServiceDomain::Compositor, "kbd_brightness_get") => {
                Ok(json!({ "available": true, "percent": 50, "device": "tpacpi::kbd_backlight" }))
            }
            (ServiceDomain::Compositor, "night_light_get") => Ok(json!({
                "enabled": false,
                "active": false,
                "mode": "off",
                "effective_kelvin": 6500,
                "target_night_kelvin": 4000,
            })),
            (ServiceDomain::Compositor, "snapshot") => {
                Ok(sample_compositor((0, "US", "English (US)"), false, false))
            }
            (ServiceDomain::Power, "state") => Ok(sample_power("balanced")),
            _ => Ok(json!({ "ok": true })),
        }
    }
}

fn sample_pipewire(sink_pct: u32, sink_muted: bool, src_pct: u32, src_muted: bool) -> Value {
    json!({
        "available": true,
        "default_sink_id": 42,
        "default_source_id": 88,
        "sinks": [
            {
                "id": 42,
                "name": "alsa_output.pci.analog-stereo",
                "description": "Built-in Speakers",
                "volume": f64::from(sink_pct) / 100.0,
                "volume_pct": sink_pct,
                "muted": sink_muted,
                "is_default": true,
                "state": "running"
            }
        ],
        "sources": [
            {
                "id": 88,
                "name": "alsa_input.pci.analog-stereo",
                "description": "Internal Microphone",
                "volume": f64::from(src_pct) / 100.0,
                "volume_pct": src_pct,
                "muted": src_muted,
                "is_default": true,
                "state": "idle"
            }
        ]
    })
}

fn sample_monitor(display: Option<u32>, keyboard: Option<u32>, night_light: Option<u32>) -> Value {
    json!({
        "display_backlight": {
            "available": display.is_some(),
            "percent": display.unwrap_or(0),
            "device": "intel_backlight"
        },
        "kbd_backlight": {
            "available": keyboard.is_some(),
            "percent": keyboard.unwrap_or(0),
            "device": "tpacpi::kbd_backlight"
        },
        "night_light_enabled": night_light.is_some(),
        "night_light_kelvin": night_light.unwrap_or(4000)
    })
}

fn sample_compositor(
    (layout_idx, layout_short, layout_name): (u32, &str, &str),
    caps_lock: bool,
    num_lock: bool,
) -> Value {
    json!({
        "connected": true,
        "shell_connected": true,
        "input": {
            "keyboard": {
                "active_index": layout_idx,
                "active_name": layout_name,
                "active_short_code": layout_short,
                "layouts": [
                    { "index": 0, "code": "us", "variant": "", "name": "English (US)", "short_code": "US" },
                    { "index": 1, "code": "de", "variant": "", "name": "German", "short_code": "DE" },
                    { "index": 2, "code": "fr", "variant": "", "name": "French", "short_code": "FR" }
                ]
            }
        },
        "keyboard_locks": {
            "caps_lock": caps_lock,
            "num_lock": num_lock
        }
    })
}

fn sample_power(active_profile: &str) -> Value {
    json!({
        "available": true,
        "on_battery": true,
        "power_profiles": {
            "available": true,
            "active_profile": active_profile,
            "profiles": ["power-saver", "balanced", "performance"]
        }
    })
}

fn bundled_extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")
}

struct OsdMockBridge {
    startup: Startup,
    ui_commands: Mutex<Vec<UiCommand>>,
}

impl HostBridge for OsdMockBridge {
    fn ui_command(&self, _ext_id: &str, command: UiCommand) -> HostResult<Value> {
        self.ui_commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(command);
        Ok(json!({ "ok": true }))
    }

    fn service_call(
        &self,
        _ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        _params: Value,
    ) -> HostResult<Value> {
        self.startup.snapshot(domain, method)
    }
}

fn load_manager(startup: Startup) -> ExtensionManager {
    let bridge = Arc::new(OsdMockBridge {
        startup,
        ui_commands: Mutex::new(Vec::new()),
    });
    let mut mgr = ExtensionManager::with_dirs(
        bridge as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    let errs = mgr.discover_and_load();
    assert!(
        errs.is_empty(),
        "bundled extensions must load cleanly: {errs:?}"
    );
    mgr
}

fn default_overlay_ctx() -> OverlayCtx {
    OverlayCtx {
        monitor_name: "DP-1".to_owned(),
        width: 1920,
        height: 1080,
        scale: 1.0,
        font_scale: 1.0,
        reduce_motion: false,
    }
}

fn find_node_by_key<'a>(node: &'a ViewNode, target_key: &str) -> Option<&'a ViewNode> {
    let key = match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Button { props, .. }
        | ViewNode::Toggle { props, .. }
        | ViewNode::Progress { props, .. }
        | ViewNode::Icon { props, .. } => props.events.key.as_deref(),
        _ => None,
    };
    if key == Some(target_key) {
        return Some(node);
    }
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                if let Some(found) = find_node_by_key(child, target_key) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

#[track_caller]
fn assert_pill_parts(
    tree: &ViewNode,
    (expected_glyph, expected_label): (&str, &str),
    expected_border: &str,
    meter: Option<(&str, &str)>,
) {
    let Some(pill) = find_node_by_key(tree, "osd-pill") else {
        panic!("expected osd-pill node in tree: {tree:?}");
    };
    let ViewNode::Row { props, .. } = pill else {
        panic!("expected Row for osd-pill, got {pill:?}");
    };
    assert_eq!(
        props.style.border_color.as_deref(),
        Some(expected_border),
        "unexpected pill border_color for label `{expected_label}`"
    );

    let Some(ViewNode::Text { text: glyph, .. }) = find_node_by_key(tree, "osd-icon") else {
        panic!("expected Text node for osd-icon in tree: {tree:?}");
    };
    assert_eq!(
        glyph, expected_glyph,
        "unexpected glyph for label `{expected_label}`"
    );

    let Some(ViewNode::Text { text: label, .. }) = find_node_by_key(tree, "osd-label") else {
        panic!("expected Text node for osd-label in tree: {tree:?}");
    };
    assert_eq!(label, expected_label);

    assert_meter(tree, expected_label, meter);
}

#[track_caller]
fn assert_meter(tree: &ViewNode, expected_label: &str, meter: Option<(&str, &str)>) {
    match meter {
        Some((readout, want_bar_color)) => {
            let Some(ViewNode::Progress { color, striped, .. }) =
                find_node_by_key(tree, "osd-progress")
            else {
                panic!("expected Progress bar for `{expected_label}`");
            };
            assert!(
                !*striped,
                "audible progress bar must stay solid for `{expected_label}`"
            );
            assert_eq!(
                color.as_deref(),
                Some(want_bar_color),
                "unexpected progress bar color for `{expected_label}`"
            );
            let Some(ViewNode::Text { text: pct_text, .. }) = find_node_by_key(tree, "osd-percent")
            else {
                panic!("expected osd-percent readout for `{expected_label}`");
            };
            assert_eq!(pct_text, readout);
        }
        None => {
            assert!(
                find_node_by_key(tree, "osd-progress").is_none(),
                "expected NO progress bar for `{expected_label}`"
            );
            assert!(
                find_node_by_key(tree, "osd-percent").is_none(),
                "expected NO percent readout for `{expected_label}`"
            );
        }
    }
}

#[track_caller]
fn assert_updates(mgr: &mut ExtensionManager, topic: &str, snapshot: Value) {
    let updated = mgr.deliver_event(topic, snapshot);
    assert!(
        updated.iter().any(|id| id == "kylver.osd"),
        "expected {topic} to update the OSD"
    );
}

#[track_caller]
fn assert_ignored(mgr: &mut ExtensionManager, topic: &str, snapshot: Value) {
    let updated = mgr.deliver_event(topic, snapshot);
    assert!(
        !updated.iter().any(|id| id == "kylver.osd"),
        "unexpected OSD update for {topic}"
    );
}

fn assert_auto_dismisses(mgr: &mut ExtensionManager, ctx: &OverlayCtx) {
    let fired = mgr.tick_timers(Instant::now() + Duration::from_millis(2_000));
    assert!(
        fired.iter().any(|id| id == "kylver.osd"),
        "expected kylver.osd dismiss timer to fire"
    );
    assert!(
        mgr.render_hud("kylver.osd", ctx).is_none(),
        "OSD pill must auto-dismiss to None after timeout_ms"
    );
}

fn assert_osd_healthy(mgr: &ExtensionManager) {
    assert_eq!(
        mgr.extension_status("kylver.osd"),
        Some(&ExtensionStatus::Active),
        "kylver.osd must remain Active"
    );
    let Some(diag) = mgr.diagnostics("kylver.osd") else {
        panic!("missing diagnostics for kylver.osd");
    };
    assert_eq!(
        diag.errors, 0,
        "kylver.osd recorded runtime errors: {diag:?}"
    );
}

#[test]
fn osd_manifest_declares_all_capabilities_defaults_and_settings_schema() {
    let mgr = load_manager(Startup::Seeded);

    let Some(manifest) = mgr.extension_manifest("kylver.osd") else {
        panic!("kylver.osd manifest must exist");
    };
    assert!(manifest.has_kind(ExtensionKind::Hud));

    for cap in [
        ExtensionCapability::Ui,
        ExtensionCapability::Ipc,
        ExtensionCapability::Timer,
        ExtensionCapability::PipeWire,
        ExtensionCapability::Power,
        ExtensionCapability::Compositor,
    ] {
        assert!(
            manifest.has_capability(cap),
            "kylver.osd manifest missing capability `{cap}`"
        );
    }

    for key in [
        "show_volume",
        "show_mic",
        "show_brightness",
        "show_kbd_brightness",
        "show_kbd_layout",
        "show_lock_keys",
        "show_power_profile",
        "show_night_light",
    ] {
        assert_eq!(
            manifest.defaults.get(key),
            Some(&Value::Bool(true)),
            "manifest default `{key}` must be true"
        );
        assert!(
            manifest.settings_schema.iter().any(|s| s.key == key),
            "manifest settings_schema missing entry for `{key}`"
        );
    }
    assert_osd_healthy(&mgr);
}

fn check_silent_hydration_and_replay(mgr: &mut ExtensionManager, ctx: &OverlayCtx) {
    // 1. Initial hydration across every single domain must emit ZERO OSD pills.
    let initial = [
        ("pipewire.changed", sample_pipewire(65, false, 75, false)),
        ("monitor.changed", sample_monitor(Some(70), Some(50), None)),
        (
            "compositor.changed",
            sample_compositor((0, "US", "English (US)"), false, false),
        ),
        ("power.changed", sample_power("balanced")),
    ];
    for (topic, snapshot) in &initial {
        assert_ignored(mgr, topic, snapshot.clone());
        assert!(mgr.render_hud("kylver.osd", ctx).is_none());
    }

    // 2. Identical duplicate snapshots must also emit ZERO OSD pills.
    for (topic, snapshot) in initial {
        assert_ignored(mgr, topic, snapshot);
    }
    assert!(mgr.render_hud("kylver.osd", ctx).is_none());
}

#[test]
fn osd_initial_hydration_reconnect_and_duplicate_snapshots_suppress_spurious_pills() {
    let mut mgr = load_manager(Startup::Offline);
    let ctx = default_overlay_ctx();

    assert!(
        mgr.render_hud("kylver.osd", &ctx).is_none(),
        "OSD must start hidden"
    );
    check_silent_hydration_and_replay(&mut mgr, &ctx);

    // 3. Service disconnect (available: false / connected: false) followed by reconnect with
    //    changed baselines must suppress spurious reconnect OSD flashes across every domain.
    assert_ignored(
        &mut mgr,
        "pipewire.changed",
        json!({ "available": false, "sinks": [], "sources": [] }),
    );
    assert_ignored(
        &mut mgr,
        "pipewire.changed",
        sample_pipewire(82, true, 40, true),
    );
    assert!(mgr.render_hud("kylver.osd", &ctx).is_none());

    assert_ignored(
        &mut mgr,
        "monitor.changed",
        sample_monitor(None, None, None),
    );
    assert_ignored(
        &mut mgr,
        "monitor.changed",
        sample_monitor(Some(90), Some(25), None),
    );
    assert!(mgr.render_hud("kylver.osd", &ctx).is_none());

    assert_ignored(
        &mut mgr,
        "compositor.changed",
        json!({ "connected": false }),
    );
    assert_ignored(
        &mut mgr,
        "compositor.changed",
        sample_compositor((1, "DE", "German"), true, true),
    );
    assert!(mgr.render_hud("kylver.osd", &ctx).is_none());

    assert_ignored(
        &mut mgr,
        "power.changed",
        json!({ "available": true, "power_profiles": { "available": false, "active_profile": "", "profiles": [] } }),
    );
    assert_ignored(&mut mgr, "power.changed", sample_power("performance"));
    assert!(mgr.render_hud("kylver.osd", &ctx).is_none());

    // 4. Subsequent real change after reconnect MUST now show an OSD pill cleanly.
    assert_updates(&mut mgr, "power.changed", sample_power("power-saver"));
    let Some(tree) = mgr.render_hud("kylver.osd", &ctx) else {
        panic!("expected Power Saver pill after post-reconnect real change");
    };
    assert_pill_parts(&tree, ("󰌪", "Power Saver"), "accent", None);

    assert_osd_healthy(&mgr);
}

#[test]
fn osd_reactive_domains_render_pills_and_auto_dismiss_after_timeout() {
    let mut mgr = load_manager(Startup::Seeded);
    let ctx = default_overlay_ctx();

    assert!(
        mgr.render_hud("kylver.osd", &ctx).is_none(),
        "seeded startup must keep OSD hidden"
    );

    check_speaker(&mut mgr, &ctx);
    check_microphone(&mut mgr, &ctx);
    check_brightness(&mut mgr, &ctx);
    check_layout_switches(&mut mgr, &ctx);
    check_lock_keys(&mut mgr, &ctx);
    check_power_profiles(&mut mgr, &ctx);
    check_night_light(&mut mgr, &ctx);
    assert_osd_healthy(&mgr);
}

fn check_speaker(mgr: &mut ExtensionManager, ctx: &OverlayCtx) {
    // 1. Default Sink (Speaker): normal, over-amp > 100% warning tint, and muted.
    assert_updates(
        mgr,
        "pipewire.changed",
        sample_pipewire(45, false, 75, false),
    );
    let Some(tree) = mgr.render_hud("kylver.osd", ctx) else {
        panic!("expected speaker volume pill");
    };
    assert_pill_parts(&tree, ("󰖀", "Volume"), "accent", Some(("45%", "accent")));
    assert_auto_dismisses(mgr, ctx);

    assert_updates(
        mgr,
        "pipewire.changed",
        sample_pipewire(125, false, 75, false),
    );
    let Some(tree) = mgr.render_hud("kylver.osd", ctx) else {
        panic!("expected over-amp volume pill");
    };
    assert_pill_parts(&tree, ("󰕾", "Volume"), "warning", Some(("125%", "warning")));
    let Some(ViewNode::Progress { fraction, .. }) = find_node_by_key(&tree, "osd-progress") else {
        panic!("expected progress node for over-amp volume");
    };
    assert!(
        (fraction - 1.0).abs() < 1e-4,
        "over-amp bar fraction must clamp to 1.0"
    );
    assert_auto_dismisses(mgr, ctx);

    assert_updates(
        mgr,
        "pipewire.changed",
        sample_pipewire(125, true, 75, false),
    );
    let Some(tree) = mgr.render_hud("kylver.osd", ctx) else {
        panic!("expected muted volume pill");
    };
    assert_muted_card(&tree, ("volume-x", "Muted"), "Saved: 125%", 1.0);
    assert_auto_dismisses(mgr, ctx);
}

fn check_microphone(mgr: &mut ExtensionManager, ctx: &OverlayCtx) {
    // 2. Default Source (Microphone): mute and unmute + volume change.
    assert_updates(
        mgr,
        "pipewire.changed",
        sample_pipewire(125, true, 75, true),
    );
    let Some(tree) = mgr.render_hud("kylver.osd", ctx) else {
        panic!("expected mic muted pill");
    };
    assert_muted_card(&tree, ("mic-off", "Mic Muted"), "Saved: 75%", 0.75);
    assert_auto_dismisses(mgr, ctx);

    assert_updates(
        mgr,
        "pipewire.changed",
        sample_pipewire(125, true, 85, false),
    );
    let Some(tree) = mgr.render_hud("kylver.osd", ctx) else {
        panic!("expected mic unmuted pill");
    };
    assert_pill_parts(
        &tree,
        ("󰍬", "Microphone"),
        "accent",
        Some(("85%", "accent")),
    );
    assert_auto_dismisses(mgr, ctx);
}

fn check_brightness(mgr: &mut ExtensionManager, ctx: &OverlayCtx) {
    // 3. Display Brightness: dynamic sun glyphs (<= 33%, <= 66%, > 66%).
    for (pct, expected_glyph) in [(25_u32, "󰃞"), (55_u32, "󰃟"), (90_u32, "󰃠")] {
        assert_updates(
            mgr,
            "monitor.changed",
            sample_monitor(Some(pct), Some(50), None),
        );
        let Some(tree) = mgr.render_hud("kylver.osd", ctx) else {
            panic!("expected display brightness pill for {pct}%");
        };
        let readout = format!("{pct}%");
        assert_pill_parts(
            &tree,
            (expected_glyph, "Brightness"),
            "accent",
            Some((&readout, "accent")),
        );
        assert_auto_dismisses(mgr, ctx);
    }

    // 4. Keyboard Brightness.
    assert_updates(
        mgr,
        "monitor.changed",
        sample_monitor(Some(90), Some(75), None),
    );
    let Some(tree) = mgr.render_hud("kylver.osd", ctx) else {
        panic!("expected keyboard brightness pill");
    };
    assert_pill_parts(&tree, ("󰌌", "Keyboard"), "accent", Some(("75%", "accent")));
    assert_auto_dismisses(mgr, ctx);
}

fn check_layout_switches(mgr: &mut ExtensionManager, ctx: &OverlayCtx) {
    // 5. XKB Keyboard Layout via compositor.changed + deduplication against
    //    compositor.keyboard_layout_changed, plus direct switch via keyboard_layout_changed.
    assert_updates(
        mgr,
        "compositor.changed",
        sample_compositor((1, "DE", "German"), false, false),
    );
    let Some(tree) = mgr.render_hud("kylver.osd", ctx) else {
        panic!("expected XKB layout DE pill");
    };
    assert_pill_parts(&tree, ("󰌌", "DE · German"), "accent", None);

    // Immediately delivering matching compositor.keyboard_layout_changed must NOT double-flash.
    assert_ignored(
        mgr,
        "compositor.keyboard_layout_changed",
        json!({
            "active_index": 1,
            "active_name": "German",
            "active_short_code": "DE"
        }),
    );
    assert_auto_dismisses(mgr, ctx);

    // Direct switch on compositor.keyboard_layout_changed to French.
    assert_updates(
        mgr,
        "compositor.keyboard_layout_changed",
        json!({
            "active_index": 2,
            "active_name": "French",
            "active_short_code": "FR"
        }),
    );
    let Some(tree) = mgr.render_hud("kylver.osd", ctx) else {
        panic!("expected XKB layout FR pill");
    };
    assert_pill_parts(&tree, ("󰌌", "FR · French"), "accent", None);
    assert_auto_dismisses(mgr, ctx);

    // Plan fallback payload.xkb_layout shape on compositor.changed also works cleanly.
    assert_updates(
        mgr,
        "compositor.changed",
        json!({
            "connected": true,
            "xkb_layout": {
                "index": 3,
                "short": "JP",
                "name": "Japanese"
            }
        }),
    );
    let Some(tree) = mgr.render_hud("kylver.osd", ctx) else {
        panic!("expected XKB layout JP fallback pill");
    };
    assert_pill_parts(&tree, ("󰌌", "JP · Japanese"), "accent", None);
    assert_auto_dismisses(mgr, ctx);
}

fn check_lock_keys(mgr: &mut ExtensionManager, ctx: &OverlayCtx) {
    // 6. Caps Lock & Num Lock tracked independently.
    assert_updates(
        mgr,
        "compositor.changed",
        sample_compositor((3, "JP", "Japanese"), true, false),
    );
    let Some(tree) = mgr.render_hud("kylver.osd", ctx) else {
        panic!("expected Caps Lock On pill");
    };
    assert_pill_parts(&tree, ("󰪛", "Caps Lock On"), "accent", None);
    assert_auto_dismisses(mgr, ctx);

    assert_updates(
        mgr,
        "compositor.changed",
        sample_compositor((3, "JP", "Japanese"), false, false),
    );
    let Some(tree) = mgr.render_hud("kylver.osd", ctx) else {
        panic!("expected Caps Lock Off pill");
    };
    assert_pill_parts(&tree, ("󰪛", "Caps Lock Off"), "popup.border", None);
    assert_auto_dismisses(mgr, ctx);

    assert_updates(
        mgr,
        "compositor.changed",
        sample_compositor((3, "JP", "Japanese"), false, true),
    );
    let Some(tree) = mgr.render_hud("kylver.osd", ctx) else {
        panic!("expected Num Lock On pill");
    };
    assert_pill_parts(&tree, ("󰎠", "Num Lock On"), "accent", None);
    assert_auto_dismisses(mgr, ctx);

    assert_updates(
        mgr,
        "compositor.changed",
        sample_compositor((3, "JP", "Japanese"), false, false),
    );
    let Some(tree) = mgr.render_hud("kylver.osd", ctx) else {
        panic!("expected Num Lock Off pill");
    };
    assert_pill_parts(&tree, ("󰎠", "Num Lock Off"), "popup.border", None);
    assert_auto_dismisses(mgr, ctx);
}

fn check_power_profiles(mgr: &mut ExtensionManager, ctx: &OverlayCtx) {
    // 7. Power Profile: performance, power-saver, balanced.
    for (profile, glyph, label) in [
        ("performance", "󰓅", "Performance"),
        ("power-saver", "󰌪", "Power Saver"),
        ("balanced", "󰾅", "Balanced"),
    ] {
        assert_updates(mgr, "power.changed", sample_power(profile));
        let Some(tree) = mgr.render_hud("kylver.osd", ctx) else {
            panic!("expected power profile pill for `{profile}`");
        };
        assert_pill_parts(&tree, (glyph, label), "accent", None);
        assert_auto_dismisses(mgr, ctx);
    }
}

fn assert_night_light_reading(mgr: &mut ExtensionManager, ctx: &OverlayCtx, kelvin: u32) {
    assert_updates(
        mgr,
        "monitor.changed",
        sample_monitor(Some(90), Some(75), Some(kelvin)),
    );
    let Some(tree) = mgr.render_hud("kylver.osd", ctx) else {
        panic!("expected Night Light {kelvin}K pill");
    };
    let readout = format!("{kelvin}K");
    let meter = Some((readout.as_str(), "accent"));
    assert_pill_parts(&tree, ("󰖔", "Night Light"), "accent", meter);
    let Some(ViewNode::Progress { fraction, .. }) = find_node_by_key(&tree, "osd-progress") else {
        panic!("expected Night Light progress bar");
    };
    let expected = (kelvin - MIN_K) as f32 / (MAX_K - MIN_K) as f32;
    // The OSD rounds to the nearest whole percent.
    assert!(
        (fraction - expected).abs() <= 0.005,
        "{kelvin}K: {fraction}"
    );
    assert_auto_dismisses(mgr, ctx);
}

fn check_night_light(mgr: &mut ExtensionManager, ctx: &OverlayCtx) {
    // 8. Night Light: cover both service endpoints and the warm end of the range.
    for kelvin in [MIN_K, 1900, 2000, MAX_K, 3600] {
        assert_night_light_reading(mgr, ctx, kelvin);
    }

    // Mirroring the exact same Night Light state on compositor.changed must deduplicate.
    assert_ignored(
        mgr,
        "compositor.changed",
        json!({
            "connected": true,
            "night_light": {
                "enabled": true,
                "active": true,
                "mode": "manual",
                "effective_kelvin": 3600,
                "target_night_kelvin": 3600
            }
        }),
    );
    assert!(mgr.render_hud("kylver.osd", ctx).is_none());

    // Disabling Night Light shows muted "Night Light Off" without a progress bar.
    assert_updates(
        mgr,
        "monitor.changed",
        sample_monitor(Some(90), Some(75), None),
    );
    let Some(tree) = mgr.render_hud("kylver.osd", ctx) else {
        panic!("expected Night Light Off pill");
    };
    assert_pill_parts(&tree, ("󰖔", "Night Light Off"), "popup.border", None);
    assert_auto_dismisses(mgr, ctx);
}

#[test]
fn osd_settings_toggles_suppress_disabled_domains_without_affecting_others() {
    let mut mgr = load_manager(Startup::Seeded);
    let ctx = default_overlay_ctx();

    if let Err(err) = mgr.on_config_changed(
        "kylver.osd",
        json!({
            "show_lock_keys": false,
            "show_night_light": false,
            "show_mic": false
        }),
    ) {
        panic!("on_config_changed failed: {err}");
    }

    check_disabled_domains(&mut mgr, &ctx);

    // Enabled domains (speaker volume & display brightness) continue working normally.
    assert_updates(
        &mut mgr,
        "pipewire.changed",
        sample_pipewire(80, false, 30, true),
    );
    let Some(vol_tree) = mgr.render_hud("kylver.osd", &ctx) else {
        panic!("expected volume pill while lock keys/mic/night light are disabled");
    };
    assert_pill_parts(
        &vol_tree,
        ("󰕾", "Volume"),
        "accent",
        Some(("80%", "accent")),
    );
    assert_auto_dismisses(&mut mgr, &ctx);

    assert_updates(
        &mut mgr,
        "monitor.changed",
        sample_monitor(Some(45), Some(50), Some(3400)),
    );
    let Some(bri_tree) = mgr.render_hud("kylver.osd", &ctx) else {
        panic!("expected brightness pill while night light is disabled");
    };
    assert_pill_parts(
        &bri_tree,
        ("󰃟", "Brightness"),
        "accent",
        Some(("45%", "accent")),
    );
    assert_auto_dismisses(&mut mgr, &ctx);

    // Re-enabling show_lock_keys and receiving an unchanged snapshot must NOT flash stale state.
    if let Err(err) = mgr.on_config_changed("kylver.osd", json!({ "show_lock_keys": true })) {
        panic!("re-enabling show_lock_keys failed: {err}");
    }
    assert_ignored(
        &mut mgr,
        "compositor.changed",
        sample_compositor((0, "US", "English (US)"), true, true),
    );
    assert!(mgr.render_hud("kylver.osd", &ctx).is_none());

    assert_osd_healthy(&mgr);
}

fn check_disabled_domains(mgr: &mut ExtensionManager, ctx: &OverlayCtx) {
    assert_ignored(
        mgr,
        "compositor.changed",
        sample_compositor((0, "US", "English (US)"), true, true),
    );
    assert!(mgr.render_hud("kylver.osd", ctx).is_none());

    assert_ignored(
        mgr,
        "monitor.changed",
        sample_monitor(Some(70), Some(50), Some(3400)),
    );
    assert!(mgr.render_hud("kylver.osd", ctx).is_none());

    assert_ignored(
        mgr,
        "pipewire.changed",
        sample_pipewire(65, false, 30, true),
    );
    assert!(mgr.render_hud("kylver.osd", ctx).is_none());
}

#[test]
fn osd_imperative_topics_ipc_and_rapid_update_timer_rescheduling() {
    let mut mgr = load_manager(Startup::Seeded);
    let ctx = default_overlay_ctx();

    // IPC ping + show + state + close.
    let ping = match mgr.on_ipc("kylver.osd", "ping", Vec::new()) {
        Ok(v) => v,
        Err(err) => panic!("ipc ping failed: {err}"),
    };
    assert_eq!(ping["ok"], json!(true));
    assert_eq!(ping["pong"], json!(true));

    let show_res = match mgr.on_ipc(
        "kylver.osd",
        "show",
        vec![json!({ "icon": "headphones", "label": "Headphones", "percent": 60, "timeout_ms": 400 })],
    ) {
        Ok(v) => v,
        Err(err) => panic!("ipc show failed: {err}"),
    };
    assert_eq!(show_res["visible"], json!(true));

    let state_res = match mgr.on_ipc("kylver.osd", "state", Vec::new()) {
        Ok(v) => v,
        Err(err) => panic!("ipc state failed: {err}"),
    };
    assert_eq!(state_res["visible"], json!(true));
    assert_eq!(state_res["label"], json!("Headphones"));
    assert_eq!(state_res["percent"], json!(60));

    let close_res = match mgr.on_ipc("kylver.osd", "close", Vec::new()) {
        Ok(v) => v,
        Err(err) => panic!("ipc close failed: {err}"),
    };
    assert_eq!(close_res["visible"], json!(false));
    assert!(mgr.render_hud("kylver.osd", &ctx).is_none());

    // Imperative osd.show + rapid update reschedules dismiss timer cleanly and ignores stale IDs.
    assert_updates(
        &mut mgr,
        "osd.show",
        json!({ "icon": "volume", "label": "Volume", "percent": 50, "timeout_ms": 300 }),
    );
    assert_updates(
        &mut mgr,
        "osd.volume",
        json!({ "label": "Volume", "percent": 55, "timeout_ms": 1200 }),
    );

    // Stale osd.hide timer_id must be ignored while the newer timer is active.
    assert_ignored(
        &mut mgr,
        "osd.hide",
        json!({ "timer_id": "stale-timer-id" }),
    );
    let Some(tree) = mgr.render_hud("kylver.osd", &ctx) else {
        panic!("OSD pill must remain visible when stale timer_id arrives");
    };
    assert_pill_parts(&tree, ("󰖀", "Volume"), "accent", Some(("55%", "accent")));

    // Explicit osd.close hides immediately.
    assert_updates(&mut mgr, "osd.close", Value::Null);
    assert!(mgr.render_hud("kylver.osd", &ctx).is_none());

    assert_osd_healthy(&mgr);
}

#[test]
fn osd_empty_default_keyboard_layout_and_offline_night_light_do_not_flash_on_startup() {
    let mut mgr = load_manager(Startup::Offline);
    let ctx = default_overlay_ctx();

    assert!(mgr.render_hud("kylver.osd", &ctx).is_none());

    check_offline_night_light(&mut mgr, &ctx);
    check_empty_layout_hydration(&mut mgr, &ctx);

    // Display backlight percent clamps cleanly to 1..=100 (matching BacklightStatus).
    assert_updates(
        &mut mgr,
        "monitor.changed",
        sample_monitor(Some(0), Some(50), Some(3200)),
    );
    let Some(bri_tree) = mgr.render_hud("kylver.osd", &ctx) else {
        panic!("expected clamped 1% display brightness pill");
    };
    assert_pill_parts(
        &bri_tree,
        ("󰃞", "Brightness"),
        "accent",
        Some(("1%", "accent")),
    );

    assert_osd_healthy(&mgr);
}

fn check_offline_night_light(mgr: &mut ExtensionManager, ctx: &OverlayCtx) {
    // 1. Offline startup followed by first monitor.changed with Night Light ALREADY enabled
    //    must hydrate silently with ZERO startup OSD flash (even though night_light_get()
    //    returns default NightLightSnapshot { enabled: false, ... } with no `available` field).
    assert_ignored(
        mgr,
        "monitor.changed",
        sample_monitor(Some(70), Some(50), Some(3600)),
    );
    assert!(
        mgr.render_hud("kylver.osd", ctx).is_none(),
        "first monitor.changed with night_light_enabled=true after offline init must not flash"
    );

    // Next real Night Light change DOES render cleanly.
    assert_updates(
        mgr,
        "monitor.changed",
        sample_monitor(Some(70), Some(50), Some(3200)),
    );
    let Some(nl_tree) = mgr.render_hud("kylver.osd", ctx) else {
        panic!("expected Night Light 3200K pill after real temperature change");
    };
    assert_pill_parts(
        &nl_tree,
        ("󰖔", "Night Light"),
        "accent",
        Some(("3200K", "accent")),
    );
    assert_auto_dismisses(mgr, ctx);
}

fn check_empty_layout_hydration(mgr: &mut ExtensionManager, ctx: &OverlayCtx) {
    // 2. Empty default KeyboardLayoutSnapshot (active_index: 0, active_name: "",
    //    active_short_code: "", layouts: []) must NOT hydrate "0||", so the first real
    //    layout ("US" / "English (US)") hydrates silently with ZERO startup flash.
    assert_ignored(
        mgr,
        "compositor.changed",
        json!({
            "connected": true,
            "shell_connected": true,
            "input": {
                "keyboard": {
                    "active_index": 0,
                    "active_name": "",
                    "active_short_code": "",
                    "layouts": []
                }
            }
        }),
    );
    assert!(mgr.render_hud("kylver.osd", ctx).is_none());

    assert_ignored(
        mgr,
        "compositor.changed",
        sample_compositor((0, "US", "English (US)"), false, false),
    );
    assert!(
        mgr.render_hud("kylver.osd", ctx).is_none(),
        "first real keyboard layout after empty default must hydrate silently"
    );

    // Subsequent layout switch to German DOES render cleanly.
    assert_updates(
        mgr,
        "compositor.changed",
        sample_compositor((1, "DE", "German"), false, false),
    );
    let Some(kb_tree) = mgr.render_hud("kylver.osd", ctx) else {
        panic!("expected DE · German pill after real layout switch");
    };
    assert_pill_parts(&kb_tree, ("󰌌", "DE · German"), "accent", None);
    assert_auto_dismisses(mgr, ctx);
}

#[test]
fn osd_multi_monitor_startup_seeds_from_compositor_monitor_snapshot_before_brightness_get() {
    struct MultiMonitorBridge;

    impl HostBridge for MultiMonitorBridge {
        fn service_call(
            &self,
            _ext_id: &str,
            domain: ServiceDomain,
            method: &str,
            _params: Value,
        ) -> HostResult<Value> {
            match (domain, method) {
                (ServiceDomain::Compositor, "snapshot") => Ok(json!({
                    "connected": true,
                    "shell_connected": true,
                    "monitor": sample_monitor(Some(70), Some(50), Some(3800)),
                    "input": {
                        "keyboard": {
                            "active_index": 0,
                            "active_name": "English (US)",
                            "active_short_code": "US",
                            "layouts": []
                        }
                    },
                    "keyboard_locks": {
                        "caps_lock": false,
                        "num_lock": false
                    }
                })),
                // Simulate focused external DDC/CI display returning a different percent than
                // MonitorSnapshot.display_backlight (internal sysfs panel).
                (ServiceDomain::Compositor, "brightness_get") => Ok(json!({
                    "connector": "DP-1",
                    "available": true,
                    "percent": 40,
                    "backend": { "kind": "ddc-ci", "bus": 7 }
                })),
                (ServiceDomain::Compositor, "kbd_brightness_get") => Ok(json!({
                    "available": true,
                    "percent": 50
                })),
                (ServiceDomain::PipeWire, "audio_status" | "snapshot" | "state") => {
                    Ok(sample_pipewire(65, false, 75, false))
                }
                (ServiceDomain::Power, "state") => Ok(sample_power("balanced")),
                _ => Ok(json!({ "ok": true })),
            }
        }
    }

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(MultiMonitorBridge) as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    let errs = mgr.discover_and_load();
    assert!(errs.is_empty(), "load errors: {errs:?}");
    let ctx = default_overlay_ctx();

    // First monitor.changed carrying the same display_backlight (70%) must NOT flash
    // even though brightness_get() returned 40% for an external DDC/CI monitor.
    assert_ignored(
        &mut mgr,
        "monitor.changed",
        sample_monitor(Some(70), Some(50), Some(3800)),
    );
    assert!(
        mgr.render_hud("kylver.osd", &ctx).is_none(),
        "monitor.changed matching comp_snap.monitor baseline must not flash"
    );

    assert_osd_healthy(&mgr);
}
