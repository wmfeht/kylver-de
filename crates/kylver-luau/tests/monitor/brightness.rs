// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn per_monitor_brightness_mixed_sysfs_ddc_and_multi_monitor_list() {
    let bridge = Arc::new(MonitorMockBridge::new(
        MonitorMockState::mixed_three_outputs(),
    ));
    let mut mgr = load_monitor_extension(Arc::clone(&bridge));

    // Verify brightness_list() was queried during init.
    {
        let s = bridge.lock_state();
        assert!(
            s.service_calls.iter().any(|(dom, method, _)| {
                *dom == ServiceDomain::Compositor && method == "brightness_list"
            }),
            "init() must hydrate brightness_by_output via shell.compositor.brightness_list()"
        );
    }

    check_internal_display_and_list(&mut mgr);

    check_brightness_commits(&mut mgr, &bridge);

    // 3. Select DP-1 (external DDC/CI) -> shows 'Brightness · DDC/CI' slider.
    dispatch_or_panic(&mut mgr, "select_monitor", json!({ "index": 2 }));
    let panel_dp = render_panel_or_panic(&mut mgr, "DP-1");
    let dp_texts = collect_texts(&panel_dp);
    assert!(
        dp_texts.iter().any(|t| t == "Brightness · DDC/CI"),
        "expected 'Brightness · DDC/CI' header for external DDC/CI display, got {dp_texts:?}"
    );
    assert!(has_key(&panel_dp, "brightness_slider:DP-1"));

    // 4. Select HDMI-A-1 (unavailable) -> selected monitor brightness slider is hidden cleanly.
    dispatch_or_panic(&mut mgr, "select_monitor", json!({ "index": 3 }));
    let panel_hdmi = render_panel_or_panic(&mut mgr, "HDMI-A-1");
    assert!(
        !has_key(&panel_hdmi, "brightness_slider:HDMI-A-1"),
        "unavailable monitor must hide its selected brightness slider"
    );
    let hdmi_texts = collect_texts(&panel_hdmi);
    assert!(
        !hdmi_texts.iter().any(|t| t.starts_with("Brightness")),
        "unavailable monitor must not display a Brightness header, got {hdmi_texts:?}"
    );
}

fn check_internal_display_and_list(mgr: &mut ExtensionManager) {
    // 1. eDP-1 (internal sysfs) selected: shows selected slider + Internal tag + multi-monitor list.
    let panel_edp = render_panel_or_panic(mgr, "eDP-1");
    let edp_texts = collect_texts(&panel_edp);
    assert!(
        edp_texts.iter().any(|t| t == "Brightness"),
        "expected 'Brightness' header for eDP-1, got {edp_texts:?}"
    );
    assert!(
        edp_texts.iter().any(|t| t == "Internal"),
        "expected 'Internal' backend tag for sysfs monitor, got {edp_texts:?}"
    );
    let Some(edp_slider) = find_slider(&panel_edp, "brightness_slider:eDP-1") else {
        panic!("expected brightness_slider:eDP-1");
    };
    assert_eq!(edp_slider.min, 1.0);
    assert_eq!(edp_slider.max, 100.0);
    assert_eq!(edp_slider.value, 80.0);

    // Compact multi-monitor brightness list appears since 2 outputs (eDP-1, DP-1) are available.
    assert!(
        has_key(&panel_edp, "multi_monitor_brightness_section"),
        "expected compact multi-monitor brightness list when >= 2 outputs are available"
    );
    assert!(
        !has_key(&panel_edp, "multi_brightness_slider:eDP-1"),
        "selected monitor must not repeat in the other-displays brightness list"
    );
    assert!(has_key(&panel_edp, "multi_brightness_slider:DP-1"));
    assert!(
        !has_key(&panel_edp, "multi_brightness_slider:HDMI-A-1"),
        "unavailable HDMI-A-1 must not appear in multi-monitor brightness list"
    );
    let Some(multi_dp) = find_slider(&panel_edp, "multi_brightness_slider:DP-1") else {
        panic!("expected multi_brightness_slider:DP-1");
    };
    assert_eq!(multi_dp.min, 0.0);
    assert_eq!(multi_dp.value, 55.0);
    assert_eq!(
        multi_dp.on_commit.as_ref().map(|a| a.handler.as_str()),
        Some("output_brightness_commit")
    );
    assert_eq!(
        multi_dp
            .on_commit
            .as_ref()
            .and_then(|a| a.payload.as_ref())
            .and_then(|p| p.get("output"))
            .and_then(Value::as_str),
        Some("DP-1")
    );
}

