// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    fs,
    io::{ErrorKind, Read, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::Context;

use kylver_protocol::ipc::{ControlRequest, ControlResponse, bind_listener};
use smithay::backend::input::{
    ButtonState, Device, DeviceCapability, Event, InputBackend, InputEvent, KeyState,
    KeyboardKeyEvent, Keycode, PointerButtonEvent,
};
use tracing::{debug, info, warn};

use super::{
    broker::BrokerProbe,
    dispatch::{DispatchOutcome, handle_request},
    shell::format_shell_reply,
};
use crate::state::KylverState;

/// Maximum JSON-line request frame size (4 MiB, matching `kylver-protocol::ipc`).
const MAX_IPC_LINE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum total concurrent in-flight IPC client connections across read, relay, and write phases.
const MAX_INFLIGHT_CONNECTIONS: usize = 64;

/// Maximum time an accepted client has to finish transmitting a newline-terminated JSON request.
const IPC_READ_DEADLINE: Duration = Duration::from_secs(2);

/// Maximum time allowed to drain a queued non-blocking JSON response back to a client.
const IPC_WRITE_DEADLINE: Duration = Duration::from_secs(2);

struct PendingReader {
    stream: UnixStream,
    buf: Vec<u8>,
    deadline: Instant,
}

struct PendingShellReply {
    stream: UnixStream,
    deadline: Instant,
}

struct PendingShellRestart {
    stream: UnixStream,
    deadline: Instant,
}

struct PendingWriter {
    stream: UnixStream,
    bytes: Vec<u8>,
    written: usize,
    deadline: Instant,
}

enum ReadProgress {
    NeedMore,
    Ready(Vec<u8>),
    TooLarge,
    Closed,
}

pub(super) fn accept_peer_if_authorized(
    socket_path: &Path,
    stream: UnixStream,
    verifier: impl FnOnce(&UnixStream) -> Result<u32, kylver_protocol::ipc::IpcError>,
) -> Option<UnixStream> {
    match verifier(&stream) {
        Ok(_uid) => Some(stream),
        Err(err) => {
            warn!(
                path = %socket_path.display(),
                error = %err,
                "rejecting control IPC connection from unauthorized peer UID"
            );
            None
        }
    }
}

/// Non-blocking Unix domain socket server implementing the `kylverctl` JSON-line control plane.
pub struct IpcServer {
    listener: UnixListener,
    broker: Option<BrokerProbe>,
    socket_path: PathBuf,
    readers: Vec<PendingReader>,
    pending_replies: HashMap<u32, PendingShellReply>,
    pending_restarts: Vec<PendingShellRestart>,
    writers: Vec<PendingWriter>,
}

impl IpcServer {
    /// Binds a non-blocking control socket at `socket_path`, replacing stale unowned socket files
    /// while refusing to clobber an active compositor instance.
    ///
    /// # Errors
    /// Returns an error if binding the Unix socket or switching it to non-blocking mode fails.
    pub fn bind(socket_path: PathBuf) -> anyhow::Result<Self> {
        Self::bind_with_broker(socket_path, None)
    }

    pub(crate) fn bind_with_broker(
        socket_path: PathBuf,
        binary: Option<&Path>,
    ) -> anyhow::Result<Self> {
        let listener = bind_listener(&socket_path)
            .with_context(|| format!("failed to bind control socket {}", socket_path.display()))?;
        listener
            .set_nonblocking(true)
            .with_context(|| format!("failed to set {} non-blocking", socket_path.display()))?;
        info!(path = %socket_path.display(), "kylver control IPC socket listening");
        Ok(Self {
            listener,
            broker: BrokerProbe::bind(&socket_path, binary),
            socket_path,
            readers: Vec::new(),
            pending_replies: HashMap::new(),
            pending_restarts: Vec::new(),
            writers: Vec::new(),
        })
    }

    #[cfg(debug_assertions)]
    pub(crate) fn enable_nested_stop_escape(&mut self) {
        if let Some(broker) = &mut self.broker {
            broker.nested_stop_escape = true;
        }
    }

    pub(crate) fn intercept_broker_stop<B: InputBackend>(
        &mut self,
        state: &KylverState,
        input: &InputEvent<B>,
    ) -> bool {
        const BTN_LEFT: u32 = 0x110;
        match input {
            InputEvent::Keyboard { event } => {
                self.intercept_broker_key(state, event.key_code(), event.state(), || {
                    event.device().id()
                })
            }
            InputEvent::PointerButton { event } if event.button_code() == BTN_LEFT => {
                self.intercept_broker_primary(state, event.state(), || event.device().id())
            }
            InputEvent::DeviceRemoved { device }
                if device.has_capability(DeviceCapability::Keyboard)
                    || device.has_capability(DeviceCapability::Pointer) =>
            {
                if let Some(broker) = &mut self.broker {
                    broker.remove_device(state, &device.id());
                }
                false
            }
            _ => false,
        }
    }

    pub(crate) fn intercept_broker_primary(
        &mut self,
        state: &KylverState,
        transition: ButtonState,
        device: impl FnOnce() -> String,
    ) -> bool {
        self.broker
            .as_mut()
            .is_some_and(|broker| broker.primary_button(state, transition, device))
    }

    pub(crate) fn intercept_broker_key(
        &mut self,
        state: &KylverState,
        key: Keycode,
        transition: KeyState,
        keyboard: impl FnOnce() -> String,
    ) -> bool {
        self.broker
            .as_mut()
            .is_some_and(|broker| broker.physical_key(state, (key, transition), keyboard))
    }

    pub(crate) fn suspend_broker(&mut self, state: &KylverState) {
        if let Some(broker) = &mut self.broker {
            broker.suspend(state);
        }
    }

    pub(crate) fn flush_broker_releases(&mut self, state: &mut KylverState) {
        if let Some(broker) = &mut self.broker {
            broker.flush_pending_release(state);
        }
    }

    #[cfg(all(test, debug_assertions))]
    pub(crate) fn enable_audio_demo_for_test(&mut self) {
        self.broker.as_mut().expect("broker").enable_audio_demo();
    }

    #[cfg(all(test, debug_assertions))]
    pub(crate) fn enable_panel_consent_for_test(&mut self) {
        self.broker.as_mut().expect("broker").enable_panel_consent();
    }

    #[cfg(all(test, debug_assertions))]
    pub(crate) fn enable_window_consent_for_test(&mut self) {
        self.broker
            .as_mut()
            .expect("broker")
            .enable_window_consent(super::WindowKind::Native);
    }

    #[cfg(all(test, debug_assertions))]
    pub(crate) fn enable_xwayland_window_consent_for_test(&mut self) {
        self.broker
            .as_mut()
            .expect("broker")
            .enable_window_consent(super::WindowKind::Xwayland);
    }

    #[cfg(all(test, debug_assertions))]
    pub(crate) fn enable_launcher_consent_for_test(&mut self) {
        self.broker
            .as_mut()
            .expect("broker")
            .enable_launcher_consent();
    }

    #[cfg(test)]
    pub(crate) fn grant_panel_for_test(
        &mut self,
        state: &KylverState,
        scope: kylver_protocol::ipc::broker::scene::InspectPanel,
        deadline: Instant,
    ) {
        self.broker
            .as_mut()
            .expect("broker")
            .grant(state, scope, deadline);
    }

    #[cfg(test)]
    pub(crate) fn grant_window_for_test(
        &mut self,
        state: &KylverState,
        scope: kylver_protocol::ipc::broker::scene::InspectWindow,
        deadline: Instant,
    ) {
        self.broker
            .as_mut()
            .expect("broker")
            .grant_window(state, scope, deadline);
    }

    #[cfg(test)]
    pub(crate) fn broker_for_test(&mut self) -> &mut BrokerProbe {
        self.broker.as_mut().expect("broker")
    }

    /// Returns the filesystem path of the bound control socket.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Clones the listener file descriptor for zero-CPU `calloop` readiness wakeups.
    ///
    /// # Errors
    /// Returns an error if duplicating the file descriptor fails.
    pub fn poll_fd(&self) -> anyhow::Result<OwnedFd> {
        self.listener
            .as_fd()
            .try_clone_to_owned()
            .context("failed to clone IPC listener poll fd")
    }

    pub(crate) fn poll_fds(&self) -> anyhow::Result<Vec<OwnedFd>> {
        let mut fds = vec![self.poll_fd()?];
        if let Some(broker) = &self.broker {
            broker.poll_fds(&mut fds)?;
        }
        Ok(fds)
    }

    /// Returns `true` when one or more relayed `shell_command` clients are awaiting `shell_reply`.
    #[must_use]
    pub fn has_pending_replies(&self) -> bool {
        !self.pending_replies.is_empty()
    }

    #[must_use]
    pub fn has_pending_restarts(&self) -> bool {
        !self.pending_restarts.is_empty()
    }

    /// Returns `true` when any non-blocking IPC client is currently in-flight (reading a request,
    /// waiting for a relayed `shell_reply` or shell restart, or draining a response).
    #[must_use]
    pub fn has_active_io(&self) -> bool {
        self.broker.as_ref().is_some_and(BrokerProbe::has_active_io)
            || !self.readers.is_empty()
            || !self.pending_replies.is_empty()
            || !self.pending_restarts.is_empty()
            || !self.writers.is_empty()
    }

    pub(crate) fn needs_poll(&self, state: &KylverState) -> bool {
        // Stop can revoke the last watch between polls, leaving only the badge to clear.
        state.broker_activity
            || self.has_active_io()
            || self.broker.as_ref().is_some_and(BrokerProbe::needs_poll)
    }

    fn inflight_count(&self) -> usize {
        self.readers.len()
            + self.pending_replies.len()
            + self.pending_restarts.len()
            + self.writers.len()
    }

    /// Completes any received/timed-out relayed `shell_reply` entries, accepts new non-blocking
    /// connections, advances incremental request readers, and flushes queued response writers
    /// without ever blocking the compositor loop.
    ///
    /// Returns `true` if any control request or shell reply was processed.
    pub fn poll(&mut self, state: &mut KylverState) -> bool {
        self.poll_with_accept_limit(state, usize::MAX)
    }

    /// Level-triggered callers can defer excess accepts without delaying existing streams.
    pub(crate) fn poll_with_accept_limit(&mut self, state: &mut KylverState, limit: usize) -> bool {
        let now = Instant::now();
        let _ = state.poll_session_lock();
        let was_active = state.broker_activity;
        let mut broker_changed = false;
        let active = self.broker.as_mut().is_some_and(|broker| {
            broker_changed = broker.poll(state);
            broker.shows_badge()
        });
        let mut handled_any = broker_changed || active != was_active;
        state.set_broker_activity(active);
        handled_any |= self.complete_replies(state, now);
        handled_any |= self.expire_replies(state, now);
        handled_any |= self.complete_restarts_at(state, now);
        handled_any |= self.accept_connections(now, limit);
        handled_any |= self.advance_readers(state, now);
        self.flush_writers(now);
        handled_any
    }

    fn complete_replies(&mut self, state: &mut KylverState, now: Instant) -> bool {
        let mut handled_any = false;
        for reply in state.shell.take_shell_replies() {
            if let Some(pending) = self.pending_replies.remove(&reply.seq) {
                let response = if state.core.is_locked() {
                    ControlResponse::err("session is locked")
                } else {
                    format_shell_reply(&reply)
                };
                self.enqueue_response(pending.stream, &response, now);
                handled_any = true;
            }
        }

        handled_any
    }

    fn expire_replies(&mut self, state: &KylverState, now: Instant) -> bool {
        if self.pending_replies.is_empty() {
            return false;
        }
        let mut handled_any = false;
        let locked = state.core.is_locked();
        let shell_connected = state.shell.is_connected();
        let expired: Vec<(u32, &'static str)> = self
            .pending_replies
            .iter()
            .filter_map(|(&seq, pending)| {
                let reason = if locked {
                    "session is locked"
                } else if !shell_connected {
                    "kylver-shell disconnected"
                } else if now >= pending.deadline {
                    "timed out waiting for kylver-shell reply"
                } else {
                    return None;
                };
                Some((seq, reason))
            })
            .collect();
        for (seq, reason) in expired {
            if let Some(pending) = self.pending_replies.remove(&seq) {
                self.enqueue_response(pending.stream, &ControlResponse::err(reason), now);
                handled_any = true;
            }
        }

        handled_any
    }

    pub(super) fn complete_restarts_at(&mut self, state: &mut KylverState, now: Instant) -> bool {
        if self.pending_restarts.is_empty() {
            return false;
        }
        let locked = state.core.is_locked();
        let outcome = state
            .poll_shell_restart_outcome()
            .map(|res| res.map_err(str::to_owned));

        let pending = std::mem::take(&mut self.pending_restarts);
        let mut handled_any = false;
        for item in pending {
            let Some(response) = restart_reply(locked, outcome.as_ref(), now >= item.deadline)
            else {
                self.pending_restarts.push(item);
                continue;
            };
            self.enqueue_response(item.stream, &response, now);
            handled_any = true;
        }

        if restart_phase_finished(
            outcome.is_some(),
            locked,
            self.pending_restarts.is_empty(),
            state.pending_shell_restart,
        ) {
            state.reset_shell_restart_phase();
        }
        handled_any
    }

    fn accept_connections(&mut self, now: Instant, limit: usize) -> bool {
        let mut handled_any = false;
        for _ in 0..limit {
            match self.listener.accept() {
                Ok((stream, _)) => handled_any |= self.accept_client(stream, now),
                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                Err(err) => {
                    warn!(
                        path = %self.socket_path.display(),
                        error = %err,
                        "control IPC accept failed"
                    );
                    break;
                }
            }
        }

        handled_any
    }

    fn accept_client(&mut self, stream: UnixStream, now: Instant) -> bool {
        let Some(stream) = accept_peer_if_authorized(
            &self.socket_path,
            stream,
            kylver_protocol::ipc::verify_peer_uid,
        ) else {
            return false;
        };
        if let Err(err) = stream.set_nonblocking(true) {
            debug!(error = %err, "failed to set accepted IPC client non-blocking");
            return false;
        }
        if self.inflight_count() >= MAX_INFLIGHT_CONNECTIONS {
            self.enqueue_response(
                stream,
                &ControlResponse::err("too many concurrent IPC connections"),
                now,
            );

            return true;
        }
        self.readers.push(PendingReader {
            stream,
            buf: Vec::new(),
            deadline: now + IPC_READ_DEADLINE,
        });

        false
    }

    fn advance_readers(&mut self, state: &mut KylverState, now: Instant) -> bool {
        let mut handled_any = false;
        let readers = std::mem::take(&mut self.readers);
        let mut remaining_readers = Vec::with_capacity(readers.len());
        for mut reader in readers {
            match poll_reader(&mut reader) {
                ReadProgress::Ready(line_bytes) => {
                    handled_any = true;

                    let outcome = dispatch_line(state, &line_bytes);
                    self.respond(reader.stream, outcome, now);
                }
                ReadProgress::NeedMore if now < reader.deadline => remaining_readers.push(reader),
                ReadProgress::NeedMore => debug!("dropping stalled IPC client after read deadline"),
                ReadProgress::TooLarge => {
                    handled_any = true;
                    self.enqueue_response(
                        reader.stream,
                        &ControlResponse::err("JSON line exceeded maximum frame size"),
                        now,
                    );
                }
                ReadProgress::Closed => {}
            }
        }
        self.readers = remaining_readers;

        handled_any
    }

    fn respond(&mut self, stream: UnixStream, outcome: DispatchOutcome, now: Instant) {
        match outcome {
            DispatchOutcome::Immediate(response) => {
                self.enqueue_response(stream, &response, now);
            }
            DispatchOutcome::Relayed { seq, timeout } => {
                self.pending_replies.insert(
                    seq,
                    PendingShellReply {
                        stream,
                        deadline: now + timeout,
                    },
                );
            }
            DispatchOutcome::ShellRestart { timeout } => {
                self.pending_restarts.push(PendingShellRestart {
                    stream,
                    deadline: now + timeout,
                });
            }
        }
    }

    fn enqueue_response(&mut self, stream: UnixStream, response: &ControlResponse, now: Instant) {
        let mut bytes = match serde_json::to_vec(response) {
            Ok(mut v) => {
                v.push(b'\n');
                v
            }
            Err(err) => {
                debug!(error = %err, "failed to serialize control IPC response");
                return;
            }
        };
        let mut writer = PendingWriter {
            stream,
            bytes: std::mem::take(&mut bytes),
            written: 0,
            deadline: now + IPC_WRITE_DEADLINE,
        };
        // Immediately attempt a non-blocking flush so responsive clients finish in the same poll.
        if !flush_writer_once(&mut writer) && now < writer.deadline {
            self.writers.push(writer);
        }
    }

    fn flush_writers(&mut self, now: Instant) {
        if self.writers.is_empty() {
            return;
        }
        let writers = std::mem::take(&mut self.writers);
        for mut writer in writers {
            if !flush_writer_once(&mut writer) && now < writer.deadline {
                self.writers.push(writer);
            }
        }
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        let now = Instant::now();
        let shutting_down = ControlResponse::err("compositor shutting down");
        let pending: Vec<_> = self.pending_replies.drain().collect();
        for (_, item) in pending {
            self.enqueue_response(item.stream, &shutting_down, now);
        }
        let restarts = std::mem::take(&mut self.pending_restarts);
        for item in restarts {
            self.enqueue_response(item.stream, &shutting_down, now);
        }
        self.flush_writers(now);
        let _ = fs::remove_file(&self.socket_path);
    }
}

const fn restart_phase_finished(
    has_outcome: bool,
    locked: bool,
    no_waiters: bool,
    restart_pending: bool,
) -> bool {
    if has_outcome && !locked {
        return true;
    }
    no_waiters && !restart_pending
}

fn restart_reply(
    locked: bool,
    outcome: Option<&Result<(), String>>,
    timed_out: bool,
) -> Option<ControlResponse> {
    if locked {
        return Some(ControlResponse::err("session is locked"));
    }
    if let Some(res) = outcome {
        return Some(match res {
            Ok(()) => ControlResponse::ok_data(
                "kylver-shell restarted",
                serde_json::json!({ "status": "ready" }),
            ),
            Err(msg) => ControlResponse::err(msg.clone()),
        });
    }
    timed_out.then(|| {
        ControlResponse::err(
            "kylver-shell restart requested, but timed out waiting for replacement to connect",
        )
    })
}

fn dispatch_line(state: &mut KylverState, line: &[u8]) -> DispatchOutcome {
    match decode_request(line) {
        Ok(request) => handle_request(state, request),
        Err(err_msg) => {
            debug!(error = %err_msg, "failed to decode control IPC request");
            DispatchOutcome::Immediate(ControlResponse::err(err_msg))
        }
    }
}

fn decode_request(bytes: &[u8]) -> Result<ControlRequest, String> {
    let line = std::str::from_utf8(bytes)
        .map_err(|err| format!("invalid UTF-8 in control request: {err}"))?;
    serde_json::from_str(line.trim()).map_err(|err| format!("invalid control request: {err}"))
}

fn poll_reader(reader: &mut PendingReader) -> ReadProgress {
    let mut chunk = [0_u8; 4096];
    loop {
        match reader.stream.read(&mut chunk) {
            Ok(0) => {
                if reader.buf.is_empty() {
                    return ReadProgress::Closed;
                }
                // Accept EOF-terminated line if client shut down write half without trailing '\n'.
                return ReadProgress::Ready(std::mem::take(&mut reader.buf));
            }
            Ok(n) => {
                if reader.buf.len().saturating_add(n) > MAX_IPC_LINE_BYTES {
                    return ReadProgress::TooLarge;
                }
                let start = reader.buf.len();
                reader.buf.extend_from_slice(&chunk[..n]);
                if let Some(rel_nl) = reader.buf[start..].iter().position(|&b| b == b'\n') {
                    let line_end = start + rel_nl + 1;
                    reader.buf.truncate(line_end);
                    return ReadProgress::Ready(std::mem::take(&mut reader.buf));
                }
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock => return ReadProgress::NeedMore,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                debug!(error = %err, "non-blocking IPC read failed");
                return ReadProgress::Closed;
            }
        }
    }
}

/// Attempts to write as many remaining response bytes as possible without blocking.
/// Returns `true` when finished (or on fatal write error so the writer is dropped).
fn flush_writer_once(writer: &mut PendingWriter) -> bool {
    while writer.written < writer.bytes.len() {
        match writer.stream.write(&writer.bytes[writer.written..]) {
            Ok(0) => return true,
            Ok(n) => writer.written += n,
            Err(err) if err.kind() == ErrorKind::WouldBlock => return false,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                debug!(error = %err, "non-blocking IPC write failed");
                return true;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::event::{PollFd, PollFlags, Timespec, poll};

    #[test]
    fn bounded_accept_preserves_listener_readiness_until_the_backlog_drains() -> anyhow::Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("nested.sock");
        let mut server = IpcServer::bind(path.clone())?;
        let fd = server.poll_fd()?;
        let mut fds = [PollFd::new(&fd, PollFlags::IN)];
        let _first = UnixStream::connect(&path)?;
        let _second = UnixStream::connect(&path)?;
        server.accept_connections(Instant::now(), 1);
        assert_eq!(server.inflight_count(), 1);
        assert_eq!(poll(&mut fds, Some(&Timespec::default()))?, 1);
        server.accept_connections(Instant::now(), 1);
        assert_eq!(server.inflight_count(), 2);
        assert_eq!(poll(&mut fds, Some(&Timespec::default()))?, 0);
        Ok(())
    }
}
