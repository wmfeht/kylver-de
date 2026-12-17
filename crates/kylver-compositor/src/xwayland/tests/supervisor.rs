// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use crate::xwayland::{
    XWaylandRestartDecision, XWaylandRestartPolicy, XWaylandSupervisor, XWaylandSupervisorStatus,
};

#[test]
fn restart_policy_defaults_and_bounded_exponential_backoff() {
    let policy = XWaylandRestartPolicy::default();
    assert_eq!(
        (policy.initial_backoff, policy.max_backoff),
        (Duration::from_millis(500), Duration::from_secs(8))
    );
    assert_eq!(policy.healthy_reset_window, Duration::from_secs(30));
    assert_eq!(
        (policy.max_restarts_in_window, policy.crash_window),
        (5, Duration::from_secs(60))
    );
    for (attempt, ms) in [
        (0, 500),
        (1, 500),
        (2, 1000),
        (3, 2000),
        (4, 4000),
        (5, 8000),
        (6, 8000),
        (u32::MAX, 8000),
    ] {
        assert_eq!(
            policy.backoff_for_attempt(attempt),
            Duration::from_millis(ms)
        );
    }
}

fn check_scheduled(
    sup: &mut XWaylandSupervisor,
    now: Instant,
    attempt: u32,
    expected_backoff: Duration,
) -> Instant {
    let decision = sup.record_failure(now);
    let expected_restart_at = now + expected_backoff;
    assert_eq!(
        decision,
        XWaylandRestartDecision::Scheduled {
            attempt,
            backoff: expected_backoff,
            restart_at: expected_restart_at,
        }
    );
    assert_eq!(
        sup.status(),
        XWaylandSupervisorStatus::BackoffPending {
            attempt,
            restart_at: expected_restart_at,
        }
    );
    assert_waiting(sup, now, expected_backoff);
    expected_restart_at
}

fn check_countdown(sup: &XWaylandSupervisor, now: Instant, expected_backoff: Duration) {
    let half = expected_backoff / 2;
    assert_waiting(sup, now + half, expected_backoff - half);
    let now = now + expected_backoff;
    assert_eq!(sup.next_wakeup(now), Some(Duration::ZERO));
    assert!(sup.is_restart_due(now));
}

fn assert_waiting(sup: &XWaylandSupervisor, now: Instant, remaining: Duration) {
    assert_eq!(sup.next_wakeup(now), Some(remaining));
    assert!(!sup.is_restart_due(now));
}

fn assert_idle(sup: &XWaylandSupervisor, now: Instant, later: Instant) {
    assert_eq!(sup.next_wakeup(now), None);
    assert!(!sup.is_restart_due(later));
}

#[test]
fn supervisor_exponential_backoff_and_healthy_uptime_reset() {
    let policy = XWaylandRestartPolicy {
        max_restarts_in_window: 0,
        ..XWaylandRestartPolicy::default()
    };
    let mut sup = XWaylandSupervisor::new(policy);
    assert_eq!(sup.status(), XWaylandSupervisorStatus::Starting);
    assert_eq!(sup.restart_count(), 0);
    assert!(!sup.is_shutting_down());

    let t0 = Instant::now();
    let mut now = t0;

    let expected = [
        (1_u32, Duration::from_millis(500)),
        (2, Duration::from_secs(1)),
        (3, Duration::from_secs(2)),
        (4, Duration::from_secs(4)),
        (5, Duration::from_secs(8)),
        (6, Duration::from_secs(8)),
    ];

    for (idx, (attempt, expected_backoff)) in expected.into_iter().enumerate() {
        sup.note_ready(now);
        assert_eq!(sup.status(), XWaylandSupervisorStatus::Running);
        assert_eq!(sup.next_wakeup(now), None);

        // Crash well before the 30s healthy reset threshold (29s on last iteration).
        let uptime = if idx + 1 == expected.len() {
            Duration::from_secs(29)
        } else {
            Duration::from_secs(1)
        };
        now += uptime;
        let restart_at = check_scheduled(&mut sup, now, attempt, expected_backoff);
        check_countdown(&sup, now, expected_backoff);
        now = restart_at;
        sup.note_respawned(now);
        assert_eq!(sup.status(), XWaylandSupervisorStatus::Starting);
        assert_eq!(sup.restart_count(), attempt);
        assert_eq!(sup.next_wakeup(now), None);
    }
    check_healthy_reset(&mut sup, now);
}

