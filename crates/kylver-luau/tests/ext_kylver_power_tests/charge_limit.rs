// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn assert_initial_controls(mgr: &mut ExtensionManager) {
    let initial_panel = mgr
        .render_panel("kylver.power", &default_panel_ctx())
        .expect("kylver.power must render panel when charge_limit is supported");

    let saver_toggle = find_node_by_key(&initial_panel, "charge_limit_toggle")
        .expect("charge_limit_toggle must render when charge_limit.supported == true");
    assert!(
        matches!(
            saver_toggle,
            ViewNode::Toggle {
                label,
                checked: false,
                disabled: false,
                on_change: Some(action),
                ..
            } if label == "Battery Saver (80% limit)" && action.handler == "toggle_charge_limit"
        ),
        "expected enabled Battery Saver toggle at 80%, got {saver_toggle:?}"
    );
    assert!(
        find_node_by_key(&initial_panel, "charge_limit_presets").is_none(),
        "threshold preset pills should be hidden while charge_limit_enabled == false"
    );
    let top_up_initial = find_node_by_key(&initial_panel, "top_up_once_toggle")
        .expect("top_up_once_toggle must render when charge_limit.supported == true");
    assert!(
        matches!(
            top_up_initial,
            ViewNode::Toggle {
                label,
                checked: false,
                disabled: true,
                ..
            } if label == "Top up to 100% once"
        ),
        "expected disabled Top up to 100% once toggle while Battery Saver is off, got {top_up_initial:?}"
    );
}

pub(super) fn enable_battery_saver(mgr: &mut ExtensionManager, bridge: &PowerMockBridge) {
    // Enable Battery Saver -> calls shell.power.set_charge_limit(true, 80).
    bridge.clear_records();
    if let Err(err) = mgr.dispatch_action(
        "kylver.power",
        "toggle_charge_limit",
        json!({ "checked": true }),
    ) {
        panic!("toggle_charge_limit(true) failed: {err:?}");
    }
    assert_eq!(
        bridge.lock_state().service_calls,
        vec![(
            ServiceDomain::Power,
            "set_charge_limit".to_owned(),
            json!([true, 80]),
        )],
        "enabling Battery Saver must invoke shell.power.set_charge_limit(true, 80)"
    );

    let enabled_panel = mgr
        .render_panel("kylver.power", &default_panel_ctx())
        .expect("panel must render after enabling charge limit");
    let presets_node = find_node_by_key(&enabled_panel, "charge_limit_presets").expect(
        "charge_limit_presets segmented picker must render when charge_limit_enabled == true",
    );
    match presets_node {
        ViewNode::Segmented {
            selected,
            options,
            disabled,
            on_change,
            ..
        } => {
            assert_eq!(selected.as_deref(), Some("80"));
            assert!(!disabled, "presets must be enabled when writable == true");
            assert_eq!(
                on_change.as_ref().map(|a| a.handler.as_str()),
                Some("set_charge_limit_percent")
            );
            let pairs: Vec<(&str, &str)> = options
                .iter()
                .map(|o| (o.value.as_str(), o.label.as_str()))
                .collect();
            assert_eq!(pairs, vec![("60", "60%"), ("80", "80%"), ("90", "90%")]);
        }
        other => panic!("expected Segmented node for charge_limit_presets, got {other:?}"),
    }
}

pub(super) fn select_ninety_percent(mgr: &mut ExtensionManager, bridge: &PowerMockBridge) {
    // Select 90% preset pill -> calls shell.power.set_charge_limit(true, 90).
    bridge.clear_records();
    if let Err(err) = mgr.dispatch_action(
        "kylver.power",
        "set_charge_limit_percent",
        json!({ "value": "90" }),
    ) {
        panic!("set_charge_limit_percent(90) failed: {err:?}");
    }
    assert_eq!(
        bridge.lock_state().service_calls,
        vec![(
            ServiceDomain::Power,
            "set_charge_limit".to_owned(),
            json!([true, 90]),
        )],
        "selecting 90% preset must invoke shell.power.set_charge_limit(true, 90)"
    );

    let panel_90 = mgr
        .render_panel("kylver.power", &default_panel_ctx())
        .expect("panel must render after setting 90% threshold");
    let saver_90 = find_node_by_key(&panel_90, "charge_limit_toggle")
        .expect("charge_limit_toggle must be present");
    assert!(
        matches!(
            saver_90,
            ViewNode::Toggle { label, checked: true, .. } if label == "Battery Saver"
        ),
        "expected Battery Saver label while preset picker shows 90%, got {saver_90:?}"
    );
    let presets_90 = find_node_by_key(&panel_90, "charge_limit_presets")
        .expect("charge_limit_presets must be present");
    assert!(
        matches!(
            presets_90,
            ViewNode::Segmented { selected: Some(val), .. } if val == "90"
        ),
        "expected 90% preset selected after update, got {presets_90:?}"
    );
}

fn toggle_top_up(mgr: &mut ExtensionManager, bridge: &PowerMockBridge, checked: bool) {
    bridge.clear_records();
    if let Err(err) =
        mgr.dispatch_action("kylver.power", "top_up_once", json!({ "checked": checked }))
    {
        panic!("top_up_once({checked}) failed: {err:?}");
    }
}

