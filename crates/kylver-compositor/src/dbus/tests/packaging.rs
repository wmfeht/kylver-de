// SPDX-License-Identifier: MIT

use std::{collections::HashMap, fs, path::Path};
type Sections = HashMap<String, Vec<(String, String)>>;
fn parse_ini_sections(raw: &str) -> Sections {
    let mut sections: Sections = HashMap::new();
    let mut current_section: Option<String> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(['#', ';']) {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let name = trimmed[1..trimmed.len() - 1].trim().to_owned();
            sections.entry(name.clone()).or_default();
            current_section = Some(name);
        } else if let Some((k, v)) = trimmed.split_once('=') {
            let section = current_section
                .as_ref()
                .expect("key=value entry must appear inside an INI section");
            sections
                .entry(section.clone())
                .or_default()
                .push((k.trim().to_owned(), v.trim().to_owned()));
        }
    }
    sections
}

fn ini_values<'a>(sections: &'a Sections, section: &str, key: &str) -> Vec<&'a str> {
    sections
        .get(section)
        .map(|entries| {
            entries
                .iter()
                .filter(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
                .collect()
        })
        .unwrap_or_default()
}
const PORTAL_BUS_NAME: &str = "org.freedesktop.impl.portal.desktop.kylver";
const PORTAL_INTERFACES: [&str; 8] = [
    "org.freedesktop.impl.portal.Settings",
    "org.freedesktop.impl.portal.ScreenCast",
    "org.freedesktop.impl.portal.Screenshot",
    "org.freedesktop.impl.portal.GlobalShortcuts",
    "org.freedesktop.impl.portal.Inhibit",
    "org.freedesktop.impl.portal.Wallpaper",
    "org.freedesktop.impl.portal.RemoteDesktop",
    "org.freedesktop.impl.portal.InputCapture",
];
fn assert_entries(file: &Sections, section: &str, expected: &[(&str, &str)]) {
    for &(key, value) in expected {
        assert_eq!(
            ini_values(file, section, key),
            vec![value],
            "{section}.{key}"
        );
    }
}

pub(super) fn session_target(repo_root: &Path) {
    let target_raw = fs::read_to_string(repo_root.join("systemd/kylver-session.target"))
        .expect("read systemd/kylver-session.target");
    let target = parse_ini_sections(&target_raw);
    assert!(target.contains_key("Unit"));
    assert!(
        ini_values(&target, "Unit", "BindsTo").iter().any(|v| v
            .split_whitespace()
            .any(|tok| tok == "graphical-session.target")),
        "kylver-session.target must have BindsTo=graphical-session.target"
    );
    let target_wants: Vec<&str> = ini_values(&target, "Unit", "Wants")
        .into_iter()
        .flat_map(str::split_whitespace)
        .collect();
    for dependency in [
        "kylver.service",
        "xdg-desktop-portal-kylver.service",
        "xdg-desktop-autostart.target",
    ] {
        assert!(
            target_wants.contains(&dependency),
            "kylver-session.target must Want {dependency}"
        );
    }
    assert!(
        !target_wants.contains(&"kylver-shell.service"),
        "kylver-session.target must not statically Want kylver-shell.service"
    );
    assert!(
        ini_values(&target, "Unit", "Before").iter().any(|v| v
            .split_whitespace()
            .any(|tok| tok == "xdg-desktop-autostart.target")),
        "kylver-session.target must declare Before=xdg-desktop-autostart.target"
    );
}

fn assert_unit_list_contains(file: &Sections, key: &str, expected: &[&str], label: &str) {
    let values: Vec<&str> = ini_values(file, "Unit", key)
        .into_iter()
        .flat_map(str::split_whitespace)
        .collect();
    for item in expected {
        assert!(values.contains(item), "{label} must declare {key}={item}");
    }
}

fn assert_malloc_env(file: &Sections, label: &str) {
    let envs = ini_values(file, "Service", "Environment");
    assert!(
        envs.contains(&"MALLOC_ARENA_MAX=2"),
        "{label} must set MALLOC_ARENA_MAX=2"
    );
    assert!(
        envs.contains(&"MALLOC_MMAP_THRESHOLD_=131072"),
        "{label} must set MALLOC_MMAP_THRESHOLD_=131072"
    );
}

