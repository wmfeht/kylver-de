// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn clock_calendar_panel_world_clocks_navigation_and_ipc() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    bridge.lock_state().configs.insert(
        "kylver.clock".to_owned(),
        json!({
            "world_clocks": ["UTC", "Asia/Tokyo", "America/New_York"],
            "show_iso_weeks": true,
            "show_year_progress": true
        }),
    );

    let mut mgr = bundled_manager(bridge.clone());
    assert!(mgr.discover_and_load().is_empty());
    assert_world_clocks(&mut mgr);

    mgr.dispatch_action("kylver.clock", "next_month", Value::Null)
        .expect("next_month");
    mgr.dispatch_action("kylver.clock", "prev_month", Value::Null)
        .expect("prev_month");
    mgr.dispatch_action("kylver.clock", "toggle_week_start", Value::Null)
        .expect("toggle_week_start");
    mgr.dispatch_action("kylver.clock", "jump_today", Value::Null)
        .expect("jump_today");
    mgr.dispatch_action("kylver.clock", "panel_key", json!({ "key": "ArrowRight" }))
        .expect("panel_key");

    let ipc_res = mgr
        .on_ipc("kylver.clock", "status", Vec::new())
        .expect("clock ipc status");
    assert!(ipc_res.is_object());
    assert_eq!(
        mgr.diagnostics("kylver.clock").expect("clock diag").errors,
        0
    );
}

fn assert_world_clocks(mgr: &mut ExtensionManager) {
    let panel_ctx = default_test_panel_ctx("kylver.clock");
    let panel = mgr
        .render_panel("kylver.clock", &panel_ctx)
        .expect("kylver.clock must render calendar panel");
    assert_not_error_badge("kylver.clock", &panel);
    let texts = texts_in(&panel);
    assert!(
        texts.iter().any(|t| t.contains("December"))
            && texts.iter().any(|t| t.contains("Tokyo"))
            && texts.iter().any(|t| t.contains("New York")),
        "expected calendar month + world clocks in clock panel, got {texts:?}"
    );
}

#[test]
fn keyboard_layout_and_indicators_lifecycle_xkb_fcitx5_stay_awake_night_light_caps_lock() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(bridge.clone());
    assert!(mgr.discover_and_load().is_empty());

    let mon_ctx = default_test_monitor_ctx(false);
    assert_keyboard_layouts(&mut mgr, &mon_ctx);
    select_input_methods(&mut mgr, &bridge);
    activate_indicators(&mut mgr, &bridge, &mon_ctx);

    let widget = mgr
        .render_bar("kylver.stay-awake", &mon_ctx)
        .expect("Stay Awake");
    assert!(
        matches!(widget, ViewNode::BarIconButton { active: true, ref color, .. } if color.as_deref() == Some("accent"))
    );
    mgr.dispatch_action("kylver.stay-awake", "toggle", Value::Null)
        .expect("toggle Stay Awake");
    assert!(!bridge.lock_state().stay_awake);

    let ind_ipc = mgr
        .on_ipc("kylver.indicators", "status", Vec::new())
        .expect("indicators ipc status");
    assert!(ind_ipc.is_object());

    assert_eq!(
        mgr.diagnostics("kylver.keyboard-layout")
            .expect("kbd diag")
            .errors,
        0
    );
    assert_eq!(
        mgr.diagnostics("kylver.indicators")
            .expect("ind diag")
            .errors,
        0
    );
}

fn assert_keyboard_layouts(mgr: &mut ExtensionManager, mon_ctx: &MonitorCtx) {
    let kbd_panel_ctx = default_test_panel_ctx("kylver.keyboard-layout");

    // 1. kylver.keyboard-layout: bar renders active layout code, panel lists XKB + Fcitx5 IMs.
    let kbd_bar = mgr
        .render_bar("kylver.keyboard-layout", mon_ctx)
        .expect("kylver.keyboard-layout must render when >= 2 layouts exist");
    assert_not_error_badge("kylver.keyboard-layout", &kbd_bar);
    let kbd_bar_texts = texts_in(&kbd_bar);
    assert!(
        kbd_bar_texts.contains(&"US"),
        "expected US layout badge, got {kbd_bar_texts:?}"
    );

    let kbd_panel = mgr
        .render_panel("kylver.keyboard-layout", &kbd_panel_ctx)
        .expect("kylver.keyboard-layout panel");
    assert_not_error_badge("kylver.keyboard-layout", &kbd_panel);
    let kbd_panel_texts = texts_in(&kbd_panel);
    assert!(
        kbd_panel_texts.iter().any(|t| t.contains("English (US)"))
            && kbd_panel_texts.iter().any(|t| t.contains("German")),
        "expected XKB layouts in keyboard-layout panel, got {kbd_panel_texts:?}"
    );
}

fn select_input_methods(mgr: &mut ExtensionManager, bridge: &RealisticMockHostBridge) {
    mgr.dispatch_action(
        "kylver.keyboard-layout",
        "select_xkb_layout",
        json!({ "index": 1 }),
    )
    .expect("select_xkb_layout DE");
    assert_eq!(bridge.lock_state().xkb_active_index, 1);

    mgr.dispatch_action(
        "kylver.keyboard-layout",
        "select_fcitx5_im",
        json!({ "name": "mozc" }),
    )
    .expect("select_fcitx5_im mozc");
    assert_eq!(bridge.lock_state().fcitx5_active_im, "mozc");

    let kbd_ipc = mgr
        .on_ipc("kylver.keyboard-layout", "status", Vec::new())
        .expect("keyboard-layout ipc status");
    assert!(kbd_ipc.is_object());
}

fn activate_indicators(
    mgr: &mut ExtensionManager,
    bridge: &RealisticMockHostBridge,
    mon_ctx: &MonitorCtx,
) {
    // 2. kylver.indicators: idle returns None (zero bar width when nothing is active).
    assert!(
        mgr.render_bar("kylver.indicators", mon_ctx).is_none(),
        "kylver.indicators must auto-hide when all indicators are inactive"
    );

    // Activate Stay Awake, Night Light, DND, and Caps Lock via events -> pills render cleanly.
    {
        let mut s = bridge.lock_state();
        s.stay_awake = true;
        s.night_light_enabled = true;
        s.caps_lock = true;
        s.dnd = true;
    }
    let idle_snap = bridge.lock_state().idle_snapshot();
    let comp_snap = bridge.lock_state().compositor_snapshot();
    let _ = mgr.deliver_event("idle.changed", idle_snap);
    let _ = mgr.deliver_event("compositor.changed", comp_snap);
    let _ = mgr.deliver_event("notifications.changed", json!({ "dnd": true }));

    let ind_bar = mgr
        .render_bar("kylver.indicators", mon_ctx)
        .expect("kylver.indicators must render active indicator pills");
    assert_not_error_badge("kylver.indicators", &ind_bar);
    assert!(count_nodes(&ind_bar) >= 5);
}
