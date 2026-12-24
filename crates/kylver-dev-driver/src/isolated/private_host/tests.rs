// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use image::{ImageFormat, Rgba, RgbaImage};
use kylver_protocol::automation::{ErrorCode as Code, OutcomeStrength, geometry::Transform};
use kylver_protocol::ipc::{CaptureAction, CaptureStatusSnapshot, ControlRequest, ControlResponse};
use serde_json::json;

use super::*;
use crate::scenario::execute::run_steps_with_capture;
use crate::scenario::headless::{self, OutputSpec};
use crate::scenario::snap::HEADLESS_BG_RGBA;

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

fn sleeper() -> Child {
    Command::new("/usr/bin/sh")
        .args(["-c", "sleep 30"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn sleeper")
}

fn solid_image(width: u32, height: u32, color: [u8; 4]) -> RgbaImage {
    RgbaImage::from_pixel(width, height, Rgba(color))
}

fn spawn_mock_control_server(
    socket_path: &Path,
    pixels: RgbaImage,
) -> (Arc<AtomicBool>, std::thread::JoinHandle<()>) {
    let listener = UnixListener::bind(socket_path).expect("bind mock control socket");
    listener
        .set_nonblocking(true)
        .expect("nonblocking mock socket");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let handle = std::thread::spawn(move || {
        let mut last_path: Option<String> = None;
        while !stop_flag.load(Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            let mut line = String::new();
            let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            let Ok(req) = serde_json::from_str::<ControlRequest>(line.trim()) else {
                continue;
            };
            let response = match req {
                ControlRequest::Capture {
                    action:
                        CaptureAction::Screenshot {
                            save_path: Some(path),
                            ..
                        },
                } => {
                    let mut buf = Vec::new();
                    pixels
                        .write_to(&mut std::io::Cursor::new(&mut buf), ImageFormat::Png)
                        .expect("encode png");
                    std::fs::write(&path, buf).expect("write png");
                    last_path = Some(path);
                    ControlResponse::ok("queued")
                }
                ControlRequest::Capture {
                    action: CaptureAction::Status,
                } => {
                    let status = CaptureStatusSnapshot {
                        last_screenshot_path: last_path.clone(),
                        ..Default::default()
                    };
                    ControlResponse::ok_data(
                        "status",
                        serde_json::to_value(status).expect("status json"),
                    )
                }
                ControlRequest::Ping => ControlResponse::ok("pong"),
                _ => ControlResponse::err("unsupported"),
            };
            let mut bytes = serde_json::to_vec(&response).expect("encode response");
            bytes.push(b'\n');
            let _ = stream.write_all(&bytes);
        }
    });
    (stop, handle)
}

#[test]
fn parent_display_resolves_relative_wayland_socket_against_runtime_dir() {
    let resolved = ParentDisplay::resolve_wayland(
        OsString::from("wayland-1"),
        Some(Path::new("/run/user/1000")),
    );
    assert_eq!(resolved, OsString::from("/run/user/1000/wayland-1"));
    let absolute = ParentDisplay::resolve_wayland(
        OsString::from("/tmp/custom-wayland-0"),
        Some(Path::new("/run/user/1000")),
    );
    assert_eq!(absolute, OsString::from("/tmp/custom-wayland-0"));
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
        assert_eq!(host.ensure_alive(), Err(Code::Revoked));
        assert_eq!(host.control(&ControlRequest::Ping), Err(Code::Revoked));
        assert_eq!(
            host.capture_gpu_frame(None, Duration::from_millis(50)),
            Err(Code::Revoked)
        );
        for path in host.dirs.socket_paths() {
            assert!(!path.exists(), "leftover file: {}", path.display());
        }
    }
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

    assert_eq!(
        check_outcome_strength(nested, OutcomeStrength::Composited),
        Ok(())
    );
    assert_eq!(
        check_outcome_strength(nested, OutcomeStrength::Presented),
        Err(Code::Unsupported)
    );
    assert_eq!(
        check_require_strength(&json!({"require_strength": "presented"}), nested),
        Err(Code::Unsupported)
    );
    assert_eq!(
        check_require_strength(&json!({"require_strength": "invalid"}), nested),
        Err(Code::InvalidArgument)
    );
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

#[test]
fn capture_gpu_frame_rejects_headless_and_placeholder_pixels() {
    let root = tempfile::tempdir().expect("temp root");
    let headless_dirs = PrivateDirs::create_in(root.path()).expect("headless dirs");
    let mut headless = PrivateHost::from_children(
        headless_dirs,
        Backend::Headless,
        HostChildren {
            compositor: Some(sleeper()),
            shell: None,
            broker: None,
        },
    );
    assert_eq!(
        headless.capture_gpu_frame(None, Duration::from_millis(50)),
        Err(Code::Unsupported)
    );

    let placeholder_dirs = PrivateDirs::create_in(root.path()).expect("placeholder dirs");
    let (stop_ph, thread_ph) = spawn_mock_control_server(
        &placeholder_dirs.control_socket,
        solid_image(16, 16, HEADLESS_BG_RGBA),
    );
    let mut placeholder_host = PrivateHost::from_children(
        placeholder_dirs,
        Backend::Nested,
        HostChildren {
            compositor: Some(sleeper()),
            shell: Some(sleeper()),
            broker: Some(sleeper()),
        },
    );
    assert_eq!(
        placeholder_host.capture_gpu_frame(None, Duration::from_secs(2)),
        Err(Code::Unsupported)
    );
    stop_ph.store(true, Ordering::Relaxed);
    thread_ph.join().expect("join placeholder server");

    let real_dirs = PrivateDirs::create_in(root.path()).expect("real dirs");
    let expected = solid_image(16, 12, [42, 120, 200, 255]);
    let (stop_real, thread_real) =
        spawn_mock_control_server(&real_dirs.control_socket, expected.clone());
    let mut real_host = PrivateHost::from_children(
        real_dirs,
        Backend::Nested,
        HostChildren {
            compositor: Some(sleeper()),
            shell: Some(sleeper()),
            broker: Some(sleeper()),
        },
    );
    let captured = real_host
        .capture_gpu_frame(None, Duration::from_secs(2))
        .expect("real gpu frame");
    assert_eq!(captured, expected);
    stop_real.store(true, Ordering::Relaxed);
    thread_real.join().expect("join real server");
}

#[test]
fn nested_readback_snap_matches_and_preserves_parent_metadata() {
    let dir = tempfile::tempdir().expect("failure bundle dir");
    let ok_src = r#"{"version":1,"host":"isolated","backend":"nested","scenario":"gpu-snap"}
{"snap":{"expect":{"size_px":[32,24],"scale_120":180,"transform":"90"}},"as":"before"}
{"snap":{"parent":"before","region_px":[4,4,10,8],"expect":{"size_px":[10,8],"scale_120":180,"transform":"90"}}}
{"snap":{"expect":{"changed_from":"before"}}}"#;
    let ok_run = headless::parse(ok_src)
        .expect("parse nested snap")
        .remove(0);
    let mut frame_index = 0_u8;
    run_steps_with_capture(
        &ok_run,
        dir.path(),
        |_| anyhow::bail!("unexpected control request"),
        |_| {
            frame_index += 1;
            let color = if frame_index == 1 {
                [20, 60, 140, 255]
            } else {
                [200, 80, 40, 255]
            };
            Ok((solid_image(32, 24, color), 180, Transform::Rotate90))
        },
    )
    .expect("matching nested snap");
}

#[test]
fn nested_readback_snap_writes_mismatch_bundle_and_rejects_placeholders() {
    let dir = tempfile::tempdir().expect("failure bundle dir");
    let fail_src = r#"{"version":1,"host":"isolated","backend":"nested","scenario":"gpu-mismatch"}
{"snap":{"region_px":[0,0,16,12],"expect":{"size_px":[64,64],"message":"wrong frame size"}}}"#;
    let fail_run = headless::parse(fail_src).expect("parse mismatch").remove(0);
    let err = run_steps_with_capture(
        &fail_run,
        dir.path(),
        |_| anyhow::bail!("unexpected control request"),
        |_| {
            Ok((
                solid_image(16, 12, [90, 100, 110, 255]),
                120,
                Transform::Normal,
            ))
        },
    )
    .expect_err("size mismatch must fail");
    assert!(err.to_string().contains("wrong frame size"), "{err}");

    let bundle_dir = dir.path().join(fail_run.name());
    assert!(bundle_dir.join("surface.png").is_file());
    assert!(bundle_dir.join("crop.png").is_file());
    let report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(bundle_dir.join("failure.json")).expect("read json"))
            .expect("parse json");
    assert_eq!(report["backend"], "nested");
    assert_eq!(report["line"], 2);
    assert_eq!(report["actual"]["size_px"], json!([16, 12]));
    assert_eq!(report["crop_px"], json!([0, 0, 16, 12]));

    let ph_err = run_steps_with_capture(
        &fail_run,
        dir.path(),
        |_| anyhow::bail!("unexpected control request"),
        |_| {
            Ok((
                solid_image(16, 12, HEADLESS_BG_RGBA),
                120,
                Transform::Normal,
            ))
        },
    )
    .expect_err("placeholder pixels must be rejected");
    assert!(
        ph_err
            .to_string()
            .contains("placeholder pixels cannot satisfy visual assertions"),
        "{ph_err}"
    );
}
