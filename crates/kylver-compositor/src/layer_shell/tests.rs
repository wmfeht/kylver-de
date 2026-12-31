// SPDX-License-Identifier: MIT

use std::{
    ffi::CString,
    fs::File,
    os::{
        fd::AsFd,
        unix::{
            io::{OwnedFd, RawFd},
            net::UnixStream,
        },
    },
    sync::{Arc, Mutex},
};

use kylver_core::{OutputInsets, Size};
use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
use smithay::{
    input::pointer::CursorImageStatus,
    reexports::{
        wayland_protocols_wlr::layer_shell::v1::server::{
            zwlr_layer_shell_v1::ZwlrLayerShellV1, zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        },
        wayland_server::{Display, Resource},
    },
    wayland::security_context::SecurityContext,
};
use wayland_client::{
    Connection, EventQueue, Proxy, QueueHandle,
    backend::{
        Backend, ObjectData, ObjectId as ClientObjectId,
        protocol::{Argument, Message},
    },
    delegate_noop,
    protocol::{wl_buffer, wl_compositor, wl_output, wl_registry, wl_shm, wl_shm_pool, wl_surface},
};

use crate::{
    focus::FocusTarget,
    stash::OverviewConfig,
    state::{ClientState, KylverState},
};

use super::{anchor_from_bits, validate_exclusive_edge};

#[derive(Default)]
struct LayerEventLog {
    configures: Vec<(u32, u32, u32)>,
    closed: bool,
}

struct NoopData;

impl ObjectData for NoopData {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        _: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        None
    }

    fn destroyed(&self, _: ClientObjectId) {}
}

struct LayerSurfaceData(Arc<Mutex<LayerEventLog>>);

impl ObjectData for LayerSurfaceData {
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
            0 => {
                if let [Argument::Uint(serial), Argument::Uint(w), Argument::Uint(h)] =
                    msg.args.as_slice()
                {
                    log.configures.push((*serial, *w, *h));
                }
            }
            1 => {
                log.closed = true;
            }
            _ => {}
        }
        None
    }

    fn destroyed(&self, _: ClientObjectId) {}
}

#[derive(Default)]
struct ClientGlobals {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    outputs: Vec<wl_output::WlOutput>,
    layer_shell_global: Option<(u32, u32)>,
    registry: Option<wl_registry::WlRegistry>,
}

impl wayland_client::Dispatch<wl_registry::WlRegistry, ()> for ClientGlobals {
    fn event(
        state: &mut Self,
        reg: &wl_registry::WlRegistry,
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
                "wl_compositor" => {
                    state.compositor = Some(reg.bind(name, version.min(6), qh, ()));
                }
                "wl_shm" => state.shm = Some(reg.bind(name, version.min(1), qh, ())),
                "wl_output" => state.outputs.push(reg.bind(name, version.min(4), qh, ())),
                "zwlr_layer_shell_v1" => state.layer_shell_global = Some((name, version)),
                _ => {}
            }
        }
    }
}

delegate_noop!(ClientGlobals: ignore wl_compositor::WlCompositor);
delegate_noop!(ClientGlobals: ignore wl_shm::WlShm);
delegate_noop!(ClientGlobals: ignore wl_shm_pool::WlShmPool);
delegate_noop!(ClientGlobals: ignore wl_buffer::WlBuffer);
delegate_noop!(ClientGlobals: ignore wl_surface::WlSurface);
delegate_noop!(ClientGlobals: ignore wl_output::WlOutput);

struct TestHarness {
    display: Display<KylverState>,
    state: KylverState,
}

impl TestHarness {
    fn new(size: Size) -> Self {
        let display = Display::new().expect("display");
        let state = KylverState::new(
            display.handle(),
            "kylver-layer-test".to_owned(),
            size,
            false,
            None,
            None,
            None,
        )
        .expect("state");
        Self { display, state }
    }

