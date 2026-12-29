// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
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
pub(super) struct RuneClient {
    pub(super) compositor: Option<WlCompositor>,
    wm_base: Option<XdgWmBase>,
    pub(super) rune_manager: Option<KylverRuneSurfaceManagerV1>,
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

pub(super) struct RuneSurfaceHarness {
    pub(super) display: Display<KylverState>,
    pub(super) state: KylverState,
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
    pub(super) fn setup(name: &str, ring_name: &str) -> Self {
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

    pub(super) fn pump(&mut self) {
        pump_wayland_client(
            (&mut self.display, &mut self.state),
            (&self.conn, &mut self.queue, &mut self.client),
            8,
        );
    }

    pub(super) fn commit_rect_frame(
        &mut self,
        (logical_size, fill): ((u32, u32), [f32; 4]),
        (glass, slot_and_seq): ((u32, u32, u32), (u32, u32)),
    ) {
        let (lw, lh) = logical_size;
        let (blur_px, opacity_u8, wants_next) = glass;
        let (slot_idx, frame_seq) = slot_and_seq;
        let inst = Instance {
            rect: [0.0, 0.0, lw as f32, lh as f32],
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
            .write_slot_instances(slot_idx as usize, bytes)
            .expect("write slot");
        assert_eq!(count, 1);
        self.rune_surface.commit_frame(
            slot_idx, frame_seq, 1, 0, 0, 64, 32, lw, lh, blur_px, opacity_u8, wants_next,
        );
        self.surface.commit();
        self.pump();
    }

    pub(super) fn set_app_id(&mut self, app_id: &str) {
        self.toplevel.set_app_id(app_id.to_owned());
        self.surface.commit();
        self.pump();
    }

    pub(super) fn commit_solid_rect(&mut self, fill: [f32; 4], glass: (u32, u32, u32)) {
        self.commit_rect_frame(((320, 200), fill), (glass, (0, 1)));
    }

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

    pub(super) fn settle_spawn(&mut self) {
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
    let mut contents = crate::presentation::FrameContents::default();
    let spec = OutputRenderTargetSpec::unscaled(h.state.core.focused_output(), (320, 200));
    let report = scene
        .render_output_frame_into_view_with_scanout(
            &mut h.state,
            &mut panel_host,
            &target_view,
            Some(&target_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            spec,
            StageBRenderOptions::display(),
            StageBScanoutSubmission {
                contents: Some(&mut contents),
                ..Default::default()
            },
        )
        .expect("render Stage B frame with kylver_rune_surface_v1");
    assert_eq!(contents.panels, [(panel_id, 1)]);
    let (&id, window) = h.state.windows.iter().next().expect("managed window");
    let surface = window.wl_surface().expect("mapped surface");
    assert_eq!(
        contents.windows,
        [(id, crate::state::surface_content_commit_seq(&surface))]
    );
    assert_eq!(
        (
            report.dirty_panels_encoded,
            h.state.rune_surfaces.has_pending_commits(),
            panel_host.panel(panel_id).is_some(),
            h.state.rune_surfaces.has_pending_frame_dones(),
        ),
        (1, false, true, true)
    );

    use crate::backend::drm::receipts::FrameReceipts;
    let source = h.state.core.focused_output();
    let submit_mirror = |state: &mut KylverState, source_dpms_off: bool| {
        FrameReceipts::collect(state, &contents, Some(source), |id| {
            assert_eq!(id, source);
            !source_dpms_off
        })
    };
    drop(submit_mirror(&mut h.state, false));
    assert!(h.state.rune_surfaces.has_pending_frame_dones());
    let mut receipts = submit_mirror(&mut h.state, true);
    assert!(!h.state.rune_surfaces.has_pending_frame_dones());
    h.state.rune_surfaces.flush_frame_dones();
    h.pump();
    assert!(h.client.frame_dones.is_empty());
    receipts.release();
    drop(receipts);
    h.pump();
    assert_eq!(h.client.frame_dones, [(0, 1)]);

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

#[derive(Default)]
struct LockRuneClient {
    compositor: Option<WlCompositor>,
    output: Option<wayland_client::protocol::wl_output::WlOutput>,
    lock_mgr: Option<
        smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    >,
    rune_mgr: Option<KylverRuneSurfaceManagerV1>,
    configured: Option<(u32, u32, u32)>,
    locked: bool,
    frame_dones: Vec<(u32, u32)>,
    gpu_resets: usize,
}

delegate_dispatch!(LockRuneClient: [WlRegistry: ()] => TestDispatch);
delegate_dispatch!(
    LockRuneClient: [
        smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::ExtSessionLockV1: ()
    ] => TestDispatch
);
delegate_dispatch!(
    LockRuneClient: [
        smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::ExtSessionLockSurfaceV1: ()
    ] => TestDispatch
);
delegate_dispatch!(LockRuneClient: [KylverRuneSurfaceManagerV1: ()] => TestDispatch);
delegate_dispatch!(LockRuneClient: [KylverRuneSurfaceV1: ()] => TestDispatch);
delegate_noop!(LockRuneClient: ignore WlCompositor);
delegate_noop!(LockRuneClient: ignore wayland_client::protocol::wl_output::WlOutput);
delegate_noop!(LockRuneClient: ignore WlSurface);
delegate_noop!(
    LockRuneClient: ignore smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1
);

impl HandleEvent<WlRegistry> for LockRuneClient {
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
            "wl_compositor" => {
                self.compositor = Some(registry.bind(name, version.min(6), qh, ()));
            }
            "wl_output" if self.output.is_none() => {
                self.output = Some(registry.bind(name, version.min(4), qh, ()));
            }
            "ext_session_lock_manager_v1" => {
                self.lock_mgr = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "kylver_rune_surface_manager_v1" => {
                self.rune_mgr = Some(registry.bind(name, version.min(2), qh, ()));
            }
            _ => {}
        }
    }
}

impl
    HandleEvent<
        smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::ExtSessionLockV1,
    > for LockRuneClient
{
    fn handle(
        &mut self,
        event: smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::Event,
        (): &(),
        _: (
            &smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::ExtSessionLockV1,
            &QueueHandle<Self>,
        ),
    ) {
        if matches!(
            event,
            smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::Event::Locked
        ) {
            self.locked = true;
        }
    }
}

impl
    HandleEvent<
        smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::ExtSessionLockSurfaceV1,
    > for LockRuneClient
{
    fn handle(
        &mut self,
        event: smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::Event,
        (): &(),
        _: (
            &smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::ExtSessionLockSurfaceV1,
            &QueueHandle<Self>,
        ),
    ) {
        if let smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            self.configured = Some((serial, width, height));
        }
    }
}

impl HandleEvent<KylverRuneSurfaceManagerV1> for LockRuneClient {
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

impl HandleEvent<KylverRuneSurfaceV1> for LockRuneClient {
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

fn write_lock_rune_image_frame(
    writer: &ShmRingWriter,
    rune_surface: &KylverRuneSurfaceV1,
    surface: &WlSurface,
    frame: (usize, u32, bool, [u8; 4]),
) {
    use kylver_protocol::shm_ring::ImagePageUpdate;
    use rune::render::KIND_IMAGE;

    let (slot, seq, full_resync, rgba) = frame;
    let mut pixels = vec![0_u8; 16 * 16 * 4];
    for px in pixels.as_chunks_mut::<4>().0 {
        px.copy_from_slice(&rgba);
    }
    let updates = [ImagePageUpdate {
        page_idx: 0,
        active: true,
        width: 16,
        height: 16,
        dirty_y_start: 0,
        dirty_y_end: 16,
        rgba: &pixels,
    }];
    writer
        .write_slot_image_delta(slot, full_resync, 1, &updates)
        .expect("write image delta");
    let inst = Instance {
        rect: [0.0, 0.0, 160.0, 90.0],
        radii: [0.0; 4],
        fill: [1.0, 1.0, 1.0, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_IMAGE, 0.0, 1.0],
        uv: [0.0, 0.0, 16.0, 16.0],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    assert_eq!(
        writer
            .write_slot_instances(slot, bytemuck::bytes_of(&inst))
            .expect("write instances"),
        1
    );
    rune_surface.commit_frame(slot as u32, seq, 1, 0, 0, 2048, 128, 160, 90, 0, 255, 0);
    surface.commit();
}

#[test]
fn lock_rune_surface_dpms_off_commit_resyncs_background_and_skips_unrendered_panel() {
    let _gpu = scene_gpu_guard();
    let ctx = VulkanHostContext::new()
        .or_else(|_| VulkanHostContext::new_headless_fallback())
        .expect("init VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

    let mut display: Display<KylverState> = Display::new().expect("create display");
    let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-lock-dpms-resync-test".to_owned(),
        Size::new(160, 90),
        true,
        Some(&layouts_dir),
        None,
        Some("kylver.master"),
        ThemeStore::load_from_paths(None, None),
    )
    .expect("init KylverState");

    let (srv_sock, cli_sock) = UnixStream::pair().expect("socket pair");
    let _sc = display
        .handle()
        .insert_client(srv_sock, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(cli_sock).expect("connect");
    let mut queue = conn.new_event_queue::<LockRuneClient>();
    let qh = queue.handle();
    let mut client = LockRuneClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        6,
    );

    let lock = client.lock_mgr.as_ref().expect("lock mgr").lock(&qh, ());
    let surface = client
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&qh, ());
    let lock_surface = lock.get_lock_surface(
        &surface,
        client.output.as_ref().expect("wl_output"),
        &qh,
        (),
    );
    let rune_surface =
        client
            .rune_mgr
            .as_ref()
            .expect("rune mgr")
            .attach_surface(&surface, &qh, ());
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        6,
    );

    let (serial, w, h) = client.configured.expect("lock configure");
    assert_eq!((w, h), (160, 90));
    lock_surface.ack_configure(serial);

    let layout = RingLayout::with_image_region(16, 2048, 128, 256 * 1024).expect("v2 layout");
    let writer = ShmRingWriter::create("lock-dpms-resync", layout).expect("ring writer");
    rune_surface.attach_ring(writer.as_fd(), writer.byte_size_u32());

    write_lock_rune_image_frame(
        &writer,
        &rune_surface,
        &surface,
        (0, 1, true, [230, 30, 200, 255]),
    );
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        6,
    );
    state.ack_headless_shell_frames();
    let _ = state.mark_all_outputs_locked_frame_presented();
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        6,
    );
    assert!(client.locked);
    assert_eq!(client.frame_dones, vec![(0, 1)]);

    let panel_id = state
        .rune_surfaces
        .surfaces()
        .next()
        .expect("lock rune record")
        .id;
    assert!(state.flush_pending_atlas_resync());

    let lock_opts = StageBRenderOptions {
        include_cursor: false,
        ..StageBRenderOptions::display()
    };
    let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC;
    let (target_tex, target_view) = create_offscreen_target(panel_host.context(), 160, 90, usage);
    scene
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &target_view,
            Some(&target_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (160, 90),
            lock_opts,
        )
        .expect("render locked frame before resync");
    let before =
        readback_texture_rgba(panel_host.context(), &target_tex, 160, 90).expect("readback");
    assert_eq!(pixel_at(&before, 160, 80, 45), [0, 0, 0, 255]);
    assert_eq!(
        panel_host
            .panel(panel_id)
            .expect("registered")
            .last_frame_seq(),
        None
    );

    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        6,
    );
    assert_eq!(client.gpu_resets, 1);

    write_lock_rune_image_frame(
        &writer,
        &rune_surface,
        &surface,
        (1, 2, true, [230, 30, 200, 255]),
    );
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        6,
    );
    scene
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &target_view,
            Some(&target_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (160, 90),
            lock_opts,
        )
        .expect("render locked frame after resync");
    let after =
        readback_texture_rgba(panel_host.context(), &target_tex, 160, 90).expect("readback");
    let center = pixel_at(&after, 160, 80, 45);
    assert!(
        center[0] >= 200 && center[1] <= 60 && center[2] >= 170 && center[3] == 255,
        "lock screen wallpaper must render vivid magenta after DPMS wake resync, got {center:?}"
    );
}

#[derive(Default)]
struct MultiLockRuneClient {
    compositor: Option<WlCompositor>,
    outputs: Vec<wayland_client::protocol::wl_output::WlOutput>,
    lock_mgr: Option<
        smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    >,
    rune_mgr: Option<KylverRuneSurfaceManagerV1>,
    configured: [Option<(u32, u32, u32)>; 2],
    locked: bool,
    frame_dones: Vec<(usize, u32, u32)>,
    gpu_resets: usize,
}

delegate_dispatch!(MultiLockRuneClient: [WlRegistry: ()] => TestDispatch);
delegate_dispatch!(
    MultiLockRuneClient: [
        smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::ExtSessionLockV1: ()
    ] => TestDispatch
);
delegate_dispatch!(
    MultiLockRuneClient: [
        smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::ExtSessionLockSurfaceV1: usize
    ] => TestDispatch
);
delegate_dispatch!(MultiLockRuneClient: [KylverRuneSurfaceManagerV1: ()] => TestDispatch);
delegate_dispatch!(MultiLockRuneClient: [KylverRuneSurfaceV1: usize] => TestDispatch);
delegate_noop!(MultiLockRuneClient: ignore WlCompositor);
delegate_noop!(MultiLockRuneClient: ignore wayland_client::protocol::wl_output::WlOutput);
delegate_noop!(MultiLockRuneClient: ignore WlSurface);
delegate_noop!(
    MultiLockRuneClient: ignore smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1
);

impl HandleEvent<WlRegistry> for MultiLockRuneClient {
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
            "wl_compositor" => {
                self.compositor = Some(registry.bind(name, version.min(6), qh, ()));
            }
            "wl_output" => {
                self.outputs
                    .push(registry.bind(name, version.min(4), qh, ()));
            }
            "ext_session_lock_manager_v1" => {
                self.lock_mgr = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "kylver_rune_surface_manager_v1" => {
                self.rune_mgr = Some(registry.bind(name, version.min(2), qh, ()));
            }
            _ => {}
        }
    }
}

