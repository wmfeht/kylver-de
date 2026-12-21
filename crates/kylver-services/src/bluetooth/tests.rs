// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{Notify, mpsc};
use zbus::zvariant::{OwnedValue, Value};

use super::monitor::{MonitorEvent, drive_monitor_loop};
use super::ops::{
    acquire_mutex_generation, classify_bluez_error_msg, drain_device_queue_with, queued_op,
    run_timed_op,
};
use super::*;

fn owned(val: impl Into<Value<'static>>) -> OwnedValue {
    OwnedValue::try_from(val.into()).expect("owned value")
}

fn sample_managed_objects(adapter_alias: &str, device_alias: &str) -> ManagedObjectMap {
    let mut objects: ManagedObjectMap = HashMap::new();

    let mut adapter_props = HashMap::new();
    adapter_props.insert("Alias".to_owned(), owned(adapter_alias.to_owned()));
    adapter_props.insert("Powered".to_owned(), owned(true));
    adapter_props.insert("Discovering".to_owned(), owned(true));
    let mut adapter_ifaces = HashMap::new();
    adapter_ifaces.insert(BLUEZ_ADAPTER_INTERFACE.to_owned(), adapter_props);
    objects.insert("/org/bluez/hci0".to_owned(), adapter_ifaces);

    let mut dev_props = HashMap::new();
    dev_props.insert("Address".to_owned(), owned("AA:BB:CC:DD:EE:01"));
    dev_props.insert("Alias".to_owned(), owned(device_alias.to_owned()));
    dev_props.insert("Paired".to_owned(), owned(true));
    dev_props.insert("Connected".to_owned(), owned(false));
    let mut dev_ifaces = HashMap::new();
    dev_ifaces.insert(BLUEZ_DEVICE_INTERFACE.to_owned(), dev_props);
    objects.insert(
        "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_01".to_owned(),
        dev_ifaces,
    );

    objects
}

#[test]
fn parses_bluez_objects_sorts_tiers_and_applies_incremental_deltas() {
    let mut objects: ManagedObjectMap = HashMap::new();

    let mut adapter_props = HashMap::new();
    adapter_props.insert("Alias".to_owned(), owned("kylver-bt"));
    adapter_props.insert("Powered".to_owned(), owned(true));
    let mut adapter_ifaces = HashMap::new();
    adapter_ifaces.insert(BLUEZ_ADAPTER_INTERFACE.to_owned(), adapter_props);
    objects.insert("/org/bluez/hci0".to_owned(), adapter_ifaces);

    let mut dev1_props = HashMap::new();
    dev1_props.insert("Address".to_owned(), owned("AA:BB:CC:DD:EE:01"));
    dev1_props.insert("Alias".to_owned(), owned("Zeta Earbuds"));
    dev1_props.insert("Paired".to_owned(), owned(true));
    dev1_props.insert("Connected".to_owned(), owned(false));
    let mut dev1_ifaces = HashMap::new();
    dev1_ifaces.insert(BLUEZ_DEVICE_INTERFACE.to_owned(), dev1_props);
    objects.insert(
        "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_01".to_owned(),
        dev1_ifaces,
    );

    let mut dev2_props = HashMap::new();
    dev2_props.insert("Address".to_owned(), owned("AA:BB:CC:DD:EE:02"));
    dev2_props.insert("Alias".to_owned(), owned("Alpha Headphones"));
    dev2_props.insert("Paired".to_owned(), owned(true));
    dev2_props.insert("Connected".to_owned(), owned(true));
    let mut bat2_props = HashMap::new();
    bat2_props.insert("Percentage".to_owned(), owned(85u8));
    let mut dev2_ifaces = HashMap::new();
    dev2_ifaces.insert(BLUEZ_DEVICE_INTERFACE.to_owned(), dev2_props);
    dev2_ifaces.insert(BLUEZ_BATTERY_INTERFACE.to_owned(), bat2_props);
    objects.insert(
        "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_02".to_owned(),
        dev2_ifaces,
    );

    let mut state = BluetoothState::from_managed_objects(&objects, true);
    let snap = state.snapshot();
    assert!(snap.available);
    assert_eq!(snap.adapters.len(), 1);
    assert_eq!(snap.devices.len(), 2);
    assert_eq!(snap.devices[0].alias, "Alpha Headphones");
    assert_eq!(snap.devices[0].battery_pct, Some(85));
    assert_eq!(snap.devices[1].alias, "Zeta Earbuds");

    let mut delta = HashMap::new();
    delta.insert("Percentage".to_owned(), owned(72u8));
    assert!(state.apply_properties_changed(
        "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_02",
        BLUEZ_BATTERY_INTERFACE,
        &delta,
        &[],
    ));
    assert_eq!(state.snapshot().devices[0].battery_pct, Some(72));
}

