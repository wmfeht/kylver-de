// SPDX-License-Identifier: MIT

use super::*;

fn check_threshold(path: &Path, expected: &str) {
    assert_eq!(fs::read_to_string(path).expect("read").trim(), expected);
}

fn check_access(limit: &ChargeLimitSnapshot, writable: bool) {
    assert!(limit.supported);
    assert_eq!(limit.writable, writable);
}

fn check_bat0(limit: &ChargeLimitSnapshot, percent: u8) {
    check_access(limit, true);
    assert!(limit.enabled);
    assert_eq!(limit.percent, percent);
    assert_eq!(limit.device.as_deref(), Some("BAT0"));
}

fn check_default_range(desk_snap: &ChargeLimitSnapshot) {
    assert_eq!(desk_snap.percent, DEFAULT_CHARGE_LIMIT_PERCENT);
    assert_eq!(desk_snap.min_percent, MIN_CHARGE_LIMIT_PERCENT);
    assert_eq!(desk_snap.max_percent, MAX_CHARGE_LIMIT_PERCENT);
}

fn check_inactive_fields(snapshot: &PowerSnapshot, supported: bool, percent: u8) {
    assert_eq!(snapshot.charge_limit_supported, supported);
    assert!(!snapshot.charge_limit_enabled);
    assert_eq!(snapshot.charge_limit_percent, percent);
    assert!(!snapshot.top_up_active);
}

fn check_limit(limit: &ChargeLimitSnapshot, percent: u8) {
    assert!(limit.enabled);
    assert_eq!(limit.percent, percent);
}

fn check_rearmed(limit: &ChargeLimitSnapshot) {
    assert!(limit.enabled);
    assert!(!limit.top_up_active);
    assert_eq!(limit.percent, 75);
}

fn expect_no_rearm(svc: &PowerService, state: BatteryState, context: &str) {
    assert!(svc.on_battery_state_update(state).expect(context).is_none());
}

#[test]
fn detects_charge_limit_thresholds_deterministically_and_reports_unsupported_on_desktop() {
    // 1. Desktop (empty power_supply dir or AC-only) => supported = false.
    let desktop = tempfile::tempdir().expect("desktop tempdir");
    fs::create_dir_all(desktop.path().join("AC")).expect("mkdir AC");
    let desk_snap = read_charge_limit_in(desktop.path(), None);
    assert!(!desk_snap.supported);
    assert!(!desk_snap.writable);
    assert!(!desk_snap.enabled);
    check_default_range(&desk_snap);
    assert!(!desk_snap.top_up_active);
    assert_eq!(desk_snap.device, None);

    // 2. Standard `charge_control_end_threshold` preferred over ThinkPad `charge_stop_threshold`
    //    and `BAT0` preferred over `BAT1`.
    let laptop = tempfile::tempdir().expect("laptop tempdir");
    let bat1 = laptop.path().join("BAT1");
    let bat0 = laptop.path().join("BAT0");
    fs::create_dir_all(&bat1).expect("mkdir BAT1");
    fs::create_dir_all(&bat0).expect("mkdir BAT0");
    fs::write(bat1.join("charge_control_end_threshold"), "90\n").expect("write BAT1");
    fs::write(bat0.join("charge_stop_threshold"), "70\n").expect("write BAT0 stop");
    fs::write(bat0.join("charge_control_end_threshold"), "80\n").expect("write BAT0 end");

    let snap = read_charge_limit_in(laptop.path(), None);
    check_bat0(&snap, 80);

    // 3. ThinkPad `charge_stop_threshold` fallback when `charge_control_end_threshold` is absent.
    let thinkpad = tempfile::tempdir().expect("thinkpad tempdir");
    let tp_bat = thinkpad.path().join("BAT0");
    fs::create_dir_all(&tp_bat).expect("mkdir BAT0");
    fs::write(tp_bat.join("charge_stop_threshold"), "75\n").expect("write stop threshold");

    let tp_snap = read_charge_limit_in(thinkpad.path(), None);
    check_bat0(&tp_snap, 75);
}

