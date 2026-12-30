// SPDX-License-Identifier: MIT

mod isolation;
mod outputs;
mod protocol;
mod windows;

use isolation::*;
use outputs::*;
use protocol::*;
use windows::*;

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    os::{fd::AsFd, unix::net::UnixStream},
    sync::Arc,
    time::Duration,
};

use super::test_client::*;
use super::*;
use crate::state::{ClientState, KylverState};
use kylver_core::{Action, Rect, Size};
use kylver_gpu::{
    CaptureDmabufFormat, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR, DirectScanoutDecision,
    DirectScanoutFallbackReason, MemfdPanelHost, OutputScanoutCaps, OutputTransform,
    VulkanHostContext,
};
use kylver_protocol::{
    ipc::OutputSummary,
    shm_ring::{FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingWriter},
    wayland::client::kylver_shell_manager_v1::{PanelLayer, PanelRole},
};
use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, col};
use smithay::{
    input::pointer::CursorIcon,
    reexports::wayland_server::{Display, backend::ClientData},
    wayland::security_context::SecurityContext,
};
use wayland_client::{
    Connection, QueueHandle,
    backend::WaylandError,
    protocol::{wl_buffer, wl_output, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::{
    ext::image_copy_capture::v1::client::{
        ext_image_copy_capture_cursor_session_v1, ext_image_copy_capture_frame_v1,
        ext_image_copy_capture_manager_v1, ext_image_copy_capture_session_v1,
    },
    xdg::shell::client::{xdg_surface, xdg_toplevel},
};

#[derive(Debug, Default)]
struct RawClientData;
impl ClientData for RawClientData {}

type TestDisplay = Display<KylverState>;
type TestServer<'a> = (&'a mut TestDisplay, &'a mut KylverState);
type Session = ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1;
struct ConnectedTestClient {
    conn: Connection,
    queue: wayland_client::EventQueue<CaptureTestClient>,
    state: CaptureTestClient,
    server_client_id: ClientId,
}

impl ConnectedTestClient {
    fn connect(
        display: &mut Display<KylverState>,
        comp_state: &mut KylverState,
        client_data: Arc<dyn ClientData + Send + Sync>,
    ) -> Self {
        Self::connect_with_bind(display, comp_state, client_data, true)
    }

    fn connect_registry_only(
        display: &mut Display<KylverState>,
        comp_state: &mut KylverState,
        client_data: Arc<dyn ClientData + Send + Sync>,
    ) -> Self {
        Self::connect_with_bind(display, comp_state, client_data, false)
    }

    fn connect_with_bind(
        display: &mut Display<KylverState>,
        comp_state: &mut KylverState,
        client_data: Arc<dyn ClientData + Send + Sync>,
        bind_globals: bool,
    ) -> Self {
        let (server_sock, client_sock) = UnixStream::pair().expect("UnixStream::pair");
        let server_client = display
            .handle()
            .insert_client(server_sock, client_data)
            .expect("insert_client");
        let server_client_id = server_client.id();
        let conn = Connection::from_socket(client_sock).expect("Connection::from_socket");
        let mut queue = conn.new_event_queue::<CaptureTestClient>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut state = CaptureTestClient {
            bind_globals,
            ..CaptureTestClient::default()
        };
        pump_client((display, comp_state), &conn, &mut queue, &mut state);
        Self {
            conn,
            queue,
            state,
            server_client_id,
        }
    }

    fn pump(&mut self, display: &mut Display<KylverState>, comp_state: &mut KylverState) {
        pump_client(
            (display, comp_state),
            &self.conn,
            &mut self.queue,
            &mut self.state,
        );
    }

    fn pump_expect_protocol_error(
        &mut self,
        display: &mut Display<KylverState>,
        comp_state: &mut KylverState,
        (expected_interface, expected_code): (&str, u32),
    ) {
        let mut saw_error = false;
        for _ in 0..8 {
            let _ = self.conn.flush();
            let _ = display.dispatch_clients(comp_state);
            let _ = display.flush_clients();
            if let Some(guard) = self.queue.prepare_read() {
                match guard.read() {
                    Ok(_) => {}
                    Err(WaylandError::Protocol(err)) => {
                        assert_eq!(
                            err.object_interface, expected_interface,
                            "unexpected protocol error interface: {err:?}"
                        );
                        assert_eq!(
                            err.code, expected_code,
                            "unexpected protocol error code: {err:?}"
                        );
                        saw_error = true;
                        break;
                    }
                    Err(WaylandError::Io(_)) => {
                        if let Some(WaylandError::Protocol(err)) =
                            self.conn.protocol_error().map(WaylandError::Protocol)
                        {
                            assert_eq!(err.object_interface, expected_interface);
                            assert_eq!(err.code, expected_code);
                            saw_error = true;
                            break;
                        }
                    }
                }
            }
            let _ = self.queue.dispatch_pending(&mut self.state);
            if let Some(err) = self.conn.protocol_error() {
                assert_eq!(
                    err.object_interface, expected_interface,
                    "unexpected protocol error interface: {err:?}"
                );
                assert_eq!(
                    err.code, expected_code,
                    "unexpected protocol error code: {err:?}"
                );
                saw_error = true;
                break;
            }
        }
        assert!(
            saw_error,
            "expected protocol error {expected_interface}::{expected_code}"
        );
    }
}

fn pump_client(
    (display, comp_state): TestServer<'_>,
    conn: &Connection,
    queue: &mut wayland_client::EventQueue<CaptureTestClient>,
    client: &mut CaptureTestClient,
) {
    for _ in 0..6 {
        let _ = conn.flush();
        display
            .dispatch_clients(comp_state)
            .expect("dispatch server");
        display.flush_clients().expect("flush server");
        if let Some(guard) = queue.prepare_read() {
            let _ = guard.read();
        }
        queue.dispatch_pending(client).expect("dispatch client");
    }
}

fn create_shm_buffer(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<CaptureTestClient>,
    (width, height): (u32, u32),
    (format, fill_pixel): (wl_shm::Format, [u8; 4]),
) -> (File, wl_shm_pool::WlShmPool, wl_buffer::WlBuffer) {
    let stride = (width * 4) as usize;
    let len = stride * (height as usize);
    let mut file = tempfile::tempfile().expect("create shm tempfile");
    let mut bytes = vec![0_u8; len];
    for px in bytes.as_chunks_mut::<4>().0 {
        px.copy_from_slice(&fill_pixel);
    }
    file.write_all(&bytes).expect("write shm bytes");
    file.flush().expect("flush shm file");
    let pool = shm.create_pool(file.as_fd(), len as i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        width as i32,
        height as i32,
        stride as i32,
        format,
        qh,
        (),
    );
    (file, pool, buffer)
}

fn read_shm_pixel(file: &mut File, width: u32, x: u32, y: u32) -> [u8; 4] {
    let offset = u64::from((y * width + x) * 4);
    file.seek(SeekFrom::Start(offset)).expect("seek shm");
    let mut px = [0_u8; 4];
    file.read_exact(&mut px).expect("read shm pixel");
    px
}

fn init_test_compositor(width: i32, height: i32) -> (Display<KylverState>, KylverState) {
    let display: Display<KylverState> = Display::new().expect("create Display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-image-capture-test".to_owned(),
        Size::new(width, height),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    state.headless_mode = true;
    (display, state)
}

fn connect(display: &mut TestDisplay, state: &mut KylverState) -> ConnectedTestClient {
    ConnectedTestClient::connect(display, state, Arc::new(ClientState::default()))
}

fn settle(state: &mut KylverState) {
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }
}

struct TestWindow {
    app: ConnectedTestClient,
    surf: wl_surface::WlSurface,
    xdg_s: xdg_surface::XdgSurface,
    toplevel: xdg_toplevel::XdgToplevel,
}

impl TestWindow {
    fn open(display: &mut TestDisplay, state: &mut KylverState, title: &str) -> Self {
        let mut app = connect(display, state);
        let app_qh = app.queue.handle();
        let surf = app
            .state
            .compositor
            .clone()
            .expect("comp")
            .create_surface(&app_qh, ());
        let xdg_s = app
            .state
            .wm_base
            .clone()
            .expect("wm_base")
            .get_xdg_surface(&surf, &app_qh, ());
        let toplevel = xdg_s.get_toplevel(&app_qh, ());
        toplevel.set_title(title.to_owned());
        surf.commit();
        app.pump(display, state);
        Self {
            app,
            surf,
            xdg_s,
            toplevel,
        }
    }

    fn close(&mut self, display: &mut TestDisplay, state: &mut KylverState) {
        self.toplevel.destroy();
        self.xdg_s.destroy();
        self.surf.destroy();
        self.app.pump(display, state);
    }
}
#[test]
fn output_capture_shm_roundtrip_damage_pacing_vblank_timestamp_dmabuf_constraints_and_scanout_blocker()
 {
    let (mut display, mut state) = init_test_compositor(128, 96);
    let output_id = state.primary_output().expect("primary output").id;

    // Advertise synthetic DMA-BUF device + format so constraint emission is verified end-to-end.
    let fake_dev_t = 0x0000_00e2_0000_0080_u64;
    state.set_capture_dmabuf_dev_t(Some(fake_dev_t));
    state.set_capture_dmabuf_formats(vec![CaptureDmabufFormat {
        fourcc: DRM_FORMAT_ARGB8888,
        modifiers: vec![DRM_FORMAT_MOD_LINEAR],
    }]);

    // Record a known monotonic hardware VBlank sample.
    let expected_vblank = Duration::new(42, 123_456_789);
    state.record_output_vblank(output_id, expected_vblank, 7);

    let mut client = connect(&mut display, &mut state);
    assert!(!state.has_active_image_copy_captures());
    assert_eq!(state.image_copy_session_count(), 0);

    let qh = client.queue.handle();
    let output = client.state.outputs[0].clone();
    let out_src_mgr = client
        .state
        .output_source_mgr
        .clone()
        .expect("ext_output_image_capture_source_manager_v1 bound");
    let copy_mgr = client
        .state
        .copy_mgr
        .clone()
        .expect("ext_image_copy_capture_manager_v1 bound");
    let shm = client.state.shm.clone().expect("wl_shm bound");

    let source = out_src_mgr.create_source(&output, &qh, ());
    let sess_slot = client.state.alloc_session_slot();
    let session = copy_mgr.create_session(
        &source,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &qh,
        sess_slot,
    );
    client.pump(&mut display, &mut state);

    assert_scanout_blocked(&state);
    // Verify full initial buffer constraints batch (size, shm formats, dmabuf device/format, done).
    let ev = &client.state.sessions[sess_slot];
    assert_eq!(ev.sizes, vec![(128, 96)]);
    assert_formats(ev);
    assert_dmabuf(ev, fake_dev_t);
    assert_eq!(ev.done_count, 1);
    assert!(!ev.stopped);

    capture_first_argb((&mut display, &mut state), &mut client, &session, &shm);
    capture_parked_abgr((&mut display, &mut state), &mut client, &session, &shm);
    session.destroy();
    source.destroy();
    client.pump(&mut display, &mut state);
    assert!(!state.has_active_image_copy_captures());
    assert_eq!(state.image_copy_session_count(), 0);
}

#[test]
fn single_window_isolated_capture_excludes_overlapping_sibling_and_shell_panel_llvmpipe() {
    let out_w = 240_u32;
    let out_h = 160_u32;
    let (mut display, mut state) = init_test_compositor(out_w as i32, out_h as i32);

    let _app = overlapping_windows((&mut display, &mut state));
    let (_shell, _writer) = mount_red_panel((&mut display, &mut state));
    let (mut capturer, session, cap_shm) = capture_green_window((&mut display, &mut state));
    let cap_qh = capturer.queue.handle();
    let (mut cap_file, _cap_pool, cap_buf) = create_shm_buffer(
        &cap_shm,
        &cap_qh,
        (100, 80),
        (wl_shm::Format::Argb8888, [0, 0, 0, 0]),
    );
    let frame_slot = capturer.state.alloc_frame_slot();
    let frame = session.create_frame(&cap_qh, frame_slot);
    frame.attach_buffer(&cap_buf);
    frame.damage_buffer(0, 0, 100, 80);
    frame.capture();
    capturer.pump(&mut display, &mut state);

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    state.process_wgpu_captures(&mut scene_host, &mut panel_host, None, false);
    capturer.pump(&mut display, &mut state);

    assert!(
        capturer.state.frames[frame_slot].ready,
        "isolated toplevel wgpu capture frame must succeed"
    );
    // Sample center pixel (50, 50) in LE ARGB8888 ([B, G, R, A]): must be bright GREEN
    // with ZERO bleed from overlapping BLUE sibling window B or RED overlay shell panel!
    let center_bgra = read_shm_pixel(&mut cap_file, 100, 50, 50);
    assert!(
        center_bgra[1] > 200 && center_bgra[0] < 40 && center_bgra[2] < 40 && center_bgra[3] == 255,
        "isolated single-window capture must show pure GREEN target window without sibling BLUE or panel RED bleed, got BGRA={center_bgra:?}"
    );
}

#[test]
fn resize_emits_buffer_constraints_and_updated_size_for_output_and_toplevel() {
    let (mut display, mut state) = init_test_compositor(160, 120);
    let mut client = connect(&mut display, &mut state);
    let qh = client.queue.handle();

    let output = client.state.outputs[0].clone();
    let out_src_mgr = client
        .state
        .output_source_mgr
        .clone()
        .expect("output source mgr");
    let copy_mgr = client.state.copy_mgr.clone().expect("copy mgr");
    let shm = client.state.shm.clone().expect("shm");

    let source = out_src_mgr.create_source(&output, &qh, ());
    let sess_slot = client.state.alloc_session_slot();
    let session = copy_mgr.create_session(
        &source,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &qh,
        sess_slot,
    );
    client.pump(&mut display, &mut state);
    assert_eq!(client.state.sessions[sess_slot].sizes, vec![(160, 120)]);
    assert_eq!(client.state.sessions[sess_slot].done_count, 1);

    resize_and_check_constraints((&mut display, &mut state), &mut client, sess_slot);
    reject_old_buffer((&mut display, &mut state), &mut client, &session, &shm);
    // Retrying with a fresh 200x150 buffer succeeds cleanly.
    let (_f_new, _p_new, new_buf) =
        create_shm_buffer(&shm, &qh, (200, 150), (wl_shm::Format::Argb8888, [0; 4]));
    let ok_slot = client.state.alloc_frame_slot();
    let ok_frame = session.create_frame(&qh, ok_slot);
    ok_frame.attach_buffer(&new_buf);
    ok_frame.capture();
    client.pump(&mut display, &mut state);
    state.process_headless_captures();
    client.pump(&mut display, &mut state);
    assert!(client.state.frames[ok_slot].ready);
    ok_frame.destroy();
    client.pump(&mut display, &mut state);

    // Now park a 200x150 frame (session is clean after delivering ok_frame), then resize
    // while parked -> must emit fresh constraints AND fail parked frame with BufferConstraints!
    let parked_slot = client.state.alloc_frame_slot();
    let parked_frame = session.create_frame(&qh, parked_slot);
    parked_frame.attach_buffer(&new_buf);
    parked_frame.capture();
    client.pump(&mut display, &mut state);
    assert!(!client.state.frames[parked_slot].ready);
    assert!(client.state.frames[parked_slot].failed.is_none());

    state.resize_output(Size::new(256, 144));
    client.pump(&mut display, &mut state);
    assert_eq!(
        client.state.sessions[sess_slot].sizes.last().copied(),
        Some((256, 144))
    );
    assert_eq!(
        client.state.frames[parked_slot].failed,
        Some(ext_image_copy_capture_frame_v1::FailureReason::BufferConstraints)
    );
}

#[test]
fn closing_window_and_removing_output_emit_session_stopped() {
    let (mut display, mut state) = init_test_compositor(320, 200);

    let second_id = add_removable_output(&mut state);

    let mut window = TestWindow::open(&mut display, &mut state, "ephemeral-win");
    // Connect capturer and bind sessions to BOTH the toplevel AND the second output.
    let mut cap = connect(&mut display, &mut state);
    let cap_qh = cap.queue.handle();
    let tl_handle = cap
        .state
        .foreign_handles
        .iter()
        .find(|r| r.title == "ephemeral-win")
        .and_then(|r| r.handle.clone())
        .expect("foreign handle");
    let tl_src = cap
        .state
        .toplevel_source_mgr
        .clone()
        .expect("tl_src_mgr")
        .create_source(&tl_handle, &cap_qh, ());
    let copy_mgr = cap.state.copy_mgr.clone().expect("copy_mgr");
    let tl_sess_slot = cap.state.alloc_session_slot();
    let _tl_sess = copy_mgr.create_session(
        &tl_src,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &cap_qh,
        tl_sess_slot,
    );

    let second_wl_output = cap.state.outputs[1].clone();
    let out_src = cap
        .state
        .output_source_mgr
        .clone()
        .expect("out_src_mgr")
        .create_source(&second_wl_output, &cap_qh, ());
    let out_sess_slot = cap.state.alloc_session_slot();
    let _out_sess = copy_mgr.create_session(
        &out_src,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &cap_qh,
        out_sess_slot,
    );
    cap.pump(&mut display, &mut state);
    assert!(!cap.state.sessions[tl_sess_slot].stopped);
    assert!(!cap.state.sessions[out_sess_slot].stopped);

    // 1. Destroy the toplevel window -> toplevel session must emit `stopped()`.
    window.close(&mut display, &mut state);
    cap.pump(&mut display, &mut state);
    assert!(
        cap.state.sessions[tl_sess_slot].stopped,
        "closing captured window must immediately emit session.stopped()"
    );
    assert!(!cap.state.sessions[out_sess_slot].stopped);

    // 2. Remove the second output -> output session must emit `stopped()`.
    let removed = state.remove_output(second_id);
    assert!(removed.is_some());
    cap.pump(&mut display, &mut state);
    assert!(
        cap.state.sessions[out_sess_slot].stopped,
        "removing captured output must immediately emit session.stopped()"
    );
    assert!(!state.has_active_image_copy_captures());
}

#[test]
fn protocol_errors_no_buffer_already_captured_invalid_damage_duplicate_frame_and_duplicate_session()
{
    let (mut display, mut state) = init_test_compositor(128, 96);

    check_no_buffer((&mut display, &mut state));
    check_negative_damage((&mut display, &mut state));
    check_already_captured((&mut display, &mut state));
    check_duplicate_frame((&mut display, &mut state));
    check_duplicate_session((&mut display, &mut state), "mgr", "mgr");
}

#[test]
fn sandbox_and_session_lock_isolation_block_globals_and_never_leak_pixels() {
    let (mut display, mut state) = init_test_compositor(128, 96);

    let mut priv_client = connect(&mut display, &mut state);

    let (_sandboxed, _raw_client) =
        check_unprivileged_globals((&mut display, &mut state), &priv_client);
    // 3. Privileged client sees all 3 globals, but locking the session via
    //    `ext_session_lock_manager_v1::lock` aborts parked frames and refuses new captures
    //    without writing a single pixel!
    let qh = priv_client.queue.handle();
    let src = priv_client
        .state
        .output_source_mgr
        .clone()
        .expect("output source mgr")
        .create_source(&priv_client.state.outputs[0], &qh, ());
    let copy_mgr = priv_client.state.copy_mgr.clone().expect("copy mgr");
    let shm = priv_client.state.shm.clone().expect("shm");

    let sess_slot = priv_client.state.alloc_session_slot();
    let sess = copy_mgr.create_session(
        &src,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &qh,
        sess_slot,
    );
    let cur_slot = priv_client.state.alloc_cursor_slot();
    let ptr = priv_client.state.pointer.clone().expect("pointer");
    let _cur = copy_mgr.create_pointer_cursor_session(&src, &ptr, &qh, cur_slot);
    priv_client.pump(&mut display, &mut state);
    assert_eq!(priv_client.state.cursors[cur_slot].enters, 1);

    // Queue a pending frame right before entering session lock.
    let (mut prelock_file, _p1, prelock_buf) =
        create_shm_buffer(&shm, &qh, (128, 96), (wl_shm::Format::Argb8888, [0; 4]));
    let prelock_slot = priv_client.state.alloc_frame_slot();
    let prelock_frame = sess.create_frame(&qh, prelock_slot);
    prelock_frame.attach_buffer(&prelock_buf);
    prelock_frame.capture();
    priv_client.pump(&mut display, &mut state);

    // Enter session lock via real `ext_session_lock_manager_v1::lock` -> parked frame MUST
    // immediately fail with FailureReason::Unknown, cursor session MUST emit leave(), and
    // buffer pixels MUST stay zeroed!
    let lock_mgr = priv_client
        .state
        .session_lock_mgr
        .clone()
        .expect("ext_session_lock_manager_v1 bound");
    let _session_lock = lock_mgr.lock(&qh, ());
    priv_client.pump(&mut display, &mut state);
    assert!(state.core.is_locked(), "session must be locked");

    assert_prelock_failure(&priv_client, prelock_slot, &mut prelock_file);
    assert_eq!(
        priv_client.state.cursors[cur_slot].leaves, 1,
        "cursor session must emit leave on session lock"
    );
    prelock_frame.destroy();
    priv_client.pump(&mut display, &mut state);

    // Attempting a new capture while locked MUST immediately fail with Unknown and leak 0 pixels.
    let (mut locked_file, _p2, locked_buf) =
        create_shm_buffer(&shm, &qh, (128, 96), (wl_shm::Format::Argb8888, [0; 4]));
    let locked_slot = priv_client.state.alloc_frame_slot();
    let locked_frame = sess.create_frame(&qh, locked_slot);
    locked_frame.attach_buffer(&locked_buf);
    locked_frame.capture();
    priv_client.pump(&mut display, &mut state);
    state.process_headless_captures();
    priv_client.pump(&mut display, &mut state);

    assert_eq!(
        priv_client.state.frames[locked_slot].failed,
        Some(ext_image_copy_capture_frame_v1::FailureReason::Unknown),
        "new capture while locked must immediately fail with FailureReason::Unknown"
    );
    assert!(!priv_client.state.frames[locked_slot].ready);
    assert_eq!(read_shm_pixel(&mut locked_file, 128, 10, 10), [0, 0, 0, 0]);
}

#[test]
fn cursor_session_enter_position_hotspot_leave_and_cursor_frame_capture() {
    let (mut display, mut state) = init_test_compositor(240, 160);

    // Create a floating window at (40, 30, 100, 80) so we can move the pointer inside and
    // outside its bounds cleanly.
    let _window = TestWindow::open(&mut display, &mut state, "cursor-target");
    let win_id = *state.windows.keys().next().expect("window id");
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(40.0, 30.0, 100.0, 80.0),
    });
    settle(&mut state);

    // Start pointer outside the window at (5, 5).
    state.apply_pointer_motion((5.0, 5.0).into(), 1);

    let mut cap = connect(&mut display, &mut state);
    let cap_qh = cap.queue.handle();
    let tl_handle = cap
        .state
        .foreign_handles
        .iter()
        .find(|r| r.title == "cursor-target")
        .and_then(|r| r.handle.clone())
        .expect("foreign handle");
    let src = cap
        .state
        .toplevel_source_mgr
        .clone()
        .expect("tl_src_mgr")
        .create_source(&tl_handle, &cap_qh, ());
    let copy_mgr = cap.state.copy_mgr.clone().expect("copy_mgr");
    let ptr = cap.state.pointer.clone().expect("wl_pointer");
    let shm = cap.state.shm.clone().expect("wl_shm");

    let cur_slot = cap.state.alloc_cursor_slot();
    let cur_sess = copy_mgr.create_pointer_cursor_session(&src, &ptr, &cap_qh, cur_slot);
    let inner_slot = cap.state.alloc_session_slot();
    let inner_sess = cur_sess.get_capture_session(&cap_qh, inner_slot);
    cap.pump(&mut display, &mut state);

    // Pointer is outside -> no enter yet.
    assert_eq!(cap.state.cursors[cur_slot].enters, 0);

    // Inner session advertised default cursor sprite dimensions (16x22) and done().
    let default_spr = fallback_cursor_sprite(CursorIcon::Default);
    assert_eq!(
        cap.state.sessions[inner_slot].sizes,
        vec![(default_spr.width, default_spr.height)]
    );
    assert_eq!(cap.state.sessions[inner_slot].done_count, 1);

    // Move pointer into window at global (65, 55) -> local (25, 25).
    state.apply_pointer_motion((65.0, 55.0).into(), 2);
    cap.pump(&mut display, &mut state);
    assert_eq!(cap.state.cursors[cur_slot].enters, 1);
    assert_eq!(cap.state.cursors[cur_slot].positions, vec![(25, 25)]);
    assert_eq!(
        cap.state.cursors[cur_slot].hotspots,
        vec![(default_spr.hotspot_x, default_spr.hotspot_y)]
    );

    capture_cursor_frame((&mut display, &mut state), &mut cap, &inner_sess, &shm);
    // Change cursor shape to CursorIcon::Pointer -> hotspot updates to (5, 1)!
    state.cursor_status = CursorImageStatus::Named(CursorIcon::Pointer);
    state.sync_image_copy_cursors();
    cap.pump(&mut display, &mut state);
    let pointer_spr = fallback_cursor_sprite(CursorIcon::Pointer);
    assert_eq!(
        cap.state.cursors[cur_slot].hotspots.last().copied(),
        Some((pointer_spr.hotspot_x, pointer_spr.hotspot_y))
    );

    // Move pointer far outside the window -> must emit leave()!
    state.apply_pointer_motion((220.0, 150.0).into(), 3);
    cap.pump(&mut display, &mut state);
    assert_eq!(cap.state.cursors[cur_slot].leaves, 1);
}