    fn connect(&mut self, sandboxed: bool) -> WireClient {
        let (server_stream, client_stream) = UnixStream::pair().expect("socket pair");
        let mut client_state = ClientState::default();
        if sandboxed {
            let creator = self
                .display
                .handle()
                .insert_client(
                    UnixStream::pair().expect("creator pair").0,
                    Arc::new(ClientState::default()),
                )
                .expect("creator client");
            client_state.security_context = Some(SecurityContext {
                sandbox_engine: Some("test".to_owned()),
                app_id: Some("sandboxed.app".to_owned()),
                instance_id: None,
                creator_client_id: creator.id(),
            });
        }
        let server_client = self
            .display
            .handle()
            .insert_client(server_stream, Arc::new(client_state))
            .expect("insert client");
        let conn = Connection::from_socket(client_stream).expect("client conn");
        let queue = conn.new_event_queue::<ClientGlobals>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let globals = ClientGlobals {
            registry: Some(registry),
            ..ClientGlobals::default()
        };
        let mut client = WireClient {
            _server_client: server_client,
            conn,
            queue,
            globals,
        };
        self.pump(&mut client);
        client
    }

    fn pump(&mut self, client: &mut WireClient) {
        for _ in 0..8 {
            let _ = client.conn.flush();
            let _ = self.display.dispatch_clients(&mut self.state);
            let _ = self.display.flush_clients();
            let _ = client.queue.dispatch_pending(&mut client.globals);
            if let Some(guard) = client.conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = client.queue.dispatch_pending(&mut client.globals);
        }
    }

    fn last_protocol_error_code(&mut self, client: &mut WireClient) -> Option<u32> {
        self.pump(client);
        client.conn.protocol_error().map(|err| err.code)
    }
}

struct WireClient {
    _server_client: smithay::reexports::wayland_server::Client,
    conn: Connection,
    queue: EventQueue<ClientGlobals>,
    globals: ClientGlobals,
}

impl WireClient {
    fn bind_layer_shell(&self, version: u32) -> ClientObjectId {
        let (global_name, max_ver) = self
            .globals
            .layer_shell_global
            .expect("zwlr_layer_shell_v1 global");
        assert!(version <= max_ver);
        let reg = self.globals.registry.as_ref().expect("registry");
        let iface = ZwlrLayerShellV1::interface();
        self.conn
            .backend()
            .send_request(
                Message {
                    sender_id: reg.id(),
                    opcode: 0,
                    args: vec![
                        Argument::Uint(global_name),
                        Argument::Str(Some(Box::new(
                            CString::new("zwlr_layer_shell_v1").expect("cstr"),
                        ))),
                        Argument::Uint(version),
                        Argument::NewId(ClientObjectId::null()),
                    ]
                    .into(),
                },
                Some(Arc::new(NoopData)),
                Some((iface, version)),
            )
            .expect("bind zwlr_layer_shell_v1")
    }

    fn create_surface(&self) -> wl_surface::WlSurface {
        self.globals
            .compositor
            .as_ref()
            .expect("compositor")
            .create_surface(&self.queue.handle(), ())
    }

    fn create_shm_buffer(&self, w: i32, h: i32) -> wl_buffer::WlBuffer {
        let stride = w * 4;
        let len = (stride * h) as usize;
        let fd = memfd_create(
            "kylver-layer-test",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )
        .expect("memfd");
        let file = File::from(fd);
        file.set_len(len as u64).expect("set_len");
        let _ = fcntl_add_seals(&file, SealFlags::SHRINK);
        let pool = self.globals.shm.as_ref().expect("shm").create_pool(
            file.as_fd(),
            len as i32,
            &self.queue.handle(),
            (),
        );
        pool.create_buffer(
            0,
            w,
            h,
            stride,
            wl_shm::Format::Argb8888,
            &self.queue.handle(),
            (),
        )
    }

