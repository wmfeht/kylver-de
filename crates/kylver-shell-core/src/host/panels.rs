// SPDX-License-Identifier: MIT

use std::sync::Arc;
use std::time::Instant;

use crate::luau_host::{LUAU_MODAL_SURFACE_ID, LUAU_PANEL_SURFACE_ID};
use crate::overlay_host::LogicalRect;
use crate::surface::{
    DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, KeyboardMode, OSD_HUD_SURFACE_ID, OutputInfo,
    PanelBlurRect, PanelDriver, PanelRole, SurfaceContext,
};

use super::transport::{HostTransport, PanelRequest};
use super::{HostRuntime, MountedPanel, PanelLayout, ShellHostError};

pub(super) fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_owned()
    }
}

pub(super) fn guard_panel_call<R>(panel_id: &str, op: &str, f: impl FnOnce() -> R) -> Option<R> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(val) => Some(val),
        Err(payload) => {
            let msg = panic_payload_message(payload.as_ref());
            tracing::error!(
                target: super::LOG_TARGET,
                panel_id = %panel_id,
                operation = op,
                panic = %msg,
                "isolated panic inside shell panel driver; keeping kylver-shell alive"
            );
            None
        }
    }
}

impl MountedPanel {
    pub(super) fn sync_protection(&mut self, committing: bool) -> bool {
        let required = guard_panel_call(&self.panel_id, "is_protected", || {
            self.driver.is_protected()
        })
        .unwrap_or(true);
        if required == self.protected || (!required && !committing) {
            return true;
        }
        if !self.wayland.set_protected(required) {
            return false;
        }
        self.protected = required;
        if required {
            self.a11y = None;
            let _ = guard_panel_call(&self.panel_id, "revoke_observation", || {
                self.driver.revoke_observation();
            });
        }
        true
    }
}

pub(super) fn sync_panel_keyboard_mode(panel: &mut MountedPanel, visible: bool) {
    let kb_mode = if visible {
        guard_panel_call(&panel.panel_id, "keyboard_mode", || {
            panel.driver.keyboard_mode()
        })
        .unwrap_or(KeyboardMode::None)
    } else {
        KeyboardMode::None
    };
    if panel.last_keyboard_mode != Some(kb_mode) {
        panel.wayland.set_keyboard_interactivity(kb_mode);
        panel.last_keyboard_mode = Some(kb_mode);
    }
}

pub(super) fn sync_panel_input_region(panel: &mut MountedPanel) {
    let Some(raw) = guard_panel_call(&panel.panel_id, "input_region", || {
        panel.driver.input_region()
    }) else {
        return;
    };
    let next = raw.map(|rects| {
        rects
            .into_iter()
            .filter_map(LogicalRect::to_protocol_input_rect)
            .collect::<Vec<_>>()
    });
    if panel.last_input_region != next {
        panel.wayland.set_input_region(next.as_deref());
        panel.last_input_region = next;
    }
}

pub(super) fn sync_panel_blur_rect(panel: &mut MountedPanel) {
    let Some(raw) = guard_panel_call(&panel.panel_id, "blur_rect", || panel.driver.blur_rect())
    else {
        return;
    };
    let next = raw.filter(|r| r.width > 0 && r.height > 0);
    if panel.last_blur_rect != next {
        panel.wayland.set_blur_rect(next.unwrap_or_default());
        panel.last_blur_rect = next;
    }
}

