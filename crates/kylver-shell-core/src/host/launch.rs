// SPDX-License-Identifier: MIT

//! Resolve desktop entries and launch child processes with the session display environment.

use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use kylver_services::ShellSnapshot;
use kylver_services::launcher::actions::{detect_terminal_command, parse_exec_argv};
use kylver_services::launcher::{LauncherActionKind, MenuKind};
use rustix::fs::{Access, access};

use super::transport::HostTransport;
use super::{DesktopAppLaunchResult, Displays, HostRuntime, LaunchOutcome};

impl<T: HostTransport> HostRuntime<T> {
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
        resolved: (String, String, Vec<String>, bool),
    ) {
        let (resolved_id, program, args, terminal) = resolved;
        let displays = self.displays();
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
            };
            let error = match spawn_desktop_app_scoped(&resolved_id, app, &displays) {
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

    pub(super) fn handle_launch_desktop_app(
        &mut self,
        request_id: Option<u64>,
        desktop_id: &str,
        target_workspace: u32,
    ) {
        let Some(resolved) = resolve_desktop_app_launch(&self.latest_snapshot, desktop_id) else {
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
            return;
        };

        #[cfg(test)]
        if let Some(ref recorder) = self.launched_desktop_apps {
            let (resolved_id, program, args, terminal) = resolved;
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

        self.spawn_desktop_app_async(request_id, target_workspace, resolved);
    }
}

#[derive(Clone, Copy)]
pub(super) struct AppCommand<'a> {
    pub(super) program: &'a str,
    pub(super) args: &'a [String],
    pub(super) terminal: bool,
}

static HOST_SPAWNED_CHILDREN: Mutex<Vec<Child>> = Mutex::new(Vec::new());
pub(super) fn reap_host_children() {
    let mut guard = HOST_SPAWNED_CHILDREN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain_mut(|child| matches!(child.try_wait(), Ok(None)));
}

pub(super) fn build_detached_app_command(
    program: &str,
    args: &[String],
    terminal: bool,
    displays: &Displays,
) -> Result<Command, String> {
    if program.trim().is_empty() {
        return Err("empty program name".to_owned());
    }
    let cmd = if terminal {
        let (term_bin, term_args) = detect_terminal_command()
            .ok_or_else(|| "no terminal emulator found in $TERMINAL or $PATH".to_owned())?;
        let mut c = Command::new(term_bin);
        c.args(term_args).arg(program).args(args);
        c
    } else {
        let mut c = Command::new(program);
        c.args(args);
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
fn resolve_desktop_app_launch(
    snapshot: &ShellSnapshot,
    desktop_id: &str,
) -> Option<(String, String, Vec<String>, bool)> {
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
        return launch_args(&app.desktop_id, &app.exec, app.terminal);
    }

    resolve_menu_app(snapshot, needle)
}

fn resolve_menu_app(
    snapshot: &ShellSnapshot,
    needle: &str,
) -> Option<(String, String, Vec<String>, bool)> {
    for item_id in &snapshot.launcher.menu_tree.order {
        let Some(item) = snapshot.launcher.menu_tree.items.get(item_id) else {
            continue;
        };
        if item.kind != MenuKind::App {
            continue;
        }
        let item_desktop_id = super::catalog::menu_desktop_id(&item.app_id, &item.id);
        let matches = item.id == needle || item_desktop_id.eq_ignore_ascii_case(needle);
        if matches && let LauncherActionKind::LaunchApp { exec, terminal, .. } = &item.action_kind {
            return launch_args(item_desktop_id, exec, *terminal);
        }
    }

    None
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
    } = app;
    if !use_systemd_scope {
        return build_detached_app_command(program, args, terminal, displays);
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
        let (term_bin, term_args) = detect_terminal_command()
            .ok_or_else(|| "no terminal emulator found in $TERMINAL or $PATH".to_owned())?;
        cmd.arg(term_bin).args(term_args).arg(program).args(args);
    } else {
        cmd.arg(program).args(args);
    }
    Ok(configure_command(cmd, displays))
}

fn is_executable_file(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
        && access(path, Access::EXEC_OK).is_ok()
}

fn validate_executable(program: &str) -> Result<(), String> {
    if program.trim().is_empty() {
        return Err("empty program name".to_owned());
    }
    let candidate = Path::new(program);
    if candidate.components().count() > 1 || program.contains('/') {
        let meta = candidate
            .metadata()
            .map_err(|err| format!("failed to spawn `{program}`: {err}"))?;
        if !meta.is_file() || (meta.permissions().mode() & 0o111 == 0) {
            return Err(format!("`{program}` is not executable"));
        }
        if let Err(err) = access(candidate, Access::EXEC_OK) {
            return Err(format!("`{program}` is not executable: {err}"));
        }
        return Ok(());
    }
    let found = std::env::var_os("PATH").is_some_and(|path_var| {
        std::env::split_paths(&path_var).any(|dir| is_executable_file(&dir.join(program)))
    });
    if !found {
        return Err(format!("executable `{program}` was not found in PATH"));
    }
    Ok(())
}

pub(super) fn spawn_desktop_app_scoped(
    desktop_id: &str,
    app: AppCommand<'_>,
    displays: &Displays,
) -> Result<(), String> {
    let AppCommand {
        program,
        args,
        terminal,
    } = app;
    // Validate before invoking systemd-run so missing targets report failure instead of succeeding via the wrapper.
    validate_executable(program)?;
    if is_systemd_user_active()
        && let Ok(mut scoped_cmd) =
            build_scoped_desktop_app_command(desktop_id, app, displays, true)
    {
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
    spawn_detached_app(program, args, terminal, displays)
}

pub(super) fn spawn_detached_app(
    program: &str,
    args: &[String],
    terminal: bool,
    displays: &Displays,
) -> Result<(), String> {
    let mut cmd = build_detached_app_command(program, args, terminal, displays)?;
    let child = cmd
        .spawn()
        .map_err(|err| format!("failed to spawn `{program}`: {err}"))?;

    track_child(child);
    Ok(())
}

pub(super) fn spawn_annotator(
    program: &str,
    args: &[String],
    displays: &Displays,
) -> Result<(), String> {
    let mut cmd = build_detached_app_command(program, args, false, displays)?;
    match cmd.spawn() {
        Ok(child) => {
            track_child(child);
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(format!(
            "Screenshot annotator `{program}` is not installed (configure [capture].annotate_command in shell.toml)"
        )),
        Err(err) => Err(format!("Failed to launch annotator `{program}`: {err}")),
    }
}

fn track_child(child: Child) {
    let mut guard = HOST_SPAWNED_CHILDREN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain_mut(|existing| matches!(existing.try_wait(), Ok(None)));
    guard.push(child);
}
