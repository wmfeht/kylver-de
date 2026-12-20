// SPDX-License-Identifier: MIT

use super::*;

fn check_night_light_settings(snap_json: &Value) {
    assert_eq!(snap_json["night_light"]["enabled"], json!(true));
    assert_eq!(snap_json["night_light"]["mode"], json!("auto-solar"));
    assert_eq!(snap_json["night_light"]["effective_kelvin"], json!(3600));
    assert_eq!(snap_json["night_light"]["yielded_outputs"], json!(["DP-1"]));
}

#[test]
fn compositor_night_light_get_and_set_bridge_round_trip() {
    use kylver_protocol::ipc::{CompositorSnapshot, NightLightSnapshot};

    let hub = ServiceHub::offline();
    let comp_snap = CompositorSnapshot {
        night_light: Some(NightLightSnapshot {
            enabled: true,
            active: true,
            mode: "auto-solar".to_owned(),
            effective_kelvin: 3600,
            target_night_kelvin: 3600,
            hardware_ctm_active: true,
            yielded_outputs: vec!["DP-1".to_owned()],
            next_transition_unix: None,
        }),
        ..CompositorSnapshot::default()
    };
    hub.update_compositor_snapshot(comp_snap);

    let recorded: Arc<Mutex<Vec<ShellAction>>> = Arc::new(Mutex::new(Vec::new()));
    let rec_clone = Arc::clone(&recorded);
    let dispatcher = ShellDispatcher::new(move |act| {
        rec_clone.lock().expect("lock").push(act);
    });
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let bridge = RealHostBridge::new(hub.clone(), dispatcher, popups);

    let snap_json = bridge
        .service_read(ServiceDomain::Compositor)
        .expect("compositor snapshot");
    check_night_light_settings(&snap_json);

    let nl = bridge
        .service_call(
            "kylver.monitor",
            ServiceDomain::Compositor,
            "night_light_get",
            Value::Null,
        )
        .expect("night_light_get");
    assert_eq!(nl["target_night_kelvin"], json!(3600));

    // Partial update changes temperature while preserving existing mode (mode = "").
    let res = bridge
        .service_call(
            "kylver.monitor",
            ServiceDomain::Compositor,
            "night_light_set",
            json!({ "enabled": true, "temperature_k": 3200 }),
        )
        .expect("night_light_set");
    assert_eq!(res["ok"], json!(true));
    assert_eq!(res["temperature_k"], json!(3200));

    let actions = recorded.lock().expect("lock");
    assert!(actions.iter().any(|a| matches!(
        a,
        ShellAction::SetNightLight {
            enabled: true,
            temperature_k: 3200,
            mode,
        } if mode.is_empty()
    )));

    hub.stop();
}

fn write_monitor_listener(ext_root: &TempDir) {
    let ext_dir = ext_root.path().join("test.monitor_osd");
    std::fs::create_dir_all(&ext_dir).expect("mkdir ext");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.monitor_osd"
name = "Monitor OSD Test"
version = "0.1.0"
kinds = ["hud"]
capabilities = ["compositor", "ipc"]
"#,
    )
    .expect("manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local M = {}
function M.init()
    shell.on("monitor.changed")
    return { events = 0, last = nil }
end
function M.on_event(state, topic, payload)
    if topic == "monitor.changed" then
        state.events += 1
        state.last = payload
        return true
    end
    return false
end
function M.on_ipc(state, action, _args)
    if action == "stats" then
        return { events = state.events, last = state.last }
    elseif action == "snapshot" then
        return shell.monitor.snapshot()
    end
    return nil
end
return M
"#,
    )
    .expect("script");
}

fn matches_backlights(last: &Value) -> bool {
    last["display_backlight"]["percent"] == json!(65)
        && last["kbd_backlight"]["percent"] == json!(100)
}
fn matches_night_light(last: &Value) -> bool {
    last["night_light_enabled"] == json!(true) && last["night_light_kelvin"] == json!(3600)
}

fn check_backlights(mon_snap: &Value) {
    assert_eq!(mon_snap["display_backlight"]["percent"], json!(65));
    assert_eq!(mon_snap["kbd_backlight"]["percent"], json!(100));
}

