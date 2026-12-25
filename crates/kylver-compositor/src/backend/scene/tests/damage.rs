// SPDX-License-Identifier: MIT

use std::io::{Seek as _, SeekFrom, Write as _};
use std::os::fd::AsFd as _;

use wayland_client::protocol::wl_shm as client_wl_shm;

use super::*;

struct DamageTestSurface {
    _sc: smithay::reexports::wayland_server::Client,
    conn: Connection,
    queue: EventQueue<BasicXdgShmClient>,
    client: BasicXdgShmClient,
    surf: WlSurface,
    _xdg: XdgSurface,
    _toplevel: XdgToplevel,
    _pool: ClientWlShmPool,
    buffer: ClientWlBuffer,
    shm_file: std::fs::File,
    pixels: Vec<u8>,
    stride: usize,
}

impl DamageTestSurface {
    fn setup(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        size: (u32, u32),
    ) -> Self {
        let (server_sock, client_sock) = UnixStream::pair().expect("pair");
        let sc = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(client_sock).expect("conn");
        let mut queue = conn.new_event_queue::<BasicXdgShmClient>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut client = BasicXdgShmClient::default();
        pump_wayland_client((display, state), (&conn, &mut queue, &mut client), 4);

        let comp = client.compositor.as_ref().expect("compositor").clone();
        let shm = client.shm.as_ref().expect("wl_shm").clone();
        let wm = client.wm_base.as_ref().expect("xdg_wm_base").clone();

        let surf = comp.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&surf, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        surf.commit();
        pump_wayland_client((display, state), (&conn, &mut queue, &mut client), 4);
        assert!(client.configured);

        let (buf_w, buf_h) = (size.0 as i32, size.1 as i32);
        let stride = (buf_w * 4) as usize;
        let mut pixels = vec![0_u8; stride * (buf_h as usize)];
        for px in pixels.as_chunks_mut::<4>().0 {
            *px = [200, 40, 20, 255];
        }
        let mut shm_file = tempfile::tempfile().expect("shm tempfile");
        shm_file.write_all(&pixels).expect("write shm");
        shm_file.flush().expect("flush shm");
        let pool = shm.create_pool(shm_file.as_fd(), pixels.len() as i32, &qh, ());
        let buffer = pool.create_buffer(
            0,
            buf_w,
            buf_h,
            stride as i32,
            client_wl_shm::Format::Xrgb8888,
            &qh,
            (),
        );
        surf.attach(Some(&buffer), 0, 0);
        surf.damage_buffer(0, 0, buf_w, buf_h);
        surf.commit();
        pump_wayland_client((display, state), (&conn, &mut queue, &mut client), 4);

        Self {
            _sc: sc,
            conn,
            queue,
            client,
            surf,
            _xdg: xdg,
            _toplevel: toplevel,
            _pool: pool,
            buffer,
            shm_file,
            pixels,
            stride,
        }
    }

    fn paint_patch_and_commit(
        &mut self,
        server: (&mut Display<KylverState>, &mut KylverState),
        rect: (usize, usize, usize, usize),
        bgra: [u8; 4],
    ) {
        let (rx, ry, rw, rh) = rect;
        for y in ry..(ry + rh) {
            for x in rx..(rx + rw) {
                let p = y * self.stride + x * 4;
                self.pixels[p..p + 4].copy_from_slice(&bgra);
            }
        }
        self.shm_file.seek(SeekFrom::Start(0)).expect("seek");
        self.shm_file.write_all(&self.pixels).expect("write patch");
        self.shm_file.flush().expect("flush patch");
        self.surf.attach(Some(&self.buffer), 0, 0);
        self.surf
            .damage_buffer(rx as i32, ry as i32, rw as i32, rh as i32);
        self.surf.commit();
        pump_wayland_client(server, (&self.conn, &mut self.queue, &mut self.client), 4);
    }
}

