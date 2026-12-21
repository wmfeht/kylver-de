// SPDX-License-Identifier: MIT

//! Bounded interval clamping, stack-divider sizing math, and keyboard resize actions.

use crate::geometry::{Rect, WindowId, WindowSizeHints};
use crate::layout_contract::LayoutEvent;
use crate::layout_engine::LayoutWindow;
use crate::output::WorkspaceKey;
use crate::state::{
    CompositorState, DWINDLE_LAYOUT_ID, MIN_WINDOW_HEIGHT, MasterRatioClamp, ResizeEdges,
    StackDividerGrab,
};

use super::ctx::ReduceCtx;
use super::layout_apply;

/// Current and target scalar values for bounded interval clamping.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ScalarStep {
    pub(crate) current: f32,
    pub(crate) target: f32,
}

/// Hard, minimum-hint, and optional maximum-hint interval bounds for scalar clamping.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BoundedInterval {
    pub(crate) hard_lo: f32,
    pub(crate) hard_hi: f32,
    pub(crate) soft_min_lo: f32,
    pub(crate) soft_min_hi: f32,
    pub(crate) soft_max_lo: Option<f32>,
    pub(crate) soft_max_hi: Option<f32>,
}

/// Parameters for clamping a stack divider's upper window weight against both neighbors' size hints.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StackDividerClamp {
    pub(crate) upper_hints: WindowSizeHints,
    pub(crate) lower_hints: WindowSizeHints,
    pub(crate) avail_h: f32,
    pub(crate) total_stack_weight: f32,
    pub(crate) start_upper_weight: f32,
    pub(crate) pair_sum: f32,
    pub(crate) target_upper_weight: f32,
}

#[derive(Debug, Clone, Copy)]
struct FloatingResizeRequest {
    id: WindowId,
    start_rect: Rect,
    hints: WindowSizeHints,
    delta: (f32, f32),
}

#[derive(Debug, Clone, Copy)]
struct TiledResizeRequest {
    id: WindowId,
    key: WorkspaceKey,
    start_rect: Rect,
    delta: (f32, f32),
}

/// Clamps `target` within `bounds` (`hard_lo..=hard_hi`) while honoring higher-priority minimum
/// bounds and optional maximum bounds without ever panicking on inverted bounds (`lo > hi`).
pub(crate) fn clamp_bounded_value(step: ScalarStep, bounds: BoundedInterval) -> f32 {
    if bounds.hard_lo >= bounds.hard_hi {
        return bounds.hard_lo;
    }
    let cur_c = step.current.clamp(bounds.hard_lo, bounds.hard_hi);
    let tgt_c = step.target.clamp(bounds.hard_lo, bounds.hard_hi);
    let lo_min = bounds.soft_min_lo.clamp(bounds.hard_lo, bounds.hard_hi);
    let hi_min = bounds.soft_min_hi.clamp(bounds.hard_lo, bounds.hard_hi);

    if lo_min <= hi_min {
        return clamp_within_feasible_min((cur_c, tgt_c), (lo_min, hi_min), bounds);
    }

    // Impossible to satisfy both sides' minimum bounds simultaneously (`lo_min > hi_min`).
    // Never move deeper into an already-undersized side.
    if cur_c < hi_min {
        tgt_c.clamp(cur_c, hi_min)
    } else if cur_c > lo_min {
        tgt_c.clamp(lo_min, cur_c)
    } else {
        cur_c
    }
}

fn clamp_within_feasible_min(
    cur_tgt: (f32, f32),
    min_range: (f32, f32),
    bounds: BoundedInterval,
) -> f32 {
    let (cur_c, tgt_c) = cur_tgt;
    let (lo_min, hi_min) = min_range;
    let eff_max_lo = bounds
        .soft_max_lo
        .map_or(lo_min, |v| v.clamp(bounds.hard_lo, bounds.hard_hi));
    let eff_max_hi = bounds
        .soft_max_hi
        .map_or(hi_min, |v| v.clamp(bounds.hard_lo, bounds.hard_hi));
    let combined_lo = lo_min.max(eff_max_lo);
    let combined_hi = hi_min.min(eff_max_hi);
    if combined_lo <= combined_hi {
        return tgt_c.clamp(combined_lo, combined_hi);
    }
    let base = tgt_c.clamp(lo_min, hi_min);
    let cur_in_min = cur_c.clamp(lo_min, hi_min);
    if base > cur_in_min
        && let Some(mh) = bounds.soft_max_hi
    {
        return base.min(mh.clamp(lo_min, hi_min).max(cur_in_min));
    }
    if base < cur_in_min
        && let Some(ml) = bounds.soft_max_lo
    {
        return base.max(ml.clamp(lo_min, hi_min).min(cur_in_min));
    }
    base
}

