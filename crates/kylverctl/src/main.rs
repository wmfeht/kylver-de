//! Thin binary entrypoint for `kylverctl`, the native Rust control CLI for `kylver-de`.

mod cli;
mod format;

use std::io::{self, Write};
use std::process::ExitCode;

use clap::Parser;
use kylver_protocol::ipc::send_request;

use crate::cli::Cli;
use crate::format::{format_error_response, format_response, format_transport_error};

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    execute(&cli, &mut stdout, &mut stderr)
}

/// Executes a parsed [`Cli`] invocation against the resolved compositor Unix socket and writes
/// formatted output to `out` or error details to `err`.
fn execute(cli: &Cli, out: &mut impl Write, err: &mut impl Write) -> ExitCode {
    let socket_path = cli.socket_path();
    let request = cli.to_request();

    let response = match send_request(&socket_path, &request) {
        Ok(response) => response,
        Err(ipc_err) => {
            let rendered = format_transport_error(&ipc_err, cli.json);
            let _ = writeln!(err, "{rendered}");
            return ExitCode::FAILURE;
        }
    };

    if !response.is_ok() {
        let rendered = format_error_response(&response, cli.json);
        let _ = writeln!(err, "{rendered}");
        return ExitCode::FAILURE;
    }

    match format_response(&request, &response, cli.json) {
        Ok(rendered) => {
            if let Err(write_err) = writeln!(out, "{rendered}") {
                let _ = writeln!(err, "error: failed to write output: {write_err}");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(format_err) => {
            let _ = writeln!(err, "error: {format_err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::thread;

    use kylver_protocol::ipc::{
        BarAction, CompositorSnapshot, ControlRequest, ControlResponse, LauncherAction,
        OutputSummary, OverviewAction, PanelSummary, ThemeCommand, WindowSummary,
        WorkspaceSnapshot, bind_listener, read_request, write_response,
    };
    use serde_json::json;
    use tempfile::TempDir;

    use super::*;

    fn spawn_mock_server(
        expected: Vec<(ControlRequest, ControlResponse)>,
    ) -> (TempDir, PathBuf, thread::JoinHandle<()>) {
        let dir = TempDir::new().expect("create tempdir");
        let sock_path = dir.path().join("kylver-mock.sock");
        let listener = bind_listener(&sock_path).expect("bind mock listener");

        let handle = thread::spawn(move || {
            for (expected_req, reply) in expected {
                let (mut stream, _) = listener.accept().expect("accept client");
                let actual_req = read_request(&stream).expect("read request");
                assert_eq!(actual_req, expected_req);
                write_response(&mut stream, &reply).expect("write response");
            }
        });

        (dir, sock_path, handle)
    }

    fn run_cli(sock_path: &std::path::Path, args: &[&str]) -> (ExitCode, String, String) {
        let mut argv = vec![
            "kylverctl".to_owned(),
            "--socket".to_owned(),
            sock_path.to_string_lossy().into_owned(),
        ];
        argv.extend(args.iter().map(|s| (*s).to_owned()));
        let cli = Cli::try_parse_from(argv).expect("parse cli args");

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = execute(&cli, &mut stdout, &mut stderr);
        (
            code,
            String::from_utf8(stdout).expect("utf8 stdout"),
            String::from_utf8(stderr).expect("utf8 stderr"),
        )
    }

    #[test]
    fn mock_socket_status_human_and_json_round_trip() {
        let snapshot = CompositorSnapshot {
            wayland_display: "wayland-9".to_owned(),
            xwayland_display: None,
            active_workspace: 3,
            active_layout: "dwindle".to_owned(),
            available_layouts: vec!["master".to_owned(), "dwindle".to_owned()],
            focused_window_id: Some(77),
            shell_connected: true,
            theme_name: "tokyo-night".to_owned(),
            roundness_percent: 125,
            workspaces: vec![WorkspaceSnapshot {
                id: 3,
                name: "dev".to_owned(),
                layout_id: "dwindle".to_owned(),
                window_count: 1,
                active: true,
                urgent: false,
            }],
            windows: vec![WindowSummary {
                id: 77,
                app_id: "alacritty".to_owned(),
                title: "nvim".to_owned(),
                workspace_id: 3,
                focused: true,
                floating: false,
                fullscreen: false,
                geometry: [12, 42, 1896, 1026],
            }],
            outputs: vec![OutputSummary {
                name: "HDMI-A-1".to_owned(),
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
                scale_120: 120,
                focused: true,
                ..OutputSummary::default()
            }],
            panels: vec![PanelSummary {
                panel_id: "bar:HDMI-A-1".to_owned(),
                role: "bar".to_owned(),
                layer: "bar".to_owned(),
                output_name: Some("HDMI-A-1".to_owned()),
                visible: true,
                width: 1920,
                height: 30,
            }],
            capture: Default::default(),
            overview: None,
            compositor_fps: 60,
            compositor_cpu_tenths: 15,
            ..CompositorSnapshot::default()
        };
        let reply = ControlResponse::ok_data(
            "status",
            serde_json::to_value(&snapshot).expect("serialize snapshot"),
        );

        let (_dir, sock_path, server) = spawn_mock_server(vec![
            (ControlRequest::Status, reply.clone()),
            (ControlRequest::Status, reply.clone()),
        ]);

        let (code, stdout, stderr) = run_cli(&sock_path, &["status"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(stderr.is_empty());
        assert!(stdout.contains("Display:    wayland-9"));
        assert!(stdout.contains("Workspace:  3 (layout: dwindle)"));
        assert!(stdout.contains("Focused:    77 (alacritty - nvim)"));
        assert!(stdout.contains("Theme:      tokyo-night (roundness: 125%)"));

        let (code_json, stdout_json, stderr_json) = run_cli(&sock_path, &["status", "--json"]);
        assert_eq!(code_json, ExitCode::SUCCESS);
        assert!(stderr_json.is_empty());
        let parsed: ControlResponse =
            serde_json::from_str(&stdout_json).expect("valid JSON response");
        assert_eq!(parsed, reply);

        server.join().expect("server thread finished");
    }

    #[test]
    fn mock_socket_lists_theme_and_action_commands() {
        let tokens = kylver_tokens::nord();
        let (_dir, sock_path, server) = spawn_mock_server(vec![
            (
                ControlRequest::WindowList,
                ControlResponse::ok_data(
                    "windows",
                    json!([{
                        "id": 12,
                        "app_id": "foot",
                        "title": "zsh",
                        "workspace_id": 1,
                        "focused": true,
                        "floating": false,
                        "fullscreen": false
                    }]),
                ),
            ),
            (
                ControlRequest::LayoutList,
                ControlResponse::ok_data("layouts", json!(["master", "dwindle", "scroll"])),
            ),
            (
                ControlRequest::ShellList,
                ControlResponse::ok_data(
                    "panels",
                    json!([{
                        "panel_id": "launcher",
                        "role": "launcher",
                        "layer": "overlay",
                        "output_name": null,
                        "visible": true,
                        "width": 640,
                        "height": 520
                    }]),
                ),
            ),
            (
                ControlRequest::Theme {
                    command: ThemeCommand::Get,
                },
                ControlResponse::ok_data(
                    "theme",
                    serde_json::to_value(&tokens).expect("serialize tokens"),
                ),
            ),
            (
                ControlRequest::Launcher {
                    action: LauncherAction::Toggle,
                    route: Some("apps".to_owned()),
                    item_id: None,
                },
                ControlResponse::ok("launcher toggled"),
            ),
            (
                ControlRequest::Bar {
                    action: BarAction::Toggle,
                },
                ControlResponse::Ok {
                    message: None,
                    data: None,
                },
            ),
            (
                ControlRequest::Theme {
                    command: ThemeCommand::Roundness { percent: 150 },
                },
                ControlResponse::ok("roundness updated to 150%"),
            ),
            (
                ControlRequest::ShellDispatch {
                    target: "launcher".to_owned(),
                    action: "refresh".to_owned(),
                    args: vec!["all".to_owned()],
                },
                ControlResponse::ok("dispatched"),
            ),
        ]);

        let (code, out, err) = run_cli(&sock_path, &["window", "list"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert!(out.contains("foot"));
        assert!(out.contains("focused"));

        let (code, out, err) = run_cli(&sock_path, &["layout", "list"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert!(out.contains("LAYOUT\nmaster\ndwindle\nscroll"));

        let (code, out, err) = run_cli(&sock_path, &["shell", "list"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert!(out.contains("launcher"));
        assert!(out.contains("640x520"));

        let (code, out, err) = run_cli(&sock_path, &["theme", "get"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert!(out.contains("Theme:       nord (dark)"));

        let (code, out, err) = run_cli(&sock_path, &["launcher", "toggle", "apps"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "launcher toggled");

        let (code, out, err) = run_cli(&sock_path, &["bar", "toggle"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Toggled status bar");

        let (code, out, err) = run_cli(&sock_path, &["theme", "roundness", "150%"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "roundness updated to 150%");

        let (code, out, err) = run_cli(
            &sock_path,
            &["shell", "dispatch", "launcher", "refresh", "all"],
        );
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "dispatched");

        server.join().expect("server thread finished");
    }

    #[test]
    fn mock_socket_error_response_exits_nonzero_with_stderr() {
        let err_reply = ControlResponse::err("layout `bogus` is not registered");
        let (_dir, sock_path, server) = spawn_mock_server(vec![
            (
                ControlRequest::LayoutSet {
                    id: "bogus".to_owned(),
                },
                err_reply.clone(),
            ),
            (
                ControlRequest::LayoutSet {
                    id: "bogus".to_owned(),
                },
                err_reply.clone(),
            ),
        ]);

        let (code, out, err) = run_cli(&sock_path, &["layout", "set", "bogus"]);
        assert_eq!(code, ExitCode::FAILURE);
        assert!(out.is_empty());
        assert_eq!(err.trim(), "error: layout `bogus` is not registered");

        let (code_json, out_json, err_json) =
            run_cli(&sock_path, &["--json", "layout", "set", "bogus"]);
        assert_eq!(code_json, ExitCode::FAILURE);
        assert!(out_json.is_empty());
        let decoded: ControlResponse =
            serde_json::from_str(&err_json).expect("valid error JSON on stderr");
        assert_eq!(decoded, err_reply);

        server.join().expect("server thread finished");
    }

    #[test]
    fn connection_failure_exits_nonzero_with_clear_stderr() {
        let dir = TempDir::new().expect("create tempdir");
        let missing = dir.path().join("does-not-exist.sock");

        let (code, out, err) = run_cli(&missing, &["ping"]);
        assert_eq!(code, ExitCode::FAILURE);
        assert!(out.is_empty());
        assert!(err.contains("error:"));
        assert!(err.contains("does-not-exist.sock"));

        let (code_json, out_json, err_json) = run_cli(&missing, &["ping", "--json"]);
        assert_eq!(code_json, ExitCode::FAILURE);
        assert!(out_json.is_empty());
        let decoded: ControlResponse =
            serde_json::from_str(&err_json).expect("valid transport error JSON on stderr");
        assert!(!decoded.is_ok());
        assert!(matches!(
            decoded,
            ControlResponse::Err { ref message } if message.contains("does-not-exist.sock")
        ));
    }

    #[test]
    fn mock_socket_overview_and_layout_cmd_round_trip() {
        let (_dir, sock_path, server) = spawn_mock_server(vec![
            (
                ControlRequest::Overview {
                    action: OverviewAction::Toggle,
                },
                ControlResponse::ok_data(
                    "Overview opened",
                    json!({
                        "active": true,
                        "workspace": 1,
                        "selected_window_id": 7,
                        "window_ids": [7, 9],
                    }),
                ),
            ),
            (
                ControlRequest::Overview {
                    action: OverviewAction::SetFilter {
                        query: "firefox".to_owned(),
                    },
                },
                ControlResponse::Ok {
                    message: None,
                    data: None,
                },
            ),
            (
                ControlRequest::Overview {
                    action: OverviewAction::SetFilter {
                        query: String::new(),
                    },
                },
                ControlResponse::Ok {
                    message: None,
                    data: None,
                },
            ),
            (
                ControlRequest::Overview {
                    action: OverviewAction::Close { confirm: false },
                },
                ControlResponse::ok_data(
                    "Overview cancelled",
                    json!({
                        "active": false,
                        "workspace": 1,
                        "selected_window_id": null,
                        "window_ids": [],
                    }),
                ),
            ),
            (
                ControlRequest::LayoutCommand {
                    command: "set_column_width".to_owned(),
                    args: BTreeMap::from([("spec".to_owned(), json!("+10%"))]),
                },
                ControlResponse::ok_data(
                    "Dispatched layout command set_column_width",
                    json!({
                        "command": "set_column_width",
                        "active_layout": "kylver.scroll",
                    }),
                ),
            ),
        ]);

        let (code, out, err) = run_cli(&sock_path, &["overview", "toggle"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Overview opened");

        let (code, out, err) = run_cli(&sock_path, &["overview", "filter", "firefox"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Overview filter set to \"firefox\"");

        let (code, out, err) = run_cli(&sock_path, &["overview", "filter", ""]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Cleared overview filter");

        let (code, out, err) = run_cli(&sock_path, &["overview", "close", "--cancel"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Overview cancelled");

        let (code, out, err) = run_cli(
            &sock_path,
            &["layout", "cmd", "set_column_width", "spec=+10%"],
        );
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Dispatched layout command set_column_width");

        server.join().expect("server thread finished");
    }

    #[test]
    fn mock_socket_settings_and_workflow_reload_round_trip() {
        let (_dir, sock_path, server) = spawn_mock_server(vec![
            (
                ControlRequest::Settings { page: None },
                ControlResponse::Ok {
                    message: None,
                    data: None,
                },
            ),
            (
                ControlRequest::Settings {
                    page: Some("notifications".to_owned()),
                },
                ControlResponse::ok("Focused Kylver Settings"),
            ),
            (
                ControlRequest::WorkflowReload,
                ControlResponse::ok("Workflows reloaded"),
            ),
        ]);

        let (code, out, err) = run_cli(&sock_path, &["settings"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Opened settings");

        let (code, out, err) = run_cli(&sock_path, &["settings", "notifications"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Focused Kylver Settings");

        let (code, out, err) = run_cli(&sock_path, &["workflow", "reload"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Workflows reloaded");

        server.join().expect("server thread finished");
    }
}
