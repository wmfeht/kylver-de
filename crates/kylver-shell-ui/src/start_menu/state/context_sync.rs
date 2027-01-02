// SPDX-License-Identifier: MIT

use kylver_kit::fonts::{ShellFonts, shell_fonts};
use kylver_services::launcher::{LauncherSnapshot, OpenWindowEntry};
use kylver_services::{
    BarPosition, LauncherConfig, ServiceSlice, ShellSnapshot, power_confirm_extension_overrides,
};
use kylver_shell_core::SurfaceContext;
use rune::Tx;

use super::{StartMenuState, augment_menu_tree, resolve_launcher_shortcut};

struct Changes {
    redraw: bool,
    dismiss_menu: bool,
}

impl StartMenuState {
    #[must_use]
    pub fn with_shell_fonts(mut self, fonts: ShellFonts) -> Self {
        self.shell_fonts = Some(fonts);
        self
    }

    pub fn set_shell_fonts(&mut self, fonts: Option<ShellFonts>) {
        self.shell_fonts = fonts;
    }

    #[must_use]
    pub fn resolved_font_families(&self) -> (String, String) {
        match &self.shell_fonts {
            Some(fonts) => fonts.families_for_look(&self.look.families),
            None => shell_fonts().families_for_look(&self.look.families),
        }
    }

    pub fn sync_font_families(&self, tx: &mut Tx) {
        let (sans, mono) = self.resolved_font_families();
        tx.set_font_families(sans, mono);
    }

    #[must_use]
    pub fn from_snapshot(snapshot: &ShellSnapshot) -> Self {
        let look = crate::look_from_snapshot_with_transparency(
            snapshot,
            snapshot.config.launcher.transparency,
        );
        let mut state = Self::new(
            look,
            (*snapshot.launcher).clone(),
            snapshot.config.launcher.clone(),
        );
        state.active_theme_name = active_theme_slug_from_snapshot(snapshot);
        state.gpus = snapshot.compositor.raw().gpus.clone();
        state.power_confirm_overrides =
            power_confirm_extension_overrides(&snapshot.config.extensions);
        state.bar_top_inset = compute_bar_top_inset(snapshot);
        state.launcher_shortcut = resolve_launcher_shortcut(&snapshot.keybinds);
        state.update_indicator = update_indicator_from_snapshot(snapshot);
        state.last_slices = Some(snapshot.slices);
        state.rebuild_tree_rows();
        state
    }

    pub fn apply_context(&mut self, ctx: &SurfaceContext) -> bool {
        self.apply_context_with_tx(ctx, None)
    }

    pub fn apply_context_with_tx(&mut self, ctx: &SurfaceContext, mut tx: Option<&mut Tx>) -> bool {
        let mut changes = Changes {
            redraw: self.visible != ctx.visible,
            dismiss_menu: self.visible && !ctx.visible,
        };
        self.visible = ctx.visible;
        let snap = &ctx.snapshot;
        let prev = self.last_slices;

        let theme_changed =
            prev.is_none_or(|p| snap.slices.any_changed(&p, &[ServiceSlice::Theme]));
        let config_changed =
            prev.is_none_or(|p| snap.slices.any_changed(&p, &[ServiceSlice::Config]));
        let launcher_changed = prev.is_none_or(|p| {
            snap.slices
                .any_changed(&p, &[ServiceSlice::Launcher, ServiceSlice::Compositor])
        });
        let updates_changed = prev.is_none_or(|p| {
            snap.slices
                .any_changed(&p, &[ServiceSlice::Updates, ServiceSlice::Config])
        });

        self.last_slices = Some(snap.slices);

        let prev_top_inset = self.effective_top_inset();

        if theme_changed || config_changed {
            changes.redraw |= self.sync_appearance(snap, prev.is_none(), tx.as_deref_mut());
            changes.redraw |= theme_changed;
        }
        if config_changed {
            self.sync_config(snap, &mut changes);
        }
        if updates_changed {
            let next_indicator = update_indicator_from_snapshot(snap);
            if self.update_indicator != next_indicator {
                self.update_indicator = next_indicator;
                changes.redraw = true;
            }
        }
        changes.dismiss_menu |= (self.effective_top_inset() - prev_top_inset).abs() > f32::EPSILON;
        if launcher_changed {
            self.sync_launcher(snap, &mut changes);
        }
        let needs_rebuild = changes.redraw;
        let async_applied = self.poll_async_search();
        changes.redraw |= async_applied;
        if changes.dismiss_menu {
            self.close_context_menu();
        }
        if needs_rebuild {
            self.rebuild_after_sync(launcher_changed, tx);
        }
        changes.redraw
    }

