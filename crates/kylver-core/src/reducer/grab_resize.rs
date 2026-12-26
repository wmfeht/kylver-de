// SPDX-License-Identifier: MIT

//! Built-in floating and tiled interactive resize grab transitions.

use crate::geometry::{Rect, WindowId, WindowSizeHints};
use crate::output::WorkspaceKey;
use crate::state::{
    ActiveGrab, CompositorState, MasterRatioClamp, ResizeEdges, StackDividerGrab, WindowState,
};

use super::ctx::ReduceCtx;
use super::resize::{self, StackDividerClamp};

pub(super) fn start_plugin_resize_grab(
    ctx: &mut ReduceCtx<'_, '_>,
    window_id: WindowId,
    ws_rect: (WorkspaceKey, Rect),
    input: ((f32, f32), ResizeEdges),
) {
    let (key, start_rect) = ws_rect;
    let (pointer, edges) = input;
    ctx.state.active_grab = Some(ActiveGrab::Resize {
        window: window_id,
        start_pointer: pointer,
        current_pointer: pointer,
        start_rect,
        start_master_ratio: ctx.state.workspace_master_ratio_for_key(key),
        horizontal_ratio_sign: 0,
        stack_divider: None,
        edges,
        floating_mode: false,
    });
    ctx.layout_dirty = true;
}

fn has_resizable_axis(edges: ResizeEdges, hints: WindowSizeHints) -> bool {
    let can_resize_x = (edges.left || edges.right) && !hints.is_fixed_width();
    let can_resize_y = (edges.top || edges.bottom) && !hints.is_fixed_height();
    can_resize_x || can_resize_y
}

pub(super) fn start_floating_resize_grab(
    ctx: &mut ReduceCtx<'_, '_>,
    window_id: WindowId,
    geom: (WorkspaceKey, Rect, bool),
    input: ((f32, f32), ResizeEdges),
) {
    let (key, start_rect, floating_layout) = geom;
    let (pointer, edges) = input;
    let hints = ctx
        .state
        .windows
        .get(&window_id)
        .map_or(WindowSizeHints::UNCONSTRAINED, |w| {
            w.size_hints.normalized()
        });
    if !has_resizable_axis(edges, hints) {
        ctx.layout_dirty = false;
        return;
    }
    if let Some(win_mut) = ctx.state.windows.get_mut(&window_id) {
        if !floating_layout {
            win_mut.floating = true;
        }
        win_mut.floating_rect = Some(start_rect);
    }
    ctx.state.return_home_bookmarks.remove(&window_id);
    ctx.state.active_grab = Some(ActiveGrab::Resize {
        window: window_id,
        start_pointer: pointer,
        current_pointer: pointer,
        start_rect,
        start_master_ratio: ctx.state.workspace_master_ratio_for_key(key),
        horizontal_ratio_sign: 0,
        stack_divider: None,
        edges,
        floating_mode: true,
    });
}

pub(super) fn start_tiled_resize_grab(
    state: &mut CompositorState,
    window_id: WindowId,
    ws_rect: (WorkspaceKey, Rect),
    input: ((f32, f32), ResizeEdges),
) {
    let (key, start_rect) = ws_rect;
    let (pointer, edges) = input;
    let is_master = state
        .order
        .iter()
        .filter_map(|id| state.windows.get(id))
        .find(|w| !w.stashed && w.workspace_key() == key && !w.floating)
        .is_some_and(|w| w.id == window_id);
    let horizontal_ratio_sign = resize::tiled_horizontal_ratio_sign(is_master, edges);
    let stack_divider = resolve_initial_stack_divider(state, window_id, start_rect, edges);
    let cur_ratio = state.workspace_master_ratio_for_key(key);
    let start_master_ratio = state.clamp_master_ratio_for_size_hints(MasterRatioClamp {
        key,
        current: cur_ratio,
        target: cur_ratio,
    });
    state.active_grab = Some(ActiveGrab::Resize {
        window: window_id,
        start_pointer: pointer,
        current_pointer: pointer,
        start_rect,
        start_master_ratio,
        horizontal_ratio_sign,
        stack_divider,
        edges,
        floating_mode: false,
    });
}