#[test]
fn validates_bluetooth_mac_addresses_and_adapter_paths() {
    assert_eq!(
        validate_bluetooth_address("aa:bb:cc:dd:ee:ff").expect("valid"),
        "AA:BB:CC:DD:EE:FF"
    );
    assert!(validate_bluetooth_address("not-a-mac").is_err());
    assert!(validate_bluetooth_address("GG:BB:CC:DD:EE:FF").is_err());
    assert_eq!(
        adapter_path_for_device("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF").as_deref(),
        Some("/org/bluez/hci0")
    );
    assert_eq!(adapter_path_for_device("/org/bluez/hci0"), None);
}

#[test]
fn ignored_properties_and_unchanged_values_return_no_change() {
    let objects = sample_managed_objects("kylver-bt", "WH-1000XM5");
    let mut state = BluetoothState::from_managed_objects(&objects, true);
    let path = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_01";

    let mut noise = HashMap::new();
    noise.insert("ManufacturerData".to_owned(), owned("beacon-blob"));
    noise.insert("TxPower".to_owned(), owned(4i16));
    assert_eq!(
        state.apply_properties_changed_kind(path, BLUEZ_DEVICE_INTERFACE, &noise, &[]),
        StateUpdateKind::NoChange
    );

    let mut rssi = HashMap::new();
    rssi.insert("RSSI".to_owned(), owned(-61i16));
    assert_eq!(
        state.apply_properties_changed_kind(path, BLUEZ_DEVICE_INTERFACE, &rssi, &[]),
        StateUpdateKind::Deferred
    );
    assert_eq!(
        state.apply_properties_changed_kind(path, BLUEZ_DEVICE_INTERFACE, &rssi, &[]),
        StateUpdateKind::NoChange
    );

    let mut connected = HashMap::new();
    connected.insert("Connected".to_owned(), owned(true));
    assert_eq!(
        state.apply_properties_changed_kind(path, BLUEZ_DEVICE_INTERFACE, &connected, &[]),
        StateUpdateKind::Immediate
    );
}

#[test]
fn error_classification_covers_rfkill_not_ready_and_daemon_gone() {
    let rfkill = classify_bluez_error_msg(
        "Adapter1.Powered",
        "org.bluez.Error.Failed: Operation not possible due to RF-kill",
    );
    assert!(rfkill.to_string().contains("rfkill"));

    let blocked = classify_bluez_error_msg("Adapter1.Powered", "org.bluez.Error.Blocked");
    assert!(blocked.to_string().contains("rfkill"));

    let adapter_full_blocked =
        classify_bluez_error_msg("org.bluez.Adapter1.Powered", "org.bluez.Error.Blocked");
    assert!(adapter_full_blocked.to_string().contains("rfkill"));

    let device_blocked = classify_bluez_error_msg("Device1.Connect", "org.bluez.Error.Blocked");
    assert!(
        !device_blocked.to_string().contains("rfkill"),
        "device-level Blocked must not be reported as adapter rfkill: {device_blocked}"
    );

    let generic_blocked = classify_bluez_error_msg("Device1.Pair", "pairing blocked by policy");
    assert!(
        !generic_blocked.to_string().contains("rfkill"),
        "generic blocked text must not be reported as adapter rfkill: {generic_blocked}"
    );

    let device_rfkill =
        classify_bluez_error_msg("Device1.Connect", "Operation not possible due to RF-kill");
    assert!(device_rfkill.to_string().contains("rfkill"));

    let not_ready = classify_bluez_error_msg("StartDiscovery", "org.bluez.Error.NotReady");
    assert!(not_ready.to_string().contains("not ready"));

    let gone = classify_bluez_error_msg(
        "Device1.Connect",
        "org.freedesktop.DBus.Error.ServiceUnknown",
    );
    assert!(gone.to_string().contains("unavailable"));
}

