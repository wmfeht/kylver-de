// SPDX-License-Identifier: MIT

//! Window lifecycle (add, remove, commit, hints, metadata, urgent, close) and workspace slot
//! ordering helpers.

use crate::action::InitialWindowPlacement;
use crate::effect::Effect;
use crate::geometry::{Rect, Size, WindowId, WindowPose, WindowSizeHints};
use crate::layout_contract::LayoutEvent;
use crate::output::{OutputId, WorkspaceKey};
use crate::overview::OverviewItemId;
use crate::state::{CompositorState, SCROLL_LAYOUT_ID, StashSuspendState, WindowState};

use super::ctx::ReduceCtx;
use super::{floating, focus, grab, layout_apply, overview};

pub(crate) fn handle_window_added(ctx: &mut ReduceCtx<'_, '_>, id: WindowId) {
    let ws = ctx.state.active_workspace;
    add_window_on_workspace_internal(ctx, id, ws);
}

pub(crate) fn handle_window_added_on_workspace(
    ctx: &mut ReduceCtx<'_, '_>,
    id: WindowId,
    workspace: u32,
) {
    add_window_on_workspace_internal(ctx, id, workspace.max(1));
}

pub(crate) fn handle_window_added_with_placement(
    ctx: &mut ReduceCtx<'_, '_>,
    id: WindowId,
    placement: InitialWindowPlacement,
) {
    if ctx.state.windows.contains_key(&id) {
        return;
    }
    let output = placement.output;
    let ws = placement.workspace.max(1);
    let key = WorkspaceKey::new(output, ws);
    let mut win = new_window_state(id, output, ws);
    win.app_id = placement.app_id;
    win.title = placement.title;
    win.size_hints = placement.size_hints;
    if let Some(rect) = placement.floating_rect {
        let usable = ctx.state.usable_rect_for_key(key);
        let clamped = floating::ensure_floating_rect_visible(rect, usable);
        win.floating = true;
        win.floating_rect = Some(clamped);
        win.desired_pose.rect = clamped;
    }
    let is_floating = win.floating;
    let app_id = win.app_id.clone();
    let title = win.title.clone();
    ctx.state.order.push(id);
    ctx.state.windows.insert(id, win);
    if let Some(parent) = placement.modal_parent {
        ctx.state.modal_parents.insert(id, parent);
    }
    ctx.preserve_obstructing |= placement.preserve_obstructing;

    if placement.focus && key == ctx.state.focused_workspace_key() && !ctx.state.is_locked() {
        ctx.state.focused = Some(id);
        if !ctx.state.overview.active
            && !ctx.preserve_obstructing
            && focus::exit_obstructing_visibility_for_focus(ctx.state, id)
        {
            ctx.layout_dirty = true;
        }
    }
    if !is_floating {
        let _ = layout_apply::dispatch_layout_event_for_key(
            ctx,
            key,
            &LayoutEvent::WindowAdded { id, app_id, title },
        );
    }
    if ctx.state.overview.active {
        overview::refresh_overview_items(ctx.state, ctx.layout);
    }
    if ctx.state.is_workspace_key_visible(key) {
        ctx.layout_dirty = true;
    }
}

pub(crate) fn handle_window_removed(ctx: &mut ReduceCtx<'_, '_>, id: WindowId) {
    let Some(removed) = ctx.state.windows.remove(&id) else {
        return;
    };
    let removed_key = removed.workspace_key();
    let was_stashed = removed.stashed;
    let was_focused = ctx.state.focused == Some(id);
    purge_removed_window_records(ctx.state, id, was_focused);
    if !was_stashed {
        let _ = layout_apply::dispatch_layout_event_for_key(
            ctx,
            removed_key,
            &LayoutEvent::WindowRemoved { id },
        );
    }
    if was_focused && !ctx.state.is_locked() {
        ctx.state.focused = focus::resolve_focus_after_loss(
            ctx.state,
            ctx.state.focused_workspace_key(),
            ctx.state.focused,
        );
    }
    if ctx.state.overview.active {
        remove_window_from_overview(ctx, id, &removed.title, &removed.app_id);
    }
    ctx.layout_dirty = true;
}

