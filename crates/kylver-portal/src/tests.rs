// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use clap::Parser;
use image::ImageFormat;

use super::{
    Cli, NameRequestPolicy, PORTAL_BUS_NAME, PORTAL_CAPTURE_IMAGE_FORMAT, PORTAL_DESKTOP_NAME,
    PORTAL_GLOBAL_SHORTCUTS_INTERFACE, PORTAL_INHIBIT_INTERFACE, PORTAL_INPUT_CAPTURE_INTERFACE,
    PORTAL_INTERFACES, PORTAL_OBJECT_PATH, PORTAL_REMOTE_DESKTOP_INTERFACE,
    PORTAL_SCREENCAST_INTERFACE, PORTAL_SCREENSHOT_INTERFACE, PORTAL_SETTINGS_INTERFACE,
    PORTAL_WALLPAPER_INTERFACE, compositor_ipc_socket_path, required_capture_protocols, run,
};

fn parse_ini_strict(content: &str) -> Result<BTreeMap<String, BTreeMap<String, String>>, String> {
    let mut sections: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut current_section: Option<String> = None;

    for (index, raw_line) in content.lines().enumerate() {
        let line_no = index + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if line.starts_with('[') {
            let section = parse_section_header(line, line_no)?;
            sections.entry(section.to_owned()).or_default();
            current_section = Some(section.to_owned());
            continue;
        }
        let Some(section) = current_section.as_deref() else {
            return Err(format!("line {line_no}: key-value pair before any section"));
        };
        let (key, value) = parse_key_value(line, line_no)?;
        let table = sections
            .get_mut(section)
            .ok_or_else(|| format!("line {line_no}: missing section `{section}`"))?;
        if table.insert(key.to_owned(), value.to_owned()).is_some() {
            return Err(format!(
                "line {line_no}: duplicate key `{key}` in section `[{section}]`"
            ));
        }
    }

    if sections.is_empty() {
        return Err("INI file contained no sections".to_owned());
    }
    Ok(sections)
}

fn parse_section_header(line: &str, line_no: usize) -> Result<&str, String> {
    if !line.ends_with(']') || line.len() <= 2 {
        return Err(format!("line {line_no}: malformed section header `{line}`"));
    }
    let section = line[1..line.len() - 1].trim();
    if section.is_empty() {
        return Err(format!("line {line_no}: empty section header"));
    }
    Ok(section)
}

fn parse_key_value(line: &str, line_no: usize) -> Result<(&str, &str), String> {
    let Some((key, value)) = line.split_once('=') else {
        return Err(format!(
            "line {line_no}: expected `Key=Value`, got `{line}`"
        ));
    };
    let key = key.trim();
    let value = value.trim();
    if key.is_empty() {
        return Err(format!("line {line_no}: empty key"));
    }
    if value.is_empty() {
        return Err(format!("line {line_no}: empty value for key `{key}`"));
    }
    Ok((key, value))
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("kylver-portal lives under <workspace>/crates/kylver-portal")
        .to_path_buf()
}

#[test]
fn cli_parses_defaults_and_flags() {
    let defaults = Cli::try_parse_from(["kylver-portal"]).expect("parse default flags");
    assert!(!defaults.replace);
    assert!(!defaults.offline);
    assert!(!defaults.verbose);

    let all_long = Cli::try_parse_from(["kylver-portal", "--replace", "--offline", "--verbose"])
        .expect("parse all long flags");
    assert!(all_long.replace);
    assert!(all_long.offline);
    assert!(all_long.verbose);

    let short_verbose = Cli::try_parse_from(["kylver-portal", "-v"]).expect("parse -v short flag");
    assert!(!short_verbose.replace);
    assert!(!short_verbose.offline);
    assert!(short_verbose.verbose);
}

