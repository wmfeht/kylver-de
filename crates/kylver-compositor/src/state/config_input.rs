// SPDX-License-Identifier: MIT

//! Input configuration store, cursor config propagation, device registry sync, XKB layout
//! switching, and keyboard LED state tracking on [`KylverState`].

use std::{collections::HashMap, path::PathBuf};

use kylver_protocol::ipc::{InputDeviceSummary, KeyboardLayoutSnapshot};
use kylver_tokens::{
    InputConfig, InputConfigOverride, InputConfigSnapshot, InputConfigStore, KeyboardConfig,
};
use smithay::input::keyboard::LedState;
use tracing::warn;

use crate::theme_watch::ThemeWatcher;

use super::KylverState;

pub(super) fn build_input_watcher(store: &InputConfigStore) -> Option<ThemeWatcher> {
    let mut watched_files: Vec<PathBuf> = store.system_paths().to_vec();
    if let Some(user_path) = store.user_path() {
        watched_files.push(user_path.to_path_buf());
    }
    if watched_files.is_empty() {
        return None;
    }
    match ThemeWatcher::new(watched_files, Vec::new()) {
        Ok(watcher) => Some(watcher),
        Err(err) => {
            warn!(error = %err, "failed to initialize input.toml hot-reload watcher");
            None
        }
    }
}

impl KylverState {
    /// Returns a cloned snapshot of the active normalized [`InputConfig`].
    #[must_use]
    pub fn input_config(&self) -> InputConfig {
        self.input_store.snapshot().config
    }

    /// Resolves the effective `(cursor_theme, cursor_size)` from the active `input.toml`
    /// `[cursor]` table with `$XCURSOR_THEME` / `$XCURSOR_SIZE` fallbacks.
    #[must_use]
    pub fn effective_cursor_config(&self) -> (String, u32) {
        let cfg = self.input_store.snapshot().config;
        let (theme, size) = crate::cursor_theme::effective_cursor_config(&cfg.cursor);
        (
            crate::xwayland::sanitize_cursor_theme(&theme).to_owned(),
            size,
        )
    }

    /// Returns the monotonically increasing cursor reload generation counter (bumped whenever
    /// effective `(cursor_theme, cursor_size)` changes).
    #[must_use]
    pub const fn cursor_generation(&self) -> u64 {
        self.cursor_generation
    }

    /// Consumes and returns the `pending_device_reconfig` flag set whenever `input.toml` changes
    /// so `drm.rs` can re-apply `libinput` settings across connected devices.
    #[must_use]
    pub fn take_pending_device_reconfig(&mut self) -> bool {
        std::mem::take(&mut self.pending_device_reconfig)
    }

    /// Returns the latest XKB keyboard LED state reported by Smithay.
    #[must_use]
    pub const fn current_led_state(&self) -> LedState {
        self.led_state
    }

    /// Consumes and returns any pending XKB keyboard LED state update awaiting application to
    /// physical `libinput` keyboard devices on the DRM backend.
    #[must_use]
    pub fn take_pending_led_state(&mut self) -> Option<LedState> {
        self.pending_led_state.take()
    }

    /// Records an updated XKB [`LedState`] and marks it pending for hardware keyboard LED sync.
    pub(crate) fn record_led_state(&mut self, led_state: LedState) {
        self.led_state = led_state;
        self.pending_led_state = Some(led_state);
    }

    /// Reconciles cached LED state against Smithay's `KeyboardHandle::led_state`, queueing a
    /// pending LED sync whenever the state changed outside `SeatHandler::led_state_changed`
    /// (for example via `KeyboardHandle::set_modifier_state`).
    pub fn sync_led_state_from_keyboard(&mut self) -> bool {
        let current = self.keyboard.led_state();
        if current != self.led_state {
            self.record_led_state(current);
            true
        } else {
            false
        }
    }