fn purge_removed_window_records(state: &mut CompositorState, id: WindowId, was_focused: bool) {
    state.order.retain(|w| *w != id);
    state.stash_order.retain(|w| *w != id);
    state.last_tiled_focus.retain(|_, w| *w != id);
    state.last_floating_focus.retain(|_, w| *w != id);
    state.last_fullscreen_focus.retain(|_, w| *w != id);
    state.last_maximized_focus.retain(|_, w| *w != id);
    focus::prune_window_from_focus_history(state, id);
    state.modal_parents.remove(&id);
    state.modal_parents.retain(|_, p| *p != id);
    state.dialog_parents.remove(&id);
    state.dialog_parents.retain(|_, p| *p != id);
    state.overview_saved_decorations.remove(&id);
    state.overview_saved_poses.remove(&id);
    state.window_decorations.remove(&id);
    state.return_home_bookmarks.remove(&id);
    state.limbo_window_monitors.remove(&id);
    if state.pre_lock_focus == Some(id) {
        state.pre_lock_focus = None;
    }
    grab::clear_grab_references_for_window(state, id);
    if was_focused {
        state.focused = None;
    }
}

fn remove_window_from_overview(
    ctx: &mut ReduceCtx<'_, '_>,
    id: WindowId,
    title: &str,
    app_id: &str,
) {
    let removed_item = OverviewItemId::Window(id);
    ctx.state.overview.all_items.retain(|w| *w != id);
    if ctx.state.overview.hovered_item.as_ref() == Some(&removed_item) {
        ctx.state.overview.hovered_item = None;
    }
    if ctx.state.overview.is_filtered() {
        overview::apply_overview_filter_for_window_change(
            ctx.state,
            ctx.layout,
            overview::OverviewWindowChange::Removed { id, title, app_id },
        );
        return;
    }
    if let Some(pos) = ctx
        .state
        .overview
        .filtered_items
        .iter()
        .position(|item| *item == removed_item)
    {
        ctx.state.overview.filtered_items.remove(pos);
        if ctx.state.overview.selected_item.as_ref() == Some(&removed_item) {
            let len = ctx.state.overview.filtered_items.len();
            ctx.state.overview.selected_item =
                (len > 0).then(|| ctx.state.overview.filtered_items[pos.min(len - 1)].clone());
            ctx.state.overview.reveal_action = None;
        }
    }
    ctx.state.overview.sync_window_mirrors();
}

pub(crate) fn handle_window_committed_size(ctx: &mut ReduceCtx<'_, '_>, id: WindowId, size: Size) {
    ctx.state
        .windows
        .entry(id)
        .and_modify(|win| win.committed_size = size);
}

pub(crate) fn handle_set_window_size_hints(
    ctx: &mut ReduceCtx<'_, '_>,
    id: WindowId,
    hints: WindowSizeHints,
) {
    if !ctx.state.set_window_size_hints(id, hints) {
        return;
    }
    if is_window_visible_on_desktop(ctx.state, id) {
        ctx.layout_dirty = true;
    }
}

pub(crate) fn handle_window_metadata_changed(
    ctx: &mut ReduceCtx<'_, '_>,
    id: WindowId,
    app_id: String,
    title: String,
) {
    let Some((prev_title, prev_app_id)) = update_window_metadata(ctx.state, id, app_id, title)
    else {
        return;
    };
    refilter_overview_after_metadata_change(ctx, id, &prev_title, &prev_app_id);
}

fn update_window_metadata(
    state: &mut CompositorState,
    id: WindowId,
    app_id: String,
    title: String,
) -> Option<(String, String)> {
    let win = state.windows.get_mut(&id)?;
    if win.app_id == app_id && win.title == title {
        return None;
    }
    let prev_title = std::mem::replace(&mut win.title, title);
    let prev_app_id = std::mem::replace(&mut win.app_id, app_id);
    Some((prev_title, prev_app_id))
}

fn refilter_overview_after_metadata_change(
    ctx: &mut ReduceCtx<'_, '_>,
    id: WindowId,
    prev_title: &str,
    prev_app_id: &str,
) {
    if !ctx.state.overview.active || !ctx.state.overview.is_filtered() {
        return;
    }
    let prev_items = ctx.state.overview.filtered_items.clone();
    let prev_selected = ctx.state.overview.selected_item.clone();
    let prev_hovered = ctx.state.overview.hovered_item.clone();
    let prev_notice = ctx.state.overview.selection_notice.clone();
    overview::apply_overview_filter_for_window_change(
        ctx.state,
        ctx.layout,
        overview::OverviewWindowChange::MetadataChanged {
            id,
            title: prev_title,
            app_id: prev_app_id,
        },
    );
    let items_changed = ctx.state.overview.filtered_items != prev_items;
    let focus_changed = ctx.state.overview.selected_item != prev_selected
        || ctx.state.overview.hovered_item != prev_hovered
        || ctx.state.overview.selection_notice != prev_notice;
    if items_changed || focus_changed {
        ctx.layout_dirty = true;
    }
}

pub(crate) fn handle_close_focused(ctx: &mut ReduceCtx<'_, '_>) {
    if let Some(id) = ctx.state.focused {
        ctx.effects.push(Effect::CloseWindow { id });
    }
}

