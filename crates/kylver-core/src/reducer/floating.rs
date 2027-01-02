// SPDX-License-Identifier: MIT

use crate::geometry::{Rect, WindowChrome, WindowId};
use crate::output::{OutputId, WorkspaceKey};
use crate::state::{
    CompositorState, DRAG_ACTIVE_Z, MIN_FLOATING_VISIBLE_X, MIN_FLOATING_VISIBLE_Y, WindowState,
};

use super::ctx::ReduceCtx;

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

pub fn clamp_floating_rect_to_usable(rect: Rect, usable: Rect) -> Rect {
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

pub(crate) fn reconcile_output_floating_rects(
    state: &mut CompositorState,
    output_id: OutputId,
    prev_logical: Option<Rect>,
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
    let ids: Vec<(WindowId, WorkspaceKey)> = state
        .windows
        .values()
        .filter(|w| !w.stashed && w.output == output_id)
        .map(|w| (w.id, w.workspace_key()))
        .collect();
    for (id, key) in ids {
        let opts = FloatingReconcileOpts {
            is_floating_ws: state.is_workspace_key_floating_layout(key),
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
        reconcile_output_floating_rects(state, state.focused_output, None);
        return;
    }
    let usable = state.usable_rect_for_output(state.focused_output);
    let overview_ws = state.overview.active.then_some(state.overview.workspace);
    let ids: Vec<(WindowId, WorkspaceKey)> = state
        .windows
        .values()
        .map(|w| (w.id, w.workspace_key()))
        .collect();
    for (id, key) in ids {
        let opts = FloatingReconcileOpts {
            is_floating_ws: state.is_workspace_key_floating_layout(key),
            translation: None,
            usable,
            skip_pose: overview_ws == Some(key.index),
        };
        if let Some(win) = state.windows.get_mut(&id) {
            reconcile_window_floating_rects(win, opts);
        }
    }
}

pub(crate) fn handle_set_floating_rect(ctx: &mut ReduceCtx<'_, '_>, id: WindowId, rect: Rect) {
    let Some((key, is_hidden, was_floating)) = ctx
        .state
        .windows
        .get(&id)
        .map(|w| (w.workspace_key(), w.is_hidden(), w.floating))
    else {
        return;
    };
    ctx.state.return_home_bookmarks.remove(&id);
    let usable = ctx.state.usable_rect_for_key(key);
    let clamped = ensure_floating_rect_visible(rect, usable);
    let is_visible_ws = !is_hidden && ctx.state.is_workspace_key_visible(key);
    let update_pose = !ctx.state.overview.active && !is_hidden;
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
    if ctx.state.last_maximized_focus.get(&key) == Some(&id) {
        ctx.state.last_maximized_focus.remove(&key);
    }
    if !was_floating && !is_hidden {
        super::window_modes::dispatch_floating_changed(ctx, key, id, true);
    }
}

fn can_update_floating_rect(state: &CompositorState, win: &WindowState) -> bool {
    if win.fullscreen || win.maximized {
        return false;
    }
    win.floating || state.is_workspace_key_floating_layout(win.workspace_key())
}

pub(crate) fn handle_update_floating_rect(ctx: &mut ReduceCtx<'_, '_>, id: WindowId, rect: Rect) {
    let Some((key, is_hidden)) = ctx
        .state
        .windows
        .get(&id)
        .filter(|w| can_update_floating_rect(ctx.state, w))
        .map(|w| (w.workspace_key(), w.is_hidden()))
    else {
        return;
    };
    let usable = ctx.state.usable_rect_for_key(key);
    ctx.state.return_home_bookmarks.remove(&id);
    let clamped = ensure_floating_rect_visible(rect, usable);
    let is_visible_ws = !is_hidden && ctx.state.is_workspace_key_visible(key);
    let update_pose = !ctx.state.overview.active && !is_hidden;
    if let Some(win) = ctx.state.windows.get_mut(&id) {
        win.floating_rect = Some(clamped);
        if update_pose {
            win.desired_pose.rect = clamped;
            ctx.layout_dirty |= is_visible_ws;
        }
    }
}

fn is_finite_rect(rect: Rect) -> bool {
    rect.x.is_finite() && rect.y.is_finite() && rect.width.is_finite() && rect.height.is_finite()
}

fn resolve_drag_target_key(
    state: &CompositorState,
    old_key: WorkspaceKey,
    target_output: Option<OutputId>,
) -> Option<WorkspaceKey> {
    let out_id = target_output.filter(|&id| id != old_key.output)?;
    let out = state.outputs.get(&out_id).filter(|o| o.is_independent())?;
    Some(WorkspaceKey::new(out_id, out.active_workspace))
}

pub(crate) fn apply_dragged_floating_pose(state: &mut CompositorState, id: WindowId, rect: Rect) {
    let is_floating_ws = state
        .windows
        .get(&id)
        .is_some_and(|w| state.is_workspace_key_floating_layout(w.workspace_key()));
    let Some(win) = state.windows.get_mut(&id) else {
        return;
    };
    if win.is_hidden() || win.fullscreen {
        return;
    }
    win.floating_rect = Some(rect);
    win.desired_pose.rect = rect;
    win.desired_pose.z_index = DRAG_ACTIVE_Z;
    win.desired_pose.hidden = false;
    win.desired_pose.tab_strip = None;
    win.desired_pose.chrome = if is_floating_ws {
        WindowChrome::Titlebar
    } else {
        WindowChrome::None
    };
}

pub(crate) fn handle_update_dragged_floating_window(
    ctx: &mut ReduceCtx<'_, '_>,
    id: WindowId,
    raw_rect: Rect,
    target_output: Option<OutputId>,
) {
    if ctx.state.overview.active || !is_finite_rect(raw_rect) {
        return;
    }
    let Some((old_key, was_floating, was_maximized)) = ctx
        .state
        .windows
        .get(&id)
        .filter(|w| !w.is_hidden() && !w.fullscreen)
        .map(|w| (w.workspace_key(), w.floating, w.maximized))
    else {
        return;
    };
    let rect = Rect::new(
        raw_rect.x,
        raw_rect.y,
        raw_rect.width.max(1.0),
        raw_rect.height.max(1.0),
    );
    let moved_key = resolve_drag_target_key(ctx.state, old_key, target_output);
    ctx.state.return_home_bookmarks.remove(&id);
    if !was_floating {
        super::window_modes::dispatch_floating_changed(ctx, old_key, id, true);
    }
    if let Some(new_key) = moved_key {
        super::workspace_move::clear_moved_window_focus_records(ctx.state, id, old_key);
        if let Some(win) = ctx.state.windows.get_mut(&id) {
            win.output = new_key.output;
            win.workspace = new_key.index;
        }
        super::workspace_move::ensure_active_workspace_focus_valid(ctx.state, None);
    }
    if let Some(win) = ctx.state.windows.get_mut(&id) {
        win.floating = true;
        win.maximized = false;
        win.pre_maximize_floating_rect = None;
    }
    let final_key = moved_key.unwrap_or(old_key);
    if ctx.state.last_maximized_focus.get(&final_key) == Some(&id) {
        ctx.state.last_maximized_focus.remove(&final_key);
    }
    apply_dragged_floating_pose(ctx.state, id, rect);
    ctx.layout_dirty |= !was_floating || was_maximized || moved_key.is_some();
    ctx.raise_dragged_window = Some((id, rect));
}
