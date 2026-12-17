// SPDX-License-Identifier: MIT

//! Headless end-to-end Wayland integration tests for the unprivileged
//! `kylver_rune_surface_v1` `memfd` window bridge.

use std::{
    collections::HashSet,
    fs::File,
    io::Write,
    os::{fd::AsFd, unix::net::UnixStream},
    path::Path,
    thread,
    time::{Duration, Instant},
};

use kylver_compositor::{
    BackendKind, CompositorConfig, HeadlessHandle, HeadlessRuneSurfaceInfo,
    rune_surface::{
        MAX_RUNE_ATLAS_WIDTH, MAX_RUNE_RING_BYTE_SIZE, MAX_RUNE_RING_INSTANCES,
        MAX_RUNE_SURFACE_DIMENSION,
    },
    spawn_headless,
};
use kylver_core::{Size, WindowId};
use kylver_protocol::{
    ipc::{ControlRequest, ControlResponse, WindowSummary, send_request},
    shm_ring::{INSTANCE_BYTE_SIZE, RingLayout, ShmRingWriter},
    wayland::client::{
        kylver_rune_surface_manager_v1::{self, KylverRuneSurfaceManagerV1},
        kylver_rune_surface_v1::{self, KylverRuneSurfaceV1},
    },
};
use rustix::fs::MemfdFlags;
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::WaylandError,
    delegate_dispatch, delegate_noop,
    protocol::{wl_compositor, wl_registry, wl_surface},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

struct TestHarness {
    _tmp: TempDir,
    handle: HeadlessHandle,
}

impl TestHarness {
    fn start(size: Size) -> Self {
        let tmp = TempDir::new().expect("create temp dir for headless Wayland socket");
        let wayland_sock = tmp.path().join("kylver-rune-surface.sock");
        let control_sock = tmp.path().join("kylver-control.sock");
        let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let workflows_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
        let config = CompositorConfig {
            backend: BackendKind::Headless,
            socket_name: Some(wayland_sock.to_string_lossy().into_owned()),
            initial_size: size,
            layouts_dir: Some(layouts_dir),
            workflows_dir: Some(workflows_dir),
            control_socket: Some(control_sock),
            user_theme_path: Some(tmp.path().join("theme.toml")),
            shell_ownership: kylver_compositor::ShellOwnershipMode::Disabled,
            ..CompositorConfig::default()
        };
        let handle = spawn_headless(config).expect("spawn headless compositor");
        Self { _tmp: tmp, handle }
    }

    fn control_socket(&self) -> &Path {
        self.handle
            .control_socket_path()
            .expect("control socket bound")
    }

    fn window_list(&self) -> Vec<WindowSummary> {
        match send_request(self.control_socket(), &ControlRequest::WindowList)
            .expect("send WindowList IPC request")
        {
            ControlResponse::Ok {
                data: Some(val), ..
            } => serde_json::from_value(val).expect("deserialize Vec<WindowSummary>"),
            other => panic!("expected ControlResponse::Ok with window data, got {other:?}"),
        }
    }

    fn connect(&self) -> (Connection, EventQueue<RuneClient>, RuneClient) {
        let stream =
            UnixStream::connect(self.handle.socket_path()).expect("connect to headless socket");
        let conn = Connection::from_socket(stream).expect("create Wayland connection");
        let mut queue = conn.new_event_queue::<RuneClient>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = RuneClient::default();
        queue
            .roundtrip(&mut client)
            .expect("initial registry roundtrip");
        (conn, queue, client)
    }
}

#[derive(Default)]
struct RuneClient {
    globals: HashSet<String>,
    compositor: Option<wl_compositor::WlCompositor>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    rune_manager: Option<KylverRuneSurfaceManagerV1>,
    configure_sizes: Vec<(i32, i32)>,
    xdg_configure_count: usize,
    frame_dones: Vec<(u32, u32)>,
    gpu_resets: usize,
}

// All Rune proxies use unit data; only the registry needs the queue handle.
struct TestDispatch;

trait HandleEvent<I: Proxy>: Sized {
    fn handle(&mut self, proxy: &I, event: I::Event, qh: &QueueHandle<Self>);
}

