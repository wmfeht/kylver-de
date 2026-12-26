// SPDX-License-Identifier: MIT

//! Single-instance Unix domain socket coordination for `kylver-settings`.
//!
//! Ensures all launch vectors (`kylver-settings [page]`, `kylverctl settings`, `Mod+Comma`,
//! Start Menu, and shell extensions) converge on a single `org.kylver.Settings` window.
//!
//! Wire format (JSON line):
//! - Request:  `{"op":"focus","page":<string|null>}\n`
//! - Response: `{"ok":true}\n` or `{"ok":false,"error":"..."}\n`

use std::env;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use calloop::channel;
use serde::{Deserialize, Serialize};

/// Default single-instance socket filename under `$XDG_RUNTIME_DIR` (or `/tmp`).
pub const SOCKET_NAME: &str = "kylver-settings.sock";

/// Client/server socket read & write timeout.
const IO_TIMEOUT: Duration = Duration::from_millis(1000);

/// Maximum time the socket listener waits for the UI event loop to acknowledge activation.
/// Kept strictly below [`IO_TIMEOUT`] so an event-loop stall returns an explicit error reply
/// before the client read times out.
const ACTIVATION_TIMEOUT: Duration = Duration::from_millis(500);

/// Maximum accepted single JSON line size (64 KiB).
const MAX_LINE_BYTES: u64 = 64 * 1024;

/// Inbound focus/navigation command delivered to the running settings event loop.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FocusRequest {
    /// Optional target page or deep-link string (e.g. `"appearance"`, `"displays#hdr:DP-1"`).
    pub page: Option<String>,
}

impl FocusRequest {
    /// Parses [`Self::page`] into a structured [`crate::state::PageTarget`] if present and valid.
    #[must_use]
    pub fn target(&self) -> Option<crate::state::PageTarget> {
        self.page
            .as_deref()
            .and_then(crate::state::parse_page_target)
    }
}

/// Pending focus request paired with a one-shot acknowledgement channel back to the socket server.
#[derive(Debug)]
pub struct PendingFocusRequest {
    pub request: FocusRequest,
    reply: Option<mpsc::SyncSender<Result<(), String>>>,
}

impl PendingFocusRequest {
    /// Parses the requested target page if present and valid.
    #[must_use]
    pub fn target(&self) -> Option<crate::state::PageTarget> {
        self.request.target()
    }

    /// Reports the activation outcome back to the waiting caller.
    pub fn acknowledge(mut self, result: Result<(), String>) {
        if let Some(tx) = self.reply.take() {
            let _ = tx.send(result);
        }
    }
}

impl Drop for PendingFocusRequest {
    fn drop(&mut self) {
        if let Some(tx) = self.reply.take() {
            let _ = tx.send(Err(
                "Kylver Settings stopped before acknowledging activation".to_owned(),
            ));
        }
    }
}

/// Outcome of contacting an already-running `kylver-settings` instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FocusAttempt {
    /// No running instance is listening on the socket.
    NotRunning,
    /// An existing instance acknowledged activation on the requested page.
    Focused,
    /// An existing instance is present, but activation failed or timed out.
    Failed(String),
}

#[derive(Debug, Serialize, Deserialize)]
struct WireRequest {
    op: String,
    #[serde(default)]
    page: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct WireResponse {
    ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl WireResponse {
    fn ok() -> Self {
        Self {
            ok: true,
            error: None,
        }
    }

    fn err(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(message.into()),
        }
    }
}

fn recovery_message(detail: &str) -> String {
    format!(
        "{detail}. Find the Settings window ID in `kylverctl window list` and restore it with `kylverctl window unstash <id>`, or close the unresponsive Settings instance and try again."
    )
}

/// Resolves the default single-instance socket path (`$XDG_RUNTIME_DIR/kylver-settings.sock`,
/// falling back to `/tmp/kylver-settings.sock`).
#[must_use]
pub fn default_socket_path() -> PathBuf {
    if let Some(runtime_dir) = env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(runtime_dir).join(SOCKET_NAME);
    }
    PathBuf::from("/tmp").join(SOCKET_NAME)
}

/// Attempts to focus an already-running `kylver-settings` instance via [`default_socket_path`],
/// optionally navigating it to `page`.
///
/// Returns `true` when an existing instance acknowledged activation.
#[must_use]
pub fn try_focus_existing(page: Option<&str>) -> bool {
    matches!(focus_existing(page), FocusAttempt::Focused)
}

/// Attempts to focus an already-running `kylver-settings` instance listening at `socket_path`,
/// optionally navigating it to `page`.
///
/// Returns `true` when an existing instance accepted the connection and replied `{"ok":true}`.
#[must_use]
pub fn try_focus_existing_at(socket_path: &Path, page: Option<&str>) -> bool {
    matches!(focus_existing_at(socket_path, page), FocusAttempt::Focused)
}

