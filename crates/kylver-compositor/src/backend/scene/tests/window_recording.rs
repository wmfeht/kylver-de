// SPDX-License-Identifier: MIT

use std::{fs::File, io::Write as _, os::fd::AsFd as _, sync::mpsc::Receiver};

use kylver_core::{Action, Rect, Size, WindowId};
use kylver_protocol::ipc::{CaptureAction, CaptureAudioMode, CaptureTarget, OutputSummary};

use super::*;
use crate::ssd_input::floating_window_ssd_insets;

struct ColoredWindow {
    id: WindowId,
    _toplevel: XdgToplevel,
    _xdg: XdgSurface,
    _surface: WlSurface,
    _buffer: ClientWlBuffer,
    _pool: ClientWlShmPool,
    _file: File,
}

fn map_colored_window(
    server: (&mut Display<KylverState>, &mut KylverState),
    app_conn: &Connection,
    app_qh: &QueueHandle<BasicXdgShmClient>,
    app_state: (&mut EventQueue<BasicXdgShmClient>, &mut BasicXdgShmClient),
    (title, argb_pixel, size): (&str, [u8; 4], (i32, i32)),
) -> ColoredWindow {
    let (display, state) = server;
    let (app_queue, app) = app_state;
    let comp = app.compositor.clone().expect("wl_compositor");
    let wm = app.wm_base.clone().expect("xdg_wm_base");
    let shm = app.shm.clone().expect("wl_shm");

    let surface = comp.create_surface(app_qh, ());
    let xdg = wm.get_xdg_surface(&surface, app_qh, ());
    let toplevel = xdg.get_toplevel(app_qh, ());
    toplevel.set_title(title.to_owned());
    surface.commit();
    pump_xdg(display, state, app_conn, app_queue, app);

    let (file, pool, buffer) = create_solid_shm_buffer(&shm, app_qh, size, argb_pixel);
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, size.0, size.1);
    surface.commit();
    pump_xdg(display, state, app_conn, app_queue, app);

    let id = *state
        .windows
        .keys()
        .find(|&&id| state.core.window(id).is_some_and(|w| w.title == title))
        .expect("mapped window id");
    ColoredWindow {
        id,
        _toplevel: toplevel,
        _xdg: xdg,
        _surface: surface,
        _buffer: buffer,
        _pool: pool,
        _file: file,
    }
}

fn pump_xdg(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    queue: &mut EventQueue<BasicXdgShmClient>,
    client: &mut BasicXdgShmClient,
) {
    for _ in 0..4 {
        let _ = conn.flush();
        display.dispatch_clients(state).expect("dispatch clients");
        display.flush_clients().expect("flush clients");
        if let Some(guard) = conn.prepare_read() {
            let _ = guard.read();
        }
        queue.dispatch_pending(client).expect("dispatch pending");
    }
}

fn create_solid_shm_buffer(
    shm: &ClientWlShm,
    qh: &QueueHandle<BasicXdgShmClient>,
    (w, h): (i32, i32),
    bgra: [u8; 4],
) -> (File, ClientWlShmPool, ClientWlBuffer) {
    let stride = w * 4;
    let byte_len = (stride * h) as usize;
    let mut data = Vec::with_capacity(byte_len);
    for _ in 0..(w * h) {
        data.extend_from_slice(&bgra);
    }
    let mut file = tempfile::tempfile().expect("shm tempfile");
    file.write_all(&data).expect("write shm bytes");
    file.flush().expect("flush shm bytes");
    let pool = shm.create_pool(file.as_fd(), byte_len as i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        w,
        h,
        stride,
        wayland_client::protocol::wl_shm::Format::Argb8888,
        qh,
        (),
    );
    (file, pool, buffer)
}