#[test]
fn stopped_and_cap_rejected_sessions_enforce_duplicate_frame_duplicate_session_and_zero_slot_leak()
{
    let (mut display, mut state) = init_test_compositor(128, 96);

    // 1. Saturate `MAX_IMAGE_COPY_SESSIONS` active content sessions, then create one more
    //    cap-rejected session -> must emit `stopped()`, MUST NOT insert into `self.sessions`
    //    or `self.frames`, and MUST still enforce `Error::DuplicateFrame` and
    //    `FailureReason::Stopped`!
    let mut holder = connect(&mut display, &mut state);
    let h_qh = holder.queue.handle();
    let h_src = holder
        .state
        .output_source_mgr
        .clone()
        .expect("out_src_mgr")
        .create_source(&holder.state.outputs[0], &h_qh, ());
    let h_mgr = holder.state.copy_mgr.clone().expect("copy_mgr");
    let mut live_sessions = Vec::new();
    for _ in 0..MAX_IMAGE_COPY_SESSIONS {
        let slot = holder.state.alloc_session_slot();
        live_sessions.push(h_mgr.create_session(
            &h_src,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &h_qh,
            slot,
        ));
    }
    holder.pump(&mut display, &mut state);
    assert_eq!(state.image_copy_session_count(), MAX_IMAGE_COPY_SESSIONS);
    assert_eq!(state.image_capture.sessions.len(), MAX_IMAGE_COPY_SESSIONS);
    assert_eq!(state.image_capture.frames.len(), 0);

    check_rejected_frames((&mut display, &mut state));
    // 2. Saturate `MAX_IMAGE_COPY_SESSIONS` cursor sessions, then create a cap-rejected cursor
    //    session and call `get_capture_session` twice -> MUST post `DuplicateSession`!
    let h_ptr = holder.state.pointer.clone().expect("wl_pointer");
    let mut live_cursors = Vec::new();
    for _ in 0..MAX_IMAGE_COPY_SESSIONS {
        let slot = holder.state.alloc_cursor_slot();
        live_cursors.push(h_mgr.create_pointer_cursor_session(&h_src, &h_ptr, &h_qh, slot));
    }
    holder.pump(&mut display, &mut state);
    assert_eq!(
        state.image_capture.active_cursor_session_count(),
        MAX_IMAGE_COPY_SESSIONS
    );

    check_duplicate_session((&mut display, &mut state), "out_src_mgr", "copy_mgr");
    // 3. Stopping a window evicts its stopped sessions/cursor sessions immediately so slots
    //    never leak or starve new sessions.
    for s in live_sessions {
        s.destroy();
    }
    for c in live_cursors {
        c.destroy();
    }
    holder.pump(&mut display, &mut state);
    assert_eq!(state.image_capture.sessions.len(), 0);
    assert_eq!(state.image_capture.cursor_sessions.len(), 0);

    check_window_eviction((&mut display, &mut state));
    check_damage_overflow((&mut display, &mut state));
}

