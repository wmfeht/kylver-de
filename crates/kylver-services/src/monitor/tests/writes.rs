// SPDX-License-Identifier: MIT

use super::*;

#[tokio::test]
async fn coalesces_twenty_rapid_writes_into_at_most_two_transport_calls() {
    let drm_dir = TempDir::new().expect("drm tempdir");
    let bl_dir = TempDir::new().expect("bl tempdir");
    fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

    let transport = Arc::new(
        InMemoryDdcTransport::new()
            .with_bus(7, 80)
            .with_set_delay(Duration::from_millis(15)),
    );
    let service = MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        transport.clone(),
        DEFAULT_BRIGHTNESS_CACHE_TTL,
        DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
        DEFAULT_BRIGHTNESS_WRITE_DEBOUNCE,
        Some(tokio::runtime::Handle::current()),
    );

    let snap = service
        .discover_and_refresh(&[sample_output("DP-1", false)])
        .await;
    assert_eq!(
        snap.get("DP-1"),
        Some(&DisplayBrightnessInfo {
            connector: "DP-1".to_owned(),
            available: true,
            percent: 80,
            backend: BrightnessBackend::DdcCi { bus: 7 },
        })
    );

    // Simulate rapid slider drag: 20 consecutive writes from 78% down to 40%.
    for step in 0..20u32 {
        let target = 78 - step * 2;
        let optimistic = service
            .set_brightness("DP-1", target)
            .expect("set brightness");
        assert_eq!(optimistic.percent, target);
    }

    // Optimistic UI reflects the final 40% immediately.
    assert_eq!(
        service.get_cached("DP-1").map(|info| info.percent),
        Some(40)
    );

    // Wait past the 150ms debounce + 15ms transport latency.
    tokio::time::sleep(Duration::from_millis(260)).await;

    assert_coalesced_writes(&transport);
    assert_eq!(transport.brightness_for_bus(7), Some(40));
    assert!(
        transport.max_concurrent_for_bus(7) <= 1,
        "at most 1 in-flight write per bus allowed"
    );
    service.stop();
}

#[tokio::test]
async fn write_holdoff_suppresses_stale_readback_until_window_expires() {
    let drm_dir = TempDir::new().expect("drm tempdir");
    let bl_dir = TempDir::new().expect("bl tempdir");
    fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

    let transport = Arc::new(InMemoryDdcTransport::new().with_bus(7, 80));
    let service = MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        transport.clone(),
        Duration::from_secs(30),
        Duration::from_millis(250),
        Duration::from_millis(20),
        Some(tokio::runtime::Handle::current()),
    );

    let _ = service
        .discover_and_refresh(&[sample_output("DP-1", false)])
        .await;
    assert_eq!(transport.get_calls().len(), 1);

    // Write 35%, then immediately inject a stale hardware value (80%) and force refresh.
    let updated = service.set_brightness("DP-1", 35).expect("set brightness");
    assert_eq!(updated.percent, 35);
    transport.set_bus_value(7, 80);

    let during_holdoff = service
        .refresh_connector("DP-1", true)
        .await
        .expect("cached entry");
    assert_eq!(
        during_holdoff.percent, 35,
        "write holdoff must preserve optimistic brightness"
    );
    assert_eq!(
        transport.get_calls().len(),
        1,
        "readback must be suppressed during write holdoff"
    );

    // Wait for debounce write + holdoff expiry, then simulate an external OSD change to 55%.
    tokio::time::sleep(Duration::from_millis(320)).await;
    transport.set_bus_value(7, 55);

    let after_holdoff = service
        .refresh_connector("DP-1", true)
        .await
        .expect("refreshed entry");
    assert_eq!(after_holdoff.percent, 55);
    assert_eq!(transport.get_calls().len(), 2);
    service.stop();
}

#[tokio::test]
async fn coalesces_writes_arriving_while_previous_i2c_write_is_in_flight() {
    let drm_dir = TempDir::new().expect("drm tempdir");
    let bl_dir = TempDir::new().expect("bl tempdir");
    fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

    let transport = Arc::new(
        InMemoryDdcTransport::new()
            .with_bus(7, 90)
            .with_set_delay(Duration::from_millis(80)),
    );
    let service = MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        transport.clone(),
        DEFAULT_BRIGHTNESS_CACHE_TTL,
        DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
        Duration::from_millis(20),
        Some(tokio::runtime::Handle::current()),
    );
    let _ = service
        .discover_and_refresh(&[sample_output("DP-1", false)])
        .await;

    // First write starts executing after 20ms debounce and remains in flight for 80ms.
    let _ = service.set_brightness("DP-1", 80).expect("write 80");
    tokio::time::sleep(Duration::from_millis(45)).await;

    // Burst 19 more writes while the first I2C command is still in flight.
    for step in 1..20u32 {
        let pct = 80 - step * 2;
        let _ = service.set_brightness("DP-1", pct).expect("burst write");
    }

    tokio::time::sleep(Duration::from_millis(220)).await;

    let calls = transport.set_calls();
    assert_eq!(calls, vec![(7, 80), (7, 42)]);
    assert_eq!(transport.max_concurrent_for_bus(7), 1);
    service.stop();
}

#[tokio::test]
async fn overlapping_refresh_and_write_on_same_bus_never_exceeds_single_in_flight_command() {
    let drm_dir = TempDir::new().expect("drm tempdir");
    let bl_dir = TempDir::new().expect("bl tempdir");
    fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

    let transport = Arc::new(
        InMemoryDdcTransport::new()
            .with_bus(7, 80)
            .with_get_delay(Duration::from_millis(70))
            .with_set_delay(Duration::from_millis(70)),
    );
    let service = MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        transport.clone(),
        DEFAULT_BRIGHTNESS_CACHE_TTL,
        DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
        Duration::from_millis(10),
        Some(tokio::runtime::Handle::current()),
    );
    let _ = service
        .discover_and_refresh(&[sample_output("DP-1", false)])
        .await;

    // Start a forced readback on bus 7 (holds bus lock for 70ms).
    let refresh_svc = service.clone();
    let refresh_task =
        tokio::spawn(async move { refresh_svc.refresh_connector("DP-1", true).await });

    // While the readback is in flight, enqueue writes on the same bus (debounce 10ms < 70ms).
    tokio::time::sleep(Duration::from_millis(15)).await;
    let _ = service.set_brightness("DP-1", 50).expect("set 50");
    let _ = service.set_brightness("DP-1", 40).expect("set 40");

    let _ = refresh_task.await.expect("refresh task join");
    tokio::time::sleep(Duration::from_millis(180)).await;

    assert_eq!(
        transport.max_concurrent_for_bus(7),
        1,
        "reads and writes on the same physical I2C bus must never overlap"
    );
    assert_eq!(transport.brightness_for_bus(7), Some(40));
    assert_eq!(
        service.get_cached("DP-1").map(|info| info.percent),
        Some(40)
    );
    service.stop();
}

fn assert_coalesced_writes(transport: &InMemoryDdcTransport) {
    let calls = transport.set_calls();
    assert!(
        !calls.is_empty() && calls.len() <= 2,
        "expected 1..=2 coalesced I2C writes, got {calls:?}"
    );
    assert_eq!(calls.last(), Some(&(7, 40)));
}
