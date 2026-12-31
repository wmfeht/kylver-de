// SPDX-License-Identifier: MIT

use super::*;

#[derive(Default)]
struct ShellProtocolTestClient {
    advertised_manager_version: Option<u32>,
    manager: Option<ClientManager>,
    snapshots: Vec<String>,
    theme_updates: usize,
}

delegate_dispatch!(ShellProtocolTestClient: [wl_registry::WlRegistry: ()] => TestDispatch);

impl HandleEvent<wl_registry::WlRegistry> for ShellProtocolTestClient {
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
            && interface == "kylver_shell_manager_v1"
        {
            self.advertised_manager_version = Some(version);
            self.manager = Some(registry.bind::<ClientManager, _, _>(name, version.min(2), qh, ()));
        }
    }
}

delegate_dispatch!(ShellProtocolTestClient: [ClientManager: ()] => TestDispatch);

impl HandleEvent<ClientManager> for ShellProtocolTestClient {
    fn handle(
        &mut self,
        event: ClientManagerEvent,
        (): &(),
        _: (&ClientManager, &QueueHandle<Self>),
    ) {
        match event {
            ClientManagerEvent::StateSnapshot { json_payload } => {
                self.snapshots.push(json_payload);
            }
            ClientManagerEvent::StateSnapshotFd { memfd, byte_size } => {
                let payload = super::read_shell_reply_memfd(memfd, byte_size)
                    .expect("read state_snapshot_fd");
                self.snapshots.push(payload);
            }
            ClientManagerEvent::ThemeChanged { .. } | ClientManagerEvent::ThemeChangedFd { .. } => {
                self.theme_updates += 1;
            }
            _ => {}
        }
    }
}

#[test]
fn manager_v2_quit_session_dispatches_action_quit_and_populates_snapshot_telemetry() {
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-shell-v2-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    state.sync_shell_supervisor_telemetry(
        ShellOwnershipMode::CompositorOwned,
        SupervisorStatus::Running { pid: 9999 },
        2,
    );
    state.xwayland_restart_count = 1;

    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    let _server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted client");

    let conn = Connection::from_socket(client_sock).expect("connect client");
    let mut queue = conn.new_event_queue::<ShellProtocolTestClient>();
    let qh = queue.handle();
    let mut client = ShellProtocolTestClient::default();
    let _registry = conn.display().get_registry(&qh, ());

    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );

    assert_eq!(client.advertised_manager_version, Some(21));
    let manager = client
        .manager
        .clone()
        .expect("trusted client must bind kylver_shell_manager_v1");
    assert!(
        !client.snapshots.is_empty(),
        "initial bind must deliver a state_snapshot"
    );
    assert!(
        client.theme_updates >= 1,
        "initial bind must deliver theme_changed"
    );

    let snap: CompositorSnapshot =
        serde_json::from_str(&client.snapshots[0]).expect("parse CompositorSnapshot");
    assert_eq!(
        snap.shell_ownership_mode.as_deref(),
        Some("compositor-owned")
    );
    assert_eq!(snap.shell_supervisor_state.as_deref(), Some("running"));
    assert_eq!(snap.shell_restart_count, Some(2));
    assert_eq!(snap.xwayland_restart_count, Some(1));

    assert!(!state.should_quit);
    manager.quit_session();
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    assert!(
        state.should_quit,
        "kylver_shell_manager_v1.quit_session must dispatch Action::Quit"
    );
}

