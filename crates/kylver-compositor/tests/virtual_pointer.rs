// SPDX-License-Identifier: MIT

mod common;

use std::{collections::HashSet, os::unix::net::UnixStream, sync::Arc};

use kylver_compositor::state::{ClientState, KylverState};
use kylver_core::{Action, Size};
use kylver_protocol::wayland::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};
use smithay::{
    reexports::wayland_server::{Display, backend::ClientData},
    wayland::security_context::SecurityContext,
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
    protocol::{
        wl_callback::WlCallback,
        wl_output::WlOutput,
        wl_pointer::{self, WlPointer},
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
    },
};

struct NoopClientData;

impl ClientData for NoopClientData {}

struct ClientProbe {
    globals: HashSet<String>,
    manager: Option<ZwlrVirtualPointerManagerV1>,
    manager_version: u32,
    seat: Option<WlSeat>,
    output: Option<WlOutput>,
    pointer_events: Vec<String>,
}

impl ClientProbe {
    fn new() -> Self {
        Self {
            globals: HashSet::new(),
            manager: None,
            manager_version: 0,
            seat: None,
            output: None,
            pointer_events: Vec::new(),
        }
    }
}

impl Dispatch<WlRegistry, ()> for ClientProbe {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.globals.insert(interface.clone());
            match interface.as_str() {
                "zwlr_virtual_pointer_manager_v1" => {
                    let bound_ver = version.min(2);
                    state.manager = Some(registry.bind(name, bound_ver, qh, ()));
                    state.manager_version = bound_ver;
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, version.min(8), qh, ()));
                }
                "wl_output" if state.output.is_none() => {
                    state.output = Some(registry.bind(name, version.min(4), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlPointer, ()> for ClientProbe {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => state
                .pointer_events
                .push(format!("motion:{surface_x:.1},{surface_y:.1}")),
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(st),
                ..
            } => state.pointer_events.push(format!("button:{button}:{st:?}")),
            wl_pointer::Event::Axis { axis, value, .. } => {
                state
                    .pointer_events
                    .push(format!("axis:{axis:?}:{value:.1}"));
            }
            wl_pointer::Event::AxisSource { axis_source } => {
                state.pointer_events.push(format!("source:{axis_source:?}"));
            }
            wl_pointer::Event::AxisStop { axis, .. } => {
                state.pointer_events.push(format!("stop:{axis:?}"));
            }
            wl_pointer::Event::Frame => state.pointer_events.push("frame".to_owned()),
            _ => {}
        }
    }
}

delegate_noop!(ClientProbe: ignore ZwlrVirtualPointerManagerV1);
delegate_noop!(ClientProbe: ignore ZwlrVirtualPointerV1);
delegate_noop!(ClientProbe: ignore WlCallback);
delegate_noop!(ClientProbe: ignore WlSeat);
delegate_noop!(ClientProbe: ignore WlOutput);

struct Harness {
    display: Display<KylverState>,
    state: KylverState,
    _tmp: Option<tempfile::TempDir>,
}

impl Harness {
    fn new(tag: &str) -> Self {
        let display = Display::new().expect("display");
        let (mut state, tmp) = common::TestConfig::new()
            .new_state(
                display.handle(),
                format!("kylver-vp-{tag}"),
                Size::new(1280, 720),
            )
            .expect("state");
        state.headless_mode = true;
        Self {
            display,
            state,
            _tmp: tmp,
        }
    }

    fn connect(
        &mut self,
        data: Arc<dyn ClientData>,
    ) -> (
        smithay::reexports::wayland_server::Client,
        Connection,
        EventQueue<ClientProbe>,
        ClientProbe,
    ) {
        let (server_sock, client_sock) = UnixStream::pair().expect("socketpair");
        let server_client = self
            .display
            .handle()
            .insert_client(server_sock, data)
            .expect("insert_client");
        let conn = Connection::from_socket(client_sock).expect("from_socket");
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        let mut probe = ClientProbe::new();
        let _reg = conn.display().get_registry(&qh, ());
        self.roundtrip(&conn, &mut queue, &mut probe);
        (server_client, conn, queue, probe)
    }

    fn pump(
        &mut self,
        conn: &Connection,
        queue: &mut EventQueue<ClientProbe>,
        probe: &mut ClientProbe,
    ) {
        let _ = conn.flush();
        for _ in 0..4 {
            let _ = self.display.dispatch_clients(&mut self.state);
            let _ = self.display.flush_clients();
            let _ = queue.dispatch_pending(probe);
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = queue.dispatch_pending(probe);
        }
    }

