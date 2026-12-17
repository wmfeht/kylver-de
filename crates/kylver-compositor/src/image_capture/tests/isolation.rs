// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn check_unprivileged_globals(
    (display, state): TestServer<'_>,
    priv_client: &ConnectedTestClient,
) -> (ConnectedTestClient, ConnectedTestClient) {
    // 1. Sandboxed client (wp_security_context_v1) MUST see ZERO of the 3 capture globals.
    let sandboxed = ConnectedTestClient::connect(
        display,
        state,
        Arc::new(ClientState::sandboxed(SecurityContext {
            sandbox_engine: Some("flatpak".to_owned()),
            app_id: Some("org.example.Untrusted".to_owned()),
            instance_id: Some("inst-1".to_owned()),
            creator_client_id: priv_client.server_client_id.clone(),
        })),
    );
    for forbidden in [
        "ext_output_image_capture_source_manager_v1",
        "ext_foreign_toplevel_image_capture_source_manager_v1",
        "ext_image_copy_capture_manager_v1",
    ] {
        assert!(
            !sandboxed.state.globals.iter().any(|g| g == forbidden),
            "sandboxed client must NOT see {forbidden}"
        );
    }

    // 2. Client lacking `ClientState` (fail-closed) MUST also see ZERO of the 3 capture globals.
    let raw_client =
        ConnectedTestClient::connect_registry_only(display, state, Arc::new(RawClientData));
    assert!(
        raw_client
            .state
            .globals
            .iter()
            .any(|g| g == "wl_compositor"),
        "raw client should still enumerate standard Wayland globals"
    );
    for forbidden in [
        "ext_output_image_capture_source_manager_v1",
        "ext_foreign_toplevel_image_capture_source_manager_v1",
        "ext_image_copy_capture_manager_v1",
    ] {
        assert!(
            !raw_client.state.globals.iter().any(|g| g == forbidden),
            "client without ClientState must NOT see {forbidden}"
        );
    }

    (sandboxed, raw_client)
}

pub(super) fn assert_prelock_failure(
    priv_client: &ConnectedTestClient,
    prelock_slot: usize,
    prelock_file: &mut File,
) {
    assert_eq!(
        priv_client.state.frames[prelock_slot].failed,
        Some(ext_image_copy_capture_frame_v1::FailureReason::Unknown),
        "pending frame must fail cleanly when session locks"
    );
    assert!(!priv_client.state.frames[prelock_slot].ready);
    assert_eq!(read_shm_pixel(prelock_file, 128, 10, 10), [0, 0, 0, 0]);
}

pub(super) fn capture_cursor_frame(
    (display, state): TestServer<'_>,
    cap: &mut ConnectedTestClient,
    inner_sess: &Session,
    shm: &wl_shm::WlShm,
) {
    let cap_qh = cap.queue.handle();
    let default_spr = fallback_cursor_sprite(CursorIcon::Default);
    // Capture a cursor RGBA frame via the inner capture session!
    let (mut cur_file, _cur_pool, cur_buf) = create_shm_buffer(
        shm,
        &cap_qh,
        (default_spr.width, default_spr.height),
        (wl_shm::Format::Argb8888, [0; 4]),
    );
    let frame_slot = cap.state.alloc_frame_slot();
    let cur_frame = inner_sess.create_frame(&cap_qh, frame_slot);
    cur_frame.attach_buffer(&cur_buf);
    cur_frame.capture();
    cap.pump(display, state);
    state.process_headless_captures();
    cap.pump(display, state);

    assert!(cap.state.frames[frame_slot].ready);
    // Default cursor hotspot (0, 0) has opaque dark outline pixel [B=20, G=14, R=11, A=255].
    let px0 = read_shm_pixel(&mut cur_file, default_spr.width, 0, 0);
    assert_eq!(
        px0[3], 255,
        "cursor frame pixel (0,0) must be opaque outline"
    );
    cur_frame.destroy();
}

pub(super) fn assert_waiting_for_damage(state: &KylverState) {
    assert!(state.image_capture.has_damage_tracking_sessions());
    assert!(!state.has_due_image_copy_captures());
}
