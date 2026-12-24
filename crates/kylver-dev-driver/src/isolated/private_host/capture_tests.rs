// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use image::{ImageFormat, Rgba, RgbaImage};
use kylver_protocol::automation::{ErrorCode as Code, geometry::Transform};
use kylver_protocol::ipc::{CaptureAction, CaptureStatusSnapshot, ControlRequest, ControlResponse};
use serde_json::json;

use super::tests::{sleeper, solid_image};
use super::*;
use crate::scenario::execute::run_steps_with_capture;
use crate::scenario::headless;
use crate::scenario::snap::HEADLESS_BG_RGBA;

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

fn mock_host(root: &Path, backend: Backend) -> PrivateHost {
    let dirs = PrivateDirs::create_in(root).expect("private dirs");
    PrivateHost::from_children(
        dirs,
        backend,
        HostChildren {
            compositor: Some(sleeper()),
            shell: Some(sleeper()),
            broker: Some(sleeper()),
        },
    )
}

fn check_capture_with_server(root: &Path, pixels: RgbaImage) -> Result<RgbaImage, Code> {
    let mut host = mock_host(root, Backend::Nested);
    let (stop, thread) = spawn_mock_control_server(&host.dirs.control_socket, pixels);
    let result = host.capture_gpu_frame(None, Duration::from_secs(2));
    stop.store(true, Ordering::Relaxed);
    thread.join().expect("join mock server");
    result
}

#[test]
fn capture_gpu_frame_rejects_headless_and_placeholder_pixels() {
    let root = tempfile::tempdir().expect("temp root");
    let mut headless = mock_host(root.path(), Backend::Headless);
    assert_eq!(
        headless.capture_gpu_frame(None, Duration::from_millis(50)),
        Err(Code::Unsupported)
    );
    assert_eq!(
        check_capture_with_server(root.path(), solid_image(16, 16, HEADLESS_BG_RGBA)),
        Err(Code::Unsupported)
    );
    let expected = solid_image(16, 12, [42, 120, 200, 255]);
    assert_eq!(
        check_capture_with_server(root.path(), expected.clone()),
        Ok(expected)
    );
}

#[test]
fn try_load_ready_screenshot_surfaces_missing_and_corrupt_files() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("snap.png");
    let expected = path.to_string_lossy().into_owned();
    let pending = CaptureStatusSnapshot::default();
    assert!(try_load_ready_screenshot(&path, &expected, &pending).is_none());

    let ready = CaptureStatusSnapshot {
        last_screenshot_path: Some(expected.clone()),
        ..Default::default()
    };
    let missing = try_load_ready_screenshot(&path, &expected, &ready)
        .expect("ready missing file should return immediately");
    assert_eq!(missing.expect_err("missing ready file"), Code::Unavailable);

    std::fs::write(&path, b"not a valid png").expect("write corrupt png");
    let corrupt = try_load_ready_screenshot(&path, &expected, &ready)
        .expect("ready corrupt file should return immediately");
    assert_eq!(corrupt.expect_err("corrupt ready file"), Code::Internal);
}

#[test]
fn capture_gpu_frame_validates_region_bounds_and_signed_range() {
    let root = tempfile::tempdir().expect("temp root");
    let mut host = mock_host(root.path(), Backend::Nested);
    for bad in [
        [0, 0, 0, 10],
        [0, 0, 10, 0],
        [u32::MAX, 0, 2, 2],
        [0, u32::MAX, 2, 2],
        [i32::MAX as u32 + 1, 0, 10, 10],
        [0, i32::MAX as u32 + 1, 10, 10],
        [i32::MAX as u32, 0, 10, 10],
    ] {
        assert_eq!(
            host.capture_gpu_frame(Some(bad), Duration::from_millis(50)),
            Err(Code::InvalidArgument),
            "accepted {bad:?}"
        );
    }
    assert!(matches!(
        capture_target(Some([10, 20, 30, 40])),
        Ok(CaptureTarget::Region {
            x: 10,
            y: 20,
            width: 30,
            height: 40,
        })
    ));
}

