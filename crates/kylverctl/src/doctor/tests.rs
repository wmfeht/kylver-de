// SPDX-License-Identifier: MIT

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::thread;

use kylver_protocol::ipc::{
    CompositorSnapshot, ControlRequest, ControlResponse, OutputSummary, PanelSummary,
    WorkspaceSnapshot, bind_listener, read_request, write_response,
};
use tempfile::TempDir;

use super::binaries::{OPTIONAL_BINARIES, REQUIRED_BINARIES};
use super::*;

fn create_executable(dir: &Path, name: &str) {
    let path = dir.join(name);
    fs::write(&path, "#!/bin/sh\nexit 0\n").expect("write mock binary");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod +x mock binary");
}

fn healthy_snapshot() -> CompositorSnapshot {
    CompositorSnapshot {
        wayland_display: "wayland-1".to_owned(),
        xwayland_display: Some(":0".to_owned()),
        available_layouts: vec!["master".to_owned(), "dwindle".to_owned()],
        focused_window_id: None,
        shell_connected: true,
        theme_name: "kylver-dark".to_owned(),
        roundness_percent: 100,
        windows: Vec::new(),
        outputs: vec![OutputSummary {
            name: "DP-1".to_owned(),
            width: 2560,
            height: 1440,
            refresh_mhz: 144_000,
            scale_120: 120,
            focused: true,
            active_workspace: 1,
            active_layout: "master".to_owned(),
            workspaces: vec![WorkspaceSnapshot {
                id: 1,
                name: "1".to_owned(),
                layout_id: "master".to_owned(),
                window_count: 0,
                active: true,
                urgent: false,
            }],
            ..OutputSummary::default()
        }],
        panels: vec![PanelSummary {
            panel_id: "bar:DP-1".to_owned(),
            role: "bar".to_owned(),
            layer: "bar".to_owned(),
            output_name: Some("DP-1".to_owned()),
            visible: true,
            width: 2560,
            height: 30,
        }],
        shell_ownership_mode: Some("external-systemd".to_owned()),
        shell_supervisor_state: Some("external".to_owned()),
        shell_restart_count: Some(0),
        ..CompositorSnapshot::default()
    }
}

fn spawn_status_server(sock_path: &Path, response: ControlResponse) -> thread::JoinHandle<()> {
    let listener = bind_listener(sock_path).expect("bind mock doctor socket");
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept doctor probe");
        let req = read_request(&stream).expect("read status request");
        assert_eq!(req, ControlRequest::Status);
        write_response(&mut stream, &response).expect("write status response");
    })
}

fn install_binaries(base: &Path) -> PathBuf {
    let bin_dir = base.join("bin");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");
    for &bin in REQUIRED_BINARIES.iter().chain(OPTIONAL_BINARIES.iter()) {
        create_executable(&bin_dir, bin);
    }
    bin_dir
}

fn create_runtime_dir(base: &Path) -> PathBuf {
    let runtime_dir = base.join("run-user-1000");
    fs::create_dir_all(&runtime_dir).expect("mkdir runtime_dir");
    fs::set_permissions(&runtime_dir, fs::Permissions::from_mode(0o700))
        .expect("chmod 0700 runtime_dir");

    runtime_dir
}

fn create_drm_devices(base: &Path) -> PathBuf {
    let dri_dir = base.join("dev-dri");
    fs::create_dir_all(&dri_dir).expect("mkdir dri_dir");
    fs::write(dri_dir.join("card0"), b"").expect("create card0");
    fs::write(dri_dir.join("renderD128"), b"").expect("create renderD128");
    dri_dir
}

fn install_vulkan_icd(base: &Path) -> PathBuf {
    let icd_dir = base.join("vulkan-icd");
    fs::create_dir_all(&icd_dir).expect("mkdir icd_dir");
    fs::write(
        icd_dir.join("radeon_icd.x86_64.json"),
        r#"{"file_format_version":"1.0.0","ICD":{"library_path":"/usr/lib/libvulkan_radeon.so"}}"#,
    )
    .expect("write mock vulkan icd");
    icd_dir
}