fn resolve_initial_stack_divider(
    state: &CompositorState,
    window_id: WindowId,
    start_rect: Rect,
    edges: ResizeEdges,
) -> Option<StackDividerGrab> {
    if edges.top == edges.bottom {
        return None;
    }
    let probe_y = if edges.top {
        start_rect.y
    } else {
        start_rect.y + start_rect.height
    };
    resize::compute_stack_divider_grab(state, window_id, start_rect, probe_y)
}

pub(super) fn update_builtin_resize_grab(ctx: &mut ReduceCtx<'_, '_>, pointer: (f32, f32)) {
    let Some(ActiveGrab::Resize {
        window: window_id,
        start_pointer,
        start_rect,
        start_master_ratio,
        horizontal_ratio_sign,
        stack_divider,
        edges,
        floating_mode,
        ..
    }) = ctx.state.active_grab.clone()
    else {
        return;
    };
    if let Some(ActiveGrab::Resize {
        current_pointer, ..
    }) = &mut ctx.state.active_grab
    {
        *current_pointer = pointer;
    }
    let delta = (pointer.0 - start_pointer.0, pointer.1 - start_pointer.1);
    let key = ctx.state.windows.get(&window_id).map_or_else(
        || ctx.state.focused_workspace_key(),
        WindowState::workspace_key,
    );
    if floating_mode {
        apply_floating_resize_drag(ctx, window_id, (key, start_rect), (delta, edges));
        return;
    }
    apply_tiled_resize_drag(
        ctx.state,
        window_id,
        (key, start_master_ratio, horizontal_ratio_sign),
        (stack_divider, edges, delta),
    );
    ctx.layout_dirty = true;
}

fn apply_floating_resize_drag(
    ctx: &mut ReduceCtx<'_, '_>,
    window_id: WindowId,
    ws_rect: (WorkspaceKey, Rect),
    drag: ((f32, f32), ResizeEdges),
) {
    let (key, start_rect) = ws_rect;
    let ((dx, dy), edges) = drag;
    let hints = ctx
        .state
        .windows
        .get(&window_id)
        .map_or(WindowSizeHints::UNCONSTRAINED, |w| {
            w.size_hints.normalized()
        });
    let (new_x, new_w) = compute_floating_axis_resize(
        (start_rect.x, start_rect.width),
        (dx, edges.left, edges.right),
        hints.is_fixed_width(),
        |w| hints.clamp_floating_width(w),
    );
    let (new_y, new_h) = compute_floating_axis_resize(
        (start_rect.y, start_rect.height),
        (dy, edges.top, edges.bottom),
        hints.is_fixed_height(),
        |h| hints.clamp_floating_height(h),
    );
    let new_rect = Rect::new(new_x, new_y, new_w, new_h);
    ctx.state.return_home_bookmarks.remove(&window_id);
    let keep_tiled_membership = ctx.state.is_workspace_key_floating_layout(key);
    let floating_style = ctx.state.floating_decoration_style_for_key(key);
    if let Some(win) = ctx.state.windows.get_mut(&window_id) {
        if !keep_tiled_membership {
            win.floating = true;
        }
        win.floating_rect = Some(new_rect);
        win.desired_pose.rect = new_rect;
        win.desired_pose.decorations = floating_style;
    }
    ctx.configure_dirty = true;
}

fn compute_floating_axis_resize(
    origin_len: (f32, f32),
    axis: (f32, bool, bool),
    is_fixed: bool,
    clamp_fn: impl Fn(f32) -> f32,
) -> (f32, f32) {
    let (start_pos, start_len) = origin_len;
    let (delta, pull_min, pull_max) = axis;
    if is_fixed || pull_min == pull_max {
        return (start_pos.round(), start_len.round());
    }
    if pull_min {
        let anchor_end = (start_pos + start_len).round();
        let new_len = clamp_fn((start_len - delta).round());
        (anchor_end - new_len, new_len)
    } else {
        (start_pos.round(), clamp_fn((start_len + delta).round()))
    }
}

