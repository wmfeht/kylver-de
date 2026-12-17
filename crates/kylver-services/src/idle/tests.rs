// SPDX-License-Identifier: MIT

use std::sync::atomic::AtomicUsize;

use super::*;

fn expect_notification(
    sm: &mut IdleStateMachine,
    kind: IdleNotificationKind,
    idled: bool,
    expected: Vec<IdleAction>,
) {
    assert_eq!(
        sm.handle_notification(kind, idled),
        expected,
        "{kind:?} idled={idled}"
    );
}

fn check_suppressed_suspend(status: &IdleMonitorStatus) {
    assert_eq!(status.dpms_secs, 240);
    assert_eq!(status.suspend_secs, 600);
    assert_eq!(status.last_event, "suspend-suppressed-ac");
}

fn check_uninhibit_ownership(reg: &mut ScreenSaverInhibitRegistry, cookie: u32) {
    assert!(!reg.uninhibit(":1.20", cookie));
    assert!(reg.uninhibit(":1.10", cookie));
    assert_eq!(reg.len(), 2);
}

fn check_wrong_owner(svc: &IdleService, iface: &ScreenSaverDbusInterface, cookie: u32) {
    assert!(!iface.uninhibit_for_owner(":1.99", cookie));
    assert_eq!(svc.snapshot().active_inhibitors, 2);
}

fn release_firefox(svc: &IdleService, iface: &ScreenSaverDbusInterface, cookie: u32) {
    assert!(iface.uninhibit_for_owner(":1.99", cookie));
    assert_eq!(svc.snapshot().active_inhibitors, 0);
    assert!(svc.snapshot().app_inhibitors.is_empty());
}

fn check_stay_awake(on: &IdleSnapshot) {
    assert!(on.stay_awake);
    assert!(on.is_inhibited());
    assert_eq!(on.active_inhibitors, 0);
}

#[test]
fn idle_state_machine_transitions_and_inhibit_suppression() {
    let mut sm = IdleStateMachine::with_stay_awake_path(
        IdleMonitorConfig {
            enabled: true,
            screensaver_secs: 120,
            dim_percent: 20,
            dpms_secs: 0,
            lock_secs: 300,
            suspend_secs: 0,
            suspend_on_battery_only: true,
        },
        PathBuf::from("/tmp/stay-awake-test"),
    );

    assert!(!sm.is_inhibited());
    assert_eq!(sm.config().first_idle_timeout(), 120);
    assert_eq!(IdleMonitorConfig::delay_after_first_idle(300, 120), 180);

    // Idle fires dim/screensaver, resume restores backlight.
    expect_notification(
        &mut sm,
        IdleNotificationKind::screensaver(),
        true,
        vec![IdleAction::DimBacklight { target_percent: 20 }],
    );
    assert!(sm.is_screensaver_or_lock_active());
    assert!(sm.status().dimmed);
    assert!(sm.status().screensaver_started);
    expect_notification(
        &mut sm,
        IdleNotificationKind::Dim,
        false,
        vec![IdleAction::RestoreBacklight],
    );
    assert!(!sm.is_screensaver_or_lock_active());

    // App inhibitor suppresses idle transitions and restores active dimming.
    expect_notification(
        &mut sm,
        IdleNotificationKind::Dim,
        true,
        vec![IdleAction::DimBacklight { target_percent: 20 }],
    );
    let (act, changed) = sm.set_app_inhibitors(vec![AppInhibitor {
        app: "mpv".to_owned(),
        reason: "Playing video".to_owned(),
    }]);
    assert!(changed);
    assert_eq!(act, vec![IdleAction::RestoreBacklight]);
    assert!(sm.is_inhibited());
    expect_notification(
        &mut sm,
        IdleNotificationKind::Lock,
        true,
        Vec::<IdleAction>::new(),
    );

    // Clearing inhibitor re-enables lock transition.
    let (act2, changed2) = sm.set_app_inhibitors(Vec::new());
    assert!(changed2);
    assert!(act2.is_empty());
    assert!(!sm.is_inhibited());
    expect_notification(
        &mut sm,
        IdleNotificationKind::Lock,
        true,
        vec![IdleAction::Lock],
    );
    assert!(sm.is_locked());
    assert!(sm.set_locked(false));
    assert!(!sm.is_locked());
}

