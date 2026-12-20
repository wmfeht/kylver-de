// SPDX-License-Identifier: MIT

use super::*;
use smithay::input::SeatHandler;

pub(super) fn lock_with_custom_cursor(server: &mut Server) -> (Peer, ExtSessionLockV1, ClientId) {
    // Set custom surface cursor from background app before lock.
    let app_server_surf = match server.state.keyboard.current_focus() {
        Some(FocusTarget::Wayland(surf)) => surf,
        other => panic!("expected Wayland app focus, got {other:?}"),
    };
    let seat = server.state.seat.clone();
    server
        .state
        .cursor_image(&seat, CursorImageStatus::Surface(app_server_surf.clone()));
    assert!(matches!(
        server.state.cursor_status,
        CursorImageStatus::Surface(_)
    ));

    // 1. Connect Locker 1, acquire session lock, and commit a valid lock surface.
    let mut l1 = server.locker();
    let l1_lock = l1.request_lock(server);
    assert_eq!(l1.events.locked_events, 0);
    assert!(server.state.mark_all_outputs_locked_frame_presented());
    l1.pump(server);
    assert_eq!(l1.events.locked_events, 1);
    assert_eq!(
        server.state.core.session_lock_phase(),
        SessionLockPhase::Locked
    );
    check_cursor(&mut server.state, &seat, app_server_surf);
    let l1_client_id = server
        .state
        .session_lock
        .active_client_id()
        .expect("locker 1 must be active_client_id");
    (l1, l1_lock, l1_client_id)
}

fn check_cursor(
    state: &mut KylverState,
    seat: &smithay::input::Seat<KylverState>,
    app_server_surf: WlSurface,
) {
    // Pre-lock app cursor MUST have been cleared back to default named cursor!
    assert_eq!(state.cursor_status, CursorImageStatus::default_named());
    // Background app attempting to set a custom cursor surface while locked MUST be ignored!
    state.cursor_image(seat, CursorImageStatus::Surface(app_server_surf));
    assert_eq!(
        state.cursor_status,
        CursorImageStatus::default_named(),
        "non-locker client cursor surface must be rejected while locked"
    );
}

pub(super) fn competing_unlock(server: &mut Server, l1_client_id: &ClientId) -> Peer {
    // 2. Adversarial Client 2: pipelines `mgr.lock()` + `unlock_and_destroy()` in the
    //    same flush (the exact Smithay 0.7.0 missing-return 0-day exploit!).
    let c2 = server.locker();
    let rogue_lock = c2.lock();
    rogue_lock.unlock_and_destroy();
    let _ = c2.conn.flush();
    server
        .display
        .dispatch_clients(&mut server.state)
        .expect("dispatch rogue unlock_and_destroy");
    server
        .display
        .flush_clients()
        .expect("flush rogue unlock_and_destroy");

    // Session MUST remain strictly Locked, secure, and owned exclusively by Locker 1!
    assert_eq!(
        server.state.core.session_lock_phase(),
        SessionLockPhase::Locked,
        "competing client pipelined lock()+unlock_and_destroy() must NEVER unlock session"
    );
    assert!(
        server.state.is_session_lock_secure(),
        "is_session_lock_secure() must remain true after competing InvalidUnlock attack"
    );
    assert_eq!(
        server.state.session_lock.active_client_id(),
        Some(l1_client_id.clone()),
        "Locker 1 must retain exclusive lock ownership"
    );
    c2
}

pub(super) fn competing_surface(server: &mut Server, l1_client_id: ClientId) -> Peer {
    // 3. Adversarial Client 3: pipelines `mgr.lock()` + `get_lock_surface()` in the same
    //    flush to try to hijack Locker 1's output or poison duplicate-output tracking.
    let mut c3 = server.locker();
    let c3_mgr = c3.events.lock_manager.clone().expect("c3 lock manager");
    let c3_comp = c3.events.compositor.clone().expect("c3 comp");
    let c3_out = c3.events.output.clone().expect("c3 out");
    let rogue_lock2 = c3_mgr.lock(&c3.qh, ());
    let rogue_wl_surf = c3_comp.create_surface(&c3.qh, ());
    let _rogue_role = rogue_lock2.get_lock_surface(&rogue_wl_surf, &c3_out, &c3.qh, ());
    c3.pump(server);

    assert_eq!(
        c3.events.finished_events, 1,
        "competing client 3 must receive Finished"
    );
    assert_eq!(c3.events.locked_events, 0);
    assert!(
        c3.events.configures.is_empty(),
        "competing client 3 inert lock surface must never receive configure"
    );
    assert_owner(&server.state, l1_client_id);
    c3
}

fn assert_owner(state: &KylverState, l1_client_id: ClientId) {
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locked);
    assert!(state.is_session_lock_secure());
    assert_eq!(state.session_lock.active_client_id(), Some(l1_client_id));
}
