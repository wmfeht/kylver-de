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
    #[must_use]
    pub fn has_focused_text_input(&self) -> bool {
        self.query_focused()
            || self.layout_focused()
            || self.transparency_focused()
            || self.effects_focused()
            || self.shell_controls_focused()
            || self.text_edits.values().any(|ed| ed.focused)
            || self.draft_edits.values().any(|ed| ed.focused)
            || self.slider_fields.values().any(SliderFieldState::focused)
    }

    fn query_focused(&self) -> bool {
        self.search_query.focused
            || self.nav.keybind_query.focused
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

    pub fn poll(&mut self, tx: &mut Tx) -> bool {
        let now = Instant::now();
        let mut changed = font_picker::drain_loaded(self, tx);
        changed |= self.drain_bluetooth_completions();
        changed |= self.drain_diagnostics_completions();
        changed |= self.drain_update_check_completions();
        changed |= self.drain_network_device_completions();
        changed |= self.drain_color_profile_progress(now);
        changed |= self.tick_copied_network_detail(now);

        if self.tick_display_revert_countdown(now) {
            changed = true;
        }
        changed |= self.tick_display_identify_expiry(now);

        if self.is_recording_shortcut() && self.has_focused_text_input() {
            self.cancel_recording_keybind();
            changed = true;
        }

        if self.pending_font_sync {
            self.pending_font_sync = false;
            self.sync_font_families(tx);
            changed = true;
        }

        if self.flush_pending_page_scroll(tx) {
            changed = true;
        }

        changed |= self.poll_pending_slider_commits(now, tx);

        // Each commit may refresh subsequent controls. Always poll in UI order.
        changed |= self.poll_layout(tx);
        changed |= self.poll_transparency(tx);
        changed |= self.poll_effects(tx);
        changed |= self.poll_keyed_numbers(tx);
        changed
    }

    pub(crate) fn unfocus_keyed_blurs_for_prefix(&mut self, prefix: &str) {
        for key in self.hardware_ops.slider_sync.pending_blurs.keys() {
            if key.starts_with(prefix)
                && let Some(sf) = self.slider_fields.get_mut(key)
            {
                sf.field.edit.focused = false;
            }
        }
    }

    fn poll_keyed_numbers(&mut self, tx: &mut Tx) -> bool {
        if self.hardware_ops.slider_sync.pending_blurs.is_empty() {
            return false;
        }
        let keys: Vec<String> = self
            .hardware_ops
            .slider_sync
            .pending_blurs
            .keys()
            .cloned()
            .collect();
        let mut changed = false;
        for key in keys {
            changed |= self.poll_keyed_number(key, tx);
        }
        changed
    }

    fn poll_keyed_number(&mut self, key: String, tx: &mut Tx) -> bool {
        let Some(sf) = self.slider_fields.get_mut(&key) else {
            self.hardware_ops.slider_sync.pending_blurs.remove(&key);
            return false;
        };
        let moved = sf.field.poll_blur();
        if sf.field.edit.focused {
            return false;
        }
        let entry = self.hardware_ops.slider_sync.pending_blurs.remove(&key);
        let Some(moved) = moved else {
            return false;
        };
        if let (Some(value), Some(entry)) = (moved, entry) {
            if entry.is_slider {
                self.hardware_ops.slider_sync.pending_commits.remove(&key);
                if let Some(sf) = self.slider_fields.get_mut(&key) {
                    sf.set_from_field(value);
                }
            }
            (entry.on_change)(self, value, tx);
        }
        true
    }

    #[must_use]
    pub(crate) fn has_pending_slider_commits(&self) -> bool {
        !self.hardware_ops.slider_sync.pending_commits.is_empty()
    }

    pub(crate) fn poll_pending_slider_commits(&mut self, now: Instant, tx: &mut Tx) -> bool {
        let due_keys: Vec<String> = self
            .hardware_ops
            .slider_sync
            .pending_commits
            .iter()
            .filter(|(_, entry)| now >= entry.due_at)
            .map(|(key, _)| key.clone())
            .collect();
        if due_keys.is_empty() {
            return false;
        }
        for key in due_keys {
            if let Some(entry) = self.hardware_ops.slider_sync.pending_commits.remove(&key) {
                (entry.flush)(self, now, tx);
            }
        }
        true
    }

    pub(crate) fn flush_pending_slider_commits(&mut self, tx: &mut Tx) {
        if self.hardware_ops.slider_sync.pending_commits.is_empty() {
            return;
        }
        let now = Instant::now();
        let pending = std::mem::take(&mut self.hardware_ops.slider_sync.pending_commits);
        for (_, entry) in pending {
            (entry.flush)(self, now, tx);
        }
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
            pages::windows::apply_window_inner_gap,
        );
        changed |= self.poll_field(
            tx,
            |s| &mut s.window_outer_gap,
            pages::windows::apply_window_outer_gap,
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
            pages::launcher::apply_menu_backdrop_dim,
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

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use rune::{Cx, Env, Runtime};

    use crate::host::InMemorySettingsHost;
    use crate::state::{PendingSliderCommit, SettingsPage, SettingsState};

    #[test]
    fn flush_pending_slider_commits_runs_deferred_callback_before_due_time() {
        let host = Arc::new(InMemorySettingsHost::default());
        let mut state = SettingsState::new(host, SettingsPage::Audio);
        let flushed = Rc::new(Cell::new(false));
        let flushed_cb = Rc::clone(&flushed);
        state.hardware_ops.slider_sync.pending_commits.insert(
            "audio-output-volume-41".to_owned(),
            PendingSliderCommit {
                due_at: Instant::now() + Duration::from_secs(10),
                flush: Rc::new(move |_st, _now, _tx| flushed_cb.set(true)),
            },
        );
        assert!(state.has_pending_slider_commits());

        let mut rt = Runtime::new(
            state,
            |_: &SettingsState, _: &mut Cx<SettingsState>| rune::el(),
            (100.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.update(|s, tx| {
            s.flush_pending_slider_commits(tx);
        });
        assert!(flushed.get());
        assert!(!rt.state.has_pending_slider_commits());
    }
}
