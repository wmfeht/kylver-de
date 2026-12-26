// SPDX-License-Identifier: MIT

use crate::host::{HostResult, LiveSettingsHost};
use kylver_protocol::ipc::{ControlRequest, ControlResponse, WindowSummary};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsWindowTarget {
    Visible(u64),
    Stashed(u64),
}

fn select_settings_window_target(windows: &[WindowSummary]) -> Option<SettingsWindowTarget> {
    if let Some(win) = windows
        .iter()
        .find(|w| !w.stashed && w.app_id == crate::APP_ID)
    {
        return Some(SettingsWindowTarget::Visible(win.id));
    }
    windows
        .iter()
        .find(|w| w.stashed && w.app_id == crate::APP_ID)
        .map(|w| SettingsWindowTarget::Stashed(w.id))
}

pub(in crate::host) fn focus_settings_window(host: &LiveSettingsHost) -> HostResult {
    let status = host
        .query_compositor_status_result()
        .map_err(|err| format!("Could not query compositor windows to activate Settings: {err}"))?;
    let target = select_settings_window_target(&status.windows).ok_or_else(|| {
        "No Kylver Settings window was found in the compositor; restart Settings and try again"
            .to_owned()
    })?;
    let (action_label, req) = match target {
        SettingsWindowTarget::Visible(id) => ("focus", ControlRequest::WindowFocus { id }),
        SettingsWindowTarget::Stashed(id) => {
            ("restore", ControlRequest::UnstashWindow { id: Some(id) })
        }
    };
    match host.send_ipc(&req) {
        Ok(ControlResponse::Ok { .. }) => Ok(()),
        Ok(ControlResponse::Err { message }) => Err(format!(
            "Failed to {action_label} Kylver Settings window: {message}"
        )),
        Err(err) => Err(format!(
            "Failed to {action_label} Kylver Settings window: {err}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_protocol::ipc::{CompositorSnapshot, read_request, write_response};
    use kylver_services::ServicePaths;
    use serde_json::Value;
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::thread;

    fn mock_window(id: u64, app_id: &str, stashed: bool) -> WindowSummary {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "app_id": app_id,
            "workspace_id": 1,
            "stashed": stashed,
        }))
        .expect("window summary")
    }

    fn status_payload(windows: Vec<WindowSummary>) -> Value {
        serde_json::to_value(CompositorSnapshot {
            windows,
            ..CompositorSnapshot::default()
        })
        .expect("compositor snapshot json")
    }

    fn run_mock_compositor(
        sock_path: PathBuf,
        windows: Vec<WindowSummary>,
        action_reply: ControlResponse,
    ) -> thread::JoinHandle<Vec<ControlRequest>> {
        let listener = UnixListener::bind(&sock_path).expect("bind mock compositor socket");
        thread::spawn(move || {
            let mut seen = Vec::new();
            for step in 0..2 {
                let (mut stream, _) = listener.accept().expect("accept");
                let req = read_request(&stream).expect("read request");
                let resp = if step == 0 {
                    ControlResponse::ok_data("status", status_payload(windows.clone()))
                } else {
                    action_reply.clone()
                };
                seen.push(req);
                write_response(&mut stream, &resp).expect("write response");
            }
            seen
        })
    }

    fn exercise_focus_case(
        windows: Vec<WindowSummary>,
        action_reply: ControlResponse,
    ) -> (HostResult, Vec<ControlRequest>) {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let sock = tmp.path().join("comp.sock");
        let server = run_mock_compositor(sock.clone(), windows, action_reply);
        let host = LiveSettingsHost::with_service_paths(
            ServicePaths::in_dir(tmp.path()),
            None,
            sock,
            None,
        );
        let result = focus_settings_window(&host);
        let seen = server.join().expect("mock server");
        (result, seen)
    }

    #[test]
    fn select_settings_window_target_prefers_visible_over_stashed() {
        let windows = vec![
            mock_window(1, "other.App", false),
            mock_window(2, crate::APP_ID, true),
            mock_window(3, crate::APP_ID, false),
        ];
        assert_eq!(
            select_settings_window_target(&windows),
            Some(SettingsWindowTarget::Visible(3))
        );
        assert_eq!(
            select_settings_window_target(&[mock_window(2, crate::APP_ID, true)]),
            Some(SettingsWindowTarget::Stashed(2))
        );
        assert_eq!(
            select_settings_window_target(&[mock_window(1, "other.App", false)]),
            None
        );
    }

    #[test]
    fn focus_settings_window_focuses_visible_unstashes_stashed_and_propagates_error() {
        let (visible_res, visible_seen) = exercise_focus_case(
            vec![
                mock_window(10, crate::APP_ID, true),
                mock_window(20, crate::APP_ID, false),
            ],
            ControlResponse::ok("Focused window 20"),
        );
        assert!(visible_res.is_ok(), "unexpected error: {visible_res:?}");
        assert!(matches!(visible_seen[0], ControlRequest::Status));
        assert!(matches!(
            visible_seen[1],
            ControlRequest::WindowFocus { id: 20 }
        ));

        let (stash_res, stash_seen) = exercise_focus_case(
            vec![mock_window(11, crate::APP_ID, true)],
            ControlResponse::ok("Unstashed window 11 to workspace 3"),
        );
        assert!(stash_res.is_ok(), "unexpected error: {stash_res:?}");
        assert!(matches!(stash_seen[0], ControlRequest::Status));
        assert!(matches!(
            stash_seen[1],
            ControlRequest::UnstashWindow { id: Some(11) }
        ));

        let (err_res, _) = exercise_focus_case(
            vec![mock_window(12, crate::APP_ID, true)],
            ControlResponse::err("session is locked"),
        );
        let err = err_res.expect_err("must surface unstash error");
        assert!(err.contains("restore"), "unexpected err: {err}");
        assert!(err.contains("session is locked"), "unexpected err: {err}");
    }

    #[test]
    fn focus_settings_window_errors_when_no_match_or_compositor_unreachable() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let missing_host = LiveSettingsHost::with_service_paths(
            ServicePaths::in_dir(tmp.path()),
            None,
            tmp.path().join("missing.sock"),
            None,
        );
        let unreachable =
            focus_settings_window(&missing_host).expect_err("unreachable compositor must fail");
        assert!(
            unreachable.contains("query compositor"),
            "unexpected err: {unreachable}"
        );

        let sock = tmp.path().join("empty.sock");
        let listener = UnixListener::bind(&sock).expect("bind empty mock");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let _ = read_request(&stream).expect("read status");
            write_response(
                &mut stream,
                &ControlResponse::ok_data("status", status_payload(Vec::new())),
            )
            .expect("write status");
        });
        let empty_host = LiveSettingsHost::with_service_paths(
            ServicePaths::in_dir(tmp.path()),
            None,
            sock,
            None,
        );
        let no_match = focus_settings_window(&empty_host).expect_err("missing window must fail");
        server.join().expect("empty mock");
        assert!(
            no_match.contains("No Kylver Settings window"),
            "unexpected err: {no_match}"
        );
    }
}
