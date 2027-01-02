// SPDX-License-Identifier: MIT

use super::*;

pub(crate) fn binaries(sb: &Sandbox) {
    // All binaries installed with 0755
    assert_eq!(BINARIES.len(), 9);
    assert!(BINARIES.contains(&"kylver-dock"));
    assert!(BINARIES.contains(&"kylver-plugin-preview"));
    assert!(BINARIES.contains(&"kylver-portal"));
    assert!(BINARIES.contains(&"kylver-recorder"));
    assert!(BINARIES.contains(&"kylver-broker"));
    assert!(!BINARIES.contains(&"kylver-dev-driver"));
    for bin in BINARIES {
        let installed = sb.bin_dir.join(bin);
        assert!(installed.is_file(), "missing binary {bin}");
        assert_eq!(file_mode(&installed), MODE_EXECUTABLE);
    }
}

pub(crate) fn assets(sb: &Sandbox) {
    let kylver_data = sb.data_home.join("kylver");
    assert_licenses(&kylver_data.join("licenses"));
    assert_files(
        &kylver_data,
        &[
            "extensions/kylver.clock/manifest.toml",
            "extensions/kylver.tide/manifest.toml",
            "extensions/kylver.tide/init.luau",
            "extensions/kylver.desktop-monitor/manifest.toml",
            "extensions/kylver.desktop-monitor/init.luau",
            "extensions/kylver.desktop-motif/manifest.toml",
            "extensions/kylver.desktop-motif/init.luau",
            "layouts/dwindle/manifest.toml",
            "decorations/default/manifest.toml",
            "workflows/keybinds/manifest.toml",
            "search_providers/kylver.apps/manifest.toml",
            "search_providers/kylver.apps/init.luau",
            "search_providers/kylver.calculator/manifest.toml",
            "search_providers/kylver.command-runner/manifest.toml",
            "search_providers/kylver.menu/manifest.toml",
            "search_providers/kylver.windows/manifest.toml",
            "types/kylver-shell.d.luau",
            "types/kylver-desktop.d.luau",
            "types/kylver-layout.d.luau",
            "types/kylver-workflow.d.luau",
            "types/kylver-decoration.d.luau",
            "themes/default.toml",
            "wallpapers/CREDITS.md",
            "wallpapers/sources.json",
            "wallpapers/everfjord/01-fjord-in-fog-c4sHywSrPes.webp",
            "wallpapers/osaka-jade/01-mossbound-steps-A5GmtHW3O9k.webp",
            "emojis/emojis.json",
        ],
    );
    let local_input_toml = kylver_data.join("input.toml");
    assert!(local_input_toml.is_file(), "missing reference input.toml");
    assert_eq!(file_mode(&local_input_toml), MODE_DATA_FILE);
    assert_eq!(
        fs::read(&local_input_toml).expect("read installed input.toml"),
        fs::read(repo_root().join("data/input.toml")).expect("read repo data/input.toml")
    );
    assert_absent(
        &kylver_data,
        &["extensions/stale.removed", "layouts/stale.layout"],
    );

    let leftover: Vec<_> = fs::read_dir(&kylver_data)
        .expect("read kylver data dir")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name.contains(".tmp.") || name.contains(".bak."))
        .collect();
    assert!(
        leftover.is_empty(),
        "found leftover staging/backup dirs: {leftover:?}"
    );
}

pub(crate) fn desktop(sb: &Sandbox) {
    // Desktop entry installed in local applications (0644), NOT wayland-sessions
    let settings_desktop = sb.data_home.join("applications/kylver-settings.desktop");
    assert!(settings_desktop.is_file());
    assert_eq!(file_mode(&settings_desktop), MODE_DATA_FILE);
    let settings_desktop_text =
        fs::read_to_string(&settings_desktop).expect("read kylver-settings.desktop");
    assert!(settings_desktop_text.contains(MANAGED_MARKER));
    assert!(settings_desktop_text.contains(&format!(
        "Exec={}",
        sb.bin_dir.join("kylver-settings").display()
    )));
    assert!(
        !sb.data_home
            .join("wayland-sessions/kylver.desktop")
            .exists()
    );
}

