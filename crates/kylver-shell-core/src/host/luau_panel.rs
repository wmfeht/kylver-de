// SPDX-License-Identifier: MIT

use std::time::Instant;

use crate::luau_host::LUAU_PANEL_SURFACE_ID;
use crate::overlay_host::LogicalRect;
use crate::surface::{
    DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, KeyboardMode, OutputInfo, PanelDriver,
};

use super::panels::guard_panel_call;
use super::transport::{HostTransport, PanelRequest, PanelTransport};
use super::{HostRuntime, MountedPanel, PanelLayout};

fn assemble_ephemeral_luau_panel(
    wayland_panel: Box<dyn PanelTransport>,
    driver: Box<dyn PanelDriver>,
    output: Option<OutputInfo>,
    rect: LogicalRect,
    scale: f32,
) -> MountedPanel {
    let geom = rect.to_protocol_geometry();
    wayland_panel.set_geometry(geom);
    wayland_panel.set_keyboard_interactivity(KeyboardMode::None);
    wayland_panel.set_input_region(Some(&[]));
    wayland_panel.set_visible(false);

    MountedPanel {
        panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
        output_global_name: output.as_ref().map(|o| o.global_name),
        output,
        logical_size: (rect.width, rect.height),
        scale,
        last_geometry: Some(geom),
        last_exclusive_zone: None,
        last_keyboard_mode: Some(KeyboardMode::None),
        last_visible: Some(false),
        awaiting_first_commit: true,
        protected: false,
        a11y: None,
        last_input_region: Some(Vec::new()),
        last_blur_rect: None,
        last_frame_time: Instant::now(),
        in_flight_seq: None,
        last_frame_slot: 0,
        wayland: wayland_panel,
        driver,
    }
}

impl<T: HostTransport> HostRuntime<T> {
    fn active_luau_popout_monitor_gid(&self) -> Option<u32> {
        self.popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active()
            .and_then(|active| active.kind.monitor_global_id())
    }

    fn resolve_luau_panel_output(&self) -> Option<OutputInfo> {
        if let Some(gid) = self.active_luau_popout_monitor_gid()
            && let Some(info) = self.outputs.get(&gid)
        {
            return Some(info.clone());
        }
        if let Some(focused) = self.latest_snapshot.compositor.focused_output()
            && let Some(info) = self
                .outputs
                .values()
                .find(|o| o.connector_name == focused.name)
        {
            return Some(info.clone());
        }
        self.outputs.values().next().cloned()
    }

    pub(super) fn luau_panel_needs_remount(&self, next: &Option<(String, Option<String>)>) -> bool {
        if self.luau_panel_factory.is_none() {
            return false;
        }
        let Some(panel) = self.panels.get(LUAU_PANEL_SURFACE_ID) else {
            return true;
        };
        if *next != self.last_luau_popout {
            return true;
        }
        let Some(target_gid) = self
            .active_luau_popout_monitor_gid()
            .filter(|gid| self.outputs.contains_key(gid))
        else {
            return false;
        };
        let effective_gid = panel
            .output_global_name
            .or_else(|| panel.output.as_ref().map(|o| o.global_name));
        effective_gid != Some(target_gid)
    }

    fn build_ephemeral_luau_driver(&self) -> Result<Box<dyn PanelDriver>, String> {
        let Some(factory) = &self.luau_panel_factory else {
            return Err("luau panel factory is not configured".to_owned());
        };
        match guard_panel_call(LUAU_PANEL_SURFACE_ID, "luau_panel_factory", || {
            factory(self.dispatcher.clone())
        }) {
            Some(Ok(driver)) => Ok(driver),
            Some(Err(err)) => Err(format!("luau panel factory failed: {err}")),
            None => Err("luau panel factory panicked".to_owned()),
        }
    }

    fn init_ephemeral_luau_driver(
        &self,
        driver: &mut dyn PanelDriver,
        output: &Option<OutputInfo>,
        rect: LogicalRect,
        scale: f32,
    ) -> bool {
        let mut ctx = self.initial_panel_context(LUAU_PANEL_SURFACE_ID, output, rect);
        ctx.visible = true;
        let viewport_ok = guard_panel_call(LUAU_PANEL_SURFACE_ID, "set_viewport", || {
            driver.set_viewport((rect.width, rect.height), scale);
        })
        .is_some();
        let visible_ok = viewport_ok
            && guard_panel_call(LUAU_PANEL_SURFACE_ID, "set_visible(true)", || {
                driver.set_visible(true);
            })
            .is_some();
        visible_ok
            && guard_panel_call(LUAU_PANEL_SURFACE_ID, "on_context", || {
                driver.on_context(&ctx);
            })
            .is_some()
    }

    fn fail_ephemeral_luau_panel_mount(&mut self, reason: &str) {
        tracing::warn!(
            target: super::LOG_TARGET,
            panel_id = LUAU_PANEL_SURFACE_ID,
            reason,
            "failed to mount ephemeral luau-panel; dismissing popout"
        );
        let _ = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .dismiss();
        self.last_luau_popout = None;
        self.refresh_bar_popout_owners();
    }

