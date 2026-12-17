// SPDX-License-Identifier: MIT

use super::*;
use std::{
    io::{Read, Seek, SeekFrom},
    os::{fd::AsFd, unix::net::UnixStream},
    sync::Mutex,
};

use kylver_gpu::{CaptureDmabufFormat, DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR};
use kylver_protocol::ipc::OutputSummary;
use smithay::{
    backend::allocator::{Format, Fourcc, Modifier},
    reexports::wayland_server::Display,
};
use wayland_client::backend::{
    Backend, ObjectData, ObjectId as ClientObjectId,
    protocol::{Argument, Message},
};
use wayland_client::{
    Connection, Proxy,
    protocol::{
        wl_buffer as c_wl_buffer, wl_output as c_wl_output, wl_registry, wl_shm as c_wl_shm,
        wl_shm_pool as c_wl_shm_pool,
    },
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_v1,
};

use crate::state::ClientState;

#[derive(Default)]
struct FrameLog {
    shm_buffer: Option<(u32, u32, u32)>,
    dmabuf_events: Vec<(u32, u32, u32)>,
    buffer_done: bool,
    ready_ts: Option<(u32, u32, u32)>,
    failed: bool,
}

struct FrameObjData(Arc<Mutex<FrameLog>>);
impl ObjectData for FrameObjData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        msg: Message<ClientObjectId, std::os::fd::OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        let mut log = self.0.lock().expect("lock frame log");
        match msg.opcode {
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
            2 => {
                if let [Argument::Uint(hi), Argument::Uint(lo), Argument::Uint(nsec)] =
                    msg.args.as_slice()
                {
                    log.ready_ts = Some((*hi, *lo, *nsec));
                }
            }
            3 => log.failed = true,
            5 => {
                // linux_dmabuf(format, width, height)
                if let [Argument::Uint(fmt), Argument::Uint(w), Argument::Uint(h)] =
                    msg.args.as_slice()
                {
                    log.dmabuf_events.push((*fmt, *w, *h));
                }
            }
            6 => log.buffer_done = true,
            _ => {}
        }
        None
    }

    fn destroyed(&self, _: ClientObjectId) {}
}

#[derive(Default)]
struct ProbeClient {
    shm: Option<c_wl_shm::WlShm>,
    dmabuf: Option<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1>,
    outputs: Vec<(c_wl_output::WlOutput, Option<String>)>,
    sc_global: Option<(u32, u32)>,
}

delegate_probe!(ProbeClient: wl_registry::WlRegistry, () => registry);

impl ProbeClient {
    fn registry(&mut self, msg: RegistryEvent<'_, Self>) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = msg.event
        {
            match interface.as_str() {
                "wl_shm" => self.shm = Some(msg.proxy.bind(name, version.min(1), msg.queue, ())),
                "zwp_linux_dmabuf_v1" => {
                    self.dmabuf = Some(msg.proxy.bind(name, version.min(4), msg.queue, ()));
                }
                "wl_output" => {
                    let idx = self.outputs.len();
                    let out = msg.proxy.bind(name, version.min(4), msg.queue, idx);
                    self.outputs.push((out, None));
                }
                "zwlr_screencopy_manager_v1" => {
                    self.sc_global = Some((name, version.min(3)));
                }
                _ => {}
            }
        }
    }
}

