// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn click_routing_cycle_vs_panel_and_toggle_panel_visibility_sync() {
    // Part A: XKB-only multi-layout with default `click_action = "cycle"`.
    let bridge = Arc::new(KeyboardMockBridge::new(
        KeyboardMockState::multi_layout_us_de_fr(),
    ));
    let mut mgr = load_manager(bridge.clone());
    let ctx = monitor_ctx("DP-1", false, false);

    check_cycle_mode_and_panel_sync(&mut mgr, &bridge, &ctx);

    check_panel_mode_and_monitor_close(&mut mgr, &bridge, &ctx);

    check_fcitx_and_middle_click(&mut mgr, &bridge, &ctx);

    assert_zero_runtime_errors(&mgr);
}

fn check_cycle_mode_and_panel_sync(
    mgr: &mut ExtensionManager,
    bridge: &KeyboardMockBridge,
    ctx: &MonitorCtx,
) {
    let bar = render_bar_some(mgr, ctx);
    let (on_press, on_secondary) = match &bar {
        ViewNode::BarIconButton { props, .. } => (
            props.events.on_press.clone(),
            props.events.on_secondary_press.clone(),
        ),
        other => panic!("expected BarIconButton, got {other:?}"),
    };

    // Left-click cycles XKB layout when Fcitx5 has <= 1 IM.
    match &on_press {
        Some(action_ref) => dispatch_action_ref(mgr, action_ref),
        None => panic!("expected on_press action"),
    }
    bridge.with_state(|s| {
        assert!(
            s.compositor_calls
                .iter()
                .any(|(m, _)| m == "switch_keyboard_layout"),
            "left-click in cycle mode must invoke cycle_xkb_layout: {:?}",
            s.compositor_calls
        );
        assert!(
            s.ui_commands.is_empty(),
            "left-click in cycle mode must not open panel"
        );
    });

    // Secondary-click toggles quick-switcher popup and syncs `panel_open` from `res.visible`.
    bridge.with_state(|s| s.toggle_panel_visible = Some(true));
    match &on_secondary {
        Some(action_ref) => dispatch_action_ref(mgr, action_ref),
        None => panic!("expected on_secondary_press action"),
    }
    bridge.with_state(|s| {
        assert!(
            matches!(
                s.ui_commands.last(),
                Some(UiCommand::TogglePanel { panel_id, monitor })
                    if panel_id.as_deref() == Some(EXT_ID) && monitor.as_deref() == Some("DP-1")
            ),
            "secondary-click in cycle mode must toggle panel on DP-1: {:?}",
            s.ui_commands
        );
    });
    let st_open = ipc_ok(mgr, EXT_ID, "status", Vec::new());
    assert_eq!(
        st_open.get("panel_open").and_then(Value::as_bool),
        Some(true)
    );

    // Host reports visible = false on next toggle -> `panel_open` syncs to false.
    bridge.with_state(|s| s.toggle_panel_visible = Some(false));
    match &on_secondary {
        Some(action_ref) => dispatch_action_ref(mgr, action_ref),
        None => panic!("expected on_secondary_press action"),
    }
    let st_closed = ipc_ok(mgr, EXT_ID, "status", Vec::new());
    assert_eq!(
        st_closed.get("panel_open").and_then(Value::as_bool),
        Some(false)
    );
}

