// SPDX-License-Identifier: MIT

use std::fs;
use std::path::{Path, PathBuf};

use kylver_tokens::ThemeOverride;
use kylver_tokens::paths::{XdgEnv, kylver_data_file_candidates, kylver_layered_asset_dirs};

use super::{CheckStatus, DoctorCheck, DoctorContext};

pub(super) fn check_assets_config(ctx: &DoctorContext) -> Vec<DoctorCheck> {
    vec![
        check_bundled_assets(ctx),
        check_wayland_session_desktop(&ctx.wayland_sessions_dirs),
        check_user_theme_toml(&ctx.xdg_env),
        check_user_shell_toml(&ctx.xdg_env),
    ]
}

fn check_bundled_assets(ctx: &DoctorContext) -> DoctorCheck {
    let mut found = Vec::new();
    let mut missing = Vec::new();

    // Extensions need a non-empty directory.
    let ext_dirs =
        kylver_layered_asset_dirs(&ctx.xdg_env, "extensions", None, None, ctx.include_dev_tree);
    if let Some(dir) = ext_dirs.iter().rev().find(|dir| dir_has_entries(dir)) {
        found.push(format!("extensions={}", dir.display()));
    } else {
        missing.push("extensions/".to_owned());
    }

    for (group, name) in [
        ("layouts", "master"),
        ("decorations", "default"),
        ("workflows", "keybinds"),
    ] {
        if let Some(path) = find_asset(ctx, group, name, Path::exists) {
            found.push(format!("{group}/{name}={}", path.display()));
        } else {
            missing.push(format!("{group}/{name}"));
        }
    }

    if let Some(path) = find_asset(ctx, "types", "kylver-shell.d.luau", Path::is_file) {
        found.push(format!("types/kylver-shell.d.luau={}", path.display()));
    } else {
        missing.push("types/kylver-shell.d.luau".to_owned());
    }

    if missing.is_empty() {
        DoctorCheck {
            id: "assets_config.bundled_assets",
            category: "assets_config",
            status: CheckStatus::Pass,
            summary: "All 5 bundled Kylver asset groups found".to_owned(),
            detail: Some(found.join(", ")),
            remediation: None,
        }
    } else {
        DoctorCheck {
            id: "assets_config.bundled_assets",
            category: "assets_config",
            status: CheckStatus::Fail,
            summary: format!("Missing bundled assets: {}", missing.join(", ")),
            detail: if found.is_empty() {
                None
            } else {
                Some(format!("Found: {}", found.join(", ")))
            },
            remediation: Some(
                "Run `mise run install-local` (or system package install) or ensure XDG_DATA_DIRS includes the Kylver share directory"
                    .to_owned(),
            ),
        }
    }
}

fn find_asset(
    ctx: &DoctorContext,
    group: &str,
    name: &str,
    matches: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    kylver_layered_asset_dirs(&ctx.xdg_env, group, None, None, ctx.include_dev_tree)
        .into_iter()
        .rev()
        .map(|dir| dir.join(name))
        .find(|path| matches(path))
}

fn dir_has_entries(dir: &Path) -> bool {
    fs::read_dir(dir)
        .ok()
        .is_some_and(|mut entries| entries.next().is_some())
}

