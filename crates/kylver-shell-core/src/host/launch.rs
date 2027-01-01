// SPDX-License-Identifier: MIT

use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use kylver_services::ShellSnapshot;
use kylver_services::launcher::actions::{
    detect_terminal_command_with_config, missing_terminal_message, parse_exec_argv,
};
use kylver_services::launcher::{LauncherActionKind, MenuItem, MenuKind};

use super::transport::HostTransport;
use super::{DesktopAppLaunchResult, Displays, HostRuntime, LaunchOutcome};

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn launch_app_with_gpu(
        &mut self,
        req: super::launcher::LaunchAppRequest,
        discrete_gpu: bool,
    ) {
        let super::launcher::LaunchAppRequest {
            program,
            args,
            terminal,
            desktop_id,
        } = req;
        let env_overrides =
            resolve_app_offload_env(&self.latest_snapshot, desktop_id.as_deref(), discrete_gpu);
        self.launch_seq = self.launch_seq.wrapping_add(1);
        let seq = self.launch_seq;
        let reply_tx = self.launch_reply_tx.clone();
        let hub = self.hub.clone();
        #[cfg(test)]
        let launch_override = self.launch_override.clone();
        let displays = self.displays();
        let configured_terminal = self.latest_snapshot.config.general.terminal.clone();
        drop(self.hub.spawn_blocking(move || {
            let app = AppCommand {
                program: &program,
                args: &args,
                terminal,
                configured_terminal: configured_terminal.as_deref(),
            };
            #[cfg(test)]
            let result = match launch_override {
                Some(ref f) => f("app", &program, terminal),
                None => spawn_desktop_app_scoped_with_env(
                    desktop_id.as_deref().unwrap_or(&program),
                    app,
                    &displays,
                    &env_overrides,
                ),
            };
            #[cfg(not(test))]
            let result = spawn_desktop_app_scoped_with_env(
                desktop_id.as_deref().unwrap_or(&program),
                app,
                &displays,
                &env_overrides,
            );
            let error = match result {
                Ok(()) => {
                    if let Some(id) = desktop_id.as_deref().filter(|s| !s.trim().is_empty()) {
                        let _ = hub.record_launcher_activation(id);
                    }
                    None
                }
                Err(err) => {
                    tracing::warn!(target: super::LOG_TARGET, program = %program, error = %err, "failed to launch app");
                    Some(err)
                }
            };
            if let Some(tx) = reply_tx {
                let _ = tx.send(LaunchOutcome::Launch(super::LaunchResult {
                    seq,
                    kind: "app",
                    target: program,
                    terminal,
                    error,
                    missing_file: false,
                }));
            }
        }));
    }

    pub(super) fn displays(&self) -> Displays {
        let comp = self.latest_snapshot.compositor.raw();
        let wayland_display =
            (!comp.wayland_display.is_empty()).then(|| comp.wayland_display.clone());
        let xwayland_display = comp.xwayland_display.clone();
        Displays {
            wayland_display,
            xwayland_display,
        }
    }

    fn spawn_desktop_app_async(
        &self,
        request_id: Option<u64>,
        target_workspace: u32,
        entry: ResolvedDesktopApp,
    ) {
        let (resolved_id, program, args, terminal) = entry.resolved;
        let env_overrides = if entry.prefers_dgpu {
            offload_env_for_snapshot(&self.latest_snapshot)
        } else {
            Vec::new()
        };
        let displays = self.displays();
        let configured_terminal = self.latest_snapshot.config.general.terminal.clone();
        let reply_tx = self.launch_reply_tx.clone();
        tracing::info!(
            target: super::LOG_TARGET,
            desktop_id = %resolved_id,
            target_workspace,
            program = %program,
            terminal,
            "launching desktop app requested via kylver_shell_v1.launch_desktop_app"
        );
        self.hub.spawn_blocking(move || {
            let app = AppCommand {
                program: &program,
                args: &args,
                terminal,
                configured_terminal: configured_terminal.as_deref(),
            };
            let error = match spawn_desktop_app_scoped_with_env(
                &resolved_id,
                app,
                &displays,
                &env_overrides,
            ) {
                Ok(()) => None,
                Err(err) => {
                    tracing::warn!(
                        target: super::LOG_TARGET,
                        desktop_id = %resolved_id,
                        program = %program,
                        error = %err,
                        "failed to launch desktop app from overview ghost card"
                    );
                    Some(err)
                }
            };
            if let (Some(req_id), Some(tx)) = (request_id, reply_tx) {
                let _ = tx.send(LaunchOutcome::DesktopApp(DesktopAppLaunchResult {
                    request_id: req_id,
                    error,
                }));
            }
        });
    }

    fn report_missing_desktop_app(
        &mut self,
        request_id: Option<u64>,
        desktop_id: &str,
        target_workspace: u32,
    ) {
        tracing::warn!(
            target: super::LOG_TARGET,
            %desktop_id,
            target_workspace,
            "cannot launch desktop app requested by compositor: no matching entry in launcher catalog"
        );
        if let Some(req_id) = request_id {
            let _ = self.wayland.launch_desktop_app_result(
                req_id,
                false,
                &format!("No matching launcher entry for `{desktop_id}`"),
            );
        }
    }

    pub(super) fn handle_launch_desktop_app(
        &mut self,
        request_id: Option<u64>,
        desktop_id: &str,
        target_workspace: u32,
    ) {
        let Some(entry) = resolve_desktop_app_launch_with_gpu(&self.latest_snapshot, desktop_id)
        else {
            self.report_missing_desktop_app(request_id, desktop_id, target_workspace);
            return;
        };

        #[cfg(test)]
        if let Some(ref recorder) = self.launched_desktop_apps {
            let (resolved_id, program, args, terminal) = entry.resolved;
            recorder.lock().expect("launched_desktop_apps lock").push((
                resolved_id,
                target_workspace,
                program,
                args,
                terminal,
            ));
            if let Some(req_id) = request_id {
                let _ = self.wayland.launch_desktop_app_result(req_id, true, "");
            }
            return;
        }

        self.spawn_desktop_app_async(request_id, target_workspace, entry);
    }
}