fn render_damage_slot(
    hosts: (&mut StageBSceneHost, &mut KylverState, &mut MemfdPanelHost),
    target: (&wgpu::Texture, &wgpu::TextureView, OutputRenderTargetSpec),
    damage: Option<(&OutputDamageTracker, u64)>,
) -> (StageBFrameReport, Option<OutputFrameDamagePlan>) {
    let (host, state, panel_host) = hosts;
    let (tex, view, spec) = target;
    let opts = StageBRenderOptions {
        include_cursor: false,
        ..StageBRenderOptions::display()
    };
    let mut plan_out: Option<OutputFrameDamagePlan> = None;
    let submission = match damage {
        Some((tracker, slot_key)) => StageBScanoutSubmission {
            damage: Some(StageBDamageHook {
                tracker,
                slot_key,
                plan_out: &mut plan_out,
            }),
            ..StageBScanoutSubmission::default()
        },
        None => StageBScanoutSubmission::default(),
    };
    let report = host
        .render_output_frame_into_view_with_scanout(
            state,
            panel_host,
            view,
            Some(tex),
            wgpu::TextureFormat::Rgba8Unorm,
            spec,
            opts,
            submission,
        )
        .expect("render damage frame");
    (report, plan_out)
}

fn verify_damage_frame_sequence(
    hosts: (&mut StageBSceneHost, &mut KylverState, &mut MemfdPanelHost),
    display: &mut Display<KylverState>,
    client_surf: &mut DamageTestSurface,
    slots: (
        &wgpu::Texture,
        &wgpu::TextureView,
        &wgpu::Texture,
        &wgpu::TextureView,
    ),
) {
    let (host, state, panel_host) = hosts;
    let (slot_a_tex, slot_a_view, slot_b_tex, slot_b_view) = slots;
    let (out_w, out_h) = (slot_a_tex.width(), slot_a_tex.height());
    let spec = OutputRenderTargetSpec::unscaled(state.core.focused_output(), (out_w, out_h));
    let mut tracker = OutputDamageTracker::new();

    // Frame 1 -> slot A (age 0, full render).
    let (_, plan1) = render_damage_slot(
        (host, state, panel_host),
        (slot_a_tex, slot_a_view, spec),
        Some((&tracker, 1)),
    );
    let plan1 = plan1.expect("plan1");
    assert_eq!(plan1.buffer_age, 0);
    assert_eq!(plan1.scanout_damage_clips, None);
    assert_eq!(plan1.render_damage_rects, None);
    tracker.commit(plan1.pending_commit);

    // Frame 2 -> slot B (age 0): green 20x20 patch at (24, 24).
    client_surf.paint_patch_and_commit((display, state), (24, 24, 20, 20), [20, 230, 30, 255]);
    let (_, plan2) = render_damage_slot(
        (host, state, panel_host),
        (slot_b_tex, slot_b_view, spec),
        Some((&tracker, 2)),
    );
    let plan2 = plan2.expect("plan2");
    assert_eq!(plan2.buffer_age, 0);
    assert!(
        plan2
            .scanout_damage_clips
            .as_ref()
            .is_some_and(|c| c.len() == 1 && c[0].width < out_w && c[0].height < out_h),
        "Frame 2 scanout clips must be strictly partial, got {:?}",
        plan2.scanout_damage_clips
    );
    assert_eq!(plan2.render_damage_rects, None);
    tracker.commit(plan2.pending_commit);

    // Frame 3 -> slot A (age 2!): red 16x16 patch at (120, 90).
    client_surf.paint_patch_and_commit((display, state), (120, 90, 16, 16), [10, 20, 240, 255]);
    let (r3, plan3) = render_damage_slot(
        (host, state, panel_host),
        (slot_a_tex, slot_a_view, spec),
        Some((&tracker, 1)),
    );
    let plan3 = plan3.expect("plan3");
    assert_eq!(plan3.buffer_age, 2);
    assert_eq!(
        plan3.scanout_damage_clips.as_ref().map(Vec::len),
        Some(1),
        "scanout FB_DAMAGE_CLIPS must carry ONLY Frame 3's single patch"
    );
    assert_eq!(
        plan3.render_damage_rects.as_ref().map(Vec::len),
        Some(2),
        "age-2 render damage must union BOTH Frame 2's and Frame 3's disjoint patches"
    );
    assert_eq!(r3.compositor_stats.partial_passes_last_frame, 1);
    assert_eq!(r3.compositor_stats.scissor_rects_last_frame, 2);
    tracker.commit(plan3.pending_commit);
}

