// SPDX-License-Identifier: MIT

use super::*;

use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface as ServerSurface;
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use kylver_core::Size;
use kylver_protocol::wayland::client::{
    kylver_shell_manager_v1::{
        KylverShellManagerV1 as ClientMgr, PanelLayer as ClientLayer, PanelRole as ClientRole,
    },
    kylver_shell_panel_v1::KylverShellPanelV1 as ClientPanel,
};
use smithay::reexports::wayland_server::Display;
use wayland_client::protocol::{
    wl_compositor::WlCompositor, wl_region::WlRegion, wl_registry, wl_surface,
};
use wayland_client::{Connection, QueueHandle};

#[derive(Default)]
struct InputRegionClient {
    compositor: Option<WlCompositor>,
    manager: Option<ClientMgr>,
}

delegate_dispatch!(InputRegionClient: [wl_registry::WlRegistry: ()] => TestDispatch);

impl HandleEvent<wl_registry::WlRegistry> for InputRegionClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (registry, qh): (&wl_registry::WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    self.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(6), qh, ()));
                }
                "kylver_shell_manager_v1" => {
                    self.manager =
                        Some(registry.bind::<ClientMgr, _, _>(name, version.min(5), qh, ()));
                }
                _ => {}
            }
        }
    }
}
wayland_client::delegate_noop!(InputRegionClient: ignore WlCompositor);
wayland_client::delegate_noop!(InputRegionClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(InputRegionClient: ignore WlRegion);
wayland_client::delegate_noop!(InputRegionClient: ignore ClientMgr);
wayland_client::delegate_noop!(InputRegionClient: ignore ClientPanel);

#[test]
fn shell_panel_hit_testing_honors_wl_surface_input_region() {
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-panel-input-region-test".to_owned(),
        Size::new(1280, 720),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    let _server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell");

    let conn = Connection::from_socket(client_sock).expect("connect shell");
    let mut queue = conn.new_event_queue::<InputRegionClient>();
    let qh = queue.handle();
    let mut client = InputRegionClient::default();
    let _registry = conn.display().get_registry(&qh, ());
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));

    let compositor = client.compositor.clone().expect("wl_compositor");
    let manager = client.manager.clone().expect("kylver_shell_manager_v1");

    let toast_surf = mount_panels(&compositor, &manager, &qh);
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));

    let (bar_server_surf, toast_server_surf, offset_server_surf) = server_surfaces(&state);
    // 1. Before setting an input region (`None`), Wayland default intercepts everywhere.
    state.pointer_location = (500.0, 400.0).into();
    assert_eq!(
        state.shell_panel_under_pointer().map(|(t, _)| t),
        Some(crate::focus::FocusTarget::ShellPanel(
            toast_server_surf.clone()
        ))
    );

    // 2. Empty wl_region makes full-screen notification overlay completely click-through.
    let empty = compositor.create_region(&qh, ());
    toast_surf.set_input_region(Some(&empty));
    toast_surf.commit();
    empty.destroy();
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));

    state.pointer_location = (500.0, 400.0).into();
    assert_eq!(state.shell_panel_under_pointer(), None);
    state.pointer_location = (200.0, 16.0).into();
    assert_eq!(
        state.shell_panel_under_pointer().map(|(t, _)| t),
        Some(crate::focus::FocusTarget::ShellPanel(
            bar_server_surf.clone()
        ))
    );

    // 3. Bounded 2-card toast input region: cards hit toast; gap, bar, desktop, and offset
    //    panel pass straight through the Overlay notification surface.
    let cards = compositor.create_region(&qh, ());
    cards.add(886, 52, 380, 90);
    cards.add(886, 152, 380, 90);
    toast_surf.set_input_region(Some(&cards));
    toast_surf.commit();
    cards.destroy();
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));

    check_cards(&mut state, &toast_server_surf, bar_server_surf);
    check_offset(&mut state, offset_server_surf);
    // 5. Resetting input_region to None restores full-geometry hit-testing.
    toast_surf.set_input_region(None);
    toast_surf.commit();
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));
    state.pointer_location = (500.0, 400.0).into();
    assert_eq!(
        state.shell_panel_under_pointer().map(|(t, _)| t),
        Some(crate::focus::FocusTarget::ShellPanel(toast_server_surf))
    );
}

