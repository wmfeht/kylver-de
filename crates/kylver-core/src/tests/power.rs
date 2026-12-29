// SPDX-License-Identifier: MIT

use super::*;
use crate::power::{
    DesiredOutputPower, DpmsOffSource, InputWakeKind, LidStateSource, LidStateTransition,
    OutputPowerState, PowerOutputInput, PowerState, SuspendBarrierPhase, resolve_output_power,
};

fn output_spec(id: OutputId, name: &str, x: f32) -> OutputCoreState {
    OutputCoreState {
        id,
        name: name.to_owned(),
        logical_rect: Rect::new(x, 0.0, 1920.0, 1080.0),
        scale_120: 120,
        transform: 0,
        insets: OutputInsets::default(),
        active_workspace: 1,
        prev_workspace: 1,
        mirror_of: None,
        enabled: true,
    }
}

pub(super) fn laptop_state(with_external: bool) -> (CompositorState, OutputId, Option<OutputId>) {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let edp_id = OutputId::DEFAULT;
    let _ = reduce(
        &mut state,
        Action::OutputUpdated(output_spec(edp_id, "eDP-1", 0.0)),
    );
    let ext_id = with_external.then(|| {
        let id = OutputId(2);
        let _ = reduce(
            &mut state,
            Action::OutputAdded(output_spec(id, "DP-1", 1920.0)),
        );
        id
    });
    (state, edp_id, ext_id)
}

pub(super) fn close_lid(state: &mut CompositorState, source: LidStateSource) -> Vec<Effect> {
    reduce(
        state,
        Action::UpdateLidState {
            source,
            closed: true,
        },
    )
}

fn open_lid(state: &mut CompositorState, source: LidStateSource) -> Vec<Effect> {
    reduce(
        state,
        Action::UpdateLidState {
            source,
            closed: false,
        },
    )
}

pub(super) fn idle_off(state: &mut CompositorState) {
    let _ = reduce(
        state,
        Action::SetDpmsWithSource {
            mode: DpmsMode::Off,
            source: DpmsOffSource::Idle,
        },
    );
}

#[test]
fn precedence_global_and_override_dpms() {
    let edp = PowerOutputInput {
        id: OutputId(1),
        user_enabled: true,
        is_internal: true,
    };
    let ext = PowerOutputInput {
        id: OutputId(2),
        user_enabled: true,
        is_internal: false,
    };
    let both = [edp, ext];
    let mut power = PowerState::new();
    assert_eq!(
        resolve_output_power(edp, &power, &both),
        DesiredOutputPower::On
    );
    power.dpms_global_off = Some(DpmsOffSource::Idle);
    assert_eq!(
        resolve_output_power(ext, &power, &both),
        DesiredOutputPower::DpmsOff
    );
    power.dpms_global_off = None;
    power
        .dpms_output_override
        .insert(ext.id, OutputPowerState::Off);
    assert_eq!(
        resolve_output_power(ext, &power, &both),
        DesiredOutputPower::DpmsOff
    );
    assert_eq!(
        resolve_output_power(edp, &power, &both),
        DesiredOutputPower::On
    );
}

#[test]
fn precedence_clamshell_override_disabled_and_inactive() {
    let edp = PowerOutputInput {
        id: OutputId(1),
        user_enabled: true,
        is_internal: true,
    };
    let ext = PowerOutputInput {
        id: OutputId(2),
        user_enabled: true,
        is_internal: false,
    };
    let both = [edp, ext];
    let mut power = PowerState {
        lid_closed: true,
        lid_blanked: true,
        ..PowerState::new()
    };
    assert_eq!(
        resolve_output_power(edp, &power, &[edp]),
        DesiredOutputPower::DpmsOff
    );
    assert_eq!(
        resolve_output_power(edp, &power, &both),
        DesiredOutputPower::ClamshellDisabled
    );
    power.lid_policy = LidCloseAction::Ignore;
    assert_eq!(
        resolve_output_power(edp, &power, &both),
        DesiredOutputPower::On
    );
    power.lid_policy = LidCloseAction::LockAndSuspend;
    power
        .dpms_output_override
        .insert(edp.id, OutputPowerState::On);
    assert_eq!(
        resolve_output_power(edp, &power, &both),
        DesiredOutputPower::On
    );
    let disabled = PowerOutputInput {
        user_enabled: false,
        ..edp
    };
    assert_eq!(
        resolve_output_power(disabled, &power, &[disabled, ext]),
        DesiredOutputPower::Disabled
    );
    power.session_active = false;
    assert_eq!(
        resolve_output_power(ext, &power, &both),
        DesiredOutputPower::SessionInactive
    );
}

