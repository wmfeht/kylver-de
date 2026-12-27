// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};

use kylver_tokens::WorkspaceSwitchingMode;

use crate::layout_contract::LayoutEvent;
use crate::output::{OutputId, WorkspaceKey};
use crate::overview::OverviewItemId;
use crate::state::CompositorState;

use super::ctx::ReduceCtx;
use super::{focus, layout_apply, monitor, overview};

pub(crate) fn handle_focus_workspace_delta(ctx: &mut ReduceCtx<'_, '_>, delta: i32) {
    let output = ctx.state.focused_output;
    let max_ws = i64::from(ctx.state.max_workspace_id_on(output));
    let target_ws =
        u32::try_from((i64::from(ctx.state.active_workspace) + i64::from(delta)).clamp(1, max_ws))
            .unwrap_or(1);
    switch_workspace_internal(ctx, target_ws);
}

pub(crate) fn handle_focus_workspace_previous(ctx: &mut ReduceCtx<'_, '_>) {
    let target_ws = if ctx.state.overview.active
        && ctx.state.overview.workspace != ctx.state.overview.origin_workspace
    {
        ctx.state.overview.origin_workspace.max(1)
    } else {
        ctx.state.prev_workspace.max(1)
    };
    switch_workspace_internal(ctx, target_ws);
}

pub(crate) fn handle_set_workspace_switching(
    ctx: &mut ReduceCtx<'_, '_>,
    mode: WorkspaceSwitchingMode,
) {
    if ctx.state.workspace_switching == mode {
        return;
    }
    ctx.state.workspace_switching = mode;
    if mode == WorkspaceSwitchingMode::Linked {
        let target_ws = ctx.state.active_workspace.max(1);
        let outputs: Vec<OutputId> = ctx
            .state
            .outputs
            .values()
            .filter(|o| o.is_independent())
            .map(|o| o.id)
            .collect();
        let opts = SwitchOpts::for_context(ctx.state.overview.active);
        for out_id in outputs {
            switch_single_output_to_workspace(ctx, out_id, target_ws, opts);
        }
    }
}

fn mark_layout_changed(ctx: &mut ReduceCtx<'_, '_>) {
    ctx.layout_dirty = true;
    ctx.check_obstructing_visibility = true;
}

pub(crate) fn handle_set_available_layouts(
    ctx: &mut ReduceCtx<'_, '_>,
    layouts: Vec<String>,
    default_layout: String,
) {
    let clean: Vec<String> = layouts.into_iter().filter(|id| !id.is_empty()).collect();
    if clean.is_empty() {
        return;
    }
    ctx.state.default_layout_id = if clean.contains(&default_layout) {
        default_layout
    } else {
        clean[0].clone()
    };
    ctx.state.available_layouts = clean;
    let available = &ctx.state.available_layouts;
    ctx.state
        .workspace_layouts
        .retain(|_, id| available.iter().any(|cand| cand == id));
    mark_layout_changed(ctx);
}

pub(crate) fn handle_set_disabled_layouts(ctx: &mut ReduceCtx<'_, '_>, disabled: BTreeSet<String>) {
    ctx.state.disabled_layouts = disabled
        .into_iter()
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
        .collect();
}

pub(crate) fn handle_cycle_workspace_layout(ctx: &mut ReduceCtx<'_, '_>) {
    handle_cycle_workspace_layout_on_output(ctx, ctx.state.focused_output);
}

pub(crate) fn handle_cycle_workspace_layout_on_output(
    ctx: &mut ReduceCtx<'_, '_>,
    output: OutputId,
) {
    if ctx.state.available_layouts.is_empty() {
        return;
    }
    if resolve_output_active_workspace(ctx.state, output).is_none() {
        return;
    }
    if layout_apply::cycle_output_workspace_layout(ctx.state, output) {
        mark_layout_changed(ctx);
    }
}

pub(crate) fn handle_set_workspace_layout(ctx: &mut ReduceCtx<'_, '_>, layout_id: String) {
    handle_set_workspace_layout_on_output(ctx, ctx.state.focused_output, layout_id);
}

pub(crate) fn handle_set_workspace_layout_on_output(
    ctx: &mut ReduceCtx<'_, '_>,
    output: OutputId,
    layout_id: String,
) {
    let Some(active_ws) = resolve_output_active_workspace(ctx.state, output) else {
        return;
    };
    let key = WorkspaceKey::new(output, active_ws);
    if layout_id.is_empty() || ctx.state.workspace_layout_id_for_key(key) == layout_id {
        return;
    }
    if !ctx
        .state
        .available_layouts
        .iter()
        .any(|id| id == &layout_id)
    {
        return;
    }
    ctx.state.workspace_layouts.insert(key, layout_id);
    mark_layout_changed(ctx);
}