#[derive(Clone, Copy)]
pub(super) struct AppCommand<'a> {
    pub(super) program: &'a str,
    pub(super) args: &'a [String],
    pub(super) terminal: bool,
    pub(super) configured_terminal: Option<&'a str>,
}

static HOST_SPAWNED_CHILDREN: Mutex<Vec<Child>> = Mutex::new(Vec::new());
pub(super) fn reap_host_children() {
    let mut guard = HOST_SPAWNED_CHILDREN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain_mut(|child| matches!(child.try_wait(), Ok(None)));
}

pub(super) fn build_detached_app_command(
    app: AppCommand<'_>,
    displays: &Displays,
) -> Result<Command, String> {
    if app.program.trim().is_empty() {
        return Err("empty program name".to_owned());
    }
    let cmd = if app.terminal {
        let (term_bin, term_args) = detect_terminal_command_with_config(app.configured_terminal)
            .ok_or_else(|| format!("no terminal emulator found. {}", missing_terminal_message()))?;
        let mut c = Command::new(term_bin);
        c.args(term_args).arg(app.program).args(app.args);
        c
    } else {
        let mut c = Command::new(app.program);
        c.args(app.args);
        c
    };
    Ok(configure_command(cmd, displays))
}

fn configure_command(mut cmd: Command, displays: &Displays) -> Command {
    let wayland_display = displays.wayland_display.as_deref();
    let xwayland_display = displays.xwayland_display.as_deref();
    // Strip `kylver-shell`'s private pre-authenticated `WAYLAND_SOCKET` env var so launched apps
    // (including `kylver-settings`) always open a fresh client connection via `WAYLAND_DISPLAY`
    // instead of attempting to reuse or clobber `kylver-shell`'s Wayland FD, and explicitly export
    // Kylver's live XWayland `DISPLAY` so X11 apps (Steam, Proton, legacy X11 tools) work on VT
    // and never leak an outer host `DISPLAY` in nested mode.
    cmd.env("XDG_SESSION_TYPE", "wayland")
        .env("MOZ_ENABLE_WAYLAND", "1")
        .env("ELECTRON_OZONE_PLATFORM_HINT", "auto")
        .env_remove("WAYLAND_SOCKET")
        .env_remove("MALLOC_ARENA_MAX")
        .env_remove("MALLOC_MMAP_THRESHOLD_")
        .env_remove("__GL_4718a5")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    // Do not leak Kylver's compositor-scoped `RUST_LOG` filter (e.g. `kylver=info,...` from
    // `mise.toml`) into launched Rust apps such as Discord Phoenix, which would otherwise silence
    // the app's own diagnostics and crash/error logs.
    if std::env::var("RUST_LOG")
        .ok()
        .is_some_and(|v| v.starts_with("kylver="))
    {
        cmd.env_remove("RUST_LOG");
    }
    if let Some(wd) = wayland_display.filter(|s| !s.is_empty()) {
        cmd.env("WAYLAND_DISPLAY", wd);
    }
    if let Some(xd) = xwayland_display.filter(|s| !s.is_empty()) {
        cmd.env("DISPLAY", xd);
    } else {
        cmd.env_remove("DISPLAY");
    }
    cmd
}

