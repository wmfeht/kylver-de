// SPDX-License-Identifier: MIT

use std::{collections::BTreeMap, time::Instant};

use kylver_core::{
    Action, ActiveGrab, CloseOverviewMode, Effect, GesturePhase, OutputId, OverviewItemId,
    OverviewTargetAction, Size, WindowId, WindowSizeHints, WorkspaceKey,
};

use crate::xwayland::ManagedWindow;

use super::{
    ContentResizeAnchor, KylverState, PendingResizeAnchor, expand_size_hints_with_insets,
    managed_window_metadata, raw_managed_window_size_hints,
};

struct PreDispatchSnapshot {
    prev_focus: Option<WindowId>,
    focus_cycle_action: Option<Action>,
    was_overview: bool,
    persist_layout_change: bool,
    restores_window: bool,
}

#[derive(Clone, Copy)]
enum ClearResizeAnchor {
    None,
    Window(WindowId),
    Workspace(WorkspaceKey),
    All,
}

struct DispatchContext {
    prev_focus: Option<WindowId>,
    focus_cycle_action: Option<Action>,
    was_overview: bool,
    is_explicit_overview_hover: bool,
    skip_tab_badge_refresh: bool,
    should_broadcast: bool,
    post_sync_size_hints: bool,
    sync_dialog_parents: bool,
    prev_workspace_layouts: Option<BTreeMap<WorkspaceKey, String>>,
    persist_target_output: Option<OutputId>,
    post_sync_key: WorkspaceKey,
    added_window_id: Option<WindowId>,
    metadata_app_id: Option<(WindowId, String)>,
    prune_hidden_unrouted: bool,
    ending_resize_grab: Option<(WindowId, ContentResizeAnchor)>,
    clear_anchor: ClearResizeAnchor,
    removed_window_id: Option<WindowId>,
    sync_session_windows: bool,
}

#[derive(Clone, Copy)]
enum PendingPlacementOverride {
    ToggleFloating { id: WindowId, was_floating: bool },
    Grab { id: WindowId },
    EndGrab { id: WindowId, was_floating: bool },
}

fn action_hides_windows(action: &Action) -> bool {
    matches!(
        action,
        Action::StashFocused
            | Action::StashWindow(_)
            | Action::ToggleStashSelectedInOverview
            | Action::SetMinimized {
                minimized: true,
                ..
            }
    )
}

fn action_may_change_floating(action: &Action) -> bool {
    matches!(
        action,
        Action::ToggleFloating { .. }
            | Action::ToggleFocusedFloating
            | Action::SetFloatingRect { .. }
            | Action::UpdateDraggedFloatingWindow { .. }
            | Action::BeginMove { .. }
            | Action::BeginResize { .. }
            | Action::UpdateGrab { .. }
            | Action::EndGrab
    )
}

fn action_mutates_metadata_revision(action: &Action) -> bool {
    matches!(
        action,
        Action::WindowMetadataChanged { .. }
            | Action::WindowAdded { .. }
            | Action::WindowAddedWithPlacement { .. }
            | Action::WindowAddedOnWorkspace { .. }
            | Action::RelocateWindowToWorkspace { .. }
            | Action::WindowRemoved { .. }
            | Action::ToggleFloating { .. }
            | Action::ToggleFocusedFloating
            | Action::SetFloatingRect { .. }
            | Action::UpdateFloatingRect { .. }
            | Action::SetMaximized { .. }
            | Action::ToggleMaximize
            | Action::SetUrgent { .. }
            | Action::RestoreLastMinimized
            | Action::SetMinimized { .. }
            | Action::StashFocused
            | Action::StashWindow(_)
            | Action::UnstashWindow { .. }
            | Action::ToggleStashSelectedInOverview
            | Action::WindowSuspendStateChanged { .. }
    )
}

fn action_skips_tab_badge_refresh(action: &Action, restores_window: bool) -> bool {
    if restores_window {
        return false;
    }
    !action_should_broadcast(action)
        || matches!(
            action,
            Action::FocusWindow { .. }
                | Action::OverviewFilterAppend(_)
                | Action::OverviewFilterPop
                | Action::OverviewFilterPopWord
                | Action::OverviewFilterClear
                | Action::OverviewSetFilter(_)
                | Action::OverviewToggleStashFilter
                | Action::OverviewSetStashFilter(_)
        )
}

fn action_should_broadcast(action: &Action) -> bool {
    !matches!(
        action,
        Action::UpdateGrab { .. }
            | Action::UpdateDraggedFloatingWindow { .. }
            | Action::WindowCommittedSize { .. }
            | Action::SetWindowSizeHints { .. }
            | Action::OverviewHoverItem(_)
            | Action::OverviewHoverWindow(_)
            | Action::OverviewRevealSelected(_)
            | Action::OverviewPanCamera(_)
            | Action::OverviewScrollY(_)
            | Action::LayoutGesture {
                phase: GesturePhase::Update,
                ..
            }
    )
}

