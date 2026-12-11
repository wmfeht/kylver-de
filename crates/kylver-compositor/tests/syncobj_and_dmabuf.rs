//! Headless Wayland integration tests for WP-B7:
//! - Vulkan-driven `zwp_linux_dmabuf_v1` format & `SCANOUT` feedback advertisement
//! - `wl_buffer` stable `ClientBufferId` assignment & destruction eviction queue
//! - `wp_linux_drm_syncobj_manager_v1` graceful fallback, live protocol dispatch, and commit
//!   validation rules

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{ErrorKind, Read, Write},
    os::fd::{AsFd, OwnedFd},
    os::unix::net::UnixStream,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use kylver_compositor::{
    state::{ClientState, KylverState},
    syncobj::{
        PendingReleaseSync, PendingReleaseSyncQueue, ReleaseSyncOutcome, SyncTimelinePoint,
        SyncobjCommitError, SyncobjInitStatus, surface_sync_points, validate_syncobj_commit,
        vulkan_dmabuf_formats, vulkan_scanout_tranche_formats,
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
    reexports::{
        calloop::{EventLoop, EventSource, Poll, PostAction, Readiness, Token, TokenFactory},
        rustix::{io::write as rustix_write, pipe::pipe as rustix_pipe},
        wayland_server::Display,
    },
    utils::DeviceFd,
    wayland::{
        compositor::{BufferAssignment, SurfaceAttributes, with_states},
        drm_syncobj::DrmSyncobjState,
    },
};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum,
    backend::WaylandError,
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
}

