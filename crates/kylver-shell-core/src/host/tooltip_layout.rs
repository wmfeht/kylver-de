// SPDX-License-Identifier: MIT

//! Resolve tooltip outputs, bar thickness, anchors and owners.

use std::time::Instant;

use kylver_services::{BarLayoutConfig, BarZone};

use crate::luau_host::LUAU_PANEL_SURFACE_ID;
use crate::overlay_host::{
    BarSection, BarWidgetAnchor, LogicalRect, TooltipRequest, fallback_anchor_for_section,
};
use crate::surface::{DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, OutputInfo, PanelRole};

use super::transport::HostTransport;
use super::{HostRuntime, ShowTooltipParams};

fn is_valid_anchor_rect(rect: LogicalRect) -> bool {
    rect.x.is_finite()
        && rect.y.is_finite()
        && rect.width.is_finite()
        && rect.height.is_finite()
        && rect.width > 0.0
        && rect.height > 0.0
}

struct TooltipTarget {
    output: Option<OutputInfo>,
    gid: Option<u32>,
    size: (f32, f32),
    anchor: Option<BarWidgetAnchor>,
}

fn effective_monitor_name<'a>(
    requested: Option<&'a str>,
    anchor: Option<&'a BarWidgetAnchor>,
) -> Option<&'a str> {
    requested.filter(|s| !s.is_empty()).or_else(|| {
        anchor
            .map(|a| a.monitor_name.as_str())
            .filter(|s| !s.is_empty() && *s != "primary")
    })
}

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn handle_show_tooltip_at(&mut self, params: ShowTooltipParams, now: Instant) {
        let target = self.tooltip_target(&params);
        let resolved_anchor = self.tooltip_anchor(&params, &target);
        let source_panel_id = self.tooltip_source(&target, params.is_panel);
        let bar_edge = self.latest_snapshot.config.bar.position;
        self.tooltips
            .set_style_from_tokens(&self.latest_snapshot.theme.tokens);

        let request = TooltipRequest {
            owner_id: params.owner,
            text: params.text,
            anchor_rect: resolved_anchor,
            bar_edge,
            is_panel: params.is_panel,
            monitor_size: target.size,
            monitor_global_id: target.gid,
        };
        let cmd = self.tooltips.hover_enter(request, now);
        self.tooltip_source_panel_id = if self.tooltips.pending_or_visible_request().is_some() {
            source_panel_id
        } else {
            None
        };
        self.apply_tooltip_command(cmd);
    }

    fn tooltip_target(&self, params: &ShowTooltipParams) -> TooltipTarget {
        let monitor_name = &params.monitor_name;
        let monitor_global_id = params.monitor_global_id;
        let owner = &params.owner;
        let hovered_output = self
            .hovered_panel_id
            .as_deref()
            .and_then(|id| self.panels.get(id))
            .and_then(|p| p.output.clone());
        let lookup_monitor_name = monitor_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| hovered_output.as_ref().map(|o| o.connector_name.as_str()));
        let lookup_monitor_gid =
            monitor_global_id.or_else(|| hovered_output.as_ref().map(|o| o.global_name));
        let recorded_anchor = self
            .bar_anchors
            .get(lookup_monitor_name, lookup_monitor_gid, owner)
            .or_else(|| self.bar_anchors.any_for_owner(owner));

        let effective_gid = monitor_global_id
            .or_else(|| recorded_anchor.as_ref().and_then(|a| a.monitor_global_id));
        let effective_name =
            effective_monitor_name(monitor_name.as_deref(), recorded_anchor.as_ref());

        let resolved_output = effective_gid
            .and_then(|gid| self.outputs.get(&gid).cloned())
            .or_else(|| {
                effective_name.and_then(|name| {
                    self.outputs
                        .values()
                        .find(|o| o.connector_name == name)
                        .cloned()
                })
            })
            .or(hovered_output)
            .or_else(|| {
                self.latest_snapshot
                    .compositor
                    .focused_output()
                    .and_then(|focused| {
                        self.outputs
                            .values()
                            .find(|o| o.connector_name == focused.name)
                            .cloned()
                    })
            })
            .or_else(|| self.outputs.values().next().cloned());

        let size = self.monitor_size(resolved_output.as_ref());
        let resolved_gid = resolved_output
            .as_ref()
            .map(|o| o.global_name)
            .or(effective_gid);
        TooltipTarget {
            size,
            gid: resolved_gid,
            output: resolved_output,
            anchor: recorded_anchor,
        }
    }

    fn monitor_size(&self, resolved_output: Option<&OutputInfo>) -> (f32, f32) {
        resolved_output
            .map(OutputInfo::logical_size)
            .or_else(|| {
                self.latest_snapshot
                    .compositor
                    .focused_output()
                    .filter(|o| o.width > 0 && o.height > 0)
                    .map(|o| {
                        let scale = if o.scale_120 > 0 {
                            (o.scale_120 as f32) / 120.0
                        } else {
                            1.0
                        };
                        let (phys_w, phys_h) = if matches!(o.transform, 1 | 3) {
                            (o.height as f32, o.width as f32)
                        } else {
                            (o.width as f32, o.height as f32)
                        };
                        (phys_w / scale, phys_h / scale)
                    })
            })
            .unwrap_or((DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT))
    }

    fn bar_thickness(&self, target: &TooltipTarget, monitor_name: Option<&str>) -> f32 {
        let resolved_gid = target.gid;
        let resolved_output = &target.output;
        let effective_name = effective_monitor_name(monitor_name, target.anchor.as_ref());
        let bar_cfg = &self.latest_snapshot.config.bar;
        let bar_edge = bar_cfg.position;
        let token_bar_thickness = (self.latest_snapshot.theme.tokens.space.bar_height
            * bar_cfg.bar_height_scale)
            .max(24.0);
        let mounted_bar = self.panels.values().find(|p| {
            p.driver.spec().role == PanelRole::Bar
                && (resolved_gid.is_none() || p.output_global_name == resolved_gid)
        });
        // Derive visible bar thickness without shadow-bleed inflation: prefer the bar's
        // non-floating exclusive zone (strictly visible bar thickness), then `SurfacePlacement::Bar`,
        // then theme token height, applying any active display cutout floor.
        let mut bar_thickness = mounted_bar
            .and_then(|p| {
                p.driver
                    .desired_exclusive_zone(false)
                    .map(|(_, px)| px as f32)
                    .or_else(|| match p.driver.spec().placement {
                        crate::surface::SurfacePlacement::Bar { thickness, .. } => Some(thickness),
                        _ => None,
                    })
            })
            .filter(|t| t.is_finite() && *t > 0.0)
            .unwrap_or(token_bar_thickness);
        if bar_cfg.display_cutouts_enabled
            && let Some(connector) = resolved_output
                .as_ref()
                .map(|o| o.connector_name.as_str())
                .or(effective_name)
        {
            bar_thickness = self
                .cutouts
                .effective_bar_size(connector, bar_edge, bar_thickness);
        }
        bar_thickness
    }

    fn tooltip_anchor(&self, params: &ShowTooltipParams, target: &TooltipTarget) -> LogicalRect {
        let owner = &params.owner;
        let recorded_anchor = &target.anchor;
        let anchor_rect = params.anchor_rect;
        let monitor_size = target.size;
        let bar_cfg = &self.latest_snapshot.config.bar;
        let bar_edge = bar_cfg.position;
        let floating_margins = bar_cfg
            .floating
            .then_some((bar_cfg.floating_margin_x, bar_cfg.floating_margin_y));
        let bar_thickness = self.bar_thickness(target, params.monitor_name.as_deref());
        let section = recorded_anchor
            .as_ref()
            .map(|a| a.section)
            .or_else(|| {
                let default_layout;
                let effective_layout = match bar_cfg.layout.as_ref() {
                    Some(layout) => layout,
                    None => {
                        default_layout = BarLayoutConfig::default_bundled();
                        &default_layout
                    }
                };
                effective_layout.contains(owner).map(|zone| match zone {
                    BarZone::Left => BarSection::Left,
                    BarZone::CenterBegin => BarSection::CenterBegin,
                    BarZone::Center => BarSection::Center,
                    BarZone::CenterEnd => BarSection::CenterEnd,
                    BarZone::Right => BarSection::Right,
                })
            })
            .unwrap_or(BarSection::Center);
        anchor_rect
            .filter(|r| is_valid_anchor_rect(*r))
            .or_else(|| recorded_anchor.as_ref().map(|a| a.rect))
            .unwrap_or_else(|| {
                fallback_anchor_for_section(
                    section,
                    bar_edge,
                    bar_thickness,
                    floating_margins,
                    8.0,
                    monitor_size,
                )
            })
    }

    fn tooltip_source(&self, target: &TooltipTarget, is_panel: bool) -> Option<String> {
        let resolved_gid = target.gid;
        let resolved_output = &target.output;
        self.hovered_panel_id
            .clone()
            .or_else(|| is_panel.then(|| LUAU_PANEL_SURFACE_ID.to_owned()))
            .or_else(|| {
                resolved_gid.and_then(|gid| {
                    self.panels
                        .iter()
                        .find(|(_, p)| {
                            p.driver.spec().role == PanelRole::Bar
                                && p.output_global_name == Some(gid)
                        })
                        .map(|(id, _)| id.clone())
                })
            })
            .or_else(|| {
                resolved_output
                    .as_ref()
                    .map(|o| format!("bar:{}", o.connector_name))
            })
    }
}
