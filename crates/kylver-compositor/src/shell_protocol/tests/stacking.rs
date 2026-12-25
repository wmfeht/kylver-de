// SPDX-License-Identifier: MIT

use super::*;

use kylver_core::Size;
use kylver_protocol::wayland::client::{
    kylver_shell_manager_v1::{
        KeyboardInteractivity as ClientKb, KylverShellManagerV1 as ClientMgr,
        PanelLayer as ClientLayer, PanelRole as ClientRole,
    },
    kylver_shell_panel_v1::KylverShellPanelV1 as ClientPanel,
};
use smithay::reexports::wayland_server::Display;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface as ServerSurface;
use wayland_client::{
    Connection, QueueHandle,
    protocol::{wl_compositor::WlCompositor, wl_registry::WlRegistry, wl_surface},
};

#[derive(Default)]
struct StackingClient {
    compositor: Option<WlCompositor>,
    manager: Option<ClientMgr>,
}

delegate_dispatch!(StackingClient: [WlRegistry: ()] => TestDispatch);

impl HandleEvent<WlRegistry> for StackingClient {
    fn handle(
        &mut self,
        event: wayland_client::protocol::wl_registry::Event,
        (): &(),
        (registry, qh): (&WlRegistry, &QueueHandle<Self>),
    ) {
        if let wayland_client::protocol::wl_registry::Event::Global {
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
                        Some(registry.bind::<ClientMgr, _, _>(name, version.min(4), qh, ()));
                }
                _ => {}
            }
        }
    }
}
wayland_client::delegate_noop!(StackingClient: ignore WlCompositor);
wayland_client::delegate_noop!(StackingClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(StackingClient: ignore ClientMgr);
wayland_client::delegate_noop!(StackingClient: ignore ClientPanel);

struct Panels {
    cap_overlay: ClientPanel,
    cap_hud: ClientPanel,
    launcher: ClientPanel,
    modal: ClientPanel,
    popup: ClientPanel,
}

#[test]
fn capture_overlay_stacks_above_launcher_and_modal_regardless_of_creation_order() {
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-capture-stacking-test".to_owned(),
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
    let mut queue = conn.new_event_queue::<StackingClient>();
    let qh = queue.handle();
    let mut client = StackingClient::default();
    let _registry = conn.display().get_registry(&qh, ());
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));

    let compositor = client.compositor.clone().expect("wl_compositor");
    let manager = client.manager.clone().expect("kylver_shell_manager_v1");

    let panels = mount_panels(&compositor, &manager, &qh);
    show_all(&panels);
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));

    assert!(state.capture_blocked(), "legacy modal is unclassified");
    let launcher_server_surf = check_capture_focus(&mut state);
    let Panels {
        cap_overlay,
        modal,
        launcher,
        ..
    } = panels;
    // Closing capture-overlay (and modal) restores keyboard & pointer focus cleanly to launcher.
    modal.set_keyboard_interactivity(ClientKb::None);
    modal.set_visible(0);
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));
    assert!(
        !state.capture_blocked(),
        "legacy capture overlay remains usable"
    );
    cap_overlay.set_keyboard_interactivity(ClientKb::None);
    cap_overlay.set_visible(0);
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));

    assert!(!state.capture_blocked());
    assert_eq!(
        state.shell.exclusive_keyboard_surface(),
        Some(launcher_server_surf.clone()),
        "exclusive keyboard focus must return cleanly to Start Menu after capture closes"
    );
    assert_eq!(
        state.keyboard.current_focus(),
        Some(crate::focus::FocusTarget::ShellPanel(
            launcher_server_surf.clone()
        )),
        "seat keyboard focus must return cleanly to Start Menu after capture closes"
    );
    assert_eq!(
        state.shell_panel_under_pointer().map(|(target, _)| target),
        Some(crate::focus::FocusTarget::ShellPanel(launcher_server_surf)),
        "pointer hit-testing must return to Start Menu after capture closes"
    );

    // Closing Start Menu leaves no stuck exclusive keyboard focus.
    launcher.set_keyboard_interactivity(ClientKb::None);
    launcher.set_visible(0);
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));
    assert_eq!(state.shell.exclusive_keyboard_surface(), None);
    assert_eq!(state.keyboard.current_focus(), None);

    // With only the border left, input passes through to the desktop.
    panels.popup.set_visible(0);
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));
    assert!(state.shell_panel_under_pointer().is_none());
}

