// SPDX-License-Identifier: MIT

mod ctx;
mod floating;
pub(crate) mod focus;
mod grab;
mod grab_resize;
pub(crate) mod layout_apply;
mod lock_policy;
mod minimize;
mod monitor;
pub(crate) mod overview;
mod overview_launch;
mod overview_nav;
pub(crate) mod resize;
pub(crate) mod spatial;
mod stash;
mod window;
mod window_modes;
mod workspace;
mod workspace_move;

use crate::action::Action;
use crate::effect::Effect;
use crate::geometry::{ChromeMode, Rect, Size, WindowId};
use crate::layout_contract::LayoutEvent;
use crate::overview::OverviewItemId;
use crate::state::{ActiveGrab, CompositorState, StashSuspendState, WindowState};

use self::ctx::ReduceCtx;
use self::workspace_move::RelocateRequest;

pub use self::floating::clamp_floating_rect_to_usable;

#[must_use]
pub fn reduce(state: &mut CompositorState, action: Action) -> Vec<Effect> {
    reduce_with_layout(state, action, None)
}

#[must_use]
pub fn reduce_with_layout(
    state: &mut CompositorState,
    action: Action,
    mut layout: Option<&mut dyn crate::LayoutEngine>,
) -> Vec<Effect> {
    if state.is_locked() && lock_policy::is_blocked_while_locked(&action) {
        return Vec::new();
    }

    let mut ctx = ReduceCtx::new(state, &mut layout);
    dispatch_action(&mut ctx, action);
    finalize_reduce(&mut ctx);
    ctx.effects
}

fn dispatch_action(ctx: &mut ReduceCtx<'_, '_>, action: Action) {
    let action = match try_dispatch_output_or_workspace(ctx, action) {
        Ok(()) => return,
        Err(a) => a,
    };
    let action = match try_dispatch_window_or_focus(ctx, action) {
        Ok(()) => return,
        Err(a) => a,
    };
    let action = match try_dispatch_grab_or_layout(ctx, action) {
        Ok(()) => return,
        Err(a) => a,
    };
    let action = match try_dispatch_overview_or_stash(ctx, action) {
        Ok(()) => return,
        Err(a) => a,
    };
    dispatch_session_and_shell(ctx, action);
}

fn try_dispatch_output_or_workspace(
    ctx: &mut ReduceCtx<'_, '_>,
    action: Action,
) -> Result<(), Action> {
    let action = match try_dispatch_output_action(ctx, action) {
        Ok(()) => return Ok(()),
        Err(a) => a,
    };
    let action = match try_dispatch_workspace_nav(ctx, action) {
        Ok(()) => return Ok(()),
        Err(a) => a,
    };
    try_dispatch_workspace_layout_and_move(ctx, action)
}

fn try_dispatch_output_action(ctx: &mut ReduceCtx<'_, '_>, action: Action) -> Result<(), Action> {
    match action {
        Action::OutputResized(size) => monitor::handle_output_resized(ctx, size),
        Action::SetTopInset(inset) => monitor::handle_set_top_inset(ctx, inset),
        Action::SetWindowGaps {
            inner_gap,
            outer_gap,
        } => monitor::handle_set_window_gaps(ctx, inner_gap, outer_gap),
        Action::OutputAdded(spec) => monitor::handle_output_added(ctx, spec, None),
        Action::OutputAddedWithIdentity { spec, identity } => {
            monitor::handle_output_added(ctx, spec, Some(*identity));
        }
        Action::OutputUpdated(spec) => monitor::handle_output_updated(ctx, spec),
        Action::OutputRemoved { id } => monitor::handle_output_removed(ctx, id),
        Action::FocusOutput { id } => monitor::focus_output_internal(ctx, id),
        Action::FocusOutputDirection(dir) => monitor::handle_focus_output_direction(ctx, dir),
        Action::MoveWindowToOutput { window, output } => {
            monitor::handle_move_window_to_output(ctx, window, output);
        }
        Action::SetOutputInsets { output, insets } => {
            monitor::handle_set_output_insets(ctx, output, insets);
        }
        Action::SetOutputMonitorIdentity { output, identity } => {
            monitor::handle_set_output_monitor_identity(ctx, output, *identity);
        }
        other => return Err(other),
    }
    Ok(())
}