fn check_healthy_reset(sup: &mut XWaylandSupervisor, mut now: Instant) {
    // Run healthy for >= 30s (exact boundary), then crash: backoff must reset to 500ms.
    sup.note_ready(now);
    now += Duration::from_secs(30);
    let reset_decision = sup.record_failure(now);
    assert_eq!(
        reset_decision,
        XWaylandRestartDecision::Scheduled {
            attempt: 1,
            backoff: Duration::from_millis(500),
            restart_at: now + Duration::from_millis(500),
        }
    );

    // Verify `note_healthy_tick` also resets the failure streak once >= 30s elapsed.
    now += Duration::from_millis(500);
    sup.note_respawned(now);
    sup.note_ready(now);
    now += Duration::from_secs(1);
    assert!(matches!(
        sup.record_failure(now),
        XWaylandRestartDecision::Scheduled { attempt: 2, .. }
    ));
    now += Duration::from_secs(1);
    sup.note_respawned(now);
    sup.note_ready(now);
    sup.note_healthy_tick(now + Duration::from_secs(31));
    now += Duration::from_secs(31);
    assert_eq!(
        sup.record_failure(now),
        XWaylandRestartDecision::Scheduled {
            attempt: 1,
            backoff: Duration::from_millis(500),
            restart_at: now + Duration::from_millis(500),
        }
    );
}

#[test]
fn supervisor_circuit_breaker_caps_at_five_restarts_per_60s_window() {
    let policy = XWaylandRestartPolicy::default();
    let mut sup = XWaylandSupervisor::new(policy);
    let t0 = Instant::now();
    let mut now = t0;

    let expected_backoffs = [
        Duration::from_millis(500),
        Duration::from_secs(1),
        Duration::from_secs(2),
        Duration::from_secs(4),
        Duration::from_secs(8),
    ];

    for (idx, expected_backoff) in expected_backoffs.into_iter().enumerate() {
        let attempt = u32::try_from(idx + 1).expect("small attempt index");
        sup.note_ready(now);
        now += Duration::from_secs(1);
        assert_eq!(
            sup.record_failure(now),
            XWaylandRestartDecision::Scheduled {
                attempt,
                backoff: expected_backoff,
                restart_at: now + expected_backoff,
            }
        );
        now += expected_backoff;
        assert!(sup.is_restart_due(now));
        sup.note_respawned(now);
    }
    assert_eq!(sup.restart_count(), 5);
    check_latched_breaker(&mut sup, now);
}

fn check_latched_breaker(sup: &mut XWaylandSupervisor, mut now: Instant) {
    // 6th failure inside the 60s window trips the circuit breaker (cap = 5 restarts / 60s).
    sup.note_ready(now);
    now += Duration::from_secs(1);
    assert_eq!(
        sup.record_failure(now),
        XWaylandRestartDecision::CircuitOpened {
            restarts_in_window: 5,
        }
    );
    assert_eq!(
        sup.status(),
        XWaylandSupervisorStatus::CircuitOpen {
            restarts_in_window: 5,
        }
    );
    assert_idle(sup, now, now + Duration::from_secs(300));

    // Circuit breaker remains latched on subsequent failure reports even past 60s.
    assert_eq!(
        sup.record_failure(now + Duration::from_secs(120)),
        XWaylandRestartDecision::CircuitOpened {
            restarts_in_window: 5,
        }
    );
}

