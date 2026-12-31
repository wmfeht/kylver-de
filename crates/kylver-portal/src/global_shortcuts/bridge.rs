// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use tokio::sync::mpsc;
use tracing::debug;

use crate::portal_wayland::{PortalHotkeyEvent, PortalWaylandClient};

use super::ShortcutDescriptor;

pub trait GlobalShortcutsBridge: Send + Sync {
    fn on_session_opened(&self, _session_handle: &str, _app_id: &str) {}

    fn take_event_receiver(
        &self,
        _session_handle: &str,
    ) -> Option<mpsc::UnboundedReceiver<PortalHotkeyEvent>> {
        None
    }

    fn on_shortcuts_bound(
        &self,
        session_handle: &str,
        app_id: &str,
        shortcuts: &[ShortcutDescriptor],
    );

    fn on_shortcut_unbound(&self, _session_handle: &str, _app_id: &str, _shortcut_id: &str) {}

    fn on_shortcuts_cleared(&self, _session_handle: &str, _app_id: &str) {}

    fn on_session_closed(&self, session_handle: &str, app_id: &str);
}

struct SessionBridgeEntry {
    wayland_id: u64,
    event_rx: Option<mpsc::UnboundedReceiver<PortalHotkeyEvent>>,
}

#[derive(Clone)]
pub struct WaylandGlobalShortcutsBridge {
    wayland: Arc<PortalWaylandClient>,
    sessions: Arc<Mutex<HashMap<String, SessionBridgeEntry>>>,
}

impl WaylandGlobalShortcutsBridge {
    #[must_use]
    pub fn new(wayland: Arc<PortalWaylandClient>) -> Self {
        Self {
            wayland,
            sessions: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn ensure_session_id(&self, session_handle: &str, app_id: &str) -> Option<u64> {
        {
            let guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = guard.get(session_handle) {
                return Some(entry.wayland_id);
            }
        }
        let (wayland_id, event_rx) = match self.wayland.create_hotkey_session(app_id.to_owned()) {
            Ok(pair) => pair,
            Err(err) => {
                debug!(
                    session = session_handle,
                    error = %err,
                    "failed to open portal hotkey session on Wayland bridge"
                );
                return None;
            }
        };
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard
            .entry(session_handle.to_owned())
            .or_insert(SessionBridgeEntry {
                wayland_id,
                event_rx: Some(event_rx),
            });
        Some(entry.wayland_id)
    }
}

impl GlobalShortcutsBridge for WaylandGlobalShortcutsBridge {
    fn on_session_opened(&self, session_handle: &str, app_id: &str) {
        let _ = self.ensure_session_id(session_handle, app_id);
    }

    fn take_event_receiver(
        &self,
        session_handle: &str,
    ) -> Option<mpsc::UnboundedReceiver<PortalHotkeyEvent>> {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(session_handle)
            .and_then(|entry| entry.event_rx.take())
    }

    fn on_shortcuts_bound(
        &self,
        session_handle: &str,
        app_id: &str,
        shortcuts: &[ShortcutDescriptor],
    ) {
        let Some(wayland_id) = self.ensure_session_id(session_handle, app_id) else {
            return;
        };
        if let Err(err) = self.wayland.clear_hotkeys(wayland_id) {
            debug!(session = session_handle, error = %err, "clear_hotkeys failed");
        }
        for sc in shortcuts {
            if let Err(err) = self.wayland.bind_hotkey(
                wayland_id,
                sc.id.clone(),
                sc.description.clone(),
                sc.trigger_description.clone(),
            ) {
                debug!(
                    session = session_handle,
                    shortcut_id = %sc.id,
                    error = %err,
                    "bind_hotkey failed"
                );
            }
        }
    }

    fn on_shortcut_unbound(&self, session_handle: &str, _app_id: &str, shortcut_id: &str) {
        let wayland_id = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_handle)
            .map(|entry| entry.wayland_id);
        if let Some(id) = wayland_id {
            let _ = self.wayland.unbind_hotkey(id, shortcut_id.to_owned());
        }
    }

    fn on_shortcuts_cleared(&self, session_handle: &str, _app_id: &str) {
        let wayland_id = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_handle)
            .map(|entry| entry.wayland_id);
        if let Some(id) = wayland_id {
            let _ = self.wayland.clear_hotkeys(id);
        }
    }

    fn on_session_closed(&self, session_handle: &str, _app_id: &str) {
        let removed = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_handle);
        if let Some(entry) = removed {
            let _ = self.wayland.remove_hotkey_session(entry.wayland_id);
        }
    }
}
