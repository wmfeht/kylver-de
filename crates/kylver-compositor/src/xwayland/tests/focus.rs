// SPDX-License-Identifier: MIT

use std::{os::unix::net::UnixStream, sync::Arc};

use kylver_core::{Action, Size};
use smithay::{
    reexports::wayland_server::{Display, protocol::wl_surface::WlSurface},
    utils::SERIAL_COUNTER,
    wayland::selection::SelectionTarget,
};
use wayland_client::{Connection, Proxy};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_source_v1::ExtDataControlSourceV1;

use super::TestApp;
use crate::{
    focus::FocusTarget,
    state::{ClientState, KylverState},
};

struct ClientEvents {
    conn: Connection,
    eq: wayland_client::EventQueue<TestApp>,
    app: TestApp,
}

struct TestClient {
    events: ClientEvents,
    first: WlSurface,
    second: WlSurface,
}

impl TestClient {
    fn connect(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        xwayland: bool,
    ) -> Self {
        let (socket, insertion, connection, compositor, first_surface, second_surface) = if xwayland
        {
            (
                "xw socketpair",
                "insert xw client",
                "xw conn",
                "xw compositor",
                "server xw_s1",
                "server xw_s2",
            )
        } else {
            (
                "wl socketpair",
                "insert wl client",
                "wl conn",
                "wl_compositor",
                "server wl_s1",
                "server wl_s2",
            )
        };
        let (srv, cli) = UnixStream::pair().expect(socket);
        let client = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect(insertion);
        if xwayland {
            state.xwayland_client = Some(client.clone());
        }
        let conn = Connection::from_socket(cli).expect(connection);
        let eq = conn.new_event_queue::<TestApp>();
        let qh = eq.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut events = ClientEvents {
            conn,
            eq,
            app: TestApp::default(),
        };
        events.pump(display, state);
        let app = &mut events.app;
        let comp = app.compositor.as_ref().expect(compositor);
        let s1 = comp.create_surface(&qh, ());
        let s2 = comp.create_surface(&qh, ());
        s1.commit();
        s2.commit();
        if !xwayland {
            let mgr = app.dc_mgr.as_ref().expect("ext_data_control_manager_v1");
            let seat = app.seat.as_ref().expect("wl_seat");
            app.dc_dev = Some(mgr.get_data_device(seat, &qh, ()));
        }
        events.pump(display, state);
        let first = client
            .object_from_protocol_id(&display.handle(), s1.id().protocol_id())
            .expect(first_surface);
        let second = client
            .object_from_protocol_id(&display.handle(), s2.id().protocol_id())
            .expect(second_surface);
        Self {
            events,
            first,
            second,
        }
    }

    fn source(&self) -> ExtDataControlSourceV1 {
        self.events
            .app
            .dc_mgr
            .as_ref()
            .expect("ext_data_control_manager_v1")
            .create_data_source(&self.events.eq.handle(), ())
    }
}

impl ClientEvents {
    fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
        let Self { conn, eq, app } = self;
        for _ in 0..4 {
            let _ = conn.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            let _ = eq.dispatch_pending(app);
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = eq.dispatch_pending(app);
        }
    }
}

fn focus(state: &mut KylverState, surface: &WlSurface) {
    state.keyboard.clone().set_focus(
        state,
        Some(FocusTarget::Wayland(surface.clone())),
        SERIAL_COUNTER.next_serial(),
    );
}

#[test]
fn focus_change_to_xwayland_readvertises_wayland_and_persisted_selections_without_x11_loop() {
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-x11-clipboard-readvertise-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    state.headless_mode = true;
    state.test_record_xwm_readvertisements = true;

    // Client 1: native Wayland app with two surfaces and a data-control device.
    let mut wl = TestClient::connect(&mut display, &mut state, false);
    // Client 2: simulated Xwayland client with two X11 surfaces.
    let xw = TestClient::connect(&mut display, &mut state, true);
    check_copy(&mut display, &mut state, &mut wl);
    check_transfer(&mut state, &xw);
    check_persisted_and_owned(&mut state, &wl, &xw);
    check_clear(&mut display, &mut state, &mut wl, &xw);
    check_lock(&mut state, &wl, &xw);
}

