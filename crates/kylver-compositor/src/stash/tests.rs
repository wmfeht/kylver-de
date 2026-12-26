// SPDX-License-Identifier: MIT

mod configuration;

use std::sync::{Arc, Mutex};

use super::*;

#[derive(Debug, Default)]
struct MockFreezerLog {
    frozen: Vec<String>,
    thawed: Vec<String>,
    thaw_attempts: Vec<String>,
    fail_next_thaws: usize,
    active_frozen: HashSet<String>,
    unit_by_pid: HashMap<u32, String>,
    resolve_calls: usize,
}

struct MockUnitFreezer {
    log: Arc<Mutex<MockFreezerLog>>,
}

impl MockUnitFreezer {
    fn new() -> (Self, Arc<Mutex<MockFreezerLog>>) {
        let log = Arc::new(Mutex::new(MockFreezerLog::default()));
        (
            Self {
                log: Arc::clone(&log),
            },
            log,
        )
    }
}

impl UnitFreezer for MockUnitFreezer {
    fn resolve_unit_for_pidfd(&self, _pidfd: BorrowedFd<'_>, pid: u32) -> Option<String> {
        let mut guard = self.log.lock().expect("log lock");
        guard.resolve_calls += 1;
        guard.unit_by_pid.get(&pid).cloned()
    }

    fn resolve_unit_for_activity_pid(&self, pid: u32) -> Option<String> {
        self.log
            .lock()
            .expect("log lock")
            .unit_by_pid
            .get(&pid)
            .cloned()
    }

    fn freeze_unit(&mut self, unit: &str) -> Result<(), String> {
        let mut guard = self.log.lock().expect("log lock");
        guard.frozen.push(unit.to_owned());
        guard.active_frozen.insert(unit.to_owned());
        Ok(())
    }

    fn thaw_unit(&mut self, unit: &str) -> Result<(), String> {
        let mut guard = self.log.lock().expect("log lock");
        guard.thaw_attempts.push(unit.to_owned());
        if guard.fail_next_thaws > 0 {
            guard.fail_next_thaws -= 1;
            return Err("systemd manager busy".to_owned());
        }
        guard.thawed.push(unit.to_owned());
        guard.active_frozen.remove(unit);
        Ok(())
    }
}

fn base_wayland_ctx(id: u64, app_id: &str, pid: u32, unit: &str) -> StashWindowContext {
    StashWindowContext {
        id: WindowId(id),
        app_id: app_id.to_owned(),
        is_wayland: true,
        client_pid: Some(pid),
        systemd_unit: Some(unit.to_owned()),
        live_windows_in_unit: 1,
        has_idle_inhibitor: false,
        is_being_captured: false,
        owns_selection: false,
        has_unsignaled_explicit_sync: false,
        has_active_child_workload: false,
    }
}

#[test]
fn unit_isolation_validator_and_hybrid_v1_v2_cgroup_parser() {
    assert!(is_isolated_app_systemd_unit("app-firefox-1234.scope"));
    assert!(is_isolated_app_systemd_unit(
        "app-gnome-org.mozilla.firefox-42.scope"
    ));
    assert!(is_isolated_app_systemd_unit("app-spotify.service"));

    for rejected in [
        "",
        "app-.scope",
        "app-.service",
        "session-2.scope",
        "kylver.service",
        "kylver-shell.service",
        "kylver-portal.service",
        "app-kylver-shell-1.scope",
        "xdg-desktop-portal-gtk.service",
        "dbus-broker.service",
        "init.scope",
        "user@1000.service",
        "app.slice",
        "app-foo/bar.scope",
    ] {
        assert!(
            !is_isolated_app_systemd_unit(rejected),
            "unit `{rejected}` must NOT be freeze-eligible"
        );
    }

    // Regression test: hybrid cgroup v1+v2 file starting with root-only v1 lines (`12:pids:/`)
    // must NOT abort on `/` and must prefer the unified v2 `0::` hierarchy line.
    let hybrid_cgroup = "\
12:pids:/\n\
11:memory:/\n\
1:name=systemd:/user.slice/user-1000.slice/session-2.scope\n\
0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-firefox-9876.scope\n";
    assert_eq!(
        parse_systemd_unit_from_cgroup(hybrid_cgroup).as_deref(),
        Some("app-firefox-9876.scope")
    );

    // Pure v1 fallback skipping root-only lines works too.
    let v1_only = "12:pids:/\n1:name=systemd:/user.slice/app-code-55.scope\n";
    assert_eq!(
        parse_systemd_unit_from_cgroup(v1_only).as_deref(),
        Some("app-code-55.scope")
    );

    assert!(proc_stat_is_running_state(
        "1234 (cargo) R 100 100 100 0 -1"
    ));
    assert!(!proc_stat_is_running_state(
        "1234 (bash) S 100 100 100 0 -1"
    ));
}