#[tokio::test]
async fn set_discoverable_updates_offline_snapshot_and_rejects_missing_adapter() {
    let bt = BluetoothService::offline();
    let err = bt
        .set_discoverable(true)
        .await
        .expect_err("offline BluetoothService with no adapter must fail");
    assert!(matches!(err, ServiceError::Dbus(_)));

    bt.set_snapshot(BluetoothSnapshot {
        available: true,
        adapters: vec![BluetoothAdapter {
            path: "/org/bluez/hci0".to_owned(),
            alias: "kylver-bt".to_owned(),
            powered: true,
            discovering: false,
            discoverable: false,
        }],
        devices: Vec::new(),
    });

    bt.set_discoverable(true)
        .await
        .expect("offline set_discoverable(true) must succeed");
    assert!(
        bt.snapshot()
            .default_adapter()
            .expect("adapter")
            .discoverable
    );

    bt.set_discoverable(false)
        .await
        .expect("offline set_discoverable(false) must succeed");
    assert!(
        !bt.snapshot()
            .default_adapter()
            .expect("adapter")
            .discoverable
    );
}

#[tokio::test]
async fn timed_op_aborts_stalled_call_and_releases_concurrency_guard() {
    let bt = BluetoothService::with_timeouts(BluetoothTimeouts {
        device_timeout: Duration::from_millis(40),
        control_timeout: Duration::from_millis(40),
        ..BluetoothTimeouts::default()
    });

    let start = Instant::now();
    let err = bt
        .run_guarded_test_device_op(
            "AA:BB:CC:DD:EE:01",
            DeviceCommand::Connect,
            std::future::pending::<Result<(), ServiceError>>(),
        )
        .await
        .expect_err("stalled connect must time out");

    assert!(
        err.to_string().contains("timed out"),
        "unexpected err: {err}"
    );
    assert!(
        start.elapsed() < Duration::from_millis(400),
        "timeout must return promptly, took {:?}",
        start.elapsed()
    );
    assert_eq!(bt.in_flight_device_ops(), 0);

    // Direct helper also enforces explicit timeout cleanly.
    let direct = run_timed_op::<(), _>(
        Duration::from_millis(20),
        "StartDiscovery",
        std::future::pending(),
    )
    .await
    .expect_err("direct timed op must expire");
    assert!(direct.to_string().contains("StartDiscovery"));
}

#[tokio::test]
async fn slow_device_connect_does_not_block_other_devices_disconnect_or_snapshots() {
    let bt = BluetoothService::with_timeouts(BluetoothTimeouts {
        device_timeout: Duration::from_secs(2),
        control_timeout: Duration::from_secs(2),
        ..BluetoothTimeouts::default()
    });
    let release = Arc::new(Notify::new());
    let started = Arc::new(Notify::new());

    let bt_a = bt.clone();
    let rel_a = Arc::clone(&release);
    let start_a = Arc::clone(&started);
    let task_a = tokio::spawn(async move {
        bt_a.run_guarded_test_device_op("AA:BB:CC:DD:EE:01", DeviceCommand::Connect, async move {
            start_a.notify_one();
            rel_a.notified().await;
            Ok(())
        })
        .await
    });
    started.notified().await;
    assert_eq!(bt.in_flight_device_ops(), 1);

    // Snapshot reads stay completely lock-free of D-Bus operations.
    let _ = bt.snapshot();

    // Duplicate Connect on device A fails fast instead of piling up.
    let dup = bt
        .run_guarded_test_device_op("AA:BB:CC:DD:EE:01", DeviceCommand::Connect, async {
            Ok(())
        })
        .await
        .expect_err("duplicate connect on same device must fail fast");
    assert!(dup.to_string().contains("already in progress"));

    // Disconnect on device A is allowed concurrently to cancel a stalled Connect.
    bt.run_guarded_test_device_op("AA:BB:CC:DD:EE:01", DeviceCommand::Disconnect, async {
        Ok(())
    })
    .await
    .expect("disconnect must bypass stalled connect");

    // Device B runs concurrently without waiting for device A.
    bt.run_guarded_test_device_op("AA:BB:CC:DD:EE:02", DeviceCommand::Connect, async {
        Ok(())
    })
    .await
    .expect("second device must run concurrently");

    release.notify_one();
    task_a.await.expect("join").expect("task_a");
    assert_eq!(bt.in_flight_device_ops(), 0);
}

