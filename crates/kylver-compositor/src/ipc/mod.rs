// SPDX-License-Identifier: MIT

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

#[cfg(test)]
pub(crate) use broker::BadgeSceneGrant;
#[cfg(test)]
pub(crate) use dispatch::{DispatchOutcome, handle_request};
use kylver_protocol::ipc::socket_path_for_display;
pub use server::IpcServer;
use std::path::{Path, PathBuf};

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
