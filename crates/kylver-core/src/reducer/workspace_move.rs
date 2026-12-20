// SPDX-License-Identifier: MIT

//! Batch window migration between workspaces and unmapped child window relocation.

use std::collections::BTreeSet;

use crate::geometry::{Rect, WindowId};
use crate::layout_contract::{LayoutEvent, LayoutValue, MovedWindow};
use crate::state::CompositorState;

use super::ctx::ReduceCtx;
use super::floating::FloatingReconcileOpts;
use super::{floating, focus, grab, overview};

/// Request parameters for [`crate::Action::RelocateWindowToWorkspace`].
pub(crate) struct RelocateRequest {
    pub(crate) windows: Vec<WindowId>,
    pub(crate) workspace: u32,
    pub(crate) restore_focus: Option<WindowId>,
    pub(crate) restore_fullscreen: Vec<WindowId>,
    pub(crate) restore_last_fullscreen_focus: Option<WindowId>,
    pub(crate) restore_maximized: Vec<WindowId>,
    pub(crate) restore_last_maximized_focus: Option<WindowId>,
}

struct MoveBatch {
    target_ws: u32,
    moved_to_active: bool,
    moved_any: bool,
    moved_from_active: bool,
    suggested_focus: Option<WindowId>,
    moved_tiled: Vec<MovedWindow>,
    moved_floating: Vec<MovedWindow>,
}

pub(crate) fn handle_move_focused_to_workspace(ctx: &mut ReduceCtx<'_, '_>, ws: u32) {
    if let Some(focused_id) = ctx.state.focused {
        move_windows_to_workspace_internal(ctx, &[focused_id], ws.max(1), None);
    }
}

pub(crate) fn handle_relocate_window_to_workspace(
    ctx: &mut ReduceCtx<'_, '_>,
    req: RelocateRequest,
) {
    let target_ws = req.workspace.max(1);
    let moved_held_focus = ctx.prev_focus.is_some_and(|fid| req.windows.contains(&fid));
    move_windows_to_workspace_internal(ctx, &req.windows, target_ws, None);

    if !moved_held_focus || target_ws == ctx.state.active_workspace {
        return;
    }
    if ctx.state.is_locked() {
        return;
    }
    let active_ws = ctx.state.active_workspace;
    if !ctx.state.overview.active {
        restore_relocated_maximized(
            ctx,
            active_ws,
            req.restore_maximized,
            req.restore_last_maximized_focus,
        );
        restore_relocated_fullscreen(
            ctx,
            active_ws,
            req.restore_fullscreen,
            req.restore_last_fullscreen_focus,
        );
    }
    restore_relocated_focus(ctx.state, active_ws, req.restore_focus);
}

fn restore_relocated_maximized(
    ctx: &mut ReduceCtx<'_, '_>,
    active_ws: u32,
    ids: Vec<WindowId>,
    last_max_focus: Option<WindowId>,
) {
    if ids.is_empty() {
        return;
    }
    let usable = ctx.state.usable_rect_for_workspace(active_ws);
    let is_floating_ws = ctx.state.is_workspace_floating_layout(active_ws);
    for max_id in ids {
        if restore_single_maximized(ctx.state, max_id, (active_ws, is_floating_ws, usable)) {
            ctx.layout_dirty = true;
        }
    }
    let valid_last = last_max_focus.filter(|id| {
        ctx.state
            .windows
            .get(id)
            .is_some_and(|w| w.workspace == active_ws && w.maximized && !w.floating)
    });
    if let Some(lmf) = valid_last {
        ctx.state.last_maximized_focus.insert(active_ws, lmf);
    }
}

fn restore_single_maximized(
    state: &mut CompositorState,
    id: WindowId,
    ws_info: (u32, bool, Rect),
) -> bool {
    let (active_ws, is_floating_ws, usable) = ws_info;
    let Some(win) = state.windows.get_mut(&id) else {
        return false;
    };
    if win.workspace != active_ws || win.maximized {
        return false;
    }
    if win.floating || is_floating_ws {
        let pose = win.desired_pose.rect;
        let valid_pose = pose.width >= 1.0 && pose.height >= 1.0;
        win.pre_maximize_floating_rect = win.floating_rect.or_else(|| valid_pose.then_some(pose));
        win.floating_rect = Some(usable);
        win.desired_pose.rect = usable;
    }
    win.maximized = true;
    true
}