pub(crate) fn handle_set_urgent(ctx: &mut ReduceCtx<'_, '_>, id: WindowId, urgent: bool) {
    let focused_and_visible =
        ctx.state.focused == Some(id) && is_window_visible_on_desktop(ctx.state, id);
    if urgent && focused_and_visible {
        return;
    }
    ctx.state
        .windows
        .entry(id)
        .and_modify(|win| win.urgent = urgent);
}

fn is_window_visible_on_desktop(state: &CompositorState, id: WindowId) -> bool {
    state.is_window_visible(id)
}

fn add_window_on_workspace_internal(ctx: &mut ReduceCtx<'_, '_>, id: WindowId, workspace: u32) {
    if ctx.state.windows.contains_key(&id) {
        return;
    }
    let output = ctx.state.focused_output;
    let ws = workspace.max(1);
    let key = WorkspaceKey::new(output, ws);
    ctx.state.order.push(id);
    ctx.state
        .windows
        .insert(id, new_window_state(id, output, ws));

    if key == ctx.state.focused_workspace_key() && !ctx.state.is_locked() {
        ctx.state.focused = Some(id);
        if !ctx.state.overview.active && focus::exit_obstructing_visibility_for_focus(ctx.state, id)
        {
            ctx.layout_dirty = true;
        }
    }
    let _ = layout_apply::dispatch_layout_event_for_key(
        ctx,
        key,
        &LayoutEvent::WindowAdded {
            id,
            app_id: String::new(),
            title: String::new(),
        },
    );
    if ctx.state.overview.active {
        overview::refresh_overview_items(ctx.state, ctx.layout);
    }
    if ctx.state.is_workspace_key_visible(key) {
        ctx.layout_dirty = true;
    }
}

fn new_window_state(id: WindowId, output: OutputId, workspace: u32) -> WindowState {
    WindowState {
        id,
        output,
        workspace,
        configured_size: Size::default(),
        committed_size: Size::default(),
        desired_pose: WindowPose::default(),
        tiled_rect: Rect::default(),
        floating: false,
        fullscreen: false,
        maximized: false,
        floating_rect: None,
        pre_maximize_floating_rect: None,
        weight: 1.0,
        activated: false,
        configured_tiled: false,
        configured_fullscreen: false,
        configured_maximized: false,
        configured_suspended: false,
        stashed: false,
        stash_origin_workspace: None,
        stash_origin_output: None,
        stash_origin_output_name: None,
        stash_origin_output_missing: false,
        stash_suspend_state: StashSuspendState::Active,
        urgent: false,
        app_id: String::new(),
        title: String::new(),
        size_hints: WindowSizeHints::UNCONSTRAINED,
    }
}

/// Promotes `id` on its destination workspace according to per-layout semantics.
pub(crate) fn promote_window_to_primary_slot(state: &mut CompositorState, id: WindowId) {
    let Some((key, is_floating)) = state
        .windows
        .get(&id)
        .filter(|w| !w.stashed)
        .map(|w| (w.workspace_key(), w.floating))
    else {
        return;
    };

    if is_floating || state.is_workspace_key_floating_layout(key) {
        move_to_workspace_end(state, id, key);
        return;
    }
    if state.workspace_layout_id_for_key(key) == SCROLL_LAYOUT_ID {
        if !state.order.contains(&id) {
            state.order.push(id);
        }
        return;
    }
    move_to_workspace_start(state, id, key);
}

fn move_to_workspace_end(state: &mut CompositorState, id: WindowId, key: WorkspaceKey) {
    state.order.retain(|&w| w != id);
    let insert_idx = state
        .order
        .iter()
        .rposition(|&w| is_active_window_on(state, w, key))
        .map_or(state.order.len(), |last| last + 1);
    state.order.insert(insert_idx, id);
}

fn move_to_workspace_start(state: &mut CompositorState, id: WindowId, key: WorkspaceKey) {
    state.order.retain(|&w| w != id);
    let insert_idx = state
        .order
        .iter()
        .position(|&w| is_active_window_on(state, w, key))
        .unwrap_or(state.order.len());
    state.order.insert(insert_idx, id);
}

fn is_active_window_on(state: &CompositorState, id: WindowId, key: WorkspaceKey) -> bool {
    state
        .windows
        .get(&id)
        .is_some_and(|win| !win.stashed && win.workspace_key() == key)
}

pub(crate) fn swap_window_order(order: &mut [WindowId], a: WindowId, b: WindowId) {
    let pos_a = order.iter().position(|id| *id == a);
    let pos_b = order.iter().position(|id| *id == b);
    if let (Some(ia), Some(ib)) = (pos_a, pos_b) {
        order.swap(ia, ib);
    }
}
