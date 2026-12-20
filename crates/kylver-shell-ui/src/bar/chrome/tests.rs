// SPDX-License-Identifier: MIT

use rune::{Cx, Env, FontSmoothing, Runtime, row};

use super::*;

fn assert_base_slots(m12: BarMetrics) {
    assert_eq!(m12.icon_slot, 30.0);
    assert_eq!(m12.status_slot, 24.0);
    assert_eq!(m12.edge_margin, 8.0);
    assert_eq!(m12.border_width, 1.0);
    assert_eq!(m12.active_indicator_thickness, 2.0);
}

fn assert_edge_thickness(m12: BarMetrics) {
    assert_eq!(m12.bar_thickness(BarEdge::Top), 30.0);
    assert_eq!(m12.bar_thickness(BarEdge::Bottom), 30.0);
    assert_eq!(m12.bar_thickness(BarEdge::Left), 32.0);
    assert_eq!(m12.bar_thickness(BarEdge::Right), 32.0);
}

fn assert_scaled_slots(m15: BarMetrics) {
    assert!((m15.icon_slot - 37.5).abs() < 1e-5);
    assert!((m15.status_slot - 30.0).abs() < 1e-5);
}

#[test]
fn bar_metrics_scales_proportionally_from_token_base_size() {
    let mut tokens = SemanticTokens::dark_default();
    tokens.typography.base_size = 12.0;
    let m12 = BarMetrics::from_tokens(&tokens);
    assert_eq!(m12.font_scale, 1.0);
    assert_eq!(m12.size_horizontal, 30.0);
    assert_eq!(m12.size_vertical, 32.0);
    assert_base_slots(m12);
    assert_edge_thickness(m12);

    tokens.typography.base_size = 15.0;
    let m15 = BarMetrics::from_tokens(&tokens).with_height_scale(1.2);
    assert!((m15.font_scale - 1.25).abs() < 1e-6);
    assert!((m15.size_horizontal - 45.0).abs() < 1e-5);
    assert!((m15.size_vertical - 48.0).abs() < 1e-5);
    assert_scaled_slots(m15);

    // Non-finite base size falls back cleanly to 12.0.
    let fallback = BarMetrics::from_base_size(f32::NAN);
    assert_eq!(fallback.size_horizontal, 30.0);
}

fn assert_standard_geometry(sizes: FiveZoneSizes) {
    // Standard 1440px bar: center is mathematically dead-centered at (1440 - 140) / 2 = 650.
    let std_geom = compute_five_zone_geometry(1440.0, 8.0, 8.0, false, sizes);
    assert_eq!(
        std_geom.left,
        ZoneSpan {
            start: 8.0,
            length: 180.0
        }
    );
    assert_eq!(
        std_geom.center,
        ZoneSpan {
            start: 650.0,
            length: 140.0
        }
    );
    assert_center_neighbors(std_geom);
    assert_eq!(
        std_geom.right,
        ZoneSpan {
            start: 1232.0,
            length: 200.0
        }
    );
}

fn assert_center_neighbors(std_geom: FiveZoneGeometry) {
    assert_eq!(std_geom.center_begin.end(), std_geom.center.start);
    assert_eq!(std_geom.center_end.start, std_geom.center.end());
}

fn assert_top_notch_clearance(notch: &NotchSpec, sizes: FiveZoneSizes) {
    let notch_span = ZoneSpan {
        start: (1440.0 - notch.width) * 0.5,
        length: notch.width,
    };
    let notched = compute_five_zone_geometry_with_notch(
        1440.0,
        BarEdge::Top,
        30.0,
        8.0,
        8.0,
        Some(notch),
        sizes,
    );
    assert_shifted_cluster(notched);
    assert!(
        !notched.center_cluster_span().overlaps(notch_span),
        "shifted center cluster {:?} must not overlap notch {:?}",
        notched.center_cluster_span(),
        notch_span
    );
}

fn assert_shifted_cluster(notched: FiveZoneGeometry) {
    assert_eq!(notched.center_end.end(), notched.right.start - 8.0);
    assert_eq!(notched.center.end(), notched.center_end.start);
    assert_eq!(notched.center_begin.end(), notched.center.start);
}

