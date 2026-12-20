// SPDX-License-Identifier: MIT

//! Root cursor scaling and cursor theme activation environment.

use crate::{
    cursor_theme::CursorThemeCache,
    session::{CommandRunner, SystemCommandRunner},
};
use smithay::xwayland::X11Wm;
use tracing::debug;

pub(super) fn apply_scaled_x11_cursor(wm: &mut X11Wm, scale_120: u32, theme: &str, size: u32) {
    let mut cursor_cache = CursorThemeCache::from_env();
    let _ = cursor_cache.reload(theme.to_owned(), size);
    let default_cursor =
        cursor_cache.get_for_scale(smithay::input::pointer::CursorIcon::Default, scale_120);
    let cw = u16::try_from(default_cursor.width).unwrap_or(24);
    let ch = u16::try_from(default_cursor.height).unwrap_or(24);
    let hx = u16::try_from(default_cursor.hotspot_x.max(0)).unwrap_or(0);
    let hy = u16::try_from(default_cursor.hotspot_y.max(0)).unwrap_or(0);
    if let Err(err) = wm.set_cursor(
        &default_cursor.argb8888_premul,
        (cw, ch).into(),
        (hx, hy).into(),
    ) {
        debug!(target: super::LOG_TARGET, error = %err, "failed to set scaled XWayland root cursor");
    }
}

/// Maximum accepted byte length for a cursor theme identifier.
pub const MAX_CURSOR_THEME_BYTES: usize = 128;

/// Returns `true` if `theme` (after trimming surrounding whitespace) is a safe, valid XCursor
/// theme identifier: non-empty, at most [`MAX_CURSOR_THEME_BYTES`] bytes, containing no control
/// characters, `'='`, `'/'`, or `'\\'`, and not `"."` or `".."`.
#[must_use]
pub fn is_valid_cursor_theme(theme: &str) -> bool {
    let trimmed = theme.trim();
    if matches!(trimmed, "" | "." | "..") || trimmed.len() > MAX_CURSOR_THEME_BYTES {
        return false;
    }
    !trimmed
        .chars()
        .any(|c| c.is_control() || matches!(c, '=' | '/' | '\\'))
}

/// Sanitizes a cursor theme identifier, returning the trimmed value when valid under
/// [`is_valid_cursor_theme`] or `"default"` otherwise.
#[must_use]
pub fn sanitize_cursor_theme(theme: &str) -> &str {
    let trimmed = theme.trim();
    if is_valid_cursor_theme(trimmed) {
        trimmed
    } else {
        "default"
    }
}

/// Asynchronously updates `XCURSOR_THEME` and `XCURSOR_SIZE` in the D-Bus and `systemd --user`
/// activation environments without blocking the compositor event loop.
pub fn sync_cursor_activation_environment(theme: &str, size: u32) {
    let effective_theme = sanitize_cursor_theme(theme);
    let size_str = size.to_string();
    let mut envs = std::collections::BTreeMap::new();
    envs.insert("XCURSOR_THEME".to_owned(), effective_theme.to_owned());
    envs.insert("XCURSOR_SIZE".to_owned(), size_str.clone());

    let runner = SystemCommandRunner;
    let theme_arg = format!("XCURSOR_THEME={effective_theme}");
    let size_arg = format!("XCURSOR_SIZE={size_str}");
    if let Err(err) = runner.spawn_detached(
        "systemctl",
        &[
            "--user",
            "set-environment",
            theme_arg.as_str(),
            size_arg.as_str(),
        ],
        &std::collections::BTreeMap::new(),
    ) {
        debug!(target: super::LOG_TARGET,
            theme = effective_theme,
            size,
            error = %err,
            "failed to spawn systemctl --user set-environment for cursor update"
        );
    }
    if let Err(err) = runner.spawn_detached(
        "dbus-update-activation-environment",
        &["--systemd", "XCURSOR_THEME", "XCURSOR_SIZE"],
        &envs,
    ) {
        debug!(target: super::LOG_TARGET,
            theme = effective_theme,
            size,
            error = %err,
            "failed to spawn dbus-update-activation-environment for cursor update"
        );
    }
}