fn install_assets(data_share: &Path) {
    let kylver_share = data_share.join("kylver");
    fs::create_dir_all(kylver_share.join("extensions/kylver.clock")).expect("mkdir extensions");
    fs::create_dir_all(kylver_share.join("layouts/master")).expect("mkdir layouts/master");
    fs::create_dir_all(kylver_share.join("decorations/default"))
        .expect("mkdir decorations/default");
    fs::create_dir_all(kylver_share.join("workflows/keybinds")).expect("mkdir workflows/keybinds");
    fs::create_dir_all(kylver_share.join("types")).expect("mkdir types");
    fs::write(
        kylver_share.join("types/kylver-shell.d.luau"),
        "-- type defs\n",
    )
    .expect("write types");
}

fn install_wayland_session(data_share: &Path) -> PathBuf {
    let wayland_sessions = data_share.join("wayland-sessions");
    fs::create_dir_all(&wayland_sessions).expect("mkdir wayland-sessions");
    fs::write(
        wayland_sessions.join("kylver.desktop"),
        "[Desktop Entry]\nName=Kylver\nExec=kylver --session\nType=Application\n",
    )
    .expect("write kylver.desktop");
    wayland_sessions
}

fn write_user_config(config_home: &Path) {
    let kylver_config = config_home.join("kylver");
    fs::create_dir_all(&kylver_config).expect("mkdir kylver_config");
    fs::write(
        kylver_config.join("theme.toml"),
        "preset = \"tokyo-night\"\nroundness = 1.0\n",
    )
    .expect("write valid theme.toml");
    fs::write(kylver_config.join("shell.toml"), "[bar]\nheight = 30\n")
        .expect("write readable shell.toml");
}

fn install_systemd_units(config_home: &Path) -> PathBuf {
    let systemd_user_dir = config_home.join("systemd/user");
    fs::create_dir_all(&systemd_user_dir).expect("mkdir systemd/user");
    fs::write(
        systemd_user_dir.join("kylver-session.target"),
        "[Unit]\nDescription=Kylver Wayland Desktop Session\n",
    )
    .expect("write kylver-session.target");
    fs::write(
        systemd_user_dir.join("kylver.service"),
        "[Unit]\nDescription=Kylver\n\n[Service]\nType=notify\nExecStart=/usr/bin/kylver --external-shell\n",
    )
    .expect("write kylver.service");
    fs::write(
        systemd_user_dir.join("kylver-shell.service"),
        "[Unit]\nDescription=Kylver Shell\nConflicts=mako.service dunst.service swaync.service\n\n[Service]\nType=notify\nExecStart=/usr/bin/kylver-shell\nEnvironment=MALLOC_ARENA_MAX=2\n",
    )
    .expect("write kylver-shell.service");
    systemd_user_dir
}

fn install_dbus_service(data_home: &Path) -> PathBuf {
    let dbus_dir = data_home.join("dbus-1/services");
    fs::create_dir_all(&dbus_dir).expect("mkdir dbus-1/services");
    fs::write(
        dbus_dir.join("org.kylver.Notifications.service"),
        "[D-BUS Service]\nName=org.freedesktop.Notifications\nExec=/usr/bin/kylver-shell\n",
    )
    .expect("write notifications dbus service");
    dbus_dir
}

