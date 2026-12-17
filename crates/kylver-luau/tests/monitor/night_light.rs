// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn night_light_hidden_when_unavailable() {
    let mut state = MonitorMockState::mixed_three_outputs();
    state.night_light_available = false;
    state.night_light_fail_status = true;
    let bridge = Arc::new(MonitorMockBridge::new(state));
    let mut mgr = load_monitor_extension(Arc::clone(&bridge));

    let panel = render_panel_or_panic(&mut mgr, "eDP-1");
    assert!(
        !has_key(&panel, "night_light_section"),
        "Night Light section must be hidden when night_light_status fails"
    );
    assert!(
        !has_key(&panel, "night_light_toggle"),
        "Night Light toggle must be hidden when unavailable"
    );

    check_backlight_updates_while_unavailable(&mut mgr);

    // Explicit `available: false` payload also keeps Night Light hidden.
    let mut state_explicit = MonitorMockState::mixed_three_outputs();
    state_explicit.night_light_available = false;
    state_explicit.night_light_fail_status = false;
    let bridge_explicit = Arc::new(MonitorMockBridge::new(state_explicit));
    let mut mgr_explicit = load_monitor_extension(Arc::clone(&bridge_explicit));
    let panel_explicit = render_panel_or_panic(&mut mgr_explicit, "eDP-1");
    assert!(
        !has_key(&panel_explicit, "night_light_section"),
        "Night Light section must be hidden when status reports available=false"
    );
}

fn monitor_snapshot(percent: u32) -> Value {
    json!({
        "display_backlight": {
            "available": true,
            "percent": percent,
            "device": "intel_backlight"
        },
        "kbd_backlight": { "available": false, "percent": 0 },
        "night_light_enabled": false,
        "night_light_kelvin": 4000
    })
}

fn check_backlight_updates_while_unavailable(mgr: &mut ExtensionManager) {
    let _ = mgr.deliver_event("monitor.changed", monitor_snapshot(65));
    let panel_after_mon = render_panel_or_panic(mgr, "eDP-1");
    assert!(
        !has_key(&panel_after_mon, "night_light_section"),
        "monitor.changed with night_light_enabled=false must NOT unhide unavailable Night Light"
    );
    let Some(edp_after_mon) = find_slider(&panel_after_mon, "brightness_slider:eDP-1") else {
        panic!("expected eDP-1 brightness slider after monitor.changed");
    };
    assert_eq!(edp_after_mon.value, 65.0);

    // Reactive `compositor.changed` carrying `monitor` with `night_light_enabled: false`
    // must also keep Night Light hidden while applying `display_backlight`.
    let _ = mgr.deliver_event(
        "compositor.changed",
        json!({ "monitor": monitor_snapshot(60) }),
    );
    let panel_after_comp = render_panel_or_panic(mgr, "eDP-1");
    assert!(
        !has_key(&panel_after_comp, "night_light_section"),
        "compositor.changed with monitor.night_light_enabled=false must NOT unhide unavailable Night Light"
    );
    let Some(edp_after_comp) = find_slider(&panel_after_comp, "brightness_slider:eDP-1") else {
        panic!("expected eDP-1 brightness slider after compositor.changed");
    };
    assert_eq!(edp_after_comp.value, 60.0);
}

#[test]
fn night_light_toggle_slider_clamping_and_presets() {
    let bridge = Arc::new(MonitorMockBridge::new(
        MonitorMockState::mixed_three_outputs(),
    ));
    let mut mgr = load_monitor_extension(Arc::clone(&bridge));

    check_disabled_controls(&mut mgr);

    // Toggle Night Light ON via `toggle_night_light` -> invokes shell.compositor.toggle_night_light().
    bridge.clear_records();
    dispatch_or_panic(&mut mgr, "toggle_night_light", json!({ "checked": true }));
    {
        let s = bridge.lock_state();
        assert!(
            s.service_calls.iter().any(|(dom, method, _)| {
                *dom == ServiceDomain::Compositor && method == "toggle_night_light"
            }),
            "toggle_night_light action must invoke shell.compositor.toggle_night_light()"
        );
    }

    check_temperature_controls(&mut mgr);

    check_temperature_clamping(&mut mgr, &bridge);

    check_preset_calls(&mut mgr, &bridge);

    // Toggle Night Light OFF collapses slider & presets again.
    dispatch_or_panic(&mut mgr, "toggle_night_light", json!({ "checked": false }));
    let panel_off_again = render_panel_or_panic(&mut mgr, "eDP-1");
    assert!(!has_key(&panel_off_again, "night_light_temp_slider"));
    assert!(!has_key(&panel_off_again, "night_light_presets"));
}

