// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_core::{
    Action, Rect, WindowId, WindowSizeHints,
    rules::{
        DialogSignals, InitialPlacement, WindowRuleInput, centered_floating_rect,
        resolve_initial_placement, resolve_placement,
    },
};
use kylver_tokens::WindowRuleStore;
use smithay::reexports::wayland_server::Resource;
use tracing::{info, warn};

use crate::{theme_watch::ThemeWatcher, xwayland::ManagedWindow};

use super::{KylverState, raw_managed_window_size_hints};

impl KylverState {
    pub fn set_rules_store(&mut self, store: WindowRuleStore) {
        self.rules_store = store;
    }

    pub fn reload_rules_from_dirs(&mut self, dirs: Vec<PathBuf>, user_dir: Option<PathBuf>) {
        let store = WindowRuleStore::load_from_dirs(dirs, user_dir);
        for err in store.last_errors() {
            warn!(path = %err.path.display(), error = %err.message, "failed to load window rule");
        }
        self.rules_store = store;
    }

    pub(super) fn poll_rules_watcher(&mut self) {
        let changed = self
            .rules_watcher
            .as_ref()
            .is_some_and(ThemeWatcher::poll_changed);
        if !changed {
            return;
        }
        let errors = self.rules_store.reload();
        for err in errors {
            warn!(path = %err.path.display(), error = %err.message, "failed to reload window rule");
        }
        info!(
            rule_count = self.rules_store.rules().len(),
            "detected rules/*.toml change; reloaded window rules"
        );
    }

    #[must_use]
    pub fn has_cross_client_parent(&self, id: WindowId) -> bool {
        let Some(ManagedWindow::Wayland(toplevel)) = self.windows.get(&id) else {
            return false;
        };
        let Some(parent_surface) = toplevel.parent() else {
            return false;
        };
        let child_client = toplevel.wl_surface().client().map(|c| c.id());
        let parent_client = parent_surface.client().map(|c| c.id());
        matches!((child_client, parent_client), (Some(cc), Some(pc)) if cc != pc)
    }

    #[must_use]
    pub fn has_xdg_dialog_role(&self, id: WindowId) -> bool {
        let Some(ManagedWindow::Wayland(toplevel)) = self.windows.get(&id) else {
            return false;
        };
        self.xdg_dialog_surfaces
            .contains(&toplevel.wl_surface().id())
    }

    #[must_use]
    pub(super) fn window_has_fixed_size_hints(&self, id: WindowId) -> bool {
        let raw = self
            .windows
            .get(&id)
            .map(raw_managed_window_size_hints)
            .unwrap_or(WindowSizeHints::UNCONSTRAINED);
        raw.is_fixed_size()
    }

    #[must_use]
    pub(super) fn window_dialog_signals(&self, id: WindowId) -> DialogSignals {
        DialogSignals {
            cross_client_parent: self.has_cross_client_parent(id),
            is_modal: self.modal_windows.contains(&id),
            has_dialog_role: self.has_xdg_dialog_role(id),
            fixed_size: self.window_has_fixed_size_hints(id),
        }
    }

    fn window_output_identity(&self, id: WindowId) -> (&str, &str) {
        let Some(oid) = self.core.output_for_window(id) else {
            return ("", "");
        };
        let Some(output) = self.outputs.get(oid) else {
            return ("", "");
        };
        (output.info.name.as_str(), output.info.serial.as_str())
    }

    #[must_use]
    pub(super) fn resolve_window_placement(&self, id: WindowId) -> InitialPlacement {
        let signals = self.window_dialog_signals(id);
        let Some(win) = self.core.window(id) else {
            return resolve_initial_placement(signals, None);
        };
        let (output_name, output_serial) = self.window_output_identity(id);
        let input = WindowRuleInput {
            app_id: win.app_id.as_str(),
            title: win.title.as_str(),
            output_name,
            output_serial,
            is_dialog: signals.is_dialog(),
            is_modal: signals.is_modal,
        };
        let matched =
            resolve_placement(self.rules_store.rules(), input).map(|(_, section)| section);
        resolve_initial_placement(signals, matched)
    }