fn wait_for_recorded_frame(
    hosts: (&mut StageBSceneHost, &mut KylverState, &mut MemfdPanelHost),
    rx: &Receiver<Vec<u8>>,
) -> Vec<u8> {
    let (scene_host, state, panel_host) = hosts;
    state.capture.make_recording_due_for_test();
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        state.process_wgpu_captures(scene_host, panel_host, None, false);
        if let Ok(frame) = rx.try_recv() {
            return frame;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for async wgpu window recording frame");
}

fn assert_center_is_pure_green(frame: &[u8], (w, h): (u32, u32), label: &str) {
    assert_eq!(
        frame.len(),
        (w * h * 4) as usize,
        "{label}: frame byte len mismatch"
    );
    let x = w / 2;
    let y = (h * 3) / 4;
    let idx = ((y * w + x) * 4) as usize;
    let px = [frame[idx], frame[idx + 1], frame[idx + 2], frame[idx + 3]];
    assert!(
        px[1] > 200 && px[0] < 40 && px[2] < 40 && px[3] == 255,
        "{label}: expected pure GREEN window pixel at ({x}, {y}) in {w}x{h} frame, got RGBA={px:?}"
    );
}

#[test]
fn window_video_recording_captures_hidpi_moved_and_secondary_output_windows() {
    let _gpu = scene_gpu_guard();
    let mut display: Display<KylverState> = Display::new().expect("display");
    // Logical 240x160 primary output at 2x HiDPI (physical 480x320).
    let mut state = KylverState::new(
        display.handle(),
        "kylver-win-video-test".to_owned(),
        Size::new(240, 160),
        true,
        None,
        None,
        None,
    )
    .expect("state");
    state.headless_mode = true;
    let out1 = state.primary_output().expect("primary").id;
    let _ = state
        .reconfigure_output(
            out1,
            OutputSummary {
                name: "kylver-0".to_owned(),
                width: 480,
                height: 320,
                refresh_mhz: 60_000,
                scale_120: 240,
                x: 0,
                y: 0,
                enabled: true,
                ..OutputSummary::default()
            },
        )
        .expect("reconfigure primary output to 2x HiDPI");

    let (srv_sock, cli_sock) = UnixStream::pair().expect("socketpair");
    display
        .handle()
        .insert_client(srv_sock, Arc::new(ClientState::default()))
        .expect("insert app");
    let app_conn = Connection::from_socket(cli_sock).expect("conn");
    let mut app_queue = app_conn.new_event_queue::<BasicXdgShmClient>();
    let app_qh = app_queue.handle();
    let _reg = app_conn.display().get_registry(&app_qh, ());
    let mut app = BasicXdgShmClient::default();
    pump_xdg(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_queue,
        &mut app,
    );

    let win_a = map_colored_window(
        (&mut display, &mut state),
        &app_conn,
        &app_qh,
        (&mut app_queue, &mut app),
        ("target-green", [0, 240, 0, 255], (100, 80)),
    );
    let win_b = map_colored_window(
        (&mut display, &mut state),
        &app_conn,
        &app_qh,
        (&mut app_queue, &mut app),
        ("sibling-blue", [245, 0, 0, 255], (100, 80)),
    );
    let insets = floating_window_ssd_insets(
        &state,
        win_a.id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    let start_rect = insets.outer_rect(Rect::new(100.0, 50.0, 100.0, 80.0));
    state.dispatch(Action::SetFloatingRect {
        id: win_a.id,
        rect: start_rect,
    });
    state.dispatch(Action::SetFloatingRect {
        id: win_b.id,
        rect: start_rect,
    });
    state.dispatch(Action::FocusWindow { id: win_b.id });
    settle_springs(&mut state, 120);

    let ctx = VulkanHostContext::new().expect("VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");

    // 1. HiDPI 2x recording must capture physical-resolution pure GREEN pixels.
    let dir = tempfile::tempdir().expect("tempdir");
    let _ = state
        .execute_capture_action(CaptureAction::RecordStart {
            target: CaptureTarget::Window { id: win_a.id.0 },
            include_cursor: false,
            audio: CaptureAudioMode::None,
            fps: 60,
            save_path: Some(dir.path().join("hidpi.mp4").to_string_lossy().into_owned()),
        })
        .expect("start HiDPI window recording");
    let (_, _, rec_w, rec_h, _) = state
        .capture
        .active_recording_meta_for_test()
        .expect("recording meta");
    assert_eq!(rec_w, ((start_rect.width * 2.0).round() as u32) & !1);
    assert_eq!(rec_h, ((start_rect.height * 2.0).round() as u32) & !1);
    let rx = state.capture.replace_recording_frame_tx_for_test();
    let frame1 = wait_for_recorded_frame((&mut scene_host, &mut state, &mut panel_host), &rx);
    assert_center_is_pure_green(&frame1, (rec_w, rec_h), "HiDPI 2x initial window frame");

    // 2. Moving the window mid-recording must track its new position live.
    let moved_rect = insets.outer_rect(Rect::new(10.0, 50.0, 100.0, 80.0));
    state.dispatch(Action::SetFloatingRect {
        id: win_a.id,
        rect: moved_rect,
    });
    state.dispatch(Action::SetFloatingRect {
        id: win_b.id,
        rect: moved_rect,
    });
    settle_springs(&mut state, 120);
    let frame2 = wait_for_recorded_frame((&mut scene_host, &mut state, &mut panel_host), &rx);
    assert_center_is_pure_green(&frame2, (rec_w, rec_h), "HiDPI 2x moved window frame");
    let (_, updated_region, _, _, _) = state
        .capture
        .active_recording_meta_for_test()
        .expect("updated meta");
    assert_eq!(updated_region[0], moved_rect.x.round() as i32);
    let _ = state.execute_capture_action(CaptureAction::RecordStop);

    // 3. Secondary 1x monitor recording while primary output remains focused.
    let out2 = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 240,
        height: 160,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 240,
        y: 0,
        enabled: true,
        ..OutputSummary::default()
    });
    state.dispatch(Action::MoveWindowToOutput {
        window: win_a.id,
        output: out2,
    });
    let sec_rect = insets.outer_rect(Rect::new(260.0, 20.0, 100.0, 80.0));
    state.dispatch(Action::SetFloatingRect {
        id: win_a.id,
        rect: sec_rect,
    });
    state.dispatch(Action::FocusOutput { id: out1 });
    settle_springs(&mut state, 120);

    let _ = state
        .execute_capture_action(CaptureAction::RecordStart {
            target: CaptureTarget::Window { id: win_a.id.0 },
            include_cursor: false,
            audio: CaptureAudioMode::None,
            fps: 60,
            save_path: Some(dir.path().join("dp2.mp4").to_string_lossy().into_owned()),
        })
        .expect("start secondary monitor window recording");
    let (sec_oid, sec_region, sec_w, sec_h, _) = state
        .capture
        .active_recording_meta_for_test()
        .expect("secondary recording meta");
    assert_eq!(sec_oid, out2);
    assert_eq!(sec_region[0], (sec_rect.x - 240.0).round() as i32);
    let rx2 = state.capture.replace_recording_frame_tx_for_test();
    let frame3 = wait_for_recorded_frame((&mut scene_host, &mut state, &mut panel_host), &rx2);
    assert_center_is_pure_green(&frame3, (sec_w, sec_h), "secondary monitor window frame");
    let _ = state.execute_capture_action(CaptureAction::RecordStop);
}
