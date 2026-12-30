// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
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
    let dirty_bar = [kylver_gpu::PhysicalRect {
        x: 0,
        y: 0,
        width: 1920,
        height: 70,
    }];
    assert_eq!(
        super::super::render_frame::select_partial_render_rects_with_backdrops(
            Some(&rects),
            &[],
            (1920, 1080),
            false,
        ),
        None,
        "undefined scanout slot or intermediate target must suppress partial LoadOp::Load rects"
    );
    assert_eq!(
        super::super::render_frame::select_partial_render_rects_with_backdrops(
            Some(&rects),
            &[],
            (1920, 1080),
            true,
        ),
        Some(rects.to_vec()),
        "defined scanout slot must allow partial render rects when no full-frame fallback is active"
    );
    let expanded = super::super::render_frame::select_partial_render_rects_with_backdrops(
        Some(&rects),
        &dirty_bar,
        (1920, 1080),
        true,
    )
    .expect("dirty backdrop must expand partial rects rather than forcing a full-frame redraw");
    assert!(expanded.iter().any(|r| r.contains(dirty_bar[0])));
    assert!(expanded.iter().any(|r| r.contains(rects[0])));
    assert!(
        !expanded
            .iter()
            .any(|r| r.contains(kylver_gpu::PhysicalRect::full(1920, 1080)))
    );
    assert_eq!(
        super::super::render_frame::select_partial_render_rects_with_backdrops(
            None,
            &dirty_bar,
            (1920, 1080),
            true,
        ),
        None
    );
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

struct GlassyBarTestRig {
    display: Display<KylverState>,
    state: KylverState,
    _bar: (
        wayland_client::Connection,
        wayland_client::EventQueue<MockShellClient>,
        MockShellClient,
        WlSurface,
        KylverShellPanelV1,
        ShmRingWriter,
    ),
    client_surf: DamageTestSurface,
    panel_host: MemfdPanelHost,
    host: StageBSceneHost,
    ref_host: StageBSceneHost,
    slots: [(wgpu::Texture, wgpu::TextureView); 2],
    ref_target: (wgpu::Texture, wgpu::TextureView),
    spec: OutputRenderTargetSpec,
    tracker: OutputDamageTracker,
}