static SCOPE_LAUNCH_COUNTER: AtomicU64 = AtomicU64::new(1);
pub(super) fn resolve_app_offload_env(
    snapshot: &ShellSnapshot,
    desktop_id: Option<&str>,
    discrete_gpu: bool,
) -> Vec<(String, String)> {
    let prefers =
        discrete_gpu || desktop_id.is_some_and(|id| app_prefers_non_default_gpu(snapshot, id));
    if prefers {
        offload_env_for_snapshot(snapshot)
    } else {
        Vec::new()
    }
}

fn app_prefers_non_default_gpu(snapshot: &ShellSnapshot, id: &str) -> bool {
    let needle = id.trim();
    if needle.is_empty() {
        return false;
    }
    if let Some(app) = snapshot
        .launcher
        .apps
        .iter()
        .find(|app| app.id == needle || app.desktop_id.eq_ignore_ascii_case(needle))
    {
        return app.prefers_non_default_gpu;
    }
    find_menu_app(snapshot, needle).is_some_and(|(item, _)| item.prefers_non_default_gpu)
}

pub(super) fn offload_env_for_snapshot(snapshot: &ShellSnapshot) -> Vec<(String, String)> {
    match kylver_protocol::ipc::resolve_discrete_gpu_offload_env(&snapshot.compositor.raw().gpus) {
        Ok(vars) => vars.into_iter().map(|(k, v)| (k.to_owned(), v)).collect(),
        Err(err) => {
            tracing::debug!(
                target: super::LOG_TARGET,
                error = %err,
                "skipping discrete GPU offload env injection"
            );
            Vec::new()
        }
    }
}

struct ResolvedDesktopApp {
    resolved: (String, String, Vec<String>, bool),
    prefers_dgpu: bool,
}

fn resolve_desktop_app_launch_with_gpu(
    snapshot: &ShellSnapshot,
    desktop_id: &str,
) -> Option<ResolvedDesktopApp> {
    let needle = desktop_id.trim();
    if needle.is_empty() {
        return None;
    }

    if let Some(app) = snapshot
        .launcher
        .apps
        .iter()
        .find(|app| app.id == needle || app.desktop_id.eq_ignore_ascii_case(needle))
    {
        return launch_args(&app.desktop_id, &app.exec, app.terminal).map(|resolved| {
            ResolvedDesktopApp {
                resolved,
                prefers_dgpu: app.prefers_non_default_gpu,
            }
        });
    }

    resolve_menu_app(snapshot, needle)
}

fn find_menu_app<'a>(snapshot: &'a ShellSnapshot, needle: &str) -> Option<(&'a MenuItem, &'a str)> {
    for item_id in &snapshot.launcher.menu_tree.order {
        let Some(item) = snapshot.launcher.menu_tree.items.get(item_id) else {
            continue;
        };
        if item.kind != MenuKind::App {
            continue;
        }
        let item_desktop_id = super::catalog::menu_desktop_id(&item.app_id, &item.id);
        if item.id == needle || item_desktop_id.eq_ignore_ascii_case(needle) {
            return Some((item, item_desktop_id));
        }
    }
    None
}

fn resolve_menu_app(snapshot: &ShellSnapshot, needle: &str) -> Option<ResolvedDesktopApp> {
    let (item, item_desktop_id) = find_menu_app(snapshot, needle)?;
    let LauncherActionKind::LaunchApp { exec, terminal, .. } = &item.action_kind else {
        return None;
    };
    launch_args(item_desktop_id, exec, *terminal).map(|resolved| ResolvedDesktopApp {
        resolved,
        prefers_dgpu: item.prefers_non_default_gpu,
    })
}

fn launch_args(
    id: &str,
    exec: &str,
    terminal: bool,
) -> Option<(String, String, Vec<String>, bool)> {
    let argv = parse_exec_argv(exec);
    let (program, args) = argv.split_first()?;
    if program.trim().is_empty() {
        return None;
    }
    Some((id.to_owned(), program.clone(), args.to_vec(), terminal))
}

fn sanitize_systemd_scope_unit(desktop_id: &str, seq: u64) -> String {
    let mut slug = String::new();
    for ch in desktop_id.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            slug.push(ch);
        } else {
            slug.push('_');
        }
        if slug.len() >= 48 {
            break;
        }
    }
    let slug = slug.trim_matches(|c| c == '.' || c == '-' || c == '_');
    let slug = if slug.is_empty() { "desktop" } else { slug };
    format!("app-kylver-{slug}-{}-{seq}.scope", std::process::id())
}