#[tokio::test]
async fn delayed_pair_allows_cancel_pairing_rejects_duplicate_and_times_out() {
    let bt = BluetoothService::with_timeouts(BluetoothTimeouts {
        device_timeout: Duration::from_millis(250),
        control_timeout: Duration::from_millis(120),
        ..BluetoothTimeouts::default()
    });
    let release = Arc::new(Notify::new());
    let started = Arc::new(Notify::new());
    let bt_pair = bt.clone();
    let rel_pair = Arc::clone(&release);
    let start_pair = Arc::clone(&started);
    let pair_task = tokio::spawn(async move {
        bt_pair
            .run_guarded_test_device_op("AA:BB:CC:DD:EE:03", DeviceCommand::Pair, async move {
                start_pair.notify_one();
                rel_pair.notified().await;
                Ok(())
            })
            .await
    });
    started.notified().await;

    let dup = bt
        .run_guarded_test_device_op("AA:BB:CC:DD:EE:03", DeviceCommand::Pair, async { Ok(()) })
        .await
        .expect_err("duplicate Pair on same device must fail fast");
    assert!(dup.to_string().contains("already in progress"));

    bt.run_unblocked_test_cancel_pairing("AA:BB:CC:DD:EE:03", async { Ok(()) })
        .await
        .expect("CancelPairing must bypass active Pair slot");

    release.notify_one();
    pair_task
        .await
        .expect("join pair")
        .expect("delayed Pair succeeds once");
    assert_eq!(bt.in_flight_device_ops(), 0);

    let timed_out = bt
        .run_guarded_test_device_op(
            "AA:BB:CC:DD:EE:03",
            DeviceCommand::Pair,
            std::future::pending::<Result<(), ServiceError>>(),
        )
        .await
        .expect_err("stalled Pair must time out");
    assert!(timed_out.to_string().contains("Device1.Pair timed out"));
    assert_eq!(bt.in_flight_device_ops(), 0);
}

