// SPDX-License-Identifier: MIT

//! Focus cycling, directional spatial navigation, directional move fallback, and `SwapMaster`.

use crate::geometry::{Rect, WindowId};
use crate::layout_contract::{Direction, LayoutEvent};
use crate::layout_engine::LayoutEngine;
use crate::state::{CompositorState, WindowState};

use super::ctx::ReduceCtx;
use super::{layout_apply, window};

pub(crate) fn handle_focus_cycle(ctx: &mut ReduceCtx<'_, '_>, forward: bool) {
    focus_cycle(ctx.state, ctx.layout, forward);
}

pub(crate) fn handle_focus_direction(ctx: &mut ReduceCtx<'_, '_>, dir: Direction) {
    let ws = ctx.state.active_workspace;
    let handled =
        layout_apply::dispatch_layout_event(ctx, ws, &LayoutEvent::FocusDirection { dir });
    if !handled {
        focus_direction_fallback(ctx.state, ctx.layout, dir);
    }
}

pub(crate) fn handle_move_direction(ctx: &mut ReduceCtx<'_, '_>, dir: Direction) {
    let ws = ctx.state.active_workspace;
    let handled = layout_apply::dispatch_layout_event(ctx, ws, &LayoutEvent::MoveDirection { dir });
    if !handled && move_direction_fallback(ctx.state, dir) {
        ctx.layout_dirty = true;
    }
}

pub(crate) fn handle_swap_master(ctx: &mut ReduceCtx<'_, '_>) {
    let ws = ctx.state.active_workspace;
    if ctx.state.is_workspace_floating_layout(ws)
        || query_plugin_order(ctx.state, ctx.layout, ws).is_some()
    {
        return;
    }
    let tiled: Vec<WindowId> = ctx
        .state
        .layout_input()
        .windows
        .into_iter()
        .filter(|w| !w.floating)
        .map(|w| w.id)
        .collect();
    if tiled.len() < 2 {
        return;
    }
    let Some(focused) = ctx.state.focused else {
        return;
    };
    if focused == tiled[0] {
        window::swap_window_order(&mut ctx.state.order, tiled[0], tiled[1]);
        ctx.layout_dirty = true;
    } else if tiled.contains(&focused) {
        window::swap_window_order(&mut ctx.state.order, tiled[0], focused);
        ctx.layout_dirty = true;
    }
}

fn query_plugin_order(
    state: &CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    workspace: u32,
) -> Option<Vec<WindowId>> {
    let engine = layout.as_deref_mut()?;
    let input = state.layout_input_for_workspace(workspace);
    engine.overview_order(workspace, &input)
}

fn canonical_workspace_window_order(
    state: &CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    workspace: u32,
) -> Vec<WindowId> {
    let fallback = state.workspace_window_order(workspace);
    let mut order = Vec::with_capacity(fallback.len());

    if let Some(plugin_order) = query_plugin_order(state, layout, workspace) {
        append_valid_workspace_ids(state, workspace, plugin_order, &mut order);
    }
    append_missing_ids(fallback, &mut order);
    order
}

fn append_valid_workspace_ids(
    state: &CompositorState,
    workspace: u32,
    candidates: Vec<WindowId>,
    order: &mut Vec<WindowId>,
) {
    for id in candidates {
        let on_ws = state
            .windows
            .get(&id)
            .is_some_and(|w| w.workspace == workspace);
        if on_ws && !order.contains(&id) {
            order.push(id);
        }
    }
}

fn append_missing_ids(fallback: Vec<WindowId>, order: &mut Vec<WindowId>) {
    for id in fallback {
        if !order.contains(&id) {
            order.push(id);
        }
    }
}

fn focus_cycle(
    state: &mut CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    forward: bool,
) {
    let visible = canonical_workspace_window_order(state, layout, state.active_workspace);
    if visible.is_empty() {
        return;
    }
    let len = visible.len();
    let idx = state
        .focused
        .and_then(|cur| visible.iter().position(|id| *id == cur))
        .map_or(0, |cur_idx| {
            if forward {
                (cur_idx + 1) % len
            } else {
                (cur_idx + len - 1) % len
            }
        });
    state.focused = Some(visible[idx]);
}