fn check_wayland_session_desktop(wayland_sessions_dirs: &[PathBuf]) -> DoctorCheck {
    for dir in wayland_sessions_dirs {
        let candidate = dir.join("kylver.desktop");
        if candidate.is_file() {
            return match fs::read_to_string(&candidate) {
                Ok(_) => DoctorCheck {
                    id: "assets_config.wayland_session",
                    category: "assets_config",
                    status: CheckStatus::Pass,
                    summary: format!("Wayland session entry found at {}", candidate.display()),
                    detail: None,
                    remediation: None,
                },
                Err(err) => DoctorCheck {
                    id: "assets_config.wayland_session",
                    category: "assets_config",
                    status: CheckStatus::Warn,
                    summary: format!(
                        "Wayland session entry is unreadable: {}",
                        candidate.display()
                    ),
                    detail: Some(err.to_string()),
                    remediation: Some(format!("Ensure {} has mode 0644", candidate.display())),
                },
            };
        }
    }

    DoctorCheck {
        id: "assets_config.wayland_session",
        category: "assets_config",
        status: CheckStatus::Warn,
        summary: "Wayland session entry wayland-sessions/kylver.desktop not found".to_owned(),
        detail: Some(format!(
            "Searched: {}",
            wayland_sessions_dirs
                .iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
        remediation: Some(
            "Install via a system package or `cargo run -p xtask -- install --destdir ...` for display manager login integration"
                .to_owned(),
        ),
    }
}

fn check_user_theme_toml(xdg_env: &XdgEnv) -> DoctorCheck {
    let Some(config_dir) = xdg_env.kylver_config_dir() else {
        return DoctorCheck {
            id: "assets_config.theme_toml",
            category: "assets_config",
            status: CheckStatus::Warn,
            summary: "Could not resolve user config directory for theme.toml".to_owned(),
            detail: None,
            remediation: Some("Ensure HOME or XDG_CONFIG_HOME is set".to_owned()),
        };
    };

    let theme_path = config_dir.join("theme.toml");
    if matches!(
        fs::symlink_metadata(&theme_path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound
    ) {
        return DoctorCheck {
            id: "assets_config.theme_toml",
            category: "assets_config",
            status: CheckStatus::Pass,
            summary: "No user theme.toml override (using built-in preset defaults)".to_owned(),
            detail: Some(format!("Expected override path: {}", theme_path.display())),
            remediation: None,
        };
    }

    match ThemeOverride::from_toml_file(&theme_path) {
        Ok(_) => DoctorCheck {
            id: "assets_config.theme_toml",
            category: "assets_config",
            status: CheckStatus::Pass,
            summary: format!("User theme.toml syntax is valid ({})", theme_path.display()),
            detail: None,
            remediation: None,
        },
        Err(err) => DoctorCheck {
            id: "assets_config.theme_toml",
            category: "assets_config",
            status: CheckStatus::Fail,
            summary: format!("Invalid user theme.toml at {}", theme_path.display()),
            detail: Some(err.to_string()),
            remediation: Some(format!(
                "Fix TOML syntax or color token values in {}",
                theme_path.display()
            )),
        },
    }
}

fn check_user_shell_toml(xdg_env: &XdgEnv) -> DoctorCheck {
    let Some(config_dir) = xdg_env.kylver_config_dir() else {
        return DoctorCheck {
            id: "assets_config.shell_toml",
            category: "assets_config",
            status: CheckStatus::Warn,
            summary: "Could not resolve user config directory for shell.toml".to_owned(),
            detail: None,
            remediation: Some("Ensure HOME or XDG_CONFIG_HOME is set".to_owned()),
        };
    };

    let shell_path = config_dir.join("shell.toml");
    if matches!(
        fs::symlink_metadata(&shell_path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound
    ) {
        let data_default = kylver_data_file_candidates(xdg_env, "shell.toml")
            .into_iter()
            .rev()
            .find(|p| p.is_file());
        let detail = match data_default {
            Some(path) => format!(
                "User override absent ({}); data default found at {}",
                shell_path.display(),
                path.display()
            ),
            None => format!("Expected override path: {}", shell_path.display()),
        };
        return DoctorCheck {
            id: "assets_config.shell_toml",
            category: "assets_config",
            status: CheckStatus::Pass,
            summary: "No user shell.toml override (using built-in defaults)".to_owned(),
            detail: Some(detail),
            remediation: None,
        };
    }

    match fs::read_to_string(&shell_path) {
        Ok(contents) => DoctorCheck {
            id: "assets_config.shell_toml",
            category: "assets_config",
            status: CheckStatus::Pass,
            summary: format!(
                "User shell.toml is readable ({}, {} bytes)",
                shell_path.display(),
                contents.len()
            ),
            detail: None,
            remediation: None,
        },
        Err(err) => DoctorCheck {
            id: "assets_config.shell_toml",
            category: "assets_config",
            status: CheckStatus::Fail,
            summary: format!("Cannot read user shell.toml at {}", shell_path.display()),
            detail: Some(err.to_string()),
            remediation: Some(format!(
                "Verify file permissions and UTF-8 encoding of {}",
                shell_path.display()
            )),
        },
    }
}
