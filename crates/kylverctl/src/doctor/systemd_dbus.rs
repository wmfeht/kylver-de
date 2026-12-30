// SPDX-License-Identifier: MIT

use std::fs;
use std::path::PathBuf;

use super::{CheckStatus, DoctorCheck, DoctorContext};
use crate::shell_control::is_dev_null_symlink;

pub(super) fn check_systemd_dbus(ctx: &DoctorContext) -> Vec<DoctorCheck> {
    let shell_enabled = ctx.shell_process_config.enabled;
    vec![
        check_session_target(&ctx.systemd_user_dirs),
        check_compositor_service(&ctx.systemd_user_dirs),
        check_shell_service(&ctx.systemd_user_dirs, shell_enabled),
        check_notifications_dbus(&ctx.dbus_service_dirs, shell_enabled),
    ]
}

const INSTALL_UNITS: &str =
    "Install systemd user units via `mise run install-local` or system package";

struct UnitFile {
    name: &'static str,
    id: &'static str,
    install_hint: &'static str,
}

impl UnitFile {
    fn read(&self, dirs: &[PathBuf]) -> Result<(PathBuf, String), DoctorCheck> {
        let path = dirs
            .iter()
            .map(|dir| dir.join(self.name))
            .find(|p| p.is_file());
        let Some(path) = path else {
            return Err(DoctorCheck {
                id: self.id,
                category: "systemd_dbus",
                status: CheckStatus::Warn,
                summary: format!("{} is not installed", self.name),
                detail: Some(format!("Searched: {}", format_dir_list(dirs))),
                remediation: Some(self.install_hint.to_owned()),
            });
        };

        let contents = fs::read_to_string(&path).map_err(|err| DoctorCheck {
            id: self.id,
            category: "systemd_dbus",
            status: CheckStatus::Fail,
            summary: format!("Cannot read {} at {}", self.name, path.display()),
            detail: Some(err.to_string()),
            remediation: Some(format!("Ensure {} is readable (mode 0644)", path.display())),
        })?;
        Ok((path, contents))
    }
}

fn check_session_target(systemd_user_dirs: &[PathBuf]) -> DoctorCheck {
    let unit = UnitFile {
        name: "kylver-session.target",
        id: "systemd_dbus.session_target",
        install_hint: INSTALL_UNITS,
    };
    match unit.read(systemd_user_dirs) {
        Ok((path, _)) => DoctorCheck {
            id: unit.id,
            category: "systemd_dbus",
            status: CheckStatus::Pass,
            summary: format!("kylver-session.target installed at {}", path.display()),
            detail: None,
            remediation: None,
        },
        Err(check) => check,
    }
}

fn check_compositor_service(systemd_user_dirs: &[PathBuf]) -> DoctorCheck {
    let unit = UnitFile {
        name: "kylver.service",
        id: "systemd_dbus.compositor_service",
        install_hint: INSTALL_UNITS,
    };
    let (path, contents) = match unit.read(systemd_user_dirs) {
        Ok(file) => file,
        Err(check) => return check,
    };

    let has_external_shell = active_unit_directives(&contents)
        .into_iter()
        .any(|directive| match directive {
            ("Service", "ExecStart", value) => contains_token(value, "--external-shell"),
            _ => false,
        });

    if has_external_shell {
        DoctorCheck {
            id: unit.id,
            category: "systemd_dbus",
            status: CheckStatus::Pass,
            summary: format!(
                "kylver.service installed with --external-shell ({})",
                path.display()
            ),
            detail: None,
            remediation: None,
        }
    } else {
        DoctorCheck {
            id: unit.id,
            category: "systemd_dbus",
            status: CheckStatus::Warn,
            summary: format!(
                "kylver.service omits --external-shell (double-spawn risk: {})",
                path.display()
            ),
            detail: Some(
                "Without `--external-shell` in ExecStart=, kylver spawns kylver-shell internally while systemd also starts kylver-shell.service"
                    .to_owned(),
            ),
            remediation: Some(
                "Add `--external-shell` to ExecStart= in kylver.service or reinstall via `mise run install-local`"
                    .to_owned(),
            ),
        }
    }
}

fn check_shell_service(systemd_user_dirs: &[PathBuf], shell_enabled: bool) -> DoctorCheck {
    let unit = UnitFile {
        name: "kylver-shell.service",
        id: "systemd_dbus.shell_service",
        install_hint: INSTALL_UNITS,
    };
    if !shell_enabled {
        let installed = find_first_entry(systemd_user_dirs, unit.name);
        let summary = match installed {
            Some(path) => format!(
                "kylver-shell.service check skipped ([shell] enabled = false; {})",
                path.display()
            ),
            None => "kylver-shell.service absent (ok: [shell] enabled = false)".to_owned(),
        };
        return DoctorCheck {
            id: unit.id,
            category: "systemd_dbus",
            status: CheckStatus::Pass,
            summary,
            detail: None,
            remediation: None,
        };
    }

    let (path, contents) = match unit.read(systemd_user_dirs) {
        Ok(file) => file,
        Err(check) => return check,
    };

    let missing = missing_shell_directives(&contents);
    if missing.is_empty() {
        DoctorCheck {
            id: unit.id,
            category: "systemd_dbus",
            status: CheckStatus::Pass,
            summary: format!(
                "kylver-shell.service installed with MALLOC_ARENA_MAX=2 and Conflicts= ({})",
                path.display()
            ),
            detail: None,
            remediation: None,
        }
    } else {
        DoctorCheck {
            id: unit.id,
            category: "systemd_dbus",
            status: CheckStatus::Warn,
            summary: format!(
                "kylver-shell.service is missing {} ({})",
                missing.join(" and "),
                path.display()
            ),
            detail: Some(
                "Recommended directives prevent glibc arena RSS growth and avoid conflicts with external notification daemons (mako, dunst, swaync)"
                    .to_owned(),
            ),
            remediation: Some(
                "Add `Environment=MALLOC_ARENA_MAX=2` in [Service] and `Conflicts=mako.service dunst.service swaync.service` in [Unit], or reinstall via `mise run install-local`"
                    .to_owned(),
            ),
        }
    }
}

