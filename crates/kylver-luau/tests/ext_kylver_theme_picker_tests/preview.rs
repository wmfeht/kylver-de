// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn live_preview_on_navigate_space_toggle_and_revert_on_escape_and_outside_click() {
    let bridge = Arc::new(ThemeMockBridge::new(default_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    // 1. live_preview_on_navigate = true (default): stepping triggers preview_colors(slug)
    open_theme_picker(&mut mgr, &ctx);
    bridge.clear_records();

    press(&mut mgr, "ArrowRight");
    assert_eq!(
        bridge.theme_calls("preview_colors"),
        vec![json!("everforest-light")]
    );
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["preview_active"],
        json!(true)
    );

    // Escape reverts via preview_colors(null) and closes modal with reason "escape"
    bridge.clear_records();
    press(&mut mgr, "Escape");
    assert_eq!(bridge.theme_calls("preview_colors"), vec![Value::Null]);
    assert_closed(&bridge, "escape");

    // 2. Outside-click close: host calls on_modal_close(_, "outside_click") -> MUST revert!
    open_theme_picker(&mut mgr, &ctx);
    press(&mut mgr, "ArrowRight");
    bridge.clear_records();

    mgr.on_modal_close("kylver.theme-picker", "outside_click");
    assert_eq!(
        bridge.theme_calls("preview_colors"),
        vec![Value::Null],
        "on_close(outside_click) must ALWAYS call preview_colors(nil) when preview_active"
    );
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["preview_active"],
        json!(false)
    );

    // 3. live_preview_on_navigate = false: stepping does NOT auto-preview, Space toggles preview
    if let Err(err) = mgr.on_config_changed(
        "kylver.theme-picker",
        json!({ "diffuse_backdrop": false, "live_preview_on_navigate": false }),
    ) {
        panic!("on_config_changed failed: {err}");
    }
    open_theme_picker(&mut mgr, &ctx);
    bridge.clear_records();

    press(&mut mgr, "ArrowRight");
    assert!(
        bridge.theme_calls("preview_colors").is_empty(),
        "stepping with live_preview_on_navigate=false must not auto-preview"
    );

    // Space toggles live preview ON
    press(&mut mgr, "Space");
    assert_eq!(
        bridge.theme_calls("preview_colors"),
        vec![json!("everforest-light")]
    );

    // Space again toggles live preview OFF (reverts)
    bridge.clear_records();
    press(&mut mgr, "Space");
    assert_eq!(bridge.theme_calls("preview_colors"), vec![Value::Null]);

    // Diffuse backdrop setting disabled hides the ambient halo
    let tree = render_theme_modal(&mut mgr, &ctx);
    assert!(find_node_by_key(&tree, "theme-carousel-diffuse-backdrop").is_none());
}

