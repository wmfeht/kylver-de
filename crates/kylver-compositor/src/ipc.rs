//! Compositor Unix domain socket control server (`kylver-protocol::ipc`) serving `kylverctl`
//! directly for compositor state/actions and relaying shell commands over `kylver_shell_v1`.

use std::{
    collections::HashMap,
    fs,
    io::ErrorKind,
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
    ControlRequest, ControlResponse, ThemeCommand, bind_listener, read_request,
    socket_path_for_display, write_response,
};
use serde_json::json;
use tracing::{debug, info, warn};

use crate::{shell_protocol::ShellCommandReply, state::KylverState};

/// Bounded server-side timeout waiting for `kylver_shell_manager_v1.shell_reply` so `kylverctl`
/// receives a clean JSON error before its client socket read timeout expires.
const SHELL_REPLY_TIMEOUT: Duration = Duration::from_millis(1500);

struct PendingShellReply {
    stream: UnixStream,
    deadline: Instant,
}

enum DispatchOutcome {
    Immediate(ControlResponse),
    Relayed { seq: u32 },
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
    pending_replies: HashMap<u32, PendingShellReply>,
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
            pending_replies: HashMap::new(),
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

    /// Completes any received/timed-out relayed `shell_reply` entries and accepts + handles all
    /// currently queued client connections without blocking.
    ///
    /// Returns `true` if any control request or shell reply was processed.
    pub fn poll(&mut self, state: &mut KylverState) -> bool {
        let mut handled_any = false;

        // 1. Resolve completed shell_reply events first.
        for reply in state.shell.take_shell_replies() {
            if let Some(mut pending) = self.pending_replies.remove(&reply.seq) {
                let response = format_shell_reply(&reply);
                if let Err(err) = write_response(&mut pending.stream, &response) {
                    debug!(seq = reply.seq, error = %err, "failed to write relayed shell reply");
                }
                handled_any = true;
            }
        }

        // 2. Fail pending relayed commands cleanly if kylver-shell disconnected or timed out.
        if !self.pending_replies.is_empty() {
            let now = Instant::now();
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
                if let Some(mut pending) = self.pending_replies.remove(&seq) {
                    let _ = write_response(&mut pending.stream, &ControlResponse::err(reason));
                    handled_any = true;
                }
            }
        }

        // 3. Accept and process all queued control connections without blocking.
        loop {
            match self.listener.accept() {
                Ok((mut stream, _addr)) => {
                    handled_any = true;
                    // Accepted sockets inherit blocking/non-blocking behavior depending on OS;
                    // ensure blocking mode with bounded socket timeout for single JSON-line I/O.
                    let _ = stream.set_nonblocking(false);
                    let request = match read_request(&stream) {
                        Ok(req) => req,
                        Err(err) => {
                            debug!(error = %err, "failed to decode control IPC request");
                            let _ = write_response(
                                &mut stream,
                                &ControlResponse::err(format!("invalid control request: {err}")),
                            );
                            continue;
                        }
                    };
                    match handle_request(state, request) {
                        DispatchOutcome::Immediate(response) => {
                            if let Err(err) = write_response(&mut stream, &response) {
                                debug!(error = %err, "failed to write control IPC response");
                            }
                        }
                        DispatchOutcome::Relayed { seq } => {
                            self.pending_replies.insert(
                                seq,
                                PendingShellReply {
                                    stream,
                                    deadline: Instant::now() + SHELL_REPLY_TIMEOUT,
                                },
                            );
                        }
                    }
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

        handled_any
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        for (_, mut pending) in self.pending_replies.drain() {
            let _ = write_response(
                &mut pending.stream,
                &ControlResponse::err("compositor shutting down"),
            );
        }
        let _ = fs::remove_file(&self.socket_path);
    }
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
