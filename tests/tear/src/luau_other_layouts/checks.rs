// SPDX-License-Identifier: MIT

use super::grab_window_id;
use kylver_core::{CompositorState, Rect, WindowId, WindowPose, WindowState};
use kylver_luau::{
    DEFAULT_DWINDLE_LAYOUT_ID, DEFAULT_FLOATING_LAYOUT_ID, DEFAULT_MASTER_LAYOUT_ID,
};
use std::collections::BTreeSet;
use tear_host::Failure;

pub(super) fn check(state: &CompositorState) -> Result<(), Failure> {
    let active_ws = state.active_workspace();
    let active_layout = state.active_layout_id();
    check_focus(state, active_ws)?;
    check_grab(state, active_ws)?;
    let windows = Workspace::collect(state, active_layout)?;
    windows.check_layout()?;
    check_overview(state)
}

fn check_focus(state: &CompositorState, active_ws: u32) -> Result<(), Failure> {
    if let Some(fid) = state.focused_window() {
        let Some(win) = state.window(fid) else {
            return Err(Failure::assert(
                "focused-window-exists",
                format!("focused {fid:?} not in windows map"),
            ));
        };
        if win.workspace != active_ws {
            return Err(Failure::assert(
                "focused-on-active-workspace",
                format!(
                    "focused {fid:?} is on ws {}, active_ws={active_ws}",
                    win.workspace
                ),
            ));
        }
    }

    Ok(())
}

fn check_grab(state: &CompositorState, active_ws: u32) -> Result<(), Failure> {
    if let Some(grab) = state.active_grab() {
        let gid = grab_window_id(grab);
        if state.overview().active {
            return Err(Failure::assert(
                "no-grab-during-overview",
                format!("active grab on {gid:?} while overview is active"),
            ));
        }
        let Some(win) = state.window(gid) else {
            return Err(Failure::assert(
                "grabbed-window-exists",
                format!("grabbed {gid:?} missing"),
            ));
        };
        if win.workspace != active_ws {
            return Err(Failure::assert(
                "grabbed-on-active-workspace",
                format!(
                    "grabbed {gid:?} on ws {}, active_ws={active_ws}",
                    win.workspace
                ),
            ));
        }
    }

    Ok(())
}

fn rects_overlap_strict(a: Rect, b: Rect) -> bool {
    let eps = 0.5_f32;
    let x_overlap = a.x < (b.x + b.width - eps) && b.x < (a.x + a.width - eps);
    let y_overlap = a.y < (b.y + b.height - eps) && b.y < (a.y + a.height - eps);
    x_overlap && y_overlap
}

fn valid_rect(rect: Rect) -> bool {
    [rect.x, rect.y, rect.width, rect.height]
        .into_iter()
        .all(f32::is_finite)
        && rect.width >= 1.0
        && rect.height >= 1.0
}

fn valid_pose(pose: &WindowPose) -> bool {
    valid_rect(pose.rect)
        && pose.scale.is_finite()
        && pose.scale > 0.0
        && pose.opacity.is_finite()
        && (0.0..=1.0).contains(&pose.opacity)
}

struct Workspace<'a> {
    state: &'a CompositorState,
    layout: &'a str,
    windows: Vec<(WindowId, &'a WindowState)>,
}

impl<'a> Workspace<'a> {
    fn visible_tiles(&self) -> Vec<(WindowId, Rect)> {
        self.windows
            .iter()
            .filter(|(_, w)| !w.floating && !w.desired_pose.hidden)
            .map(|(id, w)| (*id, w.desired_pose.rect))
            .collect()
    }

    fn max_tiled_z(&self) -> Option<i32> {
        self.windows
            .iter()
            .filter(|(_, w)| !w.floating)
            .map(|(_, w)| w.desired_pose.z_index)
            .max()
    }

    fn obscuring_window(&self, focused: WindowId, z: i32) -> Option<(WindowId, &WindowState)> {
        self.windows
            .iter()
            .copied()
            .find(|(id, w)| *id != focused && z <= w.desired_pose.z_index)
    }

    fn collect(state: &'a CompositorState, active_layout: &'a str) -> Result<Self, Failure> {
        let active_ids = state.active_workspace_window_order();
        let mut active_ws_windows = Vec::new();
        for id in active_ids {
            let Some(win) = state.window(id) else {
                return Err(Failure::assert(
                    "active-order-window-exists",
                    format!("active_workspace_window_order contained missing {id:?}"),
                ));
            };
            active_ws_windows.push((id, win));
            let pose = &win.desired_pose;
            if !valid_pose(pose) {
                return Err(Failure::assert(
                    "pose-finite-positive",
                    format!("invalid pose for {id:?} in {active_layout}: {pose:?}"),
                ));
            }
        }
        Ok(Self {
            state,
            layout: active_layout,
            windows: active_ws_windows,
        })
    }

    fn normal_mode(&self) -> bool {
        let has_fullscreen = self.windows.iter().any(|(_, w)| w.fullscreen);
        !self.state.overview().active && self.state.active_grab().is_none() && !has_fullscreen
    }

    fn check_layout(&self) -> Result<(), Failure> {
        if !self.normal_mode() {
            return Ok(());
        }
        let tiled = self.visible_tiles();
        match self.layout {
            DEFAULT_DWINDLE_LAYOUT_ID | DEFAULT_MASTER_LAYOUT_ID => {
                self.check_tiles(&tiled)?;
                self.check_pinned()
            }
            DEFAULT_FLOATING_LAYOUT_ID => self.check_floating(),
            _ => Ok(()),
        }
    }