pub(crate) fn handle_set_workspace_layouts(
    ctx: &mut ReduceCtx<'_, '_>,
    layouts: BTreeMap<u32, String>,
) {
    handle_set_output_workspace_layouts(ctx, ctx.state.focused_output, layouts);
}

pub(crate) fn handle_set_output_workspace_layouts(
    ctx: &mut ReduceCtx<'_, '_>,
    output: OutputId,
    layouts: BTreeMap<u32, String>,
) {
    let prev_active_layout = ctx.state.active_layout_id_on(output).to_owned();
    let prev_for_output = ctx.state.workspace_layouts_on(output);
    let mut next_for_output = BTreeMap::new();
    for (ws, layout_id) in layouts {
        if ws >= 1
            && ctx
                .state
                .available_layouts
                .iter()
                .any(|id| id == &layout_id)
        {
            next_for_output.insert(ws, layout_id);
        }
    }
    if prev_for_output == next_for_output {
        return;
    }
    ctx.state
        .workspace_layouts
        .retain(|k, _| k.output != output);
    for (ws, layout_id) in next_for_output {
        ctx.state
            .workspace_layouts
            .insert(WorkspaceKey::new(output, ws), layout_id);
    }
    if ctx.state.active_layout_id_on(output) != prev_active_layout {
        mark_layout_changed(ctx);
    }
}

pub(crate) fn switch_workspace_internal(ctx: &mut ReduceCtx<'_, '_>, target_ws: u32) {
    let focused_output = ctx.state.focused_output;
    switch_workspace_on_output_internal(ctx, focused_output, target_ws);
}

pub(crate) fn switch_workspace_on_output_internal(
    ctx: &mut ReduceCtx<'_, '_>,
    output: OutputId,
    target_ws: u32,
) {
    let opts = SwitchOpts::for_context(ctx.state.overview.active);
    switch_workspace_on_output_with_opts(ctx, output, target_ws, opts);
}

pub(crate) fn switch_workspace_without_history(
    ctx: &mut ReduceCtx<'_, '_>,
    output: OutputId,
    target_ws: u32,
) {
    switch_workspace_on_output_with_opts(ctx, output, target_ws, SwitchOpts::NO_HISTORY);
}

pub(crate) struct OverviewWorkspaceCommit {
    pub(crate) origin_output: OutputId,
    pub(crate) origin_workspace: u32,
    pub(crate) target_output: OutputId,
    pub(crate) target_workspace: u32,
}

pub(crate) fn record_overview_workspace_history(
    ctx: &mut ReduceCtx<'_, '_>,
    commit: OverviewWorkspaceCommit,
) {
    if commit.target_workspace == commit.origin_workspace {
        return;
    }
    if ctx.state.workspace_switching == WorkspaceSwitchingMode::Linked {
        record_linked_prev_workspace(ctx.state, commit.origin_workspace);
        return;
    }
    if commit.target_output != commit.origin_output {
        return;
    }
    if let Some(out) = ctx.state.outputs.get_mut(&commit.origin_output) {
        out.prev_workspace = commit.origin_workspace;
    }
    ctx.state.prev_workspace = commit.origin_workspace;
}

fn record_linked_prev_workspace(state: &mut CompositorState, prev_ws: u32) {
    for out in state.outputs.values_mut() {
        if out.is_independent() {
            out.prev_workspace = prev_ws;
        }
    }
    state.prev_workspace = prev_ws;
}

fn should_focus_switched_output(
    state: &CompositorState,
    output: OutputId,
    opts: SwitchOpts,
) -> bool {
    opts.focus_output && !state.overview.active && output != state.focused_output
}

fn switch_workspace_on_output_with_opts(
    ctx: &mut ReduceCtx<'_, '_>,
    output: OutputId,
    target_ws: u32,
    opts: SwitchOpts,
) {
    let target_ws = target_ws.clamp(1, WorkspaceKey::MAX_INDEX);
    if resolve_output_active_workspace(ctx.state, output).is_none() {
        return;
    }
    if ctx.state.workspace_switching == WorkspaceSwitchingMode::Linked {
        let outputs: Vec<OutputId> = ctx
            .state
            .outputs
            .values()
            .filter(|o| o.is_independent())
            .map(|o| o.id)
            .collect();
        if outputs.is_empty() {
            switch_single_output_to_workspace(ctx, output, target_ws, opts);
        } else {
            for out_id in outputs {
                switch_single_output_to_workspace(ctx, out_id, target_ws, opts);
            }
        }
        if should_focus_switched_output(ctx.state, output, opts) {
            monitor::focus_output_internal(ctx, output);
        }
        return;
    }
    switch_single_output_to_workspace(ctx, output, target_ws, opts);
}

