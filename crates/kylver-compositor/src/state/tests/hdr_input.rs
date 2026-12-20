// SPDX-License-Identifier: MIT

use super::pointer_focus::wayland::{
    TestClient, TestWindow, ack_configure, dispatch_event, settle,
};
use super::tablet_delivery::backend::Sample;
use super::*;
use kylver_protocol::wayland::client::{
    kylver_shell_manager_v1::{
        KeyboardInteractivity as ClientKb, KylverShellManagerV1 as ClientShellMgr,
        PanelLayer as ClientLayer, PanelRole as ClientRole,
    },
    kylver_shell_panel_v1::KylverShellPanelV1 as ClientPanel,
};
use wayland_client::{
    Connection, EventQueue,
    protocol::{wl_compositor, wl_pointer, wl_registry, wl_seat, wl_surface, wl_touch},
};
use wayland_protocols::{
    wp::{
        pointer_constraints::zv1::client::{zwp_locked_pointer_v1, zwp_pointer_constraints_v1},
        tablet::zv2::client::{
            zwp_tablet_manager_v2::ZwpTabletManagerV2,
            zwp_tablet_pad_v2::ZwpTabletPadV2,
            zwp_tablet_seat_v2::{self, ZwpTabletSeatV2},
            zwp_tablet_tool_v2::{Event as ToolEvent, ZwpTabletToolV2},
            zwp_tablet_v2::ZwpTabletV2,
        },
    },
    xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
};

use crate::shell_protocol::HDR_POPOVER_PANEL_KEY;

#[derive(Default)]
struct HdrConstraintClient {
    compositor: Option<wl_compositor::WlCompositor>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    constraints: Option<zwp_pointer_constraints_v1::ZwpPointerConstraintsV1>,
    shell_mgr: Option<ClientShellMgr>,
    pointer: Option<wl_pointer::WlPointer>,
    touch: Option<wl_touch::WlTouch>,
    pointer_buttons: Vec<(u32, wl_pointer::ButtonState)>,
    locked: bool,
    locks: usize,
    unlocks: usize,
    hdr_closes: usize,
}

