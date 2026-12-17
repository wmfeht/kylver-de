// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn service_hub_monitor_slice_bumps_on_brightness_and_night_light_updates() {
    let dir = tempfile::tempdir().expect("sysfs tempdir");
    let bl_dir = dir.path().join("backlight/intel_backlight");
    let leds_dir = dir.path().join("leds/tpacpi::kbd_backlight");
    std::fs::create_dir_all(&bl_dir).expect("mkdir backlight");
    std::fs::create_dir_all(&leds_dir).expect("mkdir leds");
    std::fs::write(bl_dir.join("brightness"), "500\n").expect("write bl cur");
    std::fs::write(bl_dir.join("max_brightness"), "1000\n").expect("write bl max");
    std::fs::write(leds_dir.join("brightness"), "1\n").expect("write kbd cur");
    std::fs::write(leds_dir.join("max_brightness"), "2\n").expect("write kbd max");

    let hub = ServiceHub::offline();
    let monitor_hits = count_wakeups(&hub, &[ServiceSlice::Monitor]);

    let rev0 = hub.snapshot().slices.monitor;
    hub.set_monitor_sysfs_roots(
        Some(dir.path().join("backlight")),
        Some(dir.path().join("leds")),
    );
    let rev1 = hub.snapshot().slices.monitor;
    assert!(rev1 > rev0, "setting sysfs roots must bump slices.monitor");
    assert_eq!(hub.snapshot().monitor.display_backlight.percent, 50);
    assert_eq!(hub.snapshot().monitor.kbd_backlight.percent, 50);

    let disp = hub
        .adjust_display_brightness(10)
        .expect("adjust display +10%");
    assert_eq!(disp.percent, 60);
    let rev2 = hub.snapshot().slices.monitor;
    assert!(
        rev2 > rev1,
        "adjust_display_brightness must bump slices.monitor"
    );
    assert_eq!(hub.snapshot().monitor.display_backlight.percent, 60);

    let kbd = hub.adjust_kbd_brightness(50).expect("adjust kbd +50%");
    assert_eq!(kbd.percent, 100);
    let rev3 = hub.snapshot().slices.monitor;
    assert!(
        rev3 > rev2,
        "adjust_kbd_brightness must bump slices.monitor"
    );
    assert_eq!(hub.snapshot().monitor.kbd_backlight.percent, 100);

    let nl = hub.set_night_light(true, 3_800);
    assert!(nl.night_light_enabled);
    assert_eq!(nl.night_light_kelvin, 3_800);
    let rev4 = hub.snapshot().slices.monitor;
    assert!(rev4 > rev3, "set_night_light must bump slices.monitor");
    assert!(hub.snapshot().monitor.night_light_enabled);
    assert_eq!(hub.snapshot().monitor.night_light_kelvin, 3_800);
    assert_eq!(monitor_hits.load(Ordering::Acquire), 4);

    hub.stop();
}

fn desktop(
    root: &Path,
    ttl: Duration,
    holdoff: Duration,
) -> (ServiceHub, Arc<InMemoryDdcTransport>) {
    let empty_bl_dir = root.join("empty_backlight");
    let drm_dir = root.join("drm");
    std::fs::create_dir_all(&empty_bl_dir).expect("mkdir empty backlight");
    std::fs::create_dir_all(drm_dir.join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

    let transport = Arc::new(InMemoryDdcTransport::new().with_bus(7, 60));
    let monitors = MonitorBrightnessService::with_deps(
        drm_dir,
        empty_bl_dir.clone(),
        Arc::clone(&transport) as Arc<dyn DdcTransport>,
        ttl,
        holdoff,
        Duration::from_millis(15),
        None,
    );
    let hub = ServiceHub::offline_with_monitors(monitors);
    // Simulate a desktop PC where `/sys/class/backlight` exists and is configured, but empty.
    hub.set_monitor_sysfs_roots(Some(empty_bl_dir), None);

    (hub, transport)
}

fn connect_display(hub: &ServiceHub) {
    hub.update_compositor_snapshot(CompositorSnapshot {
        outputs: vec![kylver_protocol::ipc::OutputSummary {
            name: "DP-1".to_owned(),
            width: 2560,
            height: 1440,
            refresh_mhz: 144_000,
            scale_120: 120,
            focused: true,
            ..kylver_protocol::ipc::OutputSummary::default()
        }],
        ..CompositorSnapshot::default()
    });
}

#[test]
fn service_hub_adjust_display_brightness_falls_back_to_ddc_when_sysfs_backlight_empty() {
    let dir = tempfile::tempdir().expect("desktop tempdir");
    let (hub, transport) = desktop(
        dir.path(),
        Duration::from_secs(30),
        DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
    );
    let monitor_hits = count_wakeups(&hub, &[ServiceSlice::Monitor]);
    connect_display(&hub);

    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !hub.snapshot().brightness_by_connector.contains_key("DP-1")
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        hub.snapshot()
            .brightness_by_connector
            .get("DP-1")
            .map(|b| b.percent),
        Some(60)
    );

    let rev_before = hub.snapshot().slices.monitor;
    let updated = hub
        .adjust_display_brightness(10)
        .expect("empty sysfs backlight must fall back to DDC/CI");
    assert_eq!(
        updated,
        BacklightStatus {
            available: true,
            percent: 70,
            device: Some("DP-1".to_owned()),
        }
    );
    let snap = hub.snapshot();
    assert!(
        snap.slices.monitor > rev_before,
        "DDC/CI fallback must bump slices.monitor"
    );
    assert_eq!(snap.monitor.display_backlight, updated);
    assert!(monitor_hits.load(Ordering::Acquire) >= 1);

    let write_deadline = std::time::Instant::now() + Duration::from_secs(1);
    while transport.brightness_for_bus(7) != Some(70) && std::time::Instant::now() < write_deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(transport.brightness_for_bus(7), Some(70));

    hub.stop();
}

fn waiting_for_ddc(hub: &ServiceHub) -> bool {
    hub.snapshot()
        .brightness_by_connector
        .get("DP-1")
        .is_none_or(|b| !b.available || b.percent != 60)
}

#[test]
fn service_hub_adjust_display_brightness_async_lazily_refreshes_stale_ddc_before_stepping() {
    let dir = tempfile::tempdir().expect("desktop tempdir");
    let ttl = Duration::from_millis(45);
    let (hub, transport) = desktop(dir.path(), ttl, Duration::from_millis(200));
    connect_display(&hub);
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while waiting_for_ddc(&hub) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(transport.get_calls(), vec![7]);

    // Stay idle well past TTL: no background polling occurs.
    std::thread::sleep(ttl * 3);
    assert_eq!(transport.get_calls(), vec![7]);

    // Simulate external monitor OSD change to 85% before pressing brightness-down (-5%).
    transport.set_bus_value(7, 85);
    let stepped = hub
        .runtime_handle()
        .block_on(hub.adjust_display_brightness_async(-5))
        .expect("async step -5");
    assert_eq!(stepped.percent, 80);
    assert_eq!(transport.get_calls(), vec![7, 7]);

    // Immediate second press stays inside TTL + write holdoff -> no redundant get_brightness.
    let stepped_again = hub
        .runtime_handle()
        .block_on(hub.adjust_display_brightness_async(-5))
        .expect("second async step -5");
    assert_eq!(stepped_again.percent, 75);
    assert_eq!(transport.get_calls(), vec![7, 7]);

    hub.stop();
}
