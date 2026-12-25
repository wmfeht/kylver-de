// SPDX-License-Identifier: MIT

//! Per-output visible window collection and isolated single-window pose resolution.

use std::collections::HashSet;

use kylver_core::{OutputId, Rect, Size, WindowId, WindowPose, rules::EffectiveWindowTransparency};

use crate::state::KylverState;

pub(super) struct OrderedVisibleWindow {
    pub(super) id: WindowId,
    pub(super) pose: WindowPose,
    pub(super) committed_size: Size,
    pub(super) floating: bool,
    pub(super) fullscreen: bool,
    pub(super) outgoing: bool,
    pub(super) in_overview: bool,
    pub(super) transparency: EffectiveWindowTransparency,
}

/// Parameters for collecting visible windows on a single output.
#[derive(Debug, Clone, Copy)]
pub(super) struct VisibleWindowQuery {
    pub(super) output_id: OutputId,
    pub(super) target_workspace: u32,
    pub(super) logical_origin: (f32, f32),
    pub(super) only_window: Option<WindowId>,
}

pub(super) fn translate_pose_by_origin(mut pose: WindowPose, origin: (f32, f32)) -> WindowPose {
    pose.rect.x -= origin.0;
    pose.rect.y -= origin.1;
    pose
}

fn is_usable_visual_pose(vis: &WindowPose) -> bool {
    let visible = !vis.hidden && vis.opacity > 0.01;
    let unscaled = (vis.scale - 1.0).abs() <= 1e-3 && !vis.has_non_uniform_or_3d_transform();
    let positive_size = vis.rect.width > 0.0 && vis.rect.height > 0.0;
    visible && unscaled && positive_size
}

fn fallback_isolated_pose(
    state: &KylverState,
    win: &kylver_core::WindowState,
    output_id: OutputId,
) -> WindowPose {
    let mut pose = if state.core.is_overview_active() {
        state
            .core
            .pre_overview_pose(win.id)
            .cloned()
            .unwrap_or_else(|| win.desired_pose.clone())
    } else {
        win.desired_pose.clone()
    };
    pose.hidden = false;
    pose.opacity = 1.0;
    pose.scale = 1.0;
    pose.scale_x = 1.0;
    pose.scale_y = 1.0;
    pose.rotate_x = 0.0;
    pose.rotate_y = 0.0;
    pose.perspective = 0.0;
    let missing_extent = pose.rect.width <= 0.0 || pose.rect.height <= 0.0;
    if missing_extent
        && let Some(managed) = state
            .outputs
            .get(output_id)
            .or_else(|| state.primary_output())
    {
        pose.rect = Rect::new(
            managed.logical_rect.x,
            managed.logical_rect.y,
            win.committed_size.width.max(1) as f32,
            win.committed_size.height.max(1) as f32,
        );
    }
    pose
}

fn should_use_desired_isolated_pose(
    state: &KylverState,
    win: &kylver_core::WindowState,
    output_id: OutputId,
) -> bool {
    let target_workspace = state
        .core
        .output(output_id)
        .map_or_else(|| state.core.active_workspace(), |o| o.active_workspace);
    let overview_active = overview_on_output(state, output_id);
    let sliding = is_sliding_output(state, output_id);
    win.output != output_id || win.workspace != target_workspace || overview_active || sliding
}

/// Resolves the canonical compositor-global logical [`WindowPose`] used for isolated single-window
/// capture (`only_window: Some(win_id)`).
///
/// Shared by both `ext-image-copy-capture-v1` geometry resolution and Stage B scene rendering so
/// off-workspace, overview-scaled, sliding, or hidden windows always capture at their full
/// unscaled `desired_pose` with zero geometry divergence.
#[must_use]
pub(crate) fn resolve_isolated_window_pose(
    state: &KylverState,
    win_id: WindowId,
    output_id: OutputId,
) -> Option<WindowPose> {
    let win = state.core.window(win_id)?;
    if !should_use_desired_isolated_pose(state, win, output_id)
        && let Some(vis) = state.visual_pose(win_id).filter(is_usable_visual_pose)
    {
        return Some(vis);
    }
    Some(fallback_isolated_pose(state, win, output_id))
}

