// SPDX-License-Identifier: MIT

use super::*;

fn write_input_profile(tmp_home: &TempDir) {
    let fcitx5_dir = tmp_home.path().join("config/fcitx5");
    std::fs::create_dir_all(&fcitx5_dir).expect("mkdir fcitx5");
    std::fs::write(
        fcitx5_dir.join("profile"),
        r#"
[Groups/0]
Name=Default
Default Layout=us
DefaultIM=mozc

[Groups/0/Items/0]
Name=keyboard-us
Layout=

[Groups/0/Items/1]
Name=mozc
Layout=

[Groups/0/Items/2]
Name=hangul
Layout=

[GroupOrder]
0=Default
"#,
    )
    .expect("write profile");
}

fn write_input_extension(ext_root: &TempDir) {
    let ext_dir = ext_root.path().join("test.fcitx5");
    std::fs::create_dir_all(&ext_dir).expect("mkdir ext");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.fcitx5"
name = "Fcitx5 Test"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["fcitx5", "ipc"]
"#,
    )
    .expect("manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local M = {}
function M.init()
    shell.fcitx5.on_change()
    return { changes = 0, last_im = "" }
end
function M.on_event(state, topic, payload)
    if topic == "fcitx5.changed" then
        state.changes += 1
        state.last_im = payload.active_im or ""
        return true
    end
    return false
end
function M.on_ipc(state, action, args)
    if action == "status" then
        return shell.fcitx5.status()
    elseif action == "cycle" then
        return shell.fcitx5.cycle()
    elseif action == "toggle" then
        return shell.fcitx5.toggle()
    elseif action == "set_current_im" then
        return shell.fcitx5.set_current_im(args[1])
    elseif action == "set_current_im_try" then
        local ok, err = pcall(function() return shell.fcitx5.set_current_im(args[1]) end)
        return { ok = ok, err = tostring(err) }
    elseif action == "stats" then
        return { changes = state.changes, last_im = state.last_im }
    end
    return nil
end
return M
"#,
    )
    .expect("script");
}

fn check_initial_ime(st: &Value) {
    assert_eq!(st["available"], json!(true));
    assert_eq!(st["active_im"], json!("mozc"));
    assert_eq!(st["short_label"], json!("あ"));
    assert_eq!(st["is_ime_active"], json!(true));
}

fn check_toggle_and_cycle(ext_mgr: &Mutex<ExtensionManager>) {
    // status -> starts at mozc
    let st = {
        let mut mgr = ext_mgr.lock().expect("ext lock");
        mgr.on_ipc("test.fcitx5", "status", Vec::new())
            .expect("status")
    };
    check_initial_ime(&st);

    // toggle -> turns IME off to keyboard-us
    let t1 = {
        let mut mgr = ext_mgr.lock().expect("ext lock");
        mgr.on_ipc("test.fcitx5", "toggle", Vec::new())
            .expect("toggle 1")
    };
    assert_eq!(t1["active_im"], json!("keyboard-us"));
    assert_eq!(t1["short_label"], json!("US"));
    assert_eq!(t1["is_ime_active"], json!(false));

    // toggle -> restores remembered mozc
    let t2 = {
        let mut mgr = ext_mgr.lock().expect("ext lock");
        mgr.on_ipc("test.fcitx5", "toggle", Vec::new())
            .expect("toggle 2")
    };
    assert_eq!(t2["active_im"], json!("mozc"));
    assert_eq!(t2["short_label"], json!("あ"));

    // cycle -> mozc -> hangul
    let cyc = {
        let mut mgr = ext_mgr.lock().expect("ext lock");
        mgr.on_ipc("test.fcitx5", "cycle", Vec::new())
            .expect("cycle")
    };
    assert_eq!(cyc["active_im"], json!("hangul"));
    assert_eq!(cyc["short_label"], json!("한"));
}