    fn get_layer_surface(
        &self,
        shell: &ClientObjectId,
        surface: &wl_surface::WlSurface,
        output: Option<&wl_output::WlOutput>,
        layer: u32,
        namespace: &str,
        version: u32,
    ) -> (ClientObjectId, Arc<Mutex<LayerEventLog>>) {
        let log = Arc::new(Mutex::new(LayerEventLog::default()));
        let out_arg = output.map_or_else(ClientObjectId::null, Proxy::id);
        let id = self
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: shell.clone(),
                    opcode: 0,
                    args: vec![
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Object(surface.id()),
                        Argument::Object(out_arg),
                        Argument::Uint(layer),
                        Argument::Str(Some(Box::new(CString::new(namespace).expect("cstr")))),
                    ]
                    .into(),
                },
                Some(Arc::new(LayerSurfaceData(Arc::clone(&log)))),
                Some((ZwlrLayerSurfaceV1::interface(), version)),
            )
            .expect("get_layer_surface");
        (id, log)
    }

    fn send_ls(
        &self,
        id: &ClientObjectId,
        opcode: u16,
        args: Vec<Argument<ClientObjectId, RawFd>>,
    ) {
        let _ = self.conn.backend().send_request(
            Message {
                sender_id: id.clone(),
                opcode,
                args: args.into(),
            },
            None,
            None,
        );
    }

    fn set_size(&self, id: &ClientObjectId, w: u32, h: u32) {
        self.send_ls(id, 0, vec![Argument::Uint(w), Argument::Uint(h)]);
    }

    fn set_anchor(&self, id: &ClientObjectId, bits: u32) {
        self.send_ls(id, 1, vec![Argument::Uint(bits)]);
    }

    fn set_exclusive_zone(&self, id: &ClientObjectId, zone: i32) {
        self.send_ls(id, 2, vec![Argument::Int(zone)]);
    }

    fn set_margin(&self, id: &ClientObjectId, t: i32, r: i32, b: i32, l: i32) {
        self.send_ls(
            id,
            3,
            vec![
                Argument::Int(t),
                Argument::Int(r),
                Argument::Int(b),
                Argument::Int(l),
            ],
        );
    }

    fn set_keyboard_interactivity(&self, id: &ClientObjectId, mode: u32) {
        self.send_ls(id, 4, vec![Argument::Uint(mode)]);
    }

    fn ack_configure(&self, id: &ClientObjectId, serial: u32) {
        self.send_ls(id, 6, vec![Argument::Uint(serial)]);
    }

    fn destroy_ls(&self, id: &ClientObjectId) {
        self.send_ls(id, 7, vec![]);
    }

    fn set_layer(&self, id: &ClientObjectId, layer: u32) {
        self.send_ls(id, 8, vec![Argument::Uint(layer)]);
    }

    fn set_exclusive_edge(&self, id: &ClientObjectId, edge: u32) {
        self.send_ls(id, 9, vec![Argument::Uint(edge)]);
    }
}

fn lock_log(log: &Arc<Mutex<LayerEventLog>>) -> std::sync::MutexGuard<'_, LayerEventLog> {
    log.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[test]
fn overview_config_show_top_chrome_defaults_true_and_parses() {
    assert!(OverviewConfig::default().show_top_chrome);
    let parsed = OverviewConfig::from_toml_str("[overview]\nshow_top_chrome = false\n")
        .expect("parse overview");
    assert!(!parsed.show_top_chrome);
    assert!(!parsed.sanitized().show_top_chrome);
}

#[test]
fn exclusive_edge_validation_requires_single_anchored_edge() {
    let top_left = anchor_from_bits(1 | 4);
    assert_eq!(validate_exclusive_edge(0, top_left), Ok(None));
    assert_eq!(
        validate_exclusive_edge(1, top_left),
        Ok(Some(kylver_core::LayerExclusiveEdge::Top))
    );
    assert!(validate_exclusive_edge(2, top_left).is_err());
    assert!(validate_exclusive_edge(1 | 4, top_left).is_err());
    assert!(validate_exclusive_edge(16, top_left).is_err());
}

