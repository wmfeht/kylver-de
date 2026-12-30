// SPDX-License-Identifier: MIT

mod input;
mod sync;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::thread;

use kylver_protocol::ipc::{
    BarAction, CompositorSnapshot, ControlRequest, ControlResponse, DpmsAction, LauncherAction,
    LockAction, NightLightCommand, NightLightSnapshot, OutputSummary, OverviewAction, PanelSummary,
    ThemeCommand, WindowSummary, WorkspaceSnapshot, bind_listener, read_request, write_response,
};
use serde_json::json;
use tempfile::TempDir;

use super::*;

type Exchange = (ControlRequest, ControlResponse);

fn spawn_mock_server(expected: Vec<Exchange>) -> (TempDir, PathBuf, thread::JoinHandle<()>) {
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

fn run_cli(sock_path: &Path, args: &[&str]) -> (ExitCode, String, String) {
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

#[track_caller]
fn successful_output(socket: &Path, args: &[&str]) -> String {
    let (code, out, err) = run_cli(socket, args);
    assert_eq!(code, ExitCode::SUCCESS);
    assert!(err.is_empty());
    out
}

#[track_caller]
fn failure_output(socket: &Path, args: &[&str]) -> String {
    let (code, out, err) = run_cli(socket, args);
    assert_eq!(code, ExitCode::FAILURE);
    assert!(out.is_empty());
    err
}

#[track_caller]
fn assert_message(socket: &Path, args: &[&str], expected: &str) {
    let out = successful_output(socket, args);
    assert_eq!(out.trim(), expected);
}

#[track_caller]
fn assert_contains(socket: &Path, args: &[&str], fragments: &[&str]) {
    let out = successful_output(socket, args);
    for fragment in fragments {
        assert!(out.contains(fragment), "missing {fragment:?} in {out:?}");
    }
}

#[track_caller]
fn json_response(socket: &Path, args: &[&str], context: &str) -> ControlResponse {
    let out = successful_output(socket, args);
    serde_json::from_str(&out).expect(context)
}

fn compositor_snapshot() -> CompositorSnapshot {
    CompositorSnapshot {
        wayland_display: "wayland-9".to_owned(),
        xwayland_display: None,
        available_layouts: vec!["master".to_owned(), "dwindle".to_owned()],
        focused_window_id: Some(77),
        shell_connected: true,
        theme_name: "tokyo-night".to_owned(),
        roundness_percent: 125,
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
            active_workspace: 3,
            active_layout: "dwindle".to_owned(),
            workspaces: vec![WorkspaceSnapshot {
                id: 3,
                name: "dev".to_owned(),
                layout_id: "dwindle".to_owned(),
                window_count: 1,
                active: true,
                urgent: false,
            }],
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
    }
}

#[test]
fn mock_socket_status_human_and_json_round_trip() {
    let snapshot = compositor_snapshot();
    let reply = ControlResponse::ok_data(
        "status",
        serde_json::to_value(&snapshot).expect("serialize snapshot"),
    );

    let (_dir, sock_path, server) = spawn_mock_server(vec![
        (ControlRequest::Status, reply.clone()),
        (ControlRequest::Status, reply.clone()),
    ]);

    assert_contains(
        &sock_path,
        &["status"],
        &[
            "Display:    wayland-9",
            "Workspace:  3 (layout: dwindle)",
            "Focused:    77 (alacritty - nvim)",
            "Theme:      tokyo-night (roundness: 125%)",
        ],
    );
    let parsed = json_response(&sock_path, &["status", "--json"], "valid JSON response");
    assert_eq!(parsed, reply);

    server.join().expect("server thread finished");
}

fn list_requests(tokens: &kylver_tokens::SemanticTokens) -> Vec<Exchange> {
    vec![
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
                serde_json::to_value(tokens).expect("serialize tokens"),
            ),
        ),
    ]
}

fn shell_and_theme_actions() -> Vec<Exchange> {
    vec![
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
    ]
}