impl
    HandleEvent<
        smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::ExtSessionLockV1,
    > for MultiLockRuneClient
{
    fn handle(
        &mut self,
        event: smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::Event,
        (): &(),
        _: (
            &smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::ExtSessionLockV1,
            &QueueHandle<Self>,
        ),
    ) {
        if matches!(
            event,
            smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::Event::Locked
        ) {
            self.locked = true;
        }
    }
}

impl
    HandleEvent<
        smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::ExtSessionLockSurfaceV1,
        usize,
    > for MultiLockRuneClient
{
    fn handle(
        &mut self,
        event: smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::Event,
        &idx: &usize,
        _: (
            &smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::ExtSessionLockSurfaceV1,
            &QueueHandle<Self>,
        ),
    ) {
        if let smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            self.configured[idx] = Some((serial, width, height));
        }
    }
}

impl HandleEvent<KylverRuneSurfaceManagerV1> for MultiLockRuneClient {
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

impl HandleEvent<KylverRuneSurfaceV1, usize> for MultiLockRuneClient {
    fn handle(
        &mut self,
        event: kylver_rune_surface_v1::Event,
        &idx: &usize,
        _: (&KylverRuneSurfaceV1, &QueueHandle<Self>),
    ) {
        if let kylver_rune_surface_v1::Event::FrameDone {
            slot_idx,
            frame_seq,
        } = event
        {
            self.frame_dones.push((idx, slot_idx, frame_seq));
        }
    }
}

fn lock_output_spec(output_id: OutputId, x: f32) -> OutputRenderTargetSpec {
    OutputRenderTargetSpec {
        output_id,
        logical_rect: Rect::new(x, 0.0, 160.0, 90.0),
        physical_size: (160, 90),
        scale: 1.0,
        transform: OutputTransform::Normal,
        mirror_source: None,
        color_matrix: None,
        target_encoding: kylver_gpu::OutputTargetEncoding::SdrSrgb,
        hdr_swap_rb: false,
    }
}

#[test]
fn lock_rune_surface_drains_powered_off_output_commit_without_gpu_reset_loop() {
    let _gpu = scene_gpu_guard();
    let ctx = VulkanHostContext::new()
        .or_else(|_| VulkanHostContext::new_headless_fallback())
        .expect("init VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

    let mut display: Display<KylverState> = Display::new().expect("create display");
    let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-lock-partial-dpms-test".to_owned(),
        Size::new(160, 90),
        true,
        Some(&layouts_dir),
        None,
        Some("kylver.master"),
        ThemeStore::load_from_paths(None, None),
    )
    .expect("init KylverState");
    let out1 = state.primary_output().expect("out1").id;
    let out2 = state.add_output(kylver_protocol::ipc::OutputSummary {
        name: "DP-2".to_owned(),
        width: 160,
        height: 90,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 160,
        y: 0,
        enabled: true,
        ..kylver_protocol::ipc::OutputSummary::default()
    });

    let (srv_sock, cli_sock) = UnixStream::pair().expect("socket pair");
    let _sc = display
        .handle()
        .insert_client(srv_sock, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(cli_sock).expect("connect");
    let mut queue = conn.new_event_queue::<MultiLockRuneClient>();
    let qh = queue.handle();
    let mut client = MultiLockRuneClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        6,
    );
    assert_eq!(client.outputs.len(), 2);

    let lock = client.lock_mgr.as_ref().expect("lock mgr").lock(&qh, ());
    let comp = client.compositor.as_ref().expect("compositor");
    let rune_mgr = client.rune_mgr.as_ref().expect("rune mgr");
    let surfaces = [comp.create_surface(&qh, ()), comp.create_surface(&qh, ())];
    let lock_surfaces = [
        lock.get_lock_surface(&surfaces[0], &client.outputs[0], &qh, 0),
        lock.get_lock_surface(&surfaces[1], &client.outputs[1], &qh, 1),
    ];
    let rune_surfaces = [
        rune_mgr.attach_surface(&surfaces[0], &qh, 0),
        rune_mgr.attach_surface(&surfaces[1], &qh, 1),
    ];
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        6,
    );

