// SPDX-License-Identifier: MIT

use kylver_core::{OutputId, Rect, WindowId};
use kylver_protocol::ipc::{
    SceneTarget,
    broker::scene::{InspectWindow, WindowScene},
};
use smithay::{
    reexports::wayland_server::{Resource, backend::ObjectId},
    wayland::shell::xdg::ToplevelSurface,
};

use super::{
    KylverState, scene::logical_bounds, surface_content_commit_seq, surface_outputs::rects_overlap,
};
use crate::xwayland::ManagedWindow;

#[derive(PartialEq)]
pub(crate) struct FocusedWindow {
    pub(crate) id: WindowId,
    output: OutputId,
    surface: ObjectId,
    toplevel: ObjectId,
    epoch: u64,
}

impl FocusedWindow {
    pub(crate) fn current(&self, state: &KylverState) -> bool {
        state.focused_native_window(self.output).as_ref() == Some(self)
    }
}

#[derive(PartialEq)]
pub(crate) struct WindowProjection {
    pub(crate) scene: WindowScene,
    surface: ObjectId,
    toplevel: ObjectId,
    content_sequence: u64,
    pub(crate) shell_generation: u64,
}

impl KylverState {
    fn inspectable_toplevel(&self, id: WindowId) -> Option<&ToplevelSurface> {
        let ManagedWindow::Wayland(toplevel) = self.windows.get(&id)? else {
            return None;
        };
        let surface = toplevel.wl_surface();
        if !toplevel.alive()
            || self.surface_to_window.get(&surface.id()) != Some(&id)
            || self.shell.is_shell_client(&surface.client()?)
        {
            return None;
        }
        Some(toplevel)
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

    pub(crate) fn focused_native_window(&self, output: OutputId) -> Option<FocusedWindow> {
        let id = self.core.focused_window()?;
        if self.core.is_locked()
            || self.core.is_overview_active()
            || self.pending_dpms_apply.is_some()
            || self.core.output_for_window(id)? != output
            || !self.core.is_window_visible(id)
        {
            return None;
        }
        let toplevel = self.inspectable_toplevel(id)?;
        self.visible_window_bounds(id, self.outputs.get(output)?.logical_rect)?;
        Some(FocusedWindow {
            id,
            output,
            surface: toplevel.wl_surface().id(),
            toplevel: toplevel.xdg_toplevel().id(),
            epoch: self.broker_badge.focus_epoch,
        })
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
        let toplevel = self.inspectable_toplevel(id)?;
        let output_id = self.core.output_for_window(id)?;
        let output = self.outputs.get(output_id)?;
        if !output.is_independent() || output.pending_change.is_some() || output.info.scale_120 == 0
        {
            return None;
        }
        let target = Some(SceneTarget::Window { window_id: id.0 });
        let scene = WindowScene {
            scope,
            structural_revision: self.structural_revision,
            output_id: u64::from(output_id.0),
            output_epoch: u64::from(self.output_management.serial()),
            bounds_logical: self.visible_window_bounds(id, output.logical_rect)?,
            scale_120: output.info.scale_120,
            focused: self.core.focused_window() == Some(id),
            keyboard_owner: self.keyboard_owner() == target,
            pointer_target: self.pointer_target() == target,
            blocking_modal: self.blocking_modal() == target,
        };
        Some(WindowProjection {
            scene,
            surface: toplevel.wl_surface().id(),
            toplevel: toplevel.xdg_toplevel().id(),
            content_sequence: surface_content_commit_seq(toplevel.wl_surface()),
            shell_generation: self.shell.manager_connect_seq(),
        })
    }
}
