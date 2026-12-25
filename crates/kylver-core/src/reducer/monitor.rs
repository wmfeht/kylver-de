// SPDX-License-Identifier: MIT

//! Multi-output lifecycle, Model A hotplug workspace migration, zero-output limbo, directional
//! output focus, and inset/gap updates.

use std::collections::BTreeSet;

use kylver_tokens::{MonitorIdentity, MonitorKey, WorkspaceSwitchingMode};

use crate::effect::Effect;
use crate::geometry::{Rect, Size, WindowId};
use crate::layout_contract::Direction;
use crate::monitor_identity::{
    denormalize_rect_in_output, guard_empty_edid, normalize_rect_in_output,
};
use crate::output::{OutputCoreState, OutputId, OutputInsets, ReturnHomeBookmark, WorkspaceKey};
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
    floating::reconcile_output_floating_rects(ctx.state, output, None);
    ctx.layout_dirty = true;
}

pub(crate) fn handle_set_output_monitor_identity(
    ctx: &mut ReduceCtx<'_, '_>,
    output: OutputId,
    incoming: MonitorIdentity,
) {
    let prev = ctx.state.output_identities.get(&output);
    let guarded = guard_empty_edid(prev, incoming);
    ctx.state.output_identities.insert(output, guarded);
    ctx.state.refresh_monitor_keys();
    if let Some(out) = ctx.state.outputs.get(&output)
        && out.is_independent()
    {
        restore_bookmarked_windows_to_output(ctx, output);
        sync_linked_workspace_after_reconnect(ctx.state, output);
        ctx.state.sync_focused_output_cache();
        reconcile_focus_after_topology_change(ctx);
        ctx.layout_dirty = true;
    }
}

fn is_focus_valid_on_key(state: &CompositorState, id: WindowId, key: WorkspaceKey) -> bool {
    state.is_workspace_key_visible(key)
        && state
            .windows
            .get(&id)
            .is_some_and(|w| !w.stashed && w.workspace_key() == key)
}

fn reconcile_focus_after_topology_change(ctx: &mut ReduceCtx<'_, '_>) {
    if ctx.state.is_locked() || ctx.state.zero_output_limbo {
        ctx.state.focused = None;
        return;
    }
    let key = ctx.state.focused_workspace_key();
    let focus_valid = ctx
        .state
        .focused
        .is_some_and(|fid| is_focus_valid_on_key(ctx.state, fid, key));
    if !focus_valid {
        ctx.state.focused = focus::resolve_focus_after_loss(ctx.state, key, None);
    }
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
            focus::resolve_focus_for_key(ctx.state, ctx.state.focused_workspace_key());
        ctx.effects
            .push(Effect::OutputFocusChanged { output: candidate });
    } else {
        ctx.state.sync_focused_output_cache();
    }
}

pub(crate) fn handle_output_added(
    ctx: &mut ReduceCtx<'_, '_>,
    mut spec: OutputCoreState,
    identity: Option<MonitorIdentity>,
) {
    spec.insets = spec.insets.clamped();
    spec.active_workspace = spec.active_workspace.clamp(1, WorkspaceKey::MAX_INDEX);
    spec.prev_workspace = spec.prev_workspace.clamp(1, WorkspaceKey::MAX_INDEX);

    let added_id = spec.id;
    let is_indep = spec.is_independent();
    let name = spec.name.clone();
    ctx.state.outputs.insert(added_id, spec);
    if let Some(ident) = identity {
        ctx.state
            .output_identities
            .insert(added_id, ident.normalized());
    } else {
        ctx.state
            .output_identities
            .entry(added_id)
            .or_insert_with(|| MonitorIdentity::connector_only(&name));
    }
    ctx.state.refresh_monitor_keys();

    if is_indep {
        let was_limbo = ctx.state.zero_output_limbo;
        ctx.state.zero_output_limbo = false;
        restore_bookmarked_windows_to_output(ctx, added_id);
        if was_limbo {
            reattach_limbo_windows_to_output(ctx, added_id);
        }
        sync_linked_workspace_after_reconnect(ctx.state, added_id);
    }

    ensure_valid_focused_output(ctx, added_id, is_indep);
    reconcile_focus_after_topology_change(ctx);

    if is_indep {
        floating::reconcile_output_floating_rects(ctx.state, added_id, None);
    }
    ctx.layout_dirty = true;
}

