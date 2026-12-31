// SPDX-License-Identifier: MIT

use crate::geometry::Size;
use crate::output::OutputInsets;

const MIN_USABLE_CAP: i64 = 64;

const EXCLUSIVE_PASS_LAYERS: [LayerLevel; 4] = [
    LayerLevel::Overlay,
    LayerLevel::Top,
    LayerLevel::Bottom,
    LayerLevel::Background,
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct LogicalRectI32 {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LayerSurfaceId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LayerLevel {
    Background = 0,
    Bottom = 1,
    Top = 2,
    Overlay = 3,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct LayerAnchor {
    pub top: bool,
    pub bottom: bool,
    pub left: bool,
    pub right: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LayerExclusiveEdge {
    Top,
    Bottom,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct LayerMargins {
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub left: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LayerKeyboardInteractivity {
    None,
    Exclusive,
    OnDemand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerArrangeInput {
    pub id: LayerSurfaceId,
    pub mapped: bool,
    pub layer: LayerLevel,
    pub anchor: LayerAnchor,
    pub desired_size: Size,
    pub committed_size: Option<Size>,
    pub exclusive_zone: i32,
    pub exclusive_edge: Option<LayerExclusiveEdge>,
    pub margin: LayerMargins,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerPlacement {
    pub id: LayerSurfaceId,
    pub geometry: LogicalRectI32,
    pub configure_size: Size,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerArrangeOutput {
    pub placements: Vec<LayerPlacement>,
    pub total_insets: OutputInsets,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RectI64 {
    x: i64,
    y: i64,
    w: i64,
    h: i64,
}

impl RectI64 {
    fn to_logical_i32(self) -> LogicalRectI32 {
        LogicalRectI32 {
            x: clamp_i32(self.x),
            y: clamp_i32(self.y),
            width: clamp_dim_i32(self.w),
            height: clamp_dim_i32(self.h),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct AxisSpec {
    bound_origin: i64,
    bound_len: i64,
    anchor_start: bool,
    anchor_end: bool,
    margin_start: i64,
    margin_end: i64,
    desired: i32,
    committed: Option<i32>,
}

fn clamp_i32(value: i64) -> i32 {
    value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

fn clamp_non_neg_i32(value: i64) -> i32 {
    value.clamp(0, i64::from(i32::MAX)) as i32
}

fn clamp_dim_i32(value: i64) -> i32 {
    value.clamp(1, i64::from(i32::MAX)) as i32
}

fn solve_axis(axis: AxisSpec) -> (i64, i64, i64) {
    let cfg_len = if axis.desired == 0 {
        (axis.bound_len - axis.margin_start - axis.margin_end).max(1)
    } else {
        i64::from(axis.desired).max(1)
    };
    let draw_len = axis.committed.map_or(cfg_len, |len| i64::from(len).max(1));
    let origin = if axis.anchor_start && axis.anchor_end {
        axis.bound_origin
            + axis.margin_start
            + (axis.bound_len - axis.margin_start - axis.margin_end - draw_len) / 2
    } else if axis.anchor_start {
        axis.bound_origin + axis.margin_start
    } else if axis.anchor_end {
        axis.bound_origin + axis.bound_len - axis.margin_end - draw_len
    } else {
        axis.bound_origin + (axis.bound_len - draw_len) / 2
    };
    (origin, draw_len, cfg_len)
}

fn place_surface(input: &LayerArrangeInput, bounds: RectI64) -> LayerPlacement {
    let (x, draw_w, cfg_w) = solve_axis(AxisSpec {
        bound_origin: bounds.x,
        bound_len: bounds.w,
        anchor_start: input.anchor.left,
        anchor_end: input.anchor.right,
        margin_start: i64::from(input.margin.left),
        margin_end: i64::from(input.margin.right),
        desired: input.desired_size.width,
        committed: input.committed_size.map(|s| s.width),
    });
    let (y, draw_h, cfg_h) = solve_axis(AxisSpec {
        bound_origin: bounds.y,
        bound_len: bounds.h,
        anchor_start: input.anchor.top,
        anchor_end: input.anchor.bottom,
        margin_start: i64::from(input.margin.top),
        margin_end: i64::from(input.margin.bottom),
        desired: input.desired_size.height,
        committed: input.committed_size.map(|s| s.height),
    });
    LayerPlacement {
        id: input.id,
        geometry: RectI64 {
            x,
            y,
            w: draw_w,
            h: draw_h,
        }
        .to_logical_i32(),
        configure_size: Size::new(clamp_dim_i32(cfg_w), clamp_dim_i32(cfg_h)),
    }
}

const fn resolve_exclusive_edge(
    anchor: LayerAnchor,
    explicit: Option<LayerExclusiveEdge>,
) -> Option<LayerExclusiveEdge> {
    if let Some(edge) = explicit {
        return Some(edge);
    }
    let count =
        (anchor.top as u8) + (anchor.bottom as u8) + (anchor.left as u8) + (anchor.right as u8);
    if count == 1 {
        if anchor.top {
            Some(LayerExclusiveEdge::Top)
        } else if anchor.bottom {
            Some(LayerExclusiveEdge::Bottom)
        } else if anchor.left {
            Some(LayerExclusiveEdge::Left)
        } else {
            Some(LayerExclusiveEdge::Right)
        }
    } else if count == 3 {
        if !anchor.bottom {
            Some(LayerExclusiveEdge::Top)
        } else if !anchor.top {
            Some(LayerExclusiveEdge::Bottom)
        } else if !anchor.right {
            Some(LayerExclusiveEdge::Left)
        } else {
            Some(LayerExclusiveEdge::Right)
        }
    } else {
        None
    }
}

const fn edge_margin(margin: LayerMargins, edge: LayerExclusiveEdge) -> i64 {
    match edge {
        LayerExclusiveEdge::Top => margin.top as i64,
        LayerExclusiveEdge::Bottom => margin.bottom as i64,
        LayerExclusiveEdge::Left => margin.left as i64,
        LayerExclusiveEdge::Right => margin.right as i64,
    }
}

fn shrink_edge(
    usable: &mut RectI64,
    edge: LayerExclusiveEdge,
    raw_delta: i64,
    (min_w, min_h): (i64, i64),
) {
    let delta = raw_delta.max(0);
    match edge {
        LayerExclusiveEdge::Top => {
            let d = delta.min((usable.h - min_h).max(0));
            usable.y = usable.y.saturating_add(d);
            usable.h -= d;
        }
        LayerExclusiveEdge::Bottom => {
            let d = delta.min((usable.h - min_h).max(0));
            usable.h -= d;
        }
        LayerExclusiveEdge::Left => {
            let d = delta.min((usable.w - min_w).max(0));
            usable.x = usable.x.saturating_add(d);
            usable.w -= d;
        }
        LayerExclusiveEdge::Right => {
            let d = delta.min((usable.w - min_w).max(0));
            usable.w -= d;
        }
    }
}

fn apply_base_insets(usable: &mut RectI64, base_insets: OutputInsets, min_usable: (i64, i64)) {
    let clamped = base_insets.clamped();
    shrink_edge(
        usable,
        LayerExclusiveEdge::Top,
        i64::from(clamped.top),
        min_usable,
    );
    shrink_edge(
        usable,
        LayerExclusiveEdge::Bottom,
        i64::from(clamped.bottom),
        min_usable,
    );
    shrink_edge(
        usable,
        LayerExclusiveEdge::Left,
        i64::from(clamped.left),
        min_usable,
    );
    shrink_edge(
        usable,
        LayerExclusiveEdge::Right,
        i64::from(clamped.right),
        min_usable,
    );
}

#[must_use]
pub fn arrange_output_layers(
    output_size: Size,
    base_insets: OutputInsets,
    inputs: &[LayerArrangeInput],
) -> LayerArrangeOutput {
    let full_zone = RectI64 {
        x: 0,
        y: 0,
        w: i64::from(output_size.width).max(1),
        h: i64::from(output_size.height).max(1),
    };
    let min_usable = (
        full_zone.w.min(MIN_USABLE_CAP),
        full_zone.h.min(MIN_USABLE_CAP),
    );
    let mut usable = full_zone;
    apply_base_insets(&mut usable, base_insets, min_usable);

    // Preserve input slice order in `placements` while evaluating Pass 1 in
    // Overlay -> Top -> Bottom -> Background creation order.
    let mut slots: Vec<Option<LayerPlacement>> = vec![None; inputs.len()];

    for layer in EXCLUSIVE_PASS_LAYERS {
        for (idx, input) in inputs.iter().enumerate() {
            if !input.mapped || input.exclusive_zone <= 0 || input.layer != layer {
                continue;
            }
            slots[idx] = Some(place_surface(input, usable));
            if let Some(edge) = resolve_exclusive_edge(input.anchor, input.exclusive_edge) {
                // Match wlroots/sway convention where margins add to the reserved edge inset.
                let raw_delta =
                    (i64::from(input.exclusive_zone) + edge_margin(input.margin, edge)).max(0);
                shrink_edge(&mut usable, edge, raw_delta, min_usable);
            }
        }
    }

    for (idx, input) in inputs.iter().enumerate() {
        if slots[idx].is_some() {
            continue;
        }
        let bounds = if input.exclusive_zone < 0 {
            full_zone
        } else {
            usable
        };
        slots[idx] = Some(place_surface(input, bounds));
    }

    let placements = slots.into_iter().flatten().collect();
    let total_insets = OutputInsets {
        top: clamp_non_neg_i32(usable.y),
        left: clamp_non_neg_i32(usable.x),
        bottom: clamp_non_neg_i32(full_zone.h - (usable.y + usable.h)),
        right: clamp_non_neg_i32(full_zone.w - (usable.x + usable.w)),
    };
    LayerArrangeOutput {
        placements,
        total_insets,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: Size = Size::new(1920, 1080);

    fn anchor(top: bool, bottom: bool, left: bool, right: bool) -> LayerAnchor {
        LayerAnchor {
            top,
            bottom,
            left,
            right,
        }
    }

    fn base_input(id: u64) -> LayerArrangeInput {
        LayerArrangeInput {
            id: LayerSurfaceId(id),
            mapped: true,
            layer: LayerLevel::Top,
            anchor: LayerAnchor::default(),
            desired_size: Size::new(100, 40),
            committed_size: None,
            exclusive_zone: 0,
            exclusive_edge: None,
            margin: LayerMargins::default(),
        }
    }

    fn placement_for(out: &LayerArrangeOutput, id: u64) -> &LayerPlacement {
        out.placements
            .iter()
            .find(|p| p.id == LayerSurfaceId(id))
            .expect("placement missing")
    }

    #[test]
    fn single_edge_anchors_and_exclusive_insets() {
        let mut top = base_input(1);
        top.anchor = anchor(true, false, false, false);
        top.desired_size = Size::new(400, 32);
        top.exclusive_zone = 32;

        let mut bottom = base_input(2);
        bottom.anchor = anchor(false, true, false, false);
        bottom.desired_size = Size::new(300, 48);
        bottom.exclusive_zone = 48;

        let mut left = base_input(3);
        left.anchor = anchor(false, false, true, false);
        left.desired_size = Size::new(60, 200);
        left.exclusive_zone = 60;

        let mut right = base_input(4);
        right.anchor = anchor(false, false, false, true);
        right.desired_size = Size::new(80, 240);
        right.exclusive_zone = 80;

        let out = arrange_output_layers(OUT, OutputInsets::default(), &[top, bottom, left, right]);

        assert_eq!(
            out.total_insets,
            OutputInsets::new(32, 48, 60, 80),
            "single-edge exclusive zones shrink each edge"
        );
        assert_eq!(
            placement_for(&out, 1).geometry,
            LogicalRectI32 {
                x: 760,
                y: 0,
                width: 400,
                height: 32,
            }
        );
        assert_eq!(
            placement_for(&out, 2).geometry,
            LogicalRectI32 {
                x: 810,
                y: 1032,
                width: 300,
                height: 48,
            }
        );
        assert_eq!(
            placement_for(&out, 3).geometry,
            LogicalRectI32 {
                x: 0,
                y: 432,
                width: 60,
                height: 200,
            }
        );
        assert_eq!(
            placement_for(&out, 4).geometry,
            LogicalRectI32 {
                x: 1840,
                y: 412,
                width: 80,
                height: 240,
            }
        );
    }

    #[test]
    fn three_edge_bars_expand_and_reserve_opposite_missing_edge() {
        let mut top = base_input(1);
        top.anchor = anchor(true, false, true, true);
        top.desired_size = Size::new(0, 36);
        top.exclusive_zone = 36;

        let mut bottom = base_input(2);
        bottom.anchor = anchor(false, true, true, true);
        bottom.desired_size = Size::new(0, 44);
        bottom.exclusive_zone = 44;

        let mut left = base_input(3);
        left.anchor = anchor(true, true, true, false);
        left.desired_size = Size::new(50, 0);
        left.exclusive_zone = 50;

        let mut right = base_input(4);
        right.anchor = anchor(true, true, false, true);
        right.desired_size = Size::new(70, 0);
        right.exclusive_zone = 70;

        let out = arrange_output_layers(OUT, OutputInsets::default(), &[top, bottom, left, right]);

        assert_eq!(out.total_insets, OutputInsets::new(36, 44, 50, 70));
        assert_eq!(
            placement_for(&out, 1).geometry,
            LogicalRectI32 {
                x: 0,
                y: 0,
                width: 1920,
                height: 36,
            }
        );
        assert_eq!(
            placement_for(&out, 2).geometry,
            LogicalRectI32 {
                x: 0,
                y: 1036,
                width: 1920,
                height: 44,
            }
        );
        assert_eq!(
            placement_for(&out, 3).geometry,
            LogicalRectI32 {
                x: 0,
                y: 36,
                width: 50,
                height: 1000,
            }
        );
        assert_eq!(
            placement_for(&out, 4).geometry,
            LogicalRectI32 {
                x: 1850,
                y: 36,
                width: 70,
                height: 1000,
            }
        );
    }

    #[test]
    fn corner_centered_and_four_edge_surfaces() {
        let mut corner = base_input(1);
        corner.anchor = anchor(true, false, true, false);
        corner.desired_size = Size::new(200, 100);
        corner.margin = LayerMargins {
            top: 12,
            right: 99,
            bottom: 88,
            left: 16,
        };
        corner.exclusive_zone = 50;

        let mut centered = base_input(2);
        centered.desired_size = Size::new(400, 200);
        centered.exclusive_zone = 50;

        let mut fullscreen = base_input(3);
        fullscreen.anchor = anchor(true, true, true, true);
        fullscreen.desired_size = Size::new(0, 0);
        fullscreen.margin = LayerMargins {
            top: 10,
            right: 20,
            bottom: 30,
            left: 40,
        };
        fullscreen.exclusive_zone = 50;

        let mut opposite_v = base_input(4);
        opposite_v.anchor = anchor(true, true, false, false);
        opposite_v.desired_size = Size::new(120, 0);
        opposite_v.exclusive_zone = 50;

        let out = arrange_output_layers(
            OUT,
            OutputInsets::default(),
            &[corner, centered, fullscreen, opposite_v],
        );

        assert_eq!(out.total_insets, OutputInsets::default());
        assert_eq!(
            placement_for(&out, 1).geometry,
            LogicalRectI32 {
                x: 16,
                y: 12,
                width: 200,
                height: 100,
            }
        );
        assert_eq!(
            placement_for(&out, 2).geometry,
            LogicalRectI32 {
                x: 760,
                y: 440,
                width: 400,
                height: 200,
            }
        );
        assert_eq!(placement_for(&out, 3).configure_size, Size::new(1860, 1040));
        assert_eq!(
            placement_for(&out, 3).geometry,
            LogicalRectI32 {
                x: 40,
                y: 10,
                width: 1860,
                height: 1040,
            }
        );
        assert_eq!(
            placement_for(&out, 4).geometry,
            LogicalRectI32 {
                x: 900,
                y: 0,
                width: 120,
                height: 1080,
            }
        );
    }

    #[test]
    fn explicit_v5_exclusive_edge_overrides_ambiguous_anchors() {
        let mut corner = base_input(1);
        corner.anchor = anchor(true, false, true, false);
        corner.desired_size = Size::new(180, 40);
        corner.exclusive_zone = 40;
        corner.exclusive_edge = Some(LayerExclusiveEdge::Left);

        let mut four_edge = base_input(2);
        four_edge.anchor = anchor(true, true, true, true);
        four_edge.desired_size = Size::new(0, 0);
        four_edge.exclusive_zone = 25;
        four_edge.exclusive_edge = Some(LayerExclusiveEdge::Bottom);

        let out = arrange_output_layers(OUT, OutputInsets::default(), &[corner, four_edge]);

        assert_eq!(out.total_insets, OutputInsets::new(0, 25, 40, 0));
        assert_eq!(placement_for(&out, 2).configure_size, Size::new(1880, 1080));
    }

    #[test]
    fn committed_size_aligns_without_configure_feedback_loop() {
        let mut bar = base_input(1);
        bar.anchor = anchor(true, false, true, true);
        bar.desired_size = Size::new(0, 40);
        bar.committed_size = Some(Size::new(1000, 32));
        bar.margin = LayerMargins {
            top: 8,
            right: 20,
            bottom: 0,
            left: 10,
        };

        let mut right_anchored = base_input(2);
        right_anchored.anchor = anchor(false, true, false, true);
        right_anchored.desired_size = Size::new(300, 120);
        right_anchored.committed_size = Some(Size::new(200, 90));
        right_anchored.margin = LayerMargins {
            top: 0,
            right: 16,
            bottom: 24,
            left: 0,
        };

        let out = arrange_output_layers(OUT, OutputInsets::default(), &[bar, right_anchored]);

        let p1 = placement_for(&out, 1);
        assert_eq!(p1.configure_size, Size::new(1890, 40));
        assert_eq!(
            p1.geometry,
            LogicalRectI32 {
                x: 455,
                y: 8,
                width: 1000,
                height: 32,
            }
        );

        let p2 = placement_for(&out, 2);
        assert_eq!(p2.configure_size, Size::new(300, 120));
        assert_eq!(
            p2.geometry,
            LogicalRectI32 {
                x: 1704,
                y: 966,
                width: 200,
                height: 90,
            }
        );
    }

    #[test]
    fn unmapped_surfaces_configure_without_shrinking_usable() {
        let mut mapped_bar = base_input(1);
        mapped_bar.anchor = anchor(true, false, true, true);
        mapped_bar.desired_size = Size::new(0, 32);
        mapped_bar.exclusive_zone = 32;

        let mut unmapped_bar = base_input(2);
        unmapped_bar.mapped = false;
        unmapped_bar.anchor = anchor(false, true, true, true);
        unmapped_bar.desired_size = Size::new(0, 48);
        unmapped_bar.exclusive_zone = 48;

        let mut unmapped_bg = base_input(3);
        unmapped_bg.mapped = false;
        unmapped_bg.layer = LayerLevel::Background;
        unmapped_bg.anchor = anchor(true, true, true, true);
        unmapped_bg.desired_size = Size::new(0, 0);
        unmapped_bg.exclusive_zone = -1;

        let mut unmapped_panel = base_input(4);
        unmapped_panel.mapped = false;
        unmapped_panel.anchor = anchor(true, true, false, true);
        unmapped_panel.desired_size = Size::new(240, 0);
        unmapped_panel.exclusive_zone = 240;

        let out = arrange_output_layers(
            OUT,
            OutputInsets::default(),
            &[mapped_bar, unmapped_bar, unmapped_bg, unmapped_panel],
        );

        assert_eq!(out.total_insets, OutputInsets::new(32, 0, 0, 0));
        assert_eq!(placement_for(&out, 2).geometry.y, 1032);
        assert_eq!(placement_for(&out, 3).configure_size, Size::new(1920, 1080));
        assert_eq!(placement_for(&out, 4).configure_size, Size::new(240, 1048));
    }

    #[test]
    fn negative_margins_and_negative_exclusive_zones() {
        let mut partial_neg = base_input(1);
        partial_neg.anchor = anchor(true, false, true, true);
        partial_neg.desired_size = Size::new(0, 40);
        partial_neg.margin.top = -12;
        partial_neg.exclusive_zone = 40;

        let mut clamped_zero_neg = base_input(2);
        clamped_zero_neg.anchor = anchor(false, true, true, true);
        clamped_zero_neg.desired_size = Size::new(0, 20);
        clamped_zero_neg.margin.bottom = -50;
        clamped_zero_neg.exclusive_zone = 20;

        let mut ignore_neg_one = base_input(3);
        ignore_neg_one.layer = LayerLevel::Background;
        ignore_neg_one.anchor = anchor(true, true, true, true);
        ignore_neg_one.desired_size = Size::new(0, 0);
        ignore_neg_one.exclusive_zone = -1;

        let mut ignore_neg_two = base_input(4);
        ignore_neg_two.layer = LayerLevel::Overlay;
        ignore_neg_two.anchor = anchor(true, true, true, true);
        ignore_neg_two.desired_size = Size::new(0, 0);
        ignore_neg_two.exclusive_zone = -2;

        let out = arrange_output_layers(
            OUT,
            OutputInsets::new(10, 0, 5, 0),
            &[
                partial_neg,
                clamped_zero_neg,
                ignore_neg_one,
                ignore_neg_two,
            ],
        );

        assert_eq!(out.total_insets, OutputInsets::new(38, 0, 5, 0));
        assert_eq!(
            placement_for(&out, 3).geometry,
            LogicalRectI32 {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            }
        );
        assert_eq!(
            placement_for(&out, 4).geometry,
            LogicalRectI32 {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            }
        );
    }

    #[test]
    fn stacking_respects_layer_priority_creation_order_and_base_insets() {
        let mut bg_bar = base_input(1);
        bg_bar.layer = LayerLevel::Background;
        bg_bar.anchor = anchor(true, false, true, true);
        bg_bar.desired_size = Size::new(0, 20);
        bg_bar.exclusive_zone = 20;

        let mut top_bar_1 = base_input(2);
        top_bar_1.layer = LayerLevel::Top;
        top_bar_1.anchor = anchor(true, false, true, true);
        top_bar_1.desired_size = Size::new(0, 30);
        top_bar_1.exclusive_zone = 30;

        let mut top_bar_2 = base_input(3);
        top_bar_2.layer = LayerLevel::Top;
        top_bar_2.anchor = anchor(true, false, true, true);
        top_bar_2.desired_size = Size::new(0, 40);
        top_bar_2.exclusive_zone = 40;

        let mut overlay_bar = base_input(4);
        overlay_bar.layer = LayerLevel::Overlay;
        overlay_bar.anchor = anchor(true, false, true, true);
        overlay_bar.desired_size = Size::new(0, 25);
        overlay_bar.exclusive_zone = 25;

        let mut bottom_dock = base_input(5);
        bottom_dock.layer = LayerLevel::Bottom;
        bottom_dock.anchor = anchor(false, true, true, true);
        bottom_dock.desired_size = Size::new(0, 50);
        bottom_dock.exclusive_zone = 50;

        let out = arrange_output_layers(
            OUT,
            OutputInsets::new(10, 0, 0, 0),
            &[bg_bar, top_bar_1, top_bar_2, overlay_bar, bottom_dock],
        );

        let ids: Vec<u64> = out.placements.iter().map(|p| p.id.0).collect();
        assert_eq!(ids, vec![1, 2, 3, 4, 5]);
        assert_eq!(placement_for(&out, 4).geometry.y, 10);
        assert_eq!(placement_for(&out, 2).geometry.y, 35);
        assert_eq!(placement_for(&out, 3).geometry.y, 65);
        assert_eq!(placement_for(&out, 1).geometry.y, 105);
        assert_eq!(placement_for(&out, 5).geometry.y, 1030);
        assert_eq!(out.total_insets, OutputInsets::new(125, 50, 0, 0));
    }

    #[test]
    fn min_usable_clamp_keeps_pass_two_and_insets_identical() {
        let mut huge_top = base_input(1);
        huge_top.anchor = anchor(true, false, true, true);
        huge_top.desired_size = Size::new(0, 5000);
        huge_top.exclusive_zone = 5000;

        let mut second_top = base_input(2);
        second_top.anchor = anchor(true, false, true, true);
        second_top.desired_size = Size::new(0, 100);
        second_top.exclusive_zone = 100;

        let mut huge_left = base_input(3);
        huge_left.anchor = anchor(true, true, true, false);
        huge_left.desired_size = Size::new(5000, 0);
        huge_left.exclusive_zone = 5000;

        let mut pass_two = base_input(4);
        pass_two.anchor = anchor(true, true, true, true);
        pass_two.desired_size = Size::new(0, 0);
        pass_two.exclusive_zone = 0;

        let out = arrange_output_layers(
            OUT,
            OutputInsets::default(),
            &[huge_top, second_top, huge_left, pass_two],
        );

        assert_eq!(out.total_insets, OutputInsets::new(1016, 0, 1856, 0));
        assert_eq!(
            placement_for(&out, 4).geometry,
            LogicalRectI32 {
                x: 1856,
                y: 1016,
                width: 64,
                height: 64,
            }
        );

        let tiny = arrange_output_layers(
            Size::new(40, 30),
            OutputInsets::new(100, 100, 100, 100),
            &[pass_two],
        );
        assert_eq!(tiny.total_insets, OutputInsets::default());
        assert_eq!(
            placement_for(&tiny, 4).geometry,
            LogicalRectI32 {
                x: 0,
                y: 0,
                width: 40,
                height: 30,
            }
        );

        let zero = arrange_output_layers(Size::new(0, -5), OutputInsets::default(), &[pass_two]);
        assert_eq!(zero.total_insets, OutputInsets::default());
        assert_eq!(
            placement_for(&zero, 4).geometry,
            LogicalRectI32 {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            }
        );
    }

    #[test]
    fn extreme_i32_values_never_panic_and_preserve_invariants() {
        let extremes = [i32::MIN, i32::MIN + 1, -1, 0, 1, i32::MAX - 1, i32::MAX];
        for margin_val in extremes {
            for zone_val in [i32::MIN, -1, 0, 1, i32::MAX] {
                let mut item = base_input(1);
                item.anchor = anchor(true, true, true, true);
                item.desired_size = Size::new(0, 0);
                item.committed_size = Some(Size::new(margin_val, zone_val));
                item.exclusive_zone = zone_val;
                item.exclusive_edge = Some(LayerExclusiveEdge::Top);
                item.margin = LayerMargins {
                    top: margin_val,
                    right: margin_val,
                    bottom: margin_val,
                    left: margin_val,
                };
                let out = arrange_output_layers(
                    Size::new(1920, 1080),
                    OutputInsets::new(margin_val, margin_val, margin_val, margin_val),
                    &[item],
                );
                let p = placement_for(&out, 1);
                assert!(p.geometry.width >= 1);
                assert!(p.geometry.height >= 1);
                assert!(p.configure_size.width >= 1);
                assert!(p.configure_size.height >= 1);
                assert!(out.total_insets.top >= 0);
                assert!(out.total_insets.bottom >= 0);
                assert!(out.total_insets.left >= 0);
                assert!(out.total_insets.right >= 0);
            }
        }
    }

    #[test]
    fn keyboard_interactivity_variants_are_distinct() {
        let variants = [
            LayerKeyboardInteractivity::None,
            LayerKeyboardInteractivity::Exclusive,
            LayerKeyboardInteractivity::OnDemand,
        ];
        assert_ne!(variants[0], variants[1]);
        assert_ne!(variants[1], variants[2]);
        assert_ne!(variants[0], variants[2]);
    }
}
