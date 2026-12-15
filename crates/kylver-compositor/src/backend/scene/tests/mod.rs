//! Unit tests for the Stage B scene host, organized by subsystem.

mod backdrop_blur;
mod buffer_caches;
mod capture;
mod damage;
mod decorations;
mod explicit_sync;
mod geometry_transforms;
mod glassy_bar;
mod lock_and_ime;
mod overview;
mod pixel_snapping;
mod rune_surfaces;
mod shm_validation;
mod subsurface_clipping;
mod surface_sync;

use std::{
    os::unix::net::UnixStream,
    sync::{Arc, Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

use kylver_core::{Action, Anchor, Rect, Size};
use kylver_gpu::{
    DirectScanoutDecision, DirectScanoutFallbackReason, ExplicitSyncPool, MemfdPanelHost,
    OutputScanoutCaps, OutputTransform, OverlayBlockerKind, PanelId, RoundedClipRect, SceneFrame,
    SceneItem, SceneQuad, SceneResources, VulkanHostContext, readback_texture_rgba,
};
use kylver_protocol::{
    ipc::{CaptureAction, CaptureEventPayload, CaptureTarget},
    shm_ring::{FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingWriter},
    wayland::client::{
        kylver_shell_manager_v1::{
            Edge, KeyboardInteractivity, KylverShellManagerV1, PanelLayer, PanelRole,
        },
        kylver_shell_panel_v1::KylverShellPanelV1,
    },
};
use kylver_tokens::Rgba;
use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, TextStyle, col, el, text};
use smithay::{
    backend::renderer::utils::with_renderer_surface_state,
    reexports::wayland_server::{Display, Resource, protocol::wl_shm},
    utils::Point,
    wayland::{compositor::with_states, shm::BufferData},
};
use wayland_client::{
    Connection, EventQueue, QueueHandle, delegate_dispatch, delegate_noop,
    protocol::{
        wl_buffer::WlBuffer as ClientWlBuffer,
        wl_compositor::WlCompositor,
        wl_region::WlRegion,
        wl_registry::{self, WlRegistry},
        wl_shm::WlShm as ClientWlShm,
        wl_shm_pool::WlShmPool as ClientWlShmPool,
        wl_subcompositor::WlSubcompositor,
        wl_subsurface::WlSubsurface,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::{
    wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
    xdg::shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::XdgToplevel,
        xdg_wm_base::{self, XdgWmBase},
    },
};

use super::{
    crossfade::compute_logical_pad_strips,
    ghost_icons::{MAX_GHOST_ICON_CACHE_ENTRIES, MAX_GHOST_ICON_FILE_BYTES, decode_png_icon_file},
    panels::build_panel_draw_spec,
    quads::{
        PixelSnapFlags, SurfaceQuadLayout, build_root_surface_quad, build_subsurface_quad,
        clip_rect_with_uv, collect_surface_tree_back_to_front, physical_pixels_per_logical,
        resolve_surface_logical_draw_size, screen_pose, should_snap_window_to_pixel_grid,
        snap_window_pose_and_content_rect, unscale_clip_for_pose,
    },
    scanout::logical_to_physical_scanout_rect,
    surface_extract::{validate_shm_copy_params, with_wl_shm_buffer_bytes},
    window_layout::{VisibleWindowQuery, collect_visible_windows_for_output_into},
    *,
};
use crate::{
    backend::damage::{OutputDamageTracker, OutputFrameDamagePlan},
    capture::CAPTURE_OVERLAY_PANEL_KEY,
    shell_protocol::test_client::{HandleEvent, TestDispatch},
    state::{ClientState, ContentResizeAnchor, compute_resize_anchor_offset},
    xwayland::ManagedWindow,
};

/// NVIDIA 620 can hang when one device is destroyed while another builds a pipeline.
/// Bind this first in each GPU test so it drops after all scene resources. The
/// equivalent guard in `kylver_gpu` only applies to that crate's own unit tests.
fn scene_gpu_guard() -> MutexGuard<'static, ()> {
    static GPU: Mutex<()> = Mutex::new(());
    GPU.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Clone)]