pub(crate) fn handle_output_updated(ctx: &mut ReduceCtx<'_, '_>, mut spec: OutputCoreState) {
    spec.insets = spec.insets.clamped();
    let Some(prev) = ctx.state.outputs.get(&spec.id).cloned() else {
        handle_output_added(ctx, spec, None);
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

    let id = spec.id;
    let new_logical = spec.logical_rect;
    let new_insets = spec.insets;
    if prev.name != spec.name
        && let Some(ident) = ctx.state.output_identities.get_mut(&id)
    {
        ident.connector_name = spec.name.trim().to_owned();
    }
    ctx.state.outputs.insert(id, spec);
    ctx.state.refresh_monitor_keys();

    if was_independent && !now_independent {
        migrate_output_windows_model_a(ctx, id, &prev);
    } else if !was_independent && now_independent {
        let was_limbo = ctx.state.zero_output_limbo;
        ctx.state.zero_output_limbo = false;
        restore_bookmarked_windows_to_output(ctx, id);
        if was_limbo {
            reattach_limbo_windows_to_output(ctx, id);
        }
        sync_linked_workspace_after_reconnect(ctx.state, id);
    }
    ensure_valid_focused_output(ctx, id, now_independent);
    reconcile_focus_after_topology_change(ctx);

    if now_independent {
        reconcile_updated_output_rects(ctx.state, &prev, (new_logical, new_insets));
    }
    ctx.layout_dirty = true;
}

fn reconcile_updated_output_rects(
    state: &mut CompositorState,
    prev: &OutputCoreState,
    new_geom: (Rect, OutputInsets),
) {
    let (new_logical, new_insets) = new_geom;
    if !prev.is_independent() {
        floating::reconcile_output_floating_rects(state, prev.id, None);
        return;
    }
    if prev.logical_rect != new_logical || prev.insets != new_insets {
        floating::reconcile_output_floating_rects(state, prev.id, Some(prev.logical_rect));
    }
}

pub(crate) fn handle_output_removed(ctx: &mut ReduceCtx<'_, '_>, id: OutputId) {
    let Some(removed) = ctx.state.outputs.remove(&id) else {
        return;
    };

    migrate_output_windows_model_a(ctx, id, &removed);
    ctx.state.output_identities.remove(&id);
    ctx.state.output_monitor_keys.remove(&id);

    if let Some(ActiveGrab::Move { origin_output, .. }) = &ctx.state.active_grab
        && *origin_output == id
    {
        ctx.state.active_grab = None;
        ctx.state.drag_plugin_handled = false;
        ctx.state.snap_tiled_springs = false;
        ctx.state.drop_preview = None;
    }

    ctx.state.refresh_monitor_keys();
    ctx.state.sync_focused_output_cache();
    reconcile_focus_after_topology_change(ctx);
    ctx.layout_dirty = true;
}

fn migrate_output_windows_model_a(
    ctx: &mut ReduceCtx<'_, '_>,
    from: OutputId,
    removed: &OutputCoreState,
) {
    let fallback_id = ctx.state.fallback_independent_output(from);
    let monitor_key = ctx.state.fallback_monitor_key(from, &removed.name);

    if ctx.state.focused_output == from {
        overview::close_overview_abruptly(ctx.state);
    }

    let Some(to) = fallback_id else {
        enter_zero_output_limbo(ctx.state, from, &removed.name, monitor_key);
        return;
    };

    let target_logical = ctx.state.outputs[&to].logical_rect;
    let target_usable = ctx.state.outputs[&to].usable_global_rect();
    let migrated_ws = relocate_windows_model_a(
        ctx.state,
        RelocateSource {
            output: removed,
            monitor_key: &monitor_key,
        },
        RelocateTarget {
            id: to,
            logical: target_logical,
            usable: target_usable,
        },
    );
    if !migrated_ws.is_empty() {
        ctx.effects.push(Effect::WorkspacesMigrated {
            from,
            to,
            workspaces: migrated_ws,
        });
    }
    if ctx.state.focused_output == from {
        ctx.state.focused_output = to;
        ctx.state.sync_focused_output_cache();
        ctx.state.focused =
            focus::resolve_focus_for_key(ctx.state, ctx.state.focused_workspace_key());
        ctx.effects.push(Effect::OutputFocusChanged { output: to });
    }
}

struct RelocateSource<'a> {
    output: &'a OutputCoreState,
    monitor_key: &'a MonitorKey,
}

#[derive(Clone, Copy)]
struct RelocateTarget {
    id: OutputId,
    logical: Rect,
    usable: Rect,
}

