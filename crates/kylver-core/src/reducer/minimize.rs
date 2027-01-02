// SPDX-License-Identifier: MIT

use crate::geometry::WindowId;
use crate::layout_contract::LayoutEvent;

use super::ctx::ReduceCtx;
use super::{deactivate_offscreen_window, focus, layout_apply, overview, stash, window};

impl crate::state::CompositorState {
    #[must_use]
    pub fn last_minimized_on_focused_workspace(&self) -> Option<WindowId> {
        let key = self.focused_workspace_key();
        self.minimized_window_order()
            .iter()
            .rev()
            .copied()
            .find(|&id| {
                self.window(id)
                    .is_some_and(|win| win.minimized && win.workspace_key() == key)
            })
    }
}

pub(super) fn restore_last_minimized(ctx: &mut ReduceCtx<'_, '_>) {
    if let Some(id) = ctx.state.last_minimized_on_focused_workspace() {
        set_minimized(ctx, id, false);
    }
}

pub(super) fn set_minimized(ctx: &mut ReduceCtx<'_, '_>, id: WindowId, minimized: bool) {
    if minimized {
        minimize_group(ctx, id);
        return;
    }
    if ctx.state.is_zero_output_limbo() || !ctx.state.window(id).is_some_and(|w| w.minimized) {
        return;
    }
    let target = restore_for_focus(ctx, id);
    if ctx.state.overview.active {
        overview::refresh_overview_items(ctx.state, ctx.layout);
    } else {
        focus::handle_focus_window(ctx, target);
    }
}

fn minimize_group(ctx: &mut ReduceCtx<'_, '_>, id: WindowId) {
    let group = stash::modal_group(ctx.state, id, |w| !w.is_hidden());
    if group.is_empty() {
        return;
    }
    let lost_focus = ctx.state.focused.is_some_and(|fid| group.contains(&fid));
    for id in group {
        let Some(win) = ctx.state.windows.get_mut(&id) else {
            continue;
        };
        let key = win.workspace_key();
        win.minimized = true;
        deactivate_offscreen_window(win, &mut ctx.effects);
        ctx.state.minimized_order.push(id);
        stash::detach_window(ctx, id, key);
    }
    stash::finish_hiding(ctx, lost_focus);
}

pub(super) fn restore_for_focus(ctx: &mut ReduceCtx<'_, '_>, id: WindowId) -> WindowId {
    let Some(win) = ctx.state.window(id).filter(|w| w.minimized) else {
        return id;
    };
    let key = win.workspace_key();
    let group = stash::modal_group(ctx.state, id, |w| w.minimized);
    for id in group {
        let Some(win) = ctx.state.windows.get_mut(&id) else {
            continue;
        };
        win.minimized = false;
        let event = LayoutEvent::WindowAdded {
            id,
            app_id: win.app_id.clone(),
            title: win.title.clone(),
        };
        ctx.state.minimized_order.retain(|wid| *wid != id);
        window::promote_window_to_primary_slot(ctx.state, id);
        let _ = layout_apply::dispatch_layout_event_for_key(ctx, key, &event);
    }
    ctx.layout_dirty = true;
    stash::resolve_restore_focus_target(ctx.state, id, key)
}