pub(crate) fn clamp_stack_divider_upper_weight(req: StackDividerClamp) -> f32 {
    let base_min_weight = ((MIN_WINDOW_HEIGHT / req.avail_h) * req.total_stack_weight)
        .clamp(0.05, req.pair_sum * 0.45);
    let hard_lo = base_min_weight;
    let hard_hi = (req.pair_sum - base_min_weight).max(hard_lo);
    let upper_h = req.upper_hints.normalized();
    let lower_h = req.lower_hints.normalized();

    let to_weight = |px: i32| (px as f32 / req.avail_h) * req.total_stack_weight;
    let soft_min_lo = if upper_h.min_height > 0 {
        to_weight(upper_h.min_height).max(hard_lo)
    } else {
        hard_lo
    };
    let soft_min_hi = if lower_h.min_height > 0 {
        req.pair_sum - to_weight(lower_h.min_height).max(hard_lo)
    } else {
        hard_hi
    };
    let soft_max_hi = (upper_h.max_height > 0).then(|| to_weight(upper_h.max_height));
    let soft_max_lo =
        (lower_h.max_height > 0).then(|| req.pair_sum - to_weight(lower_h.max_height));

    let bounds = BoundedInterval {
        hard_lo,
        hard_hi,
        soft_min_lo,
        soft_min_hi,
        soft_max_lo,
        soft_max_hi,
    };
    clamp_bounded_value(
        ScalarStep {
            current: req.start_upper_weight,
            target: req.target_upper_weight,
        },
        bounds,
    )
}

pub(crate) fn handle_resize_focused(ctx: &mut ReduceCtx<'_, '_>, dx: f32, dy: f32) {
    let key = ctx.state.focused_workspace_key();
    let handled = layout_apply::dispatch_layout_event_for_key(
        ctx,
        key,
        &LayoutEvent::ResizeFocused { dx, dy },
    );
    if handled {
        return;
    }
    let Some(id) = ctx.state.focused else {
        return;
    };
    if apply_keyboard_resize(ctx.state, id, (dx, dy)) {
        ctx.layout_dirty = true;
        ctx.configure_dirty = true;
    }
}

pub(crate) fn handle_resize_master(ctx: &mut ReduceCtx<'_, '_>, delta: f32) {
    if !delta.is_finite() {
        return;
    }
    let key = ctx.state.focused_workspace_key();
    let cur = ctx.state.workspace_master_ratio_for_key(key);
    let effective_cur = ctx
        .state
        .clamp_master_ratio_for_size_hints(MasterRatioClamp {
            key,
            current: cur,
            target: cur,
        });
    let next = ctx
        .state
        .clamp_master_ratio_for_size_hints(MasterRatioClamp {
            key,
            current: effective_cur,
            target: effective_cur + delta,
        });
    if (next - cur).abs() > f32::EPSILON {
        ctx.state.set_workspace_master_ratio_for_key(key, next);
        ctx.layout_dirty = true;
    }
}

fn apply_keyboard_resize(state: &mut CompositorState, id: WindowId, delta: (f32, f32)) -> bool {
    let (dx, dy) = delta;
    if !dx.is_finite() || !dy.is_finite() {
        return false;
    }
    let Some((key, start_rect, hints, floating)) = state.windows.get(&id).map(|w| {
        (
            w.workspace_key(),
            w.desired_pose.rect,
            w.size_hints.normalized(),
            w.floating,
        )
    }) else {
        return false;
    };

    if floating || state.is_workspace_key_floating_layout(key) {
        return apply_keyboard_resize_floating(
            state,
            FloatingResizeRequest {
                id,
                start_rect,
                hints,
                delta,
            },
        );
    }
    if state.tiled_window_count_on_key(key) <= 1 {
        return false;
    }
    apply_keyboard_resize_tiled(
        state,
        TiledResizeRequest {
            id,
            key,
            start_rect,
            delta,
        },
    )
}