#[test]
fn four_stage_idle_pipeline_and_battery_only_suspend() {
    let cfg = IdleMonitorConfig::from_idle_config(&IdleConfig {
        screensaver_secs: 150,
        dim_percent: 25,
        dpms_secs: 240,
        lock_secs: 300,
        suspend_secs: 600,
        suspend_on_battery_only: true,
    });
    let mut sm = IdleStateMachine::new(cfg);

    // Stage 1: Dim
    expect_notification(
        &mut sm,
        IdleNotificationKind::Dim,
        true,
        vec![IdleAction::DimBacklight { target_percent: 25 }],
    );
    // Stage 2: DPMS off
    expect_notification(
        &mut sm,
        IdleNotificationKind::Dpms,
        true,
        vec![IdleAction::DpmsOff],
    );
    // Stage 3: Lock
    expect_notification(
        &mut sm,
        IdleNotificationKind::Lock,
        true,
        vec![IdleAction::Lock],
    );
    // Stage 4: Suspend suppressed on AC power (`on_battery == false`).
    expect_notification(
        &mut sm,
        IdleNotificationKind::Suspend,
        true,
        Vec::<IdleAction>::new(),
    );
    let status = sm.status();
    assert!(status.dimmed);
    assert!(status.dpms_off);
    assert!(status.locked);
    check_suppressed_suspend(&status);

    // Resuming wakes DPMS and restores backlight, keeping the session locked until unlocked.
    expect_notification(
        &mut sm,
        IdleNotificationKind::Dim,
        false,
        vec![IdleAction::DpmsOn, IdleAction::RestoreBacklight],
    );
    assert!(sm.is_locked());
    assert!(!sm.is_dpms_off());
    assert!(!sm.is_dimmed());

    // Switching to battery allows stage 4 suspend to fire.
    assert!(sm.set_on_battery(true));
    // Duplicate suspend in the same idle cycle is suppressed until resume.
    for (idled, expected) in [
        (true, vec![IdleAction::Suspend]),
        (true, vec![]),
        (false, vec![]),
        (true, vec![IdleAction::Suspend]),
    ] {
        expect_notification(&mut sm, IdleNotificationKind::Suspend, idled, expected);
    }
}

#[test]
fn equal_dpms_and_lock_timeouts_emit_lock_before_dpms_off() {
    let cfg = IdleMonitorConfig::from_idle_config(&IdleConfig {
        screensaver_secs: 150,
        dim_percent: 20,
        dpms_secs: 300,
        lock_secs: 300,
        suspend_secs: 0,
        suspend_on_battery_only: true,
    });

    // Even if DPMS notification arrives first, Lock is emitted before DpmsOff.
    let mut sm1 = IdleStateMachine::new(cfg);
    expect_notification(
        &mut sm1,
        IdleNotificationKind::Dpms,
        true,
        vec![IdleAction::Lock, IdleAction::DpmsOff],
    );
    // Second tied notification is a no-op.
    expect_notification(
        &mut sm1,
        IdleNotificationKind::Lock,
        true,
        Vec::<IdleAction>::new(),
    );

    // Same deterministic order if Lock notification arrives first.
    let mut sm2 = IdleStateMachine::new(cfg);
    expect_notification(
        &mut sm2,
        IdleNotificationKind::Lock,
        true,
        vec![IdleAction::Lock, IdleAction::DpmsOff],
    );
    expect_notification(
        &mut sm2,
        IdleNotificationKind::Dpms,
        true,
        Vec::<IdleAction>::new(),
    );
}