fn check_brightness_commits(mgr: &mut ExtensionManager, bridge: &MonitorMockBridge) {
    // 2. Multi-monitor list dispatches brightness_set({ output = name, percent = pct }) strictly clamped 0..=100.
    bridge.clear_records();
    dispatch_or_panic(
        mgr,
        "output_brightness_commit",
        json!({ "output": "DP-1", "value": 38.4 }),
    );
    dispatch_or_panic(
        mgr,
        "output_brightness_commit",
        json!({ "output": "eDP-1", "value": 135 }),
    );
    dispatch_or_panic(
        mgr,
        "output_brightness_commit",
        json!({ "output": "DP-1", "value": -12 }),
    );
    {
        let s = bridge.lock_state();
        let set_calls: Vec<(String, u64)> = s
            .service_calls
            .iter()
            .filter(|(dom, method, _)| {
                *dom == ServiceDomain::Compositor && method == "brightness_set"
            })
            .filter_map(|(_, _, p)| {
                Some((
                    p.get("output")?.as_str()?.to_owned(),
                    p.get("percent")?.as_u64()?,
                ))
            })
            .collect();
        assert_eq!(
            set_calls,
            vec![
                ("DP-1".to_owned(), 38),
                ("eDP-1".to_owned(), 100),
                ("DP-1".to_owned(), 0),
            ],
            "multi-monitor brightness sliders must emit strict integer 0..=100 payloads"
        );
    }
}
#[test]
fn brightness_hidden_when_ddc_unavailable_and_multi_list_hidden_with_single_controllable() {
    // Case A: Single monitor with DDC/CI unavailable -> no brightness controls at all.
    let mut state_none = MonitorMockState::mixed_three_outputs();
    state_none.outputs = vec![state_none.outputs[2].clone()];
    state_none.brightness = vec![MockBrightness::unavailable("HDMI-A-1")];
    let bridge_none = Arc::new(MonitorMockBridge::new(state_none));
    let mut mgr_none = load_monitor_extension(Arc::clone(&bridge_none));

    let panel_none = render_panel_or_panic(&mut mgr_none, "HDMI-A-1");
    assert!(!has_key(&panel_none, "brightness_slider:HDMI-A-1"));
    assert!(!has_key(&panel_none, "multi_monitor_brightness_section"));

    // Case B: 2 monitors where only 1 (eDP-1) is controllable -> single slider on eDP-1, NO multi-monitor list.
    let mut state_one = MonitorMockState::mixed_three_outputs();
    state_one.outputs = vec![state_one.outputs[0].clone(), state_one.outputs[2].clone()];
    state_one.brightness = vec![
        MockBrightness::sysfs("eDP-1", 72, "intel_backlight"),
        MockBrightness::unavailable("HDMI-A-1"),
    ];
    let bridge_one = Arc::new(MonitorMockBridge::new(state_one));
    let mut mgr_one = load_monitor_extension(Arc::clone(&bridge_one));

    let panel_edp = render_panel_or_panic(&mut mgr_one, "eDP-1");
    assert!(has_key(&panel_edp, "brightness_slider:eDP-1"));
    assert!(
        !has_key(&panel_edp, "multi_monitor_brightness_section"),
        "multi-monitor brightness list must stay hidden when fewer than 2 outputs are controllable"
    );
}