fn is_visible_pose(pose: &WindowPose) -> bool {
    !pose.hidden && pose.opacity > 0.01
}

fn push_visible_window(
    out: &mut Vec<OrderedVisibleWindow>,
    win: &kylver_core::WindowState,
    pose: WindowPose,
    flags: (bool, bool),
    transparency: EffectiveWindowTransparency,
) {
    out.push(OrderedVisibleWindow {
        id: win.id,
        pose,
        committed_size: win.committed_size,
        floating: win.floating,
        fullscreen: win.fullscreen,
        outgoing: flags.0,
        in_overview: flags.1,
        transparency,
    });
}

fn push_state_visible_window(
    out: &mut Vec<OrderedVisibleWindow>,
    state: &KylverState,
    win: &kylver_core::WindowState,
    pose: WindowPose,
    flags: (bool, bool),
) {
    let transparency = if flags.1 {
        EffectiveWindowTransparency::OPAQUE
    } else {
        let is_focused = state.core.focused_window() == Some(win.id);
        state.resolve_window_transparency(win.id, is_focused, win.fullscreen)
    };
    push_visible_window(out, win, pose, flags, transparency);
}

fn collect_isolated_window(
    state: &KylverState,
    query: VisibleWindowQuery,
    target: WindowId,
    out: &mut Vec<OrderedVisibleWindow>,
) {
    let Some(win) = state.core.window(target) else {
        return;
    };
    let Some(pose) = resolve_isolated_window_pose(state, target, query.output_id) else {
        return;
    };
    if pose.rect.width <= 0.0 || pose.rect.height <= 0.0 {
        return;
    }
    push_visible_window(
        out,
        win,
        translate_pose_by_origin(pose, query.logical_origin),
        (false, false),
        EffectiveWindowTransparency::OPAQUE,
    );
}

fn overview_on_output(state: &KylverState, output_id: OutputId) -> bool {
    state.core.is_overview_active() && state.core.focused_output() == output_id
}

fn is_sliding_output(state: &KylverState, output_id: OutputId) -> bool {
    let applies = state.core.outputs().len() <= 1 || state.core.focused_output() == output_id;
    state.reconciler.is_workspace_sliding() && applies
}

fn matches_output_workspace(
    state: &KylverState,
    query: VisibleWindowQuery,
    win: &kylver_core::WindowState,
    outgoing: bool,
) -> bool {
    if state.core.outputs().len() <= 1 {
        return true;
    }
    win.output == query.output_id && (win.workspace == query.target_workspace || outgoing)
}

fn reconciler_entry_matches_output(
    state: &KylverState,
    query: VisibleWindowQuery,
    entry: &kylver_core::ReconciledWindow,
    win: &kylver_core::WindowState,
) -> bool {
    let overview_here = overview_on_output(state, query.output_id);
    if !overview_here && entry.in_overview {
        return false;
    }
    let allowed_in_overview = overview_here && entry.in_overview;
    if win.stashed && !allowed_in_overview {
        return false;
    }
    allowed_in_overview || matches_output_workspace(state, query, win, entry.outgoing)
}

fn collect_reconciler_windows(
    state: &KylverState,
    query: VisibleWindowQuery,
    out: &mut Vec<OrderedVisibleWindow>,
    seen: &mut HashSet<WindowId>,
) {
    for entry in state.reconciler.visible_windows(&state.core) {
        if state.is_pending_toplevel_placement(entry.id) || !is_visible_pose(&entry.pose) {
            continue;
        }
        let Some(win) = state.core.window(entry.id) else {
            continue;
        };
        if !reconciler_entry_matches_output(state, query, &entry, win) {
            continue;
        }
        seen.insert(entry.id);
        push_state_visible_window(
            out,
            state,
            win,
            translate_pose_by_origin(entry.pose, query.logical_origin),
            (entry.outgoing, entry.in_overview),
        );
    }
}

