// SPDX-License-Identifier: MIT

pub mod autostart;
pub mod backend;
pub mod capture;
pub mod color_management;
pub mod ctm;
pub mod cursor_theme;
pub mod data_control;
pub mod dbus;
pub mod dpms;
pub mod edid;
pub mod focus;
pub mod foreign_toplevel;
pub mod frame_scheduling;
pub mod gamma_control;
pub mod hdr_store;
pub mod idle;
pub mod image_capture;
pub mod ime;
pub mod input_config;
pub mod ipc;
pub mod keyring;
pub mod layer_shell;
pub mod locker_supervisor;
pub mod logind;
pub mod monitors;
pub mod night_light;
pub mod output_management;
pub mod output_registry;
pub mod perf;
pub mod presentation;
pub mod rlimit;
pub mod rtkit;
pub mod rune_surface;
pub mod security_context;
pub mod session;
pub mod session_lock;
pub mod shell_protocol;
pub mod shell_supervisor;
pub mod signals;
pub mod ssd_input;
pub mod stash;
pub mod state;
pub mod syncobj;
pub mod theme_watch;
pub mod virtual_keyboard;
pub mod wallpaper;
pub mod wallpaper_exr;
pub mod wallpaper_hdr;
pub mod wallpaper_hdr_resize;
mod wallpaper_ultrahdr;
pub mod xkb_state;
pub mod xwayland;

