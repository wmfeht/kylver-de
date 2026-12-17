// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn ipc_commands_and_strict_argument_validation() {
    let mut state = KeyboardMockState::multi_layout_us_de_fr();
    state.fcitx5_available = true;
    state.fcitx5_ims = vec![
        MockFcitx5Im::new("keyboard-us", "us", "US", true),
        MockFcitx5Im::new("mozc", "", "あ", false),
    ];
    state.apply_fcitx5_im("keyboard-us");

    let bridge = Arc::new(KeyboardMockBridge::new(state));
    let mut mgr = load_manager(bridge.clone());

    // 1. `status` works via both canonical ID and `"keyboard-layout"` alias.
    let st_main = ipc_ok(&mut mgr, EXT_ID, "status", Vec::new());
    let st_alias = ipc_ok(&mut mgr, IPC_ALIAS, "status", Vec::new());
    assert_eq!(st_main, st_alias);
    check_initial_status(&st_main);

    check_layout_arguments(&mut mgr, &bridge);

    check_im_arguments_and_cycle_targets(&mut mgr, &bridge);

    check_panel_commands(&mut mgr, &bridge);

    // 6. Unknown action returns `ok = false`.
    let unknown_res = ipc_ok(&mut mgr, EXT_ID, "nonexistent", Vec::new());
    assert_eq!(unknown_res.get("ok").and_then(Value::as_bool), Some(false));

    assert_zero_runtime_errors(&mgr);
}

