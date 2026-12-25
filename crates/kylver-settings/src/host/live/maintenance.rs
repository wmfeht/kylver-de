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
    InputCommand, IpcError, ThemeCommand, WindowSummary, send_request,
};
use kylver_services::{
    EditorTarget, ShellConfig, detect_editor_display_name,
    open_in_editor as services_open_in_editor,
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
    let configured = host.shell_config().general.editor;
    let outcome = services_open_in_editor(target, configured.as_deref())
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
    let configured = host.shell_config().general.editor;
    let outcome = services_open_in_editor(&EditorTarget::File(dest), configured.as_deref())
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

pub(in crate::host) fn diagnostics(host: &LiveSettingsHost) -> SettingsDiagnostics {
    let snap = host.theme_snapshot();
    let cfg = host.shell_config();
    let comp = host.query_compositor_status();
    let notifications_status = host.notifications_status();

    let bar_hidden = bar_hidden(host);
    let stay_awake = stay_awake(host);

    let config_dir = host.config_root();
    let theme_path = host
        .service_paths
        .user_theme
        .clone()
        .or_else(user_theme_path)
        .unwrap_or_else(|| config_dir.join("theme.toml"));
    let themes_dir = user_themes_dir().unwrap_or_else(|| config_dir.join("themes"));
    let shell_config_path = host
        .service_paths
        .shell_config
        .clone()
        .unwrap_or_else(|| config_dir.join("shell.toml"));
    let keybinds_path = host
        .keybinds_path
        .clone()
        .unwrap_or_else(|| config_dir.join("keybinds.toml"));
    let layouts_config_path = host
        .layouts_config_path
        .clone()
        .unwrap_or_else(|| config_dir.join("layouts.toml"));
    let pins_path = host
        .service_paths
        .pins
        .clone()
        .unwrap_or_else(|| config_dir.join("pins.toml"));

    let (compositor_connected, active_layout, available_layouts) = layouts(comp);

    let sync_config_path = host
        .sync_config_path
        .clone()
        .unwrap_or_else(|| config_dir.join("sync.toml"));
    let sync_dir = config_dir.join("sync");
    let hdr_config_path = config_dir.join("hdr.toml");

    SettingsDiagnostics {
        compositor_connected,
        socket_path: host.socket_path.display().to_string(),
        active_layout,
        available_layouts,
        active_decoration: snap.tokens.decoration.clone(),
        bar_hidden,
        stay_awake,
        portal_is_light: snap.tokens.is_light,
        portal_accent_hex: snap.tokens.surface.accent.to_hex_rgb(),
        detected_editor: detect_editor_display_name(cfg.general.editor.as_deref()),
        notifications_status,
        workflows_dir: config_dir.join("workflows"),
        layouts_dir: config_dir.join("layouts"),
        decorations_dir: config_dir.join("decorations"),
        extensions_dir: config_dir.join("extensions"),
        sync_config_path,
        sync_dir,
        hdr_config_path,
        config_dir,
        theme_path,
        themes_dir,
        shell_config_path,
        keybinds_path,
        layouts_config_path,
        pins_path,
    }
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
            host.save_shell_config(&cfg)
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsWindowTarget {
    Visible(u64),
    Stashed(u64),
}

fn select_settings_window_target(windows: &[WindowSummary]) -> Option<SettingsWindowTarget> {
    if let Some(win) = windows
        .iter()
        .find(|w| !w.stashed && w.app_id == crate::APP_ID)
    {
        return Some(SettingsWindowTarget::Visible(win.id));
    }
    windows
        .iter()
        .find(|w| w.stashed && w.app_id == crate::APP_ID)
        .map(|w| SettingsWindowTarget::Stashed(w.id))
}

pub(in crate::host) fn focus_settings_window(host: &LiveSettingsHost) -> HostResult {
    let status = host
        .query_compositor_status_result()
        .map_err(|err| format!("Could not query compositor windows to activate Settings: {err}"))?;
    let target = select_settings_window_target(&status.windows).ok_or_else(|| {
        "No Kylver Settings window was found in the compositor; restart Settings and try again"
            .to_owned()
    })?;
    let (action_label, req) = match target {
        SettingsWindowTarget::Visible(id) => ("focus", ControlRequest::WindowFocus { id }),
        SettingsWindowTarget::Stashed(id) => {
            ("restore", ControlRequest::UnstashWindow { id: Some(id) })
        }
    };
    match host.send_ipc(&req) {
        Ok(ControlResponse::Ok { .. }) => Ok(()),
        Ok(ControlResponse::Err { message }) => Err(format!(
            "Failed to {action_label} Kylver Settings window: {message}"
        )),
        Err(err) => Err(format!(
            "Failed to {action_label} Kylver Settings window: {err}"
        )),
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_protocol::ipc::{read_request, write_response};
    use kylver_services::ServicePaths;
    use std::os::unix::net::UnixListener;
    use std::thread;

    fn mock_window(id: u64, app_id: &str, stashed: bool) -> WindowSummary {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "app_id": app_id,
            "workspace_id": 1,
            "stashed": stashed,
        }))
        .expect("window summary")
    }

    fn status_payload(windows: Vec<WindowSummary>) -> Value {
        serde_json::to_value(CompositorSnapshot {
            windows,
            ..CompositorSnapshot::default()
        })
        .expect("compositor snapshot json")
    }

    fn run_mock_compositor(
        sock_path: PathBuf,
        windows: Vec<WindowSummary>,
        action_reply: ControlResponse,
    ) -> thread::JoinHandle<Vec<ControlRequest>> {
        let listener = UnixListener::bind(&sock_path).expect("bind mock compositor socket");
        thread::spawn(move || {
            let mut seen = Vec::new();
            for step in 0..2 {
                let (mut stream, _) = listener.accept().expect("accept");
                let req = read_request(&stream).expect("read request");
                let resp = if step == 0 {
                    ControlResponse::ok_data("status", status_payload(windows.clone()))
                } else {
                    action_reply.clone()
                };
                seen.push(req);
                write_response(&mut stream, &resp).expect("write response");
            }
            seen
        })
    }

    #[test]
    fn select_settings_window_target_prefers_visible_over_stashed() {
        let windows = vec![
            mock_window(1, "other.App", false),
            mock_window(2, crate::APP_ID, true),
            mock_window(3, crate::APP_ID, false),
        ];
        assert_eq!(
            select_settings_window_target(&windows),
            Some(SettingsWindowTarget::Visible(3))
        );
        assert_eq!(
            select_settings_window_target(&[mock_window(2, crate::APP_ID, true)]),
            Some(SettingsWindowTarget::Stashed(2))
        );
        assert_eq!(
            select_settings_window_target(&[mock_window(1, "other.App", false)]),
            None
        );
    }

    fn exercise_focus_case(
        windows: Vec<WindowSummary>,
        action_reply: ControlResponse,
    ) -> (HostResult, Vec<ControlRequest>) {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let sock = tmp.path().join("comp.sock");
        let server = run_mock_compositor(sock.clone(), windows, action_reply);
        let host = LiveSettingsHost::with_service_paths(
            ServicePaths::in_dir(tmp.path()),
            None,
            sock,
            None,
        );
        let result = focus_settings_window(&host);
        let seen = server.join().expect("mock server");
        (result, seen)
    }

    #[test]
    fn focus_settings_window_focuses_visible_unstashes_stashed_and_propagates_error() {
        let (visible_res, visible_seen) = exercise_focus_case(
            vec![
                mock_window(10, crate::APP_ID, true),
                mock_window(20, crate::APP_ID, false),
            ],
            ControlResponse::ok("Focused window 20"),
        );
        assert!(visible_res.is_ok(), "unexpected error: {visible_res:?}");
        assert!(matches!(visible_seen[0], ControlRequest::Status));
        assert!(matches!(
            visible_seen[1],
            ControlRequest::WindowFocus { id: 20 }
        ));

        let (stash_res, stash_seen) = exercise_focus_case(
            vec![mock_window(11, crate::APP_ID, true)],
            ControlResponse::ok("Unstashed window 11 to workspace 3"),
        );
        assert!(stash_res.is_ok(), "unexpected error: {stash_res:?}");
        assert!(matches!(stash_seen[0], ControlRequest::Status));
        assert!(matches!(
            stash_seen[1],
            ControlRequest::UnstashWindow { id: Some(11) }
        ));

        let (err_res, _) = exercise_focus_case(
            vec![mock_window(12, crate::APP_ID, true)],
            ControlResponse::err("session is locked"),
        );
        let err = err_res.expect_err("must surface unstash error");
        assert!(err.contains("restore"), "unexpected err: {err}");
        assert!(err.contains("session is locked"), "unexpected err: {err}");
    }

    #[test]
    fn focus_settings_window_errors_when_no_match_or_compositor_unreachable() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let missing_host = LiveSettingsHost::with_service_paths(
            ServicePaths::in_dir(tmp.path()),
            None,
            tmp.path().join("missing.sock"),
            None,
        );
        let unreachable =
            focus_settings_window(&missing_host).expect_err("unreachable compositor must fail");
        assert!(
            unreachable.contains("query compositor"),
            "unexpected err: {unreachable}"
        );

        let sock = tmp.path().join("empty.sock");
        let listener = UnixListener::bind(&sock).expect("bind empty mock");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let _ = read_request(&stream).expect("read status");
            write_response(
                &mut stream,
                &ControlResponse::ok_data("status", status_payload(Vec::new())),
            )
            .expect("write status");
        });
        let empty_host = LiveSettingsHost::with_service_paths(
            ServicePaths::in_dir(tmp.path()),
            None,
            sock,
            None,
        );
        let no_match = focus_settings_window(&empty_host).expect_err("missing window must fail");
        server.join().expect("empty mock");
        assert!(
            no_match.contains("No Kylver Settings window"),
            "unexpected err: {no_match}"
        );
    }
}
