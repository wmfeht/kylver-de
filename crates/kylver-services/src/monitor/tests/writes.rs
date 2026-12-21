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

    // Wait past the 30ms throttle + 15ms transport latency.
    tokio::time::sleep(Duration::from_millis(120)).await;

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

#[tokio::test]
async fn continuous_drag_applies_intermediate_and_final_values_live() {
    let drm_dir = TempDir::new().expect("drm tempdir");
    let bl_dir = TempDir::new().expect("bl tempdir");
    fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

    let transport = Arc::new(
        InMemoryDdcTransport::new()
            .with_bus(7, 10)
            .with_set_delay(Duration::from_millis(2)),
    );
    let service = MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        transport.clone(),
        DEFAULT_BRIGHTNESS_CACHE_TTL,
        DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
        Duration::from_millis(25),
        Some(tokio::runtime::Handle::current()),
    );
    let _ = service
        .discover_and_refresh(&[sample_output("DP-1", false)])
        .await;

    // Emit drag events steadily until at least 3 live writes land before the final step,
    // proving a paced throttle (rather than a resetting debounce) updates mid-drag without
    // relying on tight sleep timing under CPU load.
    let mut step = 0u32;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let pct = 15 + (step.min(16) * 5);
        let optimistic = service.set_brightness("DP-1", pct).expect("drag step");
        assert_eq!(optimistic.percent, pct);
        if transport.set_calls().len() >= 3 && step >= 3 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "expected live intermediate writes during continuous drag, got {:?}",
            transport.set_calls()
        );
        step += 1;
        tokio::time::sleep(Duration::from_millis(12)).await;
    }

    let final_target = 90u32;
    let _ = service
        .set_brightness("DP-1", final_target)
        .expect("final drag step");
    let settle_deadline = Instant::now() + Duration::from_secs(1);
    while transport.brightness_for_bus(7) != Some(final_target) && Instant::now() < settle_deadline
    {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let final_calls = transport.set_calls();
    assert!(
        final_calls.len() >= 3,
        "expected intermediate + final writes, got {final_calls:?}"
    );
    assert_eq!(final_calls.last(), Some(&(7, final_target)));
    assert_eq!(transport.brightness_for_bus(7), Some(final_target));
    assert_eq!(transport.max_concurrent_for_bus(7), 1);
    service.stop();
}

#[tokio::test]
async fn sysfs_writes_are_async_coalesce_and_reconcile_on_failure() {
    let drm_dir = TempDir::new().expect("drm tempdir");
    let bl_dir = TempDir::new().expect("bl tempdir");
    let intel_bl = bl_dir.path().join("intel_backlight");
    fs::create_dir_all(&intel_bl).expect("mkdir backlight");
    fs::write(intel_bl.join("brightness"), "500\n").expect("write brightness");
    fs::write(intel_bl.join("max_brightness"), "1000\n").expect("write max_brightness");

    let transport = Arc::new(InMemoryDdcTransport::new());
    let service = MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        transport,
        DEFAULT_BRIGHTNESS_CACHE_TTL,
        DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
        DEFAULT_SYSFS_WRITE_DEBOUNCE,
        Some(tokio::runtime::Handle::current()),
    );
    let _ = service
        .discover_and_refresh(&[sample_output("eDP-1", true)])
        .await;
    assert_eq!(
        service
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sysfs_write_debounce,
        DEFAULT_SYSFS_WRITE_DEBOUNCE
    );

    for target in 51..=85u32 {
        let opt = service.set_brightness("eDP-1", target).expect("set sysfs");
        assert_eq!(opt.percent, target);
    }

    let bl_path = intel_bl.join("brightness");
    let deadline = Instant::now() + Duration::from_secs(1);
    while fs::read_to_string(&bl_path).ok().as_deref().map(str::trim) != Some("850")
        && Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(fs::read_to_string(&bl_path).expect("read").trim(), "850");

    // Make brightness read-only while keeping max_brightness so fallback readback succeeds.
    let mut perms = fs::metadata(&bl_path).expect("metadata").permissions();
    let orig_perms = perms.clone();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o444);
    fs::set_permissions(&bl_path, perms).expect("set readonly");

    // Only root ignores 0o444; skip the permission-failure assertion when running as root.
    if fs::write(&bl_path, "100\n").is_err() {
        let opt = service.set_brightness("eDP-1", 20).expect("optimistic set");
        assert_eq!(opt.percent, 20);
        let reconcile_deadline = Instant::now() + Duration::from_secs(1);
        while service.get_cached("eDP-1").map(|i| i.percent) != Some(85)
            && Instant::now() < reconcile_deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            service.get_cached("eDP-1").map(|i| i.percent),
            Some(85),
            "failed sysfs write must reconcile back to actual hardware value"
        );
    }

    fs::set_permissions(&bl_path, orig_perms).expect("restore perms");
    service.stop();
}