#[cfg(unix)]
#[test]
fn rejects_escaping_symlinks_for_battery_and_threshold_files() {
    use std::os::unix::fs::symlink;

    let outside = tempfile::tempdir().expect("outside tempdir");
    let outside_file = outside.path().join("secret");
    fs::write(&outside_file, "80\n").expect("write outside");

    let root = tempfile::tempdir().expect("root tempdir");
    let bat0 = root.path().join("BAT0");
    fs::create_dir_all(&bat0).expect("mkdir BAT0");
    symlink(&outside_file, bat0.join("charge_control_end_threshold")).expect("symlink attr");

    let snap = read_charge_limit_in(root.path(), None);
    assert!(!snap.supported);
    assert!(write_charge_limit_in(root.path(), true, 80).is_err());

    // Symlinked BAT1 directory escaping power_supply_root must also be ignored.
    let outside_bat = outside.path().join("fake_bat");
    fs::create_dir_all(&outside_bat).expect("mkdir outside bat");
    fs::write(outside_bat.join("charge_control_end_threshold"), "80\n").expect("write");
    symlink(&outside_bat, root.path().join("BAT1")).expect("symlink bat");

    let snap2 = read_charge_limit_in(root.path(), None);
    assert!(!snap2.supported);
}

#[test]
fn charge_limit_enable_disable_clamping_and_persistence_reload() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ps_root = dir.path().join("power_supply");
    let bat0 = ps_root.join("BAT0");
    fs::create_dir_all(&bat0).expect("mkdir BAT0");
    let threshold_path = bat0.join("charge_control_end_threshold");
    fs::write(&threshold_path, "100\n").expect("write initial 100");
    let state_path = dir.path().join("state/battery/charge-limit.json");

    let svc =
        PowerService::with_charge_limit_paths(None, ps_root.clone(), Some(state_path.clone()));
    let initial = svc.snapshot();
    check_access(&initial.charge_limit, true);
    assert!(!initial.charge_limit.enabled);
    assert_eq!(initial.charge_limit.percent, 80);
    check_inactive_fields(&initial, true, 80);

    // Enable with clamping below min (30 -> 50) and above max (99 -> 95).
    let low = svc.set_charge_limit(true, Some(30)).expect("enable low");
    check_limit(&low, 50);
    check_threshold(&threshold_path, "50");

    let high = svc.set_charge_limit(true, Some(99)).expect("enable high");
    check_limit(&high, 95);
    check_threshold(&threshold_path, "95");

    // Set explicit 80%, then disable -> writes 100 while preserving saved_limit_percent = 80.
    let enabled = svc.set_charge_limit(true, Some(80)).expect("enable 80");
    check_limit(&enabled, 80);
    check_threshold(&threshold_path, "80");

    let disabled = svc.set_charge_limit(false, None).expect("disable");
    assert!(!disabled.enabled);
    assert_eq!(disabled.percent, 80);
    check_threshold(&threshold_path, "100");

    // Verify persisted file has strict 0600 permissions on Unix.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&state_path)
            .expect("state meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Reload a brand new PowerService instance from the persisted state file.
    let reloaded =
        PowerService::with_charge_limit_paths(None, ps_root.clone(), Some(state_path.clone()));
    let reloaded_snap = reloaded.snapshot();
    assert!(reloaded_snap.charge_limit.supported);
    assert!(!reloaded_snap.charge_limit.enabled);
    assert_eq!(reloaded_snap.charge_limit.percent, 80);

    // Re-enabling without specifying percent restores saved_limit_percent (80).
    let restored = reloaded
        .set_charge_limit(true, None)
        .expect("restore saved limit");
    check_limit(&restored, 80);
    check_threshold(&threshold_path, "80");
}