fn build_healthy_fixture() -> (TempDir, DoctorContext) {
    let root = TempDir::new().expect("create doctor tempdir");
    let base = root.path();
    let bin_dir = install_binaries(base);
    let runtime_dir = create_runtime_dir(base);
    let socket_path = runtime_dir.join("kylver-wayland-1.sock");
    let dri_dir = create_drm_devices(base);
    let icd_dir = install_vulkan_icd(base);
    let seats_dir = base.join("run-systemd-seats");
    fs::create_dir_all(&seats_dir).expect("mkdir seats_dir");
    let seatd_sock = base.join("run-seatd.sock");

    let data_share = base.join("share");
    install_assets(&data_share);
    let wayland_sessions = install_wayland_session(&data_share);
    let config_home = base.join("config");
    write_user_config(&config_home);
    let systemd_user_dir = install_systemd_units(&config_home);
    let data_home = base.join("local-share");
    let dbus_dir = install_dbus_service(&data_home);

    let xdg_env = XdgEnv {
        home: Some(base.to_path_buf()),
        xdg_config_home: Some(config_home),
        xdg_data_home: Some(data_home),
        xdg_data_dirs: Some(data_share.to_string_lossy().into_owned()),
        ..XdgEnv::default()
    };

    let ctx = DoctorContext {
        broker_path: None,
        path_dirs: vec![bin_dir],
        xdg_runtime_dir: Some(runtime_dir),
        wayland_display: Some("wayland-1".to_owned()),
        display: Some(":0".to_owned()),
        kylver_socket_env: Some(socket_path.clone()),
        socket_path,
        xdg_current_desktop: Some("kylver".to_owned()),
        xdg_session_type: Some("wayland".to_owned()),
        dbus_session_bus_address: Some("unix:path=/run/user/1000/bus".to_owned()),
        dri_dir,
        sys_dir: base.join("sys"),
        vulkan_icd_dirs: vec![icd_dir],
        vk_icd_filenames: None,
        systemd_seats_dir: seats_dir,
        seatd_socket_path: seatd_sock,
        libseat_backend: None,
        xdg_env,
        wayland_sessions_dirs: vec![wayland_sessions],
        systemd_user_dirs: vec![systemd_user_dir],
        dbus_service_dirs: vec![dbus_dir],
        shell_process_config: ShellProcessConfig::default(),
        lock_process_config: LockProcessConfig::default(),
        include_dev_tree: false,
    };

    (root, ctx)
}

fn find_check<'a>(report: &'a DoctorReport, id: &str) -> &'a DoctorCheck {
    report
        .checks
        .iter()
        .find(|check| check.id == id)
        .unwrap_or_else(|| panic!("expected check `{id}` in report"))
}

#[test]
fn healthy_live_session_passes_all_six_groups_and_serializes_json_schema() {
    let (_root, ctx) = build_healthy_fixture();
    let reply = ControlResponse::ok_data(
        "status",
        serde_json::to_value(healthy_snapshot()).expect("serialize snapshot"),
    );
    let server = spawn_status_server(&ctx.socket_path, reply);

    let report = run_doctor(&ctx);
    server.join().expect("mock status server joined");

    assert_eq!(report.overall, CheckStatus::Pass, "{:#?}", report.checks);
    assert_eq!(report.exit_code(false), ExitCode::SUCCESS);
    assert_eq!(report.exit_code(true), ExitCode::SUCCESS);

    // Verify all 6 categories are represented.
    for category in [
        "binaries",
        "runtime_env",
        "compositor_ipc",
        "hardware_seat",
        "assets_config",
        "systemd_dbus",
    ] {
        assert!(
            report.checks.iter().any(|c| c.category == category),
            "missing category `{category}`"
        );
    }

    // Verify JSON schema conforms to the specification.
    let json_text = report.to_json_pretty().expect("serialize report json");
    let parsed: Value = serde_json::from_str(&json_text).expect("valid JSON");
    assert_eq!(parsed["overall"], "pass");
    let checks = parsed["checks"].as_array().expect("checks array");
    assert_eq!(checks.len(), report.checks.len());
    for item in checks {
        assert!(item["id"].is_string());
        assert!(item["category"].is_string());
        assert_eq!(item["status"], "pass");
        assert!(item["summary"].is_string());
        // remediation is None for Pass checks and must be omitted.
        assert!(item.get("remediation").is_none());
    }
}

#[test]
fn offline_compositor_warns_gracefully_and_strict_mode_controls_exit_code() {
    let (_root, mut ctx) = build_healthy_fixture();
    // Do not bind socket -> compositor is offline.
    ctx.xdg_current_desktop = Some("GNOME".to_owned());

    let report = run_doctor(&ctx);
    assert_eq!(report.overall, CheckStatus::Warn);
    assert_eq!(report.exit_code(false), ExitCode::SUCCESS);
    assert_eq!(report.exit_code(true), ExitCode::FAILURE);

    let ipc_check = find_check(&report, "compositor_ipc.status");
    assert_eq!(ipc_check.status, CheckStatus::Warn);
    assert!(ipc_check.summary.contains("offline"));

    // Offline session must NOT spuriously warn on XDG_CURRENT_DESKTOP.
    let env_check = find_check(&report, "runtime_env.session");
    assert_eq!(env_check.status, CheckStatus::Pass);
}

