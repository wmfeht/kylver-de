// SPDX-License-Identifier: MIT

use super::{
    AnimatedWindow, CompositorState, Motion, SpringReconciler, StepStatus, WindowId, WindowPose,
    should_snap_window,
};
use crate::{OutputId, WindowState};

/// Inputs shared by the camera and windows during a single reconciliation.
struct Frame<'a> {
    state: &'a CompositorState,
    motion: Motion,
    focused_output: OutputId,
    active_ws: u32,
    output_changed: bool,
    ws_changed: bool,
    was_overview: bool,
    animations_enabled: bool,
}

#[derive(Default)]
struct Progress {
    changed: bool,
    active: bool,
    scale_active: bool,
}

impl Progress {
    fn record(&mut self, status: StepStatus) {
        self.active |= status.any_active;
        self.scale_active |= status.scale_active;
        self.changed |= status.any_active || status.changed;
    }
}

impl SpringReconciler {
    pub(super) fn advance_frame(
        &mut self,
        state: &CompositorState,
        dt_secs: f32,
        animations_enabled: bool,
    ) -> bool {
        let motion = Motion {
            cfg: self.config,
            dt: dt_secs.clamp(0.0, 0.05),
        };
        let focused_output = state.focused_output();
        let active_ws = state.active_workspace();
        let now_overview = state.is_overview_active();
        // A slide ending this frame still invalidates the previous geometry.
        let slide_was_active = self.workspace_slide.is_some();
        let stride = self.prepare_output(state, animations_enabled);
        let output_changed = self
            .last_focused_output
            .is_some_and(|old_out| old_out != focused_output);
        if output_changed {
            self.workspace_slide = None;
        }
        let ws_changed = !output_changed
            && self
                .last_active_workspace
                .is_some_and(|old_ws| old_ws != active_ws);
        let frame = Frame {
            state,
            motion,
            focused_output,
            active_ws,
            output_changed,
            ws_changed,
            was_overview: self.last_overview_active,
            animations_enabled,
        };
        let mut progress = Progress {
            changed: output_changed
                || ws_changed
                || now_overview != self.last_overview_active
                || slide_was_active,
            ..Progress::default()
        };
        if now_overview {
            self.overview_frame(&frame, &mut progress);
        } else {
            self.desktop_frame(&frame, stride, &mut progress);
        }
        self.finish_frame(focused_output, active_ws, now_overview, progress)
    }

    fn finish_frame(
        &mut self,
        focused_output: OutputId,
        active_ws: u32,
        now_overview: bool,
        progress: Progress,
    ) -> bool {
        if progress.changed {
            self.geometry_revision = self.geometry_revision.wrapping_add(1);
        }
        self.last_focused_output = Some(focused_output);
        self.last_active_workspace = Some(active_ws);
        self.last_overview_active = now_overview;
        self.animating = progress.active;
        self.scale_animating = progress.scale_active;
        progress.active
    }

    fn prepare_output(&mut self, state: &CompositorState, animations_enabled: bool) -> f32 {
        let out_h = state.output_size().height.max(1);
        let stride = out_h as f32 + self.config.workspace_slide_gap.max(0.0);

        // Output height change mid-slide snaps cleanly to avoid stale pixel strides.
        if self.last_output_height != 0 && self.last_output_height != out_h {
            self.workspace_slide = None;
        }
        self.last_output_height = out_h;

        if !animations_enabled {
            self.workspace_slide = None;
        }
        stride
    }

    fn overview_frame(&mut self, frame: &Frame<'_>, progress: &mut Progress) {
        let state = frame.state;
        let entering = !frame.was_overview;
        let origin = state.overview().origin_workspace;
        // Capture the slide before clearing it to preserve frame-zero screen positions.
        let slide_y = if entering {
            self.slot_offset_y(origin)
        } else {
            0.0
        };
        self.workspace_slide = None;
        if entering {
            self.enter_overview(state, slide_y);
            progress.changed = true;
        } else {
            self.scroll_overview(frame, progress);
        }
        self.update_overview_windows(frame, progress);
    }