dispatch_event!(
    HdrConstraintClient,
    wl_registry::WlRegistry,
    |c, p, e, qh| c.bind(p, e, qh)
);
dispatch_event!(
    HdrConstraintClient,
    xdg_surface::XdgSurface,
    |_, s, e, _| ack_configure(s, e)
);
dispatch_event!(
    HdrConstraintClient,
    zwp_locked_pointer_v1::ZwpLockedPointerV1,
    |c, _, e, _| match e {
        zwp_locked_pointer_v1::Event::Locked => {
            c.locked = true;
            c.locks += 1;
        }
        zwp_locked_pointer_v1::Event::Unlocked => {
            c.locked = false;
            c.unlocks += 1;
        }
        _ => {}
    }
);
dispatch_event!(HdrConstraintClient, wl_pointer::WlPointer, |c, _, e, _| {
    if let wl_pointer::Event::Button {
        button,
        state: wayland_client::WEnum::Value(st),
        ..
    } = e
    {
        c.pointer_buttons.push((button, st));
    }
});
dispatch_event!(HdrConstraintClient, ClientShellMgr, |c, _, e, _| {
    if let kylver_protocol::wayland::client::kylver_shell_manager_v1::Event::HdrPopoverCommand {
        action,
        ..
    } = e
        && action == "close"
    {
        c.hdr_closes += 1;
    }
});
wayland_client::delegate_noop!(HdrConstraintClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(HdrConstraintClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(HdrConstraintClient: ignore xdg_wm_base::XdgWmBase);
wayland_client::delegate_noop!(HdrConstraintClient: ignore xdg_toplevel::XdgToplevel);
wayland_client::delegate_noop!(HdrConstraintClient: ignore wl_seat::WlSeat);
wayland_client::delegate_noop!(HdrConstraintClient: ignore wl_touch::WlTouch);
wayland_client::delegate_noop!(HdrConstraintClient: ignore ClientPanel);
wayland_client::delegate_noop!(
    HdrConstraintClient: ignore zwp_pointer_constraints_v1::ZwpPointerConstraintsV1
);

impl HdrConstraintClient {
    fn bind(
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
                "wl_compositor" => self.compositor = Some(reg.bind(name, version.min(6), qh, ())),
                "xdg_wm_base" => self.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
                "wl_seat" => self.seat = Some(reg.bind(name, version.min(7), qh, ())),
                "zwp_pointer_constraints_v1" => {
                    self.constraints = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "kylver_shell_manager_v1" => {
                    self.shell_mgr = Some(reg.bind(name, version.min(7), qh, ()));
                }
                _ => {}
            }
        }
    }
}

#[derive(Default)]
struct SimpleTabletClient {
    compositor: Option<wl_compositor::WlCompositor>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    tablet_manager: Option<ZwpTabletManagerV2>,
    _tablet_seat: Option<ZwpTabletSeatV2>,
    _tablets: Vec<ZwpTabletV2>,
    _tools: Vec<ZwpTabletToolV2>,
    events: Vec<ToolEvent>,
}

dispatch_event!(
    SimpleTabletClient,
    wl_registry::WlRegistry,
    |c, reg, ev, qh| {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            match interface.as_str() {
                "wl_compositor" => c.compositor = Some(reg.bind(name, version.min(6), qh, ())),
                "xdg_wm_base" => c.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
                "wl_seat" => c.seat = Some(reg.bind(name, version.min(7), qh, ())),
                "zwp_tablet_manager_v2" => {
                    c.tablet_manager = Some(reg.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
);
dispatch_event!(SimpleTabletClient, xdg_surface::XdgSurface, |_, s, e, _| {
    ack_configure(s, e)
});
dispatch_event!(
    SimpleTabletClient,
    ZwpTabletSeatV2,
    |c, _, ev, _| match ev {
        zwp_tablet_seat_v2::Event::TabletAdded { id } => c._tablets.push(id),
        zwp_tablet_seat_v2::Event::ToolAdded { id } => c._tools.push(id),
        _ => {}
    },
    [
        zwp_tablet_seat_v2::EVT_TABLET_ADDED_OPCODE => ZwpTabletV2,
        zwp_tablet_seat_v2::EVT_TOOL_ADDED_OPCODE => ZwpTabletToolV2,
        zwp_tablet_seat_v2::EVT_PAD_ADDED_OPCODE => ZwpTabletPadV2,
    ]
);
dispatch_event!(SimpleTabletClient, ZwpTabletToolV2, |c, _, ev, _| c
    .events
    .push(ev));
wayland_client::delegate_noop!(SimpleTabletClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(SimpleTabletClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(SimpleTabletClient: ignore xdg_wm_base::XdgWmBase);
wayland_client::delegate_noop!(SimpleTabletClient: ignore xdg_toplevel::XdgToplevel);
wayland_client::delegate_noop!(SimpleTabletClient: ignore wl_seat::WlSeat);
wayland_client::delegate_noop!(SimpleTabletClient: ignore ZwpTabletManagerV2);
wayland_client::delegate_noop!(SimpleTabletClient: ignore ZwpTabletV2);
wayland_client::delegate_noop!(SimpleTabletClient: ignore ZwpTabletPadV2);

struct TrustedClient {
    conn: Connection,
    queue: EventQueue<HdrConstraintClient>,
    data: HdrConstraintClient,
}

impl TrustedClient {
    fn connect(display: &mut Display<KylverState>, state: &mut KylverState) -> Self {
        let (srv, cli) = UnixStream::pair().expect("pair");
        let _sc = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted client");
        let conn = Connection::from_socket(cli).expect("connect");
        let queue = conn.new_event_queue::<HdrConstraintClient>();
        let data = HdrConstraintClient::default();
        let _reg = conn.display().get_registry(&queue.handle(), ());
        let mut me = Self { conn, queue, data };
        me.pump(display, state);
        me
    }

    fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
        for _ in 0..8 {
            let _ = self.conn.flush();
            display.dispatch_clients(state).expect("dispatch");
            display.flush_clients().expect("flush");
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.queue.dispatch_pending(&mut self.data);
        }
    }
}

fn setup_dual_output_hdr_input() -> (
    Display<KylverState>,
    KylverState,
    TrustedClient,
    TestWindow,
    ClientPanel,
    OutputId,
    OutputId,
) {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-hdr-input-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("state");
    let dp1 = state.primary_output().expect("dp1").id;
    let dp2 = state.add_output(OutputSummary {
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
    let mut client = TrustedClient::connect(&mut display, &mut state);
    let qh = client.queue.handle();
    let seat = client.data.seat.as_ref().expect("seat").clone();
    client.data.pointer = Some(seat.get_pointer(&qh, ()));
    client.data.touch = Some(seat.get_touch(&qh, ()));
    let window = TestWindow::new(
        client.data.compositor.as_ref().expect("comp"),
        client.data.wm_base.as_ref().expect("wm"),
        &qh,
    );
    for _ in 0..2 {
        window.surface.commit();
        client.pump(&mut display, &mut state);
    }
    let panel_surf = client
        .data
        .compositor
        .as_ref()
        .expect("comp")
        .create_surface(&qh, ());
    let hdr_panel = client
        .data
        .shell_mgr
        .as_ref()
        .expect("shell mgr")
        .create_panel(
            &panel_surf,
            None,
            ClientRole::Panel,
            ClientLayer::Overlay,
            HDR_POPOVER_PANEL_KEY.to_owned(),
            &qh,
            (),
        );
    hdr_panel.set_geometry(0, 0, 1280, 720);
    hdr_panel.set_keyboard_interactivity(ClientKb::Exclusive);
    client.pump(&mut display, &mut state);
    settle(&mut state);
    (display, state, client, window, hdr_panel, dp1, dp2)
}

#[test]
fn can_activate_pointer_constraint_blocks_exclusive_overlay_and_relocks_with_zero_motion() {
    let (mut display, mut state, mut client, window, hdr_panel, _dp1, _dp2) =
        setup_dual_output_hdr_input();
    state.apply_pointer_motion((200.0, 200.0).into(), 10);
    let qh = client.queue.handle();

    // 1. new_constraint() refuses to activate a Oneshot lock while hdr-popover is visible.
    hdr_panel.set_visible(1);
    client.pump(&mut display, &mut state);
    assert!(!state.can_activate_pointer_constraint());
    let blocked_lock = client
        .data
        .constraints
        .as_ref()
        .expect("constraints")
        .lock_pointer(
            &window.surface,
            client.data.pointer.as_ref().expect("pointer"),
            None,
            zwp_pointer_constraints_v1::Lifetime::Oneshot,
            &qh,
            (),
        );
    client.pump(&mut display, &mut state);
    assert!(!state.is_pointer_locked() && !client.data.locked);
    blocked_lock.destroy();
    hdr_panel.set_visible(0);
    client.pump(&mut display, &mut state);

    // 2. Persistent lock activates when unobstructed and deactivates when hdr-popover opens.
    let locked_ptr = client
        .data
        .constraints
        .as_ref()
        .expect("constraints")
        .lock_pointer(
            &window.surface,
            client.data.pointer.as_ref().expect("pointer"),
            None,
            zwp_pointer_constraints_v1::Lifetime::Persistent,
            &qh,
            (),
        );
    client.pump(&mut display, &mut state);
    assert!(state.can_activate_pointer_constraint());
    assert!(state.is_pointer_locked() && client.data.locked);

    hdr_panel.set_visible(1);
    client.pump(&mut display, &mut state);
    assert!(!state.can_activate_pointer_constraint());
    assert!(!state.is_pointer_locked() && !client.data.locked);

    // 3. Keyboard dismiss with zero pointer motion re-locks Persistent via refresh_pointer_focus().
    let locks_before = client.data.locks;
    hdr_panel.set_visible(0);
    client.pump(&mut display, &mut state);
    assert!(state.is_pointer_locked() && client.data.locks > locks_before);

    // 4. Real ClickGrab press on hdr-popover -> set_visible(0) -> release re-locks Persistent
    //    without manually clearing `last_pointer_surface_local`.
    hdr_panel.set_visible(1);
    client.pump(&mut display, &mut state);
    assert!(!state.is_pointer_locked());
    state.apply_pointer_button(0x110, ButtonState::Pressed, 30);
    assert!(state.pointer.is_grabbed());
    let locks_before_release = client.data.locks;
    hdr_panel.set_visible(0);
    client.pump(&mut display, &mut state);
    assert!(
        !state.is_pointer_locked(),
        "must wait for ClickGrab release before re-locking"
    );
    state.apply_pointer_button(0x110, ButtonState::Released, 35);
    client.pump(&mut display, &mut state);
    assert!(
        state.is_pointer_locked() && client.data.locks > locks_before_release,
        "ClickGrab release must re-lock Lifetime::Persistent via sync_pointer_focus_if_changed"
    );
    drop(locked_ptr);
}

#[test]
fn topmost_exclusive_hdr_popover_outside_dismiss_pointer_touch_tablet_and_guards() {
    let (mut display, mut state, mut client, _window, hdr_panel, dp1, dp2) =
        setup_dual_output_hdr_input();
    let mut tab_client: TestClient<SimpleTabletClient> =
        TestClient::new(&display, SimpleTabletClient::default());
    tab_client.pump(&mut display, &mut state, 8);
    let t_qh = tab_client.handle();
    let tab_seat = tab_client.data.seat.as_ref().expect("seat").clone();
    let tab_mgr = tab_client
        .data
        .tablet_manager
        .as_ref()
        .expect("tab mgr")
        .clone();
    tab_client.data._tablet_seat = Some(tab_mgr.get_tablet_seat(&tab_seat, &t_qh, ()));
    let tab_win = TestWindow::new(
        tab_client.data.compositor.as_ref().expect("comp"),
        tab_client.data.wm_base.as_ref().expect("wm"),
        &t_qh,
    );
    for _ in 0..2 {
        tab_win.surface.commit();
        tab_client.pump(&mut display, &mut state, 8);
    }
    let tab_wid = *state.core.window_order().last().expect("tablet window");
    state.dispatch(Action::MoveWindowToOutput {
        window: tab_wid,
        output: dp2,
    });
    state.dispatch(Action::FocusOutput { id: dp1 });
    settle(&mut state);

    hdr_panel.set_visible(1);
    client.pump(&mut display, &mut state);
    assert!(state.shell.exclusive_keyboard_surface().is_some());

    use smithay::wayland::xwayland_keyboard_grab::XWaylandKeyboardGrabHandler;
    let tab_server_wl = state
        .windows
        .get(&tab_wid)
        .and_then(ManagedWindow::wl_surface)
        .expect("tab wl");
    assert!(state.keyboard_focus_for_xsurface(&tab_server_wl).is_none());
    assert_eq!(
        crate::ssd_input::hit_test_windows_ssd(&state, 1500.0, 100.0),
        None
    );

    // 1. Cross-monitor pointer press on DP-2 dismisses hdr-popover and suppresses release.
    state.pointer_location = (1500.0, 200.0).into();
    let closes_before = client.data.hdr_closes;
    state.apply_pointer_button(0x110, ButtonState::Pressed, 10);
    client.pump(&mut display, &mut state);
    assert!(client.data.hdr_closes > closes_before);
    assert!(state.suppressed_pointer_buttons.contains(&0x110));
    assert!(client.data.pointer_buttons.is_empty());

    state.dispatch(Action::OpenOverview);
    state.apply_pointer_button(0x110, ButtonState::Released, 11);
    assert!(!state.suppressed_pointer_buttons.contains(&0x110));
    state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });
    state.suppressed_pointer_buttons.insert(0x111);
    state.reset_input_state_for_session_pause();
    assert!(state.suppressed_pointer_buttons.is_empty());

    // 2. Touch down on empty DP-2 wallpaper (hit == None) dismisses hdr-popover.
    state.dispatch(Action::FocusOutput { id: dp1 });
    let closes_before = client.data.hdr_closes;
    state.handle_touch_down(TouchSlot::from(Some(0)), (2500.0, 700.0).into(), 20);
    client.pump(&mut display, &mut state);
    assert!(client.data.hdr_closes > closes_before);

    // 3. Tablet tip down on DP-2 tablet window dismisses without leaking Down, Motion, or Up.
    state
        .device_mapped_outputs
        .insert("wacom0".to_owned(), "DP-2".to_owned());
    let tab_rect = state.visual_pose(tab_wid).expect("tab rect").rect;
    let tx = f64::from(tab_rect.x + tab_rect.width * 0.5);
    let ty = f64::from(tab_rect.y + tab_rect.height * 0.5);
    let local_tx = tx - 1280.0;
    tab_client.data.events.clear();
    let closes_before = client.data.hdr_closes;
    Sample::at(local_tx, ty, 30_000).proximity(&mut state, ProximityState::In);
    tab_client.pump(&mut display, &mut state, 6);
    tab_client.data.events.clear();
    Sample::at(local_tx, ty, 31_000).tip(&mut state, TabletToolTipState::Down);
    assert!(state.suppressed_tablet_tip);
    Sample::at(local_tx, ty, 32_000).tip(&mut state, TabletToolTipState::Up);
    assert!(!state.suppressed_tablet_tip);
    client.pump(&mut display, &mut state);
    tab_client.pump(&mut display, &mut state, 6);
    assert!(client.data.hdr_closes > closes_before);
    assert!(
        !tab_client.data.events.iter().any(|ev| matches!(
            ev,
            ToolEvent::Down { .. } | ToolEvent::Motion { .. } | ToolEvent::Up
        )),
        "suppressed stylus tip Down/Up must not leak Down, Motion, or Up"
    );

    // 4. Stylus barrel press on DP-2 dismisses and tracks suppressed_tablet_buttons.
    let closes_before = client.data.hdr_closes;
    state.pointer_location = (tx, ty).into();
    Sample::at(local_tx, ty, 40_000).side_button(
        &mut state,
        TabletToolTipState::Up,
        ButtonState::Pressed,
    );
    client.pump(&mut display, &mut state);
    assert!(client.data.hdr_closes > closes_before);
    assert!(state.suppressed_tablet_buttons.contains(&0x14b));
    Sample::at(local_tx, ty, 41_000).side_button(
        &mut state,
        TabletToolTipState::Up,
        ButtonState::Released,
    );
    assert!(!state.suppressed_tablet_buttons.contains(&0x14b));

    state.suppressed_tablet_buttons.insert(0x14c);
    state.suppressed_tablet_tip = true;
    Sample::at(local_tx, ty, 42_000).proximity(&mut state, ProximityState::Out);
    assert!(state.suppressed_tablet_buttons.is_empty());
    assert!(!state.suppressed_tablet_tip);

    // 5. Higher-tier capture-overlay above hdr-popover prevents hdr-popover outside-dismiss.
    let qh = client.queue.handle();
    let cap_surf = client
        .data
        .compositor
        .as_ref()
        .expect("comp")
        .create_surface(&qh, ());
    let cap_overlay = client
        .data
        .shell_mgr
        .as_ref()
        .expect("shell mgr")
        .create_panel(
            &cap_surf,
            None,
            ClientRole::Modal,
            ClientLayer::Overlay,
            crate::capture::CAPTURE_OVERLAY_PANEL_KEY.to_owned(),
            &qh,
            (),
        );
    cap_overlay.set_geometry(0, 0, 1280, 720);
    cap_overlay.set_keyboard_interactivity(ClientKb::Exclusive);
    cap_overlay.set_visible(1);
    client.pump(&mut display, &mut state);
    let closes_before = client.data.hdr_closes;
    state.pointer_location = (1500.0, 200.0).into();
    state.apply_pointer_button(0x110, ButtonState::Pressed, 50);
    state.apply_pointer_button(0x110, ButtonState::Released, 51);
    client.pump(&mut display, &mut state);
    assert_eq!(
        client.data.hdr_closes, closes_before,
        "hdr-popover must not intercept clicks when capture-overlay is topmost exclusive"
    );

    cap_overlay.set_visible(0);
    hdr_panel.set_visible(0);
    client.pump(&mut display, &mut state);
}
