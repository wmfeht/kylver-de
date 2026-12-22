// SPDX-License-Identifier: MIT

//! Headless Wayland integration tests for WP-B7:
//! - Vulkan-driven `zwp_linux_dmabuf_v1` format & `SCANOUT` feedback advertisement
//! - `wl_buffer` stable `ClientBufferId` assignment & destruction eviction queue
//! - `wp_linux_drm_syncobj_manager_v1` graceful fallback, live protocol dispatch, and commit
//!   validation rules

mod common;
#[path = "syncobj_and_dmabuf/release.rs"]
mod release;

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{ErrorKind, Read, Write},
    os::fd::{AsFd, OwnedFd},
    os::unix::net::UnixStream,
    sync::Arc,
};

use kylver_compositor::{
    state::{ClientState, KylverState},
    syncobj::{
        ReleaseSyncOutcome, SyncTimelinePoint, SyncobjCommitError, SyncobjInitStatus,
        surface_sync_points, validate_syncobj_commit, vulkan_dmabuf_formats,
        vulkan_scanout_tranche_formats,
    },
};
use kylver_core::Size;
use kylver_gpu::{
    ClientBufferId, DRM_FORMAT_ABGR8888, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ARGB8888,
    DRM_FORMAT_ARGB2101010, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XBGR8888,
    DRM_FORMAT_XBGR2101010, DRM_FORMAT_XRGB8888, DRM_FORMAT_XRGB2101010, DrmFormatModifier,
    ScanoutFormatModifier,
};
use rustix::fs::MemfdFlags;
use smithay::{
    backend::{
        allocator::{Format, Fourcc, Modifier},
        drm::DrmDeviceFd,
    },
    reexports::wayland_server::Display,
    utils::DeviceFd,
    wayland::{
        compositor::{BufferAssignment, SurfaceAttributes, with_states},
        drm_syncobj::DrmSyncobjState,
    },
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    backend::WaylandError,
    delegate_dispatch, delegate_noop,
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::{
    wp::{
        linux_dmabuf::zv1::client::{
            zwp_linux_dmabuf_feedback_v1::{self, TrancheFlags},
            zwp_linux_dmabuf_v1,
        },
        linux_drm_syncobj::v1::client::{
            wp_linux_drm_syncobj_manager_v1, wp_linux_drm_syncobj_surface_v1,
            wp_linux_drm_syncobj_timeline_v1,
        },
    },
    xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
};

/// Single-threaded deterministic Wayland display + client harness (zero sleeps, zero host sockets).
struct InProcessServer {
    display: Display<KylverState>,
    state: KylverState,
    _tmp: Option<tempfile::TempDir>,
}

impl InProcessServer {
    fn new(track_renderer_buffers: bool) -> Self {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let (state, _tmp) = common::TestConfig::new()
            .with_renderer_buffers(track_renderer_buffers)
            .new_state(
                display.handle(),
                "kylver-wp-b7-test".to_owned(),
                Size::new(1280, 720),
            )
            .expect("init KylverState");
        Self {
            display,
            state,
            _tmp,
        }
    }

    fn connect_client(&mut self, bind_dmabuf_v4: bool) -> InProcessClient {
        let (server_sock, client_sock) = UnixStream::pair().expect("create UnixStream pair");
        client_sock
            .set_nonblocking(true)
            .expect("set client socket non-blocking");
        self.display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert Wayland client");

        let conn = Connection::from_socket(client_sock).expect("wrap client socket");
        let queue = conn.new_event_queue::<ClientData>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());

        let mut client = InProcessClient {
            conn,
            queue,
            data: ClientData {
                bind_dmabuf_v4,
                ..ClientData::default()
            },
        };
        self.roundtrip(&mut client)
            .expect("initial registry roundtrip");
        client
    }

    fn roundtrip(&mut self, client: &mut InProcessClient) -> Result<(), WaylandError> {
        let qh = client.queue.handle();
        let sync_id = client.data.next_sync_id;
        client.data.next_sync_id += 1;
        let _cb = client.conn.display().sync(&qh, sync_id);

        for _ in 0..256 {
            allow_would_block(client.conn.flush())?;

            self.display
                .dispatch_clients(&mut self.state)
                .expect("dispatch Wayland server clients");
            self.display
                .flush_clients()
                .expect("flush Wayland server clients");

            if let Some(guard) = client.conn.prepare_read() {
                allow_would_block(guard.read())?;
            }

            client
                .queue
                .dispatch_pending(&mut client.data)
                .expect("dispatch client event queue");

            if let Some(err) = client.conn.protocol_error() {
                return Err(WaylandError::Protocol(err));
            }
            if client.data.completed_syncs.contains(&sync_id) {
                return Ok(());
            }
        }

        panic!("in-process Wayland roundtrip did not complete within 256 iterations");
    }

    fn dispatch_server(&mut self) {
        self.display
            .dispatch_clients(&mut self.state)
            .expect("dispatch server clients");
        self.display.flush_clients().expect("flush server clients");
    }
}

struct InProcessClient {
    conn: Connection,
    queue: EventQueue<ClientData>,
    data: ClientData,
}

#[derive(Debug, Clone)]
struct ReceivedTranche {
    target_device: Option<u64>,
    flags: TrancheFlags,
    formats: Vec<(u32, u64)>,
}

impl Default for ReceivedTranche {
    fn default() -> Self {
        Self {
            target_device: None,
            flags: TrancheFlags::empty(),
            formats: Vec::new(),
        }
    }
}