#[test]
fn insecure_xdg_runtime_dir_mode_0755_fails() {
    let (_root, ctx) = build_healthy_fixture();
    let runtime_dir = ctx
        .xdg_runtime_dir
        .as_deref()
        .expect("fixture has runtime dir");
    fs::set_permissions(runtime_dir, fs::Permissions::from_mode(0o755))
        .expect("chmod 0755 runtime dir");

    let report = run_doctor(&ctx);
    assert_eq!(report.overall, CheckStatus::Fail);
    assert_eq!(report.exit_code(false), ExitCode::FAILURE);
    assert_eq!(report.exit_code(true), ExitCode::FAILURE);

    let rt_check = find_check(&report, "runtime_env.xdg_runtime_dir");
    assert_eq!(rt_check.status, CheckStatus::Fail);
    assert!(rt_check.summary.contains("0755"));
    assert!(
        rt_check
            .remediation
            .as_deref()
            .is_some_and(|r| r.contains("chmod 0700"))
    );
}

#[test]
fn systemd_units_warn_on_missing_external_shell_malloc_arena_and_conflicts() {
    let (_root, ctx) = build_healthy_fixture();
    let systemd_dir = &ctx.systemd_user_dirs[0];

    // Overwrite kylver.service without `--external-shell` (only present in a comment!).
    fs::write(
        systemd_dir.join("kylver.service"),
        "[Unit]\nDescription=Kylver\n\n[Service]\n# ExecStart=/usr/bin/kylver --external-shell\nExecStart=/usr/bin/kylver\n",
    )
    .expect("write misconfigured kylver.service");

    // Overwrite kylver-shell.service missing both MALLOC_ARENA_MAX=2 and Conflicts=.
    fs::write(
        systemd_dir.join("kylver-shell.service"),
        "[Unit]\nDescription=Kylver Shell\n# Conflicts=mako.service\n\n[Service]\nExecStart=/usr/bin/kylver-shell\n# Environment=MALLOC_ARENA_MAX=2\n",
    )
    .expect("write misconfigured kylver-shell.service");

    let report = run_doctor(&ctx);

    let comp_check = find_check(&report, "systemd_dbus.compositor_service");
    assert_eq!(comp_check.status, CheckStatus::Warn);
    assert!(comp_check.summary.contains("--external-shell"));

    let shell_check = find_check(&report, "systemd_dbus.shell_service");
    assert_eq!(shell_check.status, CheckStatus::Warn);
    assert!(shell_check.summary.contains("MALLOC_ARENA_MAX=2"));
    assert!(shell_check.summary.contains("Conflicts="));
}

#[test]
fn live_session_flags_circuit_open_disconnected_shell_and_wrong_desktop() {
    let (_root, mut ctx) = build_healthy_fixture();
    ctx.xdg_current_desktop = Some("sway".to_owned());

    let mut snap = healthy_snapshot();
    snap.shell_connected = false;
    snap.shell_supervisor_state = Some("circuit-open".to_owned());
    snap.shell_ownership_mode = Some("compositor-owned".to_owned());
    snap.shell_restart_count = Some(5);

    let reply = ControlResponse::ok_data(
        "status",
        serde_json::to_value(snap).expect("serialize circuit-open snapshot"),
    );
    let server = spawn_status_server(&ctx.socket_path, reply);

    let report = run_doctor(&ctx);
    server.join().expect("mock status server joined");

    assert_eq!(report.overall, CheckStatus::Fail);
    let shell_check = find_check(&report, "compositor_ipc.shell");
    assert_eq!(shell_check.status, CheckStatus::Fail);
    assert!(shell_check.summary.contains("circuit breaker"));
    assert!(
        shell_check
            .remediation
            .as_deref()
            .is_some_and(|r| r.contains("kylverctl shell restart"))
    );

    let env_check = find_check(&report, "runtime_env.session");
    assert_eq!(env_check.status, CheckStatus::Warn);
    assert!(env_check.summary.contains("XDG_CURRENT_DESKTOP"));
}

