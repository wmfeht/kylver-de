// SPDX-License-Identifier: MIT

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::sync::{Arc, Mutex};

use kylver_protocol::ipc::{ControlRequest, ControlResponse, MonitorCommand, OutputSummary};
use kylver_services::ServicePaths;

use crate::host::{KylverSettingsHost, LiveSettingsHost, apply_display_layout_with_rollback};

fn make_output(name: &str, transform: u8) -> OutputSummary {
    OutputSummary {
        name: name.to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        transform,
        enabled: true,
        ..OutputSummary::default()
    }
}

fn spawn_scripted_server(
    max_requests: usize,
    reply: impl Fn(&ControlRequest) -> ControlResponse + Send + 'static,
) -> (
    tempfile::TempDir,
    std::path::PathBuf,
    Arc<Mutex<Vec<ControlRequest>>>,
    std::thread::JoinHandle<()>,
) {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let sock = tmp.path().join("kylver.sock");
    let listener = UnixListener::bind(&sock).expect("bind socket");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&requests);
    let handle = std::thread::spawn(move || {
        for _ in 0..max_requests {
            let Ok((stream, _)) = listener.accept() else {
                break;
            };
            let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
            let mut line = String::new();
            if reader.read_line(&mut line).expect("read") == 0 {
                break;
            }
            let req = serde_json::from_str(line.trim()).expect("parse request");
            let resp = reply(&req);
            recorded.lock().expect("lock").push(req);
            let mut writer = stream;
            writeln!(writer, "{}", serde_json::to_string(&resp).expect("json")).expect("write");
            writer.flush().expect("flush");
        }
    });
    (tmp, sock, requests, handle)
}

fn assert_no_monitor_set(requests: &Arc<Mutex<Vec<ControlRequest>>>) {
    assert!(!requests.lock().expect("lock").iter().any(|req| matches!(
        req,
        ControlRequest::Monitor {
            command: MonitorCommand::Set { .. }
        }
    )));
}

#[test]
fn apply_display_layout_with_rollback_reports_missing_baseline_snapshot() {
    let err = apply_display_layout_with_rollback(
        &[make_output("eDP-1", 1), make_output("DP-1", 1)],
        &[],
        |cmd| match cmd {
            MonitorCommand::Set { name, .. } if name == "DP-1" => {
                Err("dp modeset failed".to_owned())
            }
            MonitorCommand::Set { name, .. } => Ok(make_output(&name, 1)),
            _ => panic!("expected Set command"),
        },
    )
    .expect_err("missing baseline must report rollback discrepancy");

    assert!(err.contains("dp modeset failed"));
    assert!(err.contains("eDP-1: missing baseline snapshot"));
}

#[test]
fn live_save_display_layout_aborts_legacy_fallback_when_baseline_unavailable() {
    let staged = [make_output("eDP-1", 1), make_output("DP-1", 1)];
    let (tmp, sock, requests, handle) = spawn_scripted_server(3, |req| match req {
        ControlRequest::Monitor {
            command: MonitorCommand::ApplyLayout { .. },
        } => ControlResponse::err("unknown variant `apply-layout`"),
        _ => ControlResponse::err("baseline query failed"),
    });
    let live =
        LiveSettingsHost::with_service_paths(ServicePaths::in_dir(tmp.path()), None, sock, None);
    let err = live
        .save_display_layout(&staged)
        .expect_err("fallback must fail when both List and Status fail");
    handle.join().expect("server thread");

    assert!(err.contains("Unable to snapshot current display layout"));
    assert_no_monitor_set(&requests);
}

#[test]
fn live_save_display_layout_aborts_legacy_fallback_when_baseline_incomplete() {
    let staged = [make_output("eDP-1", 1), make_output("DP-1", 1)];
    let partial_list = serde_json::to_value(vec![make_output("eDP-1", 0)]).expect("val");
    let (tmp, sock, requests, handle) = spawn_scripted_server(2, move |req| match req {
        ControlRequest::Monitor {
            command: MonitorCommand::ApplyLayout { .. },
        } => ControlResponse::err("unknown variant `apply-layout`"),
        ControlRequest::Monitor {
            command: MonitorCommand::List,
        } => ControlResponse::Ok {
            message: Some("monitors".to_owned()),
            data: Some(partial_list.clone()),
        },
        _ => ControlResponse::err("unexpected request"),
    });
    let live =
        LiveSettingsHost::with_service_paths(ServicePaths::in_dir(tmp.path()), None, sock, None);
    let err = live
        .save_display_layout(&staged)
        .expect_err("fallback must fail when baseline omits staged output");
    handle.join().expect("server thread");

    assert!(err.contains("missing baseline snapshot"));
    assert!(err.contains("DP-1"));
    assert_no_monitor_set(&requests);
}
