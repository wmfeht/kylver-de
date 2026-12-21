// SPDX-License-Identifier: MIT

mod backlights;
mod detection;
mod providers;
mod writes;

use std::os::unix::fs::symlink;
use tempfile::TempDir;

use super::*;

fn sample_output(name: &str, internal: bool) -> OutputSummary {
    OutputSummary {
        name: name.to_owned(),
        width: 2560,
        height: 1440,
        refresh_mhz: 60_000,
        scale_120: 120,
        internal,
        ..OutputSummary::default()
    }
}

#[tokio::test]
async fn degrades_gracefully_to_unavailable_when_ddcutil_is_absent() {
    let drm_dir = TempDir::new().expect("drm tempdir");
    let bl_dir = TempDir::new().expect("bl tempdir");
    fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

    let missing_transport = Arc::new(DdcutilTransport::with_program(
        "/nonexistent/kylver-missing-ddcutil-binary",
        Duration::from_secs(1),
    ));
    let service = MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        missing_transport,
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
            available: false,
            percent: 100,
            backend: BrightnessBackend::Unavailable,
        })
    );
    assert!(service.set_brightness("DP-1", 50).is_err());
    service.stop();
}

#[tokio::test]
async fn discovers_mixed_internal_sysfs_and_external_ddc_fallback_and_handles_unplug() {
    let drm_dir = TempDir::new().expect("drm tempdir");
    let bl_dir = TempDir::new().expect("bl tempdir");

    let intel_bl = bl_dir.path().join("intel_backlight");
    fs::create_dir_all(&intel_bl).expect("mkdir backlight");
    fs::write(intel_bl.join("brightness"), "700\n").expect("write brightness");
    fs::write(intel_bl.join("max_brightness"), "1000\n").expect("write max_brightness");

    // No sysfs ddc symlink for HDMI-A-1 -> resolved via `ddcutil detect --terse` fallback.
    let transport = Arc::new(
        InMemoryDdcTransport::new()
            .with_bus(9, 62)
            .with_detected(vec![DdcDetectedDisplay {
                display_number: 1,
                bus: 9,
                connector: None,
                manufacturer: Some("DEL".to_owned()),
                model: Some("U2723QE".to_owned()),
                serial: Some("ABC987".to_owned()),
            }]),
    );
    let service = MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        transport,
        DEFAULT_BRIGHTNESS_CACHE_TTL,
        DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
        Duration::from_millis(20),
        Some(tokio::runtime::Handle::current()),
    );

    let mut ext = sample_output("HDMI-A-1", false);
    ext.model = "U2723QE".to_owned();
    ext.serial = "ABC987".to_owned();
    let internal = sample_output("eDP-1", true);

    let snap = service.discover_and_refresh(&[internal.clone(), ext]).await;
    assert_eq!(
        snap.get("eDP-1"),
        Some(&DisplayBrightnessInfo {
            connector: "eDP-1".to_owned(),
            available: true,
            percent: 70,
            backend: BrightnessBackend::Sysfs {
                device: "intel_backlight".to_owned(),
            },
        })
    );
    assert_eq!(
        snap.get("HDMI-A-1"),
        Some(&DisplayBrightnessInfo {
            connector: "HDMI-A-1".to_owned(),
            available: true,
            percent: 62,
            backend: BrightnessBackend::DdcCi { bus: 9 },
        })
    );

    // Adjusting internal panel writes asynchronously to mock sysfs with immediate optimistic value.
    let set_internal = service.set_brightness("eDP-1", 45).expect("set eDP-1");
    assert_eq!(set_internal.percent, 45);
    let bl_path = intel_bl.join("brightness");
    let deadline = Instant::now() + Duration::from_secs(1);
    while fs::read_to_string(&bl_path).ok().as_deref().map(str::trim) != Some("450")
        && Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        fs::read_to_string(&bl_path).expect("read sysfs").trim(),
        "450"
    );

    // Unplugging HDMI-A-1 removes it cleanly.
    let after_unplug = service.discover_and_refresh(&[internal]).await;
    assert!(after_unplug.contains_key("eDP-1"));
    assert!(!after_unplug.contains_key("HDMI-A-1"));
    service.stop();
}

#[test]
fn offline_service_is_hermetic_and_never_probes_host() {
    let service = MonitorBrightnessService::offline();
    assert!(service.is_offline());
    assert!(service.snapshot().is_empty());
    let outputs = [sample_output("DP-1", false)];
    assert!(!service.on_outputs_changed(&outputs));
    assert!(service.snapshot().is_empty());
}

