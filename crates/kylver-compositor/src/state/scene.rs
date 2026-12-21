// SPDX-License-Identifier: MIT

use kylver_core::{Action, WindowPose};
use kylver_protocol::{ipc::SceneTarget, wayland::server::kylver_shell_manager_v1::PanelRole};
use smithay::wayland::seat::WaylandFocus;

use super::KylverState;
use crate::focus::FocusTarget;

pub(super) fn logical_bounds(pose: &WindowPose) -> [i32; 4] {
    let width = (pose.rect.width * pose.scale).max(0.0);
    let height = (pose.rect.height * pose.scale).max(0.0);
    let x = pose.rect.x + (pose.rect.width - width) * pose.anchor.x;
    let y = pose.rect.y + (pose.rect.height - height) * pose.anchor.y;
    [
        x.round() as i32,
        y.round() as i32,
        width.round() as i32,
        height.round() as i32,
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
            | Action::Spawn { .. }
            | Action::NextWallpaper => {}
            Action::FocusWindow { id } if Some(*id) == self.core.focused_window() => {}
            _ => self.bump_structure(),
        }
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
            _ => self
                .window_id_for_surface(target.wl_surface()?.as_ref())
                .map(|id| SceneTarget::Window { window_id: id.0 }),
        }
    }

    pub(super) fn keyboard_owner(&self) -> Option<SceneTarget> {
        if self.capture_blocked() {
            return None;
        }
        if self.core.is_overview_active() && !self.shell.is_capture_overlay_visible() {
            return Some(SceneTarget::Overview);
        }
        self.seat_target(self.keyboard.current_focus()?)
    }

    pub(super) fn pointer_target(&self) -> Option<SceneTarget> {
        if self.capture_blocked() {
            return None;
        }
        if self.core.is_overview_active() {
            return Some(
                self.surface_under_pointer()
                    .and_then(|(target, _)| self.seat_target(target))
                    .unwrap_or(SceneTarget::Overview),
            );
        }
        self.seat_target(self.pointer.current_focus()?)
    }

    pub(super) fn blocking_modal(&self) -> Option<SceneTarget> {
        if self.capture_blocked() {
            return Some(SceneTarget::Protected);
        }
        if let Some(panel) = self
            .shell
            .visible_panels_front_to_back()
            .into_iter()
            .find(|p| p.role == PanelRole::Modal)
        {
            return Some(SceneTarget::Panel {
                panel_id: panel.panel_key.clone(),
            });
        }
        let focused = self.core.focused_window()?;
        let modal = self
            .topmost_modal_descendant(focused)
            .or_else(|| self.modal_windows.contains(&focused).then_some(focused))?;
        Some(SceneTarget::Window { window_id: modal.0 })
    }
}