impl<I: Proxy, C: Dispatch<I, ()> + HandleEvent<I>> Dispatch<I, (), C> for TestDispatch {
    fn event(
        client: &mut C,
        proxy: &I,
        event: I::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<C>,
    ) {
        client.handle(proxy, event, qh);
    }
}

delegate_dispatch!(RuneClient: [wl_registry::WlRegistry: ()] => TestDispatch);
delegate_noop!(RuneClient: ignore wl_compositor::WlCompositor);
delegate_noop!(RuneClient: ignore wl_surface::WlSurface);
delegate_dispatch!(RuneClient: [xdg_wm_base::XdgWmBase: ()] => TestDispatch);
delegate_dispatch!(RuneClient: [xdg_surface::XdgSurface: ()] => TestDispatch);
delegate_dispatch!(RuneClient: [xdg_toplevel::XdgToplevel: ()] => TestDispatch);
delegate_dispatch!(RuneClient: [KylverRuneSurfaceManagerV1: ()] => TestDispatch);
delegate_dispatch!(RuneClient: [KylverRuneSurfaceV1: ()] => TestDispatch);

impl HandleEvent<wl_registry::WlRegistry> for RuneClient {
    fn handle(
        &mut self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            self.globals.insert(interface.clone());
            match interface.as_str() {
                "wl_compositor" => {
                    self.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "xdg_wm_base" => {
                    self.wm_base = Some(registry.bind(name, version.min(5), qh, ()));
                }
                "kylver_rune_surface_manager_v1" => {
                    self.rune_manager = Some(registry.bind(name, 1, qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl HandleEvent<xdg_wm_base::XdgWmBase> for RuneClient {
    fn handle(
        &mut self,
        wm: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl HandleEvent<xdg_surface::XdgSurface> for RuneClient {
    fn handle(
        &mut self,
        xdg_surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            self.xdg_configure_count += 1;
            xdg_surface.ack_configure(serial);
        }
    }
}

impl HandleEvent<xdg_toplevel::XdgToplevel> for RuneClient {
    fn handle(
        &mut self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            self.configure_sizes.push((width, height));
        }
    }
}

impl HandleEvent<KylverRuneSurfaceManagerV1> for RuneClient {
    fn handle(
        &mut self,
        _: &KylverRuneSurfaceManagerV1,
        event: kylver_rune_surface_manager_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        if let kylver_rune_surface_manager_v1::Event::GpuReset = event {
            self.gpu_resets += 1;
        }
    }
}

impl HandleEvent<KylverRuneSurfaceV1> for RuneClient {
    fn handle(
        &mut self,
        _: &KylverRuneSurfaceV1,
        event: kylver_rune_surface_v1::Event,
        _: &QueueHandle<Self>,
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

fn wait_until<F>(timeout: Duration, mut pred: F) -> bool
where
    F: FnMut() -> bool,
{
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    pred()
}

fn non_zero_instances(count: usize) -> Vec<u8> {
    let mut bytes = vec![0_u8; count * INSTANCE_BYTE_SIZE];
    for i in 0..count {
        let base = i * INSTANCE_BYTE_SIZE;
        // Write a deterministic non-zero 128-byte payload per instance.
        bytes[base..base + 4].copy_from_slice(&((i as u32) + 1).to_le_bytes());
        bytes[base + 4..base + 8].copy_from_slice(&100.0_f32.to_le_bytes());
        bytes[base + 8..base + 12].copy_from_slice(&50.0_f32.to_le_bytes());
    }
    bytes
}

struct RuneWindow {
    rune_surface: KylverRuneSurfaceV1,
    toplevel: xdg_toplevel::XdgToplevel,
    xdg_surface: xdg_surface::XdgSurface,
    surface: wl_surface::WlSurface,
    rune_mgr: KylverRuneSurfaceManagerV1,
    _wm_base: xdg_wm_base::XdgWmBase,
    _compositor: wl_compositor::WlCompositor,
}

impl RuneWindow {
    fn new(
        client: &RuneClient,
        qh: &QueueHandle<RuneClient>,
        app_id: &str,
        title: Option<&str>,
    ) -> Self {
        let compositor = client.compositor.clone().expect("wl_compositor");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");
        let rune_mgr = client
            .rune_manager
            .clone()
            .expect("kylver_rune_surface_manager_v1");

        let surface = compositor.create_surface(qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, qh, ());
        let toplevel = xdg_surface.get_toplevel(qh, ());
        toplevel.set_app_id(app_id.to_owned());
        if let Some(title) = title {
            toplevel.set_title(title.to_owned());
        }
        let rune_surface = rune_mgr.attach_surface(&surface, qh, ());
        Self {
            rune_surface,
            toplevel,
            xdg_surface,
            surface,
            rune_mgr,
            _wm_base: wm_base,
            _compositor: compositor,
        }
    }

    fn destroy_toplevel(&self) {
        self.toplevel.destroy();
        self.xdg_surface.destroy();
        self.surface.destroy();
    }

    fn submit_settings_frame(&self, slot: u32, sequence: u32, size: (u32, u32)) {
        self.rune_surface
            .commit_frame(slot, sequence, 3, 0, 0, 128, 64, size.0, size.1, 12, 235, 0);
        // Commit wl_surface WITHOUT attaching a wl_buffer or calling set_window_geometry so we prove
        // KylverState::commit falls back to (logical_width, logical_height) from commit_frame.
        self.surface.commit();
    }
}

fn assert_logical_size(info: &HeadlessRuneSurfaceInfo, width: u32, height: u32) {
    assert_eq!(info.logical_width, width);
    assert_eq!(info.logical_height, height);
}

fn assert_unprivileged_globals(client: &RuneClient) {
    assert!(
        client.globals.contains("kylver_rune_surface_manager_v1"),
        "unprivileged client must see kylver_rune_surface_manager_v1"
    );
    assert!(
        client.rune_manager.is_some(),
        "unprivileged client must be able to bind kylver_rune_surface_manager_v1"
    );
    assert!(
        !client.globals.contains("kylver_shell_manager_v1"),
        "unprivileged client must NOT see privileged kylver_shell_manager_v1"
    );
}

fn assert_settings_window(harness: &TestHarness) -> WindowId {
    let windows = harness.window_list();
    assert_eq!(windows.len(), 1, "expected 1 managed window");
    let settings_win = &windows[0];
    assert_eq!(settings_win.app_id, "org.kylver.Settings");
    assert_eq!(settings_win.title, "Kylver Settings");
    assert!(
        settings_win.geometry[2] > 0 && settings_win.geometry[3] > 0,
        "managed window must have positive compositor geometry: {:?}",
        settings_win.geometry
    );

    let committed = harness
        .handle
        .window_committed_size(WindowId(settings_win.id))
        .expect("query committed size");
    assert_eq!(
        committed,
        Some(Size::new(960, 720)),
        "committed_size must match (960, 720) from commit_frame without a wl_buffer"
    );

    let rune_infos = harness.handle.rune_surfaces().expect("query rune surfaces");
    assert_eq!(rune_infos.len(), 1);
    assert!(rune_infos[0].has_ring);
    assert_logical_size(&rune_infos[0], 960, 720);
    assert_eq!(rune_infos[0].last_frame_seq, Some(1));
    WindowId(settings_win.id)
}

fn receive_resize(
    queue: &mut EventQueue<RuneClient>,
    client: &mut RuneClient,
    before_configures: usize,
) -> (i32, i32) {
    queue.roundtrip(client).expect("receive resize configure");
    assert!(
        client.configure_sizes.len() > before_configures,
        "opening a peer tiled window must send a resize xdg_toplevel.configure"
    );
    let (new_w, new_h) = *client
        .configure_sizes
        .last()
        .expect("latest configure size");
    assert!(
        new_w > 0 && new_h > 0,
        "configured resize dimensions must be positive: ({new_w}, {new_h})"
    );
    (new_w, new_h)
}

#[test]
fn unprivileged_rune_surface_maps_managed_window_delivers_frame_done_and_resizes() {
    let harness = TestHarness::start(Size::new(1440, 900));
    let (_conn, mut queue, mut client) = harness.connect();
    let qh = queue.handle();

    assert_unprivileged_globals(&client);
    let window = RuneWindow::new(&client, &qh, "org.kylver.Settings", Some("Kylver Settings"));
    // Initial commit triggers xdg_toplevel + xdg_surface configure.
    window.surface.commit();
    queue.roundtrip(&mut client).expect("initial configure");
    assert!(
        client.xdg_configure_count >= 1,
        "compositor must send initial xdg_surface.configure"
    );

    let layout = RingLayout::new(64, 128, 64).expect("valid ring layout");
    let writer = ShmRingWriter::create("settings-test-ring", layout).expect("create ring");
    window
        .rune_surface
        .attach_ring(writer.as_fd(), writer.byte_size_u32());

    let instances = non_zero_instances(3);
    let count = writer
        .write_slot_instances(0, &instances)
        .expect("write slot 0");
    assert_eq!(count, 3);
    window.submit_settings_frame(0, 1, (960, 720));
    queue.roundtrip(&mut client).expect("first frame roundtrip");

    // Verify compositor maps it as a regular managed window, records committed size, and
    //    delivers frame_done(0, 1).
    assert_eq!(
        client.frame_dones,
        vec![(0, 1)],
        "compositor must deliver frame_done(0, 1) after commit_frame"
    );

    let settings_id = assert_settings_window(&harness);
    // Open a second window on the same workspace to trigger a real xdg_toplevel resize
    //    configure on the settings window, then commit the resized frame.
    let before_configures = client.configure_sizes.len();
    let (_conn2, mut queue2, mut client2) = harness.connect();
    let qh2 = queue2.handle();
    let comp2 = client2.compositor.clone().expect("wl_compositor 2");
    let wm2 = client2.wm_base.clone().expect("xdg_wm_base 2");
    let surf2 = comp2.create_surface(&qh2, ());
    let xdg2 = wm2.get_xdg_surface(&surf2, &qh2, ());
    let top2 = xdg2.get_toplevel(&qh2, ());
    top2.set_app_id("org.kylver.Peer".to_owned());
    surf2.commit();
    queue2
        .roundtrip(&mut client2)
        .expect("peer window initial commit");

    let (new_w, new_h) = receive_resize(&mut queue, &mut client, before_configures);
    let new_w_u32 = u32::try_from(new_w).expect("positive width");
    let new_h_u32 = u32::try_from(new_h).expect("positive height");
    let count = writer
        .write_slot_instances(1, &instances)
        .expect("write slot 1");
    assert_eq!(count, 3);
    window.submit_settings_frame(1, 2, (new_w_u32, new_h_u32));
    queue
        .roundtrip(&mut client)
        .expect("resized frame roundtrip");

    assert_eq!(
        client.frame_dones,
        vec![(0, 1), (1, 2)],
        "resized frame must receive frame_done(1, 2)"
    );
    let resized_committed = harness
        .handle
        .window_committed_size(settings_id)
        .expect("query resized committed size");
    assert_eq!(
        resized_committed,
        Some(Size::new(new_w, new_h)),
        "committed_size must update after resize commit_frame"
    );
}

fn reject_missing_and_truncated_ring(
    harness: &TestHarness,
    rune_surface: &KylverRuneSurfaceV1,
    queue: &mut EventQueue<RuneClient>,
    client: &mut RuneClient,
) -> File {
    // 1. commit_frame before any ring is attached must be rejected cleanly.
    rune_surface.commit_frame(0, 10, 1, 0, 0, 64, 32, 960, 720, 0, 255, 0);
    queue
        .roundtrip(client)
        .expect("commit before ring roundtrip");
    assert!(
        client.frame_dones.is_empty(),
        "commit_frame before attach_ring must not be acknowledged"
    );

    // 2. Invalid/truncated memfd ring must be rejected cleanly without poisoning state.
    let bad_fd = rustix::fs::memfd_create("bad-ring", MemfdFlags::CLOEXEC).expect("create bad fd");
    let mut bad_file = File::from(bad_fd);
    bad_file
        .write_all(&[0xde, 0xad, 0xbe, 0xef, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
        .expect("write bad bytes");
    rune_surface.attach_ring(bad_file.as_fd(), 16);
    queue.roundtrip(client).expect("bad ring roundtrip");
    let infos = harness.handle.rune_surfaces().expect("query rune surfaces");
    assert_eq!(infos.len(), 1);
    assert!(
        !infos[0].has_ring,
        "invalid ring must not be accepted as attached"
    );
    bad_file
}

fn reject_invalid_frames(
    harness: &TestHarness,
    rune_surface: &KylverRuneSurfaceV1,
    queue: &mut EventQueue<RuneClient>,
    client: &mut RuneClient,
) {
    // 4. Send out-of-bounds commits (bad slot, excessive instance_count, inverted atlas range,
    //    zero logical dimensions, and oversized logical dimensions).
    rune_surface.commit_frame(99, 2, 1, 0, 0, 64, 32, 111, 111, 0, 255, 0);
    rune_surface.commit_frame(0, 3, 999, 0, 0, 64, 32, 222, 222, 0, 255, 0);
    rune_surface.commit_frame(0, 4, 1, 20, 10, 64, 32, 333, 333, 0, 255, 0);
    rune_surface.commit_frame(0, 11, 1, 0, 0, 64, 32, 0, 720, 0, 255, 0);
    rune_surface.commit_frame(0, 12, 1, 0, 0, 64, 32, 960, 0, 0, 255, 0);
    rune_surface.commit_frame(
        0,
        13,
        1,
        0,
        0,
        64,
        32,
        MAX_RUNE_SURFACE_DIMENSION + 1,
        720,
        0,
        255,
        0,
    );
    rune_surface.commit_frame(0, 14, 1, 0, 0, 64, 32, 960, 100_000, 0, 255, 0);
    queue
        .roundtrip(client)
        .expect("out-of-bounds commits roundtrip");

    // None of the invalid commits may emit frame_done or mutate state.
    assert_eq!(
        client.frame_dones,
        vec![(0, 1)],
        "out-of-bounds or invalid-dimension commits must not emit frame_done"
    );
    let infos = harness.handle.rune_surfaces().expect("query rune surfaces");
    assert_eq!(infos.len(), 1);
    assert_eq!(infos[0].last_frame_seq, Some(1));
    assert_logical_size(&infos[0], 960, 720);
}

fn attach_oversized_rings(
    rune_surface: &KylverRuneSurfaceV1,
    bad_file: &File,
) -> (ShmRingWriter, ShmRingWriter) {
    // 4b. Oversized attach_ring requests (exceeding byte-size cap, atlas cap, or instance cap)
    //     must be rejected without clobbering the previously attached valid ring.
    let huge_byte_size = u32::try_from(MAX_RUNE_RING_BYTE_SIZE + 4096).expect("fits u32");
    rune_surface.attach_ring(bad_file.as_fd(), huge_byte_size);

    let wide_atlas_layout =
        RingLayout::new(16, MAX_RUNE_ATLAS_WIDTH + 1, 32).expect("wide atlas layout");
    let wide_atlas_writer =
        ShmRingWriter::create("wide-atlas-ring", wide_atlas_layout).expect("create wide atlas");
    assert!(
        (wide_atlas_writer.byte_size_u32() as usize) <= MAX_RUNE_RING_BYTE_SIZE,
        "test layout should stay below byte-size cap to specifically exercise atlas cap"
    );
    rune_surface.attach_ring(wide_atlas_writer.as_fd(), wide_atlas_writer.byte_size_u32());

    let too_many_instances_layout =
        RingLayout::new(MAX_RUNE_RING_INSTANCES + 1, 64, 32).expect("excessive instances layout");
    let too_many_instances_writer =
        ShmRingWriter::create("too-many-instances-ring", too_many_instances_layout)
            .expect("create excessive instances ring");
    assert!(
        (too_many_instances_writer.byte_size_u32() as usize) <= MAX_RUNE_RING_BYTE_SIZE,
        "test layout should stay below byte-size cap to specifically exercise max_instances cap"
    );
    rune_surface.attach_ring(
        too_many_instances_writer.as_fd(),
        too_many_instances_writer.byte_size_u32(),
    );
    (wide_atlas_writer, too_many_instances_writer)
}

#[test]
fn rejects_invalid_ring_and_out_of_bounds_commit_without_poisoning_state() {
    let harness = TestHarness::start(Size::new(1280, 720));
    let (_conn, mut queue, mut client) = harness.connect();
    let qh = queue.handle();
    let window = RuneWindow::new(&client, &qh, "org.kylver.Settings", None);
    let rune_surface = &window.rune_surface;
    window.surface.commit();
    queue.roundtrip(&mut client).expect("initial roundtrip");
    let bad_file =
        reject_missing_and_truncated_ring(&harness, rune_surface, &mut queue, &mut client);
    // 3. Attach a valid ring and commit a valid frame.
    let layout = RingLayout::new(16, 64, 32).expect("valid ring layout");
    let writer = ShmRingWriter::create("valid-ring", layout).expect("create valid ring");
    rune_surface.attach_ring(writer.as_fd(), writer.byte_size_u32());

    let instances = non_zero_instances(2);
    let count = writer
        .write_slot_instances(0, &instances)
        .expect("write slot 0");
    assert_eq!(count, 2);
    rune_surface.commit_frame(0, 1, 2, 0, 0, 64, 32, 960, 720, 0, 255, 0);
    window.surface.commit();
    queue
        .roundtrip(&mut client)
        .expect("valid commit 1 roundtrip");
    assert_eq!(client.frame_dones, vec![(0, 1)]);

    reject_invalid_frames(&harness, rune_surface, &mut queue, &mut client);
    let (_wide, _excessive) = attach_oversized_rings(rune_surface, &bad_file);
    queue
        .roundtrip(&mut client)
        .expect("oversized rings roundtrip");

    // 5. Subsequent valid commit on the ORIGINAL valid ring still works seamlessly, and updates
    //    CoreState committed_size even WITHOUT a trailing wl_surface.commit().
    let win_id = WindowId(harness.window_list()[0].id);
    let count = writer
        .write_slot_instances(1, &instances[..INSTANCE_BYTE_SIZE])
        .expect("write slot 1");
    assert_eq!(count, 1);
    rune_surface.commit_frame(1, 5, 1, 0, 0, 64, 32, 800, 600, 8, 240, 1);
    queue
        .roundtrip(&mut client)
        .expect("valid commit 5 roundtrip without wl_surface.commit");

    assert_eq!(client.frame_dones, vec![(0, 1), (1, 5)]);
    let infos = harness.handle.rune_surfaces().expect("query rune surfaces");
    assert_eq!(infos.len(), 1);
    assert_eq!(infos[0].last_frame_seq, Some(5));
    assert_logical_size(&infos[0], 800, 600);
    assert!(infos[0].wants_next_frame);
    assert_eq!(
        harness
            .handle
            .window_committed_size(win_id)
            .expect("query committed size"),
        Some(Size::new(800, 600)),
        "commit_frame must synchronize CoreState committed_size even before wl_surface.commit"
    );
}

fn reject_duplicate_attachment(harness: &TestHarness) {
    let (_conn, mut queue, mut client) = harness.connect();
    let qh = queue.handle();
    let window = RuneWindow::new(&client, &qh, "org.kylver.DuplicateTest", None);
    window.surface.commit();
    queue.roundtrip(&mut client).expect("first attach ok");

    let _duplicate = window.rune_mgr.attach_surface(&window.surface, &qh, ());
    let err = queue
        .roundtrip(&mut client)
        .expect_err("duplicate attach_surface must trigger a protocol error");
    match err {
        wayland_client::DispatchError::Backend(WaylandError::Protocol(proto_err)) => {
            assert_eq!(
                proto_err.object_interface, "kylver_rune_surface_manager_v1",
                "protocol error must target kylver_rune_surface_manager_v1"
            );
            assert_eq!(
                proto_err.code,
                kylver_rune_surface_manager_v1::Error::AlreadyAttached as u32,
                "protocol error code must be AlreadyAttached (0)"
            );
        }
        other => panic!("expected Wayland protocol error AlreadyAttached, got {other:?}"),
    }
}

#[test]
fn duplicate_attach_surface_posts_protocol_error_and_reattach_after_destroy_succeeds() {
    let harness = TestHarness::start(Size::new(1280, 720));

    // Part A: A duplicate attachment disconnects the client.
    reject_duplicate_attachment(&harness);
    assert!(
        wait_until(Duration::from_secs(2), || {
            harness.window_list().is_empty()
                && harness
                    .handle
                    .rune_surfaces()
                    .expect("rune surfaces")
                    .is_empty()
        }),
        "disconnected errored client must be cleaned up cleanly"
    );

    // Part B: Destroying the original kylver_rune_surface_v1 lets a client cleanly re-attach
    //         a fresh kylver_rune_surface_v1 to the same wl_surface.
    {
        let (_conn, mut queue, mut client) = harness.connect();
        let qh = queue.handle();
        let window = RuneWindow::new(&client, &qh, "org.kylver.ReattachTest", None);
        window.surface.commit();
        queue.roundtrip(&mut client).expect("first attach ok");

        window.rune_surface.destroy();
        let second = window.rune_mgr.attach_surface(&window.surface, &qh, ());
        let layout = RingLayout::new(16, 64, 32).expect("valid layout");
        let writer = ShmRingWriter::create("reattach-ring", layout).expect("create ring");
        second.attach_ring(writer.as_fd(), writer.byte_size_u32());
        let instances = non_zero_instances(1);
        writer
            .write_slot_instances(0, &instances)
            .expect("write slot 0");
        second.commit_frame(0, 7, 1, 0, 0, 64, 32, 640, 480, 0, 255, 0);
        window.surface.commit();
        queue.roundtrip(&mut client).expect("reattach commit ok");

        assert_eq!(client.frame_dones, vec![(0, 7)]);
        let infos = harness.handle.rune_surfaces().expect("rune surfaces");
        assert_eq!(infos.len(), 1);
        assert_logical_size(&infos[0], 640, 480);
        assert_eq!(infos[0].last_frame_seq, Some(7));

        // Part C: Destroying wl_surface BEFORE kylver_rune_surface_v1 prunes the dead record
        //         and ignores subsequent commit_frame on the orphaned attachment.
        window.destroy_toplevel();
        queue
            .roundtrip(&mut client)
            .expect("destroy wl_surface first");

        assert!(
            wait_until(Duration::from_secs(2), || {
                harness
                    .handle
                    .rune_surfaces()
                    .expect("rune surfaces")
                    .is_empty()
            }),
            "destroying wl_surface before kylver_rune_surface_v1 must prune the dead record"
        );

        second.commit_frame(0, 8, 1, 0, 0, 64, 32, 640, 480, 0, 255, 1);
        queue
            .roundtrip(&mut client)
            .expect("orphaned commit_frame roundtrip");
        assert_eq!(
            client.frame_dones,
            vec![(0, 7)],
            "commit_frame on orphaned kylver_rune_surface_v1 must be ignored"
        );
        second.destroy();
        queue.roundtrip(&mut client).expect("cleanup orphan");
    }
}

fn map_settings_window(
    qh: &QueueHandle<RuneClient>,
    queue: &mut EventQueue<RuneClient>,
    client: &mut RuneClient,
    ring_name: &str,
) -> (RuneWindow, ShmRingWriter) {
    let window = RuneWindow::new(client, qh, "org.kylver.Settings", None);
    window.surface.commit();
    queue.roundtrip(client).expect("initial roundtrip");

    let layout = RingLayout::new(16, 64, 32).expect("valid layout");
    let writer = ShmRingWriter::create(ring_name, layout).expect("create ring");
    window
        .rune_surface
        .attach_ring(writer.as_fd(), writer.byte_size_u32());
    let instances = non_zero_instances(1);
    writer
        .write_slot_instances(0, &instances)
        .expect("write slot 0");
    window
        .rune_surface
        .commit_frame(0, 1, 1, 0, 0, 64, 32, 960, 720, 0, 255, 0);
    window.surface.commit();
    queue.roundtrip(client).expect("commit roundtrip");
    (window, writer)
}

fn assert_one_managed_surface(harness: &TestHarness) {
    assert_eq!(harness.window_list().len(), 1);
    assert_eq!(
        harness.handle.rune_surfaces().expect("rune surfaces").len(),
        1
    );
}

#[test]
fn explicit_destroy_and_client_disconnect_cleanly_remove_window_and_rune_surface() {
    let harness = TestHarness::start(Size::new(1280, 720));

    // Part A: Explicit protocol destroy sequence.
    {
        let (_conn, mut queue, mut client) = harness.connect();
        let qh = queue.handle();
        let (window, _writer) = map_settings_window(&qh, &mut queue, &mut client, "destroy-test");
        assert_one_managed_surface(&harness);
        // Destroying manager alone must NOT drop the live rune_surface attachment.
        window.rune_mgr.destroy();
        queue.roundtrip(&mut client).expect("manager destroy");
        assert_eq!(
            harness.handle.rune_surfaces().expect("rune surfaces").len(),
            1,
            "destroying manager must keep live kylver_rune_surface_v1 intact"
        );

        // Now explicitly destroy the rune_surface and toplevel window.
        window.rune_surface.destroy();
        window.destroy_toplevel();
        queue.roundtrip(&mut client).expect("explicit destroy");

        assert!(
            harness.window_list().is_empty(),
            "explicit destroy must remove managed window"
        );
        assert!(
            harness
                .handle
                .rune_surfaces()
                .expect("rune surfaces")
                .is_empty(),
            "explicit destroy must remove kylver_rune_surface_v1 record"
        );
    }

    // Part B: Abrupt client disconnect without calling destroy().
    {
        let (conn, mut queue, mut client) = harness.connect();
        let qh = queue.handle();
        let (window, _writer) =
            map_settings_window(&qh, &mut queue, &mut client, "disconnect-test");
        assert_one_managed_surface(&harness);
        drop(window);
        drop((queue, client, conn));
    }

    assert!(
        wait_until(Duration::from_secs(2), || {
            harness.window_list().is_empty()
                && harness
                    .handle
                    .rune_surfaces()
                    .expect("rune surfaces")
                    .is_empty()
        }),
        "abrupt client disconnect must remove both managed window and kylver_rune_surface_v1 record"
    );
}

#[test]
fn accepts_valid_v2_image_ring_above_64_mib_and_rejects_above_v2_cap() {
    let harness = TestHarness::start(Size::new(3840, 2160));
    let (_conn, mut queue, mut client) = harness.connect();
    let qh = queue.handle();

    let window = RuneWindow::new(&client, &qh, "org.kylver.LargeV2RingTest", None);
    let rune_surface = &window.rune_surface;
    window.surface.commit();
    queue.roundtrip(&mut client).expect("initial roundtrip");

    // Construct a valid 73 MiB double-buffered v2 ring (32 MiB per-slot image region — the exact
    // layout previously rejected by the stale 64 MiB MAX_RUNE_RING_BYTE_SIZE cap).
    let v2_layout = RingLayout::with_image_region(4096, 2048, 2048, 32 * 1024 * 1024)
        .expect("73 MiB v2 ring layout");
    assert!(v2_layout.total_byte_size() > 64 * 1024 * 1024);
    assert!(v2_layout.total_byte_size() <= MAX_RUNE_RING_BYTE_SIZE);

    let writer = ShmRingWriter::create("v2-73mib-ring", v2_layout).expect("create 73 MiB v2 ring");
    rune_surface.attach_ring(writer.as_fd(), writer.byte_size_u32());
    let instances = non_zero_instances(1);
    writer
        .write_slot_instances(0, &instances)
        .expect("write slot 0");
    rune_surface.commit_frame(0, 1, 1, 0, 0, 2048, 64, 3840, 2160, 0, 255, 0);
    window.surface.commit();
    queue
        .roundtrip(&mut client)
        .expect("73 MiB v2 ring attach + commit must succeed");

    assert_eq!(
        client.frame_dones,
        vec![(0, 1)],
        "valid 73 MiB v2 ring must be accepted and emit frame_done(0, 1)"
    );
    let infos = harness.handle.rune_surfaces().expect("query rune surfaces");
    assert_eq!(infos.len(), 1);
    assert!(infos[0].has_ring);
    assert_eq!(infos[0].last_frame_seq, Some(1));
    assert_logical_size(&infos[0], 3840, 2160);

    // Truly oversized rings above the v2 protocol maximum must still be rejected cleanly without
    // poisoning the existing attached ring.
    let bad_fd = rustix::fs::memfd_create("oversized-ring", MemfdFlags::CLOEXEC).expect("memfd");
    let huge_byte_size = u32::try_from(MAX_RUNE_RING_BYTE_SIZE + 4096).expect("fits u32");
    rune_surface.attach_ring(bad_fd.as_fd(), huge_byte_size);
    writer
        .write_slot_instances(1, &instances)
        .expect("write slot 1");
    rune_surface.commit_frame(1, 2, 1, 0, 0, 2048, 64, 3840, 2160, 0, 255, 0);
    queue
        .roundtrip(&mut client)
        .expect("subsequent commit after rejected oversized attach_ring");
    assert_eq!(client.frame_dones, vec![(0, 1), (1, 2)]);
}