#[tokio::test]
async fn monitor_recovers_from_absent_daemon_disconnect_and_restart() {
    let bt = BluetoothService::with_timeouts(BluetoothTimeouts {
        signal_debounce: Duration::from_millis(25),
        signal_max_delay: Duration::from_millis(60),
        resync_retry_delay: Duration::from_millis(25),
        ..BluetoothTimeouts::default()
    });
    let running = Arc::new(AtomicBool::new(true));
    let published: Arc<Mutex<Vec<BluetoothSnapshot>>> = Arc::new(Mutex::new(Vec::new()));
    let pub_cb = Arc::clone(&published);
    let on_change: Arc<dyn Fn(BluetoothSnapshot) + Send + Sync> = Arc::new(move |snap| {
        pub_cb
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(snap);
    });

    // Fetch script:
    // 0: startup -> daemon absent (None)
    // 1: first OwnerChanged(true) -> adapter v1 + device v1
    // 2: restart OwnerChanged(true) -> transient startup failure (None)
    // 3: automatic retry -> adapter v2 + device v2
    let fetch_call = Arc::new(AtomicUsize::new(0));
    let (tx, mut rx) = mpsc::unbounded_channel::<MonitorEvent>();
    let stream = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx));

    let bt_loop = bt.clone();
    let run_loop = Arc::clone(&running);
    let fetch_counter = Arc::clone(&fetch_call);
    let handle = tokio::spawn(async move {
        let is_active = || run_loop.load(Ordering::Acquire);
        drive_monitor_loop(
            &bt_loop,
            stream,
            || {
                let n = fetch_counter.fetch_add(1, Ordering::AcqRel);
                async move {
                    match n {
                        0 | 2 => None,
                        1 => Some(sample_managed_objects("hci0-v1", "Earbuds v1")),
                        _ => Some(sample_managed_objects("hci0-v2", "Headphones v2")),
                    }
                }
            },
            || async { false },
            &is_active,
            &on_change,
        )
        .await;
    });

    tokio::time::sleep(Duration::from_millis(25)).await;
    assert!(
        !bt.snapshot().available,
        "must stay offline while daemon absent"
    );

    // 1. Daemon comes online.
    tx.send(MonitorEvent::OwnerChanged { online: true })
        .expect("send online");
    wait_for(|| bt.snapshot().available).await;
    assert_eq!(bt.snapshot().adapters[0].alias, "hci0-v1");
    assert_eq!(bt.snapshot().devices[0].alias, "Earbuds v1");

    // 2. Daemon vanishes -> state clears immediately and in-flight generation bumps.
    let gen_before = acquire_mutex_generation(&bt.inner.in_flight);
    tx.send(MonitorEvent::OwnerChanged { online: false })
        .expect("send offline");
    wait_for(|| !bt.snapshot().available).await;
    assert!(bt.snapshot().adapters.is_empty());
    assert!(bt.snapshot().devices.is_empty());
    assert!(acquire_mutex_generation(&bt.inner.in_flight) > gen_before);

    // 3. Daemon restarts with transient first fetch failure -> retries and recovers cleanly.
    tx.send(MonitorEvent::OwnerChanged { online: true })
        .expect("send restart");
    wait_for(|| {
        bt.snapshot()
            .default_adapter()
            .is_some_and(|a| a.alias == "hci0-v2")
    })
    .await;
    assert_eq!(bt.snapshot().devices.len(), 1);
    assert_eq!(bt.snapshot().devices[0].alias, "Headphones v2");

    bt.stop();
    running.store(false, Ordering::Release);
    handle.await.expect("monitor join");
}

