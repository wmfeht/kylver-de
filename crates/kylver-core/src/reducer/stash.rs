// SPDX-License-Identifier: MIT

//! Hidden Window Stash (`Mod+S`) lifecycle, unstashing, and host suspend state feedback.

use crate::effect::Effect;
use crate::geometry::WindowId;
use crate::layout_contract::LayoutEvent;
use crate::output::WorkspaceKey;
use crate::overview::{OverviewItemId, OverviewTargetAction};
use crate::state::{CompositorState, StashSuspendState, WindowState};

use super::ctx::ReduceCtx;
use super::floating::FloatingReconcileOpts;
use super::{floating, focus, grab, layout_apply, overview, overview_nav, window, workspace};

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
        let origin_ws = ctx.state.overview.origin_workspace;
        let _ = unstash_window_internal(ctx, id, origin_ws, false);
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

pub(crate) fn stash_window_internal(ctx: &mut ReduceCtx<'_, '_>, id: WindowId) -> bool {
    let Some(old_key) = ctx
        .state
        .windows
        .get(&id)
        .filter(|w| !w.stashed)
        .map(WindowState::workspace_key)
    else {
        return false;
    };

    let was_focused = ctx.state.focused == Some(id);
    grab::clear_grab_references_for_window(ctx.state, id);

    if let Some(win) = ctx.state.windows.get_mut(&id) {
        win.fullscreen = false;
        win.stashed = true;
        win.stash_origin_workspace = Some(old_key.index);
        win.stash_origin_output = Some(old_key.output);
        win.activated = false;
        win.configured_fullscreen = false;
    }

    detach_stashed_window_records(ctx.state, id, was_focused);

    let _ = layout_apply::dispatch_layout_event_for_key(
        ctx,
        old_key,
        &LayoutEvent::WindowRemoved { id },
    );

    if was_focused && !ctx.state.is_locked() {
        ctx.state.focused = focus::resolve_focus_after_loss(
            ctx.state,
            ctx.state.focused_workspace_key(),
            ctx.state.focused,
        );
    }

    ctx.effects.push(Effect::EvaluateWindowStashSuspend { id });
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

pub(crate) fn unstash_window_internal(
    ctx: &mut ReduceCtx<'_, '_>,
    id: WindowId,
    target_workspace: u32,
    focus_window: bool,
) -> bool {
    let target_ws = target_workspace.max(1);
    let target_output = ctx.state.focused_output;
    let target_key = WorkspaceKey::new(target_output, target_ws);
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
        return false;
    };

    if focus_window && !ctx.state.overview.active && ctx.state.active_workspace != target_ws {
        workspace::switch_workspace_internal(ctx, target_ws);
    }

    ctx.state.stash_order.retain(|w| *w != id);
    ctx.state.return_home_bookmarks.remove(&id);
    if let Some(win) = ctx.state.windows.get_mut(&id) {
        win.stashed = false;
        win.stash_origin_workspace = None;
        win.stash_origin_output = None;
        win.output = target_output;
        win.workspace = target_ws;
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

    if focus_window && !ctx.state.is_locked() {
        ctx.state.focused = Some(id);
    }
    if ctx.state.overview.active {
        overview::refresh_overview_items(ctx.state, ctx.layout);
    }
    ctx.layout_dirty = true;
    true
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
