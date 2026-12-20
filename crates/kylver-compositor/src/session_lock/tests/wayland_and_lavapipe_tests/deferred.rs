// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn setup_outputs(state: &mut KylverState) -> (OutputId, OutputId) {
    use kylver_protocol::ipc::OutputSummary;
    let out1 = state.primary_output().expect("primary output").id;
    let out2 = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 1280,
        y: 0,
        transform: 0,
        enabled: true,
        ..OutputSummary::default()
    });
    (out1, out2)
}

fn assert_waiting(state: &KylverState, out1: OutputId, out2: OutputId) {
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locking);
    assert!(state.session_lock.has_live_lock());
    assert!(!state.session_lock.has_confirmed_lock());
    assert_pending_outputs(state, out1, out2);
}

fn assert_pending_outputs(state: &KylverState, out1: OutputId, out2: OutputId) {
    assert!(state.session_lock.is_output_pending_locked(out1));
    assert!(state.session_lock.is_output_pending_locked(out2));
}

fn assert_confirmed(state: &KylverState) {
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locked);
    assert!(state.session_lock.has_confirmed_lock());
    assert!(!state.session_lock.has_pending_locked_outputs());
}

pub(super) fn both_outputs(
    server: &mut Server,
    l1: &mut Peer,
    out1: OutputId,
    out2: OutputId,
) -> Peer {
    // 1. Two active outputs: locked() MUST stay deferred until BOTH output 1 and output 2
    //    present a locked frame. Competing second locker while pending gets finished().
    server.state.needs_redraw = false;
    let l1_lock = l1.request_lock(server);

    assert_eq!(
        l1.events.locked_events, 0,
        "locked() must NOT be sent before active outputs present"
    );
    assert_eq!(l1.events.finished_events, 0);
    assert!(
        server.state.needs_redraw,
        "lock() must mark outputs for redraw"
    );
    assert_waiting(&server.state, out1, out2);
    let mut l2 = server.locker();
    let _l2_lock = l2.request_lock(server);
    assert_eq!(
        l2.events.finished_events, 1,
        "competing locker while first lock is pending presentation must get finished()"
    );
    assert_eq!(l2.events.locked_events, 0);

    // Present on output 1 only -> STILL must NOT send locked()!
    assert!(!server.state.mark_output_locked_frame_presented(out1));
    l1.pump(server);
    assert_eq!(
        l1.events.locked_events, 0,
        "presenting output 1 alone must NOT send locked() while output 2 is pending"
    );
    assert!(!server.state.session_lock.is_output_pending_locked(out1));
    assert!(server.state.session_lock.is_output_pending_locked(out2));
    check_repeat_present(server, l1, out1);
    // Present on output 2 -> NOW locked() fires exactly ONCE!
    assert!(server.state.mark_output_locked_frame_presented(out2));
    l1.pump(server);
    assert_eq!(
        l1.events.locked_events, 1,
        "presenting output 2 must send locked() once both outputs presented"
    );
    assert_confirmed(&server.state);
    // Subsequent frame presents MUST NOT emit a duplicate locked() event.
    assert!(!server.state.mark_output_locked_frame_presented(out1));
    assert!(!server.state.mark_output_locked_frame_presented(out2));
    l1.pump(server);
    assert_eq!(l1.events.locked_events, 1);

    unlock_and_check(server, l1, &l1_lock);
    l2
}

fn check_repeat_present(server: &mut Server, l1: &mut Peer, out1: OutputId) {
    // Presenting output 1 a second time is a no-op while output 2 is still pending.
    assert!(!server.state.mark_output_locked_frame_presented(out1));
    l1.pump(server);
    assert_eq!(l1.events.locked_events, 0);
}

pub(super) fn power_cycle(server: &mut Server, l1: &mut Peer, out1: OutputId, out2: OutputId) {
    // 2. Powering off (DPMS-off) a pending output unblocks locked().
    let l1_lock2 = l1.request_lock(server);
    assert_eq!(l1.events.locked_events, 1);
    assert!(!server.state.mark_output_locked_frame_presented(out1));
    assert!(server.state.set_output_powered_for_lock(out2, false));
    l1.pump(server);
    assert_eq!(
        l1.events.locked_events, 2,
        "powering off remaining pending output must unblock locked()"
    );
    unlock_and_check(server, l1, &l1_lock2);

    // Restore out2 powered on for next check.
    assert!(!server.state.set_output_powered_for_lock(out2, true));
}

