// SPDX-License-Identifier: MIT

use kylver_core::{CompositorState, TabStripSpec, WindowId, WindowPose, WindowState};
use std::collections::BTreeSet;
use tear_host::Failure;

pub(super) fn check(s: &CompositorState) -> Result<(), Failure> {
    if !s.is_overview_active() && s.active_grab().is_none() {
        check_tiled(s)?;
        check_pinned(s)?;
    }
    check_focus(s)?;
    check_grab(s)?;
    check_poses(s)?;
    check_overview(s)
}

fn active_windows(s: &CompositorState) -> impl Iterator<Item = &WindowState> {
    s.active_workspace_window_order()
        .into_iter()
        .filter_map(|id| s.window(id))
}

fn visible_tiles(s: &CompositorState) -> Vec<&WindowState> {
    let out_w = s.output_size().width as f32;
    let out_h = s.output_size().height as f32;
    active_windows(s)
        .filter(|w| {
            let r = w.desired_pose.rect;
            let is_max_to_edges = (r.width - out_w).abs() < 1.0 && (r.height - out_h).abs() < 1.0;
            !w.floating && !w.fullscreen && !w.desired_pose.hidden && !is_max_to_edges
        })
        .collect()
}

fn check_tiled(s: &CompositorState) -> Result<(), Failure> {
    let visible_tiled = visible_tiles(s);
    for (i, first) in visible_tiled.iter().enumerate() {
        for second in &visible_tiled[i + 1..] {
            check_pair(first, second)?;
        }
    }
    Ok(())
}

fn check_pair(first: &WindowState, second: &WindowState) -> Result<(), Failure> {
    let a = first.desired_pose.rect;
    let b = second.desired_pose.rect;
    let overlap_x = (a.x + a.width).min(b.x + b.width) - a.x.max(b.x);
    let overlap_y = (a.y + a.height).min(b.y + b.height) - a.y.max(b.y);
    if overlap_x > 1.0 && overlap_y > 1.0 {
        return Err(Failure::assert(
            "scroll-tiled-non-overlapping",
            format!(
                "visible tiled windows {:?} ({:?}) and {:?} ({:?}) overlap by ({overlap_x:.1}x{overlap_y:.1})",
                first.id, a, second.id, b
            ),
        ));
    }

    Ok(())
}

fn check_pinned(s: &CompositorState) -> Result<(), Failure> {
    // Pinned floating windows in `kylver.scroll` sit strictly above all non-fullscreen
    // tiled windows and remain hover-focusable.
    let active_non_fs: Vec<_> = active_windows(s).filter(|w| !w.fullscreen).collect();
    let max_tiled_z = active_non_fs
        .iter()
        .filter(|w| !w.floating)
        .map(|w| w.desired_pose.z_index)
        .max();
    for &w in active_non_fs.iter().filter(|w| w.floating) {
        check_pinned_pose(w, max_tiled_z)?;
        if s.focused_window() == Some(w.id) {
            check_topmost(w, &active_non_fs)?;
        }
    }
    Ok(())
}

fn check_pinned_pose(w: &WindowState, max_tiled_z: Option<i32>) -> Result<(), Failure> {
    if !w.desired_pose.hover_focusable {
        return Err(Failure::assert(
            "scroll-pinned-floating-hover-focusable",
            format!(
                "scroll pinned floating {:?} must have hover_focusable=true",
                w.id
            ),
        ));
    }
    if let Some(mtz) = max_tiled_z
        && w.desired_pose.z_index <= mtz
    {
        return Err(Failure::assert(
            "scroll-pinned-floating-above-tiled",
            format!(
                "scroll pinned floating {:?} z={} <= max tiled z={mtz}",
                w.id, w.desired_pose.z_index
            ),
        ));
    }

    Ok(())
}

fn check_topmost(w: &WindowState, active_non_fs: &[&WindowState]) -> Result<(), Failure> {
    for &ow in active_non_fs {
        if ow.id != w.id && w.desired_pose.z_index <= ow.desired_pose.z_index {
            return Err(Failure::assert(
                "scroll-focused-floating-on-top",
                format!(
                    "scroll focused pinned floating {:?} z={} <= {:?} z={}",
                    w.id, w.desired_pose.z_index, ow.id, ow.desired_pose.z_index
                ),
            ));
        }
    }

    Ok(())
}

