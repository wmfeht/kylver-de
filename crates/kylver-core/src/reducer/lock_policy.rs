// SPDX-License-Identifier: MIT

//! Session-lock action gating, session lock/unlock transitions, DPMS, and pass-through shell /
//! hardware actions.

use crate::action::Action;
use crate::effect::Effect;
use crate::layout_contract::{DragKind, LayoutEvent};
use crate::session_lock::SessionLockPhase;
use crate::state::{ActiveGrab, CloseOverviewMode};

use super::ctx::ReduceCtx;
use super::{focus, layout_apply, overview};

/// Returns `true` when `action` must be suppressed as a strict no-op while
/// [`crate::CompositorState::is_locked`] is `true`.
pub(crate) const fn is_blocked_while_locked(action: &Action) -> bool {
    !is_allowed_while_locked(action)
}

const fn is_allowed_while_locked(action: &Action) -> bool {
    matches!(
        action,
        Action::OutputResized(_)
            | Action::SetTopInset(_)
            | Action::SetWindowGaps { .. }
            | Action::OutputAdded(_)
            | Action::OutputAddedWithIdentity { .. }
            | Action::OutputUpdated(_)
            | Action::OutputRemoved { .. }
            | Action::SetOutputInsets { .. }
            | Action::SetOutputMonitorIdentity { .. }
            | Action::SetAvailableLayouts { .. }
            | Action::SetWorkspaceLayouts(_)
            | Action::SetOutputWorkspaceLayouts { .. }
            | Action::SetWorkspaceCount(_)
            | Action::Relayout
            | Action::WindowAdded { .. }
            | Action::WindowAddedWithPlacement { .. }
            | Action::WindowAddedOnWorkspace { .. }
            | Action::RelocateWindowToWorkspace { .. }
            | Action::WindowRemoved { .. }
            | Action::WindowCommittedSize { .. }
            | Action::SetWindowSizeHints { .. }
            | Action::WindowMetadataChanged { .. }
            | Action::WindowSuspendStateChanged { .. }
            | Action::SyncAppCatalog(_)
            | Action::OverviewLaunchFinished { .. }
            | Action::SetFloatingRect { .. }
            | Action::UpdateFloatingRect { .. }
            | Action::SetFullscreen { .. }
            | Action::SetMaximized { .. }
            | Action::SetUrgent { .. }
            | Action::Quit
            | Action::LockSession
            | Action::SessionLockConfirmed
            | Action::SessionLockCrashed
            | Action::SessionUnlocked
            | Action::SetDpms(_)
            | Action::CycleKeyboardLayout { .. }
            | Action::SetKeyboardLayoutIndex(_)
            | Action::Audio(_)
            | Action::Media(_)
            | Action::Brightness(_)
    )
}

pub(crate) fn handle_lock_session(ctx: &mut ReduceCtx<'_, '_>) {
    if ctx.state.session_lock != SessionLockPhase::Unlocked {
        return;
    }
    if ctx.state.overview.active {
        overview::close_overview_internal(ctx, CloseOverviewMode::Cancel);
    }
    cancel_active_grab_for_lock(ctx);
    ctx.state.pre_lock_focus = ctx.state.focused;
    ctx.state.focused = None;
    ctx.state.session_lock = SessionLockPhase::Locking;
    ctx.effects.push(Effect::LockSession);
    if ctx.prev_focus.is_none() {
        ctx.effects.push(Effect::SetKeyboardFocus { id: None });
    }
}

fn cancel_active_grab_for_lock(ctx: &mut ReduceCtx<'_, '_>) {
    let Some(grab) = ctx.state.active_grab.take() else {
        return;
    };
    let was_plugin = ctx.state.drag_plugin_handled;
    ctx.state.drag_plugin_handled = false;
    ctx.state.snap_tiled_springs = false;
    ctx.state.drop_preview = None;
    if was_plugin {
        let (kind, window, pointer) = match grab {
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
        let key = ctx.state.windows.get(&window).map_or_else(
            || ctx.state.focused_workspace_key(),
            crate::state::WindowState::workspace_key,
        );
        let (ox, oy) = ctx.state.output_layout_origin_for_output(key.output);
        let _ = layout_apply::dispatch_layout_event_for_key(
            ctx,
            key,
            &LayoutEvent::DragEnd {
                kind,
                window,
                pointer: (pointer.0 - ox, pointer.1 - oy),
                cancelled: true,
            },
        );
        ctx.state.drop_preview = None;
        ctx.state.snap_tiled_springs = false;
    }
    ctx.layout_dirty = true;
}

pub(crate) fn handle_session_lock_confirmed(ctx: &mut ReduceCtx<'_, '_>) {
    if matches!(
        ctx.state.session_lock,
        SessionLockPhase::Locking | SessionLockPhase::LockedCrashed
    ) {
        ctx.state.session_lock = SessionLockPhase::Locked;
    }
}

pub(crate) fn handle_session_lock_crashed(ctx: &mut ReduceCtx<'_, '_>) {
    if matches!(
        ctx.state.session_lock,
        SessionLockPhase::Locking | SessionLockPhase::Locked
    ) {
        ctx.state.session_lock = SessionLockPhase::LockedCrashed;
        ctx.effects.push(Effect::RespawnBuiltInLocker);
    }
}

pub(crate) fn handle_session_unlocked(ctx: &mut ReduceCtx<'_, '_>) {
    if !ctx.state.session_lock.is_locked() {
        return;
    }
    ctx.state.session_lock = SessionLockPhase::Unlocked;
    let active_key = ctx.state.focused_workspace_key();
    let restored = ctx
        .state
        .pre_lock_focus
        .take()
        .filter(|id| {
            ctx.state
                .windows
                .get(id)
                .is_some_and(|w| !w.stashed && w.workspace_key() == active_key)
        })
        .or_else(|| focus::preferred_fullscreen_on_key(ctx.state, active_key))
        .or_else(|| focus::mru_focus_on_key(ctx.state, active_key))
        .or_else(|| ctx.state.active_workspace_window_order().last().copied());
    ctx.state.focused = restored;
    if ctx.state.focused == ctx.prev_focus {
        ctx.effects.push(Effect::SetKeyboardFocus {
            id: ctx.state.focused,
        });
    }
}

pub(crate) fn handle_set_dpms(ctx: &mut ReduceCtx<'_, '_>, mode: crate::session_lock::DpmsMode) {
    let powered = mode.resolve(ctx.state.dpms_on);
    ctx.state.dpms_on = powered;
    ctx.effects.push(Effect::ApplyDpms { powered });
}

pub(crate) fn handle_spawn(ctx: &mut ReduceCtx<'_, '_>, program: String, args: Vec<String>) {
    if !program.trim().is_empty() {
        ctx.effects.push(Effect::SpawnProcess { program, args });
    }
}