#[test]
fn missing_binaries_invalid_theme_toml_and_missing_hardware_are_reported() {
    let (_root, mut ctx) = build_healthy_fixture();

    // Remove required `kylver-shell` and optional `ffmpeg`.
    fs::remove_file(ctx.path_dirs[0].join("kylver-shell")).expect("remove kylver-shell");
    fs::remove_file(ctx.path_dirs[0].join("ffmpeg")).expect("remove ffmpeg");

    // Break user theme.toml syntax.
    let theme_path = ctx
        .xdg_env
        .kylver_config_dir()
        .expect("config dir")
        .join("theme.toml");
    fs::write(&theme_path, "not valid = [toml\n").expect("write broken theme.toml");

    // Point DRM, Vulkan, and seat provider to empty/missing directories.
    let empty = ctx.path_dirs[0].parent().expect("parent").join("empty-hw");
    fs::create_dir_all(&empty).expect("mkdir empty-hw");
    ctx.dri_dir = empty.clone();
    ctx.vulkan_icd_dirs = vec![empty.clone()];
    ctx.systemd_seats_dir = empty.join("no-seats");
    ctx.seatd_socket_path = empty.join("no-seatd.sock");

    let report = run_doctor(&ctx);
    assert_eq!(report.overall, CheckStatus::Fail);

    let req_bins = find_check(&report, "binaries.required");
    assert_eq!(req_bins.status, CheckStatus::Fail);
    assert!(req_bins.summary.contains("kylver-shell"));

    let opt_bins = find_check(&report, "binaries.optional");
    assert_eq!(opt_bins.status, CheckStatus::Warn);
    assert!(opt_bins.summary.contains("ffmpeg"));

    let theme_check = find_check(&report, "assets_config.theme_toml");
    assert_eq!(theme_check.status, CheckStatus::Fail);

    let drm_check = find_check(&report, "hardware_seat.drm");
    assert_eq!(drm_check.status, CheckStatus::Warn);

    let vk_check = find_check(&report, "hardware_seat.vulkan_icd");
    assert_eq!(vk_check.status, CheckStatus::Warn);

    let seat_check = find_check(&report, "hardware_seat.seat_provider");
    assert_eq!(seat_check.status, CheckStatus::Warn);
}

#[test]
fn seatd_and_vk_icd_filenames_override_are_supported() {
    let (_root, mut ctx) = build_healthy_fixture();
    let base = ctx.path_dirs[0].parent().expect("parent");

    // Switch from systemd-logind to seatd.
    ctx.systemd_seats_dir = base.join("no-logind");
    fs::write(&ctx.seatd_socket_path, b"").expect("create mock seatd socket file");
    ctx.libseat_backend = Some("seatd".to_owned());

    // Move Vulkan ICD into explicit VK_ICD_FILENAMES and clear directory list.
    let icd_path = ctx.vulkan_icd_dirs[0].join("radeon_icd.x86_64.json");
    ctx.vk_icd_filenames = Some(icd_path.to_string_lossy().into_owned());
    ctx.vulkan_icd_dirs.clear();

    let report = run_doctor(&ctx);
    assert_eq!(
        find_check(&report, "hardware_seat.seat_provider").status,
        CheckStatus::Pass
    );
    assert_eq!(
        find_check(&report, "hardware_seat.vulkan_icd").status,
        CheckStatus::Pass
    );
}