fn apply_keyboard_resize_floating(state: &mut CompositorState, req: FloatingResizeRequest) -> bool {
    let (dx, dy) = req.delta;
    let new_w = if dx.abs() <= f32::EPSILON || req.hints.is_fixed_width() {
        req.start_rect.width
    } else {
        req.hints.clamp_floating_width(req.start_rect.width + dx)
    };
    let new_h = if dy.abs() <= f32::EPSILON || req.hints.is_fixed_height() {
        req.start_rect.height
    } else {
        req.hints.clamp_floating_height(req.start_rect.height + dy)
    };
    let unchanged_w = (new_w - req.start_rect.width).abs() <= f32::EPSILON;
    let unchanged_h = (new_h - req.start_rect.height).abs() <= f32::EPSILON;
    if unchanged_w && unchanged_h {
        return false;
    }
    let new_rect = Rect::new(req.start_rect.x, req.start_rect.y, new_w, new_h);
    if let Some(win_mut) = state.windows.get_mut(&req.id) {
        win_mut.floating_rect = Some(new_rect);
        win_mut.desired_pose.rect = new_rect;
    }
    true
}

fn apply_keyboard_resize_tiled(state: &mut CompositorState, req: TiledResizeRequest) -> bool {
    let (dx, dy) = req.delta;
    let (out_size, out_top_inset) = state.output_metrics(req.key.output);
    let mut changed = false;

    if dx.abs() > f32::EPSILON {
        changed |= apply_tiled_horizontal_keyboard_delta(state, req.key, out_size.width, dx);
    }
    if dy.abs() > f32::EPSILON {
        let usable_h = (out_size.height - out_top_inset - state.outer_gap * 2).max(1);
        changed |= apply_tiled_vertical_keyboard_delta(state, req, usable_h);
    }
    changed
}

fn apply_tiled_horizontal_keyboard_delta(
    state: &mut CompositorState,
    key: WorkspaceKey,
    out_width: i32,
    dx: f32,
) -> bool {
    let usable_w = (out_width - state.outer_gap * 2).max(1);
    let avail_w = (usable_w - state.inner_gap).max(2) as f32;
    let cur = state.workspace_master_ratio_for_key(key);
    let effective_cur = state.clamp_master_ratio_for_size_hints(MasterRatioClamp {
        key,
        current: cur,
        target: cur,
    });
    let next = state.clamp_master_ratio_for_size_hints(MasterRatioClamp {
        key,
        current: effective_cur,
        target: effective_cur + dx / avail_w,
    });
    if (next - cur).abs() <= f32::EPSILON {
        return false;
    }
    state.set_workspace_master_ratio_for_key(key, next);
    true
}

fn apply_tiled_vertical_keyboard_delta(
    state: &mut CompositorState,
    req: TiledResizeRequest,
    usable_h: i32,
) -> bool {
    let probe_y = req.start_rect.y + req.start_rect.height * 0.75;
    let Some(div) = compute_stack_divider_grab(state, req.id, req.start_rect, probe_y) else {
        return false;
    };
    let avail_h = stack_divider_height(state, div, usable_h);
    let pair_sum = div.start_upper_weight + div.start_lower_weight;
    let upper_hints = state
        .windows
        .get(&div.upper)
        .map_or(WindowSizeHints::UNCONSTRAINED, |w| w.size_hints);
    let lower_hints = state
        .windows
        .get(&div.lower)
        .map_or(WindowSizeHints::UNCONSTRAINED, |w| w.size_hints);
    let delta_weight = (req.delta.1 / avail_h) * div.total_stack_weight;
    let new_upper = clamp_stack_divider_upper_weight(StackDividerClamp {
        upper_hints,
        lower_hints,
        avail_h,
        total_stack_weight: div.total_stack_weight,
        start_upper_weight: div.start_upper_weight,
        pair_sum,
        target_upper_weight: div.start_upper_weight + delta_weight,
    });
    if (new_upper - div.start_upper_weight).abs() <= f32::EPSILON {
        return false;
    }
    let new_lower = pair_sum - new_upper;
    if let Some(upper_win) = state.windows.get_mut(&div.upper) {
        upper_win.weight = new_upper;
    }
    if let Some(lower_win) = state.windows.get_mut(&div.lower) {
        lower_win.weight = new_lower;
    }
    true
}

pub(crate) const fn tiled_horizontal_ratio_sign(is_master: bool, edges: ResizeEdges) -> i8 {
    let dir = match (edges.left, edges.right) {
        (false, true) => 1,
        (true, false) => -1,
        _ => 0,
    };
    if is_master { dir } else { -dir }
}

