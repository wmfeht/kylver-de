// SPDX-License-Identifier: MIT

use std::{
    io,
    os::{fd::OwnedFd, unix::net::UnixStream},
    sync::Arc,
    time::{Duration, Instant},
};

use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::{Errno, read as rustix_read, write as rustix_write},
};
use tokio::sync::mpsc;
use tracing::{debug, warn};
use wayland_client::{
    Connection, DispatchError, EventQueue, QueueHandle,
    backend::{ReadEventsGuard, WaylandError},
};

use super::{
    INITIAL_RECONNECT_BACKOFF, MAX_RECONNECT_BACKOFF, PortalInputCaptureBridgeError,
    PortalWallpaperApplyError, PortalWaylandCommand, SharedStatus, WaylandEndpoint,
    next_reconnect_backoff,
    state::{
        ConnectionState, DesiredHotkeyBinding, DesiredHotkeySession, DesiredInhibit,
        DesiredInputCaptureSession, DesiredMonitor, DesiredState, DesiredVirtualInput,
    },
};

const MAX_PREPARE_READ_ATTEMPTS: usize = 16;
const HEALTHY_CONNECTION_DURATION: Duration = Duration::from_secs(1);

pub(super) fn signal_eventfd(fd: &OwnedFd) {
    let one = 1_u64.to_ne_bytes();
    loop {
        match rustix_write(fd, &one) {
            Ok(_) | Err(Errno::AGAIN) => break,
            Err(Errno::INTR) => continue,
            Err(_) => break,
        }
    }
}

fn drain_eventfd(fd: &OwnedFd) {
    let mut buf = [0_u8; 8];
    loop {
        match rustix_read(fd, &mut buf) {
            Ok(_) => continue,
            Err(Errno::INTR) => continue,
            Err(Errno::AGAIN) | Err(_) => break,
        }
    }
}

fn duration_to_timespec(dur: Duration) -> Timespec {
    Timespec::try_from(dur).unwrap_or(Timespec {
        tv_sec: i64::MAX,
        tv_nsec: 0,
    })
}

fn flush_nonblocking(conn: &Connection) -> Result<bool, DispatchError> {
    match conn.flush() {
        Ok(()) => Ok(false),
        Err(WaylandError::Io(io_err))
            if io_err.kind() == io::ErrorKind::WouldBlock
                || io_err.kind() == io::ErrorKind::Interrupted =>
        {
            Ok(true)
        }
        Err(err) => Err(DispatchError::Backend(err)),
    }
}

fn prepare_read_after_dispatch<D>(
    conn: &Connection,
    event_queue: &mut EventQueue<D>,
    state: &mut D,
) -> Result<(ReadEventsGuard, bool), DispatchError> {
    for _ in 0..MAX_PREPARE_READ_ATTEMPTS {
        let _ = event_queue.dispatch_pending(state)?;
        let flush_pending = flush_nonblocking(conn)?;
        if let Some(read_guard) = event_queue.prepare_read() {
            return Ok((read_guard, flush_pending));
        }
    }
    Err(DispatchError::Backend(WaylandError::Io(io::Error::other(
        "Wayland prepare_read() repeatedly returned None after dispatch_pending",
    ))))
}

fn try_connect(endpoint: &WaylandEndpoint) -> Option<Result<Connection, String>> {
    match endpoint {
        WaylandEndpoint::Env => {
            if std::env::var_os("WAYLAND_DISPLAY").is_none_or(|v| v.is_empty()) {
                return None;
            }
            Some(Connection::connect_to_env().map_err(|err| err.to_string()))
        }
        WaylandEndpoint::SocketPath(path) => Some(
            UnixStream::connect(path)
                .map_err(|err| err.to_string())
                .and_then(|stream| Connection::from_socket(stream).map_err(|err| err.to_string())),
        ),
    }
}

pub(super) struct Worker {
    endpoint: WaylandEndpoint,
    cmd_rx: mpsc::UnboundedReceiver<PortalWaylandCommand>,
    wakeup_fd: Arc<OwnedFd>,
    status: Arc<SharedStatus>,
    desired: DesiredState,
}

impl Worker {
    pub(super) fn new(
        endpoint: WaylandEndpoint,
        cmd_rx: mpsc::UnboundedReceiver<PortalWaylandCommand>,
        wakeup_fd: Arc<OwnedFd>,
        status: Arc<SharedStatus>,
    ) -> Self {
        Self {
            endpoint,
            cmd_rx,
            wakeup_fd,
            status,
            desired: DesiredState::default(),
        }
    }