#[test]
fn stage_b_damage_hook_partial_compositing_matches_full_frame_for_client_damage_buffer() {
    let _gpu = scene_gpu_guard();
    let (out_w, out_h) = (200_u32, 160_u32);
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-damage-hook-test".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        true,
        None,
        None,
        None,
        kylver_tokens::ThemeStore::new(SemanticTokens::dark_default()),
    )
    .expect("init state");
    state.headless_mode = true;

    let mut client_surf = DamageTestSurface::setup(&mut display, &mut state, (out_w, out_h));
    settle_springs(&mut state, 240);
    assert!(
        !state.reconciler.is_animating(),
        "springs must be settled before steady-state partial compositing"
    );

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    let usage = wgpu::TextureUsages::RENDER_ATTACHMENT
        | wgpu::TextureUsages::TEXTURE_BINDING
        | wgpu::TextureUsages::COPY_SRC;
    let (slot_a_tex, slot_a_view) =
        create_offscreen_target(panel_host.context(), out_w, out_h, usage);
    let (slot_b_tex, slot_b_view) =
        create_offscreen_target(panel_host.context(), out_w, out_h, usage);
    let (ref_tex, ref_view) = create_offscreen_target(panel_host.context(), out_w, out_h, usage);
    let spec = OutputRenderTargetSpec::unscaled(state.core.focused_output(), (out_w, out_h));

    verify_damage_frame_sequence(
        (&mut host, &mut state, &mut panel_host),
        &mut display,
        &mut client_surf,
        (&slot_a_tex, &slot_a_view, &slot_b_tex, &slot_b_view),
    );

    let _ = render_damage_slot(
        (&mut host, &mut state, &mut panel_host),
        (&ref_tex, &ref_view, spec),
        None,
    );
    let partial_rgba = readback_texture_rgba(panel_host.context(), &slot_a_tex, out_w, out_h)
        .expect("readback partial slot A");
    let ref_rgba =
        readback_texture_rgba(panel_host.context(), &ref_tex, out_w, out_h).expect("readback ref");
    assert_eq!(
        partial_rgba, ref_rgba,
        "end-to-end Stage B age-2 partial compositing must match full-frame compositing bit-for-bit"
    );
}

#[test]
fn select_partial_render_rects_suppresses_partial_damage_until_slot_contents_defined() {
    let rects = [kylver_gpu::PhysicalRect {
        x: 10,
        y: 20,
        width: 30,
        height: 40,
    }];
    assert_eq!(
        super::super::render_frame::select_partial_render_rects(Some(&rects), false, false, false),
        None,
        "undefined scanout slot must suppress partial LoadOp::Load rects"
    );
    assert_eq!(
        super::super::render_frame::select_partial_render_rects(Some(&rects), false, false, true),
        Some(rects.to_vec()),
        "defined scanout slot must allow partial render rects when no full-frame fallback is active"
    );
    assert_eq!(
        super::super::render_frame::select_partial_render_rects(Some(&rects), true, false, true),
        None
    );
    assert_eq!(
        super::super::render_frame::select_partial_render_rects(Some(&rects), false, true, true),
        None
    );
    assert_eq!(
        super::super::render_frame::select_partial_render_rects(None, false, false, true),
        None
    );
}

