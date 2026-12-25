// SPDX-License-Identifier: MIT

use super::*;
use crate::state::tests::pointer_focus::wayland::dispatch_event;
use kylver_protocol::wayland::client::{
    kylver_shell_manager_v1::{
        KylverShellManagerV1 as ClientShellMgr, PanelLayer as ClientLayer, PanelRole as ClientRole,
    },
    kylver_shell_panel_v1::KylverShellPanelV1 as ClientPanel,
};
use wayland_client::{
    Connection, EventQueue,
    protocol::{wl_compositor, wl_region, wl_registry, wl_surface},
};

#[derive(Default)]
pub(super) struct BarPanelClient {
    pub(super) compositor: Option<wl_compositor::WlCompositor>,
    shell_mgr: Option<ClientShellMgr>,
}

dispatch_event!(BarPanelClient, wl_registry::WlRegistry, |c, reg, ev, qh| {
    if let wl_registry::Event::Global {
        name,
        interface,
        version,
    } = ev
    {
        match interface.as_str() {
            "wl_compositor" => c.compositor = Some(reg.bind(name, version.min(6), qh, ())),
            "kylver_shell_manager_v1" => {
                c.shell_mgr = Some(reg.bind(name, version.min(2), qh, ()));
            }
            _ => {}
        }
    }
});
wayland_client::delegate_noop!(BarPanelClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(BarPanelClient: ignore wl_region::WlRegion);
wayland_client::delegate_noop!(BarPanelClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(BarPanelClient: ignore ClientShellMgr);
wayland_client::delegate_noop!(BarPanelClient: ignore ClientPanel);

pub(super) struct MountedBar {
    pub(super) conn: Connection,
    pub(super) queue: EventQueue<BarPanelClient>,
    pub(super) data: BarPanelClient,
    pub(super) _panel: Option<(wl_surface::WlSurface, ClientPanel)>,
}

impl MountedBar {
    pub(super) fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
        for _ in 0..6 {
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

pub(super) struct PanelSpec<'a> {
    pub(super) layer: ClientLayer,
    pub(super) key: &'a str,
    pub(super) geometry: (i32, i32, u32, u32),
    pub(super) visible: bool,
}

pub(super) fn mount_panel(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    spec: PanelSpec<'_>,
) -> MountedBar {
    let (srv, cli) = UnixStream::pair().expect("pair");
    let _sc = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted client");
    let conn = Connection::from_socket(cli).expect("connect");
    let queue = conn.new_event_queue::<BarPanelClient>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut bar = MountedBar {
        conn,
        queue,
        data: BarPanelClient::default(),
        _panel: None,
    };
    bar.pump(display, state);
    let surface = bar
        .data
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&qh, ());
    let panel = bar
        .data
        .shell_mgr
        .as_ref()
        .expect("shell mgr")
        .create_panel(
            &surface,
            None,
            ClientRole::Bar,
            spec.layer,
            spec.key.to_owned(),
            &qh,
            (),
        );
    panel.set_geometry(
        spec.geometry.0,
        spec.geometry.1,
        spec.geometry.2,
        spec.geometry.3,
    );
    panel.set_visible(u32::from(spec.visible));
    surface.commit();
    bar._panel = Some((surface, panel));
    bar.pump(display, state);
    bar
}

fn mount_top_bar(display: &mut Display<KylverState>, state: &mut KylverState) -> MountedBar {
    mount_panel(
        display,
        state,
        PanelSpec {
            layer: ClientLayer::Bar,
            key: "top-bar",
            geometry: (0, 0, 1280, 32),
            visible: true,
        },
    )
}

#[test]
fn moving_pointer_from_stash_chip_onto_panel_clears_hover() {
    let (mut display, mut state) = test_state("kylver-ov-stash-panel-hover", Size::new(1280, 720));
    let _bar = mount_top_bar(&mut display, &mut state);
    state.dispatch(Action::SetTopInset(32));
    let win = add_window(&mut state, "firefox", "Browser");
    state.dispatch(Action::FocusWindow { id: win });
    state.dispatch(Action::StashFocused);
    state.dispatch(Action::OpenOverview);

    let chip = state
        .overview_stash_control_rect()
        .expect("stash button rect");
    let (cx, cy) = chip_center(chip);
    state.handle_overview_pointer_motion(
        Point::from((f64::from(cx), f64::from(cy))),
        Point::from((0.0, 0.0)),
        10,
    );
    assert!(state.overview_stash_hovered);

    state.decorations_dirty = false;
    state.needs_redraw = false;

    let panel_point = Point::from((f64::from(cx), 16.0));
    assert!(
        state
            .shell_panel_under_point_in_layers(panel_point, 0, 4)
            .is_some(),
        "top bar panel should receive pointer motion"
    );
    state.handle_overview_pointer_motion(panel_point, Point::from((0.0, 16.0 - f64::from(cy))), 20);

    assert!(!state.overview_stash_hovered);
    assert!(state.decorations_dirty);
    assert!(state.needs_redraw);
}
