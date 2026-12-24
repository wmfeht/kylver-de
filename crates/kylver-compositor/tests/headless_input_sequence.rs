// SPDX-License-Identifier: MIT

use std::{
    fs::File,
    os::fd::AsFd,
    time::{Duration, Instant},
};

use kylver_compositor::{
    BackendKind, CompositorConfig, HeadlessHandle,
    backend::headless::{
        InputRoute, KeyStepAction, SequenceHook, SequenceOutcome, SequenceRequest, SequenceStatus,
        SequenceStep,
    },
    spawn_headless,
};
use kylver_core::{OutputId, Size, WindowId};
use kylver_protocol::{automation::command::Modifier, ipc::OutputSummary};
use rustix::fs::MemfdFlags;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop,
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_keyboard::{self, WlKeyboard},
        wl_pointer::{self, WlPointer},
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_shm::WlShm,
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::XdgToplevel,
    xdg_wm_base::{self, XdgWmBase},
};

#[derive(Default)]
struct SeqClient {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    configured: bool,
    keys: Vec<(u32, u32)>,
    buttons: Vec<(u32, u32)>,
}

delegate_noop!(SeqClient: ignore WlCompositor);
delegate_noop!(SeqClient: ignore WlSurface);
delegate_noop!(SeqClient: ignore WlShm);
delegate_noop!(SeqClient: ignore WlShmPool);
delegate_noop!(SeqClient: ignore WlBuffer);
delegate_noop!(SeqClient: ignore XdgToplevel);

macro_rules! dispatch {
    ($proxy:ty => $handler:ident $(($($extra:ident),+))?) => {
        impl Dispatch<$proxy, ()> for SeqClient {
            fn event(
                state: &mut Self,
                _proxy: &$proxy,
                event: <$proxy as wayland_client::Proxy>::Event,
                (): &(),
                _: &Connection,
                _queue: &QueueHandle<Self>,
            ) {
                $handler(state, event $($(, dispatch!(@arg $extra _proxy _queue))+)?);
            }
        }
    };
    (@arg proxy $p:ident $q:ident) => { $p };
    (@arg queue $p:ident $q:ident) => { $q };
}

dispatch!(WlRegistry => on_registry(proxy, queue));
dispatch!(XdgWmBase => on_wm_base(proxy));
dispatch!(XdgSurface => on_xdg_surface(proxy));
dispatch!(WlSeat => on_seat(proxy, queue));
dispatch!(WlKeyboard => record_key);
dispatch!(WlPointer => record_button);

fn on_registry(
    state: &mut SeqClient,
    event: wl_registry::Event,
    registry: &WlRegistry,
    qh: &QueueHandle<SeqClient>,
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
            state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
        }
        "wl_shm" => state.shm = Some(registry.bind(name, version.min(1), qh, ())),
        "xdg_wm_base" => state.wm_base = Some(registry.bind(name, version.min(6), qh, ())),
        "wl_seat" => state.seat = Some(registry.bind(name, version.min(8), qh, ())),
        _ => {}
    }
}

fn on_wm_base(_: &mut SeqClient, event: xdg_wm_base::Event, wm: &XdgWmBase) {
    if let xdg_wm_base::Event::Ping { serial } = event {
        wm.pong(serial);
    }
}

fn on_xdg_surface(state: &mut SeqClient, event: xdg_surface::Event, xdg: &XdgSurface) {
    if let xdg_surface::Event::Configure { serial } = event {
        xdg.ack_configure(serial);
        state.configured = true;
    }
}