    fn update_overview_windows(&mut self, frame: &Frame<'_>, progress: &mut Progress) {
        let state = frame.state;
        let prev_window_count = self.windows.len();
        let overview_all = &state.overview().all_items;
        self.windows
            .retain(|&id, _| overview_all.contains(&id) && state.window(id).is_some());
        progress.changed |= self.windows.len() != prev_window_count;
        for &id in overview_all {
            let Some(win) = state.window(id) else {
                continue;
            };
            let target = &win.desired_pose;
            let entry = self.windows.entry(id).or_insert_with(|| {
                progress.changed = true;
                frame.spawn_overview(win)
            });
            if entry.workspace != win.workspace {
                entry.workspace = win.workspace;
                progress.changed = true;
            }
            if !frame.animations_enabled {
                progress.changed |= entry.snap(target);
            } else {
                progress.record(entry.step(target, frame.motion, true));
            }
        }
    }

    fn enter_overview(&mut self, state: &CompositorState, prev_slide_y: f32) {
        let origin_ws = state.overview().origin_workspace;
        let target_sx = state.overview().camera_x;
        let target_sy = state.overview().camera_y;
        self.overview_scroll_x.snap(target_sx);
        self.overview_scroll_y.snap(target_sy);
        // Keep only `origin_workspace` non-stashed windows so they zoom smoothly from
        // their live desktop pose; shift them into content space at `(target_sx, target_sy)`
        // (folding in any mid-slide `prev_slide_y`) so frame-0 screen position is exact.
        let focused_output = state.focused_output();
        self.windows.retain(|&id, anim| {
            state.window(id).is_some_and(|w| {
                !w.stashed && w.output == focused_output && w.workspace == origin_ws
            }) && anim.workspace == origin_ws
        });
        let shift_y = target_sy + prev_slide_y;
        if target_sx != 0.0 || shift_y != 0.0 {
            for anim in self.windows.values_mut() {
                anim.x.value += target_sx;
                anim.y.value += shift_y;
                anim.pose.rect.x += target_sx;
                anim.pose.rect.y += shift_y;
            }
        }
    }

    fn scroll_overview(&mut self, frame: &Frame<'_>, progress: &mut Progress) {
        let state = frame.state;
        let target_sx = state.overview().camera_x;
        let target_sy = state.overview().camera_y;
        if !frame.animations_enabled {
            progress.changed |= self.snap_scroll(target_sx, target_sy);
            return;
        }
        let (prev_sx, prev_sy) = self.overview_scroll_offset();
        let omega = self.config.overview_omega;
        progress.active |= frame
            .motion
            .pixels(&mut self.overview_scroll_x, target_sx, omega);
        progress.active |= frame
            .motion
            .pixels(&mut self.overview_scroll_y, target_sy, omega);
        progress.changed |= progress.active
            || self.overview_scroll_x.value != prev_sx
            || self.overview_scroll_y.value != prev_sy;
    }

    fn snap_scroll(&mut self, target_sx: f32, target_sy: f32) -> bool {
        let sx_changed = (self.overview_scroll_x.value - target_sx).abs() > 1e-5
            || self.overview_scroll_x.velocity != 0.0;
        let sy_changed = (self.overview_scroll_y.value - target_sy).abs() > 1e-5
            || self.overview_scroll_y.velocity != 0.0;
        self.overview_scroll_x.snap(target_sx);
        self.overview_scroll_y.snap(target_sy);
        sx_changed || sy_changed
    }

    fn exit_overview(&mut self) {
        // Convert tracked windows from overview content space back into screen space (preserving
        // both position and C¹ screen-space velocity) before resetting overview scroll springs so
        // closing overview mid-scroll never teleports or kinks trajectories.
        let prev_sx = self.overview_scroll_x.value;
        let prev_sy = self.overview_scroll_y.value;
        let prev_vx = self.overview_scroll_x.velocity;
        let prev_vy = self.overview_scroll_y.velocity;
        let needs_translation =
            prev_sx != 0.0 || prev_sy != 0.0 || prev_vx != 0.0 || prev_vy != 0.0;
        if needs_translation {
            for anim in self.windows.values_mut() {
                anim.x.value -= prev_sx;
                anim.y.value -= prev_sy;
                anim.x.velocity -= prev_vx;
                anim.y.velocity -= prev_vy;
                anim.pose.rect.x -= prev_sx;
                anim.pose.rect.y -= prev_sy;
            }
        }
        self.overview_scroll_x.snap(0.0);
        self.overview_scroll_y.snap(0.0);
    }

