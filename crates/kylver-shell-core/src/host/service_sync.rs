// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_services::{
    IdleAction, IdleNotificationKind, ServiceHub, ServiceSlice, ShellSnapshot, SliceRevisions,
};

use crate::idle_daemon::{IdleCommandSink, IdleTimerSink, suspend_via_logind};
use crate::luau_host::clock_requires_second_ticks;
use crate::overlay_host::TooltipCommand;
use crate::surface::{
    CAPTURE_HUD_SURFACE_ID, DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, DpmsMode, OutputInfo,
    PanelRole, SurfaceContext,
};

use super::panels::guard_panel_call;
use super::transport::HostTransport;
use super::{HostRuntime, PanelLayout};

struct TransportTimerSink<'a, T: HostTransport>(&'a mut T);

impl<T: HostTransport> IdleTimerSink for TransportTimerSink<'_, T> {
    fn register_idle_timeout(&mut self, kind: IdleNotificationKind, timeout_ms: u32) -> bool {
        self.0.register_idle_timeout(kind, timeout_ms)
    }

    fn clear_idle_timeout(&mut self, kind: IdleNotificationKind) {
        self.0.clear_idle_timeout(kind);
    }
}

struct TransportCommandSink<'a, T: HostTransport> {
    wayland: &'a T,
    hub: &'a ServiceHub,
}

impl<T: HostTransport> IdleCommandSink for TransportCommandSink<'_, T> {
    fn set_dpms(&mut self, mode: DpmsMode, output_name: Option<&str>) {
        let _ = self.wayland.set_dpms(mode, output_name);
    }

    fn request_lock(&mut self) {
        let _ = self.wayland.request_lock();
    }

    fn request_suspend(&mut self) {
        drop(self.hub.spawn_task(async {
            if let Err(err) = suspend_via_logind().await {
                tracing::warn!(target: super::LOG_TARGET, error = %err, "idle auto-suspend request failed");
            }
        }));
    }
}

struct Changes {
    previous: SliceRevisions,
    config: bool,
    theme: bool,
    idle_policy: bool,
    power: bool,
}

impl Changes {
    fn new(previous: &ShellSnapshot, snapshot: &ShellSnapshot) -> Self {
        let changed = |slice| snapshot.slices.any_changed(&previous.slices, &[slice]);
        Self {
            previous: previous.slices,
            config: changed(ServiceSlice::Config),
            theme: changed(ServiceSlice::Theme),
            // Wayland labels notify Idle subscribers too. Replaying unchanged policy
            // here can wake an explicitly powered-off display while inhibited.
            idle_policy: changed(ServiceSlice::Idle) && previous.idle != snapshot.idle,
            power: changed(ServiceSlice::Power),
        }
    }