    pub(super) fn run(mut self) {
        let mut backoff = INITIAL_RECONNECT_BACKOFF;
        let mut logged_missing_env = false;

        loop {
            drain_eventfd(&self.wakeup_fd);
            if !self.drain_commands_disconnected() {
                break;
            }

            let conn = match try_connect(&self.endpoint) {
                None => {
                    if !logged_missing_env {
                        debug!(
                            "WAYLAND_DISPLAY not set; waiting for compositor before connecting portal Wayland client"
                        );
                        logged_missing_env = true;
                    }
                    if !self.sleep_with_wakeup(MAX_RECONNECT_BACKOFF) {
                        break;
                    }
                    continue;
                }
                Some(Ok(conn)) => {
                    logged_missing_env = false;
                    conn
                }
                Some(Err(err)) => {
                    debug!(
                        error = %err,
                        retry_ms = backoff.as_millis(),
                        "portal Wayland connect failed; retrying with bounded backoff"
                    );
                    let wait = backoff;
                    backoff = next_reconnect_backoff(backoff);
                    if !self.sleep_with_wakeup(wait) {
                        break;
                    }
                    continue;
                }
            };

            let (keep_running, was_healthy) = self.run_connected(&conn);
            self.status.set_disconnected();
            if !keep_running {
                break;
            }
            if was_healthy {
                backoff = INITIAL_RECONNECT_BACKOFF;
            }
            if !self.sleep_with_wakeup(backoff) {
                break;
            }
            backoff = next_reconnect_backoff(backoff);
        }
    }

    fn drain_commands_disconnected(&mut self) -> bool {
        loop {
            match self.cmd_rx.try_recv() {
                Ok(PortalWaylandCommand::AddInhibit {
                    id,
                    app_id,
                    reason,
                    flags,
                }) => {
                    self.desired.inhibits.insert(
                        id,
                        DesiredInhibit {
                            app_id,
                            reason,
                            flags,
                        },
                    );
                }
                Ok(PortalWaylandCommand::RemoveInhibit { id }) => {
                    self.desired.inhibits.remove(&id);
                }
                Ok(PortalWaylandCommand::AddMonitor { id, event_tx }) => {
                    self.desired
                        .monitors
                        .insert(id, DesiredMonitor { event_tx });
                }
                Ok(PortalWaylandCommand::QueryEndResponse { .. }) => {}
                Ok(PortalWaylandCommand::RemoveMonitor { id }) => {
                    self.desired.monitors.remove(&id);
                }
                Ok(PortalWaylandCommand::SetWallpaper { reply_tx, .. }) => {
                    let _ = reply_tx.send(Err(PortalWallpaperApplyError::Unavailable(
                        "portal Wayland client is not connected to the compositor".to_owned(),
                    )));
                }
                Ok(PortalWaylandCommand::CancelWallpaper { .. }) => {}
                Ok(PortalWaylandCommand::AddHotkeySession {
                    id,
                    app_id,
                    event_tx,
                }) => {
                    self.desired.hotkey_sessions.insert(
                        id,
                        DesiredHotkeySession {
                            app_id,
                            event_tx,
                            bindings: std::collections::BTreeMap::new(),
                        },
                    );
                }
                Ok(PortalWaylandCommand::BindHotkey {
                    session_id,
                    shortcut_id,
                    description,
                    trigger,
                }) => {
                    if let Some(session) = self.desired.hotkey_sessions.get_mut(&session_id) {
                        session.bindings.insert(
                            shortcut_id,
                            DesiredHotkeyBinding {
                                description,
                                trigger,
                            },
                        );
                    }
                }
                Ok(PortalWaylandCommand::UnbindHotkey {
                    session_id,
                    shortcut_id,
                }) => {
                    if let Some(session) = self.desired.hotkey_sessions.get_mut(&session_id) {
                        session.bindings.remove(&shortcut_id);
                    }
                }
                Ok(PortalWaylandCommand::ClearHotkeys { session_id }) => {
                    if let Some(session) = self.desired.hotkey_sessions.get_mut(&session_id) {
                        session.bindings.clear();
                    }
                }
                Ok(PortalWaylandCommand::RemoveHotkeySession { id }) => {
                    self.desired.hotkey_sessions.remove(&id);
                }
                Ok(PortalWaylandCommand::AddVirtualInputSession {
                    id,
                    want_pointer,
                    want_keyboard,
                    keymap_xkb,
                }) => {
                    self.desired.virtual_inputs.insert(
                        id,
                        DesiredVirtualInput {
                            want_pointer,
                            want_keyboard,
                            keymap_xkb,
                        },
                    );
                }
                Ok(PortalWaylandCommand::SendVirtualInput { .. }) => {}
                Ok(PortalWaylandCommand::RemoveVirtualInputSession { id }) => {
                    self.desired.virtual_inputs.remove(&id);
                }
                Ok(PortalWaylandCommand::AddInputCaptureSession {
                    id,
                    app_id,
                    capabilities,
                    event_tx,
                }) => {
                    self.desired.input_captures.insert(
                        id,
                        DesiredInputCaptureSession {
                            app_id,
                            capabilities,
                            event_tx,
                        },
                    );
                }
                Ok(PortalWaylandCommand::CommitInputCaptureBarriers { reply_tx, .. }) => {
                    let _ = reply_tx.send(Err(PortalInputCaptureBridgeError::Unavailable(
                        "portal Wayland client is not connected to the compositor".to_owned(),
                    )));
                }
                Ok(
                    PortalWaylandCommand::EnableInputCapture { .. }
                    | PortalWaylandCommand::DisableInputCapture { .. }
                    | PortalWaylandCommand::ReleaseInputCapture { .. },
                ) => {}
                Ok(PortalWaylandCommand::RemoveInputCaptureSession { id }) => {
                    self.desired.input_captures.remove(&id);
                }
                Ok(PortalWaylandCommand::Shutdown)
                | Err(mpsc::error::TryRecvError::Disconnected) => {
                    return false;
                }
                Err(mpsc::error::TryRecvError::Empty) => return true,
            }
        }
    }

