// SPDX-License-Identifier: MIT

use std::path::Path;

use kylver_protocol::{
    shm_ring::{INSTANCE_BYTE_SIZE, RingLayout, ShmRingWriter},
    wayland::client::{
        kylver_rune_surface_manager_v1::{self, KylverRuneSurfaceManagerV1},
        kylver_rune_surface_v1::{self, KylverRuneSurfaceV1},
    },
};
use kylver_tokens::ThemeStore;
use rune::render::{Instance, KIND_RECT, NO_CLIP};

use super::*;

#[derive(Default)]
struct RuneClient {
    compositor: Option<WlCompositor>,
    wm_base: Option<XdgWmBase>,
    rune_manager: Option<KylverRuneSurfaceManagerV1>,
    frame_dones: Vec<(u32, u32)>,
    gpu_resets: usize,
}

delegate_dispatch!(RuneClient: [WlRegistry: ()] => TestDispatch);
delegate_dispatch!(RuneClient: [XdgWmBase: ()] => TestDispatch);
delegate_dispatch!(RuneClient: [XdgSurface: ()] => TestDispatch);
delegate_dispatch!(RuneClient: [KylverRuneSurfaceManagerV1: ()] => TestDispatch);
delegate_dispatch!(RuneClient: [KylverRuneSurfaceV1: ()] => TestDispatch);

impl XdgTestClient for RuneClient {}

impl HandleEvent<WlRegistry> for RuneClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (registry, qh): (&WlRegistry, &QueueHandle<Self>),
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => self.compositor = Some(registry.bind(name, version.min(6), qh, ())),
            "xdg_wm_base" => self.wm_base = Some(registry.bind(name, version.min(6), qh, ())),
            "kylver_rune_surface_manager_v1" => {
                self.rune_manager = Some(registry.bind(name, version.min(2), qh, ()));
            }
            _ => {}
        }
    }
}

impl HandleEvent<KylverRuneSurfaceManagerV1> for RuneClient {
    fn handle(
        &mut self,
        event: kylver_rune_surface_manager_v1::Event,
        (): &(),
        _: (&KylverRuneSurfaceManagerV1, &QueueHandle<Self>),
    ) {
        if matches!(event, kylver_rune_surface_manager_v1::Event::GpuReset) {
            self.gpu_resets += 1;
        }
    }
}

impl HandleEvent<KylverRuneSurfaceV1> for RuneClient {
    fn handle(
        &mut self,
        event: kylver_rune_surface_v1::Event,
        (): &(),
        _: (&KylverRuneSurfaceV1, &QueueHandle<Self>),
    ) {
        if let kylver_rune_surface_v1::Event::FrameDone {
            slot_idx,
            frame_seq,
        } = event
        {
            self.frame_dones.push((slot_idx, frame_seq));
        }
    }
}

delegate_noop!(RuneClient: ignore WlCompositor);
delegate_noop!(RuneClient: ignore WlSurface);
delegate_noop!(RuneClient: ignore XdgToplevel);

struct RuneSurfaceHarness {
    display: Display<KylverState>,
    state: KylverState,
    _sc: smithay::reexports::wayland_server::Client,
    conn: Connection,
    queue: EventQueue<RuneClient>,
    client: RuneClient,
    surface: WlSurface,
    xdg_surface: XdgSurface,
    toplevel: XdgToplevel,
    rune_surface: KylverRuneSurfaceV1,
    writer: ShmRingWriter,
}

impl RuneSurfaceHarness {
    fn setup(name: &str, ring_name: &str) -> Self {
        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            name.to_owned(),
            Size::new(320, 200),
            true,
            Some(&layouts_dir),
            None,
            Some("kylver.master"),
            ThemeStore::load_from_paths(None, None),
        )
        .expect("init KylverState");

        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let sc = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(client_sock).expect("connect client");
        let mut queue = conn.new_event_queue::<RuneClient>();
        let qh = queue.handle();
        let mut client = RuneClient::default();
        let _registry = conn.display().get_registry(&qh, ());
        pump_wayland_client(
            (&mut display, &mut state),
            (&conn, &mut queue, &mut client),
            6,
        );

        let comp = client.compositor.clone().expect("wl_compositor");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");
        let rune_mgr = client
            .rune_manager
            .clone()
            .expect("kylver_rune_surface_manager_v1");
        let surface = comp.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        let rune_surface = rune_mgr.attach_surface(&surface, &qh, ());
        surface.commit();
        pump_wayland_client(
            (&mut display, &mut state),
            (&conn, &mut queue, &mut client),
            6,
        );