#[test]
fn full_lifecycle_stash_grace_freeze_and_immediate_thaw_on_resume_and_drop() {
    let (freezer, log) = MockUnitFreezer::new();
    let mut mgr = StashSuspendManager::new(StashConfig::default(), Box::new(freezer));
    mgr.on_activity_snapshot(ActivitySnapshot::default());

    let t0 = Instant::now();
    let ctx = base_wayland_ctx(1, "firefox", 1001, "app-firefox-1001.scope");

    // 1. Stash immediately sets WaylandSuspended without freezing yet.
    let decision = mgr.evaluate_window(&ctx, t0);
    assert_initial_suspension(&decision);
    assert!(log.lock().expect("lock").frozen.is_empty());
    assert_grace_deadline(&mgr, t0);

    // 2. Before 250 ms grace period elapses: no freeze yet.
    assert!(
        mgr.tick(t0 + Duration::from_millis(249), std::slice::from_ref(&ctx))
            .is_empty()
    );
    assert!(log.lock().expect("lock").frozen.is_empty());

    // 3. At 250 ms: FreezeUnit called and state advances to ProcessFrozen.
    let transitions = mgr.tick(t0 + Duration::from_millis(250), std::slice::from_ref(&ctx));
    assert_firefox_frozen(&mgr, t0, transitions, &log);

    // 4. Resume immediately calls ThawUnit.
    assert_eq!(mgr.resume_window(WindowId(1)), ThawOutcome::Thawed);
    assert_eq!(mgr.resume_window(WindowId(1)), ThawOutcome::NotFrozen);
    assert!(!mgr.is_window_frozen(WindowId(1)));
    assert_eq!(
        log.lock().expect("lock").thawed,
        vec!["app-firefox-1001.scope".to_owned()]
    );

    // 5. Re-stash + freeze + Drop guarantees synchronous ThawUnit.
    let ctx2 = base_wayland_ctx(2, "gimp", 2002, "app-gimp-2002.scope");
    let _ = mgr.evaluate_window(&ctx2, t0);
    let _ = mgr.tick(t0 + Duration::from_millis(300), &[ctx2]);
    assert!(mgr.frozen_units().contains("app-gimp-2002.scope"));
    drop(mgr);
    assert!(
        log.lock()
            .expect("lock")
            .thawed
            .contains(&"app-gimp-2002.scope".to_owned()),
        "Drop must synchronously thaw every tracked frozen unit"
    );
    assert!(log.lock().expect("lock").active_frozen.is_empty());
}

fn assert_initial_suspension(decision: &StashEvalDecision) {
    assert_eq!(decision.state, StashSuspendState::WaylandSuspended);
    assert!(decision.set_wayland_suspended);
    assert!(decision.changed);
}

fn assert_grace_deadline(mgr: &StashSuspendManager, t0: Instant) {
    assert_eq!(mgr.next_deadline(t0), Some(Duration::from_millis(250)));
    assert!(!mgr.has_due_freeze(t0 + Duration::from_millis(249)));
    assert!(mgr.has_due_freeze(t0 + Duration::from_millis(250)));
}

fn assert_firefox_frozen(
    mgr: &StashSuspendManager,
    t0: Instant,
    transitions: Vec<(WindowId, StashSuspendState)>,
    log: &Mutex<MockFreezerLog>,
) {
    assert_eq!(
        transitions,
        vec![(WindowId(1), StashSuspendState::ProcessFrozen)]
    );
    assert!(mgr.is_window_frozen(WindowId(1)));
    assert!(!mgr.has_due_freeze(t0 + Duration::from_secs(10)));
    assert_eq!(
        log.lock().expect("lock").frozen,
        vec!["app-firefox-1001.scope".to_owned()]
    );
}