#[test]
fn rotated_output_reports_wl_output_transform_and_transforms_cursor_coordinates() {
    let (mut display, mut state) = init_test_compositor(160, 120);
    let output_id = state.primary_output().expect("primary output").id;

    // Rotate primary output 90 degrees: physical 160x120 -> logical 120x160.
    let mut rotated = state.primary_output().expect("primary").info.clone();
    rotated.transform = 1; // OutputTransform::Rotate90
    state
        .reconfigure_output(output_id, rotated)
        .expect("reconfigure output to Rotate90");

    let mut client = connect(&mut display, &mut state);
    let qh = client.queue.handle();
    let src = client
        .state
        .output_source_mgr
        .clone()
        .expect("out_src_mgr")
        .create_source(&client.state.outputs[0], &qh, ());
    let mgr = client.state.copy_mgr.clone().expect("copy_mgr");
    let ptr = client.state.pointer.clone().expect("wl_pointer");
    let shm = client.state.shm.clone().expect("wl_shm");

    let sess_slot = client.state.alloc_session_slot();
    let sess = mgr.create_session(
        &src,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &qh,
        sess_slot,
    );
    let cur_slot = client.state.alloc_cursor_slot();
    let _cur = mgr.create_pointer_cursor_session(&src, &ptr, &qh, cur_slot);
    client.pump(&mut display, &mut state);

    check_rotated_cursor((&mut display, &mut state), &mut client, cur_slot);
    // Capture frame into Xrgb8888 buffer: must emit Transform::_90 and opaque X=0xff byte.
    let (mut shm_file, _pool, buf) = create_shm_buffer(
        &shm,
        &qh,
        (160, 120),
        (wl_shm::Format::Xrgb8888, [0, 0, 0, 0]),
    );
    let f1_slot = client.state.alloc_frame_slot();
    let f1 = sess.create_frame(&qh, f1_slot);
    f1.attach_buffer(&buf);
    f1.capture();
    client.pump(&mut display, &mut state);
    state.process_headless_captures();
    client.pump(&mut display, &mut state);

    assert!(client.state.frames[f1_slot].ready);
    assert_eq!(
        client.state.frames[f1_slot].transforms,
        vec![wl_output::Transform::_90]
    );
    let px = read_shm_pixel(&mut shm_file, 160, 4, 4);
    assert_eq!(px[3], 0xff, "Xrgb8888 padding byte must be forced to 0xff");
    f1.destroy();

    rotate_to_180((&mut display, &mut state), &mut client, cur_slot, output_id);
    let f2_slot = client.state.alloc_frame_slot();
    let f2 = sess.create_frame(&qh, f2_slot);
    f2.attach_buffer(&buf);
    f2.capture();
    client.pump(&mut display, &mut state);
    state.process_headless_captures();
    client.pump(&mut display, &mut state);
    assert!(client.state.frames[f2_slot].ready);
    assert_eq!(
        client.state.frames[f2_slot].transforms,
        vec![wl_output::Transform::_180]
    );
}

