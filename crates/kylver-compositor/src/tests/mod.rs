// SPDX-License-Identifier: MIT

mod gestures;
mod overview;
mod scene;
mod theme;
mod viewport;

use crate::state::KylverState;
use kylver_core::{Action, Size, WindowId};
use smithay::reexports::wayland_server::Display;

fn test_state(name: &str) -> (Display<KylverState>, KylverState) {
    let display = Display::new().expect("create Wayland display");
    let state = KylverState::new(
        display.handle(),
        name.to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    (display, state)
}

fn settle(state: &mut KylverState, frames: usize) {
    for _ in 0..frames {
        let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
    }
}

fn add_named_window(state: &mut KylverState, id: WindowId, app_id: &str, title: String) {
    state.dispatch(Action::WindowAdded { id });
    state.dispatch(Action::WindowMetadataChanged {
        id,
        app_id: app_id.to_owned(),
        title,
    });
}

#[test]
fn backend_auto_detection_prefers_drm_on_bare_tty() {
    use crate::BackendKind;
    assert_eq!(
        BackendKind::detect_default_from_env(false, false),
        BackendKind::Drm
    );
    assert_eq!(
        BackendKind::detect_default_from_env(true, false),
        BackendKind::Nested
    );
    assert_eq!(
        BackendKind::detect_default_from_env(false, true),
        BackendKind::Nested
    );
}

#[test]
fn vt_switch_keysym_decoding_maps_f1_through_f12() {
    use crate::state::vt_switch_target;
    for (keysym, target) in [
        (0x1008_fe01, Some(1)),
        (0x1008_fe02, Some(2)),
        (0x1008_fe0c, Some(12)),
        (0x1008_fe00, None),
        (0x0061, None),
    ] {
        assert_eq!(vt_switch_target(keysym), target, "keysym {keysym:#x}");
    }
}

#[test]
fn xwayland_host_starts_x11wm_when_xwayland_is_installed() {
    use std::time::{Duration, Instant};

    use crate::xwayland::XWaylandHost;

    if !std::path::Path::new("/usr/bin/Xwayland").exists() {
        return;
    }

    let (mut display, mut state) = test_state("kylver-xwayland-unit-test");

    let mut xwayland = XWaylandHost::start(&mut state).expect("spawn XWaylandHost");
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && state.xwayland_display.is_none() {
        display
            .dispatch_clients(&mut state)
            .expect("dispatch Wayland clients");
        xwayland.dispatch(&mut state);
        display.flush_clients().expect("flush Wayland clients");
        std::thread::sleep(Duration::from_millis(10));
    }

    assert!(
        state.xwm.is_some(),
        "X11Wm must initialize once XWayland reports Ready"
    );
    let disp = state
        .xwayland_display
        .as_deref()
        .expect("XWayland DISPLAY must be assigned");
    assert!(
        disp.starts_with(':'),
        "expected X11 DISPLAY like `:1`, got `{disp}`"
    );
}

#[derive(Default)]
struct MockRestartShell {
    connected: bool,
}

wayland_client::delegate_dispatch!(
    MockRestartShell: [wayland_client::protocol::wl_registry::WlRegistry: ()] =>
        crate::shell_protocol::test_client::TestDispatch
);

impl
    crate::shell_protocol::test_client::HandleEvent<
        wayland_client::protocol::wl_registry::WlRegistry,
    > for MockRestartShell
{
    fn handle(
        &mut self,
        event: wayland_client::protocol::wl_registry::Event,
        (): &(),
        (registry, qh): (
            &wayland_client::protocol::wl_registry::WlRegistry,
            &wayland_client::QueueHandle<Self>,
        ),
    ) {
        use kylver_protocol::wayland::client::kylver_shell_manager_v1::KylverShellManagerV1;
        if let wayland_client::protocol::wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "kylver_shell_manager_v1"
        {
            let _ = registry.bind::<KylverShellManagerV1, _, _>(name, version.min(4), qh, ());
            self.connected = true;
        }
    }
}

wayland_client::delegate_dispatch!(
    MockRestartShell: [kylver_protocol::wayland::client::kylver_shell_manager_v1::KylverShellManagerV1: ()] =>
        crate::shell_protocol::test_client::TestDispatch
);

impl
    crate::shell_protocol::test_client::HandleEvent<
        kylver_protocol::wayland::client::kylver_shell_manager_v1::KylverShellManagerV1,
    > for MockRestartShell
{
    fn handle(
        &mut self,
        _: kylver_protocol::wayland::client::kylver_shell_manager_v1::Event,
        (): &(),
        _: (
            &kylver_protocol::wayland::client::kylver_shell_manager_v1::KylverShellManagerV1,
            &wayland_client::QueueHandle<Self>,
        ),
    ) {
    }
}

fn connect_mock_restart_shell(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> wayland_client::Connection {
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;
    use wayland_client::Connection;

    let (srv_sock, cli_sock) = UnixStream::pair().expect("unix socket pair");
    display
        .handle()
        .insert_client(
            srv_sock,
            Arc::new(crate::state::ClientState::trusted_shell()),
        )
        .expect("insert trusted shell client");
    let conn = Connection::from_socket(cli_sock).expect("wayland connection");
    let mut queue = conn.new_event_queue::<MockRestartShell>();
    let _reg = conn.display().get_registry(&queue.handle(), ());
    let mut shell = MockRestartShell::default();
    let prev_seq = state.shell.manager_connect_seq();
    for _ in 0..10 {
        let _ = conn.flush();
        let _ = display.dispatch_clients(state);
        let _ = display.flush_clients();
        let _ = queue.dispatch_pending(&mut shell);
        if let Some(guard) = conn.prepare_read() {
            let _ = guard.read();
        }
        let _ = queue.dispatch_pending(&mut shell);
        if state.shell.manager_connect_seq() > prev_seq && shell.connected {
            break;
        }
    }
    assert!(
        state.shell.manager_connect_seq() > prev_seq,
        "mock shell must bind kylver_shell_manager_v1"
    );
    conn
}

#[test]
fn record_restart_exit_failure_handles_outcomes_and_phase_guards() {
    use std::time::Duration;

    use crate::{
        record_restart_exit_failure, shell_supervisor::SupervisorPollOutcome,
        state::ShellRestartPhase,
    };

    let (mut display, mut state) = test_state("kylver-restart-exit-failure-test");
    let scheduled = SupervisorPollOutcome::ScheduledRestart {
        attempt: 1,
        backoff: Duration::from_millis(250),
    };
    let circuit_open = SupervisorPollOutcome::CircuitOpened {
        crashes_in_window: 5,
    };
    let respawned = SupervisorPollOutcome::Respawned {
        pid: 42,
        restart_count: 1,
    };

    record_restart_exit_failure(&mut state, scheduled);
    record_restart_exit_failure(&mut state, circuit_open);
    assert_eq!(state.shell_restart_phase, ShellRestartPhase::Idle);

    state.record_shell_restart_failed("existing".to_owned());
    record_restart_exit_failure(&mut state, scheduled);
    record_restart_exit_failure(&mut state, circuit_open);
    assert_eq!(
        state.shell_restart_phase,
        ShellRestartPhase::Failed("existing".to_owned())
    );

    let seq_before = state.shell.manager_connect_seq();
    state.record_shell_restart_spawned(seq_before);
    record_restart_exit_failure(&mut state, SupervisorPollOutcome::Unchanged);
    record_restart_exit_failure(&mut state, respawned);
    assert_eq!(
        state.shell_restart_phase,
        ShellRestartPhase::WaitingForConnect {
            connect_seq_before: seq_before,
        }
    );

    record_restart_exit_failure(&mut state, scheduled);
    assert_eq!(
        state.shell_restart_phase,
        ShellRestartPhase::Failed("replacement kylver-shell exited before connecting".to_owned())
    );

    state.record_shell_restart_spawned(seq_before);
    record_restart_exit_failure(&mut state, circuit_open);
    assert_eq!(
        state.shell_restart_phase,
        ShellRestartPhase::Failed(
            "replacement kylver-shell exited before connecting (circuit breaker open)".to_owned()
        )
    );

    let _conn = connect_mock_restart_shell(&mut display, &mut state);
    state.record_shell_restart_spawned(seq_before);
    record_restart_exit_failure(&mut state, scheduled);
    record_restart_exit_failure(&mut state, circuit_open);
    assert_eq!(
        state.shell_restart_phase,
        ShellRestartPhase::WaitingForConnect {
            connect_seq_before: seq_before,
        }
    );
}

#[test]
fn initial_command_scrubs_nvidia_workaround_and_allocator_env() {
    let session_env = crate::session::SessionEnv::from_pairs([
        ("WAYLAND_DISPLAY".to_owned(), "wayland-1".to_owned()),
        ("MALLOC_ARENA_MAX".to_owned(), "2".to_owned()),
        ("MALLOC_MMAP_THRESHOLD_".to_owned(), "131072".to_owned()),
        ("__GL_4718a5".to_owned(), "0".to_owned()),
    ]);
    let cmd = crate::build_initial_command("steam", &[], &session_env);
    let envs: Vec<_> = cmd.get_envs().collect();
    for key in [
        "WAYLAND_SOCKET",
        "MALLOC_ARENA_MAX",
        "MALLOC_MMAP_THRESHOLD_",
        "__GL_4718a5",
        "DISPLAY",
    ] {
        assert!(
            envs.iter()
                .any(|(k, v)| *k == std::ffi::OsStr::new(key) && v.is_none()),
            "initial command launch must strip {key}"
        );
    }
}