#[test]
fn xwayland_reports_stashed_exempt_and_non_isolated_units_never_call_freeze_unit() {
    let (freezer, log) = MockUnitFreezer::new();
    let mut mgr = StashSuspendManager::new(StashConfig::default(), Box::new(freezer));
    mgr.on_activity_snapshot(ActivitySnapshot::default());
    let t0 = Instant::now();

    let x11_ctx = StashWindowContext {
        id: WindowId(10),
        app_id: "steam".to_owned(),
        is_wayland: false,
        client_pid: Some(4000),
        systemd_unit: Some("app-steam-4000.scope".to_owned()),
        live_windows_in_unit: 1,
        has_idle_inhibitor: false,
        is_being_captured: false,
        owns_selection: false,
        has_unsignaled_explicit_sync: false,
        has_active_child_workload: false,
    };
    let x11_dec = mgr.evaluate_window(&x11_ctx, t0);
    assert_eq!(
        x11_dec.state,
        StashSuspendState::StashedExempt,
        "XWayland windows must mirror StashedExempt so UI never shows misleading Suspended badge"
    );
    assert!(!x11_dec.set_wayland_suspended);

    let session_ctx = base_wayland_ctx(11, "app", 4001, "session-1.scope");
    let kylver_ctx = base_wayland_ctx(12, "app", 4002, "kylver.service");
    let no_unit_ctx = StashWindowContext {
        systemd_unit: None,
        ..base_wayland_ctx(13, "app", 4003, "")
    };

    for ctx in [&session_ctx, &kylver_ctx, &no_unit_ctx] {
        let dec = mgr.evaluate_window(ctx, t0);
        assert_eq!(dec.state, StashSuspendState::WaylandSuspended);
    }
    assert!(
        mgr.tick(
            t0 + Duration::from_secs(5),
            &[x11_ctx, session_ctx, kylver_ctx, no_unit_ctx]
        )
        .is_empty()
    );
    assert!(log.lock().expect("lock").frozen.is_empty());
}

#[test]
fn multi_window_scope_holds_at_wayland_suspended_and_second_window_thaws_frozen_scope() {
    let (freezer, log) = MockUnitFreezer::new();
    let mut mgr = StashSuspendManager::new(StashConfig::default(), Box::new(freezer));
    mgr.on_activity_snapshot(ActivitySnapshot::default());
    let t0 = Instant::now();

    let mut multi_ctx = base_wayland_ctx(1, "firefox", 1001, "app-firefox-1001.scope");
    multi_ctx.live_windows_in_unit = 2;
    let _ = mgr.evaluate_window(&multi_ctx, t0);
    assert!(
        mgr.tick(
            t0 + Duration::from_secs(1),
            std::slice::from_ref(&multi_ctx)
        )
        .is_empty()
    );
    assert!(log.lock().expect("lock").frozen.is_empty());

    let single_ctx = base_wayland_ctx(2, "code", 1002, "app-code-1002.scope");
    let _ = mgr.evaluate_window(&single_ctx, t0);
    let transitions = mgr.tick(t0 + Duration::from_millis(300), &[single_ctx]);
    assert_eq!(
        transitions,
        vec![(WindowId(2), StashSuspendState::ProcessFrozen)]
    );

    let unit_res = mgr.thaw_unit_if_frozen("app-code-1002.scope");
    assert_eq!(unit_res.outcome, ThawOutcome::Thawed);
    assert_eq!(unit_res.downgraded, vec![WindowId(2)]);
    assert_eq!(
        mgr.window_state(WindowId(2)),
        Some(StashSuspendState::WaylandSuspended)
    );
    assert_eq!(
        log.lock().expect("lock").thawed,
        vec!["app-code-1002.scope".to_owned()]
    );
}