    fn roundtrip(
        &mut self,
        conn: &Connection,
        queue: &mut EventQueue<ClientProbe>,
        probe: &mut ClientProbe,
    ) {
        let _ = conn.flush();
        let _ = queue.prepare_read();
        let _ = self.display.dispatch_clients(&mut self.state);
        let _ = self.display.flush_clients();
        let sync = conn.display().sync(&queue.handle(), ());
        let _ = conn.flush();
        for _ in 0..16 {
            let _ = self.display.dispatch_clients(&mut self.state);
            let _ = self.display.flush_clients();
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = queue.dispatch_pending(probe);
            if !sync.is_alive() {
                break;
            }
        }
    }
}

#[test]
fn sandboxed_client_cannot_see_virtual_pointer_manager() {
    let mut h = Harness::new("sandbox");
    let (host_client, _host_conn, _host_q, host_probe) =
        h.connect(Arc::new(ClientState::default()));
    assert!(
        host_probe
            .globals
            .contains("zwlr_virtual_pointer_manager_v1")
    );
    assert_eq!(host_probe.manager_version, 2);

    let (_unk_client, _unk_conn, _unk_q, unk_probe) = h.connect(Arc::new(NoopClientData));
    assert!(
        !unk_probe
            .globals
            .contains("zwlr_virtual_pointer_manager_v1"),
        "client without ClientState must not see zwlr_virtual_pointer_manager_v1"
    );

    let sbx_ctx = SecurityContext {
        sandbox_engine: Some("flatpak".to_owned()),
        app_id: Some("org.example.Sandboxed".to_owned()),
        instance_id: Some("vp-sbx".to_owned()),
        creator_client_id: host_client.id(),
    };
    let sbx_data = Arc::new(ClientState::sandboxed(sbx_ctx));
    let (_sbx_client, _sbx_conn, _sbx_q, sbx_probe) = h.connect(sbx_data);
    assert!(
        !sbx_probe
            .globals
            .contains("zwlr_virtual_pointer_manager_v1"),
        "sandboxed client must not see zwlr_virtual_pointer_manager_v1"
    );
}

#[test]
fn virtual_pointer_motion_absolute_button_axis_and_destroy_cleanup() {
    let mut h = Harness::new("ops");
    let (_client, conn, mut queue, mut probe) = h.connect(Arc::new(ClientState::default()));
    let qh = queue.handle();
    let mgr = probe.manager.clone().expect("virtual pointer manager");
    let vp =
        mgr.create_virtual_pointer_with_output(probe.seat.as_ref(), probe.output.as_ref(), &qh, ());
    h.pump(&conn, &mut queue, &mut probe);
    assert_eq!(h.state.virtual_pointers.active_count(), 1);

    vp.motion_absolute(10, 320, 180, 1280, 720);
    vp.frame();
    h.pump(&conn, &mut queue, &mut probe);
    assert!((h.state.pointer_location.x - 320.0).abs() < 1.0);
    assert!((h.state.pointer_location.y - 180.0).abs() < 1.0);

    // Zero extents must be safely ignored without panicking or moving the pointer.
    vp.motion_absolute(11, 100, 100, 0, 720);
    vp.frame();
    h.pump(&conn, &mut queue, &mut probe);
    assert!((h.state.pointer_location.x - 320.0).abs() < 1.0);

    vp.motion(12, 40.0, -20.0);
    vp.frame();
    h.pump(&conn, &mut queue, &mut probe);
    assert!((h.state.pointer_location.x - 360.0).abs() < 1.0);
    assert!((h.state.pointer_location.y - 160.0).abs() < 1.0);

    vp.button(13, 0x110, wl_pointer::ButtonState::Pressed);
    vp.axis_source(wl_pointer::AxisSource::Wheel);
    vp.axis_discrete(14, wl_pointer::Axis::VerticalScroll, 15.0, 1);
    vp.axis_stop(15, wl_pointer::Axis::VerticalScroll);
    vp.frame();
    h.pump(&conn, &mut queue, &mut probe);
    assert!(h.state.virtual_pointers.any_holds_button(0x110));

    vp.destroy();
    h.pump(&conn, &mut queue, &mut probe);
    assert_eq!(h.state.virtual_pointers.active_count(), 0);
    assert!(
        !h.state.virtual_pointers.any_holds_button(0x110),
        "held button must be released on destroy"
    );
}