/// Attempts to activate an already-running `kylver-settings` instance via [`default_socket_path`],
/// distinguishing between no running instance, confirmed activation, and actionable failure.
#[must_use]
pub fn focus_existing(page: Option<&str>) -> FocusAttempt {
    focus_existing_at(&default_socket_path(), page)
}

/// Attempts to activate an already-running `kylver-settings` instance listening at `socket_path`,
/// distinguishing between no running instance, confirmed activation, and actionable failure.
#[must_use]
pub fn focus_existing_at(socket_path: &Path, page: Option<&str>) -> FocusAttempt {
    focus_existing_at_with_timeout(socket_path, page, IO_TIMEOUT)
}

fn focus_existing_at_with_timeout(
    socket_path: &Path,
    page: Option<&str>,
    timeout: Duration,
) -> FocusAttempt {
    let mut stream = match UnixStream::connect(socket_path) {
        Ok(stream) => stream,
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            ) =>
        {
            return FocusAttempt::NotRunning;
        }
        Err(err) => {
            return FocusAttempt::Failed(recovery_message(&format!(
                "Could not connect to running Kylver Settings instance: {err}"
            )));
        }
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let req = WireRequest {
        op: "focus".to_owned(),
        page: page
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    };
    let Ok(mut payload) = serde_json::to_string(&req) else {
        return FocusAttempt::Failed("Failed to encode Settings activation request".to_owned());
    };
    payload.push('\n');
    if let Err(err) = stream
        .write_all(payload.as_bytes())
        .and_then(|()| stream.flush())
    {
        return FocusAttempt::Failed(recovery_message(&format!(
            "Failed to send activation request to running Kylver Settings instance: {err}"
        )));
    }

    read_focus_response(stream, timeout)
}

fn read_focus_response(stream: UnixStream, timeout: Duration) -> FocusAttempt {
    let mut line = String::new();
    let mut reader = BufReader::new(stream.take(MAX_LINE_BYTES));
    match reader.read_line(&mut line) {
        Ok(0) => FocusAttempt::Failed(recovery_message(
            "Running Kylver Settings instance closed the connection before acknowledging activation",
        )),
        Ok(_) => parse_wire_response(&line),
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::ConnectionReset | ErrorKind::BrokenPipe
            ) =>
        {
            FocusAttempt::Failed(recovery_message(
                "Running Kylver Settings instance closed the connection before acknowledging activation",
            ))
        }
        Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
            FocusAttempt::Failed(recovery_message(&format!(
                "Kylver Settings is already running but did not respond within {}ms (it may be frozen or stashed)",
                timeout.as_millis()
            )))
        }
        Err(err) => FocusAttempt::Failed(recovery_message(&format!(
            "Failed to read activation reply from running Kylver Settings instance: {err}"
        ))),
    }
}

fn parse_wire_response(line: &str) -> FocusAttempt {
    match serde_json::from_str::<WireResponse>(line.trim()) {
        Ok(resp) if resp.ok => FocusAttempt::Focused,
        Ok(resp) => {
            let reason = resp
                .error
                .map(|e| e.trim().to_owned())
                .filter(|e| !e.is_empty())
                .unwrap_or_else(|| {
                    "Kylver Settings could not activate the existing window".to_owned()
                });
            FocusAttempt::Failed(reason)
        }
        Err(err) => FocusAttempt::Failed(recovery_message(&format!(
            "Received invalid activation response from running Kylver Settings instance: {err}"
        ))),
    }
}