fn try_dispatch_workspace_nav(ctx: &mut ReduceCtx<'_, '_>, action: Action) -> Result<(), Action> {
    match action {
        Action::SwitchWorkspaceOnOutput { output, workspace } => {
            workspace::switch_workspace_on_output_internal(ctx, output, workspace.max(1));
        }
        Action::SwitchWorkspace(ws) => workspace::switch_workspace_internal(ctx, ws.max(1)),
        Action::FocusWorkspaceDelta(delta) => workspace::handle_focus_workspace_delta(ctx, delta),
        Action::FocusWorkspacePrevious => workspace::handle_focus_workspace_previous(ctx),
        Action::SetWorkspaceCount(count) => {
            let _ = ctx.state.set_workspace_count(count);
        }
        Action::SetWorkspaceSwitching(mode) => {
            workspace::handle_set_workspace_switching(ctx, mode);
        }
        other => return Err(other),
    }
    Ok(())
}

fn try_dispatch_workspace_layout_and_move(
    ctx: &mut ReduceCtx<'_, '_>,
    action: Action,
) -> Result<(), Action> {
    match action {
        Action::SetAvailableLayouts {
            layouts,
            default_layout,
        } => workspace::handle_set_available_layouts(ctx, layouts, default_layout),
        Action::SetDisabledLayouts(disabled) => {
            workspace::handle_set_disabled_layouts(ctx, disabled);
        }
        Action::CycleWorkspaceLayout => workspace::handle_cycle_workspace_layout(ctx),
        Action::CycleWorkspaceLayoutOnOutput { output } => {
            workspace::handle_cycle_workspace_layout_on_output(ctx, output);
        }
        Action::SetWorkspaceLayout(layout_id) => {
            workspace::handle_set_workspace_layout(ctx, layout_id);
        }
        Action::SetWorkspaceLayoutOnOutput { output, layout_id } => {
            workspace::handle_set_workspace_layout_on_output(ctx, output, layout_id);
        }
        Action::SetWorkspaceLayouts(layouts) => {
            workspace::handle_set_workspace_layouts(ctx, layouts);
        }
        Action::SetOutputWorkspaceLayouts { output, layouts } => {
            workspace::handle_set_output_workspace_layouts(ctx, output, layouts);
        }
        Action::MoveFocusedToWorkspace(ws) => {
            workspace_move::handle_move_focused_to_workspace(ctx, ws);
        }
        Action::MoveWindowsToWorkspace { windows, workspace } => {
            workspace_move::move_windows_to_workspace_internal(
                ctx,
                &windows,
                workspace.max(1),
                None,
            );
        }
        Action::RelocateWindowToWorkspace {
            windows,
            output,
            workspace,
            restore_focus,
            restore_fullscreen,
            restore_last_fullscreen_focus,
            restore_maximized,
            restore_last_maximized_focus,
        } => {
            workspace_move::handle_relocate_window_to_workspace(
                ctx,
                RelocateRequest {
                    windows,
                    output,
                    workspace,
                    restore_focus,
                    restore_fullscreen: restore_fullscreen.into_vec(),
                    restore_last_fullscreen_focus,
                    restore_maximized: restore_maximized.into_vec(),
                    restore_last_maximized_focus,
                },
            );
        }
        other => return Err(other),
    }
    Ok(())
}

fn try_dispatch_window_or_focus(ctx: &mut ReduceCtx<'_, '_>, action: Action) -> Result<(), Action> {
    let action = match try_dispatch_window_lifecycle(ctx, action) {
        Ok(()) => return Ok(()),
        Err(a) => a,
    };
    let action = match try_dispatch_window_modes(ctx, action) {
        Ok(()) => return Ok(()),
        Err(a) => a,
    };
    try_dispatch_focus_action(ctx, action)
}

