// SPDX-License-Identifier: MIT

use std::{
    collections::BTreeMap,
    os::fd::OwnedFd,
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use rustix::event::{EventfdFlags, eventfd};
use thiserror::Error;
use tokio::sync::mpsc;

mod state;
mod worker;

pub const INITIAL_RECONNECT_BACKOFF: Duration = Duration::from_millis(50);

pub const MAX_RECONNECT_BACKOFF: Duration = Duration::from_secs(5);

#[derive(Debug, Error)]
pub enum PortalWaylandError {
    #[error("failed to spawn portal Wayland worker: {0}")]
    WorkerSpawn(String),
    #[error("portal Wayland worker has stopped")]
    WorkerStopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortalSessionMonitorEvent {
    StateChanged { state: u32 },
    ScreensaverActiveChanged { active: bool },
}

#[derive(Debug, Clone)]
pub(crate) enum WaylandEndpoint {
    Env,
    SocketPath(PathBuf),
}

pub(crate) enum PortalWaylandCommand {
    AddInhibit {
        id: u64,
        app_id: String,
        reason: String,
        flags: u32,
    },
    RemoveInhibit {
        id: u64,
    },
    AddMonitor {
        id: u64,
        event_tx: mpsc::UnboundedSender<PortalSessionMonitorEvent>,
    },
    QueryEndResponse {
        id: u64,
    },
    RemoveMonitor {
        id: u64,
    },
    Shutdown,
}

#[derive(Debug, Default)]
pub(crate) struct SharedStatus {
    connected: AtomicBool,
    has_bridge_manager: AtomicBool,
    connect_count: AtomicU64,
    globals: RwLock<BTreeMap<String, u32>>,
}

impl SharedStatus {
    fn set_connected(&self, globals: &BTreeMap<String, (u32, u32)>, has_manager: bool) {
        self.update_globals(globals);
        self.has_bridge_manager
            .store(has_manager, Ordering::Release);
        self.connected.store(true, Ordering::Release);
        self.connect_count.fetch_add(1, Ordering::AcqRel);
    }

    fn set_disconnected(&self) {
        self.connected.store(false, Ordering::Release);
        self.has_bridge_manager.store(false, Ordering::Release);
        self.globals
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    fn update_globals(&self, globals: &BTreeMap<String, (u32, u32)>) {
        let mut guard = self
            .globals
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
        for (iface, &(_name, version)) in globals {
            guard.insert(iface.clone(), version);
        }
    }

    fn set_has_bridge_manager(&self, has_manager: bool) {
        self.has_bridge_manager
            .store(has_manager, Ordering::Release);
    }
}

#[must_use]
pub fn next_reconnect_backoff(current: Duration) -> Duration {
    current.saturating_mul(2).min(MAX_RECONNECT_BACKOFF)
}

#[derive(Clone, Debug)]
struct CommandSender {
    tx: mpsc::UnboundedSender<PortalWaylandCommand>,
    wakeup: Arc<OwnedFd>,
}

impl CommandSender {
    fn send(&self, cmd: PortalWaylandCommand) -> Result<(), PortalWaylandError> {
        self.tx
            .send(cmd)
            .map_err(|_| PortalWaylandError::WorkerStopped)?;
        worker::signal_eventfd(&self.wakeup);
        Ok(())
    }
}

#[derive(Debug)]
pub struct PortalWaylandClient {
    status: Arc<SharedStatus>,
    cmd_tx: CommandSender,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl PortalWaylandClient {
    pub fn connect_lazy() -> Result<Self, PortalWaylandError> {
        Self::spawn(WaylandEndpoint::Env)
    }

    pub fn connect_socket(path: PathBuf) -> Result<Self, PortalWaylandError> {
        Self::spawn(WaylandEndpoint::SocketPath(path))
    }

    fn spawn(endpoint: WaylandEndpoint) -> Result<Self, PortalWaylandError> {
        let wakeup_fd = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)
            .map_err(|err| PortalWaylandError::WorkerSpawn(format!("eventfd failed: {err}")))?;
        let wakeup = Arc::new(wakeup_fd);
        let status = Arc::new(SharedStatus::default());
        let (raw_tx, cmd_rx) = mpsc::unbounded_channel();
        let cmd_tx = CommandSender {
            tx: raw_tx,
            wakeup: Arc::clone(&wakeup),
        };
        let worker_status = Arc::clone(&status);
        let handle = thread::Builder::new()
            .name("kylver-portal-wl".to_owned())
            .spawn(move || {
                worker::Worker::new(endpoint, cmd_rx, wakeup, worker_status).run();
            })
            .map_err(|err| PortalWaylandError::WorkerSpawn(err.to_string()))?;

        Ok(Self {
            status,
            cmd_tx,
            worker: Mutex::new(Some(handle)),
        })
    }

    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.status.connected.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn has_bridge_manager(&self) -> bool {
        self.status.has_bridge_manager.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn connect_count(&self) -> u64 {
        self.status.connect_count.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn reconnect_count(&self) -> u64 {
        self.connect_count().saturating_sub(1)
    }

    #[must_use]
    pub fn has_global(&self, interface: &str) -> bool {
        self.status
            .globals
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(interface)
    }

    #[must_use]
    pub fn global_version(&self, interface: &str) -> Option<u32> {
        self.status
            .globals
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(interface)
            .copied()
    }

    pub fn add_inhibit(
        &self,
        id: u64,
        app_id: String,
        reason: String,
        flags: u32,
    ) -> Result<(), PortalWaylandError> {
        self.cmd_tx.send(PortalWaylandCommand::AddInhibit {
            id,
            app_id,
            reason,
            flags,
        })
    }

    pub fn remove_inhibit(&self, id: u64) -> Result<(), PortalWaylandError> {
        self.cmd_tx.send(PortalWaylandCommand::RemoveInhibit { id })
    }

    pub fn add_monitor(
        &self,
        id: u64,
    ) -> Result<mpsc::UnboundedReceiver<PortalSessionMonitorEvent>, PortalWaylandError> {
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        self.cmd_tx
            .send(PortalWaylandCommand::AddMonitor { id, event_tx })?;
        Ok(event_rx)
    }

    pub fn query_end_response(&self, id: u64) -> Result<(), PortalWaylandError> {
        self.cmd_tx
            .send(PortalWaylandCommand::QueryEndResponse { id })
    }

    pub fn remove_monitor(&self, id: u64) -> Result<(), PortalWaylandError> {
        self.cmd_tx.send(PortalWaylandCommand::RemoveMonitor { id })
    }

    pub fn shutdown(&self) {
        let _ = self.cmd_tx.send(PortalWaylandCommand::Shutdown);
        let handle = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
}

impl Drop for PortalWaylandClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_backoff_doubles_and_caps_at_max() {
        let mut backoff = INITIAL_RECONNECT_BACKOFF;
        assert_eq!(backoff, Duration::from_millis(50));
        backoff = next_reconnect_backoff(backoff);
        assert_eq!(backoff, Duration::from_millis(100));
        for _ in 0..16 {
            backoff = next_reconnect_backoff(backoff);
        }
        assert_eq!(backoff, MAX_RECONNECT_BACKOFF);
    }

    #[test]
    fn reconnect_backoff_grows_on_immediate_disconnect() {
        use std::{os::unix::net::UnixListener, time::Instant};

        let sock = std::env::temp_dir().join(format!(
            "kylver-portal-wl-backoff-{}.sock",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).expect("bind");
        let client = PortalWaylandClient::connect_socket(sock.clone()).expect("client");

        let mut accepts = Vec::with_capacity(4);
        for _ in 0..4 {
            let (stream, _) = listener.accept().expect("accept");
            accepts.push(Instant::now());
            drop(stream);
        }
        client.shutdown();
        let _ = std::fs::remove_file(&sock);

        let total = accepts[3].duration_since(accepts[0]);
        assert!(
            total >= Duration::from_millis(280),
            "expected exponential backoff across immediate disconnects (50+100+200ms), got {total:?}"
        );
    }
}
