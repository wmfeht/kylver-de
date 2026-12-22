// SPDX-License-Identifier: MIT

//! End-to-end integration tests for `ext-image-capture-source-v1`, `ext-image-copy-capture-v1`,
//! and upgraded multi-output `zwlr_screencopy_v1` on headless and Stage B `llvmpipe`:
//! - Output capture (`wl_shm` round-trip verifying Stage B rendered pixels, `transform`, `damage`,
//!   `presentation_time`, `ready`, and damage-paced parking)
//! - Single-window isolated toplevel capture verifying sibling window & shell panel pixels do NOT
//!   bleed into captured pixels
//! - Resize `BufferConstraints` recovery
//! - Toplevel close `stopped()`
//! - Cursor session `enter` / `position` / `hotspot` / `leave` + cursor frame capture & protocol
//!   errors
//! - Upgraded `zwlr_screencopy_v1` `wl_output` resolution & stale/invalid output failure

mod common;
#[path = "image_copy_capture/events.rs"]
mod events;
#[path = "image_copy_capture/inactive.rs"]
mod inactive;
#[path = "image_copy_capture/screencopy.rs"]
mod screencopy;

use std::{
    ffi::CString,
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    sync::{Arc, Mutex},
    time::Duration,
};

use kylver_compositor::{
    backend::scene::StageBSceneHost,
    cursor_theme::fallback_cursor_sprite,
    state::{ClientState, KylverState},
};
use kylver_core::{Action, Rect, Size};
use kylver_gpu::{MemfdPanelHost, VulkanHostContext};
use kylver_protocol::{
    ipc::OutputSummary,
    shm_ring::{FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingWriter},
    wayland::client::{
        kylver_shell_manager_v1::{KylverShellManagerV1, PanelLayer, PanelRole},
        kylver_shell_panel_v1::KylverShellPanelV1,
    },
};
use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, col};
use rustix::fs::MemfdFlags;
use smithay::{
    input::pointer::{CursorIcon, CursorImageStatus},
    reexports::wayland_server::{Display, Resource as _},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    backend::{
        Backend, ObjectData, ObjectId as ClientObjectId,
        protocol::{Argument, Message},
    },
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm,
        wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::{
    ext::{
        foreign_toplevel_list::v1::client::{
            ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
            ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
        },
        image_capture_source::v1::client::{
            ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
            ext_image_capture_source_v1::ExtImageCaptureSourceV1,
            ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
        },
        image_copy_capture::v1::client::{
            ext_image_copy_capture_cursor_session_v1::{self, ExtImageCopyCaptureCursorSessionV1},
            ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1, FailureReason},
            ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
            ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
        },
    },
    xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
};

// ---------------------------------------------------------------------------
// Unified Wayland capture/app/shell test client
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct ForeignRecord {
    handle: Option<ExtForeignToplevelHandleV1>,
    title: String,
    closed: bool,
}

#[derive(Debug, Default)]
struct SessionRecord {
    sizes: Vec<(u32, u32)>,
    shm_formats: Vec<wl_shm::Format>,
    done_count: usize,
    stopped: bool,
}

#[derive(Debug, Default)]
struct FrameRecord {
    transforms: Vec<wl_output::Transform>,
    damages: Vec<(i32, i32, i32, i32)>,
    presentation_times: Vec<(u32, u32, u32)>,
    ready: bool,
    failed: Option<FailureReason>,
}

#[derive(Debug, Default)]
struct CursorRecord {
    enters: usize,
    leaves: usize,
    positions: Vec<(i32, i32)>,
    hotspots: Vec<(i32, i32)>,
}

#[derive(Default)]
struct CaptureClient {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    shell_mgr: Option<KylverShellManagerV1>,
    foreign_list: Option<ExtForeignToplevelListV1>,
    output_source_mgr: Option<ExtOutputImageCaptureSourceManagerV1>,
    toplevel_source_mgr: Option<ExtForeignToplevelImageCaptureSourceManagerV1>,
    copy_mgr: Option<ExtImageCopyCaptureManagerV1>,
    outputs: Vec<(wl_output::WlOutput, Option<String>)>,
    foreign_handles: Vec<ForeignRecord>,
    sessions: Vec<SessionRecord>,
    frames: Vec<FrameRecord>,
    cursors: Vec<CursorRecord>,
    sc_global: Option<(u32, u32)>,
    frame_done_counts: Vec<usize>,
}

impl CaptureClient {
    fn alloc_frame_callback_slot(&mut self) -> usize {
        let idx = self.frame_done_counts.len();
        self.frame_done_counts.push(0);
        idx
    }

    fn alloc_session(&mut self) -> usize {
        let idx = self.sessions.len();
        self.sessions.push(SessionRecord::default());
        idx
    }

    fn alloc_frame(&mut self) -> usize {
        let idx = self.frames.len();
        self.frames.push(FrameRecord::default());
        idx
    }

    fn alloc_cursor(&mut self) -> usize {
        let idx = self.cursors.len();
        self.cursors.push(CursorRecord::default());
        idx
    }
}

// Route both unit-data globals and indexed capture events. Only the foreign
// toplevel list specializes child creation.
trait HandleEvent<I: Proxy, Data = ()>: Sized {
    fn handle(&mut self, event: I::Event, data: &Data, source: (&I, &QueueHandle<Self>));
    wayland_client::event_created_child!(Self, I, []);
}

