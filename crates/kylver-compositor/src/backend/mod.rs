// SPDX-License-Identifier: MIT

//! Compositor execution backends (bare-metal TTY DRM/KMS, nested winit dev, headless tests)
//! plus shared scene rendering helpers.

use anyhow::Context;
use smithay::reexports::wayland_server::Display;

pub mod damage;
pub mod drm;
pub mod headless;
pub mod nested;
pub mod scene;

/// Default maximum per-client Wayland outgoing buffer size (1 MiB).
///
/// `wayland-backend` defaults to 4 KiB per client. A client that briefly stops reading
/// (such as Chromium/Electron during a tab drag or a busy game) while receiving a
/// high-polling-rate pointer motion burst fills the kernel socket buffer and then the
/// 4 KiB userspace buffer, causing an immediate disconnect (`Broken pipe` /
/// `Connection reset by peer`). Raising the per-client default cap to 1 MiB matches
/// upstream niri (`niri-wm/niri#1989`).
pub const DEFAULT_WAYLAND_MAX_BUFFER_SIZE: usize = 1024 * 1024;

/// Creates a Wayland [`Display`] with [`DEFAULT_WAYLAND_MAX_BUFFER_SIZE`] configured on
/// its [`smithay::reexports::wayland_server::DisplayHandle`].
///
/// # Errors
/// Returns an error if [`Display::new`] fails to initialize the Wayland display.
pub fn create_wayland_display<D: 'static>() -> anyhow::Result<Display<D>> {
    let display: Display<D> = Display::new().context("failed to create Wayland display")?;
    display
        .handle()
        .set_default_max_buffer_size(DEFAULT_WAYLAND_MAX_BUFFER_SIZE);
    Ok(display)
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_WAYLAND_MAX_BUFFER_SIZE, create_wayland_display};

    #[test]
    fn default_wayland_max_buffer_size_is_one_mib() {
        assert_eq!(DEFAULT_WAYLAND_MAX_BUFFER_SIZE, 1024 * 1024);
    }

    #[test]
    fn create_wayland_display_succeeds() {
        let display = create_wayland_display::<()>().expect("create Wayland display");
        let _handle = display.handle();
    }
}
