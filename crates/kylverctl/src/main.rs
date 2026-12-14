//! Thin binary entrypoint for `kylverctl`, the native Rust control CLI for `kylver-de`.

mod cli;
mod doctor;
mod format;

use std::io::{self, Write};
use std::process::ExitCode;

use clap::Parser;
use kylver_protocol::ipc::send_request;

use crate::cli::{Cli, Command};
use crate::doctor::{DoctorContext, run_doctor};
use crate::format::{
    format_doctor_report, format_error_response, format_response, format_transport_error,
};

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    execute(&cli, &mut stdout, &mut stderr)
}

/// Executes a parsed [`Cli`] invocation (locally for `doctor`, or over the resolved compositor
/// Unix socket for IPC subcommands) and writes formatted output to `out` or error details to `err`.
fn execute(cli: &Cli, out: &mut impl Write, err: &mut impl Write) -> ExitCode {
    if let Command::Doctor { strict } = &cli.command {
        let ctx = DoctorContext::from_env(cli.socket.clone());
        return execute_doctor(&ctx, *strict, cli.json, out, err);
    }

    let socket_path = cli.socket_path();
    let Some(request) = cli.to_request() else {
        let _ = writeln!(err, "error: subcommand does not dispatch over IPC");
        return ExitCode::FAILURE;
    };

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

/// Runs `kylverctl doctor` against an injected [`DoctorContext`], writes formatted output to `out`,
/// and enforces the strict exit-code policy.
fn execute_doctor(
    ctx: &DoctorContext,
    strict: bool,
    json: bool,
    out: &mut impl Write,
    err: &mut impl Write,
) -> ExitCode {
    let report = run_doctor(ctx);
    let rendered = match format_doctor_report(&report, json) {
        Ok(rendered) => rendered,
        Err(format_err) => {
            let _ = writeln!(err, "error: {format_err}");
            return ExitCode::FAILURE;
        }
    };

    if let Err(write_err) = writeln!(out, "{rendered}") {
        let _ = writeln!(err, "error: failed to write output: {write_err}");
        return ExitCode::FAILURE;
    }

    report.exit_code(strict)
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
                maximized: false,
                urgent: false,
                geometry: [12, 42, 1896, 1026],
                ..WindowSummary::default()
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

    #[test]
    fn mock_socket_shell_restart_round_trip() {
        let external_err = ControlResponse::err(
            "shell is managed externally by systemd; run `systemctl --user restart kylver-shell.service`",
        );
        let (_dir, sock_path, server) = spawn_mock_server(vec![
            (
                ControlRequest::ShellRestart,
                ControlResponse::ok("kylver-shell restarted"),
            ),
            (
                ControlRequest::ShellRestart,
                ControlResponse::Ok {
                    message: None,
                    data: None,
                },
            ),
            (
                ControlRequest::ShellRestart,
                ControlResponse::ok("kylver-shell restarted"),
            ),
            (ControlRequest::ShellRestart, external_err.clone()),
        ]);

        let (code, out, err) = run_cli(&sock_path, &["shell", "restart"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "kylver-shell restarted");

        let (code, out, err) = run_cli(&sock_path, &["shell", "restart"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Shell restarted");

        let (code, out, err) = run_cli(&sock_path, &["shell", "restart", "--json"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        let parsed: ControlResponse = serde_json::from_str(&out).expect("valid shell restart JSON");
        assert_eq!(parsed, ControlResponse::ok("kylver-shell restarted"));

        let (code, out, err) = run_cli(&sock_path, &["shell", "restart"]);
        assert_eq!(code, ExitCode::FAILURE);
        assert!(out.is_empty());
        assert!(err.contains("systemctl --user restart kylver-shell.service"));

        server.join().expect("server thread finished");
    }

    #[test]
    fn execute_doctor_strict_and_json_round_trip() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        use kylver_tokens::paths::XdgEnv;

        let root = TempDir::new().expect("create tempdir");
        let base = root.path();

        let bin_dir = base.join("bin");
        fs::create_dir_all(&bin_dir).expect("mkdir bin");
        for bin in [
            "kylver",
            "kylver-shell",
            "kylver-settings",
            "kylverctl",
            "Xwayland",
            "wl-copy",
            "wl-paste",
            "ffmpeg",
            "dbus-update-activation-environment",
            "systemctl",
            "gnome-keyring-daemon",
        ] {
            let p = bin_dir.join(bin);
            fs::write(&p, "#!/bin/sh\n").expect("write bin");
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).expect("chmod bin");
        }

        let runtime_dir = base.join("runtime");
        fs::create_dir_all(&runtime_dir).expect("mkdir runtime");
        fs::set_permissions(&runtime_dir, fs::Permissions::from_mode(0o700))
            .expect("chmod 0700 runtime");

        let dri_dir = base.join("dri");
        fs::create_dir_all(&dri_dir).expect("mkdir dri");
        fs::write(dri_dir.join("card0"), b"").expect("card0");
        fs::write(dri_dir.join("renderD128"), b"").expect("renderD128");

        let icd_dir = base.join("icd");
        fs::create_dir_all(&icd_dir).expect("mkdir icd");
        fs::write(icd_dir.join("test.json"), r#"{"ICD":{}}"#).expect("icd");

        let seats_dir = base.join("seats");
        fs::create_dir_all(&seats_dir).expect("mkdir seats");

        let data_share = base.join("share");
        let kylver_share = data_share.join("kylver");
        fs::create_dir_all(kylver_share.join("extensions/kylver.clock")).expect("ext");
        fs::create_dir_all(kylver_share.join("layouts/master")).expect("master");
        fs::create_dir_all(kylver_share.join("decorations/default")).expect("default");
        fs::create_dir_all(kylver_share.join("workflows/keybinds")).expect("keybinds");
        fs::create_dir_all(kylver_share.join("types")).expect("types");
        fs::write(kylver_share.join("types/kylver-shell.d.luau"), "-- defs\n").expect("luau");

        let ws_dir = data_share.join("wayland-sessions");
        fs::create_dir_all(&ws_dir).expect("ws_dir");
        fs::write(ws_dir.join("kylver.desktop"), "[Desktop Entry]\n").expect("desktop");

        let cfg = base.join("config");
        let systemd_dir = cfg.join("systemd/user");
        fs::create_dir_all(&systemd_dir).expect("systemd");
        fs::write(systemd_dir.join("kylver-session.target"), "[Unit]\n").expect("target");
        fs::write(
            systemd_dir.join("kylver.service"),
            "[Service]\nExecStart=/usr/bin/kylver --external-shell\n",
        )
        .expect("kylver.service");
        fs::write(
            systemd_dir.join("kylver-shell.service"),
            "[Unit]\nConflicts=mako.service\n[Service]\nEnvironment=MALLOC_ARENA_MAX=2\n",
        )
        .expect("kylver-shell.service");

        let dbus_dir = base.join("dbus");
        fs::create_dir_all(&dbus_dir).expect("dbus");
        fs::write(
            dbus_dir.join("org.kylver.Notifications.service"),
            "[D-BUS Service]\nName=org.freedesktop.Notifications\n",
        )
        .expect("notif dbus");

        // Offline socket -> overall Warn: succeeds when !strict, fails when strict.
        let ctx = DoctorContext {
            path_dirs: vec![bin_dir],
            xdg_runtime_dir: Some(runtime_dir.clone()),
            wayland_display: None,
            display: None,
            kylver_socket_env: None,
            socket_path: runtime_dir.join("offline.sock"),
            xdg_current_desktop: None,
            xdg_session_type: None,
            dbus_session_bus_address: Some("unix:path=/run/user/1000/bus".to_owned()),
            dri_dir,
            vulkan_icd_dirs: vec![icd_dir],
            vk_icd_filenames: None,
            systemd_seats_dir: seats_dir,
            seatd_socket_path: base.join("no-seatd.sock"),
            libseat_backend: None,
            xdg_env: XdgEnv {
                home: Some(base.to_path_buf()),
                xdg_config_home: Some(cfg),
                xdg_data_dirs: Some(data_share.to_string_lossy().into_owned()),
                ..XdgEnv::default()
            },
            wayland_sessions_dirs: vec![ws_dir],
            systemd_user_dirs: vec![systemd_dir],
            dbus_service_dirs: vec![dbus_dir],
            include_dev_tree: false,
        };

        let mut out = Vec::new();
        let mut err = Vec::new();
        let code_normal = execute_doctor(&ctx, false, false, &mut out, &mut err);
        assert_eq!(code_normal, ExitCode::SUCCESS);
        assert!(err.is_empty());
        let text = String::from_utf8(out).expect("utf8 doctor human");
        assert!(text.contains("Kylver Doctor: WARN"));

        let mut out_strict = Vec::new();
        let mut err_strict = Vec::new();
        let code_strict = execute_doctor(&ctx, true, true, &mut out_strict, &mut err_strict);
        assert_eq!(code_strict, ExitCode::FAILURE);
        assert!(err_strict.is_empty());
        let json_val: serde_json::Value =
            serde_json::from_slice(&out_strict).expect("valid doctor json");
        assert_eq!(json_val["overall"], "warn");
        assert!(json_val["checks"].is_array());
    }

    #[test]
    fn mock_socket_night_light_round_trip_human_and_json() {
        use kylver_protocol::ipc::{NightLightCommand, NightLightSnapshot};

        let status_snap = NightLightSnapshot {
            enabled: true,
            active: true,
            mode: "auto-solar".to_owned(),
            effective_kelvin: 3400,
            target_night_kelvin: 3400,
            hardware_ctm_active: true,
            yielded_outputs: vec!["DP-2".to_owned()],
            next_transition_unix: Some(1_742_500_000),
        };
        let status_reply = ControlResponse::ok_data(
            "night-light",
            serde_json::to_value(&status_snap).expect("serialize status"),
        );

        let (_dir, sock_path, server) = spawn_mock_server(vec![
            (
                ControlRequest::NightLight {
                    command: NightLightCommand::Get,
                },
                status_reply.clone(),
            ),
            (
                ControlRequest::NightLight {
                    command: NightLightCommand::Get,
                },
                status_reply.clone(),
            ),
            (
                ControlRequest::NightLight {
                    command: NightLightCommand::On,
                },
                ControlResponse::ok("Night Light enabled (4000K, mode: manual)"),
            ),
            (
                ControlRequest::NightLight {
                    command: NightLightCommand::Toggle,
                },
                ControlResponse::ok("Night Light disabled (mode: manual)"),
            ),
            (
                ControlRequest::NightLight {
                    command: NightLightCommand::Off,
                },
                ControlResponse::Ok {
                    message: None,
                    data: None,
                },
            ),
            (
                ControlRequest::NightLight {
                    command: NightLightCommand::Set {
                        temperature_k: Some(3400),
                        mode: Some("auto-solar".to_owned()),
                        start_minute: None,
                        end_minute: None,
                        latitude_deg: Some(37.7749),
                        longitude_deg: Some(-122.4194),
                        transition_mins: Some(20),
                    },
                },
                ControlResponse::ok_data(
                    "Night Light enabled (3400K, mode: auto-solar)",
                    serde_json::to_value(&status_snap).expect("serialize set reply"),
                ),
            ),
            (
                ControlRequest::NightLight {
                    command: NightLightCommand::Set {
                        temperature_k: Some(3600),
                        mode: Some("schedule".to_owned()),
                        start_minute: Some(21 * 60 + 15),
                        end_minute: Some(6 * 60 + 30),
                        latitude_deg: None,
                        longitude_deg: None,
                        transition_mins: None,
                    },
                },
                ControlResponse::ok("Night Light enabled (3600K, mode: schedule)"),
            ),
        ]);

        let (code, out, err) = run_cli(&sock_path, &["night-light", "status"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert!(out.contains("State:       on (active)"));
        assert!(out.contains("Temperature: 3400K (target: 3400K)"));
        assert!(out.contains("Backend:     hardware CTM"));
        assert!(out.contains("Yielded:     DP-2"));

        let (code, out, err) = run_cli(&sock_path, &["night-light", "status", "--json"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        let parsed: ControlResponse =
            serde_json::from_str(&out).expect("valid night-light status JSON");
        assert_eq!(parsed, status_reply);

        let (code, out, err) = run_cli(&sock_path, &["night-light", "on"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Night Light enabled (4000K, mode: manual)");

        let (code, out, err) = run_cli(&sock_path, &["night-light", "toggle"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Night Light disabled (mode: manual)");

        let (code, out, err) = run_cli(&sock_path, &["night-light", "off"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Night Light disabled");

        let (code, out, err) = run_cli(
            &sock_path,
            &[
                "night-light",
                "set",
                "--temp",
                "3400",
                "--mode",
                "solar",
                "--lat",
                "37.7749",
                "--lon",
                "-122.4194",
                "--transition",
                "20",
            ],
        );
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Night Light enabled (3400K, mode: auto-solar)");

        let (code, out, err) = run_cli(
            &sock_path,
            &[
                "night-light",
                "set",
                "--temp",
                "3600K",
                "--mode",
                "schedule",
                "--start",
                "21:15",
                "--end",
                "06:30",
            ],
        );
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Night Light enabled (3600K, mode: schedule)");

        server.join().expect("server thread finished");
    }

    #[test]
    fn mock_socket_lock_and_dpms_commands() {
        use kylver_protocol::ipc::{DpmsAction, LockAction};

        let lock_status_reply = ControlResponse::ok_data(
            "lock-status",
            json!({
                "locked": true,
                "phase": "locked",
                "secure": true,
                "dpms_on": false,
            }),
        );
        let dpms_status_reply = ControlResponse::ok_data(
            "dpms-status",
            json!({
                "dpms_on": false,
                "output": "DP-1",
            }),
        );

        let (_dir, sock_path, server) = spawn_mock_server(vec![
            (
                ControlRequest::Lock {
                    action: LockAction::Lock,
                },
                ControlResponse::ok("session lock requested"),
            ),
            (
                ControlRequest::Lock {
                    action: LockAction::Status,
                },
                lock_status_reply.clone(),
            ),
            (
                ControlRequest::Lock {
                    action: LockAction::Status,
                },
                lock_status_reply.clone(),
            ),
            (
                ControlRequest::Lock {
                    action: LockAction::Wake,
                },
                ControlResponse::ok("displays woken"),
            ),
            (
                ControlRequest::Dpms {
                    action: DpmsAction::Off,
                    output: Some("DP-1".to_owned()),
                },
                ControlResponse::ok("dpms off"),
            ),
            (
                ControlRequest::Dpms {
                    action: DpmsAction::On,
                    output: None,
                },
                ControlResponse::ok("dpms on"),
            ),
            (
                ControlRequest::Dpms {
                    action: DpmsAction::Toggle,
                    output: None,
                },
                ControlResponse::ok("dpms toggled"),
            ),
            (
                ControlRequest::Dpms {
                    action: DpmsAction::Status,
                    output: Some("DP-1".to_owned()),
                },
                dpms_status_reply.clone(),
            ),
            (
                ControlRequest::Dpms {
                    action: DpmsAction::Status,
                    output: Some("DP-1".to_owned()),
                },
                dpms_status_reply.clone(),
            ),
        ]);

        let (code, out, err) = run_cli(&sock_path, &["lock"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "session lock requested");

        let (code, out, err) = run_cli(&sock_path, &["lock", "status"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert!(out.contains("Locked:     yes (phase: locked, secure: yes)"));
        assert!(out.contains("DPMS:       off"));

        let (code, out, err) = run_cli(&sock_path, &["lock", "status", "--json"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        let parsed: ControlResponse = serde_json::from_str(&out).expect("valid lock status JSON");
        assert_eq!(parsed, lock_status_reply);

        let (code, out, err) = run_cli(&sock_path, &["lock", "wake"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "displays woken");

        let (code, out, err) = run_cli(&sock_path, &["dpms", "off", "--output", "DP-1"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "dpms off");

        let (code, out, err) = run_cli(&sock_path, &["dpms", "on"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "dpms on");

        let (code, out, err) = run_cli(&sock_path, &["dpms", "toggle"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "dpms toggled");

        let (code, out, err) = run_cli(&sock_path, &["dpms", "status", "--output", "DP-1"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert!(out.contains("DPMS:       off (output: DP-1)"));

        let (code, out, err) = run_cli(
            &sock_path,
            &["dpms", "status", "--output", "DP-1", "--json"],
        );
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        let parsed: ControlResponse = serde_json::from_str(&out).expect("valid dpms status JSON");
        assert_eq!(parsed, dpms_status_reply);

        server.join().expect("server thread finished");
    }

    #[test]
    fn mock_socket_input_commands_round_trip() {
        use kylver_protocol::ipc::{
            CursorSnapshot, InputCommand, InputDeviceSummary, InputSnapshot,
            KeyboardLayoutSnapshot, XkbLayoutEntry,
        };
        use kylver_tokens::{AccelProfile, ClickMethod, ScrollMethod, TapButtonMap};

        let input_snap = InputSnapshot {
            keyboard: KeyboardLayoutSnapshot {
                active_index: 0,
                active_name: "English (US)".to_owned(),
                active_short_code: "US".to_owned(),
                layouts: vec![
                    XkbLayoutEntry {
                        index: 0,
                        code: "us".to_owned(),
                        variant: String::new(),
                        name: "English (US)".to_owned(),
                        short_code: "US".to_owned(),
                    },
                    XkbLayoutEntry {
                        index: 1,
                        code: "de".to_owned(),
                        variant: String::new(),
                        name: "German".to_owned(),
                        short_code: "DE".to_owned(),
                    },
                ],
                model: "pc105".to_owned(),
                options: "grp:win_space_toggle".to_owned(),
                repeat_delay: 250,
                repeat_rate: 35,
            },
            cursor: CursorSnapshot {
                theme: "Adwaita".to_owned(),
                size: 24,
            },
            devices: vec![InputDeviceSummary {
                sysname: "event4".to_owned(),
                name: "SynPS/2 Synaptics TouchPad".to_owned(),
                kind: "touchpad".to_owned(),
                vendor_id: 0x0002,
                product_id: 0x0007,
                tap_supported: true,
                natural_scroll_supported: true,
                mapped_output: None,
            }],
        };

        let status_reply = ControlResponse::ok_data(
            "input-status",
            serde_json::to_value(&input_snap).expect("serialize input snapshot"),
        );
        let devices_reply = ControlResponse::ok_data(
            "input-devices",
            serde_json::to_value(&input_snap.devices).expect("serialize input devices"),
        );
        let layout_reply = ControlResponse::ok_data(
            "input-layout",
            serde_json::to_value(&input_snap.keyboard).expect("serialize keyboard snapshot"),
        );

        let (_dir, sock_path, server) = spawn_mock_server(vec![
            (
                ControlRequest::Input {
                    command: InputCommand::Status,
                },
                status_reply.clone(),
            ),
            (
                ControlRequest::Input {
                    command: InputCommand::Status,
                },
                status_reply.clone(),
            ),
            (
                ControlRequest::Input {
                    command: InputCommand::Devices,
                },
                devices_reply,
            ),
            (
                ControlRequest::Input {
                    command: InputCommand::Reload,
                },
                ControlResponse::ok("Input configuration reloaded"),
            ),
            (
                ControlRequest::Input {
                    command: InputCommand::LayoutGet,
                },
                layout_reply,
            ),
            (
                ControlRequest::Input {
                    command: InputCommand::LayoutNext,
                },
                ControlResponse::ok("Switched keyboard layout to German [DE]"),
            ),
            (
                ControlRequest::Input {
                    command: InputCommand::LayoutPrev,
                },
                ControlResponse::ok("Switched keyboard layout to English (US) [US]"),
            ),
            (
                ControlRequest::Input {
                    command: InputCommand::LayoutSet {
                        target: "de".to_owned(),
                    },
                },
                ControlResponse::ok("Switched keyboard layout to German [DE]"),
            ),
            (
                ControlRequest::Input {
                    command: InputCommand::KeyboardSet {
                        layout: Some("us,de".to_owned()),
                        variant: None,
                        model: None,
                        options: Some("grp:win_space_toggle".to_owned()),
                        repeat_delay: Some(220),
                        repeat_rate: Some(40),
                    },
                },
                ControlResponse::ok("Keyboard configuration updated"),
            ),
            (
                ControlRequest::Input {
                    command: InputCommand::TouchpadSet {
                        tap: Some(true),
                        tap_button_map: Some(TapButtonMap::Lmr),
                        natural_scroll: Some(true),
                        click_method: Some(ClickMethod::Clickfinger),
                        scroll_method: Some(ScrollMethod::TwoFinger),
                        dwt: Some(true),
                        accel_speed: Some(-0.2),
                        accel_profile: Some(AccelProfile::Adaptive),
                        middle_emulation: Some(false),
                        left_handed: Some(false),
                        scroll_factor: Some(1.25),
                    },
                },
                ControlResponse::ok("Touchpad configuration updated"),
            ),
            (
                ControlRequest::Input {
                    command: InputCommand::PointerSet {
                        accel_speed: Some(0.0),
                        accel_profile: Some(AccelProfile::Flat),
                        natural_scroll: Some(false),
                        left_handed: None,
                        middle_emulation: None,
                        scroll_factor: Some(1.0),
                    },
                },
                ControlResponse::ok("Pointer configuration updated"),
            ),
            (
                ControlRequest::Input {
                    command: InputCommand::CursorSet {
                        theme: Some("breeze".to_owned()),
                        size: Some(32),
                    },
                },
                ControlResponse::ok("Cursor updated to breeze (32px)"),
            ),
        ]);

        let (code, out, err) = run_cli(&sock_path, &["input", "status"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert!(out.contains("Keyboard:   English (US) [US] (index 0; layouts: US, DE)"));
        assert!(out.contains("Cursor:     Adwaita (24px)"));
        assert!(out.contains("event4   touchpad  SynPS/2 Synaptics TouchPad  0002:0007  -"));

        let (code, out, err) = run_cli(&sock_path, &["input", "status", "--json"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        let parsed: ControlResponse = serde_json::from_str(&out).expect("valid input status JSON");
        assert_eq!(parsed, status_reply);

        let (code, out, err) = run_cli(&sock_path, &["input", "devices"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert!(out.contains("SYSNAME  KIND      NAME                        VID:PID    OUTPUT"));
        assert!(out.contains("event4   touchpad  SynPS/2 Synaptics TouchPad  0002:0007  -"));

        let (code, out, err) = run_cli(&sock_path, &["input", "reload"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Input configuration reloaded");

        let (code, out, err) = run_cli(&sock_path, &["input", "layout", "get"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert!(out.contains("Active:     English (US) [US] (index 0)"));

        let (code, out, err) = run_cli(&sock_path, &["input", "layout", "next"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Switched keyboard layout to German [DE]");

        let (code, out, err) = run_cli(&sock_path, &["input", "layout", "prev"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Switched keyboard layout to English (US) [US]");

        let (code, out, err) = run_cli(&sock_path, &["input", "layout", "set", "de"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Switched keyboard layout to German [DE]");

        let (code, out, err) = run_cli(
            &sock_path,
            &[
                "input",
                "keyboard",
                "set",
                "--layout",
                "us,de",
                "--options",
                "grp:win_space_toggle",
                "--repeat-delay",
                "220",
                "--repeat-rate",
                "40",
            ],
        );
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Keyboard configuration updated");

        let (code, out, err) = run_cli(
            &sock_path,
            &[
                "input",
                "touchpad",
                "set",
                "--tap",
                "true",
                "--tap-button-map",
                "lmr",
                "--natural-scroll",
                "true",
                "--click-method",
                "clickfinger",
                "--scroll-method",
                "two-finger",
                "--dwt",
                "true",
                "--accel-speed",
                "-0.2",
                "--accel-profile",
                "adaptive",
                "--middle-emulation",
                "false",
                "--left-handed",
                "false",
                "--scroll-factor",
                "1.25",
            ],
        );
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Touchpad configuration updated");

        let (code, out, err) = run_cli(
            &sock_path,
            &[
                "input",
                "pointer",
                "set",
                "--accel-speed",
                "0.0",
                "--accel-profile",
                "flat",
                "--natural-scroll",
                "false",
                "--scroll-factor",
                "1.0",
            ],
        );
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Pointer configuration updated");

        let (code, out, err) = run_cli(
            &sock_path,
            &[
                "input", "cursor", "set", "--theme", "breeze", "--size", "32",
            ],
        );
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(out.trim(), "Cursor updated to breeze (32px)");

        server.join().expect("server thread finished");
    }

    #[test]
    fn mock_socket_sync_round_trip_human_and_json() {
        use kylver_protocol::ipc::{
            SyncCommand, SyncFileDiff, SyncPreviewReport, SyncRunReport, SyncStatusSnapshot,
            SyncTargetMode, SyncTargetPreview, SyncTargetRunOutcome, SyncTargetState,
            SyncTargetSummary, SyncToneOverride,
        };
        use kylver_tokens::ThemeTone;

        let status_snap = SyncStatusSnapshot {
            enabled: true,
            auto_sync_on_change: true,
            global_tone: ThemeTone::Darker,
            last_context_hash: Some("sha256:cafe".to_owned()),
            targets: vec![SyncTargetSummary {
                id: "kylver.kitty".to_owned(),
                name: "Kitty Terminal".to_owned(),
                category: "terminal".to_owned(),
                source: "bundled".to_owned(),
                mode: SyncTargetMode::Auto,
                tone_override: None,
                effective_tone: ThemeTone::Darker,
                detected: true,
                active: true,
                status: SyncTargetState::Ok,
                last_run_unix: Some(1_797_200_000),
                last_error: None,
                conflict_paths: Vec::new(),
                owned_file_count: 2,
            }],
        };
        let status_reply = ControlResponse::ok_data(
            "ok",
            serde_json::to_value(&status_snap).expect("serialize status"),
        );

        let preview_report = SyncPreviewReport {
            global_tone: ThemeTone::Darker,
            targets: vec![SyncTargetPreview {
                target_id: "kylver.kitty".to_owned(),
                detected: true,
                active: true,
                effective_tone: ThemeTone::Darker,
                files: vec![SyncFileDiff {
                    path: "/home/u/.config/kitty/kylver-theme.conf".to_owned(),
                    op_kind: "write".to_owned(),
                    changed: true,
                    conflict: false,
                    unified_diff: "--- a\n+++ b\n@@ -1 +1 @@\n-bg #000\n+bg #111\n".to_owned(),
                }],
                gsettings: Vec::new(),
                reloads: vec!["signal USR1 -> kitty".to_owned()],
                error: None,
            }],
        };
        let preview_reply = ControlResponse::ok_data(
            "ok",
            serde_json::to_value(&preview_report).expect("serialize preview"),
        );

        let run_reply = ControlResponse::ok_data(
            "ok",
            serde_json::to_value(SyncRunReport {
                targets: vec![SyncTargetRunOutcome {
                    target_id: "kylver.kitty".to_owned(),
                    status: SyncTargetState::Ok,
                    files_written: 1,
                    files_unchanged: 1,
                    gsettings_changed: 0,
                    reloads_fired: 1,
                    conflicts: Vec::new(),
                    error: None,
                }],
            })
            .expect("serialize run"),
        );

        let revert_reply = ControlResponse::ok_data(
            "ok",
            serde_json::to_value(SyncTargetRunOutcome {
                target_id: "kylver.kitty".to_owned(),
                status: SyncTargetState::Ok,
                files_written: 2,
                files_unchanged: 0,
                ..SyncTargetRunOutcome::default()
            })
            .expect("serialize revert"),
        );

        let (_dir, sock_path, server) = spawn_mock_server(vec![
            (
                ControlRequest::Sync {
                    command: SyncCommand::Status,
                },
                status_reply.clone(),
            ),
            (
                ControlRequest::Sync {
                    command: SyncCommand::Status,
                },
                status_reply,
            ),
            (
                ControlRequest::Sync {
                    command: SyncCommand::Preview {
                        target: Some("kylver.kitty".to_owned()),
                    },
                },
                preview_reply,
            ),
            (
                ControlRequest::Sync {
                    command: SyncCommand::SetTone {
                        target: None,
                        tone: SyncToneOverride::Darker,
                    },
                },
                run_reply.clone(),
            ),
            (
                ControlRequest::Sync {
                    command: SyncCommand::SetSetting {
                        target: "kylver.kitty".to_owned(),
                        key: "opacity_override".to_owned(),
                        value: json!(0.85),
                    },
                },
                run_reply,
            ),
            (
                ControlRequest::Sync {
                    command: SyncCommand::Revert {
                        target: "kylver.kitty".to_owned(),
                    },
                },
                revert_reply,
            ),
        ]);

        let (code, out, err) = run_cli(&sock_path, &["sync", "status"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert!(out.contains("Tone:       darker"));
        assert!(out.contains("kylver.kitty"));

        let (code, out, err) = run_cli(&sock_path, &["sync", "status", "--json"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        let parsed: ControlResponse = serde_json::from_str(&out).expect("valid sync status JSON");
        assert!(parsed.is_ok());

        let (code, out, err) = run_cli(&sock_path, &["sync", "preview", "kylver.kitty"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert!(out.contains("[kylver.kitty]"));
        assert!(out.contains("+bg #111"));
        assert!(out.contains("signal USR1 -> kitty"));

        let (code, out, err) = run_cli(&sock_path, &["sync", "tone", "darker"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert!(out.contains("Global sync tone set to darker."));

        let (code, out, err) = run_cli(
            &sock_path,
            &["sync", "set", "kylver.kitty", "opacity_override", "0.85"],
        );
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert!(out.contains("Updated setting opacity_override for kylver.kitty."));

        let (code, out, err) = run_cli(&sock_path, &["sync", "revert", "kylver.kitty"]);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        assert_eq!(
            out.trim(),
            "Reverted kylver.kitty: status=ok, 2 restored/removed, 0 unchanged"
        );

        server.join().expect("server thread finished");
    }
}
