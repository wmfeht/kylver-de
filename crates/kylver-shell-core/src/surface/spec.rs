// SPDX-License-Identifier: MIT

use kylver_protocol::shm_ring::PanelGlassSpec;
use serde::{Deserialize, Serialize};

use super::{
    BarEdge, KeyboardMode, LogicalRect, PanelRole, SurfaceLayer, dimension_or, output_dimensions,
    positive_or,
};

/// Canonical `panel_id` used for the interactive full-screen capture selection overlay.
pub const CAPTURE_OVERLAY_SURFACE_ID: &str = "capture-overlay";
/// Canonical `panel_id` used for the click-through active-recording border HUD.
pub const CAPTURE_HUD_SURFACE_ID: &str = "capture-hud";
/// Canonical `panel_id` used for the click-through floating bar/panel tooltip surface.
pub const TOOLTIP_SURFACE_ID: &str = "bar-tooltip";
/// Canonical `panel_id` used for the live HDR controls overlay popover (`HdrPopoverSurface`).
pub const HDR_POPOVER_SURFACE_ID: &str = "hdr-popover";

/// Unscaled chrome thickness shared by the renderer and pre-layout popup anchors.
#[must_use]
pub const fn base_bar_thickness(edge: BarEdge) -> f32 {
    if edge.is_horizontal() { 30.0 } else { 32.0 }
}

/// Distance from the output edge to the inner edge of the visible bar. Apply any
/// cutout floor to `thickness` first and round only the final span for the protocol.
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

/// Declarative screen placement for a `kylver_shell_panel_v1` surface.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum SurfacePlacement {
    /// Edge-anchored horizontal or vertical bar spanning the output edge.
    Bar {
        /// Screen edge where the bar is attached.
        edge: BarEdge,
        /// Bar thickness in logical pixels (height for top/bottom, width for left/right).
        thickness: f32,
        /// Horizontal inset applied on both ends when floating bar mode is active.
        floating_margin_x: f32,
        /// Vertical inset applied when floating bar mode is active.
        floating_margin_y: f32,
    },
    /// Explicitly positioned output-local logical rectangle.
    Rect(LogicalRect),
    /// Full-output overlay covering `(0, 0, output_width, output_height)`.
    FullScreen,
}

impl SurfacePlacement {
    /// Returns `true` if this placement describes a screen-edge bar.
    #[must_use]
    pub const fn is_bar(&self) -> bool {
        matches!(self, Self::Bar { .. })
    }

    /// Returns the anchored [`BarEdge`] for bar placements, or `None` otherwise.
    #[must_use]
    pub const fn bar_edge(&self) -> Option<BarEdge> {
        match *self {
            Self::Bar { edge, .. } => Some(edge),
            Self::Rect(_) | Self::FullScreen => None,
        }
    }

    /// Resolves this placement into an output-local [`LogicalRect`] for `output_size`.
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

/// Declarative metadata describing a managed `kylver_shell_panel_v1` surface.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SurfaceSpec {
    /// Stable shell panel identifier (e.g. `"bar:DP-1"`, `"launcher"`).
    pub panel_id: String,
    /// Semantic role of the panel.
    pub role: PanelRole,
    /// Compositor Z-ordering layer.
    pub layer: SurfaceLayer,
    /// Edge or geometric placement strategy on its assigned output.
    pub placement: SurfacePlacement,
    /// Optional docked reservation `(edge, thickness_px)`. Floating bars reserve
    /// their placement's full edge span; `None` opts out in both modes.
    pub exclusive_zone: Option<(BarEdge, u32)>,
    /// Keyboard focus policy while the panel is visible.
    pub keyboard_mode: KeyboardMode,
    /// Whether the panel starts visible immediately upon mounting.
    pub initially_visible: bool,
    /// Frosted-glass backdrop blur radius in logical pixels (`0` disables blur).
    pub glass_blur_px: u32,
    /// Surface opacity in `0..=255` (`255` = fully opaque).
    pub glass_opacity_u8: u8,
}

impl SurfaceSpec {
    /// Builds a default docked status bar specification for `panel_id`, `edge`, and `thickness`.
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

    /// Builds a default fullscreen interactive launcher specification (hidden on start,
    /// `Overlay` layer, `Exclusive` keyboard grab while visible).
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

    /// Builds a fullscreen interactive screen/video capture overlay specification (hidden on start,
    /// `Overlay` layer, `Exclusive` keyboard grab while visible).
    #[must_use]
    pub fn capture_overlay() -> Self {
        Self::fullscreen(
            CAPTURE_OVERLAY_SURFACE_ID.to_owned(),
            PanelRole::Modal,
            KeyboardMode::Exclusive,
        )
    }

    /// Builds a click-through fullscreen recording border HUD specification (hidden when idle,
    /// `PanelRole::Hud`, `Overlay` layer, zero keyboard focus).
    #[must_use]
    pub fn capture_hud() -> Self {
        Self::fullscreen(
            CAPTURE_HUD_SURFACE_ID.to_owned(),
            PanelRole::Hud,
            KeyboardMode::None,
        )
    }

    /// Builds the fullscreen live HDR controls popover specification (hidden on start,
    /// `PanelRole::Panel`, `Overlay` layer, `Exclusive` keyboard grab while visible, with
    /// frosted glass scoped dynamically via `set_blur_rect`).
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

    /// Builds a click-through floating bar/panel tooltip surface specification (hidden when idle,
    /// [`PanelRole::Hud`], [`SurfaceLayer::Overlay`], [`KeyboardMode::None`], zero backdrop blur).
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

    /// Builds a fixed-rectangle panel specification.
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

    /// Returns the default [`PanelGlassSpec`] declared by this surface spec.
    #[must_use]
    pub const fn glass_spec(&self) -> PanelGlassSpec {
        PanelGlassSpec {
            blur_px: self.glass_blur_px,
            opacity_u8: self.glass_opacity_u8,
        }
    }

    /// Resolves this panel's output-local logical rectangle for `output_size` and floating mode.
    #[must_use]
    pub fn resolve_geometry(&self, output_size: (f32, f32), floating: bool) -> LogicalRect {
        self.placement.resolve_rect(output_size, floating)
    }

    /// Resolves the default reservation without including transparent shadow bleed.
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