#[test]
fn mock_socket_lists_theme_and_action_commands() {
    let tokens = kylver_tokens::nord();
    let mut expected = list_requests(&tokens);
    expected.extend(shell_and_theme_actions());
    let (_dir, sock_path, server) = spawn_mock_server(expected);

    assert_contains(&sock_path, &["window", "list"], &["foot", "focused"]);
    assert_contains(
        &sock_path,
        &["layout", "list"],
        &["LAYOUT\nmaster\ndwindle\nscroll"],
    );
    assert_contains(&sock_path, &["shell", "list"], &["launcher", "640x520"]);
    assert_contains(&sock_path, &["theme", "get"], &["Theme:       nord (dark)"]);
    assert_message(
        &sock_path,
        &["launcher", "toggle", "apps"],
        "launcher toggled",
    );
    assert_message(&sock_path, &["bar", "toggle"], "Toggled status bar");
    assert_message(
        &sock_path,
        &["theme", "roundness", "150%"],
        "roundness updated to 150%",
    );
    assert_message(
        &sock_path,
        &["shell", "dispatch", "launcher", "refresh", "all"],
        "dispatched",
    );

    server.join().expect("server thread finished");
}

#[test]
fn mock_socket_error_response_exits_nonzero_with_stderr() {
    let err_reply = ControlResponse::err("layout `bogus` is not registered");
    let (_dir, sock_path, server) = spawn_mock_server(vec![
        (
            ControlRequest::LayoutSet {
                id: "bogus".to_owned(),
                output: None,
            },
            err_reply.clone(),
        ),
        (
            ControlRequest::LayoutSet {
                id: "bogus".to_owned(),
                output: None,
            },
            err_reply.clone(),
        ),
    ]);

    let err = failure_output(&sock_path, &["layout", "set", "bogus"]);
    assert_eq!(err.trim(), "error: layout `bogus` is not registered");

    let err_json = failure_output(&sock_path, &["--json", "layout", "set", "bogus"]);
    let decoded: ControlResponse =
        serde_json::from_str(&err_json).expect("valid error JSON on stderr");
    assert_eq!(decoded, err_reply);

    server.join().expect("server thread finished");
}

#[test]
fn connection_failure_exits_nonzero_with_clear_stderr() {
    let dir = TempDir::new().expect("create tempdir");
    let missing = dir.path().join("does-not-exist.sock");

    let err = failure_output(&missing, &["ping"]);
    assert!(err.contains("error:"));
    assert!(err.contains("does-not-exist.sock"));

    let err_json = failure_output(&missing, &["ping", "--json"]);
    let decoded: ControlResponse =
        serde_json::from_str(&err_json).expect("valid transport error JSON on stderr");
    assert!(!decoded.is_ok());
    assert!(matches!(
        decoded,
        ControlResponse::Err { ref message } if message.contains("does-not-exist.sock")
    ));
}

fn overview_requests() -> Vec<Exchange> {
    vec![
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
    ]
}

#[test]
fn mock_socket_overview_and_layout_cmd_round_trip() {
    let mut expected = overview_requests();
    expected.push((
        ControlRequest::LayoutCommand {
            command: "set_column_width".to_owned(),
            args: BTreeMap::from([("spec".to_owned(), json!("+10%"))]),
            output: None,
        },
        ControlResponse::ok_data(
            "Dispatched layout command set_column_width",
            json!({
                "command": "set_column_width",
                "active_layout": "kylver.scroll",
            }),
        ),
    ));
    let (_dir, sock_path, server) = spawn_mock_server(expected);

    assert_message(&sock_path, &["overview", "toggle"], "Overview opened");
    assert_message(
        &sock_path,
        &["overview", "filter", "firefox"],
        "Overview filter set to \"firefox\"",
    );
    assert_message(
        &sock_path,
        &["overview", "filter", ""],
        "Cleared overview filter",
    );
    assert_message(
        &sock_path,
        &["overview", "close", "--cancel"],
        "Overview cancelled",
    );
    assert_message(
        &sock_path,
        &["layout", "cmd", "set_column_width", "spec=+10%"],
        "Dispatched layout command set_column_width",
    );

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

    assert_message(&sock_path, &["settings"], "Opened settings");
    assert_message(
        &sock_path,
        &["settings", "notifications"],
        "Focused Kylver Settings",
    );
    assert_message(&sock_path, &["workflow", "reload"], "Workflows reloaded");

    server.join().expect("server thread finished");
}

