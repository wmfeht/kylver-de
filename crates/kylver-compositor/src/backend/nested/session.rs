// SPDX-License-Identifier: MIT

use super::gpu::Graphics;
use crate::{
    CompositorConfig, LockerSupervisor, ShellOwnershipMode, ShellSupervisor,
    autostart::AutostartRunner,
    build_session_env,
    dbus::DbusBridge,
    ipc::{IpcServer, resolve_control_socket_path},
    logind::{LogindBridge, LogindConfig},
    security_context::SecurityContextHost,
    session::{CommandRunner, SessionEnv, SessionEnvSnapshot, SessionEnvSync, SystemCommandRunner},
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

pub(crate) struct NestedActivationEnv<R = SystemCommandRunner> {
    sync: SessionEnvSync<R>,
    snapshot: Option<SessionEnvSnapshot>,
}

impl<R: CommandRunner> NestedActivationEnv<R> {
    pub(crate) const fn new(sync: SessionEnvSync<R>) -> Self {
        Self {
            sync,
            snapshot: None,
        }
    }

    pub(crate) fn sync_startup(&mut self, env: &SessionEnv, publish: bool) -> bool {
        if !publish {
            return false;
        }
        let (report, snapshot) = self.sync.publish_with_snapshot(env);
        debug!(target: super::LOG_TARGET,
            systemd_updated = report.systemd_updated,
            dbus_updated = report.dbus_updated,
            "published nested compositor startup session environment"
        );
        if snapshot.has_updates() {
            self.snapshot = Some(snapshot);
        }
        // Only allow later XWayland/cursor systemd hooks when startup set-environment succeeded.
        report.systemd_updated
    }

    pub(crate) fn restore_on_exit(&mut self) -> bool {
        self.snapshot
            .take()
            .is_some_and(|snapshot| self.sync.restore_snapshot(&snapshot))
    }

    pub(super) fn is_systemd_autostart_active(&self) -> bool {
        self.sync.is_systemd_autostart_active()
    }

    #[cfg(test)]
    pub(crate) const fn runner(&self) -> &R {
        self.sync.runner()
    }
}

pub(super) struct Session {
    pub(super) logind: LogindBridge,
    pub(super) locker_supervisor: LockerSupervisor,
    pub(super) shell_supervisor: ShellSupervisor,
    activation_env: NestedActivationEnv,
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
        let ipc_server = match IpcServer::bind_with_broker(
            control_socket_path,
            config.broker_binary.as_deref(),
        ) {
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

        crate::apply_startup_shell_config(state, config);
        let external_trust = (config.effective_base_shell_ownership()
            == ShellOwnershipMode::ExternalSystemd)
            .then(|| ExternalShellTrustConfig::for_current_user(config.shell_binary.as_deref()));

        let session_env = build_session_env(
            socket_name,
            ipc_server.as_ref().map(IpcServer::socket_path),
            config.enable_keyring,
        );
        let session_env_pairs = session_env.as_pairs();
        state.shell.set_runtime_environment(&session_env_pairs);
        let mut activation_env = NestedActivationEnv::new(SessionEnvSync::new());
        let published =
            activation_env.sync_startup(&session_env, state.should_publish_activation_env());
        state.suppress_activation_env = !published;
        // Start D-Bus after activation sync so non-session nested compositors never steal org.kylver.Compositor.
        let dbus_bridge = DbusBridge::try_start(state);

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
            activation_env,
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
            shell_disable_reason = ?state.shell_disable_reason.map(kylver_tokens::ShellDisableReason::as_str),
            adapter = %caps.adapter_name,
            software_vulkan = caps.is_software_rasterizer,
            surface_format = ?graphics.surface_host.format(),
            width = output.size.width,
            height = output.size.height,
            dmabuf_advertised=output.dmabuf_advertised,
            active_layout = %state.layout_registry.active_id(),
            luau_layout_loaded = state.layout_registry.is_plugin_loaded(),
            workflows = ?state.workflow_registry.loaded_ids(),
            "kylver Stage B nested dev compositor started (Mod: Super or Alt, Mod+Return: terminal, Mod+Arrows: focus, Mod+Minus/Equal: resize, Mod+Slash: shortcuts, Mod+Shift+E: quit)"
        );
    }

    pub(super) fn launch_apps(&self, config: &CompositorConfig, state: &KylverState) {
        spawn_initial_command(&config.spawn_command, &self.session_env);

        if config.enable_autostart && !state.headless_mode {
            let systemd_autostart_active = self.activation_env.is_systemd_autostart_active();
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
        let _ = self.activation_env.restore_on_exit();
    }
}