    fn desktop_frame(&mut self, frame: &Frame<'_>, stride: f32, progress: &mut Progress) {
        if frame.was_overview {
            self.exit_overview();
        }
        if frame.animations_enabled && !frame.output_changed {
            progress.active = self.advance_slide(frame.active_ws, stride, frame.motion);
        }
        progress.changed |= progress.active || self.workspace_slide.is_some();
        progress.changed |= self.prune_desktop(frame);
        self.update_desktop_windows(frame, progress);
    }

    fn update_desktop_windows(&mut self, frame: &Frame<'_>, progress: &mut Progress) {
        let state = frame.state;
        let visible_order = state.active_workspace_window_order();
        let use_overview_omega = self.is_zooming(frame, &visible_order);
        let snap_tiled = state.snap_tiled_springs();
        for &id in &visible_order {
            let Some(win) = state.window(id) else {
                continue;
            };
            let snap_now = frame.snap_desktop(id, win, snap_tiled);
            let target = &win.desired_pose;
            let entry = self.windows.entry(id).or_insert_with(|| {
                progress.changed = true;
                frame.spawn_desktop(target)
            });
            let snap_moved = frame.move_to_desktop(entry, progress);
            if snap_moved || snap_now {
                progress.changed |= entry.snap(target);
            } else {
                progress.record(entry.step(target, frame.motion, use_overview_omega));
            }
        }
    }

    fn prune_desktop(&mut self, frame: &Frame<'_>) -> bool {
        let state = frame.state;
        let focused_output = frame.focused_output;
        let active_ws = frame.active_ws;
        // Prune closed windows, stashed windows, and windows belonging to slots no longer on the
        // strip.
        let prev_window_count = self.windows.len();
        if let Some(slide) = &self.workspace_slide {
            self.windows.retain(|&id, anim| {
                state.window(id).is_some_and(|w| {
                    !w.stashed
                        && w.output == focused_output
                        && (w.workspace == active_ws
                            || (w.workspace == anim.workspace
                                && slide.slots.iter().any(|s| s.workspace == w.workspace)))
                })
            });
        } else {
            self.windows.retain(|&id, _| {
                state.window(id).is_some_and(|w| {
                    !w.stashed && w.output == focused_output && w.workspace == active_ws
                })
            });
        }
        self.windows.len() != prev_window_count
    }

    fn is_zooming(&self, frame: &Frame<'_>, visible_order: &[WindowId]) -> bool {
        let state = frame.state;
        let active_ws = frame.active_ws;
        let is_scaled = |pose: &WindowPose| {
            let (sx, sy) = pose.effective_scale();
            (sx - 1.0).abs() > 0.005 || (sy - 1.0).abs() > 0.005
        };
        visible_order.iter().any(|id| {
            state
                .window(*id)
                .is_some_and(|w| is_scaled(&w.desired_pose))
        }) || self
            .windows
            .values()
            .any(|w| w.workspace == active_ws && is_scaled(&w.pose))
    }
}

impl Frame<'_> {
    fn snap_desktop(&self, id: WindowId, win: &WindowState, snap_tiled: bool) -> bool {
        !self.animations_enabled
            || (self.was_overview && self.ws_changed)
            || should_snap_window(self.state.active_grab(), id, win.floating, snap_tiled)
    }

    fn spawn_desktop(&self, target: &WindowPose) -> AnimatedWindow {
        if self.snap_incoming() {
            AnimatedWindow::snapped(self.active_ws, target)
        } else {
            AnimatedWindow::spawn(self.active_ws, target)
        }
    }

    fn move_to_desktop(&self, entry: &mut AnimatedWindow, progress: &mut Progress) -> bool {
        if entry.workspace == self.active_ws {
            return false;
        }
        entry.workspace = self.active_ws;
        progress.changed = true;
        self.snap_incoming()
    }

    fn snap_incoming(&self) -> bool {
        self.output_changed || self.ws_changed || !self.animations_enabled
    }

    fn spawn_overview(&self, win: &WindowState) -> AnimatedWindow {
        let target = &win.desired_pose;
        if !self.animations_enabled {
            return AnimatedWindow::snapped(win.workspace, target);
        }
        let fade_in = !self.was_overview
            || win.stashed
            || win.workspace != self.state.overview().origin_workspace;
        if fade_in {
            AnimatedWindow::spawn_fade_in(win.workspace, target)
        } else {
            AnimatedWindow::spawn(win.workspace, target)
        }
    }
}
