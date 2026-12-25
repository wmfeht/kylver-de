// SPDX-License-Identifier: MIT

//! Hidden Window Stash (`Mod+S`) lifecycle, unstashing, and host suspend state feedback.

use crate::effect::Effect;
use crate::geometry::WindowId;
use crate::layout_contract::LayoutEvent;
use crate::output::WorkspaceKey;
use crate::overview::{OverviewItemId, OverviewTargetAction};
use crate::state::{CompositorState, MAX_MODAL_ANCESTOR_HOPS, StashSuspendState, WindowState};

use super::ctx::ReduceCtx;
use super::floating::FloatingReconcileOpts;
use super::{
    floating, focus, grab, layout_apply, monitor, overview, overview_nav, window, workspace,
};

pub(crate) fn handle_stash_focused(ctx: &mut ReduceCtx<'_, '_>) {
    if let Some(id) = ctx.state.focused {
        let _ = stash_window_internal(ctx, id);
    }
}

pub(crate) fn handle_stash_window(ctx: &mut ReduceCtx<'_, '_>, id: WindowId) {
    let _ = stash_window_internal(ctx, id);
}

pub(crate) fn handle_unstash_window(
    ctx: &mut ReduceCtx<'_, '_>,
    id: WindowId,
    target_workspace: u32,
) {
    let focus_window = !ctx.state.overview.active;
    if !unstash_window_internal(ctx, id, target_workspace, focus_window) {
        return;
    }
    if focus_window && !ctx.state.is_locked() {
        ctx.force_focus_event = true;
    }
}

pub(crate) fn handle_toggle_stash_selected_in_overview(ctx: &mut ReduceCtx<'_, '_>) {
    if !ctx.state.overview.active {
        return;
    }
    let Some(OverviewItemId::Window(id)) = ctx.state.overview.selected_item else {
        return;
    };
    let scroll = (ctx.state.overview.camera_x, ctx.state.overview.camera_y);
    if !ctx.state.is_overview_selected_window_in_viewport(scroll) {
        overview_nav::reveal_selected_overview_item(ctx, OverviewTargetAction::Stash);
        return;
    }
    ctx.state.overview.reveal_action = None;
    if ctx.state.is_window_stashed(id) {
        if ctx
            .state
            .stash_restore_plan(id)
            .is_some_and(|p| p.destination_missing())
        {
            return;
        }
        let target_key = WorkspaceKey::new(
            ctx.state.overview.origin_output,
            ctx.state.overview.origin_workspace.max(1),
        );
        let _ = unstash_group_to_key(ctx, id, target_key, false);
    } else {
        let _ = stash_window_internal(ctx, id);
    }
}

pub(crate) fn handle_window_suspend_state_changed(
    ctx: &mut ReduceCtx<'_, '_>,
    id: WindowId,
    suspend_state: StashSuspendState,
) {
    if let Some(win) = ctx.state.windows.get_mut(&id) {
        win.stash_suspend_state = suspend_state;
        win.configured_suspended = matches!(
            suspend_state,
            StashSuspendState::WaylandSuspended | StashSuspendState::ProcessFrozen
        );
    }
    if ctx.state.overview.active {
        ctx.layout_dirty = true;
    }
}

fn modal_group_neighbors(state: &CompositorState, cur: WindowId) -> Vec<WindowId> {
    let mut neighbors = Vec::new();
    if let Some(&parent) = state.modal_parents.get(&cur) {
        neighbors.push(parent);
    }
    for (&child, &parent) in &state.modal_parents {
        if parent == cur {
            neighbors.push(child);
        }
    }
    neighbors
}

fn collect_modal_stash_group(
    state: &CompositorState,
    root: WindowId,
    want_stashed: bool,
) -> Vec<WindowId> {
    let Some(root_key) = state
        .windows
        .get(&root)
        .filter(|w| w.stashed == want_stashed)
        .map(WindowState::workspace_key)
    else {
        return Vec::new();
    };
    if state.modal_parents.is_empty() {
        return vec![root];
    }
    let mut group = vec![root];
    let mut cursor = 0;
    while cursor < group.len() {
        let cur = group[cursor];
        cursor += 1;
        for next in modal_group_neighbors(state, cur) {
            let eligible = !group.contains(&next)
                && state
                    .windows
                    .get(&next)
                    .is_some_and(|w| w.stashed == want_stashed && w.workspace_key() == root_key);
            if eligible {
                group.push(next);
            }
        }
    }
    sort_modal_group_topologically(state, &mut group);
    group
}

