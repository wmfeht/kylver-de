// SPDX-License-Identifier: MIT

use super::*;

use std::collections::HashMap;

use kylver_core::{Action, OutputId, OutputInsets};
use kylver_protocol::{
    ipc::OutputSummary,
    wayland::client::{
        kylver_shell_manager_v1::{
            Edge as ClientEdge, PanelLayer as ClientLayer, PanelRole as ClientRole,
        },
        kylver_shell_panel_v1::{Event as ClientPanelEvent, KylverShellPanelV1 as ClientPanel},
    },
};
use wayland_client::protocol::{wl_compositor, wl_output, wl_surface};

#[derive(Default)]
struct MultiPanelClient {
    compositor: Option<wl_compositor::WlCompositor>,
    manager: Option<ClientManager>,
    outputs: Vec<(u32, wl_output::WlOutput)>,
    output_names: HashMap<u32, String>,
    panel_configures: HashMap<String, Vec<(u32, u32, u32, String)>>,
    closed_panels: Vec<String>,
}

delegate_dispatch!(MultiPanelClient: [wl_registry::WlRegistry: ()] => TestDispatch);

impl HandleEvent<wl_registry::WlRegistry> for MultiPanelClient {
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
                    self.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "kylver_shell_manager_v1" => {
                    self.manager = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "wl_output" => {
                    let out: wl_output::WlOutput = registry.bind(name, version.min(4), qh, name);
                    self.outputs.push((name, out));
                }
                _ => {}
            }
        }
    }
}
wayland_client::delegate_noop!(MultiPanelClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(MultiPanelClient: ignore wl_surface::WlSurface);
delegate_dispatch!(MultiPanelClient: [wl_output::WlOutput: u32] => TestDispatch);

impl HandleEvent<wl_output::WlOutput, u32> for MultiPanelClient {
    fn handle(
        &mut self,
        event: wl_output::Event,
        &global_name: &u32,
        _: (&wl_output::WlOutput, &QueueHandle<Self>),
    ) {
        if let wl_output::Event::Name { name } = event {
            self.output_names.insert(global_name, name);
        }
    }
}
wayland_client::delegate_noop!(MultiPanelClient: ignore ClientManager);
delegate_dispatch!(MultiPanelClient: [ClientPanel: String] => TestDispatch);

impl HandleEvent<ClientPanel, String> for MultiPanelClient {
    fn handle(
        &mut self,
        event: ClientPanelEvent,
        panel_key: &String,
        _: (&ClientPanel, &QueueHandle<Self>),
    ) {
        match event {
            ClientPanelEvent::Configure {
                width,
                height,
                scale_120,
                output_name,
            } => {
                self.panel_configures
                    .entry(panel_key.clone())
                    .or_default()
                    .push((width, height, scale_120, output_name));
            }
            ClientPanelEvent::Closed => {
                self.closed_panels.push(panel_key.clone());
            }
            _ => {}
        }
    }
}

#[test]
fn per_output_panels_receive_real_scale_independent_insets_translated_hits_and_close_on_remove() {
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-multi-panel-test".to_owned(),
        Size::new(1440, 900),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    // Add second output at x=1440 with physical 1920x1080 @ 1.5x (scale_120=180) => 1280x720 logical.
    let out2_id = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 120_000,
        scale_120: 180,
        x: 1440,
        y: 0,
        ..OutputSummary::default()
    });
    assert_eq!(out2_id, OutputId(2));

    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    let _server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell");

    let conn = Connection::from_socket(client_sock).expect("connect shell");
    let mut queue = conn.new_event_queue::<MultiPanelClient>();
    let qh = queue.handle();
    let mut client = MultiPanelClient::default();
    let _registry = conn.display().get_registry(&qh, ());

    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        5,
    );
    assert_eq!(
        client.outputs.len(),
        2,
        "client must see 2 wl_output globals"
    );

    mount_panels(&client, &qh);
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        5,
    );

    check_scale_and_insets(&client, &state, out2_id);
    // Verify panel hit-testing translates by DP-2 logical_rect origin (1440, 0).
    state.pointer_location = (1480.0, 690.0).into();
    let (_, origin) = state
        .shell_panel_under_pointer()
        .expect("pointer at global (1480, 690) must hit dock:DP-2");
    assert_eq!(origin, (1440.0, 672.0).into());

    let mut f = Fixture {
        display: &mut display,
        state: &mut state,
        conn: &conn,
        queue: &mut queue,
        client: &mut client,
    };

    check_reanchoring(&mut f, out2_id);
}