    fn check_tiles(&self, tiled: &[(WindowId, Rect)]) -> Result<(), Failure> {
        for (i, &tile) in tiled.iter().enumerate() {
            self.check_tile_hover(tile.0)?;
            for &other in &tiled[i + 1..] {
                self.check_pair(tile, other)?;
            }
        }
        Ok(())
    }

    fn check_tile_hover(&self, id: WindowId) -> Result<(), Failure> {
        let active_layout = self.layout;
        if let Some(tw) = self.state.window(id)
            && !tw.desired_pose.hover_focusable
        {
            return Err(Failure::assert(
                "tiling-hover-focusable",
                format!(
                    "{active_layout}: tiled {:?} must have hover_focusable=true",
                    id
                ),
            ));
        }
        Ok(())
    }

    fn check_pair(
        &self,
        (id, rect): (WindowId, Rect),
        (other_id, other_rect): (WindowId, Rect),
    ) -> Result<(), Failure> {
        let active_layout = self.layout;
        if rects_overlap_strict(rect, other_rect) {
            return Err(Failure::assert(
                "tiled-windows-non-overlapping",
                format!(
                    "{active_layout}: tiled {:?} ({:?}) overlaps {:?} ({:?}) on output {:?}",
                    id,
                    rect,
                    other_id,
                    other_rect,
                    self.state.output_size()
                ),
            ));
        }
        Ok(())
    }

    fn check_pinned(&self) -> Result<(), Failure> {
        // Pinned floating windows in tiling layouts sit strictly above all tiled windows
        // and remain hover-focusable; if focused, highest among all non-fullscreen windows.
        let max_tiled_z = self.max_tiled_z();
        for &(id, w) in self.windows.iter().filter(|(_, w)| w.floating) {
            self.check_pinned_pose(id, w, max_tiled_z)?;
            if self.state.focused_window() == Some(id) {
                self.check_topmost(id, w)?;
            }
        }
        Ok(())
    }

    fn check_pinned_pose(
        &self,
        id: WindowId,
        w: &WindowState,
        max_tiled_z: Option<i32>,
    ) -> Result<(), Failure> {
        let active_layout = self.layout;
        if !w.desired_pose.hover_focusable {
            return Err(Failure::assert(
                "tiling-pinned-floating-hover-focusable",
                format!("{active_layout}: pinned floating {id:?} must have hover_focusable=true"),
            ));
        }
        if let Some(mtz) = max_tiled_z
            && w.desired_pose.z_index <= mtz
        {
            return Err(Failure::assert(
                "tiling-pinned-floating-above-tiled",
                format!(
                    "{active_layout}: pinned floating {id:?} z={} must exceed max tiled z={mtz}",
                    w.desired_pose.z_index
                ),
            ));
        }

        Ok(())
    }

    fn check_topmost(&self, id: WindowId, w: &WindowState) -> Result<(), Failure> {
        let active_layout = self.layout;
        if let Some((oid, ow)) = self.obscuring_window(id, w.desired_pose.z_index) {
            return Err(Failure::assert(
                "tiling-focused-floating-on-top",
                format!(
                    "{active_layout}: focused pinned floating {id:?} z={} <= {oid:?} z={}",
                    w.desired_pose.z_index, ow.desired_pose.z_index
                ),
            ));
        }

        Ok(())
    }

    fn check_floating(&self) -> Result<(), Failure> {
        // In floating layout:
        // 1. No window (regular OR pinned floating) is hover-focusable.
        // 2. Z-indices are strictly unique across all active-workspace windows.
        // 3. Focused window (regular OR pinned floating) has strictly highest z_index
        //    among ALL active-workspace windows (pinned floating never overrides z-index).
        let mut seen_z = BTreeSet::new();
        for &(id, w) in &self.windows {
            if w.desired_pose.hover_focusable {
                return Err(Failure::assert(
                    "floating-no-hover-focus",
                    format!(
                        "floating layout window {id:?} (pinned={}) must have hover_focusable=false",
                        w.floating
                    ),
                ));
            }
            if !seen_z.insert(w.desired_pose.z_index) {
                return Err(Failure::assert(
                    "floating-unique-z-index",
                    format!(
                        "floating layout duplicate z_index={} on {id:?}",
                        w.desired_pose.z_index
                    ),
                ));
            }
        }
        if let Some(fid) = self.state.focused_window()
            && let Some(fwin) = self.state.window(fid)
        {
            self.check_floating_focus(fid, fwin)?;
        }
        Ok(())
    }

    fn check_floating_focus(&self, fid: WindowId, fwin: &WindowState) -> Result<(), Failure> {
        let fz = fwin.desired_pose.z_index;
        if let Some((id, owin)) = self.obscuring_window(fid, fz) {
            return Err(Failure::assert(
                "floating-focused-on-top",
                format!(
                    "focused {fid:?} (pinned={}) z={fz} <= unfocused {id:?} (pinned={}) z={}",
                    fwin.floating, owin.floating, owin.desired_pose.z_index
                ),
            ));
        }

        Ok(())
    }
}

fn check_overview(state: &CompositorState) -> Result<(), Failure> {
    // Overview invariants (global multi-workspace + Stash)
    if state.overview().active {
        let ov = state.overview();
        for &id in &ov.items {
            if state.window(id).is_none() {
                return Err(Failure::assert(
                    "overview-items-exist",
                    format!("overview item {id:?} missing from state"),
                ));
            }
        }
        if let Some(sel) = ov.selected
            && !ov.items.contains(&sel)
        {
            return Err(Failure::assert(
                "overview-selected-in-items",
                format!("overview selected {sel:?} not in {:?}", ov.items),
            ));
        }
    }

    Ok(())
}
