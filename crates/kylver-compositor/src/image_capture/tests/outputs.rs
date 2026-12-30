// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn capture_first_argb(
    (display, state): TestServer<'_>,
    client: &mut ConnectedTestClient,
    session: &Session,
    shm: &wl_shm::WlShm,
) {
    let qh = client.queue.handle();
    // Capture frame 1 into an Argb8888 wl_shm buffer.
    let (mut shm_file1, _pool1, buf1) = create_shm_buffer(
        shm,
        &qh,
        (128, 96),
        (wl_shm::Format::Argb8888, [0, 0, 0, 0]),
    );
    let frame1_slot = client.state.alloc_frame_slot();
    let frame1 = session.create_frame(&qh, frame1_slot);
    frame1.attach_buffer(&buf1);
    frame1.damage_buffer(0, 0, 128, 96);
    frame1.capture();
    client.pump(display, state);

    assert!(state.has_due_image_copy_captures());
    state.process_headless_captures();
    client.pump(display, state);

    let f1 = &client.state.frames[frame1_slot];
    assert!(f1.ready, "first output capture frame must become ready");
    assert!(f1.failed.is_none());
    assert_first_metadata(f1);
    let px = read_shm_pixel(&mut shm_file1, 128, 10, 10);
    // Synthetic headless background RGB = [15, 18, 26, 255] -> LE ARGB8888 [26, 18, 15, 255].
    assert_eq!(px, [26, 18, 15, 255]);
    frame1.destroy();
    client.pump(display, state);
}

pub(super) fn capture_parked_abgr(
    (display, state): TestServer<'_>,
    client: &mut ConnectedTestClient,
    session: &Session,
    shm: &wl_shm::WlShm,
) {
    let qh = client.queue.handle();
    // Capture frame 2 into an Abgr8888 buffer: must remain parked (damage-paced) until dirty!
    let (mut shm_file2, _pool2, buf2) = create_shm_buffer(
        shm,
        &qh,
        (128, 96),
        (wl_shm::Format::Abgr8888, [0, 0, 0, 0]),
    );
    let frame2_slot = client.state.alloc_frame_slot();
    let frame2 = session.create_frame(&qh, frame2_slot);
    frame2.attach_buffer(&buf2);
    frame2.capture();
    client.pump(display, state);

    assert!(
        !state.has_due_image_copy_captures(),
        "second frame must stay parked without busy-looping when source has no new damage"
    );
    state.process_headless_captures();
    client.pump(display, state);
    assert!(
        !client.state.frames[frame2_slot].ready,
        "parked frame must not complete before target damage arrives"
    );

    // Mark output dirty -> frame 2 must now fulfill into Abgr8888 ([R, G, B, A] = [15, 18, 26, 255]).
    state.image_capture.mark_output_dirty("kylver-0");
    assert!(state.has_due_image_copy_captures());
    state.process_headless_captures();
    client.pump(display, state);
    assert!(client.state.frames[frame2_slot].ready);
    let px_abgr = read_shm_pixel(&mut shm_file2, 128, 10, 10);
    assert_eq!(px_abgr, [15, 18, 26, 255]);

    frame2.destroy();
}

fn assert_first_metadata(f1: &FrameEvents) {
    assert_eq!(f1.transforms, vec![wl_output::Transform::Normal]);
    assert_eq!(f1.damages, vec![(0, 0, 128, 96)]);
    assert_eq!(f1.presentation_times, vec![(0, 42, 123_456_789)]);
}

pub(super) fn assert_formats(ev: &SessionEvents) {
    assert!(ev.shm_formats.contains(&wl_shm::Format::Argb8888));
    assert!(ev.shm_formats.contains(&wl_shm::Format::Xrgb8888));
    assert!(ev.shm_formats.contains(&wl_shm::Format::Abgr8888));
}

pub(super) fn assert_dmabuf(ev: &SessionEvents, fake_dev_t: u64) {
    assert_eq!(ev.dmabuf_devices, vec![fake_dev_t.to_ne_bytes().to_vec()]);
    assert_eq!(
        ev.dmabuf_formats,
        vec![(DRM_FORMAT_ARGB8888, vec![DRM_FORMAT_MOD_LINEAR])]
    );
}

pub(super) fn assert_scanout_blocked(state: &KylverState) {
    // Verify portal contract helpers and Direct Scanout CaptureInProgress blocker.
    assert!(state.has_active_image_copy_captures());
    assert_eq!(state.image_copy_session_count(), 1);

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut scene_host = StageBSceneHost::new(&ctx).expect("init StageBSceneHost");
    let scanout_caps = OutputScanoutCaps {
        output_size: Size::new(128, 96),
        scale: 1.0,
        transform: OutputTransform::Normal,
        primary_plane_formats: Vec::new(),
        supports_explicit_sync: false,
        has_hardware_cursor: true,
        has_ctm_color_override: false,
        supports_async_flip: false,
        tearing_policy: kylver_gpu::TearingPolicy::Off,
        hdr_enabled: false,
        output_transfer: kylver_gpu::ScanoutTransfer::Sdr,
        output_primaries: kylver_gpu::ScanoutPrimaries::Rec709,
        has_output_hdr_shader_override: false,
        disallow_overlays_for_capture_tap: false,
    };
    assert_eq!(
        scene_host.evaluate_output_scanout(state, &scanout_caps),
        DirectScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::CaptureInProgress
        },
        "active ext-image-copy-capture session must engage CaptureInProgress Direct Scanout blocker"
    );
}