#[tokio::test]
async fn monitor_coalesces_scanning_rssi_bursts_and_flushes_urgent_changes_immediately() {
    let bt = BluetoothService::with_timeouts(BluetoothTimeouts {
        signal_debounce: Duration::from_millis(50),
        signal_max_delay: Duration::from_millis(120),
        resync_retry_delay: Duration::from_millis(50),
        ..BluetoothTimeouts::default()
    });
    let running = Arc::new(AtomicBool::new(true));
    let publish_count = Arc::new(AtomicUsize::new(0));
    let count_cb = Arc::clone(&publish_count);
    let on_change: Arc<dyn Fn(BluetoothSnapshot) + Send + Sync> = Arc::new(move |_| {
        count_cb.fetch_add(1, Ordering::AcqRel);
    });

    let (tx, mut rx) = mpsc::unbounded_channel::<MonitorEvent>();
    let stream = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx));
    let bt_loop = bt.clone();
    let run_loop = Arc::clone(&running);

    let handle = tokio::spawn(async move {
        let is_active = || run_loop.load(Ordering::Acquire);
        drive_monitor_loop(
            &bt_loop,
            stream,
            || async { Some(sample_managed_objects("kylver-bt", "WH-1000XM5")) },
            || async { false },
            &is_active,
            &on_change,
        )
        .await;
    });

    wait_for(|| bt.snapshot().available).await;
    publish_count.store(0, Ordering::Release);

    // Flood 40 rapid RSSI updates + 10 nearby unpaired BLE beacons.
    for i in 0..40i16 {
        let mut props = HashMap::new();
        props.insert("RSSI".to_owned(), owned(-90 + i));
        tx.send(MonitorEvent::PropertiesChanged {
            path: "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_01".to_owned(),
            interface: BLUEZ_DEVICE_INTERFACE.to_owned(),
            changed: props,
            invalidated: Vec::new(),
        })
        .expect("send rssi");
    }
    for i in 0..10u8 {
        let mut dev_props = HashMap::new();
        dev_props.insert(
            "Address".to_owned(),
            owned(format!("DE:AD:BE:EF:00:{i:02X}")),
        );
        dev_props.insert("Alias".to_owned(), owned(format!("Beacon {i}")));
        let mut ifaces = HashMap::new();
        ifaces.insert(BLUEZ_DEVICE_INTERFACE.to_owned(), dev_props);
        tx.send(MonitorEvent::InterfacesAdded {
            path: format!("/org/bluez/hci0/dev_DE_AD_BE_EF_00_{i:02X}"),
            interfaces: ifaces,
        })
        .expect("send beacon");
    }

    // Wait for debounce window to flush once.
    wait_for(|| bt.snapshot().devices.len() == 11).await;
    let burst_publishes = publish_count.load(Ordering::Acquire);
    assert!(
        (1..=3).contains(&burst_publishes),
        "50 scanning signals should coalesce into 1..=3 publishes, got {burst_publishes}"
    );
    let primary = bt
        .snapshot()
        .devices
        .into_iter()
        .find(|d| d.address == "AA:BB:CC:DD:EE:01")
        .expect("primary device");
    assert_eq!(primary.rssi, Some(-51));

    // Urgent structural change (Connected = true) flushes immediately without debounce delay.
    let urgent_start = Instant::now();
    let mut conn_props = HashMap::new();
    conn_props.insert("Connected".to_owned(), owned(true));
    tx.send(MonitorEvent::PropertiesChanged {
        path: "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_01".to_owned(),
        interface: BLUEZ_DEVICE_INTERFACE.to_owned(),
        changed: conn_props,
        invalidated: Vec::new(),
    })
    .expect("send connected");
    wait_for(|| bt.snapshot().devices.first().is_some_and(|d| d.connected)).await;
    assert!(
        urgent_start.elapsed() < Duration::from_millis(40),
        "urgent Connected transition should flush immediately, took {:?}",
        urgent_start.elapsed()
    );

    bt.stop();
    running.store(false, Ordering::Release);
    handle.await.expect("monitor join");
}

#[tokio::test]
async fn powered_off_and_missing_adapter_prechecks_fail_fast() {
    let bt = BluetoothService::offline();
    assert!(bt.precheck_powered().is_err());
    assert!(bt.precheck_discovery(true).is_err());
    assert!(bt.precheck_device("AA:BB:CC:DD:EE:01").is_err());
    assert!(bt.set_powered(true).await.is_err());
    assert!(bt.set_discovery(true).await.is_err());
    assert!(bt.connect("AA:BB:CC:DD:EE:01").await.is_err());
}

#[tokio::test]
async fn device_queue_runs_in_order_and_skips_followups_when_pair_fails() {
    let bt = BluetoothService::offline();
    let generation = acquire_mutex_generation(&bt.inner.in_flight);
    let (tx, rx) = mpsc::channel(8);
    let queue_id = bt
        .inner
        .device_queues
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert_for_test("AA:BB:CC:DD:EE:01".to_owned(), tx.clone());
    let executed = Arc::new(Mutex::new(Vec::<DeviceCommand>::new()));
    let results = Arc::new(Mutex::new(Vec::<DeviceOpOutcome>::new()));

    for cmd in [
        DeviceCommand::Pair,
        DeviceCommand::SetTrusted(true),
        DeviceCommand::Connect,
    ] {
        let res_log = Arc::clone(&results);
        tx.send(queued_op(cmd, move |outcome| {
            res_log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(outcome);
        }))
        .await
        .expect("enqueue");
    }
    drop(tx);

    let exec_log = Arc::clone(&executed);
    drain_device_queue_with(
        bt.clone(),
        "AA:BB:CC:DD:EE:01".to_owned(),
        queue_id,
        generation,
        rx,
        move |_addr, cmd| {
            let log = Arc::clone(&exec_log);
            async move {
                log.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(cmd);
                Err(ServiceError::Dbus("pair timed out".to_owned()))
            }
        },
    )
    .await;

    let ran = executed
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(ran, vec![DeviceCommand::Pair]);

    let outcomes = results
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(outcomes.len(), 3);
    assert!(matches!(
        &outcomes[0],
        DeviceOpOutcome::Failed(err) if err.to_string().contains("pair timed out")
    ));
    assert!(matches!(
        &outcomes[1],
        DeviceOpOutcome::Skipped(reason) if reason.contains("skipped")
    ));
    assert!(matches!(
        &outcomes[2],
        DeviceOpOutcome::Skipped(reason) if reason.contains("skipped")
    ));
    assert_eq!(
        bt.inner
            .device_queues
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry_id("AA:BB:CC:DD:EE:01"),
        None
    );
}

