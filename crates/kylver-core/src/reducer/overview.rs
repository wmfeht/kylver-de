// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;

use crate::geometry::WindowId;
use crate::layout_contract::{DragKind, LayoutEvent};
use crate::layout_engine::LayoutEngine;
use crate::output::OutputId;
use crate::overview::{
    AppCatalogEntry, GlobalOverviewSectionInput, GlobalOverviewWindow, OverviewItemId,
    OverviewSectionKind, OverviewSelectionNotice, OverviewSelectionNoticeKind, StashRestorePlan,
    rank_global_overview_items,
};
use crate::state::{ActiveGrab, CloseOverviewMode, CompositorState};

use super::ctx::ReduceCtx;
use super::{monitor, stash, window, workspace, workspace_move};

pub(crate) fn handle_toggle_overview(ctx: &mut ReduceCtx<'_, '_>) {
    if ctx.state.overview.active {
        close_overview_internal(ctx, CloseOverviewMode::Cancel);
        ctx.check_obstructing_visibility = true;
    } else {
        open_overview_internal(ctx);
    }
}

pub(crate) fn handle_open_overview(ctx: &mut ReduceCtx<'_, '_>) {
    if !ctx.state.overview.active {
        open_overview_internal(ctx);
    }
}

pub(crate) fn handle_close_overview(ctx: &mut ReduceCtx<'_, '_>, mode: CloseOverviewMode) {
    if ctx.state.overview.active {
        close_overview_internal(ctx, mode);
        ctx.check_obstructing_visibility = true;
    }
}

pub(crate) fn handle_sync_app_catalog(ctx: &mut ReduceCtx<'_, '_>, entries: Vec<AppCatalogEntry>) {
    let mut seen = BTreeSet::new();
    ctx.state.app_catalog = entries
        .into_iter()
        .filter(|e| !e.desktop_id.is_empty() && seen.insert(e.desktop_id.clone()))
        .collect();
    if ctx.state.overview.active && ctx.state.overview.is_filtered() {
        apply_overview_filter(ctx.state, ctx.layout, false);
        ctx.layout_dirty = true;
    }
}

pub(crate) fn close_overview_abruptly(state: &mut CompositorState) {
    if !state.overview.active {
        return;
    }
    reset_overview_state_fields(state);
    state.overview.all_items.clear();
}

pub(super) fn reset_overview_state_fields(state: &mut CompositorState) {
    state.overview.active = false;
    state.overview.selected = None;
    state.overview.hovered = None;
    state.overview.selected_item = None;
    state.overview.hovered_item = None;
    state.overview.filter_query.clear();
    state.overview.stash_only = false;
    state.overview.items.clear();
    state.overview.filtered_items.clear();
    state.overview.sections.clear();
    state.overview.cards.clear();
    state.overview.manual_pan = false;
    state.overview.manual_scroll = false;
    state.overview.reveal_action = None;
    state.overview.selection_notice = None;
    state.overview.launch_failure = None;
    state.overview.preferred_col = None;
    state.overview.camera_x = 0.0;
    state.overview.camera_y = 0.0;
}

pub(super) fn cancel_active_grab_for_overview(ctx: &mut ReduceCtx<'_, '_>, ws: u32) {
    let grab = ctx.state.active_grab.take();
    let was_plugin = ctx.state.drag_plugin_handled;
    ctx.state.drag_plugin_handled = false;
    ctx.state.snap_tiled_springs = false;
    ctx.state.drop_preview = None;
    let Some(grab) = grab else {
        return;
    };
    if !was_plugin {
        return;
    }
    let (kind, window_id, pointer) = match grab {
        ActiveGrab::Move {
            window,
            current_pointer,
            ..
        } => (DragKind::Move, window, current_pointer),
        ActiveGrab::Resize {
            window,
            current_pointer,
            ..
        } => (DragKind::Resize, window, current_pointer),
    };
    let grab_key = ctx.state.windows.get(&window_id).map_or_else(
        || crate::output::WorkspaceKey::new(ctx.state.focused_output, ws),
        crate::state::WindowState::workspace_key,
    );
    let (ox, oy) = ctx.state.output_layout_origin_for_output(grab_key.output);
    if let Some(engine) = ctx.layout.as_deref_mut() {
        let input = ctx.state.layout_input_for_key(grab_key);
        let _ = engine.on_event(
            grab_key.engine_id(),
            &LayoutEvent::DragEnd {
                kind,
                window: window_id,
                pointer: (pointer.0 - ox, pointer.1 - oy),
                cancelled: true,
            },
            &input,
        );
    }
}