    let layout = RingLayout::with_image_region(16, 2048, 128, 256 * 1024).expect("v2 layout");
    let writers = [
        ShmRingWriter::create("lock-partial-dpms-0", layout).expect("writer 0"),
        ShmRingWriter::create("lock-partial-dpms-1", layout).expect("writer 1"),
    ];
    for idx in 0..2 {
        let (serial, w, h) = client.configured[idx].expect("lock configure");
        assert_eq!((w, h), (160, 90));
        lock_surfaces[idx].ack_configure(serial);
        rune_surfaces[idx].attach_ring(writers[idx].as_fd(), writers[idx].byte_size_u32());
        write_lock_rune_image_frame(
            &writers[idx],
            &rune_surfaces[idx],
            &surfaces[idx],
            (0, 1, true, [20, 200, 80, 255]),
        );
    }
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        6,
    );
    let _ = state.mark_all_outputs_locked_frame_presented();
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        6,
    );
    assert!(client.locked);

    let lock_opts = StageBRenderOptions {
        include_cursor: false,
        ..StageBRenderOptions::display()
    };
    let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC;
    let (tex1, view1) = create_offscreen_target(panel_host.context(), 160, 90, usage);
    let (tex2, view2) = create_offscreen_target(panel_host.context(), 160, 90, usage);
    let spec1 = lock_output_spec(out1, 0.0);
    let spec2 = lock_output_spec(out2, 160.0);
    let _ = scene
        .render_output_frame_into_view(
            &mut state,
            &mut panel_host,
            &view1,
            Some(&tex1),
            wgpu::TextureFormat::Rgba8Unorm,
            spec1,
            lock_opts,
        )
        .expect("render initial out1");
    let _ = scene
        .render_output_frame_into_view(
            &mut state,
            &mut panel_host,
            &view2,
            Some(&tex2),
            wgpu::TextureFormat::Rgba8Unorm,
            spec2,
            lock_opts,
        )
        .expect("render initial out2");
    state.rune_surfaces.flush_frame_dones();
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        6,
    );
    client.frame_dones.clear();

    let out2_surface_id = state
        .session_lock
        .committed_surface_for_output(out2)
        .expect("out2 lock surface")
        .lock_surface
        .wl_surface()
        .id();
    let out2_panel_id = state
        .rune_surfaces
        .surface(&out2_surface_id)
        .expect("out2 rune record")
        .id;
    let _ = state.set_output_powered_for_lock(out2, false);
    assert!(state.session_lock.is_output_powered_off(out2));

    // Commit to surface 0 first to determine which client index owns out2.
    write_lock_rune_image_frame(
        &writers[0],
        &rune_surfaces[0],
        &surfaces[0],
        (1, 2, true, [20, 210, 230, 255]),
    );
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        6,
    );
    let out2_idx = usize::from(
        state
            .rune_surfaces
            .surface(&out2_surface_id)
            .expect("out2 record")
            .pending_commit
            .is_none(),
    );
    if out2_idx == 1 {
        write_lock_rune_image_frame(
            &writers[1],
            &rune_surfaces[1],
            &surfaces[1],
            (1, 2, true, [20, 210, 230, 255]),
        );
        pump_wayland_client(
            (&mut display, &mut state),
            (&conn, &mut queue, &mut client),
            6,
        );
    }
    assert!(
        state
            .rune_surfaces
            .surface(&out2_surface_id)
            .expect("out2 record")
            .pending_commit
            .is_some()
    );

    let report = scene
        .render_output_frame_into_view(
            &mut state,
            &mut panel_host,
            &view1,
            Some(&tex1),
            wgpu::TextureFormat::Rgba8Unorm,
            spec1,
            lock_opts,
        )
        .expect("render active out1 while out2 is powered off");
    let expected_dirty = if out2_idx == 0 { 1 } else { 2 };
    assert_eq!(report.dirty_panels_encoded, expected_dirty);
    assert!(!state.rune_surfaces.has_pending_commits());
    assert_eq!(
        panel_host
            .panel(out2_panel_id)
            .expect("out2 panel registered")
            .last_frame_seq(),
        Some(2)
    );
    assert!(!state.flush_pending_atlas_resync());
    state.rune_surfaces.flush_frame_dones();
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        6,
    );
    assert!(client.frame_dones.contains(&(out2_idx, 1, 2)));
    assert_eq!(client.gpu_resets, 0);

    // A commit strictly on the powered-off output is also drained and acked on out1's render.
    write_lock_rune_image_frame(
        &writers[out2_idx],
        &rune_surfaces[out2_idx],
        &surfaces[out2_idx],
        (0, 3, true, [240, 180, 20, 255]),
    );
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        6,
    );
    let report = scene
        .render_output_frame_into_view(
            &mut state,
            &mut panel_host,
            &view1,
            Some(&tex1),
            wgpu::TextureFormat::Rgba8Unorm,
            spec1,
            lock_opts,
        )
        .expect("render active out1 for sleeping out2-only commit");
    assert_eq!(report.dirty_panels_encoded, 1);
    assert!(!state.rune_surfaces.has_pending_commits());
    assert_eq!(
        panel_host
            .panel(out2_panel_id)
            .expect("out2 panel registered")
            .last_frame_seq(),
        Some(3)
    );
    assert!(!state.flush_pending_atlas_resync());
    state.rune_surfaces.flush_frame_dones();
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        6,
    );
    assert!(client.frame_dones.contains(&(out2_idx, 0, 3)));
    assert_eq!(client.gpu_resets, 0);

    let _ = state.set_output_powered_for_lock(out2, true);
    let _ = scene
        .render_output_frame_into_view(
            &mut state,
            &mut panel_host,
            &view2,
            Some(&tex2),
            wgpu::TextureFormat::Rgba8Unorm,
            spec2,
            lock_opts,
        )
        .expect("render out2 after wake without extra commit");
    let woken = readback_texture_rgba(panel_host.context(), &tex2, 160, 90).expect("readback");
    let center = pixel_at(&woken, 160, 80, 45);
    assert!(
        center[0] >= 210 && center[1] >= 150 && center[2] <= 60 && center[3] == 255,
        "woken out2 must render synced amber wallpaper from sleeping commit, got {center:?}"
    );
}