fn restore_relocated_fullscreen(
    ctx: &mut ReduceCtx<'_, '_>,
    active_ws: u32,
    ids: Vec<WindowId>,
    last_fs_focus: Option<WindowId>,
) {
    if ids.is_empty() {
        return;
    }
    for fs_id in ids {
        if restore_single_fullscreen(ctx.state, fs_id, active_ws) {
            ctx.layout_dirty = true;
        }
    }
    let valid_last = last_fs_focus.filter(|id| {
        ctx.state
            .windows
            .get(id)
            .is_some_and(|w| !w.stashed && w.workspace == active_ws && w.fullscreen)
    });
    if let Some(lff) = valid_last {
        ctx.state.last_fullscreen_focus.insert(active_ws, lff);
    }
}

fn restore_single_fullscreen(state: &mut CompositorState, id: WindowId, active_ws: u32) -> bool {
    let Some(win) = state.windows.get_mut(&id) else {
        return false;
    };
    if win.stashed || win.workspace != active_ws {
        return false;
    }
    if win.fullscreen {
        return false;
    }
    win.fullscreen = true;
    true
}

fn restore_relocated_focus(
    state: &mut CompositorState,
    active_ws: u32,
    restore_focus: Option<WindowId>,
) {
    let valid_restore = restore_focus.filter(|id| {
        state
            .windows
            .get(id)
            .is_some_and(|w| !w.stashed && w.workspace == active_ws)
    });
    if let Some(restore_id) = valid_restore {
        state.focused = Some(restore_id);
        return;
    }
    if let Some(fs_id) = focus::preferred_fullscreen_on_workspace(state, active_ws) {
        state.focused = Some(fs_id);
        return;
    }
    if !state.is_workspace_floating_layout(active_ws)
        && let Some(max_id) = focus::preferred_maximized_tiled_on_workspace(state, active_ws)
    {
        state.focused = Some(max_id);
    }
}

pub(crate) fn move_windows_to_workspace_internal(
    ctx: &mut ReduceCtx<'_, '_>,
    win_ids: &[WindowId],
    target_ws: u32,
    metadata: Option<(&str, &LayoutValue)>,
) {
    let target_ws = target_ws.max(1);
    let mut batch = relocate_windows_and_notify_sources(ctx, win_ids, target_ws);

    if batch.moved_from_active && !batch.moved_to_active {
        ensure_active_workspace_focus_valid(ctx.state, batch.suggested_focus);
    }

    notify_destination_workspace_layout(ctx, metadata, &mut batch);

    if batch.moved_any {
        finalize_workspace_move(ctx, &batch);
    }
}

fn relocate_windows_and_notify_sources(
    ctx: &mut ReduceCtx<'_, '_>,
    win_ids: &[WindowId],
    target_ws: u32,
) -> MoveBatch {
    let mut batch = MoveBatch {
        target_ws,
        moved_to_active: target_ws == ctx.state.active_workspace,
        moved_any: false,
        moved_from_active: false,
        suggested_focus: None,
        moved_tiled: Vec::new(),
        moved_floating: Vec::new(),
    };
    for &id in win_ids {
        relocate_single_window(ctx, id, &mut batch);
    }
    batch
}

fn relocate_single_window(ctx: &mut ReduceCtx<'_, '_>, id: WindowId, batch: &mut MoveBatch) {
    let target_ws = batch.target_ws;
    let Some((old_ws, is_floating, app_id, title)) = ctx.state.windows.get(&id).and_then(|win| {
        (!win.stashed && win.workspace != target_ws).then(|| {
            (
                win.workspace,
                win.floating,
                win.app_id.clone(),
                win.title.clone(),
            )
        })
    }) else {
        return;
    };

    reconcile_moved_window_geometry(ctx.state, id, (old_ws, target_ws));
    clear_moved_window_focus_records(ctx.state, id, old_ws);
    grab::clear_grab_references_for_window(ctx.state, id);

    if old_ws == ctx.state.active_workspace {
        batch.moved_from_active = true;
    }
    batch.moved_any = true;
    notify_source_workspace_removed(ctx, old_ws, id, batch);

    let entry = MovedWindow { id, app_id, title };
    if is_floating {
        batch.moved_floating.push(entry);
    } else {
        batch.moved_tiled.push(entry);
    }
}