pub(super) fn reenable_output(server: &mut Server, l1: &mut Peer, out1: OutputId, out2: OutputId) {
    // 3b. Regression: DPMS-off -> disable (`reconfigure_output(enabled = false)`) ->
    //     re-enable (`reconfigure_output(enabled = true)`) must clear stale
    //     `powered_off_outputs` so the re-enabled output is awaited before `locked()`.
    assert!(!server.state.set_output_powered_for_lock(out2, false));
    assert!(server.state.session_lock.is_output_powered_off(out2));
    let mut out2_disabled = server.state.outputs.get(out2).expect("out2").info.clone();
    out2_disabled.enabled = false;
    server
        .state
        .reconfigure_output(out2, out2_disabled)
        .expect("disable out2");
    assert!(
        !server.state.session_lock.is_output_powered_off(out2),
        "disabling a DPMS-off output must clear stale powered_off_outputs entry"
    );
    let mut out2_reenabled = server.state.outputs.get(out2).expect("out2").info.clone();
    out2_reenabled.enabled = true;
    server
        .state
        .reconfigure_output(out2, out2_reenabled)
        .expect("re-enable out2");

    let l1_lock_reenable = l1.request_lock(server);
    assert_eq!(l1.events.locked_events, 2);
    assert!(server.state.session_lock.is_output_pending_locked(out1));
    assert!(
        server.state.session_lock.is_output_pending_locked(out2),
        "re-enabled output must be awaited before emitting locked()"
    );
    assert!(!server.state.mark_output_locked_frame_presented(out1));
    l1.pump(server);
    assert_eq!(
        l1.events.locked_events, 2,
        "presenting out1 alone must not emit locked() while re-enabled out2 is pending"
    );
    assert!(server.state.mark_output_locked_frame_presented(out2));
    l1.pump(server);
    assert_eq!(l1.events.locked_events, 3);
    unlock_and_check(server, l1, &l1_lock_reenable);
}

pub(super) fn remove_output(server: &mut Server, l1: &mut Peer, out1: OutputId, out2: OutputId) {
    // 3c. Removing a pending output unblocks locked().
    let l1_lock3 = l1.request_lock(server);
    assert_eq!(l1.events.locked_events, 3);
    assert!(!server.state.mark_output_locked_frame_presented(out1));
    assert!(server.state.remove_output(out2).is_some());
    l1.pump(server);
    assert_eq!(
        l1.events.locked_events, 4,
        "removing remaining pending output must unblock locked()"
    );
    unlock_and_check(server, l1, &l1_lock3);
}

pub(super) fn inactive(server: &mut Server, l1: &mut Peer, out1: OutputId) {
    // 4. Zero active outputs (all outputs DPMS-off OR 0 outputs OR VT paused) sends
    //    locked() immediately without hanging.
    assert!(!server.state.set_output_powered_for_lock(out1, false));
    let l1_lock4 = l1.request_lock(server);
    assert_eq!(
        l1.events.locked_events, 5,
        "lock() when all outputs are DPMS-off must send locked() immediately"
    );
    l1_lock4.unlock_and_destroy();
    l1.pump(server);
    assert!(!server.state.set_output_powered_for_lock(out1, true));

    // VT paused (inactive session): sends locked() immediately.
    assert!(!server.state.set_session_lock_presentation_paused(true));
    let l1_lock5 = l1.request_lock(server);
    assert_eq!(
        l1.events.locked_events, 6,
        "lock() while VT presentation is paused must send locked() immediately"
    );
    l1_lock5.unlock_and_destroy();
    l1.pump(server);
    assert!(!server.state.set_session_lock_presentation_paused(false));
}

pub(super) fn early_destroy(server: &mut Server, l1: &mut Peer, out1: OutputId) {
    // 5. Client calling `destroy()` before `locked()` was sent is protocol-valid (no
    //    InvalidDestroy), transitions safely to `LockedCrashed`, and subsequent frame
    //    presentation does not panic or emit `locked()`.
    let l1_lock6 = l1.request_lock(server);
    assert_eq!(l1.events.locked_events, 6);
    l1_lock6.destroy();
    l1.pump(server);
    assert!(
        l1.conn.protocol_error().is_none(),
        "destroy() before locked() must NOT post InvalidDestroy"
    );
    assert_eq!(
        server.state.core.session_lock_phase(),
        SessionLockPhase::LockedCrashed
    );
    assert!(!server.state.mark_output_locked_frame_presented(out1));
    l1.pump(server);
    assert_eq!(l1.events.locked_events, 6);
}

pub(super) fn no_outputs(server: &mut Server, l1: &mut Peer, out1: OutputId) {
    // 7. Zero outputs registered at all -> locked() fires immediately.
    assert!(server.state.remove_output(out1).is_some());
    assert_eq!(server.state.outputs.len(), 0);
    let l1_lock7 = l1.request_lock(server);
    assert_eq!(
        l1.events.locked_events, 7,
        "lock() with zero outputs must send locked() immediately"
    );
    assert_eq!(
        server.state.core.session_lock_phase(),
        SessionLockPhase::Locked
    );
    unlock_and_check(server, l1, &l1_lock7);
}

pub(super) fn early_unlock(server: &mut Server, out1: OutputId) -> Peer {
    // 6. Client calling `unlock_and_destroy()` before `locked()` was sent posts
    //    `Error::InvalidUnlock` and keeps session locked (`LockedCrashed`).
    let mut l3 = server.locker();
    let l3_lock = l3.lock();
    l3_lock.unlock_and_destroy();
    l3.pump(server);
    assert!(
        l3.conn.protocol_error().is_some(),
        "unlock_and_destroy() before locked() must post InvalidUnlock protocol error"
    );
    assert_eq!(
        server.state.core.session_lock_phase(),
        SessionLockPhase::LockedCrashed,
        "invalid early unlock_and_destroy must never unlock the session"
    );
    assert!(!server.state.mark_output_locked_frame_presented(out1));
    l3
}

fn unlock_and_check(server: &mut Server, l1: &mut Peer, lock: &ExtSessionLockV1) {
    l1.unlock(server, lock);
    assert_eq!(
        server.state.core.session_lock_phase(),
        SessionLockPhase::Unlocked
    );
}