    fn sync_appearance(
        &mut self,
        snap: &ShellSnapshot,
        initial: bool,
        tx: Option<&mut Tx>,
    ) -> bool {
        let next_look =
            crate::look_from_snapshot_with_transparency(snap, snap.config.launcher.transparency);
        let sync_fonts = initial || self.look.families != next_look.families;
        let mut changed = next_look.scrollbar_hover_width != self.look.scrollbar_hover_width
            || next_look.decoration != self.look.decoration
            || next_look.transparency != self.look.transparency;
        self.look = next_look;
        self.active_theme_name = active_theme_slug_from_snapshot(snap);
        let next_top_inset = compute_bar_top_inset(snap);
        if (self.bar_top_inset - next_top_inset).abs() > f32::EPSILON {
            self.bar_top_inset = next_top_inset;
            changed = true;
        }
        if let Some(tx) = tx.filter(|_| sync_fonts) {
            self.sync_font_families(tx);
            changed = true;
        }
        changed
    }

    fn sync_config(&mut self, snap: &ShellSnapshot, changes: &mut Changes) {
        let next = snap.config.launcher.clone().normalized();
        if self.config != next {
            let hidden_changed = self.config.hidden_apps != next.hidden_apps;
            changes.dismiss_menu |= self.layout_changed(&next);
            if search_config_changed(&self.config, &next) {
                self.query_generation = self.query_generation.wrapping_add(1);
                self.runtime_extras.search_rows_gen = None;
            }
            if hidden_changed {
                self.launcher.apply_hidden_apps(&next.hidden_apps);
                self.runtime_extras.launcher_arc = None;
            }
            self.config = next;
            changes.redraw = true;
        }
        let next_overrides = power_confirm_extension_overrides(&snap.config.extensions);
        if self.power_confirm_overrides != next_overrides {
            self.power_confirm_overrides = next_overrides;
            changes.redraw = true;
        }
    }

    fn layout_changed(&self, next: &LauncherConfig) -> bool {
        let recent_resized = self.recent_expanded && self.config.max_recent != next.max_recent;
        self.config.show_open_windows != next.show_open_windows
            || self.config.hidden_apps != next.hidden_apps
            || recent_resized
    }

    fn sync_launcher(&mut self, snap: &ShellSnapshot, changes: &mut Changes) {
        let next_gpus = snap.compositor.raw().gpus.as_slice();
        if self.gpus.as_slice() != next_gpus {
            self.gpus = next_gpus.to_vec();
            changes.dismiss_menu = true;
            changes.redraw = true;
        }
        let next_shortcut = resolve_launcher_shortcut(&snap.keybinds);
        if self.launcher_shortcut != next_shortcut {
            self.launcher_shortcut = next_shortcut;
            changes.redraw = true;
        }
        let mut next = launcher_from_snapshot(snap);
        next.apply_hidden_apps(&self.config.hidden_apps);
        let next_history_rev = next.launcher_history.revision();
        let history_changed = self.last_history_rev != next_history_rev;
        if self.launcher != next || history_changed {
            if self.launcher.pins.entries() != next.pins.entries() {
                self.clear_pending_pin_mutations();
            }
            changes.dismiss_menu |= self.context_target_shifted(&next);
            if self
                .last_removed_pin
                .as_ref()
                .is_some_and(|undo| next.pins.is_pinned(&undo.removed.id))
            {
                self.clear_status_hint();
            }
            self.launcher = next;
            self.runtime_extras.launcher_arc = None;
            if self.is_searching() {
                self.query_generation = self.query_generation.wrapping_add(1);
                self.runtime_extras.search_rows_gen = None;
            }
            self.last_history_rev = next_history_rev;
            self.sync_launcher_diagnostics();
            changes.redraw = true;
        }
    }

    fn sync_launcher_diagnostics(&mut self) {
        let merged_diag = if self.provider_registry.has_async_providers() && self.is_searching() {
            let mut current = self.runtime_extras.provider_diagnostics.clone();
            for conflict in &self.launcher.provider_diagnostics.conflicts {
                current.upsert_conflict(conflict.clone());
            }
            current
        } else {
            self.merged_static_diagnostics()
        };
        self.sync_provider_diagnostics(merged_diag);
    }

    fn rebuild_after_sync(&mut self, launcher_changed: bool, tx: Option<&mut Tx>) {
        let prev_search_rows =
            (self.is_searching() && self.context_menu.is_some()).then(|| self.search_rows.clone());
        let saved = self.capture_selections();
        self.reset_missing_menu_folder();
        let outcome = self.rebuild_and_restore(saved);
        let should_scroll = self.should_scroll_after_sync(launcher_changed, outcome);
        if let Some(tx) = tx.filter(|_| should_scroll) {
            self.scroll_active_selection(tx);
        }
        if prev_search_rows.is_some_and(|prev| prev != self.search_rows) {
            self.clear_context_menu_raw();
        }
    }

