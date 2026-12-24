// SPDX-License-Identifier: MIT

//! Select outputs and reconcile bar mounts, exclusive zones and popup ownership.

use std::collections::BTreeSet;
use std::time::Instant;

use kylver_services::BarDisplayMode;

use crate::luau_host::LUAU_PANEL_SURFACE_ID;
use crate::surface::{OutputInfo, PanelRole};

use super::panels::guard_panel_call;
use super::transport::HostTransport;
use super::{HostRuntime, MountedPanel};

impl<T: HostTransport> HostRuntime<T> {
    fn resolve_primary_output_gid(&self) -> Option<u32> {
        let comp_outputs = self.latest_snapshot.compositor.outputs();

        let matching_gid = |summary: &kylver_protocol::ipc::OutputSummary| {
            self.outputs
                .values()
                .find(|out| out.connector_name == summary.name)
                .map(|out| out.global_name)
        };
        let active = |s: &&kylver_protocol::ipc::OutputSummary| s.enabled && s.mirror_of.is_none();
        comp_outputs
            .iter()
            .filter(active)
            .filter(|s| (s.x, s.y) == (0, 0))
            .find_map(matching_gid)
            .or_else(|| comp_outputs.iter().filter(active).find_map(matching_gid))
            .or_else(|| {
                comp_outputs
                    .iter()
                    .filter(|s| s.enabled)
                    .find_map(matching_gid)
            })
            .or_else(|| comp_outputs.iter().find_map(matching_gid))
            .or_else(|| self.outputs.keys().next().copied())
    }

    fn desired_bar_output_gids(&self) -> BTreeSet<u32> {
        let mut desired = BTreeSet::new();
        if self.outputs.is_empty() {
            return desired;
        }
        let bar_cfg = &self.latest_snapshot.config.bar;
        match bar_cfg.display_mode {
            BarDisplayMode::All => {
                desired.extend(self.outputs.keys().copied());
            }
            BarDisplayMode::Primary => {
                desired.extend(self.resolve_primary_output_gid());
            }
            BarDisplayMode::Output => {
                let comp_outputs = self.latest_snapshot.compositor.outputs();
                let target = bar_cfg
                    .display_output
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .and_then(|connector| self.configured_bar_gid(comp_outputs, connector))
                    .or_else(|| self.resolve_primary_output_gid());

                desired.extend(target);
            }
        }
        desired
    }

    fn configured_bar_gid(
        &self,
        outputs: &[kylver_protocol::ipc::OutputSummary],
        connector: &str,
    ) -> Option<u32> {
        if outputs
            .iter()
            .find(|s| s.name == connector)
            .is_some_and(|s| !s.enabled || s.mirror_of.is_some())
        {
            return None;
        }
        self.outputs
            .values()
            .find(|out| out.connector_name == connector)
            .map(|out| out.global_name)
    }

    pub(super) fn notify_bar_unmounted(&self, panel: &MountedPanel) {
        // Dropping the surface does not deliver a pointer leave or finish layout springs.
        if let (Some(extensions), Some(output)) = (&self.extensions, &panel.output) {
            let handles = match extensions.try_lock() {
                Ok(mgr) => mgr.extension_handles(),
                Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner().extension_handles(),
                Err(std::sync::TryLockError::WouldBlock) => return,
            };
            let payload = serde_json::json!(output.connector_name);
            crate::luau_host::fan_out_bar_event(
                &handles,
                "bar.unmounted",
                &payload,
                &self.dispatcher,
            );
        }
    }

    fn clear_bar_targets(&self, panel: &MountedPanel) -> bool {
        if let Some(out) = &panel.output {
            self.bar_anchors.clear_monitor(&out.connector_name);
        }
        let mut dismissed_popup = false;
        if let Some(gid) = panel.output_global_name {
            self.bar_anchors.clear_monitor_global_id(gid);
            let mut popups = self
                .popups
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            dismissed_popup = popups.dismiss_for_monitor(gid).is_some();
            popups.clear_bar_targets_for_monitor(Some(gid));
        }

        dismissed_popup
    }

