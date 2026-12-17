// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use kylver_core::{LidCloseAction, PowerButtonAction, Size};
use smithay::reexports::wayland_server::Display;
use zbus::zvariant::Value;

use super::*;
use crate::dbus::DbusCommand;
use bridge::MockBridge;

mod bridge;

fn begin_lock_wait(coord: &mut SleepInhibitCoordinator, t0: Instant) {
    assert_eq!(
        coord.on_prepare_for_sleep(true, false, true, t0),
        SleepInhibitAction::TriggerLockAndWait
    );
}

fn assert_suspended(coord: &SleepInhibitCoordinator, t0: Instant) {
    assert_eq!(coord.state(), SleepInhibitState::Suspended);
    assert_eq!(coord.next_deadline(t0), None);
}

fn resume_locked(coord: &mut SleepInhibitCoordinator, t1: Instant) {
    assert_eq!(
        coord.on_prepare_for_sleep(false, true, true, t1),
        SleepInhibitAction::ReacquireInhibitorAndWake
    );
    assert_eq!(coord.state(), SleepInhibitState::Armed);
}

fn assert_pending_lock(coord: &mut SleepInhibitCoordinator, t1: Instant) {
    // Still not secure / no frame submitted yet -> stays WaitingForLock.
    assert_eq!(
        coord.on_lock_secure_changed(false),
        SleepInhibitAction::Noop
    );
    assert_eq!(coord.on_deadline_tick(t1), SleepInhibitAction::Noop);
    assert!(matches!(
        coord.state(),
        SleepInhibitState::WaitingForLock { .. }
    ));
}

fn assert_suspended_noops(coord: &mut SleepInhibitCoordinator, t0: Instant) {
    // Subsequent lock_secure_changed or deadline ticks while Suspended are Noops.
    assert_eq!(coord.on_lock_secure_changed(true), SleepInhibitAction::Noop);
    assert_eq!(
        coord.on_deadline_tick(t0 + Duration::from_secs(10)),
        SleepInhibitAction::Noop
    );
}

fn assert_wait_deadline(coord: &SleepInhibitCoordinator, expected_deadline: Instant) {
    assert_eq!(
        coord.state(),
        SleepInhibitState::WaitingForLock {
            deadline: expected_deadline,
        }
    );
}

fn assert_duplicate_suspend(coord: &mut SleepInhibitCoordinator, t1: Instant) {
    assert_eq!(
        coord.on_prepare_for_sleep(true, true, true, t1),
        SleepInhibitAction::Noop
    );
    assert_eq!(coord.state(), SleepInhibitState::Suspended);
}

fn assert_offline_ticks(offline: &mut SleepInhibitCoordinator, t0: Instant) {
    assert_eq!(
        offline.on_lock_secure_changed(true),
        SleepInhibitAction::Noop
    );
    assert_eq!(offline.on_deadline_tick(t0), SleepInhibitAction::Noop);
    assert_eq!(offline.next_deadline(t0), None);
}

#[test]
fn sleep_inhibit_coordinator_already_locked_fast_releases_immediately() {
    let t0 = Instant::now();
    let t1 = t0 + Duration::from_secs(30);
    let mut coord = SleepInhibitCoordinator::new();
    assert_eq!(coord.state(), SleepInhibitState::Armed);
    assert_eq!(coord.next_deadline(t0), None);

    // Already locked & presented -> immediate ReleaseInhibitorNow without waiting.
    assert_eq!(
        coord.on_prepare_for_sleep(true, true, true, t0),
        SleepInhibitAction::ReleaseInhibitorNow
    );
    assert_suspended(&coord, t0);

    // Wake from suspend -> re-arm + wake displays.
    resume_locked(&mut coord, t1);
}

#[test]
fn sleep_inhibit_coordinator_waits_for_locked_secure_then_releases_and_rearms_on_wake() {
    let t0 = Instant::now();
    let t1 = t0 + Duration::from_millis(500);
    let t2 = t0 + Duration::from_secs(10);
    let mut coord = SleepInhibitCoordinator::new();

    // Unlocked -> enters WaitingForLock with 4 s deadline and triggers lock.
    begin_lock_wait(&mut coord, t0);
    assert_eq!(
        coord.state(),
        SleepInhibitState::WaitingForLock {
            deadline: t0 + DEFAULT_SLEEP_LOCK_TIMEOUT,
        }
    );
    assert_eq!(coord.next_deadline(t0), Some(DEFAULT_SLEEP_LOCK_TIMEOUT));
    assert_eq!(
        coord.next_deadline(t1),
        Some(DEFAULT_SLEEP_LOCK_TIMEOUT - Duration::from_millis(500))
    );

    assert_pending_lock(&mut coord, t1);

    // Lock becomes secure + frame submitted -> releases inhibitor and enters Suspended.
    assert_eq!(
        coord.on_lock_secure_changed(true),
        SleepInhibitAction::ReleaseInhibitorNow
    );
    assert_suspended(&coord, t1);
    assert_suspended_noops(&mut coord, t0);

    // Resume (`PrepareForSleep(false)`) -> re-arms and wakes DPMS.
    resume_locked(&mut coord, t2);

    // Duplicate `PrepareForSleep(false)` when already Armed is idempotent.
    assert_eq!(
        coord.on_prepare_for_sleep(false, true, true, t2),
        SleepInhibitAction::Noop
    );
}