#[test]
fn safety_guards_and_explicit_sync_deferral_avoid_busy_spin() {
    let (freezer, log) = MockUnitFreezer::new();
    let mut mgr = StashSuspendManager::new(StashConfig::default(), Box::new(freezer));
    let t0 = Instant::now();

    // 1. Shell-disconnect stale-snapshot fail-safe holds freeze until fresh snapshot arrives.
    let mut ctx = base_wayland_ctx(1, "gedit", 3001, "app-gedit-3001.scope");
    assert!(!mgr.is_activity_snapshot_fresh());
    let _ = mgr.evaluate_window(&ctx, t0);
    assert!(
        mgr.tick(t0 + Duration::from_secs(1), std::slice::from_ref(&ctx))
            .is_empty()
    );
    assert!(log.lock().expect("lock").frozen.is_empty());

    // 2. D-Bus service owner PID holds at WaylandSuspended.
    mgr.on_activity_snapshot(ActivitySnapshot {
        active_media_pids: Vec::new(),
        active_media_app_names: Vec::new(),
        dbus_service_pids: vec![3001],
    });
    let _ = mgr.evaluate_window(&ctx, t0);
    assert!(
        mgr.tick(t0 + Duration::from_secs(1), std::slice::from_ref(&ctx))
            .is_empty()
    );
    assert!(log.lock().expect("lock").frozen.is_empty());

    check_terminal_and_child_guards(&mut mgr, t0);

    // 4. Selection owner holds at WaylandSuspended.
    ctx.owns_selection = true;
    let _ = mgr.evaluate_window(&ctx, t0);
    assert!(
        mgr.tick(t0 + Duration::from_secs(1), std::slice::from_ref(&ctx))
            .is_empty()
    );

    // 5. Explicit-sync acquire unsignaled -> defers AND advances deadline by 50ms!
    ctx.owns_selection = false;
    ctx.has_unsignaled_explicit_sync = true;
    let _ = mgr.evaluate_window(&ctx, t0);
    let t_defer = t0 + Duration::from_millis(300);
    assert!(mgr.tick(t_defer, std::slice::from_ref(&ctx)).is_empty());
    assert!(log.lock().expect("lock").frozen.is_empty());
    assert_sync_backoff(&mgr, t_defer);

    // Explicit-sync acquire signals -> after 50ms poll window, freezes cleanly!
    ctx.has_unsignaled_explicit_sync = false;
    let transitions = mgr.tick(
        t_defer + Duration::from_millis(FREEZE_DEFER_POLL_MS),
        std::slice::from_ref(&ctx),
    );
    assert_eq!(
        transitions,
        vec![(WindowId(1), StashSuspendState::ProcessFrozen)]
    );
    assert_eq!(
        log.lock().expect("lock").frozen,
        vec!["app-gedit-3001.scope".to_owned()]
    );

    // 6. Shell disconnects -> new stashed window is held at WaylandSuspended again.
    mgr.on_shell_disconnected();
    assert!(!mgr.is_activity_snapshot_fresh());
    let ctx4 = base_wayland_ctx(4, "notes", 3004, "app-notes-3004.scope");
    let _ = mgr.evaluate_window(&ctx4, t0 + Duration::from_secs(2));
    assert!(
        mgr.tick(t0 + Duration::from_secs(5), &[ctx4]).is_empty(),
        "disconnected shell must hold all new FreezeUnit transitions"
    );
}

fn check_terminal_and_child_guards(mgr: &mut StashSuspendManager, t0: Instant) {
    // 3. Terminals in never_freeze and active child workloads never freeze.
    mgr.on_activity_snapshot(ActivitySnapshot::default());
    let term_ctx = base_wayland_ctx(2, "foot", 3002, "app-foot-3002.scope");
    let _ = mgr.evaluate_window(&term_ctx, t0);
    assert!(
        mgr.tick(t0 + Duration::from_secs(1), std::slice::from_ref(&term_ctx))
            .is_empty()
    );

    let mut child_ctx = base_wayland_ctx(3, "builder", 3003, "app-builder-3003.scope");
    child_ctx.has_active_child_workload = true;
    let _ = mgr.evaluate_window(&child_ctx, t0);
    let t_child = t0 + Duration::from_millis(300);
    assert!(
        mgr.tick(t_child, std::slice::from_ref(&child_ctx))
            .is_empty()
    );
    assert_eq!(
        mgr.next_deadline(t_child),
        Some(Duration::from_millis(FREEZE_DEFER_POLL_MS)),
        "active child deferral must advance deadline by 50ms to prevent 100% CPU busy-spin"
    );
}

fn assert_sync_backoff(mgr: &StashSuspendManager, t_defer: Instant) {
    assert!(
        mgr.next_deadline(t_defer)
            .is_some_and(|d| d >= Duration::from_millis(FREEZE_DEFER_POLL_MS)),
        "explicit-sync deferral must advance freeze_eligible_at by >= 50ms to avoid busy-spin"
    );
    assert!(!mgr.has_due_freeze(t_defer));
}