fn modal_depth_in_group(state: &CompositorState, id: WindowId, group: &[WindowId]) -> usize {
    let mut depth = 0;
    let mut cur = id;
    for _ in 0..group.len() {
        let Some(&parent) = state.modal_parents.get(&cur) else {
            break;
        };
        if parent == id || !group.contains(&parent) {
            break;
        }
        depth += 1;
        cur = parent;
    }
    depth
}

fn sort_modal_group_topologically(state: &CompositorState, group: &mut [WindowId]) {
    if group.len() <= 1 {
        return;
    }
    let snapshot = group.to_vec();
    group.sort_by_key(|&id| (modal_depth_in_group(state, id, &snapshot), id));
}

fn order_rank(state: &CompositorState, id: WindowId) -> usize {
    state.order.iter().position(|&w| w == id).unwrap_or(0)
}

fn highest_active_modal_child(
    state: &CompositorState,
    parent: WindowId,
    target_key: WorkspaceKey,
    visited: &[WindowId],
) -> Option<WindowId> {
    state
        .modal_parents
        .iter()
        .filter_map(|(&child, &p)| (p == parent && !visited.contains(&child)).then_some(child))
        .filter(|&child| {
            state
                .windows
                .get(&child)
                .is_some_and(|w| !w.stashed && w.workspace_key() == target_key)
        })
        .max_by_key(|&child| (order_rank(state, child), child))
}

fn resolve_unstash_focus_target(
    state: &CompositorState,
    id: WindowId,
    target_key: WorkspaceKey,
) -> WindowId {
    let mut visited = vec![id];
    let mut current = id;
    for _ in 0..MAX_MODAL_ANCESTOR_HOPS {
        let Some(child) = highest_active_modal_child(state, current, target_key, &visited) else {
            break;
        };
        visited.push(child);
        current = child;
    }
    current
}

fn stash_single_window(ctx: &mut ReduceCtx<'_, '_>, id: WindowId) {
    let Some(old_key) = ctx
        .state
        .windows
        .get(&id)
        .filter(|w| !w.stashed)
        .map(WindowState::workspace_key)
    else {
        return;
    };

    let was_focused = ctx.state.focused == Some(id);
    let origin_output = ctx.state.outputs.get(&old_key.output);
    let origin_output_name = origin_output.map(|o| o.name.clone());
    let origin_output_missing =
        !origin_output.is_some_and(crate::output::OutputCoreState::is_independent);
    grab::clear_grab_references_for_window(ctx.state, id);

    if let Some(win) = ctx.state.windows.get_mut(&id) {
        win.fullscreen = false;
        win.stashed = true;
        win.stash_origin_workspace = Some(old_key.index);
        win.stash_origin_output = Some(old_key.output);
        win.stash_origin_output_name = origin_output_name;
        win.stash_origin_output_missing = origin_output_missing;
        win.activated = false;
        win.configured_fullscreen = false;
    }

    detach_stashed_window_records(ctx.state, id, was_focused);
    let _ = layout_apply::dispatch_layout_event_for_key(
        ctx,
        old_key,
        &LayoutEvent::WindowRemoved { id },
    );
    ctx.effects.push(Effect::EvaluateWindowStashSuspend { id });
}

pub(crate) fn stash_window_internal(ctx: &mut ReduceCtx<'_, '_>, id: WindowId) -> bool {
    let group = collect_modal_stash_group(ctx.state, id, false);
    if group.is_empty() {
        return false;
    }
    let was_focused = ctx.state.focused.is_some_and(|fid| group.contains(&fid));
    for &wid in &group {
        stash_single_window(ctx, wid);
    }

    if was_focused && !ctx.state.is_locked() {
        ctx.state.focused = focus::resolve_focus_after_loss(
            ctx.state,
            ctx.state.focused_workspace_key(),
            ctx.state.focused,
        );
    }

    if ctx.state.overview.active {
        overview::refresh_overview_items(ctx.state, ctx.layout);
    }
    ctx.layout_dirty = true;
    true
}

fn detach_stashed_window_records(state: &mut CompositorState, id: WindowId, was_focused: bool) {
    state.order.retain(|w| *w != id);
    state.last_tiled_focus.retain(|_, w| *w != id);
    state.last_floating_focus.retain(|_, w| *w != id);
    state.last_fullscreen_focus.retain(|_, w| *w != id);
    state.last_maximized_focus.retain(|_, w| *w != id);
    focus::prune_window_from_focus_history(state, id);
    if !state.stash_order.contains(&id) {
        state.stash_order.push(id);
    }
    if was_focused {
        state.focused = None;
    }
}

