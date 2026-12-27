// SPDX-License-Identifier: MIT

use super::*;

fn seed_input_snapshot(hub: &ServiceHub) {
    use kylver_protocol::ipc::{
        CompositorSnapshot, CursorSnapshot, InputDeviceSummary, InputSnapshot, XkbLayoutEntry,
    };
    let initial_comp = CompositorSnapshot {
        outputs: vec![kylver_protocol::ipc::OutputSummary {
            name: "DP-1".to_owned(),
            focused: true,
            active_workspace: 1,
            ..kylver_protocol::ipc::OutputSummary::default()
        }],
        input: InputSnapshot {
            keyboard: KeyboardLayoutSnapshot {
                active_index: 0,
                active_name: "English (US)".to_owned(),
                active_short_code: "US".to_owned(),
                layouts: vec![
                    XkbLayoutEntry {
                        index: 0,
                        code: "us".to_owned(),
                        variant: String::new(),
                        name: "English (US)".to_owned(),
                        short_code: "US".to_owned(),
                    },
                    XkbLayoutEntry {
                        index: 1,
                        code: "de".to_owned(),
                        variant: "nodeadkeys".to_owned(),
                        name: "German (no dead keys)".to_owned(),
                        short_code: "DE".to_owned(),
                    },
                ],
                model: "pc105".to_owned(),
                options: "grp:win_space_toggle".to_owned(),
                repeat_delay: 400,
                repeat_rate: 30,
            },
            cursor: CursorSnapshot {
                theme: "Adwaita".to_owned(),
                size: 24,
            },
            devices: vec![InputDeviceSummary {
                sysname: "event3".to_owned(),
                name: "AT Translated Set 2 keyboard".to_owned(),
                kind: "keyboard".to_owned(),
                vendor_id: 0x0001,
                product_id: 0x0001,
                tap_supported: false,
                natural_scroll_supported: false,
                mapped_output: None,
            }],
        },
        ..CompositorSnapshot::default()
    };
    hub.update_compositor_snapshot(initial_comp);
}

fn write_keyboard_extension(tmp: &TempDir) {
    let ext_dir = tmp.path().join("test.kbd");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.kbd"
name = "Keyboard Layout Test"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["compositor", "ipc"]
"#,
    )
    .expect("manifest");
    std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local M = {}
function M.init()
    return {}
end
function M.on_ipc(_state, action, args)
    if action == "input_snapshot" then
        return shell.compositor.input_snapshot()
    elseif action == "snapshot" then
        return shell.compositor.snapshot()
    elseif action == "switch_default" then
        return shell.compositor.switch_keyboard_layout()
    elseif action == "switch_prev" then
        return shell.compositor.switch_keyboard_layout(-1)
    elseif action == "switch_table" then
        return shell.compositor.switch_keyboard_layout({ delta = 2 })
    elseif action == "switch_bad_str" then
        local ok, err = pcall(function() return shell.compositor.switch_keyboard_layout("next") end)
        return { ok = ok, err = tostring(err) }
    elseif action == "switch_bad_frac" then
        local ok, err = pcall(function() return shell.compositor.switch_keyboard_layout(1.5) end)
        return { ok = ok, err = tostring(err) }
    elseif action == "switch_bad_nan" then
        local ok, err = pcall(function() return shell.compositor.switch_keyboard_layout(0 / 0) end)
        return { ok = ok, err = tostring(err) }
    elseif action == "switch_bad_inf" then
        local ok, err = pcall(function() return shell.compositor.switch_keyboard_layout(math.huge) end)
        return { ok = ok, err = tostring(err) }
    elseif action == "set_index" then
        return shell.compositor.set_keyboard_layout(args[1])
    elseif action == "set_index_table" then
        return shell.compositor.set_keyboard_layout({ index = 1 })
    elseif action == "set_bad_neg" then
        local ok, err = pcall(function() return shell.compositor.set_keyboard_layout(-1) end)
        return { ok = ok, err = tostring(err) }
    elseif action == "set_bad_nan" then
        local ok, err = pcall(function() return shell.compositor.set_keyboard_layout(0 / 0) end)
        return { ok = ok, err = tostring(err) }
    end
    return nil
end
return M
"#,
        )
        .expect("script");
}

fn check_keyboard_codes(input_snap: &Value) {
    assert_eq!(input_snap["keyboard"]["active_short_code"], json!("US"));
    assert_eq!(input_snap["keyboard"]["layouts"][1]["code"], json!("de"));
}