#[test]
fn off_workspace_and_overview_toplevel_capture_uses_full_desired_pose() {
    let out_w = 240_u32;
    let out_h = 160_u32;
    let (mut display, mut state) = init_test_compositor(out_w as i32, out_h as i32);

    let (_window, win_id) = off_workspace_window((&mut display, &mut state));
    let mut cap = connect(&mut display, &mut state);
    let c_qh = cap.queue.handle();
    let handle = cap
        .state
        .foreign_handles
        .iter()
        .find(|r| r.title == "off-ws-green")
        .and_then(|r| r.handle.clone())
        .expect("foreign handle");
    let src = cap
        .state
        .toplevel_source_mgr
        .clone()
        .expect("tl_src_mgr")
        .create_source(&handle, &c_qh, ());
    let mgr = cap.state.copy_mgr.clone().expect("copy_mgr");
    let shm = cap.state.shm.clone().expect("wl_shm");

    let sess_slot = cap.state.alloc_session_slot();
    let sess = mgr.create_session(
        &src,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &c_qh,
        sess_slot,
    );
    cap.pump(&mut display, &mut state);
    assert_eq!(
        cap.state.sessions[sess_slot].sizes,
        vec![(120, 90)],
        "off-workspace toplevel capture must report full desired_pose dimensions"
    );

    let (mut cap_file, _pool, cap_buf) =
        create_shm_buffer(&shm, &c_qh, (120, 90), (wl_shm::Format::Argb8888, [0; 4]));
    let f_slot = cap.state.alloc_frame_slot();
    let frame = sess.create_frame(&c_qh, f_slot);
    frame.attach_buffer(&cap_buf);
    frame.capture();
    cap.pump(&mut display, &mut state);

    let ctx = VulkanHostContext::new().expect("VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");
    state.process_wgpu_captures(&mut scene_host, &mut panel_host, None, false);
    cap.pump(&mut display, &mut state);
    assert!(cap.state.frames[f_slot].ready);
    let px = read_shm_pixel(&mut cap_file, 120, 60, 45);
    assert!(
        px[1] > 200 && px[0] < 40 && px[2] < 40 && px[3] == 255,
        "off-workspace toplevel capture must render full green window pixels, got {px:?}"
    );
    frame.destroy();

    check_overview_pose(&mut state, win_id);
}

#[test]
fn parked_frame_completes_after_session_destroy_and_wakes_on_shell_panel_commit() {
    let (mut display, mut state) = init_test_compositor(160, 120);

    let mut cap = connect(&mut display, &mut state);
    let c_qh = cap.queue.handle();
    let src = cap
        .state
        .output_source_mgr
        .clone()
        .expect("out_src_mgr")
        .create_source(&cap.state.outputs[0], &c_qh, ());
    let mgr = cap.state.copy_mgr.clone().expect("copy_mgr");
    let shm = cap.state.shm.clone().expect("wl_shm");

    let sess_slot = cap.state.alloc_session_slot();
    let sess = mgr.create_session(
        &src,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &c_qh,
        sess_slot,
    );
    cap.pump(&mut display, &mut state);

    // Deliver frame 1 so the session becomes clean (`dirty == false`, `has_delivered_frame == true`).
    let (_f1, _p1, buf1) =
        create_shm_buffer(&shm, &c_qh, (160, 120), (wl_shm::Format::Argb8888, [0; 4]));
    let f1_slot = cap.state.alloc_frame_slot();
    let f1 = sess.create_frame(&c_qh, f1_slot);
    f1.attach_buffer(&buf1);
    f1.capture();
    cap.pump(&mut display, &mut state);
    state.process_headless_captures();
    cap.pump(&mut display, &mut state);
    assert!(cap.state.frames[f1_slot].ready);
    f1.destroy();

    // Park frame 2 and immediately destroy the parent session object before damage arrives!
    let f2_slot = cap.state.alloc_frame_slot();
    let f2 = sess.create_frame(&c_qh, f2_slot);
    f2.attach_buffer(&buf1);
    f2.capture();
    sess.destroy();
    cap.pump(&mut display, &mut state);

    assert!(!state.has_active_image_copy_captures());
    assert!(state.image_capture.has_in_flight_frames());
    assert_waiting_for_damage(&state);
    let _shell = commit_visible_panel((&mut display, &mut state));
    assert!(
        state.has_due_image_copy_captures(),
        "visible shell panel commit must wake parked frame even after session.destroy()"
    );
    state.process_headless_captures();
    cap.pump(&mut display, &mut state);
    assert!(
        cap.state.frames[f2_slot].ready,
        "parked frame must complete cleanly after session.destroy() once damage arrives"
    );
    f2.destroy();
    cap.pump(&mut display, &mut state);
    assert!(!state.image_capture.has_in_flight_frames());
    assert!(state.image_capture.sessions.is_empty());
}