fn shell_restart_mock_exchanges() -> (
    Vec<(ControlRequest, ControlResponse)>,
    ControlResponse,
    ControlResponse,
) {
    let external_err = ControlResponse::err(
        "shell is managed externally by systemd; run `systemctl --user restart kylver-shell.service`",
    );
    let ready_ok = ControlResponse::ok_data(
        "kylver-shell restarted",
        serde_json::json!({ "status": "ready" }),
    );
    let queued_ok = ControlResponse::ok_data(
        "kylver-shell restart requested",
        serde_json::json!({ "status": "queued" }),
    );
    let spawn_err = ControlResponse::err("failed to restart kylver-shell: No such file");
    let timeout_err = ControlResponse::err(
        "kylver-shell restart requested, but timed out waiting for replacement to connect",
    );
    let wait_req = ControlRequest::ShellRestart { wait: true };
    let no_wait_req = ControlRequest::ShellRestart { wait: false };
    let exchanges = vec![
        (wait_req.clone(), ready_ok.clone()),
        (no_wait_req.clone(), queued_ok.clone()),
        (
            wait_req.clone(),
            ControlResponse::Ok {
                message: None,
                data: None,
            },
        ),
        (wait_req.clone(), ready_ok.clone()),
        (no_wait_req, queued_ok.clone()),
        (wait_req.clone(), spawn_err),
        (wait_req.clone(), timeout_err),
        (wait_req, external_err),
    ];
    (exchanges, ready_ok, queued_ok)
}

#[test]
fn mock_socket_shell_restart_round_trip() {
    let (exchanges, ready_ok, queued_ok) = shell_restart_mock_exchanges();
    let (_dir, sock_path, server) = spawn_mock_server(exchanges);

    assert_message(&sock_path, &["shell", "restart"], "kylver-shell restarted");
    assert_message(
        &sock_path,
        &["shell", "restart", "--no-wait"],
        "kylver-shell restart requested",
    );
    assert_message(&sock_path, &["shell", "restart"], "Shell restarted");
    let parsed = json_response(
        &sock_path,
        &["shell", "restart", "--json"],
        "valid shell restart JSON",
    );
    assert_eq!(parsed, ready_ok);
    let parsed_queued = json_response(
        &sock_path,
        &["shell", "restart", "--no-wait", "--json"],
        "valid shell restart queued JSON",
    );
    assert_eq!(parsed_queued, queued_ok);

    assert!(
        failure_output(&sock_path, &["shell", "restart"])
            .contains("failed to restart kylver-shell")
    );
    assert!(
        failure_output(&sock_path, &["shell", "restart"])
            .contains("timed out waiting for replacement")
    );
    assert!(
        failure_output(&sock_path, &["shell", "restart"])
            .contains("systemctl --user restart kylver-shell.service")
    );

    server.join().expect("server thread finished");
}

fn install_doctor_binaries(base: &Path) -> PathBuf {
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
    bin_dir
}

fn install_session_data(data_share: &Path) -> PathBuf {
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
    ws_dir
}

fn install_user_units(cfg: &Path) -> PathBuf {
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
    systemd_dir
}

fn offline_doctor_context(base: &Path) -> DoctorContext {
    use kylver_tokens::paths::XdgEnv;

    let bin_dir = install_doctor_binaries(base);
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
    let ws_dir = install_session_data(&data_share);
    let cfg = base.join("config");
    let systemd_dir = install_user_units(&cfg);

    let dbus_dir = base.join("dbus");
    fs::create_dir_all(&dbus_dir).expect("dbus");
    fs::write(
        dbus_dir.join("org.kylver.Notifications.service"),
        "[D-BUS Service]\nName=org.freedesktop.Notifications\n",
    )
    .expect("notif dbus");

    DoctorContext {
        broker_path: None,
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
        sys_dir: base.join("sys"),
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
        shell_process_config: kylver_tokens::ShellProcessConfig::default(),
        lock_process_config: kylver_tokens::LockProcessConfig::default(),
        include_dev_tree: false,
    }
}

#[test]
fn execute_doctor_strict_and_json_round_trip() {
    // Offline socket -> overall Warn: succeeds when !strict, fails when strict.
    let root = TempDir::new().expect("create tempdir");
    let ctx = offline_doctor_context(root.path());

    let mut out = Vec::new();
    let mut err = Vec::new();
    let normal = DoctorOptions {
        automation: false,
        strict: false,
        json: false,
    };
    let code_normal = execute_doctor(&ctx, normal, &mut out, &mut err);
    assert_eq!(code_normal, ExitCode::SUCCESS);
    assert!(err.is_empty());
    let text = String::from_utf8(out).expect("utf8 doctor human");
    assert!(text.contains("Kylver Doctor: WARN"));

    let mut out_strict = Vec::new();
    let mut err_strict = Vec::new();
    let strict_json = DoctorOptions {
        automation: false,
        strict: true,
        json: true,
    };
    let code_strict = execute_doctor(&ctx, strict_json, &mut out_strict, &mut err_strict);
    assert_eq!(code_strict, ExitCode::FAILURE);
    assert!(err_strict.is_empty());
    let json_val: serde_json::Value =
        serde_json::from_slice(&out_strict).expect("valid doctor json");
    assert_eq!(json_val["overall"], "warn");
    assert!(json_val["checks"].is_array());
}

