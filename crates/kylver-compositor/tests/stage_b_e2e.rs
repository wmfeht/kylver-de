//! End-to-end Stage B Vulkan/`wgpu` golden pixel and integration test suite.
//!
//! Runs 100% headlessly on software Vulkan (`llvmpipe`) without touching any host display, D-Bus
//! daemon, or user XDG directories, exercising the full Stage B stack together:
//! 1. Real Wayland `wl_shm` tiled + floating client windows, in-compositor `kylver-ssd` chrome
//!    (`TilingBorder` + `FloatingTitlebar`), `0%` / `100%` / `200%` parametric roundness SDF
//!    clipping, Luau-driven rotated/scaled `WindowPose`, and out-of-process `MemfdPanelHost`
//!    (`InternalTexture` mode) frosted-glass backdrop blur (`blur_px: 12`) in a single submit.
//! 2. Real `zwp_linux_dmabuf_v1` fullscreen opaque candidate Direct Scanout transition sequence
//!    (`DirectScanout` -> `kylver.osd` `HudOrOsd` composite fallback -> `DirectScanout` re-engage
//!    -> runtime fallback reclassification) verifying `DirectScanoutStats` counts.
//! 3. End-to-end `GPU_LOST` mid-session recovery (`mark_lost` -> `StageBSceneHost::reset_for_gpu_lost`
//!    -> `init_dmabuf_from_vulkan` -> `kylver_shell_manager_v1::gpu_reset` full atlas re-upload ->
//!    clean post-recovery pixels with SSD + shell glyphs).
//! 4. Unified `KylverState` <-> `StageBSceneHost` `ClientBufferId` eviction with zero ID mismatch.
//! 5. `KylverState::process_wgpu_captures` exclusion of both `capture-overlay` and `capture-hud`
//!    while accurately capturing underlying Stage B client surfaces, SSD chrome, and normal panels.

use std::{
    fs::{self, File},
    io::Write,
    os::{fd::AsFd, unix::net::UnixStream},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use kylver_compositor::{
    backend::scene::{StageBRenderOptions, StageBSceneHost},
    capture::{CAPTURE_HUD_PANEL_KEY, CAPTURE_OVERLAY_PANEL_KEY},
    state::{ClientState, KylverState},
    xwayland::ManagedWindow,
};
use kylver_core::{Action, Rect, Size};
use kylver_gpu::{
    DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XRGB8888, DirectScanoutDecision, DirectScanoutFallbackReason,
    DrmFormatModifier, GpuError, MemfdPanelHost, OutputScanoutCaps, OutputTransform,
    OverlayBlockerKind, ScanoutFormatModifier, VulkanHostContext, readback_texture_rgba,
};
use kylver_protocol::{
    ipc::{CaptureAction, CaptureEventPayload, CaptureTarget},
    shm_ring::{FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingWriter},
    wayland::client::{
        kylver_shell_manager_v1::{
            self, Edge, KeyboardInteractivity, KylverShellManagerV1, PanelLayer, PanelRole,
        },
        kylver_shell_panel_v1::{self, KylverShellPanelV1},
    },
};
use kylver_tokens::ThemeOverride;
use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, TextStyle, col, el, text};
use smithay::{
    backend::renderer::utils::with_renderer_surface_state, reexports::wayland_server::Display,
};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle,
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_compositor::{self, WlCompositor},
        wl_registry::{self, WlRegistry},
        wl_shm::{self, WlShm},
        wl_shm_pool::{self, WlShmPool},
        wl_surface::{self, WlSurface},
    },
};
use wayland_protocols::{
    wp::linux_dmabuf::zv1::client::{
        zwp_linux_buffer_params_v1::{self, Flags as DmabufFlags, ZwpLinuxBufferParamsV1},
        zwp_linux_dmabuf_v1::{self, ZwpLinuxDmabufV1},
    },
    xdg::shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::{self, XdgToplevel},
        xdg_wm_base::{self, XdgWmBase},
    },
};

#[derive(Clone)]
struct PanelModel {
    bg: Color,
    label: &'static str,
}

fn panel_view(model: &PanelModel, _: &mut Cx<PanelModel>) -> El {
    col().w_full().h_full().fill(model.bg).child(
        el().w_full().h(28.0).child(
            text(model.label)
                .font(TextStyle::new(16.0, 700.0))
                .color(Color::WHITE),
        ),
    )
}

#[derive(Default)]
struct MockShellClient {
    compositor: Option<WlCompositor>,
    manager: Option<KylverShellManagerV1>,
    gpu_reset_count: u32,
    frame_done_count: u32,
    capture_commands: Vec<(String, String)>,
}

impl Dispatch<WlRegistry, ()> for MockShellClient {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == "wl_compositor" && state.compositor.is_none() {
                state.compositor =
                    Some(registry.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
            } else if interface == "kylver_shell_manager_v1" && state.manager.is_none() {
                state.manager =
                    Some(registry.bind::<KylverShellManagerV1, _, _>(name, version.min(1), qh, ()));
            }
        }
    }
}