#[test]
fn stale_output_capture_source_stops_sessions_after_output_enters_mirror_mode() {
    let (mut display, mut state) = init_test_compositor(160, 120);
    let (primary_name, second_id) = add_mirror_candidate(&mut state);
    let mut cap = connect(&mut display, &mut state);
    let cap_qh = cap.queue.handle();
    let copy_mgr = cap.state.copy_mgr.clone().expect("copy_mgr");
    let ptr = cap.state.pointer.clone().expect("wl_pointer");

    // Create an `ext_image_capture_source_v1` and an active session for DP-2 BEFORE it
    // transitions into mirror mode.
    let second_wl_output = cap.state.outputs[1].clone();
    let stale_src = cap
        .state
        .output_source_mgr
        .clone()
        .expect("out_src_mgr")
        .create_source(&second_wl_output, &cap_qh, ());
    let active_slot = cap.state.alloc_session_slot();
    let _active_sess = copy_mgr.create_session(
        &stale_src,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &cap_qh,
        active_slot,
    );
    cap.pump(&mut display, &mut state);
    assert!(
        !cap.state.sessions[active_slot].stopped,
        "session on independent DP-2 must be active before mirroring"
    );

    mirror_and_check_stopped(
        (&mut display, &mut state),
        &mut cap,
        active_slot,
        (primary_name, second_id),
    );
    // Using the pre-existing `ext_image_capture_source_v1` to create a new capture session
    // or cursor session after DP-2 entered mirror mode must reject the mirrored target
    // immediately (`stopped()` on capture sessions and zero active cursor sessions).
    let stale_sess_slot = cap.state.alloc_session_slot();
    let _stale_sess = copy_mgr.create_session(
        &stale_src,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &cap_qh,
        stale_sess_slot,
    );
    let stale_cursor_slot = cap.state.alloc_cursor_slot();
    let stale_cursor_sess =
        copy_mgr.create_pointer_cursor_session(&stale_src, &ptr, &cap_qh, stale_cursor_slot);
    let stale_cursor_inner_slot = cap.state.alloc_session_slot();
    let _stale_cursor_inner =
        stale_cursor_sess.get_capture_session(&cap_qh, stale_cursor_inner_slot);
    cap.pump(&mut display, &mut state);

    assert!(
        cap.state.sessions[stale_sess_slot].stopped,
        "create_session on stale source for mirrored output must immediately emit stopped()"
    );
    assert_eq!(
        state.image_capture.active_cursor_session_count(),
        0,
        "create_pointer_cursor_session on stale source for mirrored output must not register an active cursor session"
    );
    assert!(
        cap.state.sessions[stale_cursor_inner_slot].stopped,
        "cursor session inner capture session on stale source for mirrored output must immediately emit stopped()"
    );
}