#[test]
fn five_zone_geometry_centers_standard_bar_and_avoids_top_notch() {
    let sizes = FiveZoneSizes {
        left: 180.0,
        center_begin: 120.0,
        center: 140.0,
        center_end: 40.0,
        right: 200.0,
    };

    assert_standard_geometry(sizes);
    // Notched 1440px top display with 200px centered cutout [620, 820]:
    // center cluster shifts beside right and completely clears the hardware notch!
    let notch = NotchSpec {
        connector: "eDP-1".to_owned(),
        height: 37.0,
        width: 200.0,
        edge: BarEdge::Top,
        notch_floor: Some(38.0),
    };
    assert_top_notch_clearance(&notch, sizes);

    // Same notch does NOT shift a bottom or vertical left bar.
    let bottom_geom = compute_five_zone_geometry_with_notch(
        1440.0,
        BarEdge::Bottom,
        30.0,
        8.0,
        8.0,
        Some(&notch),
        sizes,
    );
    assert_eq!(bottom_geom.center.start, 650.0);

    let vertical_geom = compute_five_zone_geometry_with_notch(
        900.0,
        BarEdge::Left,
        32.0,
        8.0,
        8.0,
        Some(&notch),
        FiveZoneSizes {
            left: 160.0,
            center_begin: 0.0,
            center: 60.0,
            center_end: 0.0,
            right: 120.0,
        },
    );
    assert_eq!(vertical_geom.center.start, 420.0);
    assert_eq!(vertical_geom.right.start, 900.0 - 8.0 - 120.0);
}

fn assert_in_bounds(geom: FiveZoneGeometry, span: f32) {
    for zone in [
        geom.left,
        geom.center_begin,
        geom.center,
        geom.center_end,
        geom.right,
    ] {
        assert_finite_zone(zone);
        assert!(
            zone.start >= 0.0 && zone.start <= span,
            "start {} out of [0.0, {span}] in {zone:?}",
            zone.start
        );
        assert!(zone.length >= 0.0, "length must be non-negative: {zone:?}");
    }
}

fn assert_finite_zone(zone: ZoneSpan) {
    assert!(zone.start.is_finite(), "start must be finite: {zone:?}");
    assert!(zone.length.is_finite(), "length must be finite: {zone:?}");
}

#[test]
fn five_zone_geometry_clamps_degenerate_zero_tiny_negative_and_nan_inputs() {
    let large_sizes = FiveZoneSizes {
        left: 120.0,
        center_begin: 80.0,
        center: 100.0,
        center_end: 60.0,
        right: 150.0,
    };

    for beside_right in [false, true] {
        // bar_span = 0.0 with positive margin and sizes
        let zero = compute_five_zone_geometry(0.0, 12.0, 8.0, beside_right, large_sizes);
        assert_in_bounds(zero, 0.0);
        assert_eq!(zero.left.start, 0.0);
        assert_eq!(zero.right.start, 0.0);
        assert_eq!(zero.center.start, 0.0);

        // Tiny output where edge_margin alone exceeds bar_span
        let tiny = compute_five_zone_geometry(10.0, 24.0, 8.0, beside_right, large_sizes);
        assert_in_bounds(tiny, 10.0);
        assert_eq!(tiny.left.start, 5.0);
        assert_eq!(tiny.right.start, 5.0);

        // Negative sizes, negative margin, negative gap
        let neg_sizes = FiveZoneSizes {
            left: -10.0,
            center_begin: -20.0,
            center: -30.0,
            center_end: -40.0,
            right: -50.0,
        };
        let neg = compute_five_zone_geometry(-100.0, -8.0, -4.0, beside_right, neg_sizes);
        assert_in_bounds(neg, 0.0);
        assert_eq!(neg.left.length, 0.0);
        assert_eq!(neg.center.length, 0.0);
        assert_eq!(neg.right.length, 0.0);

        // NaN and infinite inputs
        let nan_sizes = FiveZoneSizes {
            left: f32::NAN,
            center_begin: f32::INFINITY,
            center: f32::NEG_INFINITY,
            center_end: f32::NAN,
            right: f32::NAN,
        };
        let nan_zero =
            compute_five_zone_geometry(f32::NAN, f32::NAN, f32::INFINITY, beside_right, nan_sizes);
        assert_in_bounds(nan_zero, 0.0);

        let nan_on_span =
            compute_five_zone_geometry(400.0, f32::NAN, f32::NAN, beside_right, nan_sizes);
        assert_in_bounds(nan_on_span, 400.0);
    }
}

use std::collections::HashMap;

struct LayoutState {
    edge: BarEdge,
    notched: bool,
    rects: HashMap<String, [f32; 4]>,
}

fn item(key: &'static str, width: f32) -> El {
    el().key(key)
        .w(width)
        .h(20.0)
        .on_layout(move |s: &mut LayoutState, r| {
            s.rects.insert(key.to_owned(), r);
        })
}