fn action_needs_post_size_hints_sync(action: &Action) -> bool {
    matches!(
        action,
        Action::CycleWorkspaceLayout
            | Action::SetWorkspaceLayout(_)
            | Action::CycleWorkspaceLayoutOnOutput { .. }
            | Action::SetWorkspaceLayoutOnOutput { .. }
            | Action::ToggleFloating { .. }
            | Action::ToggleFocusedFloating
            | Action::SetFullscreen { .. }
            | Action::ToggleFullscreen
            | Action::EndGrab
            | Action::CancelGrab
            | Action::FocusWindow { .. }
            | Action::FocusNext
            | Action::FocusPrev
            | Action::FocusDirection(_)
    )
}

fn action_may_mutate_session_state(action: &Action, restores_window: bool) -> bool {
    if restores_window {
        return true;
    }
    !matches!(
        action,
        Action::OverviewHoverItem(_)
            | Action::OverviewHoverWindow(_)
            | Action::OverviewRevealSelected(_)
            | Action::OverviewPanCamera(_)
            | Action::OverviewScrollY(_)
            | Action::OverviewFilterAppend(_)
            | Action::OverviewFilterPop
            | Action::OverviewFilterPopWord
            | Action::OverviewFilterClear
            | Action::OverviewSetFilter(_)
            | Action::OverviewToggleStashFilter
            | Action::OverviewSetStashFilter(_)
            | Action::WindowCommittedSize { .. }
            | Action::SetWindowSizeHints { .. }
            | Action::WindowMetadataChanged { .. }
            | Action::UpdateGrab { .. }
            | Action::UpdateDraggedFloatingWindow { .. }
            | Action::FocusWindow { .. }
            | Action::FocusNext
            | Action::FocusPrev
            | Action::FocusDirection(_)
            | Action::FocusOutput { .. }
    )
}

impl KylverState {
    #[must_use]
    pub(crate) const fn metadata_revision(&self) -> u64 {
        self.metadata_revision
    }

    fn cancel_three_finger_layout_swipe(&mut self) {
        let Some(swipe) = self.active_swipe.take() else {
            return;
        };
        if swipe.fingers != 3 {
            return;
        }
        let cancel_effects = kylver_core::reduce_with_layout(
            &mut self.core,
            Action::LayoutGesture {
                phase: GesturePhase::Cancel,
                fingers: 3,
                dx: 0.0,
                dy: 0.0,
                vx: 0.0,
                vy: 0.0,
            },
            Some(&mut self.layout_registry),
        );
        self.execute_effects(cancel_effects);
    }

    fn clear_pending_initial_routing(&mut self, id: WindowId) {
        self.pending_toplevel_placement.remove(&id);
        self.unrouted_new_windows.remove(&id);
    }

    fn clear_pending_pulled_overview_window(&mut self) {
        if !self.core.is_overview_active() {
            return;
        }
        let pulled = self
            .core
            .overview()
            .selected_item
            .as_ref()
            .and_then(OverviewItemId::window_id)
            .filter(|&id| self.core.window(id).is_some_and(|w| !w.is_hidden()));
        if let Some(id) = pulled {
            self.clear_pending_initial_routing(id);
        }
    }

    fn can_clear_pending_for_output_move(&self, window: WindowId, output: OutputId) -> bool {
        self.core.output(output).is_some_and(|o| o.is_independent())
            && self.core.window(window).is_some_and(|w| !w.is_hidden())
    }

    fn clear_pending_if_visible(&mut self, id: WindowId) {
        if self.core.window(id).is_some_and(|w| !w.is_hidden()) {
            self.clear_pending_initial_routing(id);
        }
    }

    fn clear_pending_ended_move_grab(&mut self) {
        let Some(ActiveGrab::Move {
            window,
            origin_output,
            hovered_output: Some(target_out),
            ..
        }) = self.core.active_grab()
        else {
            return;
        };
        let (window, origin_output, target_out) = (*window, *origin_output, *target_out);
        if target_out != origin_output && self.can_clear_pending_for_output_move(window, target_out)
        {
            self.clear_pending_initial_routing(window);
        }
    }

    fn update_pending_placement(&mut self, action: &Action) {
        if self.core.is_locked() {
            return;
        }
        match action {
            Action::SetMaximized { id, .. } => self.track_initial_maximize(*id, false),
            Action::ToggleMaximize => {
                if let Some(id) = self.core.focused_window() {
                    self.track_initial_maximize(id, false);
                }
            }
            Action::MoveFocusedToWorkspace(_) => {
                if let Some(focused) = self.core.focused_window() {
                    self.clear_pending_if_visible(focused);
                }
            }
            Action::MoveWindowsToWorkspace { windows, .. } => {
                for id in windows {
                    self.clear_pending_if_visible(*id);
                }
            }
            Action::MoveWindowToOutput { window, output } => {
                if self.can_clear_pending_for_output_move(*window, *output) {
                    self.clear_pending_initial_routing(*window);
                }
            }
            Action::EndGrab => self.clear_pending_ended_move_grab(),
            Action::CloseOverview {
                mode: CloseOverviewMode::PullToCurrent,
            } => self.clear_pending_pulled_overview_window(),
            _ => {}
        }
    }

    fn sync_pre_dispatch_floating_hint(&mut self, id: WindowId) {
        let will_float = self
            .core
            .window(id)
            .is_some_and(|w| !w.is_hidden() && !w.floating);
        if will_float {
            let hints = self.compute_window_size_hints(id, Some(true));
            let _ = self.core.set_window_size_hints(id, hints);
        }
    }

