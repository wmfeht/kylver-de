//! Compositor Unix domain socket control server (`kylver-protocol::ipc`) serving `kylverctl`
//! directly for compositor state/actions and relaying shell commands over `kylver_shell_v1`.
//!
//! All accepted client sockets remain strictly non-blocking with bounded read buffers, bounded
//! write queues, a connection cap, and per-operation deadlines so a stalled or trickling client
//! can never block the compositor event loop.

use std::{
    collections::{BTreeMap, HashMap},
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
use kylver_core::{Action, CloseOverviewMode, DpmsMode, LayoutValue, OverviewDirection, WindowId};
use kylver_protocol::ipc::{
    CaptureAction, ControlRequest, ControlResponse, DecorationCommand, Direction, DpmsAction,
    InputCommand, LockAction, MonitorCommand, NightLightCommand, OverviewAction, SyncCommand,
    ThemeCommand, WallpaperCommand, bind_listener, socket_path_for_display,
};
use kylver_tokens::{
    CursorConfigOverride, KeyboardConfigOverride, MAX_ACCEL_SPEED, MAX_CURSOR_SIZE,
    MAX_REPEAT_DELAY_MS, MAX_REPEAT_RATE, MAX_SCROLL_FACTOR, MIN_ACCEL_SPEED, MIN_CURSOR_SIZE,
    MIN_REPEAT_DELAY_MS, MIN_REPEAT_RATE, MIN_SCROLL_FACTOR, PointerConfigOverride,
    TouchpadConfigOverride, WallpaperFit,
};
use serde_json::json;
use tracing::{debug, info, warn};

use crate::{
    shell_protocol::ShellCommandReply,
    shell_supervisor::ShellOwnershipMode,
    state::{KylverState, SettingsLaunchOutcome},
};

/// Maximum JSON-line request frame size (4 MiB, matching `kylver-protocol::ipc`).
const MAX_IPC_LINE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum total concurrent in-flight IPC client connections across read, relay, and write phases.
const MAX_INFLIGHT_CONNECTIONS: usize = 64;

/// Maximum time an accepted client has to finish transmitting a newline-terminated JSON request.
const IPC_READ_DEADLINE: Duration = Duration::from_secs(2);

/// Maximum time allowed to drain a queued non-blocking JSON response back to a client.
const IPC_WRITE_DEADLINE: Duration = Duration::from_secs(2);

/// Bounded server-side timeout waiting for `kylver_shell_manager_v1.shell_reply` so `kylverctl`
/// receives a clean JSON error before its client socket read timeout expires.
const SHELL_REPLY_TIMEOUT: Duration = Duration::from_millis(1500);

/// Extended server-side reply timeout for relayed `ControlRequest::Sync` passes, which may
/// evaluate multiple `.luau` reducers, write config files, and run `gsettings`/reload hooks.
const SYNC_SHELL_REPLY_TIMEOUT: Duration = Duration::from_secs(12);

/// Reserved internal `kylver_shell_v1.shell_command` target used to relay `ControlRequest::Sync`
/// commands to `kylver-shell`'s `SyncService`.
const SYNC_SHELL_COMMAND_TARGET: &str = "__kylver_sync__";

/// Action string paired with [`SYNC_SHELL_COMMAND_TARGET`] on `kylver_shell_v1.shell_command`.
const SYNC_SHELL_COMMAND_ACTION: &str = "sync";

/// Conservative byte cap for inline `shell_command` JSON payloads so Wayland's 4096-byte outgoing
/// message buffer is never exceeded.
const MAX_INLINE_SHELL_COMMAND_ARGS_BYTES: usize = 3072;

struct PendingReader {
    stream: UnixStream,
    buf: Vec<u8>,
    deadline: Instant,
}

struct PendingShellReply {
    stream: UnixStream,
    deadline: Instant,
}

struct PendingWriter {
    stream: UnixStream,
    bytes: Vec<u8>,
    written: usize,
    deadline: Instant,
}

enum DispatchOutcome {
    Immediate(ControlResponse),
    Relayed { seq: u32, timeout: Duration },
}

enum ReadProgress {
    NeedMore,
    Ready(Vec<u8>),
    TooLarge,
    Closed,
}

/// Resolves the control socket path for a compositor instance, honoring an explicit path first
/// and otherwise deriving `$XDG_RUNTIME_DIR/kylver-<WAYLAND_DISPLAY>.sock`.
#[must_use]
pub fn resolve_control_socket_path(explicit: Option<&Path>, wayland_display: &str) -> PathBuf {
    if let Some(path) = explicit {
        return path.to_path_buf();
    }
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    socket_path_for_display(runtime_dir.as_deref(), Some(wayland_display))
}

fn accept_peer_if_authorized(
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
    socket_path: PathBuf,
    readers: Vec<PendingReader>,
    pending_replies: HashMap<u32, PendingShellReply>,
    writers: Vec<PendingWriter>,
}

impl IpcServer {
    /// Binds a non-blocking control socket at `socket_path`, replacing stale unowned socket files
    /// while refusing to clobber an active compositor instance.
    ///
    /// # Errors
    /// Returns an error if binding the Unix socket or switching it to non-blocking mode fails.
    pub fn bind(socket_path: PathBuf) -> anyhow::Result<Self> {
        let listener = bind_listener(&socket_path)
            .with_context(|| format!("failed to bind control socket {}", socket_path.display()))?;
        listener
            .set_nonblocking(true)
            .with_context(|| format!("failed to set {} non-blocking", socket_path.display()))?;
        info!(path = %socket_path.display(), "kylver control IPC socket listening");
        Ok(Self {
            listener,
            socket_path,
            readers: Vec::new(),
            pending_replies: HashMap::new(),
            writers: Vec::new(),
        })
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

    /// Returns `true` when one or more relayed `shell_command` clients are awaiting `shell_reply`.
    #[must_use]
    pub fn has_pending_replies(&self) -> bool {
        !self.pending_replies.is_empty()
    }

    /// Returns `true` when any non-blocking IPC client is currently in-flight (reading a request,
    /// waiting for a relayed `shell_reply`, or draining a response).
    #[must_use]
    pub fn has_active_io(&self) -> bool {
        !self.readers.is_empty() || !self.pending_replies.is_empty() || !self.writers.is_empty()
    }

    fn inflight_count(&self) -> usize {
        self.readers.len() + self.pending_replies.len() + self.writers.len()
    }

    /// Completes any received/timed-out relayed `shell_reply` entries, accepts new non-blocking
    /// connections, advances incremental request readers, and flushes queued response writers
    /// without ever blocking the compositor loop.
    ///
    /// Returns `true` if any control request or shell reply was processed.
    pub fn poll(&mut self, state: &mut KylverState) -> bool {
        let mut handled_any = false;
        let now = Instant::now();
        let _ = state.poll_session_lock();

        // 1. Resolve completed shell_reply events first.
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

        // 2. Fail pending relayed commands cleanly if locked, kylver-shell disconnected, or timed out.
        if !self.pending_replies.is_empty() {
            let locked = state.core.is_locked();
            let shell_connected = state.shell.is_connected();
            let expired: Vec<(u32, &'static str)> = self
                .pending_replies
                .iter()
                .filter_map(|(&seq, pending)| {
                    if locked {
                        Some((seq, "session is locked"))
                    } else if !shell_connected {
                        Some((seq, "kylver-shell disconnected"))
                    } else if now >= pending.deadline {
                        Some((seq, "timed out waiting for kylver-shell reply"))
                    } else {
                        None
                    }
                })
                .collect();
            for (seq, reason) in expired {
                if let Some(pending) = self.pending_replies.remove(&seq) {
                    self.enqueue_response(pending.stream, &ControlResponse::err(reason), now);
                    handled_any = true;
                }
            }
        }

        // 3. Accept newly queued connections into the non-blocking reader queue (up to cap).
        loop {
            match self.listener.accept() {
                Ok((stream, _addr)) => {
                    let Some(stream) = accept_peer_if_authorized(
                        &self.socket_path,
                        stream,
                        kylver_protocol::ipc::verify_peer_uid,
                    ) else {
                        continue;
                    };
                    if let Err(err) = stream.set_nonblocking(true) {
                        debug!(error = %err, "failed to set accepted IPC client non-blocking");
                        continue;
                    }
                    if self.inflight_count() >= MAX_INFLIGHT_CONNECTIONS {
                        self.enqueue_response(
                            stream,
                            &ControlResponse::err("too many concurrent IPC connections"),
                            now,
                        );
                        handled_any = true;
                        continue;
                    }
                    self.readers.push(PendingReader {
                        stream,
                        buf: Vec::new(),
                        deadline: now + IPC_READ_DEADLINE,
                    });
                }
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

        // 4. Advance all non-blocking request readers incrementally.
        let readers = std::mem::take(&mut self.readers);
        let mut remaining_readers = Vec::with_capacity(readers.len());
        for mut reader in readers {
            match poll_reader(&mut reader) {
                ReadProgress::Ready(line_bytes) => {
                    handled_any = true;
                    let request = match std::str::from_utf8(&line_bytes)
                        .ok()
                        .and_then(|s| serde_json::from_str::<ControlRequest>(s.trim()).ok())
                    {
                        Some(req) => req,
                        None => {
                            let err_msg = match std::str::from_utf8(&line_bytes) {
                                Ok(s) => match serde_json::from_str::<ControlRequest>(s.trim()) {
                                    Ok(_) => unreachable!(),
                                    Err(err) => format!("invalid control request: {err}"),
                                },
                                Err(err) => format!("invalid UTF-8 in control request: {err}"),
                            };
                            debug!(error = %err_msg, "failed to decode control IPC request");
                            self.enqueue_response(
                                reader.stream,
                                &ControlResponse::err(err_msg),
                                now,
                            );
                            continue;
                        }
                    };

                    match handle_request(state, request) {
                        DispatchOutcome::Immediate(response) => {
                            self.enqueue_response(reader.stream, &response, now);
                        }
                        DispatchOutcome::Relayed { seq, timeout } => {
                            self.pending_replies.insert(
                                seq,
                                PendingShellReply {
                                    stream: reader.stream,
                                    deadline: now + timeout,
                                },
                            );
                        }
                    }
                }
                ReadProgress::NeedMore => {
                    if now < reader.deadline {
                        remaining_readers.push(reader);
                    } else {
                        debug!("dropping stalled IPC client after read deadline");
                    }
                }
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

        // 5. Drain any queued non-blocking response writers.
        self.flush_writers(now);

        handled_any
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
        self.flush_writers(now);
        let _ = fs::remove_file(&self.socket_path);
    }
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

fn is_control_response_envelope(obj: &serde_json::Map<String, serde_json::Value>) -> bool {
    let Some(status) = obj.get("status").and_then(serde_json::Value::as_str) else {
        return false;
    };
    if status != "ok" && status != "err" {
        return false;
    }
    obj.keys()
        .all(|key| matches!(key.as_str(), "status" | "message" | "data"))
}

fn format_shell_reply(reply: &ShellCommandReply) -> ControlResponse {
    if !reply.ok {
        let trimmed = reply.json_payload.trim();
        if trimmed.is_empty() {
            return ControlResponse::err("shell command failed");
        }
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
            if let Some(obj) = val.as_object()
                && is_control_response_envelope(obj)
                && let Ok(ControlResponse::Err { message }) =
                    serde_json::from_value::<ControlResponse>(val.clone())
            {
                return ControlResponse::err(message);
            }
            if let Some(msg) = val
                .get("message")
                .or_else(|| val.get("error"))
                .and_then(serde_json::Value::as_str)
            {
                return ControlResponse::err(msg);
            }
        }
        return ControlResponse::err(trimmed);
    }

    let trimmed = reply.json_payload.trim();
    if trimmed.is_empty() {
        return ControlResponse::ok("ok");
    }
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if let Some(obj) = val.as_object()
            && is_control_response_envelope(obj)
            && let Ok(parsed) = serde_json::from_value::<ControlResponse>(val.clone())
        {
            return parsed;
        }
        if let Some(s) = val.as_str() {
            return ControlResponse::ok(s);
        }
        return ControlResponse::ok_data("ok", val);
    }
    ControlResponse::ok(trimmed)
}

fn handle_request(state: &mut KylverState, request: ControlRequest) -> DispatchOutcome {
    if state.core.is_locked()
        && !matches!(
            request,
            ControlRequest::Ping
                | ControlRequest::Status
                | ControlRequest::Lock { .. }
                | ControlRequest::Dpms { .. }
                | ControlRequest::Input {
                    command: InputCommand::LayoutGet
                        | InputCommand::LayoutNext
                        | InputCommand::LayoutPrev
                        | InputCommand::LayoutSet { .. }
                }
        )
    {
        return DispatchOutcome::Immediate(ControlResponse::err("session is locked"));
    }

    match request {
        ControlRequest::Ping => DispatchOutcome::Immediate(ControlResponse::ok("pong")),
        ControlRequest::Status => {
            let snapshot = state.public_compositor_snapshot();
            match serde_json::to_value(&snapshot) {
                Ok(data) => DispatchOutcome::Immediate(ControlResponse::ok_data("status", data)),
                Err(err) => DispatchOutcome::Immediate(ControlResponse::err(format!(
                    "failed to serialize status snapshot: {err}"
                ))),
            }
        }
        ControlRequest::SwitchWorkspace { id } => {
            let target = id.max(1);
            state.dispatch(Action::SwitchWorkspace(target));
            DispatchOutcome::Immediate(ControlResponse::ok(format!(
                "Switched to workspace {target}"
            )))
        }
        ControlRequest::LayoutList => {
            let layouts = state.core.available_layouts().to_vec();
            let active = state.core.active_layout_id().to_owned();
            DispatchOutcome::Immediate(ControlResponse::ok_data(
                "layouts",
                json!({
                    "layouts": layouts,
                    "active": active,
                }),
            ))
        }
        ControlRequest::LayoutGet => {
            let active = state.core.active_layout_id().to_owned();
            DispatchOutcome::Immediate(ControlResponse::ok_data(
                active.clone(),
                json!({ "active_layout": active }),
            ))
        }
        ControlRequest::LayoutSet { id } => match state.set_layout(&id) {
            Ok(resolved) => DispatchOutcome::Immediate(ControlResponse::ok_data(
                format!("Layout set to {resolved}"),
                json!({ "active_layout": resolved }),
            )),
            Err(err) => DispatchOutcome::Immediate(ControlResponse::err(err)),
        },
        ControlRequest::LayoutCycle => {
            state.dispatch(Action::CycleWorkspaceLayout);
            let active = state.core.active_layout_id().to_owned();
            DispatchOutcome::Immediate(ControlResponse::ok_data(
                format!("Active layout: {active}"),
                json!({ "active_layout": active }),
            ))
        }
        ControlRequest::LayoutCommand { command, args } => {
            let trimmed = command.trim();
            if trimmed.is_empty() {
                return DispatchOutcome::Immediate(ControlResponse::err(
                    "layout command name must not be empty",
                ));
            }
            let cmd_name = trimmed.to_owned();
            let layout_args: BTreeMap<String, LayoutValue> = args
                .into_iter()
                .map(|(k, v)| (k, json_to_layout_value(v, 0)))
                .collect();
            state.dispatch(Action::LayoutCommand {
                command: cmd_name.clone(),
                args: layout_args,
            });
            let active_layout = state.core.active_layout_id().to_owned();
            DispatchOutcome::Immediate(ControlResponse::ok_data(
                format!("Dispatched layout command {cmd_name}"),
                json!({
                    "command": cmd_name,
                    "active_layout": active_layout,
                    "active_workspace": state.core.active_workspace(),
                    "focused_window_id": state.core.focused_window().map(|id| id.0),
                }),
            ))
        }
        ControlRequest::Overview { action } => {
            let msg = match action {
                OverviewAction::Toggle => {
                    state.dispatch(Action::ToggleOverview);
                    if state.core.is_overview_active() {
                        "Overview opened"
                    } else {
                        "Overview closed"
                    }
                }
                OverviewAction::Open => {
                    state.dispatch(Action::OpenOverview);
                    "Overview opened"
                }
                OverviewAction::Close { confirm } => {
                    let mode = if confirm {
                        CloseOverviewMode::Confirm
                    } else {
                        CloseOverviewMode::Cancel
                    };
                    state.dispatch(Action::CloseOverview { mode });
                    if confirm {
                        "Overview confirmed"
                    } else {
                        "Overview cancelled"
                    }
                }
                OverviewAction::ConfirmPull => {
                    if !state.core.is_overview_active() {
                        return DispatchOutcome::Immediate(ControlResponse::err(
                            "Overview is not active",
                        ));
                    }
                    state.dispatch(Action::CloseOverview {
                        mode: CloseOverviewMode::PullToCurrent,
                    });
                    "Overview confirmed and pulled"
                }
                OverviewAction::MoveSelection { direction } => {
                    if !state.core.is_overview_active() {
                        return DispatchOutcome::Immediate(ControlResponse::err(
                            "Overview is not active",
                        ));
                    }
                    let core_dir = match direction {
                        Direction::Left => OverviewDirection::Left,
                        Direction::Right => OverviewDirection::Right,
                        Direction::Up => OverviewDirection::Up,
                        Direction::Down => OverviewDirection::Down,
                    };
                    state.dispatch(Action::OverviewMoveSelection(core_dir));
                    "Overview selection moved"
                }
                OverviewAction::JumpSection { delta } => {
                    if !state.core.is_overview_active() {
                        return DispatchOutcome::Immediate(ControlResponse::err(
                            "Overview is not active",
                        ));
                    }
                    state.dispatch(Action::OverviewJumpSection(delta));
                    "Overview section jumped"
                }
                OverviewAction::Scroll { delta_y } => {
                    if !state.core.is_overview_active() {
                        return DispatchOutcome::Immediate(ControlResponse::err(
                            "Overview is not active",
                        ));
                    }
                    if !delta_y.is_finite() {
                        return DispatchOutcome::Immediate(ControlResponse::err(
                            "scroll delta_y must be finite",
                        ));
                    }
                    state.dispatch(Action::OverviewScrollY(delta_y));
                    "Overview scrolled"
                }
                OverviewAction::SetFilter { query } => {
                    if !state.core.is_overview_active() {
                        return DispatchOutcome::Immediate(ControlResponse::err(
                            "Overview is not active",
                        ));
                    }
                    state.dispatch(Action::OverviewSetFilter(query));
                    if state.core.overview().filter_query.is_empty() {
                        "Cleared overview filter"
                    } else {
                        "Overview filter updated"
                    }
                }
            };
            let ov = state.core.overview();
            let stashed_window_count = state.core.stash_len();
            let (
                selected_window_id,
                window_ids,
                filter_query,
                total_window_count,
                ghost_app_ids,
                selected_ghost_app_id,
                scroll_x,
                scroll_y,
            ) = if ov.active {
                (
                    ov.selected.map(|id| id.0),
                    ov.items.iter().map(|id| id.0).collect::<Vec<u64>>(),
                    ov.filter_query.clone(),
                    ov.all_items.len(),
                    ov.filtered_items
                        .iter()
                        .filter_map(|item| item.ghost_app_id().map(str::to_owned))
                        .collect::<Vec<String>>(),
                    ov.selected_item
                        .as_ref()
                        .and_then(|item| item.ghost_app_id().map(str::to_owned)),
                    ov.camera_x,
                    ov.camera_y,
                )
            } else {
                (
                    None,
                    Vec::new(),
                    String::new(),
                    0,
                    Vec::new(),
                    None,
                    0.0_f32,
                    0.0_f32,
                )
            };
            DispatchOutcome::Immediate(ControlResponse::ok_data(
                msg,
                json!({
                    "active": ov.active,
                    "workspace": ov.workspace,
                    "selected_window_id": selected_window_id,
                    "window_ids": window_ids,
                    "filter_query": filter_query,
                    "total_window_count": total_window_count,
                    "ghost_app_ids": ghost_app_ids,
                    "selected_ghost_app_id": selected_ghost_app_id,
                    "scroll_x": scroll_x,
                    "scroll_y": scroll_y,
                    "stashed_window_count": stashed_window_count,
                }),
            ))
        }
        ControlRequest::WindowList => {
            let windows = state.window_summaries();
            match serde_json::to_value(&windows) {
                Ok(data) => DispatchOutcome::Immediate(ControlResponse::ok_data("windows", data)),
                Err(err) => DispatchOutcome::Immediate(ControlResponse::err(format!(
                    "failed to serialize windows: {err}"
                ))),
            }
        }
        ControlRequest::WindowFocus { id } => {
            if state.focus_window(WindowId(id)) {
                DispatchOutcome::Immediate(ControlResponse::ok(format!("Focused window {id}")))
            } else {
                DispatchOutcome::Immediate(ControlResponse::err(format!("window {id} not found")))
            }
        }
        ControlRequest::WindowClose { id } => {
            let target = id.map(WindowId).or_else(|| state.core.focused_window());
            match target {
                Some(win_id) if state.close_window(win_id) => DispatchOutcome::Immediate(
                    ControlResponse::ok(format!("Closed window {}", win_id.0)),
                ),
                Some(win_id) => DispatchOutcome::Immediate(ControlResponse::err(format!(
                    "window {} not found",
                    win_id.0
                ))),
                None => DispatchOutcome::Immediate(ControlResponse::err("no focused window")),
            }
        }
        ControlRequest::WindowToggleFloat { id } => {
            let target = id.map(WindowId).or_else(|| state.core.focused_window());
            match target {
                Some(win_id) if state.core.window(win_id).is_some() => {
                    state.dispatch(Action::ToggleFloating { id: win_id });
                    DispatchOutcome::Immediate(ControlResponse::ok(format!(
                        "Toggled floating state for window {}",
                        win_id.0
                    )))
                }
                Some(win_id) => DispatchOutcome::Immediate(ControlResponse::err(format!(
                    "window {} not found",
                    win_id.0
                ))),
                None => DispatchOutcome::Immediate(ControlResponse::err("no focused window")),
            }
        }
        ControlRequest::StashWindow { id } => match id {
            None => match state.core.focused_window() {
                Some(win_id) => {
                    state.dispatch(Action::StashFocused);
                    DispatchOutcome::Immediate(ControlResponse::ok(format!(
                        "Stashed window {}",
                        win_id.0
                    )))
                }
                None => DispatchOutcome::Immediate(ControlResponse::err("no focused window")),
            },
            Some(raw_id) => {
                let win_id = WindowId(raw_id);
                if state.core.window(win_id).is_none() {
                    DispatchOutcome::Immediate(ControlResponse::err(format!(
                        "window {raw_id} not found"
                    )))
                } else {
                    state.dispatch(Action::StashWindow(win_id));
                    DispatchOutcome::Immediate(ControlResponse::ok(format!(
                        "Stashed window {raw_id}"
                    )))
                }
            }
        },
        ControlRequest::UnstashWindow { id } => {
            let target = match id {
                Some(raw_id) => {
                    let win_id = WindowId(raw_id);
                    if state.core.window(win_id).is_none() {
                        return DispatchOutcome::Immediate(ControlResponse::err(format!(
                            "window {raw_id} not found"
                        )));
                    }
                    if !state.core.is_window_stashed(win_id) {
                        return DispatchOutcome::Immediate(ControlResponse::err(format!(
                            "window {raw_id} is not stashed"
                        )));
                    }
                    win_id
                }
                None => match state.core.stashed_window_order().last().copied() {
                    Some(win_id) => win_id,
                    None => {
                        return DispatchOutcome::Immediate(ControlResponse::err(
                            "no stashed windows",
                        ));
                    }
                },
            };
            let target_workspace = state.core.active_workspace();
            state.dispatch(Action::UnstashWindow {
                id: target,
                target_workspace,
            });
            DispatchOutcome::Immediate(ControlResponse::ok(format!(
                "Unstashed window {} to workspace {target_workspace}",
                target.0
            )))
        }
        ControlRequest::Theme { command } => {
            DispatchOutcome::Immediate(handle_theme_command(state, command))
        }
        ControlRequest::Decoration { command } => {
            DispatchOutcome::Immediate(handle_decoration_command(state, command))
        }
        ControlRequest::Wallpaper { command } => handle_wallpaper_command(state, command),
        ControlRequest::Monitor { command } => {
            DispatchOutcome::Immediate(handle_monitor_command(state, command))
        }
        ControlRequest::Launcher {
            action,
            route,
            item_id,
        } => {
            if !state.shell.is_connected() {
                return DispatchOutcome::Immediate(ControlResponse::err(
                    "kylver-shell is not connected",
                ));
            }
            let arg = route.as_deref().or(item_id.as_deref()).unwrap_or("");
            state.shell.send_launcher_command(action.as_str(), arg);
            DispatchOutcome::Immediate(ControlResponse::ok(format!(
                "Dispatched launcher {}",
                action.as_str()
            )))
        }
        ControlRequest::Bar { action } => {
            if !state.shell.is_connected() {
                return DispatchOutcome::Immediate(ControlResponse::err(
                    "kylver-shell is not connected",
                ));
            }
            state.shell.send_bar_command(action.as_str());
            DispatchOutcome::Immediate(ControlResponse::ok(format!(
                "Dispatched bar {}",
                action.as_str()
            )))
        }
        ControlRequest::ShellList => {
            let panels = state.shell.panel_summaries();
            match serde_json::to_value(&panels) {
                Ok(data) => DispatchOutcome::Immediate(ControlResponse::ok_data("panels", data)),
                Err(err) => DispatchOutcome::Immediate(ControlResponse::err(format!(
                    "failed to serialize shell panels: {err}"
                ))),
            }
        }
        ControlRequest::ShellShow { id } => relay_shell_command(state, &id, "show", &[]),
        ControlRequest::ShellHide { id } => relay_shell_command(state, &id, "hide", &[]),
        ControlRequest::ShellToggle { id } => relay_shell_command(state, &id, "toggle", &[]),
        ControlRequest::ShellDispatch {
            target,
            action,
            args,
        } => relay_shell_command(state, &target, &action, &args),
        ControlRequest::ShellReload => {
            #[cfg(not(test))]
            state.reload_shell_toml_config();
            relay_shell_command(state, "shell", "reload", &[])
        }
        ControlRequest::ShellRestart => match state.shell_ownership_mode {
            ShellOwnershipMode::CompositorOwned => {
                state.pending_shell_restart = true;
                DispatchOutcome::Immediate(ControlResponse::ok("kylver-shell restarted"))
            }
            ShellOwnershipMode::ExternalSystemd => {
                DispatchOutcome::Immediate(ControlResponse::err(
                    "shell is managed externally by systemd; run `systemctl --user restart kylver-shell.service`",
                ))
            }
            ShellOwnershipMode::Disabled => DispatchOutcome::Immediate(ControlResponse::err(
                "kylver-shell is disabled (--no-shell)",
            )),
        },
        ControlRequest::Settings { page } => {
            let clean_page = page
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            match state.open_settings(clean_page.clone()) {
                SettingsLaunchOutcome::Focused { window_id } => {
                    DispatchOutcome::Immediate(ControlResponse::ok_data(
                        "Focused Kylver Settings",
                        json!({
                            "focused": true,
                            "window_id": window_id.0,
                            "page": clean_page,
                        }),
                    ))
                }
                SettingsLaunchOutcome::Spawned { program, args } => {
                    DispatchOutcome::Immediate(ControlResponse::ok_data(
                        "Launched Kylver Settings",
                        json!({
                            "focused": false,
                            "program": program,
                            "args": args,
                            "page": clean_page,
                        }),
                    ))
                }
            }
        }
        ControlRequest::WorkflowReload => {
            state.reload_workflows();
            let workflows: Vec<String> = state
                .workflow_registry
                .loaded_ids()
                .into_iter()
                .map(str::to_owned)
                .collect();
            let override_count = state.workflow_registry.overrides().bindings.len();
            DispatchOutcome::Immediate(ControlResponse::ok_data(
                "Workflows reloaded",
                json!({
                    "workflows": workflows,
                    "override_count": override_count,
                }),
            ))
        }
        ControlRequest::Capture { action } => match action {
            CaptureAction::Status => {
                let status = state.capture.status_snapshot();
                match serde_json::to_value(&status) {
                    Ok(data) => {
                        DispatchOutcome::Immediate(ControlResponse::ok_data("capture-status", data))
                    }
                    Err(err) => DispatchOutcome::Immediate(ControlResponse::err(format!(
                        "failed to serialize capture status: {err}"
                    ))),
                }
            }
            other => match state.execute_capture_action(other) {
                Ok(msg) => {
                    let status = state.capture.status_snapshot();
                    let data = serde_json::to_value(&status).unwrap_or(serde_json::Value::Null);
                    DispatchOutcome::Immediate(ControlResponse::ok_data(msg, data))
                }
                Err(err) => DispatchOutcome::Immediate(ControlResponse::err(err)),
            },
        },
        ControlRequest::NightLight { command } => {
            DispatchOutcome::Immediate(handle_night_light_command(state, command))
        }
        ControlRequest::Lock { action } => {
            let resp = match action {
                LockAction::Lock => {
                    state.dispatch(Action::LockSession);
                    ControlResponse::ok_data(
                        "session lock requested",
                        json!({
                            "locked": state.core.is_locked(),
                            "phase": state.core.session_lock_phase().as_str(),
                            "secure": state.is_session_lock_secure(),
                            "dpms_on": state.core.is_dpms_on(),
                        }),
                    )
                }
                LockAction::Status => ControlResponse::ok_data(
                    "lock-status",
                    json!({
                        "locked": state.core.is_locked(),
                        "phase": state.core.session_lock_phase().as_str(),
                        "secure": state.is_session_lock_secure(),
                        "dpms_on": state.core.is_dpms_on(),
                    }),
                ),
                LockAction::Wake => {
                    state.dispatch(Action::SetDpms(DpmsMode::On));
                    ControlResponse::ok_data(
                        "displays woken",
                        json!({
                            "locked": state.core.is_locked(),
                            "phase": state.core.session_lock_phase().as_str(),
                            "secure": state.is_session_lock_secure(),
                            "dpms_on": state.core.is_dpms_on(),
                        }),
                    )
                }
            };
            DispatchOutcome::Immediate(resp)
        }
        ControlRequest::Dpms { action, output } => {
            let resp = match action {
                DpmsAction::On => {
                    state.request_dpms(DpmsMode::On, output.clone());
                    ControlResponse::ok_data(
                        "dpms on",
                        json!({ "dpms_on": state.core.is_dpms_on(), "output": output }),
                    )
                }
                DpmsAction::Off => {
                    state.request_dpms(DpmsMode::Off, output.clone());
                    ControlResponse::ok_data(
                        "dpms off",
                        json!({ "dpms_on": state.core.is_dpms_on(), "output": output }),
                    )
                }
                DpmsAction::Toggle => {
                    state.request_dpms(DpmsMode::Toggle, output.clone());
                    ControlResponse::ok_data(
                        "dpms toggled",
                        json!({ "dpms_on": state.core.is_dpms_on(), "output": output }),
                    )
                }
                DpmsAction::Status => ControlResponse::ok_data(
                    "dpms-status",
                    json!({ "dpms_on": state.core.is_dpms_on(), "output": output }),
                ),
            };
            DispatchOutcome::Immediate(resp)
        }
        ControlRequest::Input { command } => {
            DispatchOutcome::Immediate(handle_input_command(state, command))
        }
        ControlRequest::Sync { command } => handle_sync_command(state, command),
        ControlRequest::Quit => {
            state.dispatch(Action::Quit);
            DispatchOutcome::Immediate(ControlResponse::ok("Compositor shutdown requested"))
        }
    }
}

fn validate_accel_speed(value: Option<f64>) -> Result<(), String> {
    if let Some(v) = value
        && (!v.is_finite() || !(MIN_ACCEL_SPEED..=MAX_ACCEL_SPEED).contains(&v))
    {
        return Err(format!(
            "accel_speed {v} out of range ({MIN_ACCEL_SPEED}..={MAX_ACCEL_SPEED})"
        ));
    }
    Ok(())
}

fn validate_scroll_factor(value: Option<f64>) -> Result<(), String> {
    if let Some(v) = value
        && (!v.is_finite() || !(MIN_SCROLL_FACTOR..=MAX_SCROLL_FACTOR).contains(&v))
    {
        return Err(format!(
            "scroll_factor {v} out of range ({MIN_SCROLL_FACTOR}..={MAX_SCROLL_FACTOR})"
        ));
    }
    Ok(())
}

fn handle_input_command(state: &mut KylverState, command: InputCommand) -> ControlResponse {
    match command {
        InputCommand::Status => {
            let input = state.public_compositor_snapshot().input;
            match serde_json::to_value(&input) {
                Ok(data) => ControlResponse::ok_data("input-status", data),
                Err(err) => {
                    ControlResponse::err(format!("failed to serialize input status: {err}"))
                }
            }
        }
        InputCommand::Devices => {
            let devices = state.public_compositor_snapshot().input.devices;
            match serde_json::to_value(&devices) {
                Ok(data) => ControlResponse::ok_data("input-devices", data),
                Err(err) => {
                    ControlResponse::err(format!("failed to serialize input devices: {err}"))
                }
            }
        }
        InputCommand::LayoutGet => {
            let keyboard = state.public_compositor_snapshot().input.keyboard;
            match serde_json::to_value(&keyboard) {
                Ok(data) => ControlResponse::ok_data("keyboard-layout", data),
                Err(err) => {
                    ControlResponse::err(format!("failed to serialize keyboard layout: {err}"))
                }
            }
        }
        InputCommand::LayoutNext => {
            state.dispatch(Action::CycleKeyboardLayout { delta: 1 });
            let kb = state.public_compositor_snapshot().input.keyboard;
            let msg = format!(
                "Active layout: {} [{}] (index {})",
                kb.active_name, kb.active_short_code, kb.active_index
            );
            match serde_json::to_value(&kb) {
                Ok(data) => ControlResponse::ok_data(msg, data),
                Err(err) => {
                    ControlResponse::err(format!("failed to serialize keyboard layout: {err}"))
                }
            }
        }
        InputCommand::LayoutPrev => {
            state.dispatch(Action::CycleKeyboardLayout { delta: -1 });
            let kb = state.public_compositor_snapshot().input.keyboard;
            let msg = format!(
                "Active layout: {} [{}] (index {})",
                kb.active_name, kb.active_short_code, kb.active_index
            );
            match serde_json::to_value(&kb) {
                Ok(data) => ControlResponse::ok_data(msg, data),
                Err(err) => {
                    ControlResponse::err(format!("failed to serialize keyboard layout: {err}"))
                }
            }
        }
        InputCommand::LayoutSet { target } => match state.set_keyboard_layout_by_target(&target) {
            Ok(kb) => {
                let msg = format!(
                    "Active layout: {} [{}] (index {})",
                    kb.active_name, kb.active_short_code, kb.active_index
                );
                match serde_json::to_value(&kb) {
                    Ok(data) => ControlResponse::ok_data(msg, data),
                    Err(err) => {
                        ControlResponse::err(format!("failed to serialize keyboard layout: {err}"))
                    }
                }
            }
            Err(err) => ControlResponse::err(err),
        },
        InputCommand::Reload => match state.reload_input_config() {
            Ok(_changed) => {
                let input = state.public_compositor_snapshot().input;
                match serde_json::to_value(&input) {
                    Ok(data) => ControlResponse::ok_data("Input configuration reloaded", data),
                    Err(err) => {
                        ControlResponse::err(format!("failed to serialize input status: {err}"))
                    }
                }
            }
            Err(err) => ControlResponse::err(format!("failed to reload input.toml: {err}")),
        },
        InputCommand::KeyboardSet {
            layout,
            variant,
            model,
            options,
            repeat_delay,
            repeat_rate,
        } => {
            if let Some(delay) = repeat_delay
                && !(MIN_REPEAT_DELAY_MS..=MAX_REPEAT_DELAY_MS).contains(&delay)
            {
                return ControlResponse::err(format!(
                    "repeat_delay {delay} out of range ({MIN_REPEAT_DELAY_MS}..={MAX_REPEAT_DELAY_MS})"
                ));
            }
            if let Some(rate) = repeat_rate
                && !(MIN_REPEAT_RATE..=MAX_REPEAT_RATE).contains(&rate)
            {
                return ControlResponse::err(format!(
                    "repeat_rate {rate} out of range ({MIN_REPEAT_RATE}..={MAX_REPEAT_RATE})"
                ));
            }

            // Validate and live-compile the proposed XKB configuration before persisting so an
            // invalid layout or model never corrupts `~/.config/kylver/input.toml`.
            let prev_keyboard = state.input_config().keyboard;
            let mut candidate = prev_keyboard.clone();
            if let Some(ref v) = layout {
                candidate.layout = v.trim().to_owned();
            }
            if let Some(ref v) = variant {
                candidate.variant = v.trim().to_owned();
            }
            if let Some(ref v) = model {
                candidate.model = v.trim().to_owned();
            }
            if let Some(ref v) = options {
                candidate.options = v.trim().to_owned();
            }
            if let Some(v) = repeat_delay {
                candidate.repeat_delay = v;
            }
            if let Some(v) = repeat_rate {
                candidate.repeat_rate = v;
            }
            if let Err(err) = state.apply_keyboard_config_live(&candidate) {
                return ControlResponse::err(err);
            }

            match state.update_input_override(|ov| {
                let kb = ov
                    .keyboard
                    .get_or_insert_with(KeyboardConfigOverride::default);
                if let Some(v) = layout {
                    kb.layout = Some(v);
                }
                if let Some(v) = variant {
                    kb.variant = Some(v);
                }
                if let Some(v) = model {
                    kb.model = Some(v);
                }
                if let Some(v) = options {
                    kb.options = Some(v);
                }
                if let Some(v) = repeat_delay {
                    kb.repeat_delay = Some(v);
                }
                if let Some(v) = repeat_rate {
                    kb.repeat_rate = Some(v);
                }
            }) {
                Ok(_) => {
                    let kb = state.public_compositor_snapshot().input.keyboard;
                    match serde_json::to_value(&kb) {
                        Ok(data) => ControlResponse::ok_data("Keyboard settings updated", data),
                        Err(err) => ControlResponse::err(format!(
                            "failed to serialize keyboard layout: {err}"
                        )),
                    }
                }
                Err(err) => {
                    // Roll back live XKB state so live and persisted configs never drift.
                    let _ = state.apply_keyboard_config_live(&prev_keyboard);
                    ControlResponse::err(format!("failed to persist input.toml: {err}"))
                }
            }
        }
        InputCommand::TouchpadSet {
            tap,
            tap_button_map,
            natural_scroll,
            click_method,
            scroll_method,
            dwt,
            accel_speed,
            accel_profile,
            middle_emulation,
            left_handed,
            scroll_factor,
        } => {
            if let Err(err) = validate_accel_speed(accel_speed) {
                return ControlResponse::err(err);
            }
            if let Err(err) = validate_scroll_factor(scroll_factor) {
                return ControlResponse::err(err);
            }
            match state.update_input_override(|ov| {
                let tp = ov
                    .touchpad
                    .get_or_insert_with(TouchpadConfigOverride::default);
                if let Some(v) = tap {
                    tp.tap = Some(v);
                }
                if let Some(v) = tap_button_map {
                    tp.tap_button_map = Some(v);
                }
                if let Some(v) = natural_scroll {
                    tp.natural_scroll = Some(v);
                }
                if let Some(v) = click_method {
                    tp.click_method = Some(v);
                }
                if let Some(v) = scroll_method {
                    tp.scroll_method = Some(v);
                }
                if let Some(v) = dwt {
                    tp.dwt = Some(v);
                }
                if let Some(v) = accel_speed {
                    tp.accel_speed = Some(v);
                }
                if let Some(v) = accel_profile {
                    tp.accel_profile = Some(v);
                }
                if let Some(v) = middle_emulation {
                    tp.middle_emulation = Some(v);
                }
                if let Some(v) = left_handed {
                    tp.left_handed = Some(v);
                }
                if let Some(v) = scroll_factor {
                    tp.scroll_factor = Some(v);
                }
            }) {
                Ok(snap) => match serde_json::to_value(&snap.config.touchpad) {
                    Ok(data) => ControlResponse::ok_data("Touchpad settings updated", data),
                    Err(err) => {
                        ControlResponse::err(format!("failed to serialize touchpad config: {err}"))
                    }
                },
                Err(err) => ControlResponse::err(format!("failed to persist input.toml: {err}")),
            }
        }
        InputCommand::PointerSet {
            accel_speed,
            accel_profile,
            natural_scroll,
            left_handed,
            middle_emulation,
            scroll_factor,
        } => {
            if let Err(err) = validate_accel_speed(accel_speed) {
                return ControlResponse::err(err);
            }
            if let Err(err) = validate_scroll_factor(scroll_factor) {
                return ControlResponse::err(err);
            }
            match state.update_input_override(|ov| {
                let ptr = ov
                    .pointer
                    .get_or_insert_with(PointerConfigOverride::default);
                if let Some(v) = accel_speed {
                    ptr.accel_speed = Some(v);
                }
                if let Some(v) = accel_profile {
                    ptr.accel_profile = Some(v);
                }
                if let Some(v) = natural_scroll {
                    ptr.natural_scroll = Some(v);
                }
                if let Some(v) = left_handed {
                    ptr.left_handed = Some(v);
                }
                if let Some(v) = middle_emulation {
                    ptr.middle_emulation = Some(v);
                }
                if let Some(v) = scroll_factor {
                    ptr.scroll_factor = Some(v);
                }
            }) {
                Ok(snap) => match serde_json::to_value(&snap.config.pointer) {
                    Ok(data) => ControlResponse::ok_data("Pointer settings updated", data),
                    Err(err) => {
                        ControlResponse::err(format!("failed to serialize pointer config: {err}"))
                    }
                },
                Err(err) => ControlResponse::err(format!("failed to persist input.toml: {err}")),
            }
        }
        InputCommand::CursorSet { theme, size } => {
            if let Some(ref raw_theme) = theme {
                let trimmed = raw_theme.trim();
                if !trimmed.is_empty() && !crate::xwayland::is_valid_cursor_theme(trimmed) {
                    return ControlResponse::err(
                        "invalid cursor theme name (must be <= 128 bytes and contain no control characters, '=', '/', '\\', or '.'/'..')",
                    );
                }
            }
            if let Some(sz) = size
                && !(MIN_CURSOR_SIZE..=MAX_CURSOR_SIZE).contains(&sz)
            {
                return ControlResponse::err(format!(
                    "cursor size {sz} out of range ({MIN_CURSOR_SIZE}..={MAX_CURSOR_SIZE})"
                ));
            }
            match state.update_input_override(|ov| {
                let cur = ov.cursor.get_or_insert_with(CursorConfigOverride::default);
                if let Some(v) = theme {
                    cur.theme = Some(v.trim().to_owned());
                }
                if let Some(v) = size {
                    cur.size = Some(v);
                }
            }) {
                Ok(_) => {
                    let cursor = state.public_compositor_snapshot().input.cursor;
                    match serde_json::to_value(&cursor) {
                        Ok(data) => ControlResponse::ok_data("Cursor settings updated", data),
                        Err(err) => ControlResponse::err(format!(
                            "failed to serialize cursor snapshot: {err}"
                        )),
                    }
                }
                Err(err) => ControlResponse::err(format!("failed to persist input.toml: {err}")),
            }
        }
    }
}

fn relay_shell_command(
    state: &mut KylverState,
    target: &str,
    action: &str,
    args: &[String],
) -> DispatchOutcome {
    if target.trim() == SYNC_SHELL_COMMAND_TARGET {
        return DispatchOutcome::Immediate(ControlResponse::err("reserved internal shell target"));
    }
    if !state.shell.is_connected() {
        return DispatchOutcome::Immediate(ControlResponse::err("kylver-shell is not connected"));
    }
    let args_json = serde_json::to_string(args).unwrap_or_else(|_| "[]".to_owned());
    let seq = state.shell.next_command_seq();
    state
        .shell
        .send_shell_command(seq, target, action, &args_json);
    DispatchOutcome::Relayed {
        seq,
        timeout: SHELL_REPLY_TIMEOUT,
    }
}

fn handle_sync_command(state: &mut KylverState, command: SyncCommand) -> DispatchOutcome {
    if let Err(msg) = command.validate() {
        return DispatchOutcome::Immediate(ControlResponse::err(msg));
    }
    if !state.shell.is_connected() {
        return DispatchOutcome::Immediate(ControlResponse::err(
            "kylver-shell is not connected; start kylver-shell to run external app sync",
        ));
    }
    let args_json = match serde_json::to_string(&command) {
        Ok(json) => json,
        Err(err) => {
            return DispatchOutcome::Immediate(ControlResponse::err(format!(
                "failed to serialize sync command: {err}"
            )));
        }
    };
    if args_json.len() > MAX_INLINE_SHELL_COMMAND_ARGS_BYTES {
        return DispatchOutcome::Immediate(ControlResponse::err(
            "sync command payload exceeds maximum inline Wayland command size",
        ));
    }
    let seq = state.shell.next_command_seq();
    state.shell.send_shell_command(
        seq,
        SYNC_SHELL_COMMAND_TARGET,
        SYNC_SHELL_COMMAND_ACTION,
        &args_json,
    );
    DispatchOutcome::Relayed {
        seq,
        timeout: SYNC_SHELL_REPLY_TIMEOUT,
    }
}

fn handle_theme_command(state: &mut KylverState, command: ThemeCommand) -> ControlResponse {
    match command {
        ThemeCommand::Get => {
            let snap = state.theme_store.snapshot();
            ControlResponse::ok_data(
                "theme",
                json!({
                    "tokens": snap.tokens,
                    "active_preset": snap.active_preset,
                    "revision": snap.revision,
                }),
            )
        }
        ThemeCommand::List => {
            let snap = state.theme_store.snapshot();
            ControlResponse::ok_data(
                "themes",
                json!({
                    "themes": state.theme_store.available_themes(),
                    "active": snap.active_preset,
                }),
            )
        }
        ThemeCommand::Reload => {
            let snap = state.reload_theme();
            ControlResponse::ok_data(
                format!(
                    "Theme reloaded ({}, rev {})",
                    snap.tokens.name, snap.revision
                ),
                json!({
                    "name": snap.tokens.name,
                    "active_preset": snap.active_preset,
                    "revision": snap.revision,
                }),
            )
        }
        ThemeCommand::Set { name } => match state.set_theme_preset(&name) {
            Ok(snap) => ControlResponse::ok_data(
                format!("Theme set to {}", snap.tokens.name),
                json!({
                    "name": snap.tokens.name,
                    "active_preset": snap.active_preset,
                    "revision": snap.revision,
                }),
            ),
            Err(err) => ControlResponse::err(err),
        },
        ThemeCommand::Roundness { percent } => {
            let snap = state.set_theme_roundness(percent);
            let roundness_percent = (snap.tokens.roundness * 100.0).round() as u16;
            ControlResponse::ok_data(
                format!("Theme roundness set to {roundness_percent}%"),
                json!({
                    "roundness_percent": roundness_percent,
                    "roundness": snap.tokens.roundness,
                    "revision": snap.revision,
                }),
            )
        }
    }
}

fn handle_decoration_command(
    state: &mut KylverState,
    command: DecorationCommand,
) -> ControlResponse {
    match command {
        DecorationCommand::Get => ControlResponse::ok_data(
            "decoration",
            json!({
                "active_decoration": state.decoration_registry.active_id(),
                "loaded": state.decoration_registry.is_plugin_loaded(),
                "revision": state.decoration_registry.revision(),
            }),
        ),
        DecorationCommand::List => ControlResponse::ok_data(
            "decorations",
            json!({
                "decorations": state.decoration_registry.ordered_decoration_ids(),
                "active": state.decoration_registry.active_id(),
            }),
        ),
        DecorationCommand::Set { id } => match state.set_decoration_pack(&id) {
            Ok(canonical) => ControlResponse::ok_data(
                format!("Decoration set to {canonical}"),
                json!({
                    "active_decoration": canonical,
                    "revision": state.decoration_registry.revision(),
                }),
            ),
            Err(err) => ControlResponse::err(err),
        },
        DecorationCommand::Reload => {
            state.reload_decorations();
            ControlResponse::ok_data(
                format!(
                    "Decorations reloaded ({}, rev {})",
                    state.decoration_registry.active_id(),
                    state.decoration_registry.revision()
                ),
                json!({
                    "active_decoration": state.decoration_registry.active_id(),
                    "decorations": state.decoration_registry.ordered_decoration_ids(),
                    "revision": state.decoration_registry.revision(),
                }),
            )
        }
    }
}

fn handle_wallpaper_command(state: &mut KylverState, command: WallpaperCommand) -> DispatchOutcome {
    match command {
        WallpaperCommand::Get => {
            let snap = state.theme_store.snapshot();
            DispatchOutcome::Immediate(ControlResponse::ok_data(
                "wallpaper",
                json!({
                    "wallpaper": snap.tokens.wallpaper,
                    "fit": snap.tokens.wallpaper_fit.as_str(),
                    "theme": snap.active_preset,
                    "revision": snap.revision,
                }),
            ))
        }
        WallpaperCommand::List { all } => {
            let snap = state.theme_store.snapshot();
            let active = snap.tokens.wallpaper.as_deref();
            let entries: Vec<serde_json::Value> = state
                .list_wallpapers(all)
                .into_iter()
                .map(|entry| {
                    let path_str = entry.path.to_string_lossy().into_owned();
                    let is_active = active.is_some_and(|a| a == path_str);
                    json!({
                        "path": path_str,
                        "filename": entry.filename,
                        "label": entry.label,
                        "theme_slug": entry.theme_slug,
                        "is_user": entry.is_user,
                        "is_active": is_active,
                    })
                })
                .collect();
            DispatchOutcome::Immediate(ControlResponse::ok_data(
                "wallpapers",
                json!({
                    "wallpapers": entries,
                    "active": snap.tokens.wallpaper,
                    "theme": snap.active_preset,
                }),
            ))
        }
        WallpaperCommand::Set { path, fit } => {
            let parsed_fit = match fit.as_deref() {
                Some(raw) => match WallpaperFit::parse_str(raw) {
                    Some(f) => Some(f),
                    None => {
                        return DispatchOutcome::Immediate(ControlResponse::err(format!(
                            "unknown wallpaper fit mode `{raw}` (expected cover, contain, stretch, or center)"
                        )));
                    }
                },
                None => None,
            };
            match state.set_wallpaper(&path, parsed_fit) {
                Ok(snap) => DispatchOutcome::Immediate(ControlResponse::ok_data(
                    format!(
                        "Wallpaper set to {}",
                        snap.tokens.wallpaper.as_deref().unwrap_or(&path)
                    ),
                    json!({
                        "wallpaper": snap.tokens.wallpaper,
                        "fit": snap.tokens.wallpaper_fit.as_str(),
                        "theme": snap.active_preset,
                        "revision": snap.revision,
                    }),
                )),
                Err(err) => DispatchOutcome::Immediate(ControlResponse::err(err)),
            }
        }
        WallpaperCommand::Next => match state.cycle_wallpaper(1) {
            Ok(snap) => DispatchOutcome::Immediate(ControlResponse::ok_data(
                format!(
                    "Wallpaper set to {}",
                    snap.tokens.wallpaper.as_deref().unwrap_or("none")
                ),
                json!({
                    "wallpaper": snap.tokens.wallpaper,
                    "fit": snap.tokens.wallpaper_fit.as_str(),
                    "theme": snap.active_preset,
                    "revision": snap.revision,
                }),
            )),
            Err(err) => DispatchOutcome::Immediate(ControlResponse::err(err)),
        },
        WallpaperCommand::Prev => match state.cycle_wallpaper(-1) {
            Ok(snap) => DispatchOutcome::Immediate(ControlResponse::ok_data(
                format!(
                    "Wallpaper set to {}",
                    snap.tokens.wallpaper.as_deref().unwrap_or("none")
                ),
                json!({
                    "wallpaper": snap.tokens.wallpaper,
                    "fit": snap.tokens.wallpaper_fit.as_str(),
                    "theme": snap.active_preset,
                    "revision": snap.revision,
                }),
            )),
            Err(err) => DispatchOutcome::Immediate(ControlResponse::err(err)),
        },
        WallpaperCommand::Clear => {
            let snap = state.clear_wallpaper();
            DispatchOutcome::Immediate(ControlResponse::ok_data(
                "Wallpaper cleared",
                json!({
                    "wallpaper": snap.tokens.wallpaper,
                    "theme": snap.active_preset,
                    "revision": snap.revision,
                }),
            ))
        }
        WallpaperCommand::Picker => relay_shell_command(
            state,
            "luau-modal",
            "toggle",
            &["kylver.wallpaper-picker".to_owned()],
        ),
    }
}

fn handle_monitor_command(state: &mut KylverState, command: MonitorCommand) -> ControlResponse {
    match command {
        MonitorCommand::List => {
            let outputs = state.ordered_output_summaries();
            match serde_json::to_value(&outputs) {
                Ok(data) => ControlResponse::ok_data("monitors", data),
                Err(err) => ControlResponse::err(format!("failed to serialize monitors: {err}")),
            }
        }
        MonitorCommand::Get { name } => {
            let outputs = state.ordered_output_summaries();
            let target = if let Some(ref requested) = name
                && !requested.trim().is_empty()
            {
                let trimmed = requested.trim();
                match outputs.into_iter().find(|out| out.name == trimmed) {
                    Some(found) => found,
                    None => {
                        return ControlResponse::err(format!(
                            "unknown monitor `{trimmed}` (connected: {})",
                            state.outputs.connected_names().join(", ")
                        ));
                    }
                }
            } else {
                match outputs
                    .iter()
                    .find(|out| out.focused)
                    .or_else(|| outputs.first())
                    .cloned()
                {
                    Some(found) => found,
                    None => return ControlResponse::err("no connected monitors"),
                }
            };
            match serde_json::to_value(&target) {
                Ok(data) => ControlResponse::ok_data(target.name, data),
                Err(err) => ControlResponse::err(format!("failed to serialize monitor: {err}")),
            }
        }
        MonitorCommand::Set {
            name,
            width,
            height,
            refresh_mhz,
            scale_120,
            transform,
            x,
            y,
            mirror_of,
            enabled,
            vrr,
            tearing,
        } => match state.apply_monitor_set(
            &name,
            width,
            height,
            refresh_mhz,
            scale_120,
            transform,
            x,
            y,
            mirror_of,
            enabled,
            vrr,
            tearing,
        ) {
            Ok(updated) => match serde_json::to_value(&updated) {
                Ok(data) => ControlResponse::ok_data(
                    format!(
                        "Monitor {} set to {}x{}@{:.2}Hz (scale {:.2}x, rot {}°, {}, vrr {}, tearing {})",
                        updated.name,
                        updated.width,
                        updated.height,
                        f64::from(updated.refresh_mhz) / 1000.0,
                        f64::from(updated.scale_120) / 120.0,
                        u16::from(updated.transform % 4) * 90,
                        if updated.enabled {
                            "enabled"
                        } else {
                            "disabled"
                        },
                        updated.vrr,
                        updated.tearing.as_str(),
                    ),
                    data,
                ),
                Err(err) => ControlResponse::err(format!("failed to serialize monitor: {err}")),
            },
            Err(err) => ControlResponse::err(err),
        },
    }
}

fn handle_night_light_command(
    state: &mut KylverState,
    command: NightLightCommand,
) -> ControlResponse {
    let is_get = matches!(command, NightLightCommand::Get);
    let snapshot = match state.apply_night_light_command(command) {
        Ok(snap) => snap,
        Err(err) => return ControlResponse::err(err),
    };
    let message = if is_get {
        "night-light".to_owned()
    } else if snapshot.enabled {
        format!(
            "Night Light enabled ({}K, mode: {})",
            snapshot.target_night_kelvin, snapshot.mode
        )
    } else {
        format!("Night Light disabled (mode: {})", snapshot.mode)
    };
    match serde_json::to_value(&snapshot) {
        Ok(data) => ControlResponse::ok_data(message, data),
        Err(err) => ControlResponse::err(format!("failed to serialize night-light status: {err}")),
    }
}

/// Maximum nesting depth when converting JSON IPC arguments into [`LayoutValue`].
const MAX_JSON_LAYOUT_VALUE_DEPTH: usize = 16;

fn json_to_layout_value(value: serde_json::Value, depth: usize) -> LayoutValue {
    if depth >= MAX_JSON_LAYOUT_VALUE_DEPTH {
        return LayoutValue::Null;
    }
    match value {
        serde_json::Value::Null => LayoutValue::Null,
        serde_json::Value::Bool(b) => LayoutValue::Bool(b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                LayoutValue::Int(i)
            } else if let Some(u) = n.as_u64() {
                if let Ok(i) = i64::try_from(u) {
                    LayoutValue::Int(i)
                } else {
                    LayoutValue::Float(u as f64)
                }
            } else if let Some(f) = n.as_f64() {
                LayoutValue::Float(f)
            } else {
                LayoutValue::Null
            }
        }
        serde_json::Value::String(s) => LayoutValue::String(s),
        serde_json::Value::Array(items) => LayoutValue::List(
            items
                .into_iter()
                .map(|item| json_to_layout_value(item, depth + 1))
                .collect(),
        ),
        serde_json::Value::Object(map) => LayoutValue::Map(
            map.into_iter()
                .map(|(k, v)| (k, json_to_layout_value(v, depth + 1)))
                .collect(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_json_values_to_layout_values() {
        assert_eq!(json_to_layout_value(json!(null), 0), LayoutValue::Null);
        assert_eq!(
            json_to_layout_value(json!(true), 0),
            LayoutValue::Bool(true)
        );
        assert_eq!(json_to_layout_value(json!(-42), 0), LayoutValue::Int(-42));
        assert_eq!(
            json_to_layout_value(json!(0.75), 0),
            LayoutValue::Float(0.75)
        );
        assert_eq!(
            json_to_layout_value(json!("+10%"), 0),
            LayoutValue::String("+10%".to_owned())
        );
        assert_eq!(
            json_to_layout_value(json!([1, "a", false]), 0),
            LayoutValue::List(vec![
                LayoutValue::Int(1),
                LayoutValue::String("a".to_owned()),
                LayoutValue::Bool(false),
            ])
        );
        assert_eq!(
            json_to_layout_value(json!({ "k": 3 }), 0),
            LayoutValue::Map(BTreeMap::from([("k".to_owned(), LayoutValue::Int(3))]))
        );
        assert_eq!(
            json_to_layout_value(json!("too-deep"), MAX_JSON_LAYOUT_VALUE_DEPTH),
            LayoutValue::Null
        );
    }

    #[test]
    fn bundled_keybinds_workflow_dispatches_niri_scroll_and_preserves_master_bindings() {
        use kylver_core::{Direction, KeyChord};
        use kylver_luau::{LuauWorkflowPlugin, WorkflowContext};

        let keybinds_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows/keybinds");
        let plugin = LuauWorkflowPlugin::load_dir(&keybinds_dir).expect("load bundled keybinds");

        let scroll_ctx = WorkflowContext {
            terminal: "foot".to_owned(),
            focused_id: Some(WindowId(1)),
            window_count: 3,
            master_ratio: 0.55,
            focused_floating: false,
            active_layout: "kylver.scroll".to_owned(),
            overview_active: false,
        };
        let master_ctx = WorkflowContext {
            active_layout: "kylver.master".to_owned(),
            ..scroll_ctx.clone()
        };

        let trigger = |spec: &str, ctx: &WorkflowContext| -> Vec<Action> {
            plugin
                .trigger(&KeyChord::parse(spec).expect("parse chord"), ctx)
                .expect("trigger chord")
                .unwrap_or_default()
        };

        let layout_cmd = |command: &str, pairs: &[(&str, &str)]| -> Action {
            Action::LayoutCommand {
                command: command.to_owned(),
                args: pairs
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), LayoutValue::String((*v).to_owned())))
                    .collect(),
            }
        };

        // Global across all layouts
        for ctx in [&scroll_ctx, &master_ctx] {
            assert_eq!(trigger("Mod+W", ctx), vec![Action::CloseFocused]);
            assert_eq!(trigger("Mod+O", ctx), vec![Action::ToggleOverview]);
            assert_eq!(trigger("Mod+S", ctx), vec![Action::StashFocused]);
            assert_eq!(trigger("Mod+Shift+F", ctx), vec![Action::ToggleFullscreen]);
            assert_eq!(trigger("Mod+V", ctx), vec![Action::ToggleFocusedFloating]);
            assert_eq!(
                trigger("Mod+Ctrl+V", ctx),
                vec![Action::SwitchFocusBetweenFloatingAndTiling]
            );
            assert_eq!(
                trigger("Mod+Shift+V", ctx),
                vec![Action::OpenShellModal {
                    modal_id: "kylver.clipboard".to_owned(),
                    args_json: None,
                }]
            );
            assert_eq!(
                trigger("Mod+Prior", ctx),
                vec![Action::FocusWorkspaceDelta(-1)]
            );
            assert_eq!(trigger("Mod+U", ctx), vec![Action::FocusWorkspaceDelta(-1)]);
            assert_eq!(
                trigger("Mod+Next", ctx),
                vec![Action::FocusWorkspaceDelta(1)]
            );
            assert_eq!(trigger("Mod+I", ctx), vec![Action::FocusWorkspaceDelta(1)]);
            assert_eq!(trigger("Mod+Space", ctx), vec![Action::ToggleLauncher]);
            assert_eq!(
                trigger("Mod+Shift+W", ctx),
                vec![Action::OpenWallpaperPicker]
            );
            assert_eq!(trigger("Mod+Ctrl+Space", ctx), vec![Action::NextWallpaper]);
            assert_eq!(
                trigger("Print", ctx),
                vec![Action::OpenCaptureOverlay {
                    mode: Some("screenshot".to_owned()),
                }]
            );
            assert_eq!(
                trigger("Mod+Shift+S", ctx),
                vec![Action::OpenCaptureOverlay {
                    mode: Some("screenshot".to_owned()),
                }]
            );
            assert_eq!(
                trigger("Mod+Shift+R", ctx),
                vec![Action::ToggleScreenRecording]
            );
            assert_eq!(
                trigger("Mod+Return", ctx),
                vec![Action::Spawn {
                    program: "foot".to_owned(),
                    args: Vec::new(),
                }]
            );
            assert_eq!(trigger("Mod+1", ctx), vec![Action::SwitchWorkspace(1)]);
            assert_eq!(trigger("Mod+9", ctx), vec![Action::SwitchWorkspace(9)]);
            assert_eq!(trigger("Mod+0", ctx), vec![Action::SwitchWorkspace(10)]);
            assert_eq!(
                trigger("Mod+Shift+3", ctx),
                vec![Action::MoveFocusedToWorkspace(3)]
            );
            assert_eq!(
                trigger("Mod+Shift+9", ctx),
                vec![Action::MoveFocusedToWorkspace(9)]
            );
            assert_eq!(
                trigger("Mod+Shift+0", ctx),
                vec![Action::MoveFocusedToWorkspace(10)]
            );
            assert_eq!(trigger("Mod+Tab", ctx), vec![Action::FocusNext]);
            assert_eq!(trigger("Mod+Shift+Tab", ctx), vec![Action::FocusPrev]);
            assert_eq!(trigger("Mod+Shift+Return", ctx), vec![Action::SwapMaster]);
            assert_eq!(
                trigger("Mod+Shift+E", ctx),
                vec![Action::OpenShellModal {
                    modal_id: "menu.confirm".to_owned(),
                    args_json: Some(r#"{"action":"logout"}"#.to_owned()),
                }]
            );
        }

        // Layout-aware arrows & Mod+F
        assert_eq!(
            trigger("Mod+Left", &scroll_ctx),
            vec![Action::FocusDirection(Direction::Left)]
        );
        assert_eq!(
            trigger("Mod+Right", &scroll_ctx),
            vec![Action::FocusDirection(Direction::Right)]
        );
        assert_eq!(
            trigger("Mod+Up", &scroll_ctx),
            vec![Action::FocusDirection(Direction::Up)]
        );
        assert_eq!(
            trigger("Mod+Down", &scroll_ctx),
            vec![Action::FocusDirection(Direction::Down)]
        );
        assert_eq!(
            trigger("Mod+Left", &master_ctx),
            vec![Action::ResizeFocused { dx: -64.0, dy: 0.0 }]
        );
        assert_eq!(
            trigger("Mod+Right", &master_ctx),
            vec![Action::ResizeFocused { dx: 64.0, dy: 0.0 }]
        );
        assert_eq!(
            trigger("Mod+Up", &master_ctx),
            vec![Action::ResizeFocused { dx: 0.0, dy: -64.0 }]
        );
        assert_eq!(
            trigger("Mod+Down", &master_ctx),
            vec![Action::ResizeFocused { dx: 0.0, dy: 64.0 }]
        );
        assert_eq!(
            trigger("Mod+F", &scroll_ctx),
            vec![layout_cmd("maximize_column", &[])]
        );
        assert_eq!(
            trigger("Mod+F", &master_ctx),
            vec![Action::ToggleFocusedFloating]
        );

        // Vim directional focus & Ctrl directional move
        assert_eq!(
            trigger("Mod+H", &scroll_ctx),
            vec![Action::FocusDirection(Direction::Left)]
        );
        assert_eq!(
            trigger("Mod+L", &scroll_ctx),
            vec![Action::FocusDirection(Direction::Right)]
        );
        assert_eq!(
            trigger("Mod+J", &scroll_ctx),
            vec![Action::FocusDirection(Direction::Down)]
        );
        assert_eq!(
            trigger("Mod+K", &scroll_ctx),
            vec![Action::FocusDirection(Direction::Up)]
        );
        assert_eq!(
            trigger("Mod+Ctrl+H", &scroll_ctx),
            vec![Action::MoveDirection(Direction::Left)]
        );
        assert_eq!(
            trigger("Mod+Ctrl+L", &scroll_ctx),
            vec![Action::MoveDirection(Direction::Right)]
        );
        assert_eq!(
            trigger("Mod+Ctrl+J", &scroll_ctx),
            vec![Action::MoveDirection(Direction::Down)]
        );
        assert_eq!(
            trigger("Mod+Ctrl+K", &scroll_ctx),
            vec![Action::MoveDirection(Direction::Up)]
        );
        assert_eq!(
            trigger("Mod+Ctrl+Left", &scroll_ctx),
            vec![Action::MoveDirection(Direction::Left)]
        );
        assert_eq!(
            trigger("Mod+Ctrl+Right", &scroll_ctx),
            vec![Action::MoveDirection(Direction::Right)]
        );
        assert_eq!(
            trigger("Mod+Ctrl+Down", &scroll_ctx),
            vec![Action::MoveDirection(Direction::Down)]
        );
        assert_eq!(
            trigger("Mod+Ctrl+Up", &scroll_ctx),
            vec![Action::MoveDirection(Direction::Up)]
        );

        // Niri-ergonomic scroll commands (active on kylver.scroll, empty on master)
        assert_eq!(
            trigger("Mod+Home", &scroll_ctx),
            vec![layout_cmd("focus_column_first", &[])]
        );
        assert_eq!(
            trigger("Mod+End", &scroll_ctx),
            vec![layout_cmd("focus_column_last", &[])]
        );
        assert_eq!(
            trigger("Mod+bracketleft", &scroll_ctx),
            vec![layout_cmd("consume_or_expel_left", &[])]
        );
        assert_eq!(
            trigger("Mod+bracketright", &scroll_ctx),
            vec![layout_cmd("consume_or_expel_right", &[])]
        );
        assert_eq!(
            trigger("Mod+R", &scroll_ctx),
            vec![layout_cmd("switch_preset_column_width", &[])]
        );
        assert_eq!(
            trigger("Mod+minus", &scroll_ctx),
            vec![layout_cmd("set_column_width", &[("spec", "-10%")])]
        );
        assert_eq!(
            trigger("Mod+equal", &scroll_ctx),
            vec![layout_cmd("set_column_width", &[("spec", "+10%")])]
        );
        assert_eq!(
            trigger("Mod+Shift+minus", &scroll_ctx),
            vec![layout_cmd("set_window_height", &[("spec", "-10%")])]
        );
        assert_eq!(
            trigger("Mod+Shift+equal", &scroll_ctx),
            vec![layout_cmd("set_window_height", &[("spec", "+10%")])]
        );
        assert_eq!(
            trigger("Mod+Ctrl+F", &scroll_ctx),
            vec![layout_cmd("expand_column_to_available_width", &[])]
        );
        assert_eq!(
            trigger("Mod+C", &scroll_ctx),
            vec![layout_cmd("center_column", &[])]
        );
        assert_eq!(
            trigger("Mod+Ctrl+C", &scroll_ctx),
            vec![layout_cmd("center_visible_columns", &[])]
        );
        assert_eq!(
            trigger("Mod+T", &scroll_ctx),
            vec![layout_cmd("toggle_column_tabbed_display", &[])]
        );
        assert_eq!(
            trigger("Mod+Ctrl+Prior", &scroll_ctx),
            vec![layout_cmd("move_column_to_workspace", &[("target", "up")])]
        );
        assert_eq!(
            trigger("Mod+Ctrl+Next", &scroll_ctx),
            vec![layout_cmd(
                "move_column_to_workspace",
                &[("target", "down")]
            )]
        );
        // Scroll-only chords MUST return `Ok(None)` on non-scroll layouts so they pass through
        // cleanly to Wayland clients instead of being swallowed.
        for scroll_only_chord in [
            "Mod+Home",
            "Mod+End",
            "Mod+bracketleft",
            "Mod+bracketright",
            "Mod+R",
            "Mod+minus",
            "Mod+equal",
            "Mod+Shift+minus",
            "Mod+Shift+equal",
            "Mod+Ctrl+F",
            "Mod+C",
            "Mod+Ctrl+C",
            "Mod+T",
            "Mod+Ctrl+Prior",
            "Mod+Ctrl+Next",
        ] {
            let chord = KeyChord::parse(scroll_only_chord).expect("parse scroll-only chord");
            assert!(
                plugin
                    .trigger(&chord, &master_ctx)
                    .expect("trigger scroll-only chord")
                    .is_none(),
                "{scroll_only_chord} must pass through (return None) on non-scroll layouts"
            );
        }
    }

    #[test]
    fn overview_and_layout_command_ipc_handlers_update_state_and_snapshot() {
        use kylver_core::Size;
        use smithay::reexports::wayland_server::Display;

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-ipc-unit-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let w1 = state.core.allocate_window_id();
        let w2 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w1 });
        state.dispatch(Action::WindowMetadataChanged {
            id: w1,
            app_id: "org.mozilla.firefox".to_owned(),
            title: "Firefox Browser".to_owned(),
        });
        state.dispatch(Action::WindowAdded { id: w2 });
        state.dispatch(Action::WindowMetadataChanged {
            id: w2,
            app_id: "code-oss".to_owned(),
            title: "kylver-de — Code".to_owned(),
        });

        // Initially inactive: snapshot.overview is None and SetFilter returns an error.
        assert_eq!(state.compositor_snapshot().overview, None);
        let DispatchOutcome::Immediate(inactive_err) = handle_request(
            &mut state,
            ControlRequest::Overview {
                action: OverviewAction::SetFilter {
                    query: "fire".to_owned(),
                },
            },
        ) else {
            panic!("expected immediate Err response for SetFilter while overview is inactive");
        };
        assert!(matches!(inactive_err, ControlResponse::Err { .. }));

        // Open overview via IPC and verify both IPC payload and compositor_snapshot().overview.
        let DispatchOutcome::Immediate(ControlResponse::Ok { message, data }) = handle_request(
            &mut state,
            ControlRequest::Overview {
                action: OverviewAction::Open,
            },
        ) else {
            panic!("expected immediate Ok response for Overview::Open");
        };
        assert_eq!(message.as_deref(), Some("Overview opened"));
        let open_data = data.expect("overview open data");
        assert_eq!(open_data["active"], json!(true));
        assert_eq!(open_data["workspace"], json!(1));
        assert_eq!(open_data["selected_window_id"], json!(w2.0));
        assert_eq!(open_data["window_ids"], json!([w1.0, w2.0]));
        assert_eq!(open_data["filter_query"], json!(""));
        assert_eq!(open_data["total_window_count"], json!(2));
        let open_ov = state.compositor_snapshot().overview.expect("open overview");
        assert!(open_ov.active);
        assert_eq!(open_ov.workspace, 1);
        assert_eq!(open_ov.selected_window_id, Some(w2.0));
        assert_eq!(open_ov.window_ids, vec![w1.0, w2.0]);
        assert!(open_ov.filter_query.is_empty());
        assert_eq!(open_ov.total_window_count, 2);
        assert!(open_ov.ghost_app_ids.is_empty());
        assert_eq!(open_ov.selected_ghost_app_id, None);
        assert_eq!(open_ov.stashed_window_count, 0);

        // SetFilter narrows visible window_ids while preserving total_window_count.
        let DispatchOutcome::Immediate(ControlResponse::Ok { message, data }) = handle_request(
            &mut state,
            ControlRequest::Overview {
                action: OverviewAction::SetFilter {
                    query: "firefox".to_owned(),
                },
            },
        ) else {
            panic!("expected immediate Ok response for Overview::SetFilter");
        };
        assert_eq!(message.as_deref(), Some("Overview filter updated"));
        let filtered_data = data.expect("overview filtered data");
        assert_eq!(filtered_data["active"], json!(true));
        assert_eq!(filtered_data["selected_window_id"], json!(w1.0));
        assert_eq!(filtered_data["window_ids"], json!([w1.0]));
        assert_eq!(filtered_data["filter_query"], json!("firefox"));
        assert_eq!(filtered_data["total_window_count"], json!(2));
        let filt_ov = state
            .compositor_snapshot()
            .overview
            .expect("filtered overview");
        assert!(filt_ov.active);
        assert_eq!(filt_ov.workspace, 1);
        assert_eq!(filt_ov.selected_window_id, Some(w1.0));
        assert_eq!(filt_ov.window_ids, vec![w1.0]);
        assert_eq!(filt_ov.filter_query, "firefox");
        assert_eq!(filt_ov.total_window_count, 2);
        assert!(filt_ov.ghost_app_ids.is_empty());
        assert_eq!(filt_ov.selected_ghost_app_id, None);

        // Clearing filter via empty/whitespace SetFilter restores all windows.
        let DispatchOutcome::Immediate(ControlResponse::Ok { message, data }) = handle_request(
            &mut state,
            ControlRequest::Overview {
                action: OverviewAction::SetFilter {
                    query: "   ".to_owned(),
                },
            },
        ) else {
            panic!("expected immediate Ok response for Overview::SetFilter clear");
        };
        assert_eq!(message.as_deref(), Some("Cleared overview filter"));
        let cleared_data = data.expect("overview cleared data");
        assert_eq!(cleared_data["window_ids"], json!([w1.0, w2.0]));
        assert_eq!(cleared_data["filter_query"], json!(""));
        assert_eq!(cleared_data["total_window_count"], json!(2));

        // Toggle closes overview and must clear selected_window_id / window_ids / filter fields.
        let DispatchOutcome::Immediate(ControlResponse::Ok { message, data }) = handle_request(
            &mut state,
            ControlRequest::Overview {
                action: OverviewAction::Toggle,
            },
        ) else {
            panic!("expected immediate Ok response for Overview::Toggle");
        };
        assert_eq!(message.as_deref(), Some("Overview closed"));
        let closed_data = data.expect("overview closed data");
        assert_eq!(closed_data["active"], json!(false));
        assert_eq!(closed_data["selected_window_id"], json!(null));
        assert_eq!(closed_data["window_ids"], json!([]));
        assert_eq!(closed_data["filter_query"], json!(""));
        assert_eq!(closed_data["total_window_count"], json!(0));
        assert_eq!(state.compositor_snapshot().overview, None);

        // Open then explicitly close with confirm = false (cancel).
        let _ = handle_request(
            &mut state,
            ControlRequest::Overview {
                action: OverviewAction::Open,
            },
        );
        let DispatchOutcome::Immediate(ControlResponse::Ok { message, data }) = handle_request(
            &mut state,
            ControlRequest::Overview {
                action: OverviewAction::Close { confirm: false },
            },
        ) else {
            panic!("expected immediate Ok response for Overview::Close");
        };
        assert_eq!(message.as_deref(), Some("Overview cancelled"));
        let cancel_data = data.expect("overview cancel data");
        assert_eq!(cancel_data["active"], json!(false));
        assert_eq!(cancel_data["selected_window_id"], json!(null));
        assert_eq!(cancel_data["window_ids"], json!([]));
        assert_eq!(state.compositor_snapshot().overview, None);

        // Valid LayoutCommand dispatches cleanly and returns metadata.
        let DispatchOutcome::Immediate(ControlResponse::Ok { message, data }) = handle_request(
            &mut state,
            ControlRequest::LayoutCommand {
                command: "set_column_width".to_owned(),
                args: BTreeMap::from([("spec".to_owned(), json!("+10%"))]),
            },
        ) else {
            panic!("expected immediate Ok response for valid LayoutCommand");
        };
        assert_eq!(
            message.as_deref(),
            Some("Dispatched layout command set_column_width")
        );
        let cmd_data = data.expect("layout command data");
        assert_eq!(cmd_data["command"], json!("set_column_width"));
        assert_eq!(cmd_data["active_workspace"], json!(1));

        // Empty/whitespace LayoutCommand is rejected cleanly with Err.
        let DispatchOutcome::Immediate(err_resp) = handle_request(
            &mut state,
            ControlRequest::LayoutCommand {
                command: "   ".to_owned(),
                args: BTreeMap::new(),
            },
        ) else {
            panic!("expected immediate Err response for empty LayoutCommand");
        };
        assert!(matches!(err_resp, ControlResponse::Err { .. }));
    }

    #[test]
    fn workflow_reload_ipc_applies_keybinds_toml_overrides() {
        use kylver_core::{KeyChord, Size};
        use kylver_luau::{KeybindOverrides, WorkflowContext, WorkflowRegistry};
        use smithay::reexports::wayland_server::Display;

        let tmp = tempfile::tempdir().expect("tempdir");
        let keybinds_path = tmp.path().join("keybinds.toml");
        let workflows_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows");

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-ipc-workflow-reload-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            Some(&workflows_root),
            None,
        )
        .expect("init KylverState");

        state.workflow_registry = WorkflowRegistry::discover_with_keybinds_path(
            vec![workflows_root],
            Some(keybinds_path.clone()),
        );

        let ctx = WorkflowContext {
            terminal: "foot".to_owned(),
            focused_id: Some(WindowId(1)),
            window_count: 1,
            master_ratio: 0.55,
            focused_floating: false,
            active_layout: "kylver.master".to_owned(),
            overview_active: false,
        };

        // Initially Mod+Space triggers ToggleLauncher and Mod+D is unbound.
        assert_eq!(
            state
                .workflow_registry
                .dispatch_key(&KeyChord::parse("Mod+Space").expect("parse"), &ctx),
            Some(vec![Action::ToggleLauncher])
        );
        assert_eq!(
            state
                .workflow_registry
                .dispatch_key(&KeyChord::parse("Mod+D").expect("parse"), &ctx),
            None
        );

        // Write a keybinds.toml override rebinding launcher_toggle -> Mod+D and reload via IPC.
        let mut overrides = KeybindOverrides::default();
        overrides
            .bindings
            .insert("launcher_toggle".to_owned(), "Mod+D".to_owned());
        overrides
            .save_atomic(&keybinds_path)
            .expect("save keybinds.toml");

        let DispatchOutcome::Immediate(ControlResponse::Ok { message, data }) =
            handle_request(&mut state, ControlRequest::WorkflowReload)
        else {
            panic!("expected immediate Ok response for WorkflowReload");
        };
        assert_eq!(message.as_deref(), Some("Workflows reloaded"));
        let payload = data.expect("workflow reload payload");
        assert_eq!(payload["override_count"], json!(1));

        // After reload, Mod+D triggers ToggleLauncher and old default Mod+Space is unbound.
        assert_eq!(
            state
                .workflow_registry
                .dispatch_key(&KeyChord::parse("Mod+D").expect("parse"), &ctx),
            Some(vec![Action::ToggleLauncher])
        );
        assert_eq!(
            state
                .workflow_registry
                .dispatch_key(&KeyChord::parse("Mod+Space").expect("parse"), &ctx),
            None
        );
    }

    #[test]
    fn settings_ipc_spawns_when_closed_and_focuses_with_socket_ping_when_open() {
        use std::io::{BufRead, BufReader, Write as _};

        use kylver_core::Size;
        use smithay::reexports::wayland_server::Display;

        use crate::state::{
            SETTINGS_APP_ID, resolve_settings_binary_with, settings_socket_path_with,
        };

        // Pure path/binary resolver checks.
        let tmp = tempfile::tempdir().expect("tempdir");
        let fake_exe = tmp.path().join("kylver");
        let sibling_settings = tmp.path().join("kylver-settings");
        fs::write(&sibling_settings, b"").expect("create sibling marker");
        assert_eq!(
            resolve_settings_binary_with(Some("/opt/custom/kylver-settings"), Some(&fake_exe)),
            "/opt/custom/kylver-settings"
        );
        assert_eq!(
            resolve_settings_binary_with(Some("   "), Some(&fake_exe)),
            sibling_settings.to_string_lossy()
        );
        assert_eq!(
            resolve_settings_binary_with(None, Some(Path::new("/nonexistent/bin/kylver"))),
            "kylver-settings"
        );
        assert_eq!(
            settings_socket_path_with(Some(tmp.path())),
            tmp.path().join("kylver-settings.sock")
        );
        assert_eq!(
            settings_socket_path_with(None),
            kylver_protocol::ipc::private_fallback_runtime_dir().join("kylver-settings.sock")
        );

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-ipc-settings-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        // 1. When no settings window is open, ControlRequest::Settings spawns the resolved binary.
        state.settings_bin_override = Some("/bin/true".to_owned());
        let DispatchOutcome::Immediate(ControlResponse::Ok { message, data }) = handle_request(
            &mut state,
            ControlRequest::Settings {
                page: Some("bar".to_owned()),
            },
        ) else {
            panic!("expected immediate Ok response for Settings spawn");
        };
        assert_eq!(message.as_deref(), Some("Launched Kylver Settings"));
        let spawn_data = data.expect("settings spawn payload");
        assert_eq!(spawn_data["focused"], json!(false));
        assert_eq!(spawn_data["program"], json!("/bin/true"));
        assert_eq!(spawn_data["args"], json!(["bar"]));
        assert_eq!(
            state.spawned_commands,
            vec![("/bin/true".to_owned(), vec!["bar".to_owned()])]
        );

        // 2. When org.kylver.Settings is open on workspace 2, ControlRequest::Settings switches
        //    workspace, focuses it, and sends `{"op":"focus","page":"notifications"}\n` over the
        //    single-instance Unix socket without blocking.
        state.dispatch(Action::SwitchWorkspace(2));
        let settings_win = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: settings_win });
        state.dispatch(Action::WindowMetadataChanged {
            id: settings_win,
            app_id: SETTINGS_APP_ID.to_owned(),
            title: "Kylver Settings".to_owned(),
        });
        state.dispatch(Action::SwitchWorkspace(1));
        assert_eq!(state.core.active_workspace(), 1);

        let sock_path = tmp.path().join("kylver-settings.sock");
        let listener = UnixListener::bind(&sock_path).expect("bind mock settings socket");
        let receiver = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept focus ping");
            let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
            let mut line = String::new();
            reader.read_line(&mut line).expect("read focus line");
            let _ = stream.write_all(b"{\"ok\":true}\n");
            line
        });

        state.settings_socket_override = Some(sock_path);
        let DispatchOutcome::Immediate(ControlResponse::Ok { message, data }) = handle_request(
            &mut state,
            ControlRequest::Settings {
                page: Some("notifications".to_owned()),
            },
        ) else {
            panic!("expected immediate Ok response for Settings focus");
        };
        assert_eq!(message.as_deref(), Some("Focused Kylver Settings"));
        let focus_data = data.expect("settings focus payload");
        assert_eq!(focus_data["focused"], json!(true));
        assert_eq!(focus_data["window_id"], json!(settings_win.0));
        assert_eq!(focus_data["page"], json!("notifications"));
        assert_eq!(state.core.active_workspace(), 2);
        assert_eq!(state.core.focused_window(), Some(settings_win));

        let received = receiver.join().expect("receiver thread");
        let decoded: serde_json::Value =
            serde_json::from_str(received.trim()).expect("valid focus JSON");
        assert_eq!(decoded, json!({ "op": "focus", "page": "notifications" }));
    }

    #[test]
    fn shell_restart_request_dispatches_across_all_ownership_modes() {
        use kylver_core::Size;
        use smithay::reexports::wayland_server::Display;

        use crate::shell_supervisor::SupervisorStatus;

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-ipc-shell-restart-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        // 1. Disabled mode refuses restart and does not queue a pending restart.
        state.sync_shell_supervisor_telemetry(
            ShellOwnershipMode::Disabled,
            SupervisorStatus::Disabled,
            0,
        );
        let DispatchOutcome::Immediate(ControlResponse::Err { message }) =
            handle_request(&mut state, ControlRequest::ShellRestart)
        else {
            panic!("expected Err response for ShellRestart in Disabled mode");
        };
        assert_eq!(message, "kylver-shell is disabled (--no-shell)");
        assert!(!state.pending_shell_restart);

        // 2. ExternalSystemd mode returns a clear systemctl hint and does not queue a restart.
        state.sync_shell_supervisor_telemetry(
            ShellOwnershipMode::ExternalSystemd,
            SupervisorStatus::External,
            0,
        );
        let DispatchOutcome::Immediate(ControlResponse::Err { message }) =
            handle_request(&mut state, ControlRequest::ShellRestart)
        else {
            panic!("expected Err response for ShellRestart in ExternalSystemd mode");
        };
        assert_eq!(
            message,
            "shell is managed externally by systemd; run `systemctl --user restart kylver-shell.service`"
        );
        assert!(!state.pending_shell_restart);

        // 3. CompositorOwned mode queues `pending_shell_restart` and responds Ok.
        state.sync_shell_supervisor_telemetry(
            ShellOwnershipMode::CompositorOwned,
            SupervisorStatus::Idle,
            0,
        );
        let DispatchOutcome::Immediate(ControlResponse::Ok { message, .. }) =
            handle_request(&mut state, ControlRequest::ShellRestart)
        else {
            panic!("expected Ok response for ShellRestart in CompositorOwned mode");
        };
        assert_eq!(message.as_deref(), Some("kylver-shell restarted"));
        assert!(state.take_pending_shell_restart());
        assert!(!state.take_pending_shell_restart());
    }

    #[test]
    fn session_lock_gates_mutating_ipc_and_redacts_status() {
        use kylver_core::{SessionLockPhase, Size};
        use kylver_protocol::ipc::{BarAction, CompositorSnapshot, LauncherAction};
        use smithay::reexports::wayland_server::Display;

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-ipc-lock-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let win_id = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: win_id });
        state.dispatch(Action::WindowMetadataChanged {
            id: win_id,
            app_id: "org.example.Secret".to_owned(),
            title: "Sensitive Document".to_owned(),
        });

        // 1. Unlocked Status includes window summaries and reports locked == false.
        let DispatchOutcome::Immediate(ControlResponse::Ok {
            data: Some(unlocked_data),
            ..
        }) = handle_request(&mut state, ControlRequest::Status)
        else {
            panic!("expected Ok Status when unlocked");
        };
        let unlocked_snap: CompositorSnapshot =
            serde_json::from_value(unlocked_data).expect("decode unlocked snapshot");
        assert!(!unlocked_snap.locked);
        assert!(unlocked_snap.dpms_on);
        assert_eq!(unlocked_snap.windows.len(), 1);
        assert_eq!(unlocked_snap.focused_window_id, Some(win_id.0));

        // 2. Request Lock via IPC -> transitions to Locking.
        let DispatchOutcome::Immediate(ControlResponse::Ok {
            data: Some(lock_data),
            ..
        }) = handle_request(
            &mut state,
            ControlRequest::Lock {
                action: LockAction::Lock,
            },
        )
        else {
            panic!("expected Ok Lock response");
        };
        assert_eq!(lock_data["locked"], json!(true));
        assert_eq!(lock_data["phase"], json!("locking"));
        assert_eq!(lock_data["secure"], json!(false));
        assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locking);

        // 3. Ping, redacted Status, Lock::{Status, Wake}, and Dpms::{Off, On, Toggle, Status} remain allowed.
        let DispatchOutcome::Immediate(ControlResponse::Ok { message, .. }) =
            handle_request(&mut state, ControlRequest::Ping)
        else {
            panic!("Ping must remain allowed while locked");
        };
        assert_eq!(message.as_deref(), Some("pong"));

        let DispatchOutcome::Immediate(ControlResponse::Ok {
            data: Some(locked_status_data),
            ..
        }) = handle_request(&mut state, ControlRequest::Status)
        else {
            panic!("Status must remain allowed while locked");
        };
        let locked_snap: CompositorSnapshot =
            serde_json::from_value(locked_status_data).expect("decode locked snapshot");
        assert!(locked_snap.locked);
        assert!(
            locked_snap.windows.is_empty(),
            "locked Status must redact windows list"
        );
        assert!(locked_snap.focused_window_id.is_none());
        assert!(locked_snap.overview.is_none());
        assert!(
            locked_snap.input.devices.is_empty(),
            "locked Status must redact connected input devices"
        );
        assert!(
            state.public_compositor_snapshot().input.devices.is_empty(),
            "public_compositor_snapshot must redact connected input devices while locked"
        );

        // Safe keyboard layout query/switch commands remain allowed while locked so users can pick
        // their XKB layout when entering their lock password.
        for allowed_input_cmd in [
            InputCommand::LayoutGet,
            InputCommand::LayoutNext,
            InputCommand::LayoutPrev,
            InputCommand::LayoutSet {
                target: "0".to_owned(),
            },
        ] {
            let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) = handle_request(
                &mut state,
                ControlRequest::Input {
                    command: allowed_input_cmd.clone(),
                },
            ) else {
                panic!("{allowed_input_cmd:?} must remain allowed while locked");
            };
        }

        let DispatchOutcome::Immediate(ControlResponse::Ok {
            data: Some(lock_status_data),
            ..
        }) = handle_request(
            &mut state,
            ControlRequest::Lock {
                action: LockAction::Status,
            },
        )
        else {
            panic!("Lock::Status must remain allowed while locked");
        };
        assert_eq!(lock_status_data["locked"], json!(true));
        assert_eq!(lock_status_data["phase"], json!("locking"));
        assert_eq!(lock_status_data["secure"], json!(false));

        let DispatchOutcome::Immediate(ControlResponse::Ok {
            data: Some(dpms_off),
            ..
        }) = handle_request(
            &mut state,
            ControlRequest::Dpms {
                action: DpmsAction::Off,
                output: None,
            },
        )
        else {
            panic!("Dpms::Off must remain allowed while locked");
        };
        assert_eq!(dpms_off["dpms_on"], json!(false));
        assert!(!state.core.is_dpms_on());

        let DispatchOutcome::Immediate(ControlResponse::Ok {
            data: Some(wake_data),
            ..
        }) = handle_request(
            &mut state,
            ControlRequest::Lock {
                action: LockAction::Wake,
            },
        )
        else {
            panic!("Lock::Wake must remain allowed while locked");
        };
        assert_eq!(wake_data["dpms_on"], json!(true));
        assert_eq!(wake_data["locked"], json!(true));
        assert!(state.core.is_dpms_on());

        let DispatchOutcome::Immediate(ControlResponse::Ok {
            data: Some(dpms_toggle),
            ..
        }) = handle_request(
            &mut state,
            ControlRequest::Dpms {
                action: DpmsAction::Toggle,
                output: Some("DP-1".to_owned()),
            },
        )
        else {
            panic!("Dpms::Toggle must remain allowed while locked");
        };
        assert_eq!(dpms_toggle["dpms_on"], json!(false));
        assert_eq!(dpms_toggle["output"], json!("DP-1"));

        let DispatchOutcome::Immediate(ControlResponse::Ok {
            data: Some(dpms_on),
            ..
        }) = handle_request(
            &mut state,
            ControlRequest::Dpms {
                action: DpmsAction::On,
                output: None,
            },
        )
        else {
            panic!("Dpms::On must remain allowed while locked");
        };
        assert_eq!(dpms_on["dpms_on"], json!(true));

        // 4. Every non-allowlisted request is rejected with "session is locked" in both Locking
        //    and LockedCrashed phases.
        for phase_transition in [None, Some(Action::SessionLockCrashed)] {
            if let Some(act) = phase_transition {
                state.dispatch(act);
                assert_eq!(
                    state.core.session_lock_phase(),
                    SessionLockPhase::LockedCrashed
                );
            }
            let blocked_requests = vec![
                ControlRequest::SwitchWorkspace { id: 2 },
                ControlRequest::LayoutList,
                ControlRequest::LayoutGet,
                ControlRequest::LayoutSet {
                    id: "kylver.master".to_owned(),
                },
                ControlRequest::LayoutCycle,
                ControlRequest::LayoutCommand {
                    command: "swap".to_owned(),
                    args: BTreeMap::new(),
                },
                ControlRequest::Overview {
                    action: OverviewAction::Toggle,
                },
                ControlRequest::WindowList,
                ControlRequest::WindowFocus { id: win_id.0 },
                ControlRequest::WindowClose { id: Some(win_id.0) },
                ControlRequest::WindowToggleFloat { id: Some(win_id.0) },
                ControlRequest::Theme {
                    command: ThemeCommand::Get,
                },
                ControlRequest::Decoration {
                    command: DecorationCommand::Get,
                },
                ControlRequest::Wallpaper {
                    command: WallpaperCommand::Get,
                },
                ControlRequest::Monitor {
                    command: MonitorCommand::List,
                },
                ControlRequest::Launcher {
                    action: LauncherAction::Toggle,
                    route: None,
                    item_id: None,
                },
                ControlRequest::Bar {
                    action: BarAction::Toggle,
                },
                ControlRequest::ShellList,
                ControlRequest::ShellShow {
                    id: "bar".to_owned(),
                },
                ControlRequest::ShellHide {
                    id: "bar".to_owned(),
                },
                ControlRequest::ShellToggle {
                    id: "bar".to_owned(),
                },
                ControlRequest::ShellDispatch {
                    target: "bar".to_owned(),
                    action: "ping".to_owned(),
                    args: Vec::new(),
                },
                ControlRequest::ShellReload,
                ControlRequest::ShellRestart,
                ControlRequest::Settings { page: None },
                ControlRequest::WorkflowReload,
                ControlRequest::Capture {
                    action: CaptureAction::Status,
                },
                ControlRequest::NightLight {
                    command: NightLightCommand::Get,
                },
                ControlRequest::Input {
                    command: InputCommand::Status,
                },
                ControlRequest::Input {
                    command: InputCommand::Devices,
                },
                ControlRequest::Input {
                    command: InputCommand::Reload,
                },
                ControlRequest::Input {
                    command: InputCommand::KeyboardSet {
                        layout: Some("us".to_owned()),
                        variant: None,
                        model: None,
                        options: None,
                        repeat_delay: None,
                        repeat_rate: None,
                    },
                },
                ControlRequest::Input {
                    command: InputCommand::TouchpadSet {
                        tap: Some(false),
                        tap_button_map: None,
                        natural_scroll: None,
                        click_method: None,
                        scroll_method: None,
                        dwt: None,
                        accel_speed: None,
                        accel_profile: None,
                        middle_emulation: None,
                        left_handed: None,
                        scroll_factor: None,
                    },
                },
                ControlRequest::Input {
                    command: InputCommand::PointerSet {
                        accel_speed: Some(0.0),
                        accel_profile: None,
                        natural_scroll: None,
                        left_handed: None,
                        middle_emulation: None,
                        scroll_factor: None,
                    },
                },
                ControlRequest::Input {
                    command: InputCommand::CursorSet {
                        theme: Some("Adwaita".to_owned()),
                        size: None,
                    },
                },
                ControlRequest::Quit,
            ];
            for req in blocked_requests {
                let DispatchOutcome::Immediate(ControlResponse::Err { message }) =
                    handle_request(&mut state, req)
                else {
                    panic!("expected session-locked Err response while locked");
                };
                assert_eq!(message, "session is locked");
            }
        }

        // 5. Unlock restores normal IPC and unredacted Status.
        state.dispatch(Action::SessionUnlocked);
        let DispatchOutcome::Immediate(ControlResponse::Ok {
            data: Some(restored_data),
            ..
        }) = handle_request(&mut state, ControlRequest::Status)
        else {
            panic!("expected Ok Status after unlock");
        };
        let restored_snap: CompositorSnapshot =
            serde_json::from_value(restored_data).expect("decode restored snapshot");
        assert!(!restored_snap.locked);
        assert_eq!(restored_snap.windows.len(), 1);
    }

    #[test]
    fn dpms_ipc_forwards_target_output_to_pending_dpms_apply() {
        use kylver_core::Size;
        use smithay::reexports::wayland_server::Display;

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-ipc-dpms-output-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) = handle_request(
            &mut state,
            ControlRequest::Dpms {
                action: DpmsAction::Off,
                output: Some("DP-1".to_owned()),
            },
        ) else {
            panic!("expected Ok response for DpmsAction::Off");
        };
        assert_eq!(
            state.take_pending_dpms_apply(),
            Some((false, Some("DP-1".to_owned())))
        );

        let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) = handle_request(
            &mut state,
            ControlRequest::Dpms {
                action: DpmsAction::On,
                output: Some("eDP-1".to_owned()),
            },
        ) else {
            panic!("expected Ok response for DpmsAction::On");
        };
        assert_eq!(
            state.take_pending_dpms_apply(),
            Some((true, Some("eDP-1".to_owned())))
        );

        let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) = handle_request(
            &mut state,
            ControlRequest::Dpms {
                action: DpmsAction::Toggle,
                output: Some("HDMI-A-1".to_owned()),
            },
        ) else {
            panic!("expected Ok response for DpmsAction::Toggle");
        };
        assert_eq!(
            state.take_pending_dpms_apply(),
            Some((false, Some("HDMI-A-1".to_owned())))
        );
    }

    #[test]
    fn peer_uid_enforcement_accepts_same_uid_and_drops_unauthorized_peer() {
        use std::io::{BufRead, BufReader};

        use kylver_core::Size;
        use kylver_protocol::ipc::IpcError;
        use smithay::reexports::wayland_server::Display;

        // 1. Rejection helper drops unauthorized stream immediately so the peer observes EOF.
        let (server_sock, mut client_sock) = UnixStream::pair().expect("socket pair");
        let rejected =
            accept_peer_if_authorized(Path::new("/run/user/1000/kylver.sock"), server_sock, |_| {
                Err(IpcError::UnauthorizedPeer {
                    peer_uid: 65_534,
                    expected_uid: 1000,
                })
            });
        assert!(rejected.is_none());
        client_sock
            .set_read_timeout(Some(Duration::from_secs(1)))
            .expect("set read timeout");
        let mut probe = [0_u8; 8];
        let n = client_sock.read(&mut probe).expect("peer sees clean EOF");
        assert_eq!(n, 0, "rejected peer socket must be closed immediately");

        // 2. Real `verify_peer_uid` accepts same-UID socket pair.
        let (srv_ok, _cli_ok) = UnixStream::pair().expect("socket pair");
        let accepted = accept_peer_if_authorized(
            Path::new("/run/user/1000/kylver.sock"),
            srv_ok,
            kylver_protocol::ipc::verify_peer_uid,
        );
        assert!(accepted.is_some());

        // 3. Live `IpcServer::poll` verifies `SO_PEERCRED` and serves a same-UID Status request.
        let tmp = tempfile::tempdir().expect("tempdir");
        let sock_path = tmp.path().join("kylver-peercred.sock");
        let mut server = IpcServer::bind(sock_path.clone()).expect("bind IpcServer");
        let display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-peercred-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let mut peer = UnixStream::connect(&sock_path).expect("connect to IpcServer");
        peer.set_read_timeout(Some(Duration::from_secs(2)))
            .expect("read timeout");
        let mut req_line = serde_json::to_string(&ControlRequest::Status).expect("encode");
        req_line.push('\n');
        peer.write_all(req_line.as_bytes()).expect("write request");
        peer.flush().expect("flush request");

        for _ in 0..10 {
            let _ = server.poll(&mut state);
            if !server.has_active_io() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        let mut reader = BufReader::new(peer);
        let mut reply_line = String::new();
        reader.read_line(&mut reply_line).expect("read reply");
        let resp: ControlResponse =
            serde_json::from_str(reply_line.trim()).expect("decode ControlResponse");
        assert!(matches!(resp, ControlResponse::Ok { .. }));
    }

    #[test]
    fn input_ipc_round_trip_atomic_persistence_reload_and_lock_policy() {
        use kylver_protocol::ipc::{InputDeviceSummary, InputSnapshot, KeyboardLayoutSnapshot};
        use kylver_tokens::{
            AccelProfile, ClickMethod, InputConfigStore, ScrollMethod, TapButtonMap,
        };

        let temp_dir =
            std::env::temp_dir().join(format!("kylver-ipc-input-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).expect("create temp dir");
        let user_input_path = temp_dir.join("input.toml");

        let display = smithay::reexports::wayland_server::Display::<KylverState>::new()
            .expect("create display");
        let mut state = KylverState::new(
            display.handle(),
            "wayland-ipc-input-test".to_owned(),
            kylver_core::Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        state.headless_mode = true;
        state.set_input_store(InputConfigStore::load_from_paths(
            None,
            Some(user_input_path.clone()),
        ));
        let _ = state.take_pending_device_reconfig();

        // Populate a sample device summary so `Devices` and `Status` return structured devices.
        state.set_input_devices(vec![InputDeviceSummary {
            sysname: "event4".to_owned(),
            name: "ELAN Touchscreen".to_owned(),
            kind: "touch".to_owned(),
            vendor_id: 0x04f3,
            product_id: 0x2a1c,
            tap_supported: false,
            natural_scroll_supported: false,
            mapped_output: Some("eDP-1".to_owned()),
        }]);

        // 1. KeyboardSet persists atomically to `input.toml` and live-applies XKB layouts + repeat.
        let DispatchOutcome::Immediate(ControlResponse::Ok {
            data: Some(kb_data),
            ..
        }) = handle_request(
            &mut state,
            ControlRequest::Input {
                command: InputCommand::KeyboardSet {
                    layout: Some("us,de,fr".to_owned()),
                    variant: Some(",nodeadkeys,".to_owned()),
                    model: Some("pc105".to_owned()),
                    options: Some("grp:win_space_toggle".to_owned()),
                    repeat_delay: Some(300),
                    repeat_rate: Some(45),
                },
            },
        )
        else {
            panic!("KeyboardSet must succeed");
        };
        let kb: KeyboardLayoutSnapshot = serde_json::from_value(kb_data).expect("decode kb");
        assert_eq!(kb.layouts.len(), 3);
        assert_eq!(kb.active_index, 0);
        assert_eq!(kb.active_short_code, "US");
        assert_eq!(kb.repeat_delay, 300);
        assert_eq!(kb.repeat_rate, 45);
        assert!(
            user_input_path.is_file(),
            "input.toml must be written atomically"
        );
        let saved_toml = std::fs::read_to_string(&user_input_path).expect("read persisted toml");
        assert!(saved_toml.contains("layout = \"us,de,fr\""));

        // 2. Invalid XKB layout must fail cleanly WITHOUT corrupting live state or `input.toml`.
        let DispatchOutcome::Immediate(ControlResponse::Err { .. }) = handle_request(
            &mut state,
            ControlRequest::Input {
                command: InputCommand::KeyboardSet {
                    layout: Some("nonexistent_bogus_layout_xyz".to_owned()),
                    variant: None,
                    model: None,
                    options: None,
                    repeat_delay: None,
                    repeat_rate: None,
                },
            },
        ) else {
            panic!("invalid XKB layout must be rejected");
        };
        assert_eq!(state.xkb_runtime.layout_count(), 3);
        let saved_after_err = std::fs::read_to_string(&user_input_path).expect("read toml");
        assert!(saved_after_err.contains("layout = \"us,de,fr\""));

        // 3. LayoutNext / LayoutPrev / LayoutSet (by short code, code, and index) + LayoutGet.
        let DispatchOutcome::Immediate(ControlResponse::Ok {
            data: Some(next_data),
            ..
        }) = handle_request(
            &mut state,
            ControlRequest::Input {
                command: InputCommand::LayoutNext,
            },
        )
        else {
            panic!("LayoutNext must succeed");
        };
        let next_kb: KeyboardLayoutSnapshot = serde_json::from_value(next_data).expect("kb");
        assert_eq!(next_kb.active_index, 1);
        assert_eq!(next_kb.active_short_code, "DE");

        let DispatchOutcome::Immediate(ControlResponse::Ok {
            data: Some(fr_data),
            ..
        }) = handle_request(
            &mut state,
            ControlRequest::Input {
                command: InputCommand::LayoutSet {
                    target: "FR".to_owned(),
                },
            },
        )
        else {
            panic!("LayoutSet(FR) must succeed");
        };
        let fr_kb: KeyboardLayoutSnapshot = serde_json::from_value(fr_data).expect("kb");
        assert_eq!(fr_kb.active_index, 2);
        assert_eq!(fr_kb.active_short_code, "FR");

        let DispatchOutcome::Immediate(ControlResponse::Ok {
            data: Some(prev_data),
            ..
        }) = handle_request(
            &mut state,
            ControlRequest::Input {
                command: InputCommand::LayoutPrev,
            },
        )
        else {
            panic!("LayoutPrev must succeed");
        };
        let prev_kb: KeyboardLayoutSnapshot = serde_json::from_value(prev_data).expect("kb");
        assert_eq!(prev_kb.active_index, 1);

        let DispatchOutcome::Immediate(ControlResponse::Err { .. }) = handle_request(
            &mut state,
            ControlRequest::Input {
                command: InputCommand::LayoutSet {
                    target: "unknown-layout".to_owned(),
                },
            },
        ) else {
            panic!("unknown LayoutSet target must fail");
        };

        // 4. TouchpadSet, PointerSet, and CursorSet persist and flag device reconfig / cursor gen.
        let _ = state.take_pending_device_reconfig();
        let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) = handle_request(
            &mut state,
            ControlRequest::Input {
                command: InputCommand::TouchpadSet {
                    tap: Some(false),
                    tap_button_map: Some(TapButtonMap::Lmr),
                    natural_scroll: Some(false),
                    click_method: Some(ClickMethod::ButtonAreas),
                    scroll_method: Some(ScrollMethod::Edge),
                    dwt: Some(false),
                    accel_speed: Some(0.4),
                    accel_profile: Some(AccelProfile::Flat),
                    middle_emulation: Some(true),
                    left_handed: Some(true),
                    scroll_factor: Some(1.75),
                },
            },
        ) else {
            panic!("TouchpadSet must succeed");
        };
        assert!(state.take_pending_device_reconfig());
        let tp = state.input_config().touchpad;
        assert!(!tp.tap);
        assert_eq!(tp.tap_button_map, TapButtonMap::Lmr);
        assert_eq!(tp.click_method, ClickMethod::ButtonAreas);
        assert_eq!(tp.scroll_method, ScrollMethod::Edge);
        assert!((tp.scroll_factor - 1.75).abs() < 1e-6);

        let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) = handle_request(
            &mut state,
            ControlRequest::Input {
                command: InputCommand::PointerSet {
                    accel_speed: Some(-0.25),
                    accel_profile: Some(AccelProfile::Flat),
                    natural_scroll: Some(true),
                    left_handed: Some(false),
                    middle_emulation: Some(true),
                    scroll_factor: Some(2.25),
                },
            },
        ) else {
            panic!("PointerSet must succeed");
        };
        assert!(state.take_pending_device_reconfig());
        assert!((state.input_config().pointer.scroll_factor - 2.25).abs() < 1e-6);

        let gen_before = state.cursor_generation();
        let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) = handle_request(
            &mut state,
            ControlRequest::Input {
                command: InputCommand::CursorSet {
                    theme: Some("breeze".to_owned()),
                    size: Some(32),
                },
            },
        ) else {
            panic!("CursorSet must succeed");
        };
        assert_eq!(state.cursor_generation(), gen_before + 1);
        assert_eq!(state.effective_cursor_config(), ("breeze".to_owned(), 32));

        // 5. Status & Devices reflect live state.
        let DispatchOutcome::Immediate(ControlResponse::Ok {
            data: Some(status_data),
            ..
        }) = handle_request(
            &mut state,
            ControlRequest::Input {
                command: InputCommand::Status,
            },
        )
        else {
            panic!("Input::Status must succeed");
        };
        let input_snap: InputSnapshot = serde_json::from_value(status_data).expect("decode status");
        assert_eq!(input_snap.cursor.theme, "breeze");
        assert_eq!(input_snap.cursor.size, 32);
        assert_eq!(input_snap.keyboard.active_index, 1);
        assert_eq!(input_snap.devices.len(), 1);
        assert_eq!(input_snap.devices[0].sysname, "event4");

        // 6. Range validation rejects out-of-bounds values cleanly.
        for bad_cmd in [
            InputCommand::KeyboardSet {
                layout: None,
                variant: None,
                model: None,
                options: None,
                repeat_delay: Some(10),
                repeat_rate: None,
            },
            InputCommand::TouchpadSet {
                tap: None,
                tap_button_map: None,
                natural_scroll: None,
                click_method: None,
                scroll_method: None,
                dwt: None,
                accel_speed: Some(2.0),
                accel_profile: None,
                middle_emulation: None,
                left_handed: None,
                scroll_factor: None,
            },
            InputCommand::PointerSet {
                accel_speed: None,
                accel_profile: None,
                natural_scroll: None,
                left_handed: None,
                middle_emulation: None,
                scroll_factor: Some(50.0),
            },
            InputCommand::CursorSet {
                theme: None,
                size: Some(128),
            },
            InputCommand::CursorSet {
                theme: Some("evil\ntheme".to_owned()),
                size: None,
            },
            InputCommand::CursorSet {
                theme: Some("foo=bar".to_owned()),
                size: None,
            },
            InputCommand::CursorSet {
                theme: Some("../escape".to_owned()),
                size: None,
            },
            InputCommand::CursorSet {
                theme: Some("sub/dir".to_owned()),
                size: None,
            },
            InputCommand::CursorSet {
                theme: Some("sub\\dir".to_owned()),
                size: None,
            },
            InputCommand::CursorSet {
                theme: Some(".".to_owned()),
                size: None,
            },
            InputCommand::CursorSet {
                theme: Some("..".to_owned()),
                size: None,
            },
            InputCommand::CursorSet {
                theme: Some("a".repeat(129)),
                size: None,
            },
        ] {
            assert!(
                matches!(
                    handle_request(&mut state, ControlRequest::Input { command: bad_cmd }),
                    DispatchOutcome::Immediate(ControlResponse::Err { .. })
                ),
                "out-of-range or invalid IPC input mutation must be rejected"
            );
        }
        assert_eq!(
            crate::xwayland::sanitize_cursor_theme("bad\nname"),
            "default"
        );
        assert_eq!(
            crate::xwayland::sanitize_cursor_theme("breeze_cursors"),
            "breeze_cursors"
        );

        // 7. External edit on disk + `InputCommand::Reload` applies live.
        std::fs::write(
            &user_input_path,
            "[keyboard]\nlayout = \"us,de\"\n[cursor]\ntheme = \"Adwaita\"\nsize = 48\n",
        )
        .expect("write external edit");
        let gen_pre_reload = state.cursor_generation();
        let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) = handle_request(
            &mut state,
            ControlRequest::Input {
                command: InputCommand::Reload,
            },
        ) else {
            panic!("Input::Reload must succeed");
        };
        assert_eq!(state.cursor_generation(), gen_pre_reload + 1);
        assert_eq!(state.effective_cursor_config(), ("Adwaita".to_owned(), 48));
        assert_eq!(state.xkb_runtime.layout_count(), 2);

        // 8. Lock-screen policy: LayoutGet/Next/Prev/Set remain allowed while locked, while
        //    Devices/Status/Reload/Set* are strictly denied and public snapshot redacts devices.
        state.dispatch(Action::LockSession);
        assert!(state.core.is_locked());
        assert!(state.public_compositor_snapshot().input.devices.is_empty());
        assert_eq!(
            state
                .public_compositor_snapshot()
                .input
                .keyboard
                .layouts
                .len(),
            2
        );

        let DispatchOutcome::Immediate(ControlResponse::Ok {
            data: Some(locked_set_data),
            ..
        }) = handle_request(
            &mut state,
            ControlRequest::Input {
                command: InputCommand::LayoutSet {
                    target: "de".to_owned(),
                },
            },
        )
        else {
            panic!("LayoutSet(de) must remain allowed while locked");
        };
        let locked_kb: KeyboardLayoutSnapshot =
            serde_json::from_value(locked_set_data).expect("decode locked kb");
        assert_eq!(locked_kb.active_index, 1);
        assert_eq!(locked_kb.active_short_code, "DE");

        for denied in [
            InputCommand::Status,
            InputCommand::Devices,
            InputCommand::Reload,
            InputCommand::CursorSet {
                theme: Some("breeze".to_owned()),
                size: Some(24),
            },
        ] {
            let DispatchOutcome::Immediate(ControlResponse::Err { message }) =
                handle_request(&mut state, ControlRequest::Input { command: denied })
            else {
                panic!("privileged input command must be denied while locked");
            };
            assert_eq!(message, "session is locked");
        }

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn stash_unstash_and_overview_v2_ipc_actions_and_snapshot_roundtrip() {
        use kylver_core::{Size, StashSuspendState};
        use kylver_protocol::ipc::{AppCatalogWireEntry, OverviewSnapshot, WindowSummary};
        use smithay::reexports::wayland_server::Display;

        let display: Display<KylverState> = Display::new().expect("create display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-ipc-stash-v2-test".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("create state");

        let w1 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w1 });
        state.dispatch(Action::WindowMetadataChanged {
            id: w1,
            app_id: "firefox".to_owned(),
            title: "Firefox".to_owned(),
        });
        let w2 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w2 });
        state.dispatch(Action::WindowMetadataChanged {
            id: w2,
            app_id: "foot".to_owned(),
            title: "Terminal".to_owned(),
        });
        state.dispatch(Action::SwitchWorkspace(2));
        let w3 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w3 });
        state.dispatch(Action::WindowMetadataChanged {
            id: w3,
            app_id: "code".to_owned(),
            title: "Editor".to_owned(),
        });
        state.dispatch(Action::SwitchWorkspace(1));
        state.dispatch(Action::FocusWindow { id: w2 });

        // 1. StashWindow { id: None } stashes the focused window (w2).
        let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) =
            handle_request(&mut state, ControlRequest::StashWindow { id: None })
        else {
            panic!("expected Ok for StashWindow focused");
        };
        assert!(state.core.is_window_stashed(w2));
        assert_eq!(state.core.stash_len(), 1);

        // Reflect frozen suspend state and verify WindowList & CompositorSnapshot expose it.
        state.dispatch(Action::WindowSuspendStateChanged {
            id: w2,
            state: StashSuspendState::ProcessFrozen,
        });
        let DispatchOutcome::Immediate(ControlResponse::Ok { data, .. }) =
            handle_request(&mut state, ControlRequest::WindowList)
        else {
            panic!("expected Ok for WindowList");
        };
        let summaries: Vec<WindowSummary> =
            serde_json::from_value(data.expect("window list data")).expect("parse WindowSummary");
        let stashed_summary = summaries
            .iter()
            .find(|w| w.id == w2.0)
            .expect("stashed window included in WindowList");
        assert!(stashed_summary.stashed);
        assert_eq!(stashed_summary.suspend_state, "process_frozen");

        // 2. StashWindow { id: Some(w3) } stashes w3 as most recently stashed.
        let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) =
            handle_request(&mut state, ControlRequest::StashWindow { id: Some(w3.0) })
        else {
            panic!("expected Ok for StashWindow explicit");
        };
        assert!(state.core.is_window_stashed(w3));
        assert_eq!(state.core.stash_len(), 2);

        // 3. UnstashWindow { id: None } unstashes the most recently stashed window (w3) into
        //    active_workspace (1).
        let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) =
            handle_request(&mut state, ControlRequest::UnstashWindow { id: None })
        else {
            panic!("expected Ok for UnstashWindow most-recent");
        };
        assert!(!state.core.is_window_stashed(w3));
        assert_eq!(state.core.window(w3).expect("w3").workspace, 1);
        assert_eq!(state.core.stash_len(), 1);

        // 4. Overview v2 actions: MoveSelection, Scroll, SetFilter -> Ghost cards, ConfirmPull.
        state.on_shell_app_catalog_sync(vec![AppCatalogWireEntry {
            desktop_id: "org.gimp.GIMP".to_owned(),
            name: "GIMP".to_owned(),
            generic_name: "Image Editor".to_owned(),
            app_id: "gimp".to_owned(),
            keywords: vec!["photo".to_owned()],
            exec_basename: "gimp".to_owned(),
            icon_name: "gimp".to_owned(),
            icon_path: None,
            pinned: true,
            recent_rank: 2,
            exec_argv: vec!["/bin/true".to_owned()],
            terminal: false,
        }]);

        let _ = handle_request(
            &mut state,
            ControlRequest::Overview {
                action: OverviewAction::Open,
            },
        );
        let DispatchOutcome::Immediate(ControlResponse::Ok { data, .. }) = handle_request(
            &mut state,
            ControlRequest::Overview {
                action: OverviewAction::MoveSelection {
                    direction: Direction::Down,
                },
            },
        ) else {
            panic!("expected Ok for OverviewAction::MoveSelection");
        };
        assert_eq!(data.expect("move data")["stashed_window_count"], json!(1));

        let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) = handle_request(
            &mut state,
            ControlRequest::Overview {
                action: OverviewAction::Scroll { delta_y: 80.0 },
            },
        ) else {
            panic!("expected Ok for OverviewAction::Scroll");
        };
        assert!(state.core.overview().manual_scroll);

        // Filter to "gimp" -> ghost card selected, reflected in OverviewSnapshot JSON round-trip!
        let DispatchOutcome::Immediate(ControlResponse::Ok { data, .. }) = handle_request(
            &mut state,
            ControlRequest::Overview {
                action: OverviewAction::SetFilter {
                    query: "gimp".to_owned(),
                },
            },
        ) else {
            panic!("expected Ok for OverviewAction::SetFilter");
        };
        let ghost_ov: OverviewSnapshot =
            serde_json::from_value(data.expect("ghost data")).expect("decode OverviewSnapshot");
        assert_eq!(ghost_ov.ghost_app_ids, vec!["org.gimp.GIMP"]);
        assert_eq!(
            ghost_ov.selected_ghost_app_id.as_deref(),
            Some("org.gimp.GIMP")
        );
        assert_eq!(ghost_ov.stashed_window_count, 1);

        // Clear filter, move to w1, and ConfirmPull closes overview pulling/promoting cleanly.
        let _ = handle_request(
            &mut state,
            ControlRequest::Overview {
                action: OverviewAction::SetFilter {
                    query: String::new(),
                },
            },
        );
        state.dispatch(Action::OverviewSelectWindow(w1));
        let DispatchOutcome::Immediate(ControlResponse::Ok { message, .. }) = handle_request(
            &mut state,
            ControlRequest::Overview {
                action: OverviewAction::ConfirmPull,
            },
        ) else {
            panic!("expected Ok for OverviewAction::ConfirmPull");
        };
        assert_eq!(message.as_deref(), Some("Overview confirmed and pulled"));
        assert!(!state.core.is_overview_active());
        assert_eq!(state.core.focused_window(), Some(w1));

        // 5. Explicit UnstashWindow on non-stashed window returns clean error.
        let DispatchOutcome::Immediate(ControlResponse::Err { message }) =
            handle_request(&mut state, ControlRequest::UnstashWindow { id: Some(w1.0) })
        else {
            panic!("expected Err when unstashing non-stashed window");
        };
        assert!(message.contains("not stashed"));
    }

    #[test]
    fn sync_ipc_validates_rejects_disconnected_shell_and_formats_replies() {
        use kylver_protocol::ipc::{
            SyncStatusSnapshot, SyncTargetRunOutcome, SyncTargetState, SyncToneOverride,
        };
        use kylver_tokens::ThemeTone;

        let display = smithay::reexports::wayland_server::Display::<KylverState>::new()
            .expect("create display");
        let mut state = KylverState::new(
            display.handle(),
            "wayland-ipc-sync-test".to_owned(),
            kylver_core::Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        state.headless_mode = true;

        // 1. Invalid global `inherit` tone is rejected immediately before checking shell connection.
        let DispatchOutcome::Immediate(ControlResponse::Err { message }) = handle_request(
            &mut state,
            ControlRequest::Sync {
                command: SyncCommand::SetTone {
                    target: None,
                    tone: SyncToneOverride::Inherit,
                },
            },
        ) else {
            panic!("global SetTone(Inherit) must be rejected immediately");
        };
        assert!(
            message.contains("inherit"),
            "expected inherit validation diagnostic, got: {message}"
        );

        // 2. Valid sync command without a connected kylver-shell returns a clear diagnostic.
        let DispatchOutcome::Immediate(ControlResponse::Err { message }) = handle_request(
            &mut state,
            ControlRequest::Sync {
                command: SyncCommand::List,
            },
        ) else {
            panic!("sync command without shell must return immediate error");
        };
        assert_eq!(
            message,
            "kylver-shell is not connected; start kylver-shell to run external app sync"
        );

        // 3. Sync commands are rejected while the session is locked.
        state.dispatch(Action::LockSession);
        let DispatchOutcome::Immediate(ControlResponse::Err { message }) = handle_request(
            &mut state,
            ControlRequest::Sync {
                command: SyncCommand::Status,
            },
        ) else {
            panic!("sync command while locked must be denied");
        };
        assert_eq!(message, "session is locked");

        // 4. format_shell_reply preserves structured sync DTOs (including SyncTargetRunOutcome
        //    which carries `"status": "ok"`) and unwraps `{"error": ...}` failure payloads.
        let status_payload = serde_json::to_string(&SyncStatusSnapshot {
            enabled: true,
            auto_sync_on_change: true,
            global_tone: ThemeTone::Darker,
            last_context_hash: Some("sha256:abc".to_owned()),
            targets: Vec::new(),
        })
        .expect("encode SyncStatusSnapshot");
        let status_resp = format_shell_reply(&ShellCommandReply {
            seq: 1,
            ok: true,
            json_payload: status_payload,
        });
        let ControlResponse::Ok {
            data: Some(status_data),
            ..
        } = status_resp
        else {
            panic!("expected ControlResponse::Ok with SyncStatusSnapshot data");
        };
        let decoded_status: SyncStatusSnapshot =
            serde_json::from_value(status_data).expect("decode SyncStatusSnapshot");
        assert_eq!(decoded_status.global_tone, ThemeTone::Darker);

        let revert_payload = serde_json::to_string(&SyncTargetRunOutcome {
            target_id: "kylver.kitty".to_owned(),
            status: SyncTargetState::Ok,
            files_written: 2,
            files_unchanged: 1,
            ..SyncTargetRunOutcome::default()
        })
        .expect("encode SyncTargetRunOutcome");
        let revert_resp = format_shell_reply(&ShellCommandReply {
            seq: 2,
            ok: true,
            json_payload: revert_payload,
        });
        let ControlResponse::Ok {
            data: Some(revert_data),
            ..
        } = revert_resp
        else {
            panic!("SyncTargetRunOutcome with status=ok must preserve payload data");
        };
        let decoded_revert: SyncTargetRunOutcome =
            serde_json::from_value(revert_data).expect("decode SyncTargetRunOutcome");
        assert_eq!(decoded_revert.target_id, "kylver.kitty");
        assert_eq!(decoded_revert.status, SyncTargetState::Ok);
        assert_eq!(decoded_revert.files_written, 2);

        let err_resp = format_shell_reply(&ShellCommandReply {
            seq: 3,
            ok: false,
            json_payload: r#"{"error":"unknown sync target `nope`"}"#.to_owned(),
        });
        assert_eq!(err_resp, ControlResponse::err("unknown sync target `nope`"));

        let envelope_resp = format_shell_reply(&ShellCommandReply {
            seq: 4,
            ok: true,
            json_payload: serde_json::to_string(&ControlResponse::ok("already wrapped"))
                .expect("encode envelope"),
        });
        assert_eq!(envelope_resp, ControlResponse::ok("already wrapped"));
    }

    #[test]
    fn sync_ipc_relays_command_to_connected_shell_and_returns_deferred_reply() {
        use std::io::{BufRead, BufReader};
        use std::sync::Arc;

        use kylver_protocol::ipc::{SyncStatusSnapshot, SyncToneOverride};
        use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
            self, KylverShellManagerV1,
        };
        use kylver_tokens::ThemeTone;
        use wayland_client::{Connection, Dispatch, QueueHandle, protocol::wl_registry};

        #[derive(Default)]
        struct MockSyncShell {
            manager: Option<KylverShellManagerV1>,
            received: Vec<(u32, String, String, String)>,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for MockSyncShell {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                    && interface == "kylver_shell_manager_v1"
                {
                    state.manager = Some(registry.bind::<KylverShellManagerV1, _, _>(
                        name,
                        version.min(4),
                        qh,
                        (),
                    ));
                }
            }
        }

        impl Dispatch<KylverShellManagerV1, ()> for MockSyncShell {
            fn event(
                state: &mut Self,
                _proxy: &KylverShellManagerV1,
                event: kylver_shell_manager_v1::Event,
                (): &(),
                _: &Connection,
                _qh: &QueueHandle<Self>,
            ) {
                if let kylver_shell_manager_v1::Event::ShellCommand {
                    seq,
                    target,
                    action,
                    args_json,
                } = event
                {
                    state.received.push((seq, target, action, args_json));
                }
            }
        }

        let dir = tempfile::TempDir::new().expect("create tempdir");
        let sock_path = dir.path().join("kylver-sync-relay.sock");
        let mut server = IpcServer::bind(sock_path.clone()).expect("bind IpcServer");

        let mut display = smithay::reexports::wayland_server::Display::<KylverState>::new()
            .expect("create display");
        let mut dh = display.handle();
        let mut state = KylverState::new(
            dh.clone(),
            "wayland-ipc-sync-relay-test".to_owned(),
            kylver_core::Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        state.headless_mode = true;

        // Connect a trusted shell client over an in-memory socket pair.
        let (srv_sock, cli_sock) = UnixStream::pair().expect("unix socket pair");
        dh.insert_client(
            srv_sock,
            Arc::new(crate::state::ClientState::trusted_shell()),
        )
        .expect("insert trusted shell client");

        let conn = Connection::from_socket(cli_sock).expect("wayland client connection");
        let mut queue = conn.new_event_queue::<MockSyncShell>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut shell = MockSyncShell::default();

        for _ in 0..10 {
            let _ = conn.flush();
            let _ = display.dispatch_clients(&mut state);
            let _ = display.flush_clients();
            let _ = queue.dispatch_pending(&mut shell);
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = queue.dispatch_pending(&mut shell);
            if state.shell.is_connected() && shell.manager.is_some() {
                break;
            }
        }
        assert!(state.shell.is_connected(), "shell manager must be bound");

        // Send a ControlRequest::Sync over the control socket.
        let mut peer = UnixStream::connect(&sock_path).expect("connect to IpcServer");
        peer.set_read_timeout(Some(Duration::from_secs(2)))
            .expect("read timeout");
        let req = ControlRequest::Sync {
            command: SyncCommand::SetTone {
                target: Some("kylver.kitty".to_owned()),
                tone: SyncToneOverride::Darker,
            },
        };
        let mut line = serde_json::to_string(&req).expect("serialize request");
        line.push('\n');
        peer.write_all(line.as_bytes()).expect("write request");
        peer.flush().expect("flush request");

        // Poll IPC server -> flushes shell_command to Wayland shell client.
        for _ in 0..10 {
            let _ = server.poll(&mut state);
            let _ = display.flush_clients();
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = queue.dispatch_pending(&mut shell);
            if !shell.received.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        assert!(server.has_pending_replies());
        assert_eq!(shell.received.len(), 1);
        let (seq, target, action, args_json) = &shell.received[0];
        assert_eq!(target, SYNC_SHELL_COMMAND_TARGET);
        assert_eq!(action, SYNC_SHELL_COMMAND_ACTION);
        let decoded_cmd: SyncCommand =
            serde_json::from_str(args_json).expect("decode relayed SyncCommand");
        assert_eq!(
            decoded_cmd,
            SyncCommand::SetTone {
                target: Some("kylver.kitty".to_owned()),
                tone: SyncToneOverride::Darker,
            }
        );

        // Shell sends deferred shell_reply back -> compositor resolves and writes ControlResponse.
        let expected_snap = SyncStatusSnapshot {
            enabled: true,
            auto_sync_on_change: true,
            global_tone: ThemeTone::Contrast,
            last_context_hash: Some("sha256:relay".to_owned()),
            targets: Vec::new(),
        };
        let reply_json = serde_json::to_string(&expected_snap).expect("encode reply");
        shell
            .manager
            .as_ref()
            .expect("bound shell manager")
            .shell_reply(*seq, 1, reply_json);

        for _ in 0..10 {
            let _ = conn.flush();
            let _ = display.dispatch_clients(&mut state);
            let _ = server.poll(&mut state);
            if !server.has_active_io() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        let mut reader = BufReader::new(peer);
        let mut reply_line = String::new();
        reader.read_line(&mut reply_line).expect("read IPC reply");
        let resp: ControlResponse =
            serde_json::from_str(reply_line.trim()).expect("decode ControlResponse");
        let ControlResponse::Ok {
            data: Some(data), ..
        } = resp
        else {
            panic!("expected Ok response with SyncStatusSnapshot data, got {resp:?}");
        };
        let actual_snap: SyncStatusSnapshot =
            serde_json::from_value(data).expect("decode SyncStatusSnapshot");
        assert_eq!(actual_snap, expected_snap);

        // Verify direct relay timeout distinction: Sync commands get 12s while generic shell
        // commands keep 1500ms, and generic shell commands cannot target `__kylver_sync__`.
        assert!(matches!(
            handle_request(
                &mut state,
                ControlRequest::Sync {
                    command: SyncCommand::List,
                },
            ),
            DispatchOutcome::Relayed { timeout, .. } if timeout == SYNC_SHELL_REPLY_TIMEOUT
        ));
        assert!(matches!(
            handle_request(
                &mut state,
                ControlRequest::ShellToggle {
                    id: "launcher".to_owned(),
                },
            ),
            DispatchOutcome::Relayed { timeout, .. } if timeout == SHELL_REPLY_TIMEOUT
        ));
        for forbidden in [
            ControlRequest::ShellShow {
                id: SYNC_SHELL_COMMAND_TARGET.to_owned(),
            },
            ControlRequest::ShellHide {
                id: SYNC_SHELL_COMMAND_TARGET.to_owned(),
            },
            ControlRequest::ShellToggle {
                id: format!("  {SYNC_SHELL_COMMAND_TARGET}  "),
            },
            ControlRequest::ShellDispatch {
                target: SYNC_SHELL_COMMAND_TARGET.to_owned(),
                action: "sync".to_owned(),
                args: vec![r#"{"op":"list"}"#.to_owned()],
            },
        ] {
            let DispatchOutcome::Immediate(ControlResponse::Err { message }) =
                handle_request(&mut state, forbidden)
            else {
                panic!("reserved __kylver_sync__ target must be rejected via generic shell IPC");
            };
            assert_eq!(message, "reserved internal shell target");
        }
    }
}
