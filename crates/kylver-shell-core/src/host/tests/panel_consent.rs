// SPDX-License-Identifier: MIT

use std::io::Read;
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::process::{Command, Stdio};

use super::*;
use crate::wayland::InspectionTarget;

#[test]
#[ignore = "short executable path for authenticated status bar client"]
fn private_caller() {
    let _client = UnixStream::connect("broker").expect("connect");
    let _ = std::io::stdin().read(&mut [0]).expect("release");
}

fn with_client(check: impl FnOnce(&mut TestHost, &UnixStream)) {
    let dir = tempfile::TempDir::new_in("/tmp").expect("temp");
    let listener = UnixListener::bind(dir.path().join("broker")).expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let exe = dir.path().join("client");
    std::fs::copy(std::env::current_exe().expect("current executable"), &exe).expect("client");
    let mut child = Command::new(exe)
        .current_dir(dir.path())
        .args([
            "--ignored",
            "--exact",
            "host::tests::panel_consent::private_caller",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .expect("client");
    let deadline = Instant::now() + Duration::from_secs(5);
    let socket = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                assert!(child.try_wait().expect("status").is_none());
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => panic!("waiting for caller: {e}"),
        }
    };
    let (mut host, _) = new_test_host(DisplayCutouts::empty());
    host.handle_output_change(OutputChangeEvent::Added(OutputInfo::new(
        1, "DP-1", 800.0, 600.0, 1.0, 60_000,
    )));
    modals::mount_protected_modal(&mut host);
    check(&mut host, &socket);
    assert!(child.wait().expect("exit").success());
}

fn request(host: &mut TestHost, client: &UnixStream) -> UnixStream {
    request_target(host, client, InspectionTarget::StatusBar)
}

fn request_target(
    host: &mut TestHost,
    client: &UnixStream,
    target: InspectionTarget,
) -> UnixStream {
    let (rx, tx) = UnixStream::pair().expect("decision");
    rx.set_nonblocking(true).expect("nonblocking");
    host.request_panel_consent(
        target,
        SurfaceKey::Mock(1),
        client.try_clone().expect("caller").into(),
        tx.into(),
        Instant::now() + Duration::from_secs(5),
    );
    rx
}

fn answer(mut rx: UnixStream) -> Vec<u8> {
    let mut bytes = Vec::new();
    rx.read_to_end(&mut bytes).expect("closed");
    bytes
}

fn prompt_id(host: &TestHost) -> u64 {
    assert!(host.panels[LUAU_MODAL_SURFACE_ID].protected);
    assert!(host.panels[LUAU_MODAL_SURFACE_ID].driver.is_visible());
    host.active_modal.agent_consent().expect("prompt").0
}

#[test]
fn panel_consent_routes_one_decision_and_blocks_concurrent_observation() {
    with_client(|host, client| {
        for allow in [true, false] {
            let rx = request(host, client);
            let id = prompt_id(host);
            let now = Instant::now();
            assert_eq!(host.next_timeout(now), Some(Duration::from_millis(20)));
            host.tick_timers_at(now);
            assert!(answer(request(host, client)).is_empty());
            let (_reader, tx) = UnixDatagram::pair().expect("observation");
            host.request_observation(SurfaceKey::Mock(1), tx.into(), now + Duration::from_secs(1));
            assert!(host.observation.is_none());
            assert!(host.active_modal.answer_agent_consent(id, allow));
            host.hide_retired_panel(LUAU_MODAL_SURFACE_ID);
            host.tick_timers(Instant::now());
            assert_eq!(answer(rx), [u8::from(allow)]);
            assert!(host.panel_consent.is_none());
        }
    });
}

#[test]
fn panel_consent_rejects_late_answers_and_leaves_replacement_alone() {
    with_client(|host, client| {
        let rx = request(host, client);
        let id = prompt_id(host);
        assert!(host.active_modal.answer_agent_consent(id, true));
        host.tick_timers_at(Instant::now() + Duration::from_secs(6));
        assert!(answer(rx).is_empty());

        let rx = request(host, client);
        let id = prompt_id(host);
        assert!(host.active_modal.answer_agent_consent(id, true));
        let (audio, _) = kylver_services::ConsentPrompt::channel("audio".into());
        let replacement = audio.id();
        assert!(host.active_modal.open_agent_consent(audio));
        host.tick_timers(Instant::now());
        assert_eq!(answer(rx), [0]);
        assert_eq!(prompt_id(host), replacement);
    });
}

