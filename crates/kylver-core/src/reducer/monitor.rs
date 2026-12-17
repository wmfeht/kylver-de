// SPDX-License-Identifier: MIT

//! Multi-output lifecycle, workspace migration, directional output focus, and inset/gap updates.

use crate::effect::Effect;
use crate::geometry::{Rect, Size, WindowId};
use crate::layout_contract::Direction;
use crate::output::{OutputCoreState, OutputId, OutputInsets};
use crate::state::{ActiveGrab, CompositorState};

use super::ctx::ReduceCtx;
use super::{floating, focus, overview, workspace_move};

pub(crate) fn handle_output_resized(ctx: &mut ReduceCtx<'_, '_>, size: Size) {
    if ctx.state.output_size == size {
        return;
    }
    ctx.state.output_size = size;
    if let Some(out) = ctx.state.outputs.get_mut(&ctx.state.focused_output) {
        out.logical_rect.width = size.width.max(1) as f32;
        out.logical_rect.height = size.height.max(1) as f32;
    }
    floating::reconcile_focused_output_floating_rects(ctx.state);
    ctx.layout_dirty = true;
}

pub(crate) fn handle_set_top_inset(ctx: &mut ReduceCtx<'_, '_>, inset: i32) {
    let clamped = inset.max(0);
    if ctx.state.top_inset == clamped {
        return;
    }
    ctx.state.top_inset = clamped;
    if let Some(out) = ctx.state.outputs.get_mut(&ctx.state.focused_output) {
        out.insets.top = clamped;
    }
    floating::reconcile_focused_output_floating_rects(ctx.state);
    ctx.layout_dirty = true;
}

pub(crate) fn handle_set_window_gaps(ctx: &mut ReduceCtx<'_, '_>, inner_gap: i32, outer_gap: i32) {
    if ctx.state.set_window_gaps(inner_gap, outer_gap) {
        ctx.layout_dirty = true;
    }
}

pub(crate) fn handle_set_output_insets(
    ctx: &mut ReduceCtx<'_, '_>,
    output: OutputId,
    insets: OutputInsets,
) {
    let clamped = insets.clamped();
    let Some(out) = ctx.state.outputs.get_mut(&output) else {
        return;
    };
    if out.insets == clamped {
        return;
    }
    out.insets = clamped;
    if output == ctx.state.focused_output {
        ctx.state.sync_focused_output_cache();
    }
    floating::reconcile_output_floating_rects(ctx.state, output, None, None);
    ctx.layout_dirty = true;
}

fn has_workspace_collision(state: &CompositorState, output_id: OutputId, ws: u32) -> bool {
    state.outputs.values().any(|other| {
        other.id != output_id && other.is_independent() && other.active_workspace == ws
    })
}

fn adopted_workspace_prev_rect(
    state: &CompositorState,
    ws: u32,
    new_owner: OutputId,
) -> Option<(u32, Rect)> {
    let prev_owner = state.workspace_output(ws);
    if prev_owner == new_owner {
        return None;
    }
    state
        .outputs
        .get(&prev_owner)
        .filter(|o| o.is_independent())
        .map(|o| (ws, o.logical_rect))
}

fn ensure_valid_focused_output(ctx: &mut ReduceCtx<'_, '_>, candidate: OutputId, is_indep: bool) {
    let focused_is_valid = ctx
        .state
        .outputs
        .get(&ctx.state.focused_output)
        .is_some_and(OutputCoreState::is_independent);
    if !focused_is_valid && is_indep {
        ctx.state.focused_output = candidate;
        ctx.state.sync_focused_output_cache();
        ctx.state.focused =
            focus::resolve_focus_for_workspace(ctx.state, ctx.state.active_workspace);
        ctx.effects
            .push(Effect::OutputFocusChanged { output: candidate });
    } else {
        ctx.state.sync_focused_output_cache();
    }
}

fn reconcile_adopted_workspace(
    state: &mut CompositorState,
    adopted: Option<(u32, Rect)>,
    new_logical: Rect,
    new_usable: Rect,
) -> Option<u32> {
    let (adopted_ws, prev_logical) = adopted?;
    floating::reconcile_workspace_floating_rects(
        state,
        adopted_ws,
        Some((prev_logical, new_logical)),
        new_usable,
    );
    Some(adopted_ws)
}