    fn drain_commands_connected(
        &mut self,
        state: &mut ConnectionState,
        qh: &QueueHandle<ConnectionState>,
    ) -> (bool, bool) {
        let mut dirty = false;
        loop {
            match self.cmd_rx.try_recv() {
                Ok(PortalWaylandCommand::AddInhibit {
                    id,
                    app_id,
                    reason,
                    flags,
                }) => {
                    let entry = DesiredInhibit {
                        app_id,
                        reason,
                        flags,
                    };
                    dirty |= state.create_inhibit(id, &entry, qh);
                    self.desired.inhibits.insert(id, entry);
                }
                Ok(PortalWaylandCommand::RemoveInhibit { id }) => {
                    self.desired.inhibits.remove(&id);
                    dirty |= state.remove_inhibit(id);
                }
                Ok(PortalWaylandCommand::AddMonitor { id, event_tx }) => {
                    dirty |= state.create_monitor(id, &event_tx, qh);
                    self.desired
                        .monitors
                        .insert(id, DesiredMonitor { event_tx });
                }
                Ok(PortalWaylandCommand::QueryEndResponse { id }) => {
                    dirty |= state.query_end_response(id);
                }
                Ok(PortalWaylandCommand::RemoveMonitor { id }) => {
                    self.desired.monitors.remove(&id);
                    dirty |= state.remove_monitor(id);
                }
                Ok(PortalWaylandCommand::SetWallpaper {
                    id,
                    app_id,
                    path,
                    target,
                    reply_tx,
                }) => {
                    dirty |= state.create_wallpaper_request(id, app_id, path, target, reply_tx, qh);
                }
                Ok(PortalWaylandCommand::CancelWallpaper { id }) => {
                    dirty |= state.cancel_wallpaper_request(id);
                }
                Ok(PortalWaylandCommand::AddHotkeySession {
                    id,
                    app_id,
                    event_tx,
                }) => {
                    let entry = DesiredHotkeySession {
                        app_id,
                        event_tx,
                        bindings: std::collections::BTreeMap::new(),
                    };
                    dirty |= state.create_hotkey_session(id, &entry, qh);
                    self.desired.hotkey_sessions.insert(id, entry);
                }
                Ok(PortalWaylandCommand::BindHotkey {
                    session_id,
                    shortcut_id,
                    description,
                    trigger,
                }) => {
                    if let Some(session) = self.desired.hotkey_sessions.get_mut(&session_id) {
                        session.bindings.insert(
                            shortcut_id.clone(),
                            DesiredHotkeyBinding {
                                description: description.clone(),
                                trigger: trigger.clone(),
                            },
                        );
                    }
                    dirty |= state.bind_hotkey(session_id, shortcut_id, description, trigger);
                }
                Ok(PortalWaylandCommand::UnbindHotkey {
                    session_id,
                    shortcut_id,
                }) => {
                    if let Some(session) = self.desired.hotkey_sessions.get_mut(&session_id) {
                        session.bindings.remove(&shortcut_id);
                    }
                    dirty |= state.unbind_hotkey(session_id, shortcut_id);
                }
                Ok(PortalWaylandCommand::ClearHotkeys { session_id }) => {
                    if let Some(session) = self.desired.hotkey_sessions.get_mut(&session_id) {
                        session.bindings.clear();
                    }
                    dirty |= state.clear_hotkeys(session_id);
                }
                Ok(PortalWaylandCommand::RemoveHotkeySession { id }) => {
                    self.desired.hotkey_sessions.remove(&id);
                    dirty |= state.remove_hotkey_session(id);
                }
                Ok(PortalWaylandCommand::AddVirtualInputSession {
                    id,
                    want_pointer,
                    want_keyboard,
                    keymap_xkb,
                }) => {
                    let entry = DesiredVirtualInput {
                        want_pointer,
                        want_keyboard,
                        keymap_xkb,
                    };
                    dirty |= state.ensure_virtual_input_devices(id, &entry, qh);
                    self.desired.virtual_inputs.insert(id, entry);
                }
                Ok(PortalWaylandCommand::SendVirtualInput { id, commands }) => {
                    dirty |= state.send_virtual_input(id, &commands);
                }
                Ok(PortalWaylandCommand::RemoveVirtualInputSession { id }) => {
                    self.desired.virtual_inputs.remove(&id);
                    dirty |= state.remove_virtual_input_session(id);
                }
                Ok(PortalWaylandCommand::AddInputCaptureSession {
                    id,
                    app_id,
                    capabilities,
                    event_tx,
                }) => {
                    let entry = DesiredInputCaptureSession {
                        app_id,
                        capabilities,
                        event_tx,
                    };
                    dirty |= state.create_input_capture_session(id, &entry, qh);
                    self.desired.input_captures.insert(id, entry);
                }
                Ok(PortalWaylandCommand::CommitInputCaptureBarriers {
                    session_id,
                    commit_id,
                    zone_set,
                    barriers,
                    reply_tx,
                }) => {
                    dirty |= state.commit_input_capture_barriers(
                        session_id, commit_id, zone_set, barriers, reply_tx,
                    );
                }
                Ok(PortalWaylandCommand::EnableInputCapture { id }) => {
                    dirty |= state.enable_input_capture(id);
                }
                Ok(PortalWaylandCommand::DisableInputCapture { id }) => {
                    dirty |= state.disable_input_capture(id);
                }
                Ok(PortalWaylandCommand::ReleaseInputCapture {
                    id,
                    activation_id,
                    cursor_pos,
                }) => {
                    dirty |= state.release_input_capture(id, activation_id, cursor_pos);
                }
                Ok(PortalWaylandCommand::RemoveInputCaptureSession { id }) => {
                    self.desired.input_captures.remove(&id);
                    dirty |= state.remove_input_capture_session(id);
                }
                Ok(PortalWaylandCommand::Shutdown)
                | Err(mpsc::error::TryRecvError::Disconnected) => {
                    return (false, dirty);
                }
                Err(mpsc::error::TryRecvError::Empty) => return (true, dirty),
            }
        }
    }

