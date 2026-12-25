// SPDX-License-Identifier: MIT

//! Compute logical panel geometry and publish changed surface properties.

use std::sync::Arc;

use crate::overlay_host::LogicalRect;
use crate::surface::{
    BarEdge, KeyboardMode, OutputInfo, PanelDriver, PanelRole, SurfaceContext, TOOLTIP_SURFACE_ID,
};

use super::panels::{guard_panel_call, sync_panel_blur_rect, sync_panel_input_region};
use super::transport::HostTransport;
use super::{HostRuntime, MountedPanel, PanelLayout};

fn outer_gap(edge: BarEdge, rect: LogicalRect, output: &OutputInfo) -> f32 {
    match edge {
        BarEdge::Top => rect.y,
        BarEdge::Bottom => output.logical_height - rect.y - rect.height,
        BarEdge::Left => rect.x,
        BarEdge::Right => output.logical_width - rect.x - rect.width,
    }
    .max(0.0)
}

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn compute_panel_rect(
        &self,
        driver: &dyn PanelDriver,
        output: Option<&OutputInfo>,

        PanelLayout {
            output_size,
            floating,
        }: PanelLayout,
    ) -> LogicalRect {
        let panel_id = &driver.spec().panel_id;
        if panel_id == TOOLTIP_SURFACE_ID
            && let Some(active_rect) = self.tooltips.active_rect()
        {
            return active_rect;
        }
        let mut rect = guard_panel_call(panel_id, "desired_geometry", || {
            driver.desired_geometry(output_size, floating)
        })
        .unwrap_or(LogicalRect {
            x: 0.0,
            y: 0.0,
            width: output_size.0.max(1.0),
            height: 30.0,
        });
        let account_for_cutout = self.latest_snapshot.config.bar.display_cutouts_enabled
            && driver.spec().role == PanelRole::Bar;
        if account_for_cutout && let Some(output) = output {
            self.adjust_for_cutout(driver, &output.connector_name, &mut rect);
        }
        rect
    }

    fn adjust_for_cutout(&self, driver: &dyn PanelDriver, connector: &str, rect: &mut LogicalRect) {
        let edge = driver
            .desired_exclusive_zone(false)
            .map(|(e, _)| e)
            .or_else(|| driver.spec().placement.bar_edge())
            .unwrap_or(self.latest_snapshot.config.bar.position);
        let (size, origin, far_edge) = if edge.is_horizontal() {
            (&mut rect.height, &mut rect.y, edge == BarEdge::Bottom)
        } else {
            (&mut rect.width, &mut rect.x, edge == BarEdge::Right)
        };
        let raised = self.cutouts.effective_bar_size(connector, edge, *size);
        if raised > *size {
            if far_edge {
                *origin = (*origin - (raised - *size)).max(0.0);
            }
            *size = raised;
        }
    }

    fn panel_zone(&self, panel: &MountedPanel, rect: LogicalRect) -> Option<(BarEdge, u32)> {
        let config = &self.latest_snapshot.config.bar;
        let (edge, size) = guard_panel_call(&panel.panel_id, "desired_exclusive_zone", || {
            panel.driver.desired_exclusive_zone(config.floating)
        })??;
        let Some(output) = panel
            .output
            .as_ref()
            .filter(|_| config.display_cutouts_enabled)
        else {
            return Some((edge, size));
        };
        // The driver may already include the cutout and margin. Raise only the
        // minimum span needed by adjust_for_cutout, never the entire shadow surface.
        let floor = self
            .cutouts
            .effective_bar_size(&output.connector_name, edge, 0.0);
        let gap = if config.floating && panel.driver.spec().role == PanelRole::Bar {
            outer_gap(edge, rect, output)
        } else {
            0.0
        };
        Some((edge, size.max((floor + gap).ceil() as u32)))
    }

    pub(super) fn sync_panel_properties(&self, panel: &mut MountedPanel, rect: LogicalRect) {
        let geom = rect.to_protocol_geometry();
        if panel.last_geometry != Some(geom) {
            panel.wayland.set_geometry(geom);
            panel.last_geometry = Some(geom);
        }

        let zone = self.panel_zone(panel, rect);
        if panel.last_exclusive_zone != zone {
            panel.wayland.set_exclusive_zone(zone);
            panel.last_exclusive_zone = zone;
            if panel.driver.spec().role == PanelRole::Bar
                && let Some(output) = &panel.output
            {
                self.bar_anchors.set_bar_zone(&output.connector_name, zone);
            }
        }

        let visible = panel.driver.is_visible() && panel.sync_protection(false);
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

        sync_panel_input_region(panel);
        sync_panel_blur_rect(panel);

        if panel.last_visible != Some(visible) {
            panel.wayland.set_visible(visible);
            panel.last_visible = Some(visible);
        }
    }

    pub(super) fn build_context(&self, panel: &MountedPanel, visible: bool) -> SurfaceContext {
        let mut ctx = SurfaceContext::new(
            panel.panel_id.clone(),
            Arc::clone(&self.latest_snapshot),
            panel.output.clone(),
            panel.logical_size,
            panel.scale,
            visible,
        );
        ctx.active_popout_owner = self.effective_active_popout_owner();
        ctx
    }

    pub(super) fn effective_active_popout_owner(&self) -> Option<String> {
        self.popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_popout_owner()
            .map(str::to_owned)
            .or_else(|| {
                self.panels
                    .get(&self.launcher_panel_id)
                    .filter(|p| p.driver.is_visible())
                    .map(|_| self.launcher_panel_id.clone())
            })
    }
}
