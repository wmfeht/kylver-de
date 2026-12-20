// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn overlapping_windows((display, state): TestServer<'_>) -> ConnectedTestClient {
    // 1. Connect an app client and create two overlapping floating xdg_toplevel windows:
    //    - Window A ("target-green"): bright GREEN wl_shm buffer (100x80) at (20, 20)
    //    - Window B ("sibling-blue"): bright BLUE wl_shm buffer (100x80) overlapping at (20, 20)
    let mut app = connect(display, state);
    let app_qh = app.queue.handle();
    let app_comp = app.state.compositor.clone().expect("wl_compositor");
    let app_wm = app.state.wm_base.clone().expect("xdg_wm_base");
    let app_shm = app.state.shm.clone().expect("wl_shm");

    let surf_a = app_comp.create_surface(&app_qh, ());
    let xdg_a = app_wm.get_xdg_surface(&surf_a, &app_qh, ());
    let tl_a = xdg_a.get_toplevel(&app_qh, ());
    tl_a.set_title("target-green".to_owned());
    surf_a.commit();
    app.pump(display, state);

    // LE ARGB8888 for pure green (R=0, G=240, B=0, A=255) -> [B=0, G=240, R=0, A=255].
    let (_f_a, _p_a, buf_a) = create_shm_buffer(
        &app_shm,
        &app_qh,
        (100, 80),
        (wl_shm::Format::Argb8888, [0, 240, 0, 255]),
    );
    surf_a.attach(Some(&buf_a), 0, 0);
    surf_a.damage_buffer(0, 0, 100, 80);
    surf_a.commit();
    app.pump(display, state);

    let win_a = *state.windows.keys().next().expect("window A registered");
    state.dispatch(Action::SetFloatingRect {
        id: win_a,
        rect: Rect::new(20.0, 20.0, 100.0, 80.0),
    });

    let surf_b = app_comp.create_surface(&app_qh, ());
    let xdg_b = app_wm.get_xdg_surface(&surf_b, &app_qh, ());
    let tl_b = xdg_b.get_toplevel(&app_qh, ());
    tl_b.set_title("sibling-blue".to_owned());
    surf_b.commit();
    app.pump(display, state);

    // LE ARGB8888 for pure blue (R=0, G=0, B=245, A=255) -> [B=245, G=0, R=0, A=255].
    let (_f_b, _p_b, buf_b) = create_shm_buffer(
        &app_shm,
        &app_qh,
        (100, 80),
        (wl_shm::Format::Argb8888, [245, 0, 0, 255]),
    );
    surf_b.attach(Some(&buf_b), 0, 0);
    surf_b.damage_buffer(0, 0, 100, 80);
    surf_b.commit();
    app.pump(display, state);

    let win_b = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != win_a)
        .expect("window B registered");
    // Place sibling Window B directly ON TOP of Window A and focus it!
    state.dispatch(Action::SetFloatingRect {
        id: win_b,
        rect: Rect::new(20.0, 20.0, 100.0, 80.0),
    });
    state.dispatch(Action::FocusWindow { id: win_b });

    settle(state);
    app
}

