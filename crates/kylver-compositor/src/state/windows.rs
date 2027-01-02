// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_core::{
    Action, InitialWindowPlacement, Rect, StashSuspendState, WindowId, WindowSizeHints,
    WorkspaceKey, rules::InitialPlacement,
};
use smithay::{
    desktop::{PopupManager, find_popup_root_surface},
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{Resource, backend::ObjectId, protocol::wl_surface::WlSurface},
    },
    wayland::{
        compositor::{get_parent, with_states},
        seat::WaylandFocus,
        shell::xdg::{ToplevelSurface, XdgToplevelSurfaceData},
    },
};
use tracing::info;

use crate::{focus::FocusTarget, xwayland::ManagedWindow};

use super::{
    KylverState, PendingToplevelPlacement, UnmappedWaylandToplevel, effects::set_xdg_modes,
    expand_size_hints_with_insets, modals::ModalFocusCheck, raw_wayland_size_hints,
    wayland_toplevel_metadata,
};

struct PreAddWorkspaceSnapshot {
    initial_workspace: u32,
    prev_focus: Option<WindowId>,
    inherited: Option<PendingToplevelPlacement>,
    pre_fullscreen: Vec<WindowId>,
    pre_last_fullscreen_focus: Option<WindowId>,
    pre_maximized: Vec<WindowId>,
    pre_last_maximized_focus: Option<WindowId>,
}

fn merge_unique_ids(dst: &mut Vec<WindowId>, src: Vec<WindowId>) {
    for wid in src {
        if !dst.contains(&wid) {
            dst.push(wid);
        }
    }
}

fn is_surface_modal(wl_surface: &WlSurface) -> bool {
    with_states(wl_surface, |states| {
        states
            .data_map
            .get::<XdgToplevelSurfaceData>()
            .is_some_and(|data| data.lock().map(|guard| guard.modal).unwrap_or(false))
    })
}

const fn should_preserve_obstructing(
    is_modal: bool,
    floating: bool,
    signals: kylver_core::rules::DialogSignals,
    has_parent: bool,
) -> bool {
    is_modal
        || (floating && (signals.cross_client_parent || (signals.has_dialog_role && has_parent)))
}

impl KylverState {
    pub(crate) const MAX_SURFACE_PARENT_DEPTH: usize = 64;

    pub(super) fn focused_window_target(&self) -> Option<FocusTarget> {
        self.core
            .focused_window()
            .and_then(|win_id| self.windows.get(&win_id))
            .and_then(|win| match win {
                ManagedWindow::Wayland(toplevel) => {
                    Some(FocusTarget::Wayland(toplevel.wl_surface().clone()))
                }
                ManagedWindow::X11(x11) => x11.wl_surface().map(|_| FocusTarget::X11(x11.clone())),
            })
    }

    #[must_use]
    pub(crate) fn resolve_surface_root(&self, surface: &WlSurface) -> Option<WlSurface> {
        let mut cur = surface.clone();
        for _ in 0..Self::MAX_SURFACE_PARENT_DEPTH {
            let next = if let Some(parent) = get_parent(&cur) {
                parent
            } else if let Some(popup) = self.popups.find_popup(&cur)
                && let Ok(popup_root) = find_popup_root_surface(&popup)
            {
                popup_root
            } else {
                return Some(cur);
            };
            if next == cur {
                return Some(cur);
            }
            cur = next;
        }
        None
    }

    #[must_use]
    pub(crate) fn window_id_for_surface(&self, surface: &WlSurface) -> Option<WindowId> {
        let root = self.resolve_surface_root(surface)?;
        self.surface_to_window.get(&root.id()).copied()
    }

    #[must_use]
    pub(crate) fn is_pre_initial_commit_toplevel(&self, wl_id: &ObjectId) -> bool {
        !self.surface_to_window.contains_key(wl_id)
            && self.unmapped_wayland_toplevels.get(wl_id).is_some_and(|u| {
                u.awaiting_initial_commit && !u.surface.is_initial_configure_sent()
            })
    }

