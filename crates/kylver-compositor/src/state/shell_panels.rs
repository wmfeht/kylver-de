// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_core::{Action, CloseOverviewMode, LayerKeyboardInteractivity, OutputId, OutputInsets};
use kylver_gpu::PanelId;
use kylver_protocol::wayland::server::kylver_shell_manager_v1::{
    KeyboardInteractivity, PanelLayer, PanelRole,
};
use smithay::{
    backend::input::TouchSlot,
    desktop::PopupManager,
    input::pointer::CursorImageStatus,
    reexports::wayland_server::{Resource, backend::ObjectId, protocol::wl_surface::WlSurface},
    utils::{Logical, Point, SERIAL_COUNTER},
    wayland::{
        compositor::{SurfaceAttributes, with_states},
        seat::WaylandFocus,
    },
};

use crate::{
    focus::FocusTarget,
    output_registry::ManagedOutput,
    shell_protocol::{ShellPanelRecord, panel_layer_rank},
    shell_supervisor::ShellOwnershipMode,
    xwayland::ManagedWindow,
};

use super::KylverState;

#[must_use]
pub(crate) fn shell_panel_contains_input_point(
    panel: &ShellPanelRecord,
    local_px: f64,
    local_py: f64,
) -> bool {
    if !panel.geometry.contains(local_px, local_py) {
        return false;
    }
    let surf_x = local_px - f64::from(panel.geometry.x);
    let surf_y = local_py - f64::from(panel.geometry.y);
    let surf_pt: Point<i32, Logical> = (surf_x.floor() as i32, surf_y.floor() as i32).into();
    let is_desktop = panel.role == PanelRole::Desktop;
    with_states(&panel.surface, |states| {
        let mut attrs = states.cached_state.get::<SurfaceAttributes>();
        match attrs.current().input_region.as_ref() {
            Some(r) => r.contains(surf_pt),
            // Desktop widget planes are click-through unless given an explicit input region.
            None => !is_desktop,
        }
    })
}

fn ack_headless_commits<T>(
    superseded: &mut Vec<T>,
    pending: &mut Option<T>,
    last_frame_seq: &mut Option<u32>,
    mut emit_done: impl FnMut(&T) -> u32,
) -> bool {
    let mut acked_any = false;
    for old in superseded.drain(..) {
        let _ = emit_done(&old);
        acked_any = true;
    }
    if let Some(meta) = pending.take() {
        *last_frame_seq = Some(emit_done(&meta));
        acked_any = true;
    }
    acked_any
}

fn ack_frame_if_alive(
    alive: bool,
    slot_idx: u32,
    frame_seq: u32,
    emit: impl FnOnce(u32, u32),
) -> u32 {
    if alive {
        emit(slot_idx, frame_seq);
    }
    frame_seq
}