fn check_copy(display: &mut Display<KylverState>, state: &mut KylverState, wl: &mut TestClient) {
    // 1. Focus Wayland window 1, then copy Clipboard + Primary from Wayland app.
    focus(state, &wl.first);
    let clip_src = wl.source();
    clip_src.offer("text/plain;charset=utf-8".to_owned());
    clip_src.offer("UTF8_STRING".to_owned());
    let prim_src = wl.source();
    prim_src.offer("text/plain".to_owned());
    let dc_dev = wl.events.app.dc_dev.as_ref().expect("dc_dev");
    dc_dev.set_selection(Some(&clip_src));
    dc_dev.set_primary_selection(Some(&prim_src));
    wl.events.pump(display, state);
    assert!(state.test_xwm_selection_readvertisements.is_empty());

    // 2. Focus moves to another native Wayland window -> MUST NOT re-advertise to X11.
    focus(state, &wl.second);
    assert!(
        state.test_xwm_selection_readvertisements.is_empty(),
        "Wayland -> Wayland focus change must not re-advertise to X11"
    );
}

fn check_transfer(state: &mut KylverState, xw: &TestClient) {
    // 3. Focus moves to XWayland window 1 -> MUST re-advertise BOTH Clipboard and Primary with
    //    exact MIME types.
    focus(state, &xw.first);
    assert_eq!(
        state.test_xwm_selection_readvertisements,
        vec![
            (
                SelectionTarget::Clipboard,
                vec![
                    "text/plain;charset=utf-8".to_owned(),
                    "UTF8_STRING".to_owned()
                ]
            ),
            (SelectionTarget::Primary, vec!["text/plain".to_owned()]),
        ]
    );
    state.test_xwm_selection_readvertisements.clear();

    // 4. Focus moves between two XWayland windows -> already advertised while XWayland had
    //    focus, so MUST NOT redundantly re-advertise.
    focus(state, &xw.second);
    assert!(
        state.test_xwm_selection_readvertisements.is_empty(),
        "X11 -> X11 focus change must not redundantly re-advertise"
    );
}

fn check_persisted_and_owned(state: &mut KylverState, wl: &TestClient, xw: &TestClient) {
    // 5. Compositor-persisted clipboard published while Wayland focused -> focus moves to
    //    XWayland -> MUST re-advertise persisted Clipboard MIME types.
    focus(state, &wl.first);
    assert!(state.publish_compositor_clipboard(vec![(
        "image/png".to_owned(),
        vec![0x89, b'P', b'N', b'G'],
    )]));
    focus(state, &xw.first);
    assert_eq!(
        state.test_xwm_selection_readvertisements,
        vec![(SelectionTarget::Clipboard, vec!["image/png".to_owned()])]
    );
    state.test_xwm_selection_readvertisements.clear();

    // 6. X11-owned selection (`record_x11_selection`) MUST NOT re-advertise back to X11
    //    (prevents ping-pong loop).
    state
        .xwayland_selection_bridge
        .record_x11_selection(SelectionTarget::Clipboard);
    state
        .xwayland_selection_bridge
        .record_x11_selection(SelectionTarget::Primary);
    focus(state, &wl.first);
    focus(state, &xw.first);
    assert!(
        state.test_xwm_selection_readvertisements.is_empty(),
        "X11-owned selections must never re-advertise back to XWayland"
    );
}

fn check_clear(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    wl: &mut TestClient,
    xw: &TestClient,
) {
    // 7. Cleared selection (`None`) MUST NOT re-advertise on focus move to XWayland.
    focus(state, &wl.first);
    let clip_src2 = wl.source();
    clip_src2.offer("text/plain".to_owned());
    let dc_dev = wl.events.app.dc_dev.clone().expect("dc_dev");
    dc_dev.set_selection(Some(&clip_src2));
    wl.events.pump(display, state);
    dc_dev.set_selection(None);
    dc_dev.set_primary_selection(None);
    wl.events.pump(display, state);
    focus(state, &xw.first);
    assert!(
        state.test_xwm_selection_readvertisements.is_empty(),
        "cleared selection must not re-advertise"
    );
}

fn check_lock(state: &mut KylverState, wl: &TestClient, xw: &TestClient) {
    // 8. Session lock clears bridge and suppresses re-advertisement while locked.
    focus(state, &wl.first);
    assert!(
        state
            .publish_compositor_clipboard(vec![
                ("text/plain".to_owned(), b"before-lock".to_vec(),)
            ])
    );
    state.dispatch(Action::LockSession);
    assert!(
        state
            .xwayland_selection_bridge
            .tracked_mimes(SelectionTarget::Clipboard)
            .is_none()
    );
    focus(state, &xw.first);
    assert!(state.test_xwm_selection_readvertisements.is_empty());
}