#[test]
fn sleep_inhibit_coordinator_releases_at_4s_safety_deadline_timeout() {
    let t0 = Instant::now();
    let before_deadline = t0 + Duration::from_millis(3999);
    let at_deadline = t0 + Duration::from_secs(4);
    let after_deadline = t0 + Duration::from_secs(5);
    let mut coord = SleepInhibitCoordinator::new();

    begin_lock_wait(&mut coord, t0);
    assert_eq!(
        coord.on_deadline_tick(before_deadline),
        SleepInhibitAction::Noop
    );
    assert_eq!(
        coord.next_deadline(before_deadline),
        Some(Duration::from_millis(1))
    );

    assert_timeout_release(&mut coord, at_deadline, after_deadline);
}

fn assert_timeout_release(
    coord: &mut SleepInhibitCoordinator,
    at_deadline: Instant,
    after_deadline: Instant,
) {
    // At 4 s deadline: unconditionally releases inhibitor while compositor stays censored.
    assert_eq!(
        coord.on_deadline_tick(at_deadline),
        SleepInhibitAction::ReleaseInhibitorNow
    );
    assert_suspended(coord, after_deadline);
    assert_eq!(
        coord.on_deadline_tick(after_deadline),
        SleepInhibitAction::Noop
    );
}

#[test]
fn sleep_inhibit_coordinator_handles_duplicate_prepare_for_sleep_idempotently() {
    let t0 = Instant::now();
    let t1 = t0 + Duration::from_secs(2);
    let expected_deadline = t0 + DEFAULT_SLEEP_LOCK_TIMEOUT;
    let mut coord = SleepInhibitCoordinator::new();

    begin_lock_wait(&mut coord, t0);
    assert_wait_deadline(&coord, expected_deadline);
    // Duplicate PrepareForSleep(true) while WaitingForLock must NOT reset deadline or re-trigger.
    assert_eq!(
        coord.on_prepare_for_sleep(true, false, true, t1),
        SleepInhibitAction::Noop
    );
    assert_wait_deadline(&coord, expected_deadline);
    // Transition to Suspended, then send duplicate PrepareForSleep(true) -> must NOT double release.
    assert_eq!(
        coord.on_lock_secure_changed(true),
        SleepInhibitAction::ReleaseInhibitorNow
    );
    assert_eq!(coord.state(), SleepInhibitState::Suspended);
    assert_duplicate_suspend(&mut coord, t1);
    // Early resume from WaitingForLock also transitions cleanly back to Armed.
    assert_eq!(
        coord.on_prepare_for_sleep(false, false, true, t1),
        SleepInhibitAction::ReacquireInhibitorAndWake
    );
    begin_lock_wait(&mut coord, t1);
    assert_eq!(
        coord.on_prepare_for_sleep(false, false, true, t1 + Duration::from_millis(200)),
        SleepInhibitAction::ReacquireInhibitorAndWake
    );
    assert_eq!(coord.state(), SleepInhibitState::Armed);
}

#[test]
fn sleep_inhibit_coordinator_lock_on_sleep_false_and_offline_behave_cleanly() {
    let t0 = Instant::now();

    // `!lock_on_sleep` releases immediately without locking even when unlocked.
    let mut coord = SleepInhibitCoordinator::new();
    assert_eq!(
        coord.on_prepare_for_sleep(true, false, false, t0),
        SleepInhibitAction::ReleaseInhibitorNow
    );
    assert_eq!(coord.state(), SleepInhibitState::Suspended);

    // Offline ignores all transitions until armed.
    let mut offline = SleepInhibitCoordinator::offline();
    assert_eq!(offline.state(), SleepInhibitState::Offline);
    assert_eq!(
        offline.on_prepare_for_sleep(true, false, true, t0),
        SleepInhibitAction::Noop
    );
    assert_eq!(
        offline.on_prepare_for_sleep(false, false, true, t0),
        SleepInhibitAction::Noop
    );
    assert_offline_ticks(&mut offline, t0);

    offline.mark_armed();
    assert_eq!(offline.state(), SleepInhibitState::Armed);
    offline.mark_offline();
    assert_eq!(offline.state(), SleepInhibitState::Offline);
}