impl<I: Proxy, Data> Dispatch<I, Data> for CaptureClient
where
    Self: HandleEvent<I, Data>,
{
    fn event(
        client: &mut Self,
        proxy: &I,
        event: I::Event,
        data: &Data,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        client.handle(event, data, (proxy, qh));
    }

    fn event_created_child(
        opcode: u16,
        qh: &QueueHandle<Self>,
    ) -> std::sync::Arc<dyn wayland_client::backend::ObjectData> {
        <Self as HandleEvent<I, Data>>::event_created_child(opcode, qh)
    }
}

struct ConnectedPeer {
    conn: Connection,
    queue: EventQueue<CaptureClient>,
    registry: wl_registry::WlRegistry,
    state: CaptureClient,
}

impl ConnectedPeer {
    fn connect(
        display: &mut Display<KylverState>,
        comp_state: &mut KylverState,
        client_state: Arc<ClientState>,
    ) -> Self {
        let (srv, cli) = UnixStream::pair().expect("socketpair");
        display
            .handle()
            .insert_client(srv, client_state)
            .expect("insert client");
        let conn = Connection::from_socket(cli).expect("Wayland conn");
        let queue = conn.new_event_queue::<CaptureClient>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut peer = Self {
            conn,
            queue,
            registry,
            state: CaptureClient::default(),
        };
        peer.pump(display, comp_state);
        peer
    }

    fn pump(&mut self, display: &mut Display<KylverState>, comp_state: &mut KylverState) {
        for _ in 0..4 {
            let _ = self.conn.flush();
            display
                .dispatch_clients(comp_state)
                .expect("dispatch clients");
            display.flush_clients().expect("flush clients");
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            self.queue
                .dispatch_pending(&mut self.state)
                .expect("dispatch pending");
        }
    }

    fn pump_expect_protocol_error(
        &mut self,
        display: &mut Display<KylverState>,
        comp_state: &mut KylverState,
        (expected_interface, expected_code): (&str, u32),
    ) {
        for _ in 0..4 {
            let _ = self.conn.flush();
            let _ = display.dispatch_clients(comp_state);
            let _ = display.flush_clients();
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.queue.dispatch_pending(&mut self.state);
            if self.conn.protocol_error().is_some() {
                break;
            }
        }
        let err = self
            .conn
            .protocol_error()
            .expect("expected Wayland protocol error");
        assert_eq!(err.object_interface, expected_interface);
        assert_eq!(err.code, expected_code);
    }
}

fn init_compositor(
    width: i32,
    height: i32,
) -> (Display<KylverState>, KylverState, Option<tempfile::TempDir>) {
    let display: Display<KylverState> = Display::new().expect("display");
    let cfg = common::TestConfig::new();
    let (mut state, _tmp) = cfg
        .new_state(
            display.handle(),
            "wayland-img-cap-test".to_owned(),
            Size::new(width, height),
        )
        .expect("KylverState");
    state.headless_mode = true;
    (display, state, _tmp)
}

type ShmBuffer = (File, wl_shm_pool::WlShmPool, wl_buffer::WlBuffer);

fn create_shm_buffer(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<CaptureClient>,
    (width, height): (u32, u32),
    pixel: [u8; 4],
) -> ShmBuffer {
    let stride = width * 4;
    let byte_len = usize::try_from(stride * height).expect("buffer size");
    let mut data = Vec::with_capacity(byte_len);
    for _ in 0..(width * height) {
        data.extend_from_slice(&pixel);
    }
    let fd = rustix::fs::memfd_create("kylver-cap-shm", MemfdFlags::CLOEXEC).expect("memfd");
    let mut file = File::from(fd);
    file.write_all(&data).expect("write shm pixels");
    let pool = shm.create_pool(
        file.as_fd(),
        i32::try_from(byte_len).expect("i32 byte_len"),
        qh,
        (),
    );
    let buffer = pool.create_buffer(
        0,
        i32::try_from(width).expect("i32 w"),
        i32::try_from(height).expect("i32 h"),
        i32::try_from(stride).expect("i32 stride"),
        wl_shm::Format::Argb8888,
        qh,
        (),
    );
    (file, pool, buffer)
}

fn read_shm_pixel(file: &mut File, width: u32, x: u32, y: u32) -> [u8; 4] {
    let offset = u64::from((y * width + x) * 4);
    file.seek(SeekFrom::Start(offset)).expect("seek shm pixel");
    let mut px = [0_u8; 4];
    file.read_exact(&mut px).expect("read shm pixel");
    px
}

impl ConnectedPeer {
    fn session(
        &mut self,
        source: &ExtImageCaptureSourceV1,
        qh: &QueueHandle<CaptureClient>,
        manager: &str,
    ) -> (usize, ExtImageCopyCaptureSessionV1) {
        let slot = self.state.alloc_session();
        let session = self.state.copy_mgr.clone().expect(manager).create_session(
            source,
            ext_image_copy_capture_manager_v1::Options::empty(),
            qh,
            slot,
        );
        (slot, session)
    }

    fn foreign_handle(&self, title: &str, message: &str) -> ExtForeignToplevelHandleV1 {
        self.state
            .foreign_handles
            .iter()
            .find(|r| r.title == title)
            .and_then(|r| r.handle.clone())
            .expect(message)
    }
}

fn settle_windows(state: &mut KylverState) {
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }
}

struct Window {
    toplevel: xdg_toplevel::XdgToplevel,
    xdg: xdg_surface::XdgSurface,
    surface: wl_surface::WlSurface,
}