fn night_light_snapshot() -> NightLightSnapshot {
    NightLightSnapshot {
        enabled: true,
        active: true,
        mode: "auto-solar".to_owned(),
        effective_kelvin: 3400,
        target_night_kelvin: 3400,
        hardware_ctm_active: true,
        yielded_outputs: vec!["DP-2".to_owned()],
        next_transition_unix: Some(1_742_500_000),
    }
}

fn night_light(command: NightLightCommand, reply: ControlResponse) -> Exchange {
    (ControlRequest::NightLight { command }, reply)
}

fn night_light_requests(
    status_snap: &NightLightSnapshot,
    status_reply: &ControlResponse,
) -> Vec<Exchange> {
    vec![
        night_light(NightLightCommand::Get, status_reply.clone()),
        night_light(NightLightCommand::Get, status_reply.clone()),
        night_light(
            NightLightCommand::On,
            ControlResponse::ok("Night Light enabled (4000K, mode: manual)"),
        ),
        night_light(
            NightLightCommand::Toggle,
            ControlResponse::ok("Night Light disabled (mode: manual)"),
        ),
        night_light(
            NightLightCommand::Off,
            ControlResponse::Ok {
                message: None,
                data: None,
            },
        ),
        night_light(
            NightLightCommand::Set {
                temperature_k: Some(3400),
                mode: Some("auto-solar".to_owned()),
                start_minute: None,
                end_minute: None,
                latitude_deg: Some(37.7749),
                longitude_deg: Some(-122.4194),
                transition_mins: Some(20),
            },
            ControlResponse::ok_data(
                "Night Light enabled (3400K, mode: auto-solar)",
                serde_json::to_value(status_snap).expect("serialize set reply"),
            ),
        ),
        night_light(
            NightLightCommand::Set {
                temperature_k: Some(3600),
                mode: Some("schedule".to_owned()),
                start_minute: Some(21 * 60 + 15),
                end_minute: Some(6 * 60 + 30),
                latitude_deg: None,
                longitude_deg: None,
                transition_mins: None,
            },
            ControlResponse::ok("Night Light enabled (3600K, mode: schedule)"),
        ),
    ]
}

fn check_night_light_modes(socket: &Path) {
    assert_message(
        socket,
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
        "Night Light enabled (3400K, mode: auto-solar)",
    );
    assert_message(
        socket,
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
        "Night Light enabled (3600K, mode: schedule)",
    );
}

#[test]
fn mock_socket_night_light_round_trip_human_and_json() {
    let status_snap = night_light_snapshot();
    let status_reply = ControlResponse::ok_data(
        "night-light",
        serde_json::to_value(&status_snap).expect("serialize status"),
    );
    let (_dir, sock_path, server) =
        spawn_mock_server(night_light_requests(&status_snap, &status_reply));

    assert_contains(
        &sock_path,
        &["night-light", "status"],
        &[
            "State:       on (active)",
            "Temperature: 3400K (target: 3400K)",
            "Backend:     hardware CTM",
            "Yielded:     DP-2",
        ],
    );
    let parsed = json_response(
        &sock_path,
        &["night-light", "status", "--json"],
        "valid night-light status JSON",
    );
    assert_eq!(parsed, status_reply);
    assert_message(
        &sock_path,
        &["night-light", "on"],
        "Night Light enabled (4000K, mode: manual)",
    );
    assert_message(
        &sock_path,
        &["night-light", "toggle"],
        "Night Light disabled (mode: manual)",
    );
    assert_message(&sock_path, &["night-light", "off"], "Night Light disabled");
    check_night_light_modes(&sock_path);

    server.join().expect("server thread finished");
}

