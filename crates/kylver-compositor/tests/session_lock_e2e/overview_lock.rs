// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_compositor::{LockerPollOutcome, LockerSupervisor};
use kylver_core::{Action, SessionLockPhase};
use smithay::{backend::input::KeyState, input::keyboard::Keycode};
use tempfile::TempDir;

use super::supervisor::{ShellServer, resolve_or_build_shell_binary};

#[test]
fn mod_escape_in_overview_locks_and_presents_real_shell_locker() {
    const EV_ESC: u32 = 1;
    const EV_LEFTMETA: u32 = 125;

    let shell_bin = resolve_or_build_shell_binary();
    let tmp = TempDir::new().expect("tempdir");
    let mut shell = ShellServer::new(tmp.path(), "kylver-overview-lock-e2e", (1280, 720), false);
    let (_app, _window) = shell.server.open_app();
    shell.server.state.dispatch(Action::OpenOverview);
    assert!(shell.server.state.core.is_overview_active());

    let mut supervisor =
        LockerSupervisor::with_defaults(Some(shell_bin)).with_extra_args(["--no-watchers"]);

    shell
        .server
        .state
        .handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 10);
    shell
        .server
        .state
        .handle_key_event(Keycode::new(EV_ESC + 8), KeyState::Pressed, 11);
    shell
        .server
        .state
        .handle_key_event(Keycode::new(EV_ESC + 8), KeyState::Released, 12);
    shell
        .server
        .state
        .handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 13);

    assert!(!shell.server.state.core.is_overview_active());
    shell.server.assert_phase(SessionLockPhase::Locking);
    let outcome = shell.poll(&mut supervisor, Instant::now());
    assert!(
        matches!(outcome, LockerPollOutcome::Spawned { spawn_count: 1, .. }),
        "expected Spawned(spawn_count=1), got {outcome:?}"
    );
    shell.wait_for_secure_lock(
        &mut supervisor,
        "Mod+Escape in overview must spawn kylver-shell --locker and present a secure lock surface",
    );
    assert!(
        shell
            .server
            .state
            .rune_surfaces
            .surfaces()
            .any(|rec| rec.last_frame_seq.is_some_and(|seq| seq >= 1)),
        "kylver-shell --locker must commit a lock surface frame"
    );
    supervisor.shutdown(std::time::Duration::from_secs(2));
}