fn on_seat(
    state: &mut SeqClient,
    event: wl_seat::Event,
    seat: &WlSeat,
    qh: &QueueHandle<SeqClient>,
) {
    if let wl_seat::Event::Capabilities {
        capabilities: WEnum::Value(caps),
    } = event
    {
        if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
            state.keyboard = Some(seat.get_keyboard(qh, ()));
        }
        if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
            state.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

fn record_key(state: &mut SeqClient, event: wl_keyboard::Event) {
    if let wl_keyboard::Event::Key {
        key,
        state: WEnum::Value(value),
        ..
    } = event
    {
        state.keys.push((key, value.into()));
    }
}

fn record_button(state: &mut SeqClient, event: wl_pointer::Event) {
    match event {
        wl_pointer::Event::Button {
            button,
            state: WEnum::Value(value),
            ..
        } => state.buttons.push((button, value.into())),
        wl_pointer::Event::Motion { .. } | wl_pointer::Event::Frame => {}
        _ => {}
    }
}

struct MappedClient {
    _conn: Connection,
    queue: EventQueue<SeqClient>,
    state: SeqClient,
    _surface: WlSurface,
    _xdg: XdgSurface,
    _toplevel: XdgToplevel,
    _pool: WlShmPool,
    _buffer: WlBuffer,
}

fn map_client(socket_path: &std::path::Path, size: (i32, i32)) -> MappedClient {
    let conn =
        Connection::from_socket(std::os::unix::net::UnixStream::connect(socket_path).expect("ws"))
            .expect("connection");
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut state = SeqClient::default();
    queue.roundtrip(&mut state).expect("globals");
    queue.roundtrip(&mut state).expect("seat caps");

    let compositor = state.compositor.as_ref().expect("compositor").clone();
    let wm_base = state.wm_base.as_ref().expect("wm_base").clone();
    let shm = state.shm.as_ref().expect("shm").clone();
    let surface = compositor.create_surface(&qh, ());
    let xdg = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    toplevel.set_app_id("seq.test".into());
    toplevel.set_title("Sequence Target".into());
    surface.commit();
    while !state.configured {
        queue.roundtrip(&mut state).expect("configure");
    }

    let byte_len = (size.0 * size.1 * 4) as usize;
    let fd = rustix::fs::memfd_create(c"seq-shm", MemfdFlags::CLOEXEC).expect("memfd");
    let file = File::from(fd);
    file.set_len(byte_len as u64).expect("truncate");
    let pool = shm.create_pool(file.as_fd(), byte_len as i32, &qh, ());
    let buffer = pool.create_buffer(
        0,
        size.0,
        size.1,
        size.0 * 4,
        wayland_client::protocol::wl_shm::Format::Argb8888,
        &qh,
        (),
    );
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, size.0, size.1);
    surface.commit();
    queue.roundtrip(&mut state).expect("buffer commit");

    MappedClient {
        _conn: conn,
        queue,
        state,
        _surface: surface,
        _xdg: xdg,
        _toplevel: toplevel,
        _pool: pool,
        _buffer: buffer,
    }
}

fn spawn_host() -> HeadlessHandle {
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let dir = tempfile::tempdir().expect("dir");
    let sock = dir.keep().join("wayland-seq");
    spawn_headless(CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(sock.to_string_lossy().into_owned()),
        initial_size: Size::new(1280, 720),
        layouts_dir: Some(manifest.join("../../layouts")),
        workflows_dir: Some(manifest.join("../../workflows")),
        ..CompositorConfig::default()
    })
    .expect("spawn headless")
}

fn window_ready(snap: &kylver_protocol::ipc::CompositorSnapshot, id: u64) -> bool {
    snap.windows
        .iter()
        .any(|w| w.id == id && w.content_bounds_logical.is_some())
}

fn wait_for_focus(host: &HeadlessHandle) -> (u64, u64) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let snap = host.compositor_snapshot().expect("snapshot");
        if let Some(id) = snap.focused_window_id
            && window_ready(&snap, id)
        {
            return (id, snap.structural_revision);
        }
        assert!(Instant::now() < deadline, "timed out waiting for focus");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn run_seq(
    host: &HeadlessHandle,
    window: u64,
    revision: u64,
    steps: Vec<SequenceStep>,
) -> SequenceOutcome {
    host.send_input_sequence(SequenceRequest {
        window,
        revision,
        dry_run: false,
        route: InputRoute::Window,
        steps,
    })
    .expect("sequence")
}

fn key_step(
    key: u32,
    modifiers: Vec<Modifier>,
    action: KeyStepAction,
    before: Option<SequenceHook>,
) -> SequenceStep {
    SequenceStep::Key {
        key,
        modifiers,
        action,
        before,
    }
}

#[test]
fn sequence_delivers_multi_modifier_chord() {
    let host = spawn_host();
    let mut client = map_client(host.socket_path(), (400, 300));
    let (window, revision) = wait_for_focus(&host);
    client.queue.roundtrip(&mut client.state).expect("sync");
    client.state.keys.clear();

    let chord = run_seq(
        &host,
        window,
        revision,
        vec![key_step(
            46,
            vec![Modifier::Ctrl, Modifier::Shift],
            KeyStepAction::Tap,
            None,
        )],
    );
    assert_eq!(chord.status, SequenceStatus::Accepted);
    assert_eq!(chord.completed_steps, 1);
    assert!(!chord.released);
    client.queue.roundtrip(&mut client.state).expect("chord rx");
    assert!(client.state.keys.iter().any(|&(k, s)| k == 46 && s == 1));
    assert!(client.state.keys.iter().any(|&(k, s)| k == 46 && s == 0));
}

#[test]
fn sequence_interrupts_on_modal_and_releases_held_input() {
    let host = spawn_host();
    let mut client = map_client(host.socket_path(), (400, 300));
    let (window, revision) = wait_for_focus(&host);
    client.queue.roundtrip(&mut client.state).expect("sync");
    client.state.keys.clear();

    let interrupted = run_seq(
        &host,
        window,
        revision,
        vec![
            key_step(42, vec![], KeyStepAction::Down, None),
            SequenceStep::PointerMotion {
                point: [20, 20],
                before: None,
            },
            SequenceStep::PointerButton {
                button: 0x110,
                pressed: true,
                before: None,
            },
            key_step(
                28,
                vec![],
                KeyStepAction::Tap,
                Some(SequenceHook::MarkModal),
            ),
        ],
    );
    assert_eq!(interrupted.status, SequenceStatus::Interrupted);
    assert_eq!(interrupted.completed_steps, 3);
    assert!(interrupted.released);
    assert_eq!(interrupted.reason.as_deref(), Some("modal_changed"));
    client.queue.roundtrip(&mut client.state).expect("rx");
    assert!(!client.state.keys.iter().any(|&(k, _)| k == 28));
    assert!(client.state.keys.iter().any(|&(k, s)| k == 42 && s == 0));
    assert!(
        client
            .state
            .buttons
            .iter()
            .any(|&(b, s)| b == 0x110 && s == 0)
    );
}