fn read_failure_json(dir: &Path) -> serde_json::Value {
    let bytes = std::fs::read(dir.join("failure.json")).expect("read failure.json");
    serde_json::from_slice(&bytes).expect("parse failure.json")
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

fn assert_placeholder_rules(dir: &Path) {
    let full_src = r#"{"version":1,"host":"isolated","backend":"nested","scenario":"gpu-full"}
{"snap":{"expect":{"size_px":[16,12]}}}"#;
    let full_run = headless::parse(full_src)
        .expect("parse full capture")
        .remove(0);
    let ph_err = run_steps_with_capture(
        &full_run,
        dir,
        |_| anyhow::bail!("unexpected control request"),
        |_| {
            Ok((
                solid_image(16, 12, HEADLESS_BG_RGBA),
                120,
                Transform::Normal,
            ))
        },
    )
    .expect_err("full placeholder capture must be rejected");
    assert!(
        ph_err
            .to_string()
            .contains("placeholder pixels cannot satisfy visual assertions"),
        "{ph_err}"
    );

    let region_src = r#"{"version":1,"host":"isolated","backend":"nested","scenario":"gpu-region-bg"}
{"snap":{"region_px":[0,0,16,12],"expect":{"size_px":[16,12]}}}"#;
    let region_run = headless::parse(region_src)
        .expect("parse region capture")
        .remove(0);
    run_steps_with_capture(
        &region_run,
        dir,
        |_| anyhow::bail!("unexpected control request"),
        |_| {
            Ok((
                solid_image(16, 12, HEADLESS_BG_RGBA),
                120,
                Transform::Normal,
            ))
        },
    )
    .expect("direct region_px filled with HEADLESS_BG_RGBA must not be rejected as placeholder");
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
    let report = read_failure_json(&bundle_dir);
    for (actual, expected) in [
        (bundle_dir.join("surface.png").is_file(), true),
        (bundle_dir.join("crop.png").is_file(), true),
        (report["backend"] == "nested", true),
        (report["line"] == 2, true),
        (report["actual"]["size_px"] == json!([16, 12]), true),
        (report["crop_px"] == json!([0, 0, 16, 12]), true),
    ] {
        assert_eq!(actual, expected, "{report}");
    }

    assert_placeholder_rules(dir.path());
}

fn check_zoom_failure_bundle(dir: &Path, parent: &RgbaImage) {
    let zoom_fail_src = r#"{"version":1,"host":"isolated","backend":"nested","scenario":"zoom-bundle"}
{"snap":{"expect":{"size_px":[32,24]}},"as":"full"}
{"snap":{"parent":"full","region_px":[6,4,10,8],"expect":{"size_px":[64,64],"message":"wrong zoom"}}}"#;
    let zoom_run = headless::parse(zoom_fail_src)
        .expect("parse zoom bundle")
        .remove(0);
    let err = run_steps_with_capture(
        &zoom_run,
        dir,
        |_| anyhow::bail!("unexpected control request"),
        |_| Ok((parent.clone(), 120, Transform::Normal)),
    )
    .expect_err("zoom mismatch must fail");
    assert!(err.to_string().contains("wrong zoom"), "{err}");

    let zoom_dir = dir.join(zoom_run.name());
    let saved_surface = image::open(zoom_dir.join("surface.png"))
        .expect("open surface")
        .to_rgba8();
    let saved_crop = image::open(zoom_dir.join("crop.png"))
        .expect("open crop")
        .to_rgba8();
    let report = read_failure_json(&zoom_dir);
    assert_eq!(saved_surface.dimensions(), (32, 24));
    assert_eq!(saved_crop.dimensions(), (10, 8));
    assert_eq!(saved_crop.get_pixel(4, 4), &Rgba([30, 200, 90, 255]));
    for (field, expected) in [
        (&report["crop_px"], json!([6, 4, 10, 8])),
        (&report["region_px"], json!([6, 4, 10, 8])),
        (&report["actual"]["size_px"], json!([10, 8])),
    ] {
        assert_eq!(*field, expected, "{report}");
    }
}

#[test]
fn failure_bundle_preserves_zoom_parent_surface_and_nonzero_region() {
    let dir = tempfile::tempdir().expect("failure bundle dir");
    let mut parent = solid_image(32, 24, HEADLESS_BG_RGBA);
    parent.put_pixel(0, 0, Rgba([220, 40, 40, 255]));
    parent.put_pixel(10, 8, Rgba([30, 200, 90, 255]));
    check_zoom_failure_bundle(dir.path(), &parent);

    let direct_fail_src = r#"{"version":1,"host":"isolated","backend":"nested","scenario":"direct-region"}
{"snap":{"region_px":[6,4,10,8],"expect":{"size_px":[64,64],"message":"wrong region"}}}"#;
    let direct_run = headless::parse(direct_fail_src)
        .expect("parse direct region")
        .remove(0);
    run_steps_with_capture(
        &direct_run,
        dir.path(),
        |_| anyhow::bail!("unexpected control request"),
        |_| {
            Ok((
                solid_image(10, 8, [50, 120, 180, 255]),
                120,
                Transform::Normal,
            ))
        },
    )
    .expect_err("direct region mismatch must fail");
    let direct_report = read_failure_json(&dir.path().join(direct_run.name()));
    for (field, expected) in [
        (&direct_report["crop_px"], json!([0, 0, 10, 8])),
        (&direct_report["region_px"], json!([6, 4, 10, 8])),
        (&direct_report["actual"]["size_px"], json!([10, 8])),
    ] {
        assert_eq!(*field, expected, "{direct_report}");
    }
}

#[test]
fn dark_slate_zoom_crop_from_valid_parent_passes_and_unsupported_expect_fails() {
    let dir = tempfile::tempdir().expect("failure bundle dir");
    let mut parent = solid_image(32, 24, HEADLESS_BG_RGBA);
    parent.put_pixel(0, 0, Rgba([240, 240, 250, 255]));
    let src = r#"{"version":1,"host":"isolated","backend":"nested","scenario":"dark-crop"}
{"snap":{"expect":{"size_px":[32,24]}},"as":"full"}
{"snap":{"parent":"full","region_px":[8,8,12,10],"expect":{"size_px":[12,10]}}}"#;
    let run = headless::parse(src).expect("parse dark crop").remove(0);
    run_steps_with_capture(
        &run,
        dir.path(),
        |_| anyhow::bail!("unexpected control request"),
        |_| Ok((parent.clone(), 120, Transform::Normal)),
    )
    .expect("dark-slate crop of valid parent must pass");

    let unsupported = crate::scenario::snap::SnapExpect {
        matches_viewport: Some(true),
        matches_variant: Some(true),
        ..Default::default()
    };
    let crop = solid_image(12, 10, HEADLESS_BG_RGBA);
    let frame = crate::scenario::snap::ReadbackFrame {
        image: &crop,
        scale_120: 120,
        transform: Transform::Normal,
    };
    let outcome = crate::scenario::snap::check_readback_snap(&unsupported, &frame, &HashMap::new());
    for expected in ["matches_viewport", "matches_variant"] {
        assert!(
            outcome.errors.iter().any(|e| e.contains(expected)),
            "missing {expected}: {:?}",
            outcome.errors
        );
    }
}
