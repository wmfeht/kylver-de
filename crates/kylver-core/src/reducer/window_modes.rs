// SPDX-License-Identifier: MIT

//! Window presentation mode transitions: floating, fullscreen, and maximize.

use crate::geometry::{Rect, WindowId, WindowSizeHints};
use crate::layout_contract::LayoutEvent;
use crate::state::{CompositorState, MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH, WindowState};

use super::ctx::ReduceCtx;
use super::{floating, focus, grab, layout_apply};

pub(crate) fn handle_toggle_floating(ctx: &mut ReduceCtx<'_, '_>, id: WindowId) {
    let Some((ws, is_floating)) = toggle_window_floating(ctx.state, id) else {
        return;
    };
    dispatch_floating_changed(ctx, ws, id, is_floating);
    if !ctx.state.is_workspace_visible(ws) {
        return;
    }
    if !is_floating && ctx.state.focused == Some(id) {
        ctx.check_obstructing_visibility = true;
    }
    ctx.layout_dirty = true;
}

pub(crate) fn handle_toggle_focused_floating(ctx: &mut ReduceCtx<'_, '_>) {
    let Some(id) = ctx.state.focused else {
        return;
    };
    let Some((ws, is_floating)) = toggle_window_floating(ctx.state, id) else {
        return;
    };
    dispatch_floating_changed(ctx, ws, id, is_floating);
    if !is_floating {
        ctx.check_obstructing_visibility = true;
    }
    ctx.layout_dirty = true;
}

pub(crate) fn dispatch_floating_changed(
    ctx: &mut ReduceCtx<'_, '_>,
    ws: u32,
    id: WindowId,
    is_floating: bool,
) {
    let _ = layout_apply::dispatch_layout_event(
        ctx,
        ws,
        &LayoutEvent::WindowFloatingChanged {
            id,
            floating: is_floating,
        },
    );
}

pub(crate) fn handle_toggle_fullscreen(ctx: &mut ReduceCtx<'_, '_>) {
    let Some(id) = ctx.state.focused else {
        return;
    };
    let Some((ws, now_fullscreen)) =
        ctx.state
            .windows
            .get_mut(&id)
            .filter(|w| !w.stashed)
            .map(|w| {
                w.fullscreen = !w.fullscreen;
                (w.workspace, w.fullscreen)
            })
    else {
        return;
    };
    record_fullscreen_state(ctx.state, ws, id, now_fullscreen);
    if !now_fullscreen {
        ctx.check_obstructing_visibility = true;
    }
    ctx.layout_dirty = true;
}

pub(crate) fn handle_set_fullscreen(ctx: &mut ReduceCtx<'_, '_>, id: WindowId, fullscreen: bool) {
    let Some(ws) = ctx
        .state
        .windows
        .get_mut(&id)
        .filter(|w| !w.stashed && w.fullscreen != fullscreen)
        .map(|w| {
            w.fullscreen = fullscreen;
            w.workspace
        })
    else {
        return;
    };
    record_fullscreen_state(ctx.state, ws, id, fullscreen);
    if !ctx.state.is_workspace_visible(ws) || ctx.state.overview.active {
        return;
    }
    update_focus_after_fullscreen(ctx, id, fullscreen);
    ctx.layout_dirty = true;
}

fn record_fullscreen_state(state: &mut CompositorState, ws: u32, id: WindowId, fullscreen: bool) {
    if fullscreen {
        state.last_fullscreen_focus.insert(ws, id);
        grab::clear_grab_references_for_window(state, id);
    } else if state.last_fullscreen_focus.get(&ws) == Some(&id) {
        state.last_fullscreen_focus.remove(&ws);
    }
}

fn update_focus_after_fullscreen(ctx: &mut ReduceCtx<'_, '_>, id: WindowId, fullscreen: bool) {
    if fullscreen && !ctx.state.is_locked() {
        ctx.state.focused = Some(id);
    } else if !fullscreen && ctx.state.focused == Some(id) {
        ctx.check_obstructing_visibility = true;
    }
}