    fn affects_idle(&self) -> bool {
        self.config || self.idle_policy || self.power
    }
}

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn arm_idle_timers(&mut self) {
        let mut sink = TransportTimerSink(&mut self.wayland);
        self.idle_daemon.arm_timers(&mut sink);
        self.idle_daemon.sync_to_service(self.hub.idle());
    }

    pub(super) fn execute_idle_actions(&self, actions: &[IdleAction]) {
        if actions.is_empty() {
            return;
        }
        let mut cmd_sink = TransportCommandSink {
            wayland: &self.wayland,
            hub: &self.hub,
        };
        self.idle_daemon
            .execute_actions_async(actions, &self.hub, &mut cmd_sink);
    }

    pub(super) fn sync_clock_precision(&self) {
        let guard = self
            .ext_configs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let needed =
            clock_requires_second_ticks(&self.latest_snapshot.config, guard.get("kylver.clock"));
        drop(guard);
        self.hub.set_clock_seconds_needed(needed);
    }

    pub(super) fn apply_service_snapshot(&mut self, snapshot: Arc<ShellSnapshot>) {
        if snapshot.revision < self.latest_snapshot.revision
            || (snapshot.revision == self.latest_snapshot.revision
                && snapshot.slices.changed_slices(&self.last_slices).is_empty())
        {
            return;
        }
        let prev_slices = self.last_slices;

        let changes = Changes::new(&self.latest_snapshot, &snapshot);
        let compositor_changed = snapshot
            .slices
            .any_changed(&prev_slices, &[ServiceSlice::Compositor]);
        let notifications_changed = snapshot
            .slices
            .any_changed(&prev_slices, &[ServiceSlice::Notifications]);
        self.update_service_state(&snapshot);
        if changes.config {
            self.sync_clock_precision();
        }
        if changes.theme {
            self.refresh_tooltip_style();
        }
        if changes.affects_idle() {
            self.update_idle_state(&snapshot, &changes);
        }
        if notifications_changed {
            self.sync_toasts();
        }
        if snapshot.slices.capture > prev_slices.capture
            && self.panels.contains_key(CAPTURE_HUD_SURFACE_ID)
        {
            let recording = snapshot.capture.status.recording;
            self.set_panel_visibility(CAPTURE_HUD_SURFACE_ID, recording);
        }

        if changes.config || compositor_changed {
            self.reconcile_bar_outputs();
        }
        self.refresh_subscribers(&changes);
    }

    fn update_service_state(&mut self, snapshot: &Arc<ShellSnapshot>) {
        let prev_slices = self.last_slices;
        let pipewire_changed = snapshot.slices.pipewire > prev_slices.pipewire;
        let media_changed = snapshot.slices.media > prev_slices.media;
        let tray_changed = snapshot.slices.tray > prev_slices.tray;
        let launcher_changed = snapshot.slices.launcher > prev_slices.launcher;
        self.activity_pipewire_ready |= pipewire_changed;
        self.activity_media_ready |= media_changed;
        self.activity_tray_ready |= tray_changed;
        let activity_changed = pipewire_changed || media_changed || tray_changed;
        self.last_slices = snapshot.slices;
        self.latest_snapshot = Arc::clone(snapshot);

        if activity_changed {
            self.sync_activity_snapshot_if_changed(false);
        }
        if launcher_changed {
            self.sync_app_catalog_if_changed(false);
        }
    }

    fn refresh_tooltip_style(&mut self) {
        self.tooltips
            .set_style_from_tokens(&self.latest_snapshot.theme.tokens);
        if let Some(req) = self.tooltips.visible_request() {
            self.apply_tooltip_command(TooltipCommand::Show(req));
        }
    }

    fn update_idle_state(&mut self, snapshot: &ShellSnapshot, changes: &Changes) {
        let mut idle_actions = Vec::new();
        let mut needs_rearm = false;
        if changes.config {
            let mut timer_sink = TransportTimerSink(&mut self.wayland);
            idle_actions.extend(
                self.idle_daemon
                    .on_config_changed(&snapshot.config.idle, &mut timer_sink),
            );
        }
        if changes.idle_policy {
            let (actions, rearm) = self.idle_daemon.on_idle_snapshot(&snapshot.idle);
            idle_actions.extend(actions);
            needs_rearm |= rearm;
        }
        if changes.power {
            let (_, rearm) = self.idle_daemon.on_power_snapshot(&snapshot.power);
            needs_rearm |= rearm;
        }
        if needs_rearm {
            let mut timer_sink = TransportTimerSink(&mut self.wayland);
            self.idle_daemon.arm_timers(&mut timer_sink);
        }
        self.execute_idle_actions(&idle_actions);
        self.idle_daemon.sync_to_service(self.hub.idle());
    }

    fn sync_toasts(&mut self) {
        let has_toasts = !self.latest_snapshot.notifications.active_toasts.is_empty();
        let toast_panels: Vec<String> = self
            .panels
            .iter()
            .filter(|(_, p)| p.driver.spec().role == PanelRole::Notification)
            .map(|(id, _)| id.clone())
            .collect();
        for id in toast_panels {
            self.set_panel_visibility(&id, has_toasts);
        }
    }

    fn refresh_subscribers(&mut self, changes: &Changes) {
        let panel_ids: Vec<String> = self.panels.keys().cloned().collect();
        let popout_owner = self.effective_active_popout_owner();

        for id in panel_ids {
            self.refresh_subscriber(id, changes, popout_owner.as_deref());
        }
    }

    fn refresh_subscriber(&mut self, id: String, changes: &Changes, popout_owner: Option<&str>) {
        let Some(panel) = self.panels.get_mut(&id) else {
            return;
        };
        let interested = self
            .last_slices
            .any_changed(&changes.previous, panel.driver.interested_slices());
        if !interested && !changes.config {
            return;
        }
        let output = panel.output.clone();
        let output_size = output.as_ref().map_or(
            (DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT),
            OutputInfo::logical_size,
        );
        let prev_logical_size = panel.logical_size;
        let scale = panel.scale;
        let visible = panel.driver.is_visible();
        let pre_ctx = SurfaceContext {
            panel_id: id.clone(),
            snapshot: Arc::clone(&self.latest_snapshot),
            output: output.clone(),
            logical_size: prev_logical_size,
            scale,
            visible,
            active_popout_owner: popout_owner.map(str::to_owned),
        };

        let mut desired_visible = None;
        let mut desired_output = None;
        let called = guard_panel_call(&id, "on_context", || {
            panel.driver.on_context(&pre_ctx);
            desired_visible = panel.driver.preferred_visibility();
            desired_output = panel.driver.preferred_output_name();
        });
        if called.is_none() {
            self.recover_from_panel_panic(&id);
            return;
        }
        self.sync_panel_preferences(&id, visible, (desired_visible, desired_output));
        if changes.config || changes.theme {
            self.resize_subscriber(id, output_size, popout_owner);
        }
    }

    fn sync_panel_preferences(
        &mut self,
        id: &str,
        current: bool,
        prefs: (Option<bool>, Option<String>),
    ) {
        let (desired_visible, desired_output) = prefs;
        let unpin_osd = id == crate::surface::OSD_HUD_SURFACE_ID
            && desired_output.is_none()
            && self
                .panels
                .get(id)
                .is_some_and(|p| p.output_global_name.is_some());
        if desired_visible.is_some_and(|vis| vis != current) || unpin_osd {
            let next_vis = desired_visible.or(Some(current));
            let _ = self.apply_panel_output_and_visibility(id, next_vis, desired_output);
        }
    }

    fn resize_subscriber(
        &mut self,
        id: String,
        output_size: (f32, f32),
        popout_owner: Option<&str>,
    ) {
        let Some(mut panel) = self.panels.remove(&id) else {
            return;
        };
        let layout = PanelLayout {
            output_size,
            floating: self.latest_snapshot.config.bar.floating,
        };
        let rect = self.compute_panel_rect(&*panel.driver, panel.output.as_ref(), layout);
        let next_size = (rect.width, rect.height);
        let mut resized_panicked = false;
        if panel.logical_size != next_size {
            panel.logical_size = next_size;
            let _ = guard_panel_call(&id, "set_viewport", || {
                panel.driver.set_viewport(next_size, panel.scale);
            });
            let sized_ctx = SurfaceContext {
                panel_id: id.clone(),
                snapshot: Arc::clone(&self.latest_snapshot),
                output: panel.output.clone(),
                logical_size: next_size,
                scale: panel.scale,
                visible: panel.driver.is_visible(),
                active_popout_owner: popout_owner.map(str::to_owned),
            };
            if guard_panel_call(&id, "on_context", || panel.driver.on_context(&sized_ctx)).is_none()
            {
                resized_panicked = true;
            }
        }
        self.sync_panel_properties(&mut panel, rect);
        self.panels.insert(id.clone(), panel);
        if resized_panicked {
            self.recover_from_panel_panic(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_services::{BarLayoutConfig, BarPosition, ShellConfig};

    #[test]
    fn clock_second_ticks_follow_mounted_clock_settings_and_fallback() {
        let mut cfg = ShellConfig::default();
        assert!(!clock_requires_second_ticks(&cfg, None));

        cfg.extensions.set_extension_setting(
            "kylver.clock",
            "show_seconds",
            serde_json::json!(true),
        );
        assert!(clock_requires_second_ticks(&cfg, None));

        cfg.extensions.set_extension_setting(
            "kylver.clock",
            "show_seconds",
            serde_json::json!(false),
        );
        cfg.extensions.set_extension_setting(
            "kylver.clock",
            "format",
            serde_json::json!("%H:%M:%S"),
        );
        assert!(clock_requires_second_ticks(&cfg, None));

        cfg.extensions
            .set_extension_setting("kylver.clock", "format", serde_json::json!("%H:%M"));
        assert!(!clock_requires_second_ticks(&cfg, None));

        let mut runtime_override = serde_json::Map::new();
        runtime_override.insert("show_seconds".to_owned(), serde_json::json!(true));
        assert!(clock_requires_second_ticks(&cfg, Some(&runtime_override)));

        // When kylver.clock is not mounted, fallback horizontal clock needs seconds.
        cfg.bar.layout = Some(BarLayoutConfig::default());
        cfg.bar.show_clock = true;
        cfg.bar.position = BarPosition::Top;
        assert!(clock_requires_second_ticks(&cfg, None));

        cfg.bar.position = BarPosition::Left;
        assert!(!clock_requires_second_ticks(&cfg, None));

        cfg.bar.position = BarPosition::Top;
        cfg.bar.show_clock = false;
        assert!(!clock_requires_second_ticks(&cfg, None));
    }
}