#[test]
fn broker_badge_changes_output_pixels_and_damage_but_never_window_pixels() {
    let _gpu = scene_gpu_guard();
    let (w, h) = (200_u32, 160_u32);
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-broker-badge".to_owned(),
        Size::new(w as i32, h as i32),
        true,
        None,
        None,
        None,
        kylver_tokens::ThemeStore::new(SemanticTokens::dark_default()),
    )
    .expect("state");
    state.headless_mode = true;
    let _client = DamageTestSurface::setup(&mut display, &mut state, (w, h));
    settle_springs(&mut state, 240);
    let mut panels =
        MemfdPanelHost::new_internal_texture(VulkanHostContext::new().expect("Vulkan"));
    let mut host = StageBSceneHost::new(panels.context()).expect("scene");
    let usage = wgpu::TextureUsages::RENDER_ATTACHMENT
        | wgpu::TextureUsages::TEXTURE_BINDING
        | wgpu::TextureUsages::COPY_SRC;
    let (tex, view) = create_offscreen_target(panels.context(), w, h, usage);
    let spec = OutputRenderTargetSpec::unscaled(state.core.focused_output(), (w, h));
    let mut tracker = OutputDamageTracker::new();
    let mut frames = Vec::new();
    for active in [false, true, false] {
        state.broker_activity = active;
        let (_, plan) = render_damage_slot(
            (&mut host, &mut state, &mut panels),
            (&tex, &view, spec),
            Some((&tracker, 1)),
        );
        let plan = plan.expect("damage");
        assert!(plan.scanout_damage_clips.is_none());
        tracker.commit(plan.pending_commit);
        frames.push(readback_texture_rgba(panels.context(), &tex, w, h).expect("readback"));
        if active {
            assert_eq!(
                host.evaluate_output_scanout(&state, &lock_and_ime::unscaled_scanout_caps((w, h))),
                DirectScanoutDecision::Composite {
                    reason: DirectScanoutFallbackReason::ObstructedByOverlay(
                        OverlayBlockerKind::HudOrOsd
                    )
                }
            );
        }
    }
    assert_eq!(frames[0], frames[2]);
    let square = (26 * w as usize + 64) * 4;
    assert_ne!(
        &frames[0][square..square + 4],
        &frames[1][square..square + 4]
    );
    assert!(frames[1][square..square + 3].iter().all(|v| *v > 220));
    let options = StageBRenderOptions {
        include_cursor: false,
        only_window: Some(*state.windows.keys().next().expect("client")),
        ..StageBRenderOptions::display()
    };
    let mut window = |active| {
        state.broker_activity = active;
        host.render_output_frame_into_view(
            &mut state,
            &mut panels,
            &view,
            Some(&tex),
            wgpu::TextureFormat::Rgba8Unorm,
            spec,
            options,
        )
        .expect("window");
        readback_texture_rgba(panels.context(), &tex, w, h).expect("window readback")
    };
    assert_eq!(window(false), window(true));
    state.dispatch(Action::LockSession);
    let mut items = Vec::new();
    broker_badge::emit(
        &mut items,
        &state,
        state.core.focused_output(),
        [200.0, 160.0],
    );
    assert!(items.is_empty());
}

#[test]
fn broker_badge_keeps_trusted_pointer_above_client_surfaces() {
    use smithay::input::pointer::CursorImageStatus;

    let _gpu = scene_gpu_guard();
    let (w, h) = (200_u32, 160_u32);
    let mut display = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "trusted-cursor".into(),
        Size::new(w as i32, h as i32),
        true,
        None,
        None,
        None,
    )
    .expect("state");
    state.headless_mode = true;
    let _client = DamageTestSurface::setup(&mut display, &mut state, (w, h));
    settle_springs(&mut state, 240);
    let client_surface = state
        .windows
        .values()
        .next()
        .and_then(|win| win.wl_surface())
        .expect("surface");
    state.pointer_location = Point::from((80.0, 15.0));
    let mut panels =
        MemfdPanelHost::new_internal_texture(VulkanHostContext::new().expect("Vulkan"));
    let mut host = StageBSceneHost::new(panels.context()).expect("scene");
    let usage = wgpu::TextureUsages::RENDER_ATTACHMENT
        | wgpu::TextureUsages::TEXTURE_BINDING
        | wgpu::TextureUsages::COPY_SRC;
    let (tex, view) = create_offscreen_target(panels.context(), w, h, usage);
    let spec = OutputRenderTargetSpec::unscaled(state.core.focused_output(), (w, h));
    let mut render = |active, status, include_cursor| {
        state.broker_activity = active;
        state.cursor_status = status;
        host.render_output_frame_into_view(
            &mut state,
            &mut panels,
            &view,
            Some(&tex),
            wgpu::TextureFormat::Rgba8Unorm,
            spec,
            StageBRenderOptions {
                include_cursor,
                ..StageBRenderOptions::display()
            },
        )
        .expect("cursor render");
        readback_texture_rgba(panels.context(), &tex, w, h).expect("readback")
    };
    let surface = CursorImageStatus::Surface(client_surface);
    let before = render(false, surface.clone(), true);
    let badge = render(true, CursorImageStatus::Hidden, false);
    let trusted = render(true, CursorImageStatus::Hidden, true);
    assert!((10..42).any(|y| {
        let start = (y * w as usize + 50) * 4;
        let row = start..start + 100 * 4;
        trusted[row.clone()] != badge[row]
    }));
    assert!(trusted == render(true, surface.clone(), true));
    assert!(before == render(false, surface, true));
}