#[derive(Default)]
struct ClientData {
    bind_dmabuf_v4: bool,
    next_sync_id: u32,
    completed_syncs: HashSet<u32>,
    globals: HashMap<String, u32>,
    dmabuf_global_names: Vec<u32>,
    dmabuf_global_announcements: usize,
    removed_globals: Vec<u32>,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    dmabuf: Option<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1>,
    syncobj_manager: Option<wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1>,
    last_configure_serial: Option<u32>,
    v3_modifiers: Vec<(u32, u64)>,
    feedback_main_device: Option<u64>,
    feedback_format_table: Vec<(u32, u64)>,
    feedback_pending_tranche: ReceivedTranche,
    feedback_tranches: Vec<ReceivedTranche>,
    feedback_done: bool,
}

// The Wayland trait fixes the callback signature for every interface. The test
// clients only need the event, its tag and the source (proxy and queue).
struct TestDispatch;

trait HandleEvent<I: Proxy, Data = ()>: Sized {
    fn handle(&mut self, event: I::Event, data: &Data, source: (&I, &QueueHandle<Self>));
}

impl<I: Proxy, Data, C> Dispatch<I, Data, C> for TestDispatch
where
    C: Dispatch<I, Data> + HandleEvent<I, Data>,
{
    fn event(
        client: &mut C,
        proxy: &I,
        event: I::Event,
        data: &Data,
        _: &Connection,
        qh: &QueueHandle<C>,
    ) {
        client.handle(event, data, (proxy, qh));
    }
}

delegate_dispatch!(ClientData: [wl_registry::WlRegistry: ()] => TestDispatch);
delegate_noop!(ClientData: ignore wl_compositor::WlCompositor);
delegate_noop!(ClientData: ignore wl_surface::WlSurface);
delegate_noop!(ClientData: ignore wl_shm::WlShm);
delegate_noop!(ClientData: ignore wl_shm_pool::WlShmPool);
delegate_noop!(ClientData: ignore wl_buffer::WlBuffer);
delegate_dispatch!(ClientData: [zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1: ()] => TestDispatch);
delegate_dispatch!(ClientData: [zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1: ()] => TestDispatch);
delegate_noop!(ClientData: ignore wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1);
delegate_noop!(ClientData: ignore wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1);
delegate_noop!(ClientData: ignore wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1);
delegate_dispatch!(ClientData: [xdg_wm_base::XdgWmBase: ()] => TestDispatch);
delegate_dispatch!(ClientData: [xdg_surface::XdgSurface: ()] => TestDispatch);
delegate_noop!(ClientData: ignore xdg_toplevel::XdgToplevel);

impl HandleEvent<wl_registry::WlRegistry> for ClientData {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        _: &(),
        (registry, qh): (&wl_registry::WlRegistry, &QueueHandle<Self>),
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                self.globals.insert(interface.clone(), version);
                match interface.as_str() {
                    "wl_compositor" => {
                        self.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                    }
                    "wl_shm" => {
                        self.shm = Some(registry.bind(name, version.min(1), qh, ()));
                    }
                    "xdg_wm_base" => {
                        self.wm_base = Some(registry.bind(name, version.min(5), qh, ()));
                    }
                    "zwp_linux_dmabuf_v1" => {
                        self.dmabuf_global_announcements += 1;
                        self.dmabuf_global_names.push(name);
                        let target_ver = if self.bind_dmabuf_v4 {
                            version.min(4)
                        } else {
                            version.min(3)
                        };
                        self.dmabuf = Some(registry.bind(name, target_ver, qh, ()));
                    }
                    "wp_linux_drm_syncobj_manager_v1" => {
                        self.syncobj_manager = Some(registry.bind(name, version.min(1), qh, ()));
                    }
                    _ => {}
                }
            }
            wl_registry::Event::GlobalRemove { name } => {
                self.removed_globals.push(name);
                self.dmabuf_global_names.retain(|&n| n != name);
            }
            _ => {}
        }
    }
}

delegate_dispatch!(ClientData: [wl_callback::WlCallback: u32] => TestDispatch);

impl HandleEvent<wl_callback::WlCallback, u32> for ClientData {
    fn handle(
        &mut self,
        event: wl_callback::Event,
        tag: &u32,
        _: (&wl_callback::WlCallback, &QueueHandle<Self>),
    ) {
        if let wl_callback::Event::Done { .. } = event {
            self.completed_syncs.insert(*tag);
        }
    }
}

impl HandleEvent<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1> for ClientData {
    fn handle(
        &mut self,
        event: zwp_linux_dmabuf_v1::Event,
        _: &(),
        _: (&zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1, &QueueHandle<Self>),
    ) {
        if let zwp_linux_dmabuf_v1::Event::Modifier {
            format,
            modifier_hi,
            modifier_lo,
        } = event
        {
            let modifier = (u64::from(modifier_hi) << 32) | u64::from(modifier_lo);
            self.v3_modifiers.push((format, modifier));
        }
    }
}

