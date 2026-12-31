// SPDX-License-Identifier: MIT

use crate::host::config_health::{ConfigFileKind, create_reset_backup};
use crate::host::{
    HostResult, KylverSettingsHost, LiveSettingsHost, LuauConfigEntry, ReloadAllReport,
    ReloadStatus, ReloadSubsystem, ResetSelection, SettingsDiagnostics, SubsystemReloadOutcome,
    copy_theme_file_on_edit,
};
use kylver_luau::WorkspaceLayoutConfig;
use kylver_protocol::ipc::{
    CompositorSnapshot, ControlRequest, ControlResponse, DecorationCommand, HdrCommand,
    InputCommand, IpcError, ThemeCommand, send_request,
};
use kylver_services::{
    EditorTarget, ShellConfig, detect_editor_display_name_with_terminal,
    detect_terminal_display_name, open_in_editor_with_terminal as services_open_in_editor,
};
use kylver_tokens::{user_theme_path, user_themes_dir};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub(in crate::host) fn luau_configs(host: &LiveSettingsHost) -> Vec<LuauConfigEntry> {
    let cfg_root = host.config_root();
    let mut entries = Vec::new();

    // Keybinds workflow
    let user_wf = cfg_root.join("workflows/keybinds");
    let wf_custom = user_wf.join("keybinds.luau").is_file();
    entries.push(LuauConfigEntry {
        id: "kylver.keybinds".to_owned(),
        name: "Keybinds Workflow".to_owned(),
        kind: "workflow".to_owned(),
        is_user_override: wf_custom,
        target: EditorTarget::BundledPlugin {
            bundled_dir: LiveSettingsHost::find_bundled_subdir("workflows", "keybinds"),
            user_dir: user_wf,
            entry_file: "keybinds.luau".to_owned(),
        },
    });

    // Layouts (bundled + user plugins)
    for layout in host.list_layouts() {
        entries.push(LuauConfigEntry {
            id: layout.id,
            name: layout.name,
            kind: "layout".to_owned(),
            is_user_override: layout.is_override || !layout.is_bundled,
            target: layout.script_target,
        });
    }

    // Decorations
    for deco in host.list_decorations() {
        entries.push(LuauConfigEntry {
            id: deco.id,
            name: deco.name,
            kind: "decoration".to_owned(),
            is_user_override: deco.is_custom,
            target: deco.editor_target,
        });
    }

    entries
}

pub(in crate::host) fn open_in_editor(
    host: &LiveSettingsHost,
    target: &EditorTarget,
) -> HostResult<String> {
    let general = host.shell_config().general;
    let outcome = services_open_in_editor(
        target,
        general.editor.as_deref(),
        general.terminal.as_deref(),
    )
    .map_err(|err| format!("Could not open editor: {err}"))?;
    if outcome.created_user_copy {
        Ok(format!(
            "Created user override at {} (opened in {})",
            outcome.path.display(),
            outcome.editor.display_name
        ))
    } else {
        Ok(format!(
            "Opened {} in {}",
            outcome.path.display(),
            outcome.editor.display_name
        ))
    }
}

pub(in crate::host) fn open_theme_in_editor(
    host: &LiveSettingsHost,
    source_path: &Path,
) -> HostResult<String> {
    let user_dir = user_themes_dir().unwrap_or_else(|| host.config_root().join("themes"));
    let (dest, created) = copy_theme_file_on_edit(source_path, &user_dir)?;
    let general = host.shell_config().general;
    let outcome = services_open_in_editor(
        &EditorTarget::File(dest),
        general.editor.as_deref(),
        general.terminal.as_deref(),
    )
    .map_err(|err| format!("Could not open editor: {err}"))?;
    if created {
        Ok(format!(
            "Created user theme override at {} (opened in {})",
            outcome.path.display(),
            outcome.editor.display_name
        ))
    } else {
        Ok(format!(
            "Opened {} in {}",
            outcome.path.display(),
            outcome.editor.display_name
        ))
    }
}

struct DiagnosticPaths {
    config_dir: PathBuf,
    theme_path: PathBuf,
    themes_dir: PathBuf,
    shell_config_path: PathBuf,
    keybinds_path: PathBuf,
    layouts_config_path: PathBuf,
    pins_path: PathBuf,
    sync_config_path: PathBuf,
    sync_dir: PathBuf,
    hdr_config_path: PathBuf,
}