fn check_set_input_method(ext_mgr: &Mutex<ExtensionManager>) {
    // set_current_im -> keyboard-us
    let set_ok = {
        let mut mgr = ext_mgr.lock().expect("ext lock");
        mgr.on_ipc("test.fcitx5", "set_current_im", vec![json!("keyboard-us")])
            .expect("set_current_im")
    };
    assert_eq!(set_ok["active_im"], json!("keyboard-us"));
    assert_eq!(set_ok["short_label"], json!("US"));

    // set_current_im rejects empty, whitespace, and unknown IM names cleanly.
    for bad in ["", "   ", "unknown-im"] {
        let mut mgr = ext_mgr.lock().expect("ext lock");
        let outcome = mgr
            .on_ipc("test.fcitx5", "set_current_im_try", vec![json!(bad)])
            .expect("pcall wrapper");
        assert_eq!(
            outcome["ok"],
            json!(false),
            "set_current_im(`{bad}`) must fail, got {outcome}"
        );
    }
}

fn check_input_events(ext_mgr: &Mutex<ExtensionManager>) {
    // Reactive fcitx5.changed worker delivered updates cleanly without deadlocking.
    let mut saw_last_im = false;
    for _ in 0..50 {
        let stats = {
            let mut mgr = ext_mgr.lock().expect("ext lock");
            mgr.on_ipc("test.fcitx5", "stats", Vec::new())
                .expect("stats")
        };
        if stats["last_im"] == json!("keyboard-us") && stats["changes"].as_i64().unwrap_or(0) >= 1 {
            saw_last_im = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        saw_last_im,
        "fcitx5.changed event must be delivered to subscribed Luau extensions"
    );
}

#[test]
fn fcitx5_luau_bridge_status_cycle_toggle_set_current_im_offline() {
    let tmp_home = TempDir::new().expect("tempdir home");
    write_input_profile(&tmp_home);

    let hub = ServiceHub::with_paths(kylver_services::ServicePaths::in_dir(tmp_home.path()));
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let bridge = Arc::new(
        RealHostBridge::new(hub.clone(), dispatcher, popups).with_offline_io_sandbox(true),
    );

    let ext_root = TempDir::new().expect("tempdir ext");
    write_input_extension(&ext_root);

    let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(ext_root.path().to_path_buf()),
        None,
    )));
    bridge.attach_extensions(&ext_mgr);
    {
        let mut mgr = ext_mgr.lock().expect("ext lock");
        assert!(mgr.discover_and_load().is_empty());
    }
    let guard =
        wire_service_events_to_extensions(&hub, Arc::clone(&ext_mgr), ShellDispatcher::noop());

    check_toggle_and_cycle(&ext_mgr);

    check_set_input_method(&ext_mgr);

    check_input_events(&ext_mgr);

    drop(guard);
    hub.stop();
}

fn write_alias_profile(tmp: &TempDir) {
    let profile_path = tmp.path().join("config/fcitx5/profile");
    std::fs::create_dir_all(profile_path.parent().expect("parent")).expect("mkdir fcitx5");
    std::fs::write(
        &profile_path,
        r#"
[Groups/0]
Name=Default
Default Layout=us
DefaultIM=keyboard-us

[Groups/0/Items/0]
Name=keyboard-us
Layout=

[Groups/0/Items/1]
Name=mozc
Layout=

[GroupOrder]
0=Default
"#,
    )
    .expect("write fcitx5 profile");
}