fn try_dispatch_window_lifecycle(
    ctx: &mut ReduceCtx<'_, '_>,
    action: Action,
) -> Result<(), Action> {
    match action {
        Action::WindowAdded { id } => window::handle_window_added(ctx, id),
        Action::WindowAddedWithPlacement { id, placement } => {
            window::handle_window_added_with_placement(ctx, id, placement);
        }
        Action::WindowAddedOnWorkspace { id, workspace } => {
            window::handle_window_added_on_workspace(ctx, id, workspace);
        }
        Action::WindowRemoved { id } => window::handle_window_removed(ctx, id),
        Action::WindowCommittedSize { id, size } => {
            window::handle_window_committed_size(ctx, id, size);
        }
        Action::SetWindowSizeHints { id, hints } => {
            window::handle_set_window_size_hints(ctx, id, hints);
        }
        Action::WindowMetadataChanged { id, app_id, title } => {
            window::handle_window_metadata_changed(ctx, id, app_id, title);
        }
        Action::CloseFocused => window::handle_close_focused(ctx),
        Action::SetUrgent { id, urgent } => window::handle_set_urgent(ctx, id, urgent),
        other => return Err(other),
    }
    Ok(())
}

fn try_dispatch_window_modes(ctx: &mut ReduceCtx<'_, '_>, action: Action) -> Result<(), Action> {
    match action {
        Action::SetFloatingRect { id, rect } => floating::handle_set_floating_rect(ctx, id, rect),
        Action::UpdateFloatingRect { id, rect } => {
            floating::handle_update_floating_rect(ctx, id, rect);
        }
        Action::UpdateDraggedFloatingWindow {
            id,
            rect,
            target_output,
        } => {
            floating::handle_update_dragged_floating_window(ctx, id, rect, target_output);
        }
        Action::ToggleFloating { id } => window_modes::handle_toggle_floating(ctx, id),
        Action::ToggleFocusedFloating => window_modes::handle_toggle_focused_floating(ctx),
        Action::ToggleFullscreen => window_modes::handle_toggle_fullscreen(ctx),
        Action::SetFullscreen { id, fullscreen } => {
            window_modes::handle_set_fullscreen(ctx, id, fullscreen);
        }
        Action::SetMaximized { id, maximized } => {
            window_modes::handle_set_maximized(ctx, id, maximized);
        }
        Action::ToggleMaximize => window_modes::handle_toggle_maximize(ctx),
        other => return Err(other),
    }
    Ok(())
}

fn try_dispatch_focus_action(ctx: &mut ReduceCtx<'_, '_>, action: Action) -> Result<(), Action> {
    match action {
        Action::RestoreLastMinimized => minimize::restore_last_minimized(ctx),
        Action::SetMinimized { id, minimized } => minimize::set_minimized(ctx, id, minimized),
        Action::FocusWindow { id } => focus::handle_focus_window(ctx, id),
        Action::FocusNext => spatial::handle_focus_cycle(ctx, true),
        Action::FocusPrev => spatial::handle_focus_cycle(ctx, false),
        Action::FocusDirection(dir) => spatial::handle_focus_direction(ctx, dir),
        Action::MoveDirection(dir) => spatial::handle_move_direction(ctx, dir),
        Action::SwapMaster => spatial::handle_swap_master(ctx),
        Action::SwitchFocusBetweenFloatingAndTiling => {
            focus::handle_switch_floating_tiling_focus(ctx);
        }
        other => return Err(other),
    }
    Ok(())
}

fn try_dispatch_grab_or_layout(ctx: &mut ReduceCtx<'_, '_>, action: Action) -> Result<(), Action> {
    let action = match try_dispatch_grab_and_resize(ctx, action) {
        Ok(()) => return Ok(()),
        Err(a) => a,
    };
    try_dispatch_layout_action(ctx, action)
}

fn try_dispatch_grab_and_resize(ctx: &mut ReduceCtx<'_, '_>, action: Action) -> Result<(), Action> {
    match action {
        Action::ResizeFocused { dx, dy } => resize::handle_resize_focused(ctx, dx, dy),
        Action::ResizeMaster { delta } => resize::handle_resize_master(ctx, delta),
        Action::BeginMove { window, pointer } => grab::handle_begin_move(ctx, window, pointer),
        Action::BeginResize {
            window,
            pointer,
            edges,
        } => grab::handle_begin_resize(ctx, window, pointer, edges),
        Action::UpdateGrab { pointer } => grab::handle_update_grab(ctx, pointer),
        Action::EndGrab => grab::handle_end_grab(ctx),
        Action::CancelGrab => grab::handle_cancel_grab(ctx),
        other => return Err(other),
    }
    Ok(())
}