        let layout = RingLayout::new(16, 64, 32).expect("valid layout");
        let writer = ShmRingWriter::create(ring_name, layout).expect("create ring");
        rune_surface.attach_ring(writer.as_fd(), writer.byte_size_u32());

        Self {
            display,
            state,
            _sc: sc,
            conn,
            queue,
            client,
            surface,
            xdg_surface,
            toplevel,
            rune_surface,
            writer,
        }
    }

    fn pump(&mut self) {
        pump_wayland_client(
            (&mut self.display, &mut self.state),
            (&self.conn, &mut self.queue, &mut self.client),
            8,
        );
    }

    fn commit_solid_rect(&mut self, fill: [f32; 4], glass: (u32, u32, u32)) {
        let (blur_px, opacity_u8, wants_next) = glass;
        let inst = Instance {
            rect: [0.0, 0.0, 320.0, 200.0],
            radii: [0.0; 4],
            fill,
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        };
        let bytes: &[u8] = bytemuck::bytes_of(&inst);
        assert_eq!(bytes.len(), INSTANCE_BYTE_SIZE);
        let count = self
            .writer
            .write_slot_instances(0, bytes)
            .expect("write slot 0");
        assert_eq!(count, 1);
        self.rune_surface.commit_frame(
            0, 1, 1, 0, 0, 64, 32, 320, 200, blur_px, opacity_u8, wants_next,
        );
        self.surface.commit();
        self.pump();
    }

    /// Commits one full-surface rect rendered at `scale_120` (physical-pixel instances),
    /// declaring that scale first.
    fn commit_solid_rect_at_scale(&mut self, fill: [f32; 4], scale_120: u32) {
        let scale = scale_120 as f32 / 120.0;
        let inst = Instance {
            rect: [0.0, 0.0, 320.0 * scale, 200.0 * scale],
            radii: [0.0; 4],
            fill,
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        };
        self.writer
            .write_slot_instances(0, bytemuck::bytes_of(&inst))
            .expect("write slot 0");
        self.rune_surface.set_render_scale(scale_120);
        self.rune_surface
            .commit_frame(0, 1, 1, 0, 0, 64, 32, 320, 200, 0, 255, 0);
        self.surface.commit();
        self.pump();
    }

    fn settle_spawn(&mut self) {
        for _ in 0..200 {
            self.state.last_tick = self
                .state
                .last_tick
                .checked_sub(Duration::from_millis(16))
                .unwrap_or(self.state.last_tick);
            if !self.state.tick_animations() {
                break;
            }
        }
    }
}