#[derive(Debug, Clone, Copy)]
struct SpatialCandidate {
    off_axis: bool,
    primary_score: f32,
    center_score: f32,
    id: WindowId,
}

#[derive(Debug, Clone, Copy)]
struct DirectionalMetrics {
    primary: f32,
    cross: f32,
    primary_sep: f32,
    cross_overlap: f32,
    cross_center_to_span: f32,
}

fn rect_center(rect: Rect) -> Option<(f32, f32)> {
    let pos_ok = rect.x.is_finite() && rect.y.is_finite();
    let size_ok = rect.width.is_finite() && rect.height.is_finite();
    if !pos_ok || !size_ok {
        return None;
    }
    Some((rect.x + rect.width * 0.5, rect.y + rect.height * 0.5))
}

fn directional_metrics(
    cur_rect: Rect,
    other_rect: Rect,
    dir: Direction,
) -> Option<DirectionalMetrics> {
    let cur_center = rect_center(cur_rect)?;
    let other_center = rect_center(other_rect)?;
    let metrics = match dir {
        Direction::Left | Direction::Right => {
            horizontal_metrics((cur_rect, cur_center), (other_rect, other_center), dir)
        }
        Direction::Up | Direction::Down => {
            vertical_metrics((cur_rect, cur_center), (other_rect, other_center), dir)
        }
    };
    Some(metrics)
}

fn horizontal_metrics(
    cur: (Rect, (f32, f32)),
    other: (Rect, (f32, f32)),
    dir: Direction,
) -> DirectionalMetrics {
    let (cur_rect, (cx, cy)) = cur;
    let (other_rect, (ox, oy)) = other;
    let (primary, primary_sep) = if matches!(dir, Direction::Left) {
        (cx - ox, cur_rect.x - (other_rect.x + other_rect.width))
    } else {
        (ox - cx, other_rect.x - (cur_rect.x + cur_rect.width))
    };
    let cross_overlap = (cur_rect.y + cur_rect.height).min(other_rect.y + other_rect.height)
        - cur_rect.y.max(other_rect.y);
    let cross_center_to_span = (other_rect.y - cy)
        .max(cy - (other_rect.y + other_rect.height))
        .max(0.0);
    DirectionalMetrics {
        primary,
        cross: (oy - cy).abs(),
        primary_sep,
        cross_overlap,
        cross_center_to_span,
    }
}

fn vertical_metrics(
    cur: (Rect, (f32, f32)),
    other: (Rect, (f32, f32)),
    dir: Direction,
) -> DirectionalMetrics {
    let (cur_rect, (cx, cy)) = cur;
    let (other_rect, (ox, oy)) = other;
    let (primary, primary_sep) = if matches!(dir, Direction::Up) {
        (cy - oy, cur_rect.y - (other_rect.y + other_rect.height))
    } else {
        (oy - cy, other_rect.y - (cur_rect.y + cur_rect.height))
    };
    let cross_overlap = (cur_rect.x + cur_rect.width).min(other_rect.x + other_rect.width)
        - cur_rect.x.max(other_rect.x);
    let cross_center_to_span = (other_rect.x - cx)
        .max(cx - (other_rect.x + other_rect.width))
        .max(0.0);
    DirectionalMetrics {
        primary,
        cross: (ox - cx).abs(),
        primary_sep,
        cross_overlap,
        cross_center_to_span,
    }
}

fn is_better_spatial_candidate(best: Option<SpatialCandidate>, cand: SpatialCandidate) -> bool {
    let Some(b) = best else {
        return true;
    };
    if cand.off_axis != b.off_axis {
        return !cand.off_axis;
    }
    if (cand.primary_score - b.primary_score).abs() > f32::EPSILON {
        return cand.primary_score < b.primary_score;
    }
    if (cand.center_score - b.center_score).abs() > f32::EPSILON {
        return cand.center_score < b.center_score;
    }
    cand.id < b.id
}

fn is_candidate_eligible_for_direction(
    cur: &WindowState,
    other: &WindowState,
    floating_ws: bool,
) -> bool {
    if other.id == cur.id || other.stashed {
        return false;
    }
    if other.workspace != cur.workspace || other.desired_pose.hidden {
        return false;
    }
    floating_ws || other.floating == cur.floating
}