fn commit_glassy_bar_ring(
    panel: &KylverShellPanelV1,
    size: (u32, u32),
    blur_px: u32,
) -> ShmRingWriter {
    let view = |(): &(), _: &mut Cx<()>| {
        el().w_full()
            .h_full()
            .fill(Color::srgba_u8(31, 41, 61, 115))
            .child(
                el().absolute(80.0, 6.0)
                    .size(80.0, 18.0)
                    .fill(Color::srgba_u8(242, 242, 250, 242)),
            )
    };
    let mut rt = Runtime::new(
        (),
        view,
        (size.0 as f32, size.1 as f32),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    rt.set_transparent(true);
    let _ = rt.frame(0.0);
    let layout = RingLayout::new(1024, rune::text::ATLAS_SIZE, 256).expect("ring layout");
    let writer = ShmRingWriter::create("glassy-bar-dmg", layout).expect("create ring");
    let count = writer
        .write_slot_instances(0, bytemuck::cast_slice(rt.instances.as_slice()))
        .expect("write slot");
    let atlas_h =
        u32::try_from(rt.text.atlas.data.len() / (rune::text::ATLAS_SIZE as usize)).expect("atlas");
    let ring_fd = writer.try_clone_fd().expect("clone ring fd");
    panel.attach_ring(
        ring_fd.as_fd(),
        u32::try_from(writer.byte_size()).expect("ring bytes"),
    );
    panel.commit_frame(
        0,
        1,
        count,
        0,
        0,
        rune::text::ATLAS_SIZE,
        atlas_h,
        blur_px,
        180,
        0,
    );
    writer
}

type MountedBarPanel = (
    wayland_client::Connection,
    wayland_client::EventQueue<MockShellClient>,
    MockShellClient,
    WlSurface,
    KylverShellPanelV1,
    ShmRingWriter,
);

fn mount_glassy_bar_panel(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    size: (u32, u32),
    blur_px: u32,
) -> MountedBarPanel {
    let (conn, queue, client) = connect_mock_shell(display, state);
    let qh = queue.handle();
    let surface = client
        .compositor
        .as_ref()
        .expect("comp")
        .create_surface(&qh, ());
    let panel = client.manager.as_ref().expect("mgr").create_panel(
        &surface,
        None,
        PanelRole::Bar,
        PanelLayer::Bar,
        "bar:DP-1".to_owned(),
        &qh,
        (),
    );
    panel.set_visible(1);
    panel.set_geometry(0, 0, size.0, size.1);
    panel.set_exclusive_zone(Edge::Top, size.1 as i32);
    panel.set_keyboard_interactivity(KeyboardInteractivity::None);
    let writer = commit_glassy_bar_ring(&panel, size, blur_px);
    conn.flush().expect("flush bar");
    display.dispatch_clients(state).expect("dispatch bar");
    display.flush_clients().expect("flush server");
    (conn, queue, client, surface, panel, writer)
}

impl GlassyBarTestRig {
    fn new(out_w: u32, out_h: u32, bar_h: u32, blur_px: u32) -> Self {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut tokens = SemanticTokens::dark_default();
        tokens.transparency.frosted_glass = true;
        tokens.transparency.surface_opacity = 0.72;
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-glassy-bar-damage-test".to_owned(),
            Size::new(out_w as i32, out_h as i32),
            true,
            None,
            None,
            None,
            kylver_tokens::ThemeStore::new(tokens),
        )
        .expect("init state");
        state.headless_mode = true;
        let bar = mount_glassy_bar_panel(&mut display, &mut state, (out_w, bar_h), blur_px);
        let client_surf =
            DamageTestSurface::setup(&mut display, &mut state, (out_w, out_h - bar_h));
        settle_springs(&mut state, 240);
        assert!(!state.reconciler.is_animating());

        let ctx = VulkanHostContext::new().expect("ctx");
        let panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let host = StageBSceneHost::new(panel_host.context()).expect("host");
        let ref_host = StageBSceneHost::new(panel_host.context()).expect("ref host");
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC;
        let mk = || create_offscreen_target(panel_host.context(), out_w, out_h, usage);
        let slots = [mk(), mk()];
        let ref_target = mk();
        let spec = OutputRenderTargetSpec::unscaled(state.core.focused_output(), (out_w, out_h));
        Self {
            display,
            state,
            _bar: bar,
            client_surf,
            panel_host,
            host,
            ref_host,
            slots,
            ref_target,
            spec,
            tracker: OutputDamageTracker::new(),
        }
    }

    fn render_slot(&mut self, slot_idx: usize) -> (StageBFrameReport, OutputFrameDamagePlan) {
        let (tex, view) = &self.slots[slot_idx];
        let (rep, plan) = render_damage_slot(
            (&mut self.host, &mut self.state, &mut self.panel_host),
            (tex, view, self.spec),
            Some((&self.tracker, (slot_idx + 1) as u64)),
        );
        let plan = plan.expect("damage plan");
        self.tracker.commit(plan.pending_commit.clone());
        (rep, plan)
    }

    fn assert_matches_full(&mut self, slot_idx: usize, label: &str) {
        let (out_w, out_h) = self.spec.physical_size;
        self.ref_host.backdrop_blur.invalidate();
        let _ = render_damage_slot(
            (&mut self.ref_host, &mut self.state, &mut self.panel_host),
            (&self.ref_target.0, &self.ref_target.1, self.spec),
            None,
        );
        let partial = readback_texture_rgba(
            self.panel_host.context(),
            &self.slots[slot_idx].0,
            out_w,
            out_h,
        )
        .expect("partial");
        let full =
            readback_texture_rgba(self.panel_host.context(), &self.ref_target.0, out_w, out_h)
                .expect("full");
        assert_eq!(partial, full, "{label} must match fresh full render");
    }
}

#[test]
fn glassy_bar_partial_damage_hits_cache_outside_halo_and_stays_partial_inside_halo() {
    let _gpu = scene_gpu_guard();
    let (out_w, out_h) = (240_u32, 220_u32);
    let mut rig = GlassyBarTestRig::new(out_w, out_h, 30, 16);

    let (r1, _) = rig.render_slot(0);
    let (r2, _) = rig.render_slot(1);
    assert!(r1.blur_stats.blur_passes_executed >= 2 && r2.blur_stats.blur_passes_executed == 0);

    // (a) Damage below glassy bar halo -> cache hit + bounded partial render.
    rig.client_surf.paint_patch_and_commit(
        (&mut rig.display, &mut rig.state),
        (60, 120, 20, 20),
        [30, 220, 40, 255],
    );
    let (r3, p3) = rig.render_slot(0);
    let rects3 = p3
        .render_damage_rects
        .as_ref()
        .expect("partial outside halo");
    assert_eq!(r3.blur_stats.blur_passes_executed, 0);
    assert!(rects3.iter().all(|r| r.height < out_h && r.width < out_w));
    rig.assert_matches_full(0, "outside-halo partial frame");

    // (b) Damage inside glassy bar halo -> re-blur + bounded partial render.
    rig.client_surf.paint_patch_and_commit(
        (&mut rig.display, &mut rig.state),
        (40, 2, 24, 16),
        [20, 30, 245, 255],
    );
    let (r4, p4) = rig.render_slot(1);
    let rects4 = p4
        .render_damage_rects
        .as_ref()
        .expect("partial inside halo");
    assert!(r4.blur_stats.blur_passes_executed >= 2);
    assert!(rects4.iter().all(|r| r.height < out_h));
    rig.assert_matches_full(1, "inside-halo partial frame");

    // (c) Age-2 slot after halo hit -> cache hit + bounded partial render.
    rig.client_surf.paint_patch_and_commit(
        (&mut rig.display, &mut rig.state),
        (140, 110, 16, 16),
        [240, 190, 20, 255],
    );
    let (r5, p5) = rig.render_slot(0);
    let rects5 = p5
        .render_damage_rects
        .as_ref()
        .expect("partial age-2 post-halo");
    assert_eq!(r5.blur_stats.blur_passes_executed, 0);
    assert!(rects5.iter().all(|r| r.height < out_h));
    rig.assert_matches_full(0, "age-2 post-halo partial frame");
}