#[test]
fn simulate_user_activity_wakes_dpms_and_dim_without_unlocking() {
    let mut sm = IdleStateMachine::new(IdleMonitorConfig {
        enabled: true,
        screensaver_secs: 60,
        dim_percent: 15,
        dpms_secs: 120,
        lock_secs: 120,
        suspend_secs: 0,
        suspend_on_battery_only: true,
    });
    expect_notification(
        &mut sm,
        IdleNotificationKind::Dim,
        true,
        vec![IdleAction::DimBacklight { target_percent: 15 }],
    );
    expect_notification(
        &mut sm,
        IdleNotificationKind::Dpms,
        true,
        vec![IdleAction::Lock, IdleAction::DpmsOff],
    );

    assert_eq!(
        sm.simulate_user_activity(),
        vec![IdleAction::DpmsOn, IdleAction::RestoreBacklight]
    );
    assert!(!sm.is_dpms_off());
    assert!(!sm.is_dimmed());
    assert!(sm.is_locked());
}

#[test]
fn screensaver_registry_enforces_owner_isolation_and_cap() {
    let mut reg = ScreenSaverInhibitRegistry::new(0);
    let c1 = reg.inhibit(":1.10", "firefox", "video").expect("c1");
    let c2 = reg.inhibit(":1.10", "firefox", "audio").expect("c2");
    let c3 = reg.inhibit(":1.20", "mpv", "playback").expect("c3");
    assert!(c1 > 0 && c2 > c1 && c3 > c2);
    assert_eq!(reg.len(), 3);

    // Wrong owner cannot uninhibit another client's cookie.
    check_uninhibit_ownership(&mut reg, c1);

    // Disconnecting owner removes remaining cookies for that owner only.
    assert!(reg.remove_owner(":1.10"));
    assert_eq!(reg.len(), 1);
    assert_eq!(reg.list()[0].app, "mpv");
}

#[test]
fn screensaver_dbus_interface_updates_idle_service_and_cleans_up_crashed_owners() {
    let svc = IdleService::offline();
    svc.set_local_screensaver_owned(true);
    let activity_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&activity_hits);
    svc.subscribe_user_activity(move || {
        hits_clone.fetch_add(1, Ordering::Relaxed);
    });

    let iface = svc.screensaver_interface();
    assert!(!iface.is_active());

    let c_mpv = iface
        .inhibit_for_owner(":1.42", "mpv", "Playing movie")
        .expect("mpv inhibit");
    let c_ff = iface
        .inhibit_for_owner(":1.99", "firefox", "WebRTC call")
        .expect("firefox inhibit");

    let snap = svc.snapshot();
    assert_eq!(snap.active_inhibitors, 2);
    assert_eq!(snap.app_inhibitors.len(), 2);
    assert!(snap.is_inhibited());

    // Owner isolation: `:1.99` cannot release `:1.42`'s cookie.
    check_wrong_owner(&svc, &iface, c_mpv);

    // Simulated crash/disconnect of `:1.42` purges its cookie while keeping `:1.99`.
    assert!(svc.remove_screensaver_owner(":1.42"));
    let snap_after_crash = svc.snapshot();
    assert_eq!(snap_after_crash.active_inhibitors, 1);
    assert_eq!(snap_after_crash.app_inhibitors.len(), 1);
    assert_eq!(snap_after_crash.app_inhibitors[0].app, "firefox");

    // Releasing `:1.99`'s cookie clears all app inhibitors.
    release_firefox(&svc, &iface, c_ff);

    // GetActive reflects monitor/lock status and SimulateUserActivity invokes callback.
    svc.update_lock_state(true, true);
    assert!(iface.is_active());
    iface.trigger_user_activity();
    assert_eq!(activity_hits.load(Ordering::Relaxed), 1);
}

#[test]
fn idle_service_persists_stay_awake_flag_offline_and_avoids_self_deadlock() {
    let dir = tempfile::tempdir().expect("tempdir");
    let flag_path = dir.path().join("indicators/stay-awake");
    let svc = IdleService::with_flag_path(flag_path.clone());
    svc.set_local_screensaver_owned(true);
    assert!(!svc.snapshot().is_inhibited());

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    let on = rt.block_on(svc.set_inhibited(true)).expect("inhibit on");
    check_stay_awake(&on);
    assert!(flag_path.is_file());

    let off = rt.block_on(svc.toggle()).expect("toggle off");
    assert!(!off.stay_awake);
    assert!(!off.is_inhibited());
    assert!(!flag_path.exists());
}

