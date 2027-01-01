// SPDX-License-Identifier: MIT

use std::{
    collections::{HashMap, HashSet},
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::Arc,
};

use kylver_core::{Action, Rect, Size, WindowId, rules::PlacementSource};
use kylver_protocol::{
    ipc::OutputSummary,
    wayland::client::{
        xdg_session_manager_v1::{Reason as SessionReason, XdgSessionManagerV1},
        xdg_session_v1::{self, XdgSessionV1},
        xdg_toplevel_session_v1::{self, XdgToplevelSessionV1},
    },
};
use kylver_tokens::{
    WindowRuleStore,
    hdr::MatchPattern,
    rules::{
        PlacementRuleSection, RuleMeta, RuleSourceLayer, WindowRule, WindowRuleConfig,
        WindowRuleMatch,
    },
};
use smithay::{
    backend::input::ButtonState,
    reexports::wayland_server::{Client as ServerClient, Display},
    utils::SERIAL_COUNTER,
    wayland::security_context::SecurityContext,
};
use wayland_client::{
    Connection, EventQueue, Proxy, QueueHandle, WEnum,
    backend::WaylandError,
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_data_device::{self, WlDataDevice},
        wl_data_device_manager::{DndAction, WlDataDeviceManager},
        wl_data_offer::WlDataOffer,
        wl_data_source::{self, WlDataSource},
        wl_output::WlOutput,
        wl_pointer::{self, WlPointer},
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_shm::WlShm,
        wl_shm_pool::WlShmPool,
        wl_surface::{self, WlSurface},
    },
};
use wayland_protocols::xdg::{
    shell::client::{xdg_surface::XdgSurface, xdg_toplevel::XdgToplevel, xdg_wm_base::XdgWmBase},
    toplevel_drag::v1::client::{
        xdg_toplevel_drag_manager_v1::XdgToplevelDragManagerV1,
        xdg_toplevel_drag_v1::XdgToplevelDragV1,
    },
    toplevel_tag::v1::client::xdg_toplevel_tag_manager_v1::XdgToplevelTagManagerV1,
};

use super::{
    ClientState, KylverState,
    pointer_focus::wayland::{ShmGlobals, TestWindow, ack_configure, dispatch_event, pong, settle},
    test_state,
};

#[derive(Default)]
struct DragProtoClient {
    globals: ShmGlobals,
    outputs: HashMap<u32, WlOutput>,
    pointer: Option<WlPointer>,
    touch: Option<wayland_client::protocol::wl_touch::WlTouch>,
    ddm: Option<WlDataDeviceManager>,
    data_device: Option<WlDataDevice>,
    drag_mgr: Option<XdgToplevelDragManagerV1>,
    drag_mgr_version: Option<u32>,
    tag_mgr: Option<XdgToplevelTagManagerV1>,
    session_mgr: Option<XdgSessionManagerV1>,
    created_session_ids: Vec<String>,
    restored_toplevel_count: usize,
    last_press_serial: Option<u32>,
    last_touch_serial: Option<u32>,
    last_enter_serial: Option<u32>,
    offers: Vec<WlDataOffer>,
    entered_surfaces: HashMap<wayland_client::backend::ObjectId, HashSet<u32>>,
    drop_count: usize,
    drop_performed_count: usize,
    cancelled_count: usize,
    finished_count: usize,
    auto_accept_mime: Option<String>,
    auto_accept_action: Option<DndAction>,
    dnd_enter_count: usize,
    dnd_motion_count: usize,
}

dispatch_event!(DragProtoClient, WlRegistry, |client, proxy, event, qh| {
    client.bind_global(proxy, event, qh)
});
dispatch_event!(DragProtoClient, XdgWmBase, |_, wm, event, _| pong(
    wm, event
));
dispatch_event!(DragProtoClient, XdgSurface, |_, surface, event, _| {
    ack_configure(surface, event)
});
dispatch_event!(DragProtoClient, WlSeat, |client, seat, event, qh| {
    client.seat_event(seat, event, qh)
});
dispatch_event!(DragProtoClient, WlPointer, |client, _, event, _| {
    client.pointer_event(event)
});
dispatch_event!(
    DragProtoClient,
    wayland_client::protocol::wl_touch::WlTouch,
    |client, _, event, _| {
        if let wayland_client::protocol::wl_touch::Event::Down { serial, .. } = event {
            client.last_touch_serial = Some(serial);
        }
    }
);
dispatch_event!(DragProtoClient, WlDataSource, |client, _, event, _| {
    match event {
        wl_data_source::Event::DndDropPerformed => client.drop_performed_count += 1,
        wl_data_source::Event::Cancelled => client.cancelled_count += 1,
        wl_data_source::Event::DndFinished => client.finished_count += 1,
        _ => {}
    }
});
dispatch_event!(
    DragProtoClient,
    WlDataDevice,
    |client, _, event, _| client.data_device_event(event),
    [wl_data_device::EVT_DATA_OFFER_OPCODE => WlDataOffer]
);
dispatch_event!(DragProtoClient, WlSurface, |client, surf, event, _| {
    let id = surf.id();
    match event {
        wl_surface::Event::Enter { output } => {
            if let Some((&name, _)) = client.outputs.iter().find(|(_, o)| **o == output) {
                client.entered_surfaces.entry(id).or_default().insert(name);
            }
        }
        wl_surface::Event::Leave { output } => {
            if let Some((&name, _)) = client.outputs.iter().find(|(_, o)| **o == output)
                && let Some(set) = client.entered_surfaces.get_mut(&id)
            {
                set.remove(&name);
            }
        }
        _ => {}
    }
});
wayland_client::delegate_noop!(DragProtoClient: ignore WlCompositor);
wayland_client::delegate_noop!(DragProtoClient: ignore WlShm);
wayland_client::delegate_noop!(DragProtoClient: ignore WlShmPool);
wayland_client::delegate_noop!(DragProtoClient: ignore WlBuffer);
wayland_client::delegate_noop!(DragProtoClient: ignore WlOutput);
wayland_client::delegate_noop!(DragProtoClient: ignore XdgToplevel);
wayland_client::delegate_noop!(DragProtoClient: ignore WlDataDeviceManager);
wayland_client::delegate_noop!(DragProtoClient: ignore WlDataOffer);
wayland_client::delegate_noop!(DragProtoClient: ignore XdgToplevelDragManagerV1);
wayland_client::delegate_noop!(DragProtoClient: ignore XdgToplevelDragV1);
wayland_client::delegate_noop!(DragProtoClient: ignore XdgToplevelTagManagerV1);
wayland_client::delegate_noop!(DragProtoClient: ignore XdgSessionManagerV1);
dispatch_event!(DragProtoClient, XdgSessionV1, |client, _, event, _| {
    if let xdg_session_v1::Event::Created { session_id } = event {
        client.created_session_ids.push(session_id);
    }
});
dispatch_event!(
    DragProtoClient,
    XdgToplevelSessionV1,
    |client, _, event, _| {
        if matches!(event, xdg_toplevel_session_v1::Event::Restored) {
            client.restored_toplevel_count += 1;
        }
    }
);

