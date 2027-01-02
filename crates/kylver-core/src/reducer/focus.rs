// SPDX-License-Identifier: MIT

use crate::effect::Effect;
use crate::geometry::WindowId;
use crate::output::WorkspaceKey;
use crate::state::{CompositorState, MAX_MODAL_ANCESTOR_HOPS, WindowState};

use super::ctx::ReduceCtx;
use super::window_modes;

pub(crate) fn handle_focus_window(ctx: &mut ReduceCtx<'_, '_>, id: WindowId) {
    let Some(key) = ctx
        .state
        .windows
        .get(&id)
        .filter(|w| !w.stashed)
        .map(WindowState::workspace_key)
    else {
        return;
    };
    if ctx.state.is_zero_output_limbo() || !ctx.state.is_workspace_key_visible(key) {
        return;
    }
    let id = super::minimize::restore_for_focus(ctx, id);
    if key.output != ctx.state.focused_output {
        ctx.state.focused_output = key.output;
        ctx.state.sync_focused_output_cache();
        ctx.effects
            .push(Effect::OutputFocusChanged { output: key.output });
    }
    ctx.state.focused = Some(id);
    ctx.check_obstructing_visibility = true;
}

pub(crate) fn handle_switch_floating_tiling_focus(ctx: &mut ReduceCtx<'_, '_>) {
    let key = ctx.state.focused_workspace_key();
    let currently_floating = ctx
        .state
        .focused
        .and_then(|id| ctx.state.windows.get(&id))
        .is_some_and(|w| !w.is_hidden() && w.floating);
    let want_floating = !currently_floating;
    if let Some(next) = find_layer_focus_target(ctx.state, key, want_floating) {
        ctx.state.focused = Some(next);
    }
}

fn find_layer_focus_target(
    state: &CompositorState,
    key: WorkspaceKey,
    want_floating: bool,
) -> Option<WindowId> {
    let matches_layer = |id: &WindowId| {
        is_active_on_key(state, id, key)
            && state
                .windows
                .get(id)
                .is_some_and(|w| w.floating == want_floating)
    };
    let last_map = if want_floating {
        &state.last_floating_focus
    } else {
        &state.last_tiled_focus
    };
    last_map
        .get(&key)
        .copied()
        .filter(matches_layer)
        .or_else(|| state.order.iter().copied().find(matches_layer))
}

pub(crate) fn is_modal_descendant_of(
    state: &CompositorState,
    child: WindowId,
    ancestor: WindowId,
) -> bool {
    let Some(key) = state.windows.get(&child).map(WindowState::workspace_key) else {
        return false;
    };
    find_parent_chain_ancestor(state, child, key, false, |w| w.id == ancestor).is_some()
}

fn is_dialog_or_modal_descendant_of(
    state: &CompositorState,
    child: WindowId,
    ancestor: WindowId,
) -> bool {
    let Some(key) = state.windows.get(&child).map(WindowState::workspace_key) else {
        return false;
    };
    find_parent_chain_ancestor(state, child, key, true, |w| w.id == ancestor).is_some()
}

fn parent_in_state(
    state: &CompositorState,
    id: WindowId,
    include_non_modal: bool,
) -> Option<WindowId> {
    state.modal_parents.get(&id).copied().or_else(|| {
        include_non_modal
            .then(|| state.dialog_parents.get(&id).copied())
            .flatten()
    })
}

fn find_parent_chain_ancestor(
    state: &CompositorState,
    child: WindowId,
    key: WorkspaceKey,
    include_non_modal: bool,
    pred: impl Fn(&WindowState) -> bool,
) -> Option<WindowId> {
    let mut cur = child;
    for _ in 0..MAX_MODAL_ANCESTOR_HOPS {
        let parent = parent_in_state(state, cur, include_non_modal)?;
        let pwin = state.windows.get(&parent)?;
        if pwin.workspace_key() != key {
            return None;
        }
        if pred(pwin) {
            return Some(parent);
        }
        cur = parent;
    }
    None
}

fn is_other_active_on_key(win: &WindowState, focused_id: WindowId, key: WorkspaceKey) -> bool {
    !win.is_hidden() && win.workspace_key() == key && win.id != focused_id
}

fn is_obstructing_fullscreen(
    state: &CompositorState,
    win: &WindowState,
    focused_id: WindowId,
    key: WorkspaceKey,
) -> bool {
    if !is_other_active_on_key(win, focused_id, key) {
        return false;
    }
    win.fullscreen && !is_dialog_or_modal_descendant_of(state, focused_id, win.id)
}

