// SPDX-License-Identifier: MIT

use crate::action::Action;
use crate::effect::Effect;
use crate::layout_contract::{DragKind, LayoutEvent};
use crate::session_lock::SessionLockPhase;
use crate::state::{ActiveGrab, CloseOverviewMode};

use super::ctx::ReduceCtx;
use super::{focus, layout_apply, overview};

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
            | Action::SetDisabledLayouts(_)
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
            | Action::SetDpmsWithSource { .. }
            | Action::SetOutputDpms { .. }
            | Action::SetPowerSessionActive(_)
            | Action::SetLidPolicy(_)
            | Action::UpdateLidState { .. }
            | Action::ClearLogindLidAuthority
            | Action::PowerSleepResume
            | Action::PowerUserInput(_)
            | Action::AdvanceSuspendBarrier { .. }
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
    ctx.state.power.on_session_unlocked();
    let active_key = ctx.state.focused_workspace_key();
    let restored = ctx
        .state
        .pre_lock_focus
        .take()
        .filter(|id| {
            ctx.state
                .windows
                .get(id)
                .is_some_and(|w| !w.is_hidden() && w.workspace_key() == active_key)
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

pub(crate) fn handle_set_dpms(
    ctx: &mut ReduceCtx<'_, '_>,
    mode: crate::session_lock::DpmsMode,
    source: crate::power::DpmsOffSource,
) {
    let outputs = ctx.state.power_output_inputs();
    let powered = ctx.state.power.set_global_dpms(mode, source, &outputs);
    ctx.effects.push(Effect::ApplyDpms {
        powered,
        target: None,
    });
}

pub(crate) fn handle_set_output_dpms(
    ctx: &mut ReduceCtx<'_, '_>,
    output: crate::output::OutputId,
    mode: crate::session_lock::DpmsMode,
) {
    let outputs = ctx.state.power_output_inputs();
    let target = ctx.state.power.set_output_dpms(output, mode, &outputs);
    ctx.effects.push(Effect::ApplyDpms {
        powered: target.is_on(),
        target: Some(output),
    });
}

pub(crate) fn handle_set_power_session_active(ctx: &mut ReduceCtx<'_, '_>, active: bool) {
    let was_active = ctx.state.power.session_active;
    ctx.state.power.session_active = active;
    if was_active && !active {
        ctx.state.power.cancel_pending_suspend();
    }
}

pub(crate) fn handle_set_lid_policy(
    ctx: &mut ReduceCtx<'_, '_>,
    policy: crate::session_lock::LidCloseAction,
) {
    ctx.state.power.lid_policy = policy;
}

pub(crate) fn handle_update_lid_state(
    ctx: &mut ReduceCtx<'_, '_>,
    source: crate::power::LidStateSource,
    closed: bool,
) {
    let outputs = ctx.state.power_output_inputs();
    let was_powered = ctx.state.power.any_powered(&outputs);
    let outcome = ctx.state.power.apply_lid_update(source, closed, &outputs);
    if outcome.lock_session {
        handle_lock_session(ctx);
    }
    let now_powered = ctx.state.power.any_powered(&outputs);
    if now_powered != was_powered {
        ctx.effects.push(Effect::ApplyDpms {
            powered: now_powered,
            target: None,
        });
    }
}

pub(crate) fn handle_clear_logind_lid_authority(ctx: &mut ReduceCtx<'_, '_>) {
    ctx.state.power.logind_lid_authoritative = false;
}

pub(crate) fn handle_power_sleep_resume(ctx: &mut ReduceCtx<'_, '_>) {
    ctx.state.power.on_sleep_resume();
}

pub(crate) fn handle_power_user_input(
    ctx: &mut ReduceCtx<'_, '_>,
    kind: crate::power::InputWakeKind,
) {
    let outputs = ctx.state.power_output_inputs();
    let is_locked = ctx.state.is_locked();
    let outcome = ctx.state.power.on_user_input(kind, is_locked, &outputs);
    if outcome.arm_wake_key_swallow {
        ctx.effects.push(Effect::ArmWakeKeySwallow);
    }
    if outcome.woke_any_output {
        ctx.effects.push(Effect::ApplyDpms {
            powered: true,
            target: None,
        });
    }
}

pub(crate) fn handle_advance_suspend_barrier(
    ctx: &mut ReduceCtx<'_, '_>,
    locked_frame_submitted: bool,
    timed_out: bool,
) {
    let outputs = ctx.state.power_output_inputs();
    let input = crate::power::SuspendBarrierInput {
        lock_phase: ctx.state.session_lock,
        locked_frame_submitted,
        timed_out,
    };
    if ctx.state.power.advance_suspend_barrier(input, &outputs) {
        ctx.effects.push(Effect::RequestSuspend);
        ctx.state.power.clear_ready_to_suspend();
    }
}

pub(crate) fn handle_spawn(ctx: &mut ReduceCtx<'_, '_>, program: String, args: Vec<String>) {
    if !program.trim().is_empty() {
        ctx.effects.push(Effect::SpawnProcess { program, args });
    }
}