pub(crate) fn handle_set_maximized(ctx: &mut ReduceCtx<'_, '_>, id: WindowId, maximized: bool) {
    set_window_maximized(ctx, id, maximized);
}

pub(crate) fn handle_toggle_maximize(ctx: &mut ReduceCtx<'_, '_>) {
    let Some(id) = ctx.state.focused else {
        return;
    };
    let Some(target) = ctx
        .state
        .windows
        .get(&id)
        .map(|w| !w.maximized || w.fullscreen)
    else {
        return;
    };
    set_window_maximized(ctx, id, target);
}

pub(crate) fn unmaximize_window_state(state: &mut CompositorState, id: WindowId) -> bool {
    let Some((ws, is_floating)) = state
        .windows
        .get(&id)
        .filter(|w| w.maximized)
        .map(|w| (w.workspace, w.floating))
    else {
        return false;
    };
    let treat_as_floating = is_floating || state.is_workspace_floating_layout(ws);
    let usable = state.usable_rect_for_workspace(ws);
    if let Some(win) = state.windows.get_mut(&id) {
        win.maximized = false;
        restore_pre_maximize_rect(win, treat_as_floating, usable);
    }
    clear_last_maximized_if(state, ws, id);
    true
}

fn clear_last_maximized_if(state: &mut CompositorState, ws: u32, id: WindowId) {
    if state.last_maximized_focus.get(&ws) == Some(&id) {
        state.last_maximized_focus.remove(&ws);
    }
}

fn restore_pre_maximize_rect(win: &mut WindowState, treat_as_floating: bool, usable: Rect) {
    if !treat_as_floating {
        win.pre_maximize_floating_rect = None;
        return;
    }
    if let Some(prev) = win.pre_maximize_floating_rect.take() {
        let restored = floating::clamp_floating_rect_to_usable(prev, usable);
        win.floating_rect = Some(restored);
        win.desired_pose.rect = restored;
    }
}

fn set_window_maximized(ctx: &mut ReduceCtx<'_, '_>, id: WindowId, maximized: bool) {
    let Some(snapshot) = ctx
        .state
        .windows
        .get(&id)
        .filter(|w| !w.stashed)
        .map(|w| (w.workspace, w.maximized, w.fullscreen, w.floating))
    else {
        return;
    };
    let (ws, was_maximized, was_fullscreen, is_floating) = snapshot;
    if maximized {
        maximize_window_internal(ctx, id, ws, (was_maximized, was_fullscreen, is_floating));
    } else if was_maximized {
        unmaximize_window_internal(ctx, id);
    }
}

fn maximize_window_internal(
    ctx: &mut ReduceCtx<'_, '_>,
    id: WindowId,
    ws: u32,
    flags: (bool, bool, bool),
) {
    let (was_maximized, was_fullscreen, is_floating) = flags;
    let treat_as_floating = is_floating || ctx.state.is_workspace_floating_layout(ws);
    let usable = ctx.state.usable_rect_for_workspace(ws);
    let changed = !was_maximized || was_fullscreen;

    if let Some(win) = ctx.state.windows.get_mut(&id) {
        apply_maximize_fields(win, was_maximized, treat_as_floating, usable);
    }
    record_fullscreen_state(ctx.state, ws, id, false);
    if !treat_as_floating {
        ctx.state.last_maximized_focus.insert(ws, id);
    }
    ctx.layout_dirty |= changed;
    maybe_focus_maximized_window(ctx, id, ws, changed);
    maybe_clear_obstructing_for_focused(ctx, id);
}

fn apply_maximize_fields(
    win: &mut WindowState,
    was_maximized: bool,
    treat_as_floating: bool,
    usable: Rect,
) {
    if !was_maximized && treat_as_floating {
        let pose = win.desired_pose.rect;
        let valid_pose = pose.width >= 1.0 && pose.height >= 1.0;
        win.pre_maximize_floating_rect = win.floating_rect.or_else(|| valid_pose.then_some(pose));
    }
    win.fullscreen = false;
    win.maximized = true;
    if treat_as_floating {
        win.floating_rect = Some(usable);
        win.desired_pose.rect = usable;
    }
}

