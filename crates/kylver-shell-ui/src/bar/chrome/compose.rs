// SPDX-License-Identifier: MIT

use super::{
    BarBackgroundMode, BarChromePalette, BarEdge, FiveZoneBarOptions, FiveZoneSlots, KylverLook,
    bar_border_sides, finite_non_neg,
};
use rune::{El, col, row, spacer};

#[must_use]
pub fn compose_five_zone_bar(
    options: FiveZoneBarOptions<'_>,
    zones: FiveZoneSlots,
    look: &KylverLook,
) -> El {
    let palette = BarChromePalette::from_look(look, options.background);
    let thickness = options.effective_thickness();
    let margin = options.metrics.edge_margin;
    let gap = finite_non_neg(options.item_gap);
    let radius = corner_radius(&options, look);
    let tracks = Tracks {
        key: options.key,
        horizontal: options.edge.is_horizontal(),
        gap,
        margin,
        slot: options.metrics.status_slot,
        notch_width: finite_non_neg(options.notch_width),
    };
    let bar = tracks.layout(zones, thickness, options.center_beside_right);
    // Land bar layout shifts (clock ticks, window title changes, workspace badges, output
    // resizes) in a single frame rather than launching multi-frame layout springs across all 5
    // zones; hover/press color springs still animate cleanly under `instant_changes()`.
    // Note: compositor-side frosted glass blur is conveyed via `PanelGlassSpec` (`bar_glass_spec`);
    // calling Rune `El::backdrop_blur` inside an isolated offscreen panel texture only wastes
    // multi-pass GPU blur passes over transparent pixels.
    let mut bar = bar.radius(radius).fill(palette.bg).instant_changes();
    if options.background != BarBackgroundMode::Transparent {
        if options.show_border {
            bar = apply_border(bar, &options, look, &palette);
        }
        bar = apply_effects(bar, &options, look);
    }
    wrap_bleed(bar, &options, thickness)
}

struct Tracks<'a> {
    key: &'a str,
    horizontal: bool,
    gap: f32,
    margin: f32,
    slot: f32,
    notch_width: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum NotchLane {
    RightOfNotch,
    LeftOfNotch { leading_pad: f32, cb_cap: f32 },
}

struct NotchLaneQuery {
    bar_span: f32,
    margin: f32,
    left_w: f32,
    right_w: f32,
    gap: f32,
    notch_width: f32,
    cluster: [f32; 3],
}

fn resolve_notch_lane(q: NotchLaneQuery) -> Option<NotchLane> {
    if q.bar_span <= 0.0 || q.notch_width <= 0.0 {
        return None;
    }
    let [cb_w, center_w, ce_w] = q.cluster;
    let notch_start = ((q.bar_span - q.notch_width) * 0.5).max(0.0);
    let notch_end = (notch_start + q.notch_width).min(q.bar_span);
    let right_start = (q.bar_span - q.margin - q.right_w).max(0.0);
    let trailing_gaps = 2.0 * q.gap;
    let cluster_w = cb_w + center_w + ce_w + trailing_gaps;
    let right_lane = (right_start - notch_end - q.gap).max(0.0);
    if cluster_w <= right_lane {
        return Some(NotchLane::RightOfNotch);
    }
    let left_start = q.margin + q.left_w;
    let left_lane = (notch_start - left_start - q.gap).max(0.0);
    if center_w + ce_w + trailing_gaps <= left_lane {
        let usable = (left_lane - trailing_gaps).max(0.0);
        let cb_cap = (usable - center_w - ce_w).max(0.0);
        let extra_gap = if cb_cap > 0.0 { q.gap } else { 0.0 };
        let inner_usable = (usable - extra_gap).max(0.0);
        let inner_cb_cap = (inner_usable - center_w - ce_w).max(0.0);
        let placed_w = cb_w.min(inner_cb_cap) + center_w + ce_w;
        let leading_pad = (inner_usable - placed_w).max(0.0);
        return Some(NotchLane::LeftOfNotch {
            leading_pad,
            cb_cap: inner_cb_cap,
        });
    }
    Some(NotchLane::RightOfNotch)
}

