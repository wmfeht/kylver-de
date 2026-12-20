// SPDX-License-Identifier: MIT

//! Client scale, output geometry and XSETTINGS synchronization.

use kylver_core::WindowId;
use smithay::xwayland::{XWaylandClientData, xwm::settings::Value as XSettingsValue};
use tracing::debug;

use super::{XWaylandOutputSpace, cursor::apply_scaled_x11_cursor, xrdb::publish_xft_dpi_async};
use crate::state::KylverState;

/// Standard XSETTINGS unscaled DPI value (`96 DPI * 1024 = 98_304`).
pub const XSETTINGS_UNSCALED_DPI: i32 = 98_304;

/// Policy controlling how the compositor maps XWayland output dimensions, window coordinates,
/// pointer coordinates, and XSETTINGS DPI hints from active Wayland outputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum XWaylandScaleMode {
    /// Gives every independent output its exact native oriented physical pixel resolution in
    /// XWayland (`zxdg_output_v1`) with per-output non-overlapping X11 pixel coordinates and 1:1
    /// per-output X11 ↔ logical mapping for windows, override-redirect popups, pointer input, and
    /// scene rendering (matching Hyprland's `force_zero_scaling`).
    ///
    /// On a mixed-scale setup (e.g. `1600×900 @ 1.0×` + `3840×2160 @ 1.5×`), X11 fullscreen games
    /// see `1600×900` on the first display and `3840×2160` on the second display — never inflated
    /// (`5120×2880`) and never downscaled (`2560×1440`).
    #[default]
    Native,
    /// Legacy uniform integer-ceil client scale (`ceil(max_scale_120 / 120.0)` clamped to
    /// `1.0..=4.0`) applied uniformly across all outputs via Smithay's `client_scale`.
    Auto,
    /// Forces legacy `1.0x` unscaled logical XWayland coordinates (outputs report logical size).
    Unscaled,
}

impl XWaylandScaleMode {
    /// Returns `true` when this mode exposes each independent output at its exact native physical
    /// pixel dimensions in a dedicated per-output [`XWaylandOutputSpace`] (keeping Smithay's
    /// uniform `client_scale` at `1.0`).
    #[must_use]
    pub const fn uses_per_output_native_space(self) -> bool {
        matches!(self, Self::Native)
    }
}

/// Computes the scalar XWayland scale factor from the maximum active output `max_scale_120`
/// (in 1/120th units) and the configured [`XWaylandScaleMode`].
///
/// Under [`XWaylandScaleMode::Auto`] and [`XWaylandScaleMode::Unscaled`], this value is applied
/// as Smithay's uniform `client_scale`. Under [`XWaylandScaleMode::Native`], per-output scaling is
/// handled by [`XWaylandOutputSpace`] while this helper still computes the exact fractional scale
/// (`max_scale_120 / 120.0`, clamped to `1.0..=4.0`) for fallback XSETTINGS DPI hints.
#[must_use]
pub fn compute_xwayland_scale(max_scale_120: u32, mode: XWaylandScaleMode) -> f64 {
    match mode {
        XWaylandScaleMode::Unscaled => 1.0,
        XWaylandScaleMode::Auto => (f64::from(max_scale_120.max(120)) / 120.0)
            .ceil()
            .clamp(1.0, 4.0),
        XWaylandScaleMode::Native => (f64::from(max_scale_120.max(120)) / 120.0).clamp(1.0, 4.0),
    }
}

/// Computes XSETTINGS DPI hints `(xft_dpi, gdk_window_scaling_factor, gdk_unscaled_dpi)` for an
/// effective XWayland `scale` factor (clamped to `1.0..=4.0`; non-finite values default to `1.0`).
#[must_use]
pub fn xft_dpi_for_scale(scale: f64) -> (i32, i32, i32) {
    let sanitized = if scale.is_finite() {
        scale.clamp(1.0, 4.0)
    } else {
        1.0
    };
    let xft_dpi = (96.0 * sanitized * 1024.0).round() as i32;
    let gdk_scale = (sanitized.round() as i32).clamp(1, 4);
    (xft_dpi, gdk_scale, XSETTINGS_UNSCALED_DPI)
}

fn target_xwayland_scale(state: &KylverState) -> f64 {
    let max_scale_120 = state
        .outputs
        .iter()
        .filter(|out| out.is_independent())
        .map(|out| out.info.scale_120.max(60))
        .max()
        .unwrap_or(120);
    compute_xwayland_scale(max_scale_120, state.xwayland_scale_mode)
}

pub(super) fn target_xwayland_client_scale(state: &KylverState) -> f64 {
    if state.xwayland_uses_per_output_native_space() {
        1.0
    } else {
        target_xwayland_scale(state)
    }
}

fn target_xwayland_dpi_scale(state: &KylverState) -> f64 {
    if state.xwayland_uses_per_output_native_space() {
        state
            .primary_output()
            .map(|out| (f64::from(out.info.scale_120.max(120)) / 120.0).clamp(1.0, 4.0))
            .unwrap_or_else(|| target_xwayland_scale(state))
    } else {
        target_xwayland_scale(state)
    }
}