fn notify_source_workspace_removed(
    ctx: &mut ReduceCtx<'_, '_>,
    old_ws: u32,
    id: WindowId,
    batch: &mut MoveBatch,
) {
    let Some(engine) = ctx.layout.as_deref_mut() else {
        return;
    };
    let old_input = ctx.state.layout_input_for_workspace(old_ws);
    let Ok(fx) = engine.on_event(old_ws, &LayoutEvent::WindowRemoved { id }, &old_input) else {
        return;
    };
    if old_ws == ctx.state.active_workspace
        && let Some(focus_id) = fx.focus
    {
        batch.suggested_focus = Some(focus_id);
    }
}

fn reconcile_moved_window_geometry(
    state: &mut CompositorState,
    id: WindowId,
    workspaces: (u32, u32),
) {
    let target_ws = workspaces.1;
    let cross_geom = cross_output_geometry(state, workspaces);
    let is_target_floating_ws = state.is_workspace_floating_layout(target_ws);
    let skip_pose = state.overview.active && state.overview.workspace == target_ws;

    if let Some(win) = state.windows.get_mut(&id) {
        win.workspace = target_ws;
        if let Some((src_logical, dst_logical, dst_usable)) = cross_geom {
            let opts = FloatingReconcileOpts {
                is_floating_ws: is_target_floating_ws,
                translation: Some((src_logical, dst_logical)),
                usable: dst_usable,
                skip_pose,
            };
            floating::reconcile_window_floating_rects(win, opts);
        }
    }
}

fn cross_output_geometry(
    state: &CompositorState,
    workspaces: (u32, u32),
) -> Option<(Rect, Rect, Rect)> {
    let src_out = state.workspace_output(workspaces.0);
    let dst_out = state.workspace_output(workspaces.1);
    if src_out == dst_out {
        return None;
    }
    let src = state.outputs.get(&src_out).filter(|o| o.is_independent())?;
    let dst = state.outputs.get(&dst_out).filter(|o| o.is_independent())?;
    Some((src.logical_rect, dst.logical_rect, dst.usable_global_rect()))
}

fn clear_focus_map_entry(
    map: &mut std::collections::BTreeMap<u32, WindowId>,
    ws: u32,
    id: WindowId,
) {
    if map.get(&ws) == Some(&id) {
        map.remove(&ws);
    }
}

fn clear_moved_window_focus_records(state: &mut CompositorState, id: WindowId, old_ws: u32) {
    focus::prune_window_from_focus_history(state, id);
    clear_focus_map_entry(&mut state.last_tiled_focus, old_ws, id);
    clear_focus_map_entry(&mut state.last_floating_focus, old_ws, id);
    clear_focus_map_entry(&mut state.last_fullscreen_focus, old_ws, id);
    clear_focus_map_entry(&mut state.last_maximized_focus, old_ws, id);
}

fn ensure_active_workspace_focus_valid(
    state: &mut CompositorState,
    suggested_focus: Option<WindowId>,
) {
    let active_ws = state.active_workspace;
    let active_still_valid = state.focused.is_some_and(|fid| {
        state
            .windows
            .get(&fid)
            .is_some_and(|w| !w.stashed && w.workspace == active_ws)
    });
    if !active_still_valid {
        state.focused = focus::resolve_focus_after_loss(state, active_ws, suggested_focus);
    }
}

fn notify_destination_workspace_layout(
    ctx: &mut ReduceCtx<'_, '_>,
    metadata: Option<(&str, &LayoutValue)>,
    batch: &mut MoveBatch,
) {
    if ctx.layout.is_none() {
        return;
    }
    if !batch.moved_tiled.is_empty() {
        notify_destination_tiled_batch(ctx, metadata, batch);
    }
    notify_destination_floating_windows(ctx, batch);
}

fn notify_destination_tiled_batch(
    ctx: &mut ReduceCtx<'_, '_>,
    metadata: Option<(&str, &LayoutValue)>,
    batch: &mut MoveBatch,
) {
    let target_input = ctx.state.layout_input_for_workspace(batch.target_ws);
    let matching_metadata = metadata.and_then(|(source_layout_id, meta)| {
        (source_layout_id == target_input.layout_id).then(|| meta.clone())
    });

    if let Some(meta) = matching_metadata
        && try_dispatch_moved_in_batch(ctx, (meta, &target_input), batch)
    {
        return;
    }
    dispatch_tiled_windows_individually(ctx, batch);
}