#[test]
fn panel_consent_cancels_on_broker_disconnect_or_bar_change() {
    with_client(|host, client| {
        let rx = request(host, client);
        prompt_id(host);
        drop(rx);
        host.tick_timers(Instant::now());
        assert!(!host.active_modal.is_open());
        assert!(!host.panels[LUAU_MODAL_SURFACE_ID].driver.is_visible());

        let rx = request(host, client);
        prompt_id(host);
        host.set_panel_visibility("bar:DP-1", false);
        host.set_panel_visibility("bar:DP-1", true);
        assert!(answer(rx).is_empty());
        assert!(!host.active_modal.is_open());

        let rx = request(host, client);
        prompt_id(host);
        host.outputs.get_mut(&1).expect("output").connector_name = "DP-2".into();
        host.tick_timers(Instant::now());
        assert!(answer(rx).is_empty());
        assert!(!host.active_modal.is_open());
        assert!(answer(request(host, client)).is_empty());
    });
}

#[test]
fn panel_consent_lock_round_trip_and_removed_surface_retire_queued_approval() {
    with_client(|host, client| {
        for lock in [true, false] {
            let rx = request(host, client);
            let id = prompt_id(host);
            assert!(host.active_modal.answer_agent_consent(id, true));
            if lock {
                for locked in [true, false] {
                    host.wayland.push_event(WaylandEvent::LockStateChanged {
                        locked,
                        secure: locked,
                    });
                }
            } else {
                host.wayland.push_event(WaylandEvent::PanelClosed {
                    panel_id: "bar:DP-1".into(),
                });
            }
            host.process_wayland_events();
            host.tick_timers(Instant::now());
            assert!(answer(rx).is_empty());
        }
    });
}

#[cfg(debug_assertions)]
#[test]
fn window_consent_cannot_reuse_a_bar_decision_or_change_output() {
    use kylver_services::ConsentPurpose;

    with_client(|host, client| {
        let bar = request(host, client);
        let stale = prompt_id(host);
        let window = InspectionTarget::FocusedWindow;
        assert!(answer(request_target(host, client, window)).is_empty());
        assert!(host.active_modal.answer_agent_consent(stale, false));
        host.hide_retired_panel(LUAU_MODAL_SURFACE_ID);
        host.tick_timers(Instant::now());
        assert_eq!(answer(bar), [0]);

        let rx = request_target(host, client, window);
        let id = prompt_id(host);
        let (_, _, purpose) = host.active_modal.agent_consent().expect("window");
        assert!(matches!(purpose, ConsentPurpose::FocusedWindow { output } if output == "DP-1"));
        assert!(!host.active_modal.answer_agent_consent(stale, true));
        assert!(answer(request(host, client)).is_empty());
        assert!(host.active_modal.answer_agent_consent(id, true));
        host.hide_retired_panel(LUAU_MODAL_SURFACE_ID);
        host.tick_timers(Instant::now());
        assert_eq!(answer(rx), [1]);
        check_output_replacement(host, client, window);
    });
}

#[cfg(debug_assertions)]
fn check_output_replacement(host: &mut TestHost, client: &UnixStream, target: InspectionTarget) {
    let rx = request_target(host, client, target);
    let id = prompt_id(host);
    assert!(host.active_modal.answer_agent_consent(id, true));
    host.hide_retired_panel(LUAU_MODAL_SURFACE_ID);
    host.outputs.get_mut(&1).expect("output").connector_name = "DP-2".into();
    host.tick_timers(Instant::now());
    assert!(answer(rx).is_empty());
}

#[cfg(debug_assertions)]
#[test]
fn window_updates_consent_needs_a_fresh_decision_on_the_same_output() {
    use kylver_services::ConsentPurpose;

    with_client(|host, client| {
        let fixed = InspectionTarget::FocusedWindow;
        let updates = InspectionTarget::FocusedWindowUpdates;
        let first = request_target(host, client, fixed);
        let stale = prompt_id(host);
        assert!(answer(request_target(host, client, updates)).is_empty());
        assert!(host.active_modal.answer_agent_consent(stale, true));
        host.hide_retired_panel(LUAU_MODAL_SURFACE_ID);
        host.tick_timers(Instant::now());
        assert_eq!(answer(first), [1]);

        let rx = request_target(host, client, updates);
        let id = prompt_id(host);
        let (_, _, purpose) = host.active_modal.agent_consent().expect("updates");
        assert!(matches!(
            purpose, ConsentPurpose::FocusedWindowUpdates { output } if output == "DP-1"
        ));
        assert!(!host.active_modal.answer_agent_consent(stale, true));
        assert!(answer(request_target(host, client, fixed)).is_empty());
        assert!(host.active_modal.answer_agent_consent(id, true));
        host.hide_retired_panel(LUAU_MODAL_SURFACE_ID);
        host.tick_timers(Instant::now());
        assert_eq!(answer(rx), [1]);
        check_output_replacement(host, client, updates);
    });
}