fn check_initial_status(st_main: &Value) {
    assert_eq!(st_main.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(st_main.get("visible").and_then(Value::as_bool), Some(true));
    assert_eq!(st_main.get("label").and_then(Value::as_str), Some("US"));
    assert_eq!(
        st_main
            .get("xkb")
            .and_then(|x| x.get("layout_count"))
            .and_then(Value::as_u64),
        Some(3)
    );
    assert_eq!(
        st_main
            .get("fcitx5")
            .and_then(|f| f.get("im_count"))
            .and_then(Value::as_u64),
        Some(2)
    );
}

fn check_layout_arguments(mgr: &mut ExtensionManager, bridge: &KeyboardMockBridge) {
    // 2. `set_layout` accepts valid 0-based integers (numeric or string) and rejects invalid values strictly.
    bridge.with_state(|s| s.compositor_calls.clear());
    for bad in [
        vec![],
        vec![json!(-1)],
        vec![json!("-1")],
        vec![json!(1.5)],
        vec![json!("1.5")],
        vec![json!("de")],
        vec![json!("")],
        vec![json!(true)],
    ] {
        let res = ipc_ok(mgr, EXT_ID, "set_layout", bad.clone());
        assert_eq!(
            res.get("ok").and_then(Value::as_bool),
            Some(false),
            "invalid set_layout args {bad:?} must be rejected: {res:?}"
        );
    }
    bridge.with_state(|s| {
        assert!(
            s.compositor_calls.is_empty(),
            "rejected set_layout calls must not dispatch to compositor: {:?}",
            s.compositor_calls
        );
    });

    let set_num = ipc_ok(mgr, EXT_ID, "set_layout", vec![json!(2)]);
    assert_eq!(set_num.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(
        set_num.get("active_short_code").and_then(Value::as_str),
        Some("FR")
    );

    let set_str = ipc_ok(mgr, IPC_ALIAS, "set_layout", vec![json!("1")]);
    assert_eq!(set_str.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(
        set_str.get("active_short_code").and_then(Value::as_str),
        Some("DE")
    );

    bridge.with_state(|s| {
        assert!(
            s.compositor_calls
                .iter()
                .any(|(m, p)| m == "set_keyboard_layout" && *p == json!(2))
        );
        assert!(
            s.compositor_calls
                .iter()
                .any(|(m, p)| m == "set_keyboard_layout" && *p == json!(1))
        );
    });
}

fn check_im_arguments_and_cycle_targets(mgr: &mut ExtensionManager, bridge: &KeyboardMockBridge) {
    // 3. `set_im` accepts non-empty string and rejects empty/non-string without dispatching.
    bridge.with_state(|s| s.fcitx5_calls.clear());
    for bad_im in [vec![], vec![json!("")], vec![json!("   ")], vec![json!(42)]] {
        let res = ipc_ok(mgr, EXT_ID, "set_im", bad_im.clone());
        assert_eq!(
            res.get("ok").and_then(Value::as_bool),
            Some(false),
            "invalid set_im args {bad_im:?} must be rejected: {res:?}"
        );
    }
    bridge.with_state(|s| {
        assert!(
            s.fcitx5_calls.is_empty(),
            "rejected set_im calls must not dispatch to fcitx5"
        );
    });

    let set_im_res = ipc_ok(mgr, IPC_ALIAS, "set_im", vec![json!("mozc")]);
    assert_eq!(set_im_res.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(
        set_im_res.get("active_im").and_then(Value::as_str),
        Some("mozc")
    );
    assert_eq!(
        set_im_res.get("short_label").and_then(Value::as_str),
        Some("あ")
    );

    // 4. `cycle` cycles Fcitx5 when multi-IM available, and `"xkb"` targets XKB explicitly.
    let cycle_res = ipc_ok(mgr, EXT_ID, "cycle", Vec::new());
    assert_eq!(cycle_res.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(
        cycle_res.get("backend").and_then(Value::as_str),
        Some("fcitx5")
    );

    let cycle_xkb_res = ipc_ok(mgr, EXT_ID, "cycle", vec![json!("xkb")]);
    assert_eq!(cycle_xkb_res.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(
        cycle_xkb_res.get("backend").and_then(Value::as_str),
        Some("xkb")
    );
}

fn check_panel_commands(mgr: &mut ExtensionManager, bridge: &KeyboardMockBridge) {
    // 5. `open`, `close`, `toggle` dispatch expected UI commands and update `panel_open`.
    bridge.with_state(|s| {
        s.ui_commands.clear();
        s.open_panel_visible = Some(true);
        s.toggle_panel_visible = Some(false);
    });
    let open_res = ipc_ok(mgr, IPC_ALIAS, "open", vec![json!("DP-1")]);
    assert_eq!(open_res.get("visible").and_then(Value::as_bool), Some(true));

    let toggle_res = ipc_ok(mgr, IPC_ALIAS, "toggle", vec![json!("DP-1")]);
    assert_eq!(
        toggle_res.get("visible").and_then(Value::as_bool),
        Some(false)
    );

    let close_res = ipc_ok(mgr, EXT_ID, "close", Vec::new());
    assert_eq!(
        close_res.get("visible").and_then(Value::as_bool),
        Some(false)
    );

    bridge.with_state(|s| {
        assert!(matches!(
            s.ui_commands.first(),
            Some(UiCommand::OpenPanel { panel_id, monitor })
                if panel_id.as_deref() == Some(EXT_ID) && monitor.as_deref() == Some("DP-1")
        ));
        assert!(matches!(
            s.ui_commands.get(1),
            Some(UiCommand::TogglePanel { panel_id, monitor })
                if panel_id.as_deref() == Some(EXT_ID) && monitor.as_deref() == Some("DP-1")
        ));
        assert!(matches!(
            s.ui_commands.get(2),
            Some(UiCommand::ClosePanel { panel_id }) if panel_id.as_deref() == Some(EXT_ID)
        ));
    });
}
#[test]
fn panel_commands_do_not_mutate_state_on_host_error_or_ok_false() {
    let bridge = Arc::new(KeyboardMockBridge::new(
        KeyboardMockState::multi_layout_us_de_fr(),
    ));
    let mut mgr = load_manager(bridge.clone());

    check_failed_open(&mut mgr, &bridge);

    // 3. Open cleanly on DP-1 so `panel_open == true` and `panel_open_by_monitor["DP-1"] == true`.
    bridge.with_state(|s| {
        s.ui_command_mode = UiCommandMode::Normal;
        s.open_panel_visible = Some(true);
    });
    let open_ok = ipc_ok(&mut mgr, EXT_ID, "open", vec![json!("DP-1")]);
    assert_eq!(open_ok.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(open_ok.get("visible").and_then(Value::as_bool), Some(true));

    check_failed_close(&mut mgr, &bridge);

    // 6. Normal close succeeds and flips `panel_open` to false.
    bridge.with_state(|s| {
        s.ui_command_mode = UiCommandMode::Normal;
    });
    let close_ok = ipc_ok(&mut mgr, EXT_ID, "close", Vec::new());
    assert_eq!(close_ok.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(
        close_ok.get("visible").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(close_ok.get("open").and_then(Value::as_bool), Some(false));

    assert_zero_runtime_errors(&mgr);
}

fn check_failed_open(mgr: &mut ExtensionManager, bridge: &KeyboardMockBridge) {
    // 1. While closed, host errors on open/toggle leave `panel_open == false` and return `ok = false`.
    bridge.with_state(|s| {
        s.ui_command_mode = UiCommandMode::HostErr("panel host unavailable".to_owned());
    });
    let open_err = ipc_ok(mgr, EXT_ID, "open", vec![json!("DP-1")]);
    assert_eq!(open_err.get("ok").and_then(Value::as_bool), Some(false));
    assert_eq!(
        open_err.get("visible").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(open_err.get("open").and_then(Value::as_bool), Some(false));

    let toggle_err = ipc_ok(mgr, EXT_ID, "toggle", vec![json!("DP-1")]);
    assert_eq!(toggle_err.get("ok").and_then(Value::as_bool), Some(false));
    assert_eq!(
        toggle_err.get("visible").and_then(Value::as_bool),
        Some(false)
    );

    dispatch_action_ok(mgr, "toggle_panel", json!({ "monitor": "DP-1" }));
    let st_after_err = ipc_ok(mgr, EXT_ID, "status", Vec::new());
    assert_eq!(
        st_after_err.get("panel_open").and_then(Value::as_bool),
        Some(false)
    );

    // 2. While closed, `{ ok: false }` on open/toggle leaves `panel_open == false` and returns `ok = false`.
    bridge.with_state(|s| {
        s.ui_command_mode = UiCommandMode::OkFalse;
    });
    let open_false = ipc_ok(mgr, EXT_ID, "open", vec![json!("DP-1")]);
    assert_eq!(open_false.get("ok").and_then(Value::as_bool), Some(false));
    assert_eq!(
        open_false.get("visible").and_then(Value::as_bool),
        Some(false)
    );

    let toggle_false = ipc_ok(mgr, EXT_ID, "toggle", vec![json!("DP-1")]);
    assert_eq!(toggle_false.get("ok").and_then(Value::as_bool), Some(false));
    assert_eq!(
        toggle_false.get("visible").and_then(Value::as_bool),
        Some(false)
    );
}

fn check_failed_close(mgr: &mut ExtensionManager, bridge: &KeyboardMockBridge) {
    // 4. Host error on `close` and `toggle` leaves `panel_open == true` AND preserves DP-1 monitor tracking.
    bridge.with_state(|s| {
        s.ui_command_mode = UiCommandMode::HostErr("close failed".to_owned());
    });
    let close_err = ipc_ok(mgr, EXT_ID, "close", Vec::new());
    assert_eq!(close_err.get("ok").and_then(Value::as_bool), Some(false));
    assert_eq!(
        close_err.get("visible").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(close_err.get("open").and_then(Value::as_bool), Some(true));

    let toggle_close_err = ipc_ok(mgr, EXT_ID, "toggle", vec![json!("DP-1")]);
    assert_eq!(
        toggle_close_err.get("ok").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        toggle_close_err.get("visible").and_then(Value::as_bool),
        Some(true)
    );

    // Rendering DP-2 with panel_open = false must still keep panel_open == true (DP-1 entry intact).
    let _ = render_bar_some(mgr, &monitor_ctx("DP-2", false, false));
    let st_still_open = ipc_ok(mgr, EXT_ID, "status", Vec::new());
    assert_eq!(
        st_still_open.get("panel_open").and_then(Value::as_bool),
        Some(true),
        "failed close/toggle must not wipe panel_open_by_monitor[DP-1]"
    );

    // 5. `{ ok: false }` on `close` and `toggle` also leaves `panel_open == true` and DP-1 tracking intact.
    bridge.with_state(|s| {
        s.ui_command_mode = UiCommandMode::OkFalse;
    });
    let close_false = ipc_ok(mgr, EXT_ID, "close", Vec::new());
    assert_eq!(close_false.get("ok").and_then(Value::as_bool), Some(false));
    assert_eq!(
        close_false.get("visible").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(close_false.get("open").and_then(Value::as_bool), Some(true));

    let toggle_close_false = ipc_ok(mgr, EXT_ID, "toggle", vec![json!("DP-1")]);
    assert_eq!(
        toggle_close_false.get("ok").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        toggle_close_false.get("visible").and_then(Value::as_bool),
        Some(true)
    );

    let _ = render_bar_some(mgr, &monitor_ctx("DP-2", false, false));
    let st_still_open_2 = ipc_ok(mgr, EXT_ID, "status", Vec::new());
    assert_eq!(
        st_still_open_2.get("panel_open").and_then(Value::as_bool),
        Some(true)
    );
}