pub(crate) fn find_window_in_direction(
    state: &CompositorState,
    dir: Direction,
) -> Option<WindowId> {
    let ws = state.active_workspace;
    let cur = state.windows.get(&state.focused?)?;
    if cur.workspace != ws {
        return None;
    }
    let cur_rect = spatial_rect_for_focus(cur);
    let _ = rect_center(cur_rect)?;
    let floating_ws = state.is_workspace_floating_layout(ws);

    let mut best: Option<SpatialCandidate> = None;
    for other in state.windows.values() {
        if !is_candidate_eligible_for_direction(cur, other, floating_ws) {
            continue;
        }
        let Some(cand) = score_directional_candidate(cur_rect, other, dir) else {
            continue;
        };
        if is_better_spatial_candidate(best, cand) {
            best = Some(cand);
        }
    }
    best.map(|c| c.id)
}

fn is_overlapping_wrong_axis(m: DirectionalMetrics, off_axis: bool) -> bool {
    m.primary_sep < -1.0 && (off_axis || m.primary < m.cross)
}

fn score_directional_candidate(
    cur_rect: Rect,
    other: &WindowState,
    dir: Direction,
) -> Option<SpatialCandidate> {
    let m = directional_metrics(cur_rect, spatial_rect_for_focus(other), dir)?;
    if m.primary <= 0.0 {
        return None;
    }
    let off_axis = m.cross_overlap <= 0.0;
    if is_overlapping_wrong_axis(m, off_axis) {
        return None;
    }
    Some(SpatialCandidate {
        off_axis,
        primary_score: m.primary_sep.max(0.0) + m.cross_center_to_span * 2.0,
        center_score: m.primary + m.cross * 2.0,
        id: other.id,
    })
}

fn focus_direction_fallback(
    state: &mut CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    dir: Direction,
) {
    let ws = state.active_workspace;
    let has_focused_on_ws = state
        .focused
        .and_then(|id| state.windows.get(&id))
        .is_some_and(|w| w.workspace == ws);
    if has_focused_on_ws {
        if let Some(target) = find_window_in_direction(state, dir) {
            state.focused = Some(target);
        }
        return;
    }
    let forward = matches!(dir, Direction::Right | Direction::Down);
    focus_cycle(state, layout, forward);
}

fn is_visible_tiled_on_workspace(win: &WindowState, ws: u32) -> bool {
    win.workspace == ws && !win.floating && !win.desired_pose.hidden
}

fn move_direction_fallback(state: &mut CompositorState, dir: Direction) -> bool {
    let ws = state.active_workspace;
    if state.is_workspace_floating_layout(ws) {
        return false;
    }
    let Some(focused) = state.focused else {
        return false;
    };
    if !state
        .windows
        .get(&focused)
        .is_some_and(|w| is_visible_tiled_on_workspace(w, ws))
    {
        return false;
    }
    let Some(target) = find_window_in_direction(state, dir) else {
        return false;
    };
    if !state
        .windows
        .get(&target)
        .is_some_and(|w| is_visible_tiled_on_workspace(w, ws))
    {
        return false;
    }
    window::swap_window_order(&mut state.order, focused, target);
    true
}

fn has_valid_extent(rect: Rect) -> bool {
    rect.width >= 1.0 && rect.height >= 1.0
}

fn saved_floating_extent(win: &WindowState) -> Option<Rect> {
    win.pre_maximize_floating_rect
        .filter(|r| win.maximized && has_valid_extent(*r))
        .or(win.floating_rect)
        .filter(|r| has_valid_extent(*r))
}

fn spatial_rect_for_focus(win: &WindowState) -> Rect {
    if !win.fullscreen && !win.maximized {
        return win.desired_pose.rect;
    }
    if win.floating {
        return saved_floating_extent(win).unwrap_or(win.desired_pose.rect);
    }
    if has_valid_extent(win.tiled_rect) {
        return win.tiled_rect;
    }
    saved_floating_extent(win).unwrap_or(win.desired_pose.rect)
}