fn assert_broker_service(repo_root: &Path) {
    let broker_raw = fs::read_to_string(repo_root.join("systemd/kylver-broker.service"))
        .expect("read systemd/kylver-broker.service");
    let broker = parse_ini_sections(&broker_raw);
    assert_eq!(
        ini_values(&broker, "Unit", "PartOf"),
        vec!["kylver.service kylver-session.target"]
    );
    assert_unit_list_contains(
        &broker,
        "BindsTo",
        &["kylver.service"],
        "kylver-broker.service",
    );
    assert_eq!(ini_values(&broker, "Service", "TimeoutStopSec"), vec!["5s"]);
}

pub(super) fn compositor_service(repo_root: &Path) {
    let compositor_raw = fs::read_to_string(repo_root.join("systemd/kylver.service"))
        .expect("read systemd/kylver.service");
    let compositor = parse_ini_sections(&compositor_raw);
    assert!(compositor.contains_key("Unit"));
    assert!(compositor.contains_key("Service"));
    assert_eq!(
        ini_values(&compositor, "Unit", "PartOf"),
        vec!["graphical-session.target"]
    );
    assert_unit_list_contains(
        &compositor,
        "Wants",
        &["kylver-broker.service", "xdg-desktop-portal-kylver.service"],
        "kylver.service",
    );
    let compositor_wants: Vec<&str> = ini_values(&compositor, "Unit", "Wants")
        .into_iter()
        .flat_map(str::split_whitespace)
        .collect();
    assert!(
        !compositor_wants.contains(&"kylver-shell.service"),
        "kylver.service must not statically Want kylver-shell.service"
    );
    assert_entries(
        &compositor,
        "Service",
        &[
            ("Type", "notify"),
            ("ExecStart", "/usr/bin/kylver --external-shell"),
        ],
    );
    assert!(
        ini_values(&compositor, "Service", "ExecStopPost")
            .iter()
            .any(|v| {
                v.contains("unset-environment")
                    && v.contains("WAYLAND_DISPLAY")
                    && v.contains("KYLVER_NO_SHELL")
            }),
        "kylver.service must unset session environment variables including KYLVER_NO_SHELL in ExecStopPost"
    );
    assert_entries(
        &compositor,
        "Service",
        &[
            ("Restart", "on-failure"),
            ("RestartSec", "1s"),
            ("LimitNOFILE", "1024:524288"),
        ],
    );
    assert_malloc_env(&compositor, "kylver.service");
    let compositor_envs = ini_values(&compositor, "Service", "Environment");
    assert!(
        compositor_envs.contains(&"__GL_4718a5=0"),
        "kylver.service must set __GL_4718a5=0 to work around NVIDIA R610-R620 vkQueueSubmit leak"
    );
    let portal_raw =
        fs::read_to_string(repo_root.join("systemd/xdg-desktop-portal-kylver.service"))
            .expect("read systemd/xdg-desktop-portal-kylver.service");
    let portal = parse_ini_sections(&portal_raw);
    assert_malloc_env(&portal, "xdg-desktop-portal-kylver.service");
    let portal_envs = ini_values(&portal, "Service", "Environment");
    assert!(
        !portal_envs.iter().any(|v| v.contains("__GL_4718a5")),
        "xdg-desktop-portal-kylver.service must not set __GL_4718a5"
    );
}