#[test]
fn bar_scroll_wheel_targets_bar_monitor_and_skips_unavailable() {
    let bridge = Arc::new(MonitorMockBridge::new(
        MonitorMockState::mixed_three_outputs(),
    ));
    let mut mgr = load_monitor_extension(Arc::clone(&bridge));

    check_bar_output_bindings(&mut mgr);

    // Scroll up/down on DP-1, double-step up on eDP-1, and scroll on unavailable HDMI-A-1 (ignored).
    bridge.clear_records();
    dispatch_or_panic(
        &mut mgr,
        "bar_wheel",
        json!({ "output": "DP-1", "direction": "up", "steps_y": 1 }),
    );
    dispatch_or_panic(
        &mut mgr,
        "bar_wheel",
        json!({ "output": "DP-1", "direction": "down", "steps_y": -1 }),
    );
    dispatch_or_panic(
        &mut mgr,
        "bar_wheel",
        json!({ "output": "eDP-1", "direction": "up", "steps_y": 2 }),
    );
    dispatch_or_panic(
        &mut mgr,
        "bar_wheel",
        json!({ "output": "HDMI-A-1", "direction": "up", "steps_y": 1 }),
    );

    let s = bridge.lock_state();
    let adjust_calls: Vec<(String, i64)> = s
        .service_calls
        .iter()
        .filter(|(dom, method, _)| {
            *dom == ServiceDomain::Compositor && method == "brightness_adjust"
        })
        .filter_map(|(_, _, p)| {
            Some((
                p.get("output")?.as_str()?.to_owned(),
                p.get("delta")?.as_i64()?,
            ))
        })
        .collect();
    assert_eq!(
        adjust_calls,
        vec![
            ("DP-1".to_owned(), 5),
            ("DP-1".to_owned(), -5),
            ("eDP-1".to_owned(), 10),
        ],
        "bar scroll wheel must dispatch brightness_adjust({{ output, delta }}) only for controllable outputs"
    );
}

fn check_bar_output_bindings(mgr: &mut ExtensionManager) {
    // Render bar on DP-1 -> verify bar icon button binds output="DP-1" in on_wheel and monitor="DP-1" in on_press.
    let bar_dp = render_bar_or_panic(mgr, "DP-1");
    let Some(bar_props) = node_props(&bar_dp) else {
        panic!("expected props on bar_icon_button");
    };
    let Some(wheel_action) = &bar_props.events.on_wheel else {
        panic!("expected on_wheel on bar_icon_button");
    };
    assert_eq!(wheel_action.handler, "bar_wheel");
    assert_eq!(
        wheel_action
            .payload
            .as_ref()
            .and_then(|p| p.get("output"))
            .and_then(Value::as_str),
        Some("DP-1")
    );
    let Some(press_action) = &bar_props.events.on_press else {
        panic!("expected on_press on bar_icon_button");
    };
    assert_eq!(press_action.handler, "toggle_panel");
    assert_eq!(
        press_action
            .payload
            .as_ref()
            .and_then(|p| p.get("monitor"))
            .and_then(Value::as_str),
        Some("DP-1")
    );
}

#[test]
fn brightness_slider_holds_optimistic_value_against_stale_events_during_drag() {
    let bridge = Arc::new(MonitorMockBridge::new(
        MonitorMockState::mixed_three_outputs(),
    ));
    let mut mgr = load_monitor_extension(Arc::clone(&bridge));

    // Start dragging DP-1 slider from 55% down to 30%.
    dispatch_or_panic(&mut mgr, "select_monitor", json!({ "index": 2 }));
    dispatch_or_panic(
        &mut mgr,
        "brightness_change",
        json!({ "value": 30, "phase": "move" }),
    );
    let panel = render_panel_or_panic(&mut mgr, "DP-1");
    let slider = find_slider(&panel, "brightness_slider:DP-1").expect("DP-1 slider");
    assert_eq!(slider.value, 30.0);

    // Stale compositor.brightness event reporting 55% arrives mid-drag -> must NOT snap back.
    let _ = mgr.deliver_event(
        "compositor.brightness",
        json!({
            "brightness_by_connector": {
                "DP-1": { "available": true, "percent": 55, "backend": { "kind": "ddc-ci", "bus": 7 } }
            }
        }),
    );
    let panel_after_stale = render_panel_or_panic(&mut mgr, "DP-1");
    let slider_after_stale =
        find_slider(&panel_after_stale, "brightness_slider:DP-1").expect("DP-1 slider");
    assert_eq!(
        slider_after_stale.value, 30.0,
        "stale backend readback must not snap slider back during drag"
    );

    // Commit at 28%; stale 55% still ignored, matching 28% accepted and clears hold.
    dispatch_or_panic(
        &mut mgr,
        "brightness_commit",
        json!({ "value": 28, "phase": "up" }),
    );
    let _ = mgr.deliver_event(
        "compositor.brightness",
        json!({
            "brightness_by_connector": {
                "DP-1": { "available": true, "percent": 55, "backend": { "kind": "ddc-ci", "bus": 7 } }
            }
        }),
    );
    let panel_after_commit = render_panel_or_panic(&mut mgr, "DP-1");
    assert_eq!(
        find_slider(&panel_after_commit, "brightness_slider:DP-1")
            .expect("slider")
            .value,
        28.0
    );

    // Matching echo clears hold so a subsequent genuine external change to 60% applies.
    let _ = mgr.deliver_event(
        "compositor.brightness",
        json!({
            "brightness_by_connector": {
                "DP-1": { "available": true, "percent": 28, "backend": { "kind": "ddc-ci", "bus": 7 } }
            }
        }),
    );
    let _ = mgr.deliver_event(
        "compositor.brightness",
        json!({
            "brightness_by_connector": {
                "DP-1": { "available": true, "percent": 60, "backend": { "kind": "ddc-ci", "bus": 7 } }
            }
        }),
    );
    let panel_external = render_panel_or_panic(&mut mgr, "DP-1");
    assert_eq!(
        find_slider(&panel_external, "brightness_slider:DP-1")
            .expect("slider")
            .value,
        60.0
    );
}