#[cfg(debug_assertions)]
#[test]
fn xwayland_window_consent_rejects_native_and_stale_snapshot_decisions() {
    use kylver_services::ConsentPurpose;

    with_client(|host, client| {
        let native = InspectionTarget::FocusedWindow;
        let fixed = InspectionTarget::XWaylandWindow;
        let updates = InspectionTarget::XWaylandWindowUpdates;
        let mut stale = None;
        for target in [native, fixed, updates] {
            let reply = request_target(host, client, target);
            let id = prompt_id(host);
            let (_, _, purpose) = host.active_modal.agent_consent().expect("window");
            match (target, purpose) {
                (InspectionTarget::FocusedWindow, ConsentPurpose::FocusedWindow { output })
                | (InspectionTarget::XWaylandWindow, ConsentPurpose::XWaylandWindow { output })
                | (
                    InspectionTarget::XWaylandWindowUpdates,
                    ConsentPurpose::XWaylandWindowUpdates { output },
                ) => assert_eq!(output, "DP-1"),
                other => panic!("wrong consent purpose: {other:?}"),
            }
            if let Some(previous) = stale {
                assert!(!host.active_modal.answer_agent_consent(previous, true));
            }
            assert!(answer(request_target(host, client, updates)).is_empty());
            assert!(host.active_modal.answer_agent_consent(id, true));
            host.hide_retired_panel(LUAU_MODAL_SURFACE_ID);
            host.tick_timers(Instant::now());
            assert_eq!(answer(reply), [1]);
            stale = Some(id);
        }
        check_output_replacement(host, client, updates);
    });
}

#[cfg(debug_assertions)]
#[test]
fn launcher_consent_requires_the_same_visible_default_launcher_and_output() {
    use kylver_services::ConsentPurpose;

    with_client(|host, client| {
        let target = InspectionTarget::Launcher;
        let launcher = DEFAULT_LAUNCHER_PANEL_ID;
        assert!(answer(request_target(host, client, target)).is_empty());
        host.mount_panel(
            build_mock_panel(SurfaceSpec::launcher(launcher), launcher),
            None,
        )
        .expect("mount launcher");
        assert!(answer(request_target(host, client, target)).is_empty());
        host.set_panel_visibility(launcher, true);
        host.launcher_panel_id = "other".into();
        assert!(answer(request_target(host, client, target)).is_empty());
        host.launcher_panel_id = launcher.into();
        for change in ["hide", "protect", "none"] {
            let rx = request_target(host, client, target);
            let id = prompt_id(host);
            let (_, _, purpose) = host.active_modal.agent_consent().expect("launcher");
            assert!(matches!(
                purpose, ConsentPurpose::Launcher { output } if output == "DP-1"
            ));
            assert!(host.panels[launcher].driver.is_visible());
            assert!(host.active_modal.answer_agent_consent(id, true));
            host.hide_retired_panel(LUAU_MODAL_SURFACE_ID);
            match change {
                "hide" => {
                    host.set_panel_visibility(launcher, false);
                    host.set_panel_visibility(launcher, true);
                }
                "protect" => host.panels.get_mut(launcher).expect("launcher").protected = true,
                _ => {}
            }
            host.tick_timers(Instant::now());
            assert!(host.panels[launcher].driver.is_visible());
            assert_eq!(answer(rx), if change == "none" { vec![1] } else { vec![] });
            host.panels.get_mut(launcher).expect("launcher").protected = false;
        }
        check_output_replacement(host, client, target);
    });
}

#[test]
fn active_modal_preserves_live_session_consent_purpose_and_timeout() {
    use kylver_services::{ConsentPrompt, ConsentPurpose};

    let active = crate::ActiveModalState::new();
    let (prompt, mut decision) = ConsentPrompt::with_purpose(
        "/usr/bin/agent (PID 77)".into(),
        ConsentPurpose::LiveSession {
            isolation: "sandboxed".into(),
            capabilities: vec!["inspect".into(), "window_manage".into()],
            duration_s: 180,
        },
    );
    let id = prompt.id();
    assert!(active.open_agent_consent(prompt));
    assert!(active.is_protected());
    let (got_id, caller, purpose) = active.agent_consent().expect("live consent");
    assert_eq!(got_id, id);
    assert_eq!(caller, "/usr/bin/agent (PID 77)");
    assert_eq!(purpose.prompt_timeout(), std::time::Duration::from_secs(15));
    assert!(matches!(
        purpose,
        ConsentPurpose::LiveSession {
            isolation,
            capabilities,
            duration_s: 180,
        } if isolation == "sandboxed" && capabilities == ["inspect", "window_manage"]
    ));
    assert!(active.deny_agent_consent());
    assert_eq!(decision.try_recv(), Ok(false));
    assert!(!active.is_open());
}
