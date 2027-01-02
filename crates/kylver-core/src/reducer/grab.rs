// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use crate::effect::Effect;
use crate::geometry::{Rect, WindowChrome, WindowId};
use crate::layout_contract::{DragKind, LayoutEvent};
use crate::output::{OutputCoreState, OutputId, WorkspaceKey};
use crate::state::{
    ActiveGrab, CompositorState, DETACH_DRAG_THRESHOLD_PX, DRAG_ACTIVE_Z, ResizeEdges,
    TiledSlotQuery, WindowState,
};

use super::ctx::ReduceCtx;
use super::{floating, grab_resize, layout_apply, monitor, window, workspace_move};

fn is_grabbable_window(
    state: &CompositorState,
    id: WindowId,
) -> Option<(WorkspaceKey, Rect, bool)> {
    if state.overview.active {
        return None;
    }
    let win = state.windows.get(&id)?;
    if win.is_hidden() || win.fullscreen {
        return None;
    }
    let key = win.workspace_key();
    if !state.is_workspace_key_visible(key) {
        return None;
    }
    Some((key, win.desired_pose.rect, win.floating))
}

fn focus_grab_origin_output(ctx: &mut ReduceCtx<'_, '_>, key: WorkspaceKey) -> OutputId {
    let origin_output = key.output;
    let can_switch = origin_output != ctx.state.focused_output
        && ctx
            .state
            .outputs
            .get(&origin_output)
            .is_some_and(OutputCoreState::is_independent);
    if can_switch {
        ctx.state.focused_output = origin_output;
        ctx.state.sync_focused_output_cache();
        ctx.effects.push(Effect::OutputFocusChanged {
            output: origin_output,
        });
    }
    origin_output
}

fn dispatch_plugin_drag_begin(
    ctx: &mut ReduceCtx<'_, '_>,
    key: WorkspaceKey,
    kind: DragKind,
    target: (WindowId, (f32, f32), Option<ResizeEdges>),
) -> bool {
    let (window_id, pointer, edges) = target;
    let (ox, oy) = ctx.state.output_layout_origin_for_output(key.output);
    let local_pointer = (pointer.0 - ox, pointer.1 - oy);
    layout_apply::dispatch_layout_event_for_key(
        ctx,
        key,
        &LayoutEvent::DragBegin {
            kind,
            window: window_id,
            pointer: local_pointer,
            edges,
        },
    )
}

fn snapshot_workspace_tiled_rects(
    state: &CompositorState,
    key: WorkspaceKey,
) -> BTreeMap<WindowId, Rect> {
    state
        .order
        .iter()
        .filter_map(|&id| {
            let w = state.windows.get(&id)?;
            (!w.is_hidden() && w.workspace_key() == key && !w.floating)
                .then_some((id, w.tiled_rect))
        })
        .collect()
}

pub(crate) fn handle_begin_move(
    ctx: &mut ReduceCtx<'_, '_>,
    window_id: WindowId,
    pointer: (f32, f32),
) {
    let Some((key, start_rect, win_floating)) = is_grabbable_window(ctx.state, window_id) else {
        return;
    };
    let origin_output = focus_grab_origin_output(ctx, key);
    let hovered_output = ctx
        .state
        .output_at(pointer.0, pointer.1)
        .or(Some(origin_output));
    let floating_layout = ctx.state.is_workspace_key_floating_layout(key);
    let was_floating = win_floating || floating_layout;
    ctx.state.focused = Some(window_id);

    let handled = if win_floating && !floating_layout {
        false
    } else {
        dispatch_plugin_drag_begin(ctx, key, DragKind::Move, (window_id, pointer, None))
    };
    let snapshot_tiled_rects = if !was_floating && !handled {
        snapshot_workspace_tiled_rects(ctx.state, key)
    } else {
        BTreeMap::new()
    };

    ctx.state.drag_plugin_handled = handled;
    ctx.state.active_grab = Some(ActiveGrab::Move {
        window: window_id,
        start_pointer: pointer,
        start_rect,
        current_pointer: pointer,
        hovered_target: None,
        was_floating,
        origin_output,
        hovered_output,
        snapshot_tiled_rects,
    });
    if handled {
        ctx.layout_dirty = true;
    } else {
        apply_active_move_pose(ctx.state);
    }
}

