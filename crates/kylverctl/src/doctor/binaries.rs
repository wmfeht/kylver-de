// SPDX-License-Identifier: MIT

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::{CheckStatus, DoctorCheck, DoctorContext};

pub(super) const REQUIRED_BINARIES: &[&str] =
    &["kylver", "kylver-shell", "kylver-settings", "kylverctl"];

pub(super) const OPTIONAL_BINARIES: &[&str] = &[
    "Xwayland",
    "wl-copy",
    "wl-paste",
    "ffmpeg",
    "dbus-update-activation-environment",
    "systemctl",
    "gnome-keyring-daemon",
];

struct BinaryGroup {
    id: &'static str,
    names: &'static [&'static str],
    success: &'static str,
    missing_status: CheckStatus,
    missing_label: &'static str,
    none_found: &'static str,
    remediation: &'static str,
}

const REQUIRED: BinaryGroup = BinaryGroup {
    id: "binaries.required",
    names: REQUIRED_BINARIES,
    success: "required Kylver binaries found and executable",
    missing_status: CheckStatus::Fail,
    missing_label: "Missing required binaries",
    none_found: "No required Kylver binaries found on PATH",
    remediation: "Install Kylver binaries (`mise run install-local` or system package) and ensure their bin directory is in PATH",
};

const OPTIONAL: BinaryGroup = BinaryGroup {
    id: "binaries.optional",
    names: OPTIONAL_BINARIES,
    success: "optional session helper binaries found",
    missing_status: CheckStatus::Warn,
    missing_label: "Missing optional tools",
    none_found: "No optional helper binaries found on PATH",
    remediation: "Install missing optional packages for XWayland, Wayland clipboard, screen recording, systemd/D-Bus activation, and keyring support",
};

pub(super) fn check_binaries(ctx: &DoctorContext) -> Vec<DoctorCheck> {
    let shell_binary_optional =
        !ctx.shell_process_config.enabled && !ctx.lock_process_config.builtin_locker;
    vec![
        check_required_binaries(&ctx.path_dirs, shell_binary_optional),
        check_group(&OPTIONAL, &ctx.path_dirs),
    ]
}

fn check_required_binaries(path_dirs: &[PathBuf], shell_binary_optional: bool) -> DoctorCheck {
    let (found, missing) = locate_binaries(REQUIRED.names, path_dirs);
    let shell_missing_optional = shell_binary_optional && missing.contains(&"kylver-shell");
    let required_missing: Vec<&'static str> = missing
        .into_iter()
        .filter(|&bin| !(shell_binary_optional && bin == "kylver-shell"))
        .collect();

    if required_missing.is_empty() {
        let required_count = if shell_missing_optional {
            REQUIRED.names.len() - 1
        } else {
            REQUIRED.names.len()
        };
        let summary = if shell_missing_optional {
            format!(
                "All {required_count} {} (kylver-shell absent; optional while [shell] enabled = false and [lock] builtin_locker = false)",
                REQUIRED.success
            )
        } else {
            format!("All {required_count} {}", REQUIRED.success)
        };
        let detail = if shell_missing_optional {
            let mut parts = found;
            parts.push(
                "kylver-shell=absent (optional: [shell] enabled = false and [lock] builtin_locker = false)"
                    .to_owned(),
            );
            Some(parts.join(", "))
        } else {
            Some(found.join(", "))
        };
        DoctorCheck {
            id: REQUIRED.id,
            category: "binaries",
            status: CheckStatus::Pass,
            summary,
            detail,
            remediation: None,
        }
    } else {
        let detail = if shell_missing_optional {
            format!(
                "{}; kylver-shell absent (optional: [shell] enabled = false and [lock] builtin_locker = false)",
                found_detail(&found, REQUIRED.none_found)
            )
        } else {
            found_detail(&found, REQUIRED.none_found)
        };
        DoctorCheck {
            id: REQUIRED.id,
            category: "binaries",
            status: REQUIRED.missing_status,
            summary: format!(
                "{}: {}",
                REQUIRED.missing_label,
                required_missing.join(", ")
            ),
            detail: Some(detail),
            remediation: Some(REQUIRED.remediation.to_owned()),
        }
    }
}

fn check_group(group: &BinaryGroup, path_dirs: &[PathBuf]) -> DoctorCheck {
    let (found, missing) = locate_binaries(group.names, path_dirs);
    if missing.is_empty() {
        DoctorCheck {
            id: group.id,
            category: "binaries",
            status: CheckStatus::Pass,
            summary: format!("All {} {}", group.names.len(), group.success),
            detail: Some(found.join(", ")),
            remediation: None,
        }
    } else {
        DoctorCheck {
            id: group.id,
            category: "binaries",
            status: group.missing_status,
            summary: format!("{}: {}", group.missing_label, missing.join(", ")),
            detail: Some(found_detail(&found, group.none_found)),
            remediation: Some(group.remediation.to_owned()),
        }
    }
}

fn locate_binaries(
    names: &[&'static str],
    path_dirs: &[PathBuf],
) -> (Vec<String>, Vec<&'static str>) {
    let mut found = Vec::new();
    let mut missing = Vec::new();
    for &bin in names {
        if let Some(path) = find_executable(bin, path_dirs) {
            found.push(format!("{bin}={}", path.display()));
        } else {
            missing.push(bin);
        }
    }
    (found, missing)
}

fn found_detail(found: &[String], none_found: &str) -> String {
    if found.is_empty() {
        none_found.to_owned()
    } else {
        format!("Found: {}", found.join(", "))
    }
}

fn find_executable(name: &str, path_dirs: &[PathBuf]) -> Option<PathBuf> {
    for dir in path_dirs {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
}