impl HandleEvent<zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1> for ClientData {
    fn handle(
        &mut self,
        event: zwp_linux_dmabuf_feedback_v1::Event,
        _: &(),
        _: (
            &zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1,
            &QueueHandle<Self>,
        ),
    ) {
        match event {
            zwp_linux_dmabuf_feedback_v1::Event::MainDevice { device } => {
                if let Ok(bytes) = <[u8; 8]>::try_from(device.as_slice()) {
                    self.feedback_main_device = Some(u64::from_ne_bytes(bytes));
                }
            }
            zwp_linux_dmabuf_feedback_v1::Event::FormatTable { fd, size } => {
                let mut file = File::from(fd);
                let mut buf = vec![0_u8; size as usize];
                file.read_exact(&mut buf)
                    .expect("read dmabuf feedback format table");
                self.feedback_format_table.clear();
                for entry in buf.as_chunks::<16>().0 {
                    let fourcc = u32::from_ne_bytes(
                        <[u8; 4]>::try_from(&entry[0..4]).expect("4-byte fourcc"),
                    );
                    let modifier = u64::from_ne_bytes(
                        <[u8; 8]>::try_from(&entry[8..16]).expect("8-byte modifier"),
                    );
                    self.feedback_format_table.push((fourcc, modifier));
                }
            }
            zwp_linux_dmabuf_feedback_v1::Event::TrancheTargetDevice { device } => {
                if let Ok(bytes) = <[u8; 8]>::try_from(device.as_slice()) {
                    self.feedback_pending_tranche.target_device = Some(u64::from_ne_bytes(bytes));
                }
            }
            zwp_linux_dmabuf_feedback_v1::Event::TrancheFlags {
                flags: WEnum::Value(parsed),
            } => {
                self.feedback_pending_tranche.flags = parsed;
            }
            zwp_linux_dmabuf_feedback_v1::Event::TrancheFormats { indices } => {
                for &chunk in indices.as_chunks::<2>().0 {
                    let idx = u16::from_ne_bytes(chunk) as usize;
                    if let Some(&pair) = self.feedback_format_table.get(idx) {
                        self.feedback_pending_tranche.formats.push(pair);
                    }
                }
            }
            zwp_linux_dmabuf_feedback_v1::Event::TrancheDone => {
                let finished = std::mem::take(&mut self.feedback_pending_tranche);
                self.feedback_tranches.push(finished);
            }
            zwp_linux_dmabuf_feedback_v1::Event::Done => {
                self.feedback_done = true;
            }
            _ => {}
        }
    }
}

