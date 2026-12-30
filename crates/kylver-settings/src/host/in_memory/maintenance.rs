// SPDX-License-Identifier: MIT

use crate::host::{
    HostResult, InMemorySettingsHost, KylverSettingsHost, LuauConfigEntry, ReloadAllReport,
    ReloadSubsystem, ResetSelection, SettingsDiagnostics, default_bar_layout,
};
use kylver_services::{EditorTarget, ShellConfig};
use std::path::{Path, PathBuf};

pub(in crate::host) fn luau_configs(_host: &InMemorySettingsHost) -> Vec<LuauConfigEntry> {
    vec![
        LuauConfigEntry {
            id: "kylver.keybinds".to_owned(),
            name: "Keybinds Workflow".to_owned(),
            kind: "workflow".to_owned(),
            is_user_override: false,
            target: EditorTarget::BundledPlugin {
                bundled_dir: PathBuf::from("/usr/share/kylver/workflows/keybinds"),
                user_dir: PathBuf::from("/virtual/config/kylver/workflows/keybinds"),
                entry_file: "keybinds.luau".to_owned(),
            },
        },
        LuauConfigEntry {
            id: "kylver.master".to_owned(),
            name: "Master".to_owned(),
            kind: "layout".to_owned(),
            is_user_override: false,
            target: EditorTarget::BundledPlugin {
                bundled_dir: PathBuf::from("/usr/share/kylver/layouts/master"),
                user_dir: PathBuf::from("/virtual/config/kylver/layouts/master"),
                entry_file: "layout.luau".to_owned(),
            },
        },
        LuauConfigEntry {
            id: "kylver.dwindle".to_owned(),
            name: "Dwindle".to_owned(),
            kind: "layout".to_owned(),
            is_user_override: false,
            target: EditorTarget::BundledPlugin {
                bundled_dir: PathBuf::from("/usr/share/kylver/layouts/dwindle"),
                user_dir: PathBuf::from("/virtual/config/kylver/layouts/dwindle"),
                entry_file: "layout.luau".to_owned(),
            },
        },
        LuauConfigEntry {
            id: "kylver.scroll".to_owned(),
            name: "Scroll".to_owned(),
            kind: "layout".to_owned(),
            is_user_override: false,
            target: EditorTarget::BundledPlugin {
                bundled_dir: PathBuf::from("/usr/share/kylver/layouts/scroll"),
                user_dir: PathBuf::from("/virtual/config/kylver/layouts/scroll"),
                entry_file: "layout.luau".to_owned(),
            },
        },
        LuauConfigEntry {
            id: "kylver.floating".to_owned(),
            name: "Floating".to_owned(),
            kind: "layout".to_owned(),
            is_user_override: false,
            target: EditorTarget::BundledPlugin {
                bundled_dir: PathBuf::from("/usr/share/kylver/layouts/floating"),
                user_dir: PathBuf::from("/virtual/config/kylver/layouts/floating"),
                entry_file: "layout.luau".to_owned(),
            },
        },
    ]
}

pub(in crate::host) fn open_in_editor(
    host: &InMemorySettingsHost,
    target: &EditorTarget,
) -> HostResult<String> {
    let mut g = host.lock();
    g.editor_opens.push(target.clone());
    Ok("Opened in test editor".to_owned())
}

pub(in crate::host) fn open_theme_in_editor(
    host: &InMemorySettingsHost,
    source_path: &Path,
) -> HostResult<String> {
    let virtual_user_dir = PathBuf::from("/virtual/config/kylver/themes");
    let file_name = source_path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| n.to_ascii_lowercase().ends_with(".toml"))
        .ok_or_else(|| format!("Invalid theme path: {}", source_path.display()))?;
    let already_in_user = source_path
        .parent()
        .is_some_and(|parent| parent == virtual_user_dir);
    let (dest, created) = if already_in_user {
        (source_path.to_path_buf(), false)
    } else {
        (virtual_user_dir.join(file_name), true)
    };
    let mut g = host.lock();
    g.editor_opens.push(EditorTarget::File(dest.clone()));
    if created {
        Ok(format!(
            "Created user theme override at {} (opened in test editor)",
            dest.display()
        ))
    } else {
        Ok(format!("Opened {} in test editor", dest.display()))
    }
}

pub(in crate::host) fn diagnostics(host: &InMemorySettingsHost) -> SettingsDiagnostics {
    let g = host.lock();
    let root = PathBuf::from("/virtual/config/kylver");
    let detected_terminal = g
        .shell_config
        .general
        .terminal
        .clone()
        .unwrap_or_else(|| "foot".to_owned());
    let terminal_label = kylver_services::launcher::actions::parse_exec_argv(&detected_terminal)
        .into_iter()
        .next()
        .map(|program| {
            Path::new(&program)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(&program)
                .to_owned()
        })
        .unwrap_or_else(|| detected_terminal.clone());
    let detected_editor = g
        .shell_config
        .general
        .editor
        .clone()
        .unwrap_or_else(|| format!("nvim ({terminal_label})"));
    SettingsDiagnostics {
        compositor_connected: true,
        socket_path: "/virtual/runtime/kylver-wayland-0.sock".to_owned(),
        active_layout: g.active_layout.clone(),
        available_layouts: crate::host::default_layouts(),
        active_decoration: g.theme_snapshot.tokens.decoration.clone(),
        bar_hidden: g.bar_hidden,
        stay_awake: g.stay_awake,
        portal_is_light: g.theme_snapshot.tokens.is_light,
        portal_accent_hex: g.theme_snapshot.tokens.surface.accent.to_hex_rgb(),
        detected_editor,
        detected_terminal,
        notifications_status: g.notifications_status.clone(),
        shell_ownership_mode: g.shell_ownership_mode.clone(),
        shell_disable_reason: g.shell_disable_reason.clone(),
        theme_path: root.join("theme.toml"),
        themes_dir: root.join("themes"),
        shell_config_path: root.join("shell.toml"),
        keybinds_path: root.join("keybinds.toml"),
        layouts_config_path: root.join("layouts.toml"),
        pins_path: root.join("pins.toml"),
        workflows_dir: root.join("workflows"),
        layouts_dir: root.join("layouts"),
        decorations_dir: root.join("decorations"),
        extensions_dir: root.join("extensions"),
        sync_config_path: root.join("sync.toml"),
        sync_dir: root.join("sync"),
        hdr_config_path: root.join("hdr.toml"),
        config_dir: root,
    }
}

