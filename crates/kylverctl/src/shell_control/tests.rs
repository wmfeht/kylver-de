// SPDX-License-Identifier: MIT

use std::cell::RefCell;
use std::os::unix::fs::symlink;
use std::thread;

use kylver_protocol::ipc::{
    CompositorSnapshot, ControlRequest, ControlResponse, LayerSurfaceSummary, PanelSummary,
    bind_listener, read_request, write_response,
};
use tempfile::TempDir;

use super::*;

#[derive(Default)]
struct FakeSystemd {
    active_bus: bool,
    enabled_state: Option<String>,
    active_state: Option<String>,
    calls: RefCell<Vec<String>>,
    fail_disable: Option<String>,
    fail_enable: Option<String>,
}

impl SystemdClient for FakeSystemd {
    fn is_user_systemd_active(&self) -> bool {
        self.active_bus
    }

    fn is_enabled(&self, unit: &str) -> Option<String> {
        self.calls.borrow_mut().push(format!("is-enabled:{unit}"));
        self.enabled_state.clone()
    }

    fn is_active(&self, unit: &str) -> Option<String> {
        self.calls.borrow_mut().push(format!("is-active:{unit}"));
        self.active_state.clone()
    }

    fn disable_now(&self, unit: &str) -> Result<(), String> {
        self.calls.borrow_mut().push(format!("disable-now:{unit}"));
        if let Some(ref err) = self.fail_disable {
            return Err(err.clone());
        }
        Ok(())
    }

    fn enable_now(&self, unit: &str) -> Result<(), String> {
        self.calls.borrow_mut().push(format!("enable-now:{unit}"));
        if let Some(ref err) = self.fail_enable {
            return Err(err.clone());
        }
        Ok(())
    }
}

fn fixture_env(root: &Path) -> ShellControlEnv {
    let config_dir = root.join("config/kylver");
    let shell_cfg = config_dir.join("shell.toml");
    let kylver_cfg = config_dir.join("kylver.toml");
    ShellControlEnv {
        socket_path: root.join("missing.sock"),
        config_paths: vec![shell_cfg, kylver_cfg.clone()],
        target_config_path: Some(kylver_cfg),
        no_shell_env: None,
        system_dbus_service_path: root
            .join("usr/share/dbus-1/services/org.kylver.Notifications.service"),
        user_dbus_service_path: Some(
            root.join("data/dbus-1/services/org.kylver.Notifications.service"),
        ),
    }
}

fn sample_layer(id: u64, namespace: &str, mapped: bool) -> LayerSurfaceSummary {
    LayerSurfaceSummary {
        id,
        namespace: namespace.to_owned(),
        layer: "top".to_owned(),
        output_name: "DP-1".to_owned(),
        mapped,
        x: 0,
        y: 0,
        width: 1920,
        height: 32,
        exclusive_zone: 32,
        keyboard_interactivity: "none".to_owned(),
    }
}