#[tokio::test]
async fn degrades_gracefully_on_i2c_permission_denied_and_honors_cache_ttl() {
    let drm_dir = TempDir::new().expect("drm tempdir");
    let bl_dir = TempDir::new().expect("bl tempdir");
    fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

    // Permission denied degrades cleanly to Unavailable.
    let denied_transport = Arc::new(
        InMemoryDdcTransport::new()
            .with_bus(7, 50)
            .with_error(DdcError::PermissionDenied("EACCES /dev/i2c-7".to_owned())),
    );
    let denied_service = MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        denied_transport,
        DEFAULT_BRIGHTNESS_CACHE_TTL,
        DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
        Duration::from_millis(20),
        Some(tokio::runtime::Handle::current()),
    );
    let snap = denied_service
        .discover_and_refresh(&[sample_output("DP-1", false)])
        .await;
    assert_eq!(
        snap.get("DP-1"),
        Some(&DisplayBrightnessInfo::unavailable("DP-1"))
    );
    denied_service.stop();

    // Non-forced refresh within 30s TTL serves from cache without calling transport again.
    let cached_transport = Arc::new(InMemoryDdcTransport::new().with_bus(7, 72));
    let cached_service = MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        cached_transport.clone(),
        DEFAULT_BRIGHTNESS_CACHE_TTL,
        DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
        Duration::from_millis(20),
        Some(tokio::runtime::Handle::current()),
    );
    let _ = cached_service
        .discover_and_refresh(&[sample_output("DP-1", false)])
        .await;
    assert_eq!(cached_transport.get_calls().len(), 1);
    cached_transport.set_bus_value(7, 33);

    let cached_read = cached_service
        .refresh_connector("DP-1", false)
        .await
        .expect("cached entry");
    assert_eq!(cached_read.percent, 72);
    assert_eq!(cached_transport.get_calls().len(), 1);
    cached_service.stop();
}

#[tokio::test]
async fn stale_out_of_order_discovery_cannot_overwrite_newer_topology() {
    let drm_dir = TempDir::new().expect("drm tempdir");
    let bl_dir = TempDir::new().expect("bl tempdir");

    let intel_bl = bl_dir.path().join("intel_backlight");
    fs::create_dir_all(&intel_bl).expect("mkdir backlight");
    fs::write(intel_bl.join("brightness"), "700\n").expect("write brightness");
    fs::write(intel_bl.join("max_brightness"), "1000\n").expect("write max_brightness");

    // Slow fallback `detect_displays()` for HDMI-A-1 (no sysfs link).
    let transport = Arc::new(
        InMemoryDdcTransport::new()
            .with_bus(9, 55)
            .with_detect_delay(Duration::from_millis(140))
            .with_detected(vec![DdcDetectedDisplay {
                display_number: 1,
                bus: 9,
                connector: Some("HDMI-A-1".to_owned()),
                manufacturer: None,
                model: None,
                serial: None,
            }]),
    );
    let service = MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        transport,
        DEFAULT_BRIGHTNESS_CACHE_TTL,
        DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
        Duration::from_millis(20),
        Some(tokio::runtime::Handle::current()),
    );

    let ext = sample_output("HDMI-A-1", false);
    let internal = sample_output("eDP-1", true);

    // Start an older discovery directly so it enters the 140ms `detect_displays().await`
    // (cannot be aborted by `on_outputs_changed`, exercising the `discovery_gen` commit guard).
    let stale_service = service.clone();
    let stale_handle =
        tokio::spawn(async move { stale_service.discover_and_refresh(&[ext]).await });

    // Wait briefly so the older discovery is suspended inside `detect_displays().await`.
    tokio::time::sleep(Duration::from_millis(30)).await;

    // Newer hotplug/unplug topology arrives via `on_outputs_changed` -> only eDP-1 remains.
    assert!(service.on_outputs_changed(&[internal]));

    // Wait for both the newer discovery and the stale discovery to complete.
    let _ = stale_handle.await.expect("stale task join");
    tokio::time::sleep(Duration::from_millis(40)).await;

    let snap = service.snapshot();
    assert!(
        snap.contains_key("eDP-1"),
        "newer topology connector eDP-1 must be present: {snap:?}"
    );
    assert!(
        !snap.contains_key("HDMI-A-1"),
        "stale out-of-order discovery must not overwrite newer topology: {snap:?}"
    );
    service.stop();
}

