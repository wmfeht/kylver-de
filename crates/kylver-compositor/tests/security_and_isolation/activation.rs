// SPDX-License-Identifier: MIT

use super::*;
// ---------------------------------------------------------------------------
// `xdg_activation_v1` client harness
// ---------------------------------------------------------------------------

#[derive(Default)]
struct ActivationClient {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    activation: Option<XdgActivationV1>,
    pending_configure: Option<u32>,
    last_button_serial: Option<u32>,
    tokens: Vec<String>,
}

delegate_dispatch!(ActivationClient: [wl_registry::WlRegistry: ()] => TestDispatch);
impl HandleEvent<wl_registry::WlRegistry> for ActivationClient {
    fn handle(
        &mut self,
        reg: &wl_registry::WlRegistry,
        ev: wl_registry::Event,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            match interface.as_str() {
                "wl_compositor" => self.compositor = Some(reg.bind(name, version.min(5), qh, ())),
                "wl_shm" => self.shm = Some(reg.bind(name, version.min(1), qh, ())),
                "xdg_wm_base" => self.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
                "wl_seat" => self.seat = Some(reg.bind(name, version.min(7), qh, ())),
                "xdg_activation_v1" => {
                    self.activation = Some(reg.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

delegate_noop!(ActivationClient: ignore wl_compositor::WlCompositor);

delegate_noop!(ActivationClient: ignore wl_surface::WlSurface);

delegate_noop!(ActivationClient: ignore wl_shm::WlShm);

delegate_noop!(ActivationClient: ignore wl_shm_pool::WlShmPool);

delegate_noop!(ActivationClient: ignore wl_buffer::WlBuffer);

delegate_dispatch!(ActivationClient: [xdg_wm_base::XdgWmBase: ()] => TestDispatch);
impl HandleEvent<xdg_wm_base::XdgWmBase> for ActivationClient {
    fn handle(
        &mut self,
        wm: &xdg_wm_base::XdgWmBase,
        ev: xdg_wm_base::Event,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            wm.pong(serial);
        }
    }
}

delegate_dispatch!(ActivationClient: [xdg_surface::XdgSurface: ()] => TestDispatch);
impl HandleEvent<xdg_surface::XdgSurface> for ActivationClient {
    fn handle(
        &mut self,
        _: &xdg_surface::XdgSurface,
        ev: xdg_surface::Event,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = ev {
            self.pending_configure = Some(serial);
        }
    }
}

delegate_noop!(ActivationClient: ignore xdg_toplevel::XdgToplevel);

delegate_dispatch!(ActivationClient: [wl_seat::WlSeat: ()] => TestDispatch);
impl HandleEvent<wl_seat::WlSeat> for ActivationClient {
    fn handle(&mut self, seat: &wl_seat::WlSeat, ev: wl_seat::Event, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities { .. } = ev
            && self.pointer.is_none()
        {
            self.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

delegate_dispatch!(ActivationClient: [wl_pointer::WlPointer: ()] => TestDispatch);
impl HandleEvent<wl_pointer::WlPointer> for ActivationClient {
    fn handle(&mut self, _: &wl_pointer::WlPointer, ev: wl_pointer::Event, _: &QueueHandle<Self>) {
        if let wl_pointer::Event::Button {
            serial,
            state: WEnum::Value(wl_pointer::ButtonState::Pressed),
            ..
        } = ev
        {
            self.last_button_serial = Some(serial);
        }
    }
}

delegate_noop!(ActivationClient: ignore XdgActivationV1);

delegate_dispatch!(ActivationClient: [XdgActivationTokenV1: ()] => TestDispatch);
impl HandleEvent<XdgActivationTokenV1> for ActivationClient {
    fn handle(
        &mut self,
        _: &XdgActivationTokenV1,
        ev: xdg_activation_token_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = ev {
            self.tokens.push(token);
        }
    }
}

pub(super) struct ActWindow {
    pub(super) surface: wl_surface::WlSurface,
    _xdg_surface: xdg_surface::XdgSurface,
    _toplevel: xdg_toplevel::XdgToplevel,
    _pool: wl_shm_pool::WlShmPool,
    _buffer: wl_buffer::WlBuffer,
    _memfd: File,
}

fn map_act_window_headless(
    queue: &mut EventQueue<ActivationClient>,
    state: &mut ActivationClient,
    title: &str,
) -> ActWindow {
    let qh = queue.handle();
    let comp = state.compositor.clone().expect("wl_compositor");
    let shm = state.shm.clone().expect("wl_shm");
    let wm = state.wm_base.clone().expect("xdg_wm_base");

    let surface = comp.create_surface(&qh, ());
    let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_title(title.to_owned());
    surface.commit();

    let deadline = Instant::now() + Duration::from_secs(3);
    while state.pending_configure.is_none() && Instant::now() < deadline {
        queue.roundtrip(state).expect("configure roundtrip");
    }
    let serial = state.pending_configure.take().expect("initial configure");

    let fd = rustix::fs::memfd_create("kylver-act-win", MemfdFlags::CLOEXEC).expect("memfd");
    let mut memfd = File::from(fd);
    let stride = 128 * 4;
    memfd
        .write_all(&vec![0xff_u8; (stride * 128) as usize])
        .expect("write shm");
    let pool = shm.create_pool(memfd.as_fd(), stride * 128, &qh, ());
    let buffer = pool.create_buffer(0, 128, 128, stride, wl_shm::Format::Argb8888, &qh, ());

    xdg_surface.ack_configure(serial);
    surface.attach(Some(&buffer), 0, 0);
    surface.commit();
    queue.roundtrip(state).expect("map commit roundtrip");

    ActWindow {
        surface,
        _xdg_surface: xdg_surface,
        _toplevel: toplevel,
        _pool: pool,
        _buffer: buffer,
        _memfd: memfd,
    }
}

pub(super) fn assert_rejected(handle: &HeadlessHandle, id_a: u64, id_b: u64) {
    let snap_rejected = handle.compositor_snapshot().expect("snapshot after reject");
    assert_eq!(
        snap_rejected.outputs[0].active_workspace, 1,
        "unvalidated activation MUST NOT switch workspace"
    );
    assert_eq!(
        snap_rejected.focused_window_id,
        Some(id_a),
        "unvalidated activation MUST NOT steal focus"
    );
    let win_b_snap = snap_rejected
        .windows
        .iter()
        .find(|w| w.id == id_b)
        .expect("window B in snapshot");
    assert!(
        win_b_snap.urgent,
        "rejected activation target window MUST become urgent"
    );
    let ws2_snap = snap_rejected.outputs[0]
        .workspaces
        .iter()
        .find(|ws| ws.id == 2)
        .expect("workspace 2 in snapshot");
    assert!(
        ws2_snap.urgent,
        "workspace containing urgent window MUST report urgent == true"
    );
}

pub(super) fn focus_and_check_urgency(handle: &HeadlessHandle, control_sock: &Path, id_b: u64) {
    // (b) Focusing Window B clears `urgent` on both the window and its workspace.
    let focus_b = send_request(control_sock, &ControlRequest::WindowFocus { id: id_b })
        .expect("focus window B");
    assert!(focus_b.is_ok(), "focus window B failed: {focus_b:?}");
    let snap_cleared = handle.compositor_snapshot().expect("snapshot after focus");
    assert_eq!(snap_cleared.focused_window_id, Some(id_b));
    assert!(
        !snap_cleared
            .windows
            .iter()
            .find(|w| w.id == id_b)
            .expect("win B")
            .urgent,
        "focusing window B MUST clear urgent"
    );
    assert!(
        !snap_cleared.outputs[0]
            .workspaces
            .iter()
            .find(|ws| ws.id == 2)
            .expect("ws 2")
            .urgent,
        "workspace 2 urgent flag MUST clear once window B is focused"
    );
}

pub(super) fn click_window(handle: &HeadlessHandle, id_a: u64) {
    let poses = handle.window_poses().expect("window poses");
    let pose_a = poses.iter().find(|p| p.id.0 == id_a).expect("pose A");
    let cx = f64::from(pose_a.desired.rect.x + pose_a.desired.rect.width * 0.5);
    let cy = f64::from(pose_a.desired.rect.y + pose_a.desired.rect.height * 0.5);
    handle.send_pointer_motion(cx, cy).expect("pointer motion");
    handle.send_pointer_button(0x110, true).expect("press");
    handle.send_pointer_button(0x110, false).expect("release");
}

pub(super) fn assert_activated(handle: &HeadlessHandle, id_b: u64) {
    let snap_activated = handle
        .compositor_snapshot()
        .expect("snapshot after valid activation");
    assert_eq!(
        snap_activated.outputs[0].active_workspace, 2,
        "valid recent-serial token MUST switch to target workspace 2"
    );
    assert_eq!(
        snap_activated.focused_window_id,
        Some(id_b),
        "valid recent-serial token MUST focus target Window B"
    );
    assert!(
        !snap_activated
            .windows
            .iter()
            .find(|w| w.id == id_b)
            .expect("win B")
            .urgent,
        "valid activation must not mark target urgent"
    );
}

pub(super) struct ActivationPeer {
    client: ActivationClient,
    _registry: wl_registry::WlRegistry,
    qh: QueueHandle<ActivationClient>,
    queue: EventQueue<ActivationClient>,
    conn: Connection,
}

impl ActivationPeer {
    pub(super) fn new(conn: Connection) -> Self {
        let queue = conn.new_event_queue();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        Self {
            client: ActivationClient::default(),
            _registry: registry,
            qh,
            queue,
            conn,
        }
    }

    pub(super) fn map(&mut self, probe: &str, title: &str) -> ActWindow {
        self.queue.roundtrip(&mut self.client).expect(probe);
        map_act_window_headless(&mut self.queue, &mut self.client, title)
    }

    pub(super) fn activate(&self, token: String, surface: &wl_surface::WlSurface) {
        self.client
            .activation
            .as_ref()
            .expect("act B")
            .activate(token, surface);
    }

    pub(super) fn finish_activation(&mut self) {
        self.queue
            .roundtrip(&mut self.client)
            .expect("valid activate");
    }

    fn dispatch_pending(&mut self) {
        if let Some(guard) = self.queue.prepare_read() {
            let _ = guard.read();
        }
        self.queue
            .dispatch_pending(&mut self.client)
            .expect("dispatch pending");
    }

    pub(super) fn commit_toplevel(
        &self,
        comp: &str,
        wm: &str,
    ) -> (
        wl_surface::WlSurface,
        xdg_surface::XdgSurface,
        xdg_toplevel::XdgToplevel,
    ) {
        let surface = self
            .client
            .compositor
            .as_ref()
            .expect(comp)
            .create_surface(&self.qh, ());
        let xdg = self
            .client
            .wm_base
            .as_ref()
            .expect(wm)
            .get_xdg_surface(&surface, &self.qh, ());
        let toplevel = xdg.get_toplevel(&self.qh, ());
        surface.commit();

        (surface, xdg, toplevel)
    }

    pub(super) fn request_unvalidated(&mut self, win_b: &ActWindow) -> XdgActivationV1 {
        let act_b = self
            .client
            .activation
            .as_ref()
            .expect("xdg_activation_v1 B")
            .clone();
        let tok_unauth = act_b.get_activation_token(&self.qh, ());
        tok_unauth.set_surface(&win_b.surface);
        tok_unauth.commit();
        self.queue
            .roundtrip(&mut self.client)
            .expect("unauth token done");
        let unauth_str = self.client.tokens.pop().expect("unauth token string");

        act_b.activate(unauth_str, &win_b.surface);
        self.queue
            .roundtrip(&mut self.client)
            .expect("unauth activate");
        act_b
    }

    pub(super) fn recent_token(&mut self, win_a: &ActWindow) -> String {
        let serial_dl = Instant::now() + Duration::from_secs(2);
        while self.client.last_button_serial.is_none() && Instant::now() < serial_dl {
            self.queue
                .roundtrip(&mut self.client)
                .expect("wait button serial");
        }
        let valid_serial = self
            .client
            .last_button_serial
            .expect("Client A must receive real pointer button press serial");

        let act_a = self
            .client
            .activation
            .as_ref()
            .expect("xdg_activation_v1 A")
            .clone();
        let tok_valid = act_a.get_activation_token(&self.qh, ());
        tok_valid.set_serial(valid_serial, self.client.seat.as_ref().expect("seat A"));
        tok_valid.set_surface(&win_a.surface);
        tok_valid.commit();
        self.queue
            .roundtrip(&mut self.client)
            .expect("valid token done");
        self.client.tokens.pop().expect("valid token string")
    }
}
pub(super) fn pump_act_pair(
    display: &mut Display<KylverState>,
    state: &mut KylverState,

    clients: &mut [&mut ActivationPeer],
) {
    for _ in 0..4 {
        for peer in clients.iter() {
            let _ = peer.conn.flush();
        }
        display.dispatch_clients(state).expect("dispatch");
        display.flush_clients().expect("flush");
        for peer in clients.iter_mut() {
            peer.dispatch_pending();
        }
    }
}

pub(super) fn stale_token(state: &mut KylverState) -> String {
    let expired_ts = Instant::now()
        .checked_sub(MAX_ACTIVATION_TOKEN_AGE + Duration::from_secs(2))
        .expect("backdated timestamp");
    let stale_data = XdgActivationTokenData {
        timestamp: expired_ts,
        ..XdgActivationTokenData::default()
    };
    let (stale_tok, _) = state.xdg_activation_state.create_external_token(stale_data);
    stale_tok.as_str().to_owned()
}

pub(super) fn assert_stale_rejected(
    state: &KylverState,
    w1: kylver_core::WindowId,
    w2: kylver_core::WindowId,
) {
    assert_eq!(
        state.core.active_workspace(),
        1,
        "stale (> 10 s) token MUST NOT switch workspace"
    );
    assert_eq!(
        state.core.focused_window(),
        Some(w1),
        "stale (> 10 s) token MUST NOT steal focus"
    );
    assert!(
        state.core.window(w2).expect("w2").urgent,
        "stale token denial must mark target window urgent"
    );
    assert!(
        state.core.workspace_has_urgent(2),
        "workspace 2 must reflect urgent target window"
    );
}