fn mark_stashed_origin_missing(win: &mut crate::state::WindowState, removed_name: &str) {
    if !win.stashed {
        return;
    }
    if win.stash_origin_output_name.is_none() && !removed_name.trim().is_empty() {
        win.stash_origin_output_name = Some(removed_name.to_owned());
    }
    win.stash_origin_output_missing = true;
}

fn enter_zero_output_limbo(
    state: &mut CompositorState,
    from: OutputId,
    removed_name: &str,
    monitor_key: MonitorKey,
) {
    state.zero_output_limbo = true;
    for (&id, win) in &mut state.windows {
        if win.output != from {
            continue;
        }
        state
            .limbo_window_monitors
            .entry(id)
            .or_insert_with(|| monitor_key.clone());
        mark_stashed_origin_missing(win, removed_name);
    }
}

fn record_and_relocate_window(
    state: &mut CompositorState,
    id: WindowId,
    source: &RelocateSource<'_>,
    target: RelocateTarget,
) -> Option<u32> {
    let src_logical = source.output.logical_rect;
    let win = state.windows.get_mut(&id)?;
    let ws = win.workspace.max(1);
    let rel_floating_rect = win
        .floating
        .then(|| {
            win.floating_rect
                .map(|r| normalize_rect_in_output(r, src_logical))
        })
        .flatten();
    state
        .return_home_bookmarks
        .entry(id)
        .or_insert_with(|| ReturnHomeBookmark {
            monitor: source.monitor_key.clone(),
            workspace_index: ws,
            rel_floating_rect,
        });
    win.output = target.id;
    focus::prune_window_from_all_focus_maps(state, id);
    let win = state.windows.get_mut(&id)?;
    if win.stashed {
        mark_stashed_origin_missing(win, &source.output.name);
        win.stash_origin_output = Some(target.id);
        return None;
    }
    let is_floating_ws = state.is_workspace_key_floating_layout(WorkspaceKey::new(target.id, ws));
    let win = state.windows.get_mut(&id)?;
    floating::reconcile_window_floating_rects(
        win,
        floating::FloatingReconcileOpts {
            is_floating_ws,
            translation: Some((src_logical, target.logical)),
            usable: target.usable,
            skip_pose: state.overview.active,
        },
    );
    Some(ws)
}

fn relocate_windows_model_a(
    state: &mut CompositorState,
    source: RelocateSource<'_>,
    target: RelocateTarget,
) -> Vec<u32> {
    let from = source.output.id;
    let mut migrated_set = BTreeSet::new();
    let win_ids: Vec<WindowId> = state
        .windows
        .values()
        .filter(|w| w.output == from)
        .map(|w| w.id)
        .collect();

    for id in win_ids {
        if let Some(ws) = record_and_relocate_window(state, id, &source, target) {
            migrated_set.insert(ws);
        }
    }

    migrated_set.into_iter().collect()
}

fn reconcile_restored_window_rect(
    state: &mut CompositorState,
    id: WindowId,
    bm: &ReturnHomeBookmark,
    dst_out: &OutputCoreState,
) {
    let output = dst_out.id;
    let dest_ws = bm.workspace_index.max(1);
    let dst_logical = dst_out.logical_rect;
    let dst_usable = dst_out.usable_global_rect();
    let is_floating_ws = state.is_workspace_key_floating_layout(WorkspaceKey::new(output, dest_ws));
    let skip_pose = state.overview.active;
    let Some(old_output) = state.windows.get(&id).map(|w| w.output) else {
        return;
    };
    let src_logical = state.outputs.get(&old_output).map(|o| o.logical_rect);
    let Some(win) = state.windows.get_mut(&id) else {
        return;
    };
    win.output = output;
    win.workspace = dest_ws;
    if let Some(rel) = bm.rel_floating_rect
        && win.floating
    {
        let restored = denormalize_rect_in_output(rel, dst_logical);
        win.floating_rect = Some(floating::clamp_floating_rect_to_usable(
            restored, dst_usable,
        ));
        return;
    }
    if old_output == output {
        return;
    }
    floating::reconcile_window_floating_rects(
        win,
        floating::FloatingReconcileOpts {
            is_floating_ws,
            translation: src_logical.map(|src| (src, dst_logical)),
            usable: dst_usable,
            skip_pose,
        },
    );
}