#[test]
fn name_owner_changed_disconnect_predicate_ignores_well_known_bus_names() {
    let mpris = "org.mpris.MediaPlayer2.firefox";
    let owner = ":1.42";
    for (name, old, new, expected) in [
        // Releasing a well-known name leaves the connection alive.
        (mpris, owner, Some(""), None),
        (mpris, owner, None, None),
        // Still owned or mismatched previous owner.
        (owner, owner, Some(owner), None),
        (owner, ":1.99", Some(""), None),
        // A disappearing unique name indicates a disconnect.
        (owner, owner, Some(""), Some(owner)),
        (owner, owner, None, Some(owner)),
    ] {
        assert_eq!(
            disconnected_unique_owner(name, Some(old), new),
            expected,
            "{name} {old} {new:?}"
        );
    }
}

#[test]
fn screensaver_registry_per_owner_cap_prevents_starving_other_clients() {
    let mut reg = ScreenSaverInhibitRegistry::new(1);
    for i in 0..MAX_SCREENSAVER_INHIBITORS_PER_OWNER {
        let cookie = reg
            .inhibit(":1.10", "spammy-app", &format!("lease-{i}"))
            .expect("within per-owner cap");
        assert!(cookie > 0);
    }
    // 33rd cookie from the same owner must fail.
    assert!(reg.inhibit(":1.10", "spammy-app", "overflow").is_err());

    // A second distinct owner can still allocate cookies without starvation.
    let other_cookie = reg
        .inhibit(":1.20", "mpv", "Playing film")
        .expect("second owner must not be starved");
    assert!(other_cookie > 0);
    assert_eq!(reg.len(), MAX_SCREENSAVER_INHIBITORS_PER_OWNER + 1);
}

#[test]
fn state_machine_clears_idle_flags_on_inhibit_end_and_ac_to_battery_transition() {
    let mut sm = IdleStateMachine::new(IdleMonitorConfig {
        enabled: true,
        screensaver_secs: 60,
        dim_percent: 20,
        dpms_secs: 120,
        lock_secs: 180,
        suspend_secs: 300,
        suspend_on_battery_only: true,
    });

    // While inhibited, incoming idle notifications mark idle flags without emitting actions.
    let _ = sm.set_inhibit_state(true, 0);
    assert!(
        sm.handle_notification(IdleNotificationKind::Dim, true)
            .is_empty()
    );
    assert!(
        sm.handle_notification(IdleNotificationKind::Dpms, true)
            .is_empty()
    );
    assert!(sm.status().idle);

    // Exiting inhibited state clears stale idle flags so re-armed timers start fresh.
    let _ = sm.set_inhibit_state(false, 0);
    assert!(!sm.status().idle);

    // Same for app inhibitors ending.
    let _ = sm.set_app_inhibitors(vec![AppInhibitor {
        app: "mpv".to_owned(),
        reason: "video".to_owned(),
    }]);
    assert!(
        sm.handle_notification(IdleNotificationKind::Lock, true)
            .is_empty()
    );
    assert!(sm.status().idle);
    let _ = sm.set_app_inhibitors(Vec::new());
    assert!(!sm.status().idle);

    // AC -> battery while `suspend_idle` is set clears `suspend_idle`.
    assert!(
        sm.handle_notification(IdleNotificationKind::Suspend, true)
            .is_empty()
    );
    assert!(sm.is_suspend_idle());
    let changed = sm.set_on_battery(true);
    assert!(changed);
    assert!(!sm.is_suspend_idle());
}

#[test]
fn monitor_status_reflects_one_to_two_app_inhibitor_transition() {
    let svc = IdleService::offline();
    svc.set_local_screensaver_owned(true);
    let iface = svc.screensaver_interface();

    let _c1 = iface
        .inhibit_for_owner(":1.10", "mpv", "Video 1")
        .expect("c1");
    assert_eq!(svc.monitor_status().app_inhibitors.len(), 1);

    let _c2 = iface
        .inhibit_for_owner(":1.20", "firefox", "Call")
        .expect("c2");
    assert_eq!(svc.monitor_status().app_inhibitors.len(), 2);
}