impl Window {
    fn new(
        app: &ConnectedPeer,
        qh: &QueueHandle<CaptureClient>,
        title: &str,
        wm_name: &str,
    ) -> Self {
        let surface = app
            .state
            .compositor
            .clone()
            .expect("comp")
            .create_surface(qh, ());
        let xdg = app
            .state
            .wm_base
            .clone()
            .expect(wm_name)
            .get_xdg_surface(&surface, qh, ());
        let toplevel = xdg.get_toplevel(qh, ());
        toplevel.set_title(title.to_owned());
        surface.commit();
        Self {
            toplevel,
            xdg,
            surface,
        }
    }

    fn destroy(self) {
        self.toplevel.destroy();
        self.xdg.destroy();
        self.surface.destroy();
    }
}

// ---------------------------------------------------------------------------
// 1. Output capture (`wl_shm` round-trip on Stage B `llvmpipe`)
// ---------------------------------------------------------------------------

#[test]
fn output_capture_wl_shm_verifies_rendered_pixels_transform_damage_presentation_time_and_ready() {
    let (out_w, out_h) = (240_u32, 160_u32);
    let (mut display, mut state, _tmp) = init_compositor(out_w as i32, out_h as i32);
    let output_id = state.primary_output().expect("primary output").id;

    // Record a deterministic monotonic hardware VBlank timestamp on the output.
    let vblank_ts = Duration::new(987, 654_321_000);
    state.record_output_vblank(output_id, vblank_ts, 19);

    let (_app, _orange, _pixels) = map_orange_window(&mut display, &mut state);

    // Connect privileged capturer and create an output capture session.
    let mut cap =
        ConnectedPeer::connect(&mut display, &mut state, Arc::new(ClientState::default()));
    let cap_qh = cap.queue.handle();
    let wl_out = cap.state.outputs[0].0.clone();
    let source = cap
        .state
        .output_source_mgr
        .clone()
        .expect("ext_output_image_capture_source_manager_v1")
        .create_source(&wl_out, &cap_qh, ());
    let (sess_slot, session) = cap.session(&source, &cap_qh, "ext_image_copy_capture_manager_v1");
    cap.pump(&mut display, &mut state);

    check_output_constraints(&cap.state.sessions[sess_slot], (out_w, out_h));
    // Submit frame 1 and render through real Stage B Vulkan/wgpu (`llvmpipe`).
    let (mut shm_file1, _pool1, buf1) = create_shm_buffer(
        &cap.state.shm.clone().expect("shm"),
        &cap_qh,
        (out_w, out_h),
        [0, 0, 0, 0],
    );
    let f1_slot = cap.state.alloc_frame();
    let frame1 = session.create_frame(&cap_qh, f1_slot);
    frame1.attach_buffer(&buf1);
    frame1.damage_buffer(0, 0, out_w as i32, out_h as i32);
    frame1.capture();
    cap.pump(&mut display, &mut state);

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext (llvmpipe)");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    state.process_wgpu_captures(&mut scene_host, &mut panel_host, None, false);
    cap.pump(&mut display, &mut state);

    check_output_frame(&cap.state.frames[f1_slot], &mut shm_file1, (out_w, out_h));
    frame1.destroy();
    cap.pump(&mut display, &mut state);

    // Frame 2 must stay damage-paced (parked) until new output damage arrives.
    let (_shm_file2, _pool2, buf2) = create_shm_buffer(
        &cap.state.shm.clone().expect("shm"),
        &cap_qh,
        (out_w, out_h),
        [0, 0, 0, 0],
    );
    let f2_slot = cap.state.alloc_frame();
    let frame2 = session.create_frame(&cap_qh, f2_slot);
    frame2.attach_buffer(&buf2);
    frame2.capture();
    cap.pump(&mut display, &mut state);
    assert!(!state.has_due_image_copy_captures());
    state.process_wgpu_captures(&mut scene_host, &mut panel_host, None, false);
    cap.pump(&mut display, &mut state);
    assert!(!cap.state.frames[f2_slot].ready);

    state.image_capture.mark_output_dirty("kylver-0");
    assert!(state.has_due_image_copy_captures());
    state.process_wgpu_captures(&mut scene_host, &mut panel_host, None, false);
    cap.pump(&mut display, &mut state);
    assert!(cap.state.frames[f2_slot].ready);

    frame2.destroy();
    session.destroy();
    source.destroy();
    cap.pump(&mut display, &mut state);
    assert_eq!(state.image_copy_session_count(), 0);
}

fn map_orange_window(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> (ConnectedPeer, Window, ShmBuffer) {
    // Map an app window painted vivid ORANGE (R=248, G=128, B=24, A=255 -> LE ARGB8888 [24, 128, 248, 255]).
    let mut app = ConnectedPeer::connect(display, state, Arc::new(ClientState::default()));
    let app_qh = app.queue.handle();
    let orange = Window::new(&app, &app_qh, "orange-output-test", "wm_base");
    app.pump(display, state);

    let pixels = create_shm_buffer(
        &app.state.shm.clone().expect("shm"),
        &app_qh,
        (120, 80),
        [24, 128, 248, 255],
    );
    orange.surface.attach(Some(&pixels.2), 0, 0);
    orange.surface.damage_buffer(0, 0, 120, 80);
    orange.surface.commit();
    app.pump(display, state);

    let win_id = *state.windows.keys().next().expect("window id");
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(30.0, 30.0, 120.0, 80.0),
    });
    settle_windows(state);
    (app, orange, pixels)
}