    fn sync_pre_dispatch_size_hints(&mut self, action: &Action) {
        match action {
            Action::BeginResize { window, .. } => {
                if let Some(key) = self
                    .core
                    .window(*window)
                    .map(|w| WorkspaceKey::new(w.output, w.workspace))
                {
                    self.sync_workspace_size_hints_into_core(key, Some(*window));
                }
            }
            Action::UpdateGrab { .. } => {
                if let Some(key) = self
                    .core
                    .grabbed_window()
                    .and_then(|id| self.core.window(id))
                    .map(|w| WorkspaceKey::new(w.output, w.workspace))
                {
                    self.sync_workspace_size_hints_into_core(key, None);
                }
            }
            Action::ResizeFocused { .. }
            | Action::ResizeMaster { .. }
            | Action::LayoutCommand { .. } => {
                let key = self.core.focused_workspace_key();
                self.sync_workspace_size_hints_into_core(key, None);
            }
            Action::LayoutCommandOnOutput { output, .. } => {
                let key = WorkspaceKey::new(*output, self.core.active_workspace_on(*output));
                self.sync_workspace_size_hints_into_core(key, None);
            }
            Action::ToggleFloating { id } => self.sync_pre_dispatch_floating_hint(*id),
            Action::ToggleFocusedFloating => {
                if let Some(id) = self.core.focused_window() {
                    self.sync_pre_dispatch_floating_hint(id);
                }
            }
            _ => {}
        }
    }

    fn classify_clear_resize_anchor(&self, action: &Action) -> ClearResizeAnchor {
        match action {
            Action::BeginMove { window, .. } => ClearResizeAnchor::Window(*window),
            Action::SetFullscreen { id, .. }
            | Action::SetMaximized { id, .. }
            | Action::ToggleFloating { id }
            | Action::SetFloatingRect { id, .. }
            | Action::SetMinimized { id, .. }
            | Action::StashWindow(id) => ClearResizeAnchor::Window(*id),
            Action::RestoreLastMinimized => self
                .core
                .last_minimized_on_focused_workspace()
                .map_or(ClearResizeAnchor::None, ClearResizeAnchor::Window),
            Action::ToggleFullscreen
            | Action::ToggleMaximize
            | Action::ToggleFocusedFloating
            | Action::ResizeFocused { .. }
            | Action::StashFocused => self
                .core
                .focused_window()
                .map_or(ClearResizeAnchor::None, ClearResizeAnchor::Window),
            Action::SetWorkspaceLayout(_) | Action::CycleWorkspaceLayout => {
                ClearResizeAnchor::Workspace(self.core.focused_workspace_key())
            }
            Action::SetWorkspaceLayoutOnOutput { output, .. }
            | Action::CycleWorkspaceLayoutOnOutput { output } => ClearResizeAnchor::Workspace(
                WorkspaceKey::new(*output, self.core.active_workspace_on(*output)),
            ),
            Action::SetWorkspaceLayouts(_) | Action::SetOutputWorkspaceLayouts { .. } => {
                ClearResizeAnchor::All
            }
            _ => ClearResizeAnchor::None,
        }
    }

    pub(crate) fn should_restore_stashed_modal(
        &self,
        parent_id: WindowId,
        modal_id: WindowId,
    ) -> bool {
        self.core.is_window_stashed(modal_id)
            && !self.core.is_overview_active()
            && self.core.is_window_visible(parent_id)
    }

    pub(super) fn unstash_action_for_modal(&mut self, modal_id: WindowId) -> Action {
        self.bump_structure();
        let key = self
            .core
            .window(modal_id)
            .map_or_else(|| self.core.focused_workspace_key(), |w| w.workspace_key());
        if self.core.focused_output() != key.output {
            let fx = kylver_core::reduce_with_layout(
                &mut self.core,
                Action::FocusOutput { id: key.output },
                Some(&mut self.layout_registry),
            );
            let filtered = fx
                .into_iter()
                .filter_map(suppress_intermediate_focus_effect)
                .collect();
            self.execute_effects(filtered);
        }
        Action::UnstashWindow {
            id: modal_id,
            target_workspace: key.index,
        }
    }

    pub(super) fn modal_redirect_action(
        &mut self,
        parent_id: WindowId,
        modal_id: WindowId,
    ) -> Action {
        if self.should_restore_stashed_modal(parent_id, modal_id) {
            self.unstash_action_for_modal(modal_id)
        } else {
            Action::FocusWindow { id: modal_id }
        }
    }

    pub(crate) fn apply_ssd_chrome_action(
        &mut self,
        window_id: WindowId,
        close_window: bool,
        action: Option<Action>,
    ) {
        if close_window {
            let _ = self.close_window(window_id);
            return;
        }
        let Some(act) = action else {
            return;
        };
        let resolved = match act {
            Action::UnstashWindow { id, .. }
                if self.core.is_window_stashed(id) && self.modal_windows.contains(&id) =>
            {
                self.unstash_action_for_modal(id)
            }
            other => other,
        };
        self.dispatch(resolved);
    }

    fn redirect_focus_action_to_modal(&mut self, action: &mut Action) {
        if self.core.is_locked() {
            return;
        }
        let Action::FocusWindow { id } = *action else {
            return;
        };
        let Some(modal_id) = self.topmost_modal_descendant(id) else {
            return;
        };
        *action = self.modal_redirect_action(id, modal_id);
        self.record_visual_bell_pulse(Instant::now());
    }