    pub(crate) fn usable_rect_for_window(&self, win_id: WindowId) -> Rect {
        self.core
            .output_for_window(win_id)
            .and_then(|oid| self.core.output(oid))
            .map(kylver_core::OutputCoreState::usable_global_rect)
            .unwrap_or_else(|| {
                let out = self.core.output_size();
                let top = self.core.top_inset();
                Rect::new(
                    0.0,
                    top as f32,
                    (out.width as f32).max(1.0),
                    ((out.height - top).max(1)) as f32,
                )
            })
    }

    pub(super) fn resolve_pending_prev_focus(
        &self,
        workspace: u32,
        start: Option<WindowId>,
    ) -> Option<WindowId> {
        let mut cur = start;
        let max_steps = self.pending_toplevel_placement.len().saturating_add(1);
        for _ in 0..max_steps {
            let id = cur?;
            let Some(pending) = self.pending_toplevel_placement.get(&id) else {
                return Some(id);
            };
            if pending.initial_workspace != workspace {
                return Some(id);
            }
            cur = pending.prev_focus;
        }
        None
    }

    fn workspace_windows_matching(
        &self,
        workspace: u32,
        pred: impl Fn(&kylver_core::WindowState) -> bool,
    ) -> Vec<WindowId> {
        self.core
            .window_order()
            .iter()
            .copied()
            .filter(|&wid| {
                self.core
                    .window(wid)
                    .is_some_and(|w| w.workspace == workspace && pred(w))
            })
            .collect()
    }

    fn capture_pre_add_workspace_snapshot(&self) -> PreAddWorkspaceSnapshot {
        let initial_workspace = self.core.active_workspace();
        let raw_prev_focus = self.core.focused_window();
        let prev_focus = self.resolve_pending_prev_focus(initial_workspace, raw_prev_focus);
        let inherited = raw_prev_focus
            .and_then(|pf| self.pending_toplevel_placement.get(&pf))
            .filter(|entry| entry.initial_workspace == initial_workspace)
            .cloned();
        PreAddWorkspaceSnapshot {
            initial_workspace,
            prev_focus,
            inherited,
            pre_fullscreen: self.workspace_windows_matching(initial_workspace, |w| w.fullscreen),
            pre_last_fullscreen_focus: self.core.last_fullscreen_focus(initial_workspace),
            pre_maximized: self.workspace_windows_matching(initial_workspace, |w| w.maximized),
            pre_last_maximized_focus: self.core.last_maximized_focus(initial_workspace),
        }
    }

    fn build_pending_placement(&self, pre: PreAddWorkspaceSnapshot) -> PendingToplevelPlacement {
        let ws = pre.initial_workspace;
        let mut exited_fullscreen: Vec<WindowId> = pre
            .pre_fullscreen
            .into_iter()
            .filter(|&wid| {
                self.core
                    .window(wid)
                    .is_some_and(|w| w.workspace == ws && !w.fullscreen)
            })
            .collect();
        let mut prev_last_fullscreen_focus = (!exited_fullscreen.is_empty())
            .then_some(pre.pre_last_fullscreen_focus)
            .flatten();
        let mut exited_maximized: Vec<WindowId> = pre
            .pre_maximized
            .into_iter()
            .filter(|&wid| {
                self.core
                    .window(wid)
                    .is_some_and(|w| w.workspace == ws && !w.maximized)
            })
            .collect();
        let mut prev_last_maximized_focus = (!exited_maximized.is_empty())
            .then_some(pre.pre_last_maximized_focus)
            .flatten();
        if let Some(inherited) = pre.inherited {
            merge_unique_ids(&mut exited_fullscreen, inherited.exited_fullscreen);
            prev_last_fullscreen_focus =
                prev_last_fullscreen_focus.or(inherited.prev_last_fullscreen_focus);
            merge_unique_ids(&mut exited_maximized, inherited.exited_maximized);
            prev_last_maximized_focus =
                prev_last_maximized_focus.or(inherited.prev_last_maximized_focus);
        }
        PendingToplevelPlacement {
            initial_workspace: ws,
            client_maximize: false,
            prev_focus: pre.prev_focus,
            exited_fullscreen,
            prev_last_fullscreen_focus,
            exited_maximized,
            prev_last_maximized_focus,
        }
    }

