// SPDX-License-Identifier: MIT

use crate::effect::Effect;
use crate::overview::{
    MAX_PENDING_OVERVIEW_LAUNCHES, OverviewItemId, OverviewLaunchAttempt, OverviewLaunchFailure,
};
use crate::state::CompositorState;

use super::ctx::ReduceCtx;
use super::overview::{
    OverviewOrigin, apply_overview_filter, cancel_active_grab_for_overview, refresh_overview_items,
    reset_overview_state_fields, restore_overview_origin_context,
    restore_overview_saved_decorations,
};

fn resolve_app_label(state: &CompositorState, desktop_id: &str) -> String {
    state
        .app_catalog
        .iter()
        .find(|entry| entry.desktop_id == desktop_id)
        .map(|entry| {
            let name = entry.name.trim();
            if name.is_empty() { desktop_id } else { name }
        })
        .unwrap_or(desktop_id)
        .to_owned()
}

fn allocate_launch_request_id(state: &mut CompositorState) -> u64 {
    let id = state.overview.next_launch_request_id.max(1);
    state.overview.next_launch_request_id = id.checked_add(1).unwrap_or(1);
    id
}

fn record_pending_launch(state: &mut CompositorState, attempt: OverviewLaunchAttempt) {
    while state.overview.pending_launches.len() >= MAX_PENDING_OVERVIEW_LAUNCHES {
        state.overview.pending_launches.remove(0);
    }
    state.overview.pending_launches.push(attempt);
}

fn take_pending_launch(
    state: &mut CompositorState,
    request_id: u64,
) -> Option<OverviewLaunchAttempt> {
    let idx = state
        .overview
        .pending_launches
        .iter()
        .position(|attempt| attempt.request_id == request_id)?;
    Some(state.overview.pending_launches.remove(idx))
}

pub(super) struct GhostLaunchSpec {
    pub(super) desktop_id: String,
    pub(super) filter_query: String,
    pub(super) stash_only: bool,
}

pub(super) fn emit_ghost_launch(
    ctx: &mut ReduceCtx<'_, '_>,
    origin: OverviewOrigin,
    spec: GhostLaunchSpec,
) {
    let GhostLaunchSpec {
        desktop_id,
        filter_query,
        stash_only,
    } = spec;
    let request_id = allocate_launch_request_id(ctx.state);
    let app_label = resolve_app_label(ctx.state, &desktop_id);
    let target_workspace = origin.workspace.max(1);
    record_pending_launch(
        ctx.state,
        OverviewLaunchAttempt {
            request_id,
            desktop_id: desktop_id.clone(),
            app_label,
            target_workspace,
            target_output: origin.output,
            origin_window: origin.window,
            filter_query,
            stash_only,
            selected_item: OverviewItemId::GhostApp(desktop_id.clone()),
        },
    );
    restore_overview_origin_context(ctx, origin);
    ctx.effects.push(Effect::LaunchDesktopApp {
        request_id,
        desktop_id,
        target_workspace,
        target_output: origin.output,
    });
    ctx.layout_dirty = true;
}

fn restore_search_and_selection(ctx: &mut ReduceCtx<'_, '_>, attempt: &OverviewLaunchAttempt) {
    ctx.state.overview.origin_output = attempt.target_output;
    ctx.state.overview.origin_workspace = attempt.target_workspace;
    ctx.state.overview.origin_window = attempt.origin_window;
    ctx.state.overview.workspace = attempt.target_workspace;
    ctx.state.overview.filter_query = attempt.filter_query.clone();
    ctx.state.overview.stash_only = attempt.stash_only;
    ctx.state.overview.manual_pan = false;
    ctx.state.overview.manual_scroll = false;
    ctx.state.overview.reveal_action = None;
    ctx.state.overview.selection_notice = None;
    refresh_overview_items(ctx.state, ctx.layout);
    apply_overview_filter(ctx.state, ctx.layout, false);
    if ctx
        .state
        .overview
        .filtered_items
        .contains(&attempt.selected_item)
    {
        ctx.state.overview.selected_item = Some(attempt.selected_item.clone());
        ctx.state.overview.sync_window_mirrors();
    }
}

