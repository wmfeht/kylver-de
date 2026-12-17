// SPDX-License-Identifier: MIT

//! Forward shortcut registration changes to the compositor.

use std::path::PathBuf;

use kylver_protocol::ipc::{ControlRequest, default_socket_path, send_request};
use tracing::debug;

use super::ShortcutDescriptor;

/// Bridge hook notifying the `kylver` compositor whenever a GlobalShortcuts session binds
/// shortcuts or closes.
pub trait GlobalShortcutsBridge: Send + Sync {
    /// Called when `session_handle` (belonging to `app_id`) binds a validated shortcut list.
    fn on_shortcuts_bound(
        &self,
        session_handle: &str,
        app_id: &str,
        shortcuts: &[ShortcutDescriptor],
    );

    /// Called when `session_handle` closes so all compositor-side registrations are released.
    fn on_session_closed(&self, session_handle: &str, app_id: &str);
}

/// Default [`GlobalShortcutsBridge`] forwarding bind/unbind updates to `kylver` over
/// `kylver-protocol` Unix control IPC without blocking the D-Bus event loop.
#[derive(Debug, Clone)]
pub struct CompositorGlobalShortcutsBridge {
    socket_path: PathBuf,
}

impl Default for CompositorGlobalShortcutsBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl CompositorGlobalShortcutsBridge {
    /// Creates a bridge targeting `kylver`'s default control IPC socket path.
    #[must_use]
    pub fn new() -> Self {
        Self {
            socket_path: default_socket_path(),
        }
    }

    /// Creates a bridge targeting an explicit compositor control socket path.
    #[must_use]
    pub fn with_socket_path(socket_path: PathBuf) -> Self {
        Self { socket_path }
    }

    fn dispatch_async(&self, action: &str, args: Vec<String>) {
        let path = self.socket_path.clone();
        let req = ControlRequest::ShellDispatch {
            target: "global-shortcuts".to_owned(),
            action: action.to_owned(),
            args,
        };
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn_blocking(move || {
                if let Err(err) = send_request(&path, &req) {
                    debug!(
                        socket = %path.display(),
                        error = %err,
                        "compositor global-shortcuts IPC bridge offline; keeping portal registration"
                    );
                }
            });
        }
    }
}

impl GlobalShortcutsBridge for CompositorGlobalShortcutsBridge {
    fn on_shortcuts_bound(
        &self,
        session_handle: &str,
        app_id: &str,
        shortcuts: &[ShortcutDescriptor],
    ) {
        let mut args = Vec::with_capacity(2 + shortcuts.len());
        args.push(session_handle.to_owned());
        args.push(app_id.to_owned());
        for sc in shortcuts {
            args.push(format!("{}={}", sc.id, sc.trigger_description));
        }
        self.dispatch_async("bind", args);
    }

    fn on_session_closed(&self, session_handle: &str, app_id: &str) {
        self.dispatch_async("unbind", vec![session_handle.to_owned(), app_id.to_owned()]);
    }
}