pub(crate) fn handle_begin_resize(
    ctx: &mut ReduceCtx<'_, '_>,
    window_id: WindowId,
    pointer: (f32, f32),
    edges: Option<ResizeEdges>,
) {
    let Some((key, start_rect, win_floating)) = is_grabbable_window(ctx.state, window_id) else {
        return;
    };
    let floating_layout = ctx.state.is_workspace_key_floating_layout(key);
    let _ = focus_grab_origin_output(ctx, key);
    let resolved_edges = edges
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| ResizeEdges::from_pointer(start_rect, pointer));

    let handled = if win_floating && !floating_layout {
        false
    } else {
        dispatch_plugin_drag_begin(
            ctx,
            key,
            DragKind::Resize,
            (window_id, pointer, Some(resolved_edges)),
        )
    };
    ctx.state.focused = Some(window_id);
    ctx.state.drag_plugin_handled = handled;

    if handled {
        if floating_layout {
            ctx.state.return_home_bookmarks.remove(&window_id);
        }
        grab_resize::start_plugin_resize_grab(
            ctx,
            window_id,
            (key, start_rect),
            (pointer, resolved_edges),
        );
        return;
    }
    let floating_mode =
        win_floating || floating_layout || ctx.state.tiled_window_count_on_key(key) <= 1;
    if floating_mode {
        grab_resize::start_floating_resize_grab(
            ctx,
            window_id,
            (key, start_rect, floating_layout),
            (pointer, resolved_edges),
        );
    } else {
        grab_resize::start_tiled_resize_grab(
            ctx.state,
            window_id,
            (key, start_rect),
            (pointer, resolved_edges),
        );
    }
}

pub(crate) fn handle_update_grab(ctx: &mut ReduceCtx<'_, '_>, pointer: (f32, f32)) {
    if ctx.state.drag_plugin_handled {
        update_plugin_grab(ctx, pointer);
        return;
    }
    match ctx.state.active_grab {
        Some(ActiveGrab::Move { .. }) => update_builtin_move_grab(ctx, pointer),
        Some(ActiveGrab::Resize { .. }) => grab_resize::update_builtin_resize_grab(ctx, pointer),
        None => {}
    }
}

fn update_plugin_grab(ctx: &mut ReduceCtx<'_, '_>, pointer: (f32, f32)) {
    let hovered_out = ctx.state.output_at(pointer.0, pointer.1);
    let drag_info = match &mut ctx.state.active_grab {
        Some(ActiveGrab::Move {
            window,
            current_pointer,
            origin_output,
            hovered_output,
            ..
        }) => {
            *current_pointer = pointer;
            *hovered_output = hovered_out;
            Some((DragKind::Move, *window, Some((*origin_output, hovered_out))))
        }
        Some(ActiveGrab::Resize {
            window,
            current_pointer,
            ..
        }) => {
            *current_pointer = pointer;
            Some((DragKind::Resize, *window, None))
        }
        None => None,
    };
    let Some((kind, window_id, cross_info)) = drag_info else {
        return;
    };
    let key = ctx.state.windows.get(&window_id).map_or_else(
        || ctx.state.focused_workspace_key(),
        WindowState::workspace_key,
    );
    let (ox, oy) = ctx.state.output_layout_origin_for_output(key.output);
    let _ = layout_apply::dispatch_layout_event_for_key(
        ctx,
        key,
        &LayoutEvent::DragUpdate {
            kind,
            window: window_id,
            pointer: (pointer.0 - ox, pointer.1 - oy),
        },
    );
    if let Some((origin_out, Some(target_out))) = cross_info
        && target_out != origin_out
    {
        ctx.state.drop_preview = ctx
            .state
            .outputs
            .get(&target_out)
            .map(OutputCoreState::usable_global_rect);
    }
}

