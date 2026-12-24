// SPDX-License-Identifier: MIT

//! Dispatch on readiness or service deadlines, independently of the nested frame clock.

mod schedule;

use super::{
    NestedDpmsRenderAction, NestedEvent, NestedEventOutcome, NestedInputAdapter,
    apply_nested_event_with_dpms, bootstrap::NestedBackend, gpu::sync_nested_window_dimensions,
    map_ssd_cursor_icon, render::FrameResult,
};
use crate::{
    LockerPollOutcome, poll_shell_supervisor, shell_protocol::classify_accepted_client,
    ssd_input::SsdCursorIcon, state::INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL,
};
use anyhow::Context;
use schedule::{FramePace, FrameTarget, Scheduler};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tracing::{info, warn};
use winit::{
    application::ApplicationHandler,
    dpi::PhysicalSize,
    event::WindowEvent,
    event_loop::ActiveEventLoop,
    platform::pump_events::{EventLoopExtPumpEvents, PumpStatus},
    window::WindowId as WinitWindowId,
};

/// Target frame pacing interval for the nested development event loop (~60 Hz).
const NESTED_FRAME_INTERVAL: Duration = Duration::from_millis(16);
const ACCEPTS_PER_LISTENER: usize = 32;

/// Per-turn `winit` [`ApplicationHandler`] collecting translated [`NestedEvent`]s via
/// [`EventLoopExtPumpEvents::pump_app_events`].
struct FrameEventCollector<'a> {
    adapter: &'a mut NestedInputAdapter,
    start_time: Instant,
    events: &'a mut Vec<NestedEvent>,
}

impl ApplicationHandler for FrameEventCollector<'_> {
    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {}

    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _window_id: WinitWindowId,
        event: WindowEvent,
    ) {
        let time_us = u64::try_from(self.start_time.elapsed().as_micros()).unwrap_or(u64::MAX);
        if let Some(mapped) = self.adapter.translate_window_event(&event, time_us) {
            self.events.push(mapped);
        }
    }
}

impl NestedBackend {
    pub(super) fn run_loop(&mut self) -> anyhow::Result<()> {
        #[cfg(debug_assertions)]
        if std::env::var_os("KYLVER_TEST_NESTED_STOP_ESCAPE").is_some_and(|v| v == "1")
            && let Some(ipc) = &mut self.session.ipc_server
        {
            ipc.enable_nested_stop_escape();
        }
        if std::env::var_os("KYLVER_NESTED_SIMULATE_HDR").is_some_and(|v| v == "1") {
            self.state.simulated_nested_hdr = true;
            info!(
                target: super::LOG_TARGET,
                "KYLVER_NESTED_SIMULATE_HDR=1 enabled linear BT.2020 nested HDR preview"
            );
        }
        if let Some(sig) = self.signal_watcher.drain_signal() {
            info!(target: super::LOG_TARGET, signal = %sig,
                "received shutdown signal during startup; stopping nested compositor"
            );
            self.state.should_quit = true;
        }

        let mut scheduler = Scheduler::new(self)?;
        let mut pace = FramePace::new(Instant::now());
        while !self.state.should_quit {
            if let Some(sig) = self.signal_watcher.drain_signal() {
                info!(target: super::LOG_TARGET, signal = %sig,
                    "received shutdown signal; stopping nested compositor"
                );
                self.state.should_quit = true;
                break;
            }

            if !self.pump_events() {
                break;
            }
            self.poll_outputs();
            self.dispatch_clients()?;
            self.poll_services();
            self.poll_lock();
            self.poll_redraw();
            // Apply DPMS transitions before the next input event, even between frames.
            let action = self.power.plan(&mut self.state, &mut self.needs_redraw);
            let recording = self.state.capture.recording_deadline();
            pace.service(self, action, recording)?;
            if !self.state.should_quit {
                scheduler.wait(self.wait_interval(&pace))?;
            }
        }
        self.state.shutdown_hdr_state();
        Ok(())
    }

    fn pump_events(&mut self) -> bool {
        self.pending_events.clear();
        let mut collector = FrameEventCollector {
            adapter: &mut self.input_adapter,
            start_time: self.state.start_time,
            events: &mut self.pending_events,
        };
        let status = self
            .event_loop
            .pump_app_events(Some(Duration::ZERO), &mut collector);
        let policy = self.graphics.scene.ssd_negotiation();
        let mut events = std::mem::take(&mut self.pending_events);
        for event in events.drain(..) {
            if let Some(ipc) = &mut self.session.ipc_server {
                match &event {
                    NestedEvent::FocusChanged(false) | NestedEvent::Occluded(true) => {
                        ipc.suspend_broker(&self.state);
                        ipc.flush_broker_releases(&mut self.state);
                    }
                    NestedEvent::Input(input) => {
                        let stopped = ipc.intercept_broker_stop(&self.state, input);
                        ipc.flush_broker_releases(&mut self.state);
                        if stopped {
                            continue;
                        }
                    }
                    _ => {}
                }
            }
            let is_expose = matches!(event, NestedEvent::RedrawRequested);
            let outcome = apply_nested_event_with_dpms(
                event,
                &mut self.state,
                &mut self.graphics.scene.ssd_hover,
                &mut self.ssd_buttons,
                policy,
                &mut self.power.controller,
                Instant::now(),
            );
            self.apply_outcome(outcome, is_expose);
        }
        self.pending_events = events;
        !matches!(status, PumpStatus::Exit(_)) && !self.state.should_quit
    }