fn lock_requests(status: &ControlResponse) -> Vec<Exchange> {
    let lock = |action| ControlRequest::Lock { action };
    vec![
        (
            lock(LockAction::Lock),
            ControlResponse::ok("session lock requested"),
        ),
        (lock(LockAction::Status), status.clone()),
        (lock(LockAction::Status), status.clone()),
        (
            lock(LockAction::Wake),
            ControlResponse::ok("displays woken"),
        ),
    ]
}

fn dpms_requests(status: &ControlResponse) -> Vec<Exchange> {
    let dpms = |action, output| ControlRequest::Dpms { action, output };
    vec![
        (
            dpms(DpmsAction::Off, Some("DP-1".to_owned())),
            ControlResponse::ok("dpms off"),
        ),
        (dpms(DpmsAction::On, None), ControlResponse::ok("dpms on")),
        (
            dpms(DpmsAction::Toggle, None),
            ControlResponse::ok("dpms toggled"),
        ),
        (
            dpms(DpmsAction::Status, Some("DP-1".to_owned())),
            status.clone(),
        ),
        (
            dpms(DpmsAction::Status, Some("DP-1".to_owned())),
            status.clone(),
        ),
    ]
}

#[test]
fn mock_socket_lock_and_dpms_commands() {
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

    let mut expected = lock_requests(&lock_status_reply);
    expected.extend(dpms_requests(&dpms_status_reply));
    let (_dir, sock_path, server) = spawn_mock_server(expected);

    assert_message(&sock_path, &["lock"], "session lock requested");
    assert_contains(
        &sock_path,
        &["lock", "status"],
        &[
            "Locked:     yes (phase: locked, secure: yes)",
            "DPMS:       off",
        ],
    );
    let parsed = json_response(
        &sock_path,
        &["lock", "status", "--json"],
        "valid lock status JSON",
    );
    assert_eq!(parsed, lock_status_reply);
    assert_message(&sock_path, &["lock", "wake"], "displays woken");
    assert_message(&sock_path, &["dpms", "off", "--output", "DP-1"], "dpms off");
    assert_message(&sock_path, &["dpms", "on"], "dpms on");
    assert_message(&sock_path, &["dpms", "toggle"], "dpms toggled");
    assert_contains(
        &sock_path,
        &["dpms", "status", "--output", "DP-1"],
        &["DPMS:       off (output: DP-1)"],
    );
    let parsed = json_response(
        &sock_path,
        &["dpms", "status", "--output", "DP-1", "--json"],
        "valid dpms status JSON",
    );
    assert_eq!(parsed, dpms_status_reply);

    server.join().expect("server thread finished");
}

#[test]
fn mock_socket_input_commands_round_trip() {
    let input_snap = input::snapshot();
    let status_reply = ControlResponse::ok_data(
        "input-status",
        serde_json::to_value(&input_snap).expect("serialize input snapshot"),
    );
    let (_dir, sock_path, server) = spawn_mock_server(input::requests(&input_snap, &status_reply));
    assert_contains(
        &sock_path,
        &["input", "status"],
        &[
            "Keyboard:   English (US) [US] (index 0; layouts: US, DE)",
            "Cursor:     Adwaita (24px)",
            "event4   touchpad  SynPS/2 Synaptics TouchPad  0002:0007  -",
        ],
    );
    let parsed = json_response(
        &sock_path,
        &["input", "status", "--json"],
        "valid input status JSON",
    );
    assert_eq!(parsed, status_reply);
    assert_contains(
        &sock_path,
        &["input", "devices"],
        &[
            "SYSNAME  KIND      NAME                        VID:PID    OUTPUT",
            "event4   touchpad  SynPS/2 Synaptics TouchPad  0002:0007  -",
        ],
    );
    assert_message(
        &sock_path,
        &["input", "reload"],
        "Input configuration reloaded",
    );
    input::check_layout_changes(&sock_path);
    input::check_keyboard_and_touchpad(&sock_path);
    input::check_pointer_and_cursor(&sock_path);

    server.join().expect("server thread finished");
}

