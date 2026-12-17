// SPDX-License-Identifier: MIT

use super::*;

fn write_power_extensions(ext_root: &TempDir) {
    // Extension with power capability
    let allowed_dir = ext_root.path().join("test.power_ok");
    std::fs::create_dir_all(&allowed_dir).expect("mkdir allowed");
    std::fs::write(
        allowed_dir.join("manifest.toml"),
        r#"
id = "test.power_ok"
name = "Power Allowed"
version = "0.1.0"
kinds = ["service"]
capabilities = ["power", "ipc"]
"#,
    )
    .expect("manifest");
    std::fs::write(
        allowed_dir.join("init.luau"),
        r#"
local M = {}
function M.init() return {} end
function M.on_ipc(_state, action, args)
    if action == "caps" then
        return shell.power.capabilities()
    elseif action == "act" then
        return shell.power.session_action(args[1], args[2])
    elseif action == "act_try" then
        local ok, err = pcall(function() return shell.power.session_action(args[1], args[2]) end)
        return { ok = ok, err = tostring(err) }
    end
    return nil
end
return M
"#,
    )
    .expect("script");

    // Extension without power capability
    let denied_dir = ext_root.path().join("test.power_denied");
    std::fs::create_dir_all(&denied_dir).expect("mkdir denied");
    std::fs::write(
        denied_dir.join("manifest.toml"),
        r#"
id = "test.power_denied"
name = "Power Denied"
version = "0.1.0"
kinds = ["service"]
capabilities = ["ipc"]
"#,
    )
    .expect("manifest");
    std::fs::write(
        denied_dir.join("init.luau"),
        r#"
local M = {}
function M.init() return {} end
function M.on_ipc(_state, action, _args)
    if action == "try_caps" then
        local ok, err = pcall(shell.power.capabilities)
        return { ok = ok, err = tostring(err) }
    elseif action == "try_act" then
        local ok, err = pcall(function() return shell.power.session_action("reboot", false) end)
        return { ok = ok, err = tostring(err) }
    end
    return nil
end
return M
"#,
    )
    .expect("script");
}

fn check_session_capabilities(mgr: &mut ExtensionManager) {
    let caps = mgr
        .on_ipc("test.power_ok", "caps", Vec::new())
        .expect("power.capabilities()");
    assert_eq!(
        caps,
        json!({
            "can_suspend": true,
            "can_reboot": true,
            "can_poweroff": false,
        })
    );

    let _ = mgr
        .on_ipc("test.power_ok", "act", vec![json!("logout")])
        .expect("session_action logout default");
    let _ = mgr
        .on_ipc("test.power_ok", "act", vec![json!("reboot"), json!(false)])
        .expect("session_action reboot confirm");
    let _ = mgr
        .on_ipc("test.power_ok", "act", vec![json!("shutdown"), json!(true)])
        .expect("session_action shutdown execute");

    let bad = mgr
        .on_ipc("test.power_ok", "act_try", vec![json!("hibernate")])
        .expect("invalid action pcall");
    assert_eq!(bad["ok"], json!(false));

    let denied_caps = mgr
        .on_ipc("test.power_denied", "try_caps", Vec::new())
        .expect("denied caps");
    assert_eq!(denied_caps["ok"], json!(false));
    let denied_act = mgr
        .on_ipc("test.power_denied", "try_act", Vec::new())
        .expect("denied act");
    assert_eq!(denied_act["ok"], json!(false));
}