fn try_dispatch_moved_in_batch(
    ctx: &mut ReduceCtx<'_, '_>,
    meta_and_input: (LayoutValue, &crate::layout_engine::LayoutInput),
    batch: &mut MoveBatch,
) -> bool {
    let Some(engine) = ctx.layout.as_deref_mut() else {
        return false;
    };
    let (meta, target_input) = meta_and_input;
    let event = LayoutEvent::WindowsMovedIn {
        windows: batch.moved_tiled.clone(),
        metadata: Some(meta),
    };
    let Ok(fx) = engine.on_event(batch.target_ws, &event, target_input) else {
        return false;
    };
    if !fx.handled {
        return false;
    }
    if let Some(focus_id) = fx.focus {
        record_batch_focus_hint(ctx.state, focus_id, batch);
    }
    true
}

fn record_batch_focus_hint(state: &mut CompositorState, focus_id: WindowId, batch: &mut MoveBatch) {
    if batch.moved_to_active {
        batch.suggested_focus = Some(focus_id);
        return;
    }
    let target_ws = batch.target_ws;
    let valid_tiled = state
        .windows
        .get(&focus_id)
        .is_some_and(|w| !w.stashed && w.workspace == target_ws && !w.floating);
    if valid_tiled {
        state.last_tiled_focus.insert(target_ws, focus_id);
        focus::record_focus_history(state, target_ws, focus_id);
    }
}

fn moved_window_added_event(moved: MovedWindow) -> LayoutEvent {
    LayoutEvent::WindowAdded {
        id: moved.id,
        app_id: moved.app_id,
        title: moved.title,
    }
}

fn dispatch_tiled_windows_individually(ctx: &mut ReduceCtx<'_, '_>, batch: &mut MoveBatch) {
    let Some(engine) = ctx.layout.as_deref_mut() else {
        return;
    };
    let target_ws = batch.target_ws;
    let mut remaining: BTreeSet<WindowId> = batch.moved_tiled.iter().map(|w| w.id).collect();
    for moved in std::mem::take(&mut batch.moved_tiled) {
        remaining.remove(&moved.id);
        let new_input = build_partial_target_input(ctx.state, target_ws, &remaining);
        let event = moved_window_added_event(moved);
        let Ok(fx) = engine.on_event(target_ws, &event, &new_input) else {
            continue;
        };
        if batch.moved_to_active {
            batch.suggested_focus = fx.focus.or(batch.suggested_focus);
        }
    }
}

fn build_partial_target_input(
    state: &CompositorState,
    target_ws: u32,
    remaining: &BTreeSet<WindowId>,
) -> crate::layout_engine::LayoutInput {
    let mut new_input = state.layout_input_for_workspace(target_ws);
    if !remaining.is_empty() {
        new_input.windows.retain(|w| !remaining.contains(&w.id));
        for (order, win) in new_input.windows.iter_mut().enumerate() {
            win.order = order;
        }
    }
    new_input
}

fn notify_destination_floating_windows(ctx: &mut ReduceCtx<'_, '_>, batch: &mut MoveBatch) {
    let Some(engine) = ctx.layout.as_deref_mut() else {
        return;
    };
    let target_ws = batch.target_ws;
    for moved in std::mem::take(&mut batch.moved_floating) {
        let new_input = ctx.state.layout_input_for_workspace(target_ws);
        let event = moved_window_added_event(moved);
        let Ok(fx) = engine.on_event(target_ws, &event, &new_input) else {
            continue;
        };
        if batch.moved_to_active {
            batch.suggested_focus = fx.focus.or(batch.suggested_focus);
        }
    }
}

fn is_active_fullscreen(win: &crate::state::WindowState, ws: u32) -> bool {
    !win.stashed && win.workspace == ws && win.fullscreen
}

fn is_active_maximized_tiled(win: &crate::state::WindowState, ws: u32) -> bool {
    win.workspace == ws && win.maximized && !win.floating
}

fn finalize_workspace_move(ctx: &mut ReduceCtx<'_, '_>, batch: &MoveBatch) {
    let windows = &ctx.state.windows;
    ctx.state.last_fullscreen_focus.retain(|&ws, w| {
        windows
            .get(w)
            .is_some_and(|win| is_active_fullscreen(win, ws))
    });
    ctx.state.last_maximized_focus.retain(|&ws, w| {
        windows
            .get(w)
            .is_some_and(|win| is_active_maximized_tiled(win, ws))
    });
    if batch.moved_from_active || batch.moved_to_active {
        ensure_active_workspace_focus_valid(ctx.state, batch.suggested_focus);
    }
    if ctx.state.overview.active {
        overview::refresh_overview_items(ctx.state, ctx.layout);
    }
    ctx.layout_dirty = true;
}