fn try_dispatch_layout_action(ctx: &mut ReduceCtx<'_, '_>, action: Action) -> Result<(), Action> {
    match action {
        Action::LayoutCommand { command, args } => {
            layout_apply::handle_layout_command(ctx, None, &command, &args);
        }
        Action::LayoutCommandOnOutput {
            output,
            command,
            args,
        } => {
            layout_apply::handle_layout_command(ctx, Some(output), &command, &args);
        }
        Action::LayoutGesture {
            phase,
            fingers,
            dx,
            dy,
            vx,
            vy,
        } => {
            let event = LayoutEvent::GestureSwipe {
                phase,
                fingers,
                dx,
                dy,
                vx,
                vy,
            };
            layout_apply::handle_layout_gesture(ctx, event, phase);
        }
        Action::LayoutScrollAxis { dx, dy, modifiers } => {
            layout_apply::handle_layout_scroll_axis(ctx, dx, dy, modifiers);
        }
        Action::Relayout => ctx.layout_dirty = true,
        other => return Err(other),
    }
    Ok(())
}

fn try_dispatch_overview_or_stash(
    ctx: &mut ReduceCtx<'_, '_>,
    action: Action,
) -> Result<(), Action> {
    let action = match try_dispatch_stash_action(ctx, action) {
        Ok(()) => return Ok(()),
        Err(a) => a,
    };
    let action = match try_dispatch_overview_lifecycle(ctx, action) {
        Ok(()) => return Ok(()),
        Err(a) => a,
    };
    let action = match try_dispatch_overview_nav(ctx, action) {
        Ok(()) => return Ok(()),
        Err(a) => a,
    };
    try_dispatch_overview_filter(ctx, action)
}

fn try_dispatch_stash_action(ctx: &mut ReduceCtx<'_, '_>, action: Action) -> Result<(), Action> {
    match action {
        Action::StashFocused => stash::handle_stash_focused(ctx),
        Action::StashWindow(id) => stash::handle_stash_window(ctx, id),
        Action::UnstashWindow {
            id,
            target_workspace,
        } => stash::handle_unstash_window(ctx, id, target_workspace),
        Action::ToggleStashSelectedInOverview => {
            stash::handle_toggle_stash_selected_in_overview(ctx);
        }
        Action::OverviewRevealSelected(action) => {
            overview_nav::reveal_selected_overview_item(ctx, action);
        }
        Action::WindowSuspendStateChanged { id, state } => {
            stash::handle_window_suspend_state_changed(ctx, id, state);
        }
        other => return Err(other),
    }
    Ok(())
}

fn try_dispatch_overview_lifecycle(
    ctx: &mut ReduceCtx<'_, '_>,
    action: Action,
) -> Result<(), Action> {
    match action {
        Action::ToggleOverview => overview::handle_toggle_overview(ctx),
        Action::OpenOverview => overview::handle_open_overview(ctx),
        Action::CloseOverview { mode } => overview::handle_close_overview(ctx, mode),
        Action::SyncAppCatalog(entries) => overview::handle_sync_app_catalog(ctx, entries),
        Action::OverviewLaunchFinished {
            request_id,
            ok,
            error,
        } => overview_launch::handle_launch_finished(ctx, request_id, ok, error),
        Action::OverviewRetryFailedLaunch => overview_launch::handle_retry_failed_launch(ctx),
        Action::OverviewDismissLaunchFailure => overview_launch::handle_dismiss_launch_failure(ctx),
        other => return Err(other),
    }
    Ok(())
}

