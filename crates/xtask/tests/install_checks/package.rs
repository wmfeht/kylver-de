// SPDX-License-Identifier: MIT

use super::*;

pub(crate) fn binaries(pkgdir: &Path) {
    // 1. All binaries in <pkgdir>/usr/bin (0755)
    assert_eq!(BINARIES.len(), 9);
    assert!(BINARIES.contains(&"kylver-dock"));
    assert!(BINARIES.contains(&"kylver-plugin-preview"));
    assert!(BINARIES.contains(&"kylver-portal"));
    assert!(BINARIES.contains(&"kylver-recorder"));
    assert!(BINARIES.contains(&"kylver-broker"));
    assert!(!BINARIES.contains(&"kylver-dev-driver"));
    for bin in BINARIES {
        let path = pkgdir.join("usr/bin").join(bin);
        assert!(path.is_file(), "missing FHS binary {}", path.display());
        assert_eq!(file_mode(&path), MODE_EXECUTABLE);
    }
}

pub(crate) fn assets(pkgdir: &Path) {
    assert_licenses(&pkgdir.join("usr/share/licenses/kylver-de"));
    // 2. All 7 asset subtrees + reference `input.toml` in <pkgdir>/usr/share/kylver/
    for (_, subdir) in BUNDLED_ASSET_DIRS {
        let dir = pkgdir.join("usr/share/kylver").join(subdir);
        assert!(dir.is_dir(), "missing FHS data dir {}", dir.display());
    }
    for provider in [
        "kylver.apps",
        "kylver.calculator",
        "kylver.command-runner",
        "kylver.menu",
        "kylver.windows",
    ] {
        for file in ["manifest.toml", "init.luau"] {
            let path = pkgdir
                .join("usr/share/kylver/search_providers")
                .join(provider)
                .join(file);
            assert!(path.is_file(), "missing staged {path:?}");
        }
    }
    assert_desktop_widgets_staged(pkgdir);
    assert!(
        pkgdir
            .join("usr/share/kylver/types/kylver-shell.d.luau")
            .is_file()
    );
    assert!(
        pkgdir
            .join("usr/share/kylver/themes/default.toml")
            .is_file()
    );
    assert!(
        pkgdir
            .join("usr/share/kylver/wallpapers/CREDITS.md")
            .is_file(),
        "missing staged wallpaper credits"
    );
    assert!(
        pkgdir
            .join("usr/share/kylver/wallpapers/sources.json")
            .is_file(),
        "missing staged wallpaper manifest"
    );
    assert!(
        pkgdir
            .join("usr/share/kylver/wallpapers/everfjord/01-fjord-in-fog-c4sHywSrPes.webp")
            .is_file(),
        "missing staged Everfjord starting wallpaper"
    );
    assert!(
        pkgdir
            .join("usr/share/kylver/wallpapers/osaka-jade/01-mossbound-steps-A5GmtHW3O9k.webp")
            .is_file(),
        "missing staged Osaka Jade starting wallpaper"
    );
    assert!(
        pkgdir.join("usr/share/kylver/emojis/emojis.json").is_file(),
        "missing staged emoji dataset /usr/share/kylver/emojis/emojis.json"
    );
    assert!(
        pkgdir
            .join("usr/share/kylver/rules/portal-gtk.toml")
            .is_file(),
        "missing staged bundled rule /usr/share/kylver/rules/portal-gtk.toml"
    );
    assert!(
        pkgdir
            .join("usr/share/kylver/rules/kylver-settings.toml")
            .is_file(),
        "missing staged bundled rule /usr/share/kylver/rules/kylver-settings.toml"
    );
    let staged_input_toml = pkgdir.join("usr/share/kylver/input.toml");
    assert!(
        staged_input_toml.is_file(),
        "missing staged reference /usr/share/kylver/input.toml"
    );
    assert_eq!(file_mode(&staged_input_toml), MODE_DATA_FILE);
    assert_eq!(
        fs::read(&staged_input_toml).expect("read staged input.toml"),
        fs::read(repo_root().join("data/input.toml")).expect("read repo input.toml")
    );
}