#[test]
fn dangling_symlink_or_dir_at_seatd_socket_does_not_pass() {
    use std::os::unix::fs::symlink;

    let (_root, mut ctx) = build_healthy_fixture();
    let base = ctx.path_dirs[0].parent().expect("parent");
    ctx.systemd_seats_dir = base.join("no-logind");

    // Dangling symlink at seatd_socket_path must warn (not falsely pass).
    symlink(
        base.join("nonexistent-seatd-target"),
        &ctx.seatd_socket_path,
    )
    .expect("create dangling seatd symlink");
    let report_dangling = run_doctor(&ctx);
    let seat_dangling = find_check(&report_dangling, "hardware_seat.seat_provider");
    assert_eq!(seat_dangling.status, CheckStatus::Warn);

    // A directory at seatd_socket_path must also not pass as a seatd socket.
    fs::remove_file(&ctx.seatd_socket_path).expect("remove dangling symlink");
    fs::create_dir_all(&ctx.seatd_socket_path).expect("create dir at seatd path");
    let report_dir = run_doctor(&ctx);
    let seat_dir = find_check(&report_dir, "hardware_seat.seat_provider");
    assert_eq!(seat_dir.status, CheckStatus::Warn);
}

#[test]
fn theme_and_shell_toml_fail_on_dangling_symlinks_and_pass_on_valid_symlinks() {
    use std::os::unix::fs::symlink;

    let (_root, ctx) = build_healthy_fixture();
    let base = ctx.path_dirs[0].parent().expect("parent");
    let config_dir = ctx.xdg_env.kylver_config_dir().expect("config dir");
    let theme_path = config_dir.join("theme.toml");
    let shell_path = config_dir.join("shell.toml");

    // Replace both config files with dangling symlinks -> both must report Fail.
    fs::remove_file(&theme_path).expect("remove theme.toml");
    fs::remove_file(&shell_path).expect("remove shell.toml");
    symlink(base.join("missing-theme.toml"), &theme_path)
        .expect("create dangling theme.toml symlink");
    symlink(base.join("missing-shell.toml"), &shell_path)
        .expect("create dangling shell.toml symlink");

    let report_broken = run_doctor(&ctx);
    let theme_broken = find_check(&report_broken, "assets_config.theme_toml");
    assert_eq!(theme_broken.status, CheckStatus::Fail);
    assert!(theme_broken.detail.is_some());

    let shell_broken = find_check(&report_broken, "assets_config.shell_toml");
    assert_eq!(shell_broken.status, CheckStatus::Fail);
    assert!(shell_broken.detail.is_some());

    // Point both symlinks at valid target files -> both must Pass.
    let real_theme = base.join("dotfiles-theme.toml");
    let real_shell = base.join("dotfiles-shell.toml");
    fs::write(&real_theme, "preset = \"nord\"\nroundness = 1.0\n")
        .expect("write target theme.toml");
    fs::write(&real_shell, "[bar]\nheight = 32\n").expect("write target shell.toml");
    fs::remove_file(&theme_path).expect("remove broken theme symlink");
    fs::remove_file(&shell_path).expect("remove broken shell symlink");
    symlink(&real_theme, &theme_path).expect("create valid theme.toml symlink");
    symlink(&real_shell, &shell_path).expect("create valid shell.toml symlink");

    let report_valid = run_doctor(&ctx);
    assert_eq!(
        find_check(&report_valid, "assets_config.theme_toml").status,
        CheckStatus::Pass
    );
    assert_eq!(
        find_check(&report_valid, "assets_config.shell_toml").status,
        CheckStatus::Pass
    );
}

fn sample_live_diagnostic_report() -> kylver_protocol::ipc::DiagnosticReport {
    use kylver_protocol::ipc::{
        DiagnosticCheck, DiagnosticReport, DiagnosticRequirement, DiagnosticStatus,
    };
    DiagnosticReport::from_checks(
        vec![
            DiagnosticCheck {
                id: "audio.pipewire".to_owned(),
                category: "audio".to_owned(),
                name: "PipeWire".to_owned(),
                requirement: DiagnosticRequirement::Required,
                status: DiagnosticStatus::Ok,
                version: Some("1.2.0".to_owned()),
                summary: "PipeWire reachable".to_owned(),
                detail: None,
                remediation: None,
                duration_ms: 5,
            },
            DiagnosticCheck {
                id: "bluetooth.bluez".to_owned(),
                category: "bluetooth".to_owned(),
                name: "BlueZ".to_owned(),
                requirement: DiagnosticRequirement::Optional,
                status: DiagnosticStatus::Missing,
                version: None,
                summary: "BlueZ not running".to_owned(),
                detail: None,
                remediation: Some("Start BlueZ via your service manager.".to_owned()),
                duration_ms: 3,
            },
        ],
        8,
    )
}