fn maybe_focus_maximized_window(ctx: &mut ReduceCtx<'_, '_>, id: WindowId, ws: u32, changed: bool) {
    if !changed || ws != ctx.state.active_workspace {
        return;
    }
    if ctx.state.overview.active || ctx.state.is_locked() {
        return;
    }
    let modal_focused = ctx
        .state
        .focused
        .is_some_and(|fid| focus::is_modal_descendant_of(ctx.state, fid, id));
    if !modal_focused {
        ctx.state.focused = Some(id);
    }
}

fn unmaximize_window_internal(ctx: &mut ReduceCtx<'_, '_>, id: WindowId) {
    if unmaximize_window_state(ctx.state, id) {
        ctx.layout_dirty = true;
    }
    maybe_clear_obstructing_for_focused(ctx, id);
}

fn maybe_clear_obstructing_for_focused(ctx: &mut ReduceCtx<'_, '_>, id: WindowId) {
    if ctx.state.focused != Some(id) {
        return;
    }
    if ctx.state.overview.active || ctx.state.is_locked() {
        return;
    }
    if focus::exit_obstructing_visibility_for_focus(ctx.state, id) {
        ctx.layout_dirty = true;
    }
}

pub(crate) fn toggle_window_floating(
    state: &mut CompositorState,
    id: WindowId,
) -> Option<(u32, bool)> {
    let ws = state
        .windows
        .get(&id)
        .filter(|w| !w.stashed)
        .map(|w| w.workspace)?;
    grab::clear_grab_references_for_window(state, id);
    let usable = state.usable_rect_for_workspace(ws);
    let win = state.windows.get_mut(&id)?;
    win.floating = !win.floating;
    if win.floating {
        init_floating_geometry(win, usable);
    } else {
        restore_tiled_from_floating(win, usable);
    }
    let is_floating = win.floating;
    clear_last_maximized_if(state, ws, id);
    Some((ws, is_floating))
}

fn init_floating_geometry(win: &mut WindowState, usable: Rect) {
    if win.maximized {
        let base = if win.tiled_rect.width >= 1.0 && win.tiled_rect.height >= 1.0 {
            win.tiled_rect
        } else {
            win.desired_pose.rect
        };
        // A floating-layout member can already have restore bounds before becoming
        // explicitly floating (for example, when promoted to a modal dialog).
        win.pre_maximize_floating_rect.get_or_insert_with(|| {
            let rect = centered_scaled_rect(base, None, usable);
            floating::clamp_floating_rect_to_usable(rect, usable)
        });
        win.floating_rect = Some(floating::clamp_floating_rect_to_usable(
            win.desired_pose.rect,
            usable,
        ));
        return;
    }
    let hints = win.size_hints.normalized();
    let rect = win
        .floating_rect
        .unwrap_or_else(|| centered_scaled_rect(win.desired_pose.rect, Some(hints), usable));
    win.floating_rect = Some(floating::clamp_floating_rect_to_usable(rect, usable));
}

fn centered_scaled_rect(base: Rect, hints: Option<WindowSizeHints>, usable: Rect) -> Rect {
    let raw_w = (base.width * 0.75).round().max(MIN_WINDOW_WIDTH);
    let raw_h = (base.height * 0.75).round().max(MIN_WINDOW_HEIGHT);
    let (w, h) = match hints {
        Some(h_norm) => (
            h_norm
                .clamp_floating_width(raw_w)
                .min(usable.width.max(1.0)),
            h_norm
                .clamp_floating_height(raw_h)
                .min(usable.height.max(1.0)),
        ),
        None => (raw_w, raw_h),
    };
    let x = (base.x + (base.width - w) * 0.5).round();
    let y = (base.y + (base.height - h) * 0.5).round();
    Rect::new(x, y, w, h)
}

fn restore_tiled_from_floating(win: &mut WindowState, usable: Rect) {
    if let Some(prev) = win.pre_maximize_floating_rect.take() {
        win.floating_rect = Some(floating::clamp_floating_rect_to_usable(prev, usable));
    }
    win.maximized = false;
}