pub(crate) fn extensions(pkgdir: &Path) {
    for ext_id in [
        "kylver.audio",
        "kylver.bluetooth",
        "kylver.capture",
        "kylver.clock",
        "kylver.indicators",
        "kylver.keyboard-layout",
        "kylver.media",
        "kylver.menu-dialog",
        "kylver.monitor",
        "kylver.network",
        "kylver.notifications",
        "kylver.perf",
        "kylver.polkit",
        "kylver.portal-picker",
        "kylver.power",
        "kylver.stay-awake",
        "kylver.tray",
        "kylver.workspaces",
    ] {
        let manifest = pkgdir
            .join("usr/share/kylver/extensions")
            .join(ext_id)
            .join("manifest.toml");
        assert!(
            manifest.is_file(),
            "missing staged bundled extension manifest {}",
            manifest.display()
        );
    }
}

pub(crate) fn desktop(pkgdir: &Path) {
    // 3. Desktop entries (0644) pointing to /usr/bin/* (never leaking pkgdir!)
    let wayland_desktop = pkgdir.join("usr/share/wayland-sessions/kylver.desktop");
    let settings_desktop = pkgdir.join("usr/share/applications/kylver-settings.desktop");
    assert_eq!(file_mode(&wayland_desktop), MODE_DATA_FILE);
    assert_eq!(file_mode(&settings_desktop), MODE_DATA_FILE);

    let wayland_text = fs::read_to_string(&wayland_desktop).expect("read wayland desktop");
    assert!(wayland_text.contains("Exec=/usr/bin/kylver --session"));
    assert!(wayland_text.contains("TryExec=/usr/bin/kylver"));
    assert!(!wayland_text.contains(&pkgdir.display().to_string()));

    let settings_text = fs::read_to_string(&settings_desktop).expect("read settings desktop");
    assert!(settings_text.contains("Exec=/usr/bin/kylver-settings"));
    assert!(!settings_text.contains(&pkgdir.display().to_string()));
}

pub(crate) fn units(pkgdir: &Path) {
    // 4. All systemd units in <pkgdir>/usr/lib/systemd/user/ (0644)
    for unit in [
        "kylver-session.target",
        "kylver.service",
        "kylver-shell.service",
        "kylver-broker.service",
        "xdg-desktop-portal-kylver.service",
    ] {
        let path = pkgdir.join("usr/lib/systemd/user").join(unit);
        assert!(path.is_file(), "missing staged unit {unit}");
        assert_eq!(file_mode(&path), MODE_DATA_FILE);
        let text = fs::read_to_string(&path).expect("read staged unit");
        assert!(text.contains(MANAGED_MARKER));
        assert!(!text.contains(&pkgdir.display().to_string()));
    }
    let staged_comp_unit = fs::read_to_string(pkgdir.join("usr/lib/systemd/user/kylver.service"))
        .expect("read staged kylver.service");
    assert!(staged_comp_unit.contains("ExecStart=/usr/bin/kylver --external-shell"));
    assert!(staged_comp_unit.contains("Environment=__GL_4718a5=0"));
    let staged_shell_unit =
        fs::read_to_string(pkgdir.join("usr/lib/systemd/user/kylver-shell.service"))
            .expect("read staged kylver-shell.service");
    assert!(staged_shell_unit.contains("ConditionEnvironment=!KYLVER_NO_SHELL"));
    assert!(staged_shell_unit.contains("ExecCondition=/usr/bin/kylver-shell --check-enabled"));
    assert!(staged_shell_unit.contains("ExecStart=/usr/bin/kylver-shell"));
    assert!(staged_shell_unit.contains("WantedBy=kylver-session.target kylver.service"));
    assert!(staged_shell_unit.contains("KillMode=process"));
    assert!(!staged_shell_unit.contains("__GL_4718a5"));
    let staged_preset = pkgdir.join("usr/lib/systemd/user-preset/90-kylver.preset");
    assert!(staged_preset.is_file(), "missing staged systemd preset");
    assert_eq!(file_mode(&staged_preset), MODE_DATA_FILE);
    assert_eq!(
        fs::read_to_string(&staged_preset).expect("read staged preset"),
        fs::read_to_string(repo_root().join("systemd/90-kylver.preset")).expect("read repo preset")
    );
    let staged_portal_unit =
        fs::read_to_string(pkgdir.join("usr/lib/systemd/user/xdg-desktop-portal-kylver.service"))
            .expect("read staged xdg-desktop-portal-kylver.service");
    assert!(staged_portal_unit.contains("ExecStart=/usr/bin/kylver-portal"));
    assert!(!staged_portal_unit.contains("__GL_4718a5"));
}

