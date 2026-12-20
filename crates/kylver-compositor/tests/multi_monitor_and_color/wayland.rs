// SPDX-License-Identifier: MIT

//! Drive both ends of a socket-backed client without running a separate event loop.

use super::*;

fn flush_and_dispatch(display: &mut Display<KylverState>, state: &mut KylverState) {
    display.dispatch_clients(state).expect("dispatch_clients");
    display.flush_clients().expect("flush_clients");
}

pub(super) struct Session<D> {
    pub(super) data: D,
    pub(super) registry: WlRegistry,
    pub(super) qh: QueueHandle<D>,
    queue: EventQueue<D>,
    pub(super) conn: Connection,
}

impl<D: Default + Dispatch<WlRegistry, ()> + 'static> Session<D> {
    pub(super) fn new(conn: Connection) -> Self {
        let queue = conn.new_event_queue();
        let qh = queue.handle();
        let data = D::default();
        let registry = conn.display().get_registry(&qh, ());
        Self {
            data,
            registry,
            qh,
            queue,
            conn,
        }
    }

    pub(super) fn pump(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        rounds: usize,
    ) {
        for _ in 0..rounds {
            let _ = self.conn.flush();
            flush_and_dispatch(display, state);
            if let Some(guard) = self.conn.prepare_read() {
                let _ = guard.read();
            }
            self.queue
                .dispatch_pending(&mut self.data)
                .expect("client dispatch_pending");
            let _ = self.conn.flush();
            flush_and_dispatch(display, state);
        }
    }
}
