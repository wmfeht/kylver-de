//! Wayland `xdg_toplevel` lifecycle (register, unmanage, null-buffer unmap), surface-root
//! resolution, and window focus/usable-rect helpers on [`KylverState`].

use kylver_core::{Action, Rect, StashSuspendState, WindowId};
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
    KylverState, PendingToplevelPlacement, UnmappedWaylandToplevel, managed_window_metadata,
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

/// Client-initiated maximize is granted for a floating window or a floating workspace.
///
/// Tiled windows on a tiling layout keep their slot. User actions (`SetMaximized`,
/// `ToggleMaximize`) do not consult this predicate.
#[must_use]
pub(crate) const fn client_maximize_granted(
    window_floating: bool,
    workspace_floating: bool,
) -> bool {
    window_floating || workspace_floating
}

impl KylverState {
    /// Maximum parent-chain traversal depth when resolving a surface's root across alternating
    /// `wl_subsurface` and `xdg_popup` ancestors.
    const MAX_SURFACE_PARENT_DEPTH: usize = 64;

    /// Whether a mapped window should accept a client `xdg_toplevel.set_maximized` or X11
    /// maximize request. Unset requests are always applied by the caller.
    pub(crate) fn honors_client_maximize(&self, id: WindowId) -> bool {
        let Some(win) = self.core.window(id) else {
            return false;
        };
        client_maximize_granted(
            win.floating,
            self.core.is_workspace_floating_layout(win.workspace),
        )
    }

    /// Whether an unmapped toplevel's `set_maximized` should be stored and advertised.
    ///
    /// Modals float on every layout. Other toplevels follow their parent's workspace when one
    /// is mapped, otherwise the active workspace.
    pub(crate) fn unmapped_client_maximize_honored(&self, surface: &ToplevelSurface) -> bool {
        if is_surface_modal(surface.wl_surface()) {
            return true;
        }
        self.core
            .is_workspace_floating_layout(self.unmapped_toplevel_workspace(surface))
    }

    fn unmapped_toplevel_workspace(&self, surface: &ToplevelSurface) -> u32 {
        surface
            .parent()
            .as_ref()
            .and_then(|parent| self.workspace_of_wl_surface(parent))
            .unwrap_or_else(|| self.core.active_workspace())
    }

    fn workspace_of_wl_surface(&self, surface: &WlSurface) -> Option<u32> {
        self.surface_to_window
            .get(&surface.id())
            .copied()
            .and_then(|id| self.core.window(id).map(|win| win.workspace))
    }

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

