// SPDX-License-Identifier: MIT

use kylver_core::{Action, Rect, WindowPose};
use kylver_protocol::{
    ipc::{SceneTarget, broker::scene::PanelRouting},
    wayland::server::kylver_shell_manager_v1::PanelRole,
};
use smithay::{
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    wayland::seat::WaylandFocus,
};

use super::KylverState;
use crate::{focus::FocusTarget, shell_protocol::ShellPanelRecord};

pub(super) fn scaled_outer_rect(pose: &WindowPose) -> Rect {
    let width = (pose.rect.width * pose.scale).max(0.0);
    let height = (pose.rect.height * pose.scale).max(0.0);
    let x = pose.rect.x + (pose.rect.width - width) * pose.anchor.x;
    let y = pose.rect.y + (pose.rect.height - height) * pose.anchor.y;
    Rect::new(x, y, width, height)
}

pub(crate) fn logical_bounds(pose: &WindowPose) -> [i32; 4] {
    let rect = scaled_outer_rect(pose);
    [
        rect.x.round() as i32,
        rect.y.round() as i32,
        rect.width.round() as i32,
        rect.height.round() as i32,
    ]
}

impl KylverState {
    pub(crate) fn bump_structure(&mut self) {
        self.structural_revision = self.structural_revision.saturating_add(1);
    }

    pub(super) fn track_structural_action(&mut self, action: &Action) {
        // Invalidate conservatively before a layout plugin or reducer can change the scene.
        match action {
            Action::Audio(_)
            | Action::Brightness(_)
            | Action::Media(_)
            | Action::Notifications(_)
            | Action::WindowMetadataChanged { .. }
            | Action::SetUrgent { .. }
            | Action::WindowSuspendStateChanged { .. }
            | Action::CycleKeyboardLayout { .. }
            | Action::SetKeyboardLayoutIndex(_)
            | Action::SetPowerSessionActive(_)
            | Action::SetLidPolicy(_)
            | Action::ClearLogindLidAuthority
            | Action::PowerSleepResume
            | Action::PowerUserInput(_)
            | Action::AdvanceSuspendBarrier { .. }
            | Action::Spawn { .. }
            | Action::NextWallpaper => {}
            Action::FocusWindow { id } if Some(*id) == self.core.focused_window() => {}
            _ => self.bump_structure(),
        }
    }

    fn layer_scene_target_for_surface(&self, surface: &WlSurface) -> Option<SceneTarget> {
        let root = self.resolve_surface_root(surface)?;
        let record = self.layer_shell.record_for_surface(&root.id())?;
        let visible = record.is_visible(self.core.has_fullscreen_on_output(record.output_id));
        visible.then(|| SceneTarget::LayerSurface {
            namespace: record.namespace.clone(),
        })
    }

    fn seat_target(&self, target: FocusTarget) -> Option<SceneTarget> {
        match target {
            FocusTarget::LockSurface(_) => Some(SceneTarget::Protected),
            FocusTarget::ShellPanel(surface) => {
                let panel = self.shell.panel_for_surface(&surface)?;
                (panel.visible && !panel.protection.blocked()).then(|| SceneTarget::Panel {
                    panel_id: panel.panel_key.clone(),
                })
            }
            FocusTarget::LayerSurface(surface) => self.layer_scene_target_for_surface(&surface),
            FocusTarget::Wayland(surface) => {
                if let Some(layer_target) = self.layer_scene_target_for_surface(&surface) {
                    return Some(layer_target);
                }
                if self
                    .resolve_surface_root(&surface)
                    .is_some_and(|root| self.layer_shell.contains_root(&root.id()))
                {
                    return None;
                }
                self.window_id_for_surface(&surface)
                    .map(|id| SceneTarget::Window { window_id: id.0 })
            }
            _ => self
                .window_id_for_surface(target.wl_surface()?.as_ref())
                .map(|id| SceneTarget::Window { window_id: id.0 }),
        }
    }

    fn overview_owns_keyboard(&self) -> bool {
        self.core.is_overview_active() && !self.shell.is_capture_overlay_visible()
    }

    fn pointer_recipient(&self) -> Option<FocusTarget> {
        if self.core.is_overview_active() {
            self.surface_under_pointer().map(|(target, _)| target)
        } else {
            self.pointer.current_focus()
        }
    }

    fn top_shell_modal(&self) -> Option<&ShellPanelRecord> {
        self.shell
            .visible_panels_front_to_back()
            .into_iter()
            .find(|p| p.role == PanelRole::Modal)
    }

    fn panel_is_routable(&self, panel: &ShellPanelRecord) -> bool {
        !self.capture_blocked() && panel.visible && !panel.protection.blocked()
    }

    pub(crate) fn panel_routing(&self, panel: &ShellPanelRecord) -> Option<PanelRouting> {
        if !self.panel_is_routable(panel) {
            return None;
        }
        let owns = |target| matches!(target, Some(FocusTarget::ShellPanel(surface)) if surface == panel.surface);
        Some(PanelRouting {
            keyboard_owner: !self.overview_owns_keyboard() && owns(self.keyboard.current_focus()),
            pointer_target: owns(self.pointer_recipient()),
            blocking_modal: panel.role == PanelRole::Modal
                && self
                    .top_shell_modal()
                    .is_some_and(|modal| modal.id == panel.id),
        })
    }

    pub(crate) fn keyboard_owner(&self) -> Option<SceneTarget> {
        if self.capture_blocked() {
            return None;
        }
        if self.overview_owns_keyboard() {
            return Some(SceneTarget::Overview);
        }
        self.seat_target(self.keyboard.current_focus()?)
    }

    pub(crate) fn pointer_target(&self) -> Option<SceneTarget> {
        if self.capture_blocked() {
            return None;
        }
        self.pointer_recipient()
            .and_then(|target| self.seat_target(target))
            .or_else(|| {
                self.core
                    .is_overview_active()
                    .then_some(SceneTarget::Overview)
            })
    }

    pub(crate) fn blocking_modal(&self) -> Option<SceneTarget> {
        if self.capture_blocked() {
            return Some(SceneTarget::Protected);
        }
        if let Some(panel) = self.top_shell_modal() {
            return Some(SceneTarget::Panel {
                panel_id: panel.panel_key.clone(),
            });
        }
        if let Some(FocusTarget::LayerSurface(surface)) = self.exclusive_keyboard_target()
            && let Some(record) = self.layer_shell.record_for_surface(&surface.id())
        {
            return Some(SceneTarget::LayerSurface {
                namespace: record.namespace.clone(),
            });
        }
        let focused = self.core.focused_window()?;
        let modal = self
            .topmost_modal_descendant(focused)
            .or_else(|| self.modal_windows.contains(&focused).then_some(focused))?;
        Some(SceneTarget::Window { window_id: modal.0 })
    }
}
