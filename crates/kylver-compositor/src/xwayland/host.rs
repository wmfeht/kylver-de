// SPDX-License-Identifier: MIT

//! Child process, calloop source and Smithay window manager lifetime.

use anyhow::Context;
use smithay::{
    reexports::{
        calloop::{EventLoop, RegistrationToken},
        wayland_server::Client,
    },
    xwayland::{X11Wm, XWayland, XWaylandClientData, XWaylandEvent},
};
use std::{
    os::fd::{AsFd, OwnedFd},
    process::Stdio,
    time::{Duration, Instant},
};
use tracing::{info, warn};

use super::{
    XWaylandRestartPolicy, XWaylandSupervisor, XWaylandSupervisorStatus,
    scale::target_xwayland_client_scale,
};
use crate::{session::SessionEnvSync, state::KylverState};

/// Hosts the `Xwayland` child process, its Smithay [`X11Wm`], and bounded crash-recovery
/// supervision on a dedicated `calloop` event loop whose readiness fd can be embedded cleanly
/// into both `drm` (`epoll_wait`) and `nested` (`winit`) backends.
pub struct XWaylandHost {
    event_loop: EventLoop<'static, KylverState>,
    source_token: Option<RegistrationToken>,
    supervisor: XWaylandSupervisor,
}

impl XWaylandHost {
    /// Spawns `Xwayland` with the default [`XWaylandRestartPolicy`] and registers its readiness
    /// handler to bring up [`X11Wm`] automatically.
    ///
    /// # Errors
    /// Returns an error if `Xwayland` is not installed/executable or the calloop registration fails.
    pub fn start(state: &mut KylverState) -> anyhow::Result<Self> {
        Self::start_with_policy(state, XWaylandRestartPolicy::default())
    }

    /// Spawns `Xwayland` with an explicit [`XWaylandRestartPolicy`] and registers its readiness
    /// handler to bring up [`X11Wm`] automatically.
    ///
    /// # Errors
    /// Returns an error if `Xwayland` is not installed/executable or the calloop registration fails.
    pub fn start_with_policy(
        state: &mut KylverState,
        policy: XWaylandRestartPolicy,
    ) -> anyhow::Result<Self> {
        let event_loop: EventLoop<'static, KylverState> =
            EventLoop::try_new().context("failed to create XWayland calloop EventLoop")?;
        state.xwayland_loop_handle = Some(event_loop.handle());
        state.xwayland_needs_restart = false;

        let token = spawn_xwayland_source(&event_loop, state)?;

        Ok(Self {
            event_loop,
            source_token: Some(token),
            supervisor: XWaylandSupervisor::new(policy),
        })
    }

    /// Clones the underlying `epoll` file descriptor for zero-CPU readiness polling in `drm.rs`.
    ///
    /// # Errors
    /// Returns an error if duplicating the poll fd fails.
    pub fn poll_fd(&self) -> anyhow::Result<OwnedFd> {
        self.event_loop
            .as_fd()
            .try_clone_to_owned()
            .context("failed to clone XWayland calloop poll fd")
    }

    /// Returns a read-only view of the bounded [`XWaylandSupervisor`] state machine.
    #[must_use]
    pub const fn supervisor(&self) -> &XWaylandSupervisor {
        &self.supervisor
    }

    /// Returns the remaining duration until the next scheduled XWayland restart attempt, or `None`
    /// when no restart backoff is pending.
    #[must_use]
    pub fn next_wakeup(&self, now: Instant) -> Option<Duration> {
        self.supervisor.next_wakeup(now)
    }

    /// Marks the XWayland host as shutting down so intentional teardown never schedules a restart,
    /// and detaches the active XWayland event source.
    pub fn shutdown(&mut self, state: &mut KylverState) {
        self.supervisor.shutdown();
        state.xwayland_needs_restart = false;
        if let Some(token) = self.source_token.take() {
            self.event_loop.handle().remove(token);
        }
        let _ = self.event_loop.dispatch(Some(Duration::ZERO), state);
        state.xwayland_needs_restart = false;
    }

    /// Drains all pending XWayland / X11WM events without blocking and drives bounded crash
    /// recovery whenever a scheduled restart becomes due.
    pub fn dispatch(&mut self, state: &mut KylverState) {
        if let Err(err) = self.event_loop.dispatch(Some(Duration::ZERO), state) {
            warn!(target: super::LOG_TARGET, error = %err, "XWayland event loop dispatch error");
        }

        if self.supervisor.is_shutting_down() {
            state.xwayland_needs_restart = false;
            return;
        }

        let now = Instant::now();

        if state.xwm.is_some() && !state.xwayland_needs_restart {
            self.note_running(now);
        }

        let needs_restart = std::mem::take(&mut state.xwayland_needs_restart);
        if needs_restart
            && matches!(
                self.supervisor.status(),
                XWaylandSupervisorStatus::Starting | XWaylandSupervisorStatus::Running
            )
        {
            self.detach_active_source(state);
            let _ = self.supervisor.record_failure(now);
        }

        if self.supervisor.is_restart_due(now) {
            self.respawn(state, now);
        }
    }