#[test]
fn inhibit_what_string_and_logind_config_cover_all_combinations() {
    for (lid, power, expected) in [
        (true, true, Some("handle-lid-switch:handle-power-key")),
        (true, false, Some("handle-lid-switch")),
        (false, true, Some("handle-power-key")),
        (false, false, None),
    ] {
        assert_eq!(inhibit_what_string(lid, power), expected);
    }

    let default_cfg = LogindConfig::default();
    assert!(default_cfg.lock_on_sleep);
    assert_eq!(
        default_cfg.hardware_inhibit_what(),
        Some("handle-lid-switch:handle-power-key")
    );

    let lid_only =
        LogindConfig::from_actions(true, LidCloseAction::LockOnly, PowerButtonAction::Ignore);
    assert_eq!(lid_only.hardware_inhibit_what(), Some("handle-lid-switch"));

    let power_only =
        LogindConfig::from_actions(false, LidCloseAction::Ignore, PowerButtonAction::Suspend);
    assert!(!power_only.lock_on_sleep);
    assert_eq!(power_only.hardware_inhibit_what(), Some("handle-power-key"));

    let none = LogindConfig::from_actions(true, LidCloseAction::Ignore, PowerButtonAction::Ignore);
    assert_eq!(none.hardware_inhibit_what(), None);

    let parsed = LogindConfig::from_toml_str(
        r#"
[lock]
lock_on_sleep = false
lid_close_action = "ignore"
power_button_action = "lock"
"#,
    )
    .expect("parse [lock] TOML");
    assert!(!parsed.lock_on_sleep);
    assert_power_key_only(&parsed);
}

fn assert_power_key_only(parsed: &LogindConfig) {
    assert!(!parsed.inhibit_lid_switch);
    assert!(parsed.inhibit_power_key);
    assert_eq!(parsed.hardware_inhibit_what(), Some("handle-power-key"));
}

#[test]
fn logind_bridge_degrades_gracefully_offline_when_system_bus_absent_or_nonexistent() {
    let cfg = LogindConfig::default();

    // 1. Absent address -> immediate offline no-op, zero runtime spawned.
    let offline = LogindBridge::try_start_with_address(None, cfg, None);
    assert!(offline.is_startup_settled());
    assert!(!offline.is_connected());
    assert_offline_inhibitor(&offline);
    assert!(!offline.suspend());
    assert!(!offline.reboot());
    assert!(!offline.power_off());
    drop(offline);

    // 2. Nonexistent socket -> non-blocking startup, settles offline promptly, non-blocking drop.
    let bogus_addr = "unix:path=/tmp/kylver-nonexistent-logind-test-socket-999999/system_bus";
    let start = Instant::now();
    let bridge = LogindBridge::try_start_with_address(Some(bogus_addr), cfg, None);
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "LogindBridge::try_start_with_address must never block compositor startup"
    );

    let deadline = Instant::now() + Duration::from_secs(3);
    while !bridge.is_startup_settled() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        bridge.is_startup_settled(),
        "unreachable system D-Bus must settle promptly"
    );
    assert!(!bridge.is_connected());
    assert_eq!(bridge.sleep_state(), SleepInhibitState::Offline);

    let drop_start = Instant::now();
    drop(bridge);
    assert!(
        drop_start.elapsed() < Duration::from_millis(250),
        "LogindBridge::drop must not block indefinitely"
    );
}

fn assert_offline_inhibitor(offline: &LogindBridge) {
    assert_eq!(offline.sleep_state(), SleepInhibitState::Offline);
    assert_eq!(offline.next_deadline(Instant::now()), None);
}

#[test]
fn logind_bridge_poll_drives_pre_suspend_lock_readiness_admin_unlock_and_power_rpcs() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "test-logind-poll".to_owned(),
        Size::new(640, 480),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let mut bus = MockBridge::armed();
    bus.assert_power_commands();
    let t0 = Instant::now();
    bus.prepare_unlocked(&mut state, t0);
    let mut locker = locker::Locker::connect(&mut display);
    let _surface = locker.confirm_lock(&mut display, &mut state);
    bus.present_frame(&mut state, t0);
    let t3 = bus.resume(&mut state, t0);
    bus.admin_unlock(&mut state, t3);
    locker.assert_finished(&mut display, &mut state);
    bus.relock_and_timeout(&mut state, t3);
    bus.disconnect(&mut state, t3);
}