impl Tracks<'_> {
    fn track(&self, key: String) -> El {
        if self.horizontal {
            row().key(key).h_full()
        } else {
            col().key(key).w_full()
        }
    }

    fn flexible(&self, el: El) -> El {
        if self.horizontal {
            el.shrink().min_w(0.0)
        } else {
            el.shrink().min_h(0.0)
        }
    }

    fn bounded(&self, el: El) -> El {
        if self.horizontal {
            el.max_w_full()
        } else {
            el.max_h_full()
        }
    }

    fn zone(&self, name: &str, children: impl IntoIterator<Item = El>) -> El {
        let track = self
            .track(format!("{}-zone-{name}", self.key))
            .gap(self.gap)
            .items_center()
            .children(children);
        // `middle` already clips the cluster; clipping `zone-center` directly integer-snaps
        // fractional clock edges inward by up to 0.5 px on each side.
        if name == "center" {
            track
        } else {
            track.clip_rounded(0.0)
        }
    }

    fn compact_zone(&self, name: &str, children: Vec<El>) -> El {
        // Resize the anchors as well as their track. Fixed-size descendants must obey
        // the same bounds for painting and picking, including a fully collapsed anchor.
        let items = children
            .into_iter()
            .map(|item| self.flexible(item).clip_rounded(0.0));
        self.zone(name, items)
    }

    fn layout(&self, zones: FiveZoneSlots, thickness: f32, beside_right: bool) -> El {
        let FiveZoneSlots {
            left,
            center_begin,
            center,
            center_end,
            right,
        } = zones;
        let cluster = [center_begin, center, center_end];
        let container = if self.horizontal { row() } else { col() };
        let container = container
            .key(self.key)
            .role("toolbar")
            .label("Kylver Status Bar");
        let container = if self.horizontal {
            container.w_full().h(thickness).px(self.margin)
        } else {
            container.w(thickness).h_full().py(self.margin)
        }
        .items_center();
        let right_zone = self.flexible(self.bounded(self.zone("right", right).justify_end()));
        let left_zone = self.bounded(self.zone("left", left));
        container
            .child(left_zone)
            .child(self.middle(cluster, beside_right))
            .child(right_zone)
    }

    fn middle(&self, [begin, center, end]: [Vec<El>; 3], beside_right: bool) -> El {
        let begin = self.compact_zone("center-begin", begin);
        let center = self.zone("center", center);
        let end = self.flexible(self.compact_zone("center-end", end));
        let track = self.track(format!("{}-middle", self.key));
        let track = if self.horizontal {
            // `zone-center` is uncompacted so its measured width reflects the intrinsic clock size;
            // pinning `middle` to at least that width forces `right` to yield before clipping the clock.
            track.grow(1.0).shrink().min_w(self.span("zone-center"))
        } else {
            self.flexible(track.grow(1.0))
        }
        .items_center()
        .clip_rounded(0.0);
        if beside_right {
            if self.horizontal && self.notch_width > 0.0 {
                let lane = resolve_notch_lane(NotchLaneQuery {
                    bar_span: self.root_span(),
                    margin: self.margin,
                    left_w: self.span("zone-left"),
                    right_w: self.span("zone-right"),
                    gap: self.gap,
                    notch_width: self.notch_width,
                    cluster: [
                        self.span("zone-center-begin"),
                        self.span("zone-center"),
                        self.span("zone-center-end"),
                    ],
                });
                if let Some(NotchLane::LeftOfNotch {
                    leading_pad,
                    cb_cap,
                }) = lane
                {
                    let mut children = Vec::with_capacity(4);
                    children.push(self.capped(spacer(), leading_pad));
                    if cb_cap > 0.0 {
                        children.push(self.capped(self.flexible(begin), cb_cap));
                    }
                    children.push(center);
                    children.push(end);
                    return track.justify_start().gap(self.gap).children(children);
                }
            }
            let cluster = track.justify_end().gap(self.gap);
            let cluster = if self.horizontal {
                cluster.pr(self.margin)
            } else {
                cluster.pb(self.margin)
            };
            return cluster.child(self.flexible(begin)).child(center).child(end);
        }
        self.centered(track, [begin, center, end])
    }

    fn centered(&self, track: El, [begin, center, end]: [El; 3]) -> El {
        let spare = (self.span("middle") - self.span("zone-center")).max(0.0);
        // Both neighbours keep their intrinsic flex bases. Under extreme pressure
        // prefer one usable leading control to two slivers, still reserving the clock.
        let leading = self.span("zone-center-begin");
        let single_slot = spare > 0.0 && spare < 2.0 * self.slot;
        let (begin, end) = if single_slot && leading > 0.0 {
            // An intrinsic leading button can be slightly smaller than `spare`.
            // Do not publish the remaining sliver as a second popup anchor.
            (self.capped(begin, spare), self.capped(end, 0.0))
        } else {
            (self.flexible(begin), end)
        };
        // Only the spacer grows, so centering can never take space from a widget.
        // Stop when the clock reaches the output midpoint, accounting for unequal edges.
        let bias = self.span("zone-right") - self.span("zone-left");
        let padding = (spare + bias) * 0.5 - leading;
        track
            .child(self.capped(spacer(), padding.max(0.0)))
            .child(begin)
            .child(center)
            .child(end)
    }

    fn capped(&self, el: El, limit: f32) -> El {
        if self.horizontal {
            el.max_w(limit)
        } else {
            el.max_h(limit)
        }
    }

    fn span(&self, name: &str) -> f32 {
        let size = rune::memo::layout_size(&format!("{}-{name}", self.key)).unwrap_or_default();
        if self.horizontal { size[0] } else { size[1] }
    }

    fn root_span(&self) -> f32 {
        let root = rune::memo::layout_size(self.key).unwrap_or_default();
        if self.horizontal { root[0] } else { root[1] }
    }
}

