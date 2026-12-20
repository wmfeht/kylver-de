// SPDX-License-Identifier: MIT

//! Hidden Window Stash (`Mod+S`) lifecycle, unstashing, and host suspend state feedback.

use crate::effect::Effect;
use crate::geometry::WindowId;
use crate::layout_contract::LayoutEvent;
use crate::overview::OverviewItemId;
use crate::state::{CompositorState, StashSuspendState};

use super::ctx::ReduceCtx;
use super::floating::FloatingReconcileOpts;
use super::{floating, focus, grab, layout_apply, monitor, overview, window, workspace};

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
    let Some(old_ws) = ctx
        .state
        .windows
        .get(&id)
        .filter(|w| !w.stashed)
        .map(|w| w.workspace)
    else {
        return false;
    };

    let was_focused = ctx.state.focused == Some(id);
    grab::clear_grab_references_for_window(ctx.state, id);

    if let Some(win) = ctx.state.windows.get_mut(&id) {
        win.fullscreen = false;
        win.stashed = true;
        win.stash_origin_workspace = Some(old_ws);
        win.activated = false;
        win.configured_fullscreen = false;
    }

    detach_stashed_window_records(ctx.state, id, was_focused);

    let _ = layout_apply::dispatch_layout_event(ctx, old_ws, &LayoutEvent::WindowRemoved { id });

    if was_focused && !ctx.state.is_locked() {
        ctx.state.focused = focus::resolve_focus_after_loss(
            ctx.state,
            ctx.state.active_workspace,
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
    let Some((src_ws, app_id, title)) = ctx.state.windows.get(&id).filter(|w| w.stashed).map(|w| {
        (
            w.stash_origin_workspace.unwrap_or(w.workspace),
            w.app_id.clone(),
            w.title.clone(),
        )
    }) else {
        return false;
    };

    if focus_window && !ctx.state.overview.active {
        focus_unstash_destination(ctx, target_ws);
    }

    ctx.state.stash_order.retain(|w| *w != id);
    if let Some(win) = ctx.state.windows.get_mut(&id) {
        win.stashed = false;
        win.stash_origin_workspace = None;
        win.workspace = target_ws;
        win.stash_suspend_state = StashSuspendState::Active;
    }

    reconcile_unstashed_floating_rects(ctx.state, id, src_ws, target_ws);
    window::promote_window_to_primary_slot(ctx.state, id);

    let _ = layout_apply::dispatch_layout_event(
        ctx,
        target_ws,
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

fn focus_unstash_destination(ctx: &mut ReduceCtx<'_, '_>, target_ws: u32) {
    if let Some(out_id) = ctx.state.output_displaying_workspace(target_ws) {
        if out_id != ctx.state.focused_output {
            monitor::focus_output_internal(ctx, out_id);
        }
    } else if ctx.state.active_workspace != target_ws {
        workspace::switch_workspace_internal(ctx, target_ws);
    }
}

fn reconcile_unstashed_floating_rects(
    state: &mut CompositorState,
    id: WindowId,
    src_ws: u32,
    dest_ws: u32,
) {
    let src_output = state.workspace_output(src_ws);
    let dest_output = state.workspace_output(dest_ws);
    let translation = if src_output != dest_output {
        state
            .outputs
            .get(&src_output)
            .filter(|o| o.is_independent())
            .zip(
                state
                    .outputs
                    .get(&dest_output)
                    .filter(|o| o.is_independent()),
            )
            .map(|(src, dst)| (src.logical_rect, dst.logical_rect))
    } else {
        None
    };
    let opts = FloatingReconcileOpts {
        is_floating_ws: state.is_workspace_floating_layout(dest_ws),
        translation,
        usable: state.usable_rect_for_workspace(dest_ws),
        skip_pose: state.overview.active,
    };
    if let Some(win) = state.windows.get_mut(&id) {
        floating::reconcile_window_floating_rects(win, opts);
    }
}