fn try_dispatch_overview_nav(ctx: &mut ReduceCtx<'_, '_>, action: Action) -> Result<(), Action> {
    match action {
        Action::OverviewSelectDelta(delta) => overview_nav::handle_select_delta(ctx, delta),
        Action::OverviewMoveSelection(dir) => overview_nav::handle_move_selection(ctx, dir),
        Action::OverviewJumpSection(delta) => overview_nav::handle_jump_section(ctx, delta),
        Action::OverviewSelectIndex(idx) => overview_nav::handle_select_index(ctx, idx),
        Action::OverviewSelectItem(item) => overview_nav::handle_select_item(ctx, item),
        Action::OverviewSelectWindow(id) => {
            overview_nav::handle_select_item(ctx, OverviewItemId::Window(id));
        }
        Action::OverviewHoverItem(hovered) => overview_nav::handle_hover_item(ctx, hovered),
        Action::OverviewHoverWindow(hovered) => overview_nav::handle_hover_window(ctx, hovered),
        other => return Err(other),
    }
    Ok(())
}

fn try_dispatch_overview_filter(ctx: &mut ReduceCtx<'_, '_>, action: Action) -> Result<(), Action> {
    match action {
        Action::OverviewPanCamera(dx) => overview_nav::handle_pan_camera(ctx, dx),
        Action::OverviewScrollY(dy) => overview_nav::handle_scroll_y(ctx, dy),
        Action::OverviewSwitchWorkspaceDelta(delta) => {
            overview_nav::handle_switch_workspace_delta(ctx, delta);
        }
        Action::OverviewFilterAppend(text) => overview_nav::handle_filter_append(ctx, text),
        Action::OverviewFilterPop => overview_nav::handle_filter_pop(ctx),
        Action::OverviewFilterPopWord => overview_nav::handle_filter_pop_word(ctx),
        Action::OverviewFilterClear => overview_nav::handle_filter_clear(ctx),
        Action::OverviewSetFilter(query) => overview_nav::handle_set_filter(ctx, query),
        Action::OverviewToggleStashFilter => overview_nav::handle_toggle_stash_filter(ctx),
        Action::OverviewSetStashFilter(enabled) => {
            overview_nav::handle_set_stash_filter(ctx, enabled);
        }
        other => return Err(other),
    }
    Ok(())
}

fn dispatch_session_and_shell(ctx: &mut ReduceCtx<'_, '_>, action: Action) {
    let action = match try_dispatch_session_action(ctx, action) {
        Ok(()) => return,
        Err(a) => a,
    };
    let action = match try_dispatch_shell_action(ctx, action) {
        Ok(()) => return,
        Err(a) => a,
    };
    dispatch_hardware_effect(ctx, action);
}

fn try_dispatch_session_action(ctx: &mut ReduceCtx<'_, '_>, action: Action) -> Result<(), Action> {
    match action {
        Action::LockSession => lock_policy::handle_lock_session(ctx),
        Action::SessionLockConfirmed => lock_policy::handle_session_lock_confirmed(ctx),
        Action::SessionLockCrashed => lock_policy::handle_session_lock_crashed(ctx),
        Action::SessionUnlocked => lock_policy::handle_session_unlocked(ctx),
        Action::SetDpms(mode) => {
            lock_policy::handle_set_dpms(ctx, mode, crate::power::DpmsOffSource::Explicit);
        }
        Action::SetDpmsWithSource { mode, source } => {
            lock_policy::handle_set_dpms(ctx, mode, source);
        }
        Action::SetOutputDpms { output, mode } => {
            lock_policy::handle_set_output_dpms(ctx, output, mode);
        }
        Action::SetPowerSessionActive(active) => {
            lock_policy::handle_set_power_session_active(ctx, active);
        }
        Action::SetLidPolicy(policy) => lock_policy::handle_set_lid_policy(ctx, policy),
        Action::UpdateLidState { source, closed } => {
            lock_policy::handle_update_lid_state(ctx, source, closed);
        }
        Action::ClearLogindLidAuthority => lock_policy::handle_clear_logind_lid_authority(ctx),
        Action::PowerSleepResume => lock_policy::handle_power_sleep_resume(ctx),
        Action::PowerUserInput(kind) => lock_policy::handle_power_user_input(ctx, kind),
        Action::AdvanceSuspendBarrier {
            locked_frame_submitted,
            timed_out,
        } => {
            lock_policy::handle_advance_suspend_barrier(ctx, locked_frame_submitted, timed_out);
        }
        Action::Spawn { program, args } => lock_policy::handle_spawn(ctx, program, args),
        Action::Quit => ctx.effects.push(Effect::QuitCompositor),
        other => return Err(other),
    }
    Ok(())
}