fn open_overview_internal(ctx: &mut ReduceCtx<'_, '_>) {
    let ws = ctx.state.active_workspace;
    cancel_active_grab_for_overview(ctx, ws);

    ctx.state.overview_saved_decorations.clear();
    ctx.state.overview_saved_poses.clear();
    ctx.state.overview.active = true;
    ctx.state.overview.workspace = ws;
    ctx.state.overview.origin_output = ctx.state.focused_output;
    ctx.state.overview.origin_workspace = ws;
    ctx.state.overview.origin_window = ctx.state.focused;
    ctx.state.overview.hovered_item = None;
    ctx.state.overview.manual_pan = false;
    ctx.state.overview.manual_scroll = false;
    ctx.state.overview.reveal_action = None;
    ctx.state.overview.selection_notice = None;
    ctx.state.overview.launch_failure = None;
    ctx.state.overview.preferred_col = None;
    ctx.state.overview.camera_x = 0.0;
    ctx.state.overview.camera_y = 0.0;
    ctx.state.overview.filter_query.clear();
    ctx.state.overview.stash_only = false;
    refresh_overview_items(ctx.state, ctx.layout);

    let focused_output = ctx.state.focused_output;
    let initial_selected = ctx
        .state
        .focused
        .map(OverviewItemId::Window)
        .filter(|item| ctx.state.overview.filtered_items.contains(item))
        .or_else(|| {
            ctx.state
                .workspace_window_order_on(focused_output, ws)
                .first()
                .copied()
                .map(OverviewItemId::Window)
                .filter(|item| ctx.state.overview.filtered_items.contains(item))
        });
    ctx.state.overview.selected_item = initial_selected.or_else(|| {
        ctx.state
            .last_minimized_on_focused_workspace()
            .map(OverviewItemId::Window)
            .filter(|item| ctx.state.overview.filtered_items.contains(item))
    });
    ctx.state.overview.sync_window_mirrors();
    ctx.layout_dirty = true;
}

