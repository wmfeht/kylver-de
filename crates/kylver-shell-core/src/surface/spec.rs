// SPDX-License-Identifier: MIT

use kylver_protocol::shm_ring::PanelGlassSpec;
use serde::{Deserialize, Serialize};

use super::{
    BarEdge, KeyboardMode, LogicalRect, PanelRole, SurfaceLayer, dimension_or, output_dimensions,
    positive_or,
};

pub const CAPTURE_OVERLAY_SURFACE_ID: &str = "capture-overlay";
pub const CAPTURE_HUD_SURFACE_ID: &str = "capture-hud";
pub const OSD_HUD_SURFACE_ID: &str = "osd-hud";
pub const TOOLTIP_SURFACE_ID: &str = "bar-tooltip";
pub const HDR_POPOVER_SURFACE_ID: &str = "hdr-popover";

#[must_use]
pub const fn base_bar_thickness(edge: BarEdge) -> f32 {
    if edge.is_horizontal() { 30.0 } else { 32.0 }
}

#[must_use]
pub fn bar_edge_span(edge: BarEdge, thickness: f32, margins: Option<(f32, f32)>) -> f32 {
    let (x, y) = margins.unwrap_or_default();
    let margin = if edge.is_horizontal() { y } else { x };
    positive_or(thickness, 30.0) + positive_or(margin, 0.0)
}

fn centered_span(extent: f32, margin: f32) -> (f32, f32) {
    let size = (extent - 2.0 * margin).clamp(1.0, extent);
    let spare = extent - size;
    ((spare * 0.5).clamp(0.0, spare.max(0.0)), size)
}

