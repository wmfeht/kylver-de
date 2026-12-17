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

    assert_eq!(client.advertised_manager_version, Some(6));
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
        "printf 'DESKTOP=%s\\nSOCK=%s\\nWL=%s\\n' \"$XDG_CURRENT_DESKTOP\" \"$KYLVER_SOCKET\" \"$WAYLAND_SOCKET\" > '{}'",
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
    assert!(contents.contains("DESKTOP=kylver\n"), "got: {contents}");
    assert!(
        contents.contains("SOCK=/run/user/1000/kylver-wayland-1.sock\n"),
        "got: {contents}"
    );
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