struct TestPanelModel {
    bg: Color,
    label: &'static str,
}

fn test_panel_view(model: &TestPanelModel, _: &mut Cx<TestPanelModel>) -> El {
    col().w_full().h_full().fill(model.bg).child(
        el().w_full().h(28.0).child(
            text(model.label)
                .font(TextStyle::new(16.0, 600.0))
                .color(Color::WHITE),
        ),
    )
}

#[derive(Default)]
struct MockShellClient {
    compositor: Option<WlCompositor>,
    manager: Option<KylverShellManagerV1>,
}

delegate_dispatch!(MockShellClient: [WlRegistry: ()] => TestDispatch);

impl HandleEvent<WlRegistry> for MockShellClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (registry, qh): (&WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == "wl_compositor" && self.compositor.is_none() {
                self.compositor =
                    Some(registry.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
            } else if interface == "kylver_shell_manager_v1" && self.manager.is_none() {
                self.manager =
                    Some(registry.bind::<KylverShellManagerV1, _, _>(name, version.min(1), qh, ()));
            }
        }
    }
}

delegate_noop!(MockShellClient: ignore WlCompositor);
delegate_noop!(MockShellClient: ignore WlRegion);
delegate_noop!(MockShellClient: ignore WlSurface);
delegate_noop!(MockShellClient: ignore KylverShellManagerV1);
delegate_noop!(MockShellClient: ignore KylverShellPanelV1);

/// Reusable Wayland client binding `wl_compositor`, `wl_subcompositor`, `wl_shm`, and
/// `xdg_wm_base` for headless SHM + XDG toplevel scene tests.
#[derive(Default)]
struct BasicXdgShmClient {
    compositor: Option<WlCompositor>,
    subcompositor: Option<WlSubcompositor>,
    shm: Option<ClientWlShm>,
    wm_base: Option<XdgWmBase>,
    viewporter: Option<WpViewporter>,
    configured: bool,
}

delegate_dispatch!(BasicXdgShmClient: [WlRegistry: ()] => TestDispatch);
delegate_dispatch!(BasicXdgShmClient: [XdgWmBase: ()] => TestDispatch);
delegate_dispatch!(BasicXdgShmClient: [XdgSurface: ()] => TestDispatch);

impl HandleEvent<WlRegistry> for BasicXdgShmClient {
    fn handle(
        &mut self,
        ev: wl_registry::Event,
        (): &(),
        (reg, qh): (&WlRegistry, &QueueHandle<Self>),
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => self.compositor = Some(reg.bind(name, version.min(6), qh, ())),
            "wl_subcompositor" => {
                self.subcompositor = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "wl_shm" => self.shm = Some(reg.bind(name, version.min(1), qh, ())),
            "xdg_wm_base" => self.wm_base = Some(reg.bind(name, version.min(6), qh, ())),
            "wp_viewporter" => self.viewporter = Some(reg.bind(name, version.min(1), qh, ())),
            _ => {}
        }
    }
}

/// All scene clients acknowledge XDG configuration; some also wait for it in setup.
trait XdgSceneClient {
    fn configured(&mut self) {}
}

impl XdgSceneClient for BasicXdgShmClient {
    fn configured(&mut self) {
        self.configured = true;
    }
}

impl<C: XdgSceneClient> HandleEvent<XdgWmBase> for C {
    fn handle(
        &mut self,
        ev: xdg_wm_base::Event,
        (): &(),
        (wm, _): (&XdgWmBase, &QueueHandle<Self>),
    ) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            wm.pong(serial);
        }
    }
}