pub(super) fn start_and_cancel_top_up(mgr: &mut ExtensionManager, bridge: &PowerMockBridge) {
    for (checked, method) in [(true, "top_up_once"), (false, "cancel_top_up")] {
        toggle_top_up(mgr, bridge, checked);
        assert_eq!(
            bridge.lock_state().service_calls,
            vec![(ServiceDomain::Power, method.to_owned(), Value::Null)],
            "top_up_once({checked}) must call shell.power.{method}()"
        );
        let panel = mgr
            .render_panel("kylver.power", &default_panel_ctx())
            .unwrap_or_else(|| panic!("panel must render after {method}"));
        assert_top_up_toggle(&panel, checked);
    }
}

fn assert_top_up_toggle(panel: &ViewNode, expected: bool) {
    let toggle =
        find_node_by_key(panel, "top_up_once_toggle").expect("top_up_once_toggle must be present");
    assert!(
        matches!(
            toggle,
            ViewNode::Toggle { checked, disabled: false, .. } if *checked == expected
        ),
        "expected enabled top_up_once_toggle with checked={expected}, got {toggle:?}"
    );
}

pub(super) fn check_hardware_bounds(mgr: &mut ExtensionManager) {
    // Preset pills clamp to hardware min_percent..=max_percent bounds.
    let _ = mgr.deliver_event(
        "power.changed",
        json!({
            "charge_limit": {
                "supported": true,
                "writable": true,
                "enabled": true,
                "percent": 80,
                "min_percent": 70,
                "max_percent": 85,
                "top_up_active": false,
                "device": "BAT0"
            }
        }),
    );
    let clamped_panel = mgr
        .render_panel("kylver.power", &default_panel_ctx())
        .expect("panel must render with clamped presets");
    let clamped_presets = find_node_by_key(&clamped_panel, "charge_limit_presets")
        .expect("charge_limit_presets must be present");
    match clamped_presets {
        ViewNode::Segmented { options, .. } => {
            let labels: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
            assert_eq!(labels, vec!["70%", "80%", "85%"]);
        }
        other => panic!("expected Segmented node for clamped presets, got {other:?}"),
    }
}

pub(super) fn assert_read_only_controls(panel: &ViewNode) {
    let expected_hint = "Hardware supports charge limit; configure udev permissions to edit";
    let saver_toggle = find_node_by_key(panel, "charge_limit_toggle")
        .expect("charge_limit_toggle must render when supported == true");
    assert!(
        matches!(
            saver_toggle,
            ViewNode::Toggle {
                checked: true,
                disabled: true,
                description: Some(desc),
                on_change: None,
                ..
            } if desc == expected_hint
        ),
        "read-only charge_limit_toggle must be disabled with udev hint, got {saver_toggle:?}"
    );

    let presets = find_node_by_key(panel, "charge_limit_presets")
        .expect("charge_limit_presets must render when enabled == true");
    assert!(
        matches!(
            presets,
            ViewNode::Segmented {
                disabled: true,
                on_change: None,
                ..
            }
        ),
        "read-only charge_limit_presets must be disabled with no on_change, got {presets:?}"
    );

    let top_up_toggle = find_node_by_key(panel, "top_up_once_toggle")
        .expect("top_up_once_toggle must render when supported == true");
    assert!(
        matches!(
            top_up_toggle,
            ViewNode::Toggle {
                disabled: true,
                description: None,
                on_change: None,
                ..
            }
        ),
        "read-only top up must be disabled without repeating the udev hint, got {top_up_toggle:?}"
    );
}

pub(super) fn check_failed_enable(mgr: &mut ExtensionManager) {
    if let Err(err) = mgr.dispatch_action(
        "kylver.power",
        "toggle_charge_limit",
        json!({ "checked": true }),
    ) {
        panic!("failed set_charge_limit must be caught cleanly by extension: {err:?}");
    }

    let err_panel = mgr
        .render_panel("kylver.power", &default_panel_ctx())
        .expect("panel must render after set_charge_limit error");
    assert!(
        find_node_by_key(&err_panel, "power_status_banner").is_some(),
        "inline status error banner must render after set_charge_limit error"
    );
    let status_msg = find_node_by_key(&err_panel, "power_status_message")
        .expect("power_status_message text node must be present inside status banner");
    assert!(
        matches!(status_msg, ViewNode::Text { text, .. } if text.contains("permission denied")),
        "expected status message containing permission error, got {status_msg:?}"
    );
    let saver_after_err = find_node_by_key(&err_panel, "charge_limit_toggle")
        .expect("charge_limit_toggle must still be present");
    assert!(
        matches!(saver_after_err, ViewNode::Toggle { checked: false, .. }),
        "failed toggle_charge_limit must not flip checked state optimistically: {saver_after_err:?}"
    );
}

pub(super) fn retry_after_error(mgr: &mut ExtensionManager, bridge: &PowerMockBridge) {
    // Next successful operation clears the inline status banner.
    bridge.lock_state().charge_limit_error = None;
    if let Err(err) = mgr.dispatch_action(
        "kylver.power",
        "toggle_charge_limit",
        json!({ "checked": true }),
    ) {
        panic!("retry toggle_charge_limit(true) failed: {err:?}");
    }
    let recovered_panel = mgr
        .render_panel("kylver.power", &default_panel_ctx())
        .expect("panel must render after successful recovery");
    assert!(
        find_node_by_key(&recovered_panel, "power_status_banner").is_none(),
        "status banner must clear after next successful charge limit operation"
    );
    let saver_recovered = find_node_by_key(&recovered_panel, "charge_limit_toggle")
        .expect("charge_limit_toggle must be present");
    assert!(
        matches!(saver_recovered, ViewNode::Toggle { checked: true, .. }),
        "successful retry must update charge_limit_toggle to checked=true"
    );
}