    fn note_running(&mut self, now: Instant) {
        match self.supervisor.status() {
            XWaylandSupervisorStatus::Starting => self.supervisor.note_ready(now),
            XWaylandSupervisorStatus::Running => self.supervisor.note_healthy_tick(now),
            XWaylandSupervisorStatus::BackoffPending { .. }
            | XWaylandSupervisorStatus::CircuitOpen { .. }
            | XWaylandSupervisorStatus::Shutdown => {}
        }
    }

    fn respawn(&mut self, state: &mut KylverState, now: Instant) {
        self.detach_active_source(state);
        match spawn_xwayland_source(&self.event_loop, state) {
            Ok(token) => {
                self.source_token = Some(token);
                self.supervisor.note_respawned(now);
                state.xwayland_restart_count = state.xwayland_restart_count.saturating_add(1);
                state.push_shell_state_snapshot();
                info!(target: super::LOG_TARGET,
                    restart_count = state.xwayland_restart_count,
                    "respawned XWayland server"
                );
            }
            Err(err) => {
                warn!(target: super::LOG_TARGET, error = %err, "failed to respawn XWayland server");
                let _ = self.supervisor.record_failure(now);
            }
        }
    }

    fn detach_active_source(&mut self, state: &mut KylverState) {
        if let Some(token) = self.source_token.take() {
            self.event_loop.handle().remove(token);
            let _ = self.event_loop.dispatch(Some(Duration::ZERO), state);
            state.xwayland_needs_restart = false;
        }
    }
}

fn spawn_xwayland_source(
    event_loop: &EventLoop<'static, KylverState>,
    state: &KylverState,
) -> anyhow::Result<RegistrationToken> {
    let loop_handle = event_loop.handle();
    let wm_handle = event_loop.handle();

    let (xcursor_theme, cursor_size_px) = state.effective_cursor_config();
    let xcursor_size = cursor_size_px.to_string();
    let (xwayland, client) = XWayland::spawn(
        &state.display_handle,
        None,
        [
            ("XCURSOR_SIZE", xcursor_size.as_str()),
            ("XCURSOR_THEME", xcursor_theme.as_str()),
        ],
        true,
        Stdio::null(),
        Stdio::null(),
        |_| (),
    )
    .context("failed to spawn Xwayland (is xorg-xwayland installed?)")?;

    let initial_scale = target_xwayland_client_scale(state);
    if let Some(data) = client.get_data::<XWaylandClientData>() {
        data.compositor_state.set_client_scale(initial_scale);
    }

    let xwayland_client = client.clone();
    let token = loop_handle
        .insert_source(xwayland, move |event, (), state| match event {
            XWaylandEvent::Ready {
                x11_socket,
                display_number,
            } => {
                let display_str = format!(":{display_number}");
                match X11Wm::start_wm(wm_handle.clone(), x11_socket, xwayland_client.clone()) {
                    Ok(wm) => state.xwayland_ready(wm, display_str, &xwayland_client),
                    Err(err) => {
                        warn!(target: super::LOG_TARGET, error = %err, "failed to start Smithay X11Wm");
                        state.request_xwayland_restart();
                    }
                }
            }
            XWaylandEvent::Error => {
                warn!(target: super::LOG_TARGET, "XWayland server exited unexpectedly during startup");
                state.request_xwayland_restart();
            }
        })
        .map_err(|err| anyhow::anyhow!("failed to insert XWayland event source: {err}"))?;

    Ok(token)
}

impl KylverState {
    fn xwayland_ready(&mut self, wm: X11Wm, display_str: String, xwayland_client: &Client) {
        self.xwm = Some(wm);
        self.xwayland_display = Some(display_str.clone());
        self.xwayland_client = Some(xwayland_client.clone());
        self.xwayland_needs_restart = false;
        self.last_xwayland_xft_dpi = None;
        self.sync_xwayland_scale();
        self.push_shell_state_snapshot();
        if self.should_publish_activation_env() {
            SessionEnvSync::new().publish_xwayland_display(&display_str);
        }
        info!(target: super::LOG_TARGET,
            display = %display_str,
            "XWayland ready (Steam and X11 apps enabled)"
        );
    }

    pub(super) fn request_xwayland_restart(&mut self) {
        self.xwm = None;
        self.xwayland_display = None;
        self.xwayland_client = None;
        self.last_xwayland_xft_dpi = None;
        self.xwayland_needs_restart = true;
        self.push_shell_state_snapshot();
    }
}
