// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_core::{
    Action, OutputId, Rect, Size, WindowId, WindowSizeHints, WorkspaceKey,
    rules::{
        DialogSignals, InitialPlacement, WindowRuleInput, centered_floating_rect,
        resolve_initial_placement, resolve_placement,
    },
};
use kylver_ssd::SsdInsets;
use kylver_tokens::WindowRuleStore;
use smithay::{reexports::wayland_server::Resource, wayland::shell::xdg::ToplevelSurface};
use tracing::{info, warn};

use crate::{theme_watch::ThemeWatcher, xwayland::ManagedWindow};

use super::{
    KylverState, raw_managed_window_size_hints, raw_wayland_size_hints, wayland_toplevel_metadata,
};

pub(super) struct DialogSizeSpec {
    pub(super) insets: SsdInsets,
    pub(super) committed_size: Size,
    pub(super) rule_size: Option<Size>,
    pub(super) raw_hints: WindowSizeHints,
    pub(super) existing_floating_rect: Option<Rect>,
}

pub(super) fn surface_has_cross_client_parent(toplevel: &ToplevelSurface) -> bool {
    let Some(parent_surface) = toplevel.parent() else {
        return false;
    };
    let child_client = toplevel.wl_surface().client().map(|c| c.id());
    let parent_client = parent_surface.client().map(|c| c.id());
    matches!((child_client, parent_client), (Some(cc), Some(pc)) if cc != pc)
}

pub(super) fn default_dialog_fallback_size(anchor_rect: Rect) -> (f32, f32) {
    (
        (anchor_rect.width * 0.5).clamp(360.0, 640.0),
        (anchor_rect.height * 0.5).clamp(240.0, 440.0),
    )
}

fn expand_size(width: i32, height: i32, insets: SsdInsets) -> (f32, f32) {
    (
        width as f32 + insets.left + insets.right,
        height as f32 + insets.top + insets.bottom,
    )
}

pub(super) fn compute_dialog_desired_size(anchor_rect: Rect, spec: &DialogSizeSpec) -> (f32, f32) {
    if spec.committed_size.width > 0 && spec.committed_size.height > 0 {
        return expand_size(
            spec.committed_size.width,
            spec.committed_size.height,
            spec.insets,
        );
    }
    if let Some(sz) = spec.rule_size.filter(|s| s.width > 0 && s.height > 0) {
        return expand_size(sz.width, sz.height, spec.insets);
    }
    if spec.raw_hints.is_fixed_size() {
        return expand_size(
            spec.raw_hints.min_width,
            spec.raw_hints.min_height,
            spec.insets,
        );
    }
    if let Some(existing) = spec
        .existing_floating_rect
        .filter(|r| r.width >= 160.0 && r.height >= 100.0)
    {
        return (existing.width, existing.height);
    }
    if spec.raw_hints.min_width > 0 && spec.raw_hints.min_height > 0 {
        return expand_size(
            spec.raw_hints.min_width,
            spec.raw_hints.min_height,
            spec.insets,
        );
    }
    default_dialog_fallback_size(anchor_rect)
}