use std::{
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::Context;
use kylver_core::Size;
use smithay::reexports::wayland_server::DisplayHandle;
use tracing::{info, warn};

pub use backend::headless::{
    HeadlessHandle, HeadlessPanelInfo, HeadlessRuneSurfaceInfo, HeadlessWindowPose, spawn_headless,
};
pub use frame_scheduling::{FrameSchedulingConfig, FrameSchedulingMode};
pub use locker_supervisor::{
    LockerDecision, LockerPollOutcome, LockerSupervisor, LockerSupervisorPolicy,
    LockerSupervisorStatus, LockerSupervisorTracker,
};
pub use shell_supervisor::{
    ShellOwnershipMode, ShellSupervisor, SupervisorPolicy, SupervisorPollOutcome, SupervisorStatus,
};
pub use stash::{
    OverviewConfig, StashConfig, StashSuspendManager, StashWindowContext, TerminalConfig,
    UnitFreezer, WorkspaceConfig,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    Drm,
    Nested,
    Headless,
}

impl BackendKind {
    #[must_use]
    pub fn detect_default() -> Self {
        let wayland = std::env::var_os("WAYLAND_DISPLAY").filter(|v| !v.is_empty());
        let x11 = std::env::var_os("DISPLAY").filter(|v| !v.is_empty());
        Self::detect_default_from_env(wayland.is_some(), x11.is_some())
    }

    #[must_use]
    pub const fn detect_default_from_env(has_wayland: bool, has_x11: bool) -> Self {
        if has_wayland || has_x11 {
            Self::Nested
        } else {
            Self::Drm
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompositorConfig {
    pub backend: BackendKind,
    pub socket_name: Option<String>,
    pub initial_size: Size,
    pub spawn_command: Vec<String>,
    pub ready_file: Option<PathBuf>,
    pub layouts_dir: Option<PathBuf>,
    pub workflows_dir: Option<PathBuf>,
    pub active_layout: Option<String>,
    pub control_socket: Option<PathBuf>,
    pub user_theme_path: Option<PathBuf>,
    pub keybinds_path: Option<PathBuf>,
    pub settings_socket_path: Option<PathBuf>,
    pub shell_ownership: ShellOwnershipMode,
    pub shell_binary: Option<PathBuf>,
    pub broker_binary: Option<PathBuf>,
    pub session_mode: bool,
    pub allow_systemd_session: bool,
    pub enable_autostart: bool,
    pub enable_keyring: bool,
    pub frame_scheduling: Option<FrameSchedulingMode>,
    pub render_margin_us: Option<u32>,
    pub publish_activation_env: bool,
    pub primary_gpu: Option<String>,
    pub drm_devices: Vec<String>,
    pub env_drm_devices: Option<String>,
}

impl Default for CompositorConfig {
    fn default() -> Self {
        Self {
            backend: BackendKind::Nested,
            socket_name: None,
            initial_size: Size::new(1440, 900),
            spawn_command: Vec::new(),
            ready_file: None,
            layouts_dir: None,
            workflows_dir: None,
            active_layout: None,
            control_socket: None,
            user_theme_path: None,
            keybinds_path: None,
            settings_socket_path: None,
            shell_ownership: ShellOwnershipMode::Disabled,
            shell_binary: None,
            broker_binary: None,
            session_mode: false,
            allow_systemd_session: false,
            enable_autostart: false,
            enable_keyring: false,
            frame_scheduling: None,
            render_margin_us: None,
            publish_activation_env: false,
            primary_gpu: None,
            drm_devices: Vec::new(),
            env_drm_devices: None,
        }
    }
}

pub fn run(mut config: CompositorConfig) -> anyhow::Result<()> {
    if config.session_mode {
        let signal_watcher = signals::ShutdownSignalWatcher::new()
            .context("failed to register POSIX shutdown signal watcher for session bootstrap")?;
        match session::run_session_entry(config.allow_systemd_session, Some(&signal_watcher))? {
            session::SessionEntryAction::ManagedSessionCompleted => return Ok(()),
            session::SessionEntryAction::RunInProcess => {
                if let Some(sig) = signal_watcher.drain_signal() {
                    info!(
                        signal = %sig,
                        "received shutdown signal during session bootstrap; exiting"
                    );
                    return Ok(());
                }
                // Drop bootstrap signal handlers before the backend registers its own watcher.
                drop(signal_watcher);
                if config.shell_ownership == ShellOwnershipMode::ExternalSystemd {
                    config.shell_ownership = ShellOwnershipMode::CompositorOwned;
                }
            }
        }
    }

    match config.backend {
        BackendKind::Drm => backend::drm::run(config),
        BackendKind::Nested => backend::nested::run(config),
        BackendKind::Headless => backend::headless::run(config),
    }
}

pub(crate) struct SdNotifyGuard;

impl SdNotifyGuard {
    pub(crate) fn notify_ready(status: &str) -> Self {
        kylver_protocol::ipc::sd_notify_ready(status);
        Self
    }
}

impl Drop for SdNotifyGuard {
    fn drop(&mut self) {
        kylver_protocol::ipc::sd_notify_stopping();
    }
}

pub(crate) fn write_ready_file(path: &Path, socket_name: &str) -> anyhow::Result<()> {
    std::fs::write(path, format!("{socket_name}\n"))
        .with_context(|| format!("failed to write ready file {}", path.display()))
}

pub(crate) fn build_session_env(
    socket_name: &str,
    control_socket: Option<&Path>,
    enable_keyring: bool,
) -> session::SessionEnv {
    let keyring_env = if enable_keyring {
        keyring::try_unlock_keyring_from_env()
    } else {
        Vec::new()
    };
    session::SessionEnv::for_compositor(
        socket_name,
        control_socket,
        cursor_theme::effective_cursor_theme_name(),
        cursor_theme::effective_cursor_size(),
        keyring_env,
    )
}

pub(crate) struct ShellPollContext<'a> {
    display_handle: &'a DisplayHandle,
    socket_name: &'a str,
    extra_env: &'a [(String, String)],
    notify_systemd: bool,
}

pub(crate) fn poll_shell_supervisor(
    supervisor: &mut ShellSupervisor,
    state: &mut state::KylverState,
    context: ShellPollContext<'_>,
) -> bool {
    let ShellPollContext {
        display_handle,
        socket_name,
        extra_env,
        notify_systemd,
    } = context;
    let now = Instant::now();
    let restart_requested = state.take_pending_shell_restart();
    if restart_requested {
        let connect_seq_before = state.shell.manager_connect_seq();
        match supervisor.force_restart(display_handle, socket_name, extra_env, now) {
            Ok(()) => {
                info!("spawned replacement kylver-shell via control IPC");
                state.record_shell_restart_spawned(connect_seq_before);
            }
            Err(err) => {
                warn!(error = %err, "forced kylver-shell restart failed");
                state.record_shell_restart_failed(format!("failed to restart kylver-shell: {err}"));
            }
        }
    }

    let outcome = supervisor.poll(display_handle, socket_name, extra_env, now);
    record_restart_exit_failure(state, outcome);
    if notify_systemd && let SupervisorPollOutcome::CircuitOpened { crashes_in_window } = outcome {
        kylver_protocol::ipc::sd_notify_status(&format!(
            "kylver-shell circuit breaker open ({crashes_in_window} crashes); run `kylverctl shell restart`"
        ));
    }

    state.sync_shell_supervisor_telemetry(
        supervisor.mode(),
        supervisor.status(),
        supervisor.restart_count(),
    );
    let changed = restart_requested || outcome != SupervisorPollOutcome::Unchanged;
    if changed {
        state.push_shell_state_snapshot();
    }
    changed
}

fn record_restart_exit_failure(state: &mut state::KylverState, outcome: SupervisorPollOutcome) {
    let state::ShellRestartPhase::WaitingForConnect { connect_seq_before } =
        &state.shell_restart_phase
    else {
        return;
    };
    if state.shell.manager_connect_seq() > *connect_seq_before {
        return;
    }
    let message = match outcome {
        SupervisorPollOutcome::ScheduledRestart { .. } => {
            "replacement kylver-shell exited before connecting"
        }
        SupervisorPollOutcome::CircuitOpened { .. } => {
            "replacement kylver-shell exited before connecting (circuit breaker open)"
        }
        SupervisorPollOutcome::Unchanged | SupervisorPollOutcome::Respawned { .. } => return,
    };
    state.record_shell_restart_failed(message.to_owned());
}

pub(crate) fn build_initial_command(
    program: &str,
    args: &[String],
    session_env: &session::SessionEnv,
) -> std::process::Command {
    let mut cmd = rlimit::command(program);
    cmd.args(args).envs(session_env.as_map());
    state::scrub_user_app_env(&mut cmd);
    cmd.env_remove("DISPLAY");
    cmd
}

pub(crate) fn spawn_initial_command(cmd: &[String], session_env: &session::SessionEnv) {
    let Some((program, args)) = cmd.split_first() else {
        return;
    };
    let wayland_display = session_env.get("WAYLAND_DISPLAY").unwrap_or("");
    info!(program, ?args, wayland_display, "spawning startup command");
    if let Err(err) = build_initial_command(program, args, session_env).spawn() {
        warn!(program, error = %err, "failed to spawn startup command");
    }
}

#[cfg(test)]
mod tests;