#[test]
fn lid_close_policies_undocked() {
    for (policy, lock, blank, suspend) in [
        (LidCloseAction::DisableInternalPanel, true, true, false),
        (LidCloseAction::LockOnly, true, true, false),
        (LidCloseAction::LockAndSuspend, true, true, true),
        (LidCloseAction::Ignore, false, false, false),
    ] {
        let (mut state, edp, _) = laptop_state(false);
        let _ = reduce(&mut state, Action::SetLidPolicy(policy));
        let fx = close_lid(&mut state, LidStateSource::LogindSignal);
        let expected = if blank {
            DesiredOutputPower::DpmsOff
        } else {
            DesiredOutputPower::On
        };
        assert_eq!(
            (
                state.is_locked(),
                state.power().lid_blanked,
                state.power().has_pending_suspend(),
                fx.contains(&Effect::LockSession),
                state.desired_output_power(edp),
            ),
            (lock, blank, suspend, lock, Some(expected))
        );
    }
}

#[test]
fn lid_close_policies_docked() {
    for (policy, lock) in [
        (LidCloseAction::DisableInternalPanel, false),
        (LidCloseAction::LockOnly, true),
        (LidCloseAction::LockAndSuspend, false),
        (LidCloseAction::Ignore, false),
    ] {
        let (mut state, edp, ext) = laptop_state(true);
        let _ = reduce(&mut state, Action::SetLidPolicy(policy));
        let _ = close_lid(&mut state, LidStateSource::LogindSignal);
        let expected = if policy == LidCloseAction::Ignore {
            DesiredOutputPower::On
        } else {
            DesiredOutputPower::ClamshellDisabled
        };
        assert_eq!(
            (
                state.is_locked(),
                state.power().lid_blanked,
                state.power().has_pending_suspend(),
                state.desired_output_power(ext.expect("ext")),
                state.desired_output_power(edp),
            ),
            (
                lock,
                false,
                false,
                Some(DesiredOutputPower::On),
                Some(expected)
            )
        );
    }
}

#[test]
fn logind_sync_does_not_bump_gen_and_supersedes_libinput() {
    let (mut state, edp, _) = laptop_state(false);
    let _ = reduce(
        &mut state,
        Action::SetLidPolicy(LidCloseAction::LockAndSuspend),
    );
    let fx = close_lid(&mut state, LidStateSource::LogindSync);
    assert_eq!(
        (
            fx.is_empty(),
            state.power().lid_close_gen,
            state.power().has_pending_suspend(),
            state.desired_output_power(edp),
        ),
        (true, 0, false, Some(DesiredOutputPower::On))
    );
    let _ = open_lid(&mut state, LidStateSource::LibinputFallback);
    assert!(state.power().lid_closed);
    let _ = reduce(&mut state, Action::ClearLogindLidAuthority);
    let _ = open_lid(&mut state, LidStateSource::LibinputFallback);
    assert!(!state.power().lid_closed);
}