fn bar_rect(
    edge: BarEdge,
    (mon_w, mon_h): (f32, f32),
    thickness: f32,
    (fx, fy): (f32, f32),
) -> LogicalRect {
    match edge {
        BarEdge::Top | BarEdge::Bottom => {
            let (x, width) = centered_span(mon_w, fx);
            let height = thickness.min(mon_h);
            let max_y = (mon_h - height).max(0.0);
            let y = if edge == BarEdge::Top {
                fy.min(max_y)
            } else {
                (max_y - fy).max(0.0)
            };
            LogicalRect {
                x,
                y,
                width,
                height,
            }
        }
        BarEdge::Left | BarEdge::Right => {
            let width = thickness.min(mon_w);
            let (y, height) = centered_span(mon_h, fy);
            let max_x = (mon_w - width).max(0.0);
            let x = if edge == BarEdge::Left {
                fx.min(max_x)
            } else {
                (max_x - fx).max(0.0)
            };
            LogicalRect {
                x,
                y,
                width,
                height,
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum SurfacePlacement {
    Bar {
        edge: BarEdge,
        thickness: f32,
        floating_margin_x: f32,
        floating_margin_y: f32,
    },
    Rect(LogicalRect),
    FullScreen,
}

impl SurfacePlacement {
    #[must_use]
    pub const fn is_bar(&self) -> bool {
        matches!(self, Self::Bar { .. })
    }

    #[must_use]
    pub const fn bar_edge(&self) -> Option<BarEdge> {
        match *self {
            Self::Bar { edge, .. } => Some(edge),
            Self::Rect(_) | Self::FullScreen => None,
        }
    }

    #[must_use]
    pub fn resolve_rect(&self, output_size: (f32, f32), floating: bool) -> LogicalRect {
        let (mon_w, mon_h) = output_dimensions(output_size);

        match *self {
            Self::Bar {
                edge,
                thickness,
                floating_margin_x,
                floating_margin_y,
            } => {
                let t = positive_or(thickness, 30.0);
                let margins = if floating {
                    (
                        positive_or(floating_margin_x, 0.0),
                        positive_or(floating_margin_y, 0.0),
                    )
                } else {
                    (0.0, 0.0)
                };
                bar_rect(edge, (mon_w, mon_h), t, margins)
            }
            Self::Rect(rect) => LogicalRect {
                x: if rect.x.is_finite() { rect.x } else { 0.0 },
                y: if rect.y.is_finite() { rect.y } else { 0.0 },
                width: dimension_or(rect.width, 1.0),
                height: dimension_or(rect.height, 1.0),
            },
            Self::FullScreen => LogicalRect {
                x: 0.0,
                y: 0.0,
                width: mon_w,
                height: mon_h,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SurfaceSpec {
    pub panel_id: String,
    pub role: PanelRole,
    pub layer: SurfaceLayer,
    pub placement: SurfacePlacement,
    pub exclusive_zone: Option<(BarEdge, u32)>,
    pub keyboard_mode: KeyboardMode,
    pub initially_visible: bool,
    pub glass_blur_px: u32,
    pub glass_opacity_u8: u8,
}

impl SurfaceSpec {
    #[must_use]
    pub fn bar(panel_id: impl Into<String>, edge: BarEdge, thickness: f32) -> Self {
        let zone_px = if thickness.is_finite() && thickness > 0.0 {
            thickness.ceil() as u32
        } else {
            30
        };
        Self {
            panel_id: panel_id.into(),
            role: PanelRole::Bar,
            layer: SurfaceLayer::Bar,
            placement: SurfacePlacement::Bar {
                edge,
                thickness: thickness.max(1.0),
                floating_margin_x: 8.0,
                floating_margin_y: 6.0,
            },
            exclusive_zone: Some((edge, zone_px)),
            keyboard_mode: KeyboardMode::None,
            initially_visible: true,
            glass_blur_px: 0,
            glass_opacity_u8: u8::MAX,
        }
    }

    #[must_use]
    pub fn launcher(panel_id: impl Into<String>) -> Self {
        Self {
            glass_blur_px: 18,
            glass_opacity_u8: 235,
            ..Self::fullscreen(
                panel_id.into(),
                PanelRole::Launcher,
                KeyboardMode::Exclusive,
            )
        }
    }

    #[must_use]
    pub fn capture_overlay() -> Self {
        Self::fullscreen(
            CAPTURE_OVERLAY_SURFACE_ID.to_owned(),
            PanelRole::Modal,
            KeyboardMode::Exclusive,
        )
    }

    #[must_use]
    pub fn capture_hud() -> Self {
        Self::fullscreen(
            CAPTURE_HUD_SURFACE_ID.to_owned(),
            PanelRole::Hud,
            KeyboardMode::None,
        )
    }

    #[must_use]
    pub fn osd_hud() -> Self {
        Self::fullscreen(
            OSD_HUD_SURFACE_ID.to_owned(),
            PanelRole::Hud,
            KeyboardMode::None,
        )
    }

    #[must_use]
    pub fn hdr_popover() -> Self {
        Self {
            glass_blur_px: 18,
            glass_opacity_u8: 235,
            ..Self::fullscreen(
                HDR_POPOVER_SURFACE_ID.to_owned(),
                PanelRole::Panel,
                KeyboardMode::Exclusive,
            )
        }
    }

    fn fullscreen(panel_id: String, role: PanelRole, keyboard_mode: KeyboardMode) -> Self {
        Self {
            panel_id,
            role,
            layer: SurfaceLayer::Overlay,
            placement: SurfacePlacement::FullScreen,
            exclusive_zone: None,
            keyboard_mode,
            initially_visible: false,
            glass_blur_px: 0,
            glass_opacity_u8: u8::MAX,
        }
    }

    #[must_use]
    pub fn tooltip() -> Self {
        Self {
            panel_id: TOOLTIP_SURFACE_ID.to_owned(),
            role: PanelRole::Hud,
            layer: SurfaceLayer::Overlay,
            placement: SurfacePlacement::Rect(LogicalRect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            }),
            exclusive_zone: None,
            keyboard_mode: KeyboardMode::None,
            initially_visible: false,
            glass_blur_px: 0,
            glass_opacity_u8: u8::MAX,
        }
    }

    #[must_use]
    pub fn rect(
        panel_id: impl Into<String>,
        role: PanelRole,
        layer: SurfaceLayer,
        rect: LogicalRect,
    ) -> Self {
        Self {
            panel_id: panel_id.into(),
            role,
            layer,
            placement: SurfacePlacement::Rect(rect),
            exclusive_zone: None,
            keyboard_mode: KeyboardMode::OnDemand,
            initially_visible: false,
            glass_blur_px: 14,
            glass_opacity_u8: 240,
        }
    }

    #[must_use]
    pub const fn glass_spec(&self) -> PanelGlassSpec {
        PanelGlassSpec {
            blur_px: self.glass_blur_px,
            opacity_u8: self.glass_opacity_u8,
        }
    }

    #[must_use]
    pub fn resolve_geometry(&self, output_size: (f32, f32), floating: bool) -> LogicalRect {
        self.placement.resolve_rect(output_size, floating)
    }

    #[must_use]
    pub fn resolve_exclusive_zone(&self, visible: bool, floating: bool) -> Option<(BarEdge, u32)> {
        if !visible {
            return None;
        }
        let zone = self.exclusive_zone?;
        if floating
            && let SurfacePlacement::Bar {
                edge,
                thickness,
                floating_margin_x,
                floating_margin_y,
            } = self.placement
        {
            let margins = Some((floating_margin_x, floating_margin_y));
            let span = bar_edge_span(edge, thickness, margins);
            return Some((edge, span.ceil() as u32));
        }
        Some(zone)
    }
}
