// SPDX-License-Identifier: MIT

#[cfg(test)]
use kylver_core::OutputId;
use kylver_core::{Rect, WindowId};
use kylver_protocol::ipc::{
    SceneTarget,
    broker::scene::{InspectWindow, WindowScene},
};
use smithay::{
    reexports::wayland_server::{Resource, backend::ObjectId, protocol::wl_surface::WlSurface},
    xwayland::{X11Surface, xwm::XwmId},
};

use super::{
    KylverState,
    scene::{logical_bounds, scaled_outer_rect},
    surface_content_commit_seq,
    surface_outputs::rects_overlap,
};
use crate::xwayland::ManagedWindow;

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowKind {
    Native,
    Xwayland,
}

#[derive(PartialEq)]
enum Toplevel {
    Native(ObjectId),
    Xwayland {
        xwm: XwmId,
        xid: u32,
        frame: u32,
        serial: Option<u64>,
    },
}

#[derive(PartialEq)]
struct WindowBinding {
    surface: ObjectId,
    toplevel: Toplevel,
    focus_epoch: u64,
}

#[cfg(test)]
#[derive(PartialEq)]
pub(crate) struct FocusedWindow {
    pub(crate) id: WindowId,
    output: OutputId,
    binding: WindowBinding,
}

#[cfg(test)]
impl FocusedWindow {
    pub(crate) fn kind(&self) -> WindowKind {
        match self.binding.toplevel {
            Toplevel::Native(_) => WindowKind::Native,
            Toplevel::Xwayland { .. } => WindowKind::Xwayland,
        }
    }