#[tokio::test]
async fn device_queue_stops_on_generation_reset_and_preserves_new_queue_entry() {
    let bt = BluetoothService::offline();
    let address = "AA:BB:CC:DD:EE:01".to_owned();
    let old_gen = acquire_mutex_generation(&bt.inner.in_flight);
    let (old_tx, old_rx) = mpsc::channel(8);
    let old_id = bt
        .inner
        .device_queues
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert_for_test(address.clone(), old_tx.clone());

    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let executed = Arc::new(Mutex::new(Vec::<DeviceCommand>::new()));
    let outcomes = Arc::new(Mutex::new(Vec::<DeviceOpOutcome>::new()));

    for cmd in [DeviceCommand::Pair, DeviceCommand::Connect] {
        let out_log = Arc::clone(&outcomes);
        old_tx
            .send(queued_op(cmd, move |outcome| {
                out_log
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(outcome);
            }))
            .await
            .expect("enqueue old");
    }
    drop(old_tx);

    let bt_drain = bt.clone();
    let addr_drain = address.clone();
    let exec_log = Arc::clone(&executed);
    let start_sig = Arc::clone(&started);
    let rel_sig = Arc::clone(&release);
    let drain_task = tokio::spawn(async move {
        drain_device_queue_with(
            bt_drain,
            addr_drain,
            old_id,
            old_gen,
            old_rx,
            move |_addr, cmd| {
                let log = Arc::clone(&exec_log);
                let s = Arc::clone(&start_sig);
                let r = Arc::clone(&rel_sig);
                async move {
                    log.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(cmd);
                    s.notify_one();
                    r.notified().await;
                    Ok(())
                }
            },
        )
        .await;
    });

    started.notified().await;
    bt.reset_in_flight();

    let (new_tx, _new_rx) = mpsc::channel(8);
    let new_id = bt
        .inner
        .device_queues
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert_for_test(address.clone(), new_tx);
    assert_ne!(old_id, new_id);

    release.notify_one();
    drain_task.await.expect("old drain join");

    let ran = executed
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(
        ran,
        vec![DeviceCommand::Pair],
        "buffered ops must not execute after reset_in_flight"
    );

    let out = outcomes
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(out.len(), 2);
    assert!(matches!(&out[0], DeviceOpOutcome::Completed));
    assert!(matches!(&out[1], DeviceOpOutcome::Skipped(_)));

    assert_eq!(
        bt.inner
            .device_queues
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry_id(&address),
        Some(new_id),
        "stale drain must not remove a newer queue entry for the same address"
    );
}