    /// Walks alternating `wl_subsurface` parents and `xdg_popup` roots up to
    /// [`Self::MAX_SURFACE_PARENT_DEPTH`] steps, returning `None` if the parent chain exceeds the
    /// safety bound.
    #[must_use]
    pub(super) fn resolve_surface_root(&self, surface: &WlSurface) -> Option<WlSurface> {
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

    /// Resolves the managed [`WindowId`] owning `surface`, walking subsurface parents and
    /// `xdg_popup` chains up to [`Self::MAX_SURFACE_PARENT_DEPTH`] steps.
    #[must_use]
    pub(super) fn window_id_for_surface(&self, surface: &WlSurface) -> Option<WindowId> {
        let root = self.resolve_surface_root(surface)?;
        self.surface_to_window.get(&root.id()).copied()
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
        let downgraded = self.stash.thaw_unit_if_frozen(&unit);
        for win_id in downgraded {
            self.mirror_window_suspend_state(win_id, StashSuspendState::WaylandSuspended);
        }
    }

    fn finalize_registered_toplevel_modal_state(
        &mut self,
        id: WindowId,
        toplevel_handle: &ToplevelSurface,
        is_modal: bool,
    ) {
        if !is_modal {
            if !self.modal_windows.is_empty() {
                self.sync_core_modal_parents();
            }
            if toplevel_handle.parent().is_some()
                && !self.maybe_rescue_overview_close_modal_for_child(id)
            {
                let _ = self.relocate_unmapped_child_to_parent_workspace(id);
            }
            return;
        }
        let was_focused = self.core.focused_window() == Some(id);
        self.modal_windows.insert(id);
        self.sync_core_modal_parents();
        if self.maybe_rescue_overview_close_modal_for_child(id) {
            return;
        }
        if !self.relocate_unmapped_child_to_parent_workspace(id) {
            let restored_maximized = was_focused && self.restore_pending_maximized_for_modal(id);
            self.apply_modal_presentation_with_focus_hint(id, toplevel_handle, restored_maximized);
        }
    }

    /// Registers a native Wayland `xdg_toplevel` as a managed window in `core`, `self.windows`,
    /// `self.surface_to_window`, and `self.foreign_toplevels`.
    ///
    /// Shared by `XdgShellHandler::new_toplevel` and the null-buffer remap path so remapped
    /// toplevels preserve their `title`, `app_id`, `parent`, `min_size`/`max_size`, modal state,
    /// and any pre-remap maximize/fullscreen requests.
    pub(super) fn register_wayland_toplevel(
        &mut self,
        surface: ToplevelSurface,
        requested_maximized: Option<bool>,
        requested_fullscreen: Option<bool>,
    ) -> WindowId {
        let id = self.core.allocate_window_id();
        let wl_surface = surface.wl_surface().clone();
        let wl_id = wl_surface.id();
        let toplevel_handle = surface.clone();
        let is_modal = is_surface_modal(&wl_surface);
        let pre = self.capture_pre_add_workspace_snapshot();

        self.enter_surface_on_focused_output(&wl_surface);
        self.windows.insert(id, ManagedWindow::Wayland(surface));
        self.surface_to_window.insert(wl_id, id);
        let (app_id, title) = self
            .windows
            .get(&id)
            .map(managed_window_metadata)
            .unwrap_or_default();
        info!(?id, "new xdg_toplevel");
        self.dispatch(Action::WindowAdded { id });

        let placement = self.build_pending_placement(pre);
        self.pending_toplevel_placement.insert(id, placement);
        self.foreign_toplevels
            .register::<Self>(&mut self.foreign_toplevel_list, id, title, app_id);
        self.sync_window_output_membership(id);
        let _ = self.sync_window_metadata(id);
        self.sync_window_size_hints(id);
        self.capture_wayland_window_pidfd(id);
        self.thaw_frozen_unit_for_new_wayland_window(id);
        self.finalize_registered_toplevel_modal_state(id, &toplevel_handle, is_modal);

        if requested_maximized == Some(true) && self.honors_client_maximize(id) {
            self.dispatch(Action::SetMaximized {
                id,
                maximized: true,
            });
        }
        if requested_fullscreen == Some(true) {
            self.dispatch(Action::SetFullscreen {
                id,
                fullscreen: true,
            });
        }
        id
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

    /// Removes a managed Wayland `xdg_toplevel` from `core`, `self.windows`,
    /// `self.surface_to_window`, foreign toplevel tracking, modal tracking, active popups, pointer
    /// constraints, stash state, and focus.
    ///
    /// Shared by `toplevel_destroyed` and [`Self::unmap_wayland_toplevel`]; returns the removed
    /// [`ToplevelSurface`] if `wl_id` was currently managed as a Wayland window, or `None` if it
    /// was already unmanaged.
    pub(super) fn unmanage_wayland_toplevel(
        &mut self,
        wl_id: &ObjectId,
        reason: &str,
    ) -> Option<ToplevelSurface> {
        self.prune_touch_points_for_surface(wl_id);
        let id = self.surface_to_window.get(wl_id).copied()?;
        if self.pointer.current_focus().is_some_and(|focus| {
            focus
                .wl_surface()
                .is_some_and(|wl| self.window_id_for_surface(&wl) == Some(id))
        }) {
            self.deactivate_pointer_constraint();
        }
        self.dismiss_popups_for_window(id);
        let _ = self.stash.resume_window(id);
        self.recent_overview_close_requests.remove(&id);
        self.cleanup_unmanaged_window_pidfd(id);

        let was_focused = self.core.focused_window() == Some(id);
        let was_modal = self.modal_windows.remove(&id);
        let modal_parent = was_modal.then(|| self.modal_parent_window(id)).flatten();
        self.pending_toplevel_placement.remove(&id);
        self.pending_compositor_resize_serial.remove(&id);
        self.pending_resize_anchors.remove(&id);
        self.surface_to_window.remove(wl_id);
        let removed_window = self.windows.remove(&id);
        if was_modal || !self.modal_windows.is_empty() {
            self.sync_core_modal_parents();
        }
        self.foreign_toplevels
            .remove(&mut self.foreign_toplevel_list, id);
        info!(?id, "{reason}");
        if was_modal {
            self.restore_focus_after_modal(modal_parent, was_focused);
        }
        self.dispatch(Action::WindowRemoved { id });
        match removed_window {
            Some(ManagedWindow::Wayland(toplevel)) => Some(toplevel),
            _ => None,
        }
    }

    /// Unmanages a mapped Wayland `xdg_toplevel` after a null-buffer commit
    /// (`wl_surface.attach(NULL)` + `commit`) while retaining its role object in
    /// `unmapped_wayland_toplevels` for a future `xdg-shell` remap sequence.
    pub(super) fn unmap_wayland_toplevel(&mut self, surface: &WlSurface) {
        let Some(toplevel) =
            self.unmanage_wayland_toplevel(&surface.id(), "xdg_toplevel unmapped via null buffer")
        else {
            return;
        };
        toplevel.with_pending_state(|pending| {
            pending.size = None;
            pending.states.unset(xdg_toplevel::State::Activated);
            pending.states.unset(xdg_toplevel::State::Fullscreen);
            pending.states.unset(xdg_toplevel::State::Maximized);
            pending.states.unset(xdg_toplevel::State::Suspended);
            for edge in [
                xdg_toplevel::State::TiledLeft,
                xdg_toplevel::State::TiledRight,
                xdg_toplevel::State::TiledTop,
                xdg_toplevel::State::TiledBottom,
            ] {
                pending.states.unset(edge);
            }
        });
        toplevel.reset_initial_configure_sent();
        self.leave_surface_tree_all_outputs(surface);
        self.unmapped_wayland_toplevels.insert(
            surface.id(),
            UnmappedWaylandToplevel {
                surface: toplevel,
                requested_maximized: None,
                requested_fullscreen: None,
            },
        );
    }
}