impl DragProtoClient {
    fn bind_global(&mut self, reg: &WlRegistry, ev: wl_registry::Event, qh: &QueueHandle<Self>) {
        self.globals.bind(reg, &ev, qh);
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            match interface.as_str() {
                "wl_output" => {
                    let out: WlOutput = reg.bind(name, version.min(4), qh, ());
                    self.outputs.insert(name, out);
                }
                "wl_data_device_manager" => {
                    self.ddm = Some(reg.bind(name, version.min(3), qh, ()));
                }
                "xdg_toplevel_drag_manager_v1" => {
                    self.drag_mgr_version = Some(version);
                    self.drag_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "xdg_toplevel_tag_manager_v1" => {
                    self.tag_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "xdg_session_manager_v1" => {
                    self.session_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }

    fn seat_event(&mut self, seat: &WlSeat, ev: wl_seat::Event, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = ev
        {
            if caps.contains(wl_seat::Capability::Pointer) && self.pointer.is_none() {
                self.pointer = Some(seat.get_pointer(qh, ()));
            }
            if caps.contains(wl_seat::Capability::Touch) && self.touch.is_none() {
                self.touch = Some(seat.get_touch(qh, ()));
            }
        }
    }

    fn pointer_event(&mut self, ev: wl_pointer::Event) {
        match ev {
            wl_pointer::Event::Button {
                serial,
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => {
                self.last_press_serial = Some(serial);
            }
            wl_pointer::Event::Enter { serial, .. } => {
                self.last_enter_serial = Some(serial);
            }
            _ => {}
        }
    }

    fn data_device_event(&mut self, ev: wl_data_device::Event) {
        match ev {
            wl_data_device::Event::DataOffer { id } => {
                self.offers.push(id);
            }
            wl_data_device::Event::Enter { serial, id, .. } => {
                self.dnd_enter_count += 1;
                if let (Some(offer), Some(mime)) = (id, self.auto_accept_mime.clone()) {
                    offer.accept(serial, Some(mime));
                    if let Some(action) = self.auto_accept_action {
                        offer.set_actions(action, action);
                    }
                    self.offers.push(offer);
                }
            }
            wl_data_device::Event::Motion { .. } => {
                self.dnd_motion_count += 1;
            }
            wl_data_device::Event::Drop => {
                self.drop_count += 1;
            }
            _ => {}
        }
    }
}

struct ProtoConn {
    server: ServerClient,
    conn: Connection,
    queue: EventQueue<DragProtoClient>,
    data: DragProtoClient,
}

impl ProtoConn {
    fn connect(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        client_data: ClientState,
    ) -> Self {
        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        server_sock.set_nonblocking(true).expect("server nb");
        client_sock.set_nonblocking(true).expect("client nb");
        let server = display
            .handle()
            .insert_client(server_sock, Arc::new(client_data))
            .expect("insert client");
        let conn = Connection::from_socket(client_sock).expect("connect client");
        let queue = conn.new_event_queue();
        let _registry = conn.display().get_registry(&queue.handle(), ());
        let mut this = Self {
            server,
            conn,
            queue,
            data: DragProtoClient::default(),
        };
        this.pump(display, state);
        let qh = this.queue.handle();
        let seat = this.data.globals.seat();
        if let Some(ddm) = this.data.ddm.as_ref() {
            this.data.data_device = Some(ddm.get_data_device(seat, &qh, ()));
        }
        this.pump(display, state);
        this
    }

    fn handle(&self) -> QueueHandle<DragProtoClient> {
        self.queue.handle()
    }

    fn try_pump(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        rounds: usize,
    ) -> Result<(), WaylandError> {
        for _ in 0..rounds {
            self.conn.flush()?;
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            let _ = self.queue.dispatch_pending(&mut self.data);
            if let Some(guard) = self.queue.prepare_read() {
                match guard.read() {
                    Ok(_) => {}
                    Err(WaylandError::Io(err)) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(err) => return Err(err),
                }
            }
            let _ = self.queue.dispatch_pending(&mut self.data);
        }
        Ok(())
    }

    fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
        self.try_pump(display, state, 8).expect("pump");
    }

    fn create_unmapped_window(&self) -> TestWindow {
        let qh = self.handle();
        self.data.globals.window(&qh)
    }

    fn map_window(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        dims: (i32, i32),
    ) -> (TestWindow, WindowId, WlBuffer) {
        let before: HashSet<WindowId> = state.windows.keys().copied().collect();
        let win = self.create_unmapped_window();
        win.surface.commit();
        self.pump(display, state);
        let qh = self.handle();
        let (pool, buf) = self.data.globals.buffer(&qh, c"kylver-drag-test", dims);
        pool.destroy();
        win.attach(&buf);
        self.pump(display, state);
        let id = state
            .windows
            .keys()
            .copied()
            .find(|wid| !before.contains(wid))
            .expect("mapped window id");
        (win, id, buf)
    }
}

fn pump_pair(
    a: &mut ProtoConn,
    b: &mut ProtoConn,
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) {
    for _ in 0..8 {
        let _ = a.conn.flush();
        let _ = b.conn.flush();
        let _ = display.dispatch_clients(state);
        let _ = display.flush_clients();
        for c in [&mut *a, &mut *b] {
            if let Some(guard) = c.queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = c.queue.dispatch_pending(&mut c.data);
        }
    }
}

fn add_second_output(state: &mut KylverState) {
    let _ = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 1280,
        height: 720,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 1280,
        y: 0,
        enabled: true,
        ..OutputSummary::default()
    });
}

fn press_and_start_drag(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    client: &mut ProtoConn,
    origin_surf: &WlSurface,
    pos: (f64, f64),
    time_ms: u32,
) -> (WlDataSource, XdgToplevelDragV1) {
    client.data.last_press_serial = None;
    state.apply_pointer_motion(pos.into(), time_ms);
    state.apply_pointer_button(0x110, ButtonState::Pressed, time_ms + 1);
    client.pump(display, state);
    let serial = client.data.last_press_serial.expect("press serial");
    let qh = client.handle();
    let source = client
        .data
        .ddm
        .as_ref()
        .expect("ddm")
        .create_data_source(&qh, ());
    source.offer("text/plain".to_owned());
    source.set_actions(DndAction::Move | DndAction::Copy);
    let drag = client
        .data
        .drag_mgr
        .as_ref()
        .expect("drag_mgr")
        .get_xdg_toplevel_drag(&source, &qh, ());
    client
        .data
        .data_device
        .as_ref()
        .expect("data_device")
        .start_drag(Some(&source), origin_surf, None, serial);
    client.pump(display, state);
    (source, drag)
}

fn expect_protocol_error(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    client: &mut ProtoConn,
    interface: &str,
    code: u32,
) {
    let _ = client.try_pump(display, state, 8);
    let err = client
        .conn
        .protocol_error()
        .expect("expected protocol error");
    assert_eq!(err.object_interface, interface);
    assert_eq!(err.code, code);
}

fn expect_destroyed_protocol_error(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    client: &mut ProtoConn,
    code: u32,
    message_substr: &str,
) {
    let _ = client.try_pump(display, state, 8);
    let err = client
        .conn
        .protocol_error()
        .expect("expected protocol error");
    assert_eq!(err.code, code);
    assert!(
        err.object_interface == "xdg_toplevel_drag_v1" || err.object_interface.is_empty(),
        "unexpected object interface: {}",
        err.object_interface
    );
    assert!(
        err.message.is_empty() || err.message.contains(message_substr),
        "unexpected error message: {}",
        err.message
    );
}

fn insets_for(state: &KylverState, id: WindowId) -> kylver_ssd::SsdInsets {
    crate::ssd_input::floating_window_ssd_insets(
        state,
        id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    )
}

fn tag_rule_store(tag: &str, floating: bool, centered: bool) -> WindowRuleStore {
    let rule = WindowRule {
        filename: "drag-tag.toml".to_owned(),
        path: PathBuf::from("drag-tag.toml"),
        layer: RuleSourceLayer::User,
        config: WindowRuleConfig {
            rule: RuleMeta {
                id: "drag-tag".to_owned(),
                label: String::new(),
                enabled: true,
                priority: 10,
            },
            matcher: WindowRuleMatch {
                tag: Some(MatchPattern::Exact(tag.to_owned())),
                ..WindowRuleMatch::default()
            },
            placement: Some(PlacementRuleSection {
                floating: Some(floating),
                centered: Some(centered),
                workspace: None,
                output: None,
                initial_size: None,
            }),
            transparency: None,
            hdr: None,
        },
    };
    WindowRuleStore::in_memory(vec![rule])
}

#[test]
fn global_advertised_to_regular_and_sandboxed_clients_and_manager_destroy_keeps_drag() {
    let (mut display, mut state) = test_state("kylver-drag-global", Size::new(1280, 720));
    let mut regular = ProtoConn::connect(&mut display, &mut state, ClientState::default());
    assert_eq!(regular.data.drag_mgr_version, Some(1));

    let sandbox_data = ClientState::sandboxed(SecurityContext {
        sandbox_engine: Some("flatpak".to_owned()),
        app_id: Some("org.example.Sandbox".to_owned()),
        instance_id: Some("inst-1".to_owned()),
        creator_client_id: regular.server.id(),
    });
    let sandboxed = ProtoConn::connect(&mut display, &mut state, sandbox_data);
    assert_eq!(sandboxed.data.drag_mgr_version, Some(1));

    let (origin, origin_id, _buf1) = regular.map_window(&mut display, &mut state, (400, 300));
    let (drag_win, drag_id, _buf2) = regular.map_window(&mut display, &mut state, (300, 200));
    state.dispatch(Action::FocusWindow { id: origin_id });
    settle(&mut state);
    let qh = regular.handle();
    let source = regular
        .data
        .ddm
        .as_ref()
        .expect("ddm")
        .create_data_source(&qh, ());
    let mgr = regular.data.drag_mgr.take().expect("drag_mgr");
    let drag = mgr.get_xdg_toplevel_drag(&source, &qh, ());
    mgr.destroy();
    drag.attach(&drag_win.top, 40, 15);
    regular.pump(&mut display, &mut state);

    regular.data.last_press_serial = None;
    let origin_rect = state
        .core
        .window(origin_id)
        .expect("origin")
        .desired_pose
        .rect;
    state.apply_pointer_motion(
        (
            f64::from(origin_rect.x + 80.0),
            f64::from(origin_rect.y + 80.0),
        )
            .into(),
        10,
    );
    state.apply_pointer_button(0x110, ButtonState::Pressed, 11);
    regular.pump(&mut display, &mut state);
    let serial = regular.data.last_press_serial.expect("serial");
    regular.data.data_device.as_ref().expect("dd").start_drag(
        Some(&source),
        &origin.surface,
        None,
        serial,
    );
    regular.pump(&mut display, &mut state);
    assert!(state.toplevel_drag.is_dragged_window(drag_id));
    state.apply_pointer_button(0x110, ButtonState::Released, 20);
    regular.pump(&mut display, &mut state);
    drag.destroy();
    source.destroy();
    regular.pump(&mut display, &mut state);
    assert!(!state.toplevel_drag.has_active_drag());
}

#[test]
fn preattached_mapped_window_offset_multimonitor_and_tag_override_on_drop() {
    let (mut display, mut state) = test_state("kylver-drag-multi", Size::new(1280, 720));
    add_second_output(&mut state);
    let out1 = state.primary_output().expect("out1").id;
    let out2 = state
        .outputs
        .iter()
        .find(|o| o.id != out1)
        .expect("out2")
        .id;
    state.set_rules_store(tag_rule_store("sticky-tiled", false, false));

    let mut client = ProtoConn::connect(&mut display, &mut state, ClientState::default());
    let (origin, origin_id, _buf1) = client.map_window(&mut display, &mut state, (400, 300));
    let (drag_win, drag_id, _buf2) = client.map_window(&mut display, &mut state, (300, 200));
    drag_win.xdg.set_window_geometry(20, 15, 260, 170);
    drag_win.surface.commit();
    client.pump(&mut display, &mut state);
    state.dispatch(Action::FocusWindow { id: origin_id });
    settle(&mut state);

    let before_drag_rect = state.core.window(drag_id).expect("drag").desired_pose.rect;
    client.data.last_press_serial = None;
    let origin_rect = state
        .core
        .window(origin_id)
        .expect("origin")
        .desired_pose
        .rect;
    state.apply_pointer_motion(
        (
            f64::from(origin_rect.x + 100.0),
            f64::from(origin_rect.y + 100.0),
        )
            .into(),
        100,
    );
    state.apply_pointer_button(0x110, ButtonState::Pressed, 101);
    client.pump(&mut display, &mut state);
    let serial = client.data.last_press_serial.expect("serial");
    let qh = client.handle();
    let source = client
        .data
        .ddm
        .as_ref()
        .expect("ddm")
        .create_data_source(&qh, ());
    let drag = client
        .data
        .drag_mgr
        .as_ref()
        .expect("mgr")
        .get_xdg_toplevel_drag(&source, &qh, ());
    drag.attach(&drag_win.top, 80, 25);
    client.pump(&mut display, &mut state);
    assert_eq!(
        state.core.window(drag_id).expect("drag").desired_pose.rect,
        before_drag_rect,
        "attaching before start_drag must not move window early"
    );

    client.data.data_device.as_ref().expect("dd").start_drag(
        Some(&source),
        &origin.surface,
        None,
        serial,
    );
    client.pump(&mut display, &mut state);

    assert!(state.dnd_active);
    assert!(state.toplevel_drag.is_dragged_window(drag_id));
    assert!(state.core.window(drag_id).expect("drag").floating);
    assert_eq!(
        state
            .core
            .window(drag_id)
            .expect("drag")
            .desired_pose
            .z_index,
        1000
    );

    // Straddling the seam between out1 (0..1280) and DP-2 (1280..2560) enters both outputs.
    state.apply_pointer_motion((1290.0, 200.0).into(), 110);
    client.pump(&mut display, &mut state);
    let straddle_entered = client
        .data
        .entered_surfaces
        .get(&drag_win.surface.id())
        .cloned()
        .unwrap_or_default();
    assert_eq!(straddle_entered.len(), 2);

    // Move fully across the seam onto DP-2 (1280..2560).
    state.apply_pointer_motion((1500.0, 200.0).into(), 120);
    client.pump(&mut display, &mut state);
    let insets = insets_for(&state, drag_id);
    let dragged_rect = state.core.window(drag_id).expect("drag").desired_pose.rect;
    assert!((dragged_rect.x - (1500.0 - 80.0 - insets.left)).abs() < 0.5);
    assert!((dragged_rect.y - (200.0 - 25.0 - insets.top)).abs() < 0.5);
    assert_eq!(state.core.window(drag_id).expect("drag").output, out2);
    assert_eq!(state.core.focused_output(), out1);

    let entered = client
        .data
        .entered_surfaces
        .get(&drag_win.surface.id())
        .cloned()
        .unwrap_or_default();
    assert_eq!(entered.len(), 1);

    // Verify geometry offset relative to xdg_surface.set_window_geometry.
    let (hit_target, hit_origin, hit_id) = state
        .surface_under_point_with_window((1500.0, 200.0).into())
        .expect("hit dragged window");
    assert_eq!(hit_id, Some(drag_id));
    assert!(matches!(hit_target, crate::focus::FocusTarget::Wayland(_)));
    assert!((hit_origin.x - (1500.0 - 80.0 - 20.0)).abs() < 1.0);
    assert!((hit_origin.y - (200.0 - 25.0 - 15.0)).abs() < 1.0);

    state.apply_pointer_button(0x110, ButtonState::Released, 140);
    client.pump(&mut display, &mut state);

    assert!(!state.dnd_active);
    assert!(!state.toplevel_drag.has_active_drag());
    let landed = state.core.window(drag_id).expect("landed");
    assert!(landed.floating);
    assert_eq!(landed.output, out2);
    assert_ne!(landed.desired_pose.z_index, 1000);
    assert_eq!(
        state.window_placement_source(drag_id),
        PlacementSource::UserOverride
    );

    let landed_rect = landed.desired_pose.rect;
    client
        .data
        .tag_mgr
        .as_ref()
        .expect("tag_mgr")
        .set_toplevel_tag(&drag_win.top, "sticky-tiled".to_owned());
    client.pump(&mut display, &mut state);
    assert!(
        state.core.window(drag_id).expect("still floating").floating,
        "dropped toplevel must preserve UserOverride against tag rules"
    );
    assert_eq!(
        state
            .core
            .window(drag_id)
            .expect("still positioned")
            .desired_pose
            .rect,
        landed_rect
    );

    drag.destroy();
    source.destroy();
    client.pump(&mut display, &mut state);
}

#[test]
fn tear_off_unmapped_toplevel_mid_drag_tracks_pointer_and_skips_auto_center() {
    let (mut display, mut state) = test_state("kylver-drag-tearoff", Size::new(1280, 720));
    state.set_rules_store(tag_rule_store("centered-tab", true, true));
    let mut client = ProtoConn::connect(&mut display, &mut state, ClientState::default());
    let (origin, origin_id, _buf1) = client.map_window(&mut display, &mut state, (400, 300));
    state.dispatch(Action::FocusWindow { id: origin_id });
    settle(&mut state);
    let origin_rect = state
        .core
        .window(origin_id)
        .expect("origin")
        .desired_pose
        .rect;

    let (source, drag) = press_and_start_drag(
        &mut display,
        &mut state,
        &mut client,
        &origin.surface,
        (
            f64::from(origin_rect.x + 80.0),
            f64::from(origin_rect.y + 80.0),
        ),
        200,
    );
    state.apply_pointer_motion((600.0, 250.0).into(), 210);
    let tab_win = client.create_unmapped_window();
    client
        .data
        .tag_mgr
        .as_ref()
        .expect("tag_mgr")
        .set_toplevel_tag(&tab_win.top, "centered-tab".to_owned());
    drag.attach(&tab_win.top, 50, 15);
    client.pump(&mut display, &mut state);
    assert!(state.dnd_active);
    assert!(state.toplevel_drag.has_active_drag());
    assert!(state.toplevel_drag.active_dragged_window_id().is_none());

    let before: HashSet<WindowId> = state.windows.keys().copied().collect();
    tab_win.surface.commit();
    client.pump(&mut display, &mut state);
    let qh = client.handle();
    let (pool, _buf) = client
        .data
        .globals
        .buffer(&qh, c"kylver-tearoff-tab", (320, 220));
    pool.destroy();
    tab_win.attach(&_buf);
    client.pump(&mut display, &mut state);

    let tab_id = state
        .windows
        .keys()
        .copied()
        .find(|id| !before.contains(id))
        .expect("tab mapped");
    assert_eq!(state.toplevel_drag.active_dragged_window_id(), Some(tab_id));
    let insets = insets_for(&state, tab_id);
    let rect = state.core.window(tab_id).expect("tab").desired_pose.rect;
    assert!((rect.x - (600.0 - 50.0 - insets.left)).abs() < 0.5);
    assert!((rect.y - (250.0 - 15.0 - insets.top)).abs() < 0.5);

    state.apply_pointer_motion((700.0, 300.0).into(), 220);
    let rect2 = state.core.window(tab_id).expect("tab").desired_pose.rect;
    assert!((rect2.x - (700.0 - 50.0 - insets.left)).abs() < 0.5);
    assert!((rect2.y - (300.0 - 15.0 - insets.top)).abs() < 0.5);

    state.apply_pointer_button(0x110, ButtonState::Released, 230);
    client.pump(&mut display, &mut state);
    assert!(!state.dnd_active);
    assert!(!state.toplevel_drag.has_active_drag());
    assert_eq!(state.core.focused_window(), Some(tab_id));
    drag.destroy();
    source.destroy();
    client.pump(&mut display, &mut state);
}

#[test]
fn attached_window_excluded_from_dnd_target_and_target_absorbs_toplevel() {
    let (mut display, mut state) = test_state("kylver-drag-target", Size::new(1280, 720));
    let mut client_a = ProtoConn::connect(&mut display, &mut state, ClientState::default());
    let mut client_b = ProtoConn::connect(&mut display, &mut state, ClientState::default());
    client_b.data.auto_accept_mime = Some("text/plain".to_owned());
    client_b.data.auto_accept_action = Some(DndAction::Move);

    let (origin, origin_id, _buf1) = client_a.map_window(&mut display, &mut state, (300, 200));
    let (_target, target_id, _buf2) = client_b.map_window(&mut display, &mut state, (400, 300));
    for (id, rect) in [
        (origin_id, Rect::new(40.0, 50.0, 300.0, 200.0)),
        (target_id, Rect::new(500.0, 50.0, 400.0, 300.0)),
    ] {
        state.dispatch(Action::ToggleFloating { id });
        state.dispatch(Action::SetFloatingRect { id, rect });
    }
    state.dispatch(Action::FocusWindow { id: origin_id });
    settle(&mut state);

    let (source, drag) = press_and_start_drag(
        &mut display,
        &mut state,
        &mut client_a,
        &origin.surface,
        (120.0, 120.0),
        300,
    );
    let (tab_win, tab_id, _buf3) = client_a.map_window(&mut display, &mut state, (250, 180));
    drag.attach(&tab_win.top, 60, 20);
    pump_pair(&mut client_a, &mut client_b, &mut display, &mut state);
    assert_eq!(state.toplevel_drag.active_dragged_window_id(), Some(tab_id));

    state.apply_pointer_motion((650.0, 200.0).into(), 320);
    pump_pair(&mut client_a, &mut client_b, &mut display, &mut state);
    assert!(
        client_b.data.dnd_enter_count >= 1,
        "target window underneath attached dragged window must receive DnD enter"
    );

    state.apply_pointer_button(0x110, ButtonState::Released, 330);
    pump_pair(&mut client_a, &mut client_b, &mut display, &mut state);
    assert_eq!(client_b.data.drop_count, 1);
    assert_eq!(client_a.data.drop_performed_count, 1);

    tab_win.top.destroy();
    tab_win.xdg.destroy();
    tab_win.surface.destroy();
    if let Some(offer) = client_b.data.offers.pop() {
        offer.finish();
    }
    drag.destroy();
    source.destroy();
    pump_pair(&mut client_a, &mut client_b, &mut display, &mut state);
    assert!(!state.dnd_active);
    assert!(!state.toplevel_drag.has_active_drag());
    assert!(state.core.window(tab_id).is_none());
    assert!(state.core.window(target_id).is_some());
}

#[test]
fn unmap_auto_detaches_and_allows_reattach_on_same_drag() {
    let (mut display, mut state) = test_state("kylver-drag-unmap", Size::new(1280, 720));
    let mut client = ProtoConn::connect(&mut display, &mut state, ClientState::default());
    let (origin, origin_id, _buf1) = client.map_window(&mut display, &mut state, (300, 200));
    state.dispatch(Action::FocusWindow { id: origin_id });
    settle(&mut state);
    let origin_rect = state
        .core
        .window(origin_id)
        .expect("origin")
        .desired_pose
        .rect;
    let (source, drag) = press_and_start_drag(
        &mut display,
        &mut state,
        &mut client,
        &origin.surface,
        (
            f64::from(origin_rect.x + 80.0),
            f64::from(origin_rect.y + 80.0),
        ),
        400,
    );
    let (tab1, tab1_id, _buf2) = client.map_window(&mut display, &mut state, (240, 160));
    drag.attach(&tab1.top, 40, 10);
    client.pump(&mut display, &mut state);
    assert_eq!(
        state.toplevel_drag.active_dragged_window_id(),
        Some(tab1_id)
    );

    // Null buffer unmaps tab1 and automatically detaches it from the active drag.
    tab1.surface.attach(None, 0, 0);
    tab1.surface.commit();
    client.pump(&mut display, &mut state);
    assert!(state.core.window(tab1_id).is_none());
    assert!(state.toplevel_drag.active_dragged_window_id().is_none());

    let (tab2, tab2_id, _buf3) = client.map_window(&mut display, &mut state, (260, 180));
    drag.attach(&tab2.top, 30, 12);
    client.pump(&mut display, &mut state);
    assert!(client.conn.protocol_error().is_none());
    assert_eq!(
        state.toplevel_drag.active_dragged_window_id(),
        Some(tab2_id)
    );

    state.apply_pointer_button(0x110, ButtonState::Released, 430);
    client.pump(&mut display, &mut state);
    drag.destroy();
    source.destroy();
    client.pump(&mut display, &mut state);
}

#[test]
fn protocol_error_duplicate_drag_source_and_selection_cross_use() {
    let (mut display, mut state) = test_state("kylver-drag-err-src", Size::new(1280, 720));
    let mut c1 = ProtoConn::connect(&mut display, &mut state, ClientState::default());
    let qh1 = c1.handle();
    let src1 = c1
        .data
        .ddm
        .as_ref()
        .expect("ddm")
        .create_data_source(&qh1, ());
    let _d1 = c1
        .data
        .drag_mgr
        .as_ref()
        .expect("mgr")
        .get_xdg_toplevel_drag(&src1, &qh1, ());
    let _d2 = c1
        .data
        .drag_mgr
        .as_ref()
        .expect("mgr")
        .get_xdg_toplevel_drag(&src1, &qh1, ());
    expect_protocol_error(
        &mut display,
        &mut state,
        &mut c1,
        "xdg_toplevel_drag_manager_v1",
        0,
    );

    let mut c2 = ProtoConn::connect(&mut display, &mut state, ClientState::default());
    let qh2 = c2.handle();
    let src2 = c2
        .data
        .ddm
        .as_ref()
        .expect("ddm")
        .create_data_source(&qh2, ());
    let _d = c2
        .data
        .drag_mgr
        .as_ref()
        .expect("mgr")
        .get_xdg_toplevel_drag(&src2, &qh2, ());
    c2.data
        .data_device
        .as_ref()
        .expect("dd")
        .set_selection(Some(&src2), 1);
    expect_protocol_error(
        &mut display,
        &mut state,
        &mut c2,
        "xdg_toplevel_drag_manager_v1",
        0,
    );

    let mut c3 = ProtoConn::connect(&mut display, &mut state, ClientState::default());
    let (_w3, w3_id, _b3) = c3.map_window(&mut display, &mut state, (300, 200));
    state.dispatch(Action::FocusWindow { id: w3_id });
    settle(&mut state);
    let qh3 = c3.handle();
    let src3 = c3
        .data
        .ddm
        .as_ref()
        .expect("ddm")
        .create_data_source(&qh3, ());
    c3.data
        .data_device
        .as_ref()
        .expect("dd")
        .set_selection(Some(&src3), 2);
    c3.pump(&mut display, &mut state);
    let _d3 = c3
        .data
        .drag_mgr
        .as_ref()
        .expect("mgr")
        .get_xdg_toplevel_drag(&src3, &qh3, ());
    expect_protocol_error(
        &mut display,
        &mut state,
        &mut c3,
        "xdg_toplevel_drag_manager_v1",
        0,
    );

    let mut c4 = ProtoConn::connect(&mut display, &mut state, ClientState::default());
    let (origin, origin_id, _b4) = c4.map_window(&mut display, &mut state, (300, 200));
    state.dispatch(Action::FocusWindow { id: origin_id });
    settle(&mut state);
    let origin_rect = state
        .core
        .window(origin_id)
        .expect("origin")
        .desired_pose
        .rect;
    c4.data.last_press_serial = None;
    state.apply_pointer_motion(
        (
            f64::from(origin_rect.x + 60.0),
            f64::from(origin_rect.y + 60.0),
        )
            .into(),
        500,
    );
    state.apply_pointer_button(0x110, ButtonState::Pressed, 501);
    c4.pump(&mut display, &mut state);
    let serial = c4.data.last_press_serial.expect("serial");
    let qh4 = c4.handle();
    let src4 = c4
        .data
        .ddm
        .as_ref()
        .expect("ddm")
        .create_data_source(&qh4, ());
    c4.data.data_device.as_ref().expect("dd").start_drag(
        Some(&src4),
        &origin.surface,
        None,
        serial,
    );
    c4.pump(&mut display, &mut state);
    let _d4 = c4
        .data
        .drag_mgr
        .as_ref()
        .expect("mgr")
        .get_xdg_toplevel_drag(&src4, &qh4, ());
    expect_protocol_error(
        &mut display,
        &mut state,
        &mut c4,
        "xdg_toplevel_drag_manager_v1",
        0,
    );
}

#[test]
fn protocol_errors_toplevel_attached_and_ongoing_drag() {
    let (mut display, mut state) = test_state("kylver-drag-err-obj", Size::new(1280, 720));
    let mut c1 = ProtoConn::connect(&mut display, &mut state, ClientState::default());
    let qh1 = c1.handle();
    let src1 = c1
        .data
        .ddm
        .as_ref()
        .expect("ddm")
        .create_data_source(&qh1, ());
    let d1 = c1
        .data
        .drag_mgr
        .as_ref()
        .expect("mgr")
        .get_xdg_toplevel_drag(&src1, &qh1, ());
    let t1 = c1.create_unmapped_window();
    let t2 = c1.create_unmapped_window();
    d1.attach(&t1.top, 0, 0);
    d1.attach(&t2.top, 0, 0);
    expect_protocol_error(&mut display, &mut state, &mut c1, "xdg_toplevel_drag_v1", 0);

    let mut c2 = ProtoConn::connect(&mut display, &mut state, ClientState::default());
    let (origin, origin_id, _b2) = c2.map_window(&mut display, &mut state, (300, 200));
    state.dispatch(Action::FocusWindow { id: origin_id });
    settle(&mut state);
    let origin_rect = state
        .core
        .window(origin_id)
        .expect("origin")
        .desired_pose
        .rect;
    let (_src2, d2) = press_and_start_drag(
        &mut display,
        &mut state,
        &mut c2,
        &origin.surface,
        (
            f64::from(origin_rect.x + 60.0),
            f64::from(origin_rect.y + 60.0),
        ),
        600,
    );
    d2.destroy();
    expect_destroyed_protocol_error(&mut display, &mut state, &mut c2, 1, "ongoing");
    assert!(!state.dnd_active);
    assert!(!state.toplevel_drag.has_active_drag());
}

#[test]
fn cancel_restores_tiled_and_floating_windows_and_handles_lock_overview_and_disconnect() {
    let (mut display, mut state) = test_state("kylver-drag-cancel", Size::new(1280, 720));
    let mut client = ProtoConn::connect(&mut display, &mut state, ClientState::default());
    let (origin, origin_id, _b1) = client.map_window(&mut display, &mut state, (400, 300));
    let (tiled, tiled_id, _b2) = client.map_window(&mut display, &mut state, (300, 200));
    state.dispatch(Action::FocusWindow { id: origin_id });
    settle(&mut state);
    let orig_tiled_rect = state
        .core
        .window(tiled_id)
        .expect("tiled")
        .desired_pose
        .rect;

    let (src1, d1) = press_and_start_drag(
        &mut display,
        &mut state,
        &mut client,
        &origin.surface,
        (100.0, 100.0),
        700,
    );
    d1.attach(&tiled.top, 20, 20);
    client.pump(&mut display, &mut state);
    assert!(state.core.window(tiled_id).expect("tiled").floating);
    state.cancel_dnd(SERIAL_COUNTER.next_serial(), 710);
    client.pump(&mut display, &mut state);
    assert!(!state.core.window(tiled_id).expect("restored").floating);
    assert_eq!(
        state
            .core
            .window(tiled_id)
            .expect("restored")
            .desired_pose
            .rect,
        orig_tiled_rect
    );
    d1.destroy();
    src1.destroy();
    client.pump(&mut display, &mut state);

    // Floating cancel restores original rect.
    let saved_float = Rect::new(220.0, 140.0, 320.0, 220.0);
    state.dispatch(Action::ToggleFloating { id: tiled_id });
    state.dispatch(Action::SetFloatingRect {
        id: tiled_id,
        rect: saved_float,
    });
    settle(&mut state);
    let (src2, d2) = press_and_start_drag(
        &mut display,
        &mut state,
        &mut client,
        &origin.surface,
        (100.0, 100.0),
        720,
    );
    d2.attach(&tiled.top, 20, 20);
    client.pump(&mut display, &mut state);
    state.apply_pointer_motion((900.0, 500.0).into(), 730);
    state.cancel_dnd(SERIAL_COUNTER.next_serial(), 740);
    client.pump(&mut display, &mut state);
    assert_eq!(
        state
            .core
            .window(tiled_id)
            .expect("restored float")
            .desired_pose
            .rect,
        saved_float
    );
    d2.destroy();
    src2.destroy();
    client.pump(&mut display, &mut state);

    // Overview cancels active drag cleanly.
    let (src3, d3) = press_and_start_drag(
        &mut display,
        &mut state,
        &mut client,
        &origin.surface,
        (100.0, 100.0),
        750,
    );
    d3.attach(&tiled.top, 20, 20);
    client.pump(&mut display, &mut state);
    state.dispatch(Action::OpenOverview);
    assert!(!state.dnd_active);
    assert!(!state.toplevel_drag.has_active_drag());
    state.dispatch(Action::CloseOverview {
        mode: kylver_core::CloseOverviewMode::Cancel,
    });
    d3.destroy();
    src3.destroy();
    client.pump(&mut display, &mut state);

    // Session lock cancels drag and blocks start_drag without panicking.
    let (src4, d4) = press_and_start_drag(
        &mut display,
        &mut state,
        &mut client,
        &origin.surface,
        (100.0, 100.0),
        760,
    );
    d4.attach(&tiled.top, 20, 20);
    client.pump(&mut display, &mut state);
    state.dispatch(Action::LockSession);
    state.reset_input_state_for_session_pause();
    assert!(!state.dnd_active);
    assert!(!state.toplevel_drag.has_active_drag());
    d4.destroy();
    src4.destroy();
    client.pump(&mut display, &mut state);

    // Attempt start_drag while locked must not panic.
    let qh = client.handle();
    let src_lock = client
        .data
        .ddm
        .as_ref()
        .expect("ddm")
        .create_data_source(&qh, ());
    client.data.data_device.as_ref().expect("dd").start_drag(
        Some(&src_lock),
        &origin.surface,
        None,
        1,
    );
    client.pump(&mut display, &mut state);
    assert!(!state.dnd_active);
    state.dispatch(Action::SessionUnlocked);
    src_lock.destroy();
    client.pump(&mut display, &mut state);

    // Client disconnect mid-drag cleans up drag and grab state.
    let (_src5, d5) = press_and_start_drag(
        &mut display,
        &mut state,
        &mut client,
        &origin.surface,
        (100.0, 100.0),
        780,
    );
    d5.attach(&tiled.top, 20, 20);
    client.pump(&mut display, &mut state);
    assert!(state.toplevel_drag.has_active_drag());
    let server_client = client.server.clone();
    drop(client);
    server_client.kill(
        &display.handle(),
        smithay::reexports::wayland_server::backend::protocol::ProtocolError {
            code: 0,
            object_id: 1,
            object_interface: "wl_display".to_owned(),
            message: "test disconnect".to_owned(),
        },
    );
    let _ = display.flush_clients();
    let _ = display.dispatch_clients(&mut state);
    let _ = display.flush_clients();
    assert!(!state.dnd_active);
    assert!(!state.toplevel_drag.has_active_drag());
    assert!(!state.pointer.is_grabbed());
}

#[test]
fn destroy_toplevel_or_source_mid_drag_and_redrag_cleanly() {
    let (mut display, mut state) = test_state("kylver-drag-destroy", Size::new(1280, 720));
    let mut client = ProtoConn::connect(&mut display, &mut state, ClientState::default());
    let (origin, origin_id, _b1) = client.map_window(&mut display, &mut state, (300, 200));
    let (tab, tab_id, _b2) = client.map_window(&mut display, &mut state, (240, 180));
    state.dispatch(Action::FocusWindow { id: origin_id });
    settle(&mut state);

    // Pending destroy succeeds cleanly.
    let qh = client.handle();
    let s_pending = client
        .data
        .ddm
        .as_ref()
        .expect("ddm")
        .create_data_source(&qh, ());
    let d_pending = client
        .data
        .drag_mgr
        .as_ref()
        .expect("mgr")
        .get_xdg_toplevel_drag(&s_pending, &qh, ());
    d_pending.attach(&tab.top, 10, 10);
    d_pending.destroy();
    s_pending.destroy();
    client.pump(&mut display, &mut state);
    assert!(!state.toplevel_drag.has_active_drag());

    // Destroy attached toplevel mid-drag.
    let (src1, d1) = press_and_start_drag(
        &mut display,
        &mut state,
        &mut client,
        &origin.surface,
        (100.0, 100.0),
        800,
    );
    d1.attach(&tab.top, 10, 10);
    client.pump(&mut display, &mut state);
    assert_eq!(state.toplevel_drag.active_dragged_window_id(), Some(tab_id));
    tab.top.destroy();
    tab.xdg.destroy();
    tab.surface.destroy();
    client.pump(&mut display, &mut state);
    assert!(state.toplevel_drag.active_dragged_window_id().is_none());
    state.apply_pointer_button(0x110, ButtonState::Released, 810);
    client.pump(&mut display, &mut state);
    d1.destroy();
    src1.destroy();
    client.pump(&mut display, &mut state);

    // Destroy wl_data_source mid-drag settles window and ends drag lifecycle.
    let (tab2, tab2_id, _b3) = client.map_window(&mut display, &mut state, (240, 180));
    let (src2, d2) = press_and_start_drag(
        &mut display,
        &mut state,
        &mut client,
        &origin.surface,
        (100.0, 100.0),
        820,
    );
    d2.attach(&tab2.top, 15, 15);
    client.pump(&mut display, &mut state);
    assert_eq!(
        state.toplevel_drag.active_dragged_window_id(),
        Some(tab2_id)
    );
    src2.destroy();
    client.pump(&mut display, &mut state);
    assert!(!state.toplevel_drag.has_active_drag());
    assert!(!state.dnd_active);
    assert!(!state.pointer.is_grabbed());
    assert_ne!(
        state
            .core
            .window(tab2_id)
            .expect("tab2 settled")
            .desired_pose
            .z_index,
        1000
    );
    d2.destroy();
    state.apply_pointer_button(0x110, ButtonState::Released, 830);
    client.pump(&mut display, &mut state);
    assert!(!state.dnd_active);
    assert!(client.conn.protocol_error().is_none());

    // Re-drag the exact same window cleanly in a brand new drag session.
    let (src3, d3) = press_and_start_drag(
        &mut display,
        &mut state,
        &mut client,
        &origin.surface,
        (100.0, 100.0),
        840,
    );
    d3.attach(&tab2.top, 35, 25);
    client.pump(&mut display, &mut state);
    state.apply_pointer_motion((500.0, 300.0).into(), 850);
    let insets = insets_for(&state, tab2_id);
    let rect = state
        .core
        .window(tab2_id)
        .expect("tab2 redragged")
        .desired_pose
        .rect;
    assert!((rect.x - (500.0 - 35.0 - insets.left)).abs() < 0.5);
    assert!((rect.y - (300.0 - 25.0 - insets.top)).abs() < 0.5);
    state.apply_pointer_button(0x110, ButtonState::Released, 860);
    client.pump(&mut display, &mut state);
    d3.destroy();
    src3.destroy();
    client.pump(&mut display, &mut state);
    assert!(!state.dnd_active);
    assert!(!state.toplevel_drag.has_active_drag());
}

#[test]
fn touch_cancel_and_lock_entry_flush_and_restore_toplevel_drag() {
    use smithay::backend::input::TouchSlot;

    let (mut display, mut state) = test_state("kylver-drag-touch-lock", Size::new(1280, 720));
    let mut client = ProtoConn::connect(&mut display, &mut state, ClientState::default());
    let (origin, origin_id, _b1) = client.map_window(&mut display, &mut state, (300, 200));
    let (tiled, tiled_id, _b2) = client.map_window(&mut display, &mut state, (260, 180));
    state.dispatch(Action::FocusWindow { id: origin_id });
    settle(&mut state);
    assert!(!state.core.window(tiled_id).expect("tiled").floating);
    let origin_rect = state
        .core
        .window(origin_id)
        .expect("origin")
        .desired_pose
        .rect;

    // Touch-initiated drag cancelled via handle_touch_cancel must flush pending_finalize and restore tiled state.
    let slot = TouchSlot::from(Some(1_u32));
    client.data.last_touch_serial = None;
    state.handle_touch_down(
        slot,
        (
            f64::from(origin_rect.x + 60.0),
            f64::from(origin_rect.y + 60.0),
        )
            .into(),
        880,
    );
    state.handle_touch_frame();
    client.pump(&mut display, &mut state);
    let touch_serial = client.data.last_touch_serial.expect("wl_touch.down serial");
    let qh = client.handle();
    let src_touch = client
        .data
        .ddm
        .as_ref()
        .expect("ddm")
        .create_data_source(&qh, ());
    let d_touch = client
        .data
        .drag_mgr
        .as_ref()
        .expect("mgr")
        .get_xdg_toplevel_drag(&src_touch, &qh, ());
    d_touch.attach(&tiled.top, 20, 20);
    client.data.data_device.as_ref().expect("dd").start_drag(
        Some(&src_touch),
        &origin.surface,
        None,
        touch_serial,
    );
    client.pump(&mut display, &mut state);
    assert!(state.toplevel_drag.is_dragged_window(tiled_id));
    assert!(
        state
            .core
            .window(tiled_id)
            .expect("floating during drag")
            .floating
    );

    state.handle_touch_cancel(slot);
    client.pump(&mut display, &mut state);
    assert!(!state.dnd_active);
    assert!(!state.toplevel_drag.has_active_drag());
    assert!(!state.toplevel_drag.has_pending_finalize());
    assert!(!state.touch.is_grabbed());
    assert!(
        !state
            .core
            .window(tiled_id)
            .expect("restored tiled")
            .floating
    );
    d_touch.destroy();
    src_touch.destroy();
    client.pump(&mut display, &mut state);

    // Lock entry without reset_input_state_for_session_pause must flush pending_finalize and clear DRAG_ACTIVE_Z.
    let (src_lock, d_lock) = press_and_start_drag(
        &mut display,
        &mut state,
        &mut client,
        &origin.surface,
        (100.0, 100.0),
        900,
    );
    d_lock.attach(&tiled.top, 20, 20);
    client.pump(&mut display, &mut state);
    assert!(state.toplevel_drag.is_dragged_window(tiled_id));
    assert_eq!(
        state
            .core
            .window(tiled_id)
            .expect("dragged")
            .desired_pose
            .z_index,
        1000
    );

    state.dispatch(Action::LockSession);
    assert!(!state.dnd_active);
    assert!(!state.toplevel_drag.has_active_drag());
    assert!(!state.toplevel_drag.has_pending_finalize());
    assert!(!state.pointer.is_grabbed());
    assert_ne!(
        state
            .core
            .window(tiled_id)
            .expect("settled")
            .desired_pose
            .z_index,
        1000
    );
    d_lock.destroy();
    src_lock.destroy();
    state.apply_pointer_button(0x110, ButtonState::Released, 910);
    client.pump(&mut display, &mut state);
}

#[test]
fn can_start_drag_respects_input_owner_and_overview() {
    use crate::input_capture::InputOwner;
    use crate::toplevel_drag::ToplevelDragState;
    assert!(ToplevelDragState::can_start_drag(
        InputOwner::Compositor,
        false
    ));
    assert!(ToplevelDragState::can_start_drag(
        InputOwner::ShortcutInhibited,
        false
    ));
    assert!(!ToplevelDragState::can_start_drag(
        InputOwner::Compositor,
        true
    ));
    assert!(!ToplevelDragState::can_start_drag(
        InputOwner::PortalInputCapture,
        false
    ));
    assert!(!ToplevelDragState::can_start_drag(
        InputOwner::SessionLocked,
        false
    ));
}

#[test]
fn overlapping_start_drag_is_rejected_and_preserves_active_drag() {
    let (mut display, mut state) = test_state("kylver-drag-overlap", Size::new(1280, 720));
    let mut client = ProtoConn::connect(&mut display, &mut state, ClientState::default());
    let (origin, origin_id, _b1) = client.map_window(&mut display, &mut state, (300, 200));
    let (tab_a, tab_a_id, _b2) = client.map_window(&mut display, &mut state, (260, 180));
    let (tab_b, _tab_b_id, _b3) = client.map_window(&mut display, &mut state, (260, 180));
    state.dispatch(Action::FocusWindow { id: origin_id });
    settle(&mut state);
    let r = state
        .core
        .window(origin_id)
        .expect("origin")
        .desired_pose
        .rect;
    let (src_a, drag_a) = press_and_start_drag(
        &mut display,
        &mut state,
        &mut client,
        &origin.surface,
        (f64::from(r.x + 40.0), f64::from(r.y + 40.0)),
        10,
    );
    drag_a.attach(&tab_a.top, 10, 10);
    client.pump(&mut display, &mut state);
    assert!(state.toplevel_drag.is_dragged_window(tab_a_id));

    let serial = client.data.last_press_serial.expect("press serial");
    let qh = client.handle();
    let src_b = client
        .data
        .ddm
        .as_ref()
        .expect("ddm")
        .create_data_source(&qh, ());
    let drag_b = client
        .data
        .drag_mgr
        .as_ref()
        .expect("mgr")
        .get_xdg_toplevel_drag(&src_b, &qh, ());
    drag_b.attach(&tab_b.top, 10, 10);
    client.data.data_device.as_ref().expect("dd").start_drag(
        Some(&src_b),
        &origin.surface,
        None,
        serial,
    );
    client.pump(&mut display, &mut state);

    assert_eq!(client.data.cancelled_count, 1);
    assert!(state.dnd_active);
    assert!(state.toplevel_drag.is_dragged_window(tab_a_id));

    state.apply_pointer_button(0x110, ButtonState::Released, 20);
    client.pump(&mut display, &mut state);
    assert!(!state.dnd_active);
    assert!(!state.toplevel_drag.has_active_drag());
    drag_b.destroy();
    src_b.destroy();
    drag_a.destroy();
    src_a.destroy();
    client.pump(&mut display, &mut state);
}

#[test]
fn touch_drag_cancel_over_accepting_target_delivers_cancelled_not_drop() {
    use smithay::backend::input::TouchSlot;

    for mode in [
        "cancel_dnd",
        "touch_cancel",
        "without_refocus",
        "source_destroy",
    ] {
        let (mut display, mut state) =
            test_state(&format!("kylver-touch-cancel-{mode}"), Size::new(1280, 720));
        let mut src_client = ProtoConn::connect(&mut display, &mut state, ClientState::default());
        let mut dst_client = ProtoConn::connect(&mut display, &mut state, ClientState::default());
        dst_client.data.auto_accept_mime = Some("text/plain".to_owned());
        dst_client.data.auto_accept_action = Some(DndAction::Move);

        let (origin, origin_id, _b1) = src_client.map_window(&mut display, &mut state, (300, 200));
        let (tab, tab_id, _b2) = src_client.map_window(&mut display, &mut state, (260, 180));
        let (_dst, dst_id, _b3) = dst_client.map_window(&mut display, &mut state, (360, 260));
        pump_pair(&mut src_client, &mut dst_client, &mut display, &mut state);
        state.dispatch(Action::FocusWindow { id: origin_id });
        settle(&mut state);
        let origin_r = state
            .core
            .window(origin_id)
            .expect("origin")
            .desired_pose
            .rect;
        let dst_r = state.core.window(dst_id).expect("dst").desired_pose.rect;
        let slot = TouchSlot::from(Some(2_u32));
        src_client.data.last_touch_serial = None;
        state.handle_touch_down(
            slot,
            (f64::from(origin_r.x + 40.0), f64::from(origin_r.y + 40.0)).into(),
            10,
        );
        state.handle_touch_frame();
        pump_pair(&mut src_client, &mut dst_client, &mut display, &mut state);
        let serial = src_client.data.last_touch_serial.expect("touch serial");
        let qh = src_client.handle();
        let src = src_client
            .data
            .ddm
            .as_ref()
            .expect("ddm")
            .create_data_source(&qh, ());
        src.offer("text/plain".to_owned());
        src.set_actions(DndAction::Move);
        let drag = src_client
            .data
            .drag_mgr
            .as_ref()
            .expect("mgr")
            .get_xdg_toplevel_drag(&src, &qh, ());
        drag.attach(&tab.top, 20, 20);
        src_client
            .data
            .data_device
            .as_ref()
            .expect("dd")
            .start_drag(Some(&src), &origin.surface, None, serial);
        pump_pair(&mut src_client, &mut dst_client, &mut display, &mut state);

        state.handle_touch_motion(
            slot,
            (f64::from(dst_r.x + 80.0), f64::from(dst_r.y + 80.0)).into(),
            20,
        );
        state.handle_touch_frame();
        pump_pair(&mut src_client, &mut dst_client, &mut display, &mut state);
        assert!(dst_client.data.dnd_enter_count >= 1, "{mode}: entered dst");

        match mode {
            "cancel_dnd" => state.cancel_dnd(SERIAL_COUNTER.next_serial(), 30),
            "touch_cancel" => state.handle_touch_cancel(slot),
            "without_refocus" => {
                state.cancel_dnd_without_refocus(SERIAL_COUNTER.next_serial(), 30);
            }
            "source_destroy" => {
                src.destroy();
            }
            _ => unreachable!(),
        }
        pump_pair(&mut src_client, &mut dst_client, &mut display, &mut state);

        assert_eq!(dst_client.data.drop_count, 0, "{mode}: must not emit drop");
        assert_eq!(
            src_client.data.drop_performed_count, 0,
            "{mode}: must not emit dnd_drop_performed"
        );
        if mode != "source_destroy" {
            assert!(
                src_client.data.cancelled_count >= 1,
                "{mode}: must emit cancelled"
            );
        }
        assert!(!state.dnd_active, "{mode}: dnd inactive");
        assert!(
            !state.toplevel_drag.has_pending_finalize(),
            "{mode}: flushed"
        );
        if mode == "source_destroy" {
            assert_ne!(
                state.window_placement_source(tab_id),
                PlacementSource::UserOverride,
                "{mode}: must not stamp UserOverride"
            );
        } else {
            assert!(
                !state.core.window(tab_id).expect("tab").floating,
                "{mode}: tab restored tiled"
            );
        }
        drag.destroy();
        if mode != "source_destroy" {
            src.destroy();
        }
        pump_pair(&mut src_client, &mut dst_client, &mut display, &mut state);
    }
}

#[test]
fn origin_destroy_during_touch_drag_cancels_and_flushes_attached_window() {
    use smithay::backend::input::TouchSlot;

    let (mut display, mut state) = test_state("kylver-drag-origin-destroy", Size::new(1280, 720));
    let mut client = ProtoConn::connect(&mut display, &mut state, ClientState::default());
    let (origin, origin_id, _b1) = client.map_window(&mut display, &mut state, (300, 200));
    let (tab, tab_id, _b2) = client.map_window(&mut display, &mut state, (260, 180));
    state.dispatch(Action::FocusWindow { id: origin_id });
    settle(&mut state);
    let r = state
        .core
        .window(origin_id)
        .expect("origin")
        .desired_pose
        .rect;
    let slot = TouchSlot::from(Some(3_u32));
    state.handle_touch_down(
        slot,
        (f64::from(r.x + 40.0), f64::from(r.y + 40.0)).into(),
        10,
    );
    state.handle_touch_frame();
    client.pump(&mut display, &mut state);
    let serial = client.data.last_touch_serial.expect("touch serial");
    let qh = client.handle();
    let src = client
        .data
        .ddm
        .as_ref()
        .expect("ddm")
        .create_data_source(&qh, ());
    let drag = client
        .data
        .drag_mgr
        .as_ref()
        .expect("mgr")
        .get_xdg_toplevel_drag(&src, &qh, ());
    drag.attach(&tab.top, 20, 20);
    client.data.data_device.as_ref().expect("dd").start_drag(
        Some(&src),
        &origin.surface,
        None,
        serial,
    );
    client.pump(&mut display, &mut state);
    assert!(state.toplevel_drag.is_dragged_window(tab_id));
    assert_eq!(
        state.core.window(tab_id).expect("tab").desired_pose.z_index,
        1000
    );

    origin.top.destroy();
    origin.xdg.destroy();
    origin.surface.destroy();
    client.pump(&mut display, &mut state);

    assert!(!state.dnd_active);
    assert!(!state.toplevel_drag.has_active_drag());
    assert!(!state.toplevel_drag.has_pending_finalize());
    assert!(!state.core.window(tab_id).expect("tab").floating);
    assert_ne!(
        state.core.window(tab_id).expect("tab").desired_pose.z_index,
        1000
    );
    assert_ne!(
        state.window_placement_source(tab_id),
        PlacementSource::UserOverride
    );
    drag.destroy();
    src.destroy();
    client.pump(&mut display, &mut state);
}

#[test]
fn maximized_floating_cancel_preserves_pre_maximize_rect_and_hotkey_refresh_excludes_dragged() {
    let (mut display, mut state) = test_state("kylver-drag-max-pre-rect", Size::new(1280, 720));
    add_second_output(&mut state);
    let mut client = ProtoConn::connect(&mut display, &mut state, ClientState::default());
    let (origin, origin_id, _b1) = client.map_window(&mut display, &mut state, (300, 200));
    let (tab, tab_id, _b2) = client.map_window(&mut display, &mut state, (260, 180));
    state.dispatch(Action::FocusWindow { id: origin_id });
    let orig_rect = Rect::new(100.0, 120.0, 420.0, 320.0);
    state.dispatch(Action::SetFloatingRect {
        id: tab_id,
        rect: orig_rect,
    });
    state.dispatch(Action::SetMaximized {
        id: tab_id,
        maximized: true,
    });
    settle(&mut state);

    let r = state.core.window(tab_id).expect("tab").desired_pose.rect;
    let (src, drag) = press_and_start_drag(
        &mut display,
        &mut state,
        &mut client,
        &tab.surface,
        (f64::from(r.x + 60.0), f64::from(r.y + 60.0)),
        10,
    );
    drag.attach(&tab.top, 20, 20);
    client.pump(&mut display, &mut state);
    state.apply_pointer_motion((300.0, 260.0).into(), 20);
    client.pump(&mut display, &mut state);
    let enters_before = client.data.dnd_enter_count;
    state.refresh_pointer_focus(25);
    client.pump(&mut display, &mut state);
    assert_eq!(
        client.data.dnd_enter_count, enters_before,
        "refresh_pointer_focus must exclude active dragged window"
    );

    state.cancel_dnd(SERIAL_COUNTER.next_serial(), 30);
    client.pump(&mut display, &mut state);
    let restored = state.core.window(tab_id).expect("restored");
    assert!(restored.maximized);
    assert_eq!(restored.pre_maximize_floating_rect, Some(orig_rect));
    state.dispatch(Action::SetMaximized {
        id: tab_id,
        maximized: false,
    });
    assert_eq!(
        state.core.window(tab_id).expect("unmax").floating_rect,
        Some(orig_rect)
    );
    drag.destroy();
    src.destroy();
    state.apply_pointer_button(0x110, ButtonState::Released, 40);
    client.pump(&mut display, &mut state);

    // Cross-output drag reconciles state.focused so it never points at Output 2 while Output 1 stays focused.
    let second_out = state
        .core
        .outputs()
        .keys()
        .copied()
        .find(|&id| id != state.core.focused_output())
        .expect("second output");
    state.dispatch(Action::FocusWindow { id: tab_id });
    assert_eq!(state.core.focused_window(), Some(tab_id));
    state.dispatch(Action::UpdateDraggedFloatingWindow {
        id: tab_id,
        rect: Rect::new(1400.0, 100.0, 420.0, 320.0),
        target_output: Some(second_out),
    });
    let focused_after = state.core.focused_window();
    assert_ne!(focused_after, Some(tab_id));
    if let Some(fid) = focused_after {
        assert_eq!(
            state.core.window(fid).expect("focused").output,
            state.core.focused_output()
        );
    }

    // Fullscreen and stashed windows are ignored on drag attach and settle.
    state.dispatch(Action::SetFullscreen {
        id: tab_id,
        fullscreen: true,
    });
    state.record_window_placement(tab_id, PlacementSource::Default, None);
    let (src_fs, drag_fs) = press_and_start_drag(
        &mut display,
        &mut state,
        &mut client,
        &origin.surface,
        (100.0, 100.0),
        100,
    );
    drag_fs.attach(&tab.top, 10, 10);
    client.pump(&mut display, &mut state);
    assert!(!state.toplevel_drag.is_dragged_window(tab_id));
    state.apply_pointer_button(0x110, ButtonState::Released, 110);
    client.pump(&mut display, &mut state);
    assert_ne!(
        state.window_placement_source(tab_id),
        PlacementSource::UserOverride
    );
    drag_fs.destroy();
    src_fs.destroy();
    client.pump(&mut display, &mut state);
}

#[test]
fn pre_commit_drag_attach_discards_pending_session_restore() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (mut display, mut state) = test_state("kylver-drag-vs-restore", Size::new(1280, 720));
    state.set_session_store_dir(tmp.path().join("sessions"));
    let mut client = ProtoConn::connect(&mut display, &mut state, ClientState::default());
    let qh = client.handle();
    let mgr = client.data.session_mgr.clone().expect("session mgr");

    let s1 = mgr.get_session(SessionReason::Launch, None, &qh, ());
    let (saved_win, saved_id, _buf1) = client.map_window(&mut display, &mut state, (400, 300));
    let _tl1 = s1.add_toplevel(&saved_win.top, "tab".to_owned(), &qh, ());
    client.pump(&mut display, &mut state);
    let sid = client.data.created_session_ids[0].clone();
    state.dispatch(Action::SetMaximized {
        id: saved_id,
        maximized: true,
    });
    state.dispatch(Action::SetFullscreen {
        id: saved_id,
        fullscreen: true,
    });
    saved_win.top.destroy();
    saved_win.xdg.destroy();
    saved_win.surface.destroy();
    s1.destroy();
    client.pump(&mut display, &mut state);

    let (origin, origin_id, _buf2) = client.map_window(&mut display, &mut state, (400, 300));
    state.dispatch(Action::FocusWindow { id: origin_id });
    settle(&mut state);
    let origin_rect = state
        .core
        .window(origin_id)
        .expect("origin")
        .desired_pose
        .rect;
    let (_source, drag) = press_and_start_drag(
        &mut display,
        &mut state,
        &mut client,
        &origin.surface,
        (
            f64::from(origin_rect.x + 80.0),
            f64::from(origin_rect.y + 80.0),
        ),
        300,
    );

    let s2 = mgr.get_session(SessionReason::Recover, Some(sid), &qh, ());
    let torn_win = client.create_unmapped_window();
    let _tl2 = s2.restore_toplevel(&torn_win.top, "tab".to_owned(), &qh, ());
    drag.attach(&torn_win.top, 40, 10);
    let before: HashSet<WindowId> = state.windows.keys().copied().collect();
    torn_win.surface.commit();
    client.pump(&mut display, &mut state);

    let torn_id = *state
        .windows
        .keys()
        .find(|id| !before.contains(id))
        .expect("torn window registered");
    let win = state.core.window(torn_id).expect("torn win");
    assert_eq!(client.data.restored_toplevel_count, 0);
    assert!(!win.maximized);
    assert!(!win.fullscreen);
    assert_ne!(
        state.window_placement_source(torn_id),
        PlacementSource::SessionRestore
    );
}