fn layout_view(state: &LayoutState, _cx: &mut Cx<LayoutState>) -> El {
    let look = KylverLook::default();
    let notch = state.notched.then(|| NotchSpec {
        connector: "eDP-1".to_owned(),
        height: 37.0,
        width: 200.0,
        edge: BarEdge::Top,
        notch_floor: None,
    });
    let opts = FiveZoneBarOptions {
        key: "test-bar",
        edge: state.edge,
        ..FiveZoneBarOptions::default()
    }
    .with_notch(notch.as_ref());

    let slots = FiveZoneSlots {
        left: vec![item("item-left", 80.0)],
        center_begin: vec![item("item-cb", 40.0)],
        center: vec![item("item-center", 60.0)],
        center_end: Vec::new(),
        right: vec![item("item-right", 90.0)],
    };
    compose_five_zone_bar(opts, slots, &look).on_layout(|s: &mut LayoutState, r| {
        s.rects.insert("test-bar".to_owned(), r);
    })
}

fn render_layout(edge: BarEdge, notched: bool, size: (f32, f32)) -> Runtime<LayoutState> {
    let mut rt = Runtime::new(
        LayoutState {
            edge,
            notched,
            rects: HashMap::new(),
        },
        layout_view,
        size,
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

#[test]
fn compose_five_zone_bar_lays_out_horizontal_notched_and_vertical_bars_in_rune() {
    // Standard horizontal top bar: center item dead-centered around x = 500 on 1000px bar.
    let rt_std = render_layout(BarEdge::Top, false, (1000.0, 30.0));
    let center_rect = *rt_std
        .state
        .rects
        .get("item-center")
        .expect("center item laid out");
    let center_mid = center_rect[0] + center_rect[2] * 0.5;
    assert!(
        (center_mid - 500.0).abs() <= 1.5,
        "expected centered mid ~500, got {center_mid}"
    );

    // Notched horizontal top bar: height rises to 37px and center shifts right of 600px notch end.
    let rt_notch = render_layout(BarEdge::Top, true, (1000.0, 37.0));
    let bar_rect = *rt_notch
        .state
        .rects
        .get("test-bar")
        .expect("bar root laid out");
    assert_eq!(bar_rect[3], 37.0);
    let shifted_center = *rt_notch
        .state
        .rects
        .get("item-center")
        .expect("shifted center item laid out");
    let right_rect = *rt_notch
        .state
        .rects
        .get("item-right")
        .expect("right item laid out");
    assert!(
        shifted_center[0] > 650.0 && shifted_center[0] + shifted_center[2] <= right_rect[0],
        "expected shifted center {:?} beside right {:?}",
        shifted_center,
        right_rect
    );

    // Vertical left bar: center item dead-centered vertically around y = 400 on 800px bar.
    let rt_vert = render_layout(BarEdge::Left, false, (32.0, 800.0));
    let vert_bar = *rt_vert
        .state
        .rects
        .get("test-bar")
        .expect("vertical bar laid out");
    assert_eq!(vert_bar[2], 32.0);
    let vert_center = *rt_vert
        .state
        .rects
        .get("item-center")
        .expect("vertical center laid out");
    let vert_mid = vert_center[1] + vert_center[3] * 0.5;
    assert!(
        (vert_mid - 400.0).abs() <= 1.5,
        "expected vertical centered mid ~400, got {vert_mid}"
    );
}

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
            left: vec![
                el().key("left")
                    .w(200.0)
                    .h(20.0)
                    .on_layout(|s: &mut NarrowState, r| {
                        s.rects.insert("left".to_owned(), r);
                    }),
            ],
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
            right: vec![
                el().key("right")
                    .w(600.0)
                    .h(20.0)
                    .on_layout(|s: &mut NarrowState, r| {
                        s.rects.insert("right".to_owned(), r);
                    }),
            ],
        };
    compose_five_zone_bar(opts, slots, &look)
}

fn assert_leading_items_fit(left: [f32; 4], cb: [f32; 4], center: [f32; 4]) {
    assert!(
        cb[0] + cb[2] <= center[0] + 0.5,
        "shrunk center_begin {:?} must not overlap center {:?}",
        cb,
        center
    );
    assert!(
        left[0] + left[2] <= cb[0] + 0.5,
        "left {:?} must not overlap center_begin {:?}",
        left,
        cb
    );
}