pub(crate) fn handle_output_added(ctx: &mut ReduceCtx<'_, '_>, mut spec: OutputCoreState) {
    spec.insets = spec.insets.clamped();
    spec.active_workspace = spec.active_workspace.max(1);
    spec.prev_workspace = spec.prev_workspace.max(1);

    let mut adopted_ws = None;
    if spec.is_independent() {
        if has_workspace_collision(ctx.state, spec.id, spec.active_workspace) {
            let assigned = ctx.state.allocate_unused_workspace(Some(spec.id));
            spec.active_workspace = assigned;
            spec.prev_workspace = assigned;
        }
        adopted_ws = adopted_workspace_prev_rect(ctx.state, spec.active_workspace, spec.id);
        ctx.state
            .workspace_output
            .insert(spec.active_workspace, spec.id);
    }

    let added_id = spec.id;
    let is_indep = spec.is_independent();
    let new_logical = spec.logical_rect;
    let new_usable = spec.usable_global_rect();
    ctx.state.outputs.insert(added_id, spec);

    ensure_valid_focused_output(ctx, added_id, is_indep);

    if is_indep {
        let excluded_ws =
            reconcile_adopted_workspace(ctx.state, adopted_ws, new_logical, new_usable);
        floating::reconcile_output_floating_rects(ctx.state, added_id, None, excluded_ws);
    }
    ctx.layout_dirty = true;
}

pub(crate) fn handle_output_updated(ctx: &mut ReduceCtx<'_, '_>, mut spec: OutputCoreState) {
    spec.insets = spec.insets.clamped();
    let Some(prev) = ctx.state.outputs.get(&spec.id).cloned() else {
        handle_output_added(ctx, spec);
        return;
    };

    let was_independent = prev.is_independent();
    let now_independent = spec.is_independent();

    if spec.active_workspace == 0 {
        spec.active_workspace = prev.active_workspace.max(1);
    }
    if spec.prev_workspace == 0 {
        spec.prev_workspace = prev.prev_workspace.max(1);
    }

    let adopted_ws = prepare_updated_output_workspace(ctx.state, &mut spec, &prev);

    let id = spec.id;
    let new_logical = spec.logical_rect;
    let new_insets = spec.insets;
    let new_usable = spec.usable_global_rect();
    ctx.state.outputs.insert(id, spec);

    if was_independent && !now_independent {
        migrate_output_workspaces(ctx, id, &prev);
    }
    ensure_valid_focused_output(ctx, id, now_independent);

    if now_independent {
        let excluded_ws =
            reconcile_adopted_workspace(ctx.state, adopted_ws, new_logical, new_usable);
        reconcile_updated_output_rects(ctx.state, &prev, (new_logical, new_insets), excluded_ws);
    }
    ctx.layout_dirty = true;
}

fn prepare_updated_output_workspace(
    state: &mut CompositorState,
    spec: &mut OutputCoreState,
    prev: &OutputCoreState,
) -> Option<(u32, Rect)> {
    if !spec.is_independent() {
        return None;
    }
    if has_workspace_collision(state, spec.id, spec.active_workspace) {
        spec.active_workspace = if !prev.is_independent() {
            state.allocate_unused_workspace(Some(spec.id))
        } else {
            prev.active_workspace.max(1)
        };
    }
    let adopted = adopted_workspace_prev_rect(state, spec.active_workspace, spec.id);
    state
        .workspace_output
        .insert(spec.active_workspace, spec.id);
    adopted
}

fn reconcile_updated_output_rects(
    state: &mut CompositorState,
    prev: &OutputCoreState,
    new_geom: (Rect, OutputInsets),
    excluded_ws: Option<u32>,
) {
    let (new_logical, new_insets) = new_geom;
    if !prev.is_independent() {
        floating::reconcile_output_floating_rects(state, prev.id, None, excluded_ws);
        return;
    }
    if prev.logical_rect != new_logical || prev.insets != new_insets {
        floating::reconcile_output_floating_rects(
            state,
            prev.id,
            Some(prev.logical_rect),
            excluded_ws,
        );
    }
}

pub(crate) fn handle_output_removed(ctx: &mut ReduceCtx<'_, '_>, id: OutputId) {
    let Some(removed) = ctx.state.outputs.remove(&id) else {
        return;
    };

    migrate_output_workspaces(ctx, id, &removed);

    if let Some(ActiveGrab::Move { origin_output, .. }) = &ctx.state.active_grab
        && *origin_output == id
    {
        ctx.state.active_grab = None;
        ctx.state.drag_plugin_handled = false;
        ctx.state.snap_tiled_springs = false;
        ctx.state.drop_preview = None;
    }

    ctx.state.sync_focused_output_cache();
    ctx.layout_dirty = true;
}