fn exit_obstructing_fullscreen_for_focus(
    state: &mut CompositorState,
    focused_id: WindowId,
) -> bool {
    let Some((key, is_fullscreen)) = state
        .windows
        .get(&focused_id)
        .filter(|w| !w.is_hidden())
        .map(|w| (w.workspace_key(), w.fullscreen))
    else {
        return false;
    };
    if is_fullscreen {
        return false;
    }
    let to_exit: Vec<WindowId> = state
        .windows
        .values()
        .filter(|w| is_obstructing_fullscreen(state, w, focused_id, key))
        .map(|w| w.id)
        .collect();
    if to_exit.is_empty() {
        return false;
    }
    for id in to_exit {
        state
            .windows
            .entry(id)
            .and_modify(|win| win.fullscreen = false);
        if state.last_fullscreen_focus.get(&key) == Some(&id) {
            state.last_fullscreen_focus.remove(&key);
        }
    }
    true
}

fn is_obstructing_maximized(
    win: &WindowState,
    focused_id: WindowId,
    key: WorkspaceKey,
    focused_is_maximized: bool,
) -> bool {
    if !is_other_active_on_key(win, focused_id, key) {
        return false;
    }
    if !win.maximized || win.fullscreen {
        return false;
    }
    !focused_is_maximized || win.floating
}

fn exit_obstructing_maximized_for_focus(state: &mut CompositorState, focused_id: WindowId) -> bool {
    let Some((key, skip, is_maximized)) = state.windows.get(&focused_id).map(|w| {
        let skip = w.fullscreen || w.floating;
        (w.workspace_key(), skip, w.maximized)
    }) else {
        return false;
    };
    if skip || state.is_workspace_key_floating_layout(key) {
        return false;
    }
    let to_exit: Vec<WindowId> = state
        .windows
        .values()
        .filter(|w| is_obstructing_maximized(w, focused_id, key, is_maximized))
        .map(|w| w.id)
        .collect();
    let mut changed = false;
    for id in to_exit {
        changed |= window_modes::unmaximize_window_state(state, id);
    }
    changed
}

pub(crate) fn exit_obstructing_visibility_for_focus(
    state: &mut CompositorState,
    focused_id: WindowId,
) -> bool {
    let exited_fs = exit_obstructing_fullscreen_for_focus(state, focused_id);
    let exited_max = exit_obstructing_maximized_for_focus(state, focused_id);
    exited_fs || exited_max
}

pub(crate) fn record_focus_history(state: &mut CompositorState, key: WorkspaceKey, id: WindowId) {
    let stack = state.workspace_focus_history.entry(key).or_default();
    if stack.last() == Some(&id) {
        return;
    }
    stack.retain(|&w| w != id);
    stack.push(id);
}

pub(crate) fn prune_window_from_focus_history(state: &mut CompositorState, id: WindowId) {
    state.workspace_focus_history.retain(|_, stack| {
        stack.retain(|&w| w != id);
        !stack.is_empty()
    });
}

pub(crate) fn prune_window_from_all_focus_maps(state: &mut CompositorState, id: WindowId) {
    state.last_tiled_focus.retain(|_, wid| *wid != id);
    state.last_floating_focus.retain(|_, wid| *wid != id);
    state.last_fullscreen_focus.retain(|_, wid| *wid != id);
    state.last_maximized_focus.retain(|_, wid| *wid != id);
    prune_window_from_focus_history(state, id);
}

fn is_active_on_key(state: &CompositorState, id: &WindowId, key: WorkspaceKey) -> bool {
    state
        .windows
        .get(id)
        .is_some_and(|w| !w.is_hidden() && w.workspace_key() == key)
}

fn is_floating_or_maximized(state: &CompositorState, id: WindowId) -> bool {
    state
        .windows
        .get(&id)
        .is_some_and(|w| w.floating || w.maximized)
}

fn is_window_floating(state: &CompositorState, id: WindowId) -> bool {
    state.windows.get(&id).is_some_and(|w| w.floating)
}

fn is_window_fullscreen(state: &CompositorState, id: WindowId) -> bool {
    state
        .windows
        .get(&id)
        .is_some_and(|w| !w.is_hidden() && w.fullscreen)
}

pub(crate) fn mru_focus_on_key(state: &CompositorState, key: WorkspaceKey) -> Option<WindowId> {
    state
        .workspace_focus_history
        .get(&key)?
        .iter()
        .rev()
        .copied()
        .find(|id| is_active_on_key(state, id, key))
}

fn preferred_by_predicate(
    state: &CompositorState,
    key: WorkspaceKey,
    hint: Option<WindowId>,
    pred: impl Fn(&WindowState) -> bool,
) -> Option<WindowId> {
    let matches = |id: &WindowId| {
        is_active_on_key(state, id, key) && state.windows.get(id).is_some_and(&pred)
    };
    hint.filter(matches)
        .or_else(|| {
            state
                .workspace_focus_history
                .get(&key)?
                .iter()
                .rev()
                .copied()
                .find(matches)
        })
        .or_else(|| state.order.iter().rev().copied().find(matches))
}