    fn apply_outcome(&mut self, outcome: NestedEventOutcome, is_expose: bool) {
        if outcome.dpms_woken {
            self.power.record_wake(&self.state);
        }
        self.needs_redraw |= outcome.needs_redraw;
        let resize = outcome
            .resized
            .or_else(|| outcome.scale_120_changed.map(|_| self.sync_dimensions()));
        if let Some((w, h)) = resize {
            self.graphics
                .surface_host
                .resize(self.graphics.panel_host.context(), w, h);
        }
        if resize.is_some() || is_expose {
            self.power.exposed(&self.state);
        }
        if let Some(icon) = outcome.ssd_cursor_icon {
            self.set_host_cursor(icon);
        }
    }

    fn set_host_cursor(&self, icon: SsdCursorIcon) {
        let icon = if self.state.broker_activity {
            SsdCursorIcon::Default
        } else {
            icon
        };
        self.window.set_cursor(map_ssd_cursor_icon(icon));
    }

    pub(super) fn sync_dimensions(&mut self) -> (u32, u32) {
        sync_nested_window_dimensions(&self.window, &mut self.state, &mut self.input_adapter)
    }

    fn poll_outputs(&mut self) {
        self.state.poll_plugin_reloads();
        self.state.poll_hdr_runtime_events();
        let _ = self.state.poll_capture_completions();
        while let Some(change) = self.state.take_pending_output_change() {
            if self
                .state
                .primary_output()
                .is_some_and(|primary| primary.info.name == change.name)
            {
                let target_w = change.width.max(1);
                let target_h = change.height.max(1);
                if (target_w, target_h) != self.graphics.surface_host.size() {
                    let _ = self
                        .window
                        .request_inner_size(PhysicalSize::new(target_w, target_h));
                }
            }
            self.needs_redraw = true;
        }
    }

    fn dispatch_clients(&mut self) -> anyhow::Result<()> {
        // A busy listener stays readable. Give existing clients and timers a turn.
        for _ in 0..ACCEPTS_PER_LISTENER {
            let Some(stream) = self
                .listener
                .accept()
                .context("Wayland socket accept failed")?
            else {
                break;
            };
            let client_state = classify_accepted_client(
                &stream,
                self.session.shell_supervisor.mode(),
                self.session.external_trust.as_ref(),
            );
            match self
                .display
                .handle()
                .insert_client(stream, Arc::new(client_state))
            {
                Ok(client) => self.clients.push(client),
                Err(err) => {
                    warn!(target: super::LOG_TARGET, error = %err, "failed to insert Wayland client")
                }
            }
        }

        self.session
            .security_contexts
            .poll(&mut self.state, &self.display.handle());

        self.display
            .dispatch_clients(&mut self.state)
            .context("Wayland client dispatch failed")?;
        self.state.color_management.flush_pending_info_done();

        self.session
            .security_contexts
            .poll(&mut self.state, &self.display.handle());

        if let Some(ref mut xw) = self.session.xwayland {
            xw.dispatch(&mut self.state);
        }
        let _ = self.state.poll_clipboard_persistence();

        // Reclaim GPU textures immediately for destroyed client `wl_buffer` objects.
        let evicted = self.state.take_evicted_client_buffers();
        self.graphics.scene.evict_client_buffers(&evicted);
        Ok(())
    }

    fn poll_services(&mut self) {
        let was_active = self.state.broker_activity;
        if self.state.broker_badge_presented()
            && (!self.window.has_focus() || self.window.is_minimized() == Some(true))
        {
            self.state.invalidate_broker_badge();
            if let Some(ipc) = &mut self.session.ipc_server {
                ipc.suspend_broker(&self.state);
                ipc.flush_broker_releases(&mut self.state);
            }
        }
        if let Some(ref mut srv) = self.session.ipc_server
            && srv.poll_with_accept_limit(&mut self.state, ACCEPTS_PER_LISTENER)
        {
            if was_active != self.state.broker_activity {
                self.set_host_cursor(self.graphics.scene.ssd_hover.cursor_icon());
            }
            self.needs_redraw = true;
        }

        if poll_shell_supervisor(
            &mut self.session.shell_supervisor,
            &mut self.state,
            crate::ShellPollContext {
                display_handle: &self.display.handle(),
                socket_name: &self.socket_name,
                extra_env: &self.session.session_env_pairs,
                notify_systemd: true,
            },
        ) {
            self.needs_redraw = true;
        }

        if self.session.dbus_bridge.poll(&mut self.state) {
            self.needs_redraw = true;
        }
    }