impl HandleEvent<xdg_wm_base::XdgWmBase> for ClientData {
    fn handle(
        &mut self,
        event: xdg_wm_base::Event,
        _: &(),
        (wm, _): (&xdg_wm_base::XdgWmBase, &QueueHandle<Self>),
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl HandleEvent<xdg_surface::XdgSurface> for ClientData {
    fn handle(
        &mut self,
        event: xdg_surface::Event,
        _: &(),
        _: (&xdg_surface::XdgSurface, &QueueHandle<Self>),
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            self.last_configure_serial = Some(serial);
        }
    }
}

fn create_shm_buffer(
    client: &InProcessClient,
) -> (wl_shm_pool::WlShmPool, wl_buffer::WlBuffer, File) {
    let shm = client.data.shm.as_ref().expect("wl_shm bound");
    let qh = client.queue.handle();
    let fd =
        rustix::fs::memfd_create("kylver-wp-b7-shm", MemfdFlags::CLOEXEC).expect("create memfd");
    let mut file = File::from(fd);
    let stride = 4 * 4;
    file.write_all(&vec![0xFF_u8; (stride * 4) as usize])
        .expect("write shm buffer");
    let pool = shm.create_pool(file.as_fd(), stride * 4, &qh, ());
    let buffer = pool.create_buffer(0, 4, 4, stride, wl_shm::Format::Argb8888, &qh, ());
    (pool, buffer, file)
}

fn create_dummy_fd(name: &str) -> OwnedFd {
    rustix::fs::memfd_create(name, MemfdFlags::CLOEXEC).expect("create dummy memfd")
}

fn allow_would_block<T>(result: Result<T, WaylandError>) -> Result<(), WaylandError> {
    match result {
        Ok(_) => Ok(()),
        Err(WaylandError::Io(err)) if err.kind() == ErrorKind::WouldBlock => Ok(()),
        Err(err) => Err(err),
    }
}

fn sampleable(fourcc: u32, modifier: u64) -> DrmFormatModifier {
    DrmFormatModifier {
        fourcc,
        modifier,
        sampleable: true,
        renderable: true,
    }
}

fn sample_only(fourcc: u32, modifier: u64) -> DrmFormatModifier {
    DrmFormatModifier {
        renderable: false,
        ..sampleable(fourcc, modifier)
    }
}

#[test]
fn vulkan_dmabuf_formats_filters_sampleable_deduplicates_and_handles_all_supported_fourccs() {
    let tiled_mod = 0x0100_0000_0000_0001_u64;
    let modifiers = vec![
        sampleable(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
        // Duplicate entry must be deduplicated cleanly.
        sample_only(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
        // Non-sampleable render-only entry must be excluded.
        DrmFormatModifier {
            fourcc: DRM_FORMAT_ARGB8888,
            modifier: tiled_mod,
            sampleable: false,
            renderable: true,
        },
        // Unknown FourCC must be skipped without error.
        sampleable(0xDEAD_BEEF, DRM_FORMAT_MOD_LINEAR),
        sampleable(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
        sampleable(DRM_FORMAT_ABGR8888, tiled_mod),
        sampleable(DRM_FORMAT_XBGR8888, DRM_FORMAT_MOD_LINEAR),
        sample_only(DRM_FORMAT_ARGB2101010, DRM_FORMAT_MOD_LINEAR),
        sample_only(DRM_FORMAT_XRGB2101010, DRM_FORMAT_MOD_LINEAR),
        sampleable(DRM_FORMAT_ABGR2101010, tiled_mod),
        sample_only(DRM_FORMAT_XBGR2101010, DRM_FORMAT_MOD_INVALID),
    ];

    let formats = vulkan_dmabuf_formats(&modifiers);
    assert_eq!(
        formats,
        vec![
            Format {
                code: Fourcc::Argb8888,
                modifier: Modifier::Linear,
            },
            Format {
                code: Fourcc::Xrgb8888,
                modifier: Modifier::Linear,
            },
            Format {
                code: Fourcc::Abgr8888,
                modifier: Modifier::from(tiled_mod),
            },
            Format {
                code: Fourcc::Xbgr8888,
                modifier: Modifier::Linear,
            },
            Format {
                code: Fourcc::Argb2101010,
                modifier: Modifier::Linear,
            },
            Format {
                code: Fourcc::Xrgb2101010,
                modifier: Modifier::Linear,
            },
            Format {
                code: Fourcc::Abgr2101010,
                modifier: Modifier::from(tiled_mod),
            },
            Format {
                code: Fourcc::Xbgr2101010,
                modifier: Modifier::Invalid,
            },
        ]
    );

    assert_scanout_intersection(&formats, tiled_mod);
}

fn assert_scanout_intersection(formats: &[Format], tiled_mod: u64) {
    let scanout_candidates = [
        ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
        ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR), // duplicate
        ScanoutFormatModifier::new(DRM_FORMAT_ARGB8888, tiled_mod), // not sampleable in Vulkan
        ScanoutFormatModifier::new(0x0000_0000, DRM_FORMAT_MOD_LINEAR), // invalid fourcc
    ];
    let scanout_tranche = vulkan_scanout_tranche_formats(&scanout_candidates, formats);
    assert_eq!(
        scanout_tranche,
        vec![Format {
            code: Fourcc::Xrgb8888,
            modifier: Modifier::Linear,
        }]
    );
}

#[test]
fn init_dmabuf_from_vulkan_skips_when_empty_and_advertises_v3_and_v4_scanout_feedback() {
    // Empty Vulkan modifiers (e.g. llvmpipe) skip zwp_linux_dmabuf_v1 advertisement.
    {
        let mut server = InProcessServer::new(false);
        assert!(!server.state.init_dmabuf_from_vulkan(&[], None, None));
        let client = server.connect_client(true);
        assert!(
            !client.data.globals.contains_key("zwp_linux_dmabuf_v1"),
            "zwp_linux_dmabuf_v1 must not be advertised when Vulkan exposes zero sampleable formats"
        );
    }

    let tiled_mod = 0x0200_0000_0000_0007_u64;
    let vulkan_modifiers = vec![
        sampleable(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
        sampleable(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
        sampleable(DRM_FORMAT_ABGR8888, tiled_mod),
        // Render-only entry must never leak to clients.
        DrmFormatModifier {
            fourcc: DRM_FORMAT_XBGR8888,
            modifier: tiled_mod,
            sampleable: false,
            renderable: true,
        },
    ];

    assert_v3_modifiers(&vulkan_modifiers, tiled_mod);
    assert_v4_scanout_feedback(&vulkan_modifiers, tiled_mod);
}

fn assert_v3_modifiers(vulkan_modifiers: &[DrmFormatModifier], tiled_mod: u64) {
    let mut server = InProcessServer::new(false);
    assert!(
        server
            .state
            .init_dmabuf_from_vulkan(vulkan_modifiers, None, None)
    );
    let mut client = server.connect_client(false);
    server
        .roundtrip(&mut client)
        .expect("roundtrip for v3 modifier events");
    assert_eq!(client.data.globals.get("zwp_linux_dmabuf_v1"), Some(&3));
    let received: HashSet<(u32, u64)> = client.data.v3_modifiers.iter().copied().collect();
    let expected: HashSet<(u32, u64)> = [
        (DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
        (DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
        (DRM_FORMAT_ABGR8888, tiled_mod),
    ]
    .into_iter()
    .collect();
    assert_eq!(received, expected);
}

fn assert_v4_scanout_feedback(vulkan_modifiers: &[DrmFormatModifier], tiled_mod: u64) {
    // 3. With main_device_rdev + KMS scanout_formats: advertises v4 default feedback with a
    //    highest-priority SCANOUT tranche followed by the fallback Vulkan sampleable tranche.
    let main_rdev = 0x0000_E280_u64;
    let scanout_formats = vec![
        ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
        // Present on KMS but not sampleable by Vulkan -> filtered out of scanout tranche.
        ScanoutFormatModifier::new(DRM_FORMAT_XBGR8888, tiled_mod),
    ];

    let mut server = InProcessServer::new(false);
    assert!(server.state.init_dmabuf_from_vulkan(
        vulkan_modifiers,
        Some(&scanout_formats),
        Some(main_rdev),
    ));

    let mut client = server.connect_client(true);
    assert!(
        client
            .data
            .globals
            .get("zwp_linux_dmabuf_v1")
            .is_some_and(|&v| v >= 4),
        "expected zwp_linux_dmabuf_v1 >= v4 when default feedback is attached"
    );

    let dmabuf = client
        .data
        .dmabuf
        .as_ref()
        .expect("zwp_linux_dmabuf_v1 bound");
    let qh = client.queue.handle();
    let _feedback = dmabuf.get_default_feedback(&qh, ());
    server
        .roundtrip(&mut client)
        .expect("receive v4 default dmabuf feedback");

    assert!(client.data.feedback_done, "feedback must emit done event");
    assert_eq!(client.data.feedback_main_device, Some(main_rdev));
    assert_eq!(
        client.data.feedback_tranches.len(),
        2,
        "expected scanout preference tranche + main Vulkan sampleable tranche"
    );

    // Tranche 0: SCANOUT preference tranche.
    let scanout_tranche = &client.data.feedback_tranches[0];
    assert_eq!(scanout_tranche.target_device, Some(main_rdev));
    assert_eq!(scanout_tranche.flags, TrancheFlags::Scanout);
    assert_eq!(
        scanout_tranche.formats,
        vec![(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR)]
    );

    // Tranche 1: fallback default Vulkan sampleable tranche.
    let main_tranche = &client.data.feedback_tranches[1];
    assert_eq!(main_tranche.target_device, Some(main_rdev));
    assert_eq!(main_tranche.flags, TrancheFlags::empty());
    let main_set: HashSet<(u32, u64)> = main_tranche.formats.iter().copied().collect();
    let expected_main: HashSet<(u32, u64)> = [
        (DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
        (DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
        (DRM_FORMAT_ABGR8888, tiled_mod),
    ]
    .into_iter()
    .collect();
    assert_eq!(main_set, expected_main);
}

#[test]
fn wl_buffer_commit_assigns_monotonic_ids_and_destruction_populates_eviction_queue() {
    for track_renderer_buffers in [false, true] {
        let mut server = InProcessServer::new(track_renderer_buffers);
        let mut client = server.connect_client(false);

        let compositor = client
            .data
            .compositor
            .as_ref()
            .expect("wl_compositor bound");
        let qh = client.queue.handle();
        let surface_a = compositor.create_surface(&qh, ());
        let surface_b = compositor.create_surface(&qh, ());

        let (_pool_a, buf_a, _file_a) = create_shm_buffer(&client);
        let (_pool_b, buf_b, _file_b) = create_shm_buffer(&client);
        let (_pool_unused, buf_unused, _file_unused) = create_shm_buffer(&client);

        // Destroy a buffer that was never attached or rendered: must not panic or enqueue bogus IDs.
        buf_unused.destroy();
        server
            .roundtrip(&mut client)
            .expect("roundtrip after destroying uncommitted buffer");
        assert_eq!(server.state.tracked_client_buffer_count(), 0);
        assert!(server.state.take_evicted_client_buffers().is_empty());

        // Commit buf_a on surface_a.
        surface_a.attach(Some(&buf_a), 0, 0);
        surface_a.commit();
        server
            .roundtrip(&mut client)
            .expect("roundtrip after committing buf_a");
        assert_eq!(server.state.tracked_client_buffer_count(), 1);

        // Commit buf_b on surface_b -> allocates second strictly monotonic ClientBufferId.
        surface_b.attach(Some(&buf_b), 0, 0);
        surface_b.commit();
        server
            .roundtrip(&mut client)
            .expect("roundtrip after committing buf_b");
        assert_eq!(server.state.tracked_client_buffer_count(), 2);
        assert!(server.state.take_evicted_client_buffers().is_empty());

        // Destroy buf_a explicitly -> immediately enqueues its exact ClientBufferId.
        buf_a.destroy();
        server
            .roundtrip(&mut client)
            .expect("roundtrip after destroying buf_a");
        assert_eq!(server.state.tracked_client_buffer_count(), 1);
        let evicted_a = server.state.take_evicted_client_buffers();
        assert_eq!(evicted_a, vec![ClientBufferId(1)]);
        // Draining again returns empty.
        assert!(server.state.take_evicted_client_buffers().is_empty());

        // Drop the entire client connection while buf_b is still live -> server's destroyed hook
        // must still evict buf_b cleanly (no VRAM leak on client crash/disconnect).
        drop(client);
        server.dispatch_server();
        assert_eq!(server.state.tracked_client_buffer_count(), 0);
        let evicted_b = server.state.take_evicted_client_buffers();
        assert_eq!(evicted_b, vec![ClientBufferId(2)]);
        assert!(server.state.take_evicted_client_buffers().is_empty());
    }
}

#[test]
fn client_buffer_id_lookup_matches_evicted_id_on_committed_server_buffer() {
    let mut server = InProcessServer::new(false);
    let mut client = server.connect_client(false);

    let compositor = client
        .data
        .compositor
        .as_ref()
        .expect("wl_compositor bound");
    let wm_base = client.data.wm_base.as_ref().expect("xdg_wm_base bound");
    let qh = client.queue.handle();

    let surface = compositor.create_surface(&qh, ());
    let xdg_surf = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surf.get_toplevel(&qh, ());
    surface.commit();
    server
        .roundtrip(&mut client)
        .expect("initial xdg configure");

    let serial = client
        .data
        .last_configure_serial
        .expect("received xdg_surface configure serial");
    xdg_surf.ack_configure(serial);

    let (_pool, buf, _file) = create_shm_buffer(&client);
    surface.attach(Some(&buf), 0, 0);
    surface.commit();
    server.roundtrip(&mut client).expect("commit buffer");

    // Locate the real server-side WlSurface + committed WlBuffer and verify lookup_client_buffer_id
    // and client_buffer_id agree identically.
    let server_surface = server
        .state
        .windows
        .values()
        .next()
        .and_then(|w| w.wl_surface())
        .expect("managed window wl_surface");
    let server_buffer = with_states(&server_surface, |states| {
        let mut guard = states.cached_state.get::<SurfaceAttributes>();
        match guard.current().buffer.as_ref() {
            Some(BufferAssignment::NewBuffer(b)) => b.clone(),
            other => panic!("expected committed NewBuffer, got {other:?}"),
        }
    });

    let looked_up = server
        .state
        .lookup_client_buffer_id(&server_buffer)
        .expect("buffer ID must be assigned eagerly on commit");
    let fetched = server.state.client_buffer_id(&server_buffer);
    assert_eq!(looked_up, fetched);
    assert_eq!(looked_up, ClientBufferId(1));

    // Re-attaching and re-committing the SAME wl_buffer must keep the exact same ClientBufferId
    // (no duplicate IDs allocated).
    surface.attach(Some(&buf), 0, 0);
    surface.commit();
    server.roundtrip(&mut client).expect("recommit same buffer");
    assert_eq!(server.state.tracked_client_buffer_count(), 1);
    assert_eq!(
        server.state.lookup_client_buffer_id(&server_buffer),
        Some(looked_up)
    );

    // Verify implicit surface_sync_points on the real committed WlSurface.
    let sync_points = surface_sync_points(&server_surface);
    assert!(!sync_points.is_explicit());
    assert!(sync_points.is_empty());

    // Destroy the buffer and verify the exact looked-up ID is emitted once in the eviction queue.
    buf.destroy();
    server.roundtrip(&mut client).expect("destroy buffer");
    assert_eq!(server.state.take_evicted_client_buffers(), vec![looked_up]);
    assert!(server.state.take_evicted_client_buffers().is_empty());
    assert_eq!(server.state.lookup_client_buffer_id(&server_buffer), None);
}

#[test]
fn drm_syncobj_gracefully_skips_without_vulkan_explicit_sync_or_drm_node() {
    let mut server = InProcessServer::new(false);

    assert_syncobj_skipped(
        &mut server.state,
        None,
        false,
        SyncobjInitStatus::SkippedUnsupportedVulkan,
    );
    assert_syncobj_skipped(
        &mut server.state,
        None,
        true,
        SyncobjInitStatus::SkippedNoDrmNode,
    );
    // 3. Non-DRM file descriptor fails kernel syncobj_eventfd probe cleanly.
    let non_drm = DrmDeviceFd::new(DeviceFd::from(create_dummy_fd("kylver-not-drm")));
    assert_syncobj_skipped(
        &mut server.state,
        Some(non_drm),
        true,
        SyncobjInitStatus::SkippedUnsupportedKernelEventfd,
    );

    // Client must NOT see wp_linux_drm_syncobj_manager_v1 advertised.
    let client = server.connect_client(false);
    assert!(
        !client
            .data
            .globals
            .contains_key("wp_linux_drm_syncobj_manager_v1"),
        "wp_linux_drm_syncobj_manager_v1 must not be advertised when initialization was skipped"
    );
}

fn assert_syncobj_skipped(
    state: &mut KylverState,
    node: Option<DrmDeviceFd>,
    explicit_sync: bool,
    expected: SyncobjInitStatus,
) {
    assert_eq!(state.init_drm_syncobj(node, explicit_sync), expected);
    assert!(!state.has_drm_syncobj());
}

#[test]
fn drm_syncobj_protocol_enforces_surface_exists_and_invalid_timeline_errors() {
    let mut server = InProcessServer::new(false);

    // Install DrmSyncobjState directly with a dummy FD so we exercise live Smithay
    // wp_linux_drm_syncobj_manager_v1 dispatch in headless CI even when /dev/dri is absent.
    let dummy_drm_fd = DrmDeviceFd::new(DeviceFd::from(create_dummy_fd("kylver-syncobj-test")));
    server.state.drm_syncobj_state = Some(DrmSyncobjState::new::<KylverState>(
        &server.state.display_handle,
        dummy_drm_fd,
    ));
    assert!(server.state.has_drm_syncobj());

    // Calling init_drm_syncobj again reports AlreadyAdvertised without duplicating the global.
    assert_eq!(
        server.state.init_drm_syncobj(None, false),
        SyncobjInitStatus::AlreadyAdvertised
    );

    recreate_sync_surface(&mut server);
    reject_duplicate_sync_surface(&mut server);
    reject_invalid_timeline(&mut server);
}

fn recreate_sync_surface(server: &mut InProcessServer) {
    let mut client = server.connect_client(false);
    assert_eq!(
        client.data.globals.get("wp_linux_drm_syncobj_manager_v1"),
        Some(&1)
    );
    let mgr = client
        .data
        .syncobj_manager
        .clone()
        .expect("wp_linux_drm_syncobj_manager_v1 bound");
    let comp = client.data.compositor.clone().expect("wl_compositor bound");
    let qh = client.queue.handle();

    let surface = comp.create_surface(&qh, ());
    let sync_surface_1 = mgr.get_surface(&surface, &qh, ());
    server
        .roundtrip(&mut client)
        .expect("first get_surface succeeds");

    // Destroying the syncobj surface allows re-associating a new one on the same wl_surface.
    sync_surface_1.destroy();
    let sync_surface_2 = mgr.get_surface(&surface, &qh, ());
    server
        .roundtrip(&mut client)
        .expect("re-creating syncobj surface after destroy succeeds");
    sync_surface_2.destroy();
    surface.destroy();
    server.roundtrip(&mut client).expect("clean teardown");
}

fn reject_duplicate_sync_surface(server: &mut InProcessServer) {
    let mut client = server.connect_client(false);
    let mgr = client
        .data
        .syncobj_manager
        .as_ref()
        .expect("wp_linux_drm_syncobj_manager_v1 bound");
    let comp = client
        .data
        .compositor
        .as_ref()
        .expect("wl_compositor bound");
    let qh = client.queue.handle();

    let surface = comp.create_surface(&qh, ());
    let _first = mgr.get_surface(&surface, &qh, ());
    let _duplicate = mgr.get_surface(&surface, &qh, ());
    let err = server
        .roundtrip(&mut client)
        .expect_err("duplicate get_surface must trigger protocol error");
    match err {
        WaylandError::Protocol(proto) => {
            assert_eq!(proto.object_interface, "wp_linux_drm_syncobj_manager_v1");
            assert_eq!(
                proto.code,
                wp_linux_drm_syncobj_manager_v1::Error::SurfaceExists as u32
            );
        }
        other => panic!("expected Wayland protocol SurfaceExists error, got {other:?}"),
    }
}

fn reject_invalid_timeline(server: &mut InProcessServer) {
    let mut client = server.connect_client(false);
    let mgr = client
        .data
        .syncobj_manager
        .as_ref()
        .expect("wp_linux_drm_syncobj_manager_v1 bound");
    let qh = client.queue.handle();

    let bogus_fd = create_dummy_fd("kylver-invalid-timeline");
    let _timeline = mgr.import_timeline(bogus_fd.as_fd(), &qh, ());
    let err = server
        .roundtrip(&mut client)
        .expect_err("import_timeline on non-syncobj fd must trigger InvalidTimeline");
    match err {
        WaylandError::Protocol(proto) => {
            assert_eq!(proto.object_interface, "wp_linux_drm_syncobj_manager_v1");
            assert_eq!(
                proto.code,
                wp_linux_drm_syncobj_manager_v1::Error::InvalidTimeline as u32
            );
        }
        other => panic!("expected Wayland protocol InvalidTimeline error, got {other:?}"),
    }
}

#[test]
fn syncobj_commit_validation_and_implicit_surface_helpers_behave_cleanly() {
    // Full commit invariant matrix (NoBuffer, NoAcquirePoint, NoReleasePoint, ConflictingPoints,
    // UnsupportedBuffer, and valid commits).
    let acq = SyncTimelinePoint::from_wire(10, 0, 42);
    let rel_gt = SyncTimelinePoint::from_wire(10, 0, 43);
    let rel_eq = SyncTimelinePoint::from_wire(10, 0, 42);
    let rel_lt = SyncTimelinePoint::from_wire(10, 0, 41);
    let rel_other = SyncTimelinePoint::from_wire(11, 0, 1);

    assert_eq!(validate_syncobj_commit(false, false, None, None), Ok(()));
    assert_eq!(
        validate_syncobj_commit(false, true, Some(acq), Some(rel_gt)),
        Err(SyncobjCommitError::NoBuffer)
    );
    assert_missing_points(acq, rel_gt);
    for release in [rel_eq, rel_lt] {
        assert_eq!(
            validate_syncobj_commit(true, true, Some(acq), Some(release)),
            Err(SyncobjCommitError::ConflictingPoints)
        );
    }
    assert_eq!(
        validate_syncobj_commit(true, false, Some(acq), Some(rel_gt)),
        Err(SyncobjCommitError::UnsupportedBuffer)
    );
    assert_eq!(
        validate_syncobj_commit(true, true, Some(acq), Some(rel_gt)),
        Ok(())
    );
    assert_eq!(
        validate_syncobj_commit(true, true, Some(acq), Some(rel_other)),
        Ok(())
    );

    assert_implicit_sync_is_inert();
}

fn assert_missing_points(acq: SyncTimelinePoint, rel_gt: SyncTimelinePoint) {
    assert_eq!(
        validate_syncobj_commit(true, true, Some(acq), None),
        Err(SyncobjCommitError::NoReleasePoint)
    );
    assert_eq!(
        validate_syncobj_commit(true, true, None, Some(rel_gt)),
        Err(SyncobjCommitError::NoAcquirePoint)
    );
}

fn assert_implicit_sync_is_inert() {
    // Verify SurfaceSyncPoints default helper API behaves as implicit no-op cleanly.
    let empty = kylver_compositor::syncobj::SurfaceSyncPoints::default();
    assert!(!empty.is_explicit());
    assert!(empty.is_empty());
    assert_implicit_fence_operations(&empty);
}

fn assert_implicit_fence_operations(empty: &kylver_compositor::syncobj::SurfaceSyncPoints) {
    assert!(
        empty
            .export_acquire_sync_file()
            .expect("export on implicit")
            .is_none()
    );
    assert!(!empty.signal_release().expect("signal on implicit"));
    let outcome = empty
        .import_release_sync_file(create_dummy_fd("kylver-implicit-rel"))
        .expect("import release fd on implicit");
    assert!(matches!(outcome, ReleaseSyncOutcome::NoReleasePoint));
}

#[test]
fn init_dmabuf_from_vulkan_replaces_and_removes_global_without_duplicates() {
    let mut server = InProcessServer::new(false);

    let initial_mods = [sampleable(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR)];
    assert!(
        server
            .state
            .init_dmabuf_from_vulkan(&initial_mods, None, None)
    );
    assert!(server.state.has_dmabuf());

    let mut observer = server.connect_client(false);
    assert_eq!(observer.data.dmabuf_global_names.len(), 1);
    let first_global_name = observer.data.dmabuf_global_names[0];

    // Re-advertise with updated Vulkan formats (e.g. after GPU_LOST device recreation).
    let tiled_mod = 0x0300_0000_0000_0005_u64;
    let updated_mods = [
        sampleable(DRM_FORMAT_ABGR8888, tiled_mod),
        sampleable(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
    ];
    assert!(
        server
            .state
            .init_dmabuf_from_vulkan(&updated_mods, None, None)
    );
    assert!(server.state.has_dmabuf());

    // Existing client receives GlobalRemove for the old global and a fresh Global advertisement
    // for the replacement, leaving exactly 1 active global (wayland-server may reuse freed slot
    // numbers).
    server
        .roundtrip(&mut observer)
        .expect("observer receives replacement global events");
    // Flush observer's bind request for the replacement global before tearing it down below.
    server
        .roundtrip(&mut observer)
        .expect("observer completes bind on replacement global");
    assert!(observer.data.removed_globals.contains(&first_global_name));
    assert_eq!(observer.data.dmabuf_global_announcements, 2);
    assert_eq!(observer.data.dmabuf_global_names.len(), 1);
    let second_global_name = observer.data.dmabuf_global_names[0];

    // Fresh client sees at most 1 zwp_linux_dmabuf_v1 global carrying ONLY the updated formats.
    let mut fresh_client = server.connect_client(false);
    server
        .roundtrip(&mut fresh_client)
        .expect("fresh client receives updated v3 modifiers");
    assert_eq!(fresh_client.data.dmabuf_global_names.len(), 1);
    let received: HashSet<(u32, u64)> = fresh_client.data.v3_modifiers.iter().copied().collect();
    let expected: HashSet<(u32, u64)> = [
        (DRM_FORMAT_ABGR8888, tiled_mod),
        (DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
    ]
    .into_iter()
    .collect();
    assert_eq!(received, expected);

    // Fallback to empty formats (e.g. llvmpipe after GPU_LOST) destroys the existing global.
    assert!(!server.state.init_dmabuf_from_vulkan(&[], None, None));
    assert!(!server.state.has_dmabuf());

    server
        .roundtrip(&mut observer)
        .expect("observer receives removal on empty fallback");
    assert!(observer.data.removed_globals.contains(&second_global_name));
    assert!(observer.data.dmabuf_global_names.is_empty());

    let post_fallback_client = server.connect_client(true);
    assert!(post_fallback_client.data.dmabuf_global_names.is_empty());
    assert!(
        !post_fallback_client
            .data
            .globals
            .contains_key("zwp_linux_dmabuf_v1")
    );
}

#[test]
fn bufferless_commit_after_destroy_does_not_reinsert_dead_buffer() {
    let mut server = InProcessServer::new(false);
    let mut client = server.connect_client(false);

    let compositor = client.data.compositor.clone().expect("wl_compositor bound");
    let wm_base = client.data.wm_base.clone().expect("xdg_wm_base bound");
    let qh = client.queue.handle();

    let surface = compositor.create_surface(&qh, ());
    let xdg_surf = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surf.get_toplevel(&qh, ());
    surface.commit();
    server
        .roundtrip(&mut client)
        .expect("initial xdg configure");
    let serial = client
        .data
        .last_configure_serial
        .expect("xdg_surface configure serial");
    xdg_surf.ack_configure(serial);

    let (_pool, buf, _file) = create_shm_buffer(&client);
    surface.attach(Some(&buf), 0, 0);
    surface.commit();
    server.roundtrip(&mut client).expect("commit shm buffer");
    assert_eq!(server.state.tracked_client_buffer_count(), 1);

    // Grab the server-side WlBuffer handle before destroying it on the client.
    let server_surface = server
        .state
        .windows
        .values()
        .next()
        .and_then(|w| w.wl_surface())
        .expect("managed window wl_surface");
    let server_buffer = with_states(&server_surface, |states| {
        let mut guard = states.cached_state.get::<SurfaceAttributes>();
        match guard.current().buffer.as_ref() {
            Some(BufferAssignment::NewBuffer(b)) => b.clone(),
            other => panic!("expected committed NewBuffer, got {other:?}"),
        }
    });

    // Destroy the buffer -> evicted cleanly, 0 tracked live buffers.
    buf.destroy();
    server.roundtrip(&mut client).expect("destroy wl_buffer");
    assert_eq!(
        server.state.take_evicted_client_buffers(),
        vec![ClientBufferId(1)]
    );
    assert_eq!(server.state.tracked_client_buffer_count(), 0);

    // Perform a bufferless commit (damage + commit without attach) while track_renderer_buffers ==
    // false -> must NOT re-insert the dead buffer into buffer_ids.
    surface.damage_buffer(0, 0, 4, 4);
    surface.commit();
    server
        .roundtrip(&mut client)
        .expect("bufferless commit after buffer destroy");
    assert_eq!(server.state.tracked_client_buffer_count(), 0);
    assert!(server.state.take_evicted_client_buffers().is_empty());

    // Even direct client_buffer_id(&dead_buffer) calls must never insert a dead WlBuffer.
    let _ = server.state.client_buffer_id(&server_buffer);
    assert_eq!(server.state.tracked_client_buffer_count(), 0);
}

#[test]
fn pending_release_sync_gates_calloop_readiness_polls_drops_safely_and_drains_queue() {
    release::poll_signals_once();
    release::drop_signals_pending();
    release::dispatch_readable_fence();
    release::drain_queue();
}