fn paint_red_panel(
    shell_panel: &kylver_protocol::wayland::client::kylver_shell_panel_v1::KylverShellPanelV1,
) -> ShmRingWriter {
    fn red_panel_view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().fill(Color {
            r: 0.96,
            g: 0.04,
            b: 0.04,
            a: 1.0,
        })
    }
    let mut rt = Runtime::new((), red_panel_view, (140.0, 110.0), Env::new(true, 1.0));
    rt.set_font_smoothing(FontSmoothing::Off);
    let _ = rt.frame(0.0);
    let ring_layout = RingLayout::new(1024, rune::text::ATLAS_SIZE, 256).expect("ring layout");
    let writer = ShmRingWriter::create("red-cover-panel", ring_layout).expect("ring writer");
    let inst_bytes: &[u8] = bytemuck::cast_slice(rt.instances.as_slice());
    let inst_count = writer
        .write_slot_instances(0, inst_bytes)
        .expect("write instances");
    let ring_fd = writer.try_clone_fd().expect("clone ring fd");
    shell_panel.attach_ring(
        ring_fd.as_fd(),
        u32::try_from(writer.byte_size()).expect("ring byte_size"),
    );
    let commit = FrameCommitMeta {
        slot_idx: 0,
        frame_seq: 1,
        instance_count: inst_count,
        atlas_dirty_y_start: 0,
        atlas_dirty_y_end: 0,
        atlas_width: rune::text::ATLAS_SIZE,
        atlas_height: 1,
        glass: PanelGlassSpec {
            blur_px: 0,
            opacity_u8: 255,
        },
        wants_next_frame: false,
    };
    shell_panel.commit_frame(
        commit.slot_idx,
        commit.frame_seq,
        commit.instance_count,
        commit.atlas_dirty_y_start,
        commit.atlas_dirty_y_end,
        commit.atlas_width,
        commit.atlas_height,
        commit.glass.blur_px,
        u32::from(commit.glass.opacity_u8),
        u32::from(commit.wants_next_frame),
    );
    writer
}

pub(super) fn mount_red_panel(
    (display, state): TestServer<'_>,
) -> (ConnectedTestClient, ShmRingWriter) {
    // 2. Mount a bright RED kylver-shell overlay panel directly covering (10, 10, 140, 110)!
    let mut shell =
        ConnectedTestClient::connect(display, state, Arc::new(ClientState::trusted_shell()));
    let shell_qh = shell.queue.handle();
    let shell_surf = shell
        .state
        .compositor
        .clone()
        .expect("shell wl_compositor")
        .create_surface(&shell_qh, ());
    let shell_panel = shell
        .state
        .shell_mgr
        .clone()
        .expect("kylver_shell_manager_v1")
        .create_panel(
            &shell_surf,
            None,
            PanelRole::Panel,
            PanelLayer::Overlay,
            "red-cover-panel".to_owned(),
            &shell_qh,
            (),
        );
    shell_panel.set_geometry(10, 10, 140, 110);
    shell_panel.set_visible(1);

    let writer = paint_red_panel(&shell_panel);
    shell.pump(display, state);
    (shell, writer)
}

pub(super) fn capture_green_window(
    (display, state): TestServer<'_>,
) -> (ConnectedTestClient, Session, wl_shm::WlShm) {
    // 3. Connect a privileged capturer client, bind ext_foreign_toplevel_list_v1 +
    //    ext_foreign_toplevel_image_capture_source_manager_v1 + ext_image_copy_capture_manager_v1,
    //    and capture ONLY Window A ("target-green") through real Stage B wgpu (`llvmpipe`)!
    let mut capturer = connect(display, state);
    let cap_qh = capturer.queue.handle();
    let tl_handle_a = capturer
        .state
        .foreign_handles
        .iter()
        .find(|r| r.title == "target-green")
        .and_then(|r| r.handle.clone())
        .expect("foreign toplevel handle for Window A");
    let tl_src_mgr = capturer
        .state
        .toplevel_source_mgr
        .clone()
        .expect("ext_foreign_toplevel_image_capture_source_manager_v1");
    let copy_mgr = capturer
        .state
        .copy_mgr
        .clone()
        .expect("ext_image_copy_capture_manager_v1");
    let cap_shm = capturer.state.shm.clone().expect("wl_shm");

    let source_a = tl_src_mgr.create_source(&tl_handle_a, &cap_qh, ());
    let sess_slot = capturer.state.alloc_session_slot();
    let session = copy_mgr.create_session(
        &source_a,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &cap_qh,
        sess_slot,
    );
    capturer.pump(display, state);
    assert_eq!(capturer.state.sessions[sess_slot].sizes, vec![(100, 80)]);
    (capturer, session, cap_shm)
}