pub(super) fn shell_service(repo_root: &Path) {
    let shell_raw = fs::read_to_string(repo_root.join("systemd/kylver-shell.service"))
        .expect("read systemd/kylver-shell.service");
    let shell = parse_ini_sections(&shell_raw);
    assert!(shell.contains_key("Unit"));
    assert!(shell.contains_key("Service"));
    assert_eq!(
        ini_values(&shell, "Unit", "PartOf"),
        vec!["kylver.service kylver-session.target"]
    );
    for key in ["After", "BindsTo"] {
        assert!(
            ini_values(&shell, "Unit", key)
                .iter()
                .any(|v| v.split_whitespace().any(|tok| tok == "kylver.service")),
            "kylver-shell.service must declare {key}=kylver.service"
        );
    }
    let shell_conflicts: Vec<&str> = ini_values(&shell, "Unit", "Conflicts")
        .into_iter()
        .flat_map(str::split_whitespace)
        .collect();
    for conflict in [
        "mako.service",
        "dunst.service",
        "swaync.service",
        "hokum.service",
    ] {
        assert!(
            shell_conflicts.contains(&conflict),
            "kylver-shell.service must declare Conflicts with {conflict}"
        );
    }
    assert_eq!(
        ini_values(&shell, "Unit", "ConditionEnvironment"),
        vec!["WAYLAND_DISPLAY", "!KYLVER_NO_SHELL"]
    );
    assert_entries(
        &shell,
        "Service",
        &[
            ("Type", "notify"),
            ("ExecCondition", "/usr/bin/kylver-shell --check-enabled"),
            ("ExecStart", "/usr/bin/kylver-shell"),
            ("Restart", "on-failure"),
            ("RestartSec", "1s"),
            ("TimeoutStopSec", "5s"),
        ],
    );
    let wanted_by: Vec<&str> = ini_values(&shell, "Install", "WantedBy")
        .into_iter()
        .flat_map(str::split_whitespace)
        .collect();
    assert_eq!(wanted_by, vec!["kylver-session.target", "kylver.service"]);
    let preset_raw = fs::read_to_string(repo_root.join("systemd/90-kylver.preset"))
        .expect("read systemd/90-kylver.preset");
    let preset_lines: Vec<&str> = preset_raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    assert!(preset_lines.contains(&"enable kylver.service"));
    assert!(preset_lines.contains(&"enable kylver-shell.service"));
    assert_broker_service(repo_root);
    assert_malloc_env(&shell, "kylver-shell.service");
    let shell_envs = ini_values(&shell, "Service", "Environment");
    assert!(
        !shell_envs.iter().any(|v| v.contains("__GL_4718a5")),
        "kylver-shell.service must not set __GL_4718a5"
    );
}

pub(super) fn desktop_entry(repo_root: &Path) {
    let desktop_raw = fs::read_to_string(repo_root.join("data/kylver.desktop"))
        .expect("read data/kylver.desktop");
    let desktop = parse_ini_sections(&desktop_raw);
    assert!(desktop.contains_key("Desktop Entry"));
    assert_entries(
        &desktop,
        "Desktop Entry",
        &[
            ("Name", "Kylver"),
            ("Exec", "/usr/bin/kylver --session"),
            ("TryExec", "/usr/bin/kylver"),
            ("Type", "Application"),
            ("DesktopNames", "kylver"),
        ],
    );
}

pub(super) fn activation_services(repo_root: &Path) {
    let notif_dbus_raw =
        fs::read_to_string(repo_root.join("data/dbus/org.kylver.Notifications.service.in"))
            .expect("read data/dbus/org.kylver.Notifications.service.in");
    let notif_dbus = parse_ini_sections(&notif_dbus_raw);
    assert_eq!(
        ini_values(&notif_dbus, "D-BUS Service", "Name"),
        vec!["org.freedesktop.Notifications"]
    );
    assert_eq!(
        ini_values(&notif_dbus, "D-BUS Service", "SystemdService"),
        vec!["kylver-shell.service"]
    );

    let comp_dbus_raw =
        fs::read_to_string(repo_root.join("data/dbus/org.kylver.Compositor.service.in"))
            .expect("read data/dbus/org.kylver.Compositor.service.in");
    let comp_dbus = parse_ini_sections(&comp_dbus_raw);
    assert_eq!(
        ini_values(&comp_dbus, "D-BUS Service", "Name"),
        vec!["org.kylver.Compositor"]
    );
    assert_eq!(
        ini_values(&comp_dbus, "D-BUS Service", "SystemdService"),
        vec!["kylver.service"]
    );
}

pub(super) fn portal_interfaces(repo_root: &Path) {
    let portal_raw =
        fs::read_to_string(repo_root.join("data/kylver.portal")).expect("read data/kylver.portal");
    let portal = parse_ini_sections(&portal_raw);
    assert!(portal.contains_key("portal"));
    assert_eq!(
        ini_values(&portal, "portal", "DBusName"),
        vec![PORTAL_BUS_NAME]
    );
    assert_eq!(ini_values(&portal, "portal", "UseIn"), vec!["kylver;"]);
    let portal_ifaces: Vec<&str> = ini_values(&portal, "portal", "Interfaces")
        .into_iter()
        .flat_map(|v| v.split(';'))
        .filter(|entry| !entry.is_empty())
        .collect();
    for iface in PORTAL_INTERFACES {
        assert!(
            portal_ifaces.contains(&iface),
            "data/kylver.portal must declare interface {iface}"
        );
    }
    assert_eq!(
        portal_ifaces.len(),
        PORTAL_INTERFACES.len(),
        "data/kylver.portal must declare exactly the eight kylver portal interfaces"
    );
}