fn missing_shell_directives(contents: &str) -> Vec<&'static str> {
    let mut has_malloc_arena = false;
    let mut has_conflicts = false;
    for directive in active_unit_directives(contents) {
        match directive {
            ("Service", "Environment", value) if contains_token(value, "MALLOC_ARENA_MAX=2") => {
                has_malloc_arena = true;
            }
            ("Unit", "Conflicts", value) if !value.trim().is_empty() => has_conflicts = true,
            _ => {}
        }
    }

    let mut missing = Vec::new();
    if !has_malloc_arena {
        missing.push("Environment=MALLOC_ARENA_MAX=2");
    }
    if !has_conflicts {
        missing.push("notification Conflicts=");
    }
    missing
}

fn contains_token(value: &str, expected: &str) -> bool {
    value
        .split_whitespace()
        .any(|tok| tok.trim_matches(['"', '\'']) == expected)
}

fn check_notifications_dbus(dbus_service_dirs: &[PathBuf], shell_enabled: bool) -> DoctorCheck {
    let unit = UnitFile {
        name: "org.kylver.Notifications.service",
        id: "systemd_dbus.notifications_dbus",
        install_hint: "Install D-Bus activation files via `mise run install-local` or system package",
    };
    let first_entry = find_first_entry(dbus_service_dirs, unit.name);
    if !shell_enabled {
        return check_notifications_dbus_disabled(unit.id, first_entry.as_deref());
    }
    if let Some(ref path) = first_entry
        && is_dev_null_symlink(path)
    {
        return DoctorCheck {
            id: unit.id,
            category: "systemd_dbus",
            status: CheckStatus::Warn,
            summary: format!(
                "org.kylver.Notifications.service is shadowed via /dev/null while [shell] enabled = true ({})",
                path.display()
            ),
            detail: None,
            remediation: Some(
                "Run `kylverctl shell enable` to remove the /dev/null shadow symlink".to_owned(),
            ),
        };
    }

    let (path, contents) = match unit.read(dbus_service_dirs) {
        Ok(file) => file,
        Err(check) => return check,
    };

    let claims_notifications_bus =
        active_unit_directives(&contents)
            .into_iter()
            .any(|(section, key, value)| {
                section == "D-BUS Service"
                    && key == "Name"
                    && value.trim() == "org.freedesktop.Notifications"
            });

    if claims_notifications_bus {
        DoctorCheck {
            id: unit.id,
            category: "systemd_dbus",
            status: CheckStatus::Pass,
            summary: format!(
                "org.kylver.Notifications.service installed at {}",
                path.display()
            ),
            detail: None,
            remediation: None,
        }
    } else {
        DoctorCheck {
            id: unit.id,
            category: "systemd_dbus",
            status: CheckStatus::Warn,
            summary: format!(
                "org.kylver.Notifications.service does not declare Name=org.freedesktop.Notifications ({})",
                path.display()
            ),
            detail: None,
            remediation: Some(
                "Reinstall D-Bus activation files via `mise run install-local`".to_owned(),
            ),
        }
    }
}

fn active_unit_directives(contents: &str) -> Vec<(&str, &str, &str)> {
    let mut section = "";
    let mut out = Vec::new();
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if let Some(inner) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = inner.trim();
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            out.push((section, key.trim(), value.trim()));
        }
    }
    out
}

fn format_dir_list(dirs: &[PathBuf]) -> String {
    if dirs.is_empty() {
        "<none>".to_owned()
    } else {
        dirs.iter()
            .map(|d| d.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn check_notifications_dbus_disabled(
    id: &'static str,
    first_entry: Option<&std::path::Path>,
) -> DoctorCheck {
    match first_entry {
        Some(path) if is_dev_null_symlink(path) => DoctorCheck {
            id,
            category: "systemd_dbus",
            status: CheckStatus::Pass,
            summary: format!(
                "org.kylver.Notifications.service shadowed via /dev/null ({}; [shell] enabled = false)",
                path.display()
            ),
            detail: None,
            remediation: None,
        },
        Some(path) => DoctorCheck {
            id,
            category: "systemd_dbus",
            status: CheckStatus::Pass,
            summary: format!(
                "org.kylver.Notifications.service present, ignored while [shell] enabled = false ({})",
                path.display()
            ),
            detail: Some(
                "Run `kylverctl shell disable` to shadow or remove D-Bus activation for org.freedesktop.Notifications"
                    .to_owned(),
            ),
            remediation: None,
        },
        None => DoctorCheck {
            id,
            category: "systemd_dbus",
            status: CheckStatus::Pass,
            summary: "org.kylver.Notifications.service absent (ok: [shell] enabled = false)"
                .to_owned(),
            detail: None,
            remediation: None,
        },
    }
}

fn find_first_entry(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    dirs.iter()
        .map(|dir| dir.join(name))
        .find(|path| fs::symlink_metadata(path).is_ok())
}
