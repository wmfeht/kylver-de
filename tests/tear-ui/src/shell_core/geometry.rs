// SPDX-License-Identifier: MIT

use super::ShellCoreAction;
use super::{ShellCoreApp, edge_from_u8};
use kylver_shell_core::{
    BarEdge, LogicalRect, OutputInfo, SurfacePlacement, SurfaceSpec, TOOLTIP_OFFSET_PX,
    bar_surface_origin_with_bleed, compute_panel_tooltip_rect, compute_popup_rect,
    compute_tooltip_rect,
};

fn finite_point(x: f32, y: f32) -> bool {
    x.is_finite() && y.is_finite()
}

fn finite_rect(rect: LogicalRect) -> bool {
    finite_point(rect.x, rect.y) && finite_point(rect.width, rect.height)
}

fn valid_extent(value: f32) -> bool {
    value.is_finite() && value >= 1.0
}

fn outside_output(rect: LogicalRect, (mon_w, mon_h): (f32, f32)) -> bool {
    valid_extent(mon_w)
        && valid_extent(mon_h)
        && (rect.x < -1e-3
            || rect.y < -1e-3
            || rect.x + rect.width > mon_w + 1e-2
            || rect.y + rect.height > mon_h + 1e-2)
}

struct BarPlacement {
    e: BarEdge,
    thickness: f32,
    fx: f32,
    fy: f32,
    floating: bool,
    output: (f32, f32),
}

impl BarPlacement {
    fn known_margin(&self, rect: LogicalRect) -> bool {
        let Self {
            e,
            fx,
            fy,
            floating,
            output: (mon_w, mon_h),
            ..
        } = *self;
        floating
            && match e {
                BarEdge::Top => fy > mon_h - rect.height + 1e-2,
                BarEdge::Left => fx > mon_w - rect.width + 1e-2,
                _ => false,
            }
    }

    fn placement(&self) -> SurfacePlacement {
        SurfacePlacement::Bar {
            edge: self.e,
            thickness: self.thickness,
            floating_margin_x: self.fx,
            floating_margin_y: self.fy,
        }
    }

    fn occupied_span(&self, rect: LogicalRect) -> f32 {
        match self.e {
            BarEdge::Top => rect.y + rect.height,
            BarEdge::Bottom => self.output.1 - rect.y,
            BarEdge::Left => rect.x + rect.width,
            BarEdge::Right => self.output.0 - rect.x,
        }
    }

    fn origin(&self) -> (f32, f32) {
        let margin = self.floating.then_some((self.fx, self.fy));
        bar_surface_origin_with_bleed(self.e, self.thickness, margin, self.output, 12.0)
    }
}

impl ShellCoreApp {
    pub(super) fn check_geometry(&mut self, action: ShellCoreAction) {
        use ShellCoreAction::*;
        match action {
            CheckPlacement {
                edge,
                thickness,
                fx,
                fy,
                floating,
                mon_w,
                mon_h,
            } => {
                self.check_placement(BarPlacement {
                    e: edge_from_u8(edge),
                    thickness,
                    fx,
                    fy,
                    floating,
                    output: (mon_w, mon_h),
                });
            }
            CheckTooltipRect {
                is_panel,
                edge,
                ax,
                ay,
                mon_w,
                mon_h,
            } => self.check_tooltip_rect((!is_panel).then_some(edge), (ax, ay), (mon_w, mon_h)),
            _ => unreachable!("expected geometry action"),
        }
    }

    fn check_placement(&mut self, bar: BarPlacement) {
        let BarPlacement {
            e,
            thickness,
            fx,
            fy,
            floating,
            output,
        } = bar;
        let (mon_w, mon_h) = output;
        let rect = bar.placement().resolve_rect(output, floating);
        let invalid = !finite_rect(rect) || rect.width < 1.0 || rect.height < 1.0;
        if invalid {
            self.invariant_err = Some((
                "placement-rect-valid".to_owned(),
                format!("invalid resolve_rect {rect:?}"),
            ));
        } else if outside_output(rect, output) {
            let tag = if bar.known_margin(rect) {
                "known:surface-bar-resolve-rect-unclamped-margin"
            } else {
                "placement-within-output"
            };
            self.invariant_err = Some((
                tag.to_owned(),
                format!(
                    "Bar({e:?}, t={thickness}, fx={fx}, fy={fy}, floating={floating}) on ({mon_w}x{mon_h}) resolved outside output: {rect:?}"
                ),
            ));
        }

        self.check_bar_origin(&bar);
        self.check_popup(rect, &bar);
        self.check_output(output);
    }

    fn check_output(&mut self, (mon_w, mon_h): (f32, f32)) {
        let info = OutputInfo::new(1, "", mon_w, mon_h, 1.25, 60_000);
        if info.connector_name.is_empty() || info.scale_120() == 0 {
            self.invariant_err = Some((
                "output-info-normalized".to_owned(),
                format!("invalid OutputInfo: {info:?}"),
            ));
        }
    }

    fn check_bar_origin(&mut self, bar: &BarPlacement) {
        let (ox, oy) = bar.origin();
        let invalid = !finite_point(ox, oy) || ox < 0.0 || oy < 0.0;
        if invalid {
            self.invariant_err = Some((
                "bar-origin-finite".to_owned(),
                format!("bar_surface_origin_with_bleed gave ({ox}, {oy})"),
            ));
        }
    }

    fn check_popup(&mut self, rect: LogicalRect, bar: &BarPlacement) {
        let mut spec = SurfaceSpec::bar("bar", bar.e, bar.thickness);
        spec.placement = bar.placement();
        let zone = spec.resolve_exclusive_zone(true, bar.floating);
        let occupied = bar.occupied_span(rect);
        let covers_bar =
            zone.is_some_and(|(edge, px)| edge == bar.e && px as f32 + 1e-2 >= occupied);
        let hidden = spec.resolve_exclusive_zone(false, bar.floating);
        if !covers_bar || hidden.is_some() {
            self.invariant_err = Some((
                "bar-reserves-visible-span".to_owned(),
                format!(
                    "visible {zone:?}, hidden {hidden:?}, {:?} bar occupies {occupied}px",
                    bar.e
                ),
            ));
        }
        let clearance = zone.map_or(0.0, |(_, px)| px as f32);
        let popup = compute_popup_rect(rect, (300.0, 200.0), bar.e, clearance, 8.0, bar.output);
        if !finite_rect(popup) {
            self.invariant_err = Some((
                "popup-rect-finite".to_owned(),
                format!("compute_popup_rect non-finite: {popup:?}"),
            ));
        }
    }

    fn check_tooltip_rect(
        &mut self,
        bar_edge: Option<u8>,
        (ax, ay): (f32, f32),
        (mon_w, mon_h): (f32, f32),
    ) {
        let anchor = LogicalRect {
            x: ax,
            y: ay,
            width: 30.0,
            height: 24.0,
        };
        let r = if let Some(edge) = bar_edge {
            compute_tooltip_rect(
                anchor,
                (120.0, 28.0),
                edge_from_u8(edge),
                (mon_w, mon_h),
                TOOLTIP_OFFSET_PX,
            )
        } else {
            compute_panel_tooltip_rect(anchor, (120.0, 28.0), (mon_w, mon_h), TOOLTIP_OFFSET_PX)
        };
        let invalid = !finite_rect(r) || r.width <= 0.0 || r.height <= 0.0;
        if invalid {
            self.invariant_err = Some((
                "tooltip-rect-finite".to_owned(),
                format!("tooltip rect non-finite/degenerate: {r:?}"),
            ));
        }
    }
}