    pub(crate) fn current(&self, state: &KylverState) -> bool {
        state
            .focused_inspection_window(self.output, self.kind())
            .as_ref()
            == Some(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WindowGeometryDetail {
    pub(crate) decoration_insets: [i32; 4],
    pub(crate) content_bounds_logical: [i32; 4],
    pub(crate) modal_parent: Option<u64>,
    pub(crate) blocking_modal_id: Option<u64>,
}

#[derive(PartialEq)]
pub(crate) struct WindowProjection {
    pub(crate) scene: WindowScene,
    pub(crate) detail: WindowGeometryDetail,
    binding: WindowBinding,
    pub(crate) content_sequence: u64,
    pub(crate) shell_generation: u64,
}

impl KylverState {
    fn xwayland_toplevel(
        &self,
        id: WindowId,
        window: &X11Surface,
        surface: &WlSurface,
    ) -> Option<Toplevel> {
        let xwm = self.xwm.as_ref()?.id();
        let xid = window.window_id();
        if !window.alive()
            || window.is_override_redirect()
            || window.xwm_id() != Some(xwm)
            || self.x11_to_window.get(&xid) != Some(&id)
            || self.xwayland_client.as_ref()?.id() != surface.client()?.id()
            || self.core.focused_window() != Some(id)
            || self.core.is_overview_active()
        {
            return None;
        }
        Some(Toplevel::Xwayland {
            xwm,
            xid,
            frame: window.mapped_window_id()?,
            serial: window.wl_surface_serial(),
        })
    }

    fn window_binding(&self, id: WindowId) -> Option<(WindowBinding, WlSurface)> {
        let managed = self.windows.get(&id)?;
        let surface = managed.wl_surface()?;
        if !surface.is_alive()
            || self.surface_to_window.get(&surface.id()) != Some(&id)
            || self.shell.is_shell_client(&surface.client()?)
        {
            return None;
        }
        let toplevel = match managed {
            ManagedWindow::Wayland(window) if window.alive() => {
                Toplevel::Native(window.xdg_toplevel().id())
            }
            ManagedWindow::Wayland(_) => return None,
            ManagedWindow::X11(window) => self.xwayland_toplevel(id, window, &surface)?,
        };
        let binding = WindowBinding {
            surface: surface.id(),
            toplevel,
            focus_epoch: self.focus_epoch,
        };
        Some((binding, surface))
    }

    fn visible_window_bounds(&self, id: WindowId, output: Rect) -> Option<[i32; 4]> {
        let pose = self.visual_pose(id)?;
        if pose.hidden || pose.opacity <= 0.01 || pose.rotation != 0.0 {
            return None;
        }
        let bounds @ [x, y, width, height] = logical_bounds(&pose);
        let rect = Rect::new(x as f32, y as f32, width as f32, height as f32);
        (width > 0 && height > 0 && rects_overlap(rect, output)).then_some(bounds)
    }

    #[cfg(test)]
    pub(crate) fn focused_inspection_window(
        &self,
        output: OutputId,
        kind: WindowKind,
    ) -> Option<FocusedWindow> {
        let id = self.core.focused_window()?;
        if self.core.is_locked()
            || self.core.is_overview_active()
            || self.pending_dpms_apply.is_some()
            || self.core.output_for_window(id)? != output
            || !self.core.is_window_visible(id)
        {
            return None;
        }
        let (binding, _) = self.window_binding(id)?;
        self.visible_window_bounds(id, self.outputs.get(output)?.logical_rect)?;
        let target = FocusedWindow {
            id,
            output,
            binding,
        };
        (target.kind() == kind).then_some(target)
    }

    pub(crate) fn has_pending_dpms_apply(&self) -> bool {
        self.pending_dpms_apply.is_some()
    }

    pub(super) fn window_content_geometry(
        &self,
        id: WindowId,
        pose: &kylver_core::WindowPose,
    ) -> ([i32; 4], [i32; 4]) {
        let insets = crate::ssd_input::window_content_insets(
            self,
            id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let content = insets.content_rect(scaled_outer_rect(pose));
        (
            [
                insets.top.max(0.0).round() as i32,
                insets.right.max(0.0).round() as i32,
                insets.bottom.max(0.0).round() as i32,
                insets.left.max(0.0).round() as i32,
            ],
            [
                content.x.round() as i32,
                content.y.round() as i32,
                content.width.max(0.0).round() as i32,
                content.height.max(0.0).round() as i32,
            ],
        )
    }

    pub(crate) fn window_scene(&self, scope: InspectWindow) -> Option<WindowProjection> {
        let id = WindowId(scope.window);
        if !self.shell.supports_protection()
            || self.capture_blocked()
            || !self.core.is_dpms_on()
            || self.pending_dpms_apply.is_some()
            || !self.core.is_window_visible(id)
        {
            return None;
        }
        let (binding, surface) = self.window_binding(id)?;
        let output_id = self.core.output_for_window(id)?;
        let output = self.outputs.get(output_id)?;
        if !output.is_independent() || output.pending_change.is_some() || output.info.scale_120 == 0
        {
            return None;
        }
        let bounds_logical = self.visible_window_bounds(id, output.logical_rect)?;
        let pose = self.visual_pose(id)?;
        let (decoration_insets, content_bounds_logical) = self.window_content_geometry(id, &pose);
        let detail = WindowGeometryDetail {
            decoration_insets,
            content_bounds_logical,
            modal_parent: self
                .modal_windows
                .contains(&id)
                .then(|| self.modal_parent_window(id))
                .flatten()
                .map(|parent| parent.0),
            blocking_modal_id: self.topmost_modal_descendant(id).map(|modal| modal.0),
        };
        let target = Some(SceneTarget::Window { window_id: id.0 });
        let scene = WindowScene {
            scope,
            structural_revision: self.structural_revision,
            output_id: u64::from(output_id.0),
            output_epoch: u64::from(self.output_management.serial()),
            bounds_logical,
            scale_120: output.info.scale_120,
            focused: self.core.focused_window() == Some(id),
            keyboard_owner: self.keyboard_owner() == target,
            pointer_target: self.pointer_target() == target,
            blocking_modal: self.blocking_modal() == target,
        };
        Some(WindowProjection {
            scene,
            detail,
            binding,
            content_sequence: surface_content_commit_seq(&surface),
            shell_generation: self.shell.manager_connect_seq(),
        })
    }
}

#[cfg(test)]
impl WindowProjection {
    pub(crate) fn dummy_for_test(scope: InspectWindow) -> Self {
        Self {
            scene: WindowScene {
                scope,
                structural_revision: 0,
                output_id: 1,
                output_epoch: 0,
                bounds_logical: [0, 0, 100, 100],
                scale_120: 120,
                focused: true,
                keyboard_owner: false,
                pointer_target: false,
                blocking_modal: false,
            },
            detail: WindowGeometryDetail {
                decoration_insets: [0; 4],
                content_bounds_logical: [0, 0, 100, 100],
                modal_parent: None,
                blocking_modal_id: None,
            },
            binding: WindowBinding {
                surface: ObjectId::null(),
                toplevel: Toplevel::Native(ObjectId::null()),
                focus_epoch: 0,
            },
            content_sequence: 0,
            shell_generation: 0,
        }
    }
}