#[test]
fn virtual_pointer_releases_shared_button_only_after_last_owner_disconnects() {
    let mut h = Harness::new("multi-owner");
    let (_c1, conn1, mut q1, mut p1) = h.connect(Arc::new(ClientState::default()));
    let (_c2, conn2, mut q2, mut p2) = h.connect(Arc::new(ClientState::default()));
    let vp1 = p1.manager.clone().expect("mgr1").create_virtual_pointer(
        p1.seat.as_ref(),
        &q1.handle(),
        (),
    );
    let vp2 = p2.manager.clone().expect("mgr2").create_virtual_pointer(
        p2.seat.as_ref(),
        &q2.handle(),
        (),
    );
    h.pump(&conn1, &mut q1, &mut p1);
    h.pump(&conn2, &mut q2, &mut p2);

    vp1.button(1, 0x110, wl_pointer::ButtonState::Pressed);
    vp1.frame();
    vp2.button(2, 0x110, wl_pointer::ButtonState::Pressed);
    vp2.frame();
    h.pump(&conn1, &mut q1, &mut p1);
    h.pump(&conn2, &mut q2, &mut p2);
    assert!(h.state.virtual_pointers.any_holds_button(0x110));

    // Abrupt disconnect of client 1 must keep BTN_LEFT held while client 2 still holds it.
    drop(vp1);
    drop(q1);
    drop(p1);
    drop(conn1);
    for _ in 0..4 {
        let _ = h.display.dispatch_clients(&mut h.state);
        let _ = h.display.flush_clients();
    }
    assert_eq!(h.state.virtual_pointers.active_count(), 1);
    assert!(h.state.virtual_pointers.any_holds_button(0x110));

    drop(vp2);
    drop(q2);
    drop(p2);
    drop(conn2);
    for _ in 0..4 {
        let _ = h.display.dispatch_clients(&mut h.state);
        let _ = h.display.flush_clients();
    }
    assert_eq!(h.state.virtual_pointers.active_count(), 0);
    assert!(!h.state.virtual_pointers.any_holds_button(0x110));
}

#[test]
fn virtual_pointer_is_aborted_and_suppressed_while_locked() {
    let mut h = Harness::new("lock");
    let (_c, conn, mut queue, mut probe) = h.connect(Arc::new(ClientState::default()));
    let vp = probe.manager.clone().expect("mgr").create_virtual_pointer(
        probe.seat.as_ref(),
        &queue.handle(),
        (),
    );
    vp.motion_absolute(1, 200, 200, 1280, 720);
    vp.button(2, 0x110, wl_pointer::ButtonState::Pressed);
    vp.frame();
    h.pump(&conn, &mut queue, &mut probe);
    assert!(h.state.virtual_pointers.any_holds_button(0x110));
    assert!((h.state.pointer_location.x - 200.0).abs() < 1.0);

    h.state.dispatch(Action::LockSession);
    assert!(h.state.core.is_locked());
    assert!(
        !h.state.virtual_pointers.any_holds_button(0x110),
        "session lock must abort and release held virtual pointer buttons"
    );
    assert!(
        h.state.portal_bridge.screensaver_active(),
        "lock entry must immediately sync portal_bridge screensaver_active"
    );

    // Events injected while locked must be dropped silently without moving the pointer or raising errors.
    vp.motion_absolute(3, 900, 500, 1280, 720);
    vp.button(4, 0x111, wl_pointer::ButtonState::Pressed);
    vp.frame();
    h.pump(&conn, &mut queue, &mut probe);
    assert!((h.state.pointer_location.x - 200.0).abs() < 1.0);
    assert!(!h.state.virtual_pointers.any_holds_button(0x111));
    assert!(vp.is_alive());
    assert!(conn.protocol_error().is_none());

    // After unlock, virtual pointer works again immediately.
    h.state.dispatch(Action::SessionUnlocked);
    vp.motion_absolute(5, 640, 360, 1280, 720);
    vp.frame();
    h.pump(&conn, &mut queue, &mut probe);
    assert!((h.state.pointer_location.x - 640.0).abs() < 1.0);
    assert!((h.state.pointer_location.y - 360.0).abs() < 1.0);
}

