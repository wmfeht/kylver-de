// SPDX-License-Identifier: MIT

pub mod alpha_modifier;
pub mod autostart;
pub mod backend;
pub mod background_effect;
pub mod capture;
pub mod color_management;
pub mod ctm;
pub mod cursor_theme;
pub mod data_control;
pub mod dbus;
pub mod dpms;
pub mod edid;
pub mod ext_workspace;
pub mod focus;
pub mod foreign_toplevel;
pub mod frame_pacing;
pub mod frame_scheduling;
pub mod gamma_control;
pub mod hdr_store;
pub mod hotkeys;
pub mod idle;
pub mod image_capture;
pub mod ime;
pub mod input_capture;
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
pub mod pointer_warp;
pub mod portal_bridge;
pub mod presentation;
pub mod rlimit;
pub mod rtkit;
pub mod rune_surface;
pub mod security_context;
pub mod session;
pub mod session_lock;
pub mod session_management;
pub mod shell_protocol;
pub mod shell_supervisor;
pub mod signals;
pub mod ssd_input;
pub mod stash;
pub mod state;
pub mod syncobj;
pub mod theme_watch;
pub mod toplevel_drag;
pub mod toplevel_icon;
pub mod toplevel_tag;
pub mod virtual_keyboard;
pub mod virtual_pointer;
pub mod wallpaper;
pub mod wallpaper_exr;
pub mod wallpaper_hdr;
pub mod wallpaper_hdr_resize;
mod wallpaper_ultrahdr;
pub mod wlr_foreign_toplevel;
pub mod xdg_foreign;
pub mod xkb_state;
pub mod xwayland;
pub mod xx_hotkey;

use std::{
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::Context;
use kylver_core::Size;
use smithay::reexports::wayland_server::{DisplayHandle, Resource};
use tracing::{info, warn};

pub use backend::headless::{
    HeadlessHandle, HeadlessPanelInfo, HeadlessRuneSurfaceInfo, HeadlessWindowPose, spawn_headless,
};
pub use frame_scheduling::{FrameSchedulingConfig, FrameSchedulingMode};
pub use kylver_tokens::{
    NO_SHELL_ENV_VAR, ShellDisableReason, default_shell_process_config_paths, resolve_shell_enabled,
};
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
    pub base_shell_ownership: ShellOwnershipMode,
    pub shell_disable_reason: Option<ShellDisableReason>,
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

impl CompositorConfig {
    #[must_use]
    pub const fn effective_base_shell_ownership(&self) -> ShellOwnershipMode {
        if matches!(self.base_shell_ownership, ShellOwnershipMode::Disabled) {
            self.shell_ownership
        } else {
            self.base_shell_ownership
        }
    }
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
            base_shell_ownership: ShellOwnershipMode::Disabled,
            shell_disable_reason: None,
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
        let no_shell = config.shell_ownership == ShellOwnershipMode::Disabled;
        let export_no_shell_env = matches!(
            config.shell_disable_reason,
            Some(ShellDisableReason::CliFlag | ShellDisableReason::EnvVar)
        );
        match session::run_session_entry_with_env_flag(
            config.allow_systemd_session,
            no_shell,
            export_no_shell_env,
            Some(&signal_watcher),
        )? {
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
                if config.base_shell_ownership == ShellOwnershipMode::ExternalSystemd {
                    config.base_shell_ownership = ShellOwnershipMode::CompositorOwned;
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

pub(crate) fn apply_startup_shell_config(
    state: &mut state::KylverState,
    config: &CompositorConfig,
) {
    state.shell_ownership_mode = config.shell_ownership;
    state.base_shell_ownership = config.effective_base_shell_ownership();
    state.shell_disable_reason = config.shell_disable_reason;
    #[cfg(not(test))]
    {
        state.locker_command_config =
            kylver_tokens::LockProcessConfig::load_default().to_locker_command_config();
    }
    state.sync_output_exclusive_insets();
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
    state.poll_layout_runtime(now);
    let mode_changed = apply_pending_shell_ownership_mode(
        supervisor,
        state,
        display_handle,
        socket_name,
        extra_env,
        now,
    );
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
    let changed = mode_changed || restart_requested || outcome != SupervisorPollOutcome::Unchanged;
    if changed {
        state.push_shell_state_snapshot();
    }
    changed
}

fn apply_pending_shell_ownership_mode(
    supervisor: &mut ShellSupervisor,
    state: &mut state::KylverState,
    display_handle: &DisplayHandle,
    socket_name: &str,
    extra_env: &[(String, String)],
    now: Instant,
) -> bool {
    let Some(next_mode) = state.take_pending_shell_ownership_mode() else {
        return false;
    };
    let mode_changed = supervisor.set_mode(next_mode, display_handle, socket_name, extra_env, now);
    if !mode_changed {
        return false;
    }
    state.shell_ownership_mode = supervisor.mode();
    if next_mode == ShellOwnershipMode::Disabled {
        disconnect_shell_clients_and_prune(state, display_handle, now);
    }
    true
}

fn disconnect_shell_clients_and_prune(
    state: &mut state::KylverState,
    display_handle: &DisplayHandle,
    now: Instant,
) {
    let (client_ids, pruned_panels) = state.shell.take_all_managers_and_panels();
    let backend = display_handle.backend_handle();
    for client_id in &client_ids {
        backend.kill_client(
            client_id.clone(),
            smithay::reexports::wayland_server::backend::DisconnectReason::ConnectionClosed,
        );
        state.on_shell_launch_client_disconnected(client_id);
    }
    state.on_shell_activity_disconnected();
    if !pruned_panels.is_empty() {
        let removed_hdr_popover = pruned_panels
            .iter()
            .any(|p| p.panel_key == shell_protocol::HDR_POPOVER_PANEL_KEY);
        for panel in &pruned_panels {
            state.prune_touch_points_for_surface(&panel.surface.id());
        }
        if removed_hdr_popover {
            state.clear_hdr_ab_compare_and_notify();
            state.clear_active_hdr_popover_target();
        }
        state.bump_structure();
    }
    state.sync_output_exclusive_insets();
    state.sync_overlay_keyboard_focus();
    state.refresh_pointer_focus(state.elapsed_ms());
    state.refresh_overview_hover_from_pointer();
    state.recompute_idle_inhibition(now);
    state.needs_redraw = true;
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