fn check_input_snapshot(mgr: &mut ExtensionManager) {
    // 1. input_snapshot returns serialized CompositorSnapshot.input cleanly.
    let input_snap = mgr
        .on_ipc("test.kbd", "input_snapshot", Vec::new())
        .expect("input_snapshot");
    check_keyboard_codes(&input_snap);

    assert_eq!(input_snap["cursor"]["theme"], json!("Adwaita"));
    assert_eq!(input_snap["devices"][0]["sysname"], json!("event3"));

    let full_snap = mgr
        .on_ipc("test.kbd", "snapshot", Vec::new())
        .expect("snapshot");
    assert_eq!(full_snap["input"]["keyboard"]["active_index"], json!(0));
}

fn check_switch_layout(mgr: &mut ExtensionManager, rx: &mpsc::Receiver<ShellAction>) {
    // 2. switch_keyboard_layout default (+1), explicit (-1), and table ({ delta = 2 }).
    let res_def = mgr
        .on_ipc("test.kbd", "switch_default", Vec::new())
        .expect("switch_default");
    assert_eq!(res_def, json!({ "ok": true, "delta": 1 }));
    assert_eq!(
        rx.try_recv().expect("action 1"),
        ShellAction::SwitchKeyboardLayout(1)
    );

    let res_prev = mgr
        .on_ipc("test.kbd", "switch_prev", Vec::new())
        .expect("switch_prev");
    assert_eq!(res_prev, json!({ "ok": true, "delta": -1 }));
    assert_eq!(
        rx.try_recv().expect("action 2"),
        ShellAction::SwitchKeyboardLayout(-1)
    );

    let res_tbl = mgr
        .on_ipc("test.kbd", "switch_table", Vec::new())
        .expect("switch_table");
    assert_eq!(res_tbl, json!({ "ok": true, "delta": 2 }));
    assert_eq!(
        rx.try_recv().expect("action 3"),
        ShellAction::SwitchKeyboardLayout(2)
    );
}

fn check_invalid_switch(
    mgr: &mut ExtensionManager,
    bridge_arc: &RealHostBridge,
    rx: &mpsc::Receiver<ShellAction>,
) {
    // 3. Invalid switch_keyboard_layout arguments are rejected without dispatching actions.
    for bad in [
        "switch_bad_str",
        "switch_bad_frac",
        "switch_bad_nan",
        "switch_bad_inf",
    ] {
        let outcome = mgr
            .on_ipc("test.kbd", bad, Vec::new())
            .expect("pcall wrapper");
        assert_eq!(
            outcome["ok"],
            json!(false),
            "{bad} must fail validation, got {outcome}"
        );
    }
    assert!(
        bridge_arc
            .compositor_call(
                "test.kbd",
                "switch_keyboard_layout",
                json!(3_000_000_000_i64)
            )
            .is_err()
    );
    assert!(
        bridge_arc
            .compositor_call("test.kbd", "switch_keyboard_layout", json!({ "other": 1 }))
            .is_err()
    );
    assert!(rx.try_recv().is_err(), "invalid calls must not dispatch");
}

fn check_set_layout(mgr: &mut ExtensionManager, rx: &mpsc::Receiver<ShellAction>) {
    // 4. set_keyboard_layout positional & table forms dispatch SetKeyboardLayoutIndex.
    let res_idx = mgr
        .on_ipc("test.kbd", "set_index", vec![json!(1)])
        .expect("set_index");
    assert_eq!(res_idx, json!({ "ok": true, "index": 1 }));
    assert_eq!(
        rx.try_recv().expect("action 4"),
        ShellAction::SetKeyboardLayoutIndex(1)
    );

    let res_idx_tbl = mgr
        .on_ipc("test.kbd", "set_index_table", Vec::new())
        .expect("set_index_table");
    assert_eq!(res_idx_tbl, json!({ "ok": true, "index": 1 }));
    assert_eq!(
        rx.try_recv().expect("action 5"),
        ShellAction::SetKeyboardLayoutIndex(1)
    );
}

fn check_invalid_indices(bridge_arc: &RealHostBridge) {
    assert!(
        bridge_arc
            .compositor_call("test.kbd", "set_keyboard_layout", Value::Null)
            .is_err()
    );
    assert!(
        bridge_arc
            .compositor_call("test.kbd", "set_keyboard_layout", json!(-2))
            .is_err()
    );
    assert!(
        bridge_arc
            .compositor_call("test.kbd", "set_keyboard_layout", json!(5_000_000_000_u64))
            .is_err()
    );
}