    /// Replaces the cached connected input device summaries (and derives `device_mapped_outputs`
    /// from any `mapped_output` fields), pushing a fresh `CompositorSnapshot` if the device list
    /// changed.
    pub fn set_input_devices(&mut self, summaries: Vec<InputDeviceSummary>) {
        let mapped_outputs: HashMap<String, String> = summaries
            .iter()
            .filter_map(|dev| {
                dev.mapped_output
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|out| (dev.sysname.clone(), out.to_owned()))
            })
            .collect();
        self.device_mapped_outputs = mapped_outputs;
        if self.device_summaries != summaries {
            self.device_summaries = summaries;
            self.push_shell_state_snapshot();
        }
    }

    /// Synchronizes full `DeviceRegistry` state (`summaries`, `scroll_factors`, and
    /// `mapped_outputs`) from a live hardware backend such as DRM `libinput` into [`KylverState`].
    pub fn sync_device_registry_state(
        &mut self,
        summaries: Vec<InputDeviceSummary>,
        scroll_factors: HashMap<String, f64>,
        mapped_outputs: HashMap<String, String>,
    ) {
        self.device_scroll_factors = scroll_factors;
        self.device_mapped_outputs = mapped_outputs;
        if self.device_summaries != summaries {
            self.device_summaries = summaries;
            self.push_shell_state_snapshot();
        }
    }

    /// Replaces [`Self::input_store`] with an explicit store (rebuilding `input_watcher` and
    /// immediately applying the loaded configuration). Intended for hermetic tests and custom
    /// configuration paths.
    pub fn set_input_store(&mut self, store: InputConfigStore) {
        self.input_watcher = build_input_watcher(&store);
        self.input_store = store;
        self.input_store_explicit = true;
        self.apply_input_config();
    }

    /// Reloads layered `input.toml` files from disk and applies any updated keyboard, device,
    /// gesture, and cursor configuration live.
    ///
    /// Returns `Ok(true)` if the effective [`InputConfig`] changed on disk, `Ok(false)` if
    /// unchanged (still flagging `pending_device_reconfig = true` so hardware devices re-sync).
    ///
    /// # Errors
    /// Returns a human-readable error if an existing `input.toml` file cannot be read or parsed
    /// (preserving the last known-good configuration).
    pub fn reload_input_config(&mut self) -> Result<bool, String> {
        let changed = self.input_store.reload().map_err(|err| err.to_string())?;
        self.apply_input_config();
        Ok(changed)
    }

    /// Atomically updates and persists per-user `input.toml` overrides, drains `input_watcher` to
    /// avoid redundant self-reloads, and applies the updated configuration live.
    ///
    /// In `headless_mode` without an explicitly injected [`InputConfigStore`], operates purely in
    /// memory so tests never mutate the real user's `~/.config/kylver/input.toml`.
    ///
    /// # Errors
    /// Returns a human-readable error if reading, serializing, or atomically writing `input.toml`
    /// fails.
    pub fn update_input_override(
        &mut self,
        mutate: impl FnOnce(&mut InputConfigOverride),
    ) -> Result<InputConfigSnapshot, String> {
        if self.headless_mode && !self.input_store_explicit {
            let current = self.input_store.snapshot().config;
            self.input_store = InputConfigStore::in_memory(current);
            self.input_watcher = None;
        }
        let snapshot = self
            .input_store
            .update_user_override(mutate)
            .map_err(|err| err.to_string())?;
        if let Some(watcher) = &self.input_watcher {
            let _ = watcher.poll_changed();
        }
        self.apply_input_config();
        Ok(snapshot)
    }

    /// Live-applies a candidate [`KeyboardConfig`] to the seat's XKB keymap and repeat parameters
    /// without persisting to disk, returning the resulting [`KeyboardLayoutSnapshot`] on success.
    ///
    /// # Errors
    /// Returns a descriptive error if `xkbcommon` fails to compile the requested keymap (leaving
    /// the previous keymap untouched).
    pub fn apply_keyboard_config_live(
        &mut self,
        cfg: &KeyboardConfig,
    ) -> Result<KeyboardLayoutSnapshot, String> {
        let mut xkb_runtime = std::mem::take(&mut self.xkb_runtime);
        let keyboard = self.keyboard.clone();
        let result = xkb_runtime.apply_keyboard_config(self, &keyboard, cfg);
        self.xkb_runtime = xkb_runtime;
        match result {
            Ok(snapshot) => {
                self.last_applied_keyboard = self.xkb_runtime.config().clone();
                self.push_shell_state_snapshot();
                self.needs_redraw = true;
                Ok(snapshot)
            }
            Err(err) => Err(err.to_string()),
        }
    }

    fn apply_keyboard_config_if_changed(&mut self, keyboard_cfg: &KeyboardConfig) {
        if keyboard_cfg == &self.last_applied_keyboard {
            return;
        }
        let mut xkb_runtime = std::mem::take(&mut self.xkb_runtime);
        let keyboard = self.keyboard.clone();
        let result = xkb_runtime.apply_keyboard_config(self, &keyboard, keyboard_cfg);
        self.xkb_runtime = xkb_runtime;
        match result {
            Ok(_) => {
                self.last_applied_keyboard = keyboard_cfg.clone();
            }
            Err(err) => {
                warn!(
                    error = %err,
                    layout = %keyboard_cfg.layout,
                    variant = %keyboard_cfg.variant,
                    "failed to apply updated keyboard XKB config; keeping previous keymap"
                );
            }
        }
    }

    fn apply_cursor_config_if_changed(&mut self) {
        let effective_cursor = self.effective_cursor_config();
        if effective_cursor == self.last_applied_cursor {
            return;
        }
        self.last_applied_cursor = effective_cursor.clone();
        self.cursor_generation = self.cursor_generation.saturating_add(1);
        self.sync_xwayland_cursor();
        if self.should_publish_activation_env() && !cfg!(test) {
            crate::xwayland::sync_cursor_activation_environment(
                &effective_cursor.0,
                effective_cursor.1,
            );
        }
        self.needs_redraw = true;
    }

    /// Applies the current [`Self::input_store`] snapshot live across XKB keyboard settings,
    /// `libinput` device reconfiguration (`pending_device_reconfig`), XWayland/D-Bus cursor
    /// propagation, and `kylver_shell_v1` state snapshots.
    pub fn apply_input_config(&mut self) {
        let cfg = self.input_store.snapshot().config;
        self.apply_keyboard_config_if_changed(&cfg.keyboard);
        self.pending_device_reconfig = true;
        self.apply_cursor_config_if_changed();
        self.push_shell_state_snapshot();
    }

    /// Cycles the active XKB keyboard layout group by `delta` (`+1` next, `-1` previous) and
    /// broadcasts the updated `CompositorSnapshot` to `kylver-shell`.
    ///
    /// Works identically on both unlocked and locked sessions.
    pub fn cycle_keyboard_layout(&mut self, delta: i32) -> KeyboardLayoutSnapshot {
        let mut xkb_runtime = std::mem::take(&mut self.xkb_runtime);
        let keyboard = self.keyboard.clone();
        let snapshot = xkb_runtime.cycle_layout(self, &keyboard, delta);
        self.xkb_runtime = xkb_runtime;
        self.push_shell_state_snapshot();
        self.needs_redraw = true;
        snapshot
    }

    /// Activates the 0-based XKB keyboard layout group `index` and broadcasts the updated
    /// `CompositorSnapshot` to `kylver-shell`.
    ///
    /// # Errors
    /// Returns a human-readable error if `index` is out of range for the live keymap.
    pub fn set_keyboard_layout_index(
        &mut self,
        index: u32,
    ) -> Result<KeyboardLayoutSnapshot, String> {
        let mut xkb_runtime = std::mem::take(&mut self.xkb_runtime);
        let keyboard = self.keyboard.clone();
        let result = xkb_runtime.set_layout_index(self, &keyboard, index);
        self.xkb_runtime = xkb_runtime;
        if result.is_ok() {
            self.push_shell_state_snapshot();
            self.needs_redraw = true;
        }
        result
    }

    /// Activates an XKB keyboard layout group matching `target` (numeric 0-based index, layout
    /// code, indicator short code, or layout name/prefix) and broadcasts the updated
    /// `CompositorSnapshot` to `kylver-shell`.
    ///
    /// # Errors
    /// Returns a descriptive error if `target` is empty, out of range, ambiguous, or unmatched.
    pub fn set_keyboard_layout_by_target(
        &mut self,
        target: &str,
    ) -> Result<KeyboardLayoutSnapshot, String> {
        let mut xkb_runtime = std::mem::take(&mut self.xkb_runtime);
        let keyboard = self.keyboard.clone();
        let result = xkb_runtime.set_layout_by_target(self, &keyboard, target);
        self.xkb_runtime = xkb_runtime;
        if result.is_ok() {
            self.push_shell_state_snapshot();
            self.needs_redraw = true;
        }
        result
    }
}
