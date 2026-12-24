// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use image::{Rgba, RgbaImage};
use kylver_protocol::automation::{ErrorCode as Code, OutcomeStrength};
use kylver_protocol::ipc::ControlRequest;
use serde_json::json;

use super::*;
use crate::scenario::headless::OutputSpec;

fn env_map(vars: &[(OsString, OsString)]) -> HashMap<String, String> {
    vars.iter()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect()
}

pub(super) fn sleeper() -> Child {
    Command::new("/usr/bin/sh")
        .args(["-c", "sleep 30"])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn sleeper")
}

pub(super) fn solid_image(width: u32, height: u32, color: [u8; 4]) -> RgbaImage {
    RgbaImage::from_pixel(width, height, Rgba(color))
}

#[test]
fn parent_display_resolves_relative_wayland_socket_against_runtime_dir() {
    let runtime = Some(Path::new("/run/user/1000"));
    for (raw, parent, expected) in [
        ("wayland-1", runtime, Some("/run/user/1000/wayland-1")),
        (
            "/tmp/custom-wayland-0",
            runtime,
            Some("/tmp/custom-wayland-0"),
        ),
        ("../evil", runtime, None),
        ("sub/wayland-0", runtime, None),
        ("./wayland-0", runtime, None),
        ("..", runtime, None),
        (".", runtime, None),
        ("", runtime, None),
        ("wayland-1", None, None),
        ("wayland-1", Some(Path::new("relative/runtime")), None),
    ] {
        assert_eq!(
            ParentDisplay::resolve_wayland(OsString::from(raw), parent),
            expected.map(OsString::from),
            "raw={raw:?} parent={parent:?}"
        );
    }
    assert!(PrivateDirs::create_in(Path::new("relative/dir")).is_err());
    assert_eq!(
        env::resolve_private_parent(Some(Path::new("relative/dir"))),
        std::env::temp_dir()
    );
}

#[test]
fn env_confinement_isolates_shell_broker_and_apps_from_parent_display() {
    let root = tempfile::tempdir().expect("temp root");
    let dirs = PrivateDirs::create_in(root.path()).expect("private dirs");
    let parent = ParentDisplay {
        wayland_display: Some(OsString::from("/run/user/1000/wayland-0")),
        display: Some(OsString::from(":0")),
        xauthority: Some(OsString::from("/home/user/.Xauthority")),
    };

    let nested = env_map(&nested_compositor_env(&dirs, &parent).expect("nested env"));
    assert_eq!(
        nested.get("WAYLAND_DISPLAY").map(String::as_str),
        Some("/run/user/1000/wayland-0")
    );
    assert_eq!(nested.get("DISPLAY").map(String::as_str), Some(":0"));
    assert_eq!(
        nested.get("XDG_RUNTIME_DIR").map(String::as_str),
        Some(dirs.runtime.to_string_lossy().as_ref())
    );
    for forbidden in [
        "KYLVER_SOCKET",
        "KYLVER_AUTOMATION_SOCKET",
        "KYLVER_BROKER_SOCKET",
        "DBUS_SESSION_BUS_ADDRESS",
        "WAYLAND_SOCKET",
    ] {
        assert!(!nested.contains_key(forbidden), "leaked {forbidden}");
    }

    let shell = env_map(&shell_env(&dirs, PRIVATE_DISPLAY_NAME));
    let app = env_map(&env::app_env(&dirs, PRIVATE_DISPLAY_NAME));
    let broker = env_map(&broker_env(&dirs));
    for (label, map) in [("shell", &shell), ("app", &app)] {
        assert_eq!(
            map.get("WAYLAND_DISPLAY").map(String::as_str),
            Some(PRIVATE_DISPLAY_NAME),
            "{label}"
        );
        for key in &SCRUBBED_ENV_KEYS[1..] {
            assert!(!map.contains_key(*key), "{label} leaked {key}");
        }
    }
    for key in SCRUBBED_ENV_KEYS {
        assert!(!broker.contains_key(key), "broker leaked {key}");
    }
}

#[test]
fn child_kill_tears_down_group_cleans_sockets_and_refuses_requests() {
    for component in [
        HostComponent::Compositor,
        HostComponent::Shell,
        HostComponent::Broker,
    ] {
        let root = tempfile::tempdir().expect("temp root");
        let dirs = PrivateDirs::create_in(root.path()).expect("private dirs");
        for path in dirs.socket_paths() {
            std::fs::write(&path, b"stale").expect("create socket marker");
        }
        let mut host = PrivateHost::from_children(
            dirs,
            Backend::Nested,
            HostChildren {
                compositor: Some(sleeper()),
                shell: Some(sleeper()),
                broker: Some(sleeper()),
            },
        );
        host.kill_component(component);
        assert!(host.is_dead());
        for result in [
            host.ensure_alive(),
            host.control(&ControlRequest::Ping).map(|_| ()),
            host.capture_gpu_frame(None, Duration::from_millis(50))
                .map(|_| ()),
        ] {
            assert_eq!(result, Err(Code::Revoked));
        }
        for path in host.dirs.socket_paths() {
            assert!(!path.exists(), "leftover file: {}", path.display());
        }
    }
}