#[test]
fn well_known_portal_constants_and_policies_match_xdg_spec() {
    assert_eq!(
        PORTAL_BUS_NAME,
        "org.freedesktop.impl.portal.desktop.kylver"
    );
    assert_eq!(PORTAL_OBJECT_PATH, "/org/freedesktop/portal/desktop");
    assert_eq!(PORTAL_DESKTOP_NAME, "kylver");
    assert_eq!(PORTAL_CAPTURE_IMAGE_FORMAT, ImageFormat::Png);
    assert_eq!(
        PORTAL_INTERFACES,
        &[
            PORTAL_SETTINGS_INTERFACE,
            PORTAL_SCREENCAST_INTERFACE,
            PORTAL_SCREENSHOT_INTERFACE,
            PORTAL_GLOBAL_SHORTCUTS_INTERFACE,
            PORTAL_INHIBIT_INTERFACE,
            PORTAL_WALLPAPER_INTERFACE,
            PORTAL_REMOTE_DESKTOP_INTERFACE,
            PORTAL_INPUT_CAPTURE_INTERFACE,
        ]
    );
    assert_eq!(
        required_capture_protocols(),
        [
            "ext_image_copy_capture_manager_v1",
            "ext_output_image_capture_source_manager_v1",
            "ext_foreign_toplevel_image_capture_source_manager_v1",
            "ext_foreign_toplevel_list_v1",
        ]
    );
    assert!(!compositor_ipc_socket_path().as_os_str().is_empty());

    let default_policy = NameRequestPolicy::for_cli(false);
    assert_eq!(
        default_policy,
        NameRequestPolicy {
            allow_replacement: true,
            replace_existing: false,
            do_not_queue: true,
        }
    );
    let default_flags = default_policy.flags();
    assert!(default_flags.contains(zbus::fdo::RequestNameFlags::AllowReplacement));
    assert!(!default_flags.contains(zbus::fdo::RequestNameFlags::ReplaceExisting));
    assert!(default_flags.contains(zbus::fdo::RequestNameFlags::DoNotQueue));

    let replace_policy = NameRequestPolicy::for_cli(true);
    assert_eq!(
        replace_policy,
        NameRequestPolicy {
            allow_replacement: true,
            replace_existing: true,
            do_not_queue: true,
        }
    );
    let replace_flags = replace_policy.flags();
    assert!(replace_flags.contains(zbus::fdo::RequestNameFlags::AllowReplacement));
    assert!(replace_flags.contains(zbus::fdo::RequestNameFlags::ReplaceExisting));
    assert!(replace_flags.contains(zbus::fdo::RequestNameFlags::DoNotQueue));

    let empty_flags = NameRequestPolicy {
        allow_replacement: false,
        replace_existing: false,
        do_not_queue: false,
    }
    .flags();
    assert!(empty_flags.is_empty());
}

#[tokio::test]
async fn offline_mode_exits_cleanly_without_host_session_bus() {
    let cli = Cli {
        replace: false,
        offline: true,
        verbose: false,
    };
    run(&cli)
        .await
        .expect("offline mode must exit cleanly without D-Bus/Wayland/PipeWire");
}

#[test]
fn portal_config_and_activation_ini_files_are_valid_and_consistent() {
    let root = workspace_root();

    assert_portal_interfaces(&root);
    assert_portal_routing(&root);
    assert_dbus_activation(&root);
    assert_systemd_unit(&root);
}

fn assert_portal_interfaces(root: &Path) {
    let portal_raw =
        std::fs::read_to_string(root.join("data/kylver.portal")).expect("read kylver.portal");
    let portal_ini = parse_ini_strict(&portal_raw).expect("parse data/kylver.portal");
    let portal = portal_ini.get("portal").expect("[portal] section");
    assert_eq!(
        portal.get("DBusName").map(String::as_str),
        Some(PORTAL_BUS_NAME)
    );
    assert_eq!(portal.get("UseIn").map(String::as_str), Some("kylver;"));
    let declared_interfaces: Vec<&str> = portal
        .get("Interfaces")
        .expect("Interfaces key")
        .split(';')
        .filter(|entry| !entry.is_empty())
        .collect();
    assert_eq!(declared_interfaces, PORTAL_INTERFACES);
}

