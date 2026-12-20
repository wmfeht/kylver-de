// SPDX-License-Identifier: MIT

use super::client::{IdleTestClient, Profile};
use crate::state::{ClientState, KylverState};
use kylver_core::Size;
use smithay::reexports::wayland_server::{Client, Display};
use std::{os::unix::net::UnixStream, sync::Arc};
use wayland_client::{Connection, EventQueue, QueueHandle, protocol::wl_registry};

pub(super) struct Fixture {
    _registry: wl_registry::WlRegistry,
    pub(super) client: IdleTestClient,
    pub(super) qh: QueueHandle<IdleTestClient>,
    queue: EventQueue<IdleTestClient>,
    conn: Connection,
    _server_client: Client,
    pub(super) state: KylverState,
    display: Display<KylverState>,
}

impl Fixture {
    pub(super) fn new(name: &str, size: Size, profile: Profile) -> Self {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let state = KylverState::new(
            display.handle(),
            name.to_owned(),
            size,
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
            .expect("insert client");

        let connect_error = if profile == Profile::Notifications {
            "connect client"
        } else {
            "connect"
        };
        let conn = Connection::from_socket(client_sock).expect(connect_error);
        let queue = conn.new_event_queue::<IdleTestClient>();
        let qh = queue.handle();

        let client = IdleTestClient::new(profile);
        let _registry = conn.display().get_registry(&qh, ());
        let mut fixture = Self {
            display,
            state,
            _server_client,
            conn,
            queue,
            qh,
            client,
            _registry,
        };
        fixture.pump();
        fixture
    }

    pub(super) fn pump(&mut self) {
        let Self {
            display,
            state,
            conn,
            queue,
            client,
            ..
        } = self;
        for _ in 0..4 {
            let _ = conn.flush();
            display.dispatch_clients(state).expect("dispatch server");
            display.flush_clients().expect("flush server");
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            queue.dispatch_pending(client).expect("dispatch client");
        }
    }
}
