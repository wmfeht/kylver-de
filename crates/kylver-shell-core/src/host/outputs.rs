// SPDX-License-Identifier: MIT

use std::time::Instant;

use crate::luau_host::LUAU_PANEL_SURFACE_ID;
use crate::surface::{
    DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, HDR_POPOVER_SURFACE_ID, OSD_HUD_SURFACE_ID,
    OutputChangeEvent, OutputInfo, PanelRole, TOOLTIP_SURFACE_ID,
};

use super::panels::guard_panel_call;
use super::transport::{HostTransport, SurfaceKey};
use super::{HostRuntime, MountedPanel, PanelConfigure, PanelLayout};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ConfiguredGeometry {
    logical_width: f32,
    logical_height: f32,
    scale: f32,
}

impl ConfiguredGeometry {
    fn from_configure(configure: &PanelConfigure<'_>) -> Option<Self> {
        let valid = configure.width > 0 && configure.height > 0 && configure.scale_120 > 0;
        valid.then(|| Self {
            logical_width: configure.width as f32,
            logical_height: configure.height as f32,
            scale: configure.scale_120 as f32 / 120.0,
        })
    }

    fn apply_to(self, info: &mut OutputInfo) {
        info.logical_width = self.logical_width;
        info.logical_height = self.logical_height;
        info.scale = self.scale;
    }
}

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn handle_output_change(&mut self, change: OutputChangeEvent) {
        match change {
            OutputChangeEvent::Added(info) => {
                let info = self.with_configured_geometry(info);
                self.outputs.insert(info.global_name, info);
                self.reconcile_bar_outputs();
            }

            OutputChangeEvent::Updated(info) => {
                let info = self.with_configured_geometry(info);
                self.update_output(info);
            }
            OutputChangeEvent::Removed {
                global_name,
                connector_name,
            } => {
                let still_present = self
                    .outputs
                    .iter()
                    .any(|(&id, info)| id != global_name && info.connector_name == connector_name);
                if !still_present {
                    self.configured_geometry.remove(&connector_name);
                }
                self.remove_output(global_name, &connector_name);
            }
        }
    }

    fn with_configured_geometry(&self, mut info: OutputInfo) -> OutputInfo {
        if let Some(geometry) = self.configured_geometry.get(&info.connector_name) {
            geometry.apply_to(&mut info);
        }
        info
    }

    fn record_configured_geometry(&mut self, connector: &str, configure: &PanelConfigure<'_>) {
        let Some(geometry) = ConfiguredGeometry::from_configure(configure) else {
            return;
        };
        if connector.is_empty() {
            return;
        }
        self.configured_geometry
            .insert(connector.to_owned(), geometry);
        if let Some(info) = self
            .outputs
            .values_mut()
            .find(|o| o.connector_name == connector)
        {
            geometry.apply_to(info);
        }
    }

    fn update_output(&mut self, info: OutputInfo) {
        let gid = info.global_name;
        self.outputs.insert(gid, info.clone());
        let affected: Vec<String> = self
            .panels
            .iter()
            .filter(|(_, p)| p.output_global_name == Some(gid))
            .map(|(id, _)| id.clone())
            .collect();
        let floating = self.latest_snapshot.config.bar.floating;
        for id in affected {
            if let Some(mut panel) = self.panels.remove(&id) {
                panel.output = Some(info.clone());
                panel.scale = info.scale;
                self.configure_viewport(
                    &mut panel,
                    PanelLayout {
                        output_size: info.logical_size(),
                        floating,
                    },
                );
                self.panels.insert(id, panel);
            }
        }
        self.reconcile_bar_outputs();
    }

    fn remove_output(&mut self, global_name: u32, connector_name: &str) {
        self.outputs.remove(&global_name);
        self.bar_anchors.clear_monitor(connector_name);
        self.bar_anchors.clear_monitor_global_id(global_name);
        let dismissed_popup = {
            let mut popups = self
                .popups
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let dismissed = popups.dismiss_for_monitor(global_name).is_some();
            popups.clear_bar_targets_for_monitor(Some(global_name));
            dismissed
        };

        let doomed: Vec<String> = self
            .panels
            .iter()
            .filter(|(id, p)| {
                id.as_str() != TOOLTIP_SURFACE_ID
                    && id.as_str() != HDR_POPOVER_SURFACE_ID
                    && id.as_str() != OSD_HUD_SURFACE_ID
                    && id.as_str() != LUAU_PANEL_SURFACE_ID
                    && p.output_global_name == Some(global_name)
            })
            .map(|(id, _)| id.clone())
            .collect();

        self.detach_output_tooltip(global_name, &doomed);
        self.detach_output_hdr_popover(global_name);
        self.detach_output_osd(global_name);
        for id in doomed {
            self.remove_output_panel(&id);
        }
        self.detach_output_luau_panel(global_name, dismissed_popup);
        self.reconcile_bar_outputs();
    }

    fn detach_output_tooltip(&mut self, global_name: u32, doomed: &[String]) {
        let tooltip_affected = self
            .tooltips
            .pending_or_visible_request()
            .is_some_and(|req| req.monitor_global_id == Some(global_name))
            || self
                .tooltip_source_panel_id
                .as_deref()
                .is_some_and(|src| doomed.iter().any(|id| id == src));
        let tooltip_pinned_to_removed = self
            .panels
            .get(TOOLTIP_SURFACE_ID)
            .is_some_and(|p| p.output_global_name == Some(global_name));

        if tooltip_affected {
            self.dismiss_tooltip_at(Instant::now(), false);
        }
        if tooltip_pinned_to_removed {
            self.rebind_mounted_tooltip_unpinned();
        } else if let Some(tooltip_panel) = self.panels.get_mut(TOOLTIP_SURFACE_ID)
            && tooltip_panel
                .output
                .as_ref()
                .is_some_and(|o| o.global_name == global_name)
        {
            tooltip_panel.output = None;
        }
    }

    fn detach_output_hdr_popover(&mut self, global_name: u32) {
        let on_removed_output = self
            .panels
            .get(HDR_POPOVER_SURFACE_ID)
            .and_then(|p| p.output.as_ref())
            .is_some_and(|o| o.global_name == global_name);
        if on_removed_output {
            self.dismiss_hdr_popover();
            if let Some(panel) = self.panels.get_mut(HDR_POPOVER_SURFACE_ID) {
                panel.output = None;
            }
        }
    }

    fn detach_output_osd(&mut self, global_name: u32) {
        let pinned_to_removed = self
            .panels
            .get(OSD_HUD_SURFACE_ID)
            .is_some_and(|p| p.output_global_name == Some(global_name));
        if pinned_to_removed {
            if let Some(panel) = self.panels.get_mut(OSD_HUD_SURFACE_ID) {
                let _ = guard_panel_call(OSD_HUD_SURFACE_ID, "on_command(identify-clear)", || {
                    let _ = panel
                        .driver
                        .on_command("identify-clear", &[], &self.dispatcher);
                });
            }
            self.set_panel_visibility(OSD_HUD_SURFACE_ID, false);
            self.rebind_mounted_panel_unpinned(OSD_HUD_SURFACE_ID);
        } else if let Some(panel) = self.panels.get_mut(OSD_HUD_SURFACE_ID)
            && panel
                .output
                .as_ref()
                .is_some_and(|o| o.global_name == global_name)
        {
            panel.output = None;
        }
    }

    fn remove_output_panel(&mut self, id: &str) {
        self.clear_hover(id);
        self.clear_panel_focus(id);
        if let Some(mut panel) = self.panels.remove(id) {
            self.revoke_observation_if_targeting(&mut panel);
            if panel.driver.spec().role == PanelRole::Bar {
                self.notify_bar_unmounted(&panel);
            }
            let surface_key = panel.wayland.surface_key();
            self.clear_held_repeat_for_surface(&surface_key);
            if panel.last_exclusive_zone.is_some() {
                panel.wayland.set_exclusive_zone(None);
            }
            self.wayland.unregister_surface(&surface_key);
            drop(panel.wayland);
        }
    }

    pub(super) fn handle_panel_configure(
        &mut self,
        panel_id: &str,
        surface_key: Option<&SurfaceKey>,
        configure: PanelConfigure<'_>,
    ) {
        if self.stale_panel_surface(panel_id, surface_key) {
            return;
        }
        let Some(mut panel) = self.panels.remove(panel_id) else {
            return;
        };
        let output = self.configured_output(&panel, configure);
        self.record_configured_geometry(&output.connector_name, &configure);
        let layout = PanelLayout {
            output_size: output.logical_size(),
            floating: self.latest_snapshot.config.bar.floating,
        };
        panel.scale = output.scale;
        panel.output = Some(output);
        self.configure_viewport(&mut panel, layout);
        self.panels.insert(panel_id.to_owned(), panel);
    }

    fn configured_output(&self, panel: &MountedPanel, configure: PanelConfigure<'_>) -> OutputInfo {
        let PanelConfigure {
            width,
            height,
            scale_120,
            output_name,
        } = configure;
        let scale = if scale_120 > 0 {
            (scale_120 as f32) / 120.0
        } else {
            panel.scale
        };
        let out_w = if width > 0 {
            width as f32
        } else {
            DEFAULT_OUTPUT_WIDTH
        };
        let out_h = if height > 0 {
            height as f32
        } else {
            DEFAULT_OUTPUT_HEIGHT
        };

        let connector = if output_name.is_empty() {
            panel
                .output
                .as_ref()
                .map_or("", |o| o.connector_name.as_str())
        } else {
            output_name
        };
        // An unpinned surface follows focus. Its configured output identifies
        // popup ownership without changing the surface's Wayland binding.
        let known = self
            .outputs
            .values()
            .find(|o| !connector.is_empty() && o.connector_name == connector);
        let gid = panel
            .output_global_name
            .or_else(|| known.map(|o| o.global_name));
        let refresh = known.or(panel.output.as_ref()).map_or(0, |o| o.refresh_mhz);
        OutputInfo::new(gid.unwrap_or(0), connector, out_w, out_h, scale, refresh)
    }

    fn configure_viewport(&self, panel: &mut MountedPanel, layout: PanelLayout) {
        let panel_id = panel.panel_id.clone();
        let rect = self.compute_panel_rect(&*panel.driver, panel.output.as_ref(), layout);
        panel.logical_size = (rect.width, rect.height);
        let _ = guard_panel_call(&panel_id, "set_viewport", || {
            panel.driver.set_viewport(panel.logical_size, panel.scale);
        });

        let ctx = self.build_context(panel, panel.driver.is_visible());
        let _ = guard_panel_call(&panel_id, "on_context", || panel.driver.on_context(&ctx));
        self.sync_panel_properties(panel, rect);
    }
}