impl KylverState {
    pub fn remove_shell_panel(&mut self, id: PanelId) {
        let Some(removed) = self.shell.remove_panel(id) else {
            return;
        };
        self.bump_structure();
        if removed.panel_key == crate::shell_protocol::HDR_POPOVER_PANEL_KEY {
            self.clear_hdr_ab_compare_and_notify();
            self.clear_active_hdr_popover_target();
        }
        self.prune_touch_points_for_surface(&removed.surface.id());
        self.sync_shell_exclusive_zone();
        self.sync_shell_keyboard_focus();
        let time_ms = u32::try_from(self.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
        self.refresh_pointer_focus(time_ms);
        self.refresh_overview_hover_from_pointer();
        self.recompute_idle_inhibition(Instant::now());
        self.push_shell_state_snapshot();
        self.needs_redraw = true;
    }

    #[must_use]
    pub fn take_pending_shell_ownership_mode(&mut self) -> Option<ShellOwnershipMode> {
        self.pending_shell_ownership_mode.take()
    }

    #[must_use]
    pub const fn locker_command_is_disabled(&self) -> bool {
        matches!(
            self.locker_command_config,
            kylver_tokens::LockerCommandConfig::Disabled
        )
    }

    #[must_use]
    pub const fn overview_show_top_chrome(&self) -> bool {
        self.core.overview_show_top_chrome()
    }

    #[must_use]
    pub fn exclusive_keyboard_target(&self) -> Option<FocusTarget> {
        if let Some(shell_surface) = self.shell.exclusive_keyboard_surface() {
            return Some(FocusTarget::ShellPanel(shell_surface));
        }
        self.layer_shell
            .exclusive_keyboard_candidate(|output_id| self.core.has_fullscreen_on_output(output_id))
            .map(|(_layer, _order, layer_surface)| FocusTarget::LayerSurface(layer_surface))
    }

    #[must_use]
    pub fn has_exclusive_keyboard_overlay(&self) -> bool {
        self.exclusive_keyboard_target().is_some()
    }

    pub(crate) fn shell_insets_for_output(
        &self,
        output_id: OutputId,
        focused: OutputId,
    ) -> OutputInsets {
        if self.shell.has_mounted_panels() {
            self.shell.exclusive_insets_for_output(output_id, focused)
        } else {
            OutputInsets::default()
        }
    }

    fn sync_single_output_exclusive_insets(
        &mut self,
        output_id: OutputId,
        focused: OutputId,
        has_panels: bool,
    ) {
        let shell_insets = if has_panels {
            self.shell.exclusive_insets_for_output(output_id, focused)
        } else {
            OutputInsets::default()
        };
        let arranged = self.arrange_layer_surfaces_for_output(output_id, shell_insets);
        let final_insets =
            if has_panels || self.layer_shell.has_mapped_surfaces_on_output(output_id) {
                arranged.total_insets
            } else if self.shell_ownership_mode == ShellOwnershipMode::Disabled {
                OutputInsets::default()
            } else {
                OutputInsets::new(self.default_top_inset, 0, 0, 0)
            };
        if self
            .core
            .output(output_id)
            .is_some_and(|out| out.insets != final_insets)
        {
            self.dispatch(Action::SetOutputInsets {
                output: output_id,
                insets: final_insets,
            });
        }
        self.notify_layer_configures_from_placements(&arranged.placements);
    }

    pub fn sync_output_exclusive_insets(&mut self) {
        let output_ids: Vec<OutputId> = self.core.outputs().keys().copied().collect();
        if output_ids.is_empty() {
            let target_inset = if self.shell.has_mounted_panels() {
                self.shell.top_exclusive_inset()
            } else if self.shell_ownership_mode == ShellOwnershipMode::Disabled {
                0
            } else {
                self.default_top_inset
            };
            if self.core.top_inset() != target_inset {
                self.dispatch(Action::SetTopInset(target_inset));
            }
            return;
        }

        let focused = self.core.focused_output();
        let has_panels = self.shell.has_mounted_panels();
        for output_id in output_ids {
            self.sync_single_output_exclusive_insets(output_id, focused, has_panels);
        }
    }

    pub fn sync_shell_exclusive_zone(&mut self) {
        self.sync_output_exclusive_insets();
    }

    pub(crate) fn prune_layer_surface_tree_touch_points(&mut self, root_id: &ObjectId) {
        let grab_matches = self
            .touch
            .grab_start_data()
            .and_then(|data| data.focus)
            .is_some_and(|(target, _)| {
                target
                    .wl_surface()
                    .and_then(|wl| self.resolve_surface_root(wl.as_ref()))
                    .is_some_and(|resolved| resolved.id() == *root_id)
            });
        if grab_matches {
            self.cancel_grabbed_touch_for_pruned_surface();
        }
        let stale_slots: Vec<TouchSlot> = self
            .active_touch_points
            .iter()
            .filter_map(|(&slot, target)| {
                let wl = target.wl_surface()?;
                let resolved = self.resolve_surface_root(wl.as_ref())?;
                (resolved.id() == *root_id).then_some(slot)
            })
            .collect();
        for slot in stale_slots {
            self.active_touch_points.remove(&slot);
            self.active_touch_origins.remove(&slot);
            self.active_touch_locations.remove(&slot);
            self.touch_unframed_slots.remove(&slot);
        }
    }

    pub(crate) fn dismiss_all_toplevel_popups(&mut self) {
        let toplevel_surfaces: Vec<WlSurface> = self
            .windows
            .values()
            .filter_map(|win| match win {
                ManagedWindow::Wayland(toplevel) => Some(toplevel.wl_surface().clone()),
                ManagedWindow::X11(_) => None,
            })
            .collect();
        for root in &toplevel_surfaces {
            let popups: Vec<_> = PopupManager::popups_for_surface(root)
                .map(|(popup, _)| popup)
                .collect();
            for popup in popups {
                let _ = PopupManager::dismiss_popup(root, &popup);
            }
        }
        self.dismiss_all_layer_popups();
        self.popups.cleanup();
    }

    pub(crate) fn prepare_seat_for_exclusive_overlay(&mut self, time_ms: u32) {
        let serial = SERIAL_COUNTER.next_serial();
        self.overview_pan_drag = false;
        self.cancel_active_gestures(serial, time_ms);
        if self.dnd_active {
            self.cancel_dnd(serial, time_ms);
        }
        if self.core.active_grab().is_some() {
            self.dispatch(Action::CancelGrab);
        }
        if self.pointer.is_grabbed() {
            self.dismiss_all_toplevel_popups();
            let pointer = self.pointer.clone();
            pointer.unset_grab(self, serial, time_ms);
        }
        self.deactivate_pointer_constraint();
        if matches!(self.cursor_status, CursorImageStatus::Hidden) {
            self.set_cursor_status(CursorImageStatus::default_named());
            self.sync_image_copy_cursors();
            self.needs_redraw = true;
        }
    }

    fn target_owns_grabbed_popup(
        &self,
        current: Option<&FocusTarget>,
        winner: &FocusTarget,
    ) -> bool {
        let Some(FocusTarget::Wayland(popup_surf)) = current else {
            return false;
        };
        if !self.keyboard.is_grabbed() {
            return false;
        }
        let Some(winner_root_id) = winner.wl_surface().map(|s| s.id()) else {
            return false;
        };
        self.resolve_surface_root(popup_surf)
            .is_some_and(|root| root.id() == winner_root_id)
    }

    fn apply_exclusive_overlay_focus(&mut self, winner: FocusTarget) {
        let current = self.keyboard.current_focus();
        if current.as_ref() == Some(&winner)
            || self.target_owns_grabbed_popup(current.as_ref(), &winner)
        {
            return;
        }
        if matches!(winner, FocusTarget::LayerSurface(_)) {
            if self.core.is_overview_active() {
                self.dispatch(Action::CloseOverview {
                    mode: CloseOverviewMode::Cancel,
                });
            }
            self.prepare_seat_for_exclusive_overlay(self.elapsed_ms());
        } else {
            self.deactivate_pointer_constraint();
        }
        let keyboard = self.keyboard.clone();
        if keyboard.is_grabbed() {
            keyboard.unset_grab(self);
        }
        let serial = SERIAL_COUNTER.next_serial();
        keyboard.set_focus(self, Some(winner), serial);
    }

    fn layer_surface_retains_on_demand_focus(&self, surface: &WlSurface) -> bool {
        self.layer_shell
            .record_for_surface(&surface.id())
            .is_some_and(|record| {
                record.is_visible(self.core.has_fullscreen_on_output(record.output_id))
                    && record.current.keyboard_interactivity == LayerKeyboardInteractivity::OnDemand
            })
    }

    fn should_restore_window_focus_from_overlay(&self) -> bool {
        match self.keyboard.current_focus() {
            Some(FocusTarget::ShellPanel(ref surf)) => {
                self.shell.panel_for_surface(surf).is_none_or(|panel| {
                    !panel.visible
                        || panel.keyboard_interactivity != KeyboardInteractivity::OnDemand
                })
            }
            Some(FocusTarget::LayerSurface(ref surf)) => {
                !self.layer_surface_retains_on_demand_focus(surf)
            }
            Some(FocusTarget::Wayland(ref surf)) => {
                self.resolve_surface_root(surf).is_some_and(|root| {
                    self.layer_shell.contains_root(&root.id())
                        && (!self.keyboard.is_grabbed()
                            || !self.layer_surface_retains_on_demand_focus(&root))
                })
            }
            Some(FocusTarget::LockSurface(_)) => true,
            _ => false,
        }
    }

    pub fn sync_overlay_keyboard_focus(&mut self) {
        if self.core.is_locked() {
            self.sync_lock_keyboard_focus();
            return;
        }
        if let Some(winner) = self.exclusive_keyboard_target() {
            self.apply_exclusive_overlay_focus(winner);
            return;
        }
        if !self.should_restore_window_focus_from_overlay() {
            return;
        }
        let target = self.focused_window_target();
        let keyboard = self.keyboard.clone();
        if keyboard.is_grabbed() && keyboard.current_focus() != target {
            keyboard.unset_grab(self);
        }
        let serial = SERIAL_COUNTER.next_serial();
        keyboard.set_focus(self, target, serial);
    }

    pub fn sync_shell_keyboard_focus(&mut self) {
        self.sync_overlay_keyboard_focus();
    }

    pub fn ack_headless_shell_frames(&mut self) {
        let mut shell_acked = false;
        for panel in self.shell.panels_mut() {
            let alive = panel.resource.is_alive();
            let resource = &panel.resource;
            let drained = ack_headless_commits(
                &mut panel.superseded_atlas_commits,
                &mut panel.pending_commit,
                &mut panel.last_frame_seq,
                |meta| {
                    ack_frame_if_alive(alive, meta.slot_idx, meta.frame_seq, |slot, seq| {
                        resource.frame_done(slot, seq);
                    })
                },
            );
            if drained {
                panel.freshness.discard_pending();
            }
            shell_acked |= drained && alive;
        }
        if shell_acked {
            self.shell.mark_atlas_resync_needed();
        }
        let _ = self.rune_surfaces.prune_dead_surfaces();
        let mut rune_acked = false;
        for record in self.rune_surfaces.surfaces_mut() {
            let alive = record.resource.is_alive();
            let resource = &record.resource;
            let drained = ack_headless_commits(
                &mut record.superseded_atlas_commits,
                &mut record.pending_commit,
                &mut record.last_frame_seq,
                |meta| {
                    ack_frame_if_alive(alive, meta.slot_idx, meta.frame_seq, |slot, seq| {
                        resource.frame_done(slot, seq);
                    })
                },
            );
            rune_acked |= drained && alive;
        }
        if rune_acked {
            self.rune_surfaces.mark_atlas_resync_needed();
        }
        let _ = self.poll_session_lock();
    }

    pub fn flush_pending_atlas_resync(&mut self) -> bool {
        let shell_resync = self.shell.flush_pending_atlas_resync();
        let rune_resync = self.rune_surfaces.flush_pending_atlas_resync();
        let any = shell_resync || rune_resync;
        if any {
            self.needs_redraw = true;
        }
        any
    }

    #[must_use]
    pub fn panel_output(&self, panel: &ShellPanelRecord) -> Option<&ManagedOutput> {
        panel
            .effective_output_id()
            .and_then(|id| self.outputs.get(id))
            .or_else(|| self.focused_output())
            .or_else(|| self.primary_output())
    }

    #[must_use]
    pub fn shell_panel_under_pointer(&self) -> Option<(FocusTarget, Point<f64, Logical>)> {
        self.shell_panel_under_pointer_in_layers(0, 4)
    }

    pub(super) fn shell_panel_under_pointer_in_layers(
        &self,
        min_rank: u8,
        max_rank: u8,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        self.shell_panel_under_point_in_layers(self.pointer_location, min_rank, max_rank)
    }

    fn panel_output_origin_if_hit_testable(&self, panel: &ShellPanelRecord) -> Option<(f64, f64)> {
        let (out_x, out_y, has_fullscreen) = if let Some(out) = self.panel_output(panel) {
            if !out.is_independent() {
                return None;
            }
            (
                f64::from(out.logical_rect.x),
                f64::from(out.logical_rect.y),
                self.core.has_fullscreen_on_output(out.id),
            )
        } else {
            (0.0, 0.0, self.core.has_active_fullscreen())
        };
        if has_fullscreen && panel.layer != PanelLayer::Overlay {
            return None;
        }
        Some((out_x, out_y))
    }

    fn panel_skipped_by_role(&self, panel: &ShellPanelRecord) -> bool {
        panel.role == PanelRole::Hud || (panel.role == PanelRole::Desktop && self.core.is_locked())
    }

    pub(super) fn shell_panel_under_point_in_layers(
        &self,
        pos: Point<f64, Logical>,
        min_rank: u8,
        max_rank: u8,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        for panel in self.shell.visible_panels_front_to_back() {
            if self.panel_skipped_by_role(panel) {
                continue;
            }
            let rank = panel_layer_rank(panel.layer);
            if rank < min_rank || rank > max_rank {
                continue;
            }
            let Some((out_x, out_y)) = self.panel_output_origin_if_hit_testable(panel) else {
                continue;
            };
            if shell_panel_contains_input_point(panel, pos.x - out_x, pos.y - out_y) {
                let origin: Point<f64, Logical> = (
                    out_x + f64::from(panel.geometry.x),
                    out_y + f64::from(panel.geometry.y),
                )
                    .into();
                return Some((FocusTarget::ShellPanel(panel.surface.clone()), origin));
            }
        }
        None
    }
}