#[tokio::test]
async fn stop_interrupts_slow_initial_discovery_immediately_and_saturates_extreme_delta() {
    let drm_dir = TempDir::new().expect("drm tempdir");
    let bl_dir = TempDir::new().expect("bl tempdir");
    fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

    // 1. Slow initial discovery is interrupted immediately on stop().
    let slow_transport = Arc::new(
        InMemoryDdcTransport::new()
            .with_bus(7, 50)
            .with_get_delay(Duration::from_secs(5)),
    );
    let slow_service = MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        slow_transport,
        Duration::from_secs(30),
        DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
        Duration::from_millis(20),
        Some(tokio::runtime::Handle::current()),
    );
    let running = Arc::new(AtomicBool::new(true));
    let slow_handle = slow_service.start(
        &tokio::runtime::Handle::current(),
        Arc::clone(&running),
        vec![sample_output("DP-1", false)],
    );
    tokio::time::sleep(Duration::from_millis(20)).await;
    let stop_started = Instant::now();
    slow_service.stop();
    tokio::time::timeout(Duration::from_millis(300), slow_handle)
        .await
        .expect("startup discovery must exit promptly on stop()")
        .expect("startup task join");
    assert!(stop_started.elapsed() < Duration::from_millis(300));

    // 2. Fast initial discovery completes and extreme adjust deltas saturate cleanly.
    let transport = Arc::new(InMemoryDdcTransport::new().with_bus(7, 50));
    let service = MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        transport,
        Duration::from_secs(30),
        DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
        Duration::from_millis(20),
        Some(tokio::runtime::Handle::current()),
    );
    let handle = service.start(
        &tokio::runtime::Handle::current(),
        Arc::clone(&running),
        vec![sample_output("DP-1", false)],
    );
    tokio::time::timeout(Duration::from_secs(1), handle)
        .await
        .expect("one-shot initial discovery must complete without polling forever")
        .expect("startup task join");
    assert_eq!(
        service
            .adjust_brightness("DP-1", i32::MAX)
            .expect("saturating +MAX")
            .percent,
        100
    );
    assert_eq!(
        service
            .adjust_brightness("DP-1", i32::MIN)
            .expect("saturating -MIN")
            .percent,
        1
    );
    service.stop();
}

#[tokio::test]
async fn idle_service_does_not_poll_ddc_while_on_demand_queries_hotplug_and_wake_refresh_stale_entries()
 {
    let drm_dir = TempDir::new().expect("drm tempdir");
    let bl_dir = TempDir::new().expect("bl tempdir");
    fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir DP-1");
    fs::create_dir_all(drm_dir.path().join("card0-HDMI-A-1/ddc/i2c-9")).expect("mkdir HDMI");

    let transport = Arc::new(
        InMemoryDdcTransport::new()
            .with_bus(7, 50)
            .with_bus(9, 44)
            .with_get_delay(Duration::from_millis(25)),
    );
    let cache_ttl = Duration::from_millis(45);
    let service = MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        transport.clone(),
        cache_ttl,
        Duration::from_millis(40),
        Duration::from_millis(10),
        Some(tokio::runtime::Handle::current()),
    );

    let running = Arc::new(AtomicBool::new(true));
    let start_handle = service.start(
        &tokio::runtime::Handle::current(),
        Arc::clone(&running),
        vec![sample_output("DP-1", false)],
    );
    tokio::time::timeout(Duration::from_secs(1), start_handle)
        .await
        .expect("initial discovery must finish")
        .expect("join initial discovery");

    assert_eq!(
        service.get_cached("DP-1").map(|info| info.percent),
        Some(50)
    );
    assert_eq!(transport.get_calls(), vec![7]);

    // Stay idle across 5x TTL: ZERO background DDC/CI polling reads may occur.
    tokio::time::sleep(cache_ttl * 5).await;
    assert_eq!(
        transport.get_calls(),
        vec![7],
        "idle MonitorBrightnessService must never poll ddcutil in the background"
    );

    check_on_demand_and_wake(&service, &transport).await;

    // Hotplugging HDMI-A-1 discovers and reads HDMI-A-1 while keeping fresh DP-1 cached.
    assert!(service.on_outputs_changed(&[
        sample_output("DP-1", false),
        sample_output("HDMI-A-1", false),
    ]));
    let hotplug_deadline = Instant::now() + Duration::from_secs(1);
    let hdmi_pending = || {
        service
            .get_cached("HDMI-A-1")
            .is_none_or(|i| !i.available || i.percent != 44)
    };
    while hdmi_pending() && Instant::now() < hotplug_deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(service.get_cached("HDMI-A-1").map(|i| i.percent), Some(44));
    assert_eq!(transport.get_calls(), vec![7, 7, 7, 9]);

    // Staying idle again across multiple TTLs incurs zero further reads.
    tokio::time::sleep(cache_ttl * 4).await;
    assert_eq!(transport.get_calls(), vec![7, 7, 7, 9]);

    service.stop();
}