/// Active single-instance Unix socket server forwarding [`PendingFocusRequest`]s to a `calloop`
/// channel and waiting for activation acknowledgement.
pub struct SingleInstanceServer {
    socket_path: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SingleInstanceServer {
    /// Binds the single-instance Unix socket at [`default_socket_path`] and returns both the
    /// server guard and the `calloop` receiver channel.
    ///
    /// # Errors
    /// Returns an `std::io::Error` if binding the listener fails.
    pub fn bind_default() -> std::io::Result<(Self, channel::Channel<PendingFocusRequest>)> {
        Self::bind_at(default_socket_path())
    }

    /// Binds a single-instance Unix socket at `socket_path` (cleaning up any stale dead socket
    /// file first) and spawns a lightweight listener thread pushing [`PendingFocusRequest`]s to
    /// `calloop`.
    ///
    /// # Errors
    /// Returns an `std::io::Error` if creating parent directories or binding the socket fails.
    pub fn bind_at(
        socket_path: PathBuf,
    ) -> std::io::Result<(Self, channel::Channel<PendingFocusRequest>)> {
        Self::bind_at_with_timeout(socket_path, ACTIVATION_TIMEOUT)
    }

    fn bind_at_with_timeout(
        socket_path: PathBuf,
        activation_timeout: Duration,
    ) -> std::io::Result<(Self, channel::Channel<PendingFocusRequest>)> {
        prepare_socket_path(&socket_path)?;
        let listener = UnixListener::bind(&socket_path)?;
        listener.set_nonblocking(true)?;

        let (tx, rx) = channel::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let path_for_log = socket_path.clone();

        let ctx = AcceptContext {
            listener,
            tx,
            stop: stop_thread,
            path: path_for_log,
            activation_timeout,
        };
        let thread = thread::Builder::new()
            .name("kylver-settings-instance".to_owned())
            .spawn(move || {
                accept_requests(&ctx);
            })?;

        Ok((
            Self {
                socket_path,
                stop,
                thread: Some(thread),
            },
            rx,
        ))
    }

    /// Returns the filesystem path of the bound Unix socket.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

fn prepare_socket_path(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    if !path.exists() {
        return Ok(());
    }
    if UnixStream::connect(path).is_ok() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AddrInUse,
            format!(
                "another kylver-settings instance is already listening on {}",
                path.display()
            ),
        ));
    }
    // Remove a stale socket left by an unclean exit.
    let _ = fs::remove_file(path);
    Ok(())
}

struct AcceptContext {
    listener: UnixListener,
    tx: channel::Sender<PendingFocusRequest>,
    stop: Arc<AtomicBool>,
    path: PathBuf,
    activation_timeout: Duration,
}

fn accept_requests(ctx: &AcceptContext) {
    while !ctx.stop.load(Ordering::Relaxed) {
        match ctx.listener.accept() {
            Ok((stream, _)) => handle_connection(stream, &ctx.tx, ctx.activation_timeout),
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(25));
            }
            Err(err) => {
                if !ctx.stop.load(Ordering::Relaxed) {
                    tracing::debug!(
                        path = %ctx.path.display(),
                        error = %err,
                        "single-instance socket accept error"
                    );
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

impl Drop for SingleInstanceServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        let _ = fs::remove_file(&self.socket_path);
    }
}

fn handle_connection(
    mut stream: UnixStream,
    tx: &channel::Sender<PendingFocusRequest>,
    activation_timeout: Duration,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));

    let response = process_focus_request(&stream, tx, activation_timeout);
    if let Ok(mut reply) = serde_json::to_string(&response) {
        reply.push('\n');
        let _ = stream.write_all(reply.as_bytes());
        let _ = stream.flush();
    }
}