impl InProcessServer {
    fn new(track_renderer_buffers: bool) -> Self {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let state = KylverState::new(
            display.handle(),
            "kylver-wp-b7-test".to_owned(),
            Size::new(1280, 720),
            track_renderer_buffers,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        Self { display, state }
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
            match client.conn.flush() {
                Ok(()) => {}
                Err(WaylandError::Io(err)) if err.kind() == ErrorKind::WouldBlock => {}
                Err(err) => return Err(err),
            }

            self.display
                .dispatch_clients(&mut self.state)
                .expect("dispatch Wayland server clients");
            self.display
                .flush_clients()
                .expect("flush Wayland server clients");

            if let Some(guard) = client.conn.prepare_read() {
                match guard.read() {
                    Ok(_) => {}
                    Err(WaylandError::Io(err)) if err.kind() == ErrorKind::WouldBlock => {}
                    Err(err) => return Err(err),
                }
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

impl Dispatch<wl_registry::WlRegistry, ()> for ClientData {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                state.globals.insert(interface.clone(), version);
                match interface.as_str() {
                    "wl_compositor" => {
                        state.compositor =
                            Some(registry.bind::<wl_compositor::WlCompositor, _, _>(
                                name,
                                version.min(6),
                                qh,
                                (),
                            ));
                    }
                    "wl_shm" => {
                        state.shm = Some(registry.bind::<wl_shm::WlShm, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ));
                    }
                    "xdg_wm_base" => {
                        state.wm_base = Some(registry.bind::<xdg_wm_base::XdgWmBase, _, _>(
                            name,
                            version.min(5),
                            qh,
                            (),
                        ));
                    }
                    "zwp_linux_dmabuf_v1" => {
                        state.dmabuf_global_announcements += 1;
                        state.dmabuf_global_names.push(name);
                        let target_ver = if state.bind_dmabuf_v4 {
                            version.min(4)
                        } else {
                            version.min(3)
                        };
                        state.dmabuf = Some(
                            registry.bind::<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1, _, _>(
                                name,
                                target_ver,
                                qh,
                                (),
                            ),
                        );
                    }
                    "wp_linux_drm_syncobj_manager_v1" => {
                        state.syncobj_manager = Some(
                            registry.bind::<wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1, _, _>(
                                name,
                                version.min(1),
                                qh,
                                (),
                            ),
                        );
                    }
                    _ => {}
                }
            }
            wl_registry::Event::GlobalRemove { name } => {
                state.removed_globals.push(name);
                state.dmabuf_global_names.retain(|&n| n != name);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, u32> for ClientData {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        tag: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.completed_syncs.insert(*tag);
        }
    }
}

impl Dispatch<wl_compositor::WlCompositor, ()> for ClientData {
    fn event(
        _: &mut Self,
        _: &wl_compositor::WlCompositor,
        _: wl_compositor::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for ClientData {
    fn event(
        _: &mut Self,
        _: &wl_surface::WlSurface,
        _: wl_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_shm::WlShm, ()> for ClientData {
    fn event(
        _: &mut Self,
        _: &wl_shm::WlShm,
        _: wl_shm::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_shm_pool::WlShmPool, ()> for ClientData {
    fn event(
        _: &mut Self,
        _: &wl_shm_pool::WlShmPool,
        _: wl_shm_pool::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for ClientData {
    fn event(
        _: &mut Self,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
        event: zwp_linux_dmabuf_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_linux_dmabuf_v1::Event::Modifier {
            format,
            modifier_hi,
            modifier_lo,
        } = event
        {
            let modifier = (u64::from(modifier_hi) << 32) | u64::from(modifier_lo);
            state.v3_modifiers.push((format, modifier));
        }
    }
}

impl Dispatch<zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1,
        event: zwp_linux_dmabuf_feedback_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_linux_dmabuf_feedback_v1::Event::MainDevice { device } => {
                if let Ok(bytes) = <[u8; 8]>::try_from(device.as_slice()) {
                    state.feedback_main_device = Some(u64::from_ne_bytes(bytes));
                }
            }
            zwp_linux_dmabuf_feedback_v1::Event::FormatTable { fd, size } => {
                let mut file = File::from(fd);
                let mut buf = vec![0_u8; size as usize];
                file.read_exact(&mut buf)
                    .expect("read dmabuf feedback format table");
                state.feedback_format_table.clear();
                for entry in buf.as_chunks::<16>().0 {
                    let fourcc = u32::from_ne_bytes(
                        <[u8; 4]>::try_from(&entry[0..4]).expect("4-byte fourcc"),
                    );
                    let modifier = u64::from_ne_bytes(
                        <[u8; 8]>::try_from(&entry[8..16]).expect("8-byte modifier"),
                    );
                    state.feedback_format_table.push((fourcc, modifier));
                }
            }
            zwp_linux_dmabuf_feedback_v1::Event::TrancheTargetDevice { device } => {
                if let Ok(bytes) = <[u8; 8]>::try_from(device.as_slice()) {
                    state.feedback_pending_tranche.target_device = Some(u64::from_ne_bytes(bytes));
                }
            }
            zwp_linux_dmabuf_feedback_v1::Event::TrancheFlags {
                flags: WEnum::Value(parsed),
            } => {
                state.feedback_pending_tranche.flags = parsed;
            }
            zwp_linux_dmabuf_feedback_v1::Event::TrancheFormats { indices } => {
                for &chunk in indices.as_chunks::<2>().0 {
                    let idx = u16::from_ne_bytes(chunk) as usize;
                    if let Some(&pair) = state.feedback_format_table.get(idx) {
                        state.feedback_pending_tranche.formats.push(pair);
                    }
                }
            }
            zwp_linux_dmabuf_feedback_v1::Event::TrancheDone => {
                let finished = std::mem::take(&mut state.feedback_pending_tranche);
                state.feedback_tranches.push(finished);
            }
            zwp_linux_dmabuf_feedback_v1::Event::Done => {
                state.feedback_done = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1, ()> for ClientData {
    fn event(
        _: &mut Self,
        _: &wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1,
        _: wp_linux_drm_syncobj_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1, ()> for ClientData {
    fn event(
        _: &mut Self,
        _: &wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1,
        _: wp_linux_drm_syncobj_surface_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1, ()> for ClientData {
    fn event(
        _: &mut Self,
        _: &wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1,
        _: wp_linux_drm_syncobj_timeline_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for ClientData {
    fn event(
        _: &mut Self,
        wm_base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.last_configure_serial = Some(serial);
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for ClientData {
    fn event(
        _: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        _: xdg_toplevel::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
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

#[test]
fn vulkan_dmabuf_formats_filters_sampleable_deduplicates_and_handles_all_supported_fourccs() {
    let tiled_mod = 0x0100_0000_0000_0001_u64;
    let modifiers = vec![
        DrmFormatModifier {
            fourcc: DRM_FORMAT_ARGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
        },
        // Duplicate entry must be deduplicated cleanly.
        DrmFormatModifier {
            fourcc: DRM_FORMAT_ARGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: false,
        },
        // Non-sampleable render-only entry must be excluded.
        DrmFormatModifier {
            fourcc: DRM_FORMAT_ARGB8888,
            modifier: tiled_mod,
            sampleable: false,
            renderable: true,
        },
        // Unknown FourCC must be skipped without error.
        DrmFormatModifier {
            fourcc: 0xDEAD_BEEF,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
        },
        DrmFormatModifier {
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
        },
        DrmFormatModifier {
            fourcc: DRM_FORMAT_ABGR8888,
            modifier: tiled_mod,
            sampleable: true,
            renderable: true,
        },
        DrmFormatModifier {
            fourcc: DRM_FORMAT_XBGR8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
        },
        DrmFormatModifier {
            fourcc: DRM_FORMAT_ARGB2101010,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: false,
        },
        DrmFormatModifier {
            fourcc: DRM_FORMAT_XRGB2101010,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: false,
        },
        DrmFormatModifier {
            fourcc: DRM_FORMAT_ABGR2101010,
            modifier: tiled_mod,
            sampleable: true,
            renderable: true,
        },
        DrmFormatModifier {
            fourcc: DRM_FORMAT_XBGR2101010,
            modifier: DRM_FORMAT_MOD_INVALID,
            sampleable: true,
            renderable: false,
        },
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

    // Scanout tranche intersects KMS formats against Vulkan sampleable formats.
    let scanout_candidates = [
        ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
        ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR), // duplicate
        ScanoutFormatModifier::new(DRM_FORMAT_ARGB8888, tiled_mod), // not sampleable in Vulkan
        ScanoutFormatModifier::new(0x0000_0000, DRM_FORMAT_MOD_LINEAR), // invalid fourcc
    ];
    let scanout_tranche = vulkan_scanout_tranche_formats(&scanout_candidates, &formats);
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
    // 1. Empty Vulkan modifiers (e.g. llvmpipe) skips zwp_linux_dmabuf_v1 advertisement cleanly.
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
        DrmFormatModifier {
            fourcc: DRM_FORMAT_ARGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
        },
        DrmFormatModifier {
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
        },
        DrmFormatModifier {
            fourcc: DRM_FORMAT_ABGR8888,
            modifier: tiled_mod,
            sampleable: true,
            renderable: true,
        },
        // Render-only entry must never leak to clients.
        DrmFormatModifier {
            fourcc: DRM_FORMAT_XBGR8888,
            modifier: tiled_mod,
            sampleable: false,
            renderable: true,
        },
    ];

    // 2. Without main_device_rdev: advertises zwp_linux_dmabuf_v1 v3 with exact Vulkan formats.
    {
        let mut server = InProcessServer::new(false);
        assert!(
            server
                .state
                .init_dmabuf_from_vulkan(&vulkan_modifiers, None, None)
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

    // 3. With main_device_rdev + KMS scanout_formats: advertises v4 default feedback with a
    //    highest-priority SCANOUT tranche followed by the fallback Vulkan sampleable tranche.
    {
        let main_rdev = 0x0000_E280_u64;
        let scanout_formats = vec![
            ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
            // Present on KMS but not sampleable by Vulkan -> filtered out of scanout tranche.
            ScanoutFormatModifier::new(DRM_FORMAT_XBGR8888, tiled_mod),
        ];

        let mut server = InProcessServer::new(false);
        assert!(server.state.init_dmabuf_from_vulkan(
            &vulkan_modifiers,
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

    // 1. Vulkan explicit sync unsupported (e.g. llvmpipe).
    assert_eq!(
        server.state.init_drm_syncobj(None, false),
        SyncobjInitStatus::SkippedUnsupportedVulkan
    );
    assert!(!server.state.has_drm_syncobj());

    // 2. Vulkan explicit sync supported, but no DRM node FD (headless).
    assert_eq!(
        server.state.init_drm_syncobj(None, true),
        SyncobjInitStatus::SkippedNoDrmNode
    );
    assert!(!server.state.has_drm_syncobj());

    // 3. Non-DRM file descriptor fails kernel syncobj_eventfd probe cleanly.
    let non_drm = DrmDeviceFd::new(DeviceFd::from(create_dummy_fd("kylver-not-drm")));
    assert_eq!(
        server.state.init_drm_syncobj(Some(non_drm), true),
        SyncobjInitStatus::SkippedUnsupportedKernelEventfd
    );
    assert!(!server.state.has_drm_syncobj());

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

    // 1. Happy path: bind manager, create syncobj surface, destroy it, and recreate on the same
    //    wl_surface cleanly.
    {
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

    // 2. Protocol error: duplicate get_surface on the same wl_surface -> SurfaceExists (code 0).
    {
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

    // 3. Protocol error: import_timeline with non-syncobj FD -> InvalidTimeline (code 1).
    {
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
    assert_eq!(
        validate_syncobj_commit(true, true, Some(acq), None),
        Err(SyncobjCommitError::NoReleasePoint)
    );
    assert_eq!(
        validate_syncobj_commit(true, true, None, Some(rel_gt)),
        Err(SyncobjCommitError::NoAcquirePoint)
    );
    assert_eq!(
        validate_syncobj_commit(true, true, Some(acq), Some(rel_eq)),
        Err(SyncobjCommitError::ConflictingPoints)
    );
    assert_eq!(
        validate_syncobj_commit(true, true, Some(acq), Some(rel_lt)),
        Err(SyncobjCommitError::ConflictingPoints)
    );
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

    // Verify SurfaceSyncPoints default helper API behaves as implicit no-op cleanly.
    let empty = kylver_compositor::syncobj::SurfaceSyncPoints::default();
    assert!(!empty.is_explicit());
    assert!(empty.is_empty());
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

    let initial_mods = [DrmFormatModifier {
        fourcc: DRM_FORMAT_ARGB8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        sampleable: true,
        renderable: true,
    }];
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
        DrmFormatModifier {
            fourcc: DRM_FORMAT_ABGR8888,
            modifier: tiled_mod,
            sampleable: true,
            renderable: true,
        },
        DrmFormatModifier {
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
        },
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
    // 1. poll_and_signal only signals once the FD becomes readable.
    {
        let (read_fd, write_fd) = rustix_pipe().expect("create pipe");
        let signals = Arc::new(AtomicUsize::new(0));
        let signals_cb = Arc::clone(&signals);
        let mut pending = PendingReleaseSync::with_callback(read_fd, move || {
            signals_cb.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });

        assert!(!pending.is_signaled());
        assert!(!pending.poll_and_signal().expect("poll empty pipe"));
        assert_eq!(signals.load(Ordering::SeqCst), 0);

        let written = rustix_write(&write_fd, &[1_u8]).expect("signal pipe");
        assert_eq!(written, 1);
        assert!(pending.poll_and_signal().expect("poll signaled pipe"));
        assert!(pending.is_signaled());
        assert_eq!(signals.load(Ordering::SeqCst), 1);

        // Subsequent polls and drop are idempotent (never double-signal).
        assert!(pending.poll_and_signal().expect("re-poll already signaled"));
        drop(pending);
        assert_eq!(signals.load(Ordering::SeqCst), 1);
    }

    // 2. Drop fail-safe signals an un-signaled PendingReleaseSync so clients never deadlock.
    {
        let (read_fd, _write_fd) = rustix_pipe().expect("create pipe");
        let signals = Arc::new(AtomicUsize::new(0));
        let signals_cb = Arc::clone(&signals);
        let pending = PendingReleaseSync::with_callback(read_fd, move || {
            signals_cb.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        assert_eq!(signals.load(Ordering::SeqCst), 0);
        drop(pending);
        assert_eq!(
            signals.load(Ordering::SeqCst),
            1,
            "dropping an unsignaled PendingReleaseSync must fail-safe signal once"
        );
    }

    // 3. calloop EventSource readiness gating: non-readable/non-error readiness does NOT signal
    //    even with a matching token, while real EventLoop dispatch fires exactly once when the FD
    //    becomes readable.
    {
        struct ProbeWrapper {
            inner: PendingReleaseSync,
            non_readable_checked: Arc<AtomicUsize>,
        }

        impl EventSource for ProbeWrapper {
            type Event = ();
            type Metadata = ();
            type Ret = std::io::Result<()>;
            type Error = std::io::Error;

            fn process_events<C>(
                &mut self,
                readiness: Readiness,
                token: Token,
                callback: C,
            ) -> Result<PostAction, Self::Error>
            where
                C: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
            {
                if self.non_readable_checked.fetch_add(1, Ordering::SeqCst) == 0 {
                    let mut hits = 0_usize;
                    let action = self.inner.process_events(
                        Readiness {
                            readable: false,
                            writable: true,
                            error: false,
                        },
                        token,
                        |(), &mut ()| {
                            hits += 1;
                            Ok(())
                        },
                    )?;
                    assert_eq!(action, PostAction::Continue);
                    assert_eq!(hits, 0);
                    assert!(!self.inner.is_signaled());
                }
                self.inner.process_events(readiness, token, callback)
            }

            fn register(
                &mut self,
                poll: &mut Poll,
                token_factory: &mut TokenFactory,
            ) -> smithay::reexports::calloop::Result<()> {
                self.inner.register(poll, token_factory)
            }

            fn reregister(
                &mut self,
                poll: &mut Poll,
                token_factory: &mut TokenFactory,
            ) -> smithay::reexports::calloop::Result<()> {
                self.inner.reregister(poll, token_factory)
            }

            fn unregister(&mut self, poll: &mut Poll) -> smithay::reexports::calloop::Result<()> {
                self.inner.unregister(poll)
            }
        }

        let (read_fd, write_fd) = rustix_pipe().expect("create pipe");
        let signals = Arc::new(AtomicUsize::new(0));
        let signals_cb = Arc::clone(&signals);
        let non_readable_checked = Arc::new(AtomicUsize::new(0));
        let pending = PendingReleaseSync::with_callback(read_fd, move || {
            signals_cb.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });

        let mut event_loop: EventLoop<'static, usize> =
            EventLoop::try_new().expect("create calloop EventLoop");
        let token = event_loop
            .handle()
            .insert_source(
                ProbeWrapper {
                    inner: pending,
                    non_readable_checked: Arc::clone(&non_readable_checked),
                },
                |(), &mut (), fired: &mut usize| {
                    *fired += 1;
                    Ok(())
                },
            )
            .expect("insert ProbeWrapper into calloop");

        let mut fired_count = 0_usize;
        event_loop
            .dispatch(Some(Duration::ZERO), &mut fired_count)
            .expect("dispatch with empty pipe");
        assert_eq!(fired_count, 0);
        assert_eq!(signals.load(Ordering::SeqCst), 0);

        // Write 1 byte: ProbeWrapper first feeds a matching-token non-readable/non-error Readiness
        // (must return Continue with 0 signals), then forwards the real readable Readiness (must
        // signal once and remove itself).
        let written = rustix_write(&write_fd, &[1_u8]).expect("write readiness byte");
        assert_eq!(written, 1);
        event_loop
            .dispatch(Some(Duration::from_millis(50)), &mut fired_count)
            .expect("dispatch with readable pipe");
        assert_eq!(non_readable_checked.load(Ordering::SeqCst), 1);
        assert_eq!(fired_count, 1);
        assert_eq!(signals.load(Ordering::SeqCst), 1);

        // Confirm the source was removed (removing an already-removed token is a clean no-op) and a
        // subsequent dispatch does not re-fire.
        event_loop.handle().remove(token);
        event_loop
            .dispatch(Some(Duration::ZERO), &mut fired_count)
            .expect("second dispatch after removal");
        assert_eq!(fired_count, 1);
        assert_eq!(signals.load(Ordering::SeqCst), 1);
    }

    // 4. PendingReleaseSyncQueue retires ready fences and force-signals remaining on clear.
    {
        let (read_a, write_a) = rustix_pipe().expect("pipe A");
        let (read_b, _write_b) = rustix_pipe().expect("pipe B");
        let sig_a = Arc::new(AtomicUsize::new(0));
        let sig_b = Arc::new(AtomicUsize::new(0));
        let sig_a_cb = Arc::clone(&sig_a);
        let sig_b_cb = Arc::clone(&sig_b);

        let mut queue = PendingReleaseSyncQueue::new();
        assert!(queue.is_empty());
        queue.push(PendingReleaseSync::with_callback(read_a, move || {
            sig_a_cb.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }));
        queue.push(PendingReleaseSync::with_callback(read_b, move || {
            sig_b_cb.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }));
        assert_eq!(queue.len(), 2);
        assert_eq!(queue.poll_completed(), 0);
        assert_eq!(sig_a.load(Ordering::SeqCst), 0);
        assert_eq!(sig_b.load(Ordering::SeqCst), 0);

        let _ = rustix_write(&write_a, &[1_u8]).expect("signal pipe A");
        assert_eq!(queue.poll_completed(), 1);
        assert_eq!(queue.len(), 1);
        assert_eq!(sig_a.load(Ordering::SeqCst), 1);
        assert_eq!(sig_b.load(Ordering::SeqCst), 0);

        queue.signal_all_and_clear();
        assert!(queue.is_empty());
        assert_eq!(sig_a.load(Ordering::SeqCst), 1);
        assert_eq!(sig_b.load(Ordering::SeqCst), 1);
    }
}
