// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
use std::{io::Write as _, os::fd::AsFd as _, path::Path};

use kylver_core::{OutputCoreState, OutputInsets, reduce};
use kylver_tokens::ThemeStore;
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::protocol::wl_shm::Format as ShmFormat;

use super::*;

mod rapid_focus;
mod window_styles_chrome;

fn init_headless_host_pair() -> Option<(MemfdPanelHost, StageBSceneHost)> {
    let ctx = VulkanHostContext::new_headless_fallback().ok()?;
    let panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let scene = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    Some((panel_host, scene))
}

fn make_master_layout_state(display: &Display<KylverState>, name: &str) -> KylverState {
    make_master_layout_state_with_store(display, name, ThemeStore::load_from_paths(None, None))
}

fn make_bordered_master_layout_state(display: &Display<KylverState>, name: &str) -> KylverState {
    let store = ThemeStore::load_from_paths(None, None);
    let mut tokens = kylver_tokens::presets::catppuccin_mocha();
    tokens.window_styles.defaults.at_rest.border.thickness = 2.0;
    tokens.window_styles.defaults.focused.shadow =
        tokens.window_styles.defaults.at_rest.shadow.clone();
    let _ = store.replace(tokens);
    make_master_layout_state_with_store(display, name, store)
}

fn make_master_layout_state_with_store(
    display: &Display<KylverState>,
    name: &str,
    store: ThemeStore,
) -> KylverState {
    let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    KylverState::new_with_theme_store(
        display.handle(),
        name.to_owned(),
        Size::new(1280, 720),
        false,
        Some(&layouts_dir),
        None,
        Some("kylver.master"),
        store,
    )
    .expect("init KylverState")
}

fn step_16ms(state: &mut KylverState) -> bool {
    state.tick_animations_at(state.last_tick + Duration::from_millis(16))
}

fn settle_16ms(state: &mut KylverState, max_steps: usize) {
    for _ in 0..max_steps {
        if !step_16ms(state) {
            break;
        }
    }
}

struct DecoClientPair {
    _sc: smithay::reexports::wayland_server::Client,
    conn: Connection,
    queue: EventQueue<BasicXdgShmClient>,
    client: BasicXdgShmClient,
    s1: WlSurface,
    x1: XdgSurface,
    t1: XdgToplevel,
    _s2: WlSurface,
    _x2: XdgSurface,
    _t2: XdgToplevel,
}