    fn thaw_frozen_unit_for_new_wayland_window(&mut self, id: WindowId) {
        let has_frozen_or_pending =
            !self.stash.frozen_units().is_empty() || self.stash.has_pending_freeze_deadlines();
        if !has_frozen_or_pending {
            return;
        }
        let Some(unit) = self.resolve_wayland_window_systemd_unit(id) else {
            return;
        };
        let result = self.stash.thaw_unit_if_frozen(&unit);
        if let crate::stash::ThawOutcome::Failed { error, .. } = result.outcome {
            let affected: Vec<WindowId> = self
                .stash
                .frozen_window_ids()
                .into_iter()
                .filter(|&win_id| self.stash.window_unit(win_id) == Some(unit.as_str()))
                .collect();
            for win_id in affected {
                self.record_stash_resume_failure(win_id, &error, None);
                self.mirror_window_suspend_state(win_id, StashSuspendState::ProcessFrozen);
            }
            self.push_shell_state_snapshot();
            return;
        }
        if !result.downgraded.is_empty() {
            for win_id in result.downgraded {
                self.finish_background_thawed_window(win_id);
            }
            self.push_shell_state_snapshot();
        }
    }

    fn reconcile_existing_children_of_parent(
        &mut self,
        parent_wl_id: &smithay::reexports::wayland_server::backend::ObjectId,
    ) {
        let children: Vec<WindowId> = self
            .windows
            .iter()
            .filter_map(|(&win_id, managed)| {
                let ManagedWindow::Wayland(tl) = managed else {
                    return None;
                };
                tl.parent()
                    .is_some_and(|p| p.id() == *parent_wl_id)
                    .then_some(win_id)
            })
            .collect();
        if children.is_empty() {
            return;
        }
        for child_id in children {
            if !self.relocate_unmapped_child_to_parent_workspace(child_id) {
                self.finish_child_placement(child_id, false);
            }
        }
        self.sync_core_modal_parents();
    }

    fn finalize_registered_toplevel_modal_state(
        &mut self,
        id: WindowId,
        has_parent: bool,
        is_modal: bool,
        should_focus: bool,
    ) {
        if is_modal {
            self.modal_windows.insert(id);
            if !should_focus && !self.core.is_locked() {
                self.dispatch(Action::SetUrgent { id, urgent: true });
            }
        }
        if is_modal || has_parent || self.has_elevated_dialogs() {
            self.sync_core_modal_parents();
        }
        if has_parent {
            let _ = self.maybe_rescue_overview_close_modal_for_child(id);
        }
    }

    pub(crate) fn uses_floating_placement(&self, window: &kylver_core::WindowState) -> bool {
        window.floating
            || self
                .core
                .is_workspace_key_floating_layout(window.workspace_key())
    }

    pub(crate) fn request_client_maximized(&mut self, id: WindowId, maximized: bool) {
        let Some(window) = self.core.window(id) else {
            return;
        };
        if !maximized || self.uses_floating_placement(window) {
            self.dispatch(Action::SetMaximized { id, maximized });
        }
    }

    fn remap_will_float(&self, surface: &ToplevelSurface) -> bool {
        let wl_surface = surface.wl_surface();
        let parent_win = surface
            .parent()
            .and_then(|parent| self.surface_to_window.get(&parent.id()))
            .and_then(|&id| self.core.window(id));
        let key =
            parent_win.map_or_else(|| self.core.focused_workspace_key(), |p| p.workspace_key());
        let is_modal = is_surface_modal(wl_surface);
        self.core.is_workspace_key_floating_layout(key)
            || matches!(
                self.resolve_surface_placement(surface, key.output, is_modal),
                InitialPlacement::Float { .. }
            )
    }