#[test]
fn reconnecting_trusted_shell_prunes_dead_manager_and_receives_fresh_snapshot_and_theme() {
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-shell-reconnect-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    // 1. Connect first trusted shell and observe initial snapshot + theme.

    connect_first_shell(&mut display, &mut state);

    // Dispatch disconnect of first shell.
    display
        .dispatch_clients(&mut state)
        .expect("dispatch disconnect");
    assert!(!state.shell.is_connected());

    // 2. Connect second trusted shell (simulating `systemctl --user restart kylver-shell.service`).
    let (server_sock2, client_sock2) = UnixStream::pair().expect("socket pair 2");
    let _server_client2 = display
        .handle()
        .insert_client(
            server_sock2,
            Arc::new(ClientState::trusted_external_shell(202)),
        )
        .expect("insert trusted client 2");

    let conn2 = Connection::from_socket(client_sock2).expect("connect client 2");
    let mut queue2 = conn2.new_event_queue::<ShellProtocolTestClient>();
    let qh2 = queue2.handle();
    let mut client2 = ShellProtocolTestClient::default();
    let _registry2 = conn2.display().get_registry(&qh2, ());

    pump(
        (&mut display, &mut state),
        (&conn2, &mut queue2, &mut client2),
        4,
    );
    assert!(client2.manager.is_some());
    assert_eq!(
        client2.snapshots.len(),
        1,
        "reconnected shell must immediately receive a fresh state_snapshot"
    );
    assert_eq!(
        client2.theme_updates, 1,
        "reconnected shell must immediately receive theme_changed"
    );
    assert!(state.shell.is_connected());
}

#[test]
fn untrusted_client_cannot_see_kylver_shell_manager_global() {
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-shell-untrusted-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    let _server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert untrusted client");

    let conn = Connection::from_socket(client_sock).expect("connect untrusted client");
    let mut queue = conn.new_event_queue::<ShellProtocolTestClient>();
    let qh = queue.handle();
    let mut client = ShellProtocolTestClient::default();
    let _registry = conn.display().get_registry(&qh, ());

    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    assert_eq!(client.advertised_manager_version, None);
    assert!(client.manager.is_none());
}

#[test]
fn spawn_trusted_shell_with_args_passes_extra_env_without_clobbering_wayland_socket() {
    if !Path::new("/bin/sh").exists() {
        return;
    }
    let dir = TempDir::new().expect("create tempdir");
    let out_file = dir.path().join("env.txt");
    let script = format!(
        "printf 'DESKTOP=%s\\nSOCK=%s\\nWL=%s\\nNV=%s\\n' \"$XDG_CURRENT_DESKTOP\" \"$KYLVER_SOCKET\" \"$WAYLAND_SOCKET\" \"${{__GL_4718a5-unset}}\" > '{}'",
        out_file.display()
    );

    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let extra_env = vec![
        ("XDG_CURRENT_DESKTOP".to_owned(), "kylver".to_owned()),
        (
            "KYLVER_SOCKET".to_owned(),
            "/run/user/1000/kylver-wayland-1.sock".to_owned(),
        ),
        ("WAYLAND_SOCKET".to_owned(), "999999".to_owned()),
        ("__GL_4718a5".to_owned(), "0".to_owned()),
    ];

    let (_client, mut child) = spawn_trusted_shell_with_args(
        &display.handle(),
        Some(Path::new("/bin/sh")),
        &["-c", &script],
        "wayland-env-test",
        &extra_env,
    )
    .expect("spawn trusted shell helper");

    let status = child.wait().expect("wait helper");
    assert!(status.success(), "helper script failed: {status}");

    let contents = fs::read_to_string(&out_file).expect("read dumped env");
    for expected in [
        "DESKTOP=kylver\n",
        "SOCK=/run/user/1000/kylver-wayland-1.sock\n",
        "NV=unset\n",
    ] {
        assert!(
            contents.contains(expected),
            "missing {expected:?} in: {contents}"
        );
    }
    assert!(
        !contents.contains("WL=999999\n"),
        "extra_env must never overwrite pre-authenticated WAYLAND_SOCKET: {contents}"
    );
}

