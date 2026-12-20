// SPDX-License-Identifier: MIT

//! Session, display power and keyboard requests from the manager.

use kylver_core::{Action, DpmsMode};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::DpmsMode as WireDpmsMode;
use smithay::reexports::wayland_server::{Client, WEnum};
use tracing::{debug, info, warn};

use crate::state::KylverState;

pub(super) fn quit(state: &mut KylverState, client: &Client) {
    info!(
        client_id = ?client.id(),
        "trusted kylver-shell requested session logout via kylver_shell_manager_v1.quit_session"
    );
    state.dispatch(Action::Quit);
}

pub(super) fn night_light(
    state: &mut KylverState,
    client: &Client,
    (enabled, temperature_k): (u32, u32),
    mode: &str,
) {
    info!(
        client_id = ?client.id(),
        enabled = enabled != 0,
        temperature_k,
        mode = %mode,
        "updating Night Light via kylver_shell_manager_v1.set_night_light"
    );
    state.apply_shell_night_light(enabled != 0, temperature_k, mode);
}

pub(super) fn dpms(
    state: &mut KylverState,
    client: &Client,
    mode: WEnum<WireDpmsMode>,
    output_name: &str,
) {
    let core_mode = match mode.into_result() {
        Ok(WireDpmsMode::Off) => DpmsMode::Off,
        Ok(WireDpmsMode::On) => DpmsMode::On,
        Ok(WireDpmsMode::Toggle) => DpmsMode::Toggle,
        _ => {
            warn!(
                client_id = ?client.id(),
                ?mode,
                output_name = %output_name,
                "ignoring kylver_shell_manager_v1.set_dpms with unknown mode"
            );
            return;
        }
    };
    info!(
        client_id = ?client.id(),
        mode = core_mode.as_str(),
        output_name = %output_name,
        "trusted kylver-shell requested DPMS update via kylver_shell_manager_v1.set_dpms"
    );
    let trimmed = output_name.trim();
    let target_output = (!trimmed.is_empty()).then(|| trimmed.to_owned());
    state.request_dpms(core_mode, target_output);
}

pub(super) fn lock(state: &mut KylverState, client: &Client) {
    info!(
        client_id = ?client.id(),
        already_locked = state.core.is_locked(),
        "trusted kylver-shell requested session lock via kylver_shell_manager_v1.request_lock"
    );
    state.dispatch(Action::LockSession);
}

pub(super) fn cycle_layout(state: &mut KylverState, client: &Client, delta: i32) {
    debug!(
        client_id = ?client.id(),
        delta,
        "trusted kylver-shell requested keyboard layout cycle via kylver_shell_manager_v1.switch_keyboard_layout"
    );
    state.dispatch(Action::CycleKeyboardLayout { delta });
}

pub(super) fn set_layout_index(state: &mut KylverState, client: &Client, index: u32) {
    debug!(
        client_id = ?client.id(),
        index,
        "trusted kylver-shell requested keyboard layout index via kylver_shell_manager_v1.set_keyboard_layout_index"
    );
    state.dispatch(Action::SetKeyboardLayoutIndex(index));
}