#[test]
fn supervisor_sliding_window_expiry_allows_restart_after_60s() {
    let mut sup = XWaylandSupervisor::default();
    let t0 = Instant::now();

    // Record 5 restarts at t0 + 0s, 2s, 5s, 10s, 20s (at cap, not yet tripped).
    let failure_offsets = [0_u64, 2, 5, 10, 20];
    for (idx, offset) in failure_offsets.into_iter().enumerate() {
        let at = t0 + Duration::from_secs(offset);
        let decision = sup.record_failure(at);
        assert!(
            matches!(decision, XWaylandRestartDecision::Scheduled { attempt, .. } if attempt == u32::try_from(idx + 1).expect("small index")),
            "failure {idx} must schedule restart, got {decision:?}"
        );
        let respawn_at = match decision {
            XWaylandRestartDecision::Scheduled { restart_at, .. } => restart_at,
            other => panic!("expected Scheduled decision, got {other:?}"),
        };
        sup.note_respawned(respawn_at);
    }

    // Become ready at t0 + 40s, then crash at t0 + 60s:
    // - uptime is 20s (< 30s healthy reset), so consecutive backoff stays capped at 8s (attempt 6)
    // - oldest restart (at t0) is now 60s old (>= crash_window), so it is pruned (4 remain < 5)
    sup.note_ready(t0 + Duration::from_secs(40));
    let crash_after_expiry = t0 + Duration::from_secs(60);
    assert_eq!(
        sup.record_failure(crash_after_expiry),
        XWaylandRestartDecision::Scheduled {
            attempt: 6,
            backoff: Duration::from_secs(8),
            restart_at: crash_after_expiry + Duration::from_secs(8),
        }
    );

    // Respawn and run healthy past both healthy_reset_window (30s) and all earlier 60s entries.
    let respawn_at = crash_after_expiry + Duration::from_secs(8);
    sup.note_respawned(respawn_at);
    sup.note_ready(respawn_at);
    let later_crash = respawn_at + Duration::from_secs(65);
    assert_eq!(
        sup.record_failure(later_crash),
        XWaylandRestartDecision::Scheduled {
            attempt: 1,
            backoff: Duration::from_millis(500),
            restart_at: later_crash + Duration::from_millis(500),
        }
    );
}

#[test]
fn supervisor_shutdown_suppresses_restarts_and_cancels_pending_backoff() {
    let mut sup = XWaylandSupervisor::default();
    let t0 = Instant::now();

    let scheduled = sup.record_failure(t0);
    assert!(matches!(
        scheduled,
        XWaylandRestartDecision::Scheduled { attempt: 1, .. }
    ));
    assert_eq!(sup.next_wakeup(t0), Some(Duration::from_millis(500)));

    // Intentional shutdown immediately cancels pending backoff and suppresses future failures.
    sup.shutdown();
    assert!(sup.is_shutting_down());
    assert_eq!(sup.status(), XWaylandSupervisorStatus::Shutdown);
    assert_idle(&sup, t0, t0 + Duration::from_secs(10));
    check_suppressed(&mut sup, t0);
}

fn check_suppressed(sup: &mut XWaylandSupervisor, t0: Instant) {
    assert_eq!(
        sup.record_failure(t0 + Duration::from_secs(1)),
        XWaylandRestartDecision::Suppressed
    );
    assert_idle(
        sup,
        t0 + Duration::from_secs(1),
        t0 + Duration::from_secs(10),
    );

    // Late readiness or respawn notifications after shutdown remain inert.
    sup.note_ready(t0 + Duration::from_secs(2));
    sup.note_respawned(t0 + Duration::from_secs(2));
    assert_eq!(sup.status(), XWaylandSupervisorStatus::Shutdown);
    assert_eq!(sup.restart_count(), 0);
}

#[test]
fn xwayland_host_shutdown_never_schedules_restart_when_xwayland_is_installed() {
    use kylver_core::Size;
    use smithay::reexports::wayland_server::Display;

    use crate::{state::KylverState, xwayland::XWaylandHost};

    if !std::path::Path::new("/usr/bin/Xwayland").exists() {
        return;
    }

    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-xwayland-shutdown-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    state.headless_mode = true;

    let mut host = XWaylandHost::start(&mut state).expect("spawn XWaylandHost");
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && state.xwayland_display.is_none() {
        display
            .dispatch_clients(&mut state)
            .expect("dispatch Wayland clients");
        host.dispatch(&mut state);
        display.flush_clients().expect("flush Wayland clients");
        std::thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(
        host.supervisor().status(),
        XWaylandSupervisorStatus::Running
    );
    assert_eq!(host.next_wakeup(Instant::now()), None);

    host.shutdown(&mut state);
    let supervisor = host.supervisor();
    assert_eq!(
        (supervisor.is_shutting_down(), supervisor.status()),
        (true, XWaylandSupervisorStatus::Shutdown)
    );
    assert_eq!(host.next_wakeup(Instant::now()), None);
    assert!(!state.xwayland_needs_restart);
    check_late_disconnect(&mut host, &mut state);
}

fn check_late_disconnect(
    host: &mut crate::xwayland::XWaylandHost,
    state: &mut crate::state::KylverState,
) {
    // Even if a disconnect signal arrives after shutdown, dispatch must never restart.
    state.xwayland_needs_restart = true;
    host.dispatch(state);
    assert_eq!(state.xwayland_restart_count, 0);
    assert_eq!(host.next_wakeup(Instant::now()), None);
    assert!(!state.xwayland_needs_restart);
}