#[test]
fn stray_input_while_lid_blanked_never_wakes_panel() {
    let (mut state, edp, _) = laptop_state(false);
    let _ = reduce(&mut state, Action::SetLidPolicy(LidCloseAction::LockOnly));
    let _ = close_lid(&mut state, LidStateSource::LogindSignal);
    idle_off(&mut state);
    for kind in [
        InputWakeKind::Keyboard,
        InputWakeKind::Pointer,
        InputWakeKind::Touch,
        InputWakeKind::Tablet,
    ] {
        let fx = reduce(&mut state, Action::PowerUserInput(kind));
        assert_eq!(
            (
                fx.is_empty(),
                state.power().dpms_global_off.is_none(),
                state.power().lid_blanked,
                state.desired_output_power(edp),
            ),
            (true, true, true, Some(DesiredOutputPower::DpmsOff))
        );
    }
    let _ = open_lid(&mut state, LidStateSource::LogindSignal);
    assert_eq!(
        state.desired_output_power(edp),
        Some(DesiredOutputPower::On)
    );
}

#[test]
fn input_wake_clears_overrides_and_arms_swallow_only_when_locked() {
    let (mut state, edp, ext) = laptop_state(true);
    let ext = ext.expect("ext");
    let _ = reduce(&mut state, Action::LockSession);
    idle_off(&mut state);
    let _ = reduce(
        &mut state,
        Action::SetOutputDpms {
            output: ext,
            mode: DpmsMode::Off,
        },
    );
    let fx = reduce(&mut state, Action::PowerUserInput(InputWakeKind::Keyboard));
    assert!(fx.contains(&Effect::ArmWakeKeySwallow));
    assert!(state.power().dpms_output_override.is_empty());
    assert_eq!(
        state.desired_output_power(edp),
        Some(DesiredOutputPower::On)
    );

    let _ = reduce(&mut state, Action::SetDpms(DpmsMode::Off));
    assert!(
        reduce(
            &mut state,
            Action::PowerUserInput(InputWakeKind::PowerOffKey)
        )
        .is_empty()
    );

    let _ = reduce(&mut state, Action::SessionUnlocked);
    let _ = reduce(&mut state, Action::SetDpms(DpmsMode::Off));
    let fx = reduce(&mut state, Action::PowerUserInput(InputWakeKind::Pointer));
    assert!(!fx.contains(&Effect::ArmWakeKeySwallow));
    assert!(fx.contains(&Effect::ApplyDpms {
        powered: true,
        target: None,
    }));
}

#[test]
fn hotplug_transitions_clamshell_and_unplug_restores_internal() {
    let (mut state, edp, _) = laptop_state(false);
    let _ = reduce(
        &mut state,
        Action::SetLidPolicy(LidCloseAction::LockAndSuspend),
    );
    let _ = close_lid(&mut state, LidStateSource::LogindSignal);
    let ext = OutputId(2);
    let _ = reduce(
        &mut state,
        Action::OutputAdded(output_spec(ext, "DP-1", 1920.0)),
    );
    assert!(!state.power().lid_blanked);
    assert!(!state.power().has_pending_suspend());
    assert_eq!(
        state.desired_output_power(edp),
        Some(DesiredOutputPower::ClamshellDisabled)
    );
    let _ = reduce(&mut state, Action::OutputRemoved { id: ext });
    assert_eq!(state.power().lid_close_gen, 1);
    assert!(!state.power().has_pending_suspend());
    assert_eq!(
        state.desired_output_power(edp),
        Some(DesiredOutputPower::On)
    );
}

#[test]
fn untargeted_targeted_dpms_resume_and_unlock() {
    let (mut state, edp, ext) = laptop_state(true);
    let ext = ext.expect("ext");
    let _ = reduce(&mut state, Action::SetLidPolicy(LidCloseAction::LockOnly));
    let _ = close_lid(&mut state, LidStateSource::LogindSignal);
    idle_off(&mut state);
    let _ = reduce(&mut state, Action::SetDpms(DpmsMode::On));
    assert_eq!(
        state.desired_output_power(ext),
        Some(DesiredOutputPower::On)
    );
    assert_eq!(
        state.desired_output_power(edp),
        Some(DesiredOutputPower::ClamshellDisabled)
    );
    let _ = reduce(
        &mut state,
        Action::SetOutputDpms {
            output: edp,
            mode: DpmsMode::On,
        },
    );
    assert_eq!(
        state.desired_output_power(edp),
        Some(DesiredOutputPower::On)
    );
}

