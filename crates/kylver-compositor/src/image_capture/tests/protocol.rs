// SPDX-License-Identifier: MIT

use super::*;

fn output_session(
    c: &mut ConnectedTestClient,
    qh: &QueueHandle<CaptureTestClient>,
    source_label: &str,
    manager_label: &str,
) -> Session {
    let src = c
        .state
        .output_source_mgr
        .clone()
        .expect(source_label)
        .create_source(&c.state.outputs[0], qh, ());
    let s_slot = c.state.alloc_session_slot();
    c.state
        .copy_mgr
        .clone()
        .expect(manager_label)
        .create_session(
            &src,
            ext_image_copy_capture_manager_v1::Options::empty(),
            qh,
            s_slot,
        )
}

fn check_frame_error(
    (display, state): TestServer<'_>,
    labels: (&str, &str),
    send: impl FnOnce(&ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1),
    error: ext_image_copy_capture_frame_v1::Error,
) {
    let mut c = connect(display, state);
    let qh = c.queue.handle();
    let sess = output_session(&mut c, &qh, labels.0, labels.1);
    let f_slot = c.state.alloc_frame_slot();
    let frame = sess.create_frame(&qh, f_slot);
    send(&frame);
    c.pump_expect_protocol_error(
        display,
        state,
        ("ext_image_copy_capture_frame_v1", error as u32),
    );
}

pub(super) fn check_no_buffer(server: TestServer<'_>) {
    check_frame_error(
        server,
        ("mgr", "mgr"),
        |frame| frame.capture(),
        ext_image_copy_capture_frame_v1::Error::NoBuffer,
    );
}

pub(super) fn check_negative_damage(server: TestServer<'_>) {
    check_frame_error(
        server,
        ("mgr", "mgr"),
        |frame| frame.damage_buffer(-1, 0, 10, 10),
        ext_image_copy_capture_frame_v1::Error::InvalidBufferDamage,
    );
}

pub(super) fn check_damage_overflow(server: TestServer<'_>) {
    check_frame_error(
        server,
        ("out_src_mgr", "copy_mgr"),
        |frame| frame.damage_buffer(i32::MAX, 0, 1, 1),
        ext_image_copy_capture_frame_v1::Error::InvalidBufferDamage,
    );
}

pub(super) fn check_already_captured((display, state): TestServer<'_>) {
    // 3. Error::AlreadyCaptured (code 3 on ext_image_copy_capture_frame_v1).
    let mut c = connect(display, state);
    let qh = c.queue.handle();
    let shm = c.state.shm.clone().expect("shm");
    let (_f, _p, buf) = create_shm_buffer(&shm, &qh, (128, 96), (wl_shm::Format::Argb8888, [0; 4]));
    let sess = output_session(&mut c, &qh, "mgr", "mgr");
    let f_slot = c.state.alloc_frame_slot();
    let frame = sess.create_frame(&qh, f_slot);
    frame.attach_buffer(&buf);
    frame.capture();
    frame.capture();
    c.pump_expect_protocol_error(
        display,
        state,
        (
            "ext_image_copy_capture_frame_v1",
            ext_image_copy_capture_frame_v1::Error::AlreadyCaptured as u32,
        ),
    );
}

pub(super) fn check_duplicate_frame((display, state): TestServer<'_>) {
    // 4. Error::DuplicateFrame (code 1 on ext_image_copy_capture_session_v1).
    let mut c = connect(display, state);
    let qh = c.queue.handle();
    let sess = output_session(&mut c, &qh, "mgr", "mgr");
    let f1 = c.state.alloc_frame_slot();
    let _frame1 = sess.create_frame(&qh, f1);
    let f2 = c.state.alloc_frame_slot();
    let _frame2 = sess.create_frame(&qh, f2);
    c.pump_expect_protocol_error(
        display,
        state,
        (
            "ext_image_copy_capture_session_v1",
            ext_image_copy_capture_session_v1::Error::DuplicateFrame as u32,
        ),
    );
}

pub(super) fn check_duplicate_session(
    (display, state): TestServer<'_>,
    source_label: &str,
    manager_label: &str,
) {
    // 5. Error::DuplicateSession (code 1 on ext_image_copy_capture_cursor_session_v1).
    let mut c = connect(display, state);
    let qh = c.queue.handle();
    let src = c
        .state
        .output_source_mgr
        .clone()
        .expect(source_label)
        .create_source(&c.state.outputs[0], &qh, ());
    let ptr = c.state.pointer.clone().expect("wl_pointer");
    let cur_slot = c.state.alloc_cursor_slot();
    let cur_sess = c
        .state
        .copy_mgr
        .clone()
        .expect(manager_label)
        .create_pointer_cursor_session(&src, &ptr, &qh, cur_slot);
    let s1 = c.state.alloc_session_slot();
    let _inner1 = cur_sess.get_capture_session(&qh, s1);
    let s2 = c.state.alloc_session_slot();
    let _inner2 = cur_sess.get_capture_session(&qh, s2);
    c.pump_expect_protocol_error(
        display,
        state,
        (
            "ext_image_copy_capture_cursor_session_v1",
            ext_image_copy_capture_cursor_session_v1::Error::DuplicateSession as u32,
        ),
    );
}