fn verify_rune_surface_teardown(
    h: &mut RuneSurfaceHarness,
    hosts: (&mut StageBSceneHost, &mut MemfdPanelHost),
    target: (&wgpu::Texture, &wgpu::TextureView),
    panel_id: PanelId,
) {
    let (scene, panel_host) = hosts;
    let (target_tex, target_view) = target;
    h.state.rune_surfaces.flush_frame_dones();
    h.state.rune_surfaces.send_gpu_reset();
    h.pump();
    assert_eq!(
        (&h.client.frame_dones[..], h.client.gpu_resets),
        (&[(0, 1)][..], 1)
    );

    h.toplevel.destroy();
    h.xdg_surface.destroy();
    h.surface.destroy();
    h.pump();
    assert!(!h.state.rune_surfaces.any_wants_next_frame());

    let _ = scene
        .render_frame_into_view(
            &mut h.state,
            panel_host,
            target_view,
            Some(target_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (320, 200),
            StageBRenderOptions::display(),
        )
        .expect("render after surface destroy");
    assert!(panel_host.panel(panel_id).is_none());

    h.rune_surface.destroy();
    h.pump();
    assert!(h.state.rune_surfaces.is_empty());
}

#[test]
fn stage_b_rune_surface_memfd_renders_into_scene_and_cleans_up() {
    let _gpu = scene_gpu_guard();
    let ctx = VulkanHostContext::new()
        .or_else(|_| VulkanHostContext::new_headless_fallback())
        .expect("init VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

    let mut h = RuneSurfaceHarness::setup("kylver-stage-b-rune-surface-test", "stage-b-rune-ring");
    h.commit_solid_rect([0.05, 0.90, 0.15, 1.0], (0, 255, 1));
    assert!(h.state.rune_surfaces.has_pending_commits());
    let panel_id = h
        .state
        .rune_surfaces
        .surfaces()
        .next()
        .expect("rune surface record")
        .id;
    h.settle_spawn();

    let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC;
    let (target_tex, target_view) = create_offscreen_target(panel_host.context(), 320, 200, usage);
    let report = scene
        .render_frame_into_view(
            &mut h.state,
            &mut panel_host,
            &target_view,
            Some(&target_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (320, 200),
            StageBRenderOptions::display(),
        )
        .expect("render Stage B frame with kylver_rune_surface_v1");
    assert_eq!(
        (
            report.dirty_panels_encoded,
            h.state.rune_surfaces.has_pending_commits(),
            panel_host.panel(panel_id).is_some(),
            h.state.rune_surfaces.has_pending_frame_dones(),
        ),
        (1, false, true, true)
    );

    let rgba =
        readback_texture_rgba(panel_host.context(), &target_tex, 320, 200).expect("readback");
    let center = pixel_at(&rgba, 320, 160, 100);
    assert!(
        center[1] > 180 && center[1] > center[0].saturating_add(100) && center[3] == 255,
        "expected bright green kylver_rune_surface_v1 window pixel at center, got {center:?}"
    );
    verify_rune_surface_teardown(
        &mut h,
        (&mut scene, &mut panel_host),
        (&target_tex, &target_view),
        panel_id,
    );
}

#[test]
fn stage_b_rune_surface_translucent_glass_keeps_opaque_foreground_full_alpha() {
    let _gpu = scene_gpu_guard();
    let ctx = VulkanHostContext::new().expect("VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");

    let mut h = RuneSurfaceHarness::setup("kylver-stage-b-rune-glass-fg", "stage-b-rune-glass-fg");
    h.commit_solid_rect([0.05, 0.95, 0.15, 1.0], (12, 64, 0));
    h.settle_spawn();

    let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC;
    let (target_tex, target_view) = create_offscreen_target(panel_host.context(), 320, 200, usage);
    let _ = scene
        .render_frame_into_view(
            &mut h.state,
            &mut panel_host,
            &target_view,
            Some(&target_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (320, 200),
            StageBRenderOptions {
                include_cursor: false,
                ..StageBRenderOptions::display()
            },
        )
        .expect("render frame");

    let rgba =
        readback_texture_rgba(panel_host.context(), &target_tex, 320, 200).expect("readback");
    let center = pixel_at(&rgba, 320, 160, 100);
    assert!(
        center[1] >= 220 && center[0] <= 40 && center[3] == 255,
        "opaque foreground inside translucent kylver_rune_surface_v1 (glass_opacity_u8=64) must stay full brightness green, got {center:?}"
    );
}

#[test]
fn stage_b_rune_surface_renders_at_its_declared_scale_and_draws_at_logical_size() {
    let _gpu = scene_gpu_guard();
    let ctx = VulkanHostContext::new()
        .or_else(|_| VulkanHostContext::new_headless_fallback())
        .expect("init VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

    let mut h = RuneSurfaceHarness::setup("kylver-stage-b-rune-scale-test", "stage-b-rune-scale");
    // A client rendering at 2x: its instances cover 640x400 physical pixels of a 320x200 window.
    h.commit_solid_rect_at_scale([0.05, 0.90, 0.15, 1.0], 240);
    let panel_id = h
        .state
        .rune_surfaces
        .surfaces()
        .next()
        .expect("rune surface record")
        .id;
    h.settle_spawn();

    let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC;
    let (target_tex, target_view) = create_offscreen_target(panel_host.context(), 320, 200, usage);
    scene
        .render_frame_into_view(
            &mut h.state,
            &mut panel_host,
            &target_view,
            Some(&target_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (320, 200),
            StageBRenderOptions::display(),
        )
        .expect("render scaled kylver_rune_surface_v1");
    let panel = panel_host.panel(panel_id).expect("panel texture");
    assert_eq!((panel.width(), panel.height()), (640, 400));

    // Drawn at its logical size: the whole window is the rect, not its magnified top-left.
    let rgba =
        readback_texture_rgba(panel_host.context(), &target_tex, 320, 200).expect("readback");
    for (x, y) in [(160, 100), (300, 185)] {
        let px = pixel_at(&rgba, 320, x, y);
        assert!(
            px[1] > 180 && px[1] > px[0].saturating_add(100),
            "expected the green surface at ({x}, {y}), got {px:?}"
        );
    }
}