fn is_systemd_user_active() -> bool {
    let runtime_dir = match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => return false,
    };
    let has_systemd_socket = runtime_dir.join("systemd/private").exists();
    if !has_systemd_socket {
        return false;
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| dir.join("systemd-run").is_file())
}

pub(super) fn build_scoped_desktop_app_command(
    desktop_id: &str,
    app: AppCommand<'_>,
    displays: &Displays,
    use_systemd_scope: bool,
) -> Result<Command, String> {
    let AppCommand {
        program,
        args,
        terminal,
        configured_terminal,
    } = app;
    if !use_systemd_scope {
        return build_detached_app_command(app, displays);
    }
    if program.trim().is_empty() {
        return Err("empty program name".to_owned());
    }

    let seq = SCOPE_LAUNCH_COUNTER.fetch_add(1, Ordering::Relaxed);
    let unit_name = sanitize_systemd_scope_unit(desktop_id, seq);

    let mut cmd = Command::new("systemd-run");
    cmd.args([
        "--user",
        "--scope",
        "--quiet",
        "--collect",
        &format!("--unit={unit_name}"),
        "--",
    ]);

    if terminal {
        let (term_bin, term_args) = detect_terminal_command_with_config(configured_terminal)
            .ok_or_else(|| format!("no terminal emulator found. {}", missing_terminal_message()))?;
        cmd.arg(term_bin).args(term_args).arg(program).args(args);
    } else {
        cmd.arg(program).args(args);
    }
    Ok(configure_command(cmd, displays))
}

#[cfg(test)]
pub(super) fn spawn_desktop_app_scoped(
    desktop_id: &str,
    app: AppCommand<'_>,
    displays: &Displays,
) -> Result<(), String> {
    spawn_desktop_app_scoped_with_env(desktop_id, app, displays, &[])
}

pub(super) fn spawn_desktop_app_scoped_with_env(
    desktop_id: &str,
    app: AppCommand<'_>,
    displays: &Displays,
    env_overrides: &[(String, String)],
) -> Result<(), String> {
    let program = app.program;
    // Validate before invoking systemd-run so missing targets report failure instead of succeeding via the wrapper.
    kylver_protocol::exec::validate_executable(program)?;
    if is_systemd_user_active()
        && let Ok(mut scoped_cmd) =
            build_scoped_desktop_app_command(desktop_id, app, displays, true)
    {
        for (key, value) in env_overrides {
            scoped_cmd.env(key, value);
        }
        match scoped_cmd.spawn() {
            Ok(child) => {
                track_child(child);
                return Ok(());
            }
            Err(err) => {
                tracing::debug!(
                    target: super::LOG_TARGET,
                    desktop_id,
                    program,
                    error = %err,
                    "systemd-run --user --scope launch failed; falling back to direct spawn"
                );
            }
        }
    }
    spawn_detached_app_with_env(app, displays, env_overrides)
}

pub(super) fn spawn_scoped_command(
    scope_label: &str,
    program: &str,
    args: &[String],
    terminal: bool,
    configured_terminal: Option<&str>,
    displays: &Displays,
) -> Result<(), String> {
    spawn_desktop_app_scoped_with_env(
        scope_label,
        AppCommand {
            program,
            args,
            terminal,
            configured_terminal,
        },
        displays,
        &[],
    )
}

pub(super) fn spawn_detached_app_with_env(
    app: AppCommand<'_>,
    displays: &Displays,
    env_overrides: &[(String, String)],
) -> Result<(), String> {
    let mut cmd = build_detached_app_command(app, displays)?;
    for (key, value) in env_overrides {
        cmd.env(key, value);
    }
    let child = cmd
        .spawn()
        .map_err(|err| format!("failed to spawn `{}`: {err}", app.program))?;

    track_child(child);
    Ok(())
}

pub(super) fn spawn_annotator(
    program: &str,
    args: &[String],
    displays: &Displays,
) -> Result<(), String> {
    if let Err(err) = kylver_protocol::exec::validate_executable(program) {
        if err.contains("was not found") || err.contains("No such file") {
            return Err(format!(
                "Screenshot annotator `{program}` is not installed (configure [capture].annotate_command in shell.toml)"
            ));
        }
        return Err(format!("Failed to launch annotator `{program}`: {err}"));
    }
    spawn_scoped_command("annotator", program, args, false, None, displays)
}

fn track_child(child: Child) {
    let mut guard = HOST_SPAWNED_CHILDREN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain_mut(|existing| matches!(existing.try_wait(), Ok(None)));
    guard.push(child);
}