fn mount_panels(
    compositor: &WlCompositor,
    manager: &ClientMgr,
    qh: &QueueHandle<InputRegionClient>,
) -> wl_surface::WlSurface {
    // Docked top bar `(0, 0, 1280, 32)`.
    let bar_surf = compositor.create_surface(qh, ());
    let bar = manager.create_panel(
        &bar_surf,
        None,
        ClientRole::Bar,
        ClientLayer::Bar,
        "bar:HEADLESS-1".to_owned(),
        qh,
        (),
    );
    bar.set_geometry(0, 0, 1280, 32);
    bar.set_visible(1);

    // Full-screen Overlay notification toast surface `(0, 0, 1280, 720)`.
    let toast_surf = compositor.create_surface(qh, ());
    let toast = manager.create_panel(
        &toast_surf,
        None,
        ClientRole::Notification,
        ClientLayer::Overlay,
        "notifications-toast".to_owned(),
        qh,
        (),
    );
    toast.set_geometry(0, 0, 1280, 720);
    toast.set_visible(1);

    // Offset Top panel `(100, 100, 300, 200)` with a surface-local input region `(20, 30, 100, 50)`
    // corresponding to output-local `(120..220, 130..180)`.
    let offset_surf = compositor.create_surface(qh, ());
    let offset_panel = manager.create_panel(
        &offset_surf,
        None,
        ClientRole::Panel,
        ClientLayer::Top,
        "offset-panel".to_owned(),
        qh,
        (),
    );
    offset_panel.set_geometry(100, 100, 300, 200);
    let offset_region = compositor.create_region(qh, ());
    offset_region.add(20, 30, 100, 50);
    offset_surf.set_input_region(Some(&offset_region));
    offset_surf.commit();
    offset_region.destroy();
    offset_panel.set_visible(1);

    toast_surf
}

fn server_surfaces(state: &KylverState) -> (ServerSurface, ServerSurface, ServerSurface) {
    let bar_server_surf = state
        .shell
        .panels()
        .find(|p| p.panel_key == "bar:HEADLESS-1")
        .expect("bar record")
        .surface
        .clone();
    let toast_server_surf = state
        .shell
        .panels()
        .find(|p| p.panel_key == "notifications-toast")
        .expect("toast record")
        .surface
        .clone();
    let offset_server_surf = state
        .shell
        .panels()
        .find(|p| p.panel_key == "offset-panel")
        .expect("offset-panel record")
        .surface
        .clone();

    (bar_server_surf, toast_server_surf, offset_server_surf)
}

fn check_cards(
    state: &mut KylverState,
    toast_server_surf: &ServerSurface,
    bar_server_surf: ServerSurface,
) {
    // Inside toast card 1 & card 2 -> hits notifications-toast.
    for pt in [
        (886.0, 52.0),
        (1050.0, 95.0),
        (1265.9, 141.9),
        (950.0, 190.0),
    ] {
        state.pointer_location = pt.into();
        assert_eq!(
            state.shell_panel_under_pointer().map(|(t, _)| t),
            Some(crate::focus::FocusTarget::ShellPanel(
                toast_server_surf.clone()
            )),
            "point {pt:?} inside toast card must hit notifications-toast"
        );
    }
    // Gap between toast cards `(y = 142..152)` & desktop outside cards -> passes through!
    for pt in [
        (950.0, 146.0),
        (885.9, 90.0),
        (1266.0, 90.0),
        (500.0, 400.0),
    ] {
        state.pointer_location = pt.into();
        assert_eq!(
            state.shell_panel_under_pointer(),
            None,
            "point {pt:?} outside toast cards must pass through"
        );
    }
    // Bar behind notification overlay remains interactive.
    state.pointer_location = (200.0, 16.0).into();
    assert_eq!(
        state.shell_panel_under_pointer().map(|(t, _)| t),
        Some(crate::focus::FocusTarget::ShellPanel(bar_server_surf))
    );
}

fn check_offset(state: &mut KylverState, offset_server_surf: ServerSurface) {
    // 4. Offset panel translates output-local point to surface-local before checking input_region.
    state.pointer_location = (150.0, 150.0).into();
    assert_eq!(
        state.shell_panel_under_pointer().map(|(t, _)| t),
        Some(crate::focus::FocusTarget::ShellPanel(offset_server_surf)),
        "point inside offset panel's surface-local input region must hit offset-panel"
    );
    state.pointer_location = (110.0, 110.0).into();
    assert_eq!(
        state.shell_panel_under_pointer(),
        None,
        "point inside offset panel geometry but outside its input region must pass through"
    );
}