fn apply_tiled_resize_drag(
    state: &mut CompositorState,
    window_id: WindowId,
    horiz: (WorkspaceKey, f32, i8),
    vert: (Option<StackDividerGrab>, ResizeEdges, (f32, f32)),
) {
    let (key, start_master_ratio, horizontal_ratio_sign) = horiz;
    let (stack_divider, edges, (dx, dy)) = vert;
    let (out_size, out_top_inset) = state.output_metrics(key.output);

    if horizontal_ratio_sign != 0 {
        let usable_w = (out_size.width - state.outer_gap * 2).max(1);
        let avail_w = (usable_w - state.inner_gap).max(2) as f32;
        let signed_dx = dx * f32::from(horizontal_ratio_sign);
        let next = state.clamp_master_ratio_for_size_hints(MasterRatioClamp {
            key,
            current: start_master_ratio,
            target: start_master_ratio + signed_dx / avail_w,
        });
        state.set_workspace_master_ratio_for_key(key, next);
    }

    if let Some(div) = stack_divider {
        let usable_h = (out_size.height - out_top_inset - state.outer_gap * 2).max(1);
        apply_stack_divider_drag(state, window_id, div, (usable_h, edges, dy));
    }
}

fn apply_stack_divider_drag(
    state: &mut CompositorState,
    window_id: WindowId,
    div: StackDividerGrab,
    vert: (i32, ResizeEdges, f32),
) {
    let (usable_h, edges, dy) = vert;
    let vertical_upper_sign = resize::tiled_vertical_upper_sign(window_id == div.upper, edges);
    if vertical_upper_sign == 0 {
        return;
    }
    let avail_h = resize::stack_divider_height(state, div, usable_h);

    let pair_sum = div.start_upper_weight + div.start_lower_weight;
    let upper_hints = state
        .windows
        .get(&div.upper)
        .map_or(WindowSizeHints::UNCONSTRAINED, |w| w.size_hints);
    let lower_hints = state
        .windows
        .get(&div.lower)
        .map_or(WindowSizeHints::UNCONSTRAINED, |w| w.size_hints);
    let signed_dy = dy * f32::from(vertical_upper_sign);
    let delta_weight = (signed_dy / avail_h) * div.total_stack_weight;
    let new_upper = resize::clamp_stack_divider_upper_weight(StackDividerClamp {
        upper_hints,
        lower_hints,
        avail_h,
        total_stack_weight: div.total_stack_weight,
        start_upper_weight: div.start_upper_weight,
        pair_sum,
        target_upper_weight: div.start_upper_weight + delta_weight,
    });
    set_stack_pair_weights(
        state,
        (div.upper, div.lower),
        (new_upper, pair_sum - new_upper),
    );
}

pub(super) fn revert_builtin_resize_grab(state: &mut CompositorState, grab: ActiveGrab) {
    let ActiveGrab::Resize {
        window: window_id,
        start_rect,
        start_master_ratio,
        stack_divider,
        floating_mode,
        ..
    } = grab
    else {
        return;
    };
    if floating_mode {
        state
            .windows
            .entry(window_id)
            .and_modify(|win| win.floating_rect = Some(start_rect));
        return;
    }
    let key = state
        .windows
        .get(&window_id)
        .map_or_else(|| state.focused_workspace_key(), WindowState::workspace_key);
    state.set_workspace_master_ratio_for_key(key, start_master_ratio);
    if let Some(div) = stack_divider {
        set_stack_pair_weights(
            state,
            (div.upper, div.lower),
            (div.start_upper_weight, div.start_lower_weight),
        );
    }
}

fn set_stack_pair_weights(
    state: &mut CompositorState,
    ids: (WindowId, WindowId),
    weights: (f32, f32),
) {
    state
        .windows
        .entry(ids.0)
        .and_modify(|win| win.weight = weights.0);
    state
        .windows
        .entry(ids.1)
        .and_modify(|win| win.weight = weights.1);
}