    fn reset_missing_menu_folder(&mut self) {
        if self.menu_folder != "root" && self.launcher.menu_tree.get(&self.menu_folder).is_none() {
            self.menu_folder = "root".to_owned();
            self.menu_stack.clear();
            self.menu_scroll_stack.clear();
            self.clear_context_menu_raw();
        }
    }

    fn should_scroll_after_sync(
        &self,
        launcher_changed: bool,
        outcome: super::selection::ReconcileOutcome,
    ) -> bool {
        self.visible && outcome.active_survived && (launcher_changed || outcome.active_moved)
    }

    #[must_use]
    pub const fn effective_top_inset(&self) -> f32 {
        if self.config.top_inset_auto {
            self.bar_top_inset
        } else {
            self.config.top_inset_px
        }
    }
}

fn launcher_from_snapshot(snap: &ShellSnapshot) -> LauncherSnapshot {
    let mut next_launcher = (*snap.launcher).clone();
    // Ensure open_windows always mirrors the live compositor snapshot even when a caller
    // constructed a synthetic snapshot manually.
    let visible_windows: Vec<_> = snap.compositor.workspace_windows().collect();
    if next_launcher.open_windows.is_empty() && !visible_windows.is_empty() {
        next_launcher.open_windows = visible_windows
            .into_iter()
            .map(|w| OpenWindowEntry::from_summary_with_fallback(w, &next_launcher.apps, None))
            .collect();
    }
    if needs_override_sync(&next_launcher) {
        next_launcher.apply_app_overrides();
    }
    augment_menu_tree(&mut next_launcher.menu_tree);
    next_launcher
}

fn needs_override_sync(launcher: &LauncherSnapshot) -> bool {
    !launcher.app_overrides.is_empty()
        || launcher
            .apps
            .iter()
            .any(|app| launcher.pins.label_for(&app.id).is_some())
}

fn search_config_changed(prev: &LauncherConfig, next: &LauncherConfig) -> bool {
    prev.show_open_windows != next.show_open_windows
        || prev.enable_calculator != next.enable_calculator
        || prev.enable_command_runner != next.enable_command_runner
        || prev.max_recent != next.max_recent
        || prev.hidden_apps != next.hidden_apps
}

fn compute_bar_top_inset(snapshot: &ShellSnapshot) -> f32 {
    if snapshot.config.bar.position != BarPosition::Top {
        return 0.0;
    }
    let thickness = (snapshot.theme.tokens.space.bar_height * snapshot.config.bar.bar_height_scale)
        .clamp(24.0, 96.0);
    let floating_y = if snapshot.config.bar.floating {
        snapshot.config.bar.floating_margin_y.max(0.0)
    } else {
        0.0
    };
    thickness + floating_y
}

fn active_theme_slug_from_snapshot(snap: &ShellSnapshot) -> String {
    let preset = snap.theme.active_preset.trim();
    if !preset.is_empty() {
        preset.to_owned()
    } else {
        snap.theme.tokens.name.clone()
    }
}

fn update_indicator_from_snapshot(snap: &ShellSnapshot) -> Option<super::UpdateIndicator> {
    if !kylver_tokens::updates::updater_enabled() || !snap.config.updates.show_indicator {
        return None;
    }
    if snap.updates.binary_replaced_on_disk {
        return Some(super::UpdateIndicator {
            badge_label: "Restart",
            tooltip: "Kylver was updated on disk — open Updates to restart".to_owned(),
            restart_required: true,
        });
    }
    if !snap.updates.has_visible_update() {
        return None;
    }
    let rel = snap.updates.available_release()?;
    Some(super::UpdateIndicator {
        badge_label: "Update",
        tooltip: format!("Kylver {} is available — open Updates", rel.tag),
        restart_required: false,
    })
}

pub(crate) fn strip_look_transparency(
    mut look: kylver_kit::look::KylverLook,
) -> kylver_kit::look::KylverLook {
    if !look.transparency.enabled {
        return look;
    }
    look.transparency = kylver_kit::look::Transparency::disabled();
    let p = &mut look.kit.c;
    for slot in [
        &mut p.page,
        &mut p.bg_base,
        &mut p.bg_deep,
        &mut p.surface_raised,
        &mut p.surface_raised_base,
        &mut p.surface_weak,
        &mut p.layer_01,
        &mut p.layer_02,
        &mut p.layer_03,
        &mut p.layer_04,
    ] {
        slot.a = 1.0;
    }
    look.fill.tile.a = 0.72;
    look
}