fn check_disabled_controls(mgr: &mut ExtensionManager) {
    // Initially Night Light is available & disabled: toggle shows, slider & presets stay collapsed.
    let panel_off = render_panel_or_panic(mgr, "eDP-1");
    let Some(toggle_off) = find_toggle(&panel_off, "night_light_toggle") else {
        panic!("expected night_light_toggle when night_light_available=true");
    };
    assert_eq!(toggle_off.label, "Night Light");
    assert!(!toggle_off.checked);
    assert_eq!(toggle_off.description.as_deref(), Some("Off · 6500K"));
    assert_eq!(
        toggle_off.on_change.as_ref().map(|a| a.handler.as_str()),
        Some("toggle_night_light")
    );
    assert!(
        !has_key(&panel_off, "night_light_temp_slider"),
        "temperature slider should only render when Night Light is enabled"
    );
    assert!(
        !has_key(&panel_off, "night_light_presets"),
        "preset pills should only render when Night Light is enabled"
    );
}

fn check_temperature_controls(mgr: &mut ExtensionManager) {
    // The custom Warmth row owns the Kelvin readout; a unit would add a second header.
    let panel_on = render_panel_or_panic(mgr, "eDP-1");
    let Some(slider) = find_slider(&panel_on, "night_light_temp_slider") else {
        panic!("expected night_light_temp_slider when Night Light is enabled");
    };
    assert_eq!(slider.min, 2500.0);
    assert_eq!(slider.max, 6500.0);
    assert_eq!(slider.step, Some(100.0));
    assert_eq!(slider.value, 4000.0);
    assert_eq!(slider.unit, None);
    assert!(collect_texts(&panel_on).iter().any(|t| t == "4000K"));
    let tick_values: Vec<f64> = slider.ticks.iter().map(|t| t.value).collect();
    assert_eq!(tick_values, vec![3000.0, 4000.0, 5000.0, 6500.0]);

    for (key, expected_label, expected_k) in [
        ("night_light_preset:3500", "Warm 3500K", 3500_i64),
        ("night_light_preset:4500", "Balanced 4500K", 4500_i64),
        ("night_light_preset:6500", "Day 6500K", 6500_i64),
    ] {
        let Some((label, _active, on_press)) = find_button_on_press(&panel_on, key) else {
            panic!("expected quick preset pill {key}");
        };
        assert_eq!(label, expected_label);
        let Some(action) = on_press else {
            panic!("expected on_press action on {key}");
        };
        assert_eq!(action.handler, "set_night_light_preset");
        assert_eq!(
            action
                .payload
                .as_ref()
                .and_then(|p| p.get("temperature_k"))
                .and_then(Value::as_i64),
            Some(expected_k)
        );
    }
}

fn check_temperature_clamping(mgr: &mut ExtensionManager, bridge: &MonitorMockBridge) {
    // Slider Kelvin clamping: below 2500 -> 2500, above 6500 -> 6500, fractional -> 100K step.
    bridge.clear_records();
    dispatch_or_panic(mgr, "night_light_temp_commit", json!({ "value": 1200 }));
    dispatch_or_panic(mgr, "night_light_temp_commit", json!({ "value": 9100 }));
    dispatch_or_panic(mgr, "night_light_temp_commit", json!({ "value": 3760 }));
    {
        let s = bridge.lock_state();
        let temps: Vec<(bool, u64)> = s
            .service_calls
            .iter()
            .filter(|(dom, method, _)| {
                *dom == ServiceDomain::Compositor && method == "night_light_set"
            })
            .filter_map(|(_, _, p)| {
                Some((
                    p.get("enabled")?.as_bool()?,
                    p.get("temperature_k")?.as_u64()?,
                ))
            })
            .collect();
        assert_eq!(
            temps,
            vec![(true, 2500), (true, 6500), (true, 3800)],
            "Kelvin slider commits must strictly clamp to 2500..=6500 in 100K steps"
        );
    }
}

fn check_preset_calls(mgr: &mut ExtensionManager, bridge: &MonitorMockBridge) {
    // Quick preset pills invoke set_night_light({ enabled = true, temperature_k = k }).
    bridge.clear_records();
    for preset_k in [3500_u64, 4500_u64, 6500_u64] {
        dispatch_or_panic(
            mgr,
            "set_night_light_preset",
            json!({ "temperature_k": preset_k }),
        );
    }
    {
        let s = bridge.lock_state();
        let preset_calls: Vec<(bool, u64)> = s
            .service_calls
            .iter()
            .filter(|(dom, method, _)| {
                *dom == ServiceDomain::Compositor && method == "night_light_set"
            })
            .filter_map(|(_, _, p)| {
                Some((
                    p.get("enabled")?.as_bool()?,
                    p.get("temperature_k")?.as_u64()?,
                ))
            })
            .collect();
        assert_eq!(
            preset_calls,
            vec![(true, 3500), (true, 4500), (true, 6500)],
            "preset pills must call set_night_light with exact Kelvin"
        );
    }
}