pub(super) fn clear_luau_panel_surface(panel: &mut MountedPanel) {
    panel.awaiting_first_commit = true;
    panel.wayland.set_input_region(Some(&[]));
    panel.last_input_region = Some(Vec::new());
    panel.wayland.set_blur_rect(PanelBlurRect::default());
    panel.last_blur_rect = None;
    sync_panel_keyboard_mode(panel, false);
    panel.wayland.set_visible(false);
    panel.last_visible = Some(false);
}

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn recover_from_panel_panic(&mut self, panel_id: &str) {
        if panel_id == LUAU_PANEL_SURFACE_ID {
            let _ = self
                .popups
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .dismiss();
            self.last_luau_popout = None;
            if self.luau_panel_factory.is_some() {
                let _ = self.unmount_luau_panel(true);
            } else {
                self.hide_failed_overlay(panel_id);
            }
            self.refresh_bar_popout_owners();
        } else if panel_id == LUAU_MODAL_SURFACE_ID {
            let _ = self.active_modal.clear();
            self.hide_failed_overlay(panel_id);
        } else if let Some(panel) = self.panels.get_mut(panel_id) {
            panel.in_flight_seq = None;
        }
    }

    pub(super) fn rebind_panel_output(
        &mut self,
        panel: &mut MountedPanel,
        target_gid: Option<u32>,
        target_output: Option<OutputInfo>,
    ) -> bool {
        let panel_id = panel.panel_id.clone();
        let spec = panel.driver.spec().clone();
        match self.wayland.create_panel(PanelRequest {
            panel_id: panel_id.clone(),
            output_global_name: target_gid,
            role: spec.role,
            layer: spec.layer,
        }) {
            Ok(new_wayland) => {
                let _ = panel.driver.take_ring_reattach();
                new_wayland.attach_ring(panel.driver.ring_fd(), panel.driver.ring_byte_size());
                let _ = guard_panel_call(&panel_id, "on_gpu_reset", || {
                    panel.driver.on_gpu_reset();
                });
                let old_key = panel.wayland.surface_key();
                self.clear_held_repeat_for_surface(&old_key);
                self.wayland.unregister_surface(&old_key);
                let old_wayland = std::mem::replace(&mut panel.wayland, new_wayland);
                drop(old_wayland);
                panel.output_global_name = target_gid;
                panel.output = target_output;
                if let Some(out) = &panel.output {
                    panel.scale = out.scale;
                }
                panel.last_geometry = None;
                panel.last_exclusive_zone = None;
                panel.last_keyboard_mode = None;
                panel.last_visible = None;
                panel.last_input_region = None;
                panel.last_blur_rect = None;
                panel.in_flight_seq = None;
                true
            }
            Err(err) => {
                tracing::warn!(
                    target: super::LOG_TARGET,
                    panel_id = %panel_id,
                    target_output_global = ?target_gid,
                    error = %err,
                    "failed to rebind panel to target wl_output"
                );
                false
            }
        }
    }

    pub(super) fn rebind_mounted_panel_unpinned(&mut self, panel_id: &str) {
        let Some(mut panel) = self.panels.remove(panel_id) else {
            return;
        };
        panel.driver.set_visible(false);
        let _ = self.rebind_panel_output(&mut panel, None, None);
        panel.wayland.set_visible(false);
        panel.last_visible = Some(false);
        self.panels.insert(panel_id.to_owned(), panel);
    }

    fn unpin_panel_output(&mut self, panel_id: &str) -> bool {
        if !self
            .panels
            .get(panel_id)
            .is_some_and(|p| p.output_global_name.is_some())
        {
            return true;
        }
        let Some(mut panel) = self.panels.remove(panel_id) else {
            return true;
        };
        let rebound = self.rebind_panel_output(&mut panel, None, None);
        self.panels.insert(panel_id.to_owned(), panel);
        rebound
    }

    pub(super) fn sync_panel_target_output(
        &mut self,
        panel_id: &str,
        target_connector: Option<&str>,
    ) -> bool {
        let Some(target_name) = target_connector else {
            return self.unpin_panel_output(panel_id);
        };
        let Some(target_output) = self
            .outputs
            .values()
            .find(|o| o.connector_name == target_name)
            .cloned()
        else {
            return false;
        };
        let target_gid = target_output.global_name;
        let Some(mut panel) = self.panels.remove(panel_id) else {
            return false;
        };
        let rebound = if panel.output_global_name != Some(target_gid) {
            self.rebind_panel_output(&mut panel, Some(target_gid), Some(target_output))
        } else {
            panel.scale = target_output.scale;
            panel.output = Some(target_output);
            true
        };
        if rebound && let Some(out) = &panel.output {
            let next_size = out.logical_size();
            panel.logical_size = next_size;
            let _ = guard_panel_call(panel_id, "set_viewport", || {
                panel.driver.set_viewport(next_size, panel.scale);
            });
        }
        self.panels.insert(panel_id.to_owned(), panel);
        rebound
    }

    fn clear_missing_panel_output(&mut self, panel_id: &str, target: &str) -> Result<(), String> {
        let known = self.outputs.values().any(|o| o.connector_name == target);
        if let Some(panel) = self.panels.get_mut(panel_id) {
            let _ = guard_panel_call(panel_id, "on_command(identify-clear)", || {
                let _ = panel
                    .driver
                    .on_command("identify-clear", &[], &self.dispatcher);
                if panel.driver.preferred_visibility() == Some(true) {
                    let _ = panel.driver.on_command("hide", &[], &self.dispatcher);
                }
            });
        }
        self.set_panel_visibility(panel_id, false);
        let _ = self.sync_panel_target_output(panel_id, None);
        if known {
            Err(format!("failed to bind panel to output `{target}`"))
        } else {
            Err(format!("unknown output `{target}`"))
        }
    }

    pub(super) fn apply_panel_output_and_visibility(
        &mut self,
        panel_id: &str,
        desired_visible: Option<bool>,
        desired_output: Option<String>,
    ) -> Result<(), String> {
        if panel_id != OSD_HUD_SURFACE_ID {
            if let Some(vis) = desired_visible {
                self.set_panel_visibility(panel_id, vis);
            }
            return Ok(());
        }
        if desired_visible == Some(false) {
            self.set_panel_visibility(panel_id, false);
            let _ = self.sync_panel_target_output(panel_id, desired_output.as_deref());
            return Ok(());
        }
        if !self.sync_panel_target_output(panel_id, desired_output.as_deref()) {
            return self.clear_missing_panel_output(
                panel_id,
                desired_output.as_deref().unwrap_or_default(),
            );
        }
        if let Some(vis) = desired_visible {
            self.set_panel_visibility(panel_id, vis);
        }
        Ok(())
    }

    fn insert_panel(&mut self, panel_id: String, mounted: MountedPanel) {
        if let Some(mut old) = self.panels.insert(panel_id, mounted) {
            self.revoke_observation_if_targeting(&mut old);
            let old_key = old.wayland.surface_key();
            self.clear_held_repeat_for_surface(&old_key);
            self.wayland.unregister_surface(&old_key);
            drop(old.wayland);
        }
    }

    fn hide_failed_overlay(&mut self, panel_id: &str) {
        if let Some(panel) = self.panels.get_mut(panel_id) {
            panel.in_flight_seq = None;
            let _ = guard_panel_call(panel_id, "set_visible(false)", || {
                panel.driver.set_visible(false);
            });
            panel.wayland.set_input_region(Some(&[]));
            panel.last_input_region = Some(Vec::new());
            panel.wayland.set_blur_rect(PanelBlurRect::default());
            panel.last_blur_rect = None;
            panel.wayland.set_visible(false);
            panel.last_visible = Some(false);
            panel.awaiting_first_commit = false;
            panel.wayland.set_keyboard_interactivity(KeyboardMode::None);
            panel.last_keyboard_mode = Some(KeyboardMode::None);
        }
    }

    pub(super) fn mount_panel(
        &mut self,
        mut driver: Box<dyn PanelDriver>,
        output: Option<OutputInfo>,
    ) -> Result<(), ShellHostError> {
        let spec = driver.spec().clone();
        let panel_id = spec.panel_id.clone();
        let output_gid = output.as_ref().map(|o| o.global_name);

        let wayland_panel = self.wayland.create_panel(PanelRequest {
            panel_id: panel_id.clone(),
            output_global_name: output_gid,
            role: spec.role,
            layer: spec.layer,
        })?;

        // Attach the initial double-buffered memfd ring before configuring geometry or visibility.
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
        driver.set_viewport((rect.width, rect.height), scale);

        let initial_visible = self.initial_panel_visible(&spec, &*driver);
        driver.set_visible(initial_visible);
        let mut ctx = self.initial_panel_context(&panel_id, &output, rect);
        ctx.visible = initial_visible;
        let _ = guard_panel_call(&panel_id, "on_context", || driver.on_context(&ctx));

        let mut mounted = MountedPanel {
            panel_id: panel_id.clone(),
            output_global_name: output_gid,
            output,
            logical_size: (rect.width, rect.height),
            scale,
            last_geometry: None,
            last_exclusive_zone: None,
            last_keyboard_mode: None,
            last_visible: None,
            awaiting_first_commit: false,
            protected: false,
            a11y: None,
            last_input_region: None,
            last_blur_rect: None,
            last_frame_time: Instant::now(),
            in_flight_seq: None,
            last_frame_slot: 0,
            wayland: wayland_panel,
            driver,
        };
        self.sync_panel_properties(&mut mounted, rect);
        self.insert_panel(panel_id, mounted);
        Ok(())
    }

    fn initial_panel_visible(
        &self,
        spec: &crate::surface::SurfaceSpec,
        driver: &dyn PanelDriver,
    ) -> bool {
        if spec.role == PanelRole::Bar && self.bar_hidden {
            false
        } else {
            driver.is_visible()
        }
    }

    pub(super) fn initial_panel_context(
        &self,
        panel_id: &str,
        output: &Option<OutputInfo>,
        rect: LogicalRect,
    ) -> SurfaceContext {
        let scale = output.as_ref().map_or(1.0, |o| o.scale);
        let mut ctx = SurfaceContext::new(
            panel_id.to_owned(),
            Arc::clone(&self.latest_snapshot),
            output.clone(),
            (rect.width, rect.height),
            scale,
            false,
        );
        ctx.active_popout_owner = self.effective_active_popout_owner();
        ctx
    }
}