fn write_tilt_plugin(dir: &std::path::Path) {
    const MANIFEST: &str = r#"
id = "kylver.test_tilt_dmg"
name = "Test Tilt Damage"
version = "0.1.0"
kind = "layout"
entry = "layout.luau"
"#;
    const LUAU: &str = r#"--!strict
-- SPDX-License-Identifier: MIT
local M = {}
function M.compute(ctx)
	local poses = {}
	for _, win in ipairs(ctx.windows) do
		poses[win.id] = {
			rect = { x = 40, y = 30, width = 120, height = 100 },
			scale = 1.0, scale_x = 1.15, scale_y = 0.85,
			anchor = { x = 0.5, y = 0.5 },
			rotation = 0.12, rotate_x = -0.18, rotate_y = 0.42,
			perspective = 280.0, z_index = 10, opacity = 1.0, decorations = "none",
		}
	end
	return poses
end
return M
"#;
    let plugin_dir = dir.join("test_tilt_dmg");
    std::fs::create_dir_all(&plugin_dir).expect("mkdir");
    std::fs::write(plugin_dir.join("manifest.toml"), MANIFEST).expect("manifest");
    std::fs::write(plugin_dir.join("layout.luau"), LUAU).expect("layout");
}

fn setup_tilted_damage_state(
    out_w: u32,
    out_h: u32,
) -> (tempfile::TempDir, Display<KylverState>, KylverState) {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    write_tilt_plugin(tmp.path());
    let theme_path = tmp.path().join("theme.toml");
    std::fs::write(&theme_path, "[motion]\nanimations_enabled = false\n").expect("theme");
    let theme_store = kylver_tokens::ThemeStore::load_from_paths(None, Some(theme_path));
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-tilt-damage-test".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        true,
        Some(tmp.path()),
        None,
        Some("kylver.test_tilt_dmg"),
        theme_store,
    )
    .expect("init state");
    state.headless_mode = true;
    (tmp, display, state)
}

#[test]
fn stationary_tilted_window_partial_damage_projects_bounds_and_matches_full_frame() {
    let _gpu = scene_gpu_guard();
    let (out_w, out_h) = (220_u32, 180_u32);
    let (_tmp, mut display, mut state) = setup_tilted_damage_state(out_w, out_h);
    let mut client_surf = DamageTestSurface::setup(&mut display, &mut state, (120, 100));
    settle_springs(&mut state, 240);
    assert!(!state.reconciler.is_animating());

    let mut panel_host =
        MemfdPanelHost::new_internal_texture(VulkanHostContext::new().expect("ctx"));
    let mut host = StageBSceneHost::new(panel_host.context()).expect("host");
    let usage = wgpu::TextureUsages::RENDER_ATTACHMENT
        | wgpu::TextureUsages::TEXTURE_BINDING
        | wgpu::TextureUsages::COPY_SRC;
    let (slot_tex, slot_view) = create_offscreen_target(panel_host.context(), out_w, out_h, usage);
    let (ref_tex, ref_view) = create_offscreen_target(panel_host.context(), out_w, out_h, usage);
    let spec = OutputRenderTargetSpec::unscaled(state.core.focused_output(), (out_w, out_h));
    let mut tracker = OutputDamageTracker::new();

    let (_, plan1) = render_damage_slot(
        (&mut host, &mut state, &mut panel_host),
        (&slot_tex, &slot_view, spec),
        Some((&tracker, 1)),
    );
    tracker.commit(plan1.expect("plan1").pending_commit);
    client_surf.paint_patch_and_commit(
        (&mut display, &mut state),
        (90, 10, 24, 24),
        [10, 240, 40, 255],
    );
    let (_, plan2) = render_damage_slot(
        (&mut host, &mut state, &mut panel_host),
        (&slot_tex, &slot_view, spec),
        Some((&tracker, 1)),
    );
    assert!(
        plan2
            .expect("plan2")
            .render_damage_rects
            .as_ref()
            .is_some_and(|r| !r.is_empty())
    );
    let _ = render_damage_slot(
        (&mut host, &mut state, &mut panel_host),
        (&ref_tex, &ref_view, spec),
        None,
    );
    let partial =
        readback_texture_rgba(panel_host.context(), &slot_tex, out_w, out_h).expect("partial");
    let full = readback_texture_rgba(panel_host.context(), &ref_tex, out_w, out_h).expect("full");
    assert_eq!(partial, full);
}
