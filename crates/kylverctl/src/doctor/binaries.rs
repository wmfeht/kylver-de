// SPDX-License-Identifier: MIT

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::{CheckStatus, DoctorCheck, DoctorContext};

/// Required Kylver workspace binaries that must exist and be executable on `PATH`.
pub(super) const REQUIRED_BINARIES: &[&str] =
    &["kylver", "kylver-shell", "kylver-settings", "kylverctl"];

/// Optional runtime helper binaries that unlock XWayland, clipboard, capture, session env sync,
/// systemd user units, and secret keyring integration.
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
    vec![
        check_group(&REQUIRED, &ctx.path_dirs),
        check_group(&OPTIONAL, &ctx.path_dirs),
    ]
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