fn try_dispatch_shell_action(ctx: &mut ReduceCtx<'_, '_>, action: Action) -> Result<(), Action> {
    let effect = match action {
        Action::ToggleLauncher => Effect::ToggleLauncher,
        Action::OpenSettings { page } => Effect::OpenSettings { page },
        Action::OpenWallpaperPicker => Effect::OpenWallpaperPicker,
        Action::NextWallpaper => Effect::NextWallpaper,
        Action::OpenCaptureOverlay { mode } => Effect::OpenCaptureOverlay { mode },
        Action::ToggleScreenRecording => Effect::ToggleScreenRecording,
        Action::ToggleBar => Effect::ToggleBar,
        Action::OpenPowerMenu => Effect::OpenPowerMenu,
        Action::ToggleHdrPopover => {
            let target_window = ctx
                .state
                .focused
                .filter(|id| ctx.state.windows.get(id).is_some_and(|w| !w.is_hidden()));
            let output = target_window
                .and_then(|id| ctx.state.windows.get(&id))
                .map_or(ctx.state.focused_output, |w| w.output);
            Effect::ToggleHdrPopover {
                target_window,
                output,
            }
        }
        Action::ToggleFocusedOutputHdr => Effect::ToggleOutputHdr {
            output: ctx.state.focused_output,
        },
        other => return Err(other),
    };
    ctx.effects.push(effect);
    Ok(())
}

fn dispatch_hardware_effect(ctx: &mut ReduceCtx<'_, '_>, action: Action) {
    let effect = match action {
        Action::CycleKeyboardLayout { delta } => Effect::CycleKeyboardLayout { delta },
        Action::SetKeyboardLayoutIndex(index) => Effect::SetKeyboardLayoutIndex(index),
        Action::Audio(cmd) => Effect::Audio(cmd),
        Action::Media(cmd) => Effect::Media(cmd),
        Action::Brightness(cmd) => Effect::Brightness(cmd),
        Action::Notifications(cmd) => Effect::Notifications(cmd),
        Action::OpenShellModal {
            modal_id,
            args_json,
        } => Effect::OpenShellModal {
            modal_id,
            args_json,
        },
        other => {
            debug_assert!(false, "unhandled Action variant in reducer: {other:?}");
            return;
        }
    };
    ctx.effects.push(effect);
}

fn finalize_reduce(ctx: &mut ReduceCtx<'_, '_>) {
    if ctx.state.is_locked() {
        ctx.state.focused = None;
    }

    clear_obstructing_on_focus_change(ctx);
    notify_layout_focus_change(ctx);

    if ctx.state.is_locked() {
        ctx.state.focused = None;
    }

    let focus_changed = ctx.state.focused != ctx.prev_focus;
    record_focused_window_tracking(ctx.state, focus_changed);

    if ctx.layout_dirty {
        layout_apply::apply_layout(ctx.state, ctx.layout);
        grab::apply_active_move_pose(ctx.state);
        if let Some((drag_id, drag_rect)) = ctx.raise_dragged_window {
            floating::apply_dragged_floating_pose(ctx.state, drag_id, drag_rect);
        }
        ctx.configure_dirty = true;
    }

    if ctx.state.is_locked() {
        ctx.state.focused = None;
    }

    if focus_changed {
        ctx.effects.push(Effect::SetKeyboardFocus {
            id: ctx.state.focused,
        });
        ctx.configure_dirty = true;
    }

    emit_configure_effects_if_needed(ctx);
}

fn clear_obstructing_on_focus_change(ctx: &mut ReduceCtx<'_, '_>) {
    if ctx.state.overview.active || ctx.state.is_locked() || ctx.preserve_obstructing {
        return;
    }
    let focus_or_check = ctx.state.focused != ctx.prev_focus || ctx.check_obstructing_visibility;
    if !focus_or_check {
        return;
    }
    if let Some(fid) = ctx.state.focused
        && focus::exit_obstructing_visibility_for_focus(ctx.state, fid)
    {
        ctx.layout_dirty = true;
    }
}