#[tokio::test]
async fn ddc_allows_zero_percent_while_sysfs_clamps_to_one() {
    let drm_dir = TempDir::new().expect("drm tempdir");
    let bl_dir = TempDir::new().expect("bl tempdir");
    let intel_bl = bl_dir.path().join("intel_backlight");
    fs::create_dir_all(&intel_bl).expect("mkdir backlight");
    fs::write(intel_bl.join("brightness"), "500\n").expect("write brightness");
    fs::write(intel_bl.join("max_brightness"), "1000\n").expect("write max_brightness");
    fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

    let transport = Arc::new(InMemoryDdcTransport::new().with_bus(7, 50));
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
        .discover_and_refresh(&[sample_output("eDP-1", true), sample_output("DP-1", false)])
        .await;

    let ddc_opt = service.set_brightness("DP-1", 0).expect("ddc 0%");
    assert_eq!(ddc_opt.percent, 0);
    let sysfs_opt = service.set_brightness("eDP-1", 0).expect("sysfs 0%");
    assert_eq!(sysfs_opt.percent, 1);

    let deadline = Instant::now() + Duration::from_secs(1);
    while transport.brightness_for_bus(7) != Some(0) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(transport.brightness_for_bus(7), Some(0));
    assert_eq!(
        fs::read_to_string(intel_bl.join("brightness"))
            .expect("read")
            .trim(),
        "10"
    );
    service.stop();
}

#[tokio::test]
async fn transient_ddc_failure_clears_holdoff_and_reconciles_to_hardware() {
    let drm_dir = TempDir::new().expect("drm tempdir");
    let bl_dir = TempDir::new().expect("bl tempdir");
    fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

    let transport = Arc::new(InMemoryDdcTransport::new().with_bus(7, 75));
    let service = MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        transport.clone(),
        Duration::from_secs(30),
        Duration::from_secs(5),
        Duration::from_millis(10),
        Some(tokio::runtime::Handle::current()),
    );
    let _ = service
        .discover_and_refresh(&[sample_output("DP-1", false)])
        .await;

    transport.set_forced_set_error(Some(DdcError::CommandFailed("transient bus error".into())));
    let opt = service.set_brightness("DP-1", 25).expect("optimistic set");
    assert_eq!(opt.percent, 25);

    let deadline = Instant::now() + Duration::from_secs(1);
    while service.get_cached("DP-1").map(|i| i.percent) != Some(75) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        service.get_cached("DP-1").map(|i| i.percent),
        Some(75),
        "transient DDC/CI write failure must reconcile back to hardware brightness"
    );
    assert!(transport.get_calls().len() >= 2);
    service.stop();
}