fn check_reanchoring(f: &mut Fixture<'_, MultiPanelClient>, out2_id: OutputId) {
    // Focus DP-2 -> unpinned launcher re-anchors to DP-2 with scale_120=180.
    f.state.dispatch(Action::FocusOutput { id: out2_id });
    pump((f.display, f.state), (f.conn, f.queue, f.client), 5);
    assert_eq!(
        f.client
            .panel_configures
            .get("launcher")
            .and_then(|v| v.last()),
        Some(&(1280, 720, 180, "DP-2".to_owned()))
    );

    // Remove DP-2 -> pinned dock:DP-2 receives `closed`, unpinned launcher re-anchors to kylver-0.
    assert!(f.state.remove_output(out2_id).is_some());
    pump((f.display, f.state), (f.conn, f.queue, f.client), 5);
    assert!(
        f.client.closed_panels.contains(&"dock:DP-2".to_owned()),
        "pinned panel on removed output must receive closed event"
    );
    assert!(
        !f.client.closed_panels.contains(&"launcher".to_owned()),
        "unpinned panel must re-anchor rather than close"
    );
    assert_eq!(
        f.client
            .panel_configures
            .get("launcher")
            .and_then(|v| v.last()),
        Some(&(1440, 900, 120, "kylver-0".to_owned()))
    );
}

fn mount_panels(client: &MultiPanelClient, qh: &QueueHandle<MultiPanelClient>) {
    let wl_out1 = client
        .outputs
        .iter()
        .find(|(id, _)| client.output_names.get(id).map(String::as_str) == Some("kylver-0"))
        .map(|(_, o)| o.clone())
        .expect("wl_output for kylver-0");
    let wl_out2 = client
        .outputs
        .iter()
        .find(|(id, _)| client.output_names.get(id).map(String::as_str) == Some("DP-2"))
        .map(|(_, o)| o.clone())
        .expect("wl_output for DP-2");

    let compositor = client.compositor.clone().expect("compositor");
    let manager = client.manager.clone().expect("shell manager");

    // 1. Create bar pinned to kylver-0 (top exclusive zone 32).
    let s_bar1 = compositor.create_surface(qh, ());
    let p_bar1 = manager.create_panel(
        &s_bar1,
        Some(&wl_out1),
        ClientRole::Bar,
        ClientLayer::Bar,
        "bar:kylver-0".to_owned(),
        qh,
        "bar:kylver-0".to_owned(),
    );
    p_bar1.set_geometry(0, 0, 1440, 32);
    p_bar1.set_exclusive_zone(ClientEdge::Top, 32);
    p_bar1.set_visible(1);

    // 2. Create dock pinned to DP-2 (bottom exclusive zone 48).
    let s_dock2 = compositor.create_surface(qh, ());
    let p_dock2 = manager.create_panel(
        &s_dock2,
        Some(&wl_out2),
        ClientRole::Bar,
        ClientLayer::Bar,
        "dock:DP-2".to_owned(),
        qh,
        "dock:DP-2".to_owned(),
    );
    p_dock2.set_geometry(0, 672, 1280, 48);
    p_dock2.set_exclusive_zone(ClientEdge::Bottom, 48);
    p_dock2.set_visible(1);

    // 3. Create unpinned launcher (`output = None`).
    let s_launcher = compositor.create_surface(qh, ());
    let p_launcher = manager.create_panel(
        &s_launcher,
        None,
        ClientRole::Launcher,
        ClientLayer::Overlay,
        "launcher".to_owned(),
        qh,
        "launcher".to_owned(),
    );
    p_launcher.set_geometry(100, 100, 400, 300);
    p_launcher.set_visible(0);
}

fn check_scale_and_insets(client: &MultiPanelClient, state: &KylverState, out2_id: OutputId) {
    // Verify real scale_120 & logical size delivered to DP-2 panel (180 = 1.5x, NOT 120).
    assert_eq!(
        client
            .panel_configures
            .get("dock:DP-2")
            .and_then(|v| v.last()),
        Some(&(1280, 720, 180, "DP-2".to_owned()))
    );
    assert_eq!(
        client
            .panel_configures
            .get("bar:kylver-0")
            .and_then(|v| v.last()),
        Some(&(1440, 900, 120, "kylver-0".to_owned()))
    );

    // Verify independent per-output exclusive insets in CoreState.
    assert_eq!(
        state.core.output(OutputId(1)).expect("out1").insets,
        OutputInsets::new(32, 0, 0, 0)
    );
    assert_eq!(
        state.core.output(out2_id).expect("out2").insets,
        OutputInsets::new(0, 48, 0, 0)
    );
}

#[test]
fn panel_render_targets_are_sized_in_physical_pixels_at_the_configured_scale() {
    use crate::shell_protocol::panels::physical_panel_size;

    // A 2048x30 logical bar on a 2560-wide panel at 1.25x renders 2560x38 physical pixels.
    assert_eq!(physical_panel_size((2048, 30), 150), (2560, 38));
    // 1.5x on a 3840-wide output: 2560x30 logical.
    assert_eq!(physical_panel_size((2560, 30), 180), (3840, 45));
    // Unscaled and integer scales stay exact; degenerate input still yields a 1x1 target.
    assert_eq!(physical_panel_size((2560, 30), 120), (2560, 30));
    assert_eq!(physical_panel_size((1920, 30), 240), (3840, 60));
    assert_eq!(physical_panel_size((0, 0), 0), (1, 1));
}
