// SPDX-License-Identifier: MIT

use super::*;
use crate::ipc::shell::{
    DIAGNOSTICS_SHELL_COMMAND_ACTION, DIAGNOSTICS_SHELL_COMMAND_TARGET,
    DIAGNOSTICS_SHELL_REPLY_TIMEOUT,
};

#[test]
fn diagnostics_request_relays_to_reserved_target_and_rejects_generic_dispatch() {
    let display = smithay::reexports::wayland_server::Display::<KylverState>::new()
        .expect("create test display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-ipc-diagnostics-test".to_owned(),
        kylver_core::Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("create test KylverState");

    match handle_request(&mut state, ControlRequest::Diagnostics) {
        DispatchOutcome::Immediate(ControlResponse::Err { message }) => {
            assert!(message.contains("not connected"), "got: {message}");
        }
        _ => panic!("expected error when shell is disconnected"),
    }

    for req in [
        ControlRequest::ShellShow {
            id: DIAGNOSTICS_SHELL_COMMAND_TARGET.to_owned(),
        },
        ControlRequest::ShellDispatch {
            target: DIAGNOSTICS_SHELL_COMMAND_TARGET.to_owned(),
            action: DIAGNOSTICS_SHELL_COMMAND_ACTION.to_owned(),
            args: Vec::new(),
        },
        ControlRequest::ShellDispatch {
            target: format!("  {DIAGNOSTICS_SHELL_COMMAND_TARGET}  "),
            action: DIAGNOSTICS_SHELL_COMMAND_ACTION.to_owned(),
            args: Vec::new(),
        },
    ] {
        match handle_request(&mut state, req) {
            DispatchOutcome::Immediate(ControlResponse::Err { message }) => {
                assert!(message.contains("reserved"), "got: {message}");
            }
            _ => panic!("reserved __kylver_diagnostics__ target must be rejected"),
        }
    }

    assert_eq!(DIAGNOSTICS_SHELL_REPLY_TIMEOUT, Duration::from_secs(12));
}