fn connect_external_monitor(hub: &ServiceHub) {
    hub.update_compositor_snapshot(kylver_protocol::ipc::CompositorSnapshot {
        outputs: vec![kylver_protocol::ipc::OutputSummary {
            name: "DP-1".to_owned(),
            width: 2560,
            height: 1440,
            internal: false,
            focused: true,
            ..kylver_protocol::ipc::OutputSummary::default()
        }],
        ..kylver_protocol::ipc::CompositorSnapshot::default()
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if hub
            .snapshot()
            .brightness_by_connector
            .get("DP-1")
            .is_some_and(|b| b.available && b.percent == 70)
        {
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
}

fn check_brightness_entry(blist_arr: &[Value]) {
    assert_eq!(blist_arr[0]["output_name"], json!("DP-1"));
    assert_eq!(blist_arr[0]["percent"], json!(70));
    assert_eq!(blist_arr[0]["device"], json!("i2c-5"));
}

fn check_night_light_aliases(bridge: &RealHostBridge) {
    // night_light_status, set_night_light, toggle_night_light.
    let nl0 = bridge
        .compositor_call("test.comp", "night_light_status", Value::Null)
        .expect("night_light_status");
    assert_eq!(nl0["enabled"], json!(false));

    let nl1 = bridge
        .compositor_call("test.comp", "set_night_light", json!([true, 3600]))
        .expect("set_night_light");
    assert_eq!(nl1["enabled"], json!(true));
    assert_eq!(nl1["kelvin"], json!(3600));

    let nl2 = bridge
        .compositor_call("test.comp", "toggle_night_light", Value::Null)
        .expect("toggle_night_light off");
    assert_eq!(nl2["enabled"], json!(false));

    let nl3 = bridge
        .compositor_call("test.comp", "toggle_night_light", Value::Null)
        .expect("toggle_night_light on");
    assert_eq!(nl3["enabled"], json!(true));
}

#[test]
fn wave8_fcitx5_set_im_and_compositor_aliases_bridge() {
    let tmp = TempDir::new().expect("tempdir");
    write_alias_profile(&tmp);

    let drm_dir = tmp.path().join("drm");
    let bl_dir = tmp.path().join("backlight");
    std::fs::create_dir_all(drm_dir.join("card0-DP-1/ddc/i2c-5")).expect("mkdir ddc");
    std::fs::create_dir_all(&bl_dir).expect("mkdir backlight");
    let transport = Arc::new(kylver_services::InMemoryDdcTransport::new().with_bus(5, 70));
    let monitors = kylver_services::MonitorBrightnessService::with_deps(
        drm_dir,
        bl_dir,
        transport,
        kylver_services::DEFAULT_BRIGHTNESS_CACHE_TTL,
        kylver_services::DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
        Duration::from_millis(20),
        None,
    );
    let paths = kylver_services::ServicePaths::in_dir(tmp.path());
    let hub = ServiceHub::with_paths_and_monitors(paths, monitors);
    connect_external_monitor(&hub);

    let (tx, rx) = mpsc::channel();
    let bridge = RealHostBridge::new(
        hub.clone(),
        ShellDispatcher::from_mpsc(tx),
        Arc::new(Mutex::new(PopupCoordinator::new())),
    )
    .with_offline_io_sandbox(true);

    // fcitx5.set_im switches active input method cleanly.
    let im_snap = bridge
        .fcitx5_call("test.im", "set_im", json!("mozc"))
        .expect("fcitx5.set_im");
    assert_eq!(im_snap["active_im"], json!("mozc"));
    assert_eq!(im_snap["is_ime_active"], json!(true));

    // compositor.brightness_list returns MonitorBrightnessEntry array.
    let blist = bridge
        .compositor_call("test.comp", "brightness_list", Value::Null)
        .expect("brightness_list");
    let blist_arr = blist.as_array().expect("brightness_list array");
    assert_eq!(blist_arr.len(), 1);
    check_brightness_entry(blist_arr);

    // brightness_set accepts `output` key and updates MonitorBrightnessService.
    let bset = bridge
        .compositor_call(
            "test.comp",
            "brightness_set",
            json!({ "percent": 55, "output": "DP-1" }),
        )
        .expect("brightness_set with output");
    assert_eq!(bset["output_name"], json!("DP-1"));
    assert_eq!(bset["connector"], json!("DP-1"));
    assert_eq!(bset["percent"], json!(55));

    check_night_light_aliases(&bridge);

    // cycle_xkb_layout & set_xkb_layout dispatch expected ShellActions.
    let cyc = bridge
        .compositor_call("test.comp", "cycle_xkb_layout", json!(1))
        .expect("cycle_xkb_layout");
    assert_eq!(cyc["delta"], json!(1));
    let set_xkb = bridge
        .compositor_call("test.comp", "set_xkb_layout", json!(2))
        .expect("set_xkb_layout");
    assert_eq!(set_xkb["index"], json!(2));

    let actions: Vec<ShellAction> = rx.try_iter().collect();
    assert!(actions.contains(&ShellAction::SwitchKeyboardLayout(1)));
    assert!(actions.contains(&ShellAction::SetKeyboardLayoutIndex(2)));
    assert!(
        actions
            .iter()
            .filter(|a| matches!(a, ShellAction::SetNightLight { .. }))
            .count()
            >= 3
    );

    hub.stop();
}