#[test]
fn brightness_set_failure_rolls_back_optimistic_ui_and_clears_hold() {
    let bridge = Arc::new(MonitorMockBridge::new(
        MonitorMockState::mixed_three_outputs(),
    ));
    let mut mgr = load_monitor_extension(Arc::clone(&bridge));
    bridge.lock_state().brightness_fail_set = Some("ipc unavailable".to_owned());

    // Output action path (multi-monitor slider).
    dispatch_or_panic(
        &mut mgr,
        "output_brightness_change",
        json!({ "output": "DP-1", "value": 20, "phase": "move" }),
    );
    let panel_edp = render_panel_or_panic(&mut mgr, "eDP-1");
    assert_eq!(
        find_slider(&panel_edp, "multi_brightness_slider:DP-1")
            .expect("DP-1 multi slider")
            .value,
        55.0,
        "failed output_brightness_change must revert optimistic UI state"
    );

    // Selected monitor fallback path (brightness_change).
    dispatch_or_panic(
        &mut mgr,
        "brightness_change",
        json!({ "value": 15, "phase": "move" }),
    );
    let panel_after_edp = render_panel_or_panic(&mut mgr, "eDP-1");
    assert_eq!(
        find_slider(&panel_after_edp, "brightness_slider:eDP-1")
            .expect("eDP-1 slider")
            .value,
        80.0,
        "failed brightness_change must revert optimistic UI state"
    );

    // Hold must be cleared so subsequent backend events apply immediately.
    let _ = mgr.deliver_event(
        "compositor.brightness",
        json!({
            "brightness_by_connector": {
                "DP-1": { "available": true, "percent": 62, "backend": { "kind": "ddc-ci", "bus": 7 } }
            }
        }),
    );
    let panel_live = render_panel_or_panic(&mut mgr, "eDP-1");
    assert_eq!(
        find_slider(&panel_live, "multi_brightness_slider:DP-1")
            .expect("DP-1 multi slider")
            .value,
        62.0
    );
}

#[test]
fn clamp_parity_allows_zero_for_ddc_and_one_for_sysfs() {
    let bridge = Arc::new(MonitorMockBridge::new(
        MonitorMockState::mixed_three_outputs(),
    ));
    let mut mgr = load_monitor_extension(Arc::clone(&bridge));
    bridge.clear_records();

    dispatch_or_panic(
        &mut mgr,
        "output_brightness_commit",
        json!({ "output": "DP-1", "value": -5 }),
    );
    dispatch_or_panic(
        &mut mgr,
        "output_brightness_commit",
        json!({ "output": "eDP-1", "value": -5 }),
    );

    let s = bridge.lock_state();
    let set_calls: Vec<(String, u64)> = s
        .service_calls
        .iter()
        .filter(|(dom, method, _)| *dom == ServiceDomain::Compositor && method == "brightness_set")
        .filter_map(|(_, _, p)| {
            Some((
                p.get("output")?.as_str()?.to_owned(),
                p.get("percent")?.as_u64()?,
            ))
        })
        .collect();
    assert_eq!(
        set_calls,
        vec![("DP-1".to_owned(), 0), ("eDP-1".to_owned(), 1)]
    );
}

