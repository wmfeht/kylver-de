// SPDX-License-Identifier: MIT

//! Connection setup and handling the shell client before event-loop insertion.

use kylver_services::IdleNotificationKind;
use rustix::io::{FdFlags, fcntl_setfd};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::os::fd::{AsFd, BorrowedFd};
use thiserror::Error;
use wayland_client::{Connection, EventQueue, Proxy, QueueHandle};

use super::{
    KeyRepeatInfo, PointerAxisState, TextInputV3State, TouchTracker, WaylandEvent,
    WaylandShellState, XkbState,
};
use crate::surface::DpmsMode;

/// Errors returned by [`WaylandShellClient`] connection, binding, or protocol operations.
#[derive(Debug, Error)]
pub enum WaylandClientError {
    /// Connecting to the Wayland compositor via `WAYLAND_SOCKET` or `WAYLAND_DISPLAY` failed.
    #[error("failed to connect to Wayland display: {0}")]
    Connect(#[from] wayland_client::ConnectError),
    /// Dispatching or roundtripping the Wayland event queue failed.
    #[error("Wayland dispatch error: {0}")]
    Dispatch(#[from] wayland_client::DispatchError),
    /// Flushing requests to the Wayland socket failed.
    #[error("Wayland backend I/O error: {0}")]
    Backend(#[from] wayland_client::backend::WaylandError),
    /// Required Wayland global was not advertised by the compositor.
    #[error("required Wayland global `{global}` is not available on this compositor")]
    MissingGlobal {
        /// Missing interface name.
        global: &'static str,
    },
}

/// Connected `kylver_shell_v1` Wayland client ready to be inserted into a `calloop` event loop.
pub struct WaylandShellClient {
    connection: Connection,
    event_queue: EventQueue<WaylandShellState>,
    state: WaylandShellState,
}

impl WaylandShellClient {
    /// Connects to the compositor automatically via `WAYLAND_SOCKET` (trusted FD passed by
    /// `kylver`) or `WAYLAND_DISPLAY`, discovers initial globals, and roundtrips once to populate
    /// outputs and seat capabilities.
    ///
    /// # Errors
    /// Returns [`WaylandClientError`] if connecting, roundtripping, or binding required globals
    /// fails.
    pub fn connect_to_env() -> Result<Self, WaylandClientError> {
        let connection = Connection::connect_to_env()?;
        // `kylver` clears `FD_CLOEXEC` on the pre-authenticated `WAYLAND_SOCKET` descriptor so
        // `kylver-shell` can inherit it across `exec`. Restore `FD_CLOEXEC` immediately after
        // connecting so children spawned by `kylver-shell` (apps, `kylver-settings`, etc.) can
        // never inherit and clobber `kylver-shell`'s own Wayland socket FD.
        let _ = fcntl_setfd(connection.as_fd(), FdFlags::CLOEXEC);
        Self::from_connection(connection)
    }

    /// Wraps an already-connected Wayland [`Connection`] (useful for socketpair integration tests),
    /// binds globals, and performs the initial roundtrip handshake.
    ///
    /// # Errors
    /// Returns [`WaylandClientError`] if roundtripping or binding required globals fails.
    pub fn from_connection(connection: Connection) -> Result<Self, WaylandClientError> {
        let mut event_queue: EventQueue<WaylandShellState> = connection.new_event_queue();
        let qh = event_queue.handle();
        let mut state = WaylandShellState::new(qh.clone());

        let display = connection.display();
        let _registry = display.get_registry(&qh, ());

        // Roundtrip 1 discovers registry globals (`wl_compositor`, `wl_seat`, `wl_output`,
        // `kylver_shell_manager_v1`, `ext_idle_notifier_v1`); roundtrip 2 receives initial output
        // modes/names and seat capabilities.
        event_queue.roundtrip(&mut state)?;
        event_queue.roundtrip(&mut state)?;
        state.require_globals()?;

        Ok(Self {
            connection,
            event_queue,
            state,
        })
    }

    /// Registers (or re-arms) an `ext-idle-notify-v1` idle timeout for `kind` at `timeout_ms`.
    pub fn register_idle_timeout(&mut self, kind: IdleNotificationKind, timeout_ms: u32) -> bool {
        self.state.register_idle_timeout(kind, timeout_ms)
    }

    /// Destroys and clears any active `ext-idle-notify-v1` notification for `kind`.
    pub fn clear_idle_timeout(&mut self, kind: IdleNotificationKind) {
        self.state.clear_idle_timeout(kind);
    }

    /// Requests display output DPMS power state via `kylver_shell_manager_v1.set_dpms` (v4).
    #[must_use]
    pub fn set_dpms(&self, mode: DpmsMode, output_name: Option<&str>) -> bool {
        self.state.set_dpms(mode, output_name)
    }

    /// Requests compositor-supervised session lock via `kylver_shell_manager_v1.request_lock` (v4).
    #[must_use]
    pub fn request_lock(&self) -> bool {
        self.state.request_lock()
    }

    /// Cycles the active XKB keyboard layout by signed `delta` via
    /// `kylver_shell_manager_v1.switch_keyboard_layout` (v5).
    #[must_use]
    pub fn switch_keyboard_layout(&self, delta: i32) -> bool {
        self.state.switch_keyboard_layout(delta)
    }

    /// Activates a zero-based XKB keyboard layout group via
    /// `kylver_shell_manager_v1.set_keyboard_layout_index` (v5).
    #[must_use]
    pub fn set_keyboard_layout_index(&self, index: u32) -> bool {
        self.state.set_keyboard_layout_index(index)
    }

    /// Pushes a JSON-encoded `ActivitySnapshot` via
    /// `kylver_shell_manager_v1.sync_activity_snapshot` (v6).
    #[must_use]
    pub fn sync_activity_snapshot(&self, json_payload: &str) -> bool {
        self.state.sync_activity_snapshot(json_payload)
    }

    /// Pushes the Start Menu application catalog via
    /// `kylver_shell_manager_v1.sync_app_catalog_fd` (v6).
    #[must_use]
    pub fn sync_app_catalog_fd(&self, memfd: BorrowedFd<'_>, byte_size: u32) -> bool {
        self.state.sync_app_catalog_fd(memfd, byte_size)
    }

    /// Splits this client into its `(Connection, EventQueue, WaylandShellState)` components so
    /// [`calloop_wayland_source::WaylandSource`] can be inserted into a `calloop::EventLoop`.
    #[must_use]
    pub fn into_parts(self) -> (Connection, EventQueue<WaylandShellState>, WaylandShellState) {
        (self.connection, self.event_queue, self.state)
    }
}

impl Drop for WaylandShellState {
    fn drop(&mut self) {
        self.destroy_idle_notifier();
        self.destroy_text_input();
        if let Some(touch) = self.touch.take()
            && touch.version() >= 3
        {
            touch.release();
        }
    }
}

impl WaylandShellState {
    /// Creates an empty [`WaylandShellState`] bound to `qh`.
    #[must_use]
    pub fn new(qh: QueueHandle<Self>) -> Self {
        Self {
            qh,
            compositor: None,
            manager: None,
            manager_version: 0,
            offline_observations: false,
            seat: None,
            pointer: None,
            keyboard: None,
            touch: None,
            touch_tracker: TouchTracker::new(),
            text_input_manager: None,
            text_input_manager_global: None,
            text_input: None,
            text_input_state: TextInputV3State::new(),
            idle_notifier: None,
            idle_notifier_global: None,
            idle_notifications: HashMap::new(),
            next_idle_generation: 1,
            outputs: BTreeMap::new(),
            xkb: XkbState::new(),
            repeat_info: KeyRepeatInfo::default(),
            pointer_focus: None,
            pointer_pos: (0.0, 0.0),
            pointer_axis: PointerAxisState::new(),
            keyboard_focus: None,
            events: VecDeque::new(),
            surface_to_panel: HashMap::new(),
        }
    }

    /// Drains all queued [`WaylandEvent`]s collected during Wayland queue dispatch.
    pub fn drain_events(&mut self) -> Vec<WaylandEvent> {
        self.events.drain(..).collect()
    }
}