fn assert_unit_env(
    unit_name: &str,
    unit_text: &str,
    required: &[&str],
    forbidden_substrs: &[&str],
) {
    for directive in required {
        assert_eq!(
            unit_text.lines().filter(|line| line == directive).count(),
            1,
            "{unit_name}: {directive}"
        );
    }
    for substr in forbidden_substrs {
        assert!(
            !unit_text.contains(substr),
            "{unit_name} must not set {substr}"
        );
    }
}

pub(crate) fn units(sb: &Sandbox) {
    // All systemd units installed (0644) with `# managed-by: kylver`, malloc tuning, Conflicts,
    // and updated ExecStart
    let unit_dir = sb.config_home.join("systemd/user");
    for unit in [
        "kylver-session.target",
        "kylver.service",
        "kylver-shell.service",
        "kylver-broker.service",
        "xdg-desktop-portal-kylver.service",
    ] {
        let path = unit_dir.join(unit);
        assert!(path.is_file(), "missing unit {unit}");
        assert_eq!(file_mode(&path), MODE_DATA_FILE);
        let text = fs::read_to_string(&path).expect("read unit");
        assert!(text.lines().any(|line| line == MANAGED_MARKER));
    }
    let compositor_unit =
        fs::read_to_string(unit_dir.join("kylver.service")).expect("read kylver.service");
    assert!(compositor_unit.contains(&format!(
        "ExecStart={} --external-shell",
        sb.bin_dir.join("kylver").display()
    )));
    assert!(compositor_unit.contains("KYLVER_NO_SHELL"));
    assert_unit_env(
        "kylver.service",
        &compositor_unit,
        &[
            "Environment=MALLOC_ARENA_MAX=2",
            "Environment=MALLOC_MMAP_THRESHOLD_=131072",
            "Environment=__GL_4718a5=0",
        ],
        &[],
    );
    let shell_unit = fs::read_to_string(unit_dir.join("kylver-shell.service"))
        .expect("read kylver-shell.service");
    assert!(shell_unit.contains("ConditionEnvironment=!KYLVER_NO_SHELL"));
    assert!(shell_unit.contains(&format!(
        "ExecCondition={} --check-enabled",
        sb.bin_dir.join("kylver-shell").display()
    )));
    assert!(shell_unit.contains(&format!(
        "ExecStart={}",
        sb.bin_dir.join("kylver-shell").display()
    )));
    assert!(shell_unit.contains("WantedBy=kylver-session.target kylver.service"));
    assert!(shell_unit.contains("KillMode=process"));
    assert!(
        shell_unit.contains("Conflicts=mako.service dunst.service swaync.service hokum.service")
    );
    assert_unit_env(
        "kylver-shell.service",
        &shell_unit,
        &[
            "Environment=MALLOC_ARENA_MAX=2",
            "Environment=MALLOC_MMAP_THRESHOLD_=131072",
        ],
        &["__GL_4718a5"],
    );
    let portal_unit = fs::read_to_string(unit_dir.join("xdg-desktop-portal-kylver.service"))
        .expect("read xdg-desktop-portal-kylver.service");
    assert!(portal_unit.contains(&format!(
        "ExecStart={}",
        sb.bin_dir.join("kylver-portal").display()
    )));
    assert_unit_env(
        "xdg-desktop-portal-kylver.service",
        &portal_unit,
        &[
            "Environment=MALLOC_ARENA_MAX=2",
            "Environment=MALLOC_MMAP_THRESHOLD_=131072",
        ],
        &["__GL_4718a5"],
    );
}

