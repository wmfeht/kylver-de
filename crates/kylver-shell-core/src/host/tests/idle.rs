// SPDX-License-Identifier: MIT

use super::*;
use kylver_luau::{ManifestSource, MonitorCtx, NoopHostBridge, ViewNode};
use kylver_protocol::ipc::CompositorSnapshot;

fn load_stay_awake(runtime: &mut TestHost) {
    let bridge = Arc::new(
        crate::RealHostBridge::new(
            runtime.hub.clone(),
            ShellDispatcher::noop(),
            Arc::clone(&runtime.popups),
        )
        .with_offline_io_sandbox(true),
    );
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions");
    let mut mgr = ExtensionManager::with_dirs(bridge, Some(dir), None);
    assert!(mgr.discover_and_load().is_empty());
    mgr.set_enabled("kylver.indicators", false)
        .expect("disable indicators");
    runtime.extensions = Some(Arc::new(Mutex::new(mgr)));
}

fn publish_holds(runtime: &mut TestHost, apps: &[&str], dpms_on: bool) {
    let snapshot = CompositorSnapshot {
        wayland_inhibitors: apps.iter().map(|app| (*app).to_owned()).collect(),
        dpms_on,
        ..Default::default()
    };
    runtime
        .wayland
        .push_event(WaylandEvent::StateSnapshot(Box::new(snapshot)));
    runtime.process_wayland_events();
}

fn idle_command(
    runtime: &mut TestHost,
    records: &Records,
    seq: u32,
    action: &str,
) -> (bool, serde_json::Value) {
    runtime.wayland.push_event(WaylandEvent::ShellCommand {
        seq,
        target: "idle".to_owned(),
        action: action.to_owned(),
        args_json: "[]".to_owned(),
    });
    runtime.process_wayland_events();
    let (received, ok, payload) = records
        .lock()
        .expect("records")
        .shell_replies
        .pop()
        .expect("reply");
    assert_eq!(received, seq);
    (ok, serde_json::from_str(&payload).expect("idle reply"))
}

#[test]
fn stay_awake_idle_ipc_works_without_bar_placement() {
    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    load_stay_awake(&mut runtime);
    publish_holds(&mut runtime, &["Game"], true);
    for (seq, action, manual) in [(1, "on", true), (2, "off", false), (3, "status", false)] {
        let (ok, reply) = idle_command(&mut runtime, &records, seq, action);
        assert!(ok, "{reply}");
        assert_eq!(reply["active"], true);
        assert_eq!(reply["inhibited"], true);
        assert_eq!(runtime.hub.idle().snapshot().stay_awake, manual);
    }
}

#[test]
fn stay_awake_idle_ipc_rejects_invalid_actions() {
    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    load_stay_awake(&mut runtime);
    let (ok, reply) = idle_command(&mut runtime, &records, 1, "invalid");
    assert!(!ok, "{reply}");
    assert_eq!(reply["error"], "unknown idle action: invalid");
}

#[test]
fn stay_awake_idle_ipc_reports_service_errors() {
    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    let mut mgr = ExtensionManager::with_dirs(Arc::new(NoopHostBridge), None, None);
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions/kylver.stay-awake");
    mgr.load_extension_dir(&dir, ManifestSource::Bundled)
        .expect("Stay Awake");
    runtime.extensions = Some(Arc::new(Mutex::new(mgr)));
    let (ok, reply) = idle_command(&mut runtime, &records, 1, "toggle");
    assert!(!ok, "{reply}");
    assert!(
        reply["error"]
            .as_str()
            .expect("service error")
            .contains("service.idle.toggle"),
        "{reply}"
    );
}

fn widget_tip(extensions: &Mutex<ExtensionManager>) -> String {
    let button = extensions
        .lock()
        .expect("manager")
        .render_bar("kylver.stay-awake", &MonitorCtx::default());
    let Some(ViewNode::BarIconButton { props, .. }) = button else {
        panic!("missing Stay Awake button");
    };
    props.events.tooltip.expect("tooltip")
}