#[test]
fn global_advertised_v5_to_unsandboxed_and_hidden_from_sandboxed() {
    let mut harness = TestHarness::new(Size::new(1280, 720));
    let normal = harness.connect(false);
    assert_eq!(normal.globals.layer_shell_global.map(|(_, v)| v), Some(5));

    let sandboxed = harness.connect(true);
    assert!(sandboxed.globals.layer_shell_global.is_none());
}

#[test]
fn lifecycle_exclusive_insets_snapshots_and_unmap_reset() {
    let mut harness = TestHarness::new(Size::new(1280, 720));
    let mut client = harness.connect(false);
    let shell = client.bind_layer_shell(5);
    let surface = client.create_surface();
    let (ls, log) = client.get_layer_surface(&shell, &surface, None, 2, "waybar", 5);

    // Send set_exclusive_edge before set_anchor in the same commit.
    client.set_exclusive_edge(&ls, 1);
    client.set_anchor(&ls, 1 | 4 | 8);
    client.set_size(&ls, 0, 32);
    client.set_margin(&ls, 4, 0, 0, 0);
    client.set_exclusive_zone(&ls, 32);
    surface.commit();
    harness.pump(&mut client);

    let (serial, cfg_w, cfg_h) = lock_log(&log).configures[0];
    assert_eq!((cfg_w, cfg_h), (1280, 32));

    let buf = client.create_shm_buffer(1280, 32);
    client.ack_configure(&ls, serial);
    surface.attach(Some(&buf), 0, 0);
    surface.commit();
    harness.pump(&mut client);

    let out_id = harness.state.core.focused_output();
    assert!(
        harness
            .state
            .layer_shell
            .has_mapped_surfaces_on_output(out_id)
    );
    assert_eq!(
        harness.state.core.output(out_id).expect("out").insets,
        OutputInsets::new(36, 0, 0, 0)
    );

    let snap = harness.state.compositor_snapshot();
    assert_eq!(snap.layer_surfaces.len(), 1);
    assert_eq!(snap.layer_surfaces[0].namespace, "waybar");
    assert_eq!(snap.layer_surfaces[0].layer, "top");
    assert!(snap.layer_surfaces[0].mapped);

    // Null-buffer unmap resets configure state and releases exclusive insets.
    surface.attach(None, 0, 0);
    surface.commit();
    harness.pump(&mut client);

    assert!(
        !harness
            .state
            .layer_shell
            .has_mapped_surfaces_on_output(out_id)
    );
    assert_eq!(
        harness.state.core.output(out_id).expect("out").insets,
        OutputInsets::default()
    );

    // Remap requires a fresh bufferless commit -> configure -> ack cycle.
    surface.commit();
    harness.pump(&mut client);
    let (serial2, _, _) = *lock_log(&log).configures.last().expect("second configure");
    assert_ne!(serial2, serial);
    client.ack_configure(&ls, serial2);
    surface.attach(Some(&buf), 0, 0);
    surface.commit();
    harness.pump(&mut client);
    assert!(
        harness
            .state
            .layer_shell
            .has_mapped_surfaces_on_output(out_id)
    );

    // Destroying wl_surface before zwlr_layer_surface_v1 cleans up the record.
    surface.destroy();
    harness.pump(&mut client);
    assert!(harness.state.layer_shell.is_empty());
    assert_eq!(
        harness.state.core.output(out_id).expect("out").insets,
        OutputInsets::default()
    );
    client.destroy_ls(&ls);
    harness.pump(&mut client);
}