fn resolve_fallback_window_pose(
    state: &KylverState,
    win: &kylver_core::WindowState,
    use_pre_overview: bool,
) -> WindowPose {
    if use_pre_overview {
        state
            .core
            .pre_overview_pose(win.id)
            .cloned()
            .unwrap_or_else(|| win.desired_pose.clone())
    } else {
        state
            .visual_pose(win.id)
            .unwrap_or_else(|| win.desired_pose.clone())
    }
}

fn collect_fallback_output_windows(
    state: &KylverState,
    query: VisibleWindowQuery,
    out: &mut Vec<OrderedVisibleWindow>,
    seen: &mut HashSet<WindowId>,
) {
    let overview_here = overview_on_output(state, query.output_id);
    let fallback_windows = if state.core.outputs().len() > 1 {
        state.core.windows_back_to_front_on_output(query.output_id)
    } else {
        state.core.windows_back_to_front()
    };
    let use_pre_overview = state.core.is_overview_active() && !overview_here;
    for win in fallback_windows {
        if seen.contains(&win.id) || state.is_pending_toplevel_placement(win.id) {
            continue;
        }
        let pose = resolve_fallback_window_pose(state, win, use_pre_overview);
        if !is_visible_pose(&pose) {
            continue;
        }
        seen.insert(win.id);
        push_state_visible_window(
            out,
            state,
            win,
            translate_pose_by_origin(pose, query.logical_origin),
            (false, overview_here),
        );
    }
}

fn collect_overview_all_items(
    state: &KylverState,
    query: VisibleWindowQuery,
    out: &mut Vec<OrderedVisibleWindow>,
    seen: &mut HashSet<WindowId>,
) {
    for &id in &state.core.overview().all_items {
        if seen.contains(&id) || state.is_pending_toplevel_placement(id) {
            continue;
        }
        let Some(win) = state.core.window(id) else {
            continue;
        };
        let pose = state
            .visual_pose(id)
            .unwrap_or_else(|| win.desired_pose.clone());
        if !is_visible_pose(&pose) {
            continue;
        }
        seen.insert(id);
        push_state_visible_window(
            out,
            state,
            win,
            translate_pose_by_origin(pose, query.logical_origin),
            (false, true),
        );
    }
}

pub(super) fn collect_visible_windows_for_output_into(
    state: &KylverState,
    query: VisibleWindowQuery,
    out: &mut Vec<OrderedVisibleWindow>,
    seen: &mut HashSet<WindowId>,
) {
    out.clear();
    seen.clear();
    if let Some(target) = query.only_window {
        collect_isolated_window(state, query, target, out);
        return;
    }

    collect_reconciler_windows(state, query, out, seen);

    let sliding_this_output = is_sliding_output(state, query.output_id);
    if !sliding_this_output {
        collect_fallback_output_windows(state, query, out, seen);
        if overview_on_output(state, query.output_id) {
            collect_overview_all_items(state, query, out, seen);
        }
    }
    if state.has_elevated_dialogs() || !sliding_this_output {
        out.sort_by_key(|w| {
            (
                !w.outgoing,
                state.effective_modal_z_index(w.id, w.pose.z_index),
                w.id,
            )
        });
    }
}

#[cfg(test)]
pub(crate) fn visible_window_ids_on_output(
    state: &KylverState,
    output_id: OutputId,
) -> Vec<WindowId> {
    let mut visible = Vec::new();
    let mut seen = HashSet::new();
    collect_visible_windows_for_output_into(
        state,
        VisibleWindowQuery {
            output_id,
            target_workspace: state.core.active_workspace_on(output_id),
            logical_origin: (0.0, 0.0),
            only_window: None,
        },
        &mut visible,
        &mut seen,
    );
    visible.into_iter().map(|w| w.id).collect()
}