fn reopen_overview_for_failure(ctx: &mut ReduceCtx<'_, '_>, attempt: &OverviewLaunchAttempt) {
    let active_ws = ctx.state.active_workspace;
    cancel_active_grab_for_overview(ctx, active_ws);
    ctx.state.overview_saved_decorations.clear();
    ctx.state.overview_saved_poses.clear();
    ctx.state.overview.active = true;
    ctx.state.overview.hovered_item = None;
    ctx.state.overview.preferred_col = None;
    ctx.state.overview.camera_x = 0.0;
    ctx.state.overview.camera_y = 0.0;
    restore_search_and_selection(ctx, attempt);
}

fn normalized_error(error: Option<String>) -> String {
    error
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Launch failed")
        .to_owned()
}

fn clear_matching_launch_failure(ctx: &mut ReduceCtx<'_, '_>, request_id: u64) {
    let matches = ctx
        .state
        .overview
        .launch_failure
        .as_ref()
        .is_some_and(|failure| failure.attempt.request_id == request_id);
    if matches {
        ctx.state.overview.launch_failure = None;
        ctx.layout_dirty = true;
    }
}

fn should_restore_search(state: &CompositorState, original_query: &str) -> bool {
    !state.overview.active
        || state.overview.filter_query.is_empty()
        || state.overview.filter_query == original_query
}

fn has_visible_launch_failure(state: &CompositorState) -> bool {
    state.overview.active && state.overview.launch_failure.is_some()
}

fn apply_launch_failure(
    ctx: &mut ReduceCtx<'_, '_>,
    attempt: OverviewLaunchAttempt,
    error: Option<String>,
) {
    if ctx.state.is_locked() || has_visible_launch_failure(ctx.state) {
        return;
    }
    let failure = OverviewLaunchFailure {
        error: normalized_error(error),
        attempt,
    };
    if !ctx.state.overview.active {
        reopen_overview_for_failure(ctx, &failure.attempt);
    } else if should_restore_search(ctx.state, &failure.attempt.filter_query) {
        restore_search_and_selection(ctx, &failure.attempt);
    }
    ctx.state.overview.launch_failure = Some(failure);
    ctx.layout_dirty = true;
}

pub(crate) fn handle_launch_finished(
    ctx: &mut ReduceCtx<'_, '_>,
    request_id: u64,
    ok: bool,
    error: Option<String>,
) {
    let attempt = take_pending_launch(ctx.state, request_id);
    if ok {
        clear_matching_launch_failure(ctx, request_id);
        return;
    }
    if let Some(attempt) = attempt {
        apply_launch_failure(ctx, attempt, error);
    }
}

pub(crate) fn handle_retry_failed_launch(ctx: &mut ReduceCtx<'_, '_>) {
    let Some(failure) = ctx.state.overview.launch_failure.take() else {
        return;
    };
    let attempt = failure.attempt;
    let origin = OverviewOrigin {
        output: attempt.target_output,
        workspace: attempt.target_workspace,
        window: attempt.origin_window,
        preview_workspace: attempt.target_workspace,
    };
    if ctx.state.overview.active {
        reset_overview_state_fields(ctx.state);
        restore_overview_saved_decorations(ctx.state);
    }
    emit_ghost_launch(
        ctx,
        origin,
        GhostLaunchSpec {
            desktop_id: attempt.desktop_id,
            filter_query: attempt.filter_query,
            stash_only: attempt.stash_only,
        },
    );
    ctx.check_obstructing_visibility = true;
}

pub(crate) fn handle_dismiss_launch_failure(ctx: &mut ReduceCtx<'_, '_>) {
    if ctx.state.overview.launch_failure.take().is_some() {
        ctx.layout_dirty = true;
    }
}