#[test]
fn sleep_resume_preserves_lid_blank_and_unlock_clears_it() {
    let (mut state, edp, _) = laptop_state(false);
    let _ = reduce(&mut state, Action::SetLidPolicy(LidCloseAction::LockOnly));
    let _ = close_lid(&mut state, LidStateSource::LogindSignal);
    let _ = reduce(&mut state, Action::SetDpms(DpmsMode::Off));
    let _ = reduce(&mut state, Action::PowerSleepResume);
    assert!(state.power().dpms_global_off.is_none());
    assert!(state.power().lid_blanked);
    assert_eq!(
        state.desired_output_power(edp),
        Some(DesiredOutputPower::DpmsOff)
    );
    let _ = reduce(&mut state, Action::SessionUnlocked);
    assert!(!state.power().lid_blanked);
    assert_eq!(
        state.desired_output_power(edp),
        Some(DesiredOutputPower::On)
    );
}

#[test]
fn suspend_barrier_waits_for_locked_frame_and_fires_once() {
    let (mut state, _, _) = laptop_state(false);
    let _ = reduce(
        &mut state,
        Action::SetLidPolicy(LidCloseAction::LockAndSuspend),
    );
    let _ = close_lid(&mut state, LidStateSource::LogindSignal);
    let fx = reduce(
        &mut state,
        Action::AdvanceSuspendBarrier {
            locked_frame_submitted: false,
            timed_out: false,
        },
    );
    assert!(!fx.contains(&Effect::RequestSuspend));
    assert_eq!(state.power().suspend_barrier, SuspendBarrierPhase::Locking);
    let _ = reduce(&mut state, Action::SessionLockConfirmed);
    let fx = reduce(
        &mut state,
        Action::AdvanceSuspendBarrier {
            locked_frame_submitted: false,
            timed_out: false,
        },
    );
    assert_eq!(
        state.power().suspend_barrier,
        SuspendBarrierPhase::WaitForLockedFrame
    );
    assert!(!fx.contains(&Effect::RequestSuspend));
    let fx = reduce(
        &mut state,
        Action::AdvanceSuspendBarrier {
            locked_frame_submitted: true,
            timed_out: false,
        },
    );
    assert_eq!(fx, vec![Effect::RequestSuspend]);
    assert!(
        reduce(
            &mut state,
            Action::AdvanceSuspendBarrier {
                locked_frame_submitted: true,
                timed_out: false,
            },
        )
        .is_empty()
    );
}

#[test]
fn suspend_barrier_timeout_and_lid_transition_helpers() {
    let (mut state, _, _) = laptop_state(false);
    let _ = reduce(
        &mut state,
        Action::SetLidPolicy(LidCloseAction::LockAndSuspend),
    );
    let _ = close_lid(&mut state, LidStateSource::LogindSignal);
    let fx = reduce(
        &mut state,
        Action::AdvanceSuspendBarrier {
            locked_frame_submitted: false,
            timed_out: true,
        },
    );
    assert_eq!(fx, vec![Effect::RequestSuspend]);
    assert!(!state.power().has_pending_suspend());

    let mut power = PowerState::new();
    let edp = PowerOutputInput {
        id: OutputId(1),
        user_enabled: true,
        is_internal: true,
    };
    let out = power.apply_lid_update(LidStateSource::LogindSignal, false, &[edp]);
    assert_eq!(out.transition, LidStateTransition::Unchanged);
    assert!(InputWakeKind::Keyboard.is_qualifying_wake());
    assert!(!InputWakeKind::PowerOffKey.is_qualifying_wake());
}
