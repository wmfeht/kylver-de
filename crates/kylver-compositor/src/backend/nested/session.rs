//! Nested IPC, shell supervision, environment publication and session services.

use super::gpu::Graphics;
use crate::{
    CompositorConfig, LockerSupervisor, ShellOwnershipMode, ShellSupervisor,
    autostart::AutostartRunner,
    build_session_env,
    dbus::DbusBridge,
    ipc::{IpcServer, resolve_control_socket_path},
    logind::{LogindBridge, LogindConfig},
    security_context::SecurityContextHost,
    session::{SessionEnv, SessionEnvSync},
    shell_protocol::ExternalShellTrustConfig,
    spawn_initial_command,
    state::KylverState,
    xwayland::XWaylandHost,
};
use anyhow::Context;
use kylver_core::Size;
use smithay::reexports::wayland_server::{Display, ListeningSocket};
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

pub(super) struct InitialOutput {
    pub(super) size: Size,
    pub(super) dmabuf_advertised: bool,
}

pub(super) struct Session {
    pub(super) logind: LogindBridge,
    pub(super) locker_supervisor: LockerSupervisor,
    pub(super) shell_supervisor: ShellSupervisor,
    session_env_published: bool,
    session_env_sync: SessionEnvSync,
    pub(super) session_env_pairs: Vec<(String, String)>,
    session_env: SessionEnv,
    pub(super) external_trust: Option<ExternalShellTrustConfig>,
    pub(super) dbus_bridge: DbusBridge,
    pub(super) security_contexts: SecurityContextHost,
    pub(super) xwayland: Option<XWaylandHost>,
    pub(super) ipc_server: Option<IpcServer>,
}

impl Session {
    pub(super) fn start(
        config: &CompositorConfig,
        socket_name: &str,
        state: &mut KylverState,
    ) -> anyhow::Result<Self> {
        let control_socket_path =
            resolve_control_socket_path(config.control_socket.as_deref(), socket_name);
        let ipc_server = match IpcServer::bind(control_socket_path) {
            Ok(srv) => Some(srv),
            Err(err) => {
                warn!(target: super::LOG_TARGET, error = %err, "failed to bind control IPC socket; continuing without kylverctl IPC");
                None
            }
        };

        let xwayland = match XWaylandHost::start(state) {
            Ok(xw) => Some(xw),
            Err(err) => {
                warn!(target: super::LOG_TARGET, error = %err, "XWayland disabled; continuing with native Wayland only");
                None
            }
        };

        let security_contexts = SecurityContextHost::new()
            .context("failed to initialize security-context listener host")?;

        let dbus_bridge = DbusBridge::try_start(state);

        let external_trust = (config.shell_ownership == ShellOwnershipMode::ExternalSystemd)
            .then(|| ExternalShellTrustConfig::for_current_user(config.shell_binary.as_deref()));

        let session_env = build_session_env(
            socket_name,
            ipc_server.as_ref().map(IpcServer::socket_path),
            config.enable_keyring,
        );
        let session_env_pairs = session_env.as_pairs();
        let session_env_sync = SessionEnvSync::new();
        let session_env_published = if !state.headless_mode {
            let report = session_env_sync.publish_startup(&session_env);
            debug!(target: super::LOG_TARGET, systemd_updated = report.systemd_updated,
                dbus_updated = report.dbus_updated,
                "published compositor startup session environment"
            );
            report.systemd_updated
        } else {
            false
        };

        let shell_supervisor =
            ShellSupervisor::with_defaults(config.shell_ownership, config.shell_binary.clone());
        let locker_supervisor = LockerSupervisor::with_defaults(config.shell_binary.clone());
        let logind = LogindBridge::try_start(LogindConfig::load_default(), None);
        state.sync_shell_supervisor_telemetry(
            shell_supervisor.mode(),
            shell_supervisor.status(),
            shell_supervisor.restart_count(),
        );

        Ok(Self {
            logind,
            locker_supervisor,
            shell_supervisor,
            session_env_published,
            session_env_sync,
            session_env_pairs,
            session_env,
            external_trust,
            dbus_bridge,
            security_contexts,
            xwayland,
            ipc_server,
        })
    }

    pub(super) fn start_shell(
        &mut self,
        display: &Display<KylverState>,
        socket_name: &str,
        state: &mut KylverState,
    ) {
        self.shell_supervisor.start_initial(
            &display.handle(),
            socket_name,
            &self.session_env_pairs,
            Instant::now(),
        );
        state.sync_shell_supervisor_telemetry(
            self.shell_supervisor.mode(),
            self.shell_supervisor.status(),
            self.shell_supervisor.restart_count(),
        );
    }

    pub(super) fn log_startup(
        &self,
        graphics: &Graphics,
        state: &KylverState,
        output: InitialOutput,
    ) {
        let caps = graphics.panel_host.context().capabilities();
        info!(target: super::LOG_TARGET, wayland_display = %state.socket_name,
            control_socket = ?self.ipc_server.as_ref().map(IpcServer::socket_path),
            shell_ownership = self.shell_supervisor.mode().as_str(),
            adapter = %caps.adapter_name,
            software_vulkan = caps.is_software_rasterizer,
            surface_format = ?graphics.surface_host.format(),
            width = output.size.width,
            height = output.size.height,
            dmabuf_advertised=output.dmabuf_advertised,
            active_layout = %state.layout_registry.active_id(),
            luau_layout_loaded = state.layout_registry.is_plugin_loaded(),
            workflows = ?state.workflow_registry.loaded_ids(),
            "kylver Stage B nested dev compositor started (Mod+Return: terminal, Mod+W: close, Mod+Arrows/Mod+Shift+HJKL: resize, Mod+LeftDrag: move/swap, Mod+RightDrag: resize, Mod+F: float, Mod+Tab: focus, Mod+Shift+E: quit)"
        );
    }

    pub(super) fn launch_apps(&self, config: &CompositorConfig, state: &KylverState) {
        spawn_initial_command(&config.spawn_command, &self.session_env);

        if config.enable_autostart && !state.headless_mode {
            let systemd_autostart_active = self.session_env_sync.is_systemd_autostart_active();
            let report = AutostartRunner::launch_if_not_systemd_managed(
                &self.session_env,
                systemd_autostart_active,
            );
            debug!(target: super::LOG_TARGET, skipped_systemd = report.skipped_systemd,
                launched = report.launched_immediate.len(),
                delayed = report.scheduled_delayed.len(),
                failed = report.failed.len(),
                "completed XDG autostart evaluation"
            );
        }
    }

    pub(super) fn stop_xwayland(&mut self, state: &mut KylverState) {
        if let Some(xw) = &mut self.xwayland {
            xw.shutdown(state);
        }
    }

    pub(super) fn stop_supervisors(&mut self) {
        self.locker_supervisor.shutdown(Duration::from_secs(2));
        self.shell_supervisor.shutdown(Duration::from_secs(2));
    }

    pub(super) fn close_sockets(&mut self, listener: ListeningSocket) {
        drop(self.ipc_server.take());
        drop(listener);
        if self.session_env_published {
            let _ = self.session_env_sync.unset_session_env();
        }
    }
}