pub(super) fn resize_and_check_constraints(
    (display, state): TestServer<'_>,
    client: &mut ConnectedTestClient,
    sess_slot: usize,
) {
    // Resize output from 160x120 -> 200x150.
    state.resize_output(Size::new(200, 150));
    client.pump(display, state);

    assert_eq!(
        client.state.sessions[sess_slot].sizes,
        vec![(160, 120), (200, 150)],
        "resize must emit updated buffer_size"
    );
    assert_eq!(
        client.state.sessions[sess_slot].done_count, 2,
        "resize must emit done() after updated constraints"
    );
}

pub(super) fn reject_old_buffer(
    (display, state): TestServer<'_>,
    client: &mut ConnectedTestClient,
    session: &Session,
    shm: &wl_shm::WlShm,
) {
    let qh = client.queue.handle();
    // Submitting an old 160x120 buffer must fail with FailureReason::BufferConstraints.
    let (_f_old, _p_old, old_buf) =
        create_shm_buffer(shm, &qh, (160, 120), (wl_shm::Format::Argb8888, [0; 4]));
    let bad_slot = client.state.alloc_frame_slot();
    let bad_frame = session.create_frame(&qh, bad_slot);
    bad_frame.attach_buffer(&old_buf);
    bad_frame.capture();
    client.pump(display, state);
    assert_eq!(
        client.state.frames[bad_slot].failed,
        Some(ext_image_copy_capture_frame_v1::FailureReason::BufferConstraints)
    );
    bad_frame.destroy();
    client.pump(display, state);
}

pub(super) fn check_rotated_cursor(
    (display, state): TestServer<'_>,
    client: &mut ConnectedTestClient,
    cur_slot: usize,
) {
    // Move pointer to logical (20, 30) on 120x160 logical -> physical Rotate90:
    //   px = (30 / 160) * 160 = 30
    //   py = (1 - 20 / 120) * 120 = 100
    state.apply_pointer_motion((20.0, 30.0).into(), 10);
    client.pump(display, state);
    assert_eq!(
        client.state.cursors[cur_slot].positions.last().copied(),
        Some((30, 100)),
        "Rotate90 cursor position must match transformed physical framebuffer space"
    );
}

pub(super) fn rotate_to_180(
    (display, state): TestServer<'_>,
    client: &mut ConnectedTestClient,
    cur_slot: usize,
    output_id: OutputId,
) {
    // Switch to Rotate180: physical 160x120 -> logical 160x120.
    // Logical (20, 30) -> physical ((1 - 20/160)*160, (1 - 30/120)*120) = (140, 90).
    let mut rot180 = state.primary_output().expect("primary").info.clone();
    rot180.transform = 2; // OutputTransform::Rotate180
    state
        .reconfigure_output(output_id, rot180)
        .expect("reconfigure output to Rotate180");
    state.apply_pointer_motion((20.0, 30.0).into(), 20);
    client.pump(display, state);
    assert_eq!(
        client.state.cursors[cur_slot].positions.last().copied(),
        Some((140, 90)),
        "Rotate180 cursor position must match transformed physical framebuffer space"
    );
}

pub(super) fn add_mirror_candidate(state: &mut KylverState) -> (String, OutputId) {
    let primary_name = state
        .primary_output()
        .expect("primary output")
        .info
        .name
        .clone();
    let second_id = state.add_output(kylver_protocol::ipc::OutputSummary {
        name: "DP-2".to_owned(),
        width: 128,
        height: 96,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 160,
        y: 0,
        enabled: true,
        ..kylver_protocol::ipc::OutputSummary::default()
    });

    (primary_name, second_id)
}

pub(super) fn mirror_and_check_stopped(
    (display, state): TestServer<'_>,
    cap: &mut ConnectedTestClient,
    active_slot: usize,
    (primary_name, second_id): (String, OutputId),
) {
    // Transition DP-2 into mirror mode targeting the primary output.
    let mut mirrored_dp2 = state.outputs.get(second_id).expect("DP-2").info.clone();
    mirrored_dp2.mirror_of = Some(primary_name);
    state
        .reconfigure_output(second_id, mirrored_dp2)
        .expect("mirror DP-2 onto primary");
    cap.pump(display, state);

    assert!(
        cap.state.sessions[active_slot].stopped,
        "active capture session on DP-2 must receive stopped() when DP-2 enters mirror mode"
    );
    assert!(
        !state.has_due_image_copy_captures_for_output(second_id),
        "mirrored output must never report due image-copy captures"
    );
}

pub(super) fn add_removable_output(state: &mut KylverState) -> OutputId {
    // Add a second output so we can remove it cleanly (cannot remove last active monitor).
    state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 160,
        height: 100,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 320,
        y: 0,
        enabled: true,
        ..OutputSummary::default()
    })
}