    fn dialog_desired_size(
        &self,
        id: WindowId,
        anchor_rect: Rect,
        rule_size: Option<kylver_core::Size>,
        use_existing_floating_rect: bool,
    ) -> (f32, f32) {
        let insets = crate::ssd_input::floating_window_ssd_insets(
            self,
            id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let extra_w = insets.left + insets.right;
        let extra_h = insets.top + insets.bottom;
        let Some(win) = self.core.window(id) else {
            return (360.0, 240.0);
        };
        if win.committed_size.width > 0 && win.committed_size.height > 0 {
            return (
                win.committed_size.width as f32 + extra_w,
                win.committed_size.height as f32 + extra_h,
            );
        }
        if let Some(sz) = rule_size
            && sz.width > 0
            && sz.height > 0
        {
            return (sz.width as f32 + extra_w, sz.height as f32 + extra_h);
        }
        let raw_hints = self
            .windows
            .get(&id)
            .map(raw_managed_window_size_hints)
            .unwrap_or(WindowSizeHints::UNCONSTRAINED);
        if raw_hints.is_fixed_size() {
            return (
                raw_hints.min_width as f32 + extra_w,
                raw_hints.min_height as f32 + extra_h,
            );
        }
        if use_existing_floating_rect
            && let Some(ManagedWindow::Wayland(toplevel)) = self.windows.get(&id)
        {
            return self.modal_desired_size(id, toplevel, anchor_rect);
        }
        let hinted_min = (raw_hints.min_width > 0 && raw_hints.min_height > 0).then_some((
            raw_hints.min_width as f32 + extra_w,
            raw_hints.min_height as f32 + extra_h,
        ));
        hinted_min.unwrap_or_else(|| {
            (
                (anchor_rect.width * 0.5).clamp(360.0, 640.0),
                (anchor_rect.height * 0.5).clamp(240.0, 440.0),
            )
        })
    }

    pub(super) fn apply_auto_float_placement(
        &mut self,
        id: WindowId,
        allow_recenter_if_floating: bool,
    ) -> bool {
        let Some(win) = self.core.window(id) else {
            return false;
        };
        if win.fullscreen || win.maximized || self.modal_windows.contains(&id) {
            return false;
        }
        if win.floating && !allow_recenter_if_floating {
            return false;
        }
        let was_tiled = !win.floating;
        let use_existing_floating_rect = win.floating && win.floating_rect.is_some();
        let win_ws = win.workspace;
        let InitialPlacement::Float {
            centered,
            center_on_parent,
            initial_size,
        } = self.resolve_window_placement(id)
        else {
            return false;
        };

        // Float before sampling the parent's rect so a dialog opened on a tiled workspace
        // centers on the un-reflowed parent bounds rather than a transient split.
        if was_tiled {
            self.dispatch(Action::ToggleFloating { id });
        }

        let same_ws_parent = center_on_parent
            .then(|| self.modal_parent_window(id))
            .flatten()
            .filter(|&pid| self.window_is_on_workspace(pid, win_ws));
        let usable = self.usable_rect_for_window(id);
        let anchor_rect = if centered || same_ws_parent.is_some() {
            self.modal_anchor_rect(same_ws_parent, usable)
        } else {
            usable
        };
        let desired =
            self.dialog_desired_size(id, anchor_rect, initial_size, use_existing_floating_rect);
        let rect = if centered || same_ws_parent.is_some() {
            centered_floating_rect(usable, anchor_rect, desired)
        } else {
            let w = desired.0.clamp(160.0, usable.width.max(160.0));
            let h = desired.1.clamp(100.0, usable.height.max(100.0));
            Rect::new(usable.x, usable.y, w, h)
        };
        self.dispatch(Action::SetFloatingRect { id, rect });
        true
    }
}