#[test]
fn power_capabilities_and_session_action_enforce_dispatch_and_capability_gating() {
    let hub = ServiceHub::offline();
    hub.power()
        .set_capabilities(kylver_services::PowerCapabilities {
            can_suspend: true,
            can_reboot: true,
            can_poweroff: false,
        });
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let bridge = Arc::new(
        RealHostBridge::new(hub.clone(), dispatcher, popups).with_offline_io_sandbox(true),
    );

    let ext_root = TempDir::new().expect("tempdir ext");
    write_power_extensions(&ext_root);

    let mut mgr = ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(ext_root.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    check_session_capabilities(&mut mgr);

    let actions: Vec<ShellAction> = rx.try_iter().collect();
    assert_eq!(
        actions,
        vec![
            ShellAction::RequestSessionAction {
                action: SessionPowerAction::Logout,
                skip_confirm: false,
            },
            ShellAction::RequestSessionAction {
                action: SessionPowerAction::Reboot,
                skip_confirm: false,
            },
            ShellAction::ExecuteSessionAction(SessionPowerAction::Shutdown),
        ]
    );

    hub.stop();
}

fn check_charge_limit(enabled_res: &Value) {
    assert_eq!(enabled_res["ok"], json!(true));
    assert_eq!(enabled_res["enabled"], json!(true));
    assert_eq!(enabled_res["percent"], json!(80));
}

fn check_enabled_threshold(threshold_file: &Path) {
    assert_eq!(
        std::fs::read_to_string(threshold_file)
            .expect("read threshold")
            .trim(),
        "80"
    );
}

fn check_top_up_threshold(threshold_file: &Path) {
    assert_eq!(
        std::fs::read_to_string(threshold_file)
            .expect("read threshold after top_up_once")
            .trim(),
        "100"
    );
}

fn check_restored_threshold(threshold_file: &Path) {
    assert_eq!(
        std::fs::read_to_string(threshold_file)
            .expect("read threshold after cancel_top_up")
            .trim(),
        "80"
    );
}

fn check_top_up_and_disable(bridge: &RealHostBridge, hub: &ServiceHub, threshold_file: &Path) {
    // One-shot top-up writes 100 and marks top_up_active = true.
    let top_up_res = bridge
        .power_call("test.power", "top_up_once", Value::Null)
        .expect("power.top_up_once");
    assert_eq!(top_up_res["ok"], json!(true));
    assert_eq!(top_up_res["top_up_active"], json!(true));
    check_top_up_threshold(threshold_file);

    assert!(hub.snapshot().power.top_up_active);

    // Cancel top-up re-arms 80% immediately.
    let cancel_res = bridge
        .power_call("test.power", "cancel_top_up", Value::Null)
        .expect("power.cancel_top_up");
    assert_eq!(cancel_res["ok"], json!(true));
    assert_eq!(cancel_res["top_up_active"], json!(false));
    assert_eq!(cancel_res["percent"], json!(80));
    check_restored_threshold(threshold_file);

    // Disable charge limit writes 100 while preserving saved percent.
    let disable_res = bridge
        .power_call(
            "test.power",
            "set_charge_limit",
            json!({ "enabled": false }),
        )
        .expect("power.set_charge_limit(false)");
    assert_eq!(disable_res["enabled"], json!(false));
    assert_eq!(
        std::fs::read_to_string(threshold_file)
            .expect("read threshold after disable")
            .trim(),
        "100"
    );
}

#[test]
fn wave8_power_charge_limit_top_up_once_and_cancel_top_up_bridge() {
    let tmp = TempDir::new().expect("tempdir");
    let sysfs_root = tmp.path().join("power_supply");
    let bat0 = sysfs_root.join("BAT0");
    std::fs::create_dir_all(&bat0).expect("mkdir BAT0");
    let threshold_file = bat0.join("charge_control_end_threshold");
    std::fs::write(&threshold_file, "100\n").expect("write threshold");
    let state_file = tmp.path().join("charge-limit.json");

    let (bridge, hub, _rx) = make_bridge();
    let initial = hub
        .power()
        .set_charge_limit_paths(sysfs_root, Some(state_file));
    assert!(initial.supported);
    assert!(initial.writable);
    hub.sync_service_snapshots();

    let power_events = Arc::new(AtomicU64::new(0));
    let power_events_sub = Arc::clone(&power_events);
    hub.subscribe_slices(&[ServiceSlice::Power], move |_| {
        power_events_sub.fetch_add(1, Ordering::SeqCst);
    });

    let rev_before = hub.snapshot().slices.get(ServiceSlice::Power);

    // Enable 80% charge limit.
    let enabled_res = bridge
        .power_call("test.power", "set_charge_limit", json!([true, 80]))
        .expect("power.set_charge_limit(true, 80)");
    check_charge_limit(&enabled_res);

    assert_eq!(enabled_res["top_up_active"], json!(false));
    check_enabled_threshold(&threshold_file);

    assert!(hub.snapshot().slices.get(ServiceSlice::Power) > rev_before);
    assert!(power_events.load(Ordering::SeqCst) >= 1);

    check_top_up_and_disable(&bridge, &hub, &threshold_file);

    // Out-of-bounds percent and non-bool enabled are rejected cleanly.
    assert!(matches!(
        bridge.power_call("test.power", "set_charge_limit", json!([true, 49])),
        Err(HostError::InvalidArgument(_))
    ));
    assert!(matches!(
        bridge.power_call("test.power", "set_charge_limit", json!([true, 96])),
        Err(HostError::InvalidArgument(_))
    ));
    assert!(matches!(
        bridge.power_call("test.power", "set_charge_limit", json!(["yes", 80])),
        Err(HostError::InvalidArgument(_))
    ));

    hub.stop();
}