fn notify_layout_focus_change(ctx: &mut ReduceCtx<'_, '_>) {
    if ctx.state.overview.active || ctx.state.is_locked() {
        return;
    }
    if ctx.state.focused == ctx.prev_focus && !ctx.force_focus_event {
        return;
    }
    let ws = ctx.state.active_workspace;
    let event = LayoutEvent::WindowFocused {
        id: ctx.state.focused,
        prev_id: ctx.prev_focus,
    };
    let _ = layout_apply::dispatch_layout_event(ctx, ws, &event);
    ctx.layout_dirty = true;
    if !ctx.preserve_obstructing
        && let Some(fid) = ctx.state.focused
        && focus::exit_obstructing_visibility_for_focus(ctx.state, fid)
    {
        ctx.layout_dirty = true;
    }
}

fn record_focused_window_tracking(state: &mut CompositorState, focus_changed: bool) {
    let Some(fid) = state.focused else {
        return;
    };
    let visible = state.is_window_visible(fid);
    let Some(key) = update_focused_window_maps(state, fid, focus_changed || visible) else {
        return;
    };
    focus::record_focus_history(state, key, fid);
}

fn update_focused_window_maps(
    state: &mut CompositorState,
    fid: crate::geometry::WindowId,
    clear_urgent: bool,
) -> Option<crate::output::WorkspaceKey> {
    let win = state.windows.get_mut(&fid)?;
    let key = win.workspace_key();
    if clear_urgent {
        win.urgent = false;
    }
    if win.fullscreen {
        state.last_fullscreen_focus.insert(key, fid);
    }
    if is_maximized_tiled(win) {
        state.last_maximized_focus.insert(key, fid);
    }
    if win.floating {
        state.last_floating_focus.insert(key, fid);
    } else {
        state.last_tiled_focus.insert(key, fid);
    }
    Some(key)
}

fn is_maximized_tiled(win: &crate::state::WindowState) -> bool {
    win.maximized && !win.fullscreen && !win.floating
}

fn emit_configure_effects_if_needed(ctx: &mut ReduceCtx<'_, '_>) {
    if !ctx.configure_dirty || ctx.state.overview.active {
        return;
    }
    if matches!(ctx.state.active_grab, Some(ActiveGrab::Move { .. })) {
        return;
    }
    let visible_keys: Vec<crate::output::WorkspaceKey> = if ctx.state.outputs.is_empty() {
        vec![ctx.state.focused_workspace_key()]
    } else {
        ctx.state.active_workspace_keys()
    };
    let floating_keys: Vec<crate::output::WorkspaceKey> = visible_keys
        .iter()
        .copied()
        .filter(|&k| ctx.state.is_workspace_key_floating_layout(k))
        .collect();
    let order = ctx.state.order.clone();
    for id in order {
        emit_configure_for_window(ctx, id, &visible_keys, &floating_keys);
    }
}