fn update_builtin_move_grab(ctx: &mut ReduceCtx<'_, '_>, pointer: (f32, f32)) {
    let Some(ActiveGrab::Move {
        window: window_id,
        start_pointer,
        start_rect,
        was_floating,
        origin_output,
        hovered_target: prev_hovered_target,
        hovered_output: prev_hovered_output,
        snapshot_tiled_rects,
        ..
    }) = ctx.state.active_grab.clone()
    else {
        return;
    };

    let hovered_output = ctx.state.output_at(pointer.0, pointer.1);
    let target_out = hovered_output.unwrap_or(origin_output);
    let target_ws = ctx
        .state
        .outputs
        .get(&target_out)
        .filter(|o| o.is_independent())
        .map_or(ctx.state.active_workspace, |o| o.active_workspace);
    let target_key = WorkspaceKey::new(target_out, target_ws);
    let same_output = target_out == origin_output;
    let prev_same_output = prev_hovered_output.unwrap_or(origin_output) == origin_output;

    let hovered_target = resolve_move_hover_target(
        ctx.state,
        was_floating,
        same_output,
        (
            &snapshot_tiled_rects,
            TiledSlotQuery {
                key: target_key,
                pointer,
                exclude: window_id,
            },
        ),
    );
    update_cross_output_drop_preview(
        ctx.state,
        was_floating,
        (origin_output, target_out),
        hovered_target,
    );

    ctx.state.active_grab = Some(ActiveGrab::Move {
        window: window_id,
        start_pointer,
        start_rect,
        current_pointer: pointer,
        hovered_target,
        was_floating,
        origin_output,
        hovered_output,
        snapshot_tiled_rects,
    });
    let preview_changed = hovered_target != prev_hovered_target || same_output != prev_same_output;
    if !was_floating && preview_changed {
        ctx.layout_dirty = true;
    } else {
        apply_active_move_pose(ctx.state);
    }
}

fn resolve_move_hover_target(
    state: &CompositorState,
    was_floating: bool,
    same_output: bool,
    snap_query: (&BTreeMap<WindowId, Rect>, TiledSlotQuery),
) -> Option<WindowId> {
    if was_floating {
        return None;
    }
    let (snapshot, query) = snap_query;
    if same_output && !snapshot.is_empty() {
        state.tiled_slot_at_snapshot(snapshot, query)
    } else {
        state.tiled_slot_at_on(query)
    }
}

fn update_cross_output_drop_preview(
    state: &mut CompositorState,
    was_floating: bool,
    outputs: (OutputId, OutputId),
    hovered_target: Option<WindowId>,
) {
    let (origin_output, target_out) = outputs;
    if was_floating || target_out == origin_output {
        state.drop_preview = None;
        return;
    }
    state.drop_preview = hovered_target
        .and_then(|tid| state.windows.get(&tid).map(|w| w.tiled_rect))
        .or_else(|| {
            state
                .outputs
                .get(&target_out)
                .map(OutputCoreState::usable_global_rect)
        });
}

pub(crate) fn handle_end_grab(ctx: &mut ReduceCtx<'_, '_>) {
    let Some(grab) = ctx.state.active_grab.take() else {
        return;
    };
    if ctx.state.drag_plugin_handled {
        end_plugin_grab(ctx, grab);
        return;
    }
    ctx.state.drop_preview = None;
    if let ActiveGrab::Move { .. } = grab {
        end_builtin_move_grab(ctx, grab);
    }
    ctx.layout_dirty = true;
}

fn reset_grab_flags(state: &mut CompositorState) {
    state.drag_plugin_handled = false;
    state.snap_tiled_springs = false;
    state.drop_preview = None;
}

fn dispatch_plugin_drag_end(
    ctx: &mut ReduceCtx<'_, '_>,
    info: (DragKind, WindowId, (f32, f32)),
    cancelled: bool,
) {
    let (kind, window_id, pointer) = info;
    let key = ctx.state.windows.get(&window_id).map_or_else(
        || ctx.state.focused_workspace_key(),
        WindowState::workspace_key,
    );
    let (ox, oy) = ctx.state.output_layout_origin_for_output(key.output);
    let _ = layout_apply::dispatch_layout_event_for_key(
        ctx,
        key,
        &LayoutEvent::DragEnd {
            kind,
            window: window_id,
            pointer: (pointer.0 - ox, pointer.1 - oy),
            cancelled,
        },
    );
    ctx.state.drop_preview = None;
    ctx.state.snap_tiled_springs = false;
}