#[tokio::test]
async fn stop_aborts_in_flight_slow_on_demand_refresh_cleanly() {
    let drm_dir = TempDir::new().expect("drm tempdir");
    let bl_dir = TempDir::new().expect("bl tempdir");
    fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir DP-1");

    let slow_transport = Arc::new(
        InMemoryDdcTransport::new()
            .with_bus(7, 88)
            .with_get_delay(Duration::from_millis(80)),
    );
    let service = MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        slow_transport.clone(),
        Duration::from_millis(40),
        DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
        Duration::from_millis(10),
        Some(tokio::runtime::Handle::current()),
    );

    service.set_connector_info(DisplayBrightnessInfo {
        connector: "DP-1".to_owned(),
        available: true,
        percent: 50,
        backend: BrightnessBackend::DdcCi { bus: 7 },
    });
    service.invalidate_cache(Some("DP-1"));

    start_slow_refresh(&service, &slow_transport).await;

    let stop_started = Instant::now();
    service.stop();
    assert!(stop_started.elapsed() < Duration::from_millis(100));

    // Sleep past the 80ms transport delay to prove the aborted task never completes or
    // overwrites the cached brightness.
    tokio::time::sleep(Duration::from_millis(120)).await;

    assert_refresh_aborted(&service);

    // Post-stop refresh requests are rejected and leave tracking state empty.
    assert!(!service.request_refresh_if_stale());
    assert!(!service.request_connector_refresh_if_stale("DP-1"));
    {
        let guard = service
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(guard.refresh_tasks.is_empty());
        assert!(guard.in_flight_refreshes.is_empty());
    }
}

async fn check_on_demand_and_wake(
    service: &MonitorBrightnessService,
    transport: &InMemoryDdcTransport,
) {
    // External OSD changed brightness to 82%; on-demand query refreshes once and deduplicates
    // concurrent requests while the refresh is in flight.
    transport.set_bus_value(7, 82);
    assert!(service.request_refresh_if_stale());
    assert!(
        !service.request_refresh_if_stale(),
        "duplicate refresh while in-flight must be coalesced"
    );
    let deadline = Instant::now() + Duration::from_secs(1);
    while service.get_cached("DP-1").map(|i| i.percent) != Some(82) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(service.get_cached("DP-1").map(|i| i.percent), Some(82));
    assert_eq!(transport.get_calls(), vec![7, 7]);

    // While fresh (within TTL), on-demand queries do not spawn any DDC/CI reads.
    transport.set_bus_value(7, 19);
    assert!(!service.request_refresh_if_stale());
    assert!(!service.request_connector_refresh_if_stale("DP-1"));
    assert_eq!(transport.get_calls(), vec![7, 7]);

    // Simulating DPMS off (invalidate_cache) + wake refreshes immediately without waiting TTL.
    service.invalidate_cache(Some("DP-1"));
    transport.set_bus_value(7, 61);
    assert!(service.request_connector_refresh_if_stale("DP-1"));
    let wake_deadline = Instant::now() + Duration::from_secs(1);
    while service.get_cached("DP-1").map(|i| i.percent) != Some(61)
        && Instant::now() < wake_deadline
    {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(service.get_cached("DP-1").map(|i| i.percent), Some(61));
    assert_eq!(transport.get_calls(), vec![7, 7, 7]);
}

async fn start_slow_refresh(
    service: &MonitorBrightnessService,
    slow_transport: &InMemoryDdcTransport,
) {
    assert!(service.request_refresh_if_stale());
    assert!(
        !service.request_refresh_if_stale(),
        "duplicate request while slow refresh is in flight must coalesce"
    );
    {
        let guard = service
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(guard.refresh_tasks.len(), 1);
        assert!(guard.in_flight_refreshes.contains("DP-1"));
    }

    // Wait until the spawned refresh task has entered `get_brightness` and is suspended.
    let started_deadline = Instant::now() + Duration::from_secs(1);
    while slow_transport.get_calls().is_empty() && Instant::now() < started_deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        slow_transport.get_calls(),
        vec![7],
        "slow refresh must be genuinely in flight before stop()"
    );
}

fn assert_refresh_aborted(service: &MonitorBrightnessService) {
    {
        let guard = service
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            guard.refresh_tasks.is_empty(),
            "stop() must drain and abort all refresh tasks"
        );
        assert!(
            guard.in_flight_refreshes.is_empty(),
            "stop() must leave in_flight_refreshes empty"
        );
    }
    assert_eq!(
        service.get_cached("DP-1").map(|i| i.percent),
        Some(50),
        "aborted slow refresh must not overwrite cached brightness"
    );
}