fn assert_portal_routing(root: &Path) {
    let conf_raw = std::fs::read_to_string(root.join("data/kylver-portals.conf"))
        .expect("read kylver-portals.conf");
    let conf_ini = parse_ini_strict(&conf_raw).expect("parse data/kylver-portals.conf");
    let preferred = conf_ini.get("preferred").expect("[preferred] section");
    assert_eq!(preferred.get("default").map(String::as_str), Some("gtk"));
    for iface in PORTAL_INTERFACES {
        assert_eq!(
            preferred.get(*iface).map(String::as_str),
            Some(PORTAL_DESKTOP_NAME),
            "expected {iface} to route to {PORTAL_DESKTOP_NAME}"
        );
    }
    for delegated in [
        "org.freedesktop.impl.portal.FileChooser",
        "org.freedesktop.impl.portal.OpenURI",
        "org.freedesktop.impl.portal.Access",
        "org.freedesktop.impl.portal.Background",
        "org.freedesktop.impl.portal.Notification",
    ] {
        assert_eq!(
            preferred.get(delegated).map(String::as_str),
            Some("gtk"),
            "expected {delegated} to delegate to gtk"
        );
    }
}

fn assert_dbus_activation(root: &Path) {
    let dbus_raw = std::fs::read_to_string(
        root.join("data/org.freedesktop.impl.portal.desktop.kylver.service"),
    )
    .expect("read D-Bus service file");
    let dbus_ini = parse_ini_strict(&dbus_raw).expect("parse D-Bus portal activation service");
    let dbus_svc = dbus_ini
        .get("D-BUS Service")
        .expect("[D-BUS Service] section");
    assert_eq!(
        dbus_svc.get("Name").map(String::as_str),
        Some(PORTAL_BUS_NAME)
    );
    assert_eq!(
        dbus_svc.get("Exec").map(String::as_str),
        Some("/usr/bin/kylver-portal")
    );
    assert_eq!(
        dbus_svc.get("SystemdService").map(String::as_str),
        Some("xdg-desktop-portal-kylver.service")
    );
}

fn assert_systemd_unit(root: &Path) {
    let systemd_raw =
        std::fs::read_to_string(root.join("systemd/xdg-desktop-portal-kylver.service"))
            .expect("read systemd user unit");
    let mut envs = Vec::new();
    let mut non_env_lines = Vec::new();
    let mut in_service = false;
    for line in systemd_raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_service = trimmed == "[Service]";
        }
        if in_service && let Some(val) = trimmed.strip_prefix("Environment=") {
            envs.push(val.to_owned());
        } else {
            non_env_lines.push(line);
        }
    }
    assert!(
        envs.iter().any(|v| v == "MALLOC_ARENA_MAX=2"),
        "xdg-desktop-portal-kylver.service must set MALLOC_ARENA_MAX=2"
    );
    assert!(
        envs.iter().any(|v| v == "MALLOC_MMAP_THRESHOLD_=131072"),
        "xdg-desktop-portal-kylver.service must set MALLOC_MMAP_THRESHOLD_=131072"
    );
    let systemd_ini = parse_ini_strict(&non_env_lines.join("\n"))
        .expect("parse xdg-desktop-portal-kylver.service");
    let unit = systemd_ini.get("Unit").expect("[Unit] section");
    assert_eq!(
        unit.get("PartOf").map(String::as_str),
        Some("kylver.service graphical-session.target")
    );
    assert_eq!(
        unit.get("BindsTo").map(String::as_str),
        Some("kylver.service")
    );
    assert_eq!(
        unit.get("After").map(String::as_str),
        Some("graphical-session.target kylver.service pipewire.service")
    );
    assert_eq!(
        unit.get("ConditionEnvironment").map(String::as_str),
        Some("WAYLAND_DISPLAY")
    );
    let service = systemd_ini.get("Service").expect("[Service] section");
    assert_eq!(service.get("Type").map(String::as_str), Some("dbus"));
    assert_eq!(
        service.get("BusName").map(String::as_str),
        Some(PORTAL_BUS_NAME)
    );
    assert_eq!(
        service.get("ExecStart").map(String::as_str),
        Some("/usr/bin/kylver-portal")
    );
    assert_eq!(
        service.get("Restart").map(String::as_str),
        Some("on-failure")
    );
    assert_eq!(service.get("RestartSec").map(String::as_str), Some("1"));
    assert_eq!(
        service.get("TimeoutStopSec").map(String::as_str),
        Some("5s")
    );
    assert_eq!(
        service.get("Slice").map(String::as_str),
        Some("session.slice")
    );
}