fn end_plugin_grab(ctx: &mut ReduceCtx<'_, '_>, grab: ActiveGrab) {
    reset_grab_flags(ctx.state);
    let (kind, window_id, pointer, cross_target) = extract_plugin_grab_end(ctx.state, &grab);
    dispatch_plugin_drag_end(ctx, (kind, window_id, pointer), cross_target.is_some());
    if matches!(
        grab,
        ActiveGrab::Move {
            was_floating: true,
            ..
        }
    ) {
        ctx.state.return_home_bookmarks.remove(&window_id);
        if cross_target.is_some() {
            end_builtin_move_grab(ctx, grab);
        }
    } else if let Some(target_out) = cross_target
        && let Some(target_ws) = ctx
            .state
            .outputs
            .get(&target_out)
            .map(|o| o.active_workspace)
    {
        let target_key = WorkspaceKey::new(target_out, target_ws);
        workspace_move::move_windows_to_key_internal(ctx, &[window_id], target_key, None);
        monitor::focus_output_internal(ctx, target_out);
        ctx.state.focused = Some(window_id);
    }
    ctx.layout_dirty = true;
}

fn extract_plugin_grab_end(
    state: &CompositorState,
    grab: &ActiveGrab,
) -> (DragKind, WindowId, (f32, f32), Option<OutputId>) {
    match *grab {
        ActiveGrab::Move {
            window,
            current_pointer,
            origin_output,
            hovered_output,
            ..
        } => {
            let target = valid_cross_output(state, origin_output, hovered_output);
            (DragKind::Move, window, current_pointer, target)
        }
        ActiveGrab::Resize {
            window,
            current_pointer,
            ..
        } => (DragKind::Resize, window, current_pointer, None),
    }
}

fn valid_cross_output(
    state: &CompositorState,
    origin: OutputId,
    hovered: Option<OutputId>,
) -> Option<OutputId> {
    hovered.filter(|&id| {
        id != origin
            && state
                .outputs
                .get(&id)
                .is_some_and(OutputCoreState::is_independent)
    })
}

fn end_builtin_move_grab(ctx: &mut ReduceCtx<'_, '_>, grab: ActiveGrab) {
    let ActiveGrab::Move {
        window: window_id,
        start_pointer,
        start_rect,
        current_pointer,
        hovered_target,
        was_floating,
        origin_output,
        hovered_output,
        ..
    } = grab
    else {
        return;
    };
    let dx = current_pointer.0 - start_pointer.0;
    let dy = current_pointer.1 - start_pointer.1;
    let moved_rect = Rect::new(
        (start_rect.x + dx).round(),
        (start_rect.y + dy).round(),
        start_rect.width.round().max(1.0),
        start_rect.height.round().max(1.0),
    );
    if let Some(target_out) = valid_cross_output(ctx.state, origin_output, hovered_output) {
        finish_cross_output_move(
            ctx,
            window_id,
            target_out,
            (was_floating, moved_rect, hovered_target),
        );
        return;
    }
    finish_same_output_move(
        ctx.state,
        window_id,
        (was_floating, moved_rect, hovered_target),
        dx.hypot(dy),
    );
}

fn set_clamped_floating_rect(
    state: &mut CompositorState,
    window_id: WindowId,
    key: WorkspaceKey,
    moved_rect: Rect,
) {
    let usable = state.usable_rect_for_key(key);
    let clamped = floating::ensure_floating_rect_visible(moved_rect, usable);
    state
        .windows
        .entry(window_id)
        .and_modify(|win| win.floating_rect = Some(clamped));
}

fn finish_cross_output_move(
    ctx: &mut ReduceCtx<'_, '_>,
    window_id: WindowId,
    target_out: OutputId,
    details: (bool, Rect, Option<WindowId>),
) {
    let (was_floating, moved_rect, hovered_target) = details;
    let target_ws = ctx.state.outputs[&target_out].active_workspace;
    let target_key = WorkspaceKey::new(target_out, target_ws);
    workspace_move::move_windows_to_key_internal(ctx, &[window_id], target_key, None);
    if was_floating {
        set_clamped_floating_rect(ctx.state, window_id, target_key, moved_rect);
    } else if let Some(target_win) = hovered_target {
        window::swap_window_order(&mut ctx.state.order, window_id, target_win);
    }
    monitor::focus_output_internal(ctx, target_out);
    ctx.state.focused = Some(window_id);
}

