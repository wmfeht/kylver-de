// SPDX-License-Identifier: MIT

use std::time::Instant;

use rune::Tx;

use super::SettingsState;
use crate::controls::{NumberFieldState, SliderFieldState};
use crate::{font_picker, pages};

use crate::pages::appearance;

// A blur requests a redraw even when there is no new value to apply.
trait BlurCommit {
    fn poll_commit(&mut self) -> Option<Option<f64>>;
}

impl BlurCommit for NumberFieldState {
    fn poll_commit(&mut self) -> Option<Option<f64>> {
        self.poll_blur()
    }
}

impl BlurCommit for SliderFieldState {
    fn poll_commit(&mut self) -> Option<Option<f64>> {
        let moved = self.field.poll_blur()?;
        if let Some(value) = moved {
            self.set_from_field(value);
        }
        Some(moved)
    }
}

impl SettingsState {
    /// Returns `true` when any text or numeric input inside Settings currently holds keyboard
    /// focus.
    #[must_use]
    pub fn has_focused_text_input(&self) -> bool {
        self.query_focused()
            || self.layout_focused()
            || self.transparency_focused()
            || self.effects_focused()
            || self.shell_controls_focused()
            || self.text_edits.values().any(|ed| ed.focused)
            || self.draft_edits.values().any(|ed| ed.focused)
    }

    fn query_focused(&self) -> bool {
        self.search_query.focused
            || self.theme_query.focused
            || self.hdr_windows_query.focused
            || self.font_picker_sans.query_focused()
            || self.font_picker_mono.query_focused()
            || self.startup_app_picker.query_focused()
    }

    fn shell_controls_focused(&self) -> bool {
        self.menu_backdrop_dim.focused()
            || self.workspace_slide_gap.focused()
            || self.bar_height_scale.focused()
    }

    fn layout_focused(&self) -> bool {
        self.window_inner_gap.focused()
            || self.window_outer_gap.focused()
            || self.roundness_field.edit.focused
            || self.base_radius_field.edit.focused
            || self.scrollbar_hover_width.focused()
    }

    fn transparency_focused(&self) -> bool {
        self.bg_transparency.focused()
            || self.raised_transparency.focused()
            || self.backdrop_blur.focused()
            || self.unfocused_multiplier.focused()
    }

    fn effects_focused(&self) -> bool {
        self.glow_blur.focused()
            || self.glow_spread.focused()
            || self.shadow_blur.focused()
            || self.shadow_spread.focused()
            || self.shadow_offset_y.focused()
    }

    /// Commits numeric inputs when they lose focus, ticks any active display-revert countdown,
    /// drains async font discovery, and pushes pending font-family updates.
    pub fn poll(&mut self, tx: &mut Tx) -> bool {
        let mut changed = font_picker::drain_loaded(self, tx);
        changed |= self.drain_bluetooth_completions();

        if self.tick_display_revert_countdown(Instant::now()) {
            changed = true;
        }

        if self.recording_keybind.is_some() && self.has_focused_text_input() {
            self.recording_keybind = None;
            changed = true;
        }

        if self.pending_font_sync {
            self.pending_font_sync = false;
            self.sync_font_families(tx);
            changed = true;
        }

        if let Some(target_key) = self.pending_scroll_target.take() {
            tx.scroll_into_view_in("settings-page-scroll", &target_key);
            changed = true;
        }

        // Each commit may refresh subsequent controls. Always poll in UI order.
        changed |= self.poll_layout(tx);
        changed |= self.poll_transparency(tx);
        changed |= self.poll_effects(tx);
        changed
    }

    fn poll_field<F: BlurCommit>(
        &mut self,
        tx: &mut Tx,
        field: impl FnOnce(&mut Self) -> &mut F,
        apply: impl FnOnce(&mut Self, f64, &mut Tx),
    ) -> bool {
        let Some(moved) = field(self).poll_commit() else {
            return false;
        };
        if let Some(value) = moved {
            apply(self, value, tx);
        }
        true
    }

    fn poll_layout(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        changed |= self.poll_field(
            tx,
            |s| &mut s.window_inner_gap,
            appearance::apply_window_inner_gap,
        );
        changed |= self.poll_field(
            tx,
            |s| &mut s.window_outer_gap,
            appearance::apply_window_outer_gap,
        );
        changed |= self.poll_field(tx, |s| &mut s.roundness_field, appearance::apply_roundness);
        changed |= self.poll_field(
            tx,
            |s| &mut s.base_radius_field,
            appearance::apply_base_radius,
        );
        changed |= self.poll_field(
            tx,
            |s| &mut s.scrollbar_hover_width,
            appearance::apply_scrollbar_hover_width,
        );
        changed
    }

    fn poll_transparency(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        changed |= self.poll_field(
            tx,
            |s| &mut s.bg_transparency,
            appearance::apply_background_transparency,
        );
        changed |= self.poll_field(
            tx,
            |s| &mut s.raised_transparency,
            appearance::apply_raised_transparency,
        );
        changed |= self.poll_field(
            tx,
            |s| &mut s.backdrop_blur,
            appearance::apply_backdrop_blur,
        );
        changed |= self.poll_field(
            tx,
            |s| &mut s.unfocused_multiplier,
            appearance::apply_unfocused_multiplier,
        );
        changed
    }

    fn poll_effects(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        changed |= self.poll_field(tx, |s| &mut s.glow_blur, appearance::apply_glow_blur);
        changed |= self.poll_field(tx, |s| &mut s.glow_spread, appearance::apply_glow_spread);
        changed |= self.poll_field(tx, |s| &mut s.shadow_blur, appearance::apply_shadow_blur);
        changed |= self.poll_field(
            tx,
            |s| &mut s.shadow_spread,
            appearance::apply_shadow_spread,
        );
        changed |= self.poll_field(
            tx,
            |s| &mut s.shadow_offset_y,
            appearance::apply_shadow_offset_y,
        );
        changed |= self.poll_field(
            tx,
            |s| &mut s.menu_backdrop_dim,
            appearance::apply_menu_backdrop_dim,
        );
        changed |= self.poll_field(
            tx,
            |s| &mut s.workspace_slide_gap,
            appearance::apply_workspace_slide_gap,
        );
        changed |= self.poll_field(
            tx,
            |s| &mut s.bar_height_scale,
            pages::bar::apply_bar_height_scale,
        );
        changed
    }
}