impl Dispatch<WlCompositor, ()> for MockShellClient {
    fn event(
        _state: &mut Self,
        _proxy: &WlCompositor,
        _event: wl_compositor::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSurface, ()> for MockShellClient {
    fn event(
        _state: &mut Self,
        _proxy: &WlSurface,
        _event: wl_surface::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<KylverShellManagerV1, ()> for MockShellClient {
    fn event(
        state: &mut Self,
        _proxy: &KylverShellManagerV1,
        event: kylver_shell_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            kylver_shell_manager_v1::Event::GpuReset => {
                state.gpu_reset_count += 1;
            }
            kylver_shell_manager_v1::Event::CaptureCommand { action, args_json } => {
                state.capture_commands.push((action, args_json));
            }
            _ => {}
        }
    }
}

impl Dispatch<KylverShellPanelV1, ()> for MockShellClient {
    fn event(
        state: &mut Self,
        _proxy: &KylverShellPanelV1,
        event: kylver_shell_panel_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if matches!(event, kylver_shell_panel_v1::Event::FrameDone { .. }) {
            state.frame_done_count += 1;
        }
    }
}

struct MountedPanel {
    _surface: WlSurface,
    panel: KylverShellPanelV1,
    writer: ShmRingWriter,
    runtime: Runtime<PanelModel>,
    glass: PanelGlassSpec,
    next_seq: u32,
}

impl MountedPanel {
    /// Re-uploads the full `R8` glyph atlas + Rune instances into `slot_idx` and commits a frame
    /// (simulating `kylver-shell` responding to `kylver_shell_manager_v1::gpu_reset`).
    fn commit_full_atlas_frame(&mut self, slot_idx: u32) {
        let _ = self.runtime.frame(0.0);
        let inst_bytes: &[u8] = bytemuck::cast_slice(self.runtime.instances.as_slice());
        let slot_usize = usize::try_from(slot_idx).expect("slot index fits usize");
        let inst_count = self
            .writer
            .write_slot_instances(slot_usize, inst_bytes)
            .expect("write slot instances");
        let atlas_w = rune::text::ATLAS_SIZE;
        let atlas_h = u32::try_from(self.runtime.text.atlas.data.len() / (atlas_w as usize))
            .expect("atlas height");
        let end_bytes = (atlas_h as usize) * (atlas_w as usize);
        self.writer
            .write_slot_atlas_rows(
                slot_usize,
                0,
                atlas_h,
                &self.runtime.text.atlas.data[..end_bytes],
            )
            .expect("write full atlas rows");
        let frame_seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        self.panel.commit_frame(
            slot_idx,
            frame_seq,
            inst_count,
            0,
            atlas_h,
            atlas_w,
            atlas_h,
            self.glass.blur_px,
            u32::from(self.glass.opacity_u8),
            0,
        );
    }
}

struct MockPanelSpec<'a> {
    panel_key: &'a str,
    layer: PanelLayer,
    role: PanelRole,
    geom: (i32, i32, u32, u32),
    bg: Color,
    label: &'static str,
    glass: PanelGlassSpec,
    visible: bool,
}

#[derive(Default)]
struct TestWaylandClient {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    dmabuf: Option<ZwpLinuxDmabufV1>,
    configured_count: u32,
}

impl Dispatch<WlRegistry, ()> for TestWaylandClient {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" if state.compositor.is_none() => {
                    state.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
                }
                "wl_shm" if state.shm.is_none() => {
                    state.shm = Some(registry.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" if state.wm_base.is_none() => {
                    state.wm_base =
                        Some(registry.bind::<XdgWmBase, _, _>(name, version.min(5), qh, ()));
                }
                "zwp_linux_dmabuf_v1" if state.dmabuf.is_none() => {
                    state.dmabuf =
                        Some(registry.bind::<ZwpLinuxDmabufV1, _, _>(name, version.min(4), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlCompositor, ()> for TestWaylandClient {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: wl_compositor::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlShm, ()> for TestWaylandClient {
    fn event(
        _: &mut Self,
        _: &WlShm,
        _: wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlShmPool, ()> for TestWaylandClient {
    fn event(
        _: &mut Self,
        _: &WlShmPool,
        _: wl_shm_pool::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlBuffer, ()> for TestWaylandClient {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        _: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSurface, ()> for TestWaylandClient {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgWmBase, ()> for TestWaylandClient {
    fn event(
        _: &mut Self,
        wm: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for TestWaylandClient {
    fn event(
        state: &mut Self,
        xdg_surf: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surf.ack_configure(serial);
            state.configured_count += 1;
        }
    }
}

impl Dispatch<XdgToplevel, ()> for TestWaylandClient {
    fn event(
        _: &mut Self,
        _: &XdgToplevel,
        _: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpLinuxDmabufV1, ()> for TestWaylandClient {
    fn event(
        _: &mut Self,
        _: &ZwpLinuxDmabufV1,
        _: zwp_linux_dmabuf_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpLinuxBufferParamsV1, ()> for TestWaylandClient {
    fn event(
        _: &mut Self,
        _: &ZwpLinuxBufferParamsV1,
        _: zwp_linux_buffer_params_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

fn pump<D: 'static>(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    queue: &mut EventQueue<D>,
    data: &mut D,
) {
    for _ in 0..8 {
        conn.flush().expect("client flush");
        display.dispatch_clients(state).expect("server dispatch");
        display.flush_clients().expect("server flush");
        let _ = queue.dispatch_pending(data);
        if let Some(guard) = conn.prepare_read() {
            let _ = guard.read();
        }
        let _ = queue.dispatch_pending(data);
    }
}

fn settle_springs(state: &mut KylverState) {
    for _ in 0..240 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }
}

fn connect_mock_shell(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> (
    Connection,
    EventQueue<MockShellClient>,
    MockShellClient,
    smithay::reexports::wayland_server::Client,
) {
    let (server_sock, client_sock) = UnixStream::pair().expect("UnixStream::pair");
    let server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell client");

    let conn = Connection::from_socket(client_sock).expect("shell connection");
    let mut queue = conn.new_event_queue::<MockShellClient>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = MockShellClient::default();
    pump(display, state, &conn, &mut queue, &mut client);
    assert!(client.compositor.is_some());
    assert!(client.manager.is_some());
    (conn, queue, client, server_client)
}

fn mount_mock_panel(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    queue: &mut EventQueue<MockShellClient>,
    client: &mut MockShellClient,
    spec: MockPanelSpec<'_>,
) -> MountedPanel {
    let qh = queue.handle();
    let compositor = client.compositor.as_ref().expect("wl_compositor");
    let manager = client.manager.as_ref().expect("kylver_shell_manager_v1");

    let surface = compositor.create_surface(&qh, ());
    let panel = manager.create_panel(
        &surface,
        None,
        spec.role,
        spec.layer,
        spec.panel_key.to_owned(),
        &qh,
        (),
    );
    panel.set_geometry(spec.geom.0, spec.geom.1, spec.geom.2, spec.geom.3);
    panel.set_exclusive_zone(Edge::None, 0);
    panel.set_keyboard_interactivity(KeyboardInteractivity::None);
    panel.set_visible(u32::from(spec.visible));

    let mut runtime = Runtime::new(
        PanelModel {
            bg: spec.bg,
            label: spec.label,
        },
        panel_view,
        (spec.geom.2 as f32, spec.geom.3 as f32),
        Env::new(true, 1.0),
    );
    runtime.set_font_smoothing(FontSmoothing::Off);
    runtime.set_transparent(true);
    let _ = runtime.frame(0.0);

    let layout = RingLayout::new(1024, rune::text::ATLAS_SIZE, 256).expect("ring layout");
    let writer = ShmRingWriter::create(spec.panel_key, layout).expect("create memfd ring");
    let inst_bytes: &[u8] = bytemuck::cast_slice(runtime.instances.as_slice());
    let inst_count = writer
        .write_slot_instances(0, inst_bytes)
        .expect("write instances");
    let atlas_h = u32::try_from(runtime.text.atlas.data.len() / (rune::text::ATLAS_SIZE as usize))
        .expect("atlas height");
    let (dirty_y0, dirty_y1) = if let Some((y0, y1)) = runtime.text.atlas.dirty.take() {
        let y1 = y1.min(atlas_h);
        let start = (y0 as usize) * (rune::text::ATLAS_SIZE as usize);
        let end = (y1 as usize) * (rune::text::ATLAS_SIZE as usize);
        writer
            .write_slot_atlas_rows(0, y0, y1, &runtime.text.atlas.data[start..end])
            .expect("write atlas rows");
        (y0, y1)
    } else {
        (0, 0)
    };

    let ring_fd = writer.try_clone_fd().expect("clone ring fd");
    panel.attach_ring(
        ring_fd.as_fd(),
        u32::try_from(writer.byte_size()).expect("ring bytes fit u32"),
    );
    let commit = FrameCommitMeta {
        slot_idx: 0,
        frame_seq: 1,
        instance_count: inst_count,
        atlas_dirty_y_start: dirty_y0,
        atlas_dirty_y_end: dirty_y1,
        atlas_width: rune::text::ATLAS_SIZE,
        atlas_height: atlas_h,
        glass: spec.glass,
        wants_next_frame: false,
    };
    panel.commit_frame(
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
    pump(display, state, conn, queue, client);

    MountedPanel {
        _surface: surface,
        panel,
        writer,
        runtime,
        glass: spec.glass,
        next_seq: 2,
    }
}

fn connect_wayland_client(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> (
    Connection,
    EventQueue<TestWaylandClient>,
    TestWaylandClient,
    smithay::reexports::wayland_server::Client,
) {
    let (server_sock, client_sock) = UnixStream::pair().expect("UnixStream::pair");
    let server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert Wayland client");

    let conn = Connection::from_socket(client_sock).expect("client connection");
    let mut queue = conn.new_event_queue::<TestWaylandClient>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut client = TestWaylandClient::default();
    pump(display, state, &conn, &mut queue, &mut client);
    assert!(client.compositor.is_some());
    assert!(client.shm.is_some());
    assert!(client.wm_base.is_some());
    (conn, queue, client, server_client)
}

struct SolidShmBuffer {
    _file: File,
    _pool: WlShmPool,
    buffer: WlBuffer,
}

/// Creates a solid-color `wl_shm::Format::Argb8888` buffer from an `[r, g, b, a]` RGBA8 color.
fn create_solid_shm_buffer(
    shm: &WlShm,
    qh: &QueueHandle<TestWaylandClient>,
    width: i32,
    height: i32,
    rgba: [u8; 4],
) -> SolidShmBuffer {
    let stride = width * 4;
    let total = (stride * height) as usize;
    // Little-endian ARGB8888 stores bytes in [B, G, R, A] order.
    let bgra = [rgba[2], rgba[1], rgba[0], rgba[3]];
    let mut pixels = vec![0_u8; total];
    for px in pixels.as_chunks_mut::<4>().0 {
        *px = bgra;
    }
    let mut file = tempfile::tempfile().expect("shm tempfile");
    file.write_all(&pixels).expect("write shm pixels");
    file.flush().expect("flush shm file");
    let pool = shm.create_pool(file.as_fd(), total as i32, qh, ());
    let buffer = pool.create_buffer(0, width, height, stride, wl_shm::Format::Argb8888, qh, ());
    SolidShmBuffer {
        _file: file,
        _pool: pool,
        buffer,
    }
}

struct WaylandWindowHandle {
    surface: WlSurface,
    _xdg_surface: XdgSurface,
    toplevel: XdgToplevel,
}

fn spawn_toplevel_window(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    queue: &mut EventQueue<TestWaylandClient>,
    client: &mut TestWaylandClient,
    title: &str,
) -> WaylandWindowHandle {
    let qh = queue.handle();
    let comp = client.compositor.as_ref().expect("wl_compositor").clone();
    let wm = client.wm_base.as_ref().expect("xdg_wm_base").clone();

    let surface = comp.create_surface(&qh, ());
    let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_title(title.to_owned());
    surface.commit();
    pump(display, state, conn, queue, client);

    WaylandWindowHandle {
        surface,
        _xdg_surface: xdg_surface,
        toplevel,
    }
}

fn create_offscreen_target(
    ctx: &VulkanHostContext,
    width: u32,
    height: u32,
) -> (wgpu::Texture, wgpu::TextureView) {
    let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("stage-b-e2e-target"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}

fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}

#[test]
fn stage_b_desktop_golden_pixels_ssd_roundness_pose_and_frosted_blur() {
    let out_w = 360_u32;
    let out_h = 240_u32;

    // Create a tempdir with two sandboxed Luau layouts: a clean single-rect tiling layout and a
    // rotated/scaled `WindowPose` layout so we exercise full Luau -> Core -> Spring -> GPU flow.
    let layout_dir = tempfile::tempdir().expect("layouts tempdir");
    let flat_dir = layout_dir.path().join("flat");
    let tilted_dir = layout_dir.path().join("tilted");
    fs::create_dir_all(&flat_dir).expect("create flat layout dir");
    fs::create_dir_all(&tilted_dir).expect("create tilted layout dir");

    fs::write(
        flat_dir.join("manifest.toml"),
        "id = \"test.flat\"\nname = \"Flat\"\nversion = \"0.1.0\"\nkind = \"layout\"\nentry = \"layout.luau\"\n",
    )
    .expect("write flat manifest");
    fs::write(
        flat_dir.join("layout.luau"),
        r#"--!strict
local Layout = {}
function Layout.compute(ctx)
	local poses = {}
	for i, win in ipairs(ctx.windows) do
		if not win.floating then
			poses[win.id] = {
				rect = { x = 16, y = 16, width = 140, height = 160 },
				scale = 1.0,
				anchor = { x = 0.5, y = 0.5 },
				rotation = 0.0,
				z_index = i - 1,
				opacity = 1.0,
				decorations = "tiling_border",
			}
		end
	end
	return poses
end
return Layout
"#,
    )
    .expect("write flat layout");

    fs::write(
        tilted_dir.join("manifest.toml"),
        "id = \"test.tilted\"\nname = \"Tilted\"\nversion = \"0.1.0\"\nkind = \"layout\"\nentry = \"layout.luau\"\n",
    )
    .expect("write tilted manifest");
    fs::write(
        tilted_dir.join("layout.luau"),
        r#"--!strict
local Layout = {}
function Layout.compute(ctx)
	local poses = {}
	for i, win in ipairs(ctx.windows) do
		if not win.floating then
			poses[win.id] = {
				rect = { x = 16, y = 16, width = 140, height = 160 },
				scale = 0.72,
				anchor = { x = 0.5, y = 0.5 },
				rotation = 0.45,
				z_index = i - 1,
				opacity = 1.0,
				decorations = "tiling_border",
			}
		end
	end
	return poses
end
return Layout
"#,
    )
    .expect("write tilted layout");

    let mut display: Display<KylverState> = Display::new().expect("Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-stage-b-golden-e2e".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        true,
        Some(layout_dir.path()),
        None,
        Some("test.flat"),
    )
    .expect("init KylverState");

    let (wl_conn, mut wl_queue, mut wl_client, _wl_sc) =
        connect_wayland_client(&mut display, &mut state);
    let shm = wl_client.shm.as_ref().expect("wl_shm").clone();
    let wl_qh = wl_queue.handle();

    // Window 1 (tiled): bright orange wl_shm surface with TilingBorder SSD chrome.
    let win1 = spawn_toplevel_window(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_client,
        "Tiled Orange",
    );
    let win1_buf = create_solid_shm_buffer(&shm, &wl_qh, 140, 160, [250, 125, 15, 255]);
    win1.surface.attach(Some(&win1_buf.buffer), 0, 0);
    win1.surface.damage_buffer(0, 0, 140, 160);
    win1.surface.commit();
    pump(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_client,
    );

    // Window 2 (floating): bright cyan wl_shm surface with FloatingTitlebar SSD chrome.
    let win2 = spawn_toplevel_window(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_client,
        "Floating Cyan",
    );
    let win2_id = *state.core.window_order().last().expect("second window id");
    state.dispatch(Action::ToggleFloating { id: win2_id });
    state.dispatch(Action::SetFloatingRect {
        id: win2_id,
        rect: Rect::new(184.0, 20.0, 156.0, 112.0),
    });
    let win2_buf = create_solid_shm_buffer(&shm, &wl_qh, 156, 112, [18, 224, 238, 255]);
    win2.surface.attach(Some(&win2_buf.buffer), 0, 0);
    win2.surface.damage_buffer(0, 0, 156, 112);
    win2.surface.commit();
    pump(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_client,
    );
    settle_springs(&mut state);

    // Out-of-process `kylver-shell` frosted-glass panel (`blur_px: 12`) straddling the bright
    // orange tiled window (`x = 16..156`) and dark canvas (`x = 156..260`) so backdrop blur
    // produces measurably warmer pixels over the orange half than over the dark half.
    let (shell_conn, mut shell_queue, mut shell_client, _shell_sc) =
        connect_mock_shell(&mut display, &mut state);
    let _glass_panel = mount_mock_panel(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
        MockPanelSpec {
            panel_key: "frosted-dock",
            layer: PanelLayer::Overlay,
            role: PanelRole::Panel,
            geom: (60, 140, 200, 72),
            bg: Color {
                r: 0.10,
                g: 0.14,
                b: 0.22,
                a: 0.35,
            },
            label: "KYLVER",
            glass: PanelGlassSpec {
                blur_px: 12,
                opacity_u8: 160,
            },
            visible: true,
        },
    );

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext on llvmpipe");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    let (out_tex, out_view) = create_offscreen_target(panel_host.context(), out_w, out_h);

    // --- Part A: Full composited desktop at 100% roundness ---
    let _ = state.theme_store.apply_override(&ThemeOverride {
        roundness: Some(1.0),
        ..Default::default()
    });
    let report = scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            StageBRenderOptions::display(),
        )
        .expect("render full Stage B desktop frame");
    assert_eq!(report.dirty_panels_encoded, 1);
    assert!(
        report.blur_stats.blur_passes_executed >= 1,
        "frosted panel (blur_px=12) must execute backdrop blur pass"
    );

    let rgba_100 = readback_texture_rgba(panel_host.context(), &out_tex, out_w, out_h)
        .expect("readback 100% roundness frame");

    // 1. Canvas background pixel outside all windows/panels and away from the (0, 0) cursor.
    let bg_px = pixel_at(&rgba_100, out_w, out_w - 4, out_h - 4);
    let expected_bg = kylver_tokens::SemanticTokens::default().surface.base;
    let exp_r = (expected_bg.r * 255.0).round() as u8;
    let exp_g = (expected_bg.g * 255.0).round() as u8;
    let exp_b = (expected_bg.b * 255.0).round() as u8;
    assert!(
        bg_px[0].abs_diff(exp_r) <= 3
            && bg_px[1].abs_diff(exp_g) <= 3
            && bg_px[2].abs_diff(exp_b) <= 3
            && bg_px[3] == 255,
        "canvas background should match default theme surface.base ({exp_r},{exp_g},{exp_b}), got {bg_px:?}"
    );

    // 2. Tiled orange window interior pixel.
    let tiled_px = pixel_at(&rgba_100, out_w, 70, 70);
    assert!(
        tiled_px[0] > 210 && tiled_px[1] > 95 && tiled_px[2] < 50,
        "tiled Window 1 interior must be bright orange, got {tiled_px:?}"
    );

    // 3. Floating cyan window content interior (below the 32px FloatingTitlebar chrome).
    let float_content_px = pixel_at(&rgba_100, out_w, 260, 88);
    assert!(
        float_content_px[0] < 55 && float_content_px[1] > 190 && float_content_px[2] > 205,
        "floating Window 2 content must be bright cyan, got {float_content_px:?}"
    );

    // 4. Floating Window 2 SSD titlebar chrome band (top 32px of rect y=20..52) is distinct from
    //    both the cyan client content and empty background, with bright Rune glyphs/buttons.
    let titlebar_px = pixel_at(&rgba_100, out_w, 260, 28);
    assert!(
        titlebar_px[1] < 140 && titlebar_px[2] < 150,
        "SSD titlebar band must render dark chrome rather than cyan client buffer, got {titlebar_px:?}"
    );
    let mut titlebar_bright_pixels = 0_u32;
    for y in 24..48 {
        for x in 190..334 {
            let p = pixel_at(&rgba_100, out_w, x, y);
            if u16::from(p[0]) + u16::from(p[1]) + u16::from(p[2]) > 340 {
                titlebar_bright_pixels += 1;
            }
        }
    }
    assert!(
        titlebar_bright_pixels > 20,
        "FloatingTitlebar Rune SSD chrome must render visible title text / control icons, got {titlebar_bright_pixels} bright pixels"
    );

    // 5. Frosted-glass panel (`x=60..260, y=140..212`) blurs orange window behind left side vs
    //    dark canvas behind right side.
    let glass_over_orange = pixel_at(&rgba_100, out_w, 100, 160);
    let glass_over_dark = pixel_at(&rgba_100, out_w, 220, 160);
    assert!(
        glass_over_orange[0] > glass_over_dark[0].saturating_add(45),
        "frosted-glass panel over orange window ({glass_over_orange:?}) must carry significantly more warm blurred red than over dark canvas ({glass_over_dark:?})"
    );
    // Frosted blur must soften the solid orange (250) behind the translucent glass panel.
    assert!(
        glass_over_orange[0] < tiled_px[0].saturating_sub(25),
        "frosted-glass panel ({glass_over_orange:?}) must attenuate/blend backdrop vs raw tiled orange ({tiled_px:?})"
    );

    // --- Part B: Parametric roundness comparison (0% square vs 100% rounded vs 200% pill) ---
    let count_clipped_corner_pixels = |rgba: &[u8]| -> u32 {
        let mut clipped = 0_u32;
        for dy in 0..24_u32 {
            for dx in 0..24_u32 {
                let p = pixel_at(rgba, out_w, 16 + dx, 16 + dy);
                // Unclipped tiled orange pixels have red > 160; clipped corner exposes dark bg.
                if p[0] < 120 {
                    clipped += 1;
                }
            }
        }
        clipped
    };

    let _ = state.theme_store.apply_override(&ThemeOverride {
        roundness: Some(0.0),
        ..Default::default()
    });
    scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            StageBRenderOptions::display(),
        )
        .expect("render 0% square roundness frame");
    let rgba_0 = readback_texture_rgba(panel_host.context(), &out_tex, out_w, out_h)
        .expect("readback 0% roundness frame");

    let _ = state.theme_store.apply_override(&ThemeOverride {
        roundness: Some(2.0),
        ..Default::default()
    });
    scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            StageBRenderOptions::display(),
        )
        .expect("render 200% pill roundness frame");
    let rgba_200 = readback_texture_rgba(panel_host.context(), &out_tex, out_w, out_h)
        .expect("readback 200% roundness frame");

    let corner_0 = pixel_at(&rgba_0, out_w, 18, 18);
    let corner_100 = pixel_at(&rgba_100, out_w, 18, 18);
    assert!(
        corner_0[0] > 180,
        "at 0% roundness, tiled top-left corner (18, 18) must be square orange, got {corner_0:?}"
    );
    assert!(
        corner_100[0] < 100,
        "at 100% roundness, tiled top-left corner (18, 18) must be SDF-clipped to background, got {corner_100:?}"
    );

    let clipped_0 = count_clipped_corner_pixels(&rgba_0);
    let clipped_100 = count_clipped_corner_pixels(&rgba_100);
    let clipped_200 = count_clipped_corner_pixels(&rgba_200);
    assert!(
        clipped_0 < clipped_100 && clipped_100 < clipped_200,
        "parametric roundness must clip strictly more corner pixels as roundness rises: 0%={clipped_0}, 100%={clipped_100}, 200%={clipped_200}"
    );

    // --- Part C: Rotated & scaled WindowPose via sandboxed Luau layout ---
    let _ = state.theme_store.apply_override(&ThemeOverride {
        roundness: Some(0.0),
        ..Default::default()
    });
    state
        .set_layout("test.tilted")
        .expect("switch to tilted Luau layout");
    settle_springs(&mut state);

    let win1_id = state.core.window_order()[0];
    let tilted_pose = state.visual_pose(win1_id).expect("tilted visual pose");
    assert!(
        (tilted_pose.rotation - 0.45).abs() < 0.02 && (tilted_pose.scale - 0.72).abs() < 0.02,
        "Luau layout must drive rotated/scaled WindowPose, got {tilted_pose:?}"
    );

    scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            StageBRenderOptions::display(),
        )
        .expect("render rotated/scaled WindowPose frame");
    let rgba_tilted = readback_texture_rgba(panel_host.context(), &out_tex, out_w, out_h)
        .expect("readback tilted frame");

    // Because Window 1 shrank to 72% and rotated 0.45 rad around its center (86, 96):
    // - Its center (86, 96) remains bright orange.
    // - Its original unrotated top-left corner (20, 20) is now dark canvas background!
    let tilted_center = pixel_at(&rgba_tilted, out_w, 86, 96);
    let former_corner = pixel_at(&rgba_tilted, out_w, 20, 20);
    assert!(
        tilted_center[0] > 210 && tilted_center[1] > 95,
        "center of rotated/scaled window must remain bright orange, got {tilted_center:?}"
    );
    assert!(
        former_corner[0] < 60,
        "original unrotated corner (20, 20) must be uncovered after scale=0.72 + rotation=0.45, got {former_corner:?}"
    );
}

#[test]
fn stage_b_direct_scanout_transition_sequence_and_fallback_stats() {
    let out_w = 1280_i32;
    let out_h = 720_i32;

    let mut display: Display<KylverState> = Display::new().expect("Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-stage-b-scanout-e2e".to_owned(),
        Size::new(out_w, out_h),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    // Advertise `zwp_linux_dmabuf_v1` with opaque `XRGB8888 + LINEAR`.
    let advertised = state.init_dmabuf_from_vulkan(
        &[DrmFormatModifier {
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
        }],
        None,
        None,
    );
    assert!(advertised, "zwp_linux_dmabuf_v1 must advertise XRGB8888");

    let (wl_conn, mut wl_queue, mut wl_client, _wl_sc) =
        connect_wayland_client(&mut display, &mut state);
    let dmabuf_global = wl_client
        .dmabuf
        .as_ref()
        .expect("client must bind zwp_linux_dmabuf_v1")
        .clone();
    let wl_qh = wl_queue.handle();

    // Create a real fullscreen opaque Wayland client window backed by a `zwp_linux_dmabuf_v1`
    // XRGB8888 buffer.
    let win = spawn_toplevel_window(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_client,
        "Fullscreen Game",
    );
    win.toplevel.set_fullscreen(None);
    pump(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_client,
    );

    let dmabuf_file = tempfile::tempfile().expect("dmabuf backing fd");
    dmabuf_file
        .set_len((out_w as u64) * (out_h as u64) * 4)
        .expect("resize dmabuf file");
    let params = dmabuf_global.create_params(&wl_qh, ());
    params.add(dmabuf_file.as_fd(), 0, 0, (out_w * 4) as u32, 0, 0);
    let dmabuf_buf = params.create_immed(
        out_w,
        out_h,
        DRM_FORMAT_XRGB8888,
        DmabufFlags::empty(),
        &wl_qh,
        (),
    );
    win.surface.attach(Some(&dmabuf_buf), 0, 0);
    win.surface.commit();
    pump(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_client,
    );
    settle_springs(&mut state);

    let win_id = state.core.window_order()[0];
    let server_surf = state
        .windows
        .get(&win_id)
        .and_then(ManagedWindow::wl_surface)
        .expect("fullscreen wl_surface");
    let expected_buf_id = with_renderer_surface_state(&server_surf, |rs| {
        let b = rs.buffer().expect("attached dmabuf wl_buffer");
        state
            .lookup_client_buffer_id(b)
            .expect("KylverState must track committed DMA-BUF ClientBufferId")
    })
    .expect("renderer surface state");

    // Connect a trusted shell and mount a initially-hidden `kylver.osd` HUD panel.
    let (shell_conn, mut shell_queue, mut shell_client, _shell_sc) =
        connect_mock_shell(&mut display, &mut state);
    let osd_panel = mount_mock_panel(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
        MockPanelSpec {
            panel_key: "kylver.osd",
            layer: PanelLayer::Overlay,
            role: PanelRole::Hud,
            geom: (540, 600, 200, 56),
            bg: Color {
                r: 0.12,
                g: 0.14,
                b: 0.20,
                a: 0.92,
            },
            label: "VOL 80%",
            glass: PanelGlassSpec {
                blur_px: 12,
                opacity_u8: 235,
            },
            visible: false,
        },
    );

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

    let caps = OutputScanoutCaps {
        output_size: Size::new(out_w, out_h),
        scale: 1.0,
        transform: OutputTransform::Normal,
        primary_plane_formats: vec![ScanoutFormatModifier::new(
            DRM_FORMAT_XRGB8888,
            DRM_FORMAT_MOD_LINEAR,
        )],
        supports_explicit_sync: true,
        has_hardware_cursor: true,
        has_ctm_color_override: false,
        supports_async_flip: false,
        tearing_policy: kylver_gpu::TearingPolicy::Off,
    };

    // Frame 1: Fullscreen opaque candidate with OSD hidden -> DirectScanout!
    let d1 = scene_host.evaluate_output_scanout(&state, &caps);
    assert_eq!(
        d1,
        DirectScanoutDecision::DirectScanout {
            window_id: win_id,
            buffer_id: expected_buf_id.0,
            format: ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
            allow_async_flip: false,
        }
    );
    assert_eq!(scene_host.scanout_stats.total_frames, 1);
    assert_eq!(scene_host.scanout_stats.scanout_frames, 1);
    assert_eq!(scene_host.scanout_stats.composite_frames, 0);
    assert!(scene_host.scanout_stats.is_currently_scanning_out());

    // Frame 2: `kylver.osd` becomes visible -> Composite(ObstructedByOverlay(HudOrOsd))!
    osd_panel.panel.set_visible(1);
    pump(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
    );
    let d2 = scene_host.evaluate_output_scanout(&state, &caps);
    assert_eq!(
        d2,
        DirectScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::ObstructedByOverlay(OverlayBlockerKind::HudOrOsd),
        }
    );
    assert_eq!(scene_host.scanout_stats.total_frames, 2);
    assert_eq!(scene_host.scanout_stats.scanout_frames, 1);
    assert_eq!(scene_host.scanout_stats.composite_frames, 1);
    assert!(!scene_host.scanout_stats.is_currently_scanning_out());

    // Frame 3: `kylver.osd` hides again -> DirectScanout re-engages!
    osd_panel.panel.set_visible(0);
    pump(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
    );
    let d3 = scene_host.evaluate_output_scanout(&state, &caps);
    assert_eq!(d3, d1);
    assert_eq!(scene_host.scanout_stats.total_frames, 3);
    assert_eq!(scene_host.scanout_stats.scanout_frames, 2);
    assert_eq!(scene_host.scanout_stats.composite_frames, 1);
    assert!(scene_host.scanout_stats.is_currently_scanning_out());

    // Runtime DRM fallback reclassification: calling `record_direct_scanout_fallback` after a
    // DirectScanout decision reclassifies Frame 3 in-place without inflating `total_frames`.
    scene_host
        .record_direct_scanout_fallback(DirectScanoutFallbackReason::UnsupportedFormatOrModifier);
    assert_eq!(scene_host.scanout_stats.total_frames, 3);
    assert_eq!(scene_host.scanout_stats.scanout_frames, 1);
    assert_eq!(scene_host.scanout_stats.composite_frames, 2);
    assert!(!scene_host.scanout_stats.is_currently_scanning_out());
    assert_eq!(
        scene_host.scanout_stats.last_decision,
        Some(DirectScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::UnsupportedFormatOrModifier,
        })
    );
}

#[test]
fn stage_b_e2e_gpu_lost_recovery_rebuilds_pipeline_and_shell_glyphs() {
    let out_w = 320_u32;
    let out_h = 200_u32;

    let mut display: Display<KylverState> = Display::new().expect("Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-stage-b-gpu-lost-e2e".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let (wl_conn, mut wl_queue, mut wl_client, _wl_sc) =
        connect_wayland_client(&mut display, &mut state);
    let shm = wl_client.shm.as_ref().expect("wl_shm").clone();
    let wl_qh = wl_queue.handle();

    let win = spawn_toplevel_window(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_client,
        "Recovery App",
    );
    let win_id = state.core.window_order()[0];
    state.dispatch(Action::ToggleFloating { id: win_id });
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(20.0, 56.0, 200.0, 120.0),
    });
    let win_buf = create_solid_shm_buffer(&shm, &wl_qh, 200, 120, [30, 110, 245, 255]);
    win.surface.attach(Some(&win_buf.buffer), 0, 0);
    win.surface.damage_buffer(0, 0, 200, 120);
    win.surface.commit();
    pump(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_client,
    );
    settle_springs(&mut state);

    let (shell_conn, mut shell_queue, mut shell_client, _shell_sc) =
        connect_mock_shell(&mut display, &mut state);
    let mut top_bar = mount_mock_panel(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
        MockPanelSpec {
            panel_key: "top-bar",
            layer: PanelLayer::Bar,
            role: PanelRole::Bar,
            geom: (0, 0, out_w, 32),
            bg: Color {
                r: 0.08,
                g: 0.45,
                b: 0.22,
                a: 1.0,
            },
            label: "KYLVER GPU OK",
            glass: PanelGlassSpec {
                blur_px: 0,
                opacity_u8: 255,
            },
            visible: true,
        },
    );

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    let (out_tex, out_view) = create_offscreen_target(panel_host.context(), out_w, out_h);

    // 1. Pre-loss frame renders cleanly.
    let pre_report = scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            StageBRenderOptions::display(),
        )
        .expect("pre-loss frame must succeed");
    assert_eq!(pre_report.dirty_panels_encoded, 1);
    state.shell.flush_frame_dones();
    pump(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
    );

    // 2. Simulate mid-session `GPU_LOST`.
    panel_host.context().mark_lost();
    assert!(panel_host.gpu_lost());
    let lost_err = scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            StageBRenderOptions::display(),
        )
        .expect_err("render while GPU_LOST must return GpuError::DeviceLost");
    assert!(matches!(lost_err, GpuError::DeviceLost));

    // Drop old render target views/textures before recreating the Vulkan device.
    drop(out_view);
    drop(out_tex);

    // 3. Execute full Stage B recovery sequence.
    scene_host
        .reset_for_gpu_lost(&mut panel_host)
        .expect("reset_for_gpu_lost must recreate VulkanHostContext and SceneCompositor");
    assert!(!panel_host.gpu_lost());
    let _ = state.init_dmabuf_from_vulkan(panel_host.context().drm_format_modifiers(), None, None);
    state.shell.send_gpu_reset();
    pump(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
    );
    assert_eq!(
        shell_client.gpu_reset_count, 1,
        "kylver-shell must receive kylver_shell_manager_v1::gpu_reset"
    );

    // 4. Shell responds to `gpu_reset` by re-uploading its full R8 glyph atlas and committing.
    top_bar.commit_full_atlas_frame(1);
    pump(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
    );

    // 5. Render post-recovery frame on the fresh Vulkan device and verify intact client + SSD +
    //    shell glyph pixels!
    let (recovered_tex, recovered_view) =
        create_offscreen_target(panel_host.context(), out_w, out_h);
    let post_report = scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &recovered_view,
            Some(&recovered_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            StageBRenderOptions::display(),
        )
        .expect("post-recovery frame must succeed");
    assert_eq!(post_report.dirty_panels_encoded, 1);

    let rgba = readback_texture_rgba(panel_host.context(), &recovered_tex, out_w, out_h)
        .expect("readback post-recovery frame");

    // Client window interior is still intact bright blue.
    let win_px = pixel_at(&rgba, out_w, 120, 128);
    assert!(
        win_px[0] < 60 && win_px[1] > 80 && win_px[2] > 210,
        "client window pixels must recover intact after GPU_LOST, got {win_px:?}"
    );

    // SSD FloatingTitlebar chrome band (`y=56..88`) is intact with visible glyphs/buttons.
    let mut ssd_bright = 0_u32;
    for y in 60..84 {
        for x in 24..216 {
            let p = pixel_at(&rgba, out_w, x, y);
            if u16::from(p[0]) + u16::from(p[1]) + u16::from(p[2]) > 340 {
                ssd_bright += 1;
            }
        }
    }
    assert!(
        ssd_bright > 15,
        "SSD titlebar chrome must re-render cleanly after GPU_LOST, got {ssd_bright} bright pixels"
    );

    // Shell bar background is green (Rune linear Color -> sRGB ~[80, 179, 129]) AND white Rune
    // glyphs re-uploaded cleanly!
    let bar_bg = pixel_at(&rgba, out_w, 290, 16);
    assert!(
        bar_bg[1] > 150 && bar_bg[1] > bar_bg[0].saturating_add(70),
        "recovered shell bar background must be green, got {bar_bg:?}"
    );
    let mut shell_glyph_pixels = 0_u32;
    for y in 2..28 {
        for x in 2..180 {
            let p = pixel_at(&rgba, out_w, x, y);
            if p[0] > 180 && p[1] > 180 && p[2] > 180 {
                shell_glyph_pixels += 1;
            }
        }
    }
    assert!(
        shell_glyph_pixels > 25,
        "recovered shell bar must render crisp white Rune glyphs after gpu_reset atlas re-upload, got {shell_glyph_pixels}"
    );
}

#[test]
fn stage_b_unified_client_buffer_id_eviction_has_zero_mismatch() {
    let out_w = 160_u32;
    let out_h = 120_u32;

    let mut display: Display<KylverState> = Display::new().expect("Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-stage-b-unified-id-e2e".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let (wl_conn, mut wl_queue, mut wl_client, _wl_sc) =
        connect_wayland_client(&mut display, &mut state);
    let shm = wl_client.shm.as_ref().expect("wl_shm").clone();
    let wl_qh = wl_queue.handle();

    let win = spawn_toplevel_window(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_client,
        "Unified ID Window",
    );
    let buf1 = create_solid_shm_buffer(&shm, &wl_qh, 80, 60, [240, 30, 30, 255]);
    let buf2 = create_solid_shm_buffer(&shm, &wl_qh, 80, 60, [30, 240, 60, 255]);

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    let (out_tex, out_view) = create_offscreen_target(panel_host.context(), out_w, out_h);

    let win_id = state.core.window_order()[0];
    let server_surf = state
        .windows
        .get(&win_id)
        .and_then(ManagedWindow::wl_surface)
        .expect("server wl_surface");

    // 1. Commit buffer 1 and render through StageBSceneHost.
    win.surface.attach(Some(&buf1.buffer), 0, 0);
    win.surface.damage_buffer(0, 0, 80, 60);
    win.surface.commit();
    pump(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_client,
    );
    settle_springs(&mut state);

    let id1 = with_renderer_surface_state(&server_surf, |rs| {
        let b = rs.buffer().expect("attached buf1");
        state
            .lookup_client_buffer_id(b)
            .expect("KylverState must assign ClientBufferId on commit")
    })
    .expect("renderer surface state");

    scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            StageBRenderOptions::display(),
        )
        .expect("render frame 1 with buf1");
    assert!(
        scene_host.shm_cache.contains(id1),
        "StageBSceneHost must cache buf1 under KylverState's exact ClientBufferId {id1}"
    );

    // 2. Commit buffer 2 and render through StageBSceneHost.
    win.surface.attach(Some(&buf2.buffer), 0, 0);
    win.surface.damage_buffer(0, 0, 80, 60);
    win.surface.commit();
    pump(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_client,
    );

    let id2 = with_renderer_surface_state(&server_surf, |rs| {
        let b = rs.buffer().expect("attached buf2");
        state
            .lookup_client_buffer_id(b)
            .expect("KylverState must assign ClientBufferId for buf2")
    })
    .expect("renderer surface state");
    assert_ne!(id1, id2);

    scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            StageBRenderOptions::display(),
        )
        .expect("render frame 2 with buf2");
    assert!(scene_host.shm_cache.contains(id1));
    assert!(scene_host.shm_cache.contains(id2));

    // 3. Destroy buf1 on the Wayland client and feed `state.take_evicted_client_buffers()`
    //    directly into `scene_host.evict_client_buffers(&evicted)`.
    buf1.buffer.destroy();
    pump(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_client,
    );

    let evicted = state.take_evicted_client_buffers();
    assert_eq!(
        evicted,
        vec![id1],
        "KylverState must emit exact ClientBufferId for destroyed buf1"
    );
    scene_host.evict_client_buffers(&evicted);

    assert!(
        !scene_host.shm_cache.contains(id1),
        "evicting KylverState's ID must remove buf1 directly from StageBSceneHost::shm_cache"
    );
    assert!(
        scene_host.shm_cache.contains(id2),
        "live buf2 must remain intact in StageBSceneHost::shm_cache"
    );
}

#[test]
fn stage_b_wgpu_capture_excludes_capture_overlay_and_hud_preserving_scene_and_ssd() {
    let out_w = 320_u32;
    let out_h = 200_u32;

    let mut display: Display<KylverState> = Display::new().expect("Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-stage-b-capture-exclusion-e2e".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let (wl_conn, mut wl_queue, mut wl_client, _wl_sc) =
        connect_wayland_client(&mut display, &mut state);
    let shm = wl_client.shm.as_ref().expect("wl_shm").clone();
    let wl_qh = wl_queue.handle();

    // Floating bright emerald green window with FloatingTitlebar SSD chrome.
    let win = spawn_toplevel_window(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_client,
        "Emerald Window",
    );
    let win_id = state.core.window_order()[0];
    state.dispatch(Action::ToggleFloating { id: win_id });
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(30.0, 44.0, 240.0, 136.0),
    });
    let win_buf = create_solid_shm_buffer(&shm, &wl_qh, 240, 136, [25, 225, 90, 255]);
    win.surface.attach(Some(&win_buf.buffer), 0, 0);
    win.surface.damage_buffer(0, 0, 240, 136);
    win.surface.commit();
    pump(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_client,
    );
    settle_springs(&mut state);

    // Mount:
    // - normal `top-bar` shell panel (bright blue) -> MUST be preserved in capture
    // - `capture-overlay` (bright red) over left half of window -> MUST be excluded from capture
    // - `capture-hud` (bright magenta) over right half of window -> MUST be excluded from capture
    let (shell_conn, mut shell_queue, mut shell_client, _shell_sc) =
        connect_mock_shell(&mut display, &mut state);
    let _normal_bar = mount_mock_panel(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
        MockPanelSpec {
            panel_key: "top-bar",
            layer: PanelLayer::Bar,
            role: PanelRole::Bar,
            geom: (0, 0, out_w, 28),
            bg: Color {
                r: 0.10,
                g: 0.28,
                b: 0.90,
                a: 1.0,
            },
            label: "BAR",
            glass: PanelGlassSpec {
                blur_px: 0,
                opacity_u8: 255,
            },
            visible: true,
        },
    );
    let _capture_overlay = mount_mock_panel(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
        MockPanelSpec {
            panel_key: CAPTURE_OVERLAY_PANEL_KEY,
            layer: PanelLayer::Overlay,
            role: PanelRole::Panel,
            geom: (40, 88, 90, 70),
            bg: Color {
                r: 0.96,
                g: 0.06,
                b: 0.06,
                a: 1.0,
            },
            label: "OVERLAY",
            glass: PanelGlassSpec {
                blur_px: 0,
                opacity_u8: 255,
            },
            visible: true,
        },
    );
    let _capture_hud = mount_mock_panel(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
        MockPanelSpec {
            panel_key: CAPTURE_HUD_PANEL_KEY,
            layer: PanelLayer::Overlay,
            role: PanelRole::Hud,
            geom: (160, 88, 90, 70),
            bg: Color {
                r: 0.95,
                g: 0.05,
                b: 0.90,
                a: 1.0,
            },
            label: "REC",
            glass: PanelGlassSpec {
                blur_px: 0,
                opacity_u8: 255,
            },
            visible: true,
        },
    );

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    let (out_tex, out_view) = create_offscreen_target(panel_host.context(), out_w, out_h);

    // 1. Live display frame DOES include `capture-overlay` (red) and `capture-hud` (magenta).
    scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            StageBRenderOptions::display(),
        )
        .expect("render live display frame");
    let display_rgba = readback_texture_rgba(panel_host.context(), &out_tex, out_w, out_h)
        .expect("readback display frame");
    let live_overlay_px = pixel_at(&display_rgba, out_w, 85, 125);
    let live_hud_px = pixel_at(&display_rgba, out_w, 205, 125);
    assert!(
        live_overlay_px[0] > 220 && live_overlay_px[0] > live_overlay_px[1].saturating_add(140),
        "live display must show red capture-overlay, got {live_overlay_px:?}"
    );
    assert!(
        live_hud_px[0] > 220
            && live_hud_px[2] > 200
            && live_hud_px[0] > live_hud_px[1].saturating_add(140),
        "live display must show magenta capture-hud, got {live_hud_px:?}"
    );

    // 2. Run `process_wgpu_captures` for a FullScreen PNG screenshot and verify BOTH
    //    `capture-overlay` and `capture-hud` are excluded while the emerald window, SSD chrome,
    //    and normal `top-bar` are captured accurately!
    let dir = tempfile::tempdir().expect("capture tempdir");
    let png_path = dir.path().join("stage-b-excluded-capture.png");
    let _ = state
        .execute_capture_action(CaptureAction::Screenshot {
            target: CaptureTarget::FullScreen,
            include_cursor: false,
            copy_to_clipboard: false,
            save_path: Some(png_path.to_string_lossy().into_owned()),
        })
        .expect("queue screenshot");

    state.process_wgpu_captures(
        &mut scene_host,
        &mut panel_host,
        Some((&out_tex, wgpu::TextureFormat::Rgba8Unorm, (out_w, out_h))),
        false,
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saved = false;
    while Instant::now() < deadline {
        if state.capture.poll_completions().into_iter().any(|ev| {
            matches!(
                ev,
                CaptureEventPayload::ScreenshotSaved {
                    width,
                    height,
                    ..
                } if width == out_w && height == out_h
            )
        }) {
            saved = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(saved, "ScreenshotSaved completion event did not arrive");

    let img = image::open(&png_path)
        .expect("decode captured PNG")
        .to_rgba8();
    assert_eq!(img.dimensions(), (out_w, out_h));

    // Both excluded capture-UI spots must reveal the underlying bright emerald green client window!
    let under_overlay = img.get_pixel(85, 125).0;
    let under_hud = img.get_pixel(205, 125).0;
    assert!(
        under_overlay[1] > 190 && under_overlay[0] < 60,
        "capture-overlay must be excluded, revealing emerald window pixels, got {under_overlay:?}"
    );
    assert!(
        under_hud[1] > 190 && under_hud[0] < 60 && under_hud[2] < 130,
        "capture-hud must be excluded, revealing emerald window pixels, got {under_hud:?}"
    );

    // Normal `top-bar` blue panel MUST remain visible in captured PNG.
    let bar_px = img.get_pixel(260, 14).0;
    assert!(
        bar_px[2] > 200 && bar_px[2] > bar_px[0].saturating_add(100),
        "normal top-bar shell panel must remain in captured PNG, got {bar_px:?}"
    );

    // Floating SSD titlebar chrome (`y=44..76`) MUST remain intact in captured PNG.
    let mut ssd_bright = 0_u32;
    for y in 48..72 {
        for x in 34..266 {
            let p = img.get_pixel(x, y).0;
            if u16::from(p[0]) + u16::from(p[1]) + u16::from(p[2]) > 340 {
                ssd_bright += 1;
            }
        }
    }
    assert!(
        ssd_bright > 15,
        "SSD titlebar chrome must be captured intact in PNG, got {ssd_bright} bright pixels"
    );
}

// The pointer starts at the output center, where these tests sample panel colors.
const DISPLAY_WITHOUT_CURSOR: StageBRenderOptions = StageBRenderOptions {
    include_cursor: false,
    ..StageBRenderOptions::display()
};

#[test]
fn stage_b_screenshot_captures_open_start_menu_beneath_excluded_capture_overlay() {
    let out_w = 320_u32;
    let out_h = 200_u32;
    let mut display: Display<KylverState> = Display::new().expect("Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-stage-b-start-menu-capture-e2e".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let (shell_conn, mut shell_queue, mut shell_client, _shell_sc) =
        connect_mock_shell(&mut display, &mut state);

    // Deliberately mount `capture-overlay` BEFORE `launcher` (both on `PanelLayer::Overlay`) so
    // `launcher` gets a higher `PanelId`. `capture-overlay` must still composite ABOVE `launcher`
    // in the live display frame while being excluded from the captured screenshot PNG so the open
    // Start Menu is preserved in the screenshot!
    let _capture_overlay = mount_mock_panel(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
        MockPanelSpec {
            panel_key: CAPTURE_OVERLAY_PANEL_KEY,
            layer: PanelLayer::Overlay,
            role: PanelRole::Modal,
            geom: (0, 0, out_w, out_h),
            bg: Color {
                r: 0.95,
                g: 0.06,
                b: 0.06,
                a: 1.0,
            },
            label: "CAPTURE",
            glass: PanelGlassSpec {
                blur_px: 0,
                opacity_u8: 255,
            },
            visible: true,
        },
    );
    let _start_menu = mount_mock_panel(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
        MockPanelSpec {
            panel_key: "launcher",
            layer: PanelLayer::Overlay,
            role: PanelRole::Launcher,
            geom: (60, 40, 200, 120),
            bg: Color {
                r: 0.06,
                g: 0.72,
                b: 0.96,
                a: 1.0,
            },
            label: "MENU",
            glass: PanelGlassSpec {
                blur_px: 0,
                opacity_u8: 255,
            },
            visible: true,
        },
    );

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    let (out_tex, out_view) = create_offscreen_target(panel_host.context(), out_w, out_h);

    // 1. Live display frame MUST show red `capture-overlay` ON TOP of cyan Start Menu.
    scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            DISPLAY_WITHOUT_CURSOR,
        )
        .expect("render live display frame");
    let display_rgba = readback_texture_rgba(panel_host.context(), &out_tex, out_w, out_h)
        .expect("readback display frame");
    let live_center = pixel_at(&display_rgba, out_w, 160, 100);
    assert!(
        live_center[0] > 220 && live_center[0] > live_center[2].saturating_add(140),
        "live display must composite red capture-overlay above Start Menu, got {live_center:?}"
    );

    // 2. Captured screenshot PNG MUST exclude `capture-overlay` and capture cyan Start Menu cleanly!
    let dir = tempfile::tempdir().expect("capture tempdir");
    let png_path = dir.path().join("start-menu-screenshot.png");
    let _ = state
        .execute_capture_action(CaptureAction::Screenshot {
            target: CaptureTarget::FullScreen,
            include_cursor: false,
            copy_to_clipboard: false,
            save_path: Some(png_path.to_string_lossy().into_owned()),
        })
        .expect("queue screenshot");

    state.process_wgpu_captures(
        &mut scene_host,
        &mut panel_host,
        Some((&out_tex, wgpu::TextureFormat::Rgba8Unorm, (out_w, out_h))),
        false,
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saved = false;
    while Instant::now() < deadline {
        if state.capture.poll_completions().into_iter().any(|ev| {
            matches!(
                ev,
                CaptureEventPayload::ScreenshotSaved {
                    width,
                    height,
                    ..
                } if width == out_w && height == out_h
            )
        }) {
            saved = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(saved, "ScreenshotSaved completion event did not arrive");

    let img = image::open(&png_path)
        .expect("decode captured PNG")
        .to_rgba8();
    assert_eq!(img.dimensions(), (out_w, out_h));

    let captured_menu_px = img.get_pixel(160, 100).0;
    assert!(
        captured_menu_px[2] > 210 && captured_menu_px[1] > 180 && captured_menu_px[0] < 90,
        "captured PNG must preserve cyan Start Menu beneath excluded capture-overlay, got {captured_menu_px:?}"
    );
}

#[test]
fn stage_b_commit_then_destroy_wl_buffer_reuses_retired_id_without_leaking() {
    let out_w = 160_u32;
    let out_h = 120_u32;

    let mut display: Display<KylverState> = Display::new().expect("Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-stage-b-commit-destroy-e2e".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let (wl_conn, mut wl_queue, mut wl_client, _wl_sc) =
        connect_wayland_client(&mut display, &mut state);
    let shm = wl_client.shm.as_ref().expect("wl_shm").clone();
    let wl_qh = wl_queue.handle();

    let win = spawn_toplevel_window(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_client,
        "Commit Then Destroy",
    );
    let buf1 = create_solid_shm_buffer(&shm, &wl_qh, 140, 100, [240, 30, 30, 255]);
    let buf2 = create_solid_shm_buffer(&shm, &wl_qh, 140, 100, [30, 235, 65, 255]);

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    let (out_tex, out_view) = create_offscreen_target(panel_host.context(), out_w, out_h);

    // 1. Legal Wayland sequence: `attach(buf1) -> commit() -> buf1.destroy()` while keeping the
    //    surface mapped.
    win.surface.attach(Some(&buf1.buffer), 0, 0);
    win.surface.damage_buffer(0, 0, 140, 100);
    win.surface.commit();
    buf1.buffer.destroy();
    pump(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_client,
    );
    settle_springs(&mut state);

    let evicted_before_render = state.take_evicted_client_buffers();
    scene_host.evict_client_buffers(&evicted_before_render);

    // 2. Render Frame 1 and Frame 2 with the destroyed-but-mapped buffer: `shm_cache` MUST stay
    //    bounded at exactly 1 entry (zero per-frame texture leak!).
    scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            DISPLAY_WITHOUT_CURSOR,
        )
        .expect("render frame 1 with retired buf1");
    assert_eq!(
        scene_host.shm_cache.len(),
        1,
        "retired buf1 must occupy exactly 1 ShmTextureCache entry on frame 1"
    );

    scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            DISPLAY_WITHOUT_CURSOR,
        )
        .expect("render frame 2 with retired buf1");
    assert_eq!(
        scene_host.shm_cache.len(),
        1,
        "subsequent frames with the same retired buf1 must reuse its ID with zero leak"
    );

    let rgba_f2 = readback_texture_rgba(panel_host.context(), &out_tex, out_w, out_h)
        .expect("readback frame 2");
    let f2_px = pixel_at(&rgba_f2, out_w, 80, 60);
    assert!(
        f2_px[0] > 200 && f2_px[1] < 60,
        "retired buf1 must still render bright red pixels on frame 2, got {f2_px:?}"
    );

    // 3. Replace with live `buf2` (`attach(buf2) -> commit()`) and render Frame 3: the retired
    //    `buf1` GPU texture MUST be evicted immediately, keeping `shm_cache.len() == 1`!
    win.surface.attach(Some(&buf2.buffer), 0, 0);
    win.surface.damage_buffer(0, 0, 140, 100);
    win.surface.commit();
    pump(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_client,
    );

    let win_id = state.core.window_order()[0];
    let server_surf = state
        .windows
        .get(&win_id)
        .and_then(ManagedWindow::wl_surface)
        .expect("server wl_surface");
    let id2 = with_renderer_surface_state(&server_surf, |rs| {
        let b = rs.buffer().expect("attached buf2");
        state
            .lookup_client_buffer_id(b)
            .expect("live buf2 ClientBufferId")
    })
    .expect("renderer surface state");

    scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            DISPLAY_WITHOUT_CURSOR,
        )
        .expect("render frame 3 with live buf2");
    assert_eq!(
        scene_host.shm_cache.len(),
        1,
        "replacing retired buf1 with live buf2 must evict retired buf1 immediately"
    );
    assert!(scene_host.shm_cache.contains(id2));

    let rgba_f3 = readback_texture_rgba(panel_host.context(), &out_tex, out_w, out_h)
        .expect("readback frame 3");
    let f3_px = pixel_at(&rgba_f3, out_w, 80, 60);
    assert!(
        f3_px[1] > 190 && f3_px[0] < 60,
        "live buf2 must render bright green pixels on frame 3, got {f3_px:?}"
    );

    // 4. Destroy `buf2` while mapped, render Frame 4 (caches retired `buf2`), then unmap the
    //    surface (`attach(None) -> commit()`) and render Frame 5 -> `shm_cache` drains to 0!
    buf2.buffer.destroy();
    pump(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_client,
    );
    let evicted2 = state.take_evicted_client_buffers();
    scene_host.evict_client_buffers(&evicted2);

    scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            DISPLAY_WITHOUT_CURSOR,
        )
        .expect("render frame 4 with retired buf2");
    assert_eq!(scene_host.shm_cache.len(), 1);

    win.surface.attach(None, 0, 0);
    win.surface.commit();
    pump(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_client,
    );

    scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            DISPLAY_WITHOUT_CURSOR,
        )
        .expect("render frame 5 after unmap");
    assert!(
        scene_host.shm_cache.is_empty(),
        "unmapping a surface holding a retired buffer must evict its GPU texture cleanly"
    );
}

#[test]
fn stage_b_frozen_screenshot_preserves_dismissed_popover_and_releases_on_completion() {
    use kylver_protocol::ipc::CaptureOverlayMode;

    let out_w = 320_u32;
    let out_h = 200_u32;
    let mut display: Display<KylverState> = Display::new().expect("Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-stage-b-frozen-screenshot-e2e".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let (shell_conn, mut shell_queue, mut shell_client, _shell_sc) =
        connect_mock_shell(&mut display, &mut state);

    // Mount hidden `capture-overlay` (translucent dark scrim so frozen content shows through)
    // and a visible bright magenta popover panel that will be dismissed right after freeze.
    let capture_overlay = mount_mock_panel(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
        MockPanelSpec {
            panel_key: CAPTURE_OVERLAY_PANEL_KEY,
            layer: PanelLayer::Overlay,
            role: PanelRole::Modal,
            geom: (0, 0, out_w, out_h),
            bg: Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.25,
            },
            label: "CAPTURE",
            glass: PanelGlassSpec {
                blur_px: 0,
                opacity_u8: 255,
            },
            visible: false,
        },
    );
    let popover = mount_mock_panel(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
        MockPanelSpec {
            panel_key: "luau-panel",
            layer: PanelLayer::Top,
            role: PanelRole::Panel,
            geom: (60, 40, 200, 120),
            bg: Color {
                r: 0.94,
                g: 0.08,
                b: 0.88,
                a: 1.0,
            },
            label: "POPOVER",
            glass: PanelGlassSpec {
                blur_px: 0,
                opacity_u8: 255,
            },
            visible: true,
        },
    );

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    let (out_tex, out_view) = create_offscreen_target(panel_host.context(), out_w, out_h);

    // 1. Trigger screenshot overlay (`Print` / `Mod+Shift+S` path). Because `headless_mode` is
    //    `false`, the compositor must queue a freeze BEFORE notifying `kylver-shell` so focus
    //    changes cannot dismiss the popover prior to snapshotting.
    let _ = state
        .execute_capture_action(CaptureAction::Overlay {
            mode: Some(CaptureOverlayMode::Screenshot),
        })
        .expect("queue frozen capture overlay");
    pump(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
    );
    assert!(
        state.capture.has_pending_freeze(),
        "Screenshot overlay must arm PendingFreeze before opening overlay"
    );
    assert!(
        shell_client.capture_commands.is_empty(),
        "capture_command(overlay) must wait until the frozen snapshot has been captured"
    );

    // 2. Run `process_wgpu_captures`: snapshots the live popover into frozen GPU texture and THEN
    //    emits `capture_command("overlay", {"mode":"screenshot"})`.
    state.process_wgpu_captures(&mut scene_host, &mut panel_host, None, false);
    pump(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
    );
    assert!(state.capture.is_frozen());
    assert_eq!(
        shell_client.capture_commands,
        vec![("overlay".to_owned(), r#"{"mode":"screenshot"}"#.to_owned())]
    );

    // 3. Simulate client popover self-dismissing on focus loss while `capture-overlay` appears!
    popover.panel.set_visible(0);
    capture_overlay.panel.set_visible(1);
    pump(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
    );

    // Display frame MUST STILL show the frozen magenta popover beneath the translucent overlay!
    scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            DISPLAY_WITHOUT_CURSOR,
        )
        .expect("render frozen display frame");
    let frozen_display = readback_texture_rgba(panel_host.context(), &out_tex, out_w, out_h)
        .expect("readback frozen display");
    let frozen_center = pixel_at(&frozen_display, out_w, 160, 100);
    assert!(
        frozen_center[0] > 140 && frozen_center[2] > 130 && frozen_center[1] < 80,
        "frozen display must keep dismissed magenta popover visible beneath overlay, got {frozen_center:?}"
    );

    // 4. Confirm screenshot (`SetVisible(0)` followed by `CaptureAction::Screenshot` in the same
    //    batch): PNG must crop the frozen magenta popover (without the dark overlay scrim!) and
    //    release the frozen backdrop immediately afterward.
    capture_overlay.panel.set_visible(0);
    pump(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
    );
    let dir = tempfile::tempdir().expect("frozen capture tempdir");
    let png_path = dir.path().join("frozen-popover.png");
    let _ = state
        .execute_capture_action(CaptureAction::Screenshot {
            target: CaptureTarget::Region {
                x: 60,
                y: 40,
                width: 200,
                height: 120,
            },
            include_cursor: false,
            copy_to_clipboard: false,
            save_path: Some(png_path.to_string_lossy().into_owned()),
        })
        .expect("queue region screenshot against frozen frame");

    state.process_wgpu_captures(&mut scene_host, &mut panel_host, None, false);
    assert!(
        !state.capture.is_frozen(),
        "frozen state must release immediately after screenshot drains and overlay is hidden"
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saved = false;
    while Instant::now() < deadline {
        if state.capture.poll_completions().into_iter().any(|ev| {
            matches!(
                ev,
                CaptureEventPayload::ScreenshotSaved {
                    width: 200,
                    height: 120,
                    ..
                }
            )
        }) {
            saved = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(saved, "ScreenshotSaved completion event did not arrive");

    let img = image::open(&png_path)
        .expect("decode frozen popover PNG")
        .to_rgba8();
    assert_eq!(img.dimensions(), (200, 120));
    let px = img.get_pixel(20, 20).0;
    assert!(
        px[0] > 230 && px[2] > 220 && px[1] < 100,
        "saved PNG must capture full-brightness frozen magenta popover without overlay scrim, got {px:?}"
    );

    // 5. Next live display frame must render the unfrozen post-dismissal background (no magenta).
    scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            DISPLAY_WITHOUT_CURSOR,
        )
        .expect("render unfrozen live frame");
    let live_after = readback_texture_rgba(panel_host.context(), &out_tex, out_w, out_h)
        .expect("readback live frame after unfreeze");
    let live_center = pixel_at(&live_after, out_w, 160, 100);
    assert!(
        live_center[0] < 100 && live_center[2] < 100,
        "live display after screenshot completion must be unfrozen (no dismissed magenta popover), got {live_center:?}"
    );
}

#[test]
fn stage_b_frozen_screenshot_unfreezes_on_video_switch_and_session_lock() {
    use kylver_core::Action;
    use kylver_protocol::ipc::CaptureOverlayMode;

    let out_w = 240_u32;
    let out_h = 160_u32;
    let mut display: Display<KylverState> = Display::new().expect("Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-stage-b-frozen-unfreeze-e2e".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let (shell_conn, mut shell_queue, mut shell_client, _shell_sc) =
        connect_mock_shell(&mut display, &mut state);

    let capture_overlay = mount_mock_panel(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
        MockPanelSpec {
            panel_key: CAPTURE_OVERLAY_PANEL_KEY,
            layer: PanelLayer::Overlay,
            role: PanelRole::Modal,
            geom: (0, 0, out_w, out_h),
            bg: Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            },
            label: "",
            glass: PanelGlassSpec {
                blur_px: 0,
                opacity_u8: 255,
            },
            visible: false,
        },
    );
    let popover = mount_mock_panel(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
        MockPanelSpec {
            panel_key: "luau-panel",
            layer: PanelLayer::Top,
            role: PanelRole::Panel,
            geom: (40, 30, 160, 100),
            bg: Color {
                r: 0.08,
                g: 0.92,
                b: 0.14,
                a: 1.0,
            },
            label: "GREEN",
            glass: PanelGlassSpec {
                blur_px: 0,
                opacity_u8: 255,
            },
            visible: true,
        },
    );

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    let (out_tex, out_view) = create_offscreen_target(panel_host.context(), out_w, out_h);

    // Freeze and dismiss green popover while showing overlay.
    let _ = state
        .execute_capture_action(CaptureAction::Overlay {
            mode: Some(CaptureOverlayMode::Screenshot),
        })
        .expect("queue frozen screenshot");
    state.process_wgpu_captures(&mut scene_host, &mut panel_host, None, false);
    popover.panel.set_visible(0);
    capture_overlay.panel.set_visible(1);
    pump(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
    );
    assert!(state.capture.is_frozen());

    // 1. Switching toolbar mode from Screenshot -> Video must immediately unfreeze!
    state.execute_capture_wire_request("overlay-mode", r#"{"mode":"video"}"#);
    state.process_wgpu_captures(&mut scene_host, &mut panel_host, None, false);
    assert!(
        !state.capture.is_frozen(),
        "switching capture-overlay to Video mode must immediately release frozen backdrop"
    );

    scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            DISPLAY_WITHOUT_CURSOR,
        )
        .expect("render live video-mode frame");
    let video_rgba = readback_texture_rgba(panel_host.context(), &out_tex, out_w, out_h)
        .expect("readback video frame");
    let video_center = pixel_at(&video_rgba, out_w, 120, 80);
    assert!(
        video_center[1] < 100,
        "video mode must show live desktop without dismissed green popover, got {video_center:?}"
    );

    // 2. Re-show popover, re-freeze via `overlay-mode("screenshot")`, then lock session: locked
    //    frame MUST drop frozen textures immediately and render solid black (zero leak).
    popover.panel.set_visible(1);
    pump(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_client,
    );
    state.execute_capture_wire_request("overlay-mode", r#"{"mode":"screenshot"}"#);
    state.process_wgpu_captures(&mut scene_host, &mut panel_host, None, false);
    assert!(state.capture.is_frozen());

    state.dispatch(Action::LockSession);
    assert!(
        !state.capture.is_frozen(),
        "locking the session must immediately abort frozen screenshot mode"
    );
    scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            DISPLAY_WITHOUT_CURSOR,
        )
        .expect("render locked frame");
    let locked_rgba = readback_texture_rgba(panel_host.context(), &out_tex, out_w, out_h)
        .expect("readback locked frame");
    let locked_center = pixel_at(&locked_rgba, out_w, 120, 80);
    assert_eq!(
        locked_center,
        [0, 0, 0, 255],
        "locked frame must never leak frozen pre-lock pixels"
    );
}