#[test]
fn protocol_validation_errors() {
    type ValidationAction =
        Box<dyn FnOnce(&mut WireClient, &ClientObjectId, &wl_surface::WlSurface, &ClientObjectId)>;
    type ValidationCase<'a> = (&'a str, u32, ValidationAction, u32);
    let cases: Vec<ValidationCase<'_>> = vec![
        (
            "invalid_size_overflow",
            5,
            Box::new(|c, _sh, _s, ls| {
                c.set_size(ls, (i32::MAX as u32) + 1, 10);
            }),
            1,
        ),
        (
            "invalid_anchor_bits",
            5,
            Box::new(|c, _sh, _s, ls| {
                c.set_anchor(ls, 0x10);
            }),
            2,
        ),
        (
            "on_demand_rejected_on_v3",
            3,
            Box::new(|c, _sh, _s, ls| {
                c.set_keyboard_interactivity(ls, 2);
            }),
            3,
        ),
        (
            "zero_width_without_opposite_anchors",
            5,
            Box::new(|c, _sh, s, ls| {
                c.set_anchor(ls, 1);
                c.set_size(ls, 0, 20);
                s.commit();
            }),
            1,
        ),
        (
            "invalid_exclusive_edge_unanchored",
            5,
            Box::new(|c, _sh, s, ls| {
                c.set_anchor(ls, 1);
                c.set_size(ls, 100, 20);
                c.set_exclusive_edge(ls, 2);
                s.commit();
            }),
            4,
        ),
        (
            "invalid_exclusive_edge_multibit",
            5,
            Box::new(|c, _sh, s, ls| {
                c.set_anchor(ls, 1 | 4);
                c.set_size(ls, 100, 20);
                c.set_exclusive_edge(ls, 1 | 4);
                s.commit();
            }),
            4,
        ),
        (
            "invalid_layer_on_set_layer",
            5,
            Box::new(|c, _sh, _s, ls| {
                c.set_layer(ls, 99);
            }),
            1,
        ),
        (
            "buffer_before_initial_configure",
            5,
            Box::new(|c, _sh, s, ls| {
                let buf = c.create_shm_buffer(10, 10);
                c.set_size(ls, 10, 10);
                s.attach(Some(&buf), 0, 0);
                s.commit();
            }),
            0,
        ),
        (
            "unknown_ack_configure_serial",
            5,
            Box::new(|c, _sh, _s, ls| {
                c.ack_configure(ls, 4242);
            }),
            0,
        ),
    ];

    for (name, ver, action, expected_code) in cases {
        let mut harness = TestHarness::new(Size::new(800, 600));
        let mut client = harness.connect(false);
        let shell = client.bind_layer_shell(ver);
        let surface = client.create_surface();
        let (ls, _) = client.get_layer_surface(&shell, &surface, None, 2, name, ver);
        action(&mut client, &shell, &surface, &ls);
        let err_code = harness
            .last_protocol_error_code(&mut client)
            .unwrap_or_else(|| panic!("{name}: expected protocol error"));
        assert_eq!(err_code, expected_code, "{name}: wrong error code");
    }
}

#[test]
fn get_layer_surface_rejects_invalid_layer_duplicate_role_and_preattached_buffer() {
    let mut h1 = TestHarness::new(Size::new(800, 600));
    let mut c1 = h1.connect(false);
    let sh1 = c1.bind_layer_shell(5);
    let s1 = c1.create_surface();
    let _ = c1.get_layer_surface(&sh1, &s1, None, 77, "bad", 5);
    assert_eq!(h1.last_protocol_error_code(&mut c1), Some(1));

    let mut h2 = TestHarness::new(Size::new(800, 600));
    let mut c2 = h2.connect(false);
    let sh2 = c2.bind_layer_shell(5);
    let s2 = c2.create_surface();
    let _ = c2.get_layer_surface(&sh2, &s2, None, 2, "first", 5);
    let _ = c2.get_layer_surface(&sh2, &s2, None, 2, "dup", 5);
    assert_eq!(h2.last_protocol_error_code(&mut c2), Some(0));

    let mut h3 = TestHarness::new(Size::new(800, 600));
    let mut c3 = h3.connect(false);
    let sh3 = c3.bind_layer_shell(5);
    let s3 = c3.create_surface();
    let buf = c3.create_shm_buffer(8, 8);
    s3.attach(Some(&buf), 0, 0);
    let _ = c3.get_layer_surface(&sh3, &s3, None, 2, "prebuf", 5);
    assert_eq!(h3.last_protocol_error_code(&mut c3), Some(2));
}

