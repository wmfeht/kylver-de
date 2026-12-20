// SPDX-License-Identifier: MIT

use super::*;

fn assert_desktop(state: &KylverState) {
    assert!(state.needs_redraw);
    assert!(matches!(
        state.keyboard.current_focus(),
        Some(FocusTarget::Wayland(_))
    ));
}

pub(super) fn unlock_confirmed(server: &mut Server, l1: &mut Peer) {
    // Trusted logind admin unlock: sends `finished()` to locker, clears ActiveLockSession,
    // transitions to Unlocked, restores focus to desktop window, and marks needs_redraw.
    server.state.needs_redraw = false;
    assert!(server.state.admin_unlock_from_logind());
    assert_cleared(&server.state);
    assert_desktop(&server.state);
    l1.pump(server);
    assert_eq!(
        l1.events.finished_events, 1,
        "active ExtSessionLockV1 must receive finished() on admin logind unlock"
    );
}

fn assert_cleared(state: &KylverState) {
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);
    assert!(state.session_lock.active.is_none());
    assert!(!state.is_session_lock_secure());
}

pub(super) fn unlock_pending(state: &mut KylverState) {
    // Recovery from `SessionLockPhase::Locking` (before any locker acquires the lock):
    state.dispatch(Action::LockSession);
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locking);
    assert_eq!(state.keyboard.current_focus(), None);
    state.needs_redraw = false;
    assert!(state.admin_unlock_from_logind());
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);
    assert_desktop(state);
}

pub(super) fn unlock_crashed(server: &mut Server) {
    // Recovery from `SessionLockPhase::LockedCrashed` (after an active locker dies
    // without issuing `unlock_and_destroy`):
    let mut l2 = server.locker();
    let l2_mgr = l2
        .events
        .lock_manager
        .clone()
        .expect("locker 2 lock manager");
    let _l2_lock = l2_mgr.lock(&l2.qh, ());
    l2.pump(server);
    assert_eq!(l2.events.locked_events, 0);
    assert!(server.state.mark_all_outputs_locked_frame_presented());
    l2.pump(server);
    assert_eq!(
        server.state.core.session_lock_phase(),
        SessionLockPhase::Locked
    );

    // Drop locker 2 without `unlock_and_destroy` -> transitions to LockedCrashed.
    drop(_l2_lock);
    drop(l2_mgr);
    drop(l2.registry);
    drop(l2.queue);
    drop(l2.conn);
    let _ = server.display.dispatch_clients(&mut server.state);
    let _ = server.state.poll_session_lock();
    assert_eq!(
        server.state.core.session_lock_phase(),
        SessionLockPhase::LockedCrashed
    );
    assert_eq!(server.state.keyboard.current_focus(), None);

    server.state.needs_redraw = false;
    assert!(server.state.admin_unlock_from_logind());
    assert_eq!(
        server.state.core.session_lock_phase(),
        SessionLockPhase::Unlocked
    );
    assert!(server.state.session_lock.active.is_none());
    assert_desktop(&server.state);
}