fn verify_focus_transition_step_matches_full(
    hosts: (
        &mut StageBSceneHost,
        &mut StageBSceneHost,
        &mut KylverState,
        &mut MemfdPanelHost,
    ),
    targets: (
        &[(wgpu::Texture, wgpu::TextureView); 2],
        &(wgpu::Texture, wgpu::TextureView),
        OutputRenderTargetSpec,
    ),
    tracker: &mut OutputDamageTracker,
    step: usize,
) {
    let (host, ref_host, state, panel_host) = hosts;
    let (slots, ref_target, spec) = targets;
    let (out_w, out_h) = spec.physical_size;
    let slot_idx = step % 2;
    let next_t = state.last_tick + Duration::from_millis(16);
    let _ = state.tick_animations_at(next_t);
    let (_, plan) = render_damage_slot(
        (host, state, panel_host),
        (&slots[slot_idx].0, &slots[slot_idx].1, spec),
        Some((tracker, (slot_idx + 1) as u64)),
    );
    let plan = plan.expect("focus transition plan");
    let rects = plan
        .render_damage_rects
        .as_ref()
        .expect("focus transition must remain partial");
    assert!(rects.iter().all(|r| r.width < out_w || r.height < out_h));
    tracker.commit(plan.pending_commit);

    let _ = render_damage_slot(
        (ref_host, state, panel_host),
        (&ref_target.0, &ref_target.1, spec),
        None,
    );
    let partial = readback_texture_rgba(panel_host.context(), &slots[slot_idx].0, out_w, out_h)
        .expect("partial readback");
    let full = readback_texture_rgba(panel_host.context(), &ref_target.0, out_w, out_h)
        .expect("full readback");
    assert_eq!(partial, full, "focus step {step} must match full render");
}

#[test]
fn tightened_punched_underlay_ring_hole_matches_full_render_bit_for_bit() {
    let _gpu = scene_gpu_guard();
    let (out_w, out_h) = (640_u32, 480_u32);
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut tokens = SemanticTokens::dark_default();
    tokens.base_radius = 8.0;
    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-ring-hole-bitexact-test".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        true,
        None,
        None,
        None,
        kylver_tokens::ThemeStore::new(tokens),
    )
    .expect("init state");
    state.headless_mode = true;
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    assert_eq!(state.decoration_registry.active_id(), "kylver.default");

    let _w1 = DamageTestSurface::setup(&mut display, &mut state, (300, 440));
    let _w2 = DamageTestSurface::setup(&mut display, &mut state, (300, 440));
    settle_springs(&mut state, 240);
    let ids: [WindowId; 2] = state.core.window_order().try_into().expect("two windows");

    let ctx = VulkanHostContext::new().expect("ctx");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut host = StageBSceneHost::new(panel_host.context()).expect("host");
    let mut ref_host = StageBSceneHost::new(panel_host.context()).expect("ref host");
    let usage = wgpu::TextureUsages::RENDER_ATTACHMENT
        | wgpu::TextureUsages::TEXTURE_BINDING
        | wgpu::TextureUsages::COPY_SRC;
    let mk = || create_offscreen_target(panel_host.context(), out_w, out_h, usage);
    let slots = [mk(), mk()];
    let ref_target = mk();
    let spec = OutputRenderTargetSpec::unscaled(state.core.focused_output(), (out_w, out_h));
    let mut tracker = OutputDamageTracker::new();

    for (slot_idx, (tex, view)) in slots.iter().enumerate() {
        let (_, plan) = render_damage_slot(
            (&mut host, &mut state, &mut panel_host),
            (tex, view, spec),
            Some((&tracker, (slot_idx + 1) as u64)),
        );
        tracker.commit(plan.expect("prime plan").pending_commit);
    }
    for &id in &ids {
        let plan = host.window_decorations.get(&id).expect("deco plan");
        assert!(plan.underlay_hole_inset.is_some_and(|inset| inset <= 30.0));
    }

    let target_focus = ids
        .into_iter()
        .find(|&id| Some(id) != state.core.focused_window())
        .expect("other window");
    state.dispatch(Action::FocusWindow { id: target_focus });
    for step in 0..4_usize {
        verify_focus_transition_step_matches_full(
            (&mut host, &mut ref_host, &mut state, &mut panel_host),
            (&slots, &ref_target, spec),
            &mut tracker,
            step,
        );
    }
}
