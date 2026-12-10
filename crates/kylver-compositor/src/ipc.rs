//! Compositor Unix domain socket control server (`kylver-protocol::ipc`) serving `kylverctl`
//! directly for compositor state/actions and relaying shell commands over `kylver_shell_v1`.
//!
//! All accepted client sockets remain strictly non-blocking with bounded read buffers, bounded
//! write queues, a connection cap, and per-operation deadlines so a stalled or trickling client
//! can never block the compositor event loop.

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
use kylver_core::{Action, WindowId};
use kylver_protocol::ipc::{
    CaptureAction, ControlRequest, ControlResponse, DecorationCommand, MonitorCommand,
    ThemeCommand, WallpaperCommand, bind_listener, socket_path_for_display,
};
use kylver_tokens::WallpaperFit;
use serde_json::json;
use tracing::{debug, info, warn};

use crate::{shell_protocol::ShellCommandReply, state::KylverState};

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
    Relayed { seq: u32 },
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

        // 1. Resolve completed shell_reply events first.
        for reply in state.shell.take_shell_replies() {
            if let Some(pending) = self.pending_replies.remove(&reply.seq) {
                let response = format_shell_reply(&reply);
                self.enqueue_response(pending.stream, &response, now);
                handled_any = true;
            }
        }

        // 2. Fail pending relayed commands cleanly if kylver-shell disconnected or timed out.
        if !self.pending_replies.is_empty() {
            let shell_connected = state.shell.is_connected();
            let expired: Vec<(u32, &'static str)> = self
                .pending_replies
                .iter()
                .filter_map(|(&seq, pending)| {
                    if !shell_connected {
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
                        DispatchOutcome::Relayed { seq } => {
                            self.pending_replies.insert(
                                seq,
                                PendingShellReply {
                                    stream: reader.stream,
                                    deadline: now + SHELL_REPLY_TIMEOUT,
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

fn format_shell_reply(reply: &ShellCommandReply) -> ControlResponse {
    if !reply.ok {
        let trimmed = reply.json_payload.trim();
        if trimmed.is_empty() {
            return ControlResponse::err("shell command failed");
        }
        if let Ok(ControlResponse::Err { message }) =
            serde_json::from_str::<ControlResponse>(trimmed)
        {
            return ControlResponse::err(message);
        }
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed)
            && let Some(msg) = val.get("message").and_then(serde_json::Value::as_str)
        {
            return ControlResponse::err(msg);
        }
        return ControlResponse::err(trimmed);
    }

    let trimmed = reply.json_payload.trim();
    if trimmed.is_empty() {
        return ControlResponse::ok("ok");
    }
    if let Ok(parsed) = serde_json::from_str::<ControlResponse>(trimmed) {
        return parsed;
    }
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if let Some(s) = val.as_str() {
            return ControlResponse::ok(s);
        }
        return ControlResponse::ok_data("ok", val);
    }
    ControlResponse::ok(trimmed)
}

fn handle_request(state: &mut KylverState, request: ControlRequest) -> DispatchOutcome {
    match request {
        ControlRequest::Ping => DispatchOutcome::Immediate(ControlResponse::ok("pong")),
        ControlRequest::Status => {
            let snapshot = state.compositor_snapshot();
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
        ControlRequest::ShellReload => relay_shell_command(state, "shell", "reload", &[]),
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
        ControlRequest::Quit => {
            state.dispatch(Action::Quit);
            DispatchOutcome::Immediate(ControlResponse::ok("Compositor shutdown requested"))
        }
    }
}

fn relay_shell_command(
    state: &mut KylverState,
    target: &str,
    action: &str,
    args: &[String],
) -> DispatchOutcome {
    if !state.shell.is_connected() {
        return DispatchOutcome::Immediate(ControlResponse::err("kylver-shell is not connected"));
    }
    let args_json = serde_json::to_string(args).unwrap_or_else(|_| "[]".to_owned());
    let seq = state.shell.next_command_seq();
    state
        .shell
        .send_shell_command(seq, target, action, &args_json);
    DispatchOutcome::Relayed { seq }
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
            let outputs = vec![state.output_info.clone()];
            match serde_json::to_value(&outputs) {
                Ok(data) => ControlResponse::ok_data("monitors", data),
                Err(err) => ControlResponse::err(format!("failed to serialize monitors: {err}")),
            }
        }
        MonitorCommand::Get { name } => {
            if let Some(ref requested) = name
                && !requested.trim().is_empty()
                && requested.trim() != state.output_info.name
            {
                return ControlResponse::err(format!(
                    "unknown monitor `{}` (connected: {})",
                    requested.trim(),
                    state.output_info.name
                ));
            }
            match serde_json::to_value(&state.output_info) {
                Ok(data) => ControlResponse::ok_data(state.output_info.name.clone(), data),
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
        ) {
            Ok(updated) => match serde_json::to_value(&updated) {
                Ok(data) => ControlResponse::ok_data(
                    format!(
                        "Monitor {} set to {}x{}@{:.2}Hz (scale {:.2}x, rot {}°)",
                        updated.name,
                        updated.width,
                        updated.height,
                        f64::from(updated.refresh_mhz) / 1000.0,
                        f64::from(updated.scale_120) / 120.0,
                        u16::from(updated.transform % 4) * 90,
                    ),
                    data,
                ),
                Err(err) => ControlResponse::err(format!("failed to serialize monitor: {err}")),
            },
            Err(err) => ControlResponse::err(err),
        },
    }
}