fn connect_first_shell(display: &mut Display<KylverState>, state: &mut KylverState) {
    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair 1");
    let _server_client = display
        .handle()
        .insert_client(
            server_sock,
            Arc::new(ClientState::trusted_external_shell(101)),
        )
        .expect("insert trusted client 1");

    let conn = Connection::from_socket(client_sock).expect("connect client 1");
    let mut queue = conn.new_event_queue::<ShellProtocolTestClient>();
    let qh = queue.handle();
    let mut client1 = ShellProtocolTestClient::default();
    let _registry = conn.display().get_registry(&qh, ());

    pump((display, state), (&conn, &mut queue, &mut client1), 4);
    assert!(client1.manager.is_some());
    assert_eq!(client1.snapshots.len(), 1);
    assert_eq!(client1.theme_updates, 1);
    assert!(state.shell.is_connected());
}

#[derive(Default)]
struct V9ShellClient {
    advertised_version: Option<u32>,
    manager: Option<ClientManager>,
}

delegate_dispatch!(V9ShellClient: [wl_registry::WlRegistry: ()] => TestDispatch);

impl HandleEvent<wl_registry::WlRegistry> for V9ShellClient {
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
            && interface == "kylver_shell_manager_v1"
        {
            self.advertised_version = Some(version);
            self.manager = Some(registry.bind::<ClientManager, _, _>(name, version.min(9), qh, ()));
        }
    }
}

delegate_dispatch!(V9ShellClient: [ClientManager: ()] => TestDispatch);

impl HandleEvent<ClientManager> for V9ShellClient {
    fn handle(
        &mut self,
        _event: ClientManagerEvent,
        (): &(),
        _: (&ClientManager, &QueueHandle<Self>),
    ) {
    }
}

#[test]
fn v9_per_output_workspace_and_layout_requests_target_specific_output() {
    use kylver_core::Action;
    use kylver_protocol::ipc::OutputSummary;

    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-shell-v9-test".to_owned(),
        Size::new(1920, 1080),
        false,
        None,
        None,
        None,
    )
    .expect("state");
    let out1 = state.primary_output().expect("primary").id;
    let out2 = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 1920,
        y: 0,
        enabled: true,
        ..OutputSummary::default()
    });
    state.dispatch(Action::SetAvailableLayouts {
        layouts: vec![
            "kylver.master".to_owned(),
            "kylver.dwindle".to_owned(),
            "kylver.scroll".to_owned(),
        ],
        default_layout: "kylver.master".to_owned(),
    });

    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    let _server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted client");
    let conn = Connection::from_socket(client_sock).expect("connect client");
    let mut queue = conn.new_event_queue::<V9ShellClient>();
    let qh = queue.handle();
    let mut client = V9ShellClient::default();
    let _registry = conn.display().get_registry(&qh, ());

    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    assert_eq!(client.advertised_version, Some(21));
    let manager = client.manager.clone().expect("bound v9 manager");
    assert_eq!(wayland_client::Proxy::version(&manager), 9);

    manager.switch_workspace_on_output("DP-2".to_owned(), 3);
    manager.cycle_layout_on_output("DP-2".to_owned());
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        2,
    );
    assert_eq!(state.core.active_workspace_on(out1), 1);
    assert_eq!(state.core.active_workspace_on(out2), 3);
    assert_eq!(state.core.active_layout_id_on(out1), "kylver.master");
    assert_eq!(state.core.active_layout_id_on(out2), "kylver.dwindle");

    manager.set_layout_on_output("DP-2".to_owned(), "scroll".to_owned());
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        2,
    );
    assert_eq!(state.core.active_layout_id_on(out1), "kylver.master");
    assert_eq!(state.core.active_layout_id_on(out2), "kylver.scroll");
}