#[test]
fn output_removal_sends_closed_and_clears_insets() {
    let mut harness = TestHarness::new(Size::new(1280, 720));
    let second_out = harness
        .state
        .add_output(kylver_protocol::ipc::OutputSummary {
            name: "DP-2".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 1280,
            y: 0,
            enabled: true,
            ..Default::default()
        });
    let mut client = harness.connect(false);
    assert!(client.globals.outputs.len() >= 2);
    let shell = client.bind_layer_shell(5);
    let surface = client.create_surface();
    let (ls, log) = client.get_layer_surface(
        &shell,
        &surface,
        Some(&client.globals.outputs[1]),
        2,
        "bar2",
        5,
    );
    client.set_anchor(&ls, 1 | 4 | 8);
    client.set_size(&ls, 0, 40);
    client.set_exclusive_zone(&ls, 40);
    surface.commit();
    harness.pump(&mut client);

    let serial = lock_log(&log).configures[0].0;
    let buf = client.create_shm_buffer(1920, 40);
    client.ack_configure(&ls, serial);
    surface.attach(Some(&buf), 0, 0);
    surface.commit();
    harness.pump(&mut client);
    assert_eq!(
        harness.state.core.output(second_out).expect("out2").insets,
        OutputInsets::new(40, 0, 0, 0)
    );

    let _ = harness.state.remove_output(second_out);
    harness.pump(&mut client);
    assert!(lock_log(&log).closed);
    assert!(harness.state.layer_shell.is_empty());
}

#[test]
fn exclusive_focus_priority_excludes_background_and_unhides_cursor() {
    let mut harness = TestHarness::new(Size::new(1280, 720));
    let mut client = harness.connect(false);
    let shell = client.bind_layer_shell(5);

    let bg_surf = client.create_surface();
    let (bg_ls, bg_log) = client.get_layer_surface(&shell, &bg_surf, None, 0, "bg", 5);
    client.set_size(&bg_ls, 100, 100);
    client.set_keyboard_interactivity(&bg_ls, 1);
    bg_surf.commit();
    harness.pump(&mut client);
    let bg_serial = lock_log(&bg_log).configures[0].0;
    let bg_buf = client.create_shm_buffer(100, 100);
    client.ack_configure(&bg_ls, bg_serial);
    bg_surf.attach(Some(&bg_buf), 0, 0);
    bg_surf.commit();
    harness.pump(&mut client);

    assert!(harness.state.exclusive_keyboard_target().is_none());
    let out_id = harness.state.core.focused_output();
    assert!(
        harness
            .state
            .layer_shell
            .has_mapped_underlay_on_output(out_id)
    );

    harness.state.set_cursor_status(CursorImageStatus::Hidden);
    let ov_surf = client.create_surface();
    let (ov_ls, ov_log) = client.get_layer_surface(&shell, &ov_surf, None, 3, "fuzzel", 5);
    client.set_size(&ov_ls, 300, 200);
    client.set_keyboard_interactivity(&ov_ls, 1);
    ov_surf.commit();
    harness.pump(&mut client);
    let ov_serial = lock_log(&ov_log).configures[0].0;
    let ov_buf = client.create_shm_buffer(300, 200);
    client.ack_configure(&ov_ls, ov_serial);
    ov_surf.attach(Some(&ov_buf), 0, 0);
    ov_surf.commit();
    harness.pump(&mut client);

    assert!(
        harness
            .state
            .layer_shell
            .has_exclusive_overlay_on_output(out_id)
    );
    assert!(matches!(
        harness.state.keyboard.current_focus(),
        Some(FocusTarget::LayerSurface(_))
    ));
    assert_eq!(
        harness.state.cursor_status,
        CursorImageStatus::default_named()
    );

    // Demoting overlay to bottom removes exclusive focus eligibility.
    client.set_layer(&ov_ls, 1);
    ov_surf.commit();
    harness.pump(&mut client);
    assert!(
        !harness
            .state
            .layer_shell
            .has_exclusive_overlay_on_output(out_id)
    );
    assert!(harness.state.exclusive_keyboard_target().is_none());
    assert!(harness.state.keyboard.current_focus().is_none());
}
