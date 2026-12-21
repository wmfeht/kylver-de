// SPDX-License-Identifier: MIT

//! Floating geometry clamping, cross-output rect reconciliation, and explicit floating rect
//! actions.

use crate::geometry::{Rect, WindowId};
use crate::output::OutputId;
use crate::state::{CompositorState, MIN_FLOATING_VISIBLE_X, MIN_FLOATING_VISIBLE_Y, WindowState};

use super::ctx::ReduceCtx;

/// Options controlling how a window's floating rectangles are reconciled against a usable rect.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FloatingReconcileOpts {
    pub(crate) is_floating_ws: bool,
    pub(crate) translation: Option<(Rect, Rect)>,
    pub(crate) usable: Rect,
    pub(crate) skip_pose: bool,
}

fn finite_or_clamp(val: f32, bounds: (f32, f32), fallback: f32) -> f32 {
    if val.is_finite() {
        val.clamp(bounds.0, bounds.1)
    } else {
        fallback
    }
}

/// Clamps `rect` so it fits completely inside `usable`, shrinking oversized dimensions to
/// `usable` when the window no longer fits (e.g. after an output shrinks or changes scale).
pub(crate) fn clamp_floating_rect_to_usable(rect: Rect, usable: Rect) -> Rect {
    let uw = usable.width.max(1.0);
    let uh = usable.height.max(1.0);
    let w = finite_or_clamp(rect.width, (1.0, uw), uw);
    let h = finite_or_clamp(rect.height, (1.0, uh), uh);
    let max_x = (usable.x + uw - w).max(usable.x);
    let max_y = (usable.y + uh - h).max(usable.y);
    let x = finite_or_clamp(rect.x, (usable.x, max_x), usable.x);
    let y = finite_or_clamp(rect.y, (usable.y, max_y), usable.y);
    Rect::new(x, y, w, h)
}

/// Ensures at least a grabbable portion of `rect` (including its top edge) stays within `usable`
/// without snapping windows that are only partially near the left, right, or bottom edge.
pub(crate) fn ensure_floating_rect_visible(rect: Rect, usable: Rect) -> Rect {
    let uw = usable.width.max(1.0);
    let uh = usable.height.max(1.0);
    let w = if rect.width.is_finite() {
        rect.width.max(1.0)
    } else {
        uw
    };
    let h = if rect.height.is_finite() {
        rect.height.max(1.0)
    } else {
        uh
    };
    let vis_x = MIN_FLOATING_VISIBLE_X.min(w).min(uw);
    let vis_y = MIN_FLOATING_VISIBLE_Y.min(h).min(uh);
    let min_x = usable.x + vis_x - w;
    let max_x = usable.x + uw - vis_x;
    let min_y = usable.y;
    let max_y = (usable.y + uh - vis_y).max(min_y);
    let x = finite_or_clamp(rect.x, (min_x, max_x), usable.x);
    let y = finite_or_clamp(rect.y, (min_y, max_y), usable.y);
    Rect::new(x, y, w, h)
}

fn translate_rect_between_outputs(rect: Rect, from_to: (Rect, Rect), to_usable: Rect) -> Rect {
    let (from_logical, to_logical) = from_to;
    let shifted = Rect::new(
        rect.x + (to_logical.x - from_logical.x),
        rect.y + (to_logical.y - from_logical.y),
        rect.width,
        rect.height,
    );
    clamp_floating_rect_to_usable(shifted, to_usable)
}

fn adjust_rect_for_opts(rect: Rect, opts: FloatingReconcileOpts) -> Rect {
    match opts.translation {
        Some(from_to) => translate_rect_between_outputs(rect, from_to, opts.usable),
        None => clamp_floating_rect_to_usable(rect, opts.usable),
    }
}

pub(crate) fn reconcile_window_floating_rects(win: &mut WindowState, opts: FloatingReconcileOpts) {
    let is_floating_effective = win.floating || opts.is_floating_ws;
    let should_update_pose = !opts.skip_pose && is_floating_effective && !win.fullscreen;

    if let Some(rect) = win.floating_rect {
        let updated = if win.maximized && is_floating_effective {
            opts.usable
        } else {
            adjust_rect_for_opts(rect, opts)
        };
        win.floating_rect = Some(updated);
        if should_update_pose {
            win.desired_pose.rect = updated;
        }
    }
    if let Some(pre) = win.pre_maximize_floating_rect {
        win.pre_maximize_floating_rect = Some(adjust_rect_for_opts(pre, opts));
    }
}

