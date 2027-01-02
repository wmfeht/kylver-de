// SPDX-License-Identifier: MIT

use std::fmt::Display as Fmt;
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use kylver_compositor::monitors::MonitorConfigStore;
use kylver_compositor::night_light::NightLightManager;
use kylver_compositor::state::{ClientState, KylverState};
use kylver_core::Size;
use kylver_protocol::ipc::OutputSummary;
use smithay::reexports::wayland_server::{Client, Display, DisplayHandle};
use tear_host::Failure;
use tempfile::TempDir;
use wayland_client::Connection;

pub fn build_display<E: Fmt>(
    build: impl FnOnce(DisplayHandle) -> Result<KylverState, E>,
) -> Result<(Display<KylverState>, KylverState), Failure> {
    let display: Display<KylverState> = Display::new()
        .map_err(|e| Failure::assert("display-new", format!("Display::new failed: {e}")))?;
    let state = build(display.handle())
        .map_err(|e| Failure::assert("state-new", format!("KylverState::new failed: {e}")))?;
    Ok((display, state))
}

pub fn new_display(name: &str, size: Size) -> Result<(Display<KylverState>, KylverState), Failure> {
    build_display(|handle| KylverState::new(handle, name.to_owned(), size, false, None, None, None))
}

pub fn create_headless_display(
    name: &str,
    size: Size,
) -> Result<(Display<KylverState>, KylverState), Failure> {
    let (display, mut state) = new_display(name, size)?;
    state.monitor_store = MonitorConfigStore::in_memory();
    Ok((display, state))
}

pub fn create_isolated_display(
    name: &str,
    size: Size,
) -> Result<(Display<KylverState>, KylverState), String> {
    let (display, mut state) = create_headless_display(name, size).map_err(|e| e.message)?;
    state.night_light = NightLightManager::in_memory();
    Ok((display, state))
}

pub fn init_headless_compositor(
    socket_name: &str,
    size: Size,
) -> Result<(Display<KylverState>, KylverState, TempDir), Failure> {
    let tmp =
        TempDir::new().map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
    let (display, mut state) = new_display(socket_name, size)?;
    state.headless_mode = true;
    Ok((display, state, tmp))
}

pub fn insert_raw_client(
    display: &mut Display<KylverState>,
    client_state: ClientState,
) -> Result<(Client, UnixStream), Failure> {
    let (srv, cli) = UnixStream::pair()
        .map_err(|e| Failure::assert("socketpair", format!("UnixStream::pair failed: {e}")))?;
    let server_client = display
        .handle()
        .insert_client(srv, Arc::new(client_state))
        .map_err(|e| Failure::assert("insert-client", format!("insert_client failed: {e}")))?;
    Ok((server_client, cli))
}

pub fn insert_pair_client(
    display: &mut Display<KylverState>,
    client_state: ClientState,
) -> Result<(Client, Connection), Failure> {
    let (server_client, cli) = insert_raw_client(display, client_state)?;
    let conn = Connection::from_socket(cli)
        .map_err(|e| Failure::assert("client-conn", format!("Connection::from_socket: {e}")))?;
    Ok((server_client, conn))
}

pub fn connect_pair(
    display: &mut Display<KylverState>,
    client_state: ClientState,
) -> Result<Connection, String> {
    insert_pair_client(display, client_state)
        .map(|(_, conn)| conn)
        .map_err(|e| e.message)
}

pub fn secondary_output_summary(name: &str, size: (u32, u32), x: i32) -> OutputSummary {
    OutputSummary {
        name: name.to_owned(),
        width: size.0,
        height: size.1,
        refresh_mhz: 60_000,
        scale_120: 120,
        x,
        y: 0,
        transform: 0,
        enabled: true,
        ..OutputSummary::default()
    }
}