impl<C: XdgSceneClient> HandleEvent<XdgSurface> for C {
    fn handle(
        &mut self,
        ev: xdg_surface::Event,
        (): &(),
        (xdg, _): (&XdgSurface, &QueueHandle<Self>),
    ) {
        let xdg_surface::Event::Configure { serial } = ev else {
            return;
        };
        xdg.ack_configure(serial);
        self.configured();
    }
}

delegate_noop!(BasicXdgShmClient: ignore WlCompositor);
delegate_noop!(BasicXdgShmClient: ignore WlSubcompositor);
delegate_noop!(BasicXdgShmClient: ignore WlSubsurface);
delegate_noop!(BasicXdgShmClient: ignore WlSurface);
delegate_noop!(BasicXdgShmClient: ignore ClientWlShm);
delegate_noop!(BasicXdgShmClient: ignore ClientWlShmPool);
delegate_noop!(BasicXdgShmClient: ignore ClientWlBuffer);
delegate_noop!(BasicXdgShmClient: ignore XdgToplevel);
delegate_noop!(BasicXdgShmClient: ignore WpViewporter);
delegate_noop!(BasicXdgShmClient: ignore WpViewport);

fn connect_basic_xdg_client(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> (Connection, EventQueue<BasicXdgShmClient>, BasicXdgShmClient) {
    let (server_sock, client_sock) = UnixStream::pair().expect("UnixStream::pair");
    let _server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert client");

    let conn = Connection::from_socket(client_sock).expect("client connection");
    let mut eq = conn.new_event_queue::<BasicXdgShmClient>();
    let qh = eq.handle();
    let mut cstate = BasicXdgShmClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump_wayland_client((display, state), (&conn, &mut eq, &mut cstate), 4);
    (conn, eq, cstate)
}

fn set_window_csd_decoration_mode(state: &KylverState, win_id: kylver_core::WindowId) {
    let Some(ManagedWindow::Wayland(tl)) = state.windows.get(&win_id) else {
        return;
    };
    with_states(tl.wl_surface(), |states| {
        if let Some(mutex) = states
            .data_map
            .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
            && let Ok(mut data) = mutex.lock()
        {
            data.current.decoration_mode = Some(
                smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode::ClientSide,
            );
        }
    });
}

fn pump_wayland_client<C>(
    server: (&mut Display<KylverState>, &mut KylverState),
    client: (&Connection, &mut EventQueue<C>, &mut C),
    rounds: usize,
) {
    let (display, state) = server;
    let (conn, queue, cstate) = client;
    for _ in 0..rounds {
        let _ = conn.flush();
        display.dispatch_clients(state).expect("dispatch clients");
        display.flush_clients().expect("flush clients");
        if let Some(g) = conn.prepare_read() {
            let _ = g.read();
        }
        queue.dispatch_pending(cstate).expect("dispatch client");
    }
}

fn settle_springs(state: &mut KylverState, max_frames: usize) {
    for _ in 0..max_frames {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }
}

struct MountedMockPanel {
    _surface: WlSurface,
    _panel: KylverShellPanelV1,
    _writer: ShmRingWriter,
}

struct MockPanelSpec<'a> {
    panel_key: &'a str,
    layer: PanelLayer,
    role: PanelRole,
    geom: (i32, i32, u32, u32),
    bg: Color,
    label: &'static str,
    glass: PanelGlassSpec,
}