pub(super) fn compute_placed_floating_rect(
    usable: Rect,
    anchor_rect: Rect,
    desired: (f32, f32),
    should_center: bool,
) -> Rect {
    if should_center {
        return centered_floating_rect(usable, anchor_rect, desired);
    }
    let w = desired.0.clamp(160.0, usable.width.max(160.0));
    let h = desired.1.clamp(100.0, usable.height.max(100.0));
    Rect::new(usable.x, usable.y, w, h)
}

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
    pub(crate) fn is_pending_toplevel_placement(&self, id: WindowId) -> bool {
        self.pending_toplevel_placement.contains_key(&id)
    }

    pub(super) fn snap_pending_toplevel_rects(&mut self) {
        for &id in self.pending_toplevel_placement.keys() {
            if let Some(target) = self.core.window(id).map(|w| &w.desired_pose) {
                let _ = self.reconciler.snap_window_rect(id, target);
            }
        }
    }

    #[must_use]
    pub fn has_cross_client_parent(&self, id: WindowId) -> bool {
        let Some(ManagedWindow::Wayland(toplevel)) = self.windows.get(&id) else {
            return false;
        };
        surface_has_cross_client_parent(toplevel)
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
        self.windows
            .get(&id)
            .map(raw_managed_window_size_hints)
            .unwrap_or(WindowSizeHints::UNCONSTRAINED)
            .is_fixed_size()
    }

    #[must_use]
    pub(super) fn surface_dialog_signals(
        &self,
        surface: &ToplevelSurface,
        is_modal: bool,
        raw_hints: WindowSizeHints,
    ) -> DialogSignals {
        let wl_id = surface.wl_surface().id();
        let has_parent = surface.parent().is_some_and(|parent| {
            let parent_id = parent.id();
            parent_id != wl_id
                && (self
                    .surface_to_window
                    .get(&parent_id)
                    .is_some_and(|&pid| self.core.window(pid).is_some())
                    || self.unmapped_wayland_toplevels.contains_key(&parent_id))
        });
        DialogSignals {
            cross_client_parent: surface_has_cross_client_parent(surface),
            has_parent,
            is_modal,
            has_dialog_role: self.xdg_dialog_surfaces.contains(&wl_id),
            fixed_size: raw_hints.is_fixed_size(),
        }
    }

    #[must_use]
    pub(super) fn window_dialog_signals(&self, id: WindowId) -> DialogSignals {
        DialogSignals {
            cross_client_parent: self.has_cross_client_parent(id),
            has_parent: self.modal_parent_window(id).is_some(),
            is_modal: self.modal_windows.contains(&id),
            has_dialog_role: self.has_xdg_dialog_role(id),
            fixed_size: self.window_has_fixed_size_hints(id),
        }
    }

    fn output_identity(&self, oid: OutputId) -> (&str, &str) {
        let Some(output) = self.outputs.get(oid) else {
            return ("", "");
        };
        (output.info.name.as_str(), output.info.serial.as_str())
    }

    fn window_output_identity(&self, id: WindowId) -> (&str, &str) {
        let Some(oid) = self.core.output_for_window(id) else {
            return ("", "");
        };
        self.output_identity(oid)
    }

    #[must_use]
    pub(super) fn resolve_placement_for_inputs(
        &self,
        app_id: &str,
        title: &str,
        output_identity: (&str, &str),
        signals: DialogSignals,
    ) -> InitialPlacement {
        let input = WindowRuleInput {
            app_id,
            title,
            output_name: output_identity.0,
            output_serial: output_identity.1,
            is_dialog: signals.is_dialog(),
            is_modal: signals.is_modal,
        };
        let matched =
            resolve_placement(self.rules_store.rules(), input).map(|(_, section)| section);
        resolve_initial_placement(signals, matched)
    }

    #[must_use]
    pub(super) fn resolve_surface_placement(
        &self,
        surface: &ToplevelSurface,
        output: OutputId,
        is_modal: bool,
    ) -> InitialPlacement {
        let wl_surface = surface.wl_surface();
        let (app_id, title) = wayland_toplevel_metadata(wl_surface);
        let raw_hints = raw_wayland_size_hints(wl_surface);
        let signals = self.surface_dialog_signals(surface, is_modal, raw_hints);
        let output_id = self.output_identity(output);
        self.resolve_placement_for_inputs(&app_id, &title, output_id, signals)
    }

    #[must_use]
    pub(super) fn resolve_window_placement(&self, id: WindowId) -> InitialPlacement {
        let signals = self.window_dialog_signals(id);
        let Some(win) = self.core.window(id) else {
            return resolve_initial_placement(signals, None);
        };
        let output_id = self.window_output_identity(id);
        self.resolve_placement_for_inputs(
            win.app_id.as_str(),
            win.title.as_str(),
            output_id,
            signals,
        )
    }

    pub(super) fn resolve_initial_floating_rect(
        &self,
        managed: &ManagedWindow,
        key: WorkspaceKey,
        same_ws_parent: Option<WindowId>,
        placement: InitialPlacement,
        raw_hints: WindowSizeHints,
        is_focused: bool,
    ) -> Option<Rect> {
        let InitialPlacement::Float {
            centered,
            center_on_parent,
            initial_size,
        } = placement
        else {
            return None;
        };
        let usable = self.core.usable_rect_for_output(key.output);
        let should_center = centered || (center_on_parent && same_ws_parent.is_some());
        let anchor_rect = if should_center {
            self.modal_anchor_rect(same_ws_parent, usable)
        } else {
            usable
        };
        let insets = crate::ssd_input::ssd_insets_for_managed(
            self,
            managed,
            self.core.floating_decoration_style_for_key(key),
            is_focused,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let desired = compute_dialog_desired_size(
            anchor_rect,
            &DialogSizeSpec {
                insets,
                committed_size: Size::default(),
                rule_size: initial_size,
                raw_hints,
                existing_floating_rect: None,
            },
        );
        Some(compute_placed_floating_rect(
            usable,
            anchor_rect,
            desired,
            should_center,
        ))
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
        let committed_size = win.committed_size;
        let existing_floating_rect = win.floating.then_some(win.floating_rect).flatten();
        let win_key = win.workspace_key();
        let InitialPlacement::Float {
            centered,
            center_on_parent,
            initial_size,
        } = self.resolve_window_placement(id)
        else {
            return false;
        };

        if was_tiled {
            self.dispatch(Action::ToggleFloating { id });
        }

        let same_ws_parent = center_on_parent
            .then(|| self.modal_parent_window(id))
            .flatten()
            .filter(|&pid| self.window_is_on_workspace_key(pid, win_key));
        let usable = self.usable_rect_for_window(id);
        let should_center = centered || (center_on_parent && same_ws_parent.is_some());
        let anchor_rect = if should_center {
            self.modal_anchor_rect(same_ws_parent, usable)
        } else {
            usable
        };
        let insets = crate::ssd_input::floating_window_ssd_insets(
            self,
            id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let raw_hints = self
            .windows
            .get(&id)
            .map(raw_managed_window_size_hints)
            .unwrap_or(WindowSizeHints::UNCONSTRAINED);
        let desired = compute_dialog_desired_size(
            anchor_rect,
            &DialogSizeSpec {
                insets,
                committed_size,
                rule_size: initial_size,
                raw_hints,
                existing_floating_rect,
            },
        );
        let rect = compute_placed_floating_rect(usable, anchor_rect, desired, should_center);
        self.dispatch(Action::SetFloatingRect { id, rect });
        true
    }
}