#[test]
fn compose_five_zone_bar_preserves_right_zone_inside_narrow_bar() {
    let mut rt = Runtime::new(
        NarrowState {
            rects: HashMap::new(),
        },
        narrow_view,
        (1024.0, 30.0),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let left = *rt.state.rects.get("left").expect("left laid out");
    let cb = *rt.state.rects.get("cb").expect("center_begin laid out");
    let center = *rt.state.rects.get("center").expect("center laid out");
    let right = *rt.state.rects.get("right").expect("right laid out");

    assert!(
        right[0] + right[2] <= 1024.0 - 8.0 + 0.5,
        "right zone {:?} must stay within bar right margin (1016px)",
        right
    );
    assert!(
        center[0] + center[2] <= right[0] + 0.5,
        "center {:?} must not overlap right {:?}",
        center,
        right
    );
    assert_leading_items_fit(left, cb, center);
}

fn assert_background_parsing() {
    for (raw, expected) in [
        ("OPAQUE", Some(BarBackgroundMode::Opaque)),
        ("glassy", Some(BarBackgroundMode::Glassy)),
        ("none", Some(BarBackgroundMode::Transparent)),
        ("transparent", Some(BarBackgroundMode::Transparent)),
        ("invalid", None),
    ] {
        assert_eq!(parse_bar_background_mode(raw), expected);
    }
}

#[test]
fn bar_background_mode_helpers_and_glass_spec_match_modes() {
    assert_background_parsing();
    assert_eq!(
        cycle_bar_background_mode(BarBackgroundMode::Opaque),
        BarBackgroundMode::Glassy
    );
    assert_eq!(
        cycle_bar_background_mode(BarBackgroundMode::Glassy),
        BarBackgroundMode::Transparent
    );
    assert_eq!(
        cycle_bar_background_mode(BarBackgroundMode::Transparent),
        BarBackgroundMode::Opaque
    );

    let look = KylverLook::default();
    let opaque = bar_glass_spec(BarBackgroundMode::Opaque, &look);
    assert_eq!(opaque.blur_px, 0);
    assert_eq!(opaque.opacity_u8, u8::MAX);

    let glassy = bar_glass_spec(BarBackgroundMode::Glassy, &look);
    assert!(glassy.blur_px > 0);
    assert!(glassy.opacity_u8 > 0 && glassy.opacity_u8 < u8::MAX);

    let transparent = bar_glass_spec(BarBackgroundMode::Transparent, &look);
    assert_eq!(transparent.blur_px, 0);
    assert_eq!(transparent.opacity_u8, u8::MAX);
    let transparent_palette = BarChromePalette::from_look(&look, BarBackgroundMode::Transparent);
    assert_eq!(transparent_palette.bg.a, 0.0);
    assert_eq!(transparent_palette.border.a, 0.0);
    assert!((transparent_palette.fg.a - 1.0).abs() < f32::EPSILON);
}

#[test]
fn bar_icon_button_handles_clicks_slots_glyphs_and_active_indicator() {
    struct BtnState {
        clicks: usize,
    }

    fn view(_state: &BtnState, _cx: &mut Cx<BtnState>) -> El {
        let look = KylverLook::default();
        let metrics = BarMetrics::default();
        row()
            .w(200.0)
            .h(30.0)
            .child(bar_icon_button(
                BarIconButtonSpec {
                    key: "lucide-btn",
                    a11y_label: "Launcher",
                    glyph: BarGlyph::Lucide(IconName::KylverLogo),
                    slot: BarSlotKind::Icon,
                    bar_edge: BarEdge::Top,
                    active: true,
                    icon_color: None,
                    accent_color: None,
                    metrics,
                },
                &look,
                |s: &mut BtnState| s.clicks += 1,
            ))
            .child(bar_icon_button(
                BarIconButtonSpec {
                    key: "text-btn",
                    a11y_label: "Workspace",
                    glyph: BarGlyph::Text("3"),
                    slot: BarSlotKind::Status,
                    bar_edge: BarEdge::Top,
                    active: false,
                    icon_color: None,
                    accent_color: None,
                    metrics,
                },
                &look,
                |s: &mut BtnState| s.clicks += 10,
            ))
    }

    let mut rt = Runtime::new(
        BtnState { clicks: 0 },
        view,
        (200.0, 30.0),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    rt.frame(0.0);
    // Click lucide-btn at (15, 15).
    rt.pointer_move(15.0, 15.0);
    rt.pointer_down(15.0, 15.0);
    rt.pointer_up(15.0, 15.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1);

    // Click text-btn at (42, 15).
    rt.pointer_move(42.0, 15.0);
    rt.pointer_down(42.0, 15.0);
    rt.pointer_up(42.0, 15.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 11);
}
