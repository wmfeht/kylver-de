// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn host_monitors_brightness_and_dpms_wake_refresh_stale_ddc_on_demand() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let drm_dir = tmp.path().join("drm");
    let bl_dir = tmp.path().join("backlight");
    std::fs::create_dir_all(drm_dir.join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");
    std::fs::create_dir_all(&bl_dir).expect("mkdir backlight");

    let transport = Arc::new(kylver_services::InMemoryDdcTransport::new().with_bus(7, 65));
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
    let (mut host, _records) = new_test_host_with_hub(
        hub.clone(),
        DisplayCutouts::empty(),
        tmp.path().join("stay-awake"),
    );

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
    let init_deadline = Instant::now() + Duration::from_secs(2);
    while awaiting_initial_brightness(&hub) && Instant::now() < init_deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(transport.get_calls(), vec![7]);

    // Idle across 3x TTL: zero background reads.
    std::thread::sleep(ttl * 3);
    assert_eq!(transport.get_calls(), vec![7]);

    // Opening Settings -> Displays (`monitors-brightness`) lazily refreshes stale DP-1.
    transport.set_bus_value(7, 38);
    let _ = host
        .handle_settings_command("monitors-brightness", &[])
        .expect("monitors-brightness");
    let settings_deadline = Instant::now() + Duration::from_secs(2);
    while hub
        .snapshot()
        .brightness_by_connector
        .get("DP-1")
        .map(|b| b.percent)
        != Some(38)
        && Instant::now() < settings_deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(transport.get_calls(), vec![7, 7]);

    // Immediate repeat query within TTL produces no extra read.
    let second = host
        .handle_settings_command("monitors-brightness", &[])
        .expect("fresh monitors-brightness");
    assert_eq!(second["DP-1"]["percent"], 38);
    std::thread::sleep(Duration::from_millis(15));
    assert_eq!(transport.get_calls(), vec![7, 7]);

    check_wake(&mut host, &hub, &transport);
    hub.stop();
}

fn awaiting_initial_brightness(hub: &ServiceHub) -> bool {
    hub.snapshot()
        .brightness_by_connector
        .get("DP-1")
        .is_none_or(|b| !b.available || b.percent != 65)
}

fn check_wake(
    host: &mut TestHost,
    hub: &ServiceHub,
    transport: &kylver_services::InMemoryDdcTransport,
) {
    // DPMS off invalidates cache without reading; DPMS wake refreshes even before TTL elapses.
    host.wayland.push_event(WaylandEvent::DpmsChanged {
        output_name: "DP-1".to_owned(),
        powered: false,
    });
    host.process_wayland_events();
    assert_eq!(transport.get_calls(), vec![7, 7]);

    transport.set_bus_value(7, 91);
    host.wayland.push_event(WaylandEvent::DpmsChanged {
        output_name: "DP-1".to_owned(),
        powered: true,
    });
    host.process_wayland_events();
    let wake_deadline = Instant::now() + Duration::from_secs(2);
    while hub
        .snapshot()
        .brightness_by_connector
        .get("DP-1")
        .map(|b| b.percent)
        != Some(91)
        && Instant::now() < wake_deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(transport.get_calls(), vec![7, 7, 7]);
}