#[tokio::test]
async fn unavailable_ddc_failure_detaches_worker_entry() {
    let drm_dir = TempDir::new().expect("drm tempdir");
    let bl_dir = TempDir::new().expect("bl tempdir");
    fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

    let transport = Arc::new(InMemoryDdcTransport::new().with_bus(7, 60));
    let service = MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        transport.clone(),
        Duration::from_secs(30),
        Duration::from_secs(5),
        Duration::from_millis(10),
        Some(tokio::runtime::Handle::current()),
    );
    let _ = service
        .discover_and_refresh(&[sample_output("DP-1", false)])
        .await;

    transport.set_forced_set_error(Some(DdcError::PermissionDenied("EACCES".into())));
    let _ = service.set_brightness("DP-1", 30).expect("set brightness");

    let deadline = Instant::now() + Duration::from_secs(1);
    while service.get_cached("DP-1").is_some_and(|i| i.available) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!service.get_cached("DP-1").expect("entry").available);
    let worker_count = service
        .inner
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .workers
        .len();
    assert_eq!(
        worker_count, 0,
        "finished unavailable worker must be removed"
    );
    service.stop();
}

#[tokio::test]
async fn sysfs_drag_away_and_back_to_in_flight_still_reconciles_on_failure() {
    let drm_dir = TempDir::new().expect("drm tempdir");
    let bl_dir = TempDir::new().expect("bl tempdir");
    let intel_bl = bl_dir.path().join("intel_backlight");
    fs::create_dir_all(&intel_bl).expect("mkdir backlight");
    let bl_path = intel_bl.join("brightness");
    fs::write(&bl_path, "850\n").expect("write brightness");
    fs::write(intel_bl.join("max_brightness"), "1000\n").expect("write max_brightness");

    let transport = Arc::new(InMemoryDdcTransport::new());
    let service = MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        transport,
        DEFAULT_BRIGHTNESS_CACHE_TTL,
        DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
        Duration::from_millis(80),
        Some(tokio::runtime::Handle::current()),
    );
    let _ = service
        .discover_and_refresh(&[sample_output("eDP-1", true)])
        .await;
    assert_eq!(
        service
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sysfs_write_debounce,
        Duration::from_millis(80)
    );

    // Seed an active in-flight write for 20% at gen 1 using a parked worker task so the
    // drag-away (50%) and drag-back (20%) sequence is 100% deterministic.
    let key = WriteDeviceKey::Sysfs("intel_backlight".to_owned());
    let gen1 = 1u64;
    {
        let mut q = BrightnessWriteQueue::with_min_percent(Duration::from_millis(80), 1);
        assert!(q.enqueue(20));
        assert_eq!(q.begin_dispatch(Instant::now()), Some(20));
        let queue = Arc::new(Mutex::new(DeviceQueue {
            inner: q,
            latest_gen: gen1,
            in_flight_gen: Some(gen1),
        }));
        let notify = Arc::new(Notify::new());
        let handle = tokio::spawn(std::future::pending::<()>());
        let mut st = service
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.workers.insert(
            key.clone(),
            DeviceWorker {
                queue,
                notify,
                handle,
            },
        );
        st.entries
            .get_mut("eDP-1")
            .expect("entry")
            .last_enqueued_gen = gen1;
        service.inner.write_gen.store(gen1, Ordering::Release);
    }

    let _ = service.set_brightness("eDP-1", 50).expect("drag away");
    let _ = service.set_brightness("eDP-1", 20).expect("drag back");

    let (recorded_gen, pending_val) = {
        let st = service
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let worker = st.workers.get(&key).expect("worker");
        let dq = worker
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            st.entries.get("eDP-1").expect("entry").last_enqueued_gen,
            dq.inner.pending(),
        )
    };
    assert_eq!(pending_val, None);
    assert_eq!(
        recorded_gen, gen1,
        "returning to in-flight value must preserve active generation"
    );

    let notified = service.inner.finish_sysfs_write(
        "intel_backlight",
        gen1,
        20,
        Err("permission denied".to_owned()),
        Some((850, 1000)),
    );
    assert!(notified);
    assert_eq!(service.get_cached("eDP-1").map(|i| i.percent), Some(85));

    service.stop();
}