#[test]
fn enter_commits_without_revert_and_shift_enter_applies_and_keeps_open() {
    let bridge = Arc::new(ThemeMockBridge::new(default_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    // Step to everforest-light (live preview activates), then press Enter to commit
    open_theme_picker(&mut mgr, &ctx);
    press(&mut mgr, "ArrowRight");
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["preview_active"],
        json!(true)
    );
    bridge.clear_records();

    press(&mut mgr, "Enter");
    assert_eq!(bridge.theme_calls("apply"), vec![json!("everforest-light")]);
    assert_closed(&bridge, "apply");

    // Subsequent host on_close("apply") MUST NOT revert preview colors!
    mgr.on_modal_close("kylver.theme-picker", "apply");
    assert!(
        bridge.theme_calls("preview_colors").is_empty(),
        "Enter commit + on_close('apply') must NEVER call preview_colors(nil)"
    );

    // Shift+Enter applies theme and keeps the modal open
    open_theme_picker(&mut mgr, &ctx);
    press(&mut mgr, "ArrowRight");
    bridge.clear_records();

    shift_enter(&mut mgr);
    assert_eq!(bridge.theme_calls("apply"), vec![json!("catppuccin-mocha")]);
    assert!(
        bridge.ui_commands().is_empty(),
        "Shift+Enter must keep modal open without CloseModal"
    );
    assert_eq!(ipc_status(&mut mgr, "theme-picker")["opened"], json!(true));
    let tree = render_theme_modal(&mut mgr, &ctx);
    assert!(
        find_node_by_key(&tree, "theme-active-badge:catppuccin-mocha").is_some(),
        "active checkmark must reflect newly applied theme while kept open"
    );
}

fn shift_enter(mgr: &mut ExtensionManager) {
    assert!(mgr.on_modal_key(
        "kylver.theme-picker",
        json!({ "key": "Enter", "shift": true })
    ));
}

#[test]
fn failed_apply_preserves_preview_and_active_badge_for_clean_revert() {
    let bridge = Arc::new(ThemeMockBridge::new(default_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    // Case 1: apply returns Err -> keeps modal open, keeps preview_active=true, keeps active badge on tokyo-night
    open_theme_picker(&mut mgr, &ctx);
    press(&mut mgr, "ArrowRight");
    assert_selected(&mut mgr, "everforest-light");
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["preview_active"],
        json!(true)
    );

    bridge.set_apply_outcome(MockOutcome::Error("theme write failed".to_owned()));
    bridge.clear_records();
    press(&mut mgr, "Enter");

    assert_everforest_preview(&ipc_status(&mut mgr, "theme-picker"));
    assert!(
        bridge.ui_commands().is_empty(),
        "failed apply must not close modal"
    );
    assert_tokyo_night_active(&render_theme_modal(&mut mgr, &ctx));

    // Subsequent Escape MUST revert preview cleanly!
    bridge.clear_records();
    press(&mut mgr, "Escape");
    assert_eq!(
        bridge.theme_calls("preview_colors"),
        vec![Value::Null],
        "Escape after failed apply must revert live preview"
    );

    // Case 2: apply returns { ok = false } -> keeps preview_active=true so on_close reverts cleanly
    open_theme_picker(&mut mgr, &ctx);
    press(&mut mgr, "ArrowRight");
    bridge.set_apply_outcome(MockOutcome::FailTable);
    bridge.clear_records();
    shift_enter(&mut mgr);

    assert_everforest_preview(&ipc_status(&mut mgr, "theme-picker"));
    assert!(bridge.ui_commands().is_empty());
    assert_tokyo_night_active(&render_theme_modal(&mut mgr, &ctx));

    bridge.clear_records();
    mgr.on_modal_close("kylver.theme-picker", "outside_click");
    assert_eq!(
        bridge.theme_calls("preview_colors"),
        vec![Value::Null],
        "on_close after failed apply must revert live preview"
    );
}

fn assert_everforest_preview(status: &Value) {
    assert_eq!(status["opened"], json!(true));
    assert_eq!(status["preview_active"], json!(true));
    assert_eq!(status["preview_slug"], json!("everforest-light"));
}

fn assert_tokyo_night_active(tree: &ViewNode) {
    assert!(find_node_by_key(tree, "theme-active-badge:tokyo-night").is_some());
    assert!(find_node_by_key(tree, "theme-active-badge:everforest-light").is_none());
}

fn step_without_preview(mgr: &mut ExtensionManager) {
    press(mgr, "ArrowRight");
    assert_eq!(
        ipc_status(mgr, "theme-picker")["preview_active"],
        json!(false)
    );
    assert!(ipc_status(mgr, "theme-picker")["preview_slug"].is_null());
}

#[test]
fn failed_preview_does_not_mark_preview_active_and_reopen_reverts_lingering_preview() {
    let bridge = Arc::new(ThemeMockBridge::new(default_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    // 1. Failed preview_colors (Err and { ok = false }) must NOT set preview_active = true
    open_theme_picker(&mut mgr, &ctx);
    bridge.set_preview_outcome(MockOutcome::Error("preview unavailable".to_owned()));
    step_without_preview(&mut mgr);

    bridge.set_preview_outcome(MockOutcome::FailTable);
    step_without_preview(&mut mgr);

    // 2. Defensively revert lingering preview on on_open re-entry without prior on_close
    bridge.set_preview_outcome(MockOutcome::Default);
    press(&mut mgr, "ArrowRight");
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["preview_active"],
        json!(true)
    );

    bridge.clear_records();
    open_theme_picker(&mut mgr, &ctx);
    assert_eq!(
        bridge.theme_calls("preview_colors"),
        vec![Value::Null],
        "on_open re-entry must defensively revert any lingering preview"
    );
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["preview_active"],
        json!(false)
    );
}