    fn ending_resize_grab_for_action(
        &self,
        action: &Action,
    ) -> Option<(WindowId, ContentResizeAnchor)> {
        if !matches!(action, Action::EndGrab) {
            return None;
        }
        match self.core.active_grab() {
            Some(kylver_core::ActiveGrab::Resize { window, edges, .. }) => {
                Some((*window, ContentResizeAnchor::from_edges(*edges)))
            }
            _ => None,
        }
    }

    fn prepare_dispatch_context(&mut self, action: &mut Action) -> DispatchContext {
        let prev_focus = self.core.focused_window();
        let focus_cycle_action =
            matches!(action, Action::FocusNext | Action::FocusPrev).then(|| action.clone());
        self.redirect_focus_action_to_modal(action);
        let was_overview = self.core.is_overview_active();
        if !was_overview && matches!(action, Action::OpenOverview | Action::ToggleOverview) {
            self.refresh_tab_badge_cache();
            self.cancel_three_finger_layout_swipe();
        }
        self.update_pending_placement(action);
        let restores_window = matches!(action, Action::FocusWindow { id } if self.core.window(*id).is_some_and(|w| w.minimized));
        if restores_window || action_mutates_metadata_revision(action) {
            self.metadata_revision = self.metadata_revision.wrapping_add(1);
        }
        self.sync_pre_dispatch_size_hints(action);
        let persist_layout_change = matches!(
            action,
            Action::CycleWorkspaceLayout
                | Action::SetWorkspaceLayout(_)
                | Action::CycleWorkspaceLayoutOnOutput { .. }
                | Action::SetWorkspaceLayoutOnOutput { .. }
        );
        let snap = PreDispatchSnapshot {
            prev_focus,
            focus_cycle_action,
            was_overview,
            persist_layout_change,
            restores_window,
        };
        self.build_dispatch_context(action, snap)
    }

    fn build_dispatch_context(
        &self,
        action: &Action,
        snap: PreDispatchSnapshot,
    ) -> DispatchContext {
        DispatchContext {
            prev_focus: snap.prev_focus,
            focus_cycle_action: snap.focus_cycle_action,
            was_overview: snap.was_overview,
            is_explicit_overview_hover: matches!(
                action,
                Action::OverviewHoverItem(_) | Action::OverviewHoverWindow(_)
            ),
            skip_tab_badge_refresh: action_skips_tab_badge_refresh(action, snap.restores_window),
            should_broadcast: action_should_broadcast(action),
            post_sync_size_hints: action_needs_post_size_hints_sync(action),
            sync_dialog_parents: action_may_change_floating(action),
            prev_workspace_layouts: snap
                .persist_layout_change
                .then(|| self.core.all_workspace_layouts().clone()),
            persist_target_output: match *action {
                Action::CycleWorkspaceLayoutOnOutput { output }
                | Action::SetWorkspaceLayoutOnOutput { output, .. } => Some(output),
                _ => None,
            },
            post_sync_key: match *action {
                Action::CycleWorkspaceLayoutOnOutput { output }
                | Action::SetWorkspaceLayoutOnOutput { output, .. } => {
                    WorkspaceKey::new(output, self.core.active_workspace_on(output))
                }
                Action::ToggleFloating { id } | Action::SetFullscreen { id, .. } => self
                    .core
                    .window(id)
                    .map_or_else(|| self.core.focused_workspace_key(), |w| w.workspace_key()),
                _ => self.core.focused_workspace_key(),
            },
            added_window_id: match action {
                Action::WindowAdded { id } => Some(*id),
                Action::WindowAddedWithPlacement { id, placement }
                    if placement.app_id.trim().is_empty() =>
                {
                    Some(*id)
                }
                _ => None,
            },
            metadata_app_id: match action {
                Action::WindowMetadataChanged { id, app_id, .. } if !app_id.trim().is_empty() => {
                    Some((*id, app_id.clone()))
                }
                _ => None,
            },
            prune_hidden_unrouted: action_hides_windows(action),
            ending_resize_grab: self.ending_resize_grab_for_action(action),
            clear_anchor: self.classify_clear_resize_anchor(action),
            removed_window_id: match *action {
                Action::WindowRemoved { id } => Some(id),
                _ => None,
            },
            sync_session_windows: action_may_mutate_session_state(action, snap.restores_window),
        }
    }

    fn apply_clear_resize_anchor(&mut self, clear_anchor: ClearResizeAnchor) {
        match clear_anchor {
            ClearResizeAnchor::None => {}
            ClearResizeAnchor::Window(win_id) => {
                self.pending_resize_anchors.remove(&win_id);
            }
            ClearResizeAnchor::Workspace(key) => {
                self.pending_resize_anchors.retain(|wid, _| {
                    self.core
                        .window(*wid)
                        .is_some_and(|w| w.output != key.output || w.workspace != key.index)
                });
            }
            ClearResizeAnchor::All => {
                self.pending_resize_anchors.clear();
            }
        }
    }

