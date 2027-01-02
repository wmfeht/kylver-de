// SPDX-License-Identifier: MIT

use super::{CoreApp, valid_pose_size};
use kylver_core::{
    ActiveGrab, CompositorState, Effect, MAX_MASTER_RATIO, MIN_MASTER_RATIO, OverviewState, Rect,
    WindowId, WindowPose,
};
use std::collections::BTreeSet;
use tear_host::Failure;

pub(super) fn check(app: &CoreApp) -> Result<(), Failure> {
    let s = &app.state;
    check_workspace(s)?;
    let seen = check_window_order(s)?;
    check_focus(s)?;
    check_activation(app)?;
    check_grab(s)?;
    check_poses(s)?;
    check_overview(s, &seen)?;
    check_focus_effect(app)
}

fn check_workspace(s: &CompositorState) -> Result<(), Failure> {
    if s.active_workspace() < 1 || s.prev_workspace() < 1 {
        return Err(Failure::assert(
            "workspace-id-positive",
            format!(
                "active={} prev={}",
                s.active_workspace(),
                s.prev_workspace()
            ),
        ));
    }
    check_master_ratio(s.master_ratio())
}

fn check_master_ratio(ratio: f32) -> Result<(), Failure> {
    let bounds = MIN_MASTER_RATIO - 1e-4..=MAX_MASTER_RATIO + 1e-4;
    if !ratio.is_finite() || !bounds.contains(&ratio) {
        return Err(Failure::assert(
            "master-ratio-bounds",
            format!("master_ratio={ratio}"),
        ));
    }
    Ok(())
}

fn check_window_order(s: &CompositorState) -> Result<BTreeSet<WindowId>, Failure> {
    let mut seen = BTreeSet::new();
    for &id in s.window_order() {
        if !seen.insert(id) {
            return Err(Failure::assert(
                "order-unique",
                format!("duplicate window {:?} in order", id),
            ));
        }
        if s.window(id).is_none() {
            return Err(Failure::assert(
                "order-exists",
                format!("window {:?} in order missing from map", id),
            ));
        }
    }
    Ok(seen)
}

