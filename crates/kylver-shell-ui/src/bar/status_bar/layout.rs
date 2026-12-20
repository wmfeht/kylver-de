// SPDX-License-Identifier: MIT

//! Shared placement, input and reservation rules for both status bar hosts.

use kylver_services::BarConfig;
use kylver_shell_core::{
    BarBleedInsets, BarEdge, LogicalRect, NotchSpec, SurfacePlacement, bar_chrome_local_rect,
    compute_bar_bleed_insets, expand_bar_rect_with_bleed,
};
use rune::ElementInfo;

use crate::bar::chrome::BarMetrics;

#[derive(Clone, Copy)]
pub(super) struct BarLayout {
    pub(super) edge: BarEdge,
    pub(super) thickness: f32,
    pub(super) margins: (f32, f32),
}

impl BarLayout {
    pub(super) fn configured(
        edge: BarEdge,
        metrics: BarMetrics,
        notch: Option<&NotchSpec>,
        config: &BarConfig,
    ) -> Self {
        Self::new(
            edge,
            metrics,
            notch.filter(|_| config.display_cutouts_enabled),
            (config.floating_margin_x, config.floating_margin_y),
        )
    }

    pub(super) fn new(
        edge: BarEdge,
        metrics: BarMetrics,
        notch: Option<&NotchSpec>,
        margins: (f32, f32),
    ) -> Self {
        let base = metrics.bar_thickness(edge);
        Self {
            edge,
            thickness: notch.map_or(base, |n| n.effective_bar_size(edge, base)),
            margins,
        }
    }

    pub(super) fn placement(self) -> SurfacePlacement {
        SurfacePlacement::Bar {
            edge: self.edge,
            thickness: self.thickness.max(1.0),
            floating_margin_x: self.margins.0,
            floating_margin_y: self.margins.1,
        }
    }

    pub(super) fn exclusive_zone(self, floating: bool) -> (BarEdge, u32) {
        let margins = floating.then_some(self.margins);
        let span = kylver_shell_core::surface::bar_edge_span(self.edge, self.thickness, margins);
        (self.edge, span.ceil() as u32)
    }

    pub(super) fn surface(
        self,
        output_size: (f32, f32),
        floating: bool,
        bleed_px: f32,
    ) -> BarSurface {
        BarSurface {
            edge: self.edge,
            base: self.placement().resolve_rect(output_size, floating),
            output_size,
            margins: floating.then_some(self.margins),
            bleed_px,
        }
    }
}

pub(super) struct BarSurface {
    edge: BarEdge,
    base: LogicalRect,
    output_size: (f32, f32),
    margins: Option<(f32, f32)>,
    bleed_px: f32,
}

impl BarSurface {
    fn insets(&self) -> BarBleedInsets {
        compute_bar_bleed_insets(self.edge, self.output_size, self.margins, self.bleed_px)
    }

    pub(super) fn geometry(&self) -> LogicalRect {
        if self.bleed_px <= 0.0 {
            return self.base;
        }
        expand_bar_rect_with_bleed(self.edge, self.base, self.output_size, self.insets())
    }

    pub(super) fn chrome_rect(&self) -> LogicalRect {
        bar_chrome_local_rect(self.edge, self.base, self.output_size, self.insets())
    }
}

pub(super) fn valid_local_rect(rect: [f32; 4]) -> Option<LogicalRect> {
    let positive_size = rect[2] > 0.0 && rect[3] > 0.0;
    (positive_size && rect.iter().all(|v| v.is_finite())).then(|| LogicalRect::from_array(rect))
}

pub(super) fn input_region(
    elements: &[ElementInfo],
    visible: bool,
    bleed_px: f32,
    fallback: impl FnOnce() -> LogicalRect,
) -> Option<Vec<LogicalRect>> {
    if bleed_px <= 0.0 {
        return None;
    }
    if !visible {
        return Some(Vec::new());
    }
    let rect = elements
        .iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some("status-bar-root"))
        .and_then(|el| valid_local_rect(el.rect))
        .unwrap_or_else(fallback);
    Some(vec![rect])
}
