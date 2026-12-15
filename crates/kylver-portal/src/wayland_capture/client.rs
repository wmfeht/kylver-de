//! Thread-safe capture handle and cancellation of outstanding snapshot requests.
use rustix::event::{EventfdFlags, eventfd};
use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
};
use tokio::time::timeout as tokio_timeout;

use super::worker::signal_eventfd;

use super::*;

#[derive(Clone, Debug)]
struct WorkerCommandSender {
    tx: mpsc::UnboundedSender<WorkerCommand>,
    wakeup: Arc<OwnedFd>,
}

impl WorkerCommandSender {
    fn send(&self, cmd: WorkerCommand) -> Result<(), CaptureError> {
        self.tx.send(cmd).map_err(|_| CaptureError::WorkerStopped)?;
        signal_eventfd(&self.wakeup);
        Ok(())
    }

    fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}

/// Thread-safe handle to the background `kylver-pw-wl` Wayland capture client worker.
#[derive(Debug)]
pub struct WaylandCaptureClient {
    catalog: Arc<RwLock<CaptureCatalog>>,
    cmd_tx: WorkerCommandSender,
    alive: Arc<AtomicBool>,
    #[cfg(test)]
    poll_iterations: Arc<AtomicU64>,
    next_session_id: AtomicU64,
    next_snapshot_id: AtomicU64,
    worker: Mutex<Option<JoinHandle<()>>>,
}

struct SnapshotCancelGuard {
    snapshot_id: u64,
    cmd_tx: WorkerCommandSender,
    armed: bool,
}

impl SnapshotCancelGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for SnapshotCancelGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.cmd_tx.send(WorkerCommand::CancelSnapshot {
                snapshot_id: self.snapshot_id,
            });
        }
    }
}

impl WaylandCaptureClient {
    /// Connects to the active Wayland compositor (`WAYLAND_DISPLAY`), performs an initial registry
    /// roundtrip to populate outputs and toplevels, and starts the `kylver-pw-wl` worker thread.
    pub fn connect() -> Result<Self, CaptureError> {
        let conn =
            Connection::connect_to_env().map_err(|err| CaptureError::Connect(err.to_string()))?;
        Self::connect_with_connection(conn)
    }