fn spawn_mock_diagnostics_server(
    socket_path: &std::path::Path,
    report_json: serde_json::Value,
) -> std::thread::JoinHandle<()> {
    use kylver_protocol::ipc::{ControlRequest, ControlResponse, read_request, write_response};
    let listener = std::os::unix::net::UnixListener::bind(socket_path).expect("bind mock socket");
    std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().expect("accept");
            let req = read_request(&stream).expect("read request");
            let resp = match req {
                ControlRequest::Status => ControlResponse::ok_data(
                    "ok",
                    serde_json::json!({
                        "wayland_display": "wayland-1",
                        "outputs": [],
                        "windows": [],
                        "panels": [],
                        "shell_connected": true,
                        "shell_ownership_mode": "compositor-owned",
                        "shell_supervisor_state": "running",
                        "shell_restart_count": 0
                    }),
                ),
                ControlRequest::Diagnostics => ControlResponse::ok_data("ok", report_json.clone()),
                other => panic!("unexpected request: {other:?}"),
            };
            write_response(&mut stream, &resp).expect("write response");
        }
    })
}

#[test]
fn doctor_queries_live_diagnostics_and_maps_optional_vs_required_exit_codes() {
    use kylver_protocol::ipc::{
        DiagnosticCheck, DiagnosticReport, DiagnosticRequirement, DiagnosticStatus,
    };

    let tmp = TempDir::new().expect("tempdir");
    let socket_path = tmp.path().join("kylver.sock");
    let live_report = sample_live_diagnostic_report();
    let report_json = serde_json::to_value(&live_report).expect("serialize report");
    let server = spawn_mock_diagnostics_server(&socket_path, report_json);

    let (_fixture, mut ctx) = build_healthy_fixture();
    ctx.socket_path = socket_path;
    let report = run_doctor(&ctx);
    server.join().expect("server thread");

    assert_eq!(report.live_diagnostics, Some(live_report));
    assert_eq!(report.overall, CheckStatus::Warn);
    assert_eq!(report.exit_code(false), ExitCode::SUCCESS);
    assert_eq!(report.exit_code(true), ExitCode::FAILURE);

    let json = report.to_json_value();
    assert_eq!(
        json.get("diagnostics")
            .and_then(|v| v.get("outcome"))
            .and_then(|v| v.as_str()),
        Some("issues")
    );
    let human = crate::format::format_doctor_report(&report, false).expect("human format");
    assert!(human.contains("[dependencies]"), "{human}");
    assert!(human.contains("MISSING"), "{human}");

    let required_fail = DoctorReport::from_checks(Vec::new()).with_live_diagnostics(Some(
        DiagnosticReport::from_checks(
            vec![DiagnosticCheck {
                id: "audio.pipewire".to_owned(),
                category: "audio".to_owned(),
                name: "PipeWire".to_owned(),
                requirement: DiagnosticRequirement::Required,
                status: DiagnosticStatus::TimedOut,
                version: None,
                summary: "timed out".to_owned(),
                detail: None,
                remediation: None,
                duration_ms: 1800,
            }],
            1800,
        ),
    ));
    assert_eq!(required_fail.overall, CheckStatus::Fail);
    assert_eq!(required_fail.exit_code(false), ExitCode::FAILURE);
    assert_eq!(required_fail.exit_code(true), ExitCode::FAILURE);
}

#[test]
fn doctor_falls_back_to_offline_checks_when_socket_unavailable() {
    let (_fixture, ctx) = build_healthy_fixture();
    let report = run_doctor(&ctx);
    assert!(report.live_diagnostics.is_none());
    assert_eq!(
        find_check(&report, "compositor_ipc.status").status,
        CheckStatus::Warn
    );
}