    fn poll_lock(&mut self) {
        let poll_now = Instant::now();
        if self.state.poll_session_lock() {
            self.needs_redraw = true;
        }
        self.state.poll_idle_notifications(poll_now);
        if self.state.poll_key_repeat(poll_now) {
            self.needs_redraw = true;
        }
        if !self.state.is_session_lock_secure() {
            self.locked_frame_submitted = false;
        }
        if self
            .session
            .logind
            .poll(&mut self.state, self.locked_frame_submitted, poll_now)
            .handled_any
        {
            self.needs_redraw = true;
        }
        if !matches!(
            self.session.locker_supervisor.poll(
                &mut self.state,
                &self.socket_name,
                &self.session.session_env_pairs,
                poll_now
            ),
            LockerPollOutcome::Unchanged
        ) {
            self.needs_redraw = true;
        }
    }

    fn poll_redraw(&mut self) {
        if self.state.tick_stash_suspend(Instant::now()) {
            self.needs_redraw = true;
        }
        if self.state.tick_night_light() {
            self.needs_redraw = true;
        }
        if !self
            .state
            .gamma_control
            .take_night_light_resume_needed()
            .is_empty()
        {
            self.needs_redraw = true;
        }

        if self.graphics.scene.sync_cursor_generation(&self.state) {
            self.set_host_cursor(self.graphics.scene.ssd_hover.cursor_icon());
            self.needs_redraw = true;
        }

        if self.state.take_needs_redraw() {
            self.needs_redraw = true;
        }
    }
}

impl FrameTarget for NestedBackend {
    fn draw_frame(&mut self, action: NestedDpmsRenderAction) -> anyhow::Result<FrameResult> {
        self.render(action)
    }

    fn record_frame(&mut self) -> anyhow::Result<()> {
        self.capture_offscreen()
    }

    // Deliver frame callbacks to visible and actively captured off-workspace windows even
    // when the active workspace is idle (so toplevel screencasts on inactive workspaces
    // continue at full nested cadence), while throttling uncaptured inactive-workspace
    // windows to `INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL`.
    fn frame_callbacks(&mut self, sent_visible_frame_callbacks: bool) {
        if !sent_visible_frame_callbacks && self.state.has_visible_pending_frame_callbacks() {
            self.state.send_visible_frame_callbacks();
        }
        if self.state.has_inactive_pending_frame_callbacks()
            && self.last_inactive_frame_cb.elapsed() >= INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL
        {
            self.state.send_inactive_frame_callbacks();
            self.last_inactive_frame_cb = Instant::now();
        }
    }

    fn flush_clients(&mut self) -> anyhow::Result<()> {
        // Unconditionally flush any deferred shell and Rune surface `frame_done` acknowledgements
        // (including from offscreen capture passes, skipped frames, or `GPU_LOST` recovery) before
        // flushing the Wayland socket so out-of-process clients never stall.
        self.flush_frame_dones();

        self.state
            .flush_display_clients(&mut self.display)
            .context("Wayland client flush failed")?;
        Ok(())
    }
}

impl NestedBackend {
    fn wait_interval(&self, pace: &FramePace) -> Duration {
        let now = Instant::now();
        // The IPC fd covers the listener only. Keep the bounded fallback for accepted streams.
        let ipc_wait = self
            .session
            .ipc_server
            .as_ref()
            .is_some_and(|srv| srv.needs_poll(&self.state))
            .then_some(Duration::from_millis(4));
        pace.timeout(
            now,
            self.state.capture.recording_deadline(),
            &[
                ipc_wait,
                self.session.shell_supervisor.next_wakeup(now),
                self.session
                    .xwayland
                    .as_ref()
                    .and_then(|xw| xw.next_wakeup(now)),
                self.state.night_light.next_wakeup(now),
                self.state.next_idle_deadline(now),
                self.state.next_stash_freeze_deadline(now),
                self.state.next_key_repeat_deadline(now),
                self.graphics
                    .scene
                    .span_debounce_deadline()
                    .map(|deadline| pace.frame_gated_wait(now, deadline)),
                self.session.logind.next_deadline(now),
                self.session.locker_supervisor.next_deadline(now),
            ],
        )
    }
}

/// Computes the earliest wakeup interval for the nested event loop across the base frame pace
/// and all optional subsystem deadlines (capture, shell supervisor, XWayland, Night Light,
/// `ext-idle-notify-v1`, `logind`, and locker backoff).
#[must_use]
pub(super) fn compute_nested_wait_interval(
    base: Duration,
    deadlines: &[Option<Duration>],
) -> Duration {
    let mut interval = base;
    for wait in deadlines.iter().flatten() {
        interval = interval.min(*wait);
    }
    interval
}
