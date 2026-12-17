// SPDX-License-Identifier: MIT

use super::{BarEdge, BarSection, LogicalRect, compute_bar_bleed_insets};

const FALLBACK_SLOT: f32 = 40.0;

fn section_offset(section: BarSection, extent: f32, origin: f32, margin: f32) -> f32 {
    let min = (origin + margin).min((extent - FALLBACK_SLOT).max(0.0));
    let max = (extent - origin - margin - FALLBACK_SLOT).max(min);
    match section {
        BarSection::Left => min,
        BarSection::CenterBegin => (extent * 0.5 - FALLBACK_SLOT * 2.0).clamp(min, max),
        BarSection::Center => (extent * 0.5 - FALLBACK_SLOT * 0.5).clamp(min, max),
        BarSection::CenterEnd => (extent * 0.5 + FALLBACK_SLOT).clamp(min, max),
        BarSection::Right => max,
    }
}

/// Shared bar geometry for translating anchors and laying out their popouts.
#[derive(Clone, Copy)]
pub(super) struct BarGeometry {
    edge: BarEdge,
    thickness: f32,
    monitor_size: (f32, f32),
}

impl BarGeometry {
    pub(super) const fn new(edge: BarEdge, thickness: f32, monitor_size: (f32, f32)) -> Self {
        Self {
            edge,
            thickness,
            monitor_size,
        }
    }

    pub(super) fn origin(
        self,
        floating_margins: Option<(f32, f32)>,
        shadow_bleed: f32,
    ) -> (f32, f32) {
        let (mon_w, mon_h) = self.layout_size();
        let thickness = self.thickness.max(0.0);
        let floating = floating_margins.is_some();
        let (fx, fy) = floating_margins.map_or((0.0, 0.0), |(mx, my)| (mx.max(0.0), my.max(0.0)));
        let insets =
            compute_bar_bleed_insets(self.edge, (mon_w, mon_h), floating_margins, shadow_bleed);
        let centered = |extent: f32, margin: f32, minimum: f32| {
            let length = if floating {
                (extent - 2.0 * margin).max(minimum).min(extent)
            } else {
                extent
            };
            let surface_length = length + 2.0 * insets.side;
            ((extent - surface_length) * 0.5).max(0.0)
        };

        match self.edge {
            BarEdge::Top => (centered(mon_w, fx, 320.0), (fy - insets.outer).max(0.0)),
            BarEdge::Bottom => {
                let surface_h = thickness + insets.outer + insets.inward;
                let margin_bottom = (fy - insets.outer).max(0.0);
                (
                    centered(mon_w, fx, 320.0),
                    (mon_h - surface_h - margin_bottom).max(0.0),
                )
            }
            BarEdge::Left => ((fx - insets.outer).max(0.0), centered(mon_h, fy, 240.0)),
            BarEdge::Right => (
                (mon_w - thickness - insets.inward - fx).max(0.0),
                centered(mon_h, fy, 240.0),
            ),
        }
    }

    fn layout_size(self) -> (f32, f32) {
        (
            self.monitor_size.0.max(320.0),
            self.monitor_size.1.max(240.0),
        )
    }

    pub(super) fn fallback_anchor(
        self,
        section: BarSection,
        floating_margins: Option<(f32, f32)>,
        gaps_out: f32,
    ) -> LogicalRect {
        let (mon_w, mon_h) = self.layout_size();
        let thickness = self.thickness.max(1.0);
        let edge_margin = gaps_out.max(8.0);
        let (origin_x, origin_y) =
            Self::new(self.edge, thickness, (mon_w, mon_h)).origin(floating_margins, 0.0);

        if self.edge.is_horizontal() {
            LogicalRect {
                x: section_offset(section, mon_w, origin_x, edge_margin),
                y: origin_y,
                width: FALLBACK_SLOT,
                height: thickness,
            }
        } else {
            LogicalRect {
                x: origin_x,
                y: section_offset(section, mon_h, origin_y, edge_margin),
                width: thickness,
                height: FALLBACK_SLOT,
            }
        }
    }

    pub(super) fn popup_rect(
        self,
        anchor_rect: LogicalRect,
        popup_size: (f32, f32),
        gaps_out: f32,
    ) -> LogicalRect {
        let margin = gaps_out.max(0.0);
        let clearance = self.thickness.max(0.0);
        let (mon_w, mon_h) = self.layout_size();
        let avail_w = if self.edge.is_vertical() {
            (mon_w - clearance - margin * 2.0).max(120.0)
        } else {
            (mon_w - margin * 2.0).max(120.0)
        };
        let avail_h = if self.edge.is_horizontal() {
            (mon_h - clearance - margin * 2.0).max(48.0)
        } else {
            (mon_h - margin * 2.0).max(48.0)
        };
        let pw = popup_size.0.clamp(120.0, avail_w);
        let ph = popup_size.1.clamp(48.0, avail_h);

        let max_x = (mon_w - pw - margin).max(margin);
        let max_y = (mon_h - ph - margin).max(margin);

        let (raw_x, raw_y) = match self.edge {
            BarEdge::Top => (
                anchor_rect.x + anchor_rect.width * 0.5 - pw * 0.5,
                clearance + margin,
            ),
            BarEdge::Bottom => (
                anchor_rect.x + anchor_rect.width * 0.5 - pw * 0.5,
                mon_h - clearance - margin - ph,
            ),
            BarEdge::Left => (
                clearance + margin,
                anchor_rect.y + anchor_rect.height * 0.5 - ph * 0.5,
            ),
            BarEdge::Right => (
                mon_w - clearance - margin - pw,
                anchor_rect.y + anchor_rect.height * 0.5 - ph * 0.5,
            ),
        };

        LogicalRect {
            x: raw_x.round().clamp(margin, max_x),
            y: raw_y.round().clamp(margin, max_y),
            width: pw,
            height: ph,
        }
    }
}