pub(crate) fn reconcile_workspace_floating_rects(
    state: &mut CompositorState,
    workspace: u32,
    translation: Option<(Rect, Rect)>,
    usable: Rect,
) {
    let opts = FloatingReconcileOpts {
        is_floating_ws: state.is_workspace_floating_layout(workspace),
        translation,
        usable,
        skip_pose: state.overview.active,
    };
    for win in state.windows.values_mut() {
        if !win.stashed && win.workspace == workspace {
            reconcile_window_floating_rects(win, opts);
        }
    }
}

pub(crate) fn reconcile_output_floating_rects(
    state: &mut CompositorState,
    output_id: OutputId,
    prev_logical: Option<Rect>,
    exclude_workspace: Option<u32>,
) {
    let Some((new_logical, new_usable)) = state
        .outputs
        .get(&output_id)
        .filter(|o| o.is_independent())
        .map(|o| (o.logical_rect, o.usable_global_rect()))
    else {
        return;
    };
    let translation = prev_logical.map(|from| (from, new_logical));
    let skip_pose = state.overview.active;
    let ids: Vec<(WindowId, u32)> = state
        .windows
        .values()
        .filter(|w| {
            !w.stashed
                && exclude_workspace != Some(w.workspace)
                && state.workspace_output(w.workspace) == output_id
        })
        .map(|w| (w.id, w.workspace))
        .collect();
    for (id, ws) in ids {
        let opts = FloatingReconcileOpts {
            is_floating_ws: state.is_workspace_floating_layout(ws),
            translation,
            usable: new_usable,
            skip_pose,
        };
        if let Some(win) = state.windows.get_mut(&id) {
            reconcile_window_floating_rects(win, opts);
        }
    }
}

pub(crate) fn reconcile_focused_output_floating_rects(state: &mut CompositorState) {
    if !state.outputs.is_empty() {
        reconcile_output_floating_rects(state, state.focused_output, None, None);
        return;
    }
    let usable = state.usable_rect_for_workspace(state.active_workspace);
    let overview_ws = state.overview.active.then_some(state.overview.workspace);
    let ids: Vec<(WindowId, u32)> = state
        .windows
        .values()
        .map(|w| (w.id, w.workspace))
        .collect();
    for (id, ws) in ids {
        let opts = FloatingReconcileOpts {
            is_floating_ws: state.is_workspace_floating_layout(ws),
            translation: None,
            usable,
            skip_pose: overview_ws == Some(ws),
        };
        if let Some(win) = state.windows.get_mut(&id) {
            reconcile_window_floating_rects(win, opts);
        }
    }
}

pub(crate) fn handle_set_floating_rect(ctx: &mut ReduceCtx<'_, '_>, id: WindowId, rect: Rect) {
    let Some((ws, is_stashed, was_floating)) = ctx
        .state
        .windows
        .get(&id)
        .map(|w| (w.workspace, w.stashed, w.floating))
    else {
        return;
    };
    let usable = ctx.state.usable_rect_for_workspace(ws);
    let clamped = ensure_floating_rect_visible(rect, usable);
    let is_visible_ws = !is_stashed && ctx.state.is_workspace_visible(ws);
    let update_pose = !ctx.state.overview.active && !is_stashed;
    if let Some(win) = ctx.state.windows.get_mut(&id) {
        win.floating = true;
        win.maximized = false;
        win.pre_maximize_floating_rect = None;
        win.floating_rect = Some(clamped);
        if update_pose {
            win.desired_pose.rect = clamped;
            ctx.layout_dirty |= is_visible_ws;
        }
    }
    if ctx.state.last_maximized_focus.get(&ws) == Some(&id) {
        ctx.state.last_maximized_focus.remove(&ws);
    }
    if !was_floating && !is_stashed {
        super::window_modes::dispatch_floating_changed(ctx, ws, id, true);
    }
}

fn can_update_floating_rect(state: &CompositorState, win: &WindowState) -> bool {
    if win.fullscreen || win.maximized {
        return false;
    }
    win.floating || state.is_workspace_floating_layout(win.workspace)
}

pub(crate) fn handle_update_floating_rect(ctx: &mut ReduceCtx<'_, '_>, id: WindowId, rect: Rect) {
    let Some((ws, is_stashed)) = ctx
        .state
        .windows
        .get(&id)
        .filter(|w| can_update_floating_rect(ctx.state, w))
        .map(|w| (w.workspace, w.stashed))
    else {
        return;
    };
    let usable = ctx.state.usable_rect_for_workspace(ws);
    let clamped = ensure_floating_rect_visible(rect, usable);
    let is_visible_ws = !is_stashed && ctx.state.is_workspace_visible(ws);
    let update_pose = !ctx.state.overview.active && !is_stashed;
    if let Some(win) = ctx.state.windows.get_mut(&id) {
        win.floating_rect = Some(clamped);
        if update_pose {
            win.desired_pose.rect = clamped;
            ctx.layout_dirty |= is_visible_ws;
        }
    }
}