pub(super) fn check_rejected_frames((display, state): TestServer<'_>) {
    // Cap-rejected session: capture fails with Stopped with 0 entries in `self.frames`, and
    // creating two frames before destroying the first triggers `DuplicateFrame`.
    let mut cap_client = connect(display, state);
    let c_qh = cap_client.queue.handle();
    let c_src = cap_client
        .state
        .output_source_mgr
        .clone()
        .expect("out_src_mgr")
        .create_source(&cap_client.state.outputs[0], &c_qh, ());
    let c_mgr = cap_client.state.copy_mgr.clone().expect("copy_mgr");
    let c_shm = cap_client.state.shm.clone().expect("wl_shm");
    let (_f, _p, buf) =
        create_shm_buffer(&c_shm, &c_qh, (128, 96), (wl_shm::Format::Argb8888, [0; 4]));

    let rej_slot = cap_client.state.alloc_session_slot();
    let rej_sess = c_mgr.create_session(
        &c_src,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &c_qh,
        rej_slot,
    );
    cap_client.pump(display, state);
    assert!(cap_client.state.sessions[rej_slot].stopped);
    assert_eq!(state.image_capture.sessions.len(), MAX_IMAGE_COPY_SESSIONS);

    let f1_slot = cap_client.state.alloc_frame_slot();
    let f1 = rej_sess.create_frame(&c_qh, f1_slot);
    f1.attach_buffer(&buf);
    f1.capture();
    cap_client.pump(display, state);
    assert_eq!(
        cap_client.state.frames[f1_slot].failed,
        Some(ext_image_copy_capture_frame_v1::FailureReason::Stopped)
    );
    assert_eq!(
        state.image_capture.frames.len(),
        0,
        "stopped session frames must not allocate entries in manager.frames"
    );

    // Destroy f1, then create f2 + f3 without destroying f2 -> MUST post DuplicateFrame!
    f1.destroy();
    cap_client.pump(display, state);
    let f2_slot = cap_client.state.alloc_frame_slot();
    let _f2 = rej_sess.create_frame(&c_qh, f2_slot);
    let f3_slot = cap_client.state.alloc_frame_slot();
    let _f3 = rej_sess.create_frame(&c_qh, f3_slot);
    cap_client.pump_expect_protocol_error(
        display,
        state,
        (
            "ext_image_copy_capture_session_v1",
            ext_image_copy_capture_session_v1::Error::DuplicateFrame as u32,
        ),
    );
}

#[test]
fn protected_panel_aborts_parked_frames_and_blocks_copies_until_safe_commit() {
    let (mut display, mut state) = init_test_compositor(128, 96);
    state.track_renderer_buffers = false;
    let mut shell = ConnectedTestClient::connect(
        &mut display,
        &mut state,
        Arc::new(ClientState::trusted_shell()),
    );
    let qh = shell.queue.handle();
    let surface = shell
        .state
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&qh, ());
    let panel = shell
        .state
        .shell_mgr
        .as_ref()
        .expect("manager")
        .create_panel(
            &surface,
            None,
            PanelRole::Modal,
            PanelLayer::Overlay,
            "luau-modal".to_owned(),
            &qh,
            (),
        );
    let layout = RingLayout::new(64, 2048, 128).expect("layout");
    let writer = ShmRingWriter::create("protected-panel", layout).expect("writer");
    panel.attach_ring(writer.as_fd(), writer.byte_size_u32());
    panel.set_visible(1);
    shell.pump(&mut display, &mut state);
    assert!(!state.capture_blocked());
    assert_eq!(state.public_compositor_snapshot().panels.len(), 1);

    let mut cap = connect(&mut display, &mut state);
    let qh = cap.queue.handle();
    let session = output_session(&mut cap, &qh, "output", "copy manager");
    let shm = cap.state.shm.clone().expect("shm");
    cap.pump(&mut display, &mut state);
    state.capture.request_frozen_overlay();
    for parked in [true, false] {
        let (mut file, _pool, buf) =
            create_shm_buffer(&shm, &qh, (128, 96), (wl_shm::Format::Argb8888, [0; 4]));
        let slot = cap.state.alloc_frame_slot();
        let frame = session.create_frame(&qh, slot);
        frame.attach_buffer(&buf);
        frame.capture();
        cap.pump(&mut display, &mut state);
        if parked {
            assert!(cap.state.frames[slot].failed.is_none());
            panel.set_protected(1);
            panel.commit_frame(0, 1, 0, 0, 0, 2048, 128, 0, 255, 0);
            shell.pump(&mut display, &mut state);
            assert!(!state.capture.has_pending_freeze());
        }
        assert!(state.capture_blocked());
        let snapshot = state.public_compositor_snapshot();
        assert!(snapshot.panels.is_empty());
        assert_eq!(
            snapshot.blocking_modal,
            Some(kylver_protocol::ipc::SceneTarget::Protected)
        );
        assert_eq!(snapshot.keyboard_owner, None);
        assert_eq!(snapshot.pointer_target, None);
        state.process_headless_captures();
        cap.pump(&mut display, &mut state);
        assert_prelock_failure(&cap, slot, &mut file);
        frame.destroy();
        cap.pump(&mut display, &mut state);
    }

    panel.set_visible(0);
    shell.pump(&mut display, &mut state);
    assert!(!state.capture_blocked());
    panel.set_visible(1);
    panel.set_protected(0);
    panel.commit_frame(0, 2, 99, 0, 0, 2048, 128, 0, 255, 0);
    shell.pump(&mut display, &mut state);
    assert!(state.capture_blocked());
    let protected_revision = state.public_compositor_snapshot().structural_revision;
    panel.commit_frame(0, 3, 0, 0, 0, 2048, 128, 0, 255, 0);
    shell.pump(&mut display, &mut state);
    assert!(!state.capture_blocked());
    let snapshot = state.public_compositor_snapshot();
    assert!(snapshot.structural_revision > protected_revision);
    assert_eq!(snapshot.panels.len(), 1);
}