#[test]
fn logind_event_maps_to_expected_dbus_commands() {
    for (event, command) in [
        (LogindEvent::Lock, DbusCommand::LockSession),
        (LogindEvent::Unlock, DbusCommand::UnlockSession),
        (
            LogindEvent::PrepareForSleep(true),
            DbusCommand::PrepareForSleep,
        ),
        (
            LogindEvent::PrepareForSleep(false),
            DbusCommand::SystemResume,
        ),
    ] {
        assert_eq!(event.to_dbus_command(), Some(command));
    }
    for event in [
        LogindEvent::Connected {
            session_path: LOGIND_SESSION_AUTO_PATH.to_owned(),
        },
        LogindEvent::Disconnected,
        LogindEvent::LidClosedSynced(true),
        LogindEvent::LidClosedChanged(false),
        LogindEvent::LidMonitoringUnavailable,
    ] {
        assert_eq!(event.to_dbus_command(), None);
    }
}

#[test]
fn parse_logind_lid_closed_properties_changed_handles_values_invalidation_and_unrelated_signals() {
    // Explicit `LidClosed = true` / `false` on `org.freedesktop.login1.Manager`.
    let changed_true = HashMap::from([(LOGIND_LID_CLOSED_PROPERTY, Value::from(true))]);
    assert_eq!(
        parse_logind_lid_closed_properties_changed(LOGIND_MANAGER_INTERFACE, &changed_true, &[]),
        LidClosedPropertyChange::Value(true)
    );

    let changed_false = HashMap::from([
        ("PreparingForSleep", Value::from(false)),
        (LOGIND_LID_CLOSED_PROPERTY, Value::from(false)),
    ]);
    assert_eq!(
        parse_logind_lid_closed_properties_changed(LOGIND_MANAGER_INTERFACE, &changed_false, &[],),
        LidClosedPropertyChange::Value(false)
    );

    // Unrelated properties and empty payloads are ignored.
    let unrelated = HashMap::from([
        ("PreparingForSleep", Value::from(true)),
        ("BlockInhibited", Value::from("handle-lid-switch")),
    ]);
    assert_eq!(
        parse_logind_lid_closed_properties_changed(LOGIND_MANAGER_INTERFACE, &unrelated, &[]),
        LidClosedPropertyChange::Ignored
    );
    let empty: HashMap<&str, Value<'_>> = HashMap::new();
    assert_eq!(
        parse_logind_lid_closed_properties_changed(LOGIND_MANAGER_INTERFACE, &empty, &[]),
        LidClosedPropertyChange::Ignored
    );

    // Invalidated `LidClosed` triggers a follow-up `Get` re-query; unrelated invalidations
    // are ignored.
    assert_eq!(
        parse_logind_lid_closed_properties_changed(
            LOGIND_MANAGER_INTERFACE,
            &empty,
            &[LOGIND_LID_CLOSED_PROPERTY],
        ),
        LidClosedPropertyChange::Invalidated
    );
    assert_eq!(
        parse_logind_lid_closed_properties_changed(
            LOGIND_MANAGER_INTERFACE,
            &empty,
            &["BlockInhibited"],
        ),
        LidClosedPropertyChange::Ignored
    );

    // Non-boolean `LidClosed` payload is rejected cleanly without panicking.
    let wrong_type = HashMap::from([(LOGIND_LID_CLOSED_PROPERTY, Value::from("closed"))]);
    assert_eq!(
        parse_logind_lid_closed_properties_changed(LOGIND_MANAGER_INTERFACE, &wrong_type, &[]),
        LidClosedPropertyChange::Ignored
    );

    // Wrong D-Bus interface is always ignored even when `LidClosed` key is present.
    assert_eq!(
        parse_logind_lid_closed_properties_changed(
            LOGIND_SESSION_INTERFACE,
            &changed_true,
            &[LOGIND_LID_CLOSED_PROPERTY],
        ),
        LidClosedPropertyChange::Ignored
    );
}

#[test]
fn logind_bridge_poll_tracks_lid_closed_sync_signals_vt_refresh_and_disconnect() {
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "test-logind-lid".to_owned(),
        Size::new(640, 480),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    // Offline bridge never queues refresh commands and reports no cached lid state.
    let offline = LogindBridge::offline(LogindConfig::default());
    assert_eq!(offline.lid_closed(), None);
    assert!(!offline.request_lid_state_refresh());

    let mut bus = MockBridge::armed();
    bus.request_refresh();
    let t0 = Instant::now();
    bus.sync_lid(&mut state, t0);
    bus.resume_with_lid_open(&mut state, t0);
    bus.lose_lid_monitor(&mut state, t0);
}
