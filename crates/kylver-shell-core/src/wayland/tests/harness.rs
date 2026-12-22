// SPDX-License-Identifier: MIT

use super::*;

pub(super) struct DispatchHarness {
    pub(super) state: WaylandShellState,
    pub(super) registry: wl_registry::WlRegistry,
    pub(super) queue: EventQueue<WaylandShellState>,
    pub(super) conn: Connection,
    server: UnixStream,
}

impl DispatchHarness {
    pub(super) fn new() -> Self {
        let (client, server) = UnixStream::pair().expect("socketpair");
        let conn = Connection::from_socket(client).expect("wayland connection");
        let queue = conn.new_event_queue();
        let state = WaylandShellState::new(queue.handle());
        let registry = conn.display().get_registry(&queue.handle(), ());
        Self {
            state,
            registry,
            queue,
            conn,
            server,
        }
    }

    pub(super) fn drain_requests(&mut self) -> Vec<u8> {
        use std::io::{ErrorKind, Read};
        self.conn.flush().expect("flush requests");
        self.server
            .set_nonblocking(true)
            .expect("nonblocking reader");
        let mut bytes = Vec::new();
        let err = self
            .server
            .read_to_end(&mut bytes)
            .expect_err("open connection");
        assert_eq!(err.kind(), ErrorKind::WouldBlock);
        bytes
    }

    pub(super) fn dispatch<P: Proxy>(&mut self, proxy: &P, event: P::Event)
    where
        WaylandShellState: Dispatch<P, ()>,
    {
        WaylandShellState::event(
            &mut self.state,
            proxy,
            event,
            &(),
            &self.conn,
            &self.queue.handle(),
        );
    }

    pub(super) fn global(&mut self, name: u32, interface: &str, version: u32) {
        self.dispatch(
            &self.registry.clone(),
            wl_registry::Event::Global {
                name,
                interface: interface.to_owned(),
                version,
            },
        );
    }

    pub(super) fn surface(&self) -> wl_surface::WlSurface {
        self.state
            .compositor
            .as_ref()
            .expect("compositor")
            .create_surface(&self.queue.handle(), ())
    }
}