fn migrate_output_workspaces(
    ctx: &mut ReduceCtx<'_, '_>,
    from: OutputId,
    removed: &OutputCoreState,
) {
    let fallback_id = ctx.state.fallback_independent_output(from);
    let migrated = collect_migrated_workspaces(ctx.state, from, removed);

    if ctx.state.focused_output == from {
        overview::close_overview_abruptly(ctx.state);
    }

    let Some(to) = fallback_id else {
        ctx.state.workspace_output.retain(|_, owner| *owner != from);
        return;
    };

    let target_logical = ctx.state.outputs[&to].logical_rect;
    let target_usable = ctx.state.outputs[&to].usable_global_rect();
    for &ws in &migrated {
        ctx.state.workspace_output.insert(ws, to);
        floating::reconcile_workspace_floating_rects(
            ctx.state,
            ws,
            Some((removed.logical_rect, target_logical)),
            target_usable,
        );
    }
    if !migrated.is_empty() {
        ctx.effects.push(Effect::WorkspacesMigrated {
            from,
            to,
            workspaces: migrated,
        });
    }
    if ctx.state.focused_output == from {
        ctx.state.focused_output = to;
        ctx.state.sync_focused_output_cache();
        ctx.state.focused =
            focus::resolve_focus_for_workspace(ctx.state, ctx.state.active_workspace);
        ctx.effects.push(Effect::OutputFocusChanged { output: to });
    }
}

fn collect_migrated_workspaces(
    state: &CompositorState,
    from: OutputId,
    removed: &OutputCoreState,
) -> Vec<u32> {
    let mut migrated: Vec<u32> = state
        .workspace_output
        .iter()
        .filter_map(|(&ws, &owner)| (owner == from).then_some(ws))
        .collect();
    if removed.is_independent() && !migrated.contains(&removed.active_workspace) {
        migrated.push(removed.active_workspace);
    }
    migrated.sort_unstable();
    migrated.dedup();
    migrated
}

pub(crate) fn focus_output_internal(ctx: &mut ReduceCtx<'_, '_>, id: OutputId) {
    let Some(target) = ctx.state.outputs.get(&id) else {
        return;
    };
    if !target.is_independent() || ctx.state.focused_output == id {
        return;
    }
    ctx.state.focused_output = id;
    ctx.state.sync_focused_output_cache();
    ctx.state.focused = focus::resolve_focus_for_workspace(ctx.state, ctx.state.active_workspace);
    ctx.effects.push(Effect::OutputFocusChanged { output: id });
    ctx.layout_dirty = true;
}

pub(crate) fn handle_focus_output_direction(ctx: &mut ReduceCtx<'_, '_>, dir: Direction) {
    if let Some(target_id) = find_output_in_direction(ctx.state, dir) {
        focus_output_internal(ctx, target_id);
    }
}

fn find_output_in_direction(state: &CompositorState, dir: Direction) -> Option<OutputId> {
    let current = state.outputs.get(&state.focused_output)?;
    let (cx, cy) = current.center();
    let mut best: Option<(f32, OutputId)> = None;

    for other in state.outputs.values() {
        if other.id == current.id || !other.is_independent() {
            continue;
        }
        let (ox, oy) = other.center();
        let (primary, cross) = directional_delta((cx, cy), (ox, oy), dir);
        if primary <= 0.0 {
            continue;
        }
        let score = primary + cross * 2.0;
        if is_better_output_candidate(best, score, other.id) {
            best = Some((score, other.id));
        }
    }

    best.map(|(_, id)| id)
}

fn directional_delta(origin: (f32, f32), target: (f32, f32), dir: Direction) -> (f32, f32) {
    match dir {
        Direction::Left => (origin.0 - target.0, (target.1 - origin.1).abs()),
        Direction::Right => (target.0 - origin.0, (target.1 - origin.1).abs()),
        Direction::Up => (origin.1 - target.1, (target.0 - origin.0).abs()),
        Direction::Down => (target.1 - origin.1, (target.0 - origin.0).abs()),
    }
}

fn is_better_output_candidate(
    best: Option<(f32, OutputId)>,
    score: f32,
    candidate_id: OutputId,
) -> bool {
    let Some((best_score, best_id)) = best else {
        return true;
    };
    if score < best_score {
        return true;
    }
    (score - best_score).abs() <= f32::EPSILON && candidate_id < best_id
}

pub(crate) fn handle_move_window_to_output(
    ctx: &mut ReduceCtx<'_, '_>,
    window: WindowId,
    output: OutputId,
) {
    let Some(target_out) = ctx
        .state
        .outputs
        .get(&output)
        .filter(|o| o.is_independent())
    else {
        return;
    };
    let target_ws = target_out.active_workspace;

    let Some(src_ws) = ctx
        .state
        .windows
        .get(&window)
        .filter(|w| !w.stashed)
        .map(|w| w.workspace)
    else {
        return;
    };
    if src_ws == target_ws {
        return;
    }

    workspace_move::move_windows_to_workspace_internal(ctx, &[window], target_ws, None);
}
