// SPDX-License-Identifier: MIT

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

#[derive(Debug, Error)]
pub enum WaylandClientError {
    #[error("failed to connect to Wayland display: {0}")]
    Connect(#[from] wayland_client::ConnectError),
    #[error("Wayland dispatch error: {0}")]
    Dispatch(#[from] wayland_client::DispatchError),
    #[error("Wayland backend I/O error: {0}")]
    Backend(#[from] wayland_client::backend::WaylandError),
    #[error("required Wayland global `{global}` is not available on this compositor")]
    MissingGlobal { global: &'static str },
}

pub struct WaylandShellClient {
    connection: Connection,
    event_queue: EventQueue<WaylandShellState>,
    state: WaylandShellState,
}

impl WaylandShellClient {
    pub fn connect_to_env() -> Result<Self, WaylandClientError> {
        let connection = Connection::connect_to_env()?;
        // `kylver` clears `FD_CLOEXEC` on the pre-authenticated `WAYLAND_SOCKET` descriptor so
        // `kylver-shell` can inherit it across `exec`. Restore `FD_CLOEXEC` immediately after
        // connecting so children spawned by `kylver-shell` (apps, `kylver-settings`, etc.) can
        // never inherit and clobber `kylver-shell`'s own Wayland socket FD.
        let _ = fcntl_setfd(connection.as_fd(), FdFlags::CLOEXEC);
        Self::from_connection(connection)
    }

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

    pub fn register_idle_timeout(&mut self, kind: IdleNotificationKind, timeout_ms: u32) -> bool {
        self.state.register_idle_timeout(kind, timeout_ms)
    }

    pub fn clear_idle_timeout(&mut self, kind: IdleNotificationKind) {
        self.state.clear_idle_timeout(kind);
    }

    #[must_use]
    pub fn set_dpms(&self, mode: DpmsMode, output_name: Option<&str>) -> bool {
        self.state.set_dpms(mode, output_name)
    }

    #[must_use]
    pub fn request_lock(&self) -> bool {
        self.state.request_lock()
    }

    #[must_use]
    pub fn switch_keyboard_layout(&self, delta: i32) -> bool {
        self.state.switch_keyboard_layout(delta)
    }

    #[must_use]
    pub fn set_keyboard_layout_index(&self, index: u32) -> bool {
        self.state.set_keyboard_layout_index(index)
    }

    #[must_use]
    pub fn sync_activity_snapshot(&self, json_payload: &str) -> bool {
        self.state.sync_activity_snapshot(json_payload)
    }

    #[must_use]
    pub fn sync_app_catalog_fd(&self, memfd: BorrowedFd<'_>, byte_size: u32) -> bool {
        self.state.sync_app_catalog_fd(memfd, byte_size)
    }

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
    #[must_use]
    pub fn new(qh: QueueHandle<Self>) -> Self {
        Self {
            qh,
            compositor: None,
            manager: None,
            manager_version: 0,
            desktop_capabilities: None,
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

    pub fn drain_events(&mut self) -> Vec<WaylandEvent> {
        self.events.drain(..).collect()
    }
}