fn spawn_two_deco_windows(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> (DecoClientPair, WindowId, WindowId) {
    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    let sc = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(client_sock).expect("connect client");
    let mut queue = conn.new_event_queue::<BasicXdgShmClient>();
    let qh = queue.handle();
    let mut client = BasicXdgShmClient::default();
    let _registry = conn.display().get_registry(&qh, ());
    pump_wayland_client((display, state), (&conn, &mut queue, &mut client), 6);

    let comp = client.compositor.clone().expect("wl_compositor");
    let wm = client.wm_base.clone().expect("xdg_wm_base");
    let s1 = comp.create_surface(&qh, ());
    let x1 = wm.get_xdg_surface(&s1, &qh, ());
    let t1 = x1.get_toplevel(&qh, ());
    s1.commit();
    pump_wayland_client((display, state), (&conn, &mut queue, &mut client), 6);

    let s2 = comp.create_surface(&qh, ());
    let x2 = wm.get_xdg_surface(&s2, &qh, ());
    let t2 = x2.get_toplevel(&qh, ());
    s2.commit();
    pump_wayland_client((display, state), (&conn, &mut queue, &mut client), 6);

    let mut ids: Vec<WindowId> = state.windows.keys().copied().collect();
    ids.sort();
    assert_eq!(ids.len(), 2);
    let (w1, w2) = (ids[0], ids[1]);
    assert_eq!(state.core.focused_window(), Some(w2));
    let pair = DecoClientPair {
        _sc: sc,
        conn,
        queue,
        client,
        s1,
        x1,
        t1,
        _s2: s2,
        _x2: x2,
        _t2: t2,
    };
    (pair, w1, w2)
}

fn verify_deco_fast_path_and_transient_routing(
    scene: &mut StageBSceneHost,
    state: &mut KylverState,
    ctx_and_gen: (&VulkanHostContext, u64),
    wins: (WindowId, WindowId),
) {
    let (ctx_ref, ctx_gen) = ctx_and_gen;
    let (w1, w2) = wins;
    let _ = scene.sync_window_decorations(ctx_ref, ctx_gen, state);
    let (u1, o1) = scene.window_decoration_surface_ids(w1);
    assert!(
        matches!(u1, Some(DecorationSurfaceId::NineSlicePatch(_)))
            || matches!(o1, Some(DecorationSurfaceId::NineSlicePatch(_))),
        "settled window must use shared NineSlicePatch cache: underlay={u1:?}, overlay={o1:?}"
    );

    let w2_rect = state.visual_pose(w2).expect("w2 pose").rect;
    let w2_cx = f64::from(w2_rect.x + w2_rect.width * 0.5);
    let w2_cy = f64::from(w2_rect.y + w2_rect.height * 0.5);
    let (runs_settled, renders_settled) = (
        scene.deco_sync_full_runs,
        scene.decoration_host.render_count(),
    );
    for i in 0..5 {
        state.apply_pointer_motion((w2_cx + f64::from(i) * 4.0, w2_cy).into(), 100 + i * 8);
        assert!(!step_16ms(state));
        assert!(!scene.sync_window_decorations(ctx_ref, ctx_gen, state));
    }
    assert_eq!(
        (
            scene.deco_sync_full_runs,
            scene.decoration_host.render_count()
        ),
        (runs_settled, renders_settled)
    );

    state.dispatch(Action::FocusWindow { id: w1 });
    // A long idle before dispatch must not consume the new glow fade.
    assert!(state.tick_animations_at(state.last_tick + Duration::from_millis(250)));
    assert!(state.ssd_engine.is_window_transitioning(w1, true));
    let patches_before = scene.decoration_host.patch_cache_len();
    let _ = scene.sync_window_decorations(ctx_ref, ctx_gen, state);
    assert_eq!(
        scene.window_decoration_surface_ids(w1),
        (
            Some(DecorationSurfaceId::WindowNineSlice {
                window_id: w1,
                pass_tag: 0
            }),
            Some(DecorationSurfaceId::WindowNineSlice {
                window_id: w1,
                pass_tag: 1
            }),
        )
    );
    assert_eq!(scene.decoration_host.patch_cache_len(), patches_before);
    let _ = state.take_needs_redraw();
    assert!(!state.tick_animations_at(state.last_tick + Duration::from_millis(90)));
    assert!(state.take_needs_redraw(), "present the final cached glow");
    assert!(!step_16ms(state));
    assert!(!state.take_needs_redraw());
}

#[test]
fn stage_b_sync_window_decorations_fast_path_skip_and_transient_nine_slice_routing() {
    let _gpu = scene_gpu_guard();
    let Some((panel_host, mut scene)) = init_headless_host_pair() else {
        return;
    };
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = make_bordered_master_layout_state(&display, "kylver-stage-b-deco-fastpath");
    let (mut pair, w1, w2) = spawn_two_deco_windows(&mut display, &mut state);

    settle_16ms(&mut state, 200);
    assert!(!state.decorations_dirty);
    let (ctx_ref, ctx_gen) = (panel_host.context(), panel_host.context_generation());

    verify_deco_fast_path_and_transient_routing(
        &mut scene,
        &mut state,
        (ctx_ref, ctx_gen),
        (w1, w2),
    );

    let _ = scene.sync_window_decorations(ctx_ref, ctx_gen, &mut state);
    let (u1_settled, o1_settled) = scene.window_decoration_surface_ids(w1);
    assert!(matches!(
        u1_settled,
        Some(DecorationSurfaceId::NineSlicePatch(_))
    ));
    assert!(matches!(
        o1_settled,
        Some(DecorationSurfaceId::NineSlicePatch(_))
    ));

    state.dispatch(Action::OpenOverview);
    settle_16ms(&mut state, 240);
    let _ = scene.sync_window_decorations(ctx_ref, ctx_gen, &mut state);
    assert!(scene.has_decoration_backing(DecorationSurfaceId::WindowLabel { window_id: w1 }));

    let renders_before_float = scene.decoration_host.render_count();
    state.dispatch(Action::ToggleFloating { id: w1 });
    let _ = step_16ms(&mut state);
    assert!(scene.sync_window_decorations(ctx_ref, ctx_gen, &mut state));
    assert!(scene.decoration_host.render_count() > renders_before_float);

    pair.t1.destroy();
    pair.x1.destroy();
    pair.s1.destroy();
    pump_wayland_client(
        (&mut display, &mut state),
        (&pair.conn, &mut pair.queue, &mut pair.client),
        6,
    );
    let live: HashSet<WindowId> = state.windows.keys().copied().collect();
    scene.prune_closed_windows(&live);
    assert!(
        !scene.has_decoration_backing(DecorationSurfaceId::WindowNineSlice {
            window_id: w1,
            pass_tag: 0,
        })
    );
}

fn setup_multi_output_slide_state(
    display: &Display<KylverState>,
) -> (KylverState, OutputId, WindowId, WindowId) {
    let mut state = KylverState::new(
        display.handle(),
        "kylver-wp032-multi-output-slide-test".to_owned(),
        Size::new(1280, 720),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    let secondary_id = OutputId(2);
    let _ = reduce(
        &mut state.core,
        Action::OutputAdded(OutputCoreState {
            id: secondary_id,
            name: "DP-2".to_owned(),
            logical_rect: Rect::new(1280.0, 0.0, 1920.0, 1080.0),
            scale_120: 180,
            transform: 0,
            insets: OutputInsets::default(),
            active_workspace: 2,
            prev_workspace: 2,
            mirror_of: None,
            enabled: true,
        }),
    );
    let (w_primary, w_secondary) = (WindowId(101), WindowId(202));
    let _ = reduce(&mut state.core, Action::WindowAdded { id: w_primary });
    let _ = reduce(&mut state.core, Action::WindowAdded { id: w_secondary });
    let _ = reduce(
        &mut state.core,
        Action::MoveWindowToOutput {
            window: w_secondary,
            output: secondary_id,
        },
    );
    let _ = reduce(
        &mut state.core,
        Action::FocusOutput {
            id: OutputId::DEFAULT,
        },
    );
    state.reconciler.reconcile(&state.core, 0.016);
    let _ = reduce(&mut state.core, Action::SwitchWorkspace(3));
    state.reconciler.reconcile(&state.core, 0.016);
    (state, secondary_id, w_primary, w_secondary)
}

#[test]
fn secondary_output_windows_and_decorations_persist_during_primary_workspace_slide() {
    let _gpu = scene_gpu_guard();
    let display = Display::<KylverState>::new().expect("display");
    let (mut state, secondary_id, w_primary, w_secondary) =
        setup_multi_output_slide_state(&display);
    assert!(
        state.reconciler.is_workspace_sliding(),
        "primary output workspace switch must initiate a workspace slide"
    );
    assert_eq!(state.core.focused_output(), OutputId::DEFAULT);

    let secondary_ws = state
        .core
        .output(secondary_id)
        .expect("secondary output")
        .active_workspace;
    let mut visible = Vec::new();
    let mut seen = HashSet::new();
    collect_visible_windows_for_output_into(
        &state,
        VisibleWindowQuery {
            output_id: secondary_id,
            target_workspace: secondary_ws,
            logical_origin: (1280.0, 0.0),
            only_window: None,
        },
        &mut visible,
        &mut seen,
    );
    let sec_entry = visible
        .iter()
        .find(|w| w.id == w_secondary)
        .expect("secondary-output window must stay visible during primary workspace slide");
    assert!(
        sec_entry.pose.rect.x >= -1.0 && sec_entry.pose.rect.x < 1920.0,
        "secondary-output window must have output origin subtracted, got rect {:?}",
        sec_entry.pose.rect
    );
    assert!(
        !visible.iter().any(|w| w.id == w_primary),
        "primary-output window must not leak onto secondary output"
    );

    let Some((panel_host, mut host)) = init_headless_host_pair() else {
        return;
    };
    let _ = host.sync_window_decorations(
        panel_host.context(),
        panel_host.context_generation(),
        &mut state,
    );
    assert!(
        host.window_decorations.contains_key(&w_secondary),
        "sync_window_decorations must produce a decoration plan for secondary-output windows"
    );
    assert!(
        !host.sync_window_decorations(
            panel_host.context(),
            panel_host.context_generation(),
            &mut state
        ),
        "unchanged multi-output frame must hit sync_window_decorations fast-path skip"
    );
}

struct RetainedShmWindow {
    _file: std::fs::File,
    _pool: ClientWlShmPool,
    buf: ClientWlBuffer,
    surf: WlSurface,
    xdg: XdgSurface,
    toplevel: XdgToplevel,
}

fn spawn_retained_shm_window(
    server: (&mut Display<KylverState>, &mut KylverState),
    client: (
        &Connection,
        &mut EventQueue<BasicXdgShmClient>,
        &mut BasicXdgShmClient,
    ),
) -> RetainedShmWindow {
    let (conn, queue, cstate) = client;
    let qh = queue.handle();
    let bytes_len = (64 * 64 * 4) as usize;
    let memfd = memfd_create(c"kylver-retain-shm", MemfdFlags::CLOEXEC).expect("memfd");
    let mut file = std::fs::File::from(memfd);
    file.write_all(&vec![0xFFu8; bytes_len]).expect("write");
    let pool =
        cstate
            .shm
            .as_ref()
            .expect("shm")
            .create_pool(file.as_fd(), bytes_len as i32, &qh, ());
    let buf = pool.create_buffer(0, 64, 64, 64 * 4, ShmFormat::Argb8888, &qh, ());
    let surf = cstate
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&qh, ());
    let xdg = cstate
        .wm_base
        .as_ref()
        .expect("wm_base")
        .get_xdg_surface(&surf, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    pump_wayland_client(server, (conn, queue, cstate), 4);
    RetainedShmWindow {
        _file: file,
        _pool: pool,
        buf,
        surf,
        xdg,
        toplevel,
    }
}

#[test]
fn off_workspace_and_stashed_windows_retain_gpu_textures_until_removed() {
    let _gpu = scene_gpu_guard();
    let Some((panel_host, mut scene)) = init_headless_host_pair() else {
        return;
    };
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-retain-gpu-tex-test".to_owned(),
        Size::new(640, 480),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let (conn, mut queue, mut client) = connect_basic_xdg_client(&mut display, &mut state);
    let win =
        spawn_retained_shm_window((&mut display, &mut state), (&conn, &mut queue, &mut client));

    let win_id = *state.windows.keys().next().expect("mapped window");
    let server_surf = state
        .windows
        .get(&win_id)
        .and_then(ManagedWindow::wl_surface)
        .expect("wl_surface");
    let synced1 = scene.sync_surface_buffers(panel_host.context(), &mut state);
    let buf_id = synced1
        .get(&server_surf)
        .and_then(|r| r.buffer_id)
        .expect("initial SHM buffer uploaded");
    assert!(scene.shm_cache.contains(buf_id));

    state.dispatch(Action::SwitchWorkspace(2));
    let synced_off_ws = scene.sync_surface_buffers(panel_host.context(), &mut state);
    assert!(synced_off_ws.get(&server_surf).is_some() && scene.shm_cache.contains(buf_id));

    state.dispatch(Action::StashWindow(win_id));
    assert!(state.core.is_window_stashed(win_id));
    let synced_stashed = scene.sync_surface_buffers(panel_host.context(), &mut state);
    assert!(synced_stashed.get(&server_surf).is_some() && scene.shm_cache.contains(buf_id));

    win.toplevel.destroy();
    win.xdg.destroy();
    win.surf.destroy();
    win.buf.destroy();
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    let evicted = state.take_evicted_client_buffers();
    scene.evict_client_buffers(&evicted);
    let _ = scene.sync_surface_buffers(panel_host.context(), &mut state);
    assert!(
        !scene.shm_cache.contains(buf_id),
        "destroyed window GPU texture must be evicted cleanly"
    );
}

#[test]
fn stage_b_off_workspace_resize_crossfade_expires_cleanly() {
    let _gpu = scene_gpu_guard();
    let Some((_panel_host, mut host)) = init_headless_host_pair() else {
        return;
    };
    let started_at = Instant::now() - RESIZE_CROSSFADE_DURATION - Duration::from_millis(50);
    host.crossfades.insert(
        WindowId(42),
        StageBResizeCrossfade {
            old_texture_key: SceneTextureKey::SinglePixel([255, 255, 255, 255]),
            old_surface_size: (400, 300),
            old_src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
            old_geo_offset: (0, 0).into(),
            old_color_desc: None,
            old_color_repr: crate::color_management::SurfaceColorRepresentation::default(),
            old_is_10bit_buffer: false,
            _held_buffer: None,
            started_at,
            duration: RESIZE_CROSSFADE_DURATION,
        },
    );
    assert!(host.has_active_crossfades());
    host.prune_expired_crossfades(Instant::now());
    assert!(!host.has_active_crossfades());
    assert!(host.crossfades.is_empty());
}

#[test]
fn stage_b_sync_wallpaper_skips_steady_state_and_detects_revision_or_size_changes() {
    let _gpu = scene_gpu_guard();
    let Some((_panel_host, mut host)) = init_headless_host_pair() else {
        return;
    };
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = make_master_layout_state(&display, "kylver-stage-b-wallpaper-fastpath");

    assert!(!host.sync_wallpaper(&state));
    assert_eq!(host.wallpapers.sync_runs, 1);

    for _ in 0..10 {
        assert!(!host.sync_wallpaper(&state));
    }
    assert_eq!(host.wallpapers.sync_runs, 1);

    let _ = state.theme_store.reload();
    assert!(!host.sync_wallpaper(&state));
    assert_eq!(host.wallpapers.sync_runs, 2);
    assert!(!host.sync_wallpaper(&state));
    assert_eq!(host.wallpapers.sync_runs, 2);

    let name = state.primary_output_info().expect("primary").name.clone();
    state
        .apply_monitor_set(
            &name,
            Some(1920),
            Some(1080),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .expect("resize output");
    assert!(!host.sync_wallpaper(&state));
    assert_eq!(host.wallpapers.sync_runs, 3);
    assert!(!host.sync_wallpaper(&state));
    assert_eq!(host.wallpapers.sync_runs, 3);
}

#[test]
fn stage_b_wallpaper_is_per_output_and_focus_changes_do_not_resync_it() {
    let _gpu = scene_gpu_guard();
    let Some((_panel_host, mut host)) = init_headless_host_pair() else {
        return;
    };
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = make_master_layout_state(&display, "kylver-stage-b-wallpaper-per-output");
    let first = state.primary_output().expect("primary").id;
    let second = state.add_output(kylver_protocol::ipc::OutputSummary {
        name: "HDMI-A-1".to_owned(),
        width: 3840,
        height: 2160,
        x: 4000,
        y: 0,
        enabled: true,
        scale_120: 180,
        refresh_mhz: 60_000,
        ..Default::default()
    });

    let _ = host.sync_wallpaper(&state);
    assert_eq!(host.wallpapers.sync_runs, 2, "one wallpaper per output");
    let [a0, a1] = super::super::output_wallpapers::wallpaper_buffer_ids(first);
    let [b0, b1] = super::super::output_wallpapers::wallpaper_buffer_ids(second);
    assert!(
        host.wallpapers
            .slots(first)
            .iter()
            .map(|s| s.0)
            .eq([a0, a1])
    );
    assert!(
        host.wallpapers
            .slots(second)
            .iter()
            .map(|s| s.0)
            .eq([b0, b1])
    );

    // Moving focus between outputs must not re-decode either wallpaper.
    state.dispatch(Action::FocusOutput { id: second });
    let _ = host.sync_wallpaper(&state);
    state.dispatch(Action::FocusOutput { id: first });
    let _ = host.sync_wallpaper(&state);
    assert_eq!(host.wallpapers.sync_runs, 2);

    // Removing an output drops its wallpaper.
    state.remove_output(second);
    let _ = host.sync_wallpaper(&state);
    assert!(host.wallpapers.slots(second).is_empty());
    assert!(!host.wallpapers.slots(first).is_empty());
}

#[test]
fn stage_b_needs_window_decorations_sync_tracks_dirty_without_gpu_work_and_batches_encoder() {
    let _gpu = scene_gpu_guard();
    let Some((panel_host, mut host)) = init_headless_host_pair() else {
        return;
    };
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = make_bordered_master_layout_state(&display, "kylver-stage-b-deco-batched");
    let (_pair, w1, _w2) = spawn_two_deco_windows(&mut display, &mut state);
    settle_16ms(&mut state, 200);
    let ctx = panel_host.context();
    let ctx_gen = panel_host.context_generation();

    // Pure CPU dirty check must report needed sync without running any GPU draws.
    assert!(host.needs_window_decorations_sync(ctx_gen, &mut state));
    assert_eq!(host.decoration_host.render_count(), 0);

    // Batched encoder sync encodes all passes into the caller's encoder and clears dirty state.
    let enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("test-batched-sync"),
        });
    let (updated, enc) = host.sync_window_decorations_into_encoder((ctx, ctx_gen), &mut state, enc);
    assert!(updated);
    ctx.queue().submit(std::iter::once(enc.finish()));
    let _ = ctx.device().poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: None,
    });
    assert!(!host.needs_window_decorations_sync(ctx_gen, &mut state));

    // Focus switch marks sync needed again without touching the GPU until the next render.
    let renders_before = host.decoration_host.render_count();
    state.dispatch(Action::FocusWindow { id: w1 });
    let _ = step_16ms(&mut state);
    assert!(host.needs_window_decorations_sync(ctx_gen, &mut state));
    assert_eq!(host.decoration_host.render_count(), renders_before);
}

