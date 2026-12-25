// SPDX-License-Identifier: MIT

//! Compositor Unix domain socket control server (`kylver-protocol::ipc`) serving `kylverctl`
//! directly for compositor state/actions and relaying shell commands over `kylver_shell_v1`.
//!
//! All accepted client sockets remain strictly non-blocking with bounded read buffers, bounded
//! write queues, a connection cap, and per-operation deadlines so a stalled or trickling client
//! can never block the compositor event loop.

mod appearance;
mod broker;
mod calibration;
mod dispatch;
mod input_commands;
#[cfg(test)]
pub(crate) mod layout;
#[cfg(not(test))]
mod layout;
mod monitors;
mod overview;
mod query_commands;
mod rules;
mod server;
mod session;
mod shell;
mod window_commands;

#[cfg(debug_assertions)]
use crate::state::window_scene::WindowKind;
#[cfg(test)]
pub(crate) use broker::BadgeSceneGrant;
#[cfg(debug_assertions)]
pub(crate) use kylver_protocol::ipc::broker::scene::audio_demo_requested;
use kylver_protocol::ipc::socket_path_for_display;
pub use server::IpcServer;
use std::path::{Path, PathBuf};

#[cfg(debug_assertions)]
pub(crate) fn stop_drill_requested() -> bool {
    std::env::var_os("KYLVER_TEST_AUTOMATION_STOP").is_some_and(|value| value == "1")
}

#[cfg(debug_assertions)]
pub(crate) fn panel_inspection_requested() -> bool {
    std::env::var_os("KYLVER_TEST_PANEL_INSPECTION").is_some_and(|v| v == "1")
}

#[cfg(debug_assertions)]
fn window_kind(value: &str) -> Option<WindowKind> {
    match value {
        "1" => Some(WindowKind::Native),
        "xwayland" => Some(WindowKind::Xwayland),
        _ => None,
    }
}

#[cfg(debug_assertions)]
fn window_inspection_kind() -> Option<WindowKind> {
    window_kind(&std::env::var("KYLVER_TEST_WINDOW_INSPECTION").ok()?)
}

#[cfg(debug_assertions)]
pub(crate) fn window_inspection_requested() -> bool {
    window_inspection_kind().is_some()
}

#[cfg(debug_assertions)]
pub(crate) fn launcher_inspection_requested() -> bool {
    std::env::var_os("KYLVER_TEST_LAUNCHER_INSPECTION").is_some_and(|v| v == "1")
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

#[cfg(test)]
mod calibration_tests;
#[cfg(test)]
mod tests;