#[test]
fn top_up_once_and_auto_rearm_on_fully_charged_and_discharging() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ps_root = dir.path().join("power_supply");
    let bat0 = ps_root.join("BAT0");
    fs::create_dir_all(&bat0).expect("mkdir BAT0");
    let threshold_path = bat0.join("charge_control_end_threshold");
    fs::write(&threshold_path, "80\n").expect("write initial 80");
    let state_path = dir.path().join("state/battery/charge-limit.json");

    let svc =
        PowerService::with_charge_limit_paths(None, ps_root.clone(), Some(state_path.clone()));
    svc.set_charge_limit(true, Some(75)).expect("set 75");

    // Trigger top-up once: writes 100 and marks top_up_active = true.
    let top_up = svc.top_up_once().expect("top_up_once");
    assert!(top_up.supported);
    check_limit(&top_up, 75);
    assert!(top_up.top_up_active);
    check_threshold(&threshold_path, "100");
    assert!(svc.snapshot().top_up_active);

    // Must NOT prematurely re-arm while still Charging or PendingCharge.
    expect_no_rearm(&svc, BatteryState::PendingCharge, "pending charge");
    expect_no_rearm(&svc, BatteryState::Charging, "charging");
    check_threshold(&threshold_path, "100");
    assert!(svc.snapshot().top_up_active);

    // Transition to FullyCharged auto-rearms saved 75% limit and clears top_up_active.
    let rearmed = svc
        .on_battery_state_update(BatteryState::FullyCharged)
        .expect("fully charged")
        .expect("should auto-rearm");
    check_rearmed(&rearmed);
    check_threshold(&threshold_path, "75");
    assert!(!svc.snapshot().top_up_active);

    // Trigger top-up once again, then test Discharging via apply_snapshot().
    svc.top_up_once().expect("second top_up_once");
    check_threshold(&threshold_path, "100");
    let applied = svc.apply_snapshot(PowerSnapshot {
        available: true,
        on_battery: true,
        battery: BatterySnapshot {
            is_present: true,
            percentage: 92.0,
            state: BatteryState::Discharging,
            ..BatterySnapshot::default()
        },
        ..PowerSnapshot::default()
    });
    check_rearmed(&applied.charge_limit);
    assert!(!applied.top_up_active);
    check_threshold(&threshold_path, "75");

    // Cancel top-up explicitly before charge finishes.
    svc.top_up_once().expect("third top_up_once");
    assert!(svc.snapshot().top_up_active);
    let canceled = svc.cancel_top_up().expect("cancel_top_up");
    check_rearmed(&canceled);
    check_threshold(&threshold_path, "75");
}

#[cfg(unix)]
#[test]
fn readonly_sysfs_reports_not_writable_and_returns_permission_denied() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let ps_root = dir.path().join("power_supply");
    let bat0 = ps_root.join("BAT0");
    fs::create_dir_all(&bat0).expect("mkdir BAT0");
    let threshold_path = bat0.join("charge_control_end_threshold");
    fs::write(&threshold_path, "80\n").expect("write 80");
    fs::set_permissions(&threshold_path, fs::Permissions::from_mode(0o444)).expect("chmod 0444");

    let state_path = dir.path().join("state/battery/charge-limit.json");
    let probed = read_charge_limit_in(&ps_root, Some(&state_path));
    check_access(&probed, false);
    check_limit(&probed, 80);
    // Probing writable must not truncate or alter the sysfs file.
    check_threshold(&threshold_path, "80");

    let svc = PowerService::with_charge_limit_paths(None, ps_root.clone(), Some(state_path));
    let err = svc
        .set_charge_limit(false, None)
        .expect_err("write to 0444 must fail");
    match err {
        ServiceError::PermissionDenied(msg) => {
            assert!(
                msg.contains("charge_control_end_threshold requires udev rule or pkexec helper"),
                "unexpected permission error message: {msg}"
            );
        }
        other => panic!("expected ServiceError::PermissionDenied, got {other:?}"),
    }

    let top_up_err = svc
        .top_up_once()
        .expect_err("top_up_once on 0444 must fail");
    assert!(matches!(top_up_err, ServiceError::PermissionDenied(_)));

    // Restore write bit for clean teardown.
    fs::set_permissions(&threshold_path, fs::Permissions::from_mode(0o644)).expect("chmod 0644");
}

#[test]
fn legacy_power_snapshot_json_deserializes_with_default_charge_limit() {
    let legacy = serde_json::json!({
        "available": true,
        "on_battery": true,
        "battery": BatterySnapshot::default(),
        "power_profiles": PowerProfileSnapshot::default(),
        "usage_24h": []
    });
    let parsed: PowerSnapshot = serde_json::from_value(legacy).expect("legacy PowerSnapshot JSON");
    assert!(parsed.available);
    assert!(parsed.on_battery);
    assert_eq!(parsed.charge_limit, ChargeLimitSnapshot::default());
    check_inactive_fields(&parsed, false, 0);
}

#[test]
fn top_up_once_while_already_fully_charged_or_discharging_waits_for_state_exit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ps_root = dir.path().join("power_supply");
    let bat0 = ps_root.join("BAT0");
    fs::create_dir_all(&bat0).expect("mkdir BAT0");
    let threshold_path = bat0.join("charge_control_end_threshold");
    fs::write(&threshold_path, "80\n").expect("write initial 80");
    let state_path = dir.path().join("state/battery/charge-limit.json");

    let svc = PowerService::with_charge_limit_paths(None, ps_root.clone(), Some(state_path));

    check_full_charge_cycle(&svc, &threshold_path);
    check_direct_unplug(&svc, &threshold_path);
    check_discharge_cycle(&svc, &threshold_path);
}