pub(super) fn check_window_eviction((display, state): TestServer<'_>) {
    let mut window = TestWindow::open(display, state, "evict-me");
    let mut watcher = connect(display, state);
    let w_qh = watcher.queue.handle();
    let handle = watcher
        .state
        .foreign_handles
        .iter()
        .find(|r| r.title == "evict-me")
        .and_then(|r| r.handle.clone())
        .expect("handle");
    let tl_src = watcher
        .state
        .toplevel_source_mgr
        .clone()
        .expect("tl_src_mgr")
        .create_source(&handle, &w_qh, ());
    let w_mgr = watcher.state.copy_mgr.clone().expect("copy_mgr");
    let w_ptr = watcher.state.pointer.clone().expect("wl_pointer");
    let ts_slot = watcher.state.alloc_session_slot();
    let _ts = w_mgr.create_session(
        &tl_src,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &w_qh,
        ts_slot,
    );
    let cs_slot = watcher.state.alloc_cursor_slot();
    let _cs = w_mgr.create_pointer_cursor_session(&tl_src, &w_ptr, &w_qh, cs_slot);
    watcher.pump(display, state);

    assert!(!watcher.state.sessions[ts_slot].stopped);
    assert_eq!(state.image_capture.sessions.len(), 1);
    assert_eq!(state.image_capture.cursor_sessions.len(), 1);
    window.close(display, state);
    watcher.pump(display, state);
    assert!(watcher.state.sessions[ts_slot].stopped);
    assert_eq!(state.image_capture.sessions.len(), 0);
    assert_eq!(state.image_capture.cursor_sessions.len(), 0);
}

pub(super) fn off_workspace_window((display, state): TestServer<'_>) -> (TestWindow, WindowId) {
    let mut window = TestWindow::open(display, state, "off-ws-green");
    let app = &mut window.app;
    let surf = &window.surf;
    let a_qh = app.queue.handle();
    let app_shm = app.state.shm.clone().expect("wl_shm");
    let (_f, _p, win_buf) = create_shm_buffer(
        &app_shm,
        &a_qh,
        (120, 90),
        (wl_shm::Format::Argb8888, [0, 235, 0, 255]),
    );
    surf.attach(Some(&win_buf), 0, 0);
    surf.damage_buffer(0, 0, 120, 90);
    surf.commit();
    app.pump(display, state);

    let win_id = *state.windows.keys().next().expect("window id");
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(20.0, 20.0, 120.0, 90.0),
    });
    settle(state);

    // Switch away to workspace 2 so Window A is off-workspace (and hidden in visual_pose).
    state.dispatch(Action::SwitchWorkspace(2));
    settle(state);

    (window, win_id)
}

pub(super) fn check_overview_pose(state: &mut KylverState, win_id: WindowId) {
    // Also switch back to workspace 1 and toggle Overview (shrunk visual scale) ->
    // isolated toplevel capture must STILL keep full (120, 90) dimensions!
    state.dispatch(Action::SwitchWorkspace(1));
    state.dispatch(Action::ToggleOverview);
    settle(state);
    let geom = resolve_target_geometry(state, &CaptureSourceTarget::Toplevel(win_id))
        .expect("resolved geometry in overview");
    assert_eq!(
        (geom.crop.width, geom.crop.height),
        (120, 90),
        "overview-scaled window must still resolve full unscaled desired_pose dimensions"
    );
}

pub(super) fn commit_visible_panel((display, state): TestServer<'_>) -> ConnectedTestClient {
    // Mount & commit a visible non-capture-UI `kylver-shell` panel -> must wake the parked
    // frame even though the parent session resource was already destroyed!
    let mut shell =
        ConnectedTestClient::connect(display, state, Arc::new(ClientState::trusted_shell()));
    let s_qh = shell.queue.handle();
    let panel_surf = shell
        .state
        .compositor
        .clone()
        .expect("comp")
        .create_surface(&s_qh, ());
    let panel = shell
        .state
        .shell_mgr
        .clone()
        .expect("shell_mgr")
        .create_panel(
            &panel_surf,
            None,
            PanelRole::Bar,
            PanelLayer::Top,
            "status-bar".to_owned(),
            &s_qh,
            (),
        );
    panel.set_geometry(0, 0, 160, 24);
    panel.set_visible(1);
    panel.commit_frame(0, 1, 0, 0, 0, 2048, 1, 0, 255, 0);
    shell.pump(display, state);
    shell
}