    pub(super) fn configure_remapping_toplevel(
        &self,
        surface: &ToplevelSurface,
        requested_maximized: Option<bool>,
    ) {
        // A remap has no slot until buffer attach. Predict the state at configure time
        // (set_parent may follow set_maximized), then check actual placement at registration.
        if let Some(maximized) = requested_maximized {
            let floating = self.remap_will_float(surface);
            surface.with_pending_state(|pending| {
                let fullscreen = pending.states.contains(xdg_toplevel::State::Fullscreen);
                set_xdg_modes(
                    &mut pending.states,
                    !floating,
                    maximized && floating,
                    fullscreen,
                );
            });
        }
        surface.send_configure();
    }

    fn resolve_initial_wayland_target(
        &mut self,
        surface: &ToplevelSurface,
        id: WindowId,
        app_id: &str,
        fallback_ws: u32,
    ) -> (WorkspaceKey, Option<WindowId>) {
        let raw_parent = surface
            .parent()
            .and_then(|parent| self.surface_to_window.get(&parent.id()).copied())
            .filter(|&pid| pid != id && self.core.window(pid).is_some());
        if let Some(parent_id) = raw_parent
            && let Some(parent_key) = self.core.window(parent_id).map(|w| w.workspace_key())
        {
            return (parent_key, Some(parent_id));
        }
        if let Some(affinity) = self.take_matching_ghost_launch_affinity(app_id, Instant::now()) {
            let target_key = self.resolve_ghost_launch_target_key(&affinity);
            info!(
                ?id,
                app_id,
                desktop_id = %affinity.desktop_id,
                target_workspace = target_key.index,
                target_output = ?target_key.output,
                "routing newly mapped ghost-launched window to launch affinity workspace"
            );
            return (target_key, None);
        }
        (
            WorkspaceKey::new(self.core.focused_output(), fallback_ws),
            None,
        )
    }