#[test]
fn stage_b_needs_window_decorations_sync_suppressed_while_locked_or_frozen() {
    let _gpu = scene_gpu_guard();
    let Some((mut panel_host, mut host)) = init_headless_host_pair() else {
        return;
    };
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = make_bordered_master_layout_state(&display, "kylver-stage-b-deco-lock-freeze");
    let (_pair, _w1, _w2) = spawn_two_deco_windows(&mut display, &mut state);
    settle_16ms(&mut state, 200);
    let ctx_gen = panel_host.context_generation();

    // Dirty before lock -> suppressed while session is locked -> resumes on unlock.
    assert!(host.needs_window_decorations_sync(ctx_gen, &mut state));
    state.dispatch(Action::LockSession);
    assert!(state.core.is_locked());
    assert!(!host.needs_window_decorations_sync(ctx_gen, &mut state));
    state.dispatch(Action::SessionUnlocked);
    assert!(!state.core.is_locked());
    assert!(host.needs_window_decorations_sync(ctx_gen, &mut state));

    // Frozen screenshot overlay suppresses decoration scheduling while frozen frames exist,
    // then resumes as soon as freeze ends.
    state.capture.request_frozen_overlay();
    host.capture_frozen_frames_for_state(&mut state, &mut panel_host)
        .expect("capture frozen frames");
    state.capture.mark_frozen(true, std::time::Instant::now());
    state.decorations_dirty = true;
    assert!(!host.needs_window_decorations_sync(ctx_gen, &mut state));

    state.capture.clear_freeze_immediately();
    assert!(!state.capture.is_frozen());
    assert!(host.needs_window_decorations_sync(ctx_gen, &mut state));
}