fn check_focus(s: &CompositorState) -> Result<(), Failure> {
    let active_ws_windows = s.active_workspace_window_order();
    if let Some(fid) = s.focused_window() {
        check_focused_window(s, fid)?;
    } else if !active_ws_windows.is_empty() {
        return Err(Failure::assert(
            "non-empty-active-ws-has-focus",
            format!(
                "active ws {} has {} windows ({:?}) but focused is None",
                s.active_workspace(),
                active_ws_windows.len(),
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
            format!("focused window {:?} does not exist", fid),
        ));
    };
    if win.workspace != s.active_workspace() {
        return Err(Failure::assert(
            "focused-on-active-workspace",
            format!(
                "focused window {:?} is on ws {}, active ws is {}",
                fid,
                win.workspace,
                s.active_workspace()
            ),
        ));
    }
    Ok(())
}

fn check_activation(app: &CoreApp) -> Result<(), Failure> {
    let s = &app.state;
    // Move grabs, like overview, defer activation until configure resumes.
    if matches!(s.active_grab(), Some(ActiveGrab::Move { .. })) {
        if app.configured_window() {
            return Err(Failure::assert(
                "move-no-configure",
                "configured during move",
            ));
        }
        return Ok(());
    }
    if s.is_overview_active() {
        return Ok(());
    }
    s.window_order()
        .iter()
        .try_for_each(|&id| check_window_activation(s, id))
}

fn check_window_activation(s: &CompositorState, id: WindowId) -> Result<(), Failure> {
    let win = s.window(id).unwrap();
    let expected_activated = s.focused_window() == Some(id);
    if win.activated != expected_activated {
        return Err(Failure::assert(
            "activated-matches-focus",
            format!(
                "window {:?} (ws {}) activated={} but focused={:?} (active ws {})",
                id,
                win.workspace,
                win.activated,
                s.focused_window(),
                s.active_workspace()
            ),
        ));
    }
    Ok(())
}

fn check_grab(s: &CompositorState) -> Result<(), Failure> {
    if let Some(grab) = s.active_grab() {
        let gid = s.grabbed_window().unwrap();
        check_grabbed_window(s, gid)?;
        if let ActiveGrab::Move {
            hovered_target: Some(tid),
            ..
        } = grab
        {
            check_target(s, gid, *tid)?;
        }
    }
    Ok(())
}

fn check_grabbed_window(s: &CompositorState, gid: WindowId) -> Result<(), Failure> {
    let Some(gwin) = s.window(gid) else {
        return Err(Failure::assert(
            "grab-window-exists",
            format!("active grab references missing window {:?}", gid),
        ));
    };
    if gwin.workspace != s.active_workspace() {
        return Err(Failure::assert(
            "grab-window-on-active-workspace",
            format!(
                "active grab window {:?} is on ws {}, active ws is {}",
                gid,
                gwin.workspace,
                s.active_workspace()
            ),
        ));
    }
    Ok(())
}

fn check_target(s: &CompositorState, gid: WindowId, tid: WindowId) -> Result<(), Failure> {
    if tid == gid {
        return Err(Failure::assert(
            "grab-drop-target-not-self",
            format!("grabbed window {:?} is its own drop target", gid),
        ));
    }
    if s.window(tid)
        .is_none_or(|tw| tw.workspace != s.active_workspace() || tw.floating)
    {
        return Err(Failure::assert(
            "grab-drop-target-valid",
            format!("invalid drop target {:?}", tid),
        ));
    }
    Ok(())
}

fn finite_rect(rect: &Rect) -> bool {
    rect.x.is_finite() && rect.y.is_finite() && rect.width.is_finite() && rect.height.is_finite()
}

fn finite_pose(p: &WindowPose) -> bool {
    finite_rect(&p.rect) && p.scale.is_finite() && p.rotation.is_finite() && p.opacity.is_finite()
}

fn check_poses(s: &CompositorState) -> Result<(), Failure> {
    for &id in s.window_order() {
        check_window_pose(s, id)?;
    }
    Ok(())
}

fn check_window_pose(s: &CompositorState, id: WindowId) -> Result<(), Failure> {
    let win = s.window(id).unwrap();
    let p = &win.desired_pose;
    if !finite_pose(p) {
        return Err(Failure::assert(
            "pose-finite",
            format!("window {:?} has non-finite pose: {:?}", id, p),
        ));
    }
    if !valid_pose_size(s, win) {
        return Err(Failure::assert(
            "pose-positive-size",
            format!("visible window {:?} has non-positive rect {:?}", id, p.rect),
        ));
    }
    if !win.weight.is_finite() || win.weight <= 0.0 {
        return Err(Failure::assert(
            "weight-positive-finite",
            format!("window {:?} has invalid weight {}", id, win.weight),
        ));
    }
    Ok(())
}

fn check_overview(s: &CompositorState, seen: &BTreeSet<WindowId>) -> Result<(), Failure> {
    let ov = s.overview();
    if ov.active {
        if ov.workspace != s.active_workspace() {
            return Err(Failure::assert(
                "overview-workspace-matches-active",
                format!(
                    "overview.workspace={} != active_workspace={}",
                    ov.workspace,
                    s.active_workspace()
                ),
            ));
        }
        if ov.filter_query.trim().is_empty() && ov.items != ov.all_items {
            return Err(Failure::assert(
                "overview-empty-filter-matches-all",
                format!(
                    "filter_query is empty but items={:?} != all_items={:?}",
                    ov.items, ov.all_items
                ),
            ));
        }
        check_overview_items(ov, seen)?;
    }
    Ok(())
}

fn check_overview_items(ov: &OverviewState, seen: &BTreeSet<WindowId>) -> Result<(), Failure> {
    // Global overview covers the entire window order across workspaces.
    let all: BTreeSet<_> = ov.all_items.iter().copied().collect();
    if &all != seen || all.len() != ov.all_items.len() {
        return Err(Failure::assert(
            "overview-global-windows",
            format!("overview {:?} does not cover {seen:?} once", ov.all_items),
        ));
    }
    check_filtered_items(ov, &all)
}

fn check_filtered_items(ov: &OverviewState, all: &BTreeSet<WindowId>) -> Result<(), Failure> {
    for &oid in &ov.items {
        if !all.contains(&oid) {
            return Err(Failure::assert(
                "overview-item-valid",
                format!("overview item {oid:?} missing from global window order"),
            ));
        }
    }
    if let Some(sel) = ov.selected
        && !ov.items.contains(&sel)
    {
        return Err(Failure::assert(
            "overview-selected-in-items",
            format!("overview selected {:?} not in items {:?}", sel, ov.items),
        ));
    }
    Ok(())
}

fn check_focus_effect(app: &CoreApp) -> Result<(), Failure> {
    let s = &app.state;
    if let Some(id) = last_keyboard_focus(&app.last_effects)
        && id != s.focused_window()
    {
        return Err(Failure::assert(
            "focus-effect-matches-state",
            format!(
                "last SetKeyboardFocus effect was {:?} but focused_window is {:?}",
                id,
                s.focused_window()
            ),
        ));
    }
    Ok(())
}

fn last_keyboard_focus(effects: &[Effect]) -> Option<Option<WindowId>> {
    effects.iter().rev().find_map(|e| match e {
        Effect::SetKeyboardFocus { id } => Some(*id),
        _ => None,
    })
}
