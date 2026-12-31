// SPDX-License-Identifier: MIT

use super::{
    BINARIES, BUNDLED_ASSET_DIRS, DBUS_TEMPLATES, EnvPaths, InstallLayout, MANAGED_MARKER,
    NVIDIA_PROFILE_SRC, Path, Result, SYSTEMD_PRESET_SRC, SYSTEMD_UNITS, Write,
};

pub(super) fn binaries(
    source_bin_dir: &Path,
    layout: &InstallLayout,
    out: &mut dyn Write,
) -> Result<()> {
    for bin in BINARIES {
        writeln!(
            out,
            "[dry-run] Would install binary: {} -> {} (0755)",
            source_bin_dir.join(bin).display(),
            layout.install_bin_dir.join(bin).display()
        )?;
    }
    Ok(())
}

pub(super) fn assets(repo_root: &Path, layout: &InstallLayout, out: &mut dyn Write) -> Result<()> {
    writeln!(
        out,
        "[dry-run] Would install license and third-party notices in {}",
        layout.license_dir.display()
    )?;
    for (rel_src, dest_subdir) in BUNDLED_ASSET_DIRS {
        if let Some(user_config_dir) = &layout.user_config_dir {
            writeln!(
                out,
                "[dry-run] Would atomically sync directory: {} -> {} (preserving {})",
                repo_root.join(rel_src).display(),
                layout.install_kylver_data_dir.join(dest_subdir).display(),
                user_config_dir.display()
            )?;
        } else {
            writeln!(
                out,
                "[dry-run] Would atomically sync directory: {} -> {}",
                repo_root.join(rel_src).display(),
                layout.install_kylver_data_dir.join(dest_subdir).display()
            )?;
        }
    }
    writeln!(
        out,
        "[dry-run] Would install reference input config: {} -> {} (0644)",
        repo_root.join("data/input.toml").display(),
        layout.install_kylver_data_dir.join("input.toml").display()
    )?;
    writeln!(
        out,
        "[dry-run] Would install managed desktop entry: {} -> {} (0644)",
        repo_root.join("data/kylver-settings.desktop").display(),
        layout
            .applications_dir
            .join("kylver-settings.desktop")
            .display()
    )?;
    if let Some(ws_dir) = &layout.wayland_sessions_dir {
        writeln!(
            out,
            "[dry-run] Would install Wayland session entry: {} -> {} (0644)",
            repo_root.join("data/kylver.desktop").display(),
            ws_dir.join("kylver.desktop").display()
        )?;
    } else {
        writeln!(
            out,
            "[dry-run] Note: display managers read /usr/share/wayland-sessions/kylver.desktop; use `--destdir` or a system package for login-manager integration."
        )?;
    }
    Ok(())
}

pub(super) fn services(
    repo_root: &Path,
    layout: &InstallLayout,
    out: &mut dyn Write,
) -> Result<()> {
    for (rel_src, unit_name, _) in SYSTEMD_UNITS {
        writeln!(
            out,
            "[dry-run] Would install managed systemd unit ({MANAGED_MARKER}): {} -> {} (0644)",
            repo_root.join(rel_src).display(),
            layout.systemd_user_dir.join(unit_name).display()
        )?;
    }
    if let Some(preset_path) = &layout.systemd_user_preset_path {
        writeln!(
            out,
            "[dry-run] Would install systemd user preset: {} -> {} (0644)",
            repo_root.join(SYSTEMD_PRESET_SRC).display(),
            preset_path.display()
        )?;
    }
    for (rel_src, dbus_name) in DBUS_TEMPLATES {
        writeln!(
            out,
            "[dry-run] Would install managed D-Bus activation file ({MANAGED_MARKER}): {} -> {} (0644)",
            repo_root.join(rel_src).display(),
            layout.dbus_services_dir.join(dbus_name).display()
        )?;
    }
    writeln!(
        out,
        "[dry-run] Would install managed portal descriptor ({MANAGED_MARKER}): {} -> {} (0644)",
        repo_root.join("data/kylver.portal").display(),
        layout.portal_backends_dir.join("kylver.portal").display()
    )?;
    writeln!(
        out,
        "[dry-run] Would install managed portal config ({MANAGED_MARKER}): {} -> {} (0644)",
        repo_root.join("data/kylver-portals.conf").display(),
        layout
            .portal_config_dir
            .join("kylver-portals.conf")
            .display()
    )?;
    if let Some(profile_path) = &layout.nvidia_profile_path {
        writeln!(
            out,
            "[dry-run] Would install NVIDIA application profile: {} -> {} (0644)",
            repo_root.join(NVIDIA_PROFILE_SRC).display(),
            profile_path.display()
        )?;
    }
    if let Some(pam_path) = &layout.pam_service_path {
        writeln!(
            out,
            "[dry-run] Would install PAM lock-screen policy: {} -> {} (0644)",
            repo_root.join("data/pam/kylver-lock").display(),
            pam_path.display()
        )?;
    } else {
        writeln!(
            out,
            "[dry-run] Note: system PAM policy installs to /etc/pam.d/kylver-lock via `--destdir`/system packaging; when absent, `kylver-shell --locker` automatically falls back to /etc/pam.d/login."
        )?;
    }
    Ok(())
}

pub(super) fn local_services(
    enable_systemd: bool,
    env_paths: &EnvPaths,
    out: &mut dyn Write,
) -> Result<()> {
    writeln!(out, "[dry-run] Would run: systemctl --user daemon-reload")?;
    if enable_systemd {
        if let (false, Some(reason)) = env_paths.shell_enabled() {
            writeln!(
                out,
                "[dry-run] Would run: systemctl --user enable kylver.service (skipping kylver-shell.service: disabled via {reason})"
            )?;
        } else {
            writeln!(
                out,
                "[dry-run] Would run: systemctl --user enable kylver.service kylver-shell.service"
            )?;
        }
    }
    Ok(())
}

pub(super) fn complete(out: &mut dyn Write) -> Result<()> {
    writeln!(out, "[dry-run] Dry run complete; no changes were made.")?;
    Ok(())
}

pub(super) fn removal(out: &mut dyn Write, bin_dir: &Path, kylver_data_dir: &Path) -> Result<()> {
    writeln!(out, "[dry-run] Would run: systemctl --user daemon-reload")?;
    for bin in BINARIES {
        writeln!(
            out,
            "[dry-run] Would remove binary: {}",
            bin_dir.join(bin).display()
        )?;
    }
    writeln!(
        out,
        "[dry-run] Would remove bundled data directory: {}",
        kylver_data_dir.display()
    )?;
    Ok(())
}

pub(super) fn config(out: &mut dyn Write, kylver_config_dir: &Path, purge: bool) -> Result<()> {
    if purge {
        writeln!(
            out,
            "[dry-run] Would purge user config directory: {}",
            kylver_config_dir.display()
        )?;
    } else {
        writeln!(
            out,
            "[dry-run] Would preserve user config directory: {} (pass --purge-config to remove)",
            kylver_config_dir.display()
        )?;
    }
    complete(out)
}
