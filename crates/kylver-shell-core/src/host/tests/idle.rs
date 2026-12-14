use super::*;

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