#[test]
fn multiprocess_scope_matching_catches_helper_dbus_and_media_subprocesses() {
    let (freezer, log) = MockUnitFreezer::new();
    {
        let mut guard = log.lock().expect("lock");
        // Window runs in PID 6001, helper subprocess runs in PID 6099 — same isolated scope!
        guard
            .unit_by_pid
            .insert(6001, "app-electron-6001.scope".to_owned());
        guard
            .unit_by_pid
            .insert(6099, "app-electron-6001.scope".to_owned());
    }
    let mut mgr = StashSuspendManager::new(StashConfig::default(), Box::new(freezer));
    let t0 = Instant::now();
    let ctx = base_wayland_ctx(1, "discord", 6001, "app-electron-6001.scope");

    // Helper subprocess 6099 owns an SNI tray / paused MPRIS D-Bus name -> blocks FreezeUnit!
    mgr.on_activity_snapshot(ActivitySnapshot {
        active_media_pids: Vec::new(),
        active_media_app_names: Vec::new(),
        dbus_service_pids: vec![6099],
    });
    let dec = mgr.evaluate_window(&ctx, t0);
    assert_eq!(dec.state, StashSuspendState::WaylandSuspended);
    assert!(
        mgr.tick(t0 + Duration::from_secs(1), std::slice::from_ref(&ctx))
            .is_empty(),
        "D-Bus helper PID inside the same app-*.scope must prevent FreezeUnit"
    );
    assert!(log.lock().expect("lock").frozen.is_empty());

    // Helper subprocess 6099 plays audio (PipeWire sec_pid = 6099) -> StashedExempt!
    mgr.on_activity_snapshot(ActivitySnapshot {
        active_media_pids: vec![6099],
        active_media_app_names: Vec::new(),
        dbus_service_pids: vec![6099],
    });
    let dec = mgr.evaluate_window(&ctx, t0 + Duration::from_secs(2));
    assert_eq!(
        dec.state,
        StashSuspendState::StashedExempt,
        "active media helper PID inside the same app-*.scope must exempt the window"
    );
    assert!(!dec.set_wayland_suspended);
}

#[test]
fn pidfd_unit_lookup_is_cached_and_invalidated_cleanly() {
    let (freezer, log) = MockUnitFreezer::new();
    let my_pid = std::process::id();
    log.lock()
        .expect("lock")
        .unit_by_pid
        .insert(my_pid, "app-self-1.scope".to_owned());
    let mut mgr = StashSuspendManager::new(StashConfig::default(), Box::new(freezer));
    let pidfd = open_pidfd(my_pid).expect("open self pidfd");

    assert_eq!(
        mgr.resolve_unit_for_pidfd_cached(pidfd.as_fd(), my_pid)
            .as_deref(),
        Some("app-self-1.scope")
    );
    assert_eq!(
        mgr.resolve_unit_for_pidfd_cached(pidfd.as_fd(), my_pid)
            .as_deref(),
        Some("app-self-1.scope")
    );
    assert_eq!(
        log.lock().expect("lock").resolve_calls,
        1,
        "second unit resolution for same PID must hit cache without extra D-Bus RPC"
    );

    mgr.invalidate_pid_cache(my_pid);
    assert_eq!(
        mgr.resolve_unit_for_pidfd_cached(pidfd.as_fd(), my_pid)
            .as_deref(),
        Some("app-self-1.scope")
    );
    assert_eq!(log.lock().expect("lock").resolve_calls, 2);
}