pub(crate) fn activation(sb: &Sandbox) {
    // All 3 D-Bus activation files installed (0644) with `# managed-by: kylver`
    let dbus_dir = sb.data_home.join("dbus-1/services");
    let notif_dbus = dbus_dir.join("org.kylver.Notifications.service");
    let comp_dbus = dbus_dir.join("org.kylver.Compositor.service");
    let portal_dbus = dbus_dir.join("org.freedesktop.impl.portal.desktop.kylver.service");
    assert_eq!(file_mode(&notif_dbus), MODE_DATA_FILE);
    assert_eq!(file_mode(&comp_dbus), MODE_DATA_FILE);
    assert_eq!(file_mode(&portal_dbus), MODE_DATA_FILE);
    let notif_text = fs::read_to_string(&notif_dbus).expect("read notif dbus");
    assert_contains(
        &notif_text,
        &[
            MANAGED_MARKER,
            "[D-BUS Service]",
            "Name=org.freedesktop.Notifications",
        ],
    );
    assert!(notif_text.contains(&format!(
        "Exec={}",
        sb.bin_dir.join("kylver-shell").display()
    )));
    assert!(notif_text.contains("SystemdService=kylver-shell.service"));

    let comp_text = fs::read_to_string(&comp_dbus).expect("read comp dbus");
    assert_contains(
        &comp_text,
        &[
            MANAGED_MARKER,
            "[D-BUS Service]",
            "Name=org.kylver.Compositor",
            "Exec=/usr/bin/false",
            "SystemdService=kylver.service",
        ],
    );

    let portal_dbus_text = fs::read_to_string(&portal_dbus).expect("read portal dbus");
    assert_contains(&portal_dbus_text, &[MANAGED_MARKER, "[D-BUS Service]"]);
    assert!(!portal_dbus_text.contains("[D-Bus Service]"));
    assert_contains(
        &portal_dbus_text,
        &[
            "Name=org.freedesktop.impl.portal.desktop.kylver",
            &format!("Exec={}", sb.bin_dir.join("kylver-portal").display()),
            "SystemdService=xdg-desktop-portal-kylver.service",
        ],
    );
}

pub(crate) fn portal(sb: &Sandbox) {
    // XDG Desktop Portal descriptors installed locally (0644) with `# managed-by: kylver`
    let local_portal_desc = sb
        .data_home
        .join("xdg-desktop-portal/portals/kylver.portal");
    let local_portal_conf = sb
        .config_home
        .join("xdg-desktop-portal/kylver-portals.conf");
    assert!(local_portal_desc.is_file());
    assert!(local_portal_conf.is_file());
    for path in [&local_portal_desc, &local_portal_conf] {
        assert_eq!(file_mode(path), MODE_DATA_FILE);
    }
    let portal_desc_text = fs::read_to_string(&local_portal_desc).expect("read kylver.portal");
    assert!(portal_desc_text.lines().any(|line| line == MANAGED_MARKER));
    assert!(portal_desc_text.contains("DBusName=org.freedesktop.impl.portal.desktop.kylver"));
    let portal_conf_text =
        fs::read_to_string(&local_portal_conf).expect("read kylver-portals.conf");
    assert!(portal_conf_text.lines().any(|line| line == MANAGED_MARKER));
    assert!(portal_conf_text.contains("org.freedesktop.impl.portal.ScreenCast=kylver"));
}

pub(crate) fn enabled(systemctl: &RecordingSystemctl) {
    assert_eq!(
        systemctl.calls,
        vec![
            vec!["daemon-reload".to_owned()],
            vec!["is-enabled".to_owned(), "kylver-shell.service".to_owned()],
            vec![
                "enable".to_owned(),
                "kylver.service".to_owned(),
                "kylver-shell.service".to_owned()
            ],
        ]
    );
}