pub(crate) fn preferred_fullscreen_on_key(
    state: &CompositorState,
    key: WorkspaceKey,
) -> Option<WindowId> {
    let hint = state.last_fullscreen_focus.get(&key).copied();
    preferred_by_predicate(state, key, hint, |w| w.fullscreen)
}

pub(crate) fn preferred_maximized_tiled_on_key(
    state: &CompositorState,
    key: WorkspaceKey,
) -> Option<WindowId> {
    let hint = state.last_maximized_focus.get(&key).copied();
    preferred_by_predicate(state, key, hint, is_maximized_tiled)
}

pub(crate) fn resolve_focus_after_loss(
    state: &CompositorState,
    key: WorkspaceKey,
    plugin_suggested: Option<WindowId>,
) -> Option<WindowId> {
    let valid_suggestion = plugin_suggested.filter(|fid| is_active_on_key(state, fid, key));
    if let Some(fs_id) = preferred_fullscreen_on_key(state, key) {
        return pick_fullscreen_after_loss(state, valid_suggestion, fs_id);
    }
    if let Some(max_target) = resolve_maximized_focus_after_loss(state, key, valid_suggestion) {
        return Some(max_target);
    }
    valid_suggestion
        .or_else(|| mru_focus_on_key(state, key))
        .or_else(|| state.workspace_window_order_for_key(key).last().copied())
}

fn pick_fullscreen_after_loss(
    state: &CompositorState,
    valid_suggestion: Option<WindowId>,
    fs_id: WindowId,
) -> Option<WindowId> {
    if let Some(fid) = valid_suggestion.filter(|&id| is_window_fullscreen(state, id)) {
        return Some(fid);
    }
    Some(fs_id)
}

fn resolve_maximized_focus_after_loss(
    state: &CompositorState,
    key: WorkspaceKey,
    valid_suggestion: Option<WindowId>,
) -> Option<WindowId> {
    if state.is_workspace_key_floating_layout(key) {
        return None;
    }
    let max_id = preferred_maximized_tiled_on_key(state, key)?;
    if let Some(fid) = valid_suggestion.filter(|&id| is_floating_or_maximized(state, id)) {
        return Some(fid);
    }
    if valid_suggestion.is_none() {
        let mru_floating = mru_focus_on_key(state, key).filter(|&id| is_window_floating(state, id));
        if let Some(mru_id) = mru_floating {
            return Some(mru_id);
        }
    }
    Some(max_id)
}

pub(crate) fn top_fullscreen_on_key(
    state: &CompositorState,
    key: WorkspaceKey,
) -> Option<WindowId> {
    if let Some(fid) = state.focused.filter(|id| is_active_on_key(state, id, key)) {
        if is_window_fullscreen(state, fid) {
            return Some(fid);
        }
        if let Some(ancestor) = find_parent_chain_ancestor(state, fid, key, true, |w| w.fullscreen)
        {
            return Some(ancestor);
        }
    }
    preferred_fullscreen_on_key(state, key)
}

fn is_maximized_tiled(w: &WindowState) -> bool {
    w.maximized && !w.fullscreen && !w.floating
}

pub(crate) fn top_maximized_tiled_on_key(
    state: &CompositorState,
    key: WorkspaceKey,
) -> Option<WindowId> {
    let focused_on_key = state.focused.filter(|id| {
        state
            .windows
            .get(id)
            .is_some_and(|w| w.workspace_key() == key)
    });
    if let Some(fid) = focused_on_key {
        if state.windows.get(&fid).is_some_and(is_maximized_tiled) {
            return Some(fid);
        }
        if let Some(ancestor) =
            find_parent_chain_ancestor(state, fid, key, false, is_maximized_tiled)
        {
            return Some(ancestor);
        }
    }
    preferred_maximized_tiled_on_key(state, key)
}

pub(crate) fn resolve_focus_for_key(
    state: &CompositorState,
    key: WorkspaceKey,
) -> Option<WindowId> {
    preferred_fullscreen_on_key(state, key)
        .or_else(|| resolve_maximized_focus_for_key(state, key))
        .or_else(|| mru_focus_on_key(state, key))
        .or_else(|| {
            state
                .last_tiled_focus
                .get(&key)
                .copied()
                .filter(|id| is_active_on_key(state, id, key))
        })
        .or_else(|| {
            state
                .last_floating_focus
                .get(&key)
                .copied()
                .filter(|id| is_active_on_key(state, id, key))
        })
        .or_else(|| state.workspace_window_order_for_key(key).last().copied())
}

fn resolve_maximized_focus_for_key(state: &CompositorState, key: WorkspaceKey) -> Option<WindowId> {
    if state.is_workspace_key_floating_layout(key) {
        return None;
    }
    let max_id = preferred_maximized_tiled_on_key(state, key)?;
    let mru_override =
        mru_focus_on_key(state, key).filter(|&id| is_floating_or_maximized(state, id));
    Some(mru_override.unwrap_or(max_id))
}
