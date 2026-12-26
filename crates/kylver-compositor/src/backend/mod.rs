// SPDX-License-Identifier: MIT

use anyhow::Context;
use smithay::reexports::wayland_server::Display;

pub mod damage;
pub mod drm;
pub mod headless;
pub mod nested;
pub mod scene;

pub const DEFAULT_WAYLAND_MAX_BUFFER_SIZE: usize = 1024 * 1024;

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