fn check_output_constraints(session: &SessionRecord, (out_w, out_h): (u32, u32)) {
    assert_eq!(session.sizes, vec![(out_w, out_h)]);
    assert!(session.shm_formats.contains(&wl_shm::Format::Argb8888));
    assert_eq!(session.done_count, 1);
}

fn check_output_frame(f1: &FrameRecord, shm_file1: &mut File, (out_w, out_h): (u32, u32)) {
    assert!(f1.ready, "output capture frame must complete with ready()");
    assert!(f1.failed.is_none());
    assert_eq!(f1.transforms, vec![wl_output::Transform::Normal]);
    assert_eq!(f1.damages, vec![(0, 0, out_w as i32, out_h as i32)]);
    assert_eq!(f1.presentation_times, vec![(0, 987, 654_321_000)]);

    // Sample interior of the floating orange window at (90, 80) in LE ARGB8888 [B, G, R, A].
    let sampled_bgra = read_shm_pixel(shm_file1, out_w, 90, 80);
    assert!(
        sampled_bgra[2] > 200
            && (90..=170).contains(&sampled_bgra[1])
            && sampled_bgra[0] < 60
            && sampled_bgra[3] == 255,
        "output capture must contain real Stage B rendered orange window pixels, got BGRA={sampled_bgra:?}"
    );
}
// ---------------------------------------------------------------------------
// 2. Single-window isolated toplevel capture (zero sibling / panel bleed)
// ---------------------------------------------------------------------------

#[test]
fn single_window_isolated_toplevel_capture_blocks_sibling_and_shell_panel_bleed() {
    let (out_w, out_h) = (240_u32, 160_u32);
    let (mut display, mut state, _tmp) = init_compositor(out_w as i32, out_h as i32);

    // Map Window A ("target-green") and overlapping sibling Window B ("sibling-blue").
    let mut app =
        ConnectedPeer::connect(&mut display, &mut state, Arc::new(ClientState::default()));
    let app_qh = app.queue.handle();
    let app_comp = app.state.compositor.clone().expect("comp");
    let app_wm = app.state.wm_base.clone().expect("wm");
    let app_shm = app.state.shm.clone().expect("shm");

    let mut map_window =
        |display: &mut Display<KylverState>, state: &mut KylverState, title: &str, pixel| {
            let surface = app_comp.create_surface(&app_qh, ());
            let xdg = app_wm.get_xdg_surface(&surface, &app_qh, ());
            let toplevel = xdg.get_toplevel(&app_qh, ());
            toplevel.set_title(title.to_owned());
            surface.commit();
            app.pump(display, state);
            let buffer = create_shm_buffer(&app_shm, &app_qh, (100, 80), pixel);
            surface.attach(Some(&buffer.2), 0, 0);
            surface.damage_buffer(0, 0, 100, 80);
            surface.commit();
            app.pump(display, state);
            (
                Window {
                    surface,
                    xdg,
                    toplevel,
                },
                buffer,
            )
        };
    let _target = map_window(&mut display, &mut state, "target-green", [0, 240, 0, 255]);
    let win_a = *state.windows.keys().next().expect("win A");
    state.dispatch(Action::SetFloatingRect {
        id: win_a,
        rect: Rect::new(20.0, 20.0, 100.0, 80.0),
    });

    let _sibling = map_window(&mut display, &mut state, "sibling-blue", [245, 0, 0, 255]);
    let win_b = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != win_a)
        .expect("win B");
    // Stack BLUE sibling directly over GREEN target and focus it!
    state.dispatch(Action::SetFloatingRect {
        id: win_b,
        rect: Rect::new(20.0, 20.0, 100.0, 80.0),
    });
    state.dispatch(Action::FocusWindow { id: win_b });
    settle_windows(&mut state);
    let _overlay = mount_red_overlay(&mut display, &mut state);
    check_isolated_target(&mut display, &mut state);
}

struct Overlay {
    _ring_fd: OwnedFd,
    _writer: ShmRingWriter,
    _runtime: Runtime<()>,
    _panel: KylverShellPanelV1,
    _surface: wl_surface::WlSurface,
    _shell: ConnectedPeer,
}

fn mount_red_overlay(display: &mut Display<KylverState>, state: &mut KylverState) -> Overlay {
    // Mount a bright RED trusted shell overlay panel covering the exact same area!
    let mut shell = ConnectedPeer::connect(display, state, Arc::new(ClientState::trusted_shell()));
    let shell_qh = shell.queue.handle();
    let shell_surf = shell
        .state
        .compositor
        .clone()
        .expect("shell comp")
        .create_surface(&shell_qh, ());
    let panel = shell
        .state
        .shell_mgr
        .clone()
        .expect("kylver_shell_manager_v1")
        .create_panel(
            &shell_surf,
            None,
            PanelRole::Panel,
            PanelLayer::Overlay,
            "red-overlay-panel".to_owned(),
            &shell_qh,
            (),
        );
    panel.set_geometry(10, 10, 140, 110);
    panel.set_visible(1);

    let mut rt = Runtime::new((), red_view, (140.0, 110.0), Env::new(true, 1.0));
    rt.set_font_smoothing(FontSmoothing::Off);
    let _ = rt.frame(0.0);
    let ring_layout = RingLayout::new(1024, rune::text::ATLAS_SIZE, 256).expect("ring layout");
    let writer = ShmRingWriter::create("red-overlay-panel", ring_layout).expect("ring writer");
    let inst_bytes: &[u8] = bytemuck::cast_slice(rt.instances.as_slice());
    let inst_count = writer
        .write_slot_instances(0, inst_bytes)
        .expect("write instances");
    let ring_fd = writer.try_clone_fd().expect("clone ring fd");
    panel.attach_ring(
        ring_fd.as_fd(),
        u32::try_from(writer.byte_size()).expect("ring byte_size"),
    );
    commit_red_panel(&panel, inst_count);
    shell.pump(display, state);
    Overlay {
        _ring_fd: ring_fd,
        _writer: writer,
        _runtime: rt,
        _panel: panel,
        _surface: shell_surf,
        _shell: shell,
    }
}