fn check_monitor_events(ext_mgr: &Mutex<ExtensionManager>) {
    let mut received = None;
    for _ in 0..80 {
        let stats = {
            let mut mgr = ext_mgr.lock().expect("ext lock");
            mgr.on_ipc("test.monitor_osd", "stats", Vec::new())
                .expect("stats")
        };
        if matches_backlights(&stats["last"]) && matches_night_light(&stats["last"]) {
            received = Some(stats);
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let stats = received.expect("monitor.changed event must deliver updated MonitorSnapshot");
    assert!(stats["events"].as_i64().unwrap_or(0) >= 1);

    let mon_snap = {
        let mut mgr = ext_mgr.lock().expect("ext lock");
        mgr.on_ipc("test.monitor_osd", "snapshot", Vec::new())
            .expect("monitor snapshot")
    };
    check_backlights(&mon_snap);

    assert_eq!(mon_snap["night_light_enabled"], json!(true));
    assert_eq!(mon_snap["night_light_kelvin"], json!(3600));
}

#[test]
fn monitor_slice_fan_out_delivers_monitor_changed_payload_to_subscribed_extensions() {
    let tmp = TempDir::new().expect("tempdir");
    let bl_dir = tmp.path().join("backlight/intel_backlight");
    let kbd_dir = tmp.path().join("leds/tpacpi::kbd_backlight");
    std::fs::create_dir_all(&bl_dir).expect("mkdir bl");
    std::fs::create_dir_all(&kbd_dir).expect("mkdir kbd");
    std::fs::write(bl_dir.join("max_brightness"), "1000\n").expect("write bl max");
    std::fs::write(bl_dir.join("brightness"), "500\n").expect("write bl cur");
    std::fs::write(kbd_dir.join("max_brightness"), "2\n").expect("write kbd max");
    std::fs::write(kbd_dir.join("brightness"), "1\n").expect("write kbd cur");

    let hub = ServiceHub::offline();
    hub.set_monitor_sysfs_roots(
        Some(tmp.path().join("backlight")),
        Some(tmp.path().join("leds")),
    );
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let bridge = Arc::new(
        RealHostBridge::new(hub.clone(), ShellDispatcher::noop(), popups)
            .with_offline_io_sandbox(true),
    );

    let ext_root = TempDir::new().expect("tempdir ext");
    write_monitor_listener(&ext_root);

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

    assert_eq!(
        slice_to_domain(ServiceSlice::Monitor),
        ServiceDomain::Compositor
    );
    assert_eq!(
        service_event_topic(ServiceSlice::Monitor),
        "monitor.changed"
    );

    let _ = hub.adjust_display_brightness(15).expect("display +15");
    let _ = hub.adjust_kbd_brightness(50).expect("kbd +50");
    let _ = hub.set_night_light(true, 3_600);

    check_monitor_events(&ext_mgr);

    drop(guard);
    hub.stop();
}

fn check_night_light_update(nl_res: &Value) {
    assert_eq!(nl_res["ok"], json!(true));
    assert_eq!(nl_res["enabled"], json!(true));
    assert_eq!(nl_res["kelvin"], json!(3400));
}

fn check_night_light_action(
    bridge: &RealHostBridge,
    hub: &ServiceHub,
    rx: &mpsc::Receiver<ShellAction>,
) {
    // Night Light positional (enabled, kelvin) updates MonitorSnapshot AND dispatches SetNightLight.
    let nl_res = bridge
        .compositor_call("test.ext", "night_light_set", json!([true, 3400]))
        .expect("night_light_set");
    check_night_light_update(&nl_res);

    assert!(hub.snapshot().monitor.night_light_enabled);
    assert_eq!(hub.snapshot().monitor.night_light_kelvin, 3400);

    let nl_get = bridge
        .compositor_call("test.ext", "night_light_get", Value::Null)
        .expect("night_light_get");
    assert_eq!(nl_get["enabled"], json!(true));
    assert_eq!(nl_get["effective_kelvin"], json!(3400));

    let actions: Vec<ShellAction> = rx.try_iter().collect();
    assert_eq!(
        actions,
        vec![ShellAction::SetNightLight {
            enabled: true,
            temperature_k: 3400,
            mode: String::new(),
        }]
    );
}

#[test]
fn compositor_kbd_brightness_and_night_light_bridges_update_monitor_state() {
    let tmp = TempDir::new().expect("tempdir");
    let kbd_dir = tmp.path().join("leds/tpacpi::kbd_backlight");
    std::fs::create_dir_all(&kbd_dir).expect("mkdir kbd");
    std::fs::write(kbd_dir.join("max_brightness"), "2\n").expect("write kbd max");
    std::fs::write(kbd_dir.join("brightness"), "1\n").expect("write kbd cur");

    let hub = ServiceHub::offline();
    hub.set_monitor_sysfs_roots(None, Some(tmp.path().join("leds")));
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let bridge = Arc::new(
        RealHostBridge::new(hub.clone(), dispatcher, popups).with_offline_io_sandbox(true),
    );

    let kbd_initial = bridge
        .compositor_call("test.ext", "kbd_brightness_get", Value::Null)
        .expect("kbd_brightness_get");
    assert_eq!(kbd_initial["available"], json!(true));
    assert_eq!(kbd_initial["percent"], json!(50));

    // Regression: absolute kbd_brightness_set(55) on a 2-step backlight currently at raw 1
    // (50%) must quantize directly to raw 1 (50%) rather than taking a forced +1 relative step
    // up to 100%.
    let kbd_set_55 = bridge
        .compositor_call("test.ext", "kbd_brightness_set", json!({ "percent": 55 }))
        .expect("kbd_brightness_set 55");
    assert_eq!(kbd_set_55["percent"], json!(50));
    assert_eq!(
        std::fs::read_to_string(kbd_dir.join("brightness"))
            .expect("read sysfs after set 55")
            .trim(),
        "1"
    );

    let kbd_set = bridge
        .compositor_call("test.ext", "kbd_brightness_set", json!({ "percent": 100 }))
        .expect("kbd_brightness_set 100");
    assert_eq!(kbd_set["percent"], json!(100));
    assert_eq!(
        std::fs::read_to_string(kbd_dir.join("brightness"))
            .expect("read sysfs")
            .trim(),
        "2"
    );

    let kbd_adj = bridge
        .compositor_call("test.ext", "kbd_brightness_adjust", json!({ "delta": -50 }))
        .expect("kbd_brightness_adjust -50");
    assert_eq!(kbd_adj["percent"], json!(50));

    check_night_light_action(&bridge, &hub, &rx);

    // Out-of-bounds keyboard brightness rejected.
    assert!(
        bridge
            .compositor_call("test.ext", "kbd_brightness_set", json!({ "percent": 101 }))
            .is_err()
    );
    assert!(
        bridge
            .compositor_call("test.ext", "kbd_brightness_adjust", json!({ "delta": 200 }))
            .is_err()
    );

    hub.stop();
}