fn check_invalid_set_layout(
    mgr: &mut ExtensionManager,
    bridge_arc: &RealHostBridge,
    rx: &mpsc::Receiver<ShellAction>,
) {
    // 5. Invalid set_keyboard_layout arguments are rejected cleanly.
    for bad in ["set_bad_neg", "set_bad_nan"] {
        let outcome = mgr
            .on_ipc("test.kbd", bad, Vec::new())
            .expect("pcall wrapper");
        assert_eq!(
            outcome["ok"],
            json!(false),
            "{bad} must fail validation, got {outcome}"
        );
    }
    check_invalid_indices(bridge_arc);

    assert!(
        rx.try_recv().is_err(),
        "invalid set_keyboard_layout must not dispatch"
    );
}

#[test]
fn compositor_keyboard_layout_bridge_and_input_snapshot() {
    let (bridge, hub, rx) = make_bridge();
    seed_input_snapshot(&hub);

    let tmp = TempDir::new().expect("tempdir");
    write_keyboard_extension(&tmp);

    let bridge_arc = Arc::new(bridge);
    let mut mgr = ExtensionManager::with_dirs(
        Arc::clone(&bridge_arc) as Arc<dyn HostBridge>,
        Some(tmp.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    check_input_snapshot(&mut mgr);

    check_switch_layout(&mut mgr, &rx);

    check_invalid_switch(&mut mgr, &bridge_arc, &rx);

    check_set_layout(&mut mgr, &rx);

    check_invalid_set_layout(&mut mgr, &bridge_arc, &rx);

    hub.stop();
}

#[test]
fn compositor_snapshot_domain_json_includes_keyboard_locks() {
    let hub = ServiceHub::offline();
    hub.update_compositor_snapshot(kylver_protocol::ipc::CompositorSnapshot {
        keyboard_locks: kylver_protocol::ipc::KeyboardLockState {
            caps_lock: true,
            num_lock: false,
        },
        ..kylver_protocol::ipc::CompositorSnapshot::default()
    });
    let snap = hub.snapshot();
    let Ok(json) = snapshot_domain_to_json(&snap, ServiceDomain::Compositor) else {
        panic!("snapshot_domain_to_json(ServiceDomain::Compositor) must succeed");
    };
    assert_eq!(
        json["keyboard_locks"],
        json!({
            "caps_lock": true,
            "num_lock": false,
        })
    );
    hub.stop();
}

#[test]
fn resolve_modal_xkb_layout_falls_back_through_layouts_then_us() {
    use kylver_protocol::ipc::{KeyboardLayoutSnapshot, XkbLayoutEntry};

    let layout = |index, short_code: &str| XkbLayoutEntry {
        index,
        name: format!("Layout {short_code}"),
        code: short_code.to_ascii_lowercase(),
        variant: String::new(),
        short_code: short_code.to_owned(),
    };

    let explicit = KeyboardLayoutSnapshot {
        active_index: 1,
        active_name: "German".to_owned(),
        active_short_code: " FR ".to_owned(),
        layouts: vec![layout(0, "US"), layout(1, "DE")],
        ..KeyboardLayoutSnapshot::default()
    };
    assert_eq!(crate::resolve_modal_xkb_layout(&explicit), "FR");

    let by_index = KeyboardLayoutSnapshot {
        active_index: 1,
        active_name: "German".to_owned(),
        active_short_code: "   ".to_owned(),
        layouts: vec![layout(0, "US"), layout(1, "DE")],
        ..KeyboardLayoutSnapshot::default()
    };
    assert_eq!(crate::resolve_modal_xkb_layout(&by_index), "DE");

    let by_pos = KeyboardLayoutSnapshot {
        active_index: 1,
        active_name: "German".to_owned(),
        active_short_code: String::new(),
        layouts: vec![layout(10, "US"), layout(20, "DE")],
        ..KeyboardLayoutSnapshot::default()
    };
    assert_eq!(crate::resolve_modal_xkb_layout(&by_pos), "DE");

    let empty = KeyboardLayoutSnapshot {
        active_index: 0,
        active_name: String::new(),
        active_short_code: String::new(),
        layouts: vec![layout(0, "  ")],
        ..KeyboardLayoutSnapshot::default()
    };
    assert_eq!(crate::resolve_modal_xkb_layout(&empty), "US");
}