fn diagnostic_paths(host: &LiveSettingsHost) -> DiagnosticPaths {
    let config_dir = host.config_root();
    DiagnosticPaths {
        theme_path: host
            .service_paths
            .user_theme
            .clone()
            .or_else(user_theme_path)
            .unwrap_or_else(|| config_dir.join("theme.toml")),
        themes_dir: user_themes_dir().unwrap_or_else(|| config_dir.join("themes")),
        shell_config_path: host
            .service_paths
            .shell_config
            .clone()
            .unwrap_or_else(|| config_dir.join("shell.toml")),
        keybinds_path: host
            .keybinds_path
            .clone()
            .unwrap_or_else(|| config_dir.join("keybinds.toml")),
        layouts_config_path: host
            .layouts_config_path
            .clone()
            .unwrap_or_else(|| config_dir.join("layouts.toml")),
        pins_path: host
            .service_paths
            .pins
            .clone()
            .unwrap_or_else(|| config_dir.join("pins.toml")),
        sync_config_path: host
            .sync_config_path
            .clone()
            .unwrap_or_else(|| config_dir.join("sync.toml")),
        sync_dir: config_dir.join("sync"),
        hdr_config_path: config_dir.join("hdr.toml"),
        config_dir,
    }
}

pub(in crate::host) fn diagnostics(host: &LiveSettingsHost) -> SettingsDiagnostics {
    let snap = host.theme_snapshot();
    let cfg = host.shell_config();
    let comp = host.query_compositor_status();
    let notifications_status = host.notifications_status();
    let shell_ownership_mode = comp.as_ref().and_then(|s| s.shell_ownership_mode.clone());
    let shell_disable_reason = comp.as_ref().and_then(|s| s.shell_disable_reason.clone());
    let (compositor_connected, active_layout, available_layouts) = layouts(comp);
    let paths = diagnostic_paths(host);

    SettingsDiagnostics {
        compositor_connected,
        socket_path: host.socket_path.display().to_string(),
        active_layout,
        available_layouts,
        active_decoration: snap.tokens.decoration.clone(),
        bar_hidden: bar_hidden(host),
        stay_awake: stay_awake(host),
        portal_is_light: snap.tokens.is_light,
        portal_accent_hex: snap.tokens.surface.accent.to_hex_rgb(),
        detected_editor: detect_editor_display_name_with_terminal(
            cfg.general.editor.as_deref(),
            cfg.general.terminal.as_deref(),
        ),
        detected_terminal: detect_terminal_display_name(cfg.general.terminal.as_deref()),
        notifications_status,
        shell_ownership_mode,
        shell_disable_reason,
        workflows_dir: paths.config_dir.join("workflows"),
        layouts_dir: paths.config_dir.join("layouts"),
        decorations_dir: paths.config_dir.join("decorations"),
        extensions_dir: paths.config_dir.join("extensions"),
        sync_config_path: paths.sync_config_path,
        sync_dir: paths.sync_dir,
        hdr_config_path: paths.hdr_config_path,
        config_dir: paths.config_dir,
        theme_path: paths.theme_path,
        themes_dir: paths.themes_dir,
        shell_config_path: paths.shell_config_path,
        keybinds_path: paths.keybinds_path,
        layouts_config_path: paths.layouts_config_path,
        pins_path: paths.pins_path,
    }
}

pub(in crate::host) fn run_system_diagnostics(
    host: &LiveSettingsHost,
) -> kylver_protocol::ipc::DiagnosticReport {
    if let Ok(ControlResponse::Ok {
        data: Some(data), ..
    }) = send_request(&host.socket_path, &ControlRequest::Diagnostics)
        && let Ok(report) = serde_json::from_value::<kylver_protocol::ipc::DiagnosticReport>(data)
    {
        return report;
    }
    kylver_services::diagnostics::run_diagnostics(
        kylver_services::diagnostics::DiagnosticsOptions::from_env(),
    )
}

