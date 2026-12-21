// SPDX-License-Identifier: MIT

use super::*;

use wayland_protocols::xdg::activation::v1::client::{
    xdg_activation_token_v1::{self, XdgActivationTokenV1},
    xdg_activation_v1::XdgActivationV1,
};

#[derive(Default)]
struct ActivationClient {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    activation: Option<XdgActivationV1>,
    last_button_press_serial: Option<u32>,
    tokens: Vec<String>,
    configured: bool,
}

dispatch!(ActivationClient, wl_registry::WlRegistry, () => on_wl_registry(proxy, queue));

fn on_wl_registry(
    state: &mut ActivationClient,
    event: wl_registry::Event,
    registry: &wl_registry::WlRegistry,
    qh: &QueueHandle<ActivationClient>,
) {
    if let wl_registry::Event::Global {
        name,
        interface,
        version,
    } = event
    {
        match interface.as_str() {
            "wl_compositor" => {
                state.compositor = Some(registry.bind(name, version.min(5), qh, ()));
            }
            "wl_shm" => {
                state.shm = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "xdg_wm_base" => {
                state.wm_base = Some(registry.bind(name, version.min(3), qh, ()));
            }
            "wl_seat" => {
                state.seat = Some(registry.bind(name, version.min(7), qh, ()));
            }
            "xdg_activation_v1" => {
                state.activation = Some(registry.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(ActivationClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(ActivationClient: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(ActivationClient: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(ActivationClient: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(ActivationClient: ignore wl_surface::WlSurface);

dispatch!(ActivationClient, xdg_wm_base::XdgWmBase, () => pong(proxy));

dispatch!(ActivationClient, xdg_surface::XdgSurface, () => on_xdg_surface(proxy));

fn on_xdg_surface(
    state: &mut ActivationClient,
    event: xdg_surface::Event,
    xdg_surface: &xdg_surface::XdgSurface,
) {
    if let xdg_surface::Event::Configure { serial } = event {
        xdg_surface.ack_configure(serial);
        state.configured = true;
    }
}

wayland_client::delegate_noop!(ActivationClient: ignore xdg_toplevel::XdgToplevel);

dispatch!(ActivationClient, wl_seat::WlSeat, () => on_wl_seat(proxy, queue));

fn on_wl_seat(
    state: &mut ActivationClient,
    event: wl_seat::Event,
    seat: &wl_seat::WlSeat,
    qh: &QueueHandle<ActivationClient>,
) {
    if let wl_seat::Event::Capabilities {
        capabilities: WEnum::Value(caps),
    } = event
        && caps.contains(wl_seat::Capability::Pointer)
        && state.pointer.is_none()
    {
        state.pointer = Some(seat.get_pointer(qh, ()));
    }
}

dispatch!(ActivationClient, wl_pointer::WlPointer, () => on_wl_pointer);

fn on_wl_pointer(state: &mut ActivationClient, event: wl_pointer::Event) {
    if let wl_pointer::Event::Button {
        serial,
        state: WEnum::Value(wl_pointer::ButtonState::Pressed),
        ..
    } = event
    {
        state.last_button_press_serial = Some(serial);
    }
}

wayland_client::delegate_noop!(ActivationClient: ignore XdgActivationV1);

dispatch!(ActivationClient, XdgActivationTokenV1, () => on_xdg_activation_token_v1);

fn on_xdg_activation_token_v1(state: &mut ActivationClient, event: xdg_activation_token_v1::Event) {
    if let xdg_activation_token_v1::Event::Done { token } = event {
        state.tokens.push(token);
    }
}

fn connect_act(
    handle: &HeadlessHandle,
) -> (Connection, EventQueue<ActivationClient>, ActivationClient) {
    let stream = UnixStream::connect(handle.socket_path()).expect("connect headless");
    let conn = Connection::from_socket(stream).expect("conn");
    let mut queue = conn.new_event_queue::<ActivationClient>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut client = ActivationClient::default();
    queue.roundtrip(&mut client).expect("registry roundtrip");
    queue.roundtrip(&mut client).expect("seat caps roundtrip");
    (conn, queue, client)
}

struct ActivationWindow {
    surface: wl_surface::WlSurface,
    _xdg_surface: xdg_surface::XdgSurface,
    _toplevel: xdg_toplevel::XdgToplevel,
    _pool: wl_shm_pool::WlShmPool,
    _buffer: wl_buffer::WlBuffer,
    _memfd: File,
}

fn map_window(
    queue: &mut EventQueue<ActivationClient>,
    client: &mut ActivationClient,
) -> ActivationWindow {
    let qh = queue.handle();
    let comp = client.compositor.as_ref().expect("wl_compositor");
    let shm = client.shm.clone().expect("wl_shm");
    let wm_base = client.wm_base.as_ref().expect("xdg_wm_base");
    let surface = comp.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();
    queue.roundtrip(client).expect("initial configure");
    assert!(client.configured);

    let fd = rustix::fs::memfd_create("kylver-act-buf", MemfdFlags::CLOEXEC).expect("memfd");
    let mut memfd = File::from(fd);
    let stride = 4 * 4;
    memfd
        .write_all(&vec![0xff_u8; (stride * 4) as usize])
        .expect("write shm");
    let pool = shm.create_pool(memfd.as_fd(), stride * 4, &qh, ());
    let buffer = pool.create_buffer(0, 4, 4, stride, wl_shm::Format::Argb8888, &qh, ());
    surface.attach(Some(&buffer), 0, 0);
    surface.commit();
    queue.roundtrip(client).expect("commit buffer");
    ActivationWindow {
        surface,
        _xdg_surface: xdg_surface,
        _toplevel: toplevel,
        _pool: pool,
        _buffer: buffer,
        _memfd: memfd,
    }
}

#[test]
fn headless_xdg_activation_rejects_untrusted_focus_steal_and_accepts_clicked_client() {
    let harness = TestHarness::start(Size::new(1280, 720));
    let (_conn_a, mut q_a, mut c_a) = connect_act(&harness.handle);
    let (_conn_b, mut q_b, mut c_b) = connect_act(&harness.handle);

    let a = map_window(&mut q_a, &mut c_a);
    let snap_a = harness.handle.compositor_snapshot().expect("snapshot A");
    let win_a = snap_a.focused_window_id.expect("win A focused");
    assert_eq!(snap_a.outputs[0].active_workspace, 1);

    // Switch to workspace 2 and map window B.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+2").expect("Mod+2"))
        .expect("switch to ws 2");
    let b = map_window(&mut q_b, &mut c_b);
    let snap_b = harness.handle.compositor_snapshot().expect("snapshot B");
    let win_b = snap_b.focused_window_id.expect("win B focused");
    assert_ne!(win_a, win_b);
    assert_eq!(snap_b.outputs[0].active_workspace, 2);

    // Return to workspace 1 (win A focused).
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+1").expect("Mod+1"))
        .expect("switch back to ws 1");
    let snap_ws1 = harness.handle.compositor_snapshot().expect("snapshot ws 1");
    assert_eq!(snap_ws1.outputs[0].active_workspace, 1);
    assert_eq!(snap_ws1.focused_window_id, Some(win_a));

    request_without_serial(&mut q_b, &mut c_b, &b.surface);
    assert_rejected(&harness, win_a, win_b);
    click_window(&harness, win_a);
    let good_str = token_after_click(&mut q_a, &mut c_a, &a.surface);
    c_b.activation
        .as_ref()
        .expect("act B")
        .activate(good_str.clone(), &b.surface);
    q_b.roundtrip(&mut c_b).expect("good activate roundtrip");

    assert_accepted(&harness, win_b);
    // 3. Single-use replay: switch back to ws 1 and replay `good_str` -> ignored!
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+1").expect("Mod+1"))
        .expect("switch to ws 1");
    c_b.activation
        .as_ref()
        .expect("act B")
        .activate(good_str, &b.surface);
    q_b.roundtrip(&mut c_b).expect("replay roundtrip");
    let snap_replay = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot replay");
    assert_eq!(snap_replay.outputs[0].active_workspace, 1);
    assert_eq!(snap_replay.focused_window_id, Some(win_a));

    harness
        .handle
        .stop()
        .expect("clean xdg_activation shutdown");
}

fn request_without_serial(
    q_b: &mut EventQueue<ActivationClient>,
    c_b: &mut ActivationClient,
    surf_b: &wl_surface::WlSurface,
) {
    // 1. Unfocused Client B tries to steal focus without serial -> rejected, win B marked urgent!
    let qh_b = q_b.handle();
    let bad_tok = c_b
        .activation
        .as_ref()
        .expect("act B")
        .get_activation_token(&qh_b, ());
    bad_tok.set_surface(surf_b);
    bad_tok.commit();
    q_b.roundtrip(c_b).expect("bad token roundtrip");
    let bad_str = c_b.tokens.pop().expect("bad token done");
    c_b.activation
        .as_ref()
        .expect("act B")
        .activate(bad_str, surf_b);
    q_b.roundtrip(c_b).expect("bad activate roundtrip");
}

fn assert_rejected(harness: &TestHarness, win_a: u64, win_b: u64) {
    let snap_rejected = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot rejected");
    assert_eq!(snap_rejected.outputs[0].active_workspace, 1);
    assert_eq!(snap_rejected.focused_window_id, Some(win_a));
    assert!(
        snap_rejected
            .windows
            .iter()
            .find(|w| w.id == win_b)
            .expect("win B in snapshot")
            .urgent,
        "rejected xdg_activation_v1 must mark target window urgent"
    );
    assert!(
        snap_rejected.outputs[0]
            .workspaces
            .iter()
            .find(|ws| ws.id == 2)
            .expect("ws 2 in snapshot")
            .urgent,
        "workspace holding urgent window must report urgent"
    );
}

fn click_window(harness: &TestHarness, win_a: u64) {
    // 2. Click window A so Client A receives a real recent seat pointer-press serial.
    let deadline = Instant::now() + Duration::from_secs(2);
    let pose_a = loop {
        let poses = harness.handle.window_poses().expect("window poses");
        if let Some(p) = poses.into_iter().find(|p| p.id == WindowId(win_a))
            && p.visual.opacity > 0.5
        {
            break p;
        }
        assert!(Instant::now() < deadline, "timed out waiting for win A");
        std::thread::sleep(Duration::from_millis(10));
    };
    let cx = f64::from(pose_a.visual.rect.x + pose_a.visual.rect.width * 0.5);
    let cy = f64::from(pose_a.visual.rect.y + pose_a.visual.rect.height * 0.5);
    harness
        .handle
        .send_pointer_motion(cx, cy)
        .expect("pointer onto win A");
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("click win A");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release win A");
}

fn token_after_click(
    q_a: &mut EventQueue<ActivationClient>,
    c_a: &mut ActivationClient,
    surf_a: &wl_surface::WlSurface,
) -> String {
    let click_deadline = Instant::now() + Duration::from_secs(2);
    let press_serial = loop {
        q_a.roundtrip(c_a).expect("roundtrip A for button serial");
        if let Some(serial) = c_a.last_button_press_serial {
            break serial;
        }
        assert!(
            Instant::now() < click_deadline,
            "timed out waiting for wl_pointer.button press serial on Client A"
        );
        std::thread::sleep(Duration::from_millis(10));
    };

    // Focused Client A mints a token with the real press serial and passes it to Client B.
    let qh_a = q_a.handle();
    let good_tok = c_a
        .activation
        .as_ref()
        .expect("act A")
        .get_activation_token(&qh_a, ());
    good_tok.set_serial(press_serial, c_a.seat.as_ref().expect("seat A"));
    good_tok.set_surface(surf_a);
    good_tok.commit();
    q_a.roundtrip(c_a).expect("good token roundtrip");
    c_a.tokens.pop().expect("good token done")
}

fn assert_accepted(harness: &TestHarness, win_b: u64) {
    let snap_accepted = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot accepted");
    assert_eq!(snap_accepted.outputs[0].active_workspace, 2);
    assert_eq!(snap_accepted.focused_window_id, Some(win_b));
    assert!(
        !snap_accepted
            .windows
            .iter()
            .find(|w| w.id == win_b)
            .expect("win B")
            .urgent,
        "accepted activation must focus win B and clear urgency"
    );
}