fn unstash_single_window(ctx: &mut ReduceCtx<'_, '_>, id: WindowId, target_key: WorkspaceKey) {
    let Some((src_key, app_id, title)) =
        ctx.state.windows.get(&id).filter(|w| w.stashed).map(|w| {
            (
                WorkspaceKey::new(
                    w.stash_origin_output.unwrap_or(w.output),
                    w.stash_origin_workspace.unwrap_or(w.workspace),
                ),
                w.app_id.clone(),
                w.title.clone(),
            )
        })
    else {
        return;
    };

    ctx.state.stash_order.retain(|w| *w != id);
    ctx.state.return_home_bookmarks.remove(&id);
    if let Some(win) = ctx.state.windows.get_mut(&id) {
        win.stashed = false;
        win.stash_origin_workspace = None;
        win.stash_origin_output = None;
        win.stash_origin_output_name = None;
        win.stash_origin_output_missing = false;
        win.output = target_key.output;
        win.workspace = target_key.index;
        win.stash_suspend_state = StashSuspendState::Active;
    }

    reconcile_unstashed_floating_rects(ctx.state, id, src_key, target_key);
    window::promote_window_to_primary_slot(ctx.state, id);

    let _ = layout_apply::dispatch_layout_event_for_key(
        ctx,
        target_key,
        &LayoutEvent::WindowAdded { id, app_id, title },
    );

    ctx.effects.push(Effect::ResumeStashedWindow { id });
}

fn should_switch_workspace_for_unstash(
    state: &CompositorState,
    target_ws: u32,
    focus_window: bool,
) -> bool {
    focus_window && !state.overview.active && state.active_workspace != target_ws
}

fn apply_unstash_focus(
    ctx: &mut ReduceCtx<'_, '_>,
    id: WindowId,
    target_key: WorkspaceKey,
    focus_window: bool,
) {
    if !focus_window || ctx.state.is_locked() {
        return;
    }
    ctx.state.focused = Some(resolve_unstash_focus_target(ctx.state, id, target_key));
}

fn unstash_group_to_key(
    ctx: &mut ReduceCtx<'_, '_>,
    id: WindowId,
    target_key: WorkspaceKey,
    focus_window: bool,
) -> bool {
    let group = collect_modal_stash_group(ctx.state, id, true);
    if group.is_empty() {
        return false;
    }
    if focus_window && !ctx.state.overview.active {
        if ctx.state.focused_output != target_key.output {
            monitor::focus_output_internal(ctx, target_key.output);
        }
        if ctx.state.active_workspace_on(target_key.output) != target_key.index {
            workspace::switch_workspace_on_output_internal(
                ctx,
                target_key.output,
                target_key.index,
            );
        }
    }
    for &wid in &group {
        unstash_single_window(ctx, wid, target_key);
    }
    apply_unstash_focus(ctx, id, target_key, focus_window);
    if ctx.state.overview.active {
        overview::refresh_overview_items(ctx.state, ctx.layout);
    }
    ctx.layout_dirty = true;
    true
}

pub(crate) fn unstash_window_to_origin_internal(
    ctx: &mut ReduceCtx<'_, '_>,
    id: WindowId,
    focus_window: bool,
) -> bool {
    let Some(plan) = ctx.state.stash_restore_plan(id) else {
        return false;
    };
    let Some(target_key) = plan.origin_target_key else {
        return false;
    };
    unstash_group_to_key(ctx, id, target_key, focus_window)
}

pub(crate) fn unstash_window_internal(
    ctx: &mut ReduceCtx<'_, '_>,
    id: WindowId,
    target_workspace: u32,
    focus_window: bool,
) -> bool {
    let target_ws = target_workspace.max(1);
    let target_key = WorkspaceKey::new(ctx.state.focused_output, target_ws);
    if should_switch_workspace_for_unstash(ctx.state, target_ws, focus_window) {
        workspace::switch_workspace_internal(ctx, target_ws);
    }
    unstash_group_to_key(ctx, id, target_key, focus_window)
}

fn reconcile_unstashed_floating_rects(
    state: &mut CompositorState,
    id: WindowId,
    src_key: WorkspaceKey,
    dest_key: WorkspaceKey,
) {
    let translation = if src_key.output != dest_key.output {
        state
            .outputs
            .get(&src_key.output)
            .filter(|o| o.is_independent())
            .zip(
                state
                    .outputs
                    .get(&dest_key.output)
                    .filter(|o| o.is_independent()),
            )
            .map(|(src, dst)| (src.logical_rect, dst.logical_rect))
    } else {
        None
    };
    let opts = FloatingReconcileOpts {
        is_floating_ws: state.is_workspace_key_floating_layout(dest_key),
        translation,
        usable: state.usable_rect_for_key(dest_key),
        skip_pose: state.overview.active,
    };
    if let Some(win) = state.windows.get_mut(&id) {
        floating::reconcile_window_floating_rects(win, opts);
    }
}