pub(super) fn restore_overview_saved_decorations(state: &mut CompositorState) {
    let saved_poses = std::mem::take(&mut state.overview_saved_poses);
    for (id, saved_pose) in saved_poses {
        state
            .windows
            .entry(id)
            .and_modify(|win| win.desired_pose = saved_pose);
    }
    let saved_decos = std::mem::take(&mut state.overview_saved_decorations);
    for (id, chrome) in saved_decos {
        state
            .windows
            .entry(id)
            .and_modify(|win| win.desired_pose.chrome = chrome);
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct OverviewOrigin {
    pub(super) output: OutputId,
    pub(super) workspace: u32,
    pub(super) window: Option<WindowId>,
    pub(super) preview_workspace: u32,
}

pub(super) fn restore_overview_origin_context(ctx: &mut ReduceCtx<'_, '_>, origin: OverviewOrigin) {
    if let Some(target_output) = ctx.state.resolve_live_independent_output(origin.output)
        && ctx.state.focused_output != target_output
    {
        monitor::focus_output_internal(ctx, target_output);
    }
    workspace::switch_workspace_without_history(ctx, ctx.state.focused_output, origin.workspace);
}

fn selected_stash_plan(
    state: &CompositorState,
    selected: Option<&OverviewItemId>,
) -> Option<(WindowId, StashRestorePlan)> {
    let win_id = selected.and_then(OverviewItemId::window_id)?;
    state
        .is_window_stashed(win_id)
        .then(|| state.stash_restore_plan(win_id))
        .flatten()
        .map(|plan| (win_id, plan))
}

pub(crate) fn close_overview_internal(ctx: &mut ReduceCtx<'_, '_>, mode: CloseOverviewMode) {
    let origin = OverviewOrigin {
        output: ctx.state.overview.origin_output,
        workspace: ctx.state.overview.origin_workspace,
        window: ctx.state.overview.origin_window,
        preview_workspace: ctx.state.overview.workspace,
    };
    let selected_item = ctx.state.overview.selected_item.clone();
    let filter_query = ctx.state.overview.filter_query.clone();
    let stash_only = ctx.state.overview.stash_only;
    let stash_plan = selected_stash_plan(ctx.state, selected_item.as_ref());

    if mode != CloseOverviewMode::Cancel
        && stash_plan
            .as_ref()
            .is_some_and(|(_, plan)| plan.destination_missing())
    {
        ctx.layout_dirty = true;
        return;
    }

    reset_overview_state_fields(ctx.state);
    restore_overview_saved_decorations(ctx.state);

    if mode == CloseOverviewMode::Cancel {
        close_overview_cancel(ctx, origin);
        return;
    }
    if let Some((win_id, plan)) = stash_plan {
        close_overview_stashed_window(ctx, origin, mode, (win_id, &plan));
        return;
    }
    close_overview_commit(ctx, mode, origin, (selected_item, filter_query, stash_only));
}

fn close_overview_cancel(ctx: &mut ReduceCtx<'_, '_>, origin: OverviewOrigin) {
    restore_overview_origin_context(ctx, origin);
    let can_focus_origin = origin.window.is_some_and(|win_id| {
        ctx.state
            .windows
            .get(&win_id)
            .is_some_and(|w| !w.is_hidden() && w.workspace == ctx.state.active_workspace)
    });
    if can_focus_origin {
        ctx.state.focused = origin.window;
    }
    ctx.layout_dirty = true;
}

fn close_overview_commit(
    ctx: &mut ReduceCtx<'_, '_>,
    mode: CloseOverviewMode,
    origin: OverviewOrigin,
    selection: (Option<OverviewItemId>, String, bool),
) {
    let (selected_item, filter_query, stash_only) = selection;
    if let Some(OverviewItemId::GhostApp(desktop_id)) = selected_item {
        super::overview_launch::emit_ghost_launch(
            ctx,
            origin,
            super::overview_launch::GhostLaunchSpec {
                desktop_id,
                filter_query,
                stash_only,
            },
        );
        return;
    }

    let selected_win = selected_item.and_then(|item| item.window_id());
    let Some(win_id) = selected_win.filter(|id| ctx.state.windows.contains_key(id)) else {
        close_overview_empty_selection(ctx, mode, origin);
        return;
    };

    if ctx.state.is_zero_output_limbo() {
        ctx.layout_dirty = true;
        return;
    }
    let win_id = super::minimize::restore_for_focus(ctx, win_id);
    if mode == CloseOverviewMode::PullToCurrent {
        close_overview_pull_window(ctx, origin, win_id);
    } else {
        close_overview_focus_in_place(ctx, origin, win_id);
    }
}

fn close_overview_stashed_window(
    ctx: &mut ReduceCtx<'_, '_>,
    origin: OverviewOrigin,
    mode: CloseOverviewMode,
    target: (WindowId, &StashRestorePlan),
) {
    let (win_id, plan) = target;
    let target_key = if mode == CloseOverviewMode::RestoreToOrigin {
        plan.origin_target_key
    } else {
        plan.here_target_key
    };
    let Some(target_key) = target_key else {
        return;
    };
    restore_overview_origin_context(ctx, origin);
    if stash::unstash_group_to_key(ctx, win_id, target_key, true) && !ctx.state.is_locked() {
        ctx.force_focus_event = true;
    }
}

fn close_overview_empty_selection(
    ctx: &mut ReduceCtx<'_, '_>,
    mode: CloseOverviewMode,
    origin: OverviewOrigin,
) {
    if mode == CloseOverviewMode::PullToCurrent {
        restore_overview_origin_context(ctx, origin);
    } else {
        let target_output = ctx
            .state
            .resolve_live_independent_output(origin.output)
            .unwrap_or(ctx.state.focused_output);
        workspace::switch_workspace_without_history(ctx, target_output, origin.preview_workspace);
        workspace::record_overview_workspace_history(
            ctx,
            workspace::OverviewWorkspaceCommit {
                origin_output: origin.output,
                origin_workspace: origin.workspace,
                target_output,
                target_workspace: origin.preview_workspace,
            },
        );
    }
    ctx.layout_dirty = true;
}

fn close_overview_pull_window(
    ctx: &mut ReduceCtx<'_, '_>,
    origin: OverviewOrigin,
    win_id: WindowId,
) {
    restore_overview_origin_context(ctx, origin);

    let dest_key = ctx.state.focused_workspace_key();
    let src_key = ctx
        .state
        .windows
        .get(&win_id)
        .map_or(dest_key, crate::state::WindowState::workspace_key);
    if src_key != dest_key {
        let group = stash::modal_group(ctx.state, win_id, |w| !w.is_hidden());
        workspace_move::move_windows_to_key_internal(ctx, &group, dest_key, None);
    }
    ctx.state.return_home_bookmarks.remove(&win_id);
    window::promote_window_to_primary_slot(ctx.state, win_id);
    ctx.state.focused = Some(win_id);
    ctx.force_focus_event = true;
    ctx.layout_dirty = true;
}

fn close_overview_focus_in_place(
    ctx: &mut ReduceCtx<'_, '_>,
    origin: OverviewOrigin,
    win_id: WindowId,
) {
    let (target_output, target_ws) = ctx
        .state
        .windows
        .get(&win_id)
        .map_or((origin.output, origin.preview_workspace), |w| {
            (w.output, w.workspace)
        });
    let linked = ctx.state.workspace_switching == kylver_tokens::WorkspaceSwitchingMode::Linked;
    if linked || target_output == origin.output {
        if ctx.state.focused_output != target_output {
            monitor::focus_output_internal(ctx, target_output);
        }
        workspace::switch_workspace_without_history(ctx, target_output, target_ws);
        workspace::record_overview_workspace_history(
            ctx,
            workspace::OverviewWorkspaceCommit {
                origin_output: origin.output,
                origin_workspace: origin.workspace,
                target_output,
                target_workspace: target_ws,
            },
        );
    } else {
        // Restore the previewed origin output without mutating its history before switching outputs.
        workspace::switch_workspace_without_history(ctx, origin.output, origin.workspace);
        if ctx.state.focused_output != target_output {
            monitor::focus_output_internal(ctx, target_output);
        }
        workspace::switch_workspace_on_output_internal(ctx, target_output, target_ws);
    }
    let raise_floating = ctx.state.windows.get(&win_id).is_some_and(|w| {
        w.floating
            || ctx
                .state
                .is_workspace_key_floating_layout(crate::output::WorkspaceKey::new(
                    target_output,
                    target_ws,
                ))
    });
    if raise_floating {
        window::promote_window_to_primary_slot(ctx.state, win_id);
    }
    ctx.state.focused = Some(win_id);
    ctx.force_focus_event = true;
    ctx.layout_dirty = true;
}

pub(crate) fn collect_global_overview_sections(
    state: &CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
) -> Vec<GlobalOverviewSectionInput> {
    let mut workspaces = BTreeSet::new();
    for win in state.windows.values().filter(|w| !w.stashed) {
        workspaces.insert(win.workspace);
    }
    workspaces.insert(state.overview.origin_workspace);
    workspaces.insert(state.overview.workspace);

    let fallback_size = (
        (state.output_size.width.max(1) as f32 * 0.5).max(1.0),
        (state.output_size.height - state.top_inset.max(0)).max(1) as f32,
    );

    let mut sections = Vec::with_capacity(workspaces.len() + 1);
    for ws in workspaces {
        sections.push(build_workspace_overview_section(
            state,
            layout,
            ws,
            fallback_size,
        ));
    }

    let stashed_ids = state.stashed_window_order();
    if !stashed_ids.is_empty() {
        let windows = stashed_ids
            .into_iter()
            .filter_map(|id| build_global_overview_window(state, id, fallback_size))
            .collect();
        sections.push(GlobalOverviewSectionInput {
            kind: OverviewSectionKind::Stash,
            windows,
        });
    }

    sections
}

fn ordered_overview_outputs(state: &CompositorState, origin_out: OutputId) -> Vec<OutputId> {
    let mut ordered = vec![origin_out];
    ordered.extend(
        state
            .independent_output_ids_ordered()
            .into_iter()
            .filter(|&id| id != origin_out),
    );
    ordered
}

fn build_workspace_overview_section(
    state: &CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    ws: u32,
    fallback_size: (f32, f32),
) -> GlobalOverviewSectionInput {
    let origin_out = state.overview.origin_output;
    let mut windows = Vec::new();
    for out_id in ordered_overview_outputs(state, origin_out) {
        let key = crate::output::WorkspaceKey::new(out_id, ws);
        let ws_ids = ordered_overview_workspace_ids(state, layout, key);
        windows.extend(
            ws_ids
                .into_iter()
                .filter_map(|id| build_global_overview_window(state, id, fallback_size)),
        );
    }
    let output_name = (state
        .outputs
        .values()
        .filter(|o| o.is_independent())
        .count()
        <= 1)
        .then(|| state.outputs.get(&origin_out).map(|o| o.name.clone()))
        .flatten();
    GlobalOverviewSectionInput {
        kind: OverviewSectionKind::Workspace {
            workspace: ws,
            output_name,
            is_active: ws == state.overview.origin_workspace,
        },
        windows,
    }
}

fn ordered_overview_workspace_ids(
    state: &CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    key: crate::output::WorkspaceKey,
) -> Vec<WindowId> {
    let fallback = state.workspace_window_order_for_key(key);
    let mut ws_ids = Vec::with_capacity(fallback.len());
    if let Some(plugin_order) = query_plugin_overview_order(state, layout, key) {
        append_valid_overview_ids(state, key, plugin_order, &mut ws_ids);
    }
    append_missing_ids(fallback, &mut ws_ids);
    ws_ids.extend(
        state
            .minimized_window_order()
            .iter()
            .copied()
            .filter(|id| state.window(*id).is_some_and(|w| w.workspace_key() == key)),
    );
    ws_ids
}

fn query_plugin_overview_order(
    state: &CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    key: crate::output::WorkspaceKey,
) -> Option<Vec<WindowId>> {
    let engine = layout.as_deref_mut()?;
    let input = state.layout_input_for_key(key);
    engine.overview_order(key.engine_id(), &input)
}

fn append_valid_overview_ids(
    state: &CompositorState,
    key: crate::output::WorkspaceKey,
    candidates: Vec<WindowId>,
    ws_ids: &mut Vec<WindowId>,
) {
    for id in candidates {
        let valid = state
            .windows
            .get(&id)
            .is_some_and(|w| !w.is_hidden() && w.workspace_key() == key);
        if valid && !ws_ids.contains(&id) {
            ws_ids.push(id);
        }
    }
}

fn append_missing_ids(fallback: Vec<WindowId>, ws_ids: &mut Vec<WindowId>) {
    for id in fallback {
        if !ws_ids.contains(&id) {
            ws_ids.push(id);
        }
    }
}

fn build_global_overview_window(
    state: &CompositorState,
    id: WindowId,
    fallback_size: (f32, f32),
) -> Option<GlobalOverviewWindow> {
    let win = state.windows.get(&id)?;
    let width = resolve_overview_dim(
        win.desired_pose.rect.width,
        win.configured_size.width,
        fallback_size.0,
    );
    let height = resolve_overview_dim(
        win.desired_pose.rect.height,
        win.configured_size.height,
        fallback_size.1,
    );
    let (workspace, output_name, stash_origin_output_missing) = if win.stashed {
        state.stash_restore_plan(id).map_or_else(
            || {
                (
                    win.stash_origin_workspace.unwrap_or(win.workspace).max(1),
                    win.stash_origin_output_name
                        .clone()
                        .or_else(|| state.outputs.get(&win.output).map(|o| o.name.clone())),
                    win.stash_origin_output_missing,
                )
            },
            |plan| {
                (
                    plan.source_workspace,
                    plan.source_output_name,
                    plan.source_output_missing,
                )
            },
        )
    } else {
        (
            win.workspace,
            state.outputs.get(&win.output).map(|o| o.name.clone()),
            false,
        )
    };
    Some(GlobalOverviewWindow {
        id,
        workspace,
        output_name,
        stash_origin_output_missing,
        width,
        height,
        title: win.title.clone(),
        app_id: win.app_id.clone(),
        stashed: win.stashed,
        suspend_state: win.stash_suspend_state,
    })
}

fn resolve_overview_dim(pose_dim: f32, configured_dim: i32, fallback: f32) -> f32 {
    if pose_dim >= 1.0 {
        pose_dim
    } else if configured_dim > 0 {
        configured_dim as f32
    } else {
        fallback
    }
}

pub(crate) fn refresh_overview_items(
    state: &mut CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
) {
    let sections = collect_global_overview_sections(state, layout);
    let mut all_items = Vec::new();
    for sec in &sections {
        for win in &sec.windows {
            if !all_items.contains(&win.id) {
                all_items.push(win.id);
            }
        }
    }
    state.overview.all_items = all_items;
    apply_overview_filter_for_sections(state, &sections, false, OverviewWindowChange::None);
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum OverviewWindowChange<'a> {
    None,
    Removed {
        id: WindowId,
        title: &'a str,
        app_id: &'a str,
    },
    MetadataChanged {
        id: WindowId,
        title: &'a str,
        app_id: &'a str,
    },
}

pub(crate) fn apply_overview_filter(
    state: &mut CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    reset_selection_to_top: bool,
) {
    let sections = collect_global_overview_sections(state, layout);
    apply_overview_filter_for_sections(
        state,
        &sections,
        reset_selection_to_top,
        OverviewWindowChange::None,
    );
}

pub(crate) fn apply_overview_filter_for_window_change(
    state: &mut CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    change: OverviewWindowChange<'_>,
) {
    let sections = collect_global_overview_sections(state, layout);
    apply_overview_filter_for_sections(state, &sections, false, change);
}

pub(crate) fn apply_overview_filter_for_query_edit(
    state: &mut CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    query_unchanged: bool,
) -> bool {
    let sections = collect_global_overview_sections(state, layout);
    let mut stash_buf = Vec::new();
    let (target_sections, max_ghost_cards) =
        target_sections_and_ghost_cap(state, &sections, &mut stash_buf);
    let ranked = rank_global_overview_items(
        target_sections,
        &state.app_catalog,
        &state.overview.filter_query,
        max_ghost_cards,
    );
    if query_unchanged && ranked == state.overview.filtered_items {
        return false;
    }
    state.overview.manual_pan = false;
    state.overview.manual_scroll = false;
    state.overview.reveal_action = None;
    state.overview.selection_notice = None;
    if !query_unchanged {
        state.overview.launch_failure = None;
    }
    apply_ranked_overview_items(state, ranked, true, OverviewWindowChange::None);
    true
}

fn target_sections_and_ghost_cap<'a>(
    state: &CompositorState,
    sections: &'a [GlobalOverviewSectionInput],
    stash_buf: &'a mut Vec<GlobalOverviewSectionInput>,
) -> (&'a [GlobalOverviewSectionInput], usize) {
    if state.overview.stash_only {
        stash_buf.extend(
            sections
                .iter()
                .filter(|s| s.kind == OverviewSectionKind::Stash)
                .cloned(),
        );
        (stash_buf.as_slice(), 0)
    } else {
        (sections, state.overview.max_ghost_cards)
    }
}

fn apply_overview_filter_for_sections(
    state: &mut CompositorState,
    sections: &[GlobalOverviewSectionInput],
    reset_selection_to_top: bool,
    change: OverviewWindowChange<'_>,
) {
    let mut stash_buf = Vec::new();
    let (target_sections, max_ghost_cards) =
        target_sections_and_ghost_cap(state, sections, &mut stash_buf);
    let ranked = rank_global_overview_items(
        target_sections,
        &state.app_catalog,
        &state.overview.filter_query,
        max_ghost_cards,
    );
    apply_ranked_overview_items(state, ranked, reset_selection_to_top, change);
}

fn apply_ranked_overview_items(
    state: &mut CompositorState,
    ranked: Vec<OverviewItemId>,
    reset_selection_to_top: bool,
    change: OverviewWindowChange<'_>,
) {
    let next_selected = resolve_filtered_selection(state, &ranked, reset_selection_to_top, change);
    let next_hovered = state
        .overview
        .hovered_item
        .as_ref()
        .filter(|item| ranked.contains(item))
        .cloned();

    if state.overview.selected_item != next_selected {
        state.overview.reveal_action = None;
    }
    state.overview.filtered_items = ranked;
    state.overview.selected_item = next_selected;
    state.overview.hovered_item = next_hovered;
    state.overview.sync_window_mirrors();
}

fn resolve_filtered_selection(
    state: &mut CompositorState,
    ranked: &[OverviewItemId],
    reset_selection_to_top: bool,
    change: OverviewWindowChange<'_>,
) -> Option<OverviewItemId> {
    if ranked.is_empty() {
        return None;
    }
    if !reset_selection_to_top {
        return resolve_external_selection(state, ranked, change);
    }
    state.overview.selection_notice = None;
    if state.overview.is_filtered() {
        state.overview.preferred_col = Some(0);
        return ranked.first().cloned();
    }
    state.overview.preferred_col = None;
    restore_origin_workspace_selection(state, ranked)
}

fn resolve_external_selection(
    state: &mut CompositorState,
    ranked: &[OverviewItemId],
    change: OverviewWindowChange<'_>,
) -> Option<OverviewItemId> {
    if let Some(sel) = state.overview.selected_item.as_ref()
        && ranked.contains(sel)
    {
        return Some(sel.clone());
    }
    // Keep activation cleared across subsequent external updates until the user chooses again.
    if state.overview.selected_item.is_none() && state.overview.selection_notice.is_some() {
        return None;
    }
    let fallback = ranked.first().cloned();
    if let (Some(OverviewItemId::Window(prev_id)), Some(OverviewItemId::GhostApp(_))) =
        (state.overview.selected_item.as_ref(), fallback.as_ref())
    {
        state.overview.selection_notice = Some(build_selection_notice(state, *prev_id, change));
        state.overview.reveal_action = None;
        return None;
    }
    fallback
}

fn build_selection_notice(
    state: &CompositorState,
    prev_id: WindowId,
    change: OverviewWindowChange<'_>,
) -> OverviewSelectionNotice {
    match change {
        OverviewWindowChange::Removed { id, title, app_id } if id == prev_id => {
            OverviewSelectionNotice {
                kind: OverviewSelectionNoticeKind::WindowClosed,
                title: title.to_owned(),
                app_id: app_id.to_owned(),
            }
        }
        OverviewWindowChange::MetadataChanged { id, title, app_id } if id == prev_id => {
            OverviewSelectionNotice {
                kind: OverviewSelectionNoticeKind::SelectionChanged,
                title: title.to_owned(),
                app_id: app_id.to_owned(),
            }
        }
        _ => {
            let (title, app_id) = state
                .windows
                .get(&prev_id)
                .map_or_else(Default::default, |w| (w.title.clone(), w.app_id.clone()));
            OverviewSelectionNotice {
                kind: OverviewSelectionNoticeKind::SelectionChanged,
                title,
                app_id,
            }
        }
    }
}

fn restore_origin_workspace_selection(
    state: &CompositorState,
    ranked: &[OverviewItemId],
) -> Option<OverviewItemId> {
    let origin_key = crate::output::WorkspaceKey::new(
        state.overview.origin_output,
        state.overview.origin_workspace,
    );
    let on_origin = |item: &OverviewItemId| {
        ranked.contains(item)
            && item.window_id().is_some_and(|id| {
                state
                    .windows
                    .get(&id)
                    .is_some_and(|w| !w.stashed && w.workspace_key() == origin_key)
            })
    };
    state
        .overview
        .origin_window
        .map(OverviewItemId::Window)
        .filter(on_origin)
        .or_else(|| {
            state
                .workspace_window_order_for_key(origin_key)
                .first()
                .copied()
                .map(OverviewItemId::Window)
                .filter(|item| ranked.contains(item))
        })
}
