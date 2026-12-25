// SPDX-License-Identifier: MIT

use std::fs::File;
use std::io::{BufReader, Read};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use kylver_protocol::automation::{
    Environment, ErrorCode, MAX_REPLY_BYTES, MAX_REQUEST_BYTES, OutcomeStrength,
    Request as AutoRequest, read_frame, write_frame,
};
use kylver_protocol::ipc::{CompositorSnapshot, ControlRequest, ControlResponse, SceneTarget};
use serde_json::{Value, json};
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

const DRIVER: &str = env!("CARGO_BIN_EXE_kylver-dev-driver");
const MOD_SHIFT: u32 = 1 << 0;
const MOD_CTRL: u32 = 1 << 2;
const MOD_ALT: u32 = 1 << 3;
const MOD_SUPER: u32 = 1 << 6;
const BTN_LEFT: u32 = 0x110;

#[derive(Default)]
struct ClientState {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    configured: bool,
    mods_depressed: u32,
    keys: Vec<(u32, u32, u32)>,
    motions: Vec<(f64, f64)>,
    buttons: Vec<(u32, u32)>,
}

delegate_noop!(ClientState: ignore WlCompositor);
delegate_noop!(ClientState: ignore WlSurface);
delegate_noop!(ClientState: ignore WlShm);
delegate_noop!(ClientState: ignore WlShmPool);
delegate_noop!(ClientState: ignore WlBuffer);
delegate_noop!(ClientState: ignore XdgToplevel);

impl Dispatch<WlRegistry, ()> for ClientState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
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
            "wl_compositor" => state.compositor = Some(registry.bind(name, version.min(6), qh, ())),
            "wl_shm" => state.shm = Some(registry.bind(name, version.min(1), qh, ())),
            "xdg_wm_base" => state.wm_base = Some(registry.bind(name, version.min(6), qh, ())),
            "wl_seat" => state.seat = Some(registry.bind(name, version.min(8), qh, ())),
            _ => {}
        }
    }
}

impl Dispatch<XdgWmBase, ()> for ClientState {
    fn event(
        _: &mut Self,
        wm: &XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for ClientState {
    fn event(
        state: &mut Self,
        xdg: &XdgSurface,
        event: xdg_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
            state.configured = true;
        }
    }
}

impl Dispatch<WlSeat, ()> for ClientState {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        else {
            return;
        };
        if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
            state.keyboard = Some(seat.get_keyboard(qh, ()));
        }
        if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
            state.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

impl Dispatch<WlKeyboard, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Modifiers { mods_depressed, .. } => {
                state.mods_depressed = mods_depressed;
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(value),
                ..
            } => {
                state.keys.push((key, value.into(), state.mods_depressed));
            }
            _ => {}
        }
    }
}

impl Dispatch<WlPointer, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => state.motions.push((surface_x, surface_y)),
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(value),
                ..
            } => state.buttons.push((button, value.into())),
            _ => {}
        }
    }
}

impl ClientState {
    fn clear(&mut self) {
        self.keys.clear();
        self.motions.clear();
        self.buttons.clear();
    }

    fn decoded_text(&self) -> String {
        self.keys
            .iter()
            .filter(|&&(_, state, mods)| state == 1 && (mods & !MOD_SHIFT) == 0)
            .filter_map(|&(code, _, mods)| evdev_to_ascii(code, mods & MOD_SHIFT != 0))
            .collect()
    }
}

fn evdev_to_ascii(code: u32, shift: bool) -> Option<char> {
    const ROWS: [(u32, &str, &str); 5] = [
        (2, "1234567890-=", "!@#$%^&*()_+"),
        (16, "qwertyuiop[]", "QWERTYUIOP{}"),
        (30, "asdfghjkl;'`", "ASDFGHJKL:\"~"),
        (43, "\\zxcvbnm,./", "|ZXCVBNM<>?"),
        (57, " ", " "),
    ];
    for (start, plain, shifted) in ROWS {
        let row = if shift { shifted } else { plain };
        if let Some(offset) = code.checked_sub(start)
            && let Some(ch) = row.as_bytes().get(offset as usize)
        {
            return Some(*ch as char);
        }
    }
    None
}