#[test]
fn hardware_brightness_key_update_after_slider_release_applies_immediately() {
    let bridge = Arc::new(MonitorMockBridge::new(
        MonitorMockState::mixed_three_outputs(),
    ));
    let mut mgr = load_monitor_extension(Arc::clone(&bridge));

    dispatch_or_panic(&mut mgr, "select_monitor", json!({ "index": 2 }));
    dispatch_or_panic(
        &mut mgr,
        "brightness_change",
        json!({ "value": 30, "phase": "move" }),
    );
    dispatch_or_panic(
        &mut mgr,
        "brightness_commit",
        json!({ "value": 28, "phase": "up" }),
    );

    // Stale pre-drag echo (55%) right after release is still suppressed.
    let _ = mgr.deliver_event(
        "compositor.brightness",
        json!({
            "brightness_by_connector": {
                "DP-1": { "available": true, "percent": 55, "backend": { "kind": "ddc-ci", "bus": 7 } }
            }
        }),
    );
    let panel_stale = render_panel_or_panic(&mut mgr, "DP-1");
    assert_eq!(
        find_slider(&panel_stale, "brightness_slider:DP-1")
            .expect("slider")
            .value,
        28.0
    );

    // Genuine hardware key press (33%, distinct from stale 55%) applies immediately without
    // waiting for a matching 28% echo or hold expiry.
    let _ = mgr.deliver_event(
        "compositor.brightness",
        json!({
            "brightness_by_connector": {
                "DP-1": { "available": true, "percent": 33, "backend": { "kind": "ddc-ci", "bus": 7 } }
            }
        }),
    );
    let panel_hw = render_panel_or_panic(&mut mgr, "DP-1");
    assert_eq!(
        find_slider(&panel_hw, "brightness_slider:DP-1")
            .expect("slider")
            .value,
        33.0
    );
}

#[test]
fn delayed_intermediate_drag_echo_does_not_clear_hold_while_external_jump_applies() {
    let bridge = Arc::new(MonitorMockBridge::new(
        MonitorMockState::mixed_three_outputs(),
    ));
    let mut mgr = load_monitor_extension(Arc::clone(&bridge));

    dispatch_or_panic(&mut mgr, "select_monitor", json!({ "index": 2 }));
    dispatch_or_panic(
        &mut mgr,
        "brightness_change",
        json!({ "value": 42, "phase": "move" }),
    );
    dispatch_or_panic(
        &mut mgr,
        "brightness_change",
        json!({ "value": 30, "phase": "move" }),
    );
    dispatch_or_panic(
        &mut mgr,
        "brightness_commit",
        json!({ "value": 28, "phase": "up" }),
    );

    // Delayed intermediate echo (42%) emitted during this drag must stay suppressed.
    let _ = mgr.deliver_event(
        "compositor.brightness",
        json!({
            "brightness_by_connector": {
                "DP-1": { "available": true, "percent": 42, "backend": { "kind": "ddc-ci", "bus": 7 } }
            }
        }),
    );
    let panel_mid = render_panel_or_panic(&mut mgr, "DP-1");
    assert_eq!(
        find_slider(&panel_mid, "brightness_slider:DP-1")
            .expect("slider")
            .value,
        28.0,
        "delayed intermediate drag echo must not flicker slider back"
    );

    // Genuine hardware key value (33%) not emitted during this drag passes right through.
    let _ = mgr.deliver_event(
        "compositor.brightness",
        json!({
            "brightness_by_connector": {
                "DP-1": { "available": true, "percent": 33, "backend": { "kind": "ddc-ci", "bus": 7 } }
            }
        }),
    );
    let panel_hw = render_panel_or_panic(&mut mgr, "DP-1");
    assert_eq!(
        find_slider(&panel_hw, "brightness_slider:DP-1")
            .expect("slider")
            .value,
        33.0
    );
}

