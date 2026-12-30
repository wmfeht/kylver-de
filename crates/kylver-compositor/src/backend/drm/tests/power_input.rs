// SPDX-License-Identifier: MIT

use kylver_core::{DpmsOffSource, OutputPowerState, PowerState};

use super::*;
use crate::dpms::InputWakeKind;

#[test]
fn drm_input_hot_path_skips_power_user_input_dispatch_when_dpms_is_already_on() {
    let mut power = PowerState::new();
    for kind in [
        InputWakeKind::Pointer,
        InputWakeKind::Keyboard,
        InputWakeKind::Touch,
        InputWakeKind::Tablet,
        InputWakeKind::LidOpen,
        InputWakeKind::PowerOffKey,
        InputWakeKind::Other,
    ] {
        assert!(!should_dispatch_power_user_input(&power, kind));
    }

    power.dpms_global_off = Some(DpmsOffSource::Idle);
    for wake in [
        InputWakeKind::Pointer,
        InputWakeKind::Keyboard,
        InputWakeKind::Touch,
        InputWakeKind::Tablet,
    ] {
        assert!(should_dispatch_power_user_input(&power, wake));
    }
    for non_user in [
        InputWakeKind::LidOpen,
        InputWakeKind::LidClose,
        InputWakeKind::PowerOffKey,
        InputWakeKind::Other,
    ] {
        assert!(!should_dispatch_power_user_input(&power, non_user));
    }

    power.dpms_global_off = None;
    power
        .dpms_output_override
        .insert(OutputId::DEFAULT, OutputPowerState::Off);
    assert!(should_dispatch_power_user_input(
        &power,
        InputWakeKind::Pointer
    ));
}
