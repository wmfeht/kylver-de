// SPDX-License-Identifier: MIT

use super::*;

use kylver_protocol::ipc::CompositorSnapshot;
use kylver_tokens::{InputConfig, InputConfigStore, KeyboardConfig};

#[derive(Default)]
struct V5ShellClient {
    advertised_version: Option<u32>,
    manager: Option<ClientManager>,
    snapshots: Vec<CompositorSnapshot>,
}

delegate_dispatch!(V5ShellClient: [wl_registry::WlRegistry: ()] => TestDispatch);

impl HandleEvent<wl_registry::WlRegistry> for V5ShellClient {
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
            self.manager = Some(registry.bind::<ClientManager, _, _>(name, version.min(5), qh, ()));
        }
    }
}

delegate_dispatch!(V5ShellClient: [ClientManager: ()] => TestDispatch);

impl HandleEvent<ClientManager> for V5ShellClient {
    fn handle(
        &mut self,
        event: ClientManagerEvent,
        (): &(),
        _: (&ClientManager, &QueueHandle<Self>),
    ) {
        match event {
            ClientManagerEvent::StateSnapshot { json_payload } => {
                if let Ok(snap) = serde_json::from_str::<CompositorSnapshot>(&json_payload) {
                    self.snapshots.push(snap);
                }
            }
            ClientManagerEvent::StateSnapshotFd { memfd, byte_size } => {
                if let Ok(json_payload) = super::read_shell_reply_memfd(memfd, byte_size)
                    && let Ok(snap) = serde_json::from_str::<CompositorSnapshot>(&json_payload)
                {
                    self.snapshots.push(snap);
                }
            }
            _ => {}
        }
    }
}

#[test]
fn manager_v5_keyboard_layout_switching_and_snapshot_broadcast() {
    let mut display = Display::<KylverState>::new().expect("create display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-v5-kbd-test".to_owned(),
        kylver_core::Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    state.headless_mode = true;
    state.set_input_store(InputConfigStore::in_memory(InputConfig {
        keyboard: KeyboardConfig {
            layout: "us,de,fr".to_owned(),
            ..KeyboardConfig::default()
        },
        ..InputConfig::default()
    }));

    let (srv, cli) = UnixStream::pair().expect("socket pair");
    let _handle = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell");
    let conn = Connection::from_socket(cli).expect("connect shell");
    let mut queue = conn.new_event_queue::<V5ShellClient>();
    let qh = queue.handle();
    let mut client = V5ShellClient::default();
    let _reg = conn.display().get_registry(&qh, ());

    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    assert_eq!(client.advertised_version, Some(16));
    let mgr = client.manager.clone().expect("v5 manager bound");

    let initial = client.snapshots.last().expect("initial snapshot");
    assert_eq!(initial.input.keyboard.active_index, 0);
    assert_eq!(initial.input.keyboard.active_short_code, "US");
    assert_eq!(initial.input.keyboard.layouts.len(), 3);

    let mut f = Fixture {
        display: &mut display,
        state: &mut state,
        conn: &conn,
        queue: &mut queue,
        client: &mut client,
    };

    switch_layouts(&mut f, &mgr);
}

fn switch_layouts(f: &mut Fixture<'_, V5ShellClient>, mgr: &ClientManager) {
    // 1. v5 switch_keyboard_layout(+1) cycles to index 1 ("DE").
    mgr.switch_keyboard_layout(1);
    f.pump();
    assert_eq!(f.state.xkb_runtime.active_layout_index(), 1);
    let after_next = f.client.snapshots.last().expect("snapshot after +1");
    assert_eq!(after_next.input.keyboard.active_index, 1);
    assert_eq!(after_next.input.keyboard.active_short_code, "DE");

    // 2. v5 set_keyboard_layout_index(2) activates index 2 ("FR").
    mgr.set_keyboard_layout_index(2);
    f.pump();
    assert_eq!(f.state.xkb_runtime.active_layout_index(), 2);
    let after_set = f.client.snapshots.last().expect("snapshot after set(2)");
    assert_eq!(after_set.input.keyboard.active_index, 2);
    assert_eq!(after_set.input.keyboard.active_short_code, "FR");

    // 3. v5 switch_keyboard_layout(-1) works even while session is locked.
    f.state.dispatch(kylver_core::Action::LockSession);
    assert!(f.state.core.is_locked());
    mgr.switch_keyboard_layout(-1);
    f.pump();
    assert_eq!(f.state.xkb_runtime.active_layout_index(), 1);
    let after_locked_prev = f.client.snapshots.last().expect("snapshot after locked -1");
    assert_eq!(after_locked_prev.input.keyboard.active_index, 1);
    assert_eq!(after_locked_prev.input.keyboard.active_short_code, "DE");
}