pub(crate) fn activation(pkgdir: &Path) {
    // 5. All 3 D-Bus activation files in <pkgdir>/usr/share/dbus-1/services/ (0644)
    let staged_notif_dbus =
        pkgdir.join("usr/share/dbus-1/services/org.kylver.Notifications.service");
    let staged_comp_dbus = pkgdir.join("usr/share/dbus-1/services/org.kylver.Compositor.service");
    let staged_portal_dbus =
        pkgdir.join("usr/share/dbus-1/services/org.freedesktop.impl.portal.desktop.kylver.service");
    assert_eq!(file_mode(&staged_notif_dbus), MODE_DATA_FILE);
    assert_eq!(file_mode(&staged_comp_dbus), MODE_DATA_FILE);
    assert_eq!(file_mode(&staged_portal_dbus), MODE_DATA_FILE);
    let staged_notif_text = fs::read_to_string(&staged_notif_dbus).expect("read notif dbus");
    assert!(staged_notif_text.contains("[D-BUS Service]"));
    assert!(staged_notif_text.contains("Exec=/usr/bin/kylver-shell"));
    assert!(!staged_notif_text.contains(&pkgdir.display().to_string()));
    let staged_portal_dbus_text =
        fs::read_to_string(&staged_portal_dbus).expect("read portal dbus");
    assert!(staged_portal_dbus_text.contains(MANAGED_MARKER));
    assert!(staged_portal_dbus_text.contains("[D-BUS Service]"));
    assert!(!staged_portal_dbus_text.contains("[D-Bus Service]"));
    assert!(staged_portal_dbus_text.contains("Exec=/usr/bin/kylver-portal"));
    assert!(!staged_portal_dbus_text.contains(&pkgdir.display().to_string()));
}

pub(crate) fn portal(pkgdir: &Path) {
    // 6. XDG Desktop Portal descriptors in <pkgdir>/usr/share/xdg-desktop-portal/ (0644)
    let staged_portal_desc = pkgdir.join("usr/share/xdg-desktop-portal/portals/kylver.portal");
    let staged_portal_conf = pkgdir.join("usr/share/xdg-desktop-portal/kylver-portals.conf");
    assert!(staged_portal_desc.is_file());
    assert!(staged_portal_conf.is_file());
    assert_eq!(file_mode(&staged_portal_desc), MODE_DATA_FILE);
    assert_eq!(file_mode(&staged_portal_conf), MODE_DATA_FILE);
    let staged_portal_desc_text =
        fs::read_to_string(&staged_portal_desc).expect("read staged kylver.portal");
    assert!(staged_portal_desc_text.contains("[portal]"));
    assert!(
        staged_portal_desc_text.contains("DBusName=org.freedesktop.impl.portal.desktop.kylver")
    );
    let staged_portal_conf_text =
        fs::read_to_string(&staged_portal_conf).expect("read staged kylver-portals.conf");
    assert!(staged_portal_conf_text.contains("[preferred]"));
    assert!(staged_portal_conf_text.contains("org.freedesktop.impl.portal.ScreenCast=kylver"));
}

pub(crate) fn pam(pkgdir: &Path) {
    // 7. NVIDIA application profile (0644)
    let staged_nvidia_profile =
        pkgdir.join("usr/share/nvidia/nvidia-application-profiles-rc.d/50-kylver.json");
    assert!(
        staged_nvidia_profile.is_file(),
        "missing staged /usr/share/nvidia/nvidia-application-profiles-rc.d/50-kylver.json"
    );
    assert_eq!(file_mode(&staged_nvidia_profile), MODE_DATA_FILE);
    assert_eq!(
        fs::read_to_string(&staged_nvidia_profile).expect("read staged NVIDIA profile"),
        fs::read_to_string(repo_root().join("data/nvidia/50-kylver.json"))
            .expect("read repo NVIDIA profile")
    );

    // 8. PAM lock-screen policy in <pkgdir>/etc/pam.d/kylver-lock (0644)
    let staged_pam = pkgdir.join("etc/pam.d/kylver-lock");
    assert!(
        staged_pam.is_file(),
        "missing staged /etc/pam.d/kylver-lock"
    );
    assert_eq!(file_mode(&staged_pam), MODE_DATA_FILE);
    let staged_pam_text = fs::read_to_string(&staged_pam).expect("read staged pam policy");
    assert!(staged_pam_text.starts_with("#%PAM-1.0\n"));
    assert_eq!(
        staged_pam_text,
        fs::read_to_string(repo_root().join("data/pam/kylver-lock")).expect("read repo pam policy")
    );
}

