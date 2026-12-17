// SPDX-License-Identifier: MIT

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use super::{CheckStatus, DoctorCheck, DoctorContext};

pub(super) fn check_runtime_env(ctx: &DoctorContext, live_session: bool) -> Vec<DoctorCheck> {
    let xdg_runtime_check = check_xdg_runtime_dir(ctx.xdg_runtime_dir.as_deref());
    let session_vars_check = check_session_env_vars(ctx, live_session);
    let dbus_check = check_dbus_env_var(ctx.dbus_session_bus_address.as_deref());

    vec![xdg_runtime_check, session_vars_check, dbus_check]
}

fn check_xdg_runtime_dir(runtime_dir: Option<&Path>) -> DoctorCheck {
    let Some(dir) = runtime_dir.filter(|p| !p.as_os_str().is_empty()) else {
        return DoctorCheck {
            id: "runtime_env.xdg_runtime_dir",
            category: "runtime_env",
            status: CheckStatus::Fail,
            summary: "XDG_RUNTIME_DIR is not set".to_owned(),
            detail: None,
            remediation: Some(
                "Ensure pam_systemd or your session manager exports a private XDG_RUNTIME_DIR with mode 0700"
                    .to_owned(),
            ),
        };
    };

    let meta = match fs::metadata(dir) {
        Ok(meta) => meta,
        Err(err) => {
            return DoctorCheck {
                id: "runtime_env.xdg_runtime_dir",
                category: "runtime_env",
                status: CheckStatus::Fail,
                summary: format!("XDG_RUNTIME_DIR is inaccessible: {}", dir.display()),
                detail: Some(err.to_string()),
                remediation: Some(format!(
                    "Create {} owned by your user with mode 0700",
                    dir.display()
                )),
            };
        }
    };

    if !meta.is_dir() {
        return DoctorCheck {
            id: "runtime_env.xdg_runtime_dir",
            category: "runtime_env",
            status: CheckStatus::Fail,
            summary: format!("XDG_RUNTIME_DIR is not a directory: {}", dir.display()),
            detail: None,
            remediation: Some(format!(
                "Replace {} with a private directory (mode 0700)",
                dir.display()
            )),
        };
    }

    check_runtime_permissions(dir, meta.permissions().mode() & 0o777)
}

fn check_runtime_permissions(dir: &Path, mode: u32) -> DoctorCheck {
    if mode != 0o700 {
        let exposure = if mode & 0o077 != 0 {
            "group/world accessible"
        } else {
            "unexpected owner permissions"
        };
        return DoctorCheck {
            id: "runtime_env.xdg_runtime_dir",
            category: "runtime_env",
            status: CheckStatus::Fail,
            summary: format!(
                "XDG_RUNTIME_DIR {} has mode {:04o} ({exposure}; expected 0700)",
                dir.display(),
                mode
            ),
            detail: Some(format!("Observed permissions: {:04o}", mode)),
            remediation: Some(format!("Run `chmod 0700 {}`", dir.display())),
        };
    }

    DoctorCheck {
        id: "runtime_env.xdg_runtime_dir",
        category: "runtime_env",
        status: CheckStatus::Pass,
        summary: format!("XDG_RUNTIME_DIR {} exists with mode 0700", dir.display()),
        detail: None,
        remediation: None,
    }
}

fn check_session_env_vars(ctx: &DoctorContext, live_session: bool) -> DoctorCheck {
    let wayland = ctx.wayland_display.as_deref().unwrap_or("<unset>");
    let x11 = ctx.display.as_deref().unwrap_or("<unset>");
    let sock_env = ctx
        .kylver_socket_env
        .as_deref()
        .map_or_else(|| "<unset>".to_owned(), |p| p.display().to_string());
    let desktop = ctx.xdg_current_desktop.as_deref().unwrap_or("<unset>");
    let session_type = ctx.xdg_session_type.as_deref().unwrap_or("<unset>");

    let detail = format!(
        "WAYLAND_DISPLAY={wayland}, DISPLAY={x11}, KYLVER_SOCKET={sock_env}, XDG_CURRENT_DESKTOP={desktop}, XDG_SESSION_TYPE={session_type}"
    );

    if !live_session {
        return DoctorCheck {
            id: "runtime_env.session",
            category: "runtime_env",
            status: CheckStatus::Pass,
            summary: "Session display/desktop variables inspected (no live Kylver session)"
                .to_owned(),
            detail: Some(detail),
            remediation: None,
        };
    }

    let mut warnings = Vec::new();
    if ctx.wayland_display.is_none() {
        warnings.push("WAYLAND_DISPLAY is unset");
    }
    let has_kylver_desktop = ctx
        .xdg_current_desktop
        .as_deref()
        .is_some_and(|val| val.split(':').any(|segment| segment == "kylver"));
    if !has_kylver_desktop {
        warnings.push("XDG_CURRENT_DESKTOP is not `kylver`");
    }
    if ctx.xdg_session_type.as_deref() != Some("wayland") {
        warnings.push("XDG_SESSION_TYPE is not `wayland`");
    }

    if warnings.is_empty() {
        DoctorCheck {
            id: "runtime_env.session",
            category: "runtime_env",
            status: CheckStatus::Pass,
            summary: format!(
                "Live session environment configured (WAYLAND_DISPLAY={wayland}, XDG_CURRENT_DESKTOP={desktop})"
            ),
            detail: Some(detail),
            remediation: None,
        }
    } else {
        DoctorCheck {
            id: "runtime_env.session",
            category: "runtime_env",
            status: CheckStatus::Warn,
            summary: format!("Live session environment issues: {}", warnings.join("; ")),
            detail: Some(detail),
            remediation: Some(
                "Launch Kylver via `kylver --session` or `kylver-session.target` so desktop environment variables are exported"
                    .to_owned(),
            ),
        }
    }
}

fn check_dbus_env_var(dbus_addr: Option<&str>) -> DoctorCheck {
    match dbus_addr.filter(|s| !s.trim().is_empty()) {
        Some(addr) => DoctorCheck {
            id: "runtime_env.dbus",
            category: "runtime_env",
            status: CheckStatus::Pass,
            summary: "DBUS_SESSION_BUS_ADDRESS is set".to_owned(),
            detail: Some(addr.to_owned()),
            remediation: None,
        },
        None => DoctorCheck {
            id: "runtime_env.dbus",
            category: "runtime_env",
            status: CheckStatus::Warn,
            summary: "DBUS_SESSION_BUS_ADDRESS is not set".to_owned(),
            detail: None,
            remediation: Some(
                "Start the session with systemd user D-Bus activation or `dbus-run-session`"
                    .to_owned(),
            ),
        },
    }
}