fn red_view(_: &(), _: &mut Cx<()>) -> El {
    col().w_full().h_full().fill(Color {
        r: 0.96,
        g: 0.04,
        b: 0.04,
        a: 1.0,
    })
}

fn commit_red_panel(panel: &KylverShellPanelV1, inst_count: u32) {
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
}

fn check_isolated_target(display: &mut Display<KylverState>, state: &mut KylverState) {
    // Capturer creates an isolated toplevel capture session for Window A ONLY.
    let mut cap = ConnectedPeer::connect(display, state, Arc::new(ClientState::default()));
    let cap_qh = cap.queue.handle();
    let handle_a = cap.foreign_handle("target-green", "foreign toplevel handle for target-green");
    let source_a = cap
        .state
        .toplevel_source_mgr
        .clone()
        .expect("ext_foreign_toplevel_image_capture_source_manager_v1")
        .create_source(&handle_a, &cap_qh, ());
    let (sess_slot, session) = cap.session(&source_a, &cap_qh, "copy_mgr");
    cap.pump(display, state);
    assert_eq!(cap.state.sessions[sess_slot].sizes, vec![(100, 80)]);

    let (mut cap_file, _cap_pool, cap_buf) = create_shm_buffer(
        &cap.state.shm.clone().expect("shm"),
        &cap_qh,
        (100, 80),
        [0, 0, 0, 0],
    );
    let f_slot = cap.state.alloc_frame();
    let frame = session.create_frame(&cap_qh, f_slot);
    frame.attach_buffer(&cap_buf);
    frame.damage_buffer(0, 0, 100, 80);
    frame.capture();
    cap.pump(display, state);

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext (llvmpipe)");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    state.process_wgpu_captures(&mut scene_host, &mut panel_host, None, false);
    cap.pump(display, state);

    assert!(cap.state.frames[f_slot].ready);
    for (x, y) in [(50, 50), (35, 45), (70, 60)] {
        let bgra = read_shm_pixel(&mut cap_file, 100, x, y);
        assert!(
            bgra[1] > 200 && bgra[0] < 40 && bgra[2] < 40 && bgra[3] == 255,
            "isolated toplevel pixel at ({x}, {y}) must be pure GREEN without BLUE sibling or RED panel bleed; got BGRA={bgra:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// 3. Resize `BufferConstraints` recovery & toplevel close `stopped()`
// ---------------------------------------------------------------------------

#[test]
fn resize_buffer_constraints_recovery_and_toplevel_close_emit_stopped() {
    let (mut display, mut state, _tmp) = init_compositor(160, 120);

    // Part A: Output resize emits updated `buffer_size` + `done`, fails stale-size frame with
    // `FailureReason::BufferConstraints`, and recovers cleanly with a matching buffer.
    let mut cap =
        ConnectedPeer::connect(&mut display, &mut state, Arc::new(ClientState::default()));
    let qh = cap.queue.handle();
    let shm = cap.state.shm.clone().expect("shm");
    let out_src = cap
        .state
        .output_source_mgr
        .clone()
        .expect("out_src_mgr")
        .create_source(&cap.state.outputs[0].0, &qh, ());
    let (out_sess_slot, out_sess) = cap.session(&out_src, &qh, "copy_mgr");
    cap.pump(&mut display, &mut state);
    assert_eq!(cap.state.sessions[out_sess_slot].sizes, vec![(160, 120)]);
    assert_eq!(cap.state.sessions[out_sess_slot].done_count, 1);

    // Resize output to 200x150.
    state.resize_output(Size::new(200, 150));
    cap.pump(&mut display, &mut state);
    assert_eq!(
        cap.state.sessions[out_sess_slot].sizes,
        vec![(160, 120), (200, 150)]
    );
    assert_eq!(cap.state.sessions[out_sess_slot].done_count, 2);

    // Old 160x120 buffer fails with BufferConstraints.
    let (_old_f, _old_p, old_buf) = create_shm_buffer(&shm, &qh, (160, 120), [0; 4]);
    let bad_slot = cap.state.alloc_frame();
    let bad_frame = out_sess.create_frame(&qh, bad_slot);
    bad_frame.attach_buffer(&old_buf);
    bad_frame.capture();
    cap.pump(&mut display, &mut state);
    assert_eq!(
        cap.state.frames[bad_slot].failed,
        Some(FailureReason::BufferConstraints)
    );
    bad_frame.destroy();
    cap.pump(&mut display, &mut state);

    // Reallocated 200x150 buffer succeeds cleanly!
    let (_new_f, _new_p, new_buf) = create_shm_buffer(&shm, &qh, (200, 150), [0; 4]);
    let ok_slot = cap.state.alloc_frame();
    let ok_frame = out_sess.create_frame(&qh, ok_slot);
    ok_frame.attach_buffer(&new_buf);
    ok_frame.capture();
    cap.pump(&mut display, &mut state);
    state.process_headless_captures();
    cap.pump(&mut display, &mut state);
    assert!(cap.state.frames[ok_slot].ready);
    ok_frame.destroy();
    cap.pump(&mut display, &mut state);

    check_parked_resize(
        (&mut display, &mut state),
        &mut cap,
        (out_sess_slot, &out_sess),
        &new_buf,
    );
    out_sess.destroy();
    out_src.destroy();

    // Part B: Closing a captured toplevel emits `session.stopped()`.
    check_toplevel_close(&mut display, &mut state, &mut cap, &qh);
}

fn check_parked_resize(
    (display, state): (&mut Display<KylverState>, &mut KylverState),
    cap: &mut ConnectedPeer,
    (out_sess_slot, out_sess): (usize, &ExtImageCopyCaptureSessionV1),
    new_buf: &wl_buffer::WlBuffer,
) {
    let qh = cap.queue.handle();
    // Parked frame also fails with BufferConstraints when resized while waiting for damage.
    let parked_slot = cap.state.alloc_frame();
    let parked_frame = out_sess.create_frame(&qh, parked_slot);
    parked_frame.attach_buffer(new_buf);
    parked_frame.capture();
    cap.pump(display, state);
    assert!(!cap.state.frames[parked_slot].ready);
    assert!(cap.state.frames[parked_slot].failed.is_none());

    state.resize_output(Size::new(256, 144));
    cap.pump(display, state);
    assert_eq!(
        cap.state.sessions[out_sess_slot].sizes.last().copied(),
        Some((256, 144))
    );
    assert_eq!(
        cap.state.frames[parked_slot].failed,
        Some(FailureReason::BufferConstraints)
    );
    parked_frame.destroy();
}

fn check_toplevel_close(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    cap: &mut ConnectedPeer,
    qh: &QueueHandle<CaptureClient>,
) {
    let mut app = ConnectedPeer::connect(display, state, Arc::new(ClientState::default()));
    let app_qh = app.queue.handle();
    let window = Window::new(&app, &app_qh, "closing-target", "wm");
    app.pump(display, state);
    cap.pump(display, state);

    let tl_handle = cap.foreign_handle("closing-target", "foreign handle for closing-target");
    let tl_src = cap
        .state
        .toplevel_source_mgr
        .clone()
        .expect("tl_src_mgr")
        .create_source(&tl_handle, qh, ());
    let (tl_sess_slot, _tl_sess) = cap.session(&tl_src, qh, "copy_mgr");
    cap.pump(display, state);
    assert!(!cap.state.sessions[tl_sess_slot].stopped);

    window.destroy();
    app.pump(display, state);
    cap.pump(display, state);
    assert!(
        cap.state.sessions[tl_sess_slot].stopped,
        "destroying captured toplevel must immediately emit session.stopped()"
    );
}

// ---------------------------------------------------------------------------
// 4. Cursor session `enter` / `position` / `hotspot` / `leave` + protocol errors
// ---------------------------------------------------------------------------

#[test]
fn cursor_session_events_cursor_frame_capture_and_protocol_errors() {
    let (mut display, mut state, _tmp) = init_compositor(240, 160);

    let mut app =
        ConnectedPeer::connect(&mut display, &mut state, Arc::new(ClientState::default()));
    let app_qh = app.queue.handle();
    let _window = Window::new(&app, &app_qh, "cursor-capture-win", "wm");
    app.pump(&mut display, &mut state);
    let win_id = *state.windows.keys().next().expect("win_id");
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(40.0, 30.0, 100.0, 80.0),
    });
    settle_windows(&mut state);

    // Place pointer outside the window initially.
    state.apply_pointer_motion((5.0, 5.0).into(), 1);

    let mut cap =
        ConnectedPeer::connect(&mut display, &mut state, Arc::new(ClientState::default()));
    let qh = cap.queue.handle();
    let tl_handle = cap.foreign_handle("cursor-capture-win", "foreign handle");
    let src = cap
        .state
        .toplevel_source_mgr
        .clone()
        .expect("tl_src_mgr")
        .create_source(&tl_handle, &qh, ());
    let copy_mgr = cap.state.copy_mgr.clone().expect("copy_mgr");
    let ptr = cap.state.pointer.clone().expect("wl_pointer");
    let shm = cap.state.shm.clone().expect("wl_shm");

    let cur_slot = cap.state.alloc_cursor();
    let cur_sess = copy_mgr.create_pointer_cursor_session(&src, &ptr, &qh, cur_slot);
    let inner_slot = cap.state.alloc_session();
    let inner_sess = cur_sess.get_capture_session(&qh, inner_slot);
    cap.pump(&mut display, &mut state);

    let default_spr =
        check_cursor_entry(&mut display, &mut state, &mut cap, (cur_slot, inner_slot));
    // Capture a real cursor sprite RGBA frame through the inner capture session.
    let (mut cur_file, _cur_pool, cur_buf) =
        create_shm_buffer(&shm, &qh, (default_spr.width, default_spr.height), [0; 4]);
    let f_slot = cap.state.alloc_frame();
    let cur_frame = inner_sess.create_frame(&qh, f_slot);
    cur_frame.attach_buffer(&cur_buf);
    cur_frame.capture();
    cap.pump(&mut display, &mut state);
    state.process_headless_captures();
    cap.pump(&mut display, &mut state);
    assert!(cap.state.frames[f_slot].ready);
    assert_eq!(
        read_shm_pixel(&mut cur_file, default_spr.width, 0, 0)[3],
        255,
        "cursor sprite top-left outline pixel must be opaque"
    );
    cur_frame.destroy();

    check_cursor_change_and_leave(&mut display, &mut state, &mut cap, cur_slot);
    check_duplicate_session(&mut display, &mut state);
    check_frame_errors(&mut display, &mut state);
}

fn check_cursor_entry(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    cap: &mut ConnectedPeer,
    (cur_slot, inner_slot): (usize, usize),
) -> kylver_compositor::cursor_theme::CursorSprite {
    assert_eq!(cap.state.cursors[cur_slot].enters, 0);
    let default_spr = fallback_cursor_sprite(CursorIcon::Default);
    assert_eq!(
        cap.state.sessions[inner_slot].sizes,
        vec![(default_spr.width, default_spr.height)]
    );

    // Enter window at global (65, 55) -> local (25, 25).
    state.apply_pointer_motion((65.0, 55.0).into(), 2);
    cap.pump(display, state);
    assert_eq!(cap.state.cursors[cur_slot].enters, 1);
    assert_eq!(cap.state.cursors[cur_slot].positions, vec![(25, 25)]);
    assert_eq!(
        cap.state.cursors[cur_slot].hotspots,
        vec![(default_spr.hotspot_x, default_spr.hotspot_y)]
    );

    default_spr
}

fn check_cursor_change_and_leave(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    cap: &mut ConnectedPeer,
    cur_slot: usize,
) {
    // Cursor shape change updates hotspot cleanly.
    state.cursor_status = CursorImageStatus::Named(CursorIcon::Pointer);
    state.sync_image_copy_cursors();
    cap.pump(display, state);
    let ptr_spr = fallback_cursor_sprite(CursorIcon::Pointer);
    assert_eq!(
        cap.state.cursors[cur_slot].hotspots.last().copied(),
        Some((ptr_spr.hotspot_x, ptr_spr.hotspot_y))
    );

    // Moving pointer outside the window emits `leave`.
    state.apply_pointer_motion((220.0, 150.0).into(), 3);
    cap.pump(display, state);
    assert_eq!(cap.state.cursors[cur_slot].leaves, 1);
}

fn check_duplicate_session(display: &mut Display<KylverState>, state: &mut KylverState) {
    let mut c = ConnectedPeer::connect(display, state, Arc::new(ClientState::default()));
    let cqh = c.queue.handle();
    let osrc = c
        .state
        .output_source_mgr
        .clone()
        .expect("mgr")
        .create_source(&c.state.outputs[0].0, &cqh, ());
    let cptr = c.state.pointer.clone().expect("ptr");
    let cs = c.state.alloc_cursor();
    let csess = c
        .state
        .copy_mgr
        .clone()
        .expect("mgr")
        .create_pointer_cursor_session(&osrc, &cptr, &cqh, cs);
    let s1 = c.state.alloc_session();
    let _i1 = csess.get_capture_session(&cqh, s1);
    let s2 = c.state.alloc_session();
    let _i2 = csess.get_capture_session(&cqh, s2);
    c.pump_expect_protocol_error(
        display,
        state,
        (
            "ext_image_copy_capture_cursor_session_v1",
            ext_image_copy_capture_cursor_session_v1::Error::DuplicateSession as u32,
        ),
    );
}

fn output_frame(
    c: &mut ConnectedPeer,
    cqh: &QueueHandle<CaptureClient>,
) -> ExtImageCopyCaptureFrameV1 {
    let osrc = c
        .state
        .output_source_mgr
        .clone()
        .expect("mgr")
        .create_source(&c.state.outputs[0].0, cqh, ());
    let (_, sess) = c.session(&osrc, cqh, "mgr");
    let fs = c.state.alloc_frame();
    sess.create_frame(cqh, fs)
}

fn check_frame_errors(display: &mut Display<KylverState>, state: &mut KylverState) {
    // 2. `NoBuffer` when calling `capture` without attaching a buffer.
    {
        let mut c = ConnectedPeer::connect(display, state, Arc::new(ClientState::default()));
        let cqh = c.queue.handle();
        let frame = output_frame(&mut c, &cqh);
        frame.capture();
        c.pump_expect_protocol_error(
            display,
            state,
            (
                "ext_image_copy_capture_frame_v1",
                ext_image_copy_capture_frame_v1::Error::NoBuffer as u32,
            ),
        );
    }

    // 3. `InvalidBufferDamage` when width/height is non-positive.
    {
        let mut c = ConnectedPeer::connect(display, state, Arc::new(ClientState::default()));
        let cqh = c.queue.handle();
        let frame = output_frame(&mut c, &cqh);
        frame.damage_buffer(0, 0, -4, 10);
        c.pump_expect_protocol_error(
            display,
            state,
            (
                "ext_image_copy_capture_frame_v1",
                ext_image_copy_capture_frame_v1::Error::InvalidBufferDamage as u32,
            ),
        );
    }

    // 4. `AlreadyCaptured` on duplicate `capture`.
    {
        let mut c = ConnectedPeer::connect(display, state, Arc::new(ClientState::default()));
        let cqh = c.queue.handle();
        let cshm = c.state.shm.clone().expect("shm");
        let (_f, _p, b) = create_shm_buffer(&cshm, &cqh, (240, 160), [0; 4]);
        let frame = output_frame(&mut c, &cqh);
        frame.attach_buffer(&b);
        frame.capture();
        frame.capture();
        c.pump_expect_protocol_error(
            display,
            state,
            (
                "ext_image_copy_capture_frame_v1",
                ext_image_copy_capture_frame_v1::Error::AlreadyCaptured as u32,
            ),
        );
    }
}

// ---------------------------------------------------------------------------
// 5. Upgraded `zwlr_screencopy_v1` `wl_output` resolution & stale/OOB failure
// ---------------------------------------------------------------------------

#[test]
fn upgraded_zwlr_screencopy_v1_resolves_wl_output_and_fails_on_stale_or_invalid_output() {
    let (mut display, mut state, _tmp) = init_compositor(640, 480);

    // Add a distinct secondary output `HDMI-A-1` (800x600 at x=640).
    let hdmi_id = state.add_output(OutputSummary {
        name: "HDMI-A-1".to_owned(),
        make: "Test".to_owned(),
        model: "Secondary".to_owned(),
        description: "Secondary HDMI".to_owned(),
        x: 640,
        y: 0,
        width: 800,
        height: 600,
        refresh_mhz: 60_000,
        scale_120: 120,
        transform: 0,
        enabled: true,
        focused: false,
        active_workspace: 2,
        ..OutputSummary::default()
    });

    let peer = ConnectedPeer::connect(&mut display, &mut state, Arc::new(ClientState::default()));
    let mut manager = screencopy::Screencopy::bind(peer);
    let _pixels = manager.check_copy(&mut display, &mut state);
    manager.check_out_of_bounds(&mut display, &mut state);

    // 3. Removing HDMI-A-1 causes `capture_output` on the stale `wl_output` to emit `failed()`.
    assert!(state.remove_output(hdmi_id).is_some());
    manager.check_stale(&mut display, &mut state);
}

// ---------------------------------------------------------------------------
// 6. Inactive-workspace toplevel screencast exempts frame callback throttling
// ---------------------------------------------------------------------------

#[test]
fn inactive_workspace_toplevel_screencast_receives_active_frame_callbacks_and_continuous_frames() {
    let (mut display, mut state, _tmp) = init_compositor(240, 180);

    // Connect an app client with two toplevel windows on workspace 1.
    let mut app =
        ConnectedPeer::connect(&mut display, &mut state, Arc::new(ClientState::default()));
    let app_qh = app.queue.handle();
    let app_comp = app.state.compositor.clone().expect("wl_compositor");
    let app_shm = app.state.shm.clone().expect("wl_shm");
    let app_wm = app.state.wm_base.clone().expect("xdg_wm_base");

    // Solid GREEN buffer (BGRA = [0, 255, 0, 255]) and solid BLUE buffer (BGRA = [255, 0, 0, 255]).
    let (_fa_green, _pa_green, buf_green) =
        create_shm_buffer(&app_shm, &app_qh, (100, 80), [0, 255, 0, 255]);
    let (_fa_blue, _pa_blue, buf_blue) =
        create_shm_buffer(&app_shm, &app_qh, (100, 80), [255, 0, 0, 255]);
    let (_fb_red, _pb_red, buf_red) =
        create_shm_buffer(&app_shm, &app_qh, (100, 80), [0, 0, 255, 255]);

    let surf_a = app_comp.create_surface(&app_qh, ());
    let xdg_a = app_wm.get_xdg_surface(&surf_a, &app_qh, ());
    let tl_a = xdg_a.get_toplevel(&app_qh, ());
    tl_a.set_title("inactive-cast-target".to_owned());
    surf_a.attach(Some(&buf_green), 0, 0);
    surf_a.damage_buffer(0, 0, 100, 80);
    surf_a.commit();

    let surf_b = app_comp.create_surface(&app_qh, ());
    let xdg_b = app_wm.get_xdg_surface(&surf_b, &app_qh, ());
    let tl_b = xdg_b.get_toplevel(&app_qh, ());
    tl_b.set_title("inactive-uncaptured-sibling".to_owned());
    surf_b.attach(Some(&buf_red), 0, 0);
    surf_b.damage_buffer(0, 0, 100, 80);
    surf_b.commit();
    app.pump(&mut display, &mut state);

    let (win_a, win_b, size) = inactive::switch_away(&mut state);
    let slot_a = app.state.alloc_frame_callback_slot();
    let slot_b = app.state.alloc_frame_callback_slot();

    // 1. Before screencast starts, BOTH inactive-workspace windows are throttled to 1 FPS.
    let _cb_a0 = surf_a.frame(&app_qh, slot_a);
    surf_a.commit();
    let _cb_b0 = surf_b.frame(&app_qh, slot_b);
    surf_b.commit();
    app.pump(&mut display, &mut state);
    assert!(!state.has_visible_pending_frame_callbacks());
    assert!(state.has_inactive_pending_frame_callbacks());
    state.send_visible_frame_callbacks();
    app.pump(&mut display, &mut state);
    assert_eq!(app.state.frame_done_counts[slot_a], 0);
    assert_eq!(app.state.frame_done_counts[slot_b], 0);

    let mut windows = inactive::Windows {
        app: &mut app,
        app_qh: &app_qh,
        surf_a: &surf_a,
        buf_blue: &buf_blue,
        slot_a,
        slot_b,
        win_a,
        win_b,
    };
    windows.check_screencast(&mut display, &mut state, size);
}