fn finish_same_output_move(
    state: &mut CompositorState,
    window_id: WindowId,
    details: (bool, Rect, Option<WindowId>),
    drag_distance: f32,
) {
    let (was_floating, moved_rect, hovered_target) = details;
    let key = state
        .windows
        .get(&window_id)
        .map_or_else(|| state.focused_workspace_key(), WindowState::workspace_key);
    if was_floating {
        set_clamped_floating_rect(state, window_id, key, moved_rect);
        return;
    }
    if let Some(target) = hovered_target {
        window::swap_window_order(&mut state.order, window_id, target);
        return;
    }
    if state.tiled_window_count_on_key(key) <= 1 && drag_distance >= DETACH_DRAG_THRESHOLD_PX {
        state.return_home_bookmarks.remove(&window_id);
        set_clamped_floating_rect(state, window_id, key, moved_rect);
        state
            .windows
            .entry(window_id)
            .and_modify(|win| win.floating = true);
    }
}

pub(crate) fn handle_cancel_grab(ctx: &mut ReduceCtx<'_, '_>) {
    let Some(grab) = ctx.state.active_grab.take() else {
        return;
    };
    ctx.state.drop_preview = None;
    ctx.state.snap_tiled_springs = false;
    if ctx.state.drag_plugin_handled {
        cancel_plugin_grab(ctx, &grab);
    } else if let ActiveGrab::Resize { .. } = grab {
        grab_resize::revert_builtin_resize_grab(ctx.state, grab);
    }
    ctx.layout_dirty = true;
}

fn cancel_plugin_grab(ctx: &mut ReduceCtx<'_, '_>, grab: &ActiveGrab) {
    reset_grab_flags(ctx.state);
    let (kind, window_id, pointer, _) = extract_plugin_grab_end(ctx.state, grab);
    dispatch_plugin_drag_end(ctx, (kind, window_id, pointer), true);
}

pub(crate) fn clear_grab_references_for_window(state: &mut CompositorState, id: WindowId) {
    if state.grabbed_window() == Some(id) {
        state.active_grab = None;
        reset_grab_flags(state);
        return;
    }
    match &mut state.active_grab {
        Some(ActiveGrab::Move {
            hovered_target,
            snapshot_tiled_rects,
            ..
        }) => {
            snapshot_tiled_rects.remove(&id);
            if *hovered_target == Some(id) {
                *hovered_target = None;
            }
        }
        Some(ActiveGrab::Resize { stack_divider, .. }) => {
            let involves_id = stack_divider
                .as_ref()
                .is_some_and(|div| div.upper == id || div.lower == id);
            if involves_id {
                *stack_divider = None;
            }
        }
        None => {}
    }
}

pub(crate) fn apply_active_move_pose(state: &mut CompositorState) {
    let Some(&ActiveGrab::Move {
        window: window_id,
        start_pointer,
        start_rect,
        current_pointer,
        ..
    }) = state.active_grab.as_ref()
    else {
        return;
    };

    let is_floating_ws = state
        .windows
        .get(&window_id)
        .is_some_and(|w| state.is_workspace_key_floating_layout(w.workspace_key()));

    let Some(win) = state.windows.get_mut(&window_id) else {
        return;
    };
    if win.fullscreen {
        return;
    }
    let dx = current_pointer.0 - start_pointer.0;
    let dy = current_pointer.1 - start_pointer.1;
    win.desired_pose.rect = Rect::new(
        start_rect.x + dx,
        start_rect.y + dy,
        start_rect.width,
        start_rect.height,
    );
    win.desired_pose.z_index = DRAG_ACTIVE_Z;
    win.desired_pose.opacity = 0.94;
    win.desired_pose.hidden = false;
    win.desired_pose.tab_strip = None;
    if is_floating_ws {
        win.desired_pose.chrome = WindowChrome::Titlebar;
    } else if !state.drag_plugin_handled {
        win.desired_pose.chrome = WindowChrome::None;
    }
}