#[test]
fn virtual_pointer_rejects_invalid_axis_with_protocol_error() {
    use std::io::Write;
    let mut h = Harness::new("invalid-axis");
    let (server_sock, mut client_sock) = UnixStream::pair().expect("socketpair");
    client_sock.set_nonblocking(true).expect("nonblocking");
    let _client = h
        .display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert_client");
    let mut msg = Vec::new();
    let push_u32 = |buf: &mut Vec<u8>, v: u32| buf.extend_from_slice(&v.to_ne_bytes());
    let push_str = |buf: &mut Vec<u8>, s: &str| {
        let len = s.len() + 1;
        push_u32(buf, len as u32);
        buf.extend_from_slice(s.as_bytes());
        buf.push(0);
        while !buf.len().is_multiple_of(4) {
            buf.push(0);
        }
    };
    let send_msg = |buf: &mut Vec<u8>, obj: u32, op: u16, body: &[u8]| {
        let size = (8 + body.len()) as u16;
        push_u32(buf, obj);
        buf.extend_from_slice(&(((size as u32) << 16) | op as u32).to_ne_bytes());
        buf.extend_from_slice(body);
    };
    let mut body = Vec::new();
    push_u32(&mut body, 2);
    send_msg(&mut msg, 1, 1, &body);
    client_sock.write_all(&msg).expect("write get_registry");
    let _ = h.display.dispatch_clients(&mut h.state);
    let _ = h.display.flush_clients();
    let mut read_buf = vec![0_u8; 8192];
    let n = std::io::Read::read(&mut client_sock, &mut read_buf).unwrap_or(0);
    let mut vp_mgr_name = None;
    let mut pos = 0usize;
    while pos + 8 <= n {
        let obj = u32::from_ne_bytes(read_buf[pos..pos + 4].try_into().expect("obj"));
        let word = u32::from_ne_bytes(read_buf[pos + 4..pos + 8].try_into().expect("word"));
        let size = (word >> 16) as usize;
        let op = (word & 0xffff) as u16;
        if size < 8 || pos + size > n {
            break;
        }
        let payload = &read_buf[pos + 8..pos + size];
        if obj == 2 && op == 0 && payload.len() >= 8 {
            let name = u32::from_ne_bytes(payload[0..4].try_into().expect("name"));
            let slen = u32::from_ne_bytes(payload[4..8].try_into().expect("slen")) as usize;
            if slen > 0 && 8 + slen <= payload.len() {
                let iface = std::str::from_utf8(&payload[8..8 + slen - 1]).unwrap_or("");
                if iface == "zwlr_virtual_pointer_manager_v1" {
                    vp_mgr_name = Some(name);
                }
            }
        }
        pos += size;
    }
    let mgr_name = vp_mgr_name.expect("zwlr_virtual_pointer_manager_v1 global");
    let mut cmds = Vec::new();
    let mut bind_body = Vec::new();
    push_u32(&mut bind_body, mgr_name);
    push_str(&mut bind_body, "zwlr_virtual_pointer_manager_v1");
    push_u32(&mut bind_body, 2);
    push_u32(&mut bind_body, 3);
    send_msg(&mut cmds, 2, 0, &bind_body);
    let mut create_body = Vec::new();
    push_u32(&mut create_body, 0);
    push_u32(&mut create_body, 4);
    send_msg(&mut cmds, 3, 0, &create_body);
    let mut axis_body = Vec::new();
    push_u32(&mut axis_body, 1);
    push_u32(&mut axis_body, 99);
    push_u32(&mut axis_body, 2560);
    send_msg(&mut cmds, 4, 3, &axis_body);
    client_sock.write_all(&cmds).expect("write invalid axis");
    for _ in 0..4 {
        let _ = h.display.dispatch_clients(&mut h.state);
        let _ = h.display.flush_clients();
    }
    let mut err_buf = vec![0_u8; 4096];
    let en = std::io::Read::read(&mut client_sock, &mut err_buf).unwrap_or(0);
    let mut saw_invalid_axis = false;
    let mut epos = 0usize;
    while epos + 8 <= en {
        let obj = u32::from_ne_bytes(err_buf[epos..epos + 4].try_into().expect("obj"));
        let word = u32::from_ne_bytes(err_buf[epos + 4..epos + 8].try_into().expect("word"));
        let size = (word >> 16) as usize;
        let op = (word & 0xffff) as u16;
        if size < 8 || epos + size > en {
            break;
        }
        let payload = &err_buf[epos + 8..epos + size];
        if obj == 1 && op == 0 && payload.len() >= 8 {
            let err_obj = u32::from_ne_bytes(payload[0..4].try_into().expect("err_obj"));
            let code = u32::from_ne_bytes(payload[4..8].try_into().expect("code"));
            if err_obj == 4 && code == 0 {
                saw_invalid_axis = true;
            }
        }
        epos += size;
    }
    assert!(
        saw_invalid_axis,
        "expected wl_display.error invalid_axis (code=0) on virtual pointer"
    );
}