wayland_client::delegate_noop!(ProbeClient: ignore c_wl_shm::WlShm);
wayland_client::delegate_noop!(ProbeClient: ignore c_wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(ProbeClient: ignore c_wl_buffer::WlBuffer);
wayland_client::delegate_noop!(ProbeClient: ignore zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1);
wayland_client::delegate_noop!(ProbeClient: ignore zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1);
delegate_probe!(ProbeClient: c_wl_output::WlOutput, usize => output_name);

impl ProbeClient {
    fn output_name(&mut self, msg: ProbeEvent<'_, Self, c_wl_output::WlOutput, usize>) {
        if let c_wl_output::Event::Name { name } = msg.event
            && let Some(slot) = self.outputs.get_mut(*msg.data)
        {
            slot.1 = Some(name);
        }
    }
}

fn setup() -> (Display<KylverState>, KylverState, OutputId) {
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-sc-wp05-5".to_owned(),
        CoreSize::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    state.headless_mode = true;
    // Enable zwp_linux_dmabuf_v1 with linear ARGB8888 so we can construct a real client
    // DMA-BUF wl_buffer to verify clean DMA-BUF rejection/routing in headless mode.
    state.init_dmabuf(
        [Format {
            code: Fourcc::Argb8888,
            modifier: Modifier::Linear,
        }],
        None,
    );

    let hdmi_id = state.add_output(OutputSummary {
        name: "HDMI-A-1".to_owned(),
        make: "Test".to_owned(),
        model: "Secondary".to_owned(),
        description: "Test Secondary".to_owned(),
        x: 1280,
        y: 0,
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        transform: 0,
        enabled: true,
        focused: false,
        active_workspace: 2,
        ..OutputSummary::default()
    });
    (display, state, hdmi_id)
}

#[test]
fn zwlr_screencopy_honors_wl_output_blocks_sandboxed_advertises_dmabuf_and_fulfills_shm() {
    let (mut display, mut state, hdmi_id) = setup();
    // 1. Insert normal client first so we have a real `creator_client_id` for the sandboxed
    //    security context client.
    let (srv_sock, cli_sock) = UnixStream::pair().expect("normal pair");
    let cli_handle = display
        .handle()
        .insert_client(srv_sock, Arc::new(ClientState::default()))
        .expect("insert normal client");

    // Sandboxed client MUST NOT see `zwlr_screencopy_manager_v1`.
    let (sb_srv, sb_cli) = UnixStream::pair().expect("sandbox pair");
    let _sb_handle = display
        .handle()
        .insert_client(
            sb_srv,
            Arc::new(ClientState::sandboxed(
                smithay::wayland::security_context::SecurityContext {
                    sandbox_engine: Some("flatpak".to_owned()),
                    app_id: Some("org.example.Sandboxed".to_owned()),
                    instance_id: None,
                    creator_client_id: cli_handle.id(),
                },
            )),
        )
        .expect("insert sandboxed client");
    let sb_conn = Connection::from_socket(sb_cli).expect("sb conn");

    let mut sandbox = TestClient::<ProbeClient>::new(sb_conn);
    sandbox.pump(&mut display, &mut state, 8);
    assert!(
        sandbox.data.sc_global.is_none(),
        "sandboxed client must not see zwlr_screencopy_manager_v1"
    );

    // 2. Normal client binds `zwlr_screencopy_manager_v1` v3 and both `wl_output`s.
    let conn = Connection::from_socket(cli_sock).expect("conn");

    let mut client = TestClient::<ProbeClient>::new(conn);
    client.pump(&mut display, &mut state, 8);
    let (sc_name, sc_ver) = client.data.sc_global.expect("screencopy global");
    assert_eq!(sc_ver, 3);
    let hdmi_out = client
        .data
        .outputs
        .iter()
        .find_map(|(o, name)| (name.as_deref() == Some("HDMI-A-1")).then(|| o.clone()))
        .expect("HDMI-A-1 wl_output bound");

    let manager = wire::Manager::bind(
        client.conn.backend(),
        &client.registry,
        (sc_name, sc_ver),
        hdmi_out.id(),
    );
    assert_full_output(&mut client, &mut display, &mut state, &manager);
    assert_shm_copy(&mut client, &mut display, &mut state, &manager);
    assert_invalid_region(&mut client, &mut display, &mut state, &manager);
    assert_dmabuf_rejected(&mut client, &mut display, &mut state, &manager);
    // 7. Disconnecting/removing HDMI-A-1 causes subsequent capture_output on stale wl_output
    //    to emit `failed()` immediately!
    assert!(state.remove_output(hdmi_id).is_some());

    let dead_log = Arc::new(Mutex::new(FrameLog::default()));
    let _dead_frame = manager.capture(
        None,
        FrameObjData(Arc::clone(&dead_log)),
        "capture_output on removed output",
    );
    client.pump(&mut display, &mut state, 8);
    assert!(
        dead_log.lock().expect("dead_log").failed,
        "capture_output on removed/inactive wl_output must emit failed() immediately"
    );
}

fn assert_full_output(
    client: &mut TestClient<ProbeClient>,
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    manager: &wire::Manager,
) {
    // 3. With empty `capture_dmabuf_formats()`, `capture_output(HDMI-A-1)` advertises
    //    HDMI-A-1's 1920x1080 dimensions (NOT primary 1280x720!) and zero linux_dmabuf events.
    let full_log = Arc::new(Mutex::new(FrameLog::default()));
    let _full_frame = manager.capture(
        None,
        FrameObjData(Arc::clone(&full_log)),
        "capture_output HDMI-A-1",
    );
    client.pump(display, state, 8);
    {
        let log = full_log.lock().expect("lock full_log");
        assert_eq!(log.shm_buffer, Some((1920, 1080, 1920 * 4)));
        assert!(log.dmabuf_events.is_empty());
        assert!(log.buffer_done);
        assert!(!log.failed);
    }
}

fn assert_shm_copy(
    client: &mut TestClient<ProbeClient>,
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    manager: &wire::Manager,
) {
    // 4. With GPU DMA-BUF capture formats populated, v3 advertises ARGB8888 + XRGB8888
    //    `linux_dmabuf` events before `buffer_done`, and `wl_shm` copy succeeds on HDMI-A-1!
    state.set_capture_dmabuf_formats(vec![
        CaptureDmabufFormat {
            fourcc: DRM_FORMAT_ARGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
        CaptureDmabufFormat {
            fourcc: DRM_FORMAT_XRGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
        CaptureDmabufFormat {
            fourcc: DRM_FORMAT_ABGR8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
    ]);

    // Valid on HDMI-A-1 (1920px wide), out of bounds on the 1280px primary.
    let reg_log = Arc::new(Mutex::new(FrameLog::default()));
    let reg_frame = manager.capture(
        Some([1400, 100, 64, 48]),
        FrameObjData(Arc::clone(&reg_log)),
        "capture_output_region HDMI-A-1",
    );
    client.pump(display, state, 8);
    {
        let log = reg_log.lock().expect("lock reg_log");
        assert_eq!(log.shm_buffer, Some((64, 48, 64 * 4)));
        assert_eq!(
            log.dmabuf_events,
            vec![(DRM_FORMAT_ARGB8888, 64, 48), (DRM_FORMAT_XRGB8888, 64, 48),]
        );
        assert!(log.buffer_done);
        assert!(!log.failed);
    }

    // Supply a wl_shm buffer and verify fulfillment delivers monotonic Ready + pixels.
    let qh = client.queue.handle();
    let shm = client.data.shm.as_ref().expect("wl_shm").clone();
    let buf_len = (64 * 48 * 4) as usize;
    let mut shm_file = tempfile::tempfile().expect("shm file");
    shm_file.write_all(&vec![0_u8; buf_len]).expect("zero shm");
    shm_file.flush().expect("flush shm");
    let pool = shm.create_pool(shm_file.as_fd(), buf_len as i32, &qh, ());
    let shm_buf = pool.create_buffer(0, 64, 48, 64 * 4, c_wl_shm::Format::Argb8888, &qh, ());

    manager.copy(reg_frame, shm_buf.id(), 0);
    client.pump(display, state, 8);
    state.process_headless_captures();

    client.pump(display, state, 8);
    {
        let log = reg_log.lock().expect("lock reg_log after copy");
        assert!(log.ready_ts.is_some(), "expected Ready event");
        assert!(!log.failed);
    }
    shm_file.seek(SeekFrom::Start(0)).expect("seek shm");
    let mut out_px = vec![0_u8; buf_len];
    shm_file.read_exact(&mut out_px).expect("read shm");
    assert_eq!(out_px[3], 255, "captured ARGB8888 pixel must be opaque");
}

fn assert_invalid_region(
    client: &mut TestClient<ProbeClient>,
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    manager: &wire::Manager,
) {
    // 5. Out-of-bounds region fails immediately.
    let oob_log = Arc::new(Mutex::new(FrameLog::default()));
    let _oob_frame = manager.capture(
        Some([1900, 0, 64, 48]),
        FrameObjData(Arc::clone(&oob_log)),
        "capture_output_region OOB",
    );
    client.pump(display, state, 8);
    assert!(
        oob_log.lock().expect("oob").failed,
        "out-of-bounds region must emit failed() immediately"
    );
}

fn assert_dmabuf_rejected(
    client: &mut TestClient<ProbeClient>,
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    manager: &wire::Manager,
) {
    // 6. Client submitting a DMA-BUF wl_buffer in headless mode (no GPU) cleanly receives
    //    `failed()` rather than panicking or misrouting into `wl_shm`.
    let dmabuf_log = Arc::new(Mutex::new(FrameLog::default()));
    let dmabuf_frame = manager.capture(
        Some([0, 0, 32, 24]),
        FrameObjData(Arc::clone(&dmabuf_log)),
        "capture_output_region for dmabuf rejection",
    );
    let qh = client.queue.handle();
    let dmabuf_mgr = client
        .data
        .dmabuf
        .as_ref()
        .expect("zwp_linux_dmabuf_v1")
        .clone();
    let params = dmabuf_mgr.create_params(&qh, ());
    let dummy_fd = tempfile::tempfile().expect("dummy dmabuf file");
    dummy_fd
        .set_len(32 * 4 * 24)
        .expect("size dummy dmabuf file");
    params.add(dummy_fd.as_fd(), 0, 0, 32 * 4, 0, 0);
    let dmabuf_wl_buf = params.create_immed(
        32,
        24,
        DRM_FORMAT_ARGB8888,
        zwp_linux_buffer_params_v1::Flags::empty(),
        &qh,
        (),
    );

    manager.copy(dmabuf_frame, dmabuf_wl_buf.id(), 0);
    client.pump(display, state, 8);
    state.process_headless_captures();

    client.pump(display, state, 8);
    assert!(
        dmabuf_log.lock().expect("dmabuf_log").failed,
        "DMA-BUF screencopy without GPU context must fail cleanly"
    );
}