#[test]
fn toml_edit_preserves_comments_formatting_and_sibling_tables() {
    let created = set_shell_enabled_in_toml(None, false).expect("create new config");
    assert_eq!(created, "[shell]\nenabled = false\n");

    let original = "\
# user compositor config
[lock]
# external foreground locker
command = [\"hyprlock\"]

[shell]
# disable built-in shell
enabled = true # inline note
extra = \"keep\"

[overview]
show_top_chrome = false
";
    let disabled = set_shell_enabled_in_toml(Some(original), false).expect("disable");
    assert!(disabled.contains("# user compositor config\n"));
    assert!(disabled.contains("# external foreground locker\ncommand = [\"hyprlock\"]\n"));
    assert!(disabled.contains("# disable built-in shell\nenabled = false # inline note\n"));
    assert!(disabled.contains("extra = \"keep\"\n"));
    assert!(disabled.contains("show_top_chrome = false\n"));

    let reenabled = set_shell_enabled_in_toml(Some(&disabled), true).expect("re-enable");
    assert!(reenabled.contains("# disable built-in shell\nenabled = true # inline note\n"));

    let added_key = set_shell_enabled_in_toml(Some("[shell]\nfoo = 1\n"), false).expect("add key");
    assert!(added_key.contains("foo = 1\n"));
    assert!(added_key.contains("enabled = false\n"));
}

#[test]
fn toml_edit_rejects_invalid_toml_and_non_table_shell_section() {
    assert!(set_shell_enabled_in_toml(Some("[shell\nenabled = true"), false).is_err());
    assert!(set_shell_enabled_in_toml(Some("shell = \"invalid\"\n"), false).is_err());
}

#[test]
fn disable_and_enable_manage_dev_null_shadow_when_system_dbus_exists() {
    let root = TempDir::new().expect("tempdir");
    let env = fixture_env(root.path());
    fs::create_dir_all(env.system_dbus_service_path.parent().expect("parent")).expect("mkdir");
    fs::write(
        &env.system_dbus_service_path,
        "# managed-by: kylver\n[D-BUS Service]\nName=org.freedesktop.Notifications\n",
    )
    .expect("write system dbus file");
    let user_dbus = env.user_dbus_service_path.as_deref().expect("user dbus");

    let systemd = FakeSystemd {
        active_bus: true,
        enabled_state: Some("enabled".to_owned()),
        active_state: Some("active".to_owned()),
        ..FakeSystemd::default()
    };

    let disabled = set_shell_enabled(&env, &systemd, false).expect("disable");
    assert_eq!(disabled.dbus_action, DbusAction::Shadowed);
    assert_eq!(disabled.systemd_action, SystemdAction::DisabledNow);
    assert!(is_dev_null_symlink(user_dbus));
    let cfg_path = env.target_config_path.as_deref().expect("cfg path");
    assert!(
        !ShellProcessConfig::load_layered(std::slice::from_ref(&cfg_path.to_path_buf())).enabled
    );
    assert_eq!(
        *systemd.calls.borrow(),
        vec![
            "is-enabled:kylver-shell.service",
            "disable-now:kylver-shell.service"
        ]
    );

    let disabled_again = set_shell_enabled(&env, &systemd, false).expect("disable idempotent");
    assert_eq!(disabled_again.dbus_action, DbusAction::AlreadyShadowed);

    let enabled = set_shell_enabled(&env, &systemd, true).expect("enable");
    assert_eq!(enabled.dbus_action, DbusAction::RemovedShadow);
    assert_eq!(enabled.systemd_action, SystemdAction::EnabledNow);
    assert!(fs::symlink_metadata(user_dbus).is_err());
    assert!(
        ShellProcessConfig::load_layered(std::slice::from_ref(&cfg_path.to_path_buf())).enabled
    );
}

#[test]
fn disable_replaces_managed_file_with_shadow_and_removes_on_local_install() {
    let root = TempDir::new().expect("tempdir");
    let env = fixture_env(root.path());
    let user_dbus = env.user_dbus_service_path.as_deref().expect("user dbus");
    fs::create_dir_all(user_dbus.parent().expect("parent")).expect("mkdir");
    fs::write(
        user_dbus,
        "# managed-by: kylver\n[D-BUS Service]\nName=org.freedesktop.Notifications\n",
    )
    .expect("write managed user dbus");

    let systemd = FakeSystemd::default();
    let local_disable = set_shell_enabled(&env, &systemd, false).expect("local disable");
    assert_eq!(local_disable.dbus_action, DbusAction::Removed);
    assert_eq!(local_disable.systemd_action, SystemdAction::SkippedInactive);
    assert!(fs::symlink_metadata(user_dbus).is_err());

    let local_enable = set_shell_enabled(&env, &systemd, true).expect("local enable");
    assert_eq!(local_enable.dbus_action, DbusAction::NotPresent);
    assert!(
        local_enable
            .notes
            .iter()
            .any(|note| note.contains("install-local"))
    );

    fs::create_dir_all(env.system_dbus_service_path.parent().expect("parent")).expect("mkdir");
    fs::write(&env.system_dbus_service_path, "# managed-by: kylver\n").expect("write sys dbus");
    fs::write(user_dbus, "# managed-by: kylver\n").expect("write managed user dbus");

    let sys_disable = set_shell_enabled(&env, &systemd, false).expect("sys disable");
    assert_eq!(sys_disable.dbus_action, DbusAction::Shadowed);
    assert!(is_dev_null_symlink(user_dbus));
}

#[test]
fn disable_preserves_unmanaged_user_dbus_file() {
    let root = TempDir::new().expect("tempdir");
    let env = fixture_env(root.path());
    let user_dbus = env.user_dbus_service_path.as_deref().expect("user dbus");
    fs::create_dir_all(user_dbus.parent().expect("parent")).expect("mkdir");
    fs::write(user_dbus, "[D-BUS Service]\nName=custom\n").expect("write custom");

    let outcome = set_shell_enabled(&env, &FakeSystemd::default(), false).expect("disable");
    assert_eq!(outcome.dbus_action, DbusAction::LeftUnmanaged);
    assert!(user_dbus.is_file());
    assert!(outcome.notes.iter().any(|n| n.contains("unmanaged")));
}

#[test]
fn disable_handles_missing_unit_dangling_config_symlink_and_preserves_mode() {
    let root = TempDir::new().expect("tempdir");
    let env = fixture_env(root.path());
    let cfg_path = env.target_config_path.as_deref().expect("cfg path");
    fs::create_dir_all(cfg_path.parent().expect("parent")).expect("mkdir");
    fs::write(cfg_path, "[shell]\nenabled = true\n").expect("write cfg");
    fs::set_permissions(cfg_path, fs::Permissions::from_mode(0o600)).expect("chmod 600");

    let systemd = FakeSystemd {
        active_bus: true,
        enabled_state: Some("not-found".to_owned()),
        ..FakeSystemd::default()
    };
    let outcome = set_shell_enabled(&env, &systemd, false).expect("disable");
    assert_eq!(outcome.systemd_action, SystemdAction::UnitNotFound);
    assert_eq!(
        fs::metadata(cfg_path).expect("stat").permissions().mode() & 0o777,
        0o600
    );

    let broken_root = TempDir::new().expect("tempdir");
    let broken_env = fixture_env(broken_root.path());
    let broken_cfg = broken_env.target_config_path.as_deref().expect("cfg");
    fs::create_dir_all(broken_cfg.parent().expect("parent")).expect("mkdir");
    symlink(broken_root.path().join("does-not-exist.toml"), broken_cfg).expect("symlink");
    assert!(set_shell_enabled(&broken_env, &FakeSystemd::default(), false).is_err());

    let fail_systemd = FakeSystemd {
        active_bus: true,
        enabled_state: Some("enabled".to_owned()),
        fail_disable: Some("permission denied".to_owned()),
        ..FakeSystemd::default()
    };
    assert!(set_shell_enabled(&env, &fail_systemd, false).is_err());
}

#[test]
fn query_shell_status_prefers_shell_status_then_status_then_offline() {
    let root = TempDir::new().expect("tempdir");
    let mut env = fixture_env(root.path());
    fs::create_dir_all(env.config_paths[1].parent().expect("parent")).expect("mkdir");
    fs::write(&env.config_paths[1], "[shell]\nenabled = false\n").expect("write config");
    let systemd = FakeSystemd {
        enabled_state: Some("disabled".to_owned()),
        active_state: Some("inactive".to_owned()),
        ..FakeSystemd::default()
    };

    let offline = query_shell_status(&env, &systemd);
    assert_eq!(offline.source, "offline");
    assert_eq!(offline.config_enabled, Some(false));
    assert_eq!(offline.ownership_mode, "disabled");
    assert_eq!(offline.disable_reason.as_deref(), Some("config"));
    assert!(!offline.connected);
    assert_eq!(offline.systemd_enabled.as_deref(), Some("disabled"));
    assert_eq!(offline.systemd_active.as_deref(), Some("inactive"));

    env.no_shell_env = Some("1".to_owned());
    let env_override = query_shell_status(&env, &systemd);
    assert_eq!(env_override.disable_reason.as_deref(), Some("env_var"));

    let sock_status = root.path().join("fallback.sock");
    let listener = bind_listener(&sock_status).expect("bind");
    let server = thread::spawn(move || {
        for expected in [ControlRequest::ShellStatus, ControlRequest::Status] {
            let (mut stream, _) = listener.accept().expect("accept");
            assert_eq!(read_request(&stream).expect("req"), expected);
            let reply = match expected {
                ControlRequest::ShellStatus => ControlResponse::err("not implemented"),
                ControlRequest::Status => ControlResponse::ok_data(
                    "status",
                    serde_json::to_value(CompositorSnapshot {
                        shell_connected: false,
                        shell_ownership_mode: Some("disabled".to_owned()),
                        shell_disable_reason: Some("config".to_owned()),
                        shell_supervisor_state: Some("disabled".to_owned()),
                        shell_restart_count: Some(0),
                        panels: vec![PanelSummary {
                            panel_id: "bar:DP-1".to_owned(),
                            role: "bar".to_owned(),
                            layer: "bar".to_owned(),
                            output_name: Some("DP-1".to_owned()),
                            visible: false,
                            width: 1920,
                            height: 32,
                        }],
                        layer_surfaces: vec![
                            sample_layer(1, "waybar", true),
                            sample_layer(2, "launcher", false),
                        ],
                        ..CompositorSnapshot::default()
                    })
                    .expect("encode snapshot"),
                ),
                other => panic!("unexpected {other:?}"),
            };
            write_response(&mut stream, &reply).expect("reply");
        }
    });
    env.socket_path = sock_status;
    let fallback_live = query_shell_status(&env, &systemd);
    server.join().expect("server");
    assert_eq!(fallback_live.source, "compositor");
    assert_eq!(fallback_live.ownership_mode, "disabled");
    assert_eq!(fallback_live.disable_reason.as_deref(), Some("config"));
    assert_eq!(fallback_live.panel_count, 1);
    assert_eq!(fallback_live.layer_surface_count, 1);

    let sock_direct = root.path().join("direct.sock");
    let direct_listener = bind_listener(&sock_direct).expect("bind direct");
    let direct_server = thread::spawn(move || {
        let (mut stream, _) = direct_listener.accept().expect("accept");
        assert_eq!(
            read_request(&stream).expect("req"),
            ControlRequest::ShellStatus
        );
        let reply = ControlResponse::ok_data(
            "shell status",
            serde_json::json!({
                "ownership_mode": "compositor-owned",
                "connected": true,
                "supervisor_state": "running",
                "restart_count": 2,
                "panel_count": 3,
                "layer_surface_count": 4
            }),
        );
        write_response(&mut stream, &reply).expect("reply");
    });
    env.socket_path = sock_direct;
    let direct_live = query_shell_status(&env, &systemd);
    direct_server.join().expect("direct server");
    assert_eq!(direct_live.ownership_mode, "compositor-owned");
    assert!(direct_live.connected);
    assert_eq!(direct_live.supervisor_state.as_deref(), Some("running"));
    assert_eq!(direct_live.restart_count, Some(2));
    assert_eq!(direct_live.panel_count, 3);
    assert_eq!(direct_live.layer_surface_count, 4);
}