#[test]
fn keep_active_exemptions_and_dynamic_activity_transitions_toggle_cleanly() {
    let (freezer, log) = MockUnitFreezer::new();
    let cfg = StashConfig {
        never_suspend: vec!["*.zoom.*".to_owned()],
        ..StashConfig::default()
    };
    let mut mgr = StashSuspendManager::new(cfg, Box::new(freezer));
    mgr.on_activity_snapshot(ActivitySnapshot::default());
    let t0 = Instant::now();

    let zoom_ctx = base_wayland_ctx(1, "us.zoom.Zoom", 5001, "app-zoom-5001.scope");
    let dec = mgr.evaluate_window(&zoom_ctx, t0);
    assert_eq!(dec.state, StashSuspendState::StashedExempt);
    assert!(!dec.set_wayland_suspended);

    let mut inhib_ctx = base_wayland_ctx(2, "mpv", 5002, "app-mpv-5002.scope");
    inhib_ctx.has_idle_inhibitor = true;
    let dec = mgr.evaluate_window(&inhib_ctx, t0);
    assert_eq!(dec.state, StashSuspendState::StashedExempt);
    assert!(!dec.set_wayland_suspended);

    let mut cap_ctx = base_wayland_ctx(3, "slides", 5003, "app-slides-5003.scope");
    cap_ctx.is_being_captured = true;
    let dec = mgr.evaluate_window(&cap_ctx, t0);
    assert_eq!(dec.state, StashSuspendState::StashedExempt);
    assert!(!dec.set_wayland_suspended);

    let media_ctx = base_wayland_ctx(4, "org.mozilla.firefox", 5004, "app-firefox-5004.scope");
    let dec = mgr.evaluate_window(&media_ctx, t0);
    assert_eq!(dec.state, StashSuspendState::WaylandSuspended);
    let transitions = mgr.tick(
        t0 + Duration::from_millis(300),
        std::slice::from_ref(&media_ctx),
    );
    assert_eq!(
        transitions,
        vec![(WindowId(4), StashSuspendState::ProcessFrozen)]
    );

    mgr.on_activity_snapshot(ActivitySnapshot {
        active_media_pids: vec![5004],
        active_media_app_names: Vec::new(),
        dbus_service_pids: Vec::new(),
    });
    let dec = mgr.evaluate_window(&media_ctx, t0 + Duration::from_millis(400));
    assert_eq!(dec.state, StashSuspendState::StashedExempt);
    assert!(!dec.set_wayland_suspended);
    assert_eq!(
        log.lock().expect("lock").thawed,
        vec!["app-firefox-5004.scope".to_owned()]
    );

    mgr.on_activity_snapshot(ActivitySnapshot::default());
    let t1 = t0 + Duration::from_secs(1);
    let dec = mgr.evaluate_window(&media_ctx, t1);
    assert_eq!(dec.state, StashSuspendState::WaylandSuspended);
    assert!(dec.set_wayland_suspended);
    let transitions = mgr.tick(t1 + Duration::from_millis(250), &[media_ctx]);
    assert_eq!(
        transitions,
        vec![(WindowId(4), StashSuspendState::ProcessFrozen)]
    );
    assert_eq!(log.lock().expect("lock").frozen.len(), 2);
}

#[test]
fn failed_thaw_retains_unit_for_retry_and_drop_cleanup() {
    let (freezer, log) = MockUnitFreezer::new();
    let mut mgr = StashSuspendManager::new(StashConfig::default(), Box::new(freezer));
    mgr.on_activity_snapshot(ActivitySnapshot::default());
    let t0 = Instant::now();
    let ctx = base_wayland_ctx(1, "firefox", 1001, "app-firefox-1001.scope");

    assert_eq!(mgr.resume_window(WindowId(99)), ThawOutcome::NotFrozen);
    assert_eq!(mgr.thaw_window(WindowId(99)), ThawOutcome::NotFrozen);
    assert_eq!(
        mgr.thaw_unit_if_frozen("app-firefox-1001.scope"),
        UnitThawResult {
            downgraded: Vec::new(),
            outcome: ThawOutcome::NotFrozen,
        }
    );

    let _ = mgr.evaluate_window(&ctx, t0);
    let _ = mgr.tick(t0 + Duration::from_millis(250), std::slice::from_ref(&ctx));
    assert!(mgr.is_window_frozen(WindowId(1)));

    // Fail once on resume: unit & tracked entry stay retained, then retry succeeds.
    log.lock().expect("lock").fail_next_thaws = 1;
    let first = mgr.resume_window(WindowId(1));
    assert_eq!(
        first,
        ThawOutcome::Failed {
            unit: "app-firefox-1001.scope".to_owned(),
            error: "systemd manager busy".to_owned(),
        }
    );
    assert_eq!(mgr.frozen_units().len(), 1);
    assert!(mgr.frozen_units().contains("app-firefox-1001.scope"));
    let retained_state = (
        mgr.window_state(WindowId(1)),
        mgr.is_window_frozen(WindowId(1)),
    );
    assert_eq!(
        retained_state,
        (Some(StashSuspendState::ProcessFrozen), true)
    );

    assert_eq!(mgr.resume_window(WindowId(1)), ThawOutcome::Thawed);
    assert!(mgr.frozen_units().is_empty());
    let attempts = log.lock().expect("lock").thaw_attempts.clone();
    assert_eq!(
        (mgr.window_state(WindowId(1)), attempts),
        (
            None,
            vec![
                "app-firefox-1001.scope".to_owned(),
                "app-firefox-1001.scope".to_owned(),
            ]
        )
    );
}

