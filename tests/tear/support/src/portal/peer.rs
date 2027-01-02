// SPDX-License-Identifier: MIT

use kylver_compositor::state::ClientState;
use smithay::reexports::wayland_server::Client;
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};

use super::CompositorServer;
use crate::wayland::{insert_pair_client, read_events};

pub struct PortalPeer<S> {
    pub server_client: Client,
    pub conn: Connection,
    pub queue: EventQueue<S>,
    pub qh: QueueHandle<S>,
    pub data: S,
    pub(super) registry: WlRegistry,
}

impl<S: Dispatch<WlRegistry, ()> + 'static> PortalPeer<S> {
    pub fn connect(
        server: &mut CompositorServer,
        client_state: ClientState,
        data: S,
    ) -> Result<Self, String> {
        let (server_client, conn) =
            insert_pair_client(&mut server.display, client_state).map_err(|e| e.message)?;
        let queue = conn.new_event_queue::<S>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut peer = Self {
            server_client,
            conn,
            queue,
            qh,
            data,
            registry,
        };
        peer.pump_rounds(server, 6)?;
        Ok(peer)
    }
}

impl<S> PortalPeer<S> {
    pub fn flush_out(&self) {
        let _ = self.conn.flush();
    }

    pub fn read_in(&mut self) {
        read_events(&mut self.queue, &mut self.data);
    }

    pub fn pump_round(&mut self, server: &mut CompositorServer) -> Result<(), String> {
        self.flush_out();
        server.pump_once()?;
        self.read_in();
        Ok(())
    }

    pub fn pump_rounds(
        &mut self,
        server: &mut CompositorServer,
        rounds: usize,
    ) -> Result<(), String> {
        for _ in 0..rounds {
            self.pump_round(server)?;
        }
        Ok(())
    }
}
