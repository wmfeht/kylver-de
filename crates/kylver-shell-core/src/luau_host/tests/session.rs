// SPDX-License-Identifier: MIT

use super::*;

fn write_lock_extensions(ext_root: &Path) {
    let denied_dir = ext_root.join("test.no_lock");
    std::fs::create_dir_all(&denied_dir).expect("mkdir denied");
    std::fs::write(
        denied_dir.join("manifest.toml"),
        r#"
id = "test.no_lock"
name = "No Lock"
version = "0.1.0"
capabilities = ["ipc"]
kinds = ["service"]
"#,
    )
    .expect("write denied manifest");
    std::fs::write(
        denied_dir.join("init.luau"),
        r#"
local M = {}
function M.init() return {} end
function M.on_ipc(_state, action)
    if action == "status" then return shell.lock.status()
    elseif action == "is_locked" then return shell.lock.is_locked()
    elseif action == "lock" then return shell.lock.lock()
    end
end
return M
"#,
    )
    .expect("write denied script");

    let allowed_dir = ext_root.join("test.with_lock");
    std::fs::create_dir_all(&allowed_dir).expect("mkdir allowed");
    std::fs::write(
        allowed_dir.join("manifest.toml"),
        r#"
id = "test.with_lock"
name = "With Lock"
version = "0.1.0"
capabilities = ["lock", "ipc"]
kinds = ["service"]
"#,
    )
    .expect("write allowed manifest");
    std::fs::write(
        allowed_dir.join("init.luau"),
        r#"
local M = {}
function M.init() return {} end
function M.on_ipc(_state, action)
    if action == "status" then return shell.lock.status()
    elseif action == "is_locked" then return shell.lock.is_locked()
    elseif action == "lock" then return shell.lock.lock()
    end
end
return M
"#,
    )
    .expect("write allowed script");
}

#[test]
fn real_host_bridge_lock_domain_enforces_capability_and_dispatches_request_lock() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ext_root = tmp.path().join("extensions");

    write_lock_extensions(&ext_root);

    let (bridge, hub, rx) = make_bridge();
    hub.idle().update_lock_status(LockStatusSnapshot {
        locked: true,
        secure: true,
        dpms_on: false,
    });

    let bridge_arc = Arc::new(bridge);
    let mut mgr = ExtensionManager::with_dirs(
        Arc::clone(&bridge_arc) as Arc<dyn HostBridge>,
        Some(ext_root),
        None,
    );
    let errors = mgr.discover_and_load();
    assert!(errors.is_empty(), "load errors: {errors:?}");

    // Extension without `lock` capability must be denied on all lock methods.
    for method in ["status", "is_locked", "lock"] {
        let err = mgr
            .on_ipc("test.no_lock", method, Vec::new())
            .expect_err("expected capability denial");
        assert!(
            err.to_string().contains("lock"),
            "expected lock capability error for {method}, got: {err}"
        );
    }
    assert!(rx.try_recv().is_err(), "denied lock() must not dispatch");

    // Extension with `lock` capability reads live `{ locked, secure, dpms_on }` and dispatches RequestLock.
    let status = mgr
        .on_ipc("test.with_lock", "status", Vec::new())
        .expect("lock.status");
    assert_eq!(
        status,
        json!({ "locked": true, "secure": true, "dpms_on": false })
    );
    let is_locked = mgr
        .on_ipc("test.with_lock", "is_locked", Vec::new())
        .expect("lock.is_locked");
    assert_eq!(is_locked, json!(true));

    let locked_req = mgr
        .on_ipc("test.with_lock", "lock", Vec::new())
        .expect("lock.lock");
    assert_eq!(locked_req, json!(true));
    assert_eq!(
        rx.try_recv().expect("lock action"),
        ShellAction::RequestLock
    );

    hub.stop();
}

fn check_idle_timeouts(status: &Value) {
    assert_eq!(status["dpms_secs"], json!(180));
    assert_eq!(status["suspend_secs"], json!(600));
    assert_eq!(status["dpms_off"], json!(true));
}

#[test]
fn real_host_bridge_idle_domain_exposes_live_monitor_status_and_inhibitors() {
    let (bridge, hub, _rx) = make_bridge();
    hub.idle().set_local_screensaver_owned(true);

    let mut daemon = crate::idle_daemon::IdleDaemon::new(
        &kylver_services::IdleConfig {
            screensaver_secs: 90,
            dim_percent: 25,
            dpms_secs: 180,
            lock_secs: 240,
            suspend_secs: 600,
            suspend_on_battery_only: true,
        },
        PathBuf::from("/tmp/stay-awake"),
    );
    let _ = daemon.on_idle_notification(kylver_services::IdleNotificationKind::Dim, true);
    let _ = daemon.on_idle_notification(kylver_services::IdleNotificationKind::Dpms, true);
    daemon.sync_to_service(hub.idle());

    let iface = hub.idle().screensaver_interface();
    let cookie = iface
        .inhibit_for_owner(":1.55", "mpv", "Playing film")
        .expect("inhibit");
    hub.sync_service_snapshots();

    let status = bridge
        .service_call("test-ext", ServiceDomain::Idle, "status", Value::Null)
        .expect("idle.status");
    check_idle_timeouts(&status);

    assert_eq!(status["dimmed"], json!(true));
    assert_eq!(status["stay_awake"], json!(false));
    assert_eq!(
        status["app_inhibitors"],
        json!([{ "app": "mpv", "reason": "Playing film" }])
    );

    let is_inhibited = bridge
        .service_call("test-ext", ServiceDomain::Idle, "is_inhibited", Value::Null)
        .expect("idle.is_inhibited");
    assert_eq!(is_inhibited, json!(true));

    // Toggling stay_awake updates stay_awake in returned live status.
    let toggled = bridge
        .service_call("test-ext", ServiceDomain::Idle, "toggle", Value::Null)
        .expect("idle.toggle");
    assert_eq!(toggled["stay_awake"], json!(true));

    assert!(iface.uninhibit_for_owner(":1.55", cookie));
    hub.stop();
}