pub(crate) fn custom_prefix(pkgdir_local: &Path) {
    let local_wayland =
        fs::read_to_string(pkgdir_local.join("usr/local/share/wayland-sessions/kylver.desktop"))
            .expect("read /usr/local wayland desktop");
    assert!(local_wayland.contains("Exec=/usr/local/bin/kylver --session"));
    assert!(local_wayland.contains("TryExec=/usr/local/bin/kylver"));
    let broker_unit =
        fs::read_to_string(pkgdir_local.join("usr/local/lib/systemd/user/kylver-broker.service"))
            .expect("read broker unit");
    assert!(broker_unit.contains("ExecStart=/usr/local/bin/kylver-broker"));
    let local_shell_unit =
        fs::read_to_string(pkgdir_local.join("usr/local/lib/systemd/user/kylver-shell.service"))
            .expect("read /usr/local shell systemd unit");
    assert!(local_shell_unit.contains("ExecCondition=/usr/local/bin/kylver-shell --check-enabled"));
    assert!(local_shell_unit.contains("ExecStart=/usr/local/bin/kylver-shell"));
    assert!(
        pkgdir_local
            .join("usr/local/lib/systemd/user-preset/90-kylver.preset")
            .is_file()
    );
    let local_portal_unit = fs::read_to_string(
        pkgdir_local.join("usr/local/lib/systemd/user/xdg-desktop-portal-kylver.service"),
    )
    .expect("read /usr/local portal systemd unit");
    assert!(local_portal_unit.contains("ExecStart=/usr/local/bin/kylver-portal"));
    let local_portal_dbus = fs::read_to_string(pkgdir_local.join(
        "usr/local/share/dbus-1/services/org.freedesktop.impl.portal.desktop.kylver.service",
    ))
    .expect("read /usr/local portal D-Bus service");
    assert!(local_portal_dbus.contains("[D-BUS Service]"));
    assert!(local_portal_dbus.contains("Exec=/usr/local/bin/kylver-portal"));
    assert!(
        pkgdir_local
            .join("usr/local/share/xdg-desktop-portal/portals/kylver.portal")
            .is_file()
    );
    assert!(
        pkgdir_local
            .join("usr/local/share/xdg-desktop-portal/kylver-portals.conf")
            .is_file()
    );
    assert!(
        pkgdir_local
            .join("usr/local/share/kylver/input.toml")
            .is_file()
    );
    assert!(
        pkgdir_local
            .join("usr/local/share/nvidia/nvidia-application-profiles-rc.d/50-kylver.json")
            .is_file()
    );
    assert!(pkgdir_local.join("etc/pam.d/kylver-lock").is_file());
}

pub(crate) fn chroot_files(pkgdir: &Path) {
    assert_files(
        pkgdir,
        &[
            "usr/bin/kylver",
            "usr/bin/kylver-portal",
            "usr/bin/kylver-recorder",
            "usr/share/wayland-sessions/kylver.desktop",
            "usr/lib/systemd/user/kylver.service",
            "usr/lib/systemd/user/xdg-desktop-portal-kylver.service",
            "usr/lib/systemd/user-preset/90-kylver.preset",
            "usr/share/xdg-desktop-portal/portals/kylver.portal",
            "usr/share/xdg-desktop-portal/kylver-portals.conf",
            "usr/share/kylver/input.toml",
            "usr/share/nvidia/nvidia-application-profiles-rc.d/50-kylver.json",
            "etc/pam.d/kylver-lock",
        ],
    );
}

pub(crate) fn install_preview(stdout: &str) {
    assert_contains(
        stdout,
        &[
            "wayland-sessions/kylver.desktop",
            "share/kylver/input.toml",
            "xdg-desktop-portal-kylver.service",
            "lib/systemd/user-preset/90-kylver.preset",
            "org.freedesktop.impl.portal.desktop.kylver.service",
            "share/xdg-desktop-portal/portals/kylver.portal",
            "share/xdg-desktop-portal/kylver-portals.conf",
            "share/nvidia/nvidia-application-profiles-rc.d/50-kylver.json",
            "etc/pam.d/kylver-lock",
        ],
    );
}

fn assert_desktop_widgets_staged(pkgdir: &Path) {
    assert!(
        pkgdir
            .join("usr/share/kylver/types/kylver-desktop.d.luau")
            .is_file()
    );
    for ext in [
        "kylver.tide",
        "kylver.desktop-monitor",
        "kylver.desktop-motif",
    ] {
        for file in ["manifest.toml", "init.luau"] {
            let path = pkgdir
                .join("usr/share/kylver/extensions")
                .join(ext)
                .join(file);
            assert!(path.is_file(), "missing staged {path:?}");
        }
    }
}