    fn run_connected(&mut self, conn: &Connection) -> (bool, bool) {
        let mut event_queue: EventQueue<ConnectionState> = conn.new_event_queue();
        let qh = event_queue.handle();
        let mut state = ConnectionState::new(Arc::clone(&self.status));
        let _registry = conn.display().get_registry(&qh, ());

        if let Err(err) = event_queue.roundtrip(&mut state) {
            debug!(error = %err, "portal Wayland initial roundtrip failed");
            return (true, false);
        }
        let established_at = Instant::now();
        state.manager_appeared = false;
        state.manager_removed = false;
        state.virtual_input_appeared = false;
        state.virtual_pointer_removed = false;
        state.virtual_keyboard_removed = false;
        self.status.set_connected(
            &state.globals.available,
            state.globals.bridge_manager.is_some(),
            state.globals.bridge_manager_version,
        );
        if state.sync_all_desired(&self.desired, &qh) {
            let _ = flush_nonblocking(conn);
        }

        loop {
            drain_eventfd(&self.wakeup_fd);
            let (keep_running, dirty) = self.drain_commands_connected(&mut state, &qh);
            if !keep_running {
                state.destroy_all();
                let _ = conn.flush();
                return (false, true);
            }
            self.handle_manager_changes(conn, &mut state, &qh);
            if dirty {
                let _ = flush_nonblocking(conn);
            }
            if !self.wait_for_events(conn, &mut event_queue, &mut state) {
                state.destroy_all();
                return (
                    true,
                    established_at.elapsed() >= HEALTHY_CONNECTION_DURATION,
                );
            }
            self.handle_manager_changes(conn, &mut state, &qh);
        }
    }