fn write_mock_panel_ring(spec: &MockPanelSpec<'_>) -> (ShmRingWriter, FrameCommitMeta) {
    let mut rt = Runtime::new(
        TestPanelModel {
            bg: spec.bg,
            label: spec.label,
        },
        test_panel_view,
        (spec.geom.2 as f32, spec.geom.3 as f32),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    rt.set_transparent(true);
    let _ = rt.frame(0.0);

    let layout = RingLayout::new(1024, rune::text::ATLAS_SIZE, 256).expect("ring layout");
    let writer = ShmRingWriter::create(spec.panel_key, layout).expect("create memfd ring");
    let inst_bytes: &[u8] = bytemuck::cast_slice(rt.instances.as_slice());
    let inst_count = writer
        .write_slot_instances(0, inst_bytes)
        .expect("write instances");
    let atlas_h = u32::try_from(rt.text.atlas.data.len() / (rune::text::ATLAS_SIZE as usize))
        .expect("atlas height");
    let (dirty_y0, dirty_y1) = if let Some((y0, y1)) = rt.text.atlas.dirty.take() {
        let y1 = y1.min(atlas_h);
        let start = (y0 as usize) * (rune::text::ATLAS_SIZE as usize);
        let end = (y1 as usize) * (rune::text::ATLAS_SIZE as usize);
        writer
            .write_slot_atlas_rows(0, y0, y1, &rt.text.atlas.data[start..end])
            .expect("write atlas rows");
        (y0, y1)
    } else {
        (0, 0)
    };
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
    (writer, commit)
}

fn mount_mock_shell_panel(
    server: (&mut Display<KylverState>, &mut KylverState),
    shell: (&Connection, &QueueHandle<MockShellClient>, &MockShellClient),
    spec: MockPanelSpec<'_>,
) -> MountedMockPanel {
    let (display, state) = server;
    let (client_conn, qh, client) = shell;
    let compositor = client.compositor.as_ref().expect("wl_compositor bound");
    let manager = client.manager.as_ref().expect("shell manager bound");

    let surface = compositor.create_surface(qh, ());
    let panel = manager.create_panel(
        &surface,
        None,
        spec.role,
        spec.layer,
        spec.panel_key.to_owned(),
        qh,
        (),
    );
    panel.set_geometry(spec.geom.0, spec.geom.1, spec.geom.2, spec.geom.3);
    panel.set_exclusive_zone(Edge::None, 0);
    panel.set_keyboard_interactivity(KeyboardInteractivity::None);
    panel.set_visible(1);

    let (writer, commit) = write_mock_panel_ring(&spec);
    let ring_fd = writer.try_clone_fd().expect("clone ring fd");
    panel.attach_ring(
        std::os::fd::AsFd::as_fd(&ring_fd),
        u32::try_from(writer.byte_size()).expect("ring bytes fit u32"),
    );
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

    client_conn.flush().expect("flush client requests");
    display
        .dispatch_clients(state)
        .expect("dispatch client requests");
    display.flush_clients().expect("flush server events");

    MountedMockPanel {
        _surface: surface,
        _panel: panel,
        _writer: writer,
    }
}

fn connect_mock_shell(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> (
    Connection,
    wayland_client::EventQueue<MockShellClient>,
    MockShellClient,
) {
    let (server_sock, client_sock) = UnixStream::pair().expect("UnixStream::pair");
    let _server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell client");

    let conn = Connection::from_socket(client_sock).expect("client connection");
    let mut queue = conn.new_event_queue::<MockShellClient>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = MockShellClient::default();

    for _ in 0..8 {
        conn.flush().expect("client flush");
        display.dispatch_clients(state).expect("server dispatch");
        display.flush_clients().expect("server flush");
        if let Some(guard) = conn.prepare_read() {
            let _ = guard.read();
        }
        queue
            .dispatch_pending(&mut client)
            .expect("client dispatch");
        if client.compositor.is_some() && client.manager.is_some() {
            break;
        }
    }
    assert!(client.compositor.is_some(), "wl_compositor must bind");
    assert!(
        client.manager.is_some(),
        "kylver_shell_manager_v1 must bind"
    );
    (conn, queue, client)
}

fn create_offscreen_target(
    ctx: &VulkanHostContext,
    width: u32,
    height: u32,
    usage: wgpu::TextureUsages,
) -> (wgpu::Texture, wgpu::TextureView) {
    let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("stage-b-test-output"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage,
        view_formats: &[],
    });
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}

fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * width + x) * 4) as usize;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}