pub(in crate::host) fn reload_all_report(host: &LiveSettingsHost) -> ReloadAllReport {
    let compositor = combine_reload_statuses(
        combine_reload_statuses(
            send_labeled_reload(host, &ControlRequest::LayoutReload, "layouts"),
            send_labeled_reload(
                host,
                &ControlRequest::Decoration {
                    command: DecorationCommand::Reload,
                },
                "decorations",
            ),
        ),
        send_labeled_reload(
            host,
            &ControlRequest::Hdr {
                command: HdrCommand::Reload,
            },
            "hdr",
        ),
    );
    let shell_ipc = send_reload_request(host, &ControlRequest::ShellReload);
    let sync_status = match host.sync_reload_plugins() {
        Ok(()) => ReloadStatus::Ok,
        Err(err) if is_unreachable_message(&err) => ReloadStatus::Unreachable(err),
        Err(err) => ReloadStatus::Failed(err),
    };
    let shell = match (&shell_ipc, &sync_status) {
        (ReloadStatus::Unreachable(_), ReloadStatus::Ok) => shell_ipc,
        _ => combine_reload_statuses(shell_ipc, sync_status),
    };
    let workflows = send_reload_request(host, &ControlRequest::WorkflowReload);
    let input = send_reload_request(
        host,
        &ControlRequest::Input {
            command: InputCommand::Reload,
        },
    );
    let _ = host.theme_store.reload();
    let theme = send_reload_request(
        host,
        &ControlRequest::Theme {
            command: ThemeCommand::Reload,
        },
    );

    ReloadAllReport {
        outcomes: vec![
            SubsystemReloadOutcome::new(ReloadSubsystem::Compositor, compositor),
            SubsystemReloadOutcome::new(ReloadSubsystem::Shell, shell),
            SubsystemReloadOutcome::new(ReloadSubsystem::Workflows, workflows),
            SubsystemReloadOutcome::new(ReloadSubsystem::Input, input),
            SubsystemReloadOutcome::new(ReloadSubsystem::Theme, theme),
        ],
    }
}

pub(in crate::host) fn reload_all(host: &LiveSettingsHost) -> HostResult {
    reload_all_report(host).into_result()
}

fn send_reload_request(host: &LiveSettingsHost, req: &ControlRequest) -> ReloadStatus {
    match send_request(&host.socket_path, req) {
        Ok(ControlResponse::Ok { .. }) => ReloadStatus::Ok,
        Ok(ControlResponse::Err { message }) => {
            if is_unreachable_message(&message) {
                ReloadStatus::Unreachable(message)
            } else {
                ReloadStatus::Failed(message)
            }
        }
        Err(IpcError::Connect { source, .. }) => ReloadStatus::Unreachable(source.to_string()),
        Err(err) => ReloadStatus::Failed(err.to_string()),
    }
}

fn send_labeled_reload(host: &LiveSettingsHost, req: &ControlRequest, part: &str) -> ReloadStatus {
    match send_reload_request(host, req) {
        ReloadStatus::Ok => ReloadStatus::Ok,
        ReloadStatus::Unreachable(msg) => ReloadStatus::Unreachable(msg),
        ReloadStatus::Failed(msg) => ReloadStatus::Failed(format!("{part}: {msg}")),
    }
}

fn is_unreachable_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("not connected")
        || lower.contains("not reachable")
        || lower.contains("unavailable")
}

fn combine_reload_statuses(first: ReloadStatus, second: ReloadStatus) -> ReloadStatus {
    match (first, second) {
        (ReloadStatus::Ok, other) | (other, ReloadStatus::Ok) => other,
        (ReloadStatus::Unreachable(a), ReloadStatus::Unreachable(b)) => {
            ReloadStatus::Unreachable(join_unique_reasons(a, b))
        }
        (a, b) => {
            let reason_a = a.reason().unwrap_or_default().to_owned();
            let reason_b = b.reason().unwrap_or_default().to_owned();
            ReloadStatus::Failed(join_unique_reasons(reason_a, reason_b))
        }
    }
}

fn join_unique_reasons(a: String, b: String) -> String {
    if a == b || b.is_empty() {
        a
    } else if a.is_empty() {
        b
    } else {
        format!("{a}; {b}")
    }
}

pub(in crate::host) fn reset_defaults(host: &LiveSettingsHost, scope: Option<&str>) -> HostResult {
    match scope {
        Some("appearance") => host.reset_theme_overrides(),
        Some("bar") => {
            let mut cfg = host.shell_config();
            cfg.bar = kylver_services::BarConfig::default();
            host.save_shell_config(&cfg)?;
            if host.theme_snapshot().tokens.bar_background_color.is_some() {
                host.save_bar_background_color(None)?;
            }
            Ok(())
        }
        Some("bar_layout") => {
            let mut cfg = host.shell_config();
            cfg.bar.layout = None;
            host.save_shell_config(&cfg)
        }
        Some("launcher") => {
            let mut cfg = host.shell_config();
            cfg.launcher = kylver_services::LauncherConfig::default();
            host.save_shell_config(&cfg)
        }
        Some("notifications") => {
            let mut cfg = host.shell_config();
            cfg.notifications = kylver_services::NotificationsConfig::default();
            cfg.osd = kylver_services::OsdConfig::default();
            host.save_shell_config(&cfg)
        }
        Some("keybinds") => host.reset_all_keybinds(),
        None => reset_selected_defaults(host, ResetSelection::default()).map(|_| ()),
        Some(other) => Err(format!("Unknown reset scope `{other}`")),
    }
}