#[test]
fn observe_panel_requires_one_v12_manager_owning_the_surface() {
    use std::os::{fd::AsFd, unix::net::UnixDatagram};

    use kylver_protocol::wayland::client::kylver_shell_manager_v1::{PanelLayer, PanelRole};
    use wayland_client::Proxy;

    for version in [11, 12] {
        let (_dir, mut display, mut state, ..) = hdr::make_hdr_state("panel-observation");
        let (conn, mut queue, mut client) = hdr::connect_client(&mut display, &mut state, version);
        let qh = queue.handle();
        let surface = client
            .compositor
            .as_ref()
            .expect("compositor")
            .create_surface(&qh, ());
        let panel = client.manager.as_ref().expect("manager").create_panel(
            &surface,
            None,
            PanelRole::Bar,
            PanelLayer::Bar,
            "bar".into(),
            &qh,
            (),
        );
        panel.set_visible(1);
        pump(
            (&mut display, &mut state),
            (&conn, &mut queue, &mut client),
            4,
        );

        let (receiver, reply) = UnixDatagram::pair().expect("reply pair");
        let send = |state: &KylverState| {
            let panel = state.shell.panels().next().expect("panel");
            state.shell.request_panel_observation(panel, reply.as_fd())
        };
        assert_eq!(send(&state), version == 12);
        pump(
            (&mut display, &mut state),
            (&conn, &mut queue, &mut client),
            4,
        );
        if version == 11 {
            assert!(client.observations.is_empty());
            continue;
        }
        let [(id, fd)] = client.observations.try_into().expect("one observation");
        assert_eq!(id, surface.id().protocol_id());
        UnixDatagram::from(fd).send(b"tree").expect("reply");
        receiver.set_nonblocking(true).expect("nonblocking");
        let mut bytes = [0; 8];
        assert_eq!(receiver.recv(&mut bytes).expect("received"), 4);
        assert_eq!(&bytes[..4], b"tree");

        let original = state.shell.managers[0].1.clone();
        let _replacement = hdr::connect_client(&mut display, &mut state, 12);
        assert!(!send(&state));
        state.shell.remove_manager(&original);
        assert!(!send(&state));
    }
}

#[test]
fn explicit_manager_destroy_keeps_existing_panels_live_until_disconnect() {
    use kylver_protocol::wayland::client::kylver_shell_manager_v1::{Edge, PanelLayer, PanelRole};

    let (_dir, mut display, mut state, ..) = hdr::make_hdr_state("manager-destroy-live-panels");
    let (conn, mut queue, mut client) = hdr::connect_client(&mut display, &mut state, 12);
    let qh = queue.handle();
    let surface = client
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&qh, ());
    let manager = client.manager.take().expect("manager");
    let panel = manager.create_panel(
        &surface,
        None,
        PanelRole::Bar,
        PanelLayer::Bar,
        "bar".into(),
        &qh,
        (),
    );
    panel.set_exclusive_zone(Edge::Top, 36);
    panel.set_visible(1);
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    assert_eq!(state.shell.panels().count(), 1);
    let panel_id = state.shell.panels().next().expect("panel").id;
    let output_id = state.core.focused_output();
    assert_eq!(state.core.output(output_id).expect("output").insets.top, 36);

    manager.destroy();
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    assert!(!state.shell.is_connected());
    assert!(state.shell.has_mounted_panels());
    assert_eq!(
        state.shell.panels().count(),
        1,
        "explicit manager.destroy must leave live panels intact"
    );
    assert!(state.shell.panels().any(|p| p.id == panel_id));
    state.sync_shell_exclusive_zone();
    assert_eq!(
        state.core.output(output_id).expect("output").insets.top,
        36,
        "live panel exclusive zone must persist after explicit manager.destroy"
    );

    panel.set_visible(0);
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    assert!(
        !state
            .shell
            .panels()
            .next()
            .expect("panel still alive")
            .visible
    );

    drop(panel);
    drop(surface);
    drop(queue);
    drop(conn);
    display
        .dispatch_clients(&mut state)
        .expect("dispatch disconnect");
    assert_eq!(
        state.shell.panels().count(),
        0,
        "disconnecting the client must prune remaining panels"
    );
}