struct MappedClient {
    _conn: Connection,
    queue: EventQueue<ClientState>,
    state: ClientState,
    _surface: WlSurface,
    _xdg: XdgSurface,
    _toplevel: XdgToplevel,
    _pool: WlShmPool,
    _buffer: WlBuffer,
}

impl MappedClient {
    fn sync(&mut self) {
        self.queue.roundtrip(&mut self.state).expect("roundtrip");
    }
}

fn map_client(display: &Path, app_id: &str, size: (i32, i32)) -> MappedClient {
    let conn = Connection::from_socket(UnixStream::connect(display).expect("connect")).expect("wl");
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut state = ClientState::default();
    queue.roundtrip(&mut state).expect("globals");
    queue.roundtrip(&mut state).expect("seat");

    let compositor = state.compositor.as_ref().expect("compositor").clone();
    let wm = state.wm_base.as_ref().expect("wm_base").clone();
    let shm = state.shm.as_ref().expect("shm").clone();
    let surface = compositor.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    toplevel.set_app_id(app_id.to_owned());
    toplevel.set_title(app_id.to_owned());
    surface.commit();
    while !state.configured {
        queue.roundtrip(&mut state).expect("configure");
    }
    let byte_len = (size.0 * size.1 * 4) as usize;
    let file: File = tempfile::tempfile().expect("shm");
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
    queue.roundtrip(&mut state).expect("commit");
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

struct TestHost {
    _dir: tempfile::TempDir,
    child: Child,
    display: std::path::PathBuf,
    control: std::path::PathBuf,
}

impl Drop for TestHost {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn ensure_host_binary() {
    let bin = Path::new(DRIVER).with_file_name("kylver-test-host");
    if !bin.is_file() {
        let status = Command::new(env!("CARGO"))
            .args([
                "build",
                "-p",
                "kylver-compositor",
                "--bin",
                "kylver-test-host",
            ])
            .status()
            .expect("build kylver-test-host");
        assert!(status.success());
    }
}

impl TestHost {
    fn spawn() -> Self {
        ensure_host_binary();
        let dir = tempfile::tempdir().expect("tempdir");
        let display = dir.path().join("wayland-0");
        let control = dir.path().join("control.sock");
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let child = Command::new(Path::new(DRIVER).with_file_name("kylver-test-host"))
            .arg(&display)
            .arg(&control)
            .arg(root.join("layouts"))
            .arg(root.join("workflows"))
            .arg("virtual")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn kylver-test-host");
        let deadline = Instant::now() + Duration::from_secs(8);
        while !display.exists() || !control.exists() {
            assert!(Instant::now() < deadline, "host sockets timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
        Self {
            _dir: dir,
            child,
            display,
            control,
        }
    }

    fn send(&mut self, request: &Value) -> Value {
        let stdin = self.child.stdin.as_mut().expect("stdin");
        write_frame(stdin, request, 4096).expect("write request");
        let stdout = self.child.stdout.as_mut().expect("stdout");
        let mut reader = BufReader::new(stdout);
        read_frame::<Value>(&mut reader, 512)
            .expect("read reply")
            .expect("reply frame")
    }

    fn snapshot(&mut self) -> CompositorSnapshot {
        let mut stream = UnixStream::connect(&self.control).expect("control sock");
        write_frame(&mut stream, &ControlRequest::Status, MAX_REQUEST_BYTES).expect("status req");
        let mut reader = BufReader::new(stream);
        let reply: ControlResponse = read_frame(&mut reader, MAX_REPLY_BYTES)
            .expect("status read")
            .expect("status frame");
        match reply {
            ControlResponse::Ok {
                data: Some(data), ..
            } => serde_json::from_value(data).expect("snapshot decode"),
            other => panic!("unexpected status reply: {other:?}"),
        }
    }

    fn windows_ready(snap: &CompositorSnapshot, count: usize) -> bool {
        snap.windows.len() == count
            && snap.focused_window_id.is_some()
            && snap
                .windows
                .iter()
                .all(|w| w.content_bounds_logical.is_some())
    }

    fn wait_ready(&mut self, count: usize) -> CompositorSnapshot {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let snap = self.snapshot();
            if Self::windows_ready(&snap, count) {
                return snap;
            }
            assert!(Instant::now() < deadline, "timed out waiting for windows");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn focus_window(host: &TestHost, id: u64) {
    let mut stream = UnixStream::connect(&host.control).expect("control sock");
    write_frame(
        &mut stream,
        &ControlRequest::WindowFocus { id },
        MAX_REQUEST_BYTES,
    )
    .expect("focus req");
    let mut buf = [0u8; 256];
    let _ = stream.read(&mut buf);
}

#[test]
fn us_text_reaches_intended_client_only() {
    let mut host = TestHost::spawn();
    let mut primary = map_client(&host.display, "org.kylver.Primary", (480, 320));
    let mut peer = map_client(&host.display, "org.kylver.Peer", (480, 320));
    let snap = host.wait_ready(2);
    let target = snap
        .windows
        .iter()
        .find(|w| w.app_id == "org.kylver.Primary")
        .expect("primary")
        .id;
    focus_window(&host, target);
    let snap = host.wait_ready(2);
    assert_eq!(snap.focused_window_id, Some(target));
    primary.sync();
    peer.sync();
    primary.state.clear();
    peer.state.clear();

    let text_reply = host.send(&json!({
        "window": target,
        "revision": snap.structural_revision,
        "dry_run": false,
        "route": "window",
        "steps": [
            {"kind": "key", "key": 30, "modifiers": ["shift"]},
            {"kind": "key", "key": 44},
            {"kind": "key", "key": 57},
            {"kind": "key", "key": 5},
            {"kind": "key", "key": 2, "modifiers": ["shift"]},
            {"kind": "key", "key": 53, "modifiers": ["shift"]}
        ]
    }));
    assert_eq!(text_reply["status"], "accepted", "{text_reply}");
    primary.sync();
    peer.sync();
    assert_eq!(primary.state.decoded_text(), "Az 4!?");
    assert!(peer.state.keys.is_empty(), "unfocused peer leaked keys");
}

#[test]
fn chords_down_up_and_held_buttons_reach_intended_client() {
    let mut host = TestHost::spawn();
    let mut primary = map_client(&host.display, "org.kylver.Chords", (480, 320));
    let mut peer = map_client(&host.display, "org.kylver.Other", (480, 320));
    let snap = host.wait_ready(2);
    let target = snap
        .windows
        .iter()
        .find(|w| w.app_id == "org.kylver.Chords")
        .expect("primary")
        .id;
    focus_window(&host, target);
    let snap = host.wait_ready(2);
    primary.sync();
    peer.sync();
    primary.state.clear();
    peer.state.clear();

    let chord_reply = host.send(&json!({
        "window": target,
        "revision": snap.structural_revision,
        "dry_run": false,
        "route": "window",
        "steps": [
            {"kind": "key", "key": 46, "modifiers": ["ctrl"]},
            {"kind": "key", "key": 47, "modifiers": ["ctrl"]},
            {"kind": "key", "key": 45, "modifiers": ["ctrl"]},
            {"kind": "key", "key": 44, "modifiers": ["ctrl"]},
            {"kind": "key", "key": 21, "modifiers": ["ctrl"]},
            {"kind": "key", "key": 44, "modifiers": ["ctrl", "shift"]},
            {"kind": "key", "key": 33, "modifiers": ["alt"]},
            {"kind": "key", "key": 30, "modifiers": ["super"]},
            {"kind": "key", "key": 106},
            {"kind": "key", "key": 102},
            {"kind": "key", "key": 107},
            {"kind": "key", "key": 32, "action": "down"},
            {"kind": "key", "key": 32, "action": "up"},
            {"kind": "pointer_motion", "point": [24, 24]},
            {"kind": "pointer_button", "button": BTN_LEFT, "pressed": true},
            {"kind": "pointer_button", "button": BTN_LEFT, "pressed": false}
        ]
    }));
    assert_eq!(chord_reply["status"], "accepted", "{chord_reply}");
    assert_eq!(chord_reply["completed_steps"], 16);
    assert_eq!(chord_reply["released"], false);
    primary.sync();
    peer.sync();

    assert_chords_delivered(&primary.state);
    assert_eq!(primary.state.motions.len(), 1);
    assert_eq!(primary.state.buttons, vec![(BTN_LEFT, 1), (BTN_LEFT, 0)]);
    assert!(peer.state.keys.is_empty());
    assert!(peer.state.buttons.is_empty());
}

fn assert_chords_delivered(state: &ClientState) {
    let mod_mask = MOD_SHIFT | MOD_CTRL | MOD_ALT | MOD_SUPER;
    for (code, expected_mods) in [
        (46, MOD_CTRL),
        (47, MOD_CTRL),
        (45, MOD_CTRL),
        (44, MOD_CTRL),
        (21, MOD_CTRL),
        (44, MOD_CTRL | MOD_SHIFT),
        (33, MOD_ALT),
        (30, MOD_SUPER),
    ] {
        assert!(
            state
                .keys
                .iter()
                .any(|&(k, s, m)| k == code && s == 1 && (m & mod_mask) == expected_mods),
            "missing chord key={code} mods={expected_mods:#x} in {:?}",
            state.keys
        );
    }
    for nav in [106, 102, 107, 32] {
        assert!(state.keys.iter().any(|&(k, s, _)| k == nav && s == 1));
        assert!(state.keys.iter().any(|&(k, s, _)| k == nav && s == 0));
    }
}

#[test]
fn compositor_route_works_only_on_isolated_host() {
    let mut host = TestHost::spawn();
    let mut client = map_client(&host.display, "org.kylver.CompRoute", (400, 300));
    let snap = host.wait_ready(1);
    let target = snap.focused_window_id.expect("focused window");
    client.sync();

    let accepted = host.send(&json!({
        "window": target,
        "revision": snap.structural_revision,
        "dry_run": false,
        "route": "compositor",
        "steps": [{"kind": "key", "key": 30, "modifiers": ["super"]}]
    }));
    assert_eq!(accepted["status"], "accepted", "{accepted}");

    let lock = host.send(&json!({"set_locked": true}));
    assert_eq!(lock["status"], "accepted", "{lock}");
    let blocked = host.send(&json!({
        "window": target,
        "revision": snap.structural_revision,
        "dry_run": false,
        "route": "compositor",
        "steps": [{"kind": "key", "key": 30, "modifiers": ["super"]}]
    }));
    assert_eq!(blocked["status"], "blocked", "{blocked}");
    assert_eq!(
        host.send(&json!({"set_locked": false}))["status"],
        "accepted"
    );

    let live_req: AutoRequest = serde_json::from_value(json!({
        "id": 1,
        "op": "input.perform",
        "request_id": "live-comp",
        "ref": "w1",
        "route": "compositor",
        "events": [{"key": "a", "mods": ["super"]}]
    }))
    .expect("request");
    assert_eq!(
        live_req
            .clone()
            .decode(Environment::Live, OutcomeStrength::Accepted),
        Err(ErrorCode::Unsupported)
    );
    assert_eq!(
        live_req.decode(Environment::Offline, OutcomeStrength::RenderedOffline),
        Err(ErrorCode::Unsupported)
    );
}

#[test]
fn modal_interrupt_after_typing_releases_held_keys_with_zero_stray_enter() {
    let mut host = TestHost::spawn();
    let mut client = map_client(&host.display, "org.kylver.ModalTarget", (400, 300));
    let snap = host.wait_ready(1);
    let target = snap.focused_window_id.expect("focused window");
    client.sync();
    client.state.clear();

    let outcome = host.send(&json!({
        "window": target,
        "revision": snap.structural_revision,
        "dry_run": false,
        "route": "window",
        "steps": [
            {"kind": "key", "key": 30},
            {"kind": "key", "key": 48},
            {"kind": "key", "key": 42, "action": "down"},
            {"kind": "key", "key": 28, "before": "mark_modal"}
        ]
    }));
    assert_eq!(outcome["status"], "interrupted", "{outcome}");
    assert_eq!(outcome["completed_steps"], 3, "{outcome}");
    assert_eq!(outcome["released"], true, "{outcome}");
    assert_eq!(outcome["reason"], "modal_changed", "{outcome}");

    client.sync();
    assert_eq!(client.state.decoded_text(), "ab");
    assert!(
        client.state.keys.iter().any(|&(k, s, _)| k == 42 && s == 0),
        "held Shift must be released: {:?}",
        client.state.keys
    );
    assert!(
        !client.state.keys.iter().any(|&(k, _, _)| k == 28),
        "stray Enter leaked after modal interrupt: {:?}",
        client.state.keys
    );
}

#[test]
fn mid_drag_window_move_releases_pointer_button_without_stray_events() {
    let mut host = TestHost::spawn();
    let mut client = map_client(&host.display, "org.kylver.DragTarget", (480, 320));
    let snap = host.wait_ready(1);
    let target = snap.focused_window_id.expect("focused window");
    client.sync();
    client.state.clear();

    let outcome = host.send(&json!({
        "window": target,
        "revision": snap.structural_revision,
        "dry_run": false,
        "route": "window",
        "steps": [
            {"kind": "pointer_motion", "point": [20, 20]},
            {"kind": "pointer_button", "button": BTN_LEFT, "pressed": true},
            {"kind": "pointer_motion", "point": [120, 90], "before": {"shift_window": {"dx": 40, "dy": 20}}},
            {"kind": "pointer_button", "button": BTN_LEFT, "pressed": false}
        ]
    }));
    assert_eq!(outcome["status"], "interrupted", "{outcome}");
    assert_eq!(outcome["completed_steps"], 2, "{outcome}");
    assert_eq!(outcome["released"], true, "{outcome}");
    assert!(
        matches!(
            outcome["reason"].as_str(),
            Some("revision_changed" | "geometry_changed")
        ),
        "{outcome}"
    );

    client.sync();
    assert_eq!(client.state.motions.len(), 1, "{:?}", client.state.motions);
    assert_eq!(
        client.state.buttons,
        vec![(BTN_LEFT, 1), (BTN_LEFT, 0)],
        "button must be pressed once and released on interruption"
    );
}

#[test]
fn set_modal_wires_blocking_modal_and_refuses_self_or_parent_input() {
    let mut host = TestHost::spawn();
    let mut parent_client = map_client(&host.display, "org.kylver.Parent", (480, 360));
    let mut dialog_client = map_client(&host.display, "org.kylver.Dialog", (320, 240));
    let snap = host.wait_ready(2);
    let parent = snap
        .windows
        .iter()
        .find(|w| w.app_id == "org.kylver.Parent")
        .expect("parent")
        .id;
    let dialog = snap
        .windows
        .iter()
        .find(|w| w.app_id == "org.kylver.Dialog")
        .expect("dialog")
        .id;
    parent_client.sync();
    dialog_client.sync();

    assert_eq!(
        host.send(&json!({"set_modal": parent, "parent": parent}))["status"],
        "blocked"
    );
    assert_eq!(
        host.send(&json!({"set_modal": dialog, "parent": parent}))["status"],
        "accepted"
    );
    let after = host.snapshot();
    assert_eq!(
        after.blocking_modal,
        Some(SceneTarget::Window { window_id: dialog })
    );
    let dialog_row = after
        .windows
        .iter()
        .find(|w| w.id == dialog)
        .expect("dialog summary");
    assert_eq!(dialog_row.modal_parent, Some(parent));
    let blocked = host.send(&json!({
        "window": parent,
        "revision": after.structural_revision,
        "dry_run": false,
        "route": "window",
        "steps": [{"kind": "key", "key": 30}]
    }));
    assert_eq!(blocked["status"], "blocked", "{blocked}");
}
