// SPDX-License-Identifier: MIT

use std::fs;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::thread;

use kylver_protocol::ipc::{ControlRequest, ControlResponse, read_request, write_response};
use kylver_services::ServicePaths;

use crate::host::{
    ExtensionHealth, KylverSettingsHost, LiveSettingsHost, ReloadStatus, ReloadSubsystem,
    parse_shell_extensions_payload,
};

#[test]
fn parse_shell_extensions_payload_recognizes_configured_status() {
    let wire = serde_json::json!([
        {
            "id": "kylver.clock",
            "name": "Clock",
            "is_bar_widget": true,
            "enabled": true,
            "status": "configured",
        }
    ]);
    let parsed = parse_shell_extensions_payload(&wire, Path::new("/tmp/kylver"))
        .expect("must parse configured status");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].health, ExtensionHealth::Configured);
}

#[test]
fn live_host_with_missing_socket_marks_widgets_configured_and_fails_reload_all() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let user_cfg = tmp.path().join("config/shell.toml");
    fs::create_dir_all(user_cfg.parent().expect("config parent")).expect("mkdir config");
    fs::write(&user_cfg, "[extensions]\ndisabled = [\"kylver.perf\"]\n").expect("write shell.toml");

    let host = LiveSettingsHost::with_service_paths(
        paths,
        None,
        tmp.path().join("missing-compositor.sock"),
        None,
    );

    let extensions = host.list_extensions();
    assert!(!extensions.is_empty());
    assert!(
        extensions
            .iter()
            .all(|ext| ext.is_bar_widget && ext.health != ExtensionHealth::Active),
        "offline fallback must never report widgets as Active: {extensions:?}"
    );
    let perf = extensions
        .iter()
        .find(|ext| ext.id == "kylver.perf")
        .expect("kylver.perf present");
    assert_eq!(perf.health, ExtensionHealth::Disabled);
    assert!(
        extensions
            .iter()
            .filter(|ext| ext.id != "kylver.perf")
            .all(|ext| ext.health == ExtensionHealth::Configured)
    );

    let report = host.reload_all_report();
    assert_eq!(report.outcomes.len(), ReloadSubsystem::ALL.len());
    assert_eq!(report.succeeded_count(), 0);
    assert!(report.has_failures());
    for subsystem in ReloadSubsystem::ALL {
        let outcome = report
            .outcomes
            .iter()
            .find(|o| o.subsystem == subsystem)
            .expect("subsystem outcome present");
        assert!(
            matches!(outcome.status, ReloadStatus::Unreachable(_)),
            "expected {subsystem:?} unreachable, got {:?}",
            outcome.status
        );
    }

    let err = host
        .reload_all()
        .expect_err("reload_all must fail when socket is absent");
    for label in ["compositor", "shell", "workflows", "input", "theme"] {
        assert!(
            err.contains(label),
            "reload_all error should mention `{label}`, got: {err}"
        );
    }
}

#[test]
fn live_host_partial_reload_reports_unreachable_shell() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let sock_path = tmp.path().join("mock-compositor.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind mock socket");

    let server = thread::spawn(move || {
        for _ in 0..8 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let req = read_request(&stream).expect("read mock ipc request");
            let resp = match req {
                ControlRequest::ShellReload => {
                    ControlResponse::err("kylver-shell is not connected")
                }
                ControlRequest::LayoutReload
                | ControlRequest::Decoration { .. }
                | ControlRequest::Hdr { .. }
                | ControlRequest::WorkflowReload
                | ControlRequest::Input { .. }
                | ControlRequest::Theme { .. }
                | ControlRequest::Sync { .. } => ControlResponse::ok("ok"),
                other => ControlResponse::err(format!("unexpected request: {other:?}")),
            };
            write_response(&mut stream, &resp).expect("write mock ipc response");
        }
    });

    let paths = ServicePaths::in_dir(tmp.path());
    let host = LiveSettingsHost::with_service_paths(paths, None, sock_path, None);

    let report = host.reload_all_report();
    server.join().expect("mock server thread");

    assert_eq!(report.succeeded_count(), 4);
    let failed = report.failed_outcomes();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].subsystem, ReloadSubsystem::Shell);
    assert!(matches!(failed[0].status, ReloadStatus::Unreachable(_)));

    let summary = report.summary_message();
    assert!(summary.contains("4/5"));
    assert!(summary.contains("shell"));
    assert!(summary.contains("unreachable"));
}