fn emit_configure_for_window(
    ctx: &mut ReduceCtx<'_, '_>,
    id: crate::geometry::WindowId,
    visible_keys: &[crate::output::WorkspaceKey],
    floating_keys: &[crate::output::WorkspaceKey],
) {
    let should_activate = ctx.state.focused == Some(id);
    let Some(win) = ctx.state.windows.get_mut(&id) else {
        return;
    };
    if win.is_hidden() {
        return;
    }
    let key = win.workspace_key();
    if !visible_keys.contains(&key) {
        deactivate_offscreen_window(win, &mut ctx.effects);
        return;
    }
    let is_floating_layout = floating_keys.contains(&key);
    let suspended = win.stash_suspend_state == StashSuspendState::ProcessFrozen;
    let next = DesiredConfigure {
        activated: should_activate,
        suspended,
        ..DesiredConfigure::placement(win, is_floating_layout, frame_size(win.desired_pose.rect))
    };
    let chrome = ctx.state.window_decorations.entry(id).or_default();
    if apply_window_configure(win, &mut chrome.configured, next) {
        ctx.effects.push(Effect::ConfigureWindow {
            id,
            size: next.size,
            activated: next.activated,
            tiled: next.tiled,
            fullscreen: next.fullscreen,
            maximized: next.maximized,
            suspended: next.suspended,
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DesiredConfigure {
    size: Size,
    chrome: ChromeMode,
    activated: bool,
    tiled: bool,
    fullscreen: bool,
    maximized: bool,
    suspended: bool,
}

fn frame_size(rect: Rect) -> Size {
    Size::new(
        (rect.width.round() as i32).max(1),
        (rect.height.round() as i32).max(1),
    )
}

impl DesiredConfigure {
    fn placement(win: &WindowState, floating_layout: bool, size: Size) -> Self {
        Self {
            size,
            chrome: win.desired_pose.chrome_mode(),
            activated: win.activated,
            tiled: !win.floating && !win.fullscreen && !floating_layout,
            fullscreen: win.fullscreen,
            maximized: win.maximized && !win.fullscreen,
            suspended: win.configured_suspended,
        }
    }
}

impl CompositorState {
    pub fn prepare_placement_configure(&mut self, id: WindowId) -> Option<&WindowState> {
        let win = self.window(id)?;
        let floating_layout = self.is_workspace_key_floating_layout(win.workspace_key());
        let size = self.placement_frame_size(win, floating_layout);
        let mut next = DesiredConfigure::placement(win, floating_layout, size);
        next.chrome = self.placement_chrome(win, &next);
        let win = self.windows.get_mut(&id)?;
        let chrome = self.window_decorations.entry(id).or_default();
        apply_window_configure(win, &mut chrome.configured, next);
        Some(win)
    }

    fn placement_chrome(&self, win: &WindowState, next: &DesiredConfigure) -> ChromeMode {
        if next.fullscreen {
            return ChromeMode::None;
        }
        if !next.tiled {
            return self.floating_chrome_mode_for_key(win.workspace_key());
        }
        if next.maximized {
            return ChromeMode::None;
        }
        // Use the same slot as placement_frame_size, even under a fullscreen overlay or
        // drag preview. Before the first layout, prefer the desktop pose over a thumbnail.
        self.window_decorations
            .get(&win.id)
            .and_then(|d| d.tiled)
            .unwrap_or_else(|| {
                self.pre_overview_pose(win.id)
                    .unwrap_or(&win.desired_pose)
                    .chrome_mode()
            })
    }

    fn placement_frame_size(&self, win: &WindowState, floating_layout: bool) -> Size {
        if win.fullscreen {
            return self
                .output(win.output)
                .map_or(self.output_size(), crate::OutputCoreState::logical_size);
        }
        if win.maximized {
            return frame_size(self.usable_rect_for_key(win.workspace_key()));
        }
        // The visual pose can be a thumbnail, a drag preview or a previous maximized frame.
        let saved = if win.floating || floating_layout {
            win.floating_rect
        } else {
            Some(win.tiled_rect)
        };
        saved
            .filter(|rect| rect.width >= 1.0 && rect.height >= 1.0)
            .map_or(win.configured_size, frame_size)
    }
}

fn apply_window_configure(
    win: &mut WindowState,
    configured_chrome: &mut ChromeMode,
    next: DesiredConfigure,
) -> bool {
    let current = DesiredConfigure {
        size: win.configured_size,
        chrome: *configured_chrome,
        activated: win.activated,
        tiled: win.configured_tiled,
        fullscreen: win.configured_fullscreen,
        maximized: win.configured_maximized,
        suspended: win.configured_suspended,
    };
    if current == next {
        return false;
    }
    win.configured_size = next.size;
    *configured_chrome = next.chrome;
    win.activated = next.activated;
    win.configured_tiled = next.tiled;
    win.configured_fullscreen = next.fullscreen;
    win.configured_maximized = next.maximized;
    win.configured_suspended = next.suspended;
    true
}

fn deactivate_offscreen_window(win: &mut crate::state::WindowState, effects: &mut Vec<Effect>) {
    let suspended = win.stash_suspend_state == StashSuspendState::ProcessFrozen;
    if !win.activated && win.configured_suspended == suspended {
        return;
    }
    win.activated = false;
    win.configured_suspended = suspended;
    effects.push(Effect::ConfigureWindow {
        id: win.id,
        size: win.configured_size,
        activated: false,
        tiled: win.configured_tiled,
        fullscreen: win.configured_fullscreen,
        maximized: win.configured_maximized,
        suspended,
    });
}