fn spawn_leader_with_grandchild(root: &Path, wait_for_grandchild: bool) -> (Child, Pid) {
    let pidfile = root.join("grandchild.pid");
    let suffix = if wait_for_grandchild { " ; wait" } else { "" };
    let script = format!("sleep 30 & echo $! > '{}'{suffix}", pidfile.display());
    let leader = Command::new("/usr/bin/sh")
        .args(["-c", &script])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn group leader");
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let grandchild_pid: i32 = loop {
        if let Ok(text) = std::fs::read_to_string(&pidfile)
            && let Ok(pid) = text.trim().parse::<i32>()
        {
            break pid;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for grandchild pid"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    let grandchild = Pid::from_raw(grandchild_pid).expect("valid grandchild pid");
    (leader, grandchild)
}

fn assert_grandchild_killed(grandchild: Pid) {
    let kill_deadline = std::time::Instant::now() + Duration::from_secs(2);
    while rustix::process::test_kill_process(grandchild).is_ok() {
        assert!(
            std::time::Instant::now() < kill_deadline,
            "grandchild {:?} survived teardown",
            grandchild
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn teardown_kills_grandchildren_in_child_process_group() {
    let root = tempfile::tempdir().expect("temp root");
    let (leader, grandchild) = spawn_leader_with_grandchild(root.path(), true);
    let dirs = PrivateDirs::create_in(root.path()).expect("private dirs");
    let mut host = PrivateHost::from_children(
        dirs,
        Backend::Nested,
        HostChildren {
            compositor: Some(leader),
            shell: None,
            broker: None,
        },
    );
    host.teardown();
    assert_grandchild_killed(grandchild);
}

#[test]
fn ensure_alive_keeps_exited_leader_unreaped_until_grandchild_is_killed() {
    let root = tempfile::tempdir().expect("temp root");
    let (leader, grandchild) = spawn_leader_with_grandchild(root.path(), false);
    let leader_pid = leader.id();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !child_exited_nowait(leader_pid) {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for leader to exit"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        rustix::process::test_kill_process(grandchild).is_ok(),
        "grandchild should still be running after leader exits"
    );
    let dirs = PrivateDirs::create_in(root.path()).expect("private dirs");
    let mut host = PrivateHost::from_children(
        dirs,
        Backend::Nested,
        HostChildren {
            compositor: Some(leader),
            shell: None,
            broker: None,
        },
    );
    assert_eq!(host.ensure_alive(), Err(Code::Revoked));
    assert!(host.is_dead());
    assert_grandchild_killed(grandchild);
}

#[test]
fn outcome_strength_ceilings_enforce_headless_and_nested_limits() {
    let headless = backend_max_strength(Backend::Headless);
    let nested = backend_max_strength(Backend::Nested);
    assert_eq!(headless, OutcomeStrength::Committed);
    assert_eq!(nested, OutcomeStrength::Composited);

    for allowed in [
        OutcomeStrength::Accepted,
        OutcomeStrength::Applied,
        OutcomeStrength::Committed,
    ] {
        assert_eq!(check_outcome_strength(headless, allowed), Ok(()));
    }
    for refused in [OutcomeStrength::Composited, OutcomeStrength::Presented] {
        assert_eq!(
            check_outcome_strength(headless, refused),
            Err(Code::Unsupported)
        );
        assert_eq!(
            check_require_strength(&json!({"require_strength": refused}), headless),
            Err(Code::Unsupported)
        );
    }

    for (ceiling, arg, expected) in [
        (nested, json!("composited"), Ok(())),
        (nested, json!("presented"), Err(Code::Unsupported)),
        (nested, json!("invalid"), Err(Code::InvalidArgument)),
    ] {
        assert_eq!(
            check_require_strength(&json!({"require_strength": arg}), ceiling),
            expected
        );
    }
}

#[test]
fn dual_output_topology_checks_bounds_scale_transform_and_hotplug() {
    let mut state = DualOutputState::new(
        OutputSpec {
            size: [1440, 900],
            scale_120: 120,
            transform: 0,
        },
        OutputSpec {
            size: [1920, 1080],
            scale_120: 180,
            transform: 1,
        },
    );
    let initial = state.summaries();
    assert_eq!(initial.len(), 2);
    assert_eq!(output::bounds(&initial[0]), [0, 0, 1440, 900]);
    assert_eq!(output::bounds(&initial[1]), [1440, 0, 720, 1280]);
    let old_secondary = state.reference("n", 1).expect("secondary ref");

    state.switch_workspace(0, 3).expect("primary ws");
    state.switch_workspace(1, 5).expect("secondary ws");
    let switched = state.summaries();
    assert_eq!(switched[0].active_workspace, 3);
    assert_eq!(switched[1].active_workspace, 5);

    state.set_connected(false).expect("disconnect");
    assert_eq!(state.summaries().len(), 1);
    assert_eq!(state.resolve("n", &old_secondary), Err(Code::StaleTarget));
    assert!(state.switch_workspace(1, 2).is_err());

    state.set_connected(true).expect("reconnect");
    let new_secondary = state.reference("n", 1).expect("reconnected ref");
    assert_ne!(old_secondary, new_secondary);
    assert_eq!(state.resolve("n", &old_secondary), Err(Code::StaleTarget));
    assert_eq!(
        state.resolve("n", &new_secondary),
        Ok("kylver-1".to_owned())
    );
}