    fn update_ending_resize_anchor(&mut self, win_id: WindowId, anchor: ContentResizeAnchor) {
        if !anchor.is_anchored() {
            self.pending_resize_anchors.remove(&win_id);
            return;
        }
        let Some(win) = self.core.window(win_id) else {
            self.pending_resize_anchors.remove(&win_id);
            return;
        };
        let insets = crate::ssd_input::desired_window_content_insets(
            self,
            win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let content_rect = insets.content_rect(win.desired_pose.rect);
        let target_size = Size::new(
            (content_rect.width.round() as i32).max(1),
            (content_rect.height.round() as i32).max(1),
        );
        let already_matches = (win.committed_size.width - target_size.width).abs() <= 1
            && (win.committed_size.height - target_size.height).abs() <= 1;
        if already_matches {
            self.pending_resize_anchors.remove(&win_id);
            return;
        }
        self.pending_resize_anchors
            .entry(win_id)
            .and_modify(|entry| {
                entry.anchor = anchor;
                entry.target_content_size = target_size;
            })
            .or_insert(PendingResizeAnchor {
                anchor,
                serial: self.pending_compositor_resize_serial.get(&win_id).copied(),
                target_content_size: target_size,
            });
    }

    fn cycle_past_current_modal(
        &mut self,
        cycle_action: &Action,
        modal_id: WindowId,
    ) -> Option<WindowId> {
        let max_steps = self.core.window_order().len();
        for _ in 0..max_steps {
            let step_effects = kylver_core::reduce_with_layout(
                &mut self.core,
                cycle_action.clone(),
                Some(&mut self.layout_registry),
            );
            let step_effects = self.filter_effects_before_modal_redirect(step_effects);
            self.execute_effects(step_effects);
            let cur = self.core.focused_window()?;
            let next_modal = self.topmost_modal_descendant(cur)?;
            if next_modal != modal_id {
                return Some(next_modal);
            }
        }
        Some(modal_id)
    }

    fn needs_modal_focus_redirect(&self) -> bool {
        !self.core.is_locked()
            && !self.core.is_overview_active()
            && self
                .core
                .focused_window()
                .and_then(|focused| self.topmost_modal_descendant(focused))
                .is_some()
    }

    fn enforce_modal_focus_redirect(&mut self, ctx: &DispatchContext) {
        if self.suppress_focus_effects {
            return;
        }
        if self.core.is_locked() || self.core.is_overview_active() {
            return;
        }
        let Some(focused) = self.core.focused_window() else {
            return;
        };
        let Some(modal_id) = self.topmost_modal_descendant(focused) else {
            return;
        };
        let resolved = match (&ctx.focus_cycle_action, ctx.prev_focus == Some(modal_id)) {
            (Some(cycle_action), true) => self.cycle_past_current_modal(cycle_action, modal_id),
            _ => Some(modal_id),
        };
        if let Some(target_modal) = resolved {
            let parent_id = self.core.focused_window().unwrap_or(focused);
            let redirect_action = self.modal_redirect_action(parent_id, target_modal);
            let modal_effects = kylver_core::reduce_with_layout(
                &mut self.core,
                redirect_action,
                Some(&mut self.layout_registry),
            );
            self.execute_effects(modal_effects);
        }
    }

    fn handle_post_dispatch_window_removed(&mut self, removed_id: WindowId) {
        self.unrouted_new_windows.remove(&removed_id);
        self.evicted_foreign_copy_windows.push(removed_id.0);
        self.pending_compositor_resize_serial.remove(&removed_id);
        self.pending_resize_anchors.remove(&removed_id);
        self.image_capture.handle_window_removed(removed_id);
        if let Some(ev) = self.capture.stop_recording_for_removed_window(removed_id) {
            self.shell.send_capture_event(&ev);
            self.needs_redraw = true;
        }
        self.hdr_store.remove_window_state(removed_id);
        if let Some((Some(target_win), out_id)) = self.active_hdr_popover_target
            && target_win == removed_id
        {
            self.clear_hdr_ab_compare_and_notify();
            self.active_hdr_popover_target = Some((None, out_id));
            self.hdr_state_dirty_for_popover = true;
        }
    }

    fn handle_post_dispatch_window_lifecycle(&mut self, ctx: &DispatchContext) {
        if let Some(added_id) = ctx.added_window_id {
            self.unrouted_new_windows.insert(added_id);
        }
        if ctx.prune_hidden_unrouted {
            self.unrouted_new_windows
                .retain(|&id| self.core.window(id).is_some_and(|w| !w.is_hidden()));
        }
        if let Some((meta_id, ref app_id)) = ctx.metadata_app_id
            && self.unrouted_new_windows.remove(&meta_id)
        {
            self.try_apply_ghost_launch_affinity(meta_id, app_id, Instant::now());
        }
        if let Some(removed_id) = ctx.removed_window_id {
            self.handle_post_dispatch_window_removed(removed_id);
        }
        if ctx.sync_dialog_parents {
            self.sync_dialog_parents_after_floating_change();
        }
        self.mark_post_dispatch_capture_damage();
    }

    fn mark_post_dispatch_capture_damage(&mut self) {
        if !self.core.is_locked() {
            if self.image_capture.has_damage_tracking_sessions() {
                self.image_capture.mark_all_content_dirty();
                self.sync_image_copy_constraints();
            }
            if self.capture.is_recording() {
                self.capture.mark_recording_all_dirty();
            }
        }
    }

    fn refresh_overview_hover_after_dispatch(&mut self, ctx: &DispatchContext) {
        if !ctx.is_explicit_overview_hover {
            self.refresh_overview_hover_from_pointer();
        }
    }

    fn finalize_dispatch_overview_and_sync(&mut self, ctx: &DispatchContext) {
        let now_overview = self.core.is_overview_active();
        if ctx.was_overview != now_overview {
            if !ctx.was_overview {
                self.cancel_three_finger_layout_swipe();
                self.close_hdr_popover();
                if self.dnd_active {
                    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                    self.cancel_dnd(serial, self.elapsed_ms());
                }
            } else {
                self.active_swipe = None;
            }
        }
        if now_overview {
            self.deactivate_pointer_constraint();
        } else {
            self.overview_pan_drag = false;
            self.overview_stash_hovered = false;
            self.overview_launch_button_hovered = None;
            if ctx.was_overview {
                self.sync_shortcuts_inhibit_for_current_focus();
            }
            if !ctx.skip_tab_badge_refresh {
                self.refresh_tab_badge_cache();
            }
        }
        let animations_enabled = self.theme_store.snapshot().tokens.motion.animations_enabled;
        let _ = self
            .reconciler
            .reconcile_with_animations(&self.core, 0.0, animations_enabled);
        self.snap_pending_toplevel_rects();
        self.refresh_overview_hover_after_dispatch(ctx);
        self.sync_x11_geometries();
        self.sync_pointer_focus_if_changed(self.elapsed_ms());
        if ctx.should_broadcast {
            self.sync_all_window_output_memberships();
            self.push_shell_state_snapshot();
            crate::ext_workspace::sync_ext_workspaces(self);
            crate::wlr_foreign_toplevel::sync_wlr_foreign_toplevels(self);
        }
        self.sync_lock_state_broadcast();
        self.recompute_idle_inhibition(Instant::now());
        self.sync_overview_a11y();
        self.decorations_dirty = true;
        self.needs_redraw = true;
    }

    fn guard_overview_stash_action(&self, action: &mut Action) {
        if !matches!(action, Action::ToggleStashSelectedInOverview) {
            return;
        }
        let selected_window = matches!(
            self.core.overview().selected_item,
            Some(OverviewItemId::Window(_))
        );
        if selected_window && !self.is_overview_selected_target_ready() {
            *action = Action::OverviewRevealSelected(OverviewTargetAction::Stash);
        }
    }

    fn is_power_housekeeping_action(action: &Action) -> bool {
        matches!(
            action,
            Action::SetPowerSessionActive(_)
                | Action::SetLidPolicy(_)
                | Action::ClearLogindLidAuthority
                | Action::PowerSleepResume
                | Action::PowerUserInput(_)
                | Action::AdvanceSuspendBarrier { .. }
        )
    }

    fn dispatch_power_housekeeping(&mut self, action: Action) {
        let prev_dpms_on = self.core.is_dpms_on();
        let effects = kylver_core::reduce_with_layout(&mut self.core, action, None);
        self.execute_effects(effects);
        if self.core.is_dpms_on() != prev_dpms_on {
            self.push_shell_state_snapshot();
        }
    }

    pub(crate) fn dispatch_rule_action(&mut self, action: Action) {
        let prev = self.suppress_placement_override;
        self.suppress_placement_override = true;
        self.dispatch(action);
        self.suppress_placement_override = prev;
    }

    fn capture_pending_placement_override(
        &self,
        action: &Action,
    ) -> Option<PendingPlacementOverride> {
        if self.suppress_placement_override || self.core.is_locked() {
            return None;
        }
        match *action {
            Action::ToggleFloating { id } => {
                self.core
                    .window(id)
                    .map(|w| PendingPlacementOverride::ToggleFloating {
                        id,
                        was_floating: w.floating,
                    })
            }
            Action::ToggleFocusedFloating => self.core.focused_window().and_then(|id| {
                self.core
                    .window(id)
                    .map(|w| PendingPlacementOverride::ToggleFloating {
                        id,
                        was_floating: w.floating,
                    })
            }),
            Action::BeginMove { window, .. } | Action::BeginResize { window, .. } => self
                .core
                .window(window)
                .is_some()
                .then_some(PendingPlacementOverride::Grab { id: window }),
            Action::EndGrab => match self.core.active_grab() {
                Some(kylver_core::ActiveGrab::Move { window, .. }) => self
                    .core
                    .window(*window)
                    .map(|w| PendingPlacementOverride::EndGrab {
                        id: *window,
                        was_floating: w.floating,
                    }),
                _ => None,
            },
            _ => None,
        }
    }

    fn is_window_effectively_floating(&self, id: WindowId) -> bool {
        self.core.window(id).is_some_and(|w| {
            w.floating
                || self
                    .core
                    .is_workspace_key_floating_layout(w.workspace_key())
        })
    }

    fn commit_pending_placement_override(&mut self, pending: Option<PendingPlacementOverride>) {
        let Some(pending) = pending else {
            return;
        };
        let (id, applied) = match pending {
            PendingPlacementOverride::ToggleFloating { id, was_floating } => (
                id,
                self.core
                    .window(id)
                    .is_some_and(|w| w.floating != was_floating),
            ),
            PendingPlacementOverride::Grab { id } => (
                id,
                self.core.grabbed_window() == Some(id) && self.is_window_effectively_floating(id),
            ),
            PendingPlacementOverride::EndGrab { id, was_floating } => (
                id,
                self.core
                    .window(id)
                    .is_some_and(|w| !was_floating && w.floating),
            ),
        };
        if applied
            && self.window_placement_source(id)
                != kylver_core::rules::PlacementSource::SessionRestore
        {
            self.window_placement_sources
                .insert(id, kylver_core::rules::PlacementSource::UserOverride);
        }
    }

    pub fn dispatch(&mut self, action: Action) {
        if Self::is_power_housekeeping_action(&action) {
            self.dispatch_power_housekeeping(action);
        } else {
            self.dispatch_standard_action(action);
        }
    }

    fn dispatch_standard_action(&mut self, mut action: Action) {
        self.guard_overview_stash_action(&mut action);
        self.track_structural_action(&action);
        self.normalize_terminal_spawn(&mut action);
        let pending_override = self.capture_pending_placement_override(&action);
        let ctx = self.prepare_dispatch_context(&mut action);
        let prev_fullscreen = (!self.layer_shell.is_empty()).then(|| {
            self.core
                .outputs()
                .keys()
                .copied()
                .map(|oid| (oid, self.core.has_fullscreen_on_output(oid)))
                .collect::<Vec<_>>()
        });
        let effects = kylver_core::reduce_with_layout(
            &mut self.core,
            action,
            Some(&mut self.layout_registry),
        );
        self.commit_pending_placement_override(pending_override);
        if ctx.prev_focus != self.core.focused_window() {
            self.focus_epoch = self.focus_epoch.wrapping_add(1);
        }
        if let Some(ref prev_layouts) = ctx.prev_workspace_layouts
            && self.core.all_workspace_layouts() != prev_layouts
        {
            self.persist_workspace_layouts(prev_layouts, ctx.persist_target_output);
        }
        let effects = self.filter_effects_before_modal_redirect(effects);
        self.execute_effects(effects);
        self.apply_clear_resize_anchor(ctx.clear_anchor);
        if let Some((win_id, anchor)) = ctx.ending_resize_grab {
            self.update_ending_resize_anchor(win_id, anchor);
        }
        if ctx.post_sync_size_hints {
            self.sync_post_dispatch_size_hints(ctx.post_sync_key);
        }
        self.handle_post_dispatch_window_lifecycle(&ctx);
        self.enforce_modal_focus_redirect(&ctx);
        self.finalize_dispatch_overview_and_sync(&ctx);
        if ctx.sync_session_windows {
            self.sync_session_states_for_tracked_windows();
        }
        if let Some(prev) = prev_fullscreen
            && prev
                .into_iter()
                .any(|(oid, was)| self.core.has_fullscreen_on_output(oid) != was)
        {
            self.sync_overlay_keyboard_focus();
            self.recompute_idle_inhibition(std::time::Instant::now());
        }
    }

    fn sync_post_dispatch_size_hints(&mut self, key: WorkspaceKey) {
        if self.sync_workspace_size_hints_into_core(key, None) && !self.core.is_overview_active() {
            let relayout_effects = kylver_core::reduce_with_layout(
                &mut self.core,
                Action::Relayout,
                Some(&mut self.layout_registry),
            );
            self.execute_effects(relayout_effects);
        }
    }

    fn filter_effects_before_modal_redirect(&self, effects: Vec<Effect>) -> Vec<Effect> {
        if !self.needs_modal_focus_redirect() {
            return effects;
        }
        effects
            .into_iter()
            .filter_map(suppress_intermediate_focus_effect)
            .collect()
    }

    fn record_window_tab_badges(&mut self, key: WorkspaceKey, id: WindowId) {
        let Some(win) = self.core.window(id) else {
            return;
        };
        if win.output != key.output || win.workspace != key.index {
            return;
        }
        if let Some(ref strip) = win.desired_pose.tab_strip
            && strip.tabs.len() > 1
        {
            let total = strip.tabs.len();
            for (idx, entry) in strip.tabs.iter().enumerate() {
                self.tab_badge_cache
                    .insert((key, entry.id), (idx + 1, total));
            }
        }
    }

    fn refresh_tab_badge_cache(&mut self) {
        #[cfg(test)]
        {
            self.tab_badge_refresh_count += 1;
        }
        let key = self.core.focused_workspace_key();
        self.tab_badge_cache.retain(|&(cached_key, id), _| {
            cached_key != key
                && self
                    .core
                    .window(id)
                    .is_some_and(|w| WorkspaceKey::new(w.output, w.workspace) == cached_key)
        });
        let ids: Vec<WindowId> = self.core.window_order().to_vec();
        for id in ids {
            self.record_window_tab_badges(key, id);
        }
    }

    #[must_use]
    pub(crate) fn overview_badge_for_window(&self, id: WindowId) -> Option<String> {
        let win = self.core.window(id)?;
        if win.minimized {
            return Some("Minimized".to_owned());
        }
        if win.floating {
            return Some("Float".to_owned());
        }
        if let Some(ref strip) = win.desired_pose.tab_strip
            && strip.tabs.len() > 1
        {
            let pos = strip.tabs.iter().position(|t| t.id == id);
            if let Some(pos) = pos {
                return Some(format!("Tab {}/{}", pos + 1, strip.tabs.len()));
            }
        }
        let key = WorkspaceKey::new(win.output, win.workspace);
        self.tab_badge_cache
            .get(&(key, id))
            .map(|&(idx, total)| format!("Tab {idx}/{total}"))
    }

    pub(crate) fn sync_window_metadata(&mut self, id: WindowId) -> bool {
        let Some(managed) = self.windows.get(&id) else {
            return false;
        };
        let (app_id, title) = managed_window_metadata(managed);
        if self.foreign_toplevels.update_metadata(id, &title, &app_id) {
            crate::wlr_foreign_toplevel::sync_wlr_foreign_toplevels(self);
        }
        let changed = self
            .core
            .window(id)
            .is_some_and(|w| w.app_id != app_id || w.title != title);
        if changed {
            self.dispatch(Action::WindowMetadataChanged { id, app_id, title });
            if self.pending_toplevel_placement.contains_key(&id) {
                let _ = self.apply_auto_float_placement(id, true);
            }
            true
        } else {
            false
        }
    }

    fn scale_x11_hints_to_logical(&self, id: WindowId, raw: WindowSizeHints) -> WindowSizeHints {
        let preferred_output = self.core.output_for_window(id);
        let (min_w, min_h) = self.xwayland_output_space.x11_size_to_logical(
            raw.min_width,
            raw.min_height,
            preferred_output,
            true,
        );
        let (max_w, max_h) = self.xwayland_output_space.x11_size_to_logical(
            raw.max_width,
            raw.max_height,
            preferred_output,
            true,
        );
        WindowSizeHints {
            min_width: min_w,
            min_height: min_h,
            max_width: max_w,
            max_height: max_h,
        }
        .normalized()
    }

    fn size_hints_content_insets(
        &self,
        id: WindowId,
        resize_override: Option<bool>,
    ) -> kylver_ssd::SsdInsets {
        let policy = kylver_ssd::SsdNegotiationPolicy::default();
        if let Some(as_floating) = resize_override {
            return crate::ssd_input::resize_window_content_insets(self, id, as_floating, policy);
        }
        let grabbed_floating = self.core.grabbed_window() == Some(id)
            && self.core.window(id).is_some_and(|w| {
                w.floating
                    || self
                        .core
                        .is_workspace_key_floating_layout(WorkspaceKey::new(w.output, w.workspace))
            });
        if grabbed_floating {
            crate::ssd_input::floating_window_ssd_insets(self, id, policy)
        } else {
            crate::ssd_input::desired_window_content_insets(self, id, policy)
        }
    }

    fn compute_window_size_hints(
        &self,
        id: WindowId,
        resize_override: Option<bool>,
    ) -> WindowSizeHints {
        let Some(managed) = self.windows.get(&id) else {
            return WindowSizeHints::UNCONSTRAINED;
        };
        let mut raw = raw_managed_window_size_hints(managed);
        if raw == WindowSizeHints::UNCONSTRAINED {
            return WindowSizeHints::UNCONSTRAINED;
        }
        if matches!(managed, ManagedWindow::X11(_)) && self.xwayland_uses_per_output_native_space()
        {
            raw = self.scale_x11_hints_to_logical(id, raw);
        }
        let insets = self.size_hints_content_insets(id, resize_override);
        expand_size_hints_with_insets(raw, insets)
    }

    pub(crate) fn sync_window_size_hints(&mut self, id: WindowId) -> bool {
        let hints = self.compute_window_size_hints(id, None);
        let changed = self.core.window(id).is_some_and(|w| w.size_hints != hints);
        if changed {
            self.dispatch(Action::SetWindowSizeHints { id, hints });
            if self.pending_toplevel_placement.contains_key(&id) {
                let _ = self.apply_auto_float_placement(id, true);
            }
            true
        } else {
            false
        }
    }

    fn sync_workspace_size_hints_into_core(
        &mut self,
        key: WorkspaceKey,
        resize_begin_target: Option<WindowId>,
    ) -> bool {
        let ids: Vec<WindowId> = self.core.workspace_window_order_for_key(key);
        let mut any_changed = false;
        for wid in ids {
            let resize_override = (resize_begin_target == Some(wid)).then(|| {
                self.core.window(wid).is_some_and(|w| {
                    w.floating
                        || self
                            .core
                            .is_workspace_key_floating_layout(WorkspaceKey::new(
                                w.output,
                                w.workspace,
                            ))
                })
            });
            let hints = self.compute_window_size_hints(wid, resize_override);
            if self.core.set_window_size_hints(wid, hints) {
                any_changed = true;
            }
        }
        any_changed
    }
}

pub(super) fn suppress_intermediate_focus_effect(effect: Effect) -> Option<Effect> {
    match effect {
        Effect::SetKeyboardFocus { .. } => None,
        Effect::ConfigureWindow {
            id,
            size,
            activated: true,
            tiled,
            fullscreen,
            maximized,
            suspended,
        } => Some(Effect::ConfigureWindow {
            id,
            size,
            activated: false,
            tiled,
            fullscreen,
            maximized,
            suspended,
        }),
        other => Some(other),
    }
}
