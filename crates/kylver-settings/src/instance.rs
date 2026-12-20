// SPDX-License-Identifier: MIT

//! Single-instance Unix domain socket coordination for `kylver-settings`.
//!
//! Ensures all launch vectors (`kylver-settings [page]`, `kylverctl settings`, `Mod+Comma`,
//! Start Menu, and shell extensions) converge on a single `org.kylver.Settings` window.
//!
//! Wire format (JSON line):
//! - Request:  `{"op":"focus","page":<string|null>}\n`
//! - Response: `{"ok":true}\n`

use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use calloop::channel;
use serde::{Deserialize, Serialize};

/// Default single-instance socket filename under `$XDG_RUNTIME_DIR` (or `/tmp`).
pub const SOCKET_NAME: &str = "kylver-settings.sock";

/// Client/server socket read & write timeout.
const IO_TIMEOUT: Duration = Duration::from_millis(750);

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

#[derive(Debug, Serialize, Deserialize)]
struct WireRequest {
    op: String,
    #[serde(default)]
    page: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct WireResponse {
    ok: bool,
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
/// Returns `true` when an existing instance acknowledged the focus request.
#[must_use]
pub fn try_focus_existing(page: Option<&str>) -> bool {
    try_focus_existing_at(&default_socket_path(), page)
}

/// Attempts to focus an already-running `kylver-settings` instance listening at `socket_path`,
/// optionally navigating it to `page`.
///
/// Returns `true` when an existing instance accepted the connection and replied `{"ok":true}`.
#[must_use]
pub fn try_focus_existing_at(socket_path: &Path, page: Option<&str>) -> bool {
    let Ok(mut stream) = UnixStream::connect(socket_path) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));

    let req = WireRequest {
        op: "focus".to_owned(),
        page: page
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    };
    let Ok(mut payload) = serde_json::to_string(&req) else {
        return false;
    };
    payload.push('\n');
    if stream.write_all(payload.as_bytes()).is_err() || stream.flush().is_err() {
        return false;
    }

    let mut line = String::new();
    let mut reader = BufReader::new(stream.take(MAX_LINE_BYTES));
    if reader.read_line(&mut line).is_err() {
        return false;
    }
    serde_json::from_str::<WireResponse>(line.trim()).is_ok_and(|resp| resp.ok)
}

/// Active single-instance Unix socket server forwarding [`FocusRequest`]s to a `calloop` channel.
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
    pub fn bind_default() -> std::io::Result<(Self, channel::Channel<FocusRequest>)> {
        Self::bind_at(default_socket_path())
    }

    /// Binds a single-instance Unix socket at `socket_path` (cleaning up any stale dead socket
    /// file first) and spawns a lightweight listener thread pushing [`FocusRequest`]s to `calloop`.
    ///
    /// # Errors
    /// Returns an `std::io::Error` if creating parent directories or binding the socket fails.
    pub fn bind_at(
        socket_path: PathBuf,
    ) -> std::io::Result<(Self, channel::Channel<FocusRequest>)> {
        prepare_socket_path(&socket_path)?;
        let listener = UnixListener::bind(&socket_path)?;
        listener.set_nonblocking(true)?;

        let (tx, rx) = channel::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let path_for_log = socket_path.clone();

        let thread = thread::Builder::new()
            .name("kylver-settings-instance".to_owned())
            .spawn(move || {
                accept_requests(&listener, &tx, &stop_thread, &path_for_log);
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

fn accept_requests(
    listener: &UnixListener,
    tx: &channel::Sender<FocusRequest>,
    stop: &AtomicBool,
    path: &Path,
) {
    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => handle_connection(stream, tx),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(25));
            }
            Err(err) => {
                if !stop.load(Ordering::Relaxed) {
                    tracing::debug!(
                        path = %path.display(),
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

fn handle_connection(mut stream: UnixStream, tx: &channel::Sender<FocusRequest>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));

    let mut line = String::new();
    let ok = {
        let mut reader = BufReader::new((&stream).take(MAX_LINE_BYTES));
        match reader.read_line(&mut line) {
            Ok(n) if n > 0 => match serde_json::from_str::<WireRequest>(line.trim()) {
                Ok(req) if req.op.eq_ignore_ascii_case("focus") => {
                    let page = req
                        .page
                        .map(|p| p.trim().to_owned())
                        .filter(|p| !p.is_empty());
                    tx.send(FocusRequest { page }).is_ok()
                }
                _ => false,
            },
            _ => false,
        }
    };

    if let Ok(mut reply) = serde_json::to_string(&WireResponse { ok }) {
        reply.push('\n');
        let _ = stream.write_all(reply.as_bytes());
        let _ = stream.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_instance_socket_round_trip_and_cleanup() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let sock = dir.path().join("kylver-settings.sock");

        // No server listening yet -> returns false.
        assert!(!try_focus_existing_at(&sock, Some("bar")));

        let (server, rx) = SingleInstanceServer::bind_at(sock.clone()).expect("bind socket");
        assert!(sock.exists());

        // Focus with page slug.
        assert!(try_focus_existing_at(&sock, Some("notifications")));
        // Focus with None.
        assert!(try_focus_existing_at(&sock, None));

        // Drain channel events via a brief calloop dispatch or direct poll.
        let mut received = Vec::new();
        let mut loop_handle: calloop::EventLoop<Vec<FocusRequest>> =
            calloop::EventLoop::try_new().expect("event loop");
        loop_handle
            .handle()
            .insert_source(rx, |ev, _, out| {
                if let channel::Event::Msg(req) = ev {
                    out.push(req);
                }
            })
            .expect("insert channel");

        for _ in 0..10 {
            let _ = loop_handle.dispatch(Duration::from_millis(20), &mut received);
            if received.len() >= 2 {
                break;
            }
        }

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
}