fn check_focus(s: &CompositorState) -> Result<(), Failure> {
    let active_ws_windows = s.active_workspace_window_order();
    if let Some(fid) = s.focused_window() {
        return check_focused_window(s, fid);
    }
    if !active_ws_windows.is_empty() {
        return Err(Failure::assert(
            "active-workspace-has-focus",
            format!(
                "ws {} has {:?} but focused is None",
                s.active_workspace(),
                active_ws_windows
            ),
        ));
    }

    Ok(())
}

fn check_focused_window(s: &CompositorState, fid: WindowId) -> Result<(), Failure> {
    let Some(win) = s.window(fid) else {
        return Err(Failure::assert(
            "focused-exists",
            format!("focused window {:?} missing", fid),
        ));
    };
    if win.workspace != s.active_workspace() {
        return Err(Failure::assert(
            "focused-on-active-workspace",
            format!(
                "focused {:?} on ws {}, active ws {}",
                fid,
                win.workspace,
                s.active_workspace()
            ),
        ));
    }
    // Focused window should never be hidden (e.g. inactive tab)!
    if !s.is_overview_active() && win.desired_pose.hidden {
        return Err(Failure::assert(
            "focused-not-hidden",
            format!(
                "focused window {:?} has hidden=true on layout {}",
                fid,
                s.active_layout_id()
            ),
        ));
    }
    Ok(())
}

fn check_grab(s: &CompositorState) -> Result<(), Failure> {
    if let Some(gid) = s.grabbed_window()
        && s.window(gid)
            .is_none_or(|w| w.workspace != s.active_workspace())
    {
        return Err(Failure::assert(
            "grab-window-valid",
            format!(
                "grabbed {:?} missing or not on active ws {}",
                gid,
                s.active_workspace()
            ),
        ));
    }

    Ok(())
}

fn finite_pose(p: &WindowPose) -> bool {
    [
        p.rect.x,
        p.rect.y,
        p.rect.width,
        p.rect.height,
        p.scale,
        p.opacity,
    ]
    .into_iter()
    .all(f32::is_finite)
}

fn check_poses(s: &CompositorState) -> Result<(), Failure> {
    let mut seen_ids = BTreeSet::new();
    for &id in s.window_order() {
        if !seen_ids.insert(id) {
            return Err(Failure::assert("order-unique", format!("dup {:?}", id)));
        }
        check_pose(s, id)?;
    }
    Ok(())
}

fn check_pose(s: &CompositorState, id: WindowId) -> Result<(), Failure> {
    let win = s.window(id).unwrap();
    let p = &win.desired_pose;
    if !finite_pose(p) {
        return Err(Failure::assert(
            "pose-finite",
            format!("window {:?} non-finite pose: {:?}", id, p),
        ));
    }
    if !crate::compositor_core::valid_pose_size(s, win) {
        return Err(Failure::assert(
            "pose-positive-size",
            format!("visible window {:?} non-positive rect {:?}", id, p.rect),
        ));
    }
    if let Some(ref ts) = p.tab_strip {
        check_tabs(id, ts)?;
    }
    Ok(())
}

fn check_tabs(id: WindowId, ts: &TabStripSpec) -> Result<(), Failure> {
    if ts.tabs.is_empty() {
        return Err(Failure::assert(
            "tab-strip-nonempty",
            format!("window {:?} has empty tab_strip", id),
        ));
    }
    let active_tabs = ts.tabs.iter().filter(|t| t.active).count();
    if active_tabs != 1 {
        return Err(Failure::assert(
            "tab-strip-single-active",
            format!(
                "window {:?} tab_strip has {} active tabs out of {}",
                id,
                active_tabs,
                ts.tabs.len()
            ),
        ));
    }

    Ok(())
}

fn check_overview(s: &CompositorState) -> Result<(), Failure> {
    let ov = s.overview();
    if ov.active {
        for &oid in &ov.items {
            if s.window(oid).is_none() {
                return Err(Failure::assert(
                    "overview-item-valid",
                    format!("overview item {:?} does not exist in state", oid),
                ));
            }
        }
        if let Some(sel) = ov.selected
            && !ov.items.contains(&sel)
        {
            return Err(Failure::assert(
                "overview-selected-in-items",
                format!("overview selected {:?} not in {:?}", sel, ov.items),
            ));
        }
    }
    Ok(())
}