fn mount_panels(
    compositor: &WlCompositor,
    manager: &ClientMgr,
    qh: &QueueHandle<StackingClient>,
) -> Panels {
    // Deliberately mount `capture-overlay` and `capture-hud` FIRST so they receive LOWER
    // `PanelId`s than `launcher`, `luau-modal`, and `luau-panel`.
    let cap_overlay_surf = compositor.create_surface(qh, ());
    let cap_overlay = manager.create_panel(
        &cap_overlay_surf,
        None,
        ClientRole::Modal,
        ClientLayer::Overlay,
        crate::capture::CAPTURE_OVERLAY_PANEL_KEY.to_owned(),
        qh,
        (),
    );
    cap_overlay.set_geometry(0, 0, 1280, 720);

    let cap_hud_surf = compositor.create_surface(qh, ());
    let cap_hud = manager.create_panel(
        &cap_hud_surf,
        None,
        ClientRole::Hud,
        ClientLayer::Overlay,
        crate::capture::CAPTURE_HUD_PANEL_KEY.to_owned(),
        qh,
        (),
    );
    cap_hud.set_geometry(0, 0, 1280, 720);

    let launcher_surf = compositor.create_surface(qh, ());
    let launcher = manager.create_panel(
        &launcher_surf,
        None,
        ClientRole::Launcher,
        ClientLayer::Overlay,
        "launcher".to_owned(),
        qh,
        (),
    );
    launcher.set_geometry(0, 0, 1280, 720);

    let modal_surf = compositor.create_surface(qh, ());
    let modal = manager.create_panel(
        &modal_surf,
        None,
        ClientRole::Modal,
        ClientLayer::Overlay,
        "luau-modal".to_owned(),
        qh,
        (),
    );
    modal.set_geometry(0, 0, 1280, 720);

    let popup_surf = compositor.create_surface(qh, ());
    let popup = manager.create_panel(
        &popup_surf,
        None,
        ClientRole::Panel,
        ClientLayer::Top,
        "luau-panel".to_owned(),
        qh,
        (),
    );
    popup.set_geometry(0, 0, 1280, 720);

    Panels {
        cap_overlay,
        cap_hud,
        launcher,
        modal,
        popup,
    }
}

fn show_all(panels: &Panels) {
    let Panels {
        cap_overlay,
        cap_hud,
        launcher,
        modal,
        popup,
    } = panels;
    // Open Start Menu + bar popup + modal + capture-hud + capture-overlay simultaneously.
    launcher.set_keyboard_interactivity(ClientKb::Exclusive);
    launcher.set_visible(1);
    modal.set_keyboard_interactivity(ClientKb::Exclusive);
    modal.set_visible(1);
    popup.set_keyboard_interactivity(ClientKb::OnDemand);
    popup.set_visible(1);
    cap_hud.set_keyboard_interactivity(ClientKb::None);
    cap_hud.set_visible(1);
    cap_overlay.set_keyboard_interactivity(ClientKb::Exclusive);
    cap_overlay.set_visible(1);
}

fn check_capture_focus(state: &mut KylverState) -> ServerSurface {
    let keys_front_to_back: Vec<&str> = state
        .shell
        .visible_panels_front_to_back()
        .into_iter()
        .map(|p| p.panel_key.as_str())
        .collect();
    assert_eq!(
        keys_front_to_back,
        vec![
            crate::capture::CAPTURE_OVERLAY_PANEL_KEY,
            "luau-modal",
            "launcher",
            "luau-panel",
            crate::capture::CAPTURE_HUD_PANEL_KEY,
        ],
        "the selector must lead and the recording border trail foreground panels"
    );

    let cap_overlay_server_surf = state
        .shell
        .panels()
        .find(|p| p.panel_key == crate::capture::CAPTURE_OVERLAY_PANEL_KEY)
        .expect("capture-overlay record")
        .surface
        .clone();
    let launcher_server_surf = state
        .shell
        .panels()
        .find(|p| p.panel_key == "launcher")
        .expect("launcher record")
        .surface
        .clone();

    assert_eq!(
        state.shell.exclusive_keyboard_surface(),
        Some(cap_overlay_server_surf.clone()),
        "capture-overlay must win exclusive_keyboard_surface over higher-ID launcher/modal"
    );
    assert_eq!(
        state.keyboard.current_focus(),
        Some(crate::focus::FocusTarget::ShellPanel(
            cap_overlay_server_surf.clone()
        )),
        "seat keyboard focus must move onto capture-overlay"
    );

    state.pointer_location = (400.0, 300.0).into();
    assert_eq!(
        state.shell_panel_under_pointer().map(|(target, _)| target),
        Some(crate::focus::FocusTarget::ShellPanel(
            cap_overlay_server_surf
        )),
        "pointer hit-testing must hit capture-overlay above launcher and modal"
    );

    launcher_server_surf
}