pub(in crate::host) fn reset_selected_defaults(
    host: &LiveSettingsHost,
    selection: ResetSelection,
) -> HostResult<Option<PathBuf>> {
    if !selection.any_selected() {
        return Ok(None);
    }
    if selection.shell {
        host.guard_config_write(ConfigFileKind::Shell)?;
    }
    if selection.keybinds {
        host.guard_config_write(ConfigFileKind::Keybinds)?;
    }

    let targets = selected_backup_targets(host, selection);
    let backup_root = host.config_root().join("backups");
    let backup_dir = create_reset_backup(&backup_root, &targets)?;

    apply_selected_resets(host, selection)
        .map_err(|err| with_backup_hint(err, backup_dir.as_deref()))?;
    Ok(backup_dir)
}

fn selected_backup_targets(
    host: &LiveSettingsHost,
    selection: ResetSelection,
) -> Vec<(&'static str, PathBuf)> {
    let candidates = [
        (
            selection.theme_overrides,
            "theme.toml",
            host.service_paths
                .user_theme
                .clone()
                .or_else(user_theme_path),
        ),
        (
            selection.shell,
            "shell.toml",
            host.service_paths.shell_config.clone(),
        ),
        (
            selection.keybinds,
            "keybinds.toml",
            host.keybinds_path.clone(),
        ),
        (
            selection.layouts,
            "layouts.toml",
            host.layouts_config_path.clone(),
        ),
    ];
    candidates
        .into_iter()
        .filter_map(|(selected, name, path)| selected.then_some(path?).map(|p| (name, p)))
        .collect()
}

fn apply_selected_resets(host: &LiveSettingsHost, selection: ResetSelection) -> HostResult {
    // Intentionally preserves hardware display calibration (`[[outputs]]` in `hdr.toml`
    // and `monitors.toml`); per-section reset buttons handle HDR calibration explicitly.
    if selection.theme_overrides {
        host.reset_theme_overrides()?;
    }
    if selection.shell {
        host.save_shell_config(&ShellConfig::default())?;
    }
    if selection.keybinds {
        host.reset_all_keybinds()?;
    }
    if selection.layouts
        && let Some(path) = host.layouts_config_path.as_deref()
    {
        WorkspaceLayoutConfig::default()
            .save_atomic(path)
            .map_err(|err| format!("Failed to reset layouts.toml: {err}"))?;
    }
    Ok(())
}

fn with_backup_hint(err: String, backup_dir: Option<&Path>) -> String {
    match backup_dir {
        Some(dir) => format!(
            "{err}. Previous config files were backed up to {} for recovery.",
            dir.display()
        ),
        None => err,
    }
}

pub(in crate::host) use super::focus::focus_settings_window;

pub(in crate::host) fn resolve_font_families(
    host: &LiveSettingsHost,
    sans: Option<&str>,
    mono: Option<&str>,
) -> Option<(String, String)> {
    let fonts = host.shell_fonts?;
    let families = kylver_kit::Families::new(
        sans.unwrap_or(kylver_kit::DEFAULT_UI_FONT_FAMILY),
        mono.unwrap_or(kylver_kit::DEFAULT_MONO_FONT_FAMILY),
    );
    Some(fonts.families_for_look(&families))
}

fn bar_hidden(host: &LiveSettingsHost) -> bool {
    host.dispatch_shell_settings("bar-state", Vec::new())
        .ok()
        .flatten()
        .and_then(|v| v.get("hidden").and_then(Value::as_bool))
        .unwrap_or_else(|| host.cached_bar_hidden.lock().map(|g| *g).unwrap_or(false))
}

fn stay_awake(host: &LiveSettingsHost) -> bool {
    host.dispatch_shell_settings("idle-status", Vec::new())
        .ok()
        .flatten()
        .and_then(|v| {
            v.get("stay_awake")
                .or_else(|| v.get("stayAwake"))
                .and_then(Value::as_bool)
        })
        .unwrap_or_else(|| host.cached_stay_awake.lock().map(|g| *g).unwrap_or(false))
}

fn layouts(comp: Option<CompositorSnapshot>) -> (bool, String, Vec<String>) {
    match comp {
        Some(status) => {
            let active = status
                .outputs
                .iter()
                .find(|o| o.focused)
                .or_else(|| status.outputs.first())
                .map(|o| o.active_layout.clone())
                .unwrap_or_default();
            (true, active, status.available_layouts)
        }
        None => (
            false,
            "kylver.master".to_owned(),
            crate::host::default_layouts(),
        ),
    }
}