#[test]
fn image_copy_filters_hdr_dmabuf_by_output_hdr_mode() {
    use std::os::fd::OwnedFd;

    use kylver_gpu::{
        CaptureDmabufFormat, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ARGB8888,
        DRM_FORMAT_ARGB2101010, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XBGR2101010,
        DRM_FORMAT_XBGR16161616F, DRM_FORMAT_XRGB2101010,
    };
    use smithay::backend::allocator::{Fourcc, Modifier, dmabuf::Dmabuf};

    let (_display, mut state) = init_test_compositor(64, 64);
    state.set_capture_dmabuf_dev_t(Some(226 * 256 + 128));
    state.set_capture_dmabuf_formats(vec![
        CaptureDmabufFormat {
            fourcc: DRM_FORMAT_ARGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
        CaptureDmabufFormat {
            fourcc: DRM_FORMAT_XBGR2101010,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
        CaptureDmabufFormat {
            fourcc: DRM_FORMAT_ABGR2101010,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
        CaptureDmabufFormat {
            fourcc: DRM_FORMAT_ABGR16161616F,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
        CaptureDmabufFormat {
            fourcc: DRM_FORMAT_XBGR16161616F,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
    ]);

    let make_buf = |fourcc: u32, bpp: u64| {
        let file = tempfile::tempfile().expect("temp dmabuf");
        file.set_len(64 * 64 * bpp).expect("size dmabuf");
        let mut builder = Dmabuf::builder(
            (64, 64),
            Fourcc::try_from(fourcc).expect("fourcc"),
            Modifier::Linear,
            smithay::backend::allocator::dmabuf::DmabufFlags::empty(),
        );
        assert!(builder.add_plane(OwnedFd::from(file), 0, 0, (64 * bpp) as u32));
        builder.build().expect("build dmabuf")
    };

    for (fourcc, bpp) in [
        (DRM_FORMAT_XBGR2101010, 4),
        (DRM_FORMAT_ABGR2101010, 4),
        (DRM_FORMAT_ABGR16161616F, 8),
        (DRM_FORMAT_XBGR16161616F, 8),
    ] {
        let buf = make_buf(fourcc, bpp);
        assert!(validate_dmabuf_constraints(&state, &buf, (64, 64), false).is_err());
        assert!(validate_dmabuf_constraints(&state, &buf, (64, 64), true).is_ok());
    }
    for fourcc in [DRM_FORMAT_XRGB2101010, DRM_FORMAT_ARGB2101010] {
        let buf = make_buf(fourcc, 4);
        assert!(validate_dmabuf_constraints(&state, &buf, (64, 64), true).is_err());
    }
}

#[test]
fn image_copy_toggle_hdr_to_sdr_resyncs_session_constraints() {
    use kylver_gpu::{
        CaptureDmabufFormat, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XBGR2101010,
    };

    let (mut display, mut state) = init_test_compositor(128, 72);
    let out_id = state.core.focused_output();
    if let Some(out) = state.outputs.get_mut(out_id) {
        out.info.hdr_enabled = true;
    }
    state.set_capture_dmabuf_dev_t(Some(226 * 256 + 128));
    state.set_capture_dmabuf_formats(vec![
        CaptureDmabufFormat {
            fourcc: DRM_FORMAT_ARGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
        CaptureDmabufFormat {
            fourcc: DRM_FORMAT_XBGR2101010,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
    ]);

    let mut cap = connect(&mut display, &mut state);
    let qh = cap.queue.handle();
    let output_mgr = cap.state.output_source_mgr.clone().expect("output mgr");
    let copy_mgr = cap.state.copy_mgr.clone().expect("copy mgr");
    let wl_out = cap.state.outputs[0].clone();
    let src = output_mgr.create_source(&wl_out, &qh, ());
    let slot = cap.state.alloc_session_slot();
    let _sess = copy_mgr.create_session(
        &src,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &qh,
        slot,
    );
    cap.pump(&mut display, &mut state);

    let sid = *state.image_capture.sessions.keys().next().expect("session");
    assert!(state.image_capture.sessions[&sid].current_is_hdr);
    let done_before = cap.state.sessions[slot].done_count;
    assert!(
        cap.state.sessions[slot]
            .dmabuf_formats
            .iter()
            .any(|(fourcc, _)| *fourcc == DRM_FORMAT_XBGR2101010)
    );

    // Flip output HDR -> SDR: sync_single_session_constraints updates current_is_hdr and re-emits.
    if let Some(out) = state.outputs.get_mut(out_id) {
        out.info.hdr_enabled = false;
    }
    cap.state.sessions[slot].dmabuf_formats.clear();
    state.sync_single_session_constraints(sid);
    cap.pump(&mut display, &mut state);
    assert!(!state.image_capture.sessions[&sid].current_is_hdr);
    assert!(cap.state.sessions[slot].done_count > done_before);
    assert!(
        !cap.state.sessions[slot]
            .dmabuf_formats
            .iter()
            .any(|(fourcc, _)| *fourcc == DRM_FORMAT_XBGR2101010)
    );
}

#[test]
fn paint_cursors_pointer_motion_preserves_hw_cursor_plane_and_isolates_outputs() {
    let (mut display, mut state) = init_test_compositor(160, 120);
    let primary_id = state.core.focused_output();
    let second_id = add_removable_output(&mut state); // DP-2 at x=320, y=0, 160x100
    let mut cap = connect(&mut display, &mut state);
    let qh = cap.queue.handle();
    let out_mgr = cap.state.output_source_mgr.clone().expect("output mgr");
    let copy_mgr = cap.state.copy_mgr.clone().expect("copy mgr");
    let shm = cap.state.shm.clone().expect("shm");
    let wl_out2 = cap.state.outputs[1].clone();
    let src2 = out_mgr.create_source(&wl_out2, &qh, ());
    let slot2 = cap.state.alloc_session_slot();
    let sess2 = copy_mgr.create_session(
        &src2,
        ext_image_copy_capture_manager_v1::Options::PaintCursors,
        &qh,
        slot2,
    );
    cap.pump(&mut display, &mut state);

    // Per-output helpers isolate DP-2 capture from primary output.
    assert!(!state.has_active_output_image_copy_captures_for_output(primary_id));
    assert!(state.has_active_output_image_copy_captures_for_output(second_id));

    // Deliver initial frame on DP-2 so session starts clean.
    let (_f1, _p1, buf1) =
        create_shm_buffer(&shm, &qh, (160, 100), (wl_shm::Format::Argb8888, [0; 4]));
    let f1_slot = cap.state.alloc_frame_slot();
    let f1 = sess2.create_frame(&qh, f1_slot);
    f1.attach_buffer(&buf1);
    f1.capture();
    cap.pump(&mut display, &mut state);
    state.process_headless_captures();
    cap.pump(&mut display, &mut state);
    assert!(cap.state.frames[f1_slot].ready);
    f1.destroy();

    // Park frame 2 on DP-2.
    let f2_slot = cap.state.alloc_frame_slot();
    let f2 = sess2.create_frame(&qh, f2_slot);
    f2.attach_buffer(&buf1);
    f2.capture();
    cap.pump(&mut display, &mut state);
    let _ = state.take_needs_redraw();

    // Moving cursor on primary output (x=20, y=20) must NOT dirty DP-2 or set needs_redraw.
    state.apply_pointer_motion((20.0, 20.0).into(), 10);
    assert!(!state.has_due_image_copy_captures());
    assert!(!state.has_due_output_image_copy_captures_for_output(second_id));
    assert!(!state.take_needs_redraw());

    // Repeated sync_image_copy_cursors with no move/shape change must NOT dirty DP-2.
    state.sync_image_copy_cursors();
    assert!(!state.has_due_image_copy_captures());
    assert!(!state.take_needs_redraw());

    // Moving cursor INTO DP-2 (x=340, y=20) MUST dirty DP-2. (Crossing outputs changes
    // focused_output; staying on DP-2 below verifies pure motion preserves needs_redraw = false.)
    state.apply_pointer_motion((340.0, 20.0).into(), 20);
    assert!(state.has_due_output_image_copy_captures_for_output(second_id));
    assert!(!state.has_due_output_image_copy_captures_for_output(primary_id));
    let _ = state.take_needs_redraw();

    // Fulfill frame 2, park frame 3, then move WITHIN DP-2 (340,20 -> 360,25): MUST dirty DP-2
    // WITHOUT setting global needs_redraw (preserving DRM cursor-plane-only atomic moves!).
    state.process_headless_captures();
    cap.pump(&mut display, &mut state);
    assert!(cap.state.frames[f2_slot].ready);
    f2.destroy();
    let f3_slot = cap.state.alloc_frame_slot();
    let f3 = sess2.create_frame(&qh, f3_slot);
    f3.attach_buffer(&buf1);
    f3.capture();
    cap.pump(&mut display, &mut state);
    let _ = state.take_needs_redraw();
    assert!(!state.has_due_image_copy_captures());

    state.apply_pointer_motion((360.0, 25.0).into(), 25);
    assert!(state.has_due_output_image_copy_captures_for_output(second_id));
    assert!(!state.take_needs_redraw());

    // Fulfill frame 3, park frame 4, then leave DP-2: leaving MUST dirty DP-2 once so no
    // frozen cursor ghost remains!
    state.process_headless_captures();
    cap.pump(&mut display, &mut state);
    assert!(cap.state.frames[f3_slot].ready);
    f3.destroy();
    let f4_slot = cap.state.alloc_frame_slot();
    let f4 = sess2.create_frame(&qh, f4_slot);
    f4.attach_buffer(&buf1);
    f4.capture();
    cap.pump(&mut display, &mut state);
    let _ = state.take_needs_redraw();
    assert!(!state.has_due_image_copy_captures());

    state.apply_pointer_motion((20.0, 20.0).into(), 30);
    assert!(state.has_due_output_image_copy_captures_for_output(second_id));
    f4.destroy();
}

#[test]
fn nonblocking_image_copy_delivers_async_shm_and_aborts_on_lock() {
    let _gpu = crate::backend::scene::scene_gpu_guard();
    let (mut display, mut state) = init_test_compositor(128, 96);
    let ctx = VulkanHostContext::new().expect("VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");

    let mut cap = connect(&mut display, &mut state);
    let qh = cap.queue.handle();
    let out_mgr = cap.state.output_source_mgr.clone().expect("output mgr");
    let copy_mgr = cap.state.copy_mgr.clone().expect("copy mgr");
    let shm = cap.state.shm.clone().expect("shm");
    let wl_out = cap.state.outputs[0].clone();
    let src = out_mgr.create_source(&wl_out, &qh, ());
    let slot = cap.state.alloc_session_slot();
    let sess = copy_mgr.create_session(
        &src,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &qh,
        slot,
    );
    cap.pump(&mut display, &mut state);

    let (mut file1, _pool1, buf1) =
        create_shm_buffer(&shm, &qh, (128, 96), (wl_shm::Format::Xrgb8888, [0; 4]));
    let f1_slot = cap.state.alloc_frame_slot();
    let f1 = sess.create_frame(&qh, f1_slot);
    f1.attach_buffer(&buf1);
    f1.capture();
    cap.pump(&mut display, &mut state);

    let out_id = state.core.focused_output();
    state.process_image_copy_captures_nonblocking_for_output(
        &mut scene_host,
        &mut panel_host,
        Some(out_id),
        None,
        false,
        true,
    );
    assert!(state.image_capture.has_async_shm_in_flight());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while state.image_capture.has_async_shm_in_flight() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out draining async SHM image-copy frame"
        );
        state.poll_async_image_copy_captures(&mut scene_host, &panel_host);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    cap.pump(&mut display, &mut state);
    assert!(cap.state.frames[f1_slot].ready);
    assert!(cap.state.frames[f1_slot].failed.is_none());
    let px = read_shm_pixel(&mut file1, 128, 16, 16);
    assert_ne!(px, [0, 0, 0, 0]);
    f1.destroy();

    // Queue frame 2, then lock session while async SHM copy is in flight: must fail cleanly
    // with FailureReason::Unknown and write ZERO pixels.
    state.image_capture.mark_output_dirty("kylver-0");
    let (mut file2, _pool2, buf2) =
        create_shm_buffer(&shm, &qh, (128, 96), (wl_shm::Format::Xrgb8888, [0; 4]));
    let f2_slot = cap.state.alloc_frame_slot();
    let f2 = sess.create_frame(&qh, f2_slot);
    f2.attach_buffer(&buf2);
    f2.capture();
    cap.pump(&mut display, &mut state);

    state.process_image_copy_captures_nonblocking_for_output(
        &mut scene_host,
        &mut panel_host,
        Some(out_id),
        None,
        false,
        true,
    );
    assert!(state.image_capture.has_async_shm_in_flight());
    state.dispatch(kylver_core::Action::LockSession);
    let lock_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        state.poll_async_image_copy_captures(&mut scene_host, &panel_host);
        if scene_host.shm_capture_readback.in_flight_count() == 0 {
            break;
        }
        assert!(
            std::time::Instant::now() < lock_deadline,
            "timed out discarding orphaned async SHM slot while locked"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(!state.image_capture.has_async_shm_in_flight());
    assert_eq!(scene_host.shm_capture_readback.in_flight_count(), 0);
    cap.pump(&mut display, &mut state);
    assert_eq!(
        cap.state.frames[f2_slot].failed,
        Some(ext_image_copy_capture_frame_v1::FailureReason::Unknown)
    );
    assert!(!cap.state.frames[f2_slot].ready);
    assert_eq!(read_shm_pixel(&mut file2, 128, 16, 16), [0, 0, 0, 0]);
    f2.destroy();

    state.dispatch(kylver_core::Action::SessionUnlocked);
    state.image_capture.mark_output_dirty("kylver-0");
    let (mut file3, _pool3, buf3) =
        create_shm_buffer(&shm, &qh, (128, 96), (wl_shm::Format::Xrgb8888, [0; 4]));
    let f3_slot = cap.state.alloc_frame_slot();
    let f3 = sess.create_frame(&qh, f3_slot);
    f3.attach_buffer(&buf3);
    f3.capture();
    cap.pump(&mut display, &mut state);

    state.process_image_copy_captures_nonblocking_for_output(
        &mut scene_host,
        &mut panel_host,
        Some(out_id),
        None,
        false,
        true,
    );
    assert!(state.image_capture.has_async_shm_in_flight());
    let recover_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while state.image_capture.has_async_shm_in_flight()
        || scene_host.shm_capture_readback.in_flight_count() > 0
    {
        assert!(
            std::time::Instant::now() < recover_deadline,
            "timed out draining recovered async SHM frame after unlock"
        );
        state.poll_async_image_copy_captures(&mut scene_host, &panel_host);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    cap.pump(&mut display, &mut state);
    assert!(cap.state.frames[f3_slot].ready);
    assert!(cap.state.frames[f3_slot].failed.is_none());
    assert_ne!(read_shm_pixel(&mut file3, 128, 16, 16), [0, 0, 0, 0]);
    f3.destroy();
}

#[test]
fn nonblocking_image_copy_discards_stale_generation_after_immediate_unlock() {
    let _gpu = crate::backend::scene::scene_gpu_guard();
    let (mut display, mut state) = init_test_compositor(128, 96);
    let ctx = VulkanHostContext::new().expect("VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");

    let mut cap = connect(&mut display, &mut state);
    let qh = cap.queue.handle();
    let out_mgr = cap.state.output_source_mgr.clone().expect("output mgr");
    let copy_mgr = cap.state.copy_mgr.clone().expect("copy mgr");
    let shm = cap.state.shm.clone().expect("shm");
    let wl_out = cap.state.outputs[0].clone();
    let src = out_mgr.create_source(&wl_out, &qh, ());
    let slot = cap.state.alloc_session_slot();
    let sess = copy_mgr.create_session(
        &src,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &qh,
        slot,
    );
    cap.pump(&mut display, &mut state);

    let (mut file1, _pool1, buf1) =
        create_shm_buffer(&shm, &qh, (128, 96), (wl_shm::Format::Xrgb8888, [0; 4]));
    let f1_slot = cap.state.alloc_frame_slot();
    let f1 = sess.create_frame(&qh, f1_slot);
    f1.attach_buffer(&buf1);
    f1.capture();
    cap.pump(&mut display, &mut state);

    let out_id = state.core.focused_output();
    state.process_image_copy_captures_nonblocking_for_output(
        &mut scene_host,
        &mut panel_host,
        Some(out_id),
        None,
        false,
        true,
    );
    assert!(state.image_capture.has_async_shm_in_flight());
    state.dispatch(kylver_core::Action::LockSession);
    state.image_capture.abort_all_for_session_lock();
    state.dispatch(kylver_core::Action::SessionUnlocked);
    cap.pump(&mut display, &mut state);
    assert_eq!(
        cap.state.frames[f1_slot].failed,
        Some(ext_image_copy_capture_frame_v1::FailureReason::Unknown)
    );
    f1.destroy();
    cap.pump(&mut display, &mut state);
    assert!(scene_host.shm_capture_readback.in_flight_count() > 0);

    state.image_capture.mark_output_dirty("kylver-0");
    let (mut file2, _pool2, buf2) =
        create_shm_buffer(&shm, &qh, (128, 96), (wl_shm::Format::Xrgb8888, [0; 4]));
    let f2_slot = cap.state.alloc_frame_slot();
    let f2 = sess.create_frame(&qh, f2_slot);
    f2.attach_buffer(&buf2);
    f2.capture();
    cap.pump(&mut display, &mut state);

    state.process_image_copy_captures_nonblocking_for_output(
        &mut scene_host,
        &mut panel_host,
        Some(out_id),
        None,
        false,
        true,
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while state.image_capture.has_async_shm_in_flight()
        || scene_host.shm_capture_readback.in_flight_count() > 0
    {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out draining stale + recovered async SHM slots"
        );
        state.poll_async_image_copy_captures(&mut scene_host, &panel_host);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    cap.pump(&mut display, &mut state);
    assert_eq!(read_shm_pixel(&mut file1, 128, 16, 16), [0, 0, 0, 0]);
    assert!(cap.state.frames[f2_slot].ready);
    assert!(cap.state.frames[f2_slot].failed.is_none());
    assert_ne!(read_shm_pixel(&mut file2, 128, 16, 16), [0, 0, 0, 0]);
    f2.destroy();
}

#[test]
fn output_capture_helpers_ignore_cursor_only_sessions() {
    let (mut display, mut state) = init_test_compositor(128, 96);
    let mut cap = connect(&mut display, &mut state);
    let qh = cap.queue.handle();
    let out_mgr = cap.state.output_source_mgr.clone().expect("output mgr");
    let copy_mgr = cap.state.copy_mgr.clone().expect("copy mgr");
    let ptr = cap.state.pointer.clone().expect("wl_pointer");
    let shm = cap.state.shm.clone().expect("wl_shm");
    let wl_out = cap.state.outputs[0].clone();
    let src = out_mgr.create_source(&wl_out, &qh, ());
    let cur_slot = cap.state.alloc_cursor_slot();
    let cur_sess = copy_mgr.create_pointer_cursor_session(&src, &ptr, &qh, cur_slot);
    let inner_slot = cap.state.alloc_session_slot();
    let inner_sess = cur_sess.get_capture_session(&qh, inner_slot);
    cap.pump(&mut display, &mut state);

    let (w, h) = cap.state.sessions[inner_slot].sizes[0];
    let (_file, _pool, buf) =
        create_shm_buffer(&shm, &qh, (w, h), (wl_shm::Format::Argb8888, [0; 4]));
    let f_slot = cap.state.alloc_frame_slot();
    let frame = inner_sess.create_frame(&qh, f_slot);
    frame.attach_buffer(&buf);
    frame.capture();
    cap.pump(&mut display, &mut state);

    let out_id = state.core.focused_output();
    assert!(!state.has_active_output_image_copy_captures_for_output(out_id));
    assert!(!state.has_due_output_image_copy_captures_for_output(out_id));
    frame.destroy();
}

#[test]
fn cursor_move_marks_only_paint_cursor_sessions_with_subrect_damage() {
    let (mut display, mut state) = init_test_compositor(320, 240);
    let mut cap = connect(&mut display, &mut state);
    let qh = cap.queue.handle();
    let out_mgr = cap.state.output_source_mgr.clone().expect("output mgr");
    let copy_mgr = cap.state.copy_mgr.clone().expect("copy mgr");
    let shm = cap.state.shm.clone().expect("shm");
    let wl_out = cap.state.outputs[0].clone();
    let src = out_mgr.create_source(&wl_out, &qh, ());

    let s_no_cur = cap.state.alloc_session_slot();
    let no_cur = copy_mgr.create_session(
        &src,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &qh,
        s_no_cur,
    );
    let s_with_cur = cap.state.alloc_session_slot();
    let with_cur = copy_mgr.create_session(
        &src,
        ext_image_copy_capture_manager_v1::Options::PaintCursors,
        &qh,
        s_with_cur,
    );
    cap.pump(&mut display, &mut state);

    let (_f1, _p1, b1) =
        create_shm_buffer(&shm, &qh, (320, 240), (wl_shm::Format::Argb8888, [0; 4]));
    let (_f2, _p2, b2) =
        create_shm_buffer(&shm, &qh, (320, 240), (wl_shm::Format::Argb8888, [0; 4]));
    let f1_slot = cap.state.alloc_frame_slot();
    let f1 = no_cur.create_frame(&qh, f1_slot);
    f1.attach_buffer(&b1);
    f1.capture();
    let f2_slot = cap.state.alloc_frame_slot();
    let f2 = with_cur.create_frame(&qh, f2_slot);
    f2.attach_buffer(&b2);
    f2.capture();
    cap.pump(&mut display, &mut state);
    state.process_headless_captures();
    cap.pump(&mut display, &mut state);
    assert!(cap.state.frames[f1_slot].ready);
    assert!(cap.state.frames[f2_slot].ready);
    f1.destroy();
    f2.destroy();
    cap.pump(&mut display, &mut state);

    state.apply_pointer_motion((40.0, 40.0).into(), 10);
    state.sync_image_copy_cursors();
    for s in state.image_capture.sessions.values_mut() {
        s.damage = SessionDamage::None;
    }

    state.apply_pointer_motion((180.0, 120.0).into(), 20);
    state.sync_image_copy_cursors();

    let no_cur_sess = state
        .image_capture
        .sessions
        .values()
        .find(|s| !s.paint_cursors())
        .expect("no-cursor session");
    assert!(no_cur_sess.damage.is_empty());

    let with_cur_sess = state
        .image_capture
        .sessions
        .values()
        .find(|s| s.paint_cursors())
        .expect("paint-cursor session");
    match &with_cur_sess.damage {
        SessionDamage::Rects(rects) => {
            assert_eq!(
                rects.len(),
                2,
                "expected old and new cursor rects: {rects:?}"
            );
        }
        other => panic!("expected bounded sub-rect cursor damage, got {other:?}"),
    }
}

#[test]
fn multi_session_slow_and_fast_emit_independent_damage_and_headless_commit_marks_full() {
    let (mut display, mut state) = init_test_compositor(320, 240);
    let mut cap = connect(&mut display, &mut state);
    let qh = cap.queue.handle();
    let out_mgr = cap.state.output_source_mgr.clone().expect("output mgr");
    let copy_mgr = cap.state.copy_mgr.clone().expect("copy mgr");
    let shm = cap.state.shm.clone().expect("shm");
    let wl_out = cap.state.outputs[0].clone();
    let src = out_mgr.create_source(&wl_out, &qh, ());

    let fast_s_slot = cap.state.alloc_session_slot();
    let fast_sess = copy_mgr.create_session(
        &src,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &qh,
        fast_s_slot,
    );
    let slow_s_slot = cap.state.alloc_session_slot();
    let slow_sess = copy_mgr.create_session(
        &src,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &qh,
        slow_s_slot,
    );
    cap.pump(&mut display, &mut state);

    let (_ff1, _pf1, bf1) =
        create_shm_buffer(&shm, &qh, (320, 240), (wl_shm::Format::Argb8888, [0; 4]));
    let (_fs1, _ps1, bs1) =
        create_shm_buffer(&shm, &qh, (320, 240), (wl_shm::Format::Argb8888, [0; 4]));
    let ff1_slot = cap.state.alloc_frame_slot();
    let ff1 = fast_sess.create_frame(&qh, ff1_slot);
    ff1.attach_buffer(&bf1);
    ff1.capture();
    let fs1_slot = cap.state.alloc_frame_slot();
    let fs1 = slow_sess.create_frame(&qh, fs1_slot);
    fs1.attach_buffer(&bs1);
    fs1.capture();
    cap.pump(&mut display, &mut state);
    state.process_headless_captures();
    cap.pump(&mut display, &mut state);
    ff1.destroy();
    fs1.destroy();
    cap.pump(&mut display, &mut state);

    let r1 = kylver_gpu::PhysicalRect::new(10, 10, 20, 20);
    let r2 = kylver_gpu::PhysicalRect::new(180, 140, 30, 30);
    state
        .image_capture
        .mark_output_damage_rects("kylver-0", &[r1]);

    let ff2_slot = cap.state.alloc_frame_slot();
    let ff2 = fast_sess.create_frame(&qh, ff2_slot);
    ff2.attach_buffer(&bf1);
    ff2.capture();
    cap.pump(&mut display, &mut state);
    state.process_headless_captures();
    cap.pump(&mut display, &mut state);
    assert_eq!(cap.state.frames[ff2_slot].damages, vec![(10, 10, 20, 20)]);
    ff2.destroy();

    state
        .image_capture
        .mark_output_damage_rects("kylver-0", &[r2]);
    let fs2_slot = cap.state.alloc_frame_slot();
    let fs2 = slow_sess.create_frame(&qh, fs2_slot);
    fs2.attach_buffer(&bs1);
    fs2.capture();
    cap.pump(&mut display, &mut state);
    state.process_headless_captures();
    cap.pump(&mut display, &mut state);
    let slow_damages = &cap.state.frames[fs2_slot].damages;
    assert_eq!(slow_damages.len(), 2);
    assert!(slow_damages.contains(&(10, 10, 20, 20)));
    assert!(slow_damages.contains(&(180, 140, 30, 30)));
    fs2.destroy();

    // Headless (`!track_renderer_buffers`) commit marks full damage conservatively.
    let mut win = TestWindow::open(&mut display, &mut state, "headless-win");
    let win_qh = win.app.queue.handle();
    let win_shm = win.app.state.shm.clone().expect("win shm");
    let (_wf, _wp, wb) = create_shm_buffer(
        &win_shm,
        &win_qh,
        (64, 64),
        (wl_shm::Format::Argb8888, [255; 4]),
    );
    win.surf.attach(Some(&wb), 0, 0);
    win.surf.damage_buffer(4, 4, 8, 8);
    win.surf.commit();
    win.app.pump(&mut display, &mut state);
    assert!(
        state
            .image_capture
            .sessions
            .values()
            .all(|s| s.damage.is_full())
    );
    win.close(&mut display, &mut state);
}

#[test]
fn mid_flight_async_shm_gpu_lost_and_session_lock_restore_session_damage() {
    let (mut display, mut state) = init_test_compositor(128, 96);
    let mut cap = connect(&mut display, &mut state);
    let qh = cap.queue.handle();
    let out_mgr = cap.state.output_source_mgr.clone().expect("output mgr");
    let copy_mgr = cap.state.copy_mgr.clone().expect("copy mgr");
    let shm = cap.state.shm.clone().expect("shm");
    let wl_out = cap.state.outputs[0].clone();
    let src = out_mgr.create_source(&wl_out, &qh, ());
    let sess_slot = cap.state.alloc_session_slot();
    let sess = copy_mgr.create_session(
        &src,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &qh,
        sess_slot,
    );
    let (_file, _pool, buf) =
        create_shm_buffer(&shm, &qh, (128, 96), (wl_shm::Format::Argb8888, [0; 4]));
    let f_slot = cap.state.alloc_frame_slot();
    let frame = sess.create_frame(&qh, f_slot);
    frame.attach_buffer(&buf);
    frame.capture();
    cap.pump(&mut display, &mut state);

    let (&session_id, _) = state.image_capture.sessions.iter().next().expect("session");
    let (&frame_id, pending_frame) = state.image_capture.frames.iter().next().expect("frame");
    let frame_res = pending_frame.resource.clone();
    let server_buf = pending_frame.attached_buffer.clone().expect("buffer");
    let prior = SessionDamage::Rects(vec![kylver_gpu::PhysicalRect::new(4, 5, 16, 12)]);
    let mid_flight = kylver_gpu::PhysicalRect::new(64, 32, 10, 10);
    if let Some(s) = state.image_capture.sessions.get_mut(&session_id) {
        s.has_delivered_frame = true;
        s.damage = SessionDamage::Rects(vec![mid_flight]);
    }
    state
        .image_capture
        .pending_async_shm
        .push_back(PendingAsyncShmFrame {
            generation: 1,
            resource: frame_res.clone(),
            session_id,
            buffer: server_buf,
            output_id: state.core.focused_output(),
            size: (128, 96),
            is_hdr: false,
            transform: smithay::reexports::wayland_server::protocol::wl_output::Transform::Normal,
            timestamp: Duration::from_millis(1),
            submitted_damage: prior.clone(),
            damage_rects: vec![kylver_gpu::PhysicalRect::new(4, 5, 16, 12)],
        });
    state.image_capture.fail_pending_async_shm_for_gpu_lost();
    let restored = &state
        .image_capture
        .sessions
        .get(&session_id)
        .expect("session")
        .damage;
    match restored {
        SessionDamage::Rects(rects) => {
            assert!(rects.contains(&kylver_gpu::PhysicalRect::new(4, 5, 16, 12)));
            assert!(rects.contains(&mid_flight));
        }
        other => panic!("expected merged restored damage after GPU_LOST, got {other:?}"),
    }

    if let Some(s) = state.image_capture.sessions.get_mut(&session_id) {
        s.damage = SessionDamage::None;
    }
    if let Some(f) = state.image_capture.frames.get_mut(&frame_id) {
        f.waiting_on_dst_fence = true;
        f.submitted_damage = prior;
    }
    state.image_capture.abort_all_for_session_lock();
    assert!(
        state
            .image_capture
            .sessions
            .get(&session_id)
            .is_some_and(|s| !s.damage.is_empty())
    );
    frame.destroy();
}

#[test]
fn post_commit_buffer_handler_projects_damage_rects_when_tracking_enabled() {
    let (mut display, mut state) = init_test_compositor(320, 240);
    state.track_renderer_buffers = true;
    let mut win = TestWindow::open(&mut display, &mut state, "tracked-win");
    let win_qh = win.app.queue.handle();
    let win_shm = win.app.state.shm.clone().expect("win shm");
    let (_wf, _wp, wb) = create_shm_buffer(
        &win_shm,
        &win_qh,
        (100, 80),
        (wl_shm::Format::Argb8888, [255; 4]),
    );

    win.surf.attach(Some(&wb), 0, 0);
    win.surf.damage_buffer(0, 0, 100, 80);
    win.surf.commit();
    win.app.pump(&mut display, &mut state);

    let mut cap = connect(&mut display, &mut state);
    let cap_qh = cap.queue.handle();
    let out_mgr = cap.state.output_source_mgr.clone().expect("output mgr");
    let copy_mgr = cap.state.copy_mgr.clone().expect("copy mgr");
    let wl_out = cap.state.outputs[0].clone();
    let src = out_mgr.create_source(&wl_out, &cap_qh, ());
    let sess_slot = cap.state.alloc_session_slot();
    let _sess = copy_mgr.create_session(
        &src,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &cap_qh,
        sess_slot,
    );
    cap.pump(&mut display, &mut state);

    // First commit primes `LastCaptureSurfaceCommit`.
    win.surf.attach(Some(&wb), 0, 0);
    win.surf.damage_buffer(0, 0, 100, 80);
    win.surf.commit();
    win.app.pump(&mut display, &mut state);
    for s in state.image_capture.sessions.values_mut() {
        s.has_delivered_frame = true;
        s.damage = SessionDamage::None;
    }

    // Second commit should emit bounded projected sub-rect damage instead of Full.
    win.surf.attach(Some(&wb), 0, 0);
    win.surf.damage_buffer(10, 12, 20, 24);
    win.surf.commit();
    win.app.pump(&mut display, &mut state);
    let sess = state
        .image_capture
        .sessions
        .values()
        .next()
        .expect("session");
    match &sess.damage {
        SessionDamage::Rects(rects) => {
            assert!(!rects.is_empty());
            assert!(rects[0].width < 320 && rects[0].height < 240);
        }
        other => panic!("expected projected sub-rect commit damage, got {other:?}"),
    }
    win.close(&mut display, &mut state);
}