pub(in crate::host) fn reload_all_report(host: &InMemorySettingsHost) -> ReloadAllReport {
    let override_report = {
        let mut g = host.lock();
        g.reload_all_calls = g.reload_all_calls.saturating_add(1);
        g.reload_all_report_override.clone()
    };
    let _ = host.hdr_reload();
    override_report.unwrap_or_else(|| ReloadAllReport::all_ok(&ReloadSubsystem::ALL))
}

pub(in crate::host) fn reload_all(host: &InMemorySettingsHost) -> HostResult {
    reload_all_report(host).into_result()
}

pub(in crate::host) fn reset_defaults(
    host: &InMemorySettingsHost,
    scope: Option<&str>,
) -> HostResult {
    {
        let mut g = host.lock();
        g.reset_defaults_calls.push(scope.map(str::to_owned));
    }
    match scope {
        Some("appearance") => host.reset_theme_overrides(),
        Some("bar") => {
            let clear_bar_bg = {
                let mut g = host.lock();
                g.shell_config.bar = kylver_services::BarConfig::default();
                g.shell_config.bar.layout = Some(default_bar_layout());
                g.theme_snapshot.tokens.bar_background_color.is_some()
            };
            if clear_bar_bg {
                return host.save_bar_background_color(None);
            }
            Ok(())
        }
        Some("bar_layout") => {
            let mut g = host.lock();
            g.shell_config.bar.layout = Some(default_bar_layout());
            Ok(())
        }
        Some("launcher") => {
            let mut g = host.lock();
            g.shell_config.launcher = kylver_services::LauncherConfig::default();
            Ok(())
        }
        Some("notifications") => {
            let mut g = host.lock();
            g.shell_config.notifications = kylver_services::NotificationsConfig::default();
            g.shell_config.osd = kylver_services::OsdConfig::default();
            Ok(())
        }
        Some("keybinds") => host.reset_all_keybinds(),
        None => reset_selected_defaults(host, ResetSelection::default()).map(|_| ()),
        Some(other) => Err(format!("Unknown reset scope `{other}`")),
    }
}

pub(in crate::host) fn reset_selected_defaults(
    host: &InMemorySettingsHost,
    selection: ResetSelection,
) -> HostResult<Option<PathBuf>> {
    if !selection.any_selected() {
        return Ok(None);
    }
    let backup_dir = {
        let mut g = host.lock();
        g.reset_selected_calls.push(selection);
        PathBuf::from("/virtual/config/kylver/backups/reset-test")
    };
    if selection.theme_overrides {
        host.reset_theme_overrides()?;
    }
    if selection.shell {
        let mut g = host.lock();
        g.shell_config = ShellConfig::default();
        g.shell_config.bar.layout = Some(default_bar_layout());
    }
    if selection.keybinds {
        host.reset_all_keybinds()?;
    }
    if selection.layouts {
        let mut g = host.lock();
        g.active_layout = "kylver.master".to_owned();
    }
    Ok(Some(backup_dir))
}

pub(in crate::host) fn focus_settings_window(_host: &InMemorySettingsHost) -> HostResult {
    Ok(())
}

pub(in crate::host) fn resolve_font_families(
    _host: &InMemorySettingsHost,
    sans: Option<&str>,
    mono: Option<&str>,
) -> Option<(String, String)> {
    Some((
        sans.unwrap_or(kylver_kit::DEFAULT_UI_FONT_FAMILY)
            .to_owned(),
        mono.unwrap_or(kylver_kit::DEFAULT_MONO_FONT_FAMILY)
            .to_owned(),
    ))
}

pub(in crate::host) fn run_system_diagnostics(
    host: &InMemorySettingsHost,
) -> kylver_protocol::ipc::DiagnosticReport {
    let mut g = host.lock_diagnostics();
    g.run_calls += 1;
    if let Some(report) = g.report_override.clone() {
        return report;
    }
    kylver_protocol::ipc::DiagnosticReport::from_checks(
        vec![kylver_protocol::ipc::DiagnosticCheck {
            id: "audio.pipewire".to_owned(),
            category: "audio".to_owned(),
            name: "PipeWire".to_owned(),
            requirement: kylver_protocol::ipc::DiagnosticRequirement::Required,
            status: kylver_protocol::ipc::DiagnosticStatus::Ok,
            version: Some("1.2.0".to_owned()),
            summary: "PipeWire reachable (1 sink(s), 1 source(s))".to_owned(),
            detail: None,
            remediation: None,
            duration_ms: 8,
        }],
        8,
    )
}