#[test]
fn new_drag_after_expired_hold_does_not_inherit_stale_or_emitted_values() {
    let bridge = Arc::new(MonitorMockBridge::new(
        MonitorMockState::mixed_three_outputs(),
    ));
    let mut mgr = load_monitor_extension(Arc::clone(&bridge));

    // Record holds on DP-1 (initial 55%, drag 42% -> commit 28%) and eDP-1 (initial 80% -> commit 75%).
    dispatch_or_panic(&mut mgr, "select_monitor", json!({ "index": 2 }));
    dispatch_or_panic(
        &mut mgr,
        "brightness_change",
        json!({ "value": 42, "phase": "move" }),
    );
    dispatch_or_panic(
        &mut mgr,
        "brightness_commit",
        json!({ "value": 28, "phase": "up" }),
    );
    dispatch_or_panic(
        &mut mgr,
        "output_brightness_commit",
        json!({ "output": "eDP-1", "value": 75 }),
    );

    // Wait past BRIGHTNESS_HOLD_SECS (1.5s) without delivering any compositor.brightness event.
    std::thread::sleep(std::time::Duration::from_millis(1600));

    // Start new holds on both outputs after expiry.
    dispatch_or_panic(
        &mut mgr,
        "brightness_change",
        json!({ "value": 70, "phase": "move" }),
    );
    dispatch_or_panic(
        &mut mgr,
        "brightness_commit",
        json!({ "value": 68, "phase": "up" }),
    );
    dispatch_or_panic(
        &mut mgr,
        "output_brightness_commit",
        json!({ "output": "eDP-1", "value": 60 }),
    );

    // Older drag's intermediate value (42%) and old stale_percent (80%) must pass straight through.
    let _ = mgr.deliver_event(
        "compositor.brightness",
        json!({
            "brightness_by_connector": {
                "DP-1": { "available": true, "percent": 42, "backend": { "kind": "ddc-ci", "bus": 7 } },
                "eDP-1": { "available": true, "percent": 80, "backend": { "kind": "sysfs", "device": "intel_backlight" } }
            }
        }),
    );

    let panel_dp = render_panel_or_panic(&mut mgr, "DP-1");
    assert_eq!(
        find_slider(&panel_dp, "brightness_slider:DP-1")
            .expect("DP-1 slider")
            .value,
        42.0,
        "expired hold emitted_values must not leak into a new drag"
    );
    assert_eq!(
        find_slider(&panel_dp, "multi_brightness_slider:eDP-1")
            .expect("eDP-1 multi slider")
            .value,
        80.0,
        "expired hold stale_percent must not leak into a new drag"
    );
}

#[test]
fn pausing_mid_drag_past_hold_preserves_stale_and_emitted_values() {
    let bridge = Arc::new(MonitorMockBridge::new(
        MonitorMockState::mixed_three_outputs(),
    ));
    let mut mgr = load_monitor_extension(Arc::clone(&bridge));

    dispatch_or_panic(&mut mgr, "select_monitor", json!({ "index": 2 }));
    dispatch_or_panic(
        &mut mgr,
        "brightness_change",
        json!({ "value": 42, "phase": "move" }),
    );
    dispatch_or_panic(
        &mut mgr,
        "brightness_change",
        json!({ "value": 35, "phase": "move" }),
    );

    std::thread::sleep(std::time::Duration::from_millis(1600));

    dispatch_or_panic(
        &mut mgr,
        "brightness_commit",
        json!({ "value": 28, "phase": "up" }),
    );

    let _ = mgr.deliver_event(
        "compositor.brightness",
        json!({
            "brightness_by_connector": {
                "DP-1": { "available": true, "percent": 55, "backend": { "kind": "ddc-ci", "bus": 7 } }
            }
        }),
    );
    let panel_stale = render_panel_or_panic(&mut mgr, "DP-1");
    assert_eq!(
        find_slider(&panel_stale, "brightness_slider:DP-1")
            .expect("DP-1 slider")
            .value,
        28.0,
        "stale_percent must be preserved across a mid-drag pause past BRIGHTNESS_HOLD_SECS"
    );

    let _ = mgr.deliver_event(
        "compositor.brightness",
        json!({
            "brightness_by_connector": {
                "DP-1": { "available": true, "percent": 42, "backend": { "kind": "ddc-ci", "bus": 7 } }
            }
        }),
    );
    let panel_mid = render_panel_or_panic(&mut mgr, "DP-1");
    assert_eq!(
        find_slider(&panel_mid, "brightness_slider:DP-1")
            .expect("DP-1 slider")
            .value,
        28.0,
        "emitted_values must be preserved across a mid-drag pause past BRIGHTNESS_HOLD_SECS"
    );
}