impl KylverState {
    /// Synchronizes XWayland per-output native coordinate space ([`XWaylandOutputSpace`]),
    /// `zxdg_output_v1` geometry, Smithay client scaling (`CompositorClientState::set_client_scale`),
    /// XRandR primary output, `XSETTINGS` (`Xft/DPI`, `Gdk/WindowScalingFactor`,
    /// `Gdk/UnscaledDPI`), scaled X11 root cursor, and (when non-headless) X11 `RESOURCE_MANAGER`
    /// `Xft.dpi` from the active non-mirrored enabled outputs and [`Self::xwayland_scale_mode`].
    pub fn sync_xwayland_scale(&mut self) {
        let layout_changed = self.refresh_xwayland_layout();
        let client_scale = target_xwayland_client_scale(self);
        let dpi_scale = target_xwayland_dpi_scale(self);
        let settings = xft_dpi_for_scale(dpi_scale);
        let cursor_scale = cursor_scale_120(client_scale);
        let client_scale_changed = self.update_xwayland_client_scale(client_scale);
        self.sync_xdg_outputs();
        if client_scale_changed || layout_changed {
            self.sync_x11_geometries_force(true);
            let x11_win_ids: Vec<WindowId> = self.x11_to_window.values().copied().collect();
            for wid in x11_win_ids {
                let _ = self.sync_window_size_hints(wid);
            }
        }
        self.update_xwayland_settings(settings, cursor_scale);
        self.update_xwayland_resource_dpi(dpi_scale);
    }

    fn refresh_xwayland_layout(&mut self) -> bool {
        let new_space = XWaylandOutputSpace::from_registry(&self.outputs);
        let space_changed = new_space != self.xwayland_output_space;
        self.xwayland_output_space = new_space;

        let mode_changed = self.last_xwayland_scale_mode != Some(self.xwayland_scale_mode);
        self.last_xwayland_scale_mode = Some(self.xwayland_scale_mode);
        space_changed || mode_changed
    }

    fn update_xwayland_client_scale(&self, client_scale: f64) -> bool {
        let Some(client) = &self.xwayland_client else {
            return false;
        };
        let comp_state = if let Some(data) = client.get_data::<XWaylandClientData>() {
            Some(&data.compositor_state)
        } else {
            client
                .get_data::<crate::state::ClientState>()
                .map(|data| &data.compositor_state)
        };
        if let Some(comp_state) = comp_state
            && (comp_state.client_scale() - client_scale).abs() > f64::EPSILON
        {
            comp_state.set_client_scale(client_scale);
            for out in self.outputs.iter() {
                out.wl_output.change_current_state(None, None, None, None);
            }
            return true;
        }
        false
    }

    fn update_xwayland_settings(
        &mut self,
        (xft_dpi, gdk_scale, gdk_unscaled_dpi): (i32, i32, i32),
        scale_120_for_cursor: u32,
    ) {
        let (cursor_theme, cursor_size) = self.effective_cursor_config();
        let primary_wl_output = self.primary_output().map(|out| out.wl_output.clone());
        if let Some(xwm) = self.xwm.as_mut() {
            if let Some(ref primary) = primary_wl_output
                && let Err(err) = xwm.set_randr_primary_output(Some(primary))
            {
                debug!(target: super::LOG_TARGET, error = %err, "failed to set XWayland XRandR primary output");
            }
            let settings = [
                ("Xft/DPI".to_owned(), XSettingsValue::Integer(xft_dpi)),
                (
                    "Gdk/WindowScalingFactor".to_owned(),
                    XSettingsValue::Integer(gdk_scale),
                ),
                (
                    "Gdk/UnscaledDPI".to_owned(),
                    XSettingsValue::Integer(gdk_unscaled_dpi),
                ),
            ];
            if let Err(err) = xwm.set_xsettings(settings.into_iter()) {
                debug!(target: super::LOG_TARGET, error = %err, "failed to update XWayland XSETTINGS");
            }
            apply_scaled_x11_cursor(xwm, scale_120_for_cursor, &cursor_theme, cursor_size);
        }
    }

    fn update_xwayland_resource_dpi(&mut self, dpi_scale: f64) {
        let resource_dpi = (96.0 * dpi_scale).round() as i32;
        if self.headless_mode {
            return;
        }
        if let Some(display) = self.xwayland_display.clone()
            && self.last_xwayland_xft_dpi != Some(resource_dpi)
        {
            self.last_xwayland_xft_dpi = Some(resource_dpi);
            publish_xft_dpi_async(display, resource_dpi);
        }
    }

    /// Updates the live XWayland root cursor bitmap using the active `(cursor_theme, cursor_size)`
    /// matched to XWayland's active Wayland `client_scale`.
    pub fn sync_xwayland_cursor(&mut self) {
        let scale_120 = cursor_scale_120(target_xwayland_client_scale(self));
        let (cursor_theme, cursor_size) = self.effective_cursor_config();
        if let Some(xwm) = self.xwm.as_mut() {
            apply_scaled_x11_cursor(xwm, scale_120, &cursor_theme, cursor_size);
        }
    }
}

fn cursor_scale_120(client_scale: f64) -> u32 {
    (client_scale * 120.0).round().clamp(120.0, 480.0) as u32
}