fn process_focus_request(
    stream: &UnixStream,
    tx: &channel::Sender<PendingFocusRequest>,
    activation_timeout: Duration,
) -> WireResponse {
    let mut line = String::new();
    let mut reader = BufReader::new(stream.take(MAX_LINE_BYTES));
    match reader.read_line(&mut line) {
        Ok(0) => return WireResponse::err("Empty focus request"),
        Ok(_) => {}
        Err(err) => return WireResponse::err(format!("Failed to read focus request: {err}")),
    }
    let req = match serde_json::from_str::<WireRequest>(line.trim()) {
        Ok(req) if req.op.eq_ignore_ascii_case("focus") => req,
        Ok(_) => return WireResponse::err("Unsupported single-instance request"),
        Err(err) => return WireResponse::err(format!("Invalid focus request: {err}")),
    };
    let page = req
        .page
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty());
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    let pending = PendingFocusRequest {
        request: FocusRequest { page },
        reply: Some(reply_tx),
    };
    if tx.send(pending).is_err() {
        return WireResponse::err("Kylver Settings event loop is no longer running");
    }
    match reply_rx.recv_timeout(activation_timeout) {
        Ok(Ok(())) => WireResponse::ok(),
        Ok(Err(message)) => WireResponse::err(message),
        Err(mpsc::RecvTimeoutError::Timeout) => WireResponse::err(recovery_message(&format!(
            "Kylver Settings event loop did not acknowledge activation within {}ms (it may be frozen or stashed)",
            activation_timeout.as_millis()
        ))),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            WireResponse::err("Kylver Settings stopped before acknowledging activation")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spawn_ack_loop(
        rx: channel::Channel<PendingFocusRequest>,
        reply: Result<(), String>,
    ) -> JoinHandle<Vec<FocusRequest>> {
        thread::spawn(move || {
            let mut received = Vec::new();
            let mut loop_handle: calloop::EventLoop<(Vec<FocusRequest>, Result<(), String>)> =
                calloop::EventLoop::try_new().expect("event loop");
            loop_handle
                .handle()
                .insert_source(rx, |ev, _, state| {
                    if let channel::Event::Msg(pending) = ev {
                        state.0.push(pending.request.clone());
                        pending.acknowledge(state.1.clone());
                    }
                })
                .expect("insert channel");

            let mut state = (Vec::new(), reply);
            for _ in 0..20 {
                let _ = loop_handle.dispatch(Duration::from_millis(15), &mut state);
                if state.0.len() >= 2 {
                    break;
                }
            }
            received.extend(state.0);
            received
        })
    }

    #[test]
    fn single_instance_socket_round_trip_and_cleanup() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let sock = dir.path().join("kylver-settings.sock");

        assert_eq!(
            focus_existing_at(&sock, Some("bar")),
            FocusAttempt::NotRunning
        );

        let (server, rx) = SingleInstanceServer::bind_at(sock.clone()).expect("bind socket");
        assert!(sock.exists());

        let worker = spawn_ack_loop(rx, Ok(()));
        assert_eq!(
            focus_existing_at(&sock, Some("notifications")),
            FocusAttempt::Focused
        );
        assert!(try_focus_existing_at(&sock, None));

        let received = worker.join().expect("ack loop");
        assert_eq!(
            received,
            vec![
                FocusRequest {
                    page: Some("notifications".to_owned()),
                },
                FocusRequest { page: None },
            ]
        );

        drop(server);
        assert!(
            !sock.exists(),
            "dropping SingleInstanceServer must clean up socket file"
        );
    }

    #[test]
    fn single_instance_reports_activation_error_from_event_loop() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let sock = dir.path().join("kylver-settings.sock");
        let (server, rx) = SingleInstanceServer::bind_at(sock.clone()).expect("bind socket");
        let worker = thread::spawn(move || {
            let mut loop_handle: calloop::EventLoop<()> =
                calloop::EventLoop::try_new().expect("event loop");
            loop_handle
                .handle()
                .insert_source(rx, |ev, _, ()| {
                    if let channel::Event::Msg(pending) = ev {
                        pending.acknowledge(Err("session is locked".to_owned()));
                    }
                })
                .expect("insert channel");
            let _ = loop_handle.dispatch(Duration::from_millis(250), &mut ());
        });

        let outcome = focus_existing_at(&sock, Some("bar"));
        worker.join().expect("ack worker");
        drop(server);

        match outcome {
            FocusAttempt::Failed(msg) => {
                assert!(msg.contains("session is locked"), "unexpected msg: {msg}");
                assert!(
                    !msg.contains("unstash"),
                    "actionable server error must not append generic recovery hint: {msg}"
                );
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn single_instance_event_loop_stall_returns_explicit_timeout_error() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let sock = dir.path().join("kylver-settings.sock");
        let (server, _rx) =
            SingleInstanceServer::bind_at_with_timeout(sock.clone(), Duration::from_millis(80))
                .expect("bind socket");

        let outcome =
            focus_existing_at_with_timeout(&sock, Some("audio"), Duration::from_millis(500));
        drop(server);

        match outcome {
            FocusAttempt::Failed(msg) => {
                assert!(msg.contains("did not acknowledge"), "unexpected msg: {msg}");
                assert!(msg.contains("frozen"), "unexpected msg: {msg}");
                assert!(
                    msg.contains("kylverctl window unstash <id>"),
                    "missing recovery hint: {msg}"
                );
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn single_instance_frozen_listener_times_out_with_recovery_message() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let sock = dir.path().join("kylver-settings.sock");
        let listener = UnixListener::bind(&sock).expect("bind silent mock");
        let hold = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            thread::sleep(Duration::from_millis(250));
            drop(stream);
        });

        let outcome = focus_existing_at_with_timeout(&sock, Some("bar"), Duration::from_millis(80));
        hold.join().expect("hold thread");

        match outcome {
            FocusAttempt::Failed(msg) => {
                assert!(msg.contains("did not respond"), "unexpected msg: {msg}");
                assert!(msg.contains("frozen"), "unexpected msg: {msg}");
                assert!(
                    msg.contains("kylverctl window unstash <id>"),
                    "missing recovery hint: {msg}"
                );
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn single_instance_immediate_disconnect_returns_failure() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let sock = dir.path().join("kylver-settings.sock");
        let listener = UnixListener::bind(&sock).expect("bind closing mock");
        let closer = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut line = String::new();
            let _ = BufReader::new(&stream).read_line(&mut line);
            drop(stream);
        });

        let outcome = focus_existing_at(&sock, Some("bar"));
        closer.join().expect("closer thread");

        match outcome {
            FocusAttempt::Failed(msg) => {
                assert!(
                    msg.contains("closed the connection"),
                    "unexpected msg: {msg}"
                );
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }
}