    fn handle_manager_changes(
        &self,
        conn: &Connection,
        state: &mut ConnectionState,
        qh: &QueueHandle<ConnectionState>,
    ) {
        if state.manager_removed {
            state.manager_removed = false;
            state.destroy_live_children();
            self.status.set_bridge_manager(false, 0);
        }
        if state.virtual_pointer_removed {
            state.virtual_pointer_removed = false;
            state.destroy_live_virtual_pointers();
        }
        if state.virtual_keyboard_removed {
            state.virtual_keyboard_removed = false;
            state.destroy_live_virtual_keyboards();
        }
        if state.manager_appeared {
            state.manager_appeared = false;
            if state.globals.bridge_manager.is_some() {
                self.status
                    .set_bridge_manager(true, state.globals.bridge_manager_version);
                if state.sync_all_desired(&self.desired, qh) {
                    let _ = flush_nonblocking(conn);
                }
            }
        }
        if state.virtual_input_appeared {
            state.virtual_input_appeared = false;
            if state.sync_virtual_inputs(&self.desired, qh) {
                let _ = flush_nonblocking(conn);
            }
        }
    }

    fn wait_for_events(
        &self,
        conn: &Connection,
        event_queue: &mut EventQueue<ConnectionState>,
        state: &mut ConnectionState,
    ) -> bool {
        let (read_guard, flush_pending) =
            match prepare_read_after_dispatch(conn, event_queue, state) {
                Ok(prepared) => prepared,
                Err(err) => {
                    debug!(error = %err, "portal Wayland connection closed before poll");
                    return false;
                }
            };
        let wl_fd = read_guard.connection_fd();
        let mut wl_events = PollFlags::IN;
        if flush_pending {
            wl_events |= PollFlags::OUT;
        }
        let mut poll_fds = [
            PollFd::new(&wl_fd, wl_events),
            PollFd::new(&self.wakeup_fd, PollFlags::IN),
        ];
        match poll(&mut poll_fds, None) {
            Ok(_) => {}
            Err(Errno::INTR) => {
                drop(read_guard);
                return true;
            }
            Err(err) => {
                drop(read_guard);
                warn!(error = %err, "portal Wayland poll() failed");
                return false;
            }
        }
        let wl_revents = poll_fds[0].revents();
        let saw_hup = wl_revents.intersects(PollFlags::HUP | PollFlags::ERR);
        if wl_revents.intersects(PollFlags::IN) {
            match read_guard.read() {
                Ok(0) if saw_hup => return false,
                Ok(_) => {}
                Err(WaylandError::Io(io_err)) if io_err.kind() == io::ErrorKind::WouldBlock => {}
                Err(err) => {
                    debug!(error = %err, "portal Wayland read failed; reconnecting");
                    return false;
                }
            }
        } else {
            drop(read_guard);
            if saw_hup {
                debug!("portal Wayland socket hung up; reconnecting");
                return false;
            }
        }
        if let Err(err) = event_queue.dispatch_pending(state) {
            debug!(error = %err, "portal Wayland dispatch failed; reconnecting");
            return false;
        }
        !saw_hup
    }

    fn sleep_with_wakeup(&mut self, dur: Duration) -> bool {
        let deadline = Instant::now() + dur;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return true;
            }
            let ts = duration_to_timespec(remaining);
            let mut poll_fds = [PollFd::new(&self.wakeup_fd, PollFlags::IN)];
            match poll(&mut poll_fds, Some(&ts)) {
                Ok(_) => {
                    drain_eventfd(&self.wakeup_fd);
                    if !self.drain_commands_disconnected() {
                        return false;
                    }
                }
                Err(Errno::INTR) => continue,
                Err(err) => {
                    warn!(error = %err, "portal Wayland backoff poll() failed");
                    return false;
                }
            }
        }
    }
}