    /// Starts the `kylver-pw-wl` worker thread over an already established Wayland [`Connection`].
    pub fn connect_with_connection(conn: Connection) -> Result<Self, CaptureError> {
        let wakeup_fd = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)
            .map_err(|err| CaptureError::WorkerSpawn(format!("eventfd failed: {err}")))?;
        let wakeup = Arc::new(wakeup_fd);
        let catalog = Arc::new(RwLock::new(CaptureCatalog::new()));
        let alive = Arc::new(AtomicBool::new(true));
        #[cfg(test)]
        let poll_iterations = Arc::new(AtomicU64::new(0));
        let (raw_tx, cmd_rx) = mpsc::unbounded_channel();
        let cmd_tx = WorkerCommandSender {
            tx: raw_tx,
            wakeup: Arc::clone(&wakeup),
        };
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), CaptureError>>(1);
        let worker_catalog = Arc::clone(&catalog);
        let worker_alive = Arc::clone(&alive);
        #[cfg(test)]
        let worker_iterations = Arc::clone(&poll_iterations);

        let handle = thread::Builder::new()
            .name("kylver-pw-wl".to_owned())
            .spawn(move || {
                worker::Worker {
                    cmd_rx,
                    wakeup_fd: wakeup,
                    alive: worker_alive,
                    #[cfg(test)]
                    poll_iterations: worker_iterations,
                    ready_tx,
                }
                .run(&conn, worker_catalog);
            })
            .map_err(|err| CaptureError::WorkerSpawn(err.to_string()))?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                catalog,
                cmd_tx,
                alive,
                #[cfg(test)]
                poll_iterations,
                next_session_id: AtomicU64::new(1),
                next_snapshot_id: AtomicU64::new(1),
                worker: Mutex::new(Some(handle)),
            }),
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                let _ = handle.join();
                Err(CaptureError::WorkerStopped)
            }
        }
    }

    /// Returns `true` while the background `kylver-pw-wl` worker thread is still running and
    /// connected to the Wayland compositor.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire) && !self.cmd_tx.is_closed()
    }

    #[cfg(test)]
    pub(crate) fn poll_iterations(&self) -> u64 {
        self.poll_iterations.load(Ordering::Relaxed)
    }

    /// Returns a cloned snapshot of the live output and toplevel catalog.
    #[must_use]
    pub fn catalog(&self) -> CaptureCatalog {
        self.catalog
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns all currently connected Wayland outputs.
    #[must_use]
    pub fn outputs(&self) -> Vec<OutputCatalogEntry> {
        self.catalog
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .outputs()
    }

    /// Returns all currently open Wayland/XWayland toplevel windows.
    #[must_use]
    pub fn toplevels(&self) -> Vec<ToplevelCatalogEntry> {
        self.catalog
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .toplevels()
    }

    /// Allocates a fresh unique session identifier for [`CaptureSessionCommand::Start`].
    #[must_use]
    pub fn allocate_session_id(&self) -> u64 {
        self.next_session_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Captures a single one-shot RGBA8 image of `target` (used for `Screenshot` and source-picker
    /// thumbnails) with [`DEFAULT_SNAPSHOT_TIMEOUT`], tearing down all Wayland and `memfd`
    /// resources immediately on completion, timeout, or future cancellation.
    pub async fn capture_snapshot(
        &self,
        target: CaptureTarget,
        include_cursor: bool,
    ) -> Result<CapturedImage, CaptureError> {
        self.capture_snapshot_with_timeout(target, include_cursor, DEFAULT_SNAPSHOT_TIMEOUT)
            .await
    }

    /// Captures a single one-shot RGBA8 image of `target` bounded by `timeout`, guaranteeing
    /// immediate worker-side session teardown if the future times out or is dropped.
    pub async fn capture_snapshot_with_timeout(
        &self,
        target: CaptureTarget,
        include_cursor: bool,
        timeout: Duration,
    ) -> Result<CapturedImage, CaptureError> {
        let snapshot_id = self.next_snapshot_id.fetch_add(1, Ordering::Relaxed);
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(WorkerCommand::Snapshot(SnapshotRequest {
                snapshot_id,
                target,
                include_cursor,
                reply_tx,
            }))
            .map_err(|_| CaptureError::WorkerStopped)?;

        let mut cancel_guard = SnapshotCancelGuard {
            snapshot_id,
            cmd_tx: self.cmd_tx.clone(),
            armed: true,
        };

        match tokio_timeout(timeout, reply_rx).await {
            Ok(Ok(res)) => {
                cancel_guard.disarm();
                res
            }
            Ok(Err(_)) => {
                cancel_guard.disarm();
                Err(CaptureError::WorkerStopped)
            }
            Err(_) => {
                // Dropping `cancel_guard` sends `WorkerCommand::CancelSnapshot` to tear down the
                // compositor session and memfd pool cleanly.
                Err(CaptureError::Timeout(timeout))
            }
        }
    }

    /// Convenience helper that starts a continuous capture session and returns its assigned
    /// `(session_id, event_rx)`.
    pub fn start_session(
        &self,
        target: CaptureTarget,
        cursor_mode: CursorMode,
        start_paused: bool,
    ) -> Result<(u64, mpsc::UnboundedReceiver<CaptureSessionEvent>), CaptureError> {
        let session_id = self.allocate_session_id();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        self.send_session_command(CaptureSessionCommand::Start {
            session_id,
            target,
            cursor_mode,
            start_paused,
            event_tx,
        })?;
        Ok((session_id, event_rx))
    }

    /// Dispatches a [`CaptureSessionCommand`] to the `kylver-pw-wl` worker thread.
    pub fn send_session_command(&self, cmd: CaptureSessionCommand) -> Result<(), CaptureError> {
        self.cmd_tx.send(WorkerCommand::Session(cmd))
    }

    /// Signals the `kylver-pw-wl` worker thread to tear down all active sessions and exit cleanly.
    pub fn shutdown(&self) {
        let _ = self.cmd_tx.send(WorkerCommand::Shutdown);
        if let Some(handle) = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = handle.join();
        }
        self.alive.store(false, Ordering::Release);
    }
}

impl Drop for WaylandCaptureClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}