fn check_panel_mode_and_monitor_close(
    mgr: &mut ExtensionManager,
    bridge: &KeyboardMockBridge,
    ctx: &MonitorCtx,
) {
    // Part B: Switch to `click_action = "panel"` via config change.
    config_changed_ok(mgr, json!({ "click_action": "panel" }));
    bridge.with_state(|s| {
        s.compositor_calls.clear();
        s.ui_commands.clear();
        s.toggle_panel_visible = Some(true);
    });

    let bar_panel_mode = render_bar_some(mgr, ctx);
    let (panel_press, panel_secondary, tooltip) = match &bar_panel_mode {
        ViewNode::BarIconButton { props, .. } => (
            props.events.on_press.clone(),
            props.events.on_secondary_press.clone(),
            props.events.tooltip.clone().unwrap_or_default(),
        ),
        other => panic!("expected BarIconButton, got {other:?}"),
    };
    assert!(
        tooltip.contains("Click for switcher") && tooltip.contains("Right-click to cycle"),
        "tooltip should reflect panel click_action: {tooltip}"
    );

    // Left-click now opens panel.
    match &panel_press {
        Some(action_ref) => dispatch_action_ref(mgr, action_ref),
        None => panic!("expected on_press action in panel mode"),
    }
    bridge.with_state(|s| {
        assert!(matches!(
            s.ui_commands.last(),
            Some(UiCommand::TogglePanel { panel_id, .. }) if panel_id.as_deref() == Some(EXT_ID)
        ));
        assert!(
            s.compositor_calls.is_empty(),
            "left-click in panel mode must not cycle XKB"
        );
    });

    // Secondary-click now cycles!
    match &panel_secondary {
        Some(action_ref) => dispatch_action_ref(mgr, action_ref),
        None => panic!("expected on_secondary_press action in panel mode"),
    }
    bridge.with_state(|s| {
        assert!(
            s.compositor_calls
                .iter()
                .any(|(m, _)| m == "switch_keyboard_layout"),
            "secondary-click in panel mode must cycle layout"
        );
    });

    // Verify no synthetic "primary" key leaks: toggle without monitor -> render DP-1 open -> DP-1 closed clears panel_open.
    bridge.with_state(|s| s.toggle_panel_visible = Some(true));
    dispatch_action_ok(mgr, "toggle_panel", Value::Null);
    let _ = render_bar_some(mgr, &monitor_ctx("DP-1", false, true));
    let _ = render_bar_some(mgr, &monitor_ctx("DP-1", false, false));
    let st_after_close = ipc_ok(mgr, EXT_ID, "status", Vec::new());
    assert_eq!(
        st_after_close.get("panel_open").and_then(Value::as_bool),
        Some(false),
        "panel_open must clear cleanly when all real monitors report panel_open = false"
    );
}

fn enable_us_and_mozc(mgr: &mut ExtensionManager, bridge: &KeyboardMockBridge) {
    let _ = mgr.deliver_event(
        "fcitx5.changed",
        json!({
            "available": true,
            "active_im": "keyboard-us",
            "short_label": "US",
            "is_ime_active": false,
            "input_methods": [
                { "name": "keyboard-us", "layout": "us", "short_label": "US", "is_keyboard": true },
                { "name": "mozc", "layout": "", "short_label": "あ", "is_keyboard": false }
            ]
        }),
    );
    bridge.with_state(|s| {
        s.fcitx5_available = true;
        s.fcitx5_ims = vec![
            MockFcitx5Im::new("keyboard-us", "us", "US", true),
            MockFcitx5Im::new("mozc", "", "あ", false),
        ];
        s.apply_fcitx5_im("keyboard-us");
        s.compositor_calls.clear();
        s.fcitx5_calls.clear();
    });
}

fn check_fcitx_and_middle_click(
    mgr: &mut ExtensionManager,
    bridge: &KeyboardMockBridge,
    ctx: &MonitorCtx,
) {
    enable_us_and_mozc(mgr, bridge);
    config_changed_ok(mgr, json!({ "click_action": "cycle" }));
    let bar_fcitx = render_bar_some(mgr, ctx);
    let (fcitx_press, fcitx_middle) = match &bar_fcitx {
        ViewNode::BarIconButton { props, .. } => (
            props.events.on_press.clone(),
            props.events.on_middle_press.clone(),
        ),
        other => panic!("expected BarIconButton, got {other:?}"),
    };

    match &fcitx_press {
        Some(action_ref) => dispatch_action_ref(mgr, action_ref),
        None => panic!("expected on_press"),
    }
    bridge.with_state(|s| {
        assert!(
            s.fcitx5_calls.iter().any(|(m, _)| m == "cycle"),
            "left-click with multi-IM Fcitx5 must call fcitx5.cycle: {:?}",
            s.fcitx5_calls
        );
        assert!(
            s.compositor_calls.is_empty(),
            "left-click with multi-IM Fcitx5 must not cycle XKB"
        );
    });

    // Cycling switched Fcitx5 to mozc -> bar now displays "あ" with accent tint.
    match render_bar_some(mgr, ctx) {
        ViewNode::BarIconButton { label, color, .. } => {
            assert_eq!(label.as_deref(), Some("あ"));
            assert_eq!(color.as_deref(), Some("accent"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Middle-click cycles XKB directly.
    match &fcitx_middle {
        Some(action_ref) => dispatch_action_ref(mgr, action_ref),
        None => panic!("expected on_middle_press"),
    }
    bridge.with_state(|s| {
        assert!(
            s.compositor_calls
                .iter()
                .any(|(m, _)| m == "switch_keyboard_layout"),
            "middle-click must cycle XKB directly"
        );
    });
}
