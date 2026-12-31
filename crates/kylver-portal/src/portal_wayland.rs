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
use tokio::sync::{mpsc, oneshot};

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

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PortalWallpaperApplyError {
    #[error("compositor portal bridge is unavailable: {0}")]
    Unavailable(String),
    #[error("compositor rejected wallpaper (code {code}): {message}")]
    Rejected { code: u32, message: String },
    #[error("wallpaper request was cancelled")]
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortalHotkeyEvent {
    Bound {
        shortcut_id: String,
        trigger: String,
    },
    BindFailed {
        shortcut_id: String,
        reason: u32,
        message: String,
    },
    Activated {
        shortcut_id: String,
        timestamp_ms: u64,
        activation_token: String,
    },
    Deactivated {
        shortcut_id: String,
        timestamp_ms: u64,
    },
    Revoked {
        shortcut_id: String,
        reason: u32,
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortalCaptureZone {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortalPointerBarrier {
    pub id: u32,
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PortalInputCaptureBridgeError {
    #[error("compositor input-capture bridge is unavailable: {0}")]
    Unavailable(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum PortalInputCaptureEvent {
    ZonesChanged {
        zone_set: u32,
        zones: Vec<PortalCaptureZone>,
    },
    Activated {
        activation_id: u32,
        barrier_id: u32,
        x: f64,
        y: f64,
    },
    Deactivated {
        activation_id: u32,
    },
    Disabled,
    PointerMotion {
        time_ms: u32,
        dx: f64,
        dy: f64,
    },
    PointerButton {
        time_ms: u32,
        button: u32,
        pressed: bool,
    },
    PointerAxis {
        time_ms: u32,
        axis: VirtualPointerAxis,
        value: f64,
    },
    PointerAxisDiscrete {
        time_ms: u32,
        axis: VirtualPointerAxis,
        value120: i32,
    },
    PointerFrame,
    KeyboardKey {
        time_ms: u32,
        evdev_key: u32,
        pressed: bool,
    },
    KeyboardModifiers {
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtualPointerAxis {
    Vertical,
    Horizontal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtualPointerAxisSource {
    Wheel,
    Finger,
    Continuous,
    WheelTilt,
}

#[derive(Debug, Clone, PartialEq)]
pub enum VirtualInputCommand {
    PointerMotion {
        time_ms: u32,
        dx: f64,
        dy: f64,
    },
    PointerMotionAbsolute {
        time_ms: u32,
        x: u32,
        y: u32,
        x_extent: u32,
        y_extent: u32,
    },
    PointerButton {
        time_ms: u32,
        button: u32,
        pressed: bool,
    },
    PointerAxis {
        time_ms: u32,
        axis: VirtualPointerAxis,
        value: f64,
    },
    PointerAxisSource {
        source: VirtualPointerAxisSource,
    },
    PointerAxisStop {
        time_ms: u32,
        axis: VirtualPointerAxis,
    },
    PointerAxisDiscrete {
        time_ms: u32,
        axis: VirtualPointerAxis,
        value: f64,
        discrete: i32,
    },
    PointerFrame,
    KeyboardKey {
        time_ms: u32,
        evdev_keycode: u32,
        pressed: bool,
    },
    KeyboardModifiers {
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    },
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
    SetWallpaper {
        id: u64,
        app_id: String,
        path: String,
        target: u32,
        reply_tx: oneshot::Sender<Result<(), PortalWallpaperApplyError>>,
    },
    CancelWallpaper {
        id: u64,
    },
    AddHotkeySession {
        id: u64,
        app_id: String,
        event_tx: mpsc::UnboundedSender<PortalHotkeyEvent>,
    },
    BindHotkey {
        session_id: u64,
        shortcut_id: String,
        description: String,
        trigger: String,
    },
    UnbindHotkey {
        session_id: u64,
        shortcut_id: String,
    },
    ClearHotkeys {
        session_id: u64,
    },
    RemoveHotkeySession {
        id: u64,
    },
    AddVirtualInputSession {
        id: u64,
        want_pointer: bool,
        want_keyboard: bool,
        keymap_xkb: Arc<[u8]>,
    },
    SendVirtualInput {
        id: u64,
        commands: Vec<VirtualInputCommand>,
    },
    RemoveVirtualInputSession {
        id: u64,
    },
    AddInputCaptureSession {
        id: u64,
        app_id: String,
        capabilities: u32,
        event_tx: mpsc::UnboundedSender<PortalInputCaptureEvent>,
    },
    CommitInputCaptureBarriers {
        session_id: u64,
        commit_id: u32,
        zone_set: u32,
        barriers: Vec<PortalPointerBarrier>,
        reply_tx: oneshot::Sender<Result<Vec<u32>, PortalInputCaptureBridgeError>>,
    },
    EnableInputCapture {
        id: u64,
    },
    DisableInputCapture {
        id: u64,
    },
    ReleaseInputCapture {
        id: u64,
        activation_id: u32,
        cursor_pos: Option<(f64, f64)>,
    },
    RemoveInputCaptureSession {
        id: u64,
    },
    Shutdown,
}

#[derive(Debug, Default)]
pub(crate) struct SharedStatus {
    connected: AtomicBool,
    has_bridge_manager: AtomicBool,
    bridge_manager_version: AtomicU64,
    connect_count: AtomicU64,
    globals: RwLock<BTreeMap<String, u32>>,
}

impl SharedStatus {
    fn set_connected(
        &self,
        globals: &BTreeMap<String, (u32, u32)>,
        has_manager: bool,
        manager_version: u32,
    ) {
        self.update_globals(globals);
        self.has_bridge_manager
            .store(has_manager, Ordering::Release);
        self.bridge_manager_version
            .store(u64::from(manager_version), Ordering::Release);
        self.connected.store(true, Ordering::Release);
        self.connect_count.fetch_add(1, Ordering::AcqRel);
    }

    fn set_disconnected(&self) {
        self.connected.store(false, Ordering::Release);
        self.has_bridge_manager.store(false, Ordering::Release);
        self.bridge_manager_version.store(0, Ordering::Release);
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

    fn set_bridge_manager(&self, has_manager: bool, version: u32) {
        self.has_bridge_manager
            .store(has_manager, Ordering::Release);
        self.bridge_manager_version
            .store(u64::from(version), Ordering::Release);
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
    next_wallpaper_id: AtomicU64,
    next_hotkey_session_id: AtomicU64,
    next_virtual_input_session_id: AtomicU64,
    next_input_capture_session_id: AtomicU64,
    next_barrier_commit_id: AtomicU64,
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
            next_wallpaper_id: AtomicU64::new(1),
            next_hotkey_session_id: AtomicU64::new(1),
            next_virtual_input_session_id: AtomicU64::new(1),
            next_input_capture_session_id: AtomicU64::new(1),
            next_barrier_commit_id: AtomicU64::new(1),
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

    #[must_use]
    pub fn bridge_manager_version(&self) -> u32 {
        u32::try_from(self.status.bridge_manager_version.load(Ordering::Acquire)).unwrap_or(0)
    }

    pub fn remove_monitor(&self, id: u64) -> Result<(), PortalWaylandError> {
        self.cmd_tx.send(PortalWaylandCommand::RemoveMonitor { id })
    }

    pub fn start_wallpaper(
        &self,
        app_id: String,
        path: String,
        target: u32,
    ) -> Result<
        (
            u64,
            oneshot::Receiver<Result<(), PortalWallpaperApplyError>>,
        ),
        PortalWaylandError,
    > {
        let id = self.next_wallpaper_id.fetch_add(1, Ordering::Relaxed);
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx.send(PortalWaylandCommand::SetWallpaper {
            id,
            app_id,
            path,
            target,
            reply_tx,
        })?;
        Ok((id, reply_rx))
    }

    pub fn cancel_wallpaper(&self, id: u64) -> Result<(), PortalWaylandError> {
        self.cmd_tx
            .send(PortalWaylandCommand::CancelWallpaper { id })
    }

    pub fn create_hotkey_session(
        &self,
        app_id: String,
    ) -> Result<(u64, mpsc::UnboundedReceiver<PortalHotkeyEvent>), PortalWaylandError> {
        let id = self.next_hotkey_session_id.fetch_add(1, Ordering::Relaxed);
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        self.cmd_tx.send(PortalWaylandCommand::AddHotkeySession {
            id,
            app_id,
            event_tx,
        })?;
        Ok((id, event_rx))
    }

    pub fn bind_hotkey(
        &self,
        session_id: u64,
        shortcut_id: String,
        description: String,
        trigger: String,
    ) -> Result<(), PortalWaylandError> {
        self.cmd_tx.send(PortalWaylandCommand::BindHotkey {
            session_id,
            shortcut_id,
            description,
            trigger,
        })
    }

    pub fn unbind_hotkey(
        &self,
        session_id: u64,
        shortcut_id: String,
    ) -> Result<(), PortalWaylandError> {
        self.cmd_tx.send(PortalWaylandCommand::UnbindHotkey {
            session_id,
            shortcut_id,
        })
    }

    pub fn clear_hotkeys(&self, session_id: u64) -> Result<(), PortalWaylandError> {
        self.cmd_tx
            .send(PortalWaylandCommand::ClearHotkeys { session_id })
    }

    pub fn remove_hotkey_session(&self, id: u64) -> Result<(), PortalWaylandError> {
        self.cmd_tx
            .send(PortalWaylandCommand::RemoveHotkeySession { id })
    }

    pub fn create_virtual_input_session(
        &self,
        want_pointer: bool,
        want_keyboard: bool,
        keymap_xkb: Arc<[u8]>,
    ) -> Result<u64, PortalWaylandError> {
        let id = self
            .next_virtual_input_session_id
            .fetch_add(1, Ordering::Relaxed);
        self.cmd_tx
            .send(PortalWaylandCommand::AddVirtualInputSession {
                id,
                want_pointer,
                want_keyboard,
                keymap_xkb,
            })?;
        Ok(id)
    }

    pub fn send_virtual_input(
        &self,
        id: u64,
        commands: Vec<VirtualInputCommand>,
    ) -> Result<(), PortalWaylandError> {
        if commands.is_empty() {
            return Ok(());
        }
        self.cmd_tx
            .send(PortalWaylandCommand::SendVirtualInput { id, commands })
    }

    pub fn remove_virtual_input_session(&self, id: u64) -> Result<(), PortalWaylandError> {
        self.cmd_tx
            .send(PortalWaylandCommand::RemoveVirtualInputSession { id })
    }

    pub fn create_input_capture_session(
        &self,
        app_id: String,
        capabilities: u32,
    ) -> Result<(u64, mpsc::UnboundedReceiver<PortalInputCaptureEvent>), PortalWaylandError> {
        let id = self
            .next_input_capture_session_id
            .fetch_add(1, Ordering::Relaxed);
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        self.cmd_tx
            .send(PortalWaylandCommand::AddInputCaptureSession {
                id,
                app_id,
                capabilities,
                event_tx,
            })?;
        Ok((id, event_rx))
    }

    pub fn commit_input_capture_barriers(
        &self,
        session_id: u64,
        zone_set: u32,
        barriers: Vec<PortalPointerBarrier>,
    ) -> Result<
        oneshot::Receiver<Result<Vec<u32>, PortalInputCaptureBridgeError>>,
        PortalWaylandError,
    > {
        let raw = self.next_barrier_commit_id.fetch_add(1, Ordering::Relaxed);
        let commit_id = (u32::try_from(raw & u64::from(u32::MAX)).unwrap_or(1)).max(1);
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(PortalWaylandCommand::CommitInputCaptureBarriers {
                session_id,
                commit_id,
                zone_set,
                barriers,
                reply_tx,
            })?;
        Ok(reply_rx)
    }

    pub fn enable_input_capture(&self, id: u64) -> Result<(), PortalWaylandError> {
        self.cmd_tx
            .send(PortalWaylandCommand::EnableInputCapture { id })
    }

    pub fn disable_input_capture(&self, id: u64) -> Result<(), PortalWaylandError> {
        self.cmd_tx
            .send(PortalWaylandCommand::DisableInputCapture { id })
    }

    pub fn release_input_capture(
        &self,
        id: u64,
        activation_id: u32,
        cursor_pos: Option<(f64, f64)>,
    ) -> Result<(), PortalWaylandError> {
        self.cmd_tx.send(PortalWaylandCommand::ReleaseInputCapture {
            id,
            activation_id,
            cursor_pos,
        })
    }

    pub fn remove_input_capture_session(&self, id: u64) -> Result<(), PortalWaylandError> {
        self.cmd_tx
            .send(PortalWaylandCommand::RemoveInputCaptureSession { id })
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
