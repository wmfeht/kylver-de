// SPDX-License-Identifier: MIT

use super::power::{close_lid, idle_off, laptop_state};
use super::*;
use crate::power::{DesiredOutputPower, InputWakeKind, LidStateSource, SuspendBarrierPhase};

#[test]
fn targeted_on_override_cleared_by_idle_lid_and_user_input() {
    let (mut state, edp, _ext) = laptop_state(true);
    let _ = reduce(
        &mut state,
        Action::SetOutputDpms {
            output: edp,
            mode: DpmsMode::On,
        },
    );
    idle_off(&mut state);
    assert_eq!(
        state.desired_output_power(edp),
        Some(DesiredOutputPower::DpmsOff)
    );

    let _ = reduce(
        &mut state,
        Action::SetOutputDpms {
            output: edp,
            mode: DpmsMode::On,
        },
    );
    let _ = close_lid(&mut state, LidStateSource::LogindSignal);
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
    let _ = reduce(&mut state, Action::PowerUserInput(InputWakeKind::Keyboard));
    assert!(state.power().dpms_output_override.is_empty());
}

#[test]
fn targeted_on_override_does_not_defeat_undocked_lid_blank() {
    let (mut state, edp, _) = laptop_state(false);
    let _ = reduce(&mut state, Action::SetLidPolicy(LidCloseAction::LockOnly));
    let _ = reduce(
        &mut state,
        Action::SetOutputDpms {
            output: edp,
            mode: DpmsMode::On,
        },
    );
    let _ = close_lid(&mut state, LidStateSource::LogindSignal);
    assert_eq!(
        state.desired_output_power(edp),
        Some(DesiredOutputPower::DpmsOff)
    );
}

#[test]
fn vt_pause_cancels_pending_suspend() {
    let (mut state, _, _) = laptop_state(false);
    let _ = reduce(
        &mut state,
        Action::SetLidPolicy(LidCloseAction::LockAndSuspend),
    );
    let _ = close_lid(&mut state, LidStateSource::LogindSignal);
    assert!(state.power().has_pending_suspend());

    let _ = reduce(&mut state, Action::SetPowerSessionActive(false));
    assert_eq!(
        (
            state.power().has_pending_suspend(),
            state.power().suspend_barrier,
        ),
        (false, SuspendBarrierPhase::Idle)
    );

    let _ = reduce(&mut state, Action::SetPowerSessionActive(true));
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
fn user_input_dpms_state_predicate_tracks_global_and_per_output_state() {
    let (mut state, edp, _) = laptop_state(false);
    assert!(!state.power().has_user_input_dpms_state());

    let _ = reduce(&mut state, Action::SetLidPolicy(LidCloseAction::LockOnly));
    let _ = close_lid(&mut state, LidStateSource::LogindSignal);
    assert!(state.power().lid_blanked);
    assert!(!state.power().has_user_input_dpms_state());

    idle_off(&mut state);
    assert!(state.power().has_user_input_dpms_state());
    let _ = reduce(&mut state, Action::PowerUserInput(InputWakeKind::Pointer));
    assert!(!state.power().has_user_input_dpms_state());

    let _ = reduce(
        &mut state,
        Action::SetOutputDpms {
            output: edp,
            mode: DpmsMode::Off,
        },
    );
    assert!(state.power().has_user_input_dpms_state());
    let _ = reduce(&mut state, Action::PowerUserInput(InputWakeKind::Keyboard));
    assert!(!state.power().has_user_input_dpms_state());
}