    fn initial_wayland_size_hints(
        &self,
        managed: &ManagedWindow,
        raw_hints: WindowSizeHints,
        key: WorkspaceKey,
        is_focused: bool,
    ) -> WindowSizeHints {
        if raw_hints == WindowSizeHints::UNCONSTRAINED {
            return WindowSizeHints::UNCONSTRAINED;
        }
        let style = self.core.floating_chrome_mode_for_key(key);
        let insets = crate::ssd_input::ssd_insets_for_managed(
            self,
            managed,
            style,
            is_focused,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        expand_size_hints_with_insets(raw_hints, insets)
    }

    fn initial_wayland_should_focus(&self, is_modal: bool, check: &ModalFocusCheck) -> bool {
        if is_modal {
            self.modal_can_take_focus(check)
        } else {
            check.win_key == self.core.focused_workspace_key() && !self.core.is_locked()
        }
    }

    pub(super) fn register_wayland_toplevel(
        &mut self,
        surface: ToplevelSurface,
        requested_maximized: Option<bool>,
        requested_fullscreen: Option<bool>,
    ) -> WindowId {
        let id = self.core.allocate_window_id();
        let wl_surface = surface.wl_surface().clone();
        let wl_id = wl_surface.id();
        let is_modal = is_surface_modal(&wl_surface);
        let has_parent = surface.parent().is_some();
        let (app_id, title) = wayland_toplevel_metadata(&wl_surface);
        let raw_hints = raw_wayland_size_hints(&wl_surface);
        let signals = self.surface_dialog_signals(&surface, is_modal, raw_hints);
        let pre = self.capture_pre_add_workspace_snapshot();
        let initial_key = WorkspaceKey::new(self.core.focused_output(), pre.initial_workspace);
        let restored_session = self.take_pending_session_restore(&wl_id);
        let probe_managed = ManagedWindow::Wayland(surface);
        let drag_placement = self.toplevel_drag_initial_placement(
            &wl_id,
            &probe_managed,
            initial_key,
            raw_hints,
            false,
        );
        let ManagedWindow::Wayland(surface) = probe_managed else {
            unreachable!("just wrapped Wayland surface");
        };
        let restored_session = if drag_placement.is_some() {
            None
        } else {
            restored_session
        };
        let (target_key, raw_parent) = if let Some(ref restored) = restored_session {
            let parent = surface
                .parent()
                .and_then(|p| self.surface_to_window.get(&p.id()).copied())
                .filter(|&pid| pid != id && self.core.window(pid).is_some());
            (
                self.resolve_session_restore_target(restored.reason, &restored.state),
                parent,
            )
        } else {
            self.resolve_initial_wayland_target(&surface, id, &app_id, pre.initial_workspace)
        };
        let same_ws_parent =
            raw_parent.filter(|&pid| self.window_is_on_workspace_key(pid, target_key));
        let focus_check = ModalFocusCheck {
            id,
            win_key: target_key,
            same_ws_parent,
            focused: self.core.focused_window(),
            was_focused_before_restore: false,
        };
        let should_focus = self.initial_wayland_should_focus(is_modal, &focus_check);
        let session_override = restored_session.as_ref().map(|restored| {
            if restored.state.floating {
                InitialPlacement::Float {
                    centered: false,
                    center_on_parent: false,
                    initial_size: None,
                }
            } else {
                InitialPlacement::Tiled
            }
        });
        let (placement_decision, placement_source, placement_rule_id) = self
            .resolve_surface_placement_with_source(
                &surface,
                target_key.output,
                is_modal,
                session_override,
            );
        let managed = ManagedWindow::Wayland(surface);
        let (target_key, should_focus, floating_rect) =
            if let Some((drag_key, drag_rect)) = drag_placement {
                (drag_key, false, Some(drag_rect))
            } else {
                let floating_rect = if let Some(ref restored) = restored_session {
                    if restored.state.floating {
                        self.clamped_restored_floating_rect(target_key, &restored.state)
                            .or_else(|| {
                                self.resolve_initial_floating_rect(
                                    &managed,
                                    target_key,
                                    same_ws_parent,
                                    placement_decision,
                                    raw_hints,
                                    should_focus,
                                )
                            })
                    } else {
                        None
                    }
                } else {
                    self.resolve_initial_floating_rect(
                        &managed,
                        target_key,
                        same_ws_parent,
                        placement_decision,
                        raw_hints,
                        should_focus,
                    )
                };
                (target_key, should_focus, floating_rect)
            };
        let preserve_obstructing = should_preserve_obstructing(
            is_modal,
            floating_rect.is_some(),
            signals,
            raw_parent.is_some(),
        );
        let size_hints =
            self.initial_wayland_size_hints(&managed, raw_hints, target_key, should_focus);

        if restored_session.is_some() || drag_placement.is_some() {
            self.sync_surface_to_output(&wl_surface, target_key.output);
        } else {
            self.enter_surface_on_focused_output(&wl_surface);
        }
        self.windows.insert(id, managed);
        self.surface_to_window.insert(wl_id.clone(), id);
        let _ = self.sync_window_toplevel_tag(id, &wl_surface);
        self.record_window_placement(id, placement_source, placement_rule_id);
        if restored_session.is_none()
            && drag_placement.is_none()
            && let InitialPlacement::Float { centered, .. } = placement_decision
        {
            self.window_placement_centered.insert(id, centered);
        }
        info!(
            ?id,
            floating = floating_rect.is_some(),
            output = ?target_key.output,
            workspace = target_key.index,
            "new xdg_toplevel"
        );
        // Emit restored strictly before WindowAddedWithPlacement/mode actions can trigger configure.
        if let Some(ref restored) = restored_session
            && let Some(ref tl_session) = restored.toplevel_session
            && tl_session.is_alive()
        {
            tl_session.restored();
        }
        let prev_suppress_configure = restored_session.as_ref().map(|_| {
            let prev = self.suppress_initial_configure_for;
            self.suppress_initial_configure_for = Some(id);
            prev
        });
        let apply_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let placement_action = InitialWindowPlacement {
                output: target_key.output,
                workspace: target_key.index,
                floating_rect,
                app_id: app_id.clone(),
                title: title.clone(),
                size_hints,
                modal_parent: is_modal.then_some(raw_parent).flatten(),
                preserve_obstructing,
                focus: should_focus,
            };
            self.dispatch(Action::WindowAddedWithPlacement {
                id,
                placement: placement_action,
            });

            let pending = if target_key == initial_key {
                self.build_pending_placement(pre)
            } else {
                PendingToplevelPlacement {
                    initial_workspace: target_key.index,
                    client_maximize: false,
                    prev_focus: None,
                    exited_fullscreen: Vec::new(),
                    prev_last_fullscreen_focus: None,
                    exited_maximized: Vec::new(),
                    prev_last_maximized_focus: None,
                }
            };
            self.pending_toplevel_placement.insert(id, pending);
            self.foreign_toplevels.register::<Self>(
                &mut self.foreign_toplevel_list,
                id,
                title,
                app_id,
            );
            self.sync_window_output_membership(id);
            self.capture_wayland_window_pidfd(id);
            self.thaw_frozen_unit_for_new_wayland_window(id);
            self.finalize_registered_toplevel_modal_state(id, has_parent, is_modal, should_focus);
            self.reconcile_existing_children_of_parent(&wl_id);

            if let Some(restored) = restored_session {
                self.apply_restored_session_state(id, &restored.state);
                self.bind_session_window(&wl_id, id);
                if let Some(prev) = prev_suppress_configure {
                    self.suppress_initial_configure_for = prev;
                }
                let _ = self.core.prepare_placement_configure(id);
                self.sync_window_configure_from_core(id);
            } else {
                self.apply_initial_wayland_state_requests(
                    id,
                    requested_maximized,
                    requested_fullscreen,
                );
                self.bind_session_window(&wl_id, id);
                self.record_session_state_for_window(id);
            }
        }));
        if let Err(payload) = apply_result {
            if let Some(prev) = prev_suppress_configure {
                self.suppress_initial_configure_for = prev;
            }
            std::panic::resume_unwind(payload);
        }
        self.on_toplevel_drag_surface_registered(&wl_id, id);
        id
    }

    pub(crate) fn has_live_wayland_toplevel_role(&self, wl_id: &ObjectId) -> bool {
        self.surface_to_window.contains_key(wl_id)
            || self.unmapped_wayland_toplevels.contains_key(wl_id)
    }

    fn apply_initial_wayland_state_requests(
        &mut self,
        id: WindowId,
        requested_maximized: Option<bool>,
        requested_fullscreen: Option<bool>,
    ) {
        if requested_maximized == Some(true) {
            self.apply_wayland_client_maximize(id, true);
        }
        if requested_fullscreen == Some(true) {
            self.dispatch(Action::SetFullscreen {
                id,
                fullscreen: true,
            });
        }
        if requested_maximized.is_some() || requested_fullscreen.is_some() {
            self.configure_xdg_placement(id, false);
        }
    }

    fn dismiss_popups_for_window(&mut self, id: WindowId) {
        let Some(ManagedWindow::Wayland(toplevel)) = self.windows.get(&id).cloned() else {
            return;
        };
        let root = toplevel.wl_surface();
        let popups: Vec<_> = PopupManager::popups_for_surface(root)
            .map(|(popup, _)| popup)
            .collect();
        if popups.is_empty() {
            return;
        }
        for popup in popups {
            let _ = PopupManager::dismiss_popup(root, &popup);
        }
        self.popups.cleanup();
    }

    fn cleanup_unmanaged_window_pidfd(&mut self, id: WindowId) {
        let Some((pid, _)) = self.wayland_window_pidfds.remove(&id) else {
            return;
        };
        if !self
            .wayland_window_pidfds
            .values()
            .any(|(other_pid, _)| *other_pid == pid)
        {
            self.stash.invalidate_pid_cache(pid);
        }
    }

    pub(super) fn unmanage_wayland_toplevel(
        &mut self,
        wl_id: &ObjectId,
        reason: &str,
    ) -> Option<ToplevelSurface> {
        self.prune_touch_points_for_surface(wl_id);
        self.on_shortcuts_inhibit_surface_gone(wl_id);
        let id = self.surface_to_window.get(wl_id).copied()?;
        self.on_session_window_unmanaged(id);
        if self.pointer.current_focus().is_some_and(|focus| {
            focus
                .wl_surface()
                .is_some_and(|wl| self.window_id_for_surface(&wl) == Some(id))
        }) {
            self.deactivate_pointer_constraint();
        }
        self.dismiss_popups_for_window(id);
        let _ = self.clear_stash_resume_failure(id);
        let _ = self.stash.resume_window(id);
        self.recent_overview_close_requests.remove(&id);
        self.cleanup_unmanaged_window_pidfd(id);

        let was_focused = self.core.focused_window() == Some(id);
        let was_modal = self.modal_windows.remove(&id);
        let modal_parent = was_modal.then(|| self.modal_parent_window(id)).flatten();
        self.headless_modal_parents.remove(&id);
        self.headless_modal_parents.retain(|_, p| *p != id);
        // Snapshot direct transient children BEFORE removing `id` so surviving dialogs refresh.
        let transient_children = self.transient_children_of(id);
        self.pending_toplevel_placement.remove(&id);
        self.pending_compositor_resize_serial.remove(&id);
        self.pending_resize_anchors.remove(&id);
        self.surface_to_window.remove(wl_id);
        let removed_window = self.windows.remove(&id);
        if was_modal || self.has_elevated_dialogs() {
            self.sync_core_modal_parents();
        }
        self.foreign_toplevels
            .remove(&mut self.foreign_toplevel_list, id);
        info!(?id, "{reason}");
        if was_modal {
            self.restore_focus_after_modal(modal_parent, was_focused);
        }
        self.dispatch(Action::WindowRemoved { id });
        self.toplevel_icon.remove_window(id);
        self.toplevel_tag.remove_window(id);
        self.clear_window_placement(id);
        self.hdr_store.remove_window_state(id);
        for child_id in transient_children {
            self.notify_window_hdr_changed(child_id);
        }
        match removed_window {
            Some(ManagedWindow::Wayland(toplevel)) => Some(toplevel),
            _ => None,
        }
    }

    pub(super) fn unmap_wayland_toplevel(&mut self, surface: &WlSurface) {
        self.on_toplevel_drag_surface_gone(&surface.id());
        let Some(toplevel) =
            self.unmanage_wayland_toplevel(&surface.id(), "xdg_toplevel unmapped via null buffer")
        else {
            return;
        };
        toplevel.with_pending_state(|pending| {
            pending.size = None;
            pending.states.unset(xdg_toplevel::State::Activated);
            pending.states.unset(xdg_toplevel::State::Suspended);
            set_xdg_modes(&mut pending.states, false, false, false);
        });
        toplevel.reset_initial_configure_sent();
        self.leave_surface_tree_all_outputs(surface);
        self.unmapped_wayland_toplevels.insert(
            surface.id(),
            UnmappedWaylandToplevel {
                surface: toplevel,
                requested_minimized: false,
                requested_maximized: None,
                requested_fullscreen: None,
                awaiting_initial_commit: false,
            },
        );
    }
}