fn check_wayland_release(mut runtime: TestHost, records: &Records, remaining: &str) {
    publish_holds(&mut runtime, &["Game"], true);
    load_stay_awake(&mut runtime);
    let extensions = Arc::clone(runtime.extensions.as_ref().expect("extensions"));
    assert!(widget_tip(&extensions).contains("Game"));
    runtime.handle_action(ShellAction::SetDpms {
        mode: DpmsMode::Off,
        output_name: None,
    });
    runtime.wayland.push_event(WaylandEvent::DpmsChanged {
        output_name: "eDP-1".to_owned(),
        powered: false,
    });
    runtime.process_wayland_events();
    let previous = std::mem::take(&mut records.lock().expect("records").dpms_calls);
    assert_eq!(previous, [(DpmsMode::Off, None)]);

    let (tx, rx) = std::sync::mpsc::channel();
    let _guard = crate::wire_service_events_to_extensions(
        &runtime.hub,
        Arc::clone(&extensions),
        ShellDispatcher::from_mpsc(tx),
    );
    publish_holds(&mut runtime, &[], false);
    rx.recv_timeout(Duration::from_secs(2))
        .expect("widget redraw");
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let tip = widget_tip(&extensions);
        if tip == remaining || std::time::Instant::now() >= deadline {
            assert_eq!(tip, remaining);
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let rec = records.lock().expect("records");
    assert_eq!(rec.dpms_calls, []);
    assert!(runtime.hub.idle().monitor_status().dpms_off);
}

#[test]
fn stay_awake_wayland_release_preserves_dpms_off_with_manual_hold() {
    let (runtime, records) = new_test_host(DisplayCutouts::empty());
    runtime.hub.set_stay_awake(true).expect("manual hold");
    check_wayland_release(runtime, &records, "Stay Awake: On (Manual)");
}

#[test]
fn stay_awake_wayland_release_preserves_dpms_off_with_dbus_hold() {
    let (runtime, records) = new_test_host(DisplayCutouts::empty());
    runtime.hub.idle().set_local_screensaver_owned(true);
    let iface = runtime.hub.idle().screensaver_interface();
    iface
        .inhibit_for_owner(":1.5", "mpv", "Video")
        .expect("lease");
    runtime.hub.sync_service_snapshots();
    check_wayland_release(runtime, &records, "Idle inhibited by mpv (Video)");
}

#[test]
fn host_runtime_idle_pipeline_dpms_lock_and_config_hot_reload() {
    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    runtime.arm_idle_timers();

    {
        let rec = records.lock().expect("records");
        assert_eq!(
            rec.idle_timeouts,
            vec![
                (IdleNotificationKind::Dim, 150_000),
                (IdleNotificationKind::Dpms, 300_000),
                (IdleNotificationKind::Lock, 300_000),
            ]
        );
        assert_eq!(
            rec.cleared_idle_timeouts,
            vec![IdleNotificationKind::Suspend]
        );
    }

    // Equal dpms/lock timeout emits Lock then DpmsOff via HostTransport.
    runtime.wayland.push_event(WaylandEvent::IdleChanged {
        kind: IdleNotificationKind::Dpms,
        idled: true,
    });
    runtime.process_wayland_events();
    {
        let rec = records.lock().expect("records");
        assert_eq!(rec.lock_calls, 1);
        assert_eq!(rec.dpms_calls, vec![(DpmsMode::Off, None)]);
    }

    // LockStateChanged & DpmsChanged update IdleService live lock status.
    runtime.wayland.push_event(WaylandEvent::LockStateChanged {
        locked: true,
        secure: true,
    });
    runtime.wayland.push_event(WaylandEvent::DpmsChanged {
        output_name: "eDP-1".to_owned(),
        powered: false,
    });
    runtime.process_wayland_events();
    let lock_stat = runtime.hub.idle().lock_status();
    assert!(lock_stat.locked);
    assert!(lock_stat.secure);
    assert!(!lock_stat.dpms_on);

    wake_and_lock(&mut runtime, &records);
    reload_idle_config(&mut runtime, &records);
    // Unplugging AC while already suspend-idled re-arms timers so auto-suspend can fire.
    runtime.wayland.push_event(WaylandEvent::IdleChanged {
        kind: IdleNotificationKind::Suspend,
        idled: true,
    });
    runtime.process_wayland_events();
    records.lock().expect("records").idle_timeouts.clear();

    let mut battery_snap = (*runtime.latest_snapshot).clone();
    battery_snap.power.on_battery = true;
    battery_snap.slices.power += 1;
    runtime.apply_service_snapshot(Arc::new(battery_snap));
    assert_eq!(
        records.lock().expect("records").idle_timeouts,
        vec![
            (IdleNotificationKind::Dim, 45_000),
            (IdleNotificationKind::Dpms, 90_000),
            (IdleNotificationKind::Lock, 120_000),
            (IdleNotificationKind::Suspend, 600_000),
        ]
    );
}

fn wake_and_lock(runtime: &mut TestHost, records: &Records) {
    // SimulateUserActivity wakes DPMS without unlocking AND re-arms ext-idle-notify-v1 timers.
    records.lock().expect("records").idle_timeouts.clear();
    runtime.handle_action(ShellAction::SimulateUserActivity);
    assert_eq!(
        records.lock().expect("records").dpms_calls,
        vec![(DpmsMode::Off, None), (DpmsMode::On, None)]
    );
    assert_eq!(
        records.lock().expect("records").idle_timeouts,
        vec![
            (IdleNotificationKind::Dim, 150_000),
            (IdleNotificationKind::Dpms, 300_000),
            (IdleNotificationKind::Lock, 300_000),
        ]
    );

    // Explicit RequestLock and SetDpms actions flow through HostTransport.
    runtime.handle_action(ShellAction::RequestLock);
    runtime.handle_action(ShellAction::SetDpms {
        mode: DpmsMode::Toggle,
        output_name: Some("eDP-1".to_owned()),
    });
    {
        let rec = records.lock().expect("records");
        assert_eq!(rec.lock_calls, 2);
        assert_eq!(
            rec.dpms_calls.last(),
            Some(&(DpmsMode::Toggle, Some("eDP-1".to_owned())))
        );
    }
}

fn reload_idle_config(runtime: &mut TestHost, records: &Records) {
    // Config hot-reload re-arms ext-idle-notify-v1 timers with new deadlines.
    records.lock().expect("records").idle_timeouts.clear();
    let mut next_snap = (*runtime.latest_snapshot).clone();
    next_snap.config.idle.screensaver_secs = 45;
    next_snap.config.idle.dpms_secs = 90;
    next_snap.config.idle.lock_secs = 120;
    next_snap.config.idle.suspend_secs = 600;
    next_snap.slices.config += 1;
    runtime.apply_service_snapshot(Arc::new(next_snap));
    assert_eq!(
        records.lock().expect("records").idle_timeouts,
        vec![
            (IdleNotificationKind::Dim, 45_000),
            (IdleNotificationKind::Dpms, 90_000),
            (IdleNotificationKind::Lock, 120_000),
            (IdleNotificationKind::Suspend, 600_000),
        ]
    );

    // Inhibited -> uninhibited transition re-arms ext-idle-notify-v1 timers for a fresh cycle.
    records.lock().expect("records").idle_timeouts.clear();
    let mut inhibited_snap = (*runtime.latest_snapshot).clone();
    inhibited_snap.idle.stay_awake = true;
    inhibited_snap.slices.idle += 1;
    runtime.apply_service_snapshot(Arc::new(inhibited_snap));
    assert!(
        records.lock().expect("records").idle_timeouts.is_empty(),
        "entering inhibited state does not re-arm timers"
    );

    let mut uninhibited_snap = (*runtime.latest_snapshot).clone();
    uninhibited_snap.idle.stay_awake = false;
    uninhibited_snap.slices.idle += 1;
    runtime.apply_service_snapshot(Arc::new(uninhibited_snap));
    assert_eq!(
        records.lock().expect("records").idle_timeouts,
        vec![
            (IdleNotificationKind::Dim, 45_000),
            (IdleNotificationKind::Dpms, 90_000),
            (IdleNotificationKind::Lock, 120_000),
            (IdleNotificationKind::Suspend, 600_000),
        ]
    );
}