fn restore_single_bookmarked_window(
    ctx: &mut ReduceCtx<'_, '_>,
    id: WindowId,
    bm: ReturnHomeBookmark,
    dst_out: &OutputCoreState,
) {
    ctx.state.return_home_bookmarks.remove(&id);
    ctx.state.limbo_window_monitors.remove(&id);
    let output = dst_out.id;
    let dest_ws = bm.workspace_index.max(1);
    let Some((old_output, old_ws, stashed)) = ctx
        .state
        .windows
        .get(&id)
        .map(|w| (w.output, w.workspace, w.stashed))
    else {
        return;
    };
    if stashed {
        if let Some(win) = ctx.state.windows.get_mut(&id) {
            win.output = output;
            win.workspace = dest_ws;
            win.stash_origin_output = Some(output);
            win.stash_origin_workspace = Some(dest_ws);
            win.stash_origin_output_name = Some(dst_out.name.clone());
            win.stash_origin_output_missing = false;
        }
        return;
    }
    reconcile_restored_window_rect(ctx.state, id, &bm, dst_out);
    if old_output != output || old_ws != dest_ws {
        focus::prune_window_from_all_focus_maps(ctx.state, id);
    }
}

fn restore_bookmarked_windows_to_output(ctx: &mut ReduceCtx<'_, '_>, output: OutputId) {
    let Some(target_key) = ctx.state.output_monitor_keys.get(&output).cloned() else {
        return;
    };
    let Some(dst_out) = ctx
        .state
        .outputs
        .get(&output)
        .filter(|o| o.is_independent())
        .cloned()
    else {
        return;
    };
    let matching: Vec<(WindowId, ReturnHomeBookmark)> = ctx
        .state
        .return_home_bookmarks
        .iter()
        .filter(|(_, bm)| bm.monitor == target_key)
        .map(|(&id, bm)| (id, bm.clone()))
        .collect();

    for (id, bm) in matching {
        restore_single_bookmarked_window(ctx, id, bm, &dst_out);
    }
}

fn reattach_single_limbo_window(
    state: &mut CompositorState,
    id: WindowId,
    output: OutputId,
    dst_key: &MonitorKey,
) {
    let recorded_monitor = state.limbo_window_monitors.remove(&id);
    let has_bookmark = state.return_home_bookmarks.contains_key(&id);
    let dst_name = state.outputs.get(&output).map(|o| o.name.clone());
    let Some(win) = state.windows.get_mut(&id) else {
        return;
    };
    let matches_recorded = recorded_monitor
        .as_ref()
        .is_some_and(|orig| orig == dst_key);
    let matched_origin = !has_bookmark && matches_recorded;
    if let Some(orig_key) = recorded_monitor
        && &orig_key != dst_key
    {
        let ws = win.workspace.max(1);
        state
            .return_home_bookmarks
            .entry(id)
            .or_insert_with(|| ReturnHomeBookmark {
                monitor: orig_key,
                workspace_index: ws,
                rel_floating_rect: None,
            });
    }
    win.output = output;
    if !win.stashed {
        return;
    }
    win.stash_origin_output = Some(output);
    win.stash_origin_output_missing = !matched_origin;
    if matched_origin {
        win.stash_origin_output_name = dst_name;
    }
}

fn reattach_limbo_windows_to_output(ctx: &mut ReduceCtx<'_, '_>, output: OutputId) {
    let Some(dst_key) = ctx.state.output_monitor_keys.get(&output).cloned() else {
        return;
    };
    let orphans: Vec<WindowId> = ctx
        .state
        .windows
        .iter()
        .filter(|(_, w)| {
            !ctx.state
                .outputs
                .get(&w.output)
                .is_some_and(OutputCoreState::is_independent)
        })
        .map(|(&id, _)| id)
        .collect();

    for id in orphans {
        reattach_single_limbo_window(ctx.state, id, output, &dst_key);
    }
}

fn sync_linked_workspace_after_reconnect(state: &mut CompositorState, output: OutputId) {
    if state.workspace_switching != WorkspaceSwitchingMode::Linked {
        return;
    }
    let linked_ws = state.active_workspace.max(1);
    if let Some(out) = state.outputs.get_mut(&output)
        && out.is_independent()
        && out.active_workspace != linked_ws
    {
        out.prev_workspace = out.active_workspace.max(1);
        out.active_workspace = linked_ws;
    }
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
    ctx.state.focused = focus::resolve_focus_for_key(ctx.state, ctx.state.focused_workspace_key());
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
    let target_key = WorkspaceKey::new(output, target_out.active_workspace);

    let Some(src_key) = ctx
        .state
        .windows
        .get(&window)
        .filter(|w| !w.stashed)
        .map(|w| w.workspace_key())
    else {
        return;
    };
    if src_key == target_key {
        return;
    }

    workspace_move::move_windows_to_key_internal(ctx, &[window], target_key, None);
}
