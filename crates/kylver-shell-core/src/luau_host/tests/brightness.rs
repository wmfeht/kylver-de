// SPDX-License-Identifier: MIT

use super::*;

fn connect_displays(hub: &ServiceHub) {
    let edp = kylver_protocol::ipc::OutputSummary {
        name: "eDP-1".to_owned(),
        width: 1920,
        height: 1080,
        internal: true,
        focused: true,
        ..kylver_protocol::ipc::OutputSummary::default()
    };
    let dp = kylver_protocol::ipc::OutputSummary {
        name: "DP-1".to_owned(),
        width: 2560,
        height: 1440,
        internal: false,
        focused: false,
        ..kylver_protocol::ipc::OutputSummary::default()
    };
    hub.update_compositor_snapshot(kylver_protocol::ipc::CompositorSnapshot {
        outputs: vec![edp, dp],
        ..kylver_protocol::ipc::CompositorSnapshot::default()
    });

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if hub
            .snapshot()
            .brightness_by_connector
            .get("DP-1")
            .is_some_and(|b| b.available && b.percent == 65)
        {
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
}

fn check_monitor_snapshot(bridge: &RealHostBridge) {
    // Verify ServiceSlice::Monitors mapping and Compositor snapshot exposure.
    assert_eq!(
        slice_to_domain(ServiceSlice::Monitors),
        ServiceDomain::Compositor
    );
    assert_eq!(
        service_event_topic(ServiceSlice::Monitors),
        "compositor.brightness"
    );
    let comp_snap = bridge
        .service_read(ServiceDomain::Compositor)
        .expect("compositor snapshot");
    assert_eq!(
        comp_snap["brightness_by_connector"]["DP-1"]["percent"],
        json!(65)
    );
    assert_eq!(
        comp_snap["brightness_by_connector"]["DP-1"]["backend"]["kind"],
        json!("ddc-ci")
    );
    assert_eq!(
        comp_snap["brightness_by_connector"]["DP-1"]["backend"]["bus"],
        json!(7)
    );
}

fn check_brightness_queries(bridge: &RealHostBridge) {
    // 0-arg backwards-compatible brightness_get targets focused output (eDP-1).
    let focused_get = bridge
        .service_call(
            "kylver.monitor",
            ServiceDomain::Compositor,
            "brightness_get",
            Value::Null,
        )
        .expect("0-arg brightness_get");
    assert_eq!(focused_get["connector"], json!("eDP-1"));
    assert_eq!(focused_get["available"], json!(true));
    assert_eq!(focused_get["percent"], json!(80));

    // 1-arg string and table brightness_get target explicit external connector DP-1.
    let dp_get = bridge
        .service_call(
            "kylver.monitor",
            ServiceDomain::Compositor,
            "brightness_get",
            json!("DP-1"),
        )
        .expect("1-arg string brightness_get");
    assert_eq!(dp_get["connector"], json!("DP-1"));
    assert_eq!(dp_get["percent"], json!(65));
    assert_eq!(dp_get["backend"]["kind"], json!("ddc-ci"));

    let dp_get_tbl = bridge
        .service_call(
            "kylver.monitor",
            ServiceDomain::Compositor,
            "brightness_get",
            json!({ "connector": "DP-1" }),
        )
        .expect("table brightness_get");
    assert_eq!(dp_get_tbl["percent"], json!(65));

    // Unknown connector reports clean Unavailable payload.
    let unknown_get = bridge
        .service_call(
            "kylver.monitor",
            ServiceDomain::Compositor,
            "brightness_get",
            json!("HDMI-A-9"),
        )
        .expect("unknown brightness_get");
    assert_eq!(unknown_get["connector"], json!("HDMI-A-9"));
    assert_eq!(unknown_get["available"], json!(false));
    assert_eq!(unknown_get["backend"]["kind"], json!("unavailable"));
}

fn check_brightness_updates(bridge: &RealHostBridge, hub: &ServiceHub, intel_bl: &Path) {
    // 2-arg positional brightness_set(45, "DP-1") updates DP-1 without altering eDP-1.
    let dp_set = bridge
        .service_call(
            "kylver.monitor",
            ServiceDomain::Compositor,
            "brightness_set",
            json!([45, "DP-1"]),
        )
        .expect("positional 2-arg brightness_set");
    assert_eq!(dp_set["connector"], json!("DP-1"));
    assert_eq!(dp_set["percent"], json!(45));
    assert_eq!(
        hub.brightness_for_connector("eDP-1").map(|b| b.percent),
        Some(80)
    );

    // Table brightness_set({ percent = 30, connector = "DP-1" }).
    let dp_set_tbl = bridge
        .service_call(
            "kylver.monitor",
            ServiceDomain::Compositor,
            "brightness_set",
            json!({ "percent": 30, "connector": "DP-1" }),
        )
        .expect("table brightness_set");
    assert_eq!(dp_set_tbl["percent"], json!(30));

    // 1-arg backwards-compatible brightness_set(60) targets focused eDP-1 and writes mock sysfs asynchronously.
    let edp_set = bridge
        .service_call(
            "kylver.monitor",
            ServiceDomain::Compositor,
            "brightness_set",
            json!(60),
        )
        .expect("1-arg brightness_set");
    assert_eq!(edp_set["connector"], json!("eDP-1"));
    assert_eq!(edp_set["percent"], json!(60));
    let bl_path = intel_bl.join("brightness");
    let bl_deadline = Instant::now() + Duration::from_secs(1);
    while std::fs::read_to_string(&bl_path)
        .ok()
        .as_deref()
        .map(str::trim)
        != Some("600")
        && Instant::now() < bl_deadline
    {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        std::fs::read_to_string(&bl_path)
            .expect("read mock sysfs")
            .trim(),
        "600"
    );

    // Per-connector brightness_adjust([15, "DP-1"]) moves DP-1 from 30 -> 45.
    let dp_adj = bridge
        .service_call(
            "kylver.monitor",
            ServiceDomain::Compositor,
            "brightness_adjust",
            json!([15, "DP-1"]),
        )
        .expect("positional brightness_adjust");
    assert_eq!(dp_adj["connector"], json!("DP-1"));
    assert_eq!(dp_adj["percent"], json!(45));
}

fn check_offline_brightness() {
    // Offline sandbox fallback (empty brightness_by_connector) stays 100% hermetic.
    let offline_hub = ServiceHub::offline();
    let offline_bridge = RealHostBridge::new(
        offline_hub.clone(),
        ShellDispatcher::noop(),
        Arc::new(Mutex::new(PopupCoordinator::new())),
    )
    .with_offline_io_sandbox(true);
    let offline_get = offline_bridge
        .service_call(
            "kylver.monitor",
            ServiceDomain::Compositor,
            "brightness_get",
            Value::Null,
        )
        .expect("offline brightness_get");
    assert_eq!(offline_get["available"], json!(false));
    assert_eq!(offline_get["percent"], json!(100));
    assert!(
        offline_bridge
            .service_call(
                "kylver.monitor",
                ServiceDomain::Compositor,
                "brightness_set",
                json!(50),
            )
            .is_err()
    );
    assert!(
        offline_bridge
            .service_call(
                "kylver.monitor",
                ServiceDomain::Compositor,
                "brightness_adjust",
                json!(5),
            )
            .is_err()
    );
    offline_hub.stop();
}

#[test]
fn compositor_brightness_per_connector_bridge_and_backwards_compat() {
    let drm_dir = tempfile::tempdir().expect("drm tempdir");
    let bl_dir = tempfile::tempdir().expect("bl tempdir");
    std::fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

    let intel_bl = bl_dir.path().join("intel_backlight");
    std::fs::create_dir_all(&intel_bl).expect("mkdir backlight");
    std::fs::write(intel_bl.join("brightness"), "800\n").expect("write brightness");
    std::fs::write(intel_bl.join("max_brightness"), "1000\n").expect("write max_brightness");

    let transport = Arc::new(kylver_services::InMemoryDdcTransport::new().with_bus(7, 65));
    let monitors = kylver_services::MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        transport.clone(),
        kylver_services::DEFAULT_BRIGHTNESS_CACHE_TTL,
        kylver_services::DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
        Duration::from_millis(20),
        None,
    );
    let hub = ServiceHub::offline_with_monitors(monitors);
    let dispatcher = ShellDispatcher::noop();
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let bridge = RealHostBridge::new(hub.clone(), dispatcher, popups).with_offline_io_sandbox(true);

    connect_displays(&hub);

    check_monitor_snapshot(&bridge);

    check_brightness_queries(&bridge);

    check_brightness_updates(&bridge, &hub, &intel_bl);

    // Wait for coalesced DDC/CI write to commit to transport.
    let write_deadline = Instant::now() + Duration::from_secs(1);
    while transport.brightness_for_bus(7) != Some(45) && Instant::now() < write_deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(transport.brightness_for_bus(7), Some(45));

    check_offline_brightness();

    hub.stop();
}