#[test]
fn drop_and_exempt_eval_retry_outstanding_failed_thaw() {
    let (freezer, log) = MockUnitFreezer::new();
    let mut mgr = StashSuspendManager::new(StashConfig::default(), Box::new(freezer));
    mgr.on_activity_snapshot(ActivitySnapshot::default());
    let t0 = Instant::now();
    let ctx2 = base_wayland_ctx(2, "gimp", 2002, "app-gimp-2002.scope");
    let _ = mgr.evaluate_window(&ctx2, t0);
    let _ = mgr.tick(t0 + Duration::from_millis(300), std::slice::from_ref(&ctx2));
    log.lock().expect("lock").fail_next_thaws = 1;
    assert!(mgr.thaw_window(WindowId(2)).is_failed());
    let retained_gimp = (
        mgr.window_state(WindowId(2)),
        mgr.frozen_units().len(),
        mgr.frozen_units().contains("app-gimp-2002.scope"),
    );
    assert_eq!(
        retained_gimp,
        (Some(StashSuspendState::ProcessFrozen), 1, true)
    );

    // Evaluation attempting exemption must also retain ProcessFrozen while thaw fails.
    log.lock().expect("lock").fail_next_thaws = 1;
    let mut exempt_ctx = ctx2;
    exempt_ctx.has_idle_inhibitor = true;
    let decision = mgr.evaluate_window(&exempt_ctx, t0 + Duration::from_millis(400));
    let exempt_result = (
        decision.state,
        decision.set_wayland_suspended,
        mgr.frozen_units().contains("app-gimp-2002.scope"),
        decision.thaw_error.is_some(),
    );
    assert_eq!(
        exempt_result,
        (StashSuspendState::ProcessFrozen, true, true, true)
    );

    // Drop makes another thaw attempt for the outstanding retained unit and succeeds.
    drop(mgr);
    let guard = log.lock().expect("lock");
    let gimp_attempts = guard
        .thaw_attempts
        .iter()
        .filter(|u| u.as_str() == "app-gimp-2002.scope")
        .count();
    assert_eq!(gimp_attempts, 3);
    assert!(guard.active_frozen.is_empty());
}

#[test]
fn thaw_unit_if_frozen_and_set_freezer_retain_failed_units() {
    let (freezer, log) = MockUnitFreezer::new();
    let mut mgr = StashSuspendManager::new(StashConfig::default(), Box::new(freezer));
    mgr.on_activity_snapshot(ActivitySnapshot::default());
    let t0 = Instant::now();
    let ctx = base_wayland_ctx(1, "code", 1002, "app-code-1002.scope");
    let _ = mgr.evaluate_window(&ctx, t0);
    let _ = mgr.tick(t0 + Duration::from_millis(300), &[ctx]);

    log.lock().expect("lock").fail_next_thaws = 1;
    let res = mgr.thaw_unit_if_frozen("app-code-1002.scope");
    let failed_snapshot = (
        res.outcome.is_failed(),
        res.downgraded.is_empty(),
        mgr.window_state(WindowId(1)),
        mgr.frozen_units().len(),
    );
    assert_eq!(
        failed_snapshot,
        (true, true, Some(StashSuspendState::ProcessFrozen), 1)
    );

    // Swapping freezer backend while thaw fails retains the unit on the new backend.
    let (replacement, replacement_log) = MockUnitFreezer::new();
    log.lock().expect("lock").fail_next_thaws = 1;
    mgr.set_freezer(Box::new(replacement));
    assert!(mgr.frozen_units().contains("app-code-1002.scope"));
    drop(mgr);
    assert_eq!(
        replacement_log.lock().expect("lock").thawed,
        vec!["app-code-1002.scope".to_owned()]
    );
}
