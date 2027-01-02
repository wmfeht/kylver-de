// SPDX-License-Identifier: MIT

use kylver_compositor::state::KylverState;
use smithay::reexports::wayland_server::Display;
use wayland_client::{Connection, EventQueue};

pub fn dispatch_server(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<(), String> {
    display
        .dispatch_clients(state)
        .map_err(|e| format!("dispatch_clients failed: {e}"))?;
    display
        .flush_clients()
        .map_err(|e| format!("flush_clients failed: {e}"))
}

pub fn read_events<S>(queue: &mut EventQueue<S>, client_state: &mut S) {
    let _ = queue.dispatch_pending(client_state);
    if let Some(guard) = queue.prepare_read() {
        let _ = guard.read();
    }
    let _ = queue.dispatch_pending(client_state);
}

pub fn pump_queue<T>(
    conn: &Connection,
    queue: &mut EventQueue<T>,
    client_state: &mut T,
    server: (&mut Display<KylverState>, &mut KylverState),
) -> Result<(), String> {
    let (display, comp_state) = server;
    for _ in 0..4 {
        let _ = conn.flush();
        dispatch_server(display, comp_state)?;
        read_events(queue, client_state);
    }
    Ok(())
}

pub fn pump_rounds<T>(
    rounds: usize,
    (conn, queue, client_state): (&Connection, &mut EventQueue<T>, &mut T),
    mut serve: impl FnMut(),
) {
    for _ in 0..rounds {
        let _ = conn.flush();
        serve();
        read_events(queue, client_state);
    }
}

pub fn pump_best_effort<T>(
    rounds: usize,
    client: (&Connection, &mut EventQueue<T>, &mut T),
    (display, state): (&mut Display<KylverState>, &mut KylverState),
) {
    pump_rounds(rounds, client, || {
        let _ = display.dispatch_clients(state);
        let _ = display.flush_clients();
    });
}

pub fn pump_server_only(display: &mut Display<KylverState>, state: &mut KylverState) {
    for _ in 0..4 {
        let _ = display.dispatch_clients(state);
        let _ = display.flush_clients();
    }
}

pub fn pump_client_once<S>(
    conn: &Connection,
    queue: &mut EventQueue<S>,
    client_state: &mut S,
) -> Option<String> {
    let _ = conn.flush();
    for _ in 0..8 {
        let _ = queue.dispatch_pending(client_state);
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        match guard.read() {
            Ok(0) => break,
            Ok(_) => {}
            Err(wayland_client::backend::WaylandError::Io(err))
                if err.kind() == std::io::ErrorKind::WouldBlock =>
            {
                break;
            }
            Err(_) => break,
        }
    }
    let _ = queue.dispatch_pending(client_state);
    let _ = conn.flush();
    conn.protocol_error().map(|err| format!("{err:?}"))
}

pub fn record_first_error(slot: &mut Option<String>, next: Option<String>) {
    if slot.is_none() {
        *slot = next;
    }
}
