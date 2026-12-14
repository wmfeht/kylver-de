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

impl Dispatch<wl_callback::WlCallback, usize> for CaptureClient {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        ev: wl_callback::Event,
        slot: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(ev, wl_callback::Event::Done { .. }) {
            state.frame_done_counts[*slot] += 1;
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for CaptureClient {
    fn event(
        state: &mut Self,
        reg: &wl_registry::WlRegistry,
        ev: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            match interface.as_str() {
                "wl_compositor" => state.compositor = Some(reg.bind(name, version.min(5), qh, ())),
                "wl_shm" => state.shm = Some(reg.bind(name, version.min(1), qh, ())),
                "xdg_wm_base" => state.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
                "wl_seat" => state.seat = Some(reg.bind(name, version.min(7), qh, ())),
                "wl_output" => {
                    let idx = state.outputs.len();
                    let out = reg.bind(name, version.min(4), qh, idx);
                    state.outputs.push((out, None));
                }
                "kylver_shell_manager_v1" => {
                    state.shell_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "ext_foreign_toplevel_list_v1" => {
                    state.foreign_list = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "ext_output_image_capture_source_manager_v1" => {
                    state.output_source_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                    state.toplevel_source_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "ext_image_copy_capture_manager_v1" => {
                    state.copy_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "zwlr_screencopy_manager_v1" => {
                    state.sc_global = Some((name, version.min(3)));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, usize> for CaptureClient {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        ev: wl_output::Event,
        &idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = ev
            && let Some(slot) = state.outputs.get_mut(idx)
        {
            slot.1 = Some(name);
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for CaptureClient {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        ev: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities { .. } = ev
            && state.pointer.is_none()
        {
            state.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for CaptureClient {
    fn event(
        _: &mut Self,
        wm: &xdg_wm_base::XdgWmBase,
        ev: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            wm.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for CaptureClient {
    fn event(
        _: &mut Self,
        xdg: &xdg_surface::XdgSurface,
        ev: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = ev {
            xdg.ack_configure(serial);
        }
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for CaptureClient {
    fn event(
        state: &mut Self,
        _: &ExtForeignToplevelListV1,
        ev: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = ev {
            state.foreign_handles.push(ForeignRecord {
                handle: Some(toplevel),
                title: String::new(),
                closed: false,
            });
        }
    }

    wayland_client::event_created_child!(
        CaptureClient,
        ExtForeignToplevelListV1,
        [
            ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
        ]
    );
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for CaptureClient {
    fn event(
        state: &mut Self,
        proxy: &ExtForeignToplevelHandleV1,
        ev: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(rec) = state
            .foreign_handles
            .iter_mut()
            .find(|r| r.handle.as_ref() == Some(proxy))
        else {
            return;
        };
        match ev {
            ext_foreign_toplevel_handle_v1::Event::Title { title } => rec.title = title,
            ext_foreign_toplevel_handle_v1::Event::Closed => rec.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, usize> for CaptureClient {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        ev: ext_image_copy_capture_session_v1::Event,
        &slot: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(rec) = state.sessions.get_mut(slot) else {
            return;
        };
        match ev {
            ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
                rec.sizes.push((width, height));
            }
            ext_image_copy_capture_session_v1::Event::ShmFormat {
                format: WEnum::Value(fmt),
            } => rec.shm_formats.push(fmt),
            ext_image_copy_capture_session_v1::Event::Done => rec.done_count += 1,
            ext_image_copy_capture_session_v1::Event::Stopped => rec.stopped = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, usize> for CaptureClient {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        ev: ext_image_copy_capture_frame_v1::Event,
        &slot: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(rec) = state.frames.get_mut(slot) else {
            return;
        };
        match ev {
            ext_image_copy_capture_frame_v1::Event::Transform {
                transform: WEnum::Value(tr),
            } => rec.transforms.push(tr),
            ext_image_copy_capture_frame_v1::Event::Damage {
                x,
                y,
                width,
                height,
            } => rec.damages.push((x, y, width, height)),
            ext_image_copy_capture_frame_v1::Event::PresentationTime {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => rec.presentation_times.push((tv_sec_hi, tv_sec_lo, tv_nsec)),
            ext_image_copy_capture_frame_v1::Event::Ready => rec.ready = true,
            ext_image_copy_capture_frame_v1::Event::Failed {
                reason: WEnum::Value(reason),
            } => rec.failed = Some(reason),
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureCursorSessionV1, usize> for CaptureClient {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureCursorSessionV1,
        ev: ext_image_copy_capture_cursor_session_v1::Event,
        &slot: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(rec) = state.cursors.get_mut(slot) else {
            return;
        };
        match ev {
            ext_image_copy_capture_cursor_session_v1::Event::Enter => rec.enters += 1,
            ext_image_copy_capture_cursor_session_v1::Event::Leave => rec.leaves += 1,
            ext_image_copy_capture_cursor_session_v1::Event::Position { x, y } => {
                rec.positions.push((x, y));
            }
            ext_image_copy_capture_cursor_session_v1::Event::Hotspot { x, y } => {
                rec.hotspots.push((x, y));
            }
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(CaptureClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(CaptureClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(CaptureClient: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(CaptureClient: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(CaptureClient: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(CaptureClient: ignore wl_pointer::WlPointer);
wayland_client::delegate_noop!(CaptureClient: ignore xdg_toplevel::XdgToplevel);
wayland_client::delegate_noop!(CaptureClient: ignore KylverShellManagerV1);
wayland_client::delegate_noop!(CaptureClient: ignore KylverShellPanelV1);
wayland_client::delegate_noop!(CaptureClient: ignore ExtOutputImageCaptureSourceManagerV1);
wayland_client::delegate_noop!(CaptureClient: ignore ExtForeignToplevelImageCaptureSourceManagerV1);
wayland_client::delegate_noop!(CaptureClient: ignore ExtImageCaptureSourceV1);
wayland_client::delegate_noop!(CaptureClient: ignore ExtImageCopyCaptureManagerV1);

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
        expected_interface: &str,
        expected_code: u32,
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

fn init_compositor(width: i32, height: i32) -> (Display<KylverState>, KylverState) {
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-img-cap-test".to_owned(),
        Size::new(width, height),
        false,
        None,
        None,
        None,
    )
    .expect("KylverState");
    state.headless_mode = true;
    (display, state)
}

fn create_shm_buffer(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<CaptureClient>,
    width: u32,
    height: u32,
    format: wl_shm::Format,
    pixel: [u8; 4],
) -> (File, wl_shm_pool::WlShmPool, wl_buffer::WlBuffer) {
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
        format,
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

// ---------------------------------------------------------------------------
// 1. Output capture (`wl_shm` round-trip on Stage B `llvmpipe`)
// ---------------------------------------------------------------------------

#[test]
fn output_capture_wl_shm_verifies_rendered_pixels_transform_damage_presentation_time_and_ready() {
    let (out_w, out_h) = (240_u32, 160_u32);
    let (mut display, mut state) = init_compositor(out_w as i32, out_h as i32);
    let output_id = state.primary_output().expect("primary output").id;

    // Record a deterministic monotonic hardware VBlank timestamp on the output.
    let vblank_ts = Duration::new(987, 654_321_000);
    state.record_output_vblank(output_id, vblank_ts, 19);

    // Map an app window painted vivid ORANGE (R=248, G=128, B=24, A=255 -> LE ARGB8888 [24, 128, 248, 255]).
    let mut app =
        ConnectedPeer::connect(&mut display, &mut state, Arc::new(ClientState::default()));
    let app_qh = app.queue.handle();
    let app_surf = app
        .state
        .compositor
        .clone()
        .expect("comp")
        .create_surface(&app_qh, ());
    let app_xdg =
        app.state
            .wm_base
            .clone()
            .expect("wm_base")
            .get_xdg_surface(&app_surf, &app_qh, ());
    let app_tl = app_xdg.get_toplevel(&app_qh, ());
    app_tl.set_title("orange-output-test".to_owned());
    app_surf.commit();
    app.pump(&mut display, &mut state);

    let (_app_file, _app_pool, app_buf) = create_shm_buffer(
        &app.state.shm.clone().expect("shm"),
        &app_qh,
        120,
        80,
        wl_shm::Format::Argb8888,
        [24, 128, 248, 255],
    );
    app_surf.attach(Some(&app_buf), 0, 0);
    app_surf.damage_buffer(0, 0, 120, 80);
    app_surf.commit();
    app.pump(&mut display, &mut state);

    let win_id = *state.windows.keys().next().expect("window id");
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(30.0, 30.0, 120.0, 80.0),
    });
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }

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
    let sess_slot = cap.state.alloc_session();
    let session = cap
        .state
        .copy_mgr
        .clone()
        .expect("ext_image_copy_capture_manager_v1")
        .create_session(
            &source,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &cap_qh,
            sess_slot,
        );
    cap.pump(&mut display, &mut state);

    assert_eq!(cap.state.sessions[sess_slot].sizes, vec![(out_w, out_h)]);
    assert!(
        cap.state.sessions[sess_slot]
            .shm_formats
            .contains(&wl_shm::Format::Argb8888)
    );
    assert_eq!(cap.state.sessions[sess_slot].done_count, 1);

    // Submit frame 1 and render through real Stage B Vulkan/wgpu (`llvmpipe`).
    let (mut shm_file1, _pool1, buf1) = create_shm_buffer(
        &cap.state.shm.clone().expect("shm"),
        &cap_qh,
        out_w,
        out_h,
        wl_shm::Format::Argb8888,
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

    let f1 = &cap.state.frames[f1_slot];
    assert!(f1.ready, "output capture frame must complete with ready()");
    assert!(f1.failed.is_none());
    assert_eq!(f1.transforms, vec![wl_output::Transform::Normal]);
    assert_eq!(f1.damages, vec![(0, 0, out_w as i32, out_h as i32)]);
    assert_eq!(f1.presentation_times, vec![(0, 987, 654_321_000)]);

    // Sample interior of the floating orange window at (90, 80) in LE ARGB8888 [B, G, R, A].
    let sampled_bgra = read_shm_pixel(&mut shm_file1, out_w, 90, 80);
    assert!(
        sampled_bgra[2] > 200
            && (90..=170).contains(&sampled_bgra[1])
            && sampled_bgra[0] < 60
            && sampled_bgra[3] == 255,
        "output capture must contain real Stage B rendered orange window pixels, got BGRA={sampled_bgra:?}"
    );
    frame1.destroy();
    cap.pump(&mut display, &mut state);

    // Frame 2 must stay damage-paced (parked) until new output damage arrives.
    let (_shm_file2, _pool2, buf2) = create_shm_buffer(
        &cap.state.shm.clone().expect("shm"),
        &cap_qh,
        out_w,
        out_h,
        wl_shm::Format::Argb8888,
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

// ---------------------------------------------------------------------------
// 2. Single-window isolated toplevel capture (zero sibling / panel bleed)
// ---------------------------------------------------------------------------

#[test]
fn single_window_isolated_toplevel_capture_blocks_sibling_and_shell_panel_bleed() {
    let (out_w, out_h) = (240_u32, 160_u32);
    let (mut display, mut state) = init_compositor(out_w as i32, out_h as i32);

    // Map Window A ("target-green") and overlapping sibling Window B ("sibling-blue").
    let mut app =
        ConnectedPeer::connect(&mut display, &mut state, Arc::new(ClientState::default()));
    let app_qh = app.queue.handle();
    let app_comp = app.state.compositor.clone().expect("comp");
    let app_wm = app.state.wm_base.clone().expect("wm");
    let app_shm = app.state.shm.clone().expect("shm");

    let surf_a = app_comp.create_surface(&app_qh, ());
    let xdg_a = app_wm.get_xdg_surface(&surf_a, &app_qh, ());
    let tl_a = xdg_a.get_toplevel(&app_qh, ());
    tl_a.set_title("target-green".to_owned());
    surf_a.commit();
    app.pump(&mut display, &mut state);
    let (_fa, _pa, buf_a) = create_shm_buffer(
        &app_shm,
        &app_qh,
        100,
        80,
        wl_shm::Format::Argb8888,
        [0, 240, 0, 255], // pure GREEN
    );
    surf_a.attach(Some(&buf_a), 0, 0);
    surf_a.damage_buffer(0, 0, 100, 80);
    surf_a.commit();
    app.pump(&mut display, &mut state);
    let win_a = *state.windows.keys().next().expect("win A");
    state.dispatch(Action::SetFloatingRect {
        id: win_a,
        rect: Rect::new(20.0, 20.0, 100.0, 80.0),
    });

    let surf_b = app_comp.create_surface(&app_qh, ());
    let xdg_b = app_wm.get_xdg_surface(&surf_b, &app_qh, ());
    let tl_b = xdg_b.get_toplevel(&app_qh, ());
    tl_b.set_title("sibling-blue".to_owned());
    surf_b.commit();
    app.pump(&mut display, &mut state);
    let (_fb, _pb, buf_b) = create_shm_buffer(
        &app_shm,
        &app_qh,
        100,
        80,
        wl_shm::Format::Argb8888,
        [245, 0, 0, 255], // pure BLUE
    );
    surf_b.attach(Some(&buf_b), 0, 0);
    surf_b.damage_buffer(0, 0, 100, 80);
    surf_b.commit();
    app.pump(&mut display, &mut state);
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
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }

    // Mount a bright RED trusted shell overlay panel covering the exact same area!
    let mut shell = ConnectedPeer::connect(
        &mut display,
        &mut state,
        Arc::new(ClientState::trusted_shell()),
    );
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

    fn red_view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().fill(Color {
            r: 0.96,
            g: 0.04,
            b: 0.04,
            a: 1.0,
        })
    }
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
    shell.pump(&mut display, &mut state);

    // Capturer creates an isolated toplevel capture session for Window A ONLY.
    let mut cap =
        ConnectedPeer::connect(&mut display, &mut state, Arc::new(ClientState::default()));
    let cap_qh = cap.queue.handle();
    let handle_a = cap
        .state
        .foreign_handles
        .iter()
        .find(|r| r.title == "target-green")
        .and_then(|r| r.handle.clone())
        .expect("foreign toplevel handle for target-green");
    let source_a = cap
        .state
        .toplevel_source_mgr
        .clone()
        .expect("ext_foreign_toplevel_image_capture_source_manager_v1")
        .create_source(&handle_a, &cap_qh, ());
    let sess_slot = cap.state.alloc_session();
    let session = cap
        .state
        .copy_mgr
        .clone()
        .expect("copy_mgr")
        .create_session(
            &source_a,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &cap_qh,
            sess_slot,
        );
    cap.pump(&mut display, &mut state);
    assert_eq!(cap.state.sessions[sess_slot].sizes, vec![(100, 80)]);

    let (mut cap_file, _cap_pool, cap_buf) = create_shm_buffer(
        &cap.state.shm.clone().expect("shm"),
        &cap_qh,
        100,
        80,
        wl_shm::Format::Argb8888,
        [0, 0, 0, 0],
    );
    let f_slot = cap.state.alloc_frame();
    let frame = session.create_frame(&cap_qh, f_slot);
    frame.attach_buffer(&cap_buf);
    frame.damage_buffer(0, 0, 100, 80);
    frame.capture();
    cap.pump(&mut display, &mut state);

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext (llvmpipe)");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    state.process_wgpu_captures(&mut scene_host, &mut panel_host, None, false);
    cap.pump(&mut display, &mut state);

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
    let (mut display, mut state) = init_compositor(160, 120);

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
    let out_sess_slot = cap.state.alloc_session();
    let out_sess = cap
        .state
        .copy_mgr
        .clone()
        .expect("copy_mgr")
        .create_session(
            &out_src,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &qh,
            out_sess_slot,
        );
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
    let (_old_f, _old_p, old_buf) =
        create_shm_buffer(&shm, &qh, 160, 120, wl_shm::Format::Argb8888, [0; 4]);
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
    let (_new_f, _new_p, new_buf) =
        create_shm_buffer(&shm, &qh, 200, 150, wl_shm::Format::Argb8888, [0; 4]);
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

    // Parked frame also fails with BufferConstraints when resized while waiting for damage.
    let parked_slot = cap.state.alloc_frame();
    let parked_frame = out_sess.create_frame(&qh, parked_slot);
    parked_frame.attach_buffer(&new_buf);
    parked_frame.capture();
    cap.pump(&mut display, &mut state);
    assert!(!cap.state.frames[parked_slot].ready);
    assert!(cap.state.frames[parked_slot].failed.is_none());

    state.resize_output(Size::new(256, 144));
    cap.pump(&mut display, &mut state);
    assert_eq!(
        cap.state.sessions[out_sess_slot].sizes.last().copied(),
        Some((256, 144))
    );
    assert_eq!(
        cap.state.frames[parked_slot].failed,
        Some(FailureReason::BufferConstraints)
    );
    parked_frame.destroy();
    out_sess.destroy();
    out_src.destroy();

    // Part B: Closing a captured toplevel emits `session.stopped()`.
    let mut app =
        ConnectedPeer::connect(&mut display, &mut state, Arc::new(ClientState::default()));
    let app_qh = app.queue.handle();
    let surf = app
        .state
        .compositor
        .clone()
        .expect("comp")
        .create_surface(&app_qh, ());
    let xdg = app
        .state
        .wm_base
        .clone()
        .expect("wm")
        .get_xdg_surface(&surf, &app_qh, ());
    let tl = xdg.get_toplevel(&app_qh, ());
    tl.set_title("closing-target".to_owned());
    surf.commit();
    app.pump(&mut display, &mut state);
    cap.pump(&mut display, &mut state);

    let tl_handle = cap
        .state
        .foreign_handles
        .iter()
        .find(|r| r.title == "closing-target")
        .and_then(|r| r.handle.clone())
        .expect("foreign handle for closing-target");
    let tl_src = cap
        .state
        .toplevel_source_mgr
        .clone()
        .expect("tl_src_mgr")
        .create_source(&tl_handle, &qh, ());
    let tl_sess_slot = cap.state.alloc_session();
    let _tl_sess = cap
        .state
        .copy_mgr
        .clone()
        .expect("copy_mgr")
        .create_session(
            &tl_src,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &qh,
            tl_sess_slot,
        );
    cap.pump(&mut display, &mut state);
    assert!(!cap.state.sessions[tl_sess_slot].stopped);

    tl.destroy();
    xdg.destroy();
    surf.destroy();
    app.pump(&mut display, &mut state);
    cap.pump(&mut display, &mut state);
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
    let (mut display, mut state) = init_compositor(240, 160);

    let mut app =
        ConnectedPeer::connect(&mut display, &mut state, Arc::new(ClientState::default()));
    let app_qh = app.queue.handle();
    let surf = app
        .state
        .compositor
        .clone()
        .expect("comp")
        .create_surface(&app_qh, ());
    let xdg = app
        .state
        .wm_base
        .clone()
        .expect("wm")
        .get_xdg_surface(&surf, &app_qh, ());
    let tl = xdg.get_toplevel(&app_qh, ());
    tl.set_title("cursor-capture-win".to_owned());
    surf.commit();
    app.pump(&mut display, &mut state);
    let win_id = *state.windows.keys().next().expect("win_id");
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(40.0, 30.0, 100.0, 80.0),
    });
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }

    // Place pointer outside the window initially.
    state.apply_pointer_motion((5.0, 5.0).into(), 1);

    let mut cap =
        ConnectedPeer::connect(&mut display, &mut state, Arc::new(ClientState::default()));
    let qh = cap.queue.handle();
    let tl_handle = cap
        .state
        .foreign_handles
        .iter()
        .find(|r| r.title == "cursor-capture-win")
        .and_then(|r| r.handle.clone())
        .expect("foreign handle");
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

    assert_eq!(cap.state.cursors[cur_slot].enters, 0);
    let default_spr = fallback_cursor_sprite(CursorIcon::Default);
    assert_eq!(
        cap.state.sessions[inner_slot].sizes,
        vec![(default_spr.width, default_spr.height)]
    );

    // Enter window at global (65, 55) -> local (25, 25).
    state.apply_pointer_motion((65.0, 55.0).into(), 2);
    cap.pump(&mut display, &mut state);
    assert_eq!(cap.state.cursors[cur_slot].enters, 1);
    assert_eq!(cap.state.cursors[cur_slot].positions, vec![(25, 25)]);
    assert_eq!(
        cap.state.cursors[cur_slot].hotspots,
        vec![(default_spr.hotspot_x, default_spr.hotspot_y)]
    );

    // Capture a real cursor sprite RGBA frame through the inner capture session.
    let (mut cur_file, _cur_pool, cur_buf) = create_shm_buffer(
        &shm,
        &qh,
        default_spr.width,
        default_spr.height,
        wl_shm::Format::Argb8888,
        [0; 4],
    );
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

    // Cursor shape change updates hotspot cleanly.
    state.cursor_status = CursorImageStatus::Named(CursorIcon::Pointer);
    state.sync_image_copy_cursors();
    cap.pump(&mut display, &mut state);
    let ptr_spr = fallback_cursor_sprite(CursorIcon::Pointer);
    assert_eq!(
        cap.state.cursors[cur_slot].hotspots.last().copied(),
        Some((ptr_spr.hotspot_x, ptr_spr.hotspot_y))
    );

    // Moving pointer outside the window emits `leave`.
    state.apply_pointer_motion((220.0, 150.0).into(), 3);
    cap.pump(&mut display, &mut state);
    assert_eq!(cap.state.cursors[cur_slot].leaves, 1);

    // Verify protocol errors on fresh connections:
    // 1. `DuplicateSession` on calling `get_capture_session` twice.
    {
        let mut c =
            ConnectedPeer::connect(&mut display, &mut state, Arc::new(ClientState::default()));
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
            &mut display,
            &mut state,
            "ext_image_copy_capture_cursor_session_v1",
            ext_image_copy_capture_cursor_session_v1::Error::DuplicateSession as u32,
        );
    }

    // 2. `NoBuffer` when calling `capture` without attaching a buffer.
    {
        let mut c =
            ConnectedPeer::connect(&mut display, &mut state, Arc::new(ClientState::default()));
        let cqh = c.queue.handle();
        let osrc = c
            .state
            .output_source_mgr
            .clone()
            .expect("mgr")
            .create_source(&c.state.outputs[0].0, &cqh, ());
        let ss = c.state.alloc_session();
        let sess = c.state.copy_mgr.clone().expect("mgr").create_session(
            &osrc,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &cqh,
            ss,
        );
        let fs = c.state.alloc_frame();
        let frame = sess.create_frame(&cqh, fs);
        frame.capture();
        c.pump_expect_protocol_error(
            &mut display,
            &mut state,
            "ext_image_copy_capture_frame_v1",
            ext_image_copy_capture_frame_v1::Error::NoBuffer as u32,
        );
    }

    // 3. `InvalidBufferDamage` when width/height is non-positive.
    {
        let mut c =
            ConnectedPeer::connect(&mut display, &mut state, Arc::new(ClientState::default()));
        let cqh = c.queue.handle();
        let osrc = c
            .state
            .output_source_mgr
            .clone()
            .expect("mgr")
            .create_source(&c.state.outputs[0].0, &cqh, ());
        let ss = c.state.alloc_session();
        let sess = c.state.copy_mgr.clone().expect("mgr").create_session(
            &osrc,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &cqh,
            ss,
        );
        let fs = c.state.alloc_frame();
        let frame = sess.create_frame(&cqh, fs);
        frame.damage_buffer(0, 0, -4, 10);
        c.pump_expect_protocol_error(
            &mut display,
            &mut state,
            "ext_image_copy_capture_frame_v1",
            ext_image_copy_capture_frame_v1::Error::InvalidBufferDamage as u32,
        );
    }

    // 4. `AlreadyCaptured` on duplicate `capture`.
    {
        let mut c =
            ConnectedPeer::connect(&mut display, &mut state, Arc::new(ClientState::default()));
        let cqh = c.queue.handle();
        let cshm = c.state.shm.clone().expect("shm");
        let (_f, _p, b) =
            create_shm_buffer(&cshm, &cqh, 240, 160, wl_shm::Format::Argb8888, [0; 4]);
        let osrc = c
            .state
            .output_source_mgr
            .clone()
            .expect("mgr")
            .create_source(&c.state.outputs[0].0, &cqh, ());
        let ss = c.state.alloc_session();
        let sess = c.state.copy_mgr.clone().expect("mgr").create_session(
            &osrc,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &cqh,
            ss,
        );
        let fs = c.state.alloc_frame();
        let frame = sess.create_frame(&cqh, fs);
        frame.attach_buffer(&b);
        frame.capture();
        frame.capture();
        c.pump_expect_protocol_error(
            &mut display,
            &mut state,
            "ext_image_copy_capture_frame_v1",
            ext_image_copy_capture_frame_v1::Error::AlreadyCaptured as u32,
        );
    }
}

// ---------------------------------------------------------------------------
// 5. Upgraded `zwlr_screencopy_v1` `wl_output` resolution & stale/OOB failure
// ---------------------------------------------------------------------------

#[derive(Default)]
struct ScFrameLog {
    shm_buffer: Option<(u32, u32, u32)>,
    buffer_done: bool,
    ready: bool,
    failed: bool,
}

struct ScFrameData(Arc<Mutex<ScFrameLog>>);

impl ObjectData for ScFrameData {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        let mut log = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match msg.opcode {
            // buffer(format, width, height, stride) = opcode 0
            0 => {
                if let [
                    Argument::Uint(_fmt),
                    Argument::Uint(w),
                    Argument::Uint(h),
                    Argument::Uint(stride),
                ] = msg.args.as_slice()
                {
                    log.shm_buffer = Some((*w, *h, *stride));
                }
            }
            // ready(tv_sec_hi, tv_sec_lo, tv_nsec) = opcode 2
            2 => log.ready = true,
            // failed() = opcode 3
            3 => log.failed = true,
            // buffer_done() = opcode 6
            6 => log.buffer_done = true,
            _ => {}
        }
        None
    }

    fn destroyed(&self, _: ClientObjectId) {}
}

struct ScNoopData;

impl ObjectData for ScNoopData {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        _: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        None
    }

    fn destroyed(&self, _: ClientObjectId) {}
}

#[test]
fn upgraded_zwlr_screencopy_v1_resolves_wl_output_and_fails_on_stale_or_invalid_output() {
    let (mut display, mut state) = init_compositor(640, 480);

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

    let mut peer =
        ConnectedPeer::connect(&mut display, &mut state, Arc::new(ClientState::default()));
    let qh = peer.queue.handle();
    let shm = peer.state.shm.clone().expect("wl_shm");

    let (sc_name, sc_ver) = peer
        .state
        .sc_global
        .expect("zwlr_screencopy_manager_v1 advertised");
    let hdmi_out = peer
        .state
        .outputs
        .iter()
        .find(|(_, name)| name.as_deref() == Some("HDMI-A-1"))
        .map(|(out, _)| out.clone())
        .expect("HDMI-A-1 wl_output bound");

    let sc_mgr_iface =
        smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1::interface();
    let sc_frame_iface =
        smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1::interface();

    let sc_mgr_id = peer
        .conn
        .backend()
        .send_request(
            Message {
                sender_id: peer.registry.id(),
                opcode: 0,
                args: vec![
                    Argument::Uint(sc_name),
                    Argument::Str(Some(Box::new(
                        CString::new("zwlr_screencopy_manager_v1").expect("cstr"),
                    ))),
                    Argument::Uint(sc_ver),
                    Argument::NewId(ClientObjectId::null()),
                ]
                .into(),
            },
            Some(Arc::new(ScNoopData)),
            Some((sc_mgr_iface, sc_ver)),
        )
        .expect("bind zwlr_screencopy_manager_v1");

    // 1. `capture_output(HDMI-A-1)` must resolve secondary output's 800x600 size (NOT primary 640x480!).
    let f1_log = Arc::new(Mutex::new(ScFrameLog::default()));
    let f1_id = peer
        .conn
        .backend()
        .send_request(
            Message {
                sender_id: sc_mgr_id.clone(),
                opcode: 0, // capture_output(frame, overlay_cursor, output)
                args: vec![
                    Argument::NewId(ClientObjectId::null()),
                    Argument::Int(0),
                    Argument::Object(hdmi_out.id()),
                ]
                .into(),
            },
            Some(Arc::new(ScFrameData(Arc::clone(&f1_log)))),
            Some((sc_frame_iface, sc_ver)),
        )
        .expect("capture_output HDMI-A-1");
    peer.pump(&mut display, &mut state);
    {
        let log = f1_log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            log.shm_buffer,
            Some((800, 600, 800 * 4)),
            "zwlr_screencopy must advertise exact HDMI-A-1 dimensions"
        );
        assert!(log.buffer_done);
        assert!(!log.failed);
    }

    let (mut f1_file, _f1_pool, f1_buf) =
        create_shm_buffer(&shm, &qh, 800, 600, wl_shm::Format::Argb8888, [0; 4]);
    peer.conn
        .backend()
        .send_request(
            Message {
                sender_id: f1_id,
                opcode: 0, // copy(buffer)
                args: vec![Argument::Object(f1_buf.id())].into(),
            },
            None,
            None,
        )
        .expect("copy HDMI-A-1");
    peer.pump(&mut display, &mut state);
    state.process_headless_captures();
    peer.pump(&mut display, &mut state);
    assert!(
        f1_log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ready,
        "HDMI-A-1 screencopy copy() must emit ready"
    );
    assert_eq!(read_shm_pixel(&mut f1_file, 800, 10, 10)[3], 255);

    // 2. Out-of-bounds `capture_output_region` on HDMI-A-1 must emit `failed()`.
    let oob_log = Arc::new(Mutex::new(ScFrameLog::default()));
    let _oob_id = peer
        .conn
        .backend()
        .send_request(
            Message {
                sender_id: sc_mgr_id.clone(),
                opcode: 1, // capture_output_region(frame, overlay_cursor, output, x, y, w, h)
                args: vec![
                    Argument::NewId(ClientObjectId::null()),
                    Argument::Int(0),
                    Argument::Object(hdmi_out.id()),
                    Argument::Int(760),
                    Argument::Int(560),
                    Argument::Int(100),
                    Argument::Int(100),
                ]
                .into(),
            },
            Some(Arc::new(ScFrameData(Arc::clone(&oob_log)))),
            Some((sc_frame_iface, sc_ver)),
        )
        .expect("capture_output_region OOB");
    peer.pump(&mut display, &mut state);
    assert!(
        oob_log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failed,
        "out-of-bounds capture_output_region must emit failed()"
    );

    // 3. Removing HDMI-A-1 causes `capture_output` on the stale `wl_output` to emit `failed()`.
    assert!(state.remove_output(hdmi_id).is_some());
    let stale_log = Arc::new(Mutex::new(ScFrameLog::default()));
    let _stale_id = peer
        .conn
        .backend()
        .send_request(
            Message {
                sender_id: sc_mgr_id,
                opcode: 0,
                args: vec![
                    Argument::NewId(ClientObjectId::null()),
                    Argument::Int(0),
                    Argument::Object(hdmi_out.id()),
                ]
                .into(),
            },
            Some(Arc::new(ScFrameData(Arc::clone(&stale_log)))),
            Some((sc_frame_iface, sc_ver)),
        )
        .expect("capture_output on removed output");
    peer.pump(&mut display, &mut state);
    assert!(
        stale_log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failed,
        "capture_output targeting a removed/stale wl_output must emit failed() immediately"
    );
}

// ---------------------------------------------------------------------------
// 6. Inactive-workspace toplevel screencast exempts frame callback throttling
// ---------------------------------------------------------------------------

#[test]
fn inactive_workspace_toplevel_screencast_receives_active_frame_callbacks_and_continuous_frames() {
    let (mut display, mut state) = init_compositor(240, 180);

    // Connect an app client with two toplevel windows on workspace 1.
    let mut app =
        ConnectedPeer::connect(&mut display, &mut state, Arc::new(ClientState::default()));
    let app_qh = app.queue.handle();
    let app_comp = app.state.compositor.clone().expect("wl_compositor");
    let app_shm = app.state.shm.clone().expect("wl_shm");
    let app_wm = app.state.wm_base.clone().expect("xdg_wm_base");

    // Solid GREEN buffer (BGRA = [0, 255, 0, 255]) and solid BLUE buffer (BGRA = [255, 0, 0, 255]).
    let (_fa_green, _pa_green, buf_green) = create_shm_buffer(
        &app_shm,
        &app_qh,
        100,
        80,
        wl_shm::Format::Argb8888,
        [0, 255, 0, 255],
    );
    let (_fa_blue, _pa_blue, buf_blue) = create_shm_buffer(
        &app_shm,
        &app_qh,
        100,
        80,
        wl_shm::Format::Argb8888,
        [255, 0, 0, 255],
    );
    let (_fb_red, _pb_red, buf_red) = create_shm_buffer(
        &app_shm,
        &app_qh,
        100,
        80,
        wl_shm::Format::Argb8888,
        [0, 0, 255, 255],
    );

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

    let [win_a, win_b] = ["inactive-cast-target", "inactive-uncaptured-sibling"].map(|title| {
        *state
            .windows
            .keys()
            .find(|&&id| state.core.window(id).is_some_and(|w| w.title == title))
            .expect("mapped test window")
    });
    // SetFloatingRect takes outer dimensions. Leave room for decorations so the next
    // 100×80 buffer commit tests content damage alone, without triggering a resize.
    let insets = kylver_compositor::ssd_input::floating_window_ssd_insets(
        &state,
        win_a,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    let rect = insets.outer_rect(Rect::new(20.0, 40.0, 100.0, 80.0));
    let (width, height) = (rect.width.round() as u32, rect.height.round() as u32);
    state.dispatch(Action::SetFloatingRect { id: win_a, rect });
    state.dispatch(Action::SetFloatingRect {
        id: win_b,
        rect: Rect::new(130.0, 20.0, 100.0, 80.0),
    });

    // Switch to workspace 2 and settle animations so workspace 1 is genuinely inactive.
    state.dispatch(Action::SwitchWorkspace(2));
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 1.0, false);
    assert!(!state.is_window_visible(win_a));
    assert!(!state.is_window_visible(win_b));
    let _ = state.take_needs_redraw();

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

    // 2. Connect a capture client and start an `ext-image-copy-capture-v1` toplevel session on A.
    let mut cap =
        ConnectedPeer::connect(&mut display, &mut state, Arc::new(ClientState::default()));
    let cap_qh = cap.queue.handle();
    let handle_a = cap
        .state
        .foreign_handles
        .iter()
        .find(|r| r.title == "inactive-cast-target")
        .and_then(|r| r.handle.clone())
        .expect("foreign handle for win_a");
    let src_a = cap
        .state
        .toplevel_source_mgr
        .clone()
        .expect("toplevel_source_mgr")
        .create_source(&handle_a, &cap_qh, ());
    let sess_slot = cap.state.alloc_session();
    let session = cap
        .state
        .copy_mgr
        .clone()
        .expect("copy_mgr")
        .create_session(
            &src_a,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &cap_qh,
            sess_slot,
        );
    cap.pump(&mut display, &mut state);
    assert_eq!(cap.state.sessions[sess_slot].sizes, vec![(width, height)]);

    // Window A is now immediately exempted from 1 FPS throttling while sibling B stays throttled!
    assert!(state.is_window_actively_captured(win_a));
    assert!(!state.is_window_actively_captured(win_b));
    assert!(state.has_visible_pending_frame_callbacks());
    assert!(state.has_inactive_pending_frame_callbacks());

    state.send_visible_frame_callbacks();
    app.pump(&mut display, &mut state);
    assert_eq!(
        app.state.frame_done_counts[slot_a], 1,
        "captured inactive window must receive active-rate frame callback"
    );
    assert_eq!(
        app.state.frame_done_counts[slot_b], 0,
        "uncaptured inactive sibling must remain throttled"
    );

    // 3. Deliver continuous frames through Stage B wgpu offscreen capture while on workspace 2.
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext (llvmpipe)");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    let cap_shm = cap.state.shm.clone().expect("cap shm");
    let (mut cap_file, _cap_pool, cap_buf) = create_shm_buffer(
        &cap_shm,
        &cap_qh,
        width,
        height,
        wl_shm::Format::Argb8888,
        [0; 4],
    );

    // Frame 1: captures initial GREEN content of window A.
    let f1_slot = cap.state.alloc_frame();
    let f1 = session.create_frame(&cap_qh, f1_slot);
    f1.attach_buffer(&cap_buf);
    f1.capture();
    cap.pump(&mut display, &mut state);
    assert!(state.has_due_image_copy_captures());
    state.process_wgpu_captures(&mut scene_host, &mut panel_host, None, false);
    cap.pump(&mut display, &mut state);
    assert!(cap.state.frames[f1_slot].ready);
    let p1 = read_shm_pixel(&mut cap_file, width, width / 2, height / 2);
    assert!(
        p1[1] > 200 && p1[0] < 40 && p1[2] < 40 && p1[3] == 255,
        "frame 1 must capture GREEN pixels from inactive-workspace window A; got BGRA={p1:?}"
    );
    f1.destroy();
    cap.pump(&mut display, &mut state);

    // Frame 2: parked waiting for damage on window A.
    let f2_slot = cap.state.alloc_frame();
    let f2 = session.create_frame(&cap_qh, f2_slot);
    f2.attach_buffer(&cap_buf);
    f2.capture();
    cap.pump(&mut display, &mut state);
    assert!(!state.has_due_image_copy_captures());
    let _ = state.take_needs_redraw();

    // Window A commits a fresh BLUE frame + frame callback on inactive workspace 1.
    let _cb_a1 = surf_a.frame(&app_qh, slot_a);
    surf_a.attach(Some(&buf_blue), 0, 0);
    surf_a.damage_buffer(0, 0, 100, 80);
    surf_a.commit();
    app.pump(&mut display, &mut state);
    assert!(
        !state.take_needs_redraw(),
        "committing on an inactive captured window must not force an unnecessary active-workspace scanout redraw"
    );
    assert!(
        state.has_due_image_copy_captures(),
        "committing on captured inactive window must wake due toplevel capture immediately"
    );
    assert!(state.has_visible_pending_frame_callbacks());

    state.process_wgpu_captures(&mut scene_host, &mut panel_host, None, false);
    state.send_visible_frame_callbacks();
    cap.pump(&mut display, &mut state);
    app.pump(&mut display, &mut state);
    assert!(cap.state.frames[f2_slot].ready);
    let p2 = read_shm_pixel(&mut cap_file, width, width / 2, height / 2);
    assert!(
        p2[0] > 200 && p2[1] < 40 && p2[2] < 40 && p2[3] == 255,
        "frame 2 must capture updated BLUE pixels from inactive-workspace window A; got BGRA={p2:?}"
    );
    assert_eq!(
        app.state.frame_done_counts[slot_a], 2,
        "captured inactive window must continue receiving active-rate frame callbacks"
    );
    assert_eq!(
        app.state.frame_done_counts[slot_b], 0,
        "uncaptured sibling on inactive workspace must remain throttled"
    );
    f2.destroy();
    cap.pump(&mut display, &mut state);

    // 4. Destroying the toplevel capture session immediately resumes 1 FPS throttling for window A.
    session.destroy();
    src_a.destroy();
    cap.pump(&mut display, &mut state);
    assert!(!state.is_window_actively_captured(win_a));

    let _cb_a2 = surf_a.frame(&app_qh, slot_a);
    surf_a.commit();
    app.pump(&mut display, &mut state);
    assert!(!state.has_visible_pending_frame_callbacks());
    assert!(state.has_inactive_pending_frame_callbacks());
    state.send_visible_frame_callbacks();
    app.pump(&mut display, &mut state);
    assert_eq!(
        app.state.frame_done_counts[slot_a], 2,
        "destroying toplevel capture session must immediately resume inactive-workspace throttling"
    );

    // Only the throttled inactive pass delivers callbacks to A and B now.
    state.send_inactive_frame_callbacks();
    app.pump(&mut display, &mut state);
    assert_eq!(app.state.frame_done_counts[slot_a], 3);
    assert_eq!(app.state.frame_done_counts[slot_b], 1);
}