fn seed_full_charge(svc: &PowerService) {
    // Seed snapshot as FullyCharged (EC halted at 80% cap).
    svc.apply_snapshot(PowerSnapshot {
        available: true,
        on_battery: false,
        battery: BatterySnapshot {
            is_present: true,
            percentage: 80.0,
            state: BatteryState::FullyCharged,
            ..BatterySnapshot::default()
        },
        ..PowerSnapshot::default()
    });
}

fn check_full_charge_cycle(svc: &PowerService, threshold_path: &Path) {
    seed_full_charge(svc);
    // 1. Trigger top_up_once while already FullyCharged.
    let top = svc.top_up_once().expect("top_up_once while FullyCharged");
    assert!(top.top_up_active);
    check_threshold(threshold_path, "100");

    // Repeated FullyCharged updates before EC begins charging must NOT prematurely re-arm.
    expect_no_rearm(svc, BatteryState::FullyCharged, "repeated FullyCharged");
    check_threshold(threshold_path, "100");
    assert!(svc.snapshot().top_up_active);

    // Transition FullyCharged -> Charging clears awaiting_state_exit without re-arming.
    expect_no_rearm(svc, BatteryState::Charging, "Charging after top_up");
    check_threshold(threshold_path, "100");
    assert!(svc.snapshot().top_up_active);

    // Subsequent Charging -> FullyCharged re-arms 80%.
    let rearmed = svc
        .on_battery_state_update(BatteryState::FullyCharged)
        .expect("FullyCharged after Charging")
        .expect("should re-arm");
    assert!(!rearmed.top_up_active);
    assert_eq!(rearmed.percent, 80);
    check_threshold(threshold_path, "80");
}

fn check_direct_unplug(svc: &PowerService, threshold_path: &Path) {
    // 2. Trigger top_up_once while FullyCharged, then directly unplug (FullyCharged -> Discharging) -> re-arms!
    seed_full_charge(svc);
    svc.top_up_once().expect("top_up_once before unplug");
    check_threshold(threshold_path, "100");
    let rearmed_unplug = svc
        .on_battery_state_update(BatteryState::Discharging)
        .expect("Discharging from FullyCharged")
        .expect("should re-arm on unplug");
    assert!(!rearmed_unplug.top_up_active);
    check_threshold(threshold_path, "80");
}

fn check_discharge_cycle(svc: &PowerService, threshold_path: &Path) {
    // 3. Trigger top_up_once while already Discharging: repeated Discharging ignored; Charging -> Discharging re-arms.
    svc.apply_snapshot(PowerSnapshot {
        available: true,
        on_battery: true,
        battery: BatterySnapshot {
            is_present: true,
            percentage: 70.0,
            state: BatteryState::Discharging,
            ..BatterySnapshot::default()
        },
        ..PowerSnapshot::default()
    });
    svc.top_up_once().expect("top_up_once while Discharging");
    check_threshold(threshold_path, "100");
    expect_no_rearm(svc, BatteryState::Discharging, "repeated Discharging");
    assert!(svc.snapshot().top_up_active);
    expect_no_rearm(svc, BatteryState::Charging, "plugged in Charging");
    assert!(svc.snapshot().top_up_active);
    let rearmed_after_charge = svc
        .on_battery_state_update(BatteryState::Discharging)
        .expect("Discharging after Charging")
        .expect("should re-arm after Charging -> Discharging");
    assert!(!rearmed_after_charge.top_up_active);
    check_threshold(threshold_path, "80");
}

#[cfg(unix)]
#[test]
fn accepts_in_root_symlinked_battery_directory() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().expect("root tempdir");
    let target_dir = root.path().join("_devices/BAT0");
    fs::create_dir_all(&target_dir).expect("mkdir _devices/BAT0");
    let threshold = target_dir.join("charge_control_end_threshold");
    fs::write(&threshold, "80\n").expect("write 80");
    symlink("_devices/BAT0", root.path().join("BAT0")).expect("symlink in-root BAT0");

    let snap = read_charge_limit_in(root.path(), None);
    check_bat0(&snap, 80);

    let written = write_charge_limit_in(root.path(), true, 75).expect("write in-root BAT0");
    check_limit(&written, 75);
    assert_eq!(fs::read_to_string(&threshold).expect("read").trim(), "75");
}