fn corner_radius(options: &FiveZoneBarOptions<'_>, look: &KylverLook) -> f32 {
    if options.floating {
        if options.background != BarBackgroundMode::Transparent
            && let Some(dec) = look.active_bar_decoration_border(true)
        {
            dec.corner_radius.unwrap_or_else(|| look.round(10.0))
        } else {
            look.round(10.0)
        }
    } else {
        options.metrics.corner_radius
    }
}

fn apply_border(
    mut bar: El,
    options: &FiveZoneBarOptions<'_>,
    look: &KylverLook,
    palette: &BarChromePalette,
) -> El {
    if options.floating
        && let Some(dec) = look.active_bar_decoration_border(true)
    {
        if let Some(border) = dec.border {
            bar = border.apply_to(bar);
        }
        return bar;
    }
    apply_palette_border(bar, options, palette)
}

fn apply_palette_border(
    bar: El,
    options: &FiveZoneBarOptions<'_>,
    palette: &BarChromePalette,
) -> El {
    let bw = options.metrics.border_width;
    if palette.border.a > 0.0
        && let Some(sides) =
            bar_border_sides(options.edge, options.floating, bw, options.show_border)
    {
        return if options.floating {
            bar.border(bw, palette.border)
        } else {
            bar.border_sides(sides, palette.border)
        };
    }
    bar
}

fn apply_effects(mut bar: El, options: &FiveZoneBarOptions<'_>, look: &KylverLook) -> El {
    if let Some(dec) = look.active_bar_decoration_effects(options.floating) {
        bar = dec.apply_effects_to(bar);
    } else if let Some(fx) = options.effects {
        if fx.glow_on || fx.shadow_on {
            bar = fx.apply_to(bar);
        }
    } else if options.floating && look.effects.glow_on {
        bar = look.effects.apply_to(bar);
    }
    bar
}

struct Bleed {
    inward: f32,
    outer: f32,
    side: f32,
}

impl Bleed {
    fn from_options(options: &FiveZoneBarOptions<'_>) -> Self {
        let inward = finite_non_neg(options.shadow_bleed);
        let (outer, side) = if options.floating {
            (
                finite_non_neg(options.shadow_bleed_outer),
                finite_non_neg(options.shadow_bleed_side),
            )
        } else {
            (0.0, 0.0)
        };
        Self {
            inward,
            outer,
            side,
        }
    }

    fn has_padding(&self) -> bool {
        self.inward > 0.0 || self.outer > 0.0 || self.side > 0.0
    }
}