pub(crate) fn removed(sb: &Sandbox) {
    for bin in BINARIES {
        assert!(
            !sb.bin_dir.join(bin).exists(),
            "binary {bin} should be removed"
        );
    }
    assert_absent(
        &sb.data_home,
        &["kylver", "applications/kylver-settings.desktop"],
    );
    assert_absent(
        &sb.config_home,
        &[
            "systemd/user/kylver-session.target",
            "systemd/user/kylver.service",
            "systemd/user/kylver-shell.service",
            "systemd/user/kylver-broker.service",
            "systemd/user/xdg-desktop-portal-kylver.service",
        ],
    );
    assert_absent(
        &sb.data_home,
        &[
            "dbus-1/services/org.kylver.Notifications.service",
            "dbus-1/services/org.kylver.Compositor.service",
            "dbus-1/services/org.freedesktop.impl.portal.desktop.kylver.service",
            "xdg-desktop-portal/portals/kylver.portal",
        ],
    );
    assert_absent(&sb.config_home, &["xdg-desktop-portal/kylver-portals.conf"]);
}

pub(crate) fn stopped(systemctl: &RecordingSystemctl) {
    assert_eq!(
        systemctl.calls,
        vec![
            vec![
                "stop".to_owned(),
                "kylver-session.target".to_owned(),
                "kylver-shell.service".to_owned(),
                "xdg-desktop-portal-kylver.service".to_owned(),
                "kylver.service".to_owned(),
            ],
            vec![
                "disable".to_owned(),
                "kylver-shell.service".to_owned(),
                "kylver.service".to_owned(),
            ],
            vec!["daemon-reload".to_owned()],
        ]
    );
}

pub(crate) fn stopped_checked(systemctl: &RecordingSystemctl) {
    assert_eq!(
        systemctl.calls,
        vec![
            vec!["is-active".to_owned(), "kylver.service".to_owned()],
            vec![
                "stop".to_owned(),
                "kylver-session.target".to_owned(),
                "kylver-shell.service".to_owned(),
                "xdg-desktop-portal-kylver.service".to_owned(),
                "kylver.service".to_owned(),
            ],
            vec![
                "disable".to_owned(),
                "kylver-shell.service".to_owned(),
                "kylver.service".to_owned(),
            ],
            vec!["daemon-reload".to_owned()],
        ]
    );
}

pub(crate) fn quoted_units(sb: &Sandbox, unit_dir: &Path) {
    // Managed kylver-shell.service rendered with properly quoted & escaped path (`\"` and `%%`)
    let shell_unit = fs::read_to_string(unit_dir.join("kylver-shell.service"))
        .expect("read kylver-shell.service");
    assert_eq!(
        file_mode(&unit_dir.join("kylver-shell.service")),
        MODE_DATA_FILE
    );
    let expected_escaped_shell = sb
        .bin_dir
        .join("kylver-shell")
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    assert!(
        shell_unit.contains(&format!(
            "ExecCondition=\"{expected_escaped_shell}\" --check-enabled"
        )),
        "expected escaped ExecCondition in kylver-shell.service:\n{shell_unit}"
    );
    assert!(
        shell_unit.contains(&format!("ExecStart=\"{expected_escaped_shell}\"")),
        "expected escaped ExecStart in kylver-shell.service:\n{shell_unit}"
    );
    assert_contains(
        &shell_unit,
        &[
            "Environment=MALLOC_ARENA_MAX=2",
            "Environment=MALLOC_MMAP_THRESHOLD_=131072",
            "Conflicts=mako.service dunst.service swaync.service hokum.service",
        ],
    );

    // Managed xdg-desktop-portal-kylver.service also escapes & quotes spaced path
    let portal_unit = fs::read_to_string(unit_dir.join("xdg-desktop-portal-kylver.service"))
        .expect("read xdg-desktop-portal-kylver.service");
    let expected_escaped_portal = sb
        .bin_dir
        .join("kylver-portal")
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    assert!(
        portal_unit.contains(&format!("ExecStart=\"{expected_escaped_portal}\"")),
        "expected escaped ExecStart in xdg-desktop-portal-kylver.service:\n{portal_unit}"
    );
}