pub(super) fn portal_preferences(repo_root: &Path) {
    let portals_conf_raw = fs::read_to_string(repo_root.join("data/kylver-portals.conf"))
        .expect("read data/kylver-portals.conf");
    let portals_conf = parse_ini_sections(&portals_conf_raw);
    assert!(portals_conf.contains_key("preferred"));
    assert_eq!(
        ini_values(&portals_conf, "preferred", "default"),
        vec!["gtk"]
    );
    for iface in PORTAL_INTERFACES {
        assert_eq!(
            ini_values(&portals_conf, "preferred", iface),
            vec!["kylver"],
            "data/kylver-portals.conf must map {iface} to kylver"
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
            ini_values(&portals_conf, "preferred", delegated),
            vec!["gtk"],
            "data/kylver-portals.conf must delegate {delegated} to gtk"
        );
    }
}

pub(super) fn portal_activation(repo_root: &Path) {
    let portal_dbus_raw = fs::read_to_string(
        repo_root.join("data/org.freedesktop.impl.portal.desktop.kylver.service"),
    )
    .expect("read data/org.freedesktop.impl.portal.desktop.kylver.service");
    let portal_dbus = parse_ini_sections(&portal_dbus_raw);
    assert!(portal_dbus.contains_key("D-BUS Service"));
    assert_entries(
        &portal_dbus,
        "D-BUS Service",
        &[
            ("Name", PORTAL_BUS_NAME),
            ("Exec", "/usr/bin/kylver-portal"),
            ("SystemdService", "xdg-desktop-portal-kylver.service"),
        ],
    );
}

pub(super) fn portal_service(repo_root: &Path) {
    let portal_unit_raw =
        fs::read_to_string(repo_root.join("systemd/xdg-desktop-portal-kylver.service"))
            .expect("read systemd/xdg-desktop-portal-kylver.service");
    let portal_unit = parse_ini_sections(&portal_unit_raw);
    assert!(portal_unit.contains_key("Unit"));
    assert!(portal_unit.contains_key("Service"));
    assert_eq!(
        ini_values(&portal_unit, "Unit", "PartOf"),
        vec!["kylver.service graphical-session.target"]
    );
    assert_unit_list_contains(
        &portal_unit,
        "BindsTo",
        &["kylver.service"],
        "xdg-desktop-portal-kylver.service",
    );
    let portal_after: Vec<&str> = ini_values(&portal_unit, "Unit", "After")
        .into_iter()
        .flat_map(str::split_whitespace)
        .collect();
    for dep in [
        "graphical-session.target",
        "kylver.service",
        "pipewire.service",
    ] {
        assert!(
            portal_after.contains(&dep),
            "xdg-desktop-portal-kylver.service must declare After={dep}"
        );
    }
    assert_eq!(
        ini_values(&portal_unit, "Unit", "ConditionEnvironment"),
        vec!["WAYLAND_DISPLAY"]
    );
    assert_entries(
        &portal_unit,
        "Service",
        &[
            ("Type", "dbus"),
            ("BusName", PORTAL_BUS_NAME),
            ("ExecStart", "/usr/bin/kylver-portal"),
            ("Restart", "on-failure"),
            ("TimeoutStopSec", "5s"),
        ],
    );
}

pub(super) fn nvidia_application_profile(repo_root: &Path) {
    let raw = fs::read_to_string(repo_root.join("data/nvidia/50-kylver.json"))
        .expect("read data/nvidia/50-kylver.json");
    let value: serde_json::Value =
        serde_json::from_str(&raw).expect("NVIDIA profile must be valid JSON");
    let rules = value["rules"].as_array().expect("rules array");
    let rule = rules
        .iter()
        .find(|r| r["pattern"]["feature"] == "procname" && r["pattern"]["matches"] == "kylver")
        .expect("rule matching procname=kylver");
    let profile_name = rule["profile"].as_str().expect("profile name string");
    let profiles = value["profiles"].as_array().expect("profiles array");
    let profile = profiles
        .iter()
        .find(|p| p["name"] == profile_name)
        .expect("matching profile entry");
    let settings = profile["settings"].as_array().expect("settings array");
    assert!(
        settings
            .iter()
            .any(|s| s["key"] == "GL4718a5" && s["value"] == 0),
        "NVIDIA profile must set GL4718a5 to 0"
    );
}