#[tokio::test]
async fn monitor_retries_initial_failure_when_owned_and_defers_incremental_while_pending() {
    let bt = BluetoothService::with_timeouts(BluetoothTimeouts {
        signal_debounce: Duration::from_millis(10),
        signal_max_delay: Duration::from_millis(20),
        resync_retry_delay: Duration::from_millis(40),
        ..BluetoothTimeouts::default()
    });
    let running = Arc::new(AtomicBool::new(true));
    let published: Arc<Mutex<Vec<BluetoothSnapshot>>> = Arc::new(Mutex::new(Vec::new()));
    let pub_cb = Arc::clone(&published);
    let on_change: Arc<dyn Fn(BluetoothSnapshot) + Send + Sync> = Arc::new(move |snap| {
        pub_cb
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(snap);
    });

    let fetch_call = Arc::new(AtomicUsize::new(0));
    let (tx, mut rx) = mpsc::unbounded_channel::<MonitorEvent>();
    let stream = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx));

    let bt_loop = bt.clone();
    let run_loop = Arc::clone(&running);
    let fetch_counter = Arc::clone(&fetch_call);
    let handle = tokio::spawn(async move {
        let is_active = || run_loop.load(Ordering::Acquire);
        drive_monitor_loop(
            &bt_loop,
            stream,
            || {
                let n = fetch_counter.fetch_add(1, Ordering::AcqRel);
                async move {
                    if n == 0 {
                        None
                    } else {
                        Some(sample_managed_objects("hci0-init", "Init Device"))
                    }
                }
            },
            || async { true },
            &is_active,
            &on_change,
        )
        .await;
    });

    // Inject an incremental InterfacesAdded while retry is pending.
    let mut adapter_props = HashMap::new();
    adapter_props.insert("Alias".to_owned(), owned("partial-hci0"));
    adapter_props.insert("Powered".to_owned(), owned(true));
    let mut ifaces = HashMap::new();
    ifaces.insert(BLUEZ_ADAPTER_INTERFACE.to_owned(), adapter_props);
    tx.send(MonitorEvent::InterfacesAdded {
        path: "/org/bluez/hci0".to_owned(),
        interfaces: ifaces,
    })
    .expect("send incremental");

    wait_for(|| bt.snapshot().available).await;
    assert_eq!(bt.snapshot().adapters[0].alias, "hci0-init");

    {
        let snaps = published
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for snap in snaps.iter() {
            assert!(
                snap.available || (snap.adapters.is_empty() && snap.devices.is_empty()),
                "must never publish available=false with populated adapters/devices: {snap:?}"
            );
        }
    }

    bt.stop();
    running.store(false, Ordering::Release);
    handle.await.expect("monitor join");
}

#[tokio::test]
async fn monitor_stop_cancels_in_flight_fetch_promptly() {
    let bt = BluetoothService::with_timeouts(BluetoothTimeouts {
        query_timeout: Duration::from_secs(5),
        ..BluetoothTimeouts::default()
    });
    let running = Arc::new(AtomicBool::new(true));
    let fetch_started = Arc::new(Notify::new());
    let fetch_count = Arc::new(AtomicUsize::new(0));
    let on_change: Arc<dyn Fn(BluetoothSnapshot) + Send + Sync> = Arc::new(|_| {});

    let (tx, mut rx) = mpsc::unbounded_channel::<MonitorEvent>();
    let stream = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx));
    let bt_loop = bt.clone();
    let run_loop = Arc::clone(&running);
    let started_sig = Arc::clone(&fetch_started);
    let counter = Arc::clone(&fetch_count);

    let handle = tokio::spawn(async move {
        let is_active = || run_loop.load(Ordering::Acquire);
        drive_monitor_loop(
            &bt_loop,
            stream,
            || {
                let n = counter.fetch_add(1, Ordering::AcqRel);
                let s = Arc::clone(&started_sig);
                async move {
                    if n == 0 {
                        None
                    } else {
                        s.notify_one();
                        std::future::pending().await
                    }
                }
            },
            || async { false },
            &is_active,
            &on_change,
        )
        .await;
    });

    tx.send(MonitorEvent::OwnerChanged { online: true })
        .expect("send online");
    fetch_started.notified().await;

    let stop_start = Instant::now();
    bt.stop();
    tokio::time::timeout(Duration::from_millis(300), handle)
        .await
        .expect("monitor loop must stop promptly during stalled fetch")
        .expect("monitor join");
    assert!(stop_start.elapsed() < Duration::from_millis(300));
}

async fn wait_for(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !predicate() {
        assert!(Instant::now() < deadline, "timed out waiting for condition");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}