    fn bar_has_tooltip(&self, panel_id: &str, gid: Option<u32>) -> bool {
        self.tooltip_source_panel_id.as_deref() == Some(panel_id)
            || gid.is_some_and(|gid| {
                self.tooltips
                    .pending_or_visible_request()
                    .is_some_and(|req| req.monitor_global_id == Some(gid) && !req.is_panel)
            })
    }

    fn unmount_bar_panel(&mut self, panel_id: &str) {
        let Some(mut panel) = self.panels.remove(panel_id) else {
            return;
        };

        self.revoke_observation_if_targeting(&mut panel);
        self.notify_bar_unmounted(&panel);
        let dismissed_popup = self.clear_bar_targets(&panel);
        let surface_key = panel.wayland.surface_key();
        self.clear_held_repeat_for_surface(&surface_key);
        self.clear_panel_focus(panel_id);
        let cleared_hover = self.clear_hover(panel_id);
        let tooltip_affected =
            cleared_hover || self.bar_has_tooltip(panel_id, panel.output_global_name);

        Self::release_bar(&panel);
        self.wayland.unregister_surface(&surface_key);
        drop(panel.wayland);

        if tooltip_affected {
            self.dismiss_tooltip_at(Instant::now(), false);
        }
        if dismissed_popup {
            self.hide_dismissed_popup();
        }
    }

    fn release_bar(panel: &MountedPanel) {
        if panel.last_exclusive_zone.is_some() {
            panel.wayland.set_exclusive_zone(None);
        }
        if panel.last_visible != Some(false) {
            panel.wayland.set_visible(false);
        }
    }

    pub(super) fn hide_dismissed_popup(&mut self) {
        if self.panels.contains_key(LUAU_PANEL_SURFACE_ID) {
            self.set_panel_visibility(LUAU_PANEL_SURFACE_ID, false);
        } else {
            self.refresh_bar_popout_owners();
        }
    }

    pub(super) fn reconcile_bar_outputs(&mut self) {
        let desired_gids = self.desired_bar_output_gids();

        let to_unmount: Vec<String> = self
            .panels
            .iter()
            .filter_map(|(id, panel)| {
                if panel.driver.spec().role != PanelRole::Bar {
                    return None;
                }
                let gid = panel.output_global_name?;
                (!desired_gids.contains(&gid)).then(|| id.clone())
            })
            .collect();
        for panel_id in to_unmount {
            self.unmount_bar_panel(&panel_id);
        }

        let outputs_to_mount: Vec<OutputInfo> = desired_gids
            .iter()
            .filter_map(|gid| self.outputs.get(gid).cloned())
            .collect();
        for output in outputs_to_mount {
            self.mount_bar_for_output(&output);
        }
    }

    fn mount_bar_for_output(&mut self, output: &OutputInfo) {
        let Some(factory) = &self.bar_factory else {
            return;
        };
        let already_mounted = self.panels.values().any(|p| {
            p.driver.spec().role == PanelRole::Bar
                && p.output_global_name == Some(output.global_name)
        });
        let panel_id = format!("bar:{}", output.connector_name);
        if already_mounted || self.panels.contains_key(&panel_id) {
            return;
        }
        let created = guard_panel_call(&panel_id, "bar_factory", || {
            factory(output, self.dispatcher.clone())
        });
        match created {
            Some(Ok(driver)) => {
                if let Err(err) = self.mount_panel(driver, Some(output.clone())) {
                    tracing::warn!(
                        target: super::LOG_TARGET,
                        panel_id = %panel_id,
                        error = %err,
                        "failed to mount status bar for output"
                    );
                }
            }
            Some(Err(err)) => {
                tracing::warn!(
                    target: super::LOG_TARGET,
                    output = %output.connector_name,
                    error = %err,
                    "bar factory failed to create panel driver"
                );
            }
            None => {}
        }
    }
}
