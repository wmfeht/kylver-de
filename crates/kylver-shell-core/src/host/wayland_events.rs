// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_services::IdleNotificationKind;

use crate::luau_host::LUAU_PANEL_SURFACE_ID;
use crate::surface::{HDR_POPOVER_SURFACE_ID, TOOLTIP_SURFACE_ID};
use crate::wayland::WaylandEvent;

use super::panels::guard_panel_call;
use super::transport::{HostTransport, SurfaceKey};
use super::{CommandRoute, HostRuntime, KeyInput, PointerClick};

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn process_wayland_events(&mut self) {
        let events = self.wayland.drain_events();
        for event in events {
            self.process_event(event);
        }
    }

    fn process_event(&mut self, event: WaylandEvent) {
        use WaylandEvent::*;
        match event {
            observe @ ObservePanel { .. } => self.panel_control_event(observe),
            command @ (LauncherCommand { .. }
            | BarCommand { .. }
            | ShellCommand { .. }
            | CaptureCommand { .. }
            | HdrPopoverCommand { .. }
            | LaunchDesktopApp { .. }) => self.command_event(command),
            system @ (OutputChanged(_)
            | StateSnapshot(_)
            | ThemeChanged(_)
            | GpuReset
            | CaptureEvent(_)
            | DpmsChanged { .. }
            | LockStateChanged { .. }
            | HdrStateSnapshot(_)
            | KeybindsSnapshot(_)
            | HdrRevertPending { .. }
            | IdleChanged { .. }) => self.system_event(system),
            panel @ (PanelConfigure { .. } | PanelFrameDone { .. } | PanelClosed { .. }) => {
                self.panel_event(panel)
            }
            desktop @ (DesktopCapabilities(_)
            | DesktopVisibility { .. }
            | DesktopFrameSample { .. }
            | DesktopPresented { .. }
            | DesktopRejected { .. }) => self.desktop_protocol_event(desktop),
            input @ (PointerMove { .. }
            | PointerLeave { .. }
            | PointerButton { .. }
            | PointerScroll { .. }) => self.pointer_event(input),
            keyboard @ (KeyboardEnter { .. }
            | KeyboardLeave { .. }
            | KeyboardKey { .. }
            | KeyboardModifiers { .. }
            | KeyboardRepeatInfo(_)) => self.keyboard_event(keyboard),
            text_or_touch @ (ImeFocus { .. }
            | ImePreedit { .. }
            | ImeCommit { .. }
            | ImeDeleteSurrounding { .. }
            | Touch { .. }) => self.text_or_touch_event(text_or_touch),
        }
    }

    fn panel_control_event(&mut self, event: WaylandEvent) {
        if let WaylandEvent::ObservePanel {
            surface_id,
            reply,
            deadline,
        } = event
        {
            if let Ok(fd) = std::sync::Arc::try_unwrap(reply) {
                self.request_observation(SurfaceKey::Wayland(surface_id), fd, deadline);
            }
        } else {
            unreachable!("only panel control events are routed here");
        }
    }

    fn command_event(&mut self, event: WaylandEvent) {
        use WaylandEvent::*;
        match event {
            LauncherCommand { action, route } => {
                self.handle_launcher_command(&action, route.as_deref())
            }
            BarCommand { action } => self.handle_bar_command(&action),
            ShellCommand {
                seq,
                target,
                action,
                args_json,
            } => self.handle_shell_command(
                CommandRoute {
                    seq,
                    target: &target,
                    action: &action,
                },
                &args_json,
            ),
            CaptureCommand { action, args_json } => {
                self.handle_capture_command(&action, &args_json)
            }
            HdrPopoverCommand {
                action,
                target_window_id,
                output_name,
            } => self.handle_hdr_popover_command(&action, target_window_id, &output_name),
            LaunchDesktopApp {
                request_id,
                desktop_id,
                target_workspace,
            } => self.handle_launch_desktop_app(request_id, &desktop_id, target_workspace),
            _ => unreachable!("only command events are routed here"),
        }
    }

    fn system_event(&mut self, event: WaylandEvent) {
        use WaylandEvent::*;
        match event {
            OutputChanged(change) => self.handle_output_change(change),
            StateSnapshot(snapshot) => self.compositor_snapshot(*snapshot),
            ThemeChanged(payload) => self.theme_changed(&payload),
            GpuReset => self.gpu_reset(),
            CaptureEvent(ev) => self.capture_event(ev),
            DpmsChanged {
                output_name,
                powered,
            } => self.dpms_changed(&output_name, powered),
            LockStateChanged { locked, secure } => self.lock_changed(locked, secure),
            HdrStateSnapshot(snapshot) => self.handle_hdr_state_snapshot(*snapshot),
            KeybindsSnapshot(keybinds) => self.keybinds_snapshot(keybinds),
            HdrRevertPending {
                output_name,
                remaining_secs,
                error_message,
            } => self.handle_hdr_revert_pending(
                &output_name,
                remaining_secs,
                error_message.as_deref(),
            ),
            IdleChanged { kind, idled } => self.idle_changed(kind, idled),
            _ => unreachable!("only system events are routed here"),
        }
    }

    fn capture_event(&self, ev: kylver_protocol::ipc::CaptureEventPayload) {
        let annotate_path = match &ev {
            kylver_protocol::ipc::CaptureEventPayload::ScreenshotSaved {
                path,
                annotate: true,
                ..
            } => Some(path.clone()),
            _ => None,
        };
        self.hub.record_capture_event(ev);
        if let Some(path) = annotate_path {
            self.annotate_screenshot(path);
        }
    }

    fn panel_event(&mut self, event: WaylandEvent) {
        use WaylandEvent::*;
        match event {
            PanelConfigure {
                panel_id,
                surface_id,
                width,
                height,
                scale_120,
                output_name,
            } => {
                let surface_key = surface_id.map(SurfaceKey::Wayland);
                self.handle_panel_configure(
                    &panel_id,
                    surface_key.as_ref(),
                    super::PanelConfigure {
                        width,
                        height,
                        scale_120,
                        output_name: &output_name,
                    },
                );
            }
            PanelFrameDone {
                panel_id,
                surface_id,
                slot_idx,
                frame_seq,
            } => {
                let surface_key = surface_id.map(SurfaceKey::Wayland);
                self.frame_done(&panel_id, surface_key.as_ref(), slot_idx, frame_seq);
            }
            PanelClosed {
                panel_id,
                surface_id,
            } => {
                let surface_key = surface_id.map(SurfaceKey::Wayland);
                self.panel_closed(panel_id, surface_key.as_ref());
            }
            _ => unreachable!("only panel events are routed here"),
        }
    }

    fn pointer_event(&mut self, event: WaylandEvent) {
        use SurfaceKey::Wayland;
        use WaylandEvent::*;
        match event {
            PointerMove { surface_id, x, y } => {
                self.handle_pointer_move_at(Wayland(surface_id), (x, y), Instant::now())
            }
            PointerLeave { surface_id } => {
                self.handle_pointer_leave_at(Wayland(surface_id), Instant::now())
            }
            PointerButton {
                surface_id,
                x,
                y,
                button,
                pressed,
            } => self.handle_pointer_button_at(
                Wayland(surface_id),
                PointerClick {
                    x,
                    y,
                    button,
                    pressed,
                },
                Instant::now(),
            ),
            PointerScroll { surface_id, event } => {
                self.dispatch_input(Wayland(surface_id), "on_pointer_wheel", |d, _| {
                    d.on_pointer_wheel(event)
                })
            }
            _ => unreachable!("only pointer events are routed here"),
        }
    }

    fn keyboard_event(&mut self, event: WaylandEvent) {
        use SurfaceKey::Wayland;
        use WaylandEvent::*;
        match event {
            KeyboardEnter { surface_id } => self.keyboard_focus(Wayland(surface_id), true),
            KeyboardLeave { surface_id } => self.keyboard_focus(Wayland(surface_id), false),
            KeyboardKey {
                surface_id,
                raw_keycode,
                event,
                pressed,
                repeats,
            } => self.handle_keyboard_key(
                Wayland(surface_id),
                KeyInput {
                    raw_keycode,
                    event,
                    pressed,
                    repeats,
                },
            ),
            KeyboardModifiers {
                surface_id,
                mods,
                mod_state,
            } => {
                if let Some(id) = surface_id {
                    self.dispatch_input(Wayland(id), "on_modifiers", |d, _| {
                        d.on_modifiers(mods, mod_state)
                    });
                }
            }
            KeyboardRepeatInfo(info) => {
                if info.rate_hz <= 0 {
                    self.held_repeat = None;
                }
            }
            _ => unreachable!("only keyboard events are routed here"),
        }
    }

    fn text_or_touch_event(&mut self, event: WaylandEvent) {
        use SurfaceKey::Wayland;
        use WaylandEvent::*;
        match event {
            ImeFocus {
                surface_id,
                entered,
            } => self.ime_focus(surface_id, entered),
            ImePreedit {
                surface_id,
                text,
                cursor_begin,
                cursor_end,
            } => self.dispatch_input(Wayland(surface_id), "on_ime_preedit", |d, _| {
                d.on_ime_preedit(text, cursor_begin, cursor_end)
            }),
            ImeCommit { surface_id, text } => {
                self.dispatch_input(Wayland(surface_id), "on_ime_commit", |d, _| {
                    d.on_ime_commit(text)
                })
            }
            ImeDeleteSurrounding {
                surface_id,
                before_length,
                after_length,
            } => self.dispatch_input(Wayland(surface_id), "on_ime_delete_surrounding", |d, _| {
                d.on_ime_delete_surrounding(before_length, after_length)
            }),
            Touch {
                surface_id,
                id,
                phase,
                x,
                y,
                time_ms,
            } => self.dispatch_input(Wayland(surface_id), "on_touch", |d, _| {
                d.on_touch(id, phase, x, y, time_ms)
            }),
            _ => unreachable!("only IME and touch events are routed here"),
        }
    }

    fn keybinds_snapshot(&mut self, keybinds: Vec<kylver_protocol::ipc::KeybindSummary>) {
        self.hub.update_keybinds(keybinds);
        if !self.snapshot_channel_active {
            self.apply_service_snapshot(self.hub.snapshot_arc());
        }
    }

    fn sync_dpms_monitor_cache(&self, was_dpms_on: bool, next_dpms_on: bool) {
        if was_dpms_on && !next_dpms_on {
            self.hub.monitors().invalidate_cache(None);
        } else if !was_dpms_on && next_dpms_on {
            let _ = self.hub.monitors().request_refresh_if_stale();
        }
    }

    fn compositor_snapshot(&mut self, snapshot: kylver_protocol::ipc::CompositorSnapshot) {
        let was_dpms_on = self.idle_daemon.lock_status().dpms_on;
        let next_dpms_on = snapshot.dpms_on;
        let should_dismiss_hdr = snapshot.locked || snapshot.overview.is_some();
        let locked = snapshot.locked;
        if locked {
            self.revoke_observation();
        }
        let _ = self
            .idle_daemon
            .sync_from_compositor_snapshot(locked, next_dpms_on);
        self.idle_daemon.sync_to_service(self.hub.idle());
        self.hub.update_compositor_snapshot(snapshot);
        if !self.snapshot_channel_active {
            self.apply_service_snapshot(self.hub.snapshot_arc());
        }
        if should_dismiss_hdr {
            self.dismiss_hdr_popover();
        }
        self.sync_dpms_monitor_cache(was_dpms_on, next_dpms_on);
    }

    fn theme_changed(&self, toml_payload: &str) {
        if let Err(err) = self.hub.apply_compositor_theme_toml(toml_payload) {
            tracing::warn!(target: super::LOG_TARGET, error = %err, "failed to apply theme_changed payload");
        }
    }

    fn gpu_reset(&mut self) {
        self.revoke_observation();
        tracing::info!(target: super::LOG_TARGET, "received compositor gpu_reset; resyncing all panel atlases");
        for panel in self.panels.values_mut() {
            panel.in_flight_seq = None;
            let id = panel.panel_id.clone();
            let _ = guard_panel_call(&id, "on_gpu_reset", || {
                panel.driver.on_gpu_reset();
            });
        }
    }

    fn dpms_changed(&mut self, output_name: &str, powered: bool) {
        let _ = self.idle_daemon.on_dpms_changed(output_name, powered);
        self.idle_daemon.sync_to_service(self.hub.idle());
        let trimmed = output_name.trim();
        let target = (!trimmed.is_empty()).then_some(trimmed);
        if !powered {
            self.hub.monitors().invalidate_cache(target);
        } else if let Some(connector) = target {
            let _ = self
                .hub
                .monitors()
                .request_connector_refresh_if_stale(connector);
        } else {
            let _ = self.hub.monitors().request_refresh_if_stale();
        }
    }

    fn lock_changed(&mut self, locked: bool, secure: bool) {
        let _ = self.idle_daemon.on_lock_state_changed(locked, secure);
        self.idle_daemon.sync_to_service(self.hub.idle());
        if locked {
            self.revoke_observation();
            self.dismiss_hdr_popover();
        }
    }

    fn idle_changed(&mut self, kind: IdleNotificationKind, idled: bool) {
        let actions = self.idle_daemon.on_idle_notification(kind, idled);
        self.execute_idle_actions(&actions);
        self.idle_daemon.sync_to_service(self.hub.idle());
    }

    pub(super) fn stale_panel_surface(
        &self,
        panel_id: &str,
        surface_key: Option<&SurfaceKey>,
    ) -> bool {
        let Some(key) = surface_key else {
            return false;
        };
        self.panels
            .get(panel_id)
            .is_none_or(|p| p.wayland.surface_key() != *key)
    }

    pub(super) fn frame_done(
        &mut self,
        panel_id: &str,
        surface_key: Option<&SurfaceKey>,
        slot_idx: u32,
        frame_seq: u32,
    ) {
        if self.stale_panel_surface(panel_id, surface_key) {
            return;
        }
        let allowed = self.observation_allowed();
        if !allowed {
            self.revoke_observation();
        }
        let Some((current, acknowledged)) = self.panels.get_mut(panel_id).map(|panel| {
            let current = panel.in_flight_seq == Some(frame_seq);
            if current {
                panel.in_flight_seq = None;
            }
            let acknowledged = guard_panel_call(panel_id, "on_frame_done", || {
                panel.driver.on_frame_done(slot_idx, frame_seq);
            })
            .is_some();
            (current, acknowledged)
        }) else {
            return;
        };
        if current && allowed {
            let frame = acknowledged.then_some((slot_idx, frame_seq));
            self.complete_observation_frame(panel_id, frame);
        }
    }

    fn close_ephemeral_luau_panel(&mut self) -> bool {
        let _ = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .dismiss();
        if self.luau_panel_factory.is_some() {
            let _ = self.unmount_luau_panel(true);
            self.refresh_bar_popout_owners();
            return true;
        }
        self.last_luau_popout = None;
        false
    }

    fn remove_closed_panel(&mut self, panel_id: &str) {
        self.clear_panel_focus(panel_id);
        let cleared_hover = self.clear_hover(panel_id);
        let matched_tooltip_source = self.tooltip_source_panel_id.as_deref() == Some(panel_id);
        if let Some(mut panel) = self.panels.remove(panel_id) {
            let _ = guard_panel_call(panel_id, "set_visible", || {
                panel.driver.set_visible(false);
            });
            self.revoke_observation_if_targeting(&mut panel);
            let surface_key = panel.wayland.surface_key();
            self.clear_held_repeat_for_surface(&surface_key);
            self.wayland.unregister_surface(&surface_key);
            drop(panel.wayland);
        }
        if cleared_hover || matched_tooltip_source {
            self.dismiss_tooltip_at(Instant::now(), false);
        }
    }

    pub(super) fn panel_closed(&mut self, panel_id: String, surface_key: Option<&SurfaceKey>) {
        if self.stale_panel_surface(&panel_id, surface_key) {
            return;
        }
        if panel_id == TOOLTIP_SURFACE_ID {
            self.dismiss_tooltip_at(Instant::now(), false);
            self.rebind_mounted_tooltip_unpinned();
            return;
        }
        if panel_id == HDR_POPOVER_SURFACE_ID {
            self.dismiss_hdr_popover();
            return;
        }
        if panel_id == LUAU_PANEL_SURFACE_ID && self.close_ephemeral_luau_panel() {
            return;
        }
        self.remove_closed_panel(&panel_id);
        if panel_id == LUAU_PANEL_SURFACE_ID {
            self.refresh_bar_popout_owners();
        }
    }

    fn desktop_protocol_event(&mut self, event: WaylandEvent) {
        let Some(coord_arc) = self.desktop_widgets.as_ref() else {
            return;
        };
        match event {
            WaylandEvent::DesktopCapabilities(caps) => {
                let mut coord = coord_arc
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                coord.negotiate_capabilities(Some(caps));
            }
            WaylandEvent::DesktopRejected {
                panel_id,
                scene_seq,
                record_index,
                reason,
                ..
            } => {
                tracing::warn!(
                    panel_id = %panel_id,
                    scene_seq,
                    record_index,
                    reason = %reason,
                    "compositor rejected desktop widget scene revision"
                );
            }
            WaylandEvent::DesktopVisibility { .. }
            | WaylandEvent::DesktopFrameSample { .. }
            | WaylandEvent::DesktopPresented { .. } => {}
            _ => {}
        }
    }
}