pub(crate) fn quoted_activation(sb: &Sandbox) -> (PathBuf, PathBuf) {
    // Managed D-Bus Notifications & Portal files POSIX single-quote the path containing space, `'`, `"`, `%`
    let notif_dbus = sb
        .data_home
        .join("dbus-1/services/org.kylver.Notifications.service");
    let notif_text = fs::read_to_string(&notif_dbus).expect("read notif dbus");
    let expected_posix_shell = sb
        .bin_dir
        .join("kylver-shell")
        .to_string_lossy()
        .replace('\'', "'\\''");
    assert!(
        notif_text.contains(&format!("Exec='{expected_posix_shell}'")),
        "expected POSIX-quoted Exec in D-Bus activation file:\n{notif_text}"
    );

    let portal_dbus = sb
        .data_home
        .join("dbus-1/services/org.freedesktop.impl.portal.desktop.kylver.service");
    let portal_dbus_text = fs::read_to_string(&portal_dbus).expect("read portal dbus");
    let expected_posix_portal = sb
        .bin_dir
        .join("kylver-portal")
        .to_string_lossy()
        .replace('\'', "'\\''");
    assert!(portal_dbus_text.contains("[D-BUS Service]"));
    assert!(
        portal_dbus_text.contains(&format!("Exec='{expected_posix_portal}'")),
        "expected POSIX-quoted Exec in portal D-Bus file:\n{portal_dbus_text}"
    );

    (notif_dbus, portal_dbus)
}

pub(crate) fn quoted_desktop(sb: &Sandbox) {
    // Managed kylver-settings.desktop applies two-layer Freedesktop escaping (layer-2 Exec
    // quoting/escaping followed by layer-1 key-file string escaping: `\` -> `\\\\`, `"` -> `\\"`,
    // `%` -> `%%`).
    let settings_desktop =
        fs::read_to_string(sb.data_home.join("applications/kylver-settings.desktop"))
            .expect("read settings desktop");
    let expected_desktop_settings = sb
        .bin_dir
        .join("kylver-settings")
        .to_string_lossy()
        .replace('\\', "\\\\\\\\")
        .replace('"', "\\\\\"")
        .replace('%', "%%");
    assert!(
        settings_desktop.contains(&format!("Exec=\"{expected_desktop_settings}\"")),
        "expected two-layer desktop-escaped Exec in kylver-settings.desktop:\n{settings_desktop}"
    );
}

pub(crate) fn cli_paths(sb: &Sandbox, check: fn(&Path, &[&str])) {
    check(&sb.bin_dir, &["kylver", "kylver-portal"]);
    check(
        &sb.config_home,
        &[
            "systemd/user/kylver-shell.service",
            "systemd/user/kylver-broker.service",
            "systemd/user/xdg-desktop-portal-kylver.service",
        ],
    );
    check(&sb.data_home, &["xdg-desktop-portal/portals/kylver.portal"]);
    check(&sb.config_home, &["xdg-desktop-portal/kylver-portals.conf"]);
}

pub(crate) fn install_preview(stdout: &str) {
    assert!(!stdout.contains("-p kylver-dock"));
    assert_contains(
        stdout,
        &[
            "[dry-run]",
            "cargo build --profile release-fast",
            "kylver-dock",
            "kylver-portal",
            "input.toml",
            "xdg-desktop-portal-kylver.service",
            "org.freedesktop.impl.portal.desktop.kylver.service",
            "xdg-desktop-portal/portals/kylver.portal",
            "xdg-desktop-portal/kylver-portals.conf",
            "/etc/pam.d/kylver-lock",
            "/etc/pam.d/login",
            "systemctl --user daemon-reload",
            "systemctl --user enable kylver.service kylver-shell.service",
        ],
    );
}

pub(crate) fn uninstall_preview(stdout: &str) {
    assert_contains(
        stdout,
        &[
            "[dry-run]",
            "purge user config directory",
            "systemctl --user stop",
            "xdg-desktop-portal-kylver.service",
            "org.freedesktop.impl.portal.desktop.kylver.service",
            "xdg-desktop-portal/portals/kylver.portal",
            "xdg-desktop-portal/kylver-portals.conf",
            "kylver-portal",
        ],
    );
}