    pub(super) fn mount_ephemeral_luau_panel(
        &mut self,
        next: Option<(String, Option<String>)>,
    ) -> bool {
        if self.luau_panel_factory.is_none() {
            return false;
        }
        if self.panels.contains_key(LUAU_PANEL_SURFACE_ID) {
            let _ = self.unmount_luau_panel(false);
        }

        let mut driver = match self.build_ephemeral_luau_driver() {
            Ok(driver) => driver,
            Err(reason) => {
                self.fail_ephemeral_luau_panel_mount(&reason);
                return false;
            }
        };

        let spec = driver.spec().clone();
        let output = self.resolve_luau_panel_output();
        let output_gid = output.as_ref().map(|o| o.global_name);
        let wayland_panel = match self.wayland.create_panel(PanelRequest {
            panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
            output_global_name: output_gid,
            role: spec.role,
            layer: spec.layer,
        }) {
            Ok(panel) => panel,
            Err(err) => {
                self.fail_ephemeral_luau_panel_mount(&format!(
                    "wayland create_panel failed: {err}"
                ));
                return false;
            }
        };

        let _ = driver.take_ring_reattach();
        wayland_panel.attach_ring(driver.ring_fd(), driver.ring_byte_size());

        let output_size = output.as_ref().map_or(
            (DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT),
            OutputInfo::logical_size,
        );
        let scale = output.as_ref().map_or(1.0, |o| o.scale);
        let floating = self.latest_snapshot.config.bar.floating;
        let rect = self.compute_panel_rect(
            &*driver,
            output.as_ref(),
            PanelLayout {
                output_size,
                floating,
            },
        );

        if !self.init_ephemeral_luau_driver(&mut *driver, &output, rect, scale) {
            let surface_key = wayland_panel.surface_key();
            self.wayland.unregister_surface(&surface_key);
            drop(wayland_panel);
            drop(driver);
            self.fail_ephemeral_luau_panel_mount("initial driver setup panicked");
            return false;
        }

        let mounted = assemble_ephemeral_luau_panel(wayland_panel, driver, output, rect, scale);
        self.panels
            .insert(LUAU_PANEL_SURFACE_ID.to_owned(), mounted);
        self.last_luau_popout = next;
        true
    }

    pub(super) fn unmount_luau_panel(&mut self, trim_heap: bool) -> bool {
        self.last_luau_popout = None;
        let Some(mut panel) = self.panels.remove(LUAU_PANEL_SURFACE_ID) else {
            return false;
        };
        self.revoke_observation_if_targeting(&mut panel);
        if self.focused_ime_panel.as_deref() == Some(LUAU_PANEL_SURFACE_ID)
            || self.focused_keyboard_panel.as_deref() == Some(LUAU_PANEL_SURFACE_ID)
        {
            let _ = self.wayland.sync_text_input(false, false, None);
        }
        self.clear_panel_focus(LUAU_PANEL_SURFACE_ID);
        let cleared_hover = self.clear_hover(LUAU_PANEL_SURFACE_ID);
        let matched_tooltip_source =
            self.tooltip_source_panel_id.as_deref() == Some(LUAU_PANEL_SURFACE_ID);
        let surface_key = panel.wayland.surface_key();
        self.clear_held_repeat_for_surface(&surface_key);
        if let Some(bridge) = &mut panel.a11y {
            bridge.blank();
        }
        self.wayland.unregister_surface(&surface_key);
        drop(panel);
        if cleared_hover || matched_tooltip_source {
            self.dismiss_tooltip_at(Instant::now(), false);
        }
        if trim_heap {
            crate::panel_runtime::trim_process_heap();
        }
        true
    }

    pub(super) fn sync_ephemeral_luau_panel(&mut self) -> bool {
        let next = self.active_luau_popout_identity();
        if next.is_none() {
            return self.unmount_luau_panel(true);
        }
        if self.luau_panel_needs_remount(&next) {
            return self.mount_ephemeral_luau_panel(next);
        }
        false
    }

    pub(super) fn apply_ephemeral_luau_panel_visibility(&mut self, visible: bool) {
        if visible {
            let _ = self.sync_ephemeral_luau_panel();
            self.refresh_bar_popout_owners();
        } else {
            let _ = self
                .popups
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .dismiss();
            let _ = self.unmount_luau_panel(true);
            self.refresh_bar_popout_owners();
        }
    }

    pub(super) fn detach_output_luau_panel(&mut self, global_name: u32, dismissed_popup: bool) {
        let panel_on_removed_output = self.panels.get(LUAU_PANEL_SURFACE_ID).is_some_and(|p| {
            p.output_global_name == Some(global_name)
                || p.output
                    .as_ref()
                    .is_some_and(|o| o.global_name == global_name)
        });
        if dismissed_popup {
            self.hide_dismissed_popup();
            self.clear_luau_panel_removed_output(global_name);
            return;
        }
        if !panel_on_removed_output {
            return;
        }
        let active_gid = self.active_luau_popout_monitor_gid();
        if active_gid.is_none() || active_gid == Some(global_name) {
            let _ = self
                .popups
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .dismiss();
            self.hide_dismissed_popup();
            self.clear_luau_panel_removed_output(global_name);
        } else if self.luau_panel_factory.is_some() {
            let _ = self.unmount_luau_panel(false);
        } else {
            self.clear_luau_panel_removed_output(global_name);
        }
    }

    fn clear_luau_panel_removed_output(&mut self, global_name: u32) {
        if let Some(panel) = self.panels.get_mut(LUAU_PANEL_SURFACE_ID)
            && panel
                .output
                .as_ref()
                .is_some_and(|o| o.global_name == global_name)
        {
            panel.output = None;
        }
    }
}