#[test]
fn sequence_interrupts_on_geometry_change() {
    let host = spawn_host();
    let mut client = map_client(host.socket_path(), (400, 300));
    let (window, revision) = wait_for_focus(&host);
    client.queue.roundtrip(&mut client.state).expect("sync");

    let moved = run_seq(
        &host,
        window,
        revision,
        vec![
            SequenceStep::PointerMotion {
                point: [10, 10],
                before: None,
            },
            SequenceStep::PointerButton {
                button: 0x110,
                pressed: true,
                before: None,
            },
            SequenceStep::PointerMotion {
                point: [50, 50],
                before: Some(SequenceHook::ShiftWindow { dx: 40, dy: 20 }),
            },
        ],
    );
    assert_eq!(moved.status, SequenceStatus::Interrupted);
    assert_eq!(moved.completed_steps, 2);
    assert!(moved.released);
    client.queue.roundtrip(&mut client.state).expect("moved rx");
    assert!(
        client
            .state
            .buttons
            .iter()
            .any(|&(b, s)| b == 0x110 && s == 0)
    );
}

#[test]
fn custom_output_geometry_and_compositor_lock_guard() {
    let host = spawn_host();
    let reconfigured = host
        .reconfigure_output(
            OutputId(1),
            OutputSummary {
                name: "kylver-0".into(),
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
                scale_120: 150,
                transform: 1,
                ..OutputSummary::default()
            },
        )
        .expect("reconfigure");
    assert_eq!(reconfigured.scale_120, 150);
    assert_eq!(reconfigured.transform, 1);

    let snap = host.compositor_snapshot().expect("snapshot");
    assert!(snap.outputs[0].exclusive_zones.is_some());
    assert!(snap.outputs[0].usable_bounds_logical.is_some());

    let mut client = map_client(host.socket_path(), (400, 300));
    let (window, revision) = wait_for_focus(&host);
    client.queue.roundtrip(&mut client.state).expect("sync");
    assert!(host.set_session_locked(true).expect("lock"));
    let blocked = host
        .send_input_sequence(SequenceRequest {
            window,
            revision,
            dry_run: false,
            route: InputRoute::Compositor,
            steps: vec![key_step(
                30,
                vec![Modifier::Super],
                KeyStepAction::Tap,
                None,
            )],
        })
        .expect("locked");
    assert_eq!(blocked.status, SequenceStatus::Blocked);
    assert!(host.set_session_locked(false).expect("unlock"));
    assert!(
        !host
            .set_window_modal(WindowId(window), WindowId(window))
            .expect("self modal")
    );
}

#[test]
fn set_window_modal_wires_modal_parent_and_blocking_modal() {
    use kylver_protocol::ipc::SceneTarget;

    let host = spawn_host();
    let mut parent_client = map_client(host.socket_path(), (480, 360));
    let (parent, _) = wait_for_focus(&host);
    parent_client
        .queue
        .roundtrip(&mut parent_client.state)
        .expect("parent sync");

    let mut dialog_client = map_client(host.socket_path(), (320, 240));
    let deadline = Instant::now() + Duration::from_secs(3);
    let dialog = loop {
        let snap = host.compositor_snapshot().expect("snapshot");
        if let Some(win) = snap
            .windows
            .iter()
            .find(|w| w.id != parent && w.content_bounds_logical.is_some())
        {
            break win.id;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for dialog window"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    dialog_client
        .queue
        .roundtrip(&mut dialog_client.state)
        .expect("dialog sync");

    assert!(
        host.set_window_modal(WindowId(dialog), WindowId(parent))
            .expect("set_window_modal")
    );

    let snap = host
        .compositor_snapshot()
        .expect("snapshot after set_modal");
    let dialog_summary = snap
        .windows
        .iter()
        .find(|w| w.id == dialog)
        .expect("dialog summary");
    assert_eq!(dialog_summary.modal_parent, Some(parent));
    assert_eq!(
        snap.blocking_modal,
        Some(SceneTarget::Window { window_id: dialog })
    );

    let blocked = host
        .send_input_sequence(SequenceRequest {
            window: parent,
            revision: snap.structural_revision,
            dry_run: false,
            route: InputRoute::Window,
            steps: vec![key_step(30, vec![], KeyStepAction::Tap, None)],
        })
        .expect("blocked sequence");
    assert_eq!(blocked.status, SequenceStatus::Blocked);
}