#[test]
fn disabled_shell_passes_doctor_strict_with_shadowed_or_absent_files() {
    use std::os::unix::fs::symlink;

    use kylver_protocol::ipc::LayerSurfaceSummary;

    let (_root, mut ctx) = build_healthy_fixture();
    ctx.shell_process_config.enabled = false;
    ctx.lock_process_config.builtin_locker = false;

    fs::remove_file(ctx.path_dirs[0].join("kylver-shell")).expect("remove kylver-shell");
    fs::remove_file(ctx.systemd_user_dirs[0].join("kylver-shell.service"))
        .expect("remove kylver-shell.service");
    let dbus_path = ctx.dbus_service_dirs[0].join("org.kylver.Notifications.service");
    fs::remove_file(&dbus_path).expect("remove dbus service");
    symlink("/dev/null", &dbus_path).expect("shadow dbus service");

    let mut snap = healthy_snapshot();
    snap.shell_connected = false;
    snap.shell_ownership_mode = Some("disabled".to_owned());
    snap.shell_disable_reason = Some("config".to_owned());
    snap.shell_supervisor_state = Some("disabled".to_owned());
    snap.panels.clear();
    snap.layer_surfaces = vec![
        LayerSurfaceSummary {
            id: 1,
            namespace: "waybar".to_owned(),
            layer: "top".to_owned(),
            output_name: "DP-1".to_owned(),
            mapped: true,
            x: 0,
            y: 0,
            width: 2560,
            height: 32,
            exclusive_zone: 32,
            keyboard_interactivity: "none".to_owned(),
        },
        LayerSurfaceSummary {
            id: 2,
            namespace: "swaybg".to_owned(),
            layer: "background".to_owned(),
            output_name: "DP-1".to_owned(),
            mapped: false,
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
            exclusive_zone: -1,
            keyboard_interactivity: "none".to_owned(),
        },
    ];
    let reply = ControlResponse::ok_data(
        "status",
        serde_json::to_value(snap).expect("serialize snapshot"),
    );
    let server = spawn_status_server(&ctx.socket_path, reply);
    let report = run_doctor(&ctx);
    server.join().expect("server");

    assert_eq!(report.overall, CheckStatus::Pass, "{:#?}", report.checks);
    assert_eq!(report.exit_code(true), ExitCode::SUCCESS);

    let shell_ipc = find_check(&report, "compositor_ipc.shell");
    assert_eq!(shell_ipc.status, CheckStatus::Pass);
    assert_eq!(
        shell_ipc.summary,
        "kylver-shell is disabled (config); 1 wlr-layer-shell surface active"
    );
    assert!(
        shell_ipc
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("window stash cgroup freezing is withheld"))
    );

    let bins = find_check(&report, "binaries.required");
    assert_eq!(bins.status, CheckStatus::Pass);
    assert!(bins.summary.contains("optional"));

    assert_eq!(
        find_check(&report, "systemd_dbus.shell_service").status,
        CheckStatus::Pass
    );
    let dbus = find_check(&report, "systemd_dbus.notifications_dbus");
    assert_eq!(dbus.status, CheckStatus::Pass);
    assert!(dbus.summary.contains("/dev/null"));

    // Deleting the dbus file completely also passes when disabled.
    fs::remove_file(&dbus_path).expect("remove shadow");
    let offline_report = run_doctor(&ctx);
    assert_eq!(
        find_check(&offline_report, "systemd_dbus.notifications_dbus").status,
        CheckStatus::Pass
    );

    // Keeping builtin_locker = true still flags missing kylver-shell binary.
    ctx.lock_process_config.builtin_locker = true;
    let locker_report = run_doctor(&ctx);
    assert_eq!(
        find_check(&locker_report, "binaries.required").status,
        CheckStatus::Fail
    );
}

#[test]
fn enabled_shell_warns_when_notifications_dbus_is_shadowed_by_dev_null() {
    use std::os::unix::fs::symlink;

    let (_root, ctx) = build_healthy_fixture();
    let dbus_path = ctx.dbus_service_dirs[0].join("org.kylver.Notifications.service");
    fs::remove_file(&dbus_path).expect("remove dbus file");
    symlink("/dev/null", &dbus_path).expect("shadow dbus file");

    let report = run_doctor(&ctx);
    let dbus = find_check(&report, "systemd_dbus.notifications_dbus");
    assert_eq!(dbus.status, CheckStatus::Warn);
    assert!(dbus.summary.contains("/dev/null"));
}