fn wrap_bleed(bar: El, options: &FiveZoneBarOptions<'_>, thickness: f32) -> El {
    let bleed = Bleed::from_options(options);
    if !bleed.has_padding() {
        return bar;
    }
    let bar = bar.hit();
    let total = thickness + bleed.outer + bleed.inward;
    let (start, end) = match options.edge {
        BarEdge::Top | BarEdge::Left => (bleed.outer, bleed.inward),
        BarEdge::Bottom | BarEdge::Right => (bleed.inward, bleed.outer),
    };
    if options.edge.is_horizontal() {
        col()
            .key(format!("{}-bleed-wrap", options.key))
            .w_full()
            .h(total)
            .px(bleed.side)
            .pt(start)
            .pb(end)
            .child(bar)
    } else {
        row()
            .key(format!("{}-bleed-wrap", options.key))
            .h_full()
            .w(total)
            .py(bleed.side)
            .pl(start)
            .pr(end)
            .child(bar)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use kylver_shell_core::NotchSpec;
    use rune::{Cx, Env, FontSmoothing, Runtime, el};

    use super::*;
    use crate::bar::chrome::{
        FiveZoneSizes, compute_five_zone_geometry, compute_five_zone_geometry_with_notch,
        notch_exclusion_span,
    };

    struct NarrowState {
        rects: HashMap<String, [f32; 4]>,
    }

    fn narrow_view(_state: &NarrowState, _cx: &mut Cx<NarrowState>) -> El {
        let look = KylverLook::default();
        let opts = FiveZoneBarOptions {
            key: "narrow-bar",
            edge: BarEdge::Top,
            ..FiveZoneBarOptions::default()
        };
        let slots =
            FiveZoneSlots {
                left: vec![el().key("left").w(200.0).h(20.0).on_layout(
                    |s: &mut NarrowState, r| {
                        s.rects.insert("left".to_owned(), r);
                    },
                )],
                center_begin: vec![
                    el().key("cb")
                        .w(240.0)
                        .shrink()
                        .min_w(0.0)
                        .h(20.0)
                        .on_layout(|s: &mut NarrowState, r| {
                            s.rects.insert("cb".to_owned(), r);
                        }),
                ],
                center: vec![el().key("center").w(140.0).h(20.0).on_layout(
                    |s: &mut NarrowState, r| {
                        s.rects.insert("center".to_owned(), r);
                    },
                )],
                center_end: Vec::new(),
                right: vec![el().key("right").w(600.0).h(20.0)],
            };
        compose_five_zone_bar(opts, slots, &look)
    }

    #[test]
    fn notch_geometry_routes_center_to_left_lane_when_right_encroaches_on_cutout() {
        let notch = NotchSpec {
            connector: "DP-1".to_owned(),
            height: 32.0,
            width: 220.0,
            edge: BarEdge::Top,
            notch_floor: None,
        };
        let cutout = notch_exclusion_span(1440.0, BarEdge::Top, Some(&notch)).expect("notch span");
        assert_eq!(cutout.start, 610.0);
        assert_eq!(cutout.end(), 830.0);

        let sizes = FiveZoneSizes {
            left: 160.0,
            center_begin: 0.0,
            center: 140.0,
            center_end: 0.0,
            right: 590.0,
        };
        let geom = compute_five_zone_geometry_with_notch(
            1440.0,
            BarEdge::Top,
            30.0,
            8.0,
            4.0,
            Some(&notch),
            sizes,
        );
        assert!(!geom.center_cluster_span().overlaps(cutout));
        assert!(geom.center.end() <= cutout.start + 0.5);
    }

    #[test]
    fn resolve_notch_lane_accounts_for_trailing_gaps_and_center_end() {
        // Right lane has 146 px, cluster has 140 px + 8 px trailing gaps (148 px) -> must route left.
        let lane = resolve_notch_lane(NotchLaneQuery {
            bar_span: 1440.0,
            margin: 8.0,
            left_w: 160.0,
            right_w: 456.0,
            gap: 4.0,
            notch_width: 220.0,
            cluster: [0.0, 100.0, 40.0],
        });
        assert!(matches!(lane, Some(NotchLane::LeftOfNotch { .. })));

        // Left lane has 146 px, center + center_end + 8 px trailing gaps = 148 px -> does not fit left.
        let tight_left = resolve_notch_lane(NotchLaneQuery {
            bar_span: 1440.0,
            margin: 8.0,
            left_w: 456.0,
            right_w: 456.0,
            gap: 4.0,
            notch_width: 220.0,
            cluster: [0.0, 100.0, 40.0],
        });
        assert_eq!(tight_left, Some(NotchLane::RightOfNotch));
    }

    #[test]
    fn compose_five_zone_bar_protects_left_and_clock_at_640_and_800() {
        for width in [800.0_f32, 640.0_f32] {
            let mut rt = Runtime::new(
                NarrowState {
                    rects: HashMap::new(),
                },
                narrow_view,
                (width, 30.0),
                Env::new(true, 1.0),
            );
            rt.set_font_smoothing(FontSmoothing::Off);
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);

            let left = *rt.state.rects.get("left").expect("left laid out");
            let center = *rt.state.rects.get("center").expect("center laid out");
            let zone_right = rt
                .elements()
                .into_iter()
                .find(|el| el.key.as_deref() == Some("narrow-bar-zone-right"))
                .expect("zone-right element");
            assert!((left[2] - 200.0).abs() <= 0.5);
            assert!((center[2] - 140.0).abs() <= 0.5);
            assert!(center[0] + center[2] <= zone_right.rect[0] + 0.5);
        }
    }

    struct ClusterState {
        left_w: f32,
        cb_w: f32,
        center_w: f32,
        ce_w: f32,
        right_w: f32,
        rects: HashMap<String, [f32; 4]>,
    }

    fn cluster_item(key: &'static str, width: f32) -> El {
        el().key(key)
            .w(width)
            .h(20.0)
            .on_layout(move |s: &mut ClusterState, r| {
                s.rects.insert(key.to_owned(), r);
            })
    }

    fn cluster_view(state: &ClusterState, _cx: &mut Cx<ClusterState>) -> El {
        let look = KylverLook::default();
        let opts = FiveZoneBarOptions {
            key: "cluster-bar",
            edge: BarEdge::Top,
            ..FiveZoneBarOptions::default()
        };
        let slots = FiveZoneSlots {
            left: vec![cluster_item("left", state.left_w)],
            center_begin: vec![cluster_item("cb", state.cb_w)],
            center: (state.center_w > 0.0)
                .then(|| cluster_item("center", state.center_w))
                .into_iter()
                .collect(),
            center_end: vec![cluster_item("ce", state.ce_w)],
            right: vec![cluster_item("right", state.right_w)],
        };
        compose_five_zone_bar(opts, slots, &look)
    }

    fn run_cluster(sizes: [f32; 5]) -> HashMap<String, [f32; 4]> {
        let [left_w, cb_w, center_w, ce_w, right_w] = sizes;
        let mut rt = Runtime::new(
            ClusterState {
                left_w,
                cb_w,
                center_w,
                ce_w,
                right_w,
                rects: HashMap::new(),
            },
            cluster_view,
            (1000.0, 30.0),
            Env::new(true, 1.0),
        );
        rt.set_font_smoothing(FontSmoothing::Off);
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
        rt.state.rects
    }

    #[test]
    fn compose_five_zone_bar_flanks_center_and_axis_when_center_is_empty() {
        let with_center = run_cluster([80.0, 60.0, 100.0, 50.0, 160.0]);
        let cb = with_center["cb"];
        let c = with_center["center"];
        let ce = with_center["ce"];
        assert!(((c[0] + c[2] * 0.5) - 500.0).abs() <= 1.0);
        assert!(((cb[0] + cb[2]) - c[0]).abs() <= 0.5);
        assert!((ce[0] - (c[0] + c[2])).abs() <= 0.5);

        let empty_center = run_cluster([80.0, 60.0, 0.0, 50.0, 160.0]);
        let cb = empty_center["cb"];
        let ce = empty_center["ce"];
        assert!(((cb[0] + cb[2]) - 500.0).abs() <= 1.0);
        assert!((ce[0] - 500.0).abs() <= 1.0);

        let overflow_left = run_cluster([420.0, 120.0, 0.0, 50.0, 100.0]);
        assert!(
            overflow_left["cb"][0] >= overflow_left["left"][0] + overflow_left["left"][2] - 0.5
        );
        assert!(
            (overflow_left["ce"][0] - (overflow_left["cb"][0] + overflow_left["cb"][2])).abs()
                <= 0.5
        );

        let overflow_right = run_cluster([100.0, 50.0, 0.0, 120.0, 420.0]);
        assert!(
            overflow_right["ce"][0] + overflow_right["ce"][2] <= overflow_right["right"][0] + 0.5
        );
        assert!(
            ((overflow_right["cb"][0] + overflow_right["cb"][2]) - overflow_right["ce"][0]).abs()
                <= 0.5
        );
        assert_empty_center_geometry();
    }

    fn assert_empty_center_geometry() {
        let centered = compute_five_zone_geometry(
            1000.0,
            8.0,
            4.0,
            false,
            FiveZoneSizes {
                left: 100.0,
                center_begin: 80.0,
                center: 0.0,
                center_end: 60.0,
                right: 120.0,
            },
        );
        assert_eq!(centered.center_begin.end(), 500.0);
        assert_eq!(centered.center_end.start, 500.0);

        let overflow_left = compute_five_zone_geometry(
            1000.0,
            8.0,
            4.0,
            false,
            FiveZoneSizes {
                left: 400.0,
                center_begin: 140.0,
                center: 0.0,
                center_end: 50.0,
                right: 100.0,
            },
        );
        assert_eq!(overflow_left.center_begin.start, overflow_left.left.end());
        assert_eq!(
            overflow_left.center_end.start,
            overflow_left.center_begin.end()
        );
        assert!(overflow_left.center_end.end() <= overflow_left.right.start);

        let overflow_right = compute_five_zone_geometry(
            1000.0,
            8.0,
            4.0,
            false,
            FiveZoneSizes {
                left: 100.0,
                center_begin: 50.0,
                center: 0.0,
                center_end: 140.0,
                right: 400.0,
            },
        );
        assert_eq!(overflow_right.center_end.end(), overflow_right.right.start);
        assert_eq!(
            overflow_right.center_begin.end(),
            overflow_right.center_end.start
        );
        assert!(overflow_right.center_begin.start >= overflow_right.left.end());
    }
}