#[test]
fn mock_socket_sync_round_trip_human_and_json() {
    let (_dir, sock_path, server) = spawn_mock_server(sync::requests());
    assert_contains(
        &sock_path,
        &["sync", "status"],
        &["Tone:       darker", "kylver.kitty"],
    );
    let parsed = json_response(
        &sock_path,
        &["sync", "status", "--json"],
        "valid sync status JSON",
    );
    assert!(parsed.is_ok());

    assert_contains(
        &sock_path,
        &["sync", "preview", "kylver.kitty"],
        &["[kylver.kitty]", "+bg #111", "signal USR1 -> kitty"],
    );
    assert_contains(
        &sock_path,
        &["sync", "tone", "darker"],
        &["Global sync tone set to darker."],
    );
    assert_contains(
        &sock_path,
        &["sync", "set", "kylver.kitty", "opacity_override", "0.85"],
        &["Updated setting opacity_override for kylver.kitty."],
    );
    assert_message(
        &sock_path,
        &["sync", "revert", "kylver.kitty"],
        "Reverted kylver.kitty: status=ok, 2 restored/removed, 0 unchanged",
    );

    server.join().expect("server thread finished");
}

#[test]
fn mock_socket_layers_and_local_shell_round_trip() {
    let layers = json!([{
        "id": 3,
        "namespace": "waybar",
        "layer": "top",
        "output_name": "DP-1",
        "mapped": true,
        "x": 0,
        "y": 0,
        "width": 1920,
        "height": 32,
        "exclusive_zone": 32,
        "keyboard_interactivity": "none"
    }]);
    let reply = ControlResponse::ok_data("layers", json!({ "layer_surfaces": layers }));
    let (_dir, sock_path, server) = spawn_mock_server(vec![
        (ControlRequest::Layers, reply.clone()),
        (ControlRequest::Layers, reply.clone()),
    ]);

    assert_contains(
        &sock_path,
        &["layers"],
        &["NAMESPACE", "waybar", "top", "DP-1", "0,0 1920x32"],
    );
    let parsed = json_response(&sock_path, &["layers", "--json"], "valid layers JSON");
    assert_eq!(parsed, reply);
    server.join().expect("server thread finished");

    struct TestSystemd;
    impl SystemdClient for TestSystemd {
        fn is_user_systemd_active(&self) -> bool {
            false
        }
        fn is_enabled(&self, _unit: &str) -> Option<String> {
            Some("disabled".to_owned())
        }
        fn is_active(&self, _unit: &str) -> Option<String> {
            Some("inactive".to_owned())
        }
        fn disable_now(&self, _unit: &str) -> Result<(), String> {
            Ok(())
        }
        fn enable_now(&self, _unit: &str) -> Result<(), String> {
            Ok(())
        }
    }

    let root = TempDir::new().expect("tempdir");
    let cfg = root.path().join("config/kylver/kylver.toml");
    let env = ShellControlEnv {
        socket_path: root.path().join("offline.sock"),
        config_paths: vec![cfg.clone()],
        target_config_path: Some(cfg),
        no_shell_env: None,
        system_dbus_service_path: root.path().join("missing-system-dbus"),
        user_dbus_service_path: Some(root.path().join("user/org.kylver.Notifications.service")),
    };
    let systemd = TestSystemd;

    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        execute_shell_local(
            &ShellSubcommand::Disable,
            &env,
            &systemd,
            false,
            &mut out,
            &mut err
        ),
        Some(ExitCode::SUCCESS)
    );
    assert!(err.is_empty());
    assert!(
        String::from_utf8(out)
            .expect("utf8")
            .contains("kylver-shell disabled")
    );

    let mut status_out = Vec::new();
    let mut status_err = Vec::new();
    assert_eq!(
        execute_shell_local(
            &ShellSubcommand::Status,
            &env,
            &systemd,
            true,
            &mut status_out,
            &mut status_err
        ),
        Some(ExitCode::SUCCESS)
    );
    assert!(status_err.is_empty());
    let status_json: serde_json::Value =
        serde_json::from_slice(&status_out).expect("valid shell status json");
    assert_eq!(status_json["status"], "ok");
    assert_eq!(status_json["data"]["ownership_mode"], "disabled");
    assert_eq!(status_json["data"]["disable_reason"], "config");
    assert_eq!(status_json["data"]["connected"], false);

    let mut enable_out = Vec::new();
    let mut enable_err = Vec::new();
    assert_eq!(
        execute_shell_local(
            &ShellSubcommand::Enable,
            &env,
            &systemd,
            true,
            &mut enable_out,
            &mut enable_err
        ),
        Some(ExitCode::SUCCESS)
    );
    assert!(enable_err.is_empty());
    let enable_json: serde_json::Value =
        serde_json::from_slice(&enable_out).expect("valid shell enable json");
    assert_eq!(enable_json["status"], "ok");
    assert_eq!(enable_json["data"]["enabled"], true);
}