pub(crate) const fn tiled_vertical_upper_sign(is_upper: bool, edges: ResizeEdges) -> i8 {
    let dir = match (edges.top, edges.bottom) {
        (false, true) => 1,
        (true, false) => -1,
        _ => 0,
    };
    if is_upper { dir } else { -dir }
}

pub(super) fn stack_divider_height(
    state: &CompositorState,
    div: StackDividerGrab,
    usable_h: i32,
) -> f32 {
    if let Some(upper) = state.windows.get(&div.upper)
        && state.workspace_layout_id_for_key(upper.workspace_key()) == DWINDLE_LAYOUT_ID
    {
        // Dwindle splits the remaining region, not an evenly stacked column.
        // Its lower subtree reaches the bottom of the usable workspace.
        let area = state.usable_rect_for_key(upper.workspace_key());
        let bottom = area.y + area.height - state.outer_gap as f32;
        return (bottom - upper.desired_pose.rect.y - state.inner_gap as f32).max(2.0);
    }
    let count = i32::try_from(div.stack_count).unwrap_or(2);
    let gaps = state.inner_gap.saturating_mul(count.saturating_sub(1));
    (usable_h - gaps).max(count) as f32
}

fn dwindle_divider(
    state: &CompositorState,
    stack: &[LayoutWindow],
    index: usize,
    pointer_y: f32,
) -> Option<StackDividerGrab> {
    // A side-by-side pair has no horizontal divider. Walk towards the root
    // and choose the nearest horizontal boundary along the focused tile's path.
    let pair = stack
        .windows(2)
        .take(index + 1)
        .filter_map(|pair| {
            let upper = state.windows.get(&pair[0].id)?.desired_pose.rect;
            let lower = state.windows.get(&pair[1].id)?.desired_pose.rect;
            let boundary = upper.y + upper.height;
            (lower.y >= boundary).then_some((pair, (boundary - pointer_y).abs()))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))?
        .0;
    let upper = pair[0].weight.max(0.1);
    let lower = pair[1].weight.max(0.1);
    Some(StackDividerGrab {
        upper: pair[0].id,
        lower: pair[1].id,
        start_upper_weight: upper,
        start_lower_weight: lower,
        total_stack_weight: upper + lower,
        stack_count: 2,
    })
}

pub(crate) fn compute_stack_divider_grab(
    state: &CompositorState,
    window: WindowId,
    start_rect: Rect,
    pointer_y: f32,
) -> Option<StackDividerGrab> {
    let key = state.windows.get(&window)?.workspace_key();
    let tiled: Vec<LayoutWindow> = state
        .layout_input_for_key(key)
        .windows
        .into_iter()
        .filter(|w| !w.floating)
        .collect();
    if tiled.len() < 3 {
        // Need master + at least 2 stack windows to have a horizontal stack divider.
        return None;
    }
    let stack = &tiled[1..];
    let stack_idx = stack.iter().position(|w| w.id == window)?;
    if state.workspace_layout_id_for_key(key) == DWINDLE_LAYOUT_ID {
        return dwindle_divider(state, stack, stack_idx, pointer_y);
    }
    let (upper_idx, lower_idx) = select_stack_pair(stack_idx, stack.len(), start_rect, pointer_y);

    let upper = &stack[upper_idx];
    let lower = &stack[lower_idx];
    let total_stack_weight: f32 = stack
        .iter()
        .map(|w| w.weight.max(0.1))
        .sum::<f32>()
        .max(0.1);

    Some(StackDividerGrab {
        upper: upper.id,
        lower: lower.id,
        start_upper_weight: upper.weight.max(0.1),
        start_lower_weight: lower.weight.max(0.1),
        total_stack_weight,
        stack_count: stack.len(),
    })
}

fn select_stack_pair(
    stack_idx: usize,
    stack_len: usize,
    start_rect: Rect,
    pointer_y: f32,
) -> (usize, usize) {
    if stack_idx == 0 {
        return (0, 1);
    }
    let is_last = stack_idx + 1 == stack_len;
    let in_upper_half = pointer_y < start_rect.y + start_rect.height * 0.5;
    if is_last || in_upper_half {
        (stack_idx - 1, stack_idx)
    } else {
        (stack_idx, stack_idx + 1)
    }
}