fn switch_single_output_to_workspace(
    ctx: &mut ReduceCtx<'_, '_>,
    output: OutputId,
    target_ws: u32,
    opts: SwitchOpts,
) {
    let Some(current_ws) = resolve_output_active_workspace(ctx.state, output) else {
        return;
    };
    if current_ws == target_ws {
        return;
    }
    perform_workspace_switch(
        ctx,
        WorkspaceSwitch {
            output,
            old_ws: current_ws,
            target_ws,
        },
        opts,
    );
}

fn resolve_output_active_workspace(state: &CompositorState, output: OutputId) -> Option<u32> {
    if let Some(out) = state.outputs.get(&output) {
        return out.is_independent().then_some(out.active_workspace.max(1));
    }
    (state.outputs.is_empty() && output == state.focused_output)
        .then_some(state.active_workspace.max(1))
}

#[derive(Debug, Clone, Copy)]
struct SwitchOpts {
    record_history: bool,
    sync_overview: bool,
    focus_output: bool,
}

impl SwitchOpts {
    const NO_HISTORY: Self = Self {
        record_history: false,
        sync_overview: false,
        focus_output: false,
    };

    const fn for_context(overview_active: bool) -> Self {
        Self {
            record_history: !overview_active,
            sync_overview: overview_active,
            focus_output: true,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct WorkspaceSwitch {
    output: OutputId,
    old_ws: u32,
    target_ws: u32,
}

fn notify_layout_workspace_event(
    ctx: &mut ReduceCtx<'_, '_>,
    key: WorkspaceKey,
    event: LayoutEvent,
) {
    if let Some(engine) = ctx.layout.as_deref_mut() {
        let input = ctx.state.layout_input_for_key(key);
        let _ = engine.on_event(key.engine_id(), &event, &input);
    }
}

fn update_output_workspace(state: &mut CompositorState, sw: WorkspaceSwitch, record_history: bool) {
    if let Some(out) = state.outputs.get_mut(&sw.output) {
        if record_history {
            out.prev_workspace = sw.old_ws;
        }
        out.active_workspace = sw.target_ws;
    }
}

fn should_sync_overview(state: &CompositorState, output: OutputId, opts: SwitchOpts) -> bool {
    opts.sync_overview && state.overview.active && output == state.focused_output
}

fn perform_workspace_switch(ctx: &mut ReduceCtx<'_, '_>, sw: WorkspaceSwitch, opts: SwitchOpts) {
    let old_key = WorkspaceKey::new(sw.output, sw.old_ws);
    let new_key = WorkspaceKey::new(sw.output, sw.target_ws);
    notify_layout_workspace_event(ctx, old_key, LayoutEvent::WorkspaceDeactivated);
    update_output_workspace(ctx.state, sw, opts.record_history);
    if sw.output == ctx.state.focused_output {
        apply_focused_output_workspace_switch(ctx.state, sw, opts.record_history);
    }
    notify_layout_workspace_event(ctx, new_key, LayoutEvent::WorkspaceActivated);
    if should_sync_overview(ctx.state, sw.output, opts) {
        sync_overview_after_workspace_preview(ctx, sw.target_ws, true);
    }
    ctx.layout_dirty = true;
}

fn apply_focused_output_workspace_switch(
    state: &mut CompositorState,
    sw: WorkspaceSwitch,
    record_history: bool,
) {
    if record_history {
        state.prev_workspace = sw.old_ws;
    }
    state.active_grab = None;
    state.drag_plugin_handled = false;
    state.snap_tiled_springs = false;
    state.drop_preview = None;
    state.active_workspace = sw.target_ws;
    state.focused = focus::resolve_focus_for_key(state, WorkspaceKey::new(sw.output, sw.target_ws));
}

fn sync_overview_after_workspace_preview(
    ctx: &mut ReduceCtx<'_, '_>,
    target_ws: u32,
    prefer_focused: bool,
) {
    ctx.state.overview.workspace = target_ws;
    ctx.state.overview.filter_query.clear();
    ctx.state.overview.stash_only = false;
    overview::refresh_overview_items(ctx.state, ctx.layout);
    let from_focused = prefer_focused
        .then_some(ctx.state.focused)
        .flatten()
        .map(OverviewItemId::Window)
        .filter(|item| ctx.state.overview.filtered_items.contains(item));
    ctx.state.overview.selected_item = from_focused.or_else(|| {
        ctx.state
            .workspace_window_order_on(ctx.state.focused_output, target_ws)
            .first()
            .copied()
            .map(OverviewItemId::Window)
            .filter(|item| ctx.state.overview.filtered_items.contains(item))
    });
    ctx.state.overview.hovered_item = None;
    ctx.state.overview.reveal_action = None;
    ctx.state.overview.selection_notice = None;
    ctx.state.overview.manual_pan = false;
    ctx.state.overview.manual_scroll = false;
    ctx.state.overview.preferred_col = None;
    ctx.state.overview.camera_x = 0.0;
    ctx.state.overview.sync_window_mirrors();
    ctx.layout_dirty = true;
}