fn waiting_for_display(hub: &ServiceHub) -> bool {
    hub.snapshot()
        .brightness_by_connector
        .get("DP-1")
        .is_none_or(|b| !b.available || b.percent != 60)
}

fn wait_for_brightness(hub: &ServiceHub, percent: u32) {
    let refresh_deadline = Instant::now() + Duration::from_secs(2);
    while hub
        .snapshot()
        .brightness_by_connector
        .get("DP-1")
        .map(|b| b.percent)
        != Some(percent)
        && Instant::now() < refresh_deadline
    {
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn brightness_list_and_get_lazily_refresh_stale_external_monitors_only_on_demand() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let drm_dir = tmp.path().join("drm");
    let bl_dir = tmp.path().join("backlight");
    std::fs::create_dir_all(drm_dir.join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");
    std::fs::create_dir_all(&bl_dir).expect("mkdir backlight");

    let transport = Arc::new(kylver_services::InMemoryDdcTransport::new().with_bus(7, 60));
    let ttl = Duration::from_millis(45);
    let monitors = kylver_services::MonitorBrightnessService::with_deps(
        drm_dir,
        bl_dir,
        transport.clone(),
        ttl,
        Duration::from_millis(40),
        Duration::from_millis(15),
        None,
    );
    let hub = ServiceHub::offline_with_monitors(monitors);
    let bridge = RealHostBridge::new(
        hub.clone(),
        ShellDispatcher::noop(),
        Arc::new(Mutex::new(PopupCoordinator::new())),
    )
    .with_offline_io_sandbox(true);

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
    while waiting_for_display(&hub) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(transport.get_calls(), vec![7]);

    // Idle across 3x TTL -> zero background DDC reads.
    thread::sleep(ttl * 3);
    assert_eq!(transport.get_calls(), vec![7]);

    // Opening monitor panel calls `brightness_list` -> triggers on-demand refresh of stale DP-1.
    transport.set_bus_value(7, 42);
    let _ = bridge
        .compositor_call("kylver.monitor", "brightness_list", Value::Null)
        .expect("brightness_list");
    wait_for_brightness(&hub, 42);

    assert_eq!(transport.get_calls(), vec![7, 7]);

    // Fresh query within TTL does not trigger another DDC read.
    transport.set_bus_value(7, 90);
    let fresh_get = bridge
        .compositor_call("kylver.monitor", "brightness_get", json!("DP-1"))
        .expect("fresh brightness_get");
    assert_eq!(fresh_get["percent"], json!(42));
    thread::sleep(Duration::from_millis(15));
    assert_eq!(transport.get_calls(), vec![7, 7]);

    // After TTL expires, `brightness_get("DP-1")` triggers lazy refresh to 90%.
    thread::sleep(ttl * 2);
    let _ = bridge
        .compositor_call("kylver.monitor", "brightness_get", json!("DP-1"))
        .expect("stale brightness_get");
    wait_for_brightness(&hub, 90);

    assert_eq!(transport.get_calls(), vec![7, 7, 7]);

    hub.stop();
}
