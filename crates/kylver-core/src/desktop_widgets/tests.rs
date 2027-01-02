// SPDX-License-Identifier: MIT

use super::animation::{
    AngleArc, Easing, EvalRequest, Keyframe, LoopDirection, PropertyKey, RetargetConfig,
    RetargetRequest, RetargetedTrack, TrackEvalContext, TrackKind, detect_track_conflicts,
    interpolate_angle_cw_deg,
};
use super::color::{
    Channel, ColorParseError, Opacity, PixelCoord, PremulRgba, Rgba, composite_isolated_group,
    deterministic_dither, linear_to_srgb, parse_hex_color, smoothstep, srgb_to_linear,
};
use super::mesh::{MeshError, MeshGrid, MeshPoint};
use super::mesh_anim::{
    MeshTransitionMode, classify_mesh_transition, find_unsafe_transition_cell,
    interpolate_mesh_grid, sample_mesh_transition,
};
use super::mesh_solve::{RasterOptions, eval_bilinear, inverse_bilinear};
use super::placement::{
    WidgetAnchor, WidgetHitItem, aspect_fit_rect, clamp_widget_rect, compute_widget_origin,
    letterbox_hit_test, pick_topmost_widget, resolve_widget_rect, snap_widget_rect,
    sort_widgets_back_to_front,
};
use crate::Rect;

fn uniform_mesh(rows: usize, cols: usize) -> MeshGrid {
    let mut points = Vec::with_capacity(rows * cols);
    for r in 0..rows {
        let y = r as f32 / (rows - 1) as f32;
        for c in 0..cols {
            let x = c as f32 / (cols - 1) as f32;
            let color = Rgba::from_array([x, y, 1.0 - x, 1.0]);
            points.push(MeshPoint::new(x, y, color));
        }
    }
    MeshGrid::new(rows, cols, points).expect("uniform mesh must be valid")
}

fn tide_mesh(cx: f32, cy: f32) -> MeshGrid {
    let p = |x, y, hex| MeshPoint::new(x, y, parse_hex_color(hex).expect("hex"));
    MeshGrid::new(
        3,
        3,
        vec![
            p(0.0, 0.0, "#73f5dcff"),
            p(cx, 0.0, "#3268e3ff"),
            p(1.0, 0.0, "#9877fd"),
            p(0.0, cy, "#3268e3ff"),
            p(cx, cy, "#73f5dcff"),
            p(1.0, cy, "#9877fd"),
            p(0.0, 1.0, "#9877fdb3"),
            p(cx, 1.0, "#ffae97"),
            p(1.0, 1.0, "#ffae9740"),
        ],
    )
    .expect("tide mesh must be valid")
}

#[test]
fn hex_parsing_and_srgb_round_trip() {
    let rgb = parse_hex_color("#ffae97").expect("6-digit hex");
    assert!((rgb.a - 1.0).abs() < 1e-6);

    let rgba = parse_hex_color("#ffae9740").expect("8-digit hex");
    assert!((rgba.a - (64.0 / 255.0)).abs() < 1e-6);

    assert_eq!(parse_hex_color("ffae97"), Err(ColorParseError::MissingHash));
    assert_eq!(parse_hex_color("#fff"), Err(ColorParseError::InvalidLength));
    assert_eq!(
        parse_hex_color("#gggggg"),
        Err(ColorParseError::InvalidDigit)
    );

    for v in [0.0, 0.02, 0.04045, 0.25, 0.5, 0.75, 1.0] {
        let rt = linear_to_srgb(Channel(srgb_to_linear(Channel(v))));
        assert!((rt - v).abs() < 1e-5, "srgb round-trip failed for {v}");
    }
    assert!((smoothstep(Channel(0.0))).abs() < 1e-6);
    assert!((smoothstep(Channel(0.5)) - 0.5).abs() < 1e-6);
    assert!((smoothstep(Channel(1.0)) - 1.0).abs() < 1e-6);
}

#[test]
fn alpha_8_8_percent_and_50_percent_isolated_group() {
    // Issue #989: #ffae9740 at 35% dial opacity contributes ~8.8% alpha before coverage.
    let corner = parse_hex_color("#ffae9740").expect("valid hex");
    let scaled = corner.to_premul_linear().scale_opacity(Opacity(0.35));
    assert!((scaled.a - (64.0 / 255.0) * 0.35).abs() < 1e-6);
    assert!((scaled.a - 0.087_843).abs() < 1e-3);

    // Zero alpha contributes no color.
    let zero = Rgba::from_array([1.0, 0.5, 0.25, 0.0]).to_premul_linear();
    assert_eq!(zero.r, 0.0);
    assert_eq!(zero.g, 0.0);
    assert_eq!(zero.b, 0.0);

    // Two overlapping opaque shapes at 50% group opacity must composite to 50%, not 75%.
    let red = Rgba::from_array([1.0, 0.0, 0.0, 1.0]).to_premul_linear();
    let blue = Rgba::from_array([0.0, 0.0, 1.0, 1.0]).to_premul_linear();
    let composed = composite_isolated_group(PremulRgba::TRANSPARENT, &[red, blue], Opacity(0.5));
    assert!((composed.a - 0.5).abs() < 1e-6);
    assert!((composed.r).abs() < 1e-6);
    assert!((composed.b - 0.5).abs() < 1e-6);

    // Non-isolated sequential compositing would have yielded 0.75.
    let ungrouped = blue.scale_opacity(Opacity(0.5)).source_over(
        red.scale_opacity(Opacity(0.5))
            .source_over(PremulRgba::TRANSPARENT),
    );
    assert!((ungrouped.a - 0.75).abs() < 1e-6);
}

#[test]
fn mesh_validation_rejects_invalid_topology_and_values() {
    let black = Rgba::from_array([0.0, 0.0, 0.0, 1.0]);
    let mut bad_dim = uniform_mesh(2, 2).points().to_vec();
    bad_dim.truncate(1);
    assert!(matches!(
        MeshGrid::new(1, 2, bad_dim),
        Err(MeshError::InvalidDimensions { .. })
    ));
    assert!(matches!(
        MeshGrid::new(9, 2, vec![]),
        Err(MeshError::InvalidDimensions { .. })
    ));

    // Non-finite coordinate.
    let mut nan_pts = uniform_mesh(3, 3).points().to_vec();
    nan_pts[4].x = f32::NAN;
    assert!(matches!(
        MeshGrid::new(3, 3, nan_pts),
        Err(MeshError::NonFinitePoint { index: 4 })
    ));

    // Out of bounds coordinate.
    let mut oob_pts = uniform_mesh(3, 3).points().to_vec();
    oob_pts[4].y = 1.2;
    assert!(matches!(
        MeshGrid::new(3, 3, oob_pts),
        Err(MeshError::OutOfBoundsPoint { index: 4 })
    ));

    // Moved fixed corner.
    let mut bad_corner = uniform_mesh(2, 2).points().to_vec();
    bad_corner[0] = MeshPoint::new(0.1, 0.0, black);
    assert!(matches!(
        MeshGrid::new(2, 2, bad_corner),
        Err(MeshError::InvalidCorner { index: 0 })
    ));

    // Boundary point moved off its edge.
    let mut off_edge = uniform_mesh(3, 3).points().to_vec();
    off_edge[1].y = 0.05;
    assert!(matches!(
        MeshGrid::new(3, 3, off_edge),
        Err(MeshError::InvalidBoundaryEdge { index: 1 })
    ));

    // Reversed boundary order.
    let mut rev_edge = uniform_mesh(4, 4).points().to_vec();
    rev_edge[1].x = 0.7;
    rev_edge[2].x = 0.3;
    assert!(matches!(
        MeshGrid::new(4, 4, rev_edge),
        Err(MeshError::UnorderedBoundary { index: 2 })
    ));

    // Interior fold (negative cell Jacobian).
    let mut hard_fold = uniform_mesh(4, 4).points().to_vec();
    hard_fold[5].x = 0.9;
    hard_fold[5].y = 0.9;
    assert!(matches!(
        MeshGrid::new(4, 4, hard_fold),
        Err(MeshError::DegenerateCell { .. })
    ));
}

#[test]
fn bilinear_inverse_and_rasterizer_2x2_3x3_8x8() {
    let g2 = uniform_mesh(2, 2);
    let g3 = tide_mesh(0.68, 0.50);
    let g8 = uniform_mesh(8, 8);

    // Inverse bilinear exercises curved (g != 0) and nearly-affine Citardauq branches (k1 > 0 and k1 < 0).
    let black = Rgba::from_array([0.0, 0.0, 0.0, 1.0]);
    let make_cell =
        |a: (f32, f32), b: (f32, f32), c: (f32, f32), d: (f32, f32)| super::mesh::MeshCell {
            p00: MeshPoint::new(a.0, a.1, black),
            p10: MeshPoint::new(b.0, b.1, black),
            p01: MeshPoint::new(c.0, c.1, black),
            p11: MeshPoint::new(d.0, d.1, black),
        };
    let curved = make_cell((0.0, 0.0), (0.68, 0.0), (0.0, 0.50), (0.62, 0.44));
    let near_pos = make_cell((0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0 - 1e-4, 1.0 + 1e-4));
    let near_neg = make_cell((0.0, 0.0), (0.0, 1.0), (1.0, 0.0), (1.0 + 1e-4, 1.0 - 1e-4));
    for cell in [curved, near_pos, near_neg] {
        let (px, py) = eval_bilinear(cell.corners_f64(), 0.37, 0.61);
        let (u, v) = inverse_bilinear(cell, px, py).expect("inverse must succeed");
        assert!((u - 0.37).abs() < 1e-5);
        assert!((v - 0.61).abs() < 1e-5);
    }

    // Rasterize 2x2, 3x3, and 8x8 cleanly.
    for grid in [&g2, &g3, &g8] {
        let opts = RasterOptions {
            width: 32,
            height: 32,
            opacity: 1.0,
            dither: false,
        };
        let buf = grid.rasterize_rgba8(opts).expect("rasterize");
        assert_eq!(buf.len(), 32 * 32 * 4);
    }

    // Dither is deterministic in widget space.
    let p = PixelCoord::new(12, 34);
    assert_eq!(deterministic_dither(p), deterministic_dither(p));

    // Reject oversized raster dimensions (> 512).
    assert!(matches!(
        g2.rasterize_rgba8(RasterOptions::new(513, 16)),
        Err(MeshError::InvalidRasterOptions)
    ));
}

#[test]
fn quadratic_jacobian_safety_and_crossfade_fallback() {
    let from = tide_mesh(0.68, 0.50);
    let to = tide_mesh(0.50, 0.50);
    assert_eq!(find_unsafe_transition_cell(&from, &to), None);
    assert_eq!(
        classify_mesh_transition(&from, &to, true),
        MeshTransitionMode::Interpolate
    );
    let mid = interpolate_mesh_grid(&from, &to, 0.5).expect("safe midpoint");
    assert!((mid.point(1, 1).x - 0.59).abs() < 1e-5);

    // Endpoints t=0 and t=1 are both valid, while t=0.5 folds cell (0,0) corner (1,1) to det=-0.13.
    let c = Rgba::from_array([0.4, 0.6, 0.9, 1.0]);
    let make_edge_swap = |u_top: f32, v_left: f32| {
        MeshGrid::new(
            3,
            3,
            vec![
                MeshPoint::new(0.0, 0.0, c),
                MeshPoint::new(u_top, 0.0, c),
                MeshPoint::new(1.0, 0.0, c),
                MeshPoint::new(0.0, v_left, c),
                MeshPoint::new(0.12, 0.12, c),
                MeshPoint::new(1.0, 0.5, c),
                MeshPoint::new(0.0, 1.0, c),
                MeshPoint::new(0.5, 1.0, c),
                MeshPoint::new(1.0, 1.0, c),
            ],
        )
        .expect("endpoint mesh must be valid")
    };
    let ga = make_edge_swap(0.1, 0.9);
    let gb = make_edge_swap(0.9, 0.1);
    assert_eq!(find_unsafe_transition_cell(&ga, &gb), Some((0, 0)));
    assert_eq!(
        classify_mesh_transition(&ga, &gb, true),
        MeshTransitionMode::Crossfade
    );
    assert_eq!(
        classify_mesh_transition(&ga, &gb, false),
        MeshTransitionMode::Snap
    );
    assert!(matches!(
        interpolate_mesh_grid(&ga, &gb, 0.5),
        Err(MeshError::UnsafeTransition { row: 0, col: 0 })
    ));

    // Topology mismatch falls back to crossfade/snap.
    let g2 = uniform_mesh(2, 2);
    assert_eq!(
        classify_mesh_transition(&ga, &g2, true),
        MeshTransitionMode::Crossfade
    );
    let faded = sample_mesh_transition(&ga, &g2, (0.5, MeshTransitionMode::Crossfade), (0.5, 0.5))
        .expect("crossfade sample");
    assert!((faded.a - 1.0).abs() < 1e-5);
}

#[test]
fn angle_wraparound_retargeting_and_reduced_motion() {
    assert!(
        (interpolate_angle_cw_deg(AngleArc::new(359.0, 0.0), Channel(0.5)) - 359.5).abs() < 1e-4
    );
    assert!((interpolate_angle_cw_deg(AngleArc::new(359.0, 0.0), Channel(1.0)) - 0.0).abs() < 1e-4);
    assert!(
        (interpolate_angle_cw_deg(AngleArc::new(350.0, 10.0), Channel(0.5)) - 0.0).abs() < 1e-4
    );

    // Geometry easing is strictly bounded to [0, 1] even for underdamped springs.
    let spring = Easing::Spring {
        stiffness: 300.0,
        damping: 8.0,
    };
    for i in 0..=20 {
        let g = spring.sample_geometry(Channel(i as f32 / 20.0));
        assert!((0.0..=1.0).contains(&g));
    }

    // Critically damped spring just below zeta=1.0 must remain finite and monotonic.
    let crit = Easing::Spring {
        stiffness: 100.0,
        damping: 19.999,
    };
    let crit_mid = crit.sample_visual(Channel(0.25));
    assert!(crit_mid.is_finite() && (0.0..=1.0).contains(&crit_mid));

    // Issue #989 Tide clock retargeting timeline:
    // t=3500ms: toggle calm=true -> target 0.35 over 900ms (deadline 4400ms).
    // t=4000ms: text tick changes clock, opacity target stays 0.35 -> deadline MUST remain 4400ms.
    let mut opacity = RetargetedTrack::settled(1.0, 0);
    let cfg = RetargetConfig {
        duration_ms: 900,
        easing: Easing::Linear,
        reduced_motion: false,
    };
    assert!(opacity.retarget(RetargetRequest {
        new_target: 0.35,
        now_ms: 3500,
        cfg,
    }));
    assert_eq!(opacity.deadline_ms(), 4400);
    assert!(!opacity.retarget(RetargetRequest {
        new_target: 0.35,
        now_ms: 4000,
        cfg,
    }));
    assert_eq!(opacity.deadline_ms(), 4400);
    let end_sample = opacity.sample(TrackEvalContext {
        now_ms: 4400,
        reduced_motion: false,
        clock_discontinuity: false,
    });
    assert!((end_sample.value - 0.35).abs() < 1e-6);
    assert!(end_sample.completed);
}

#[test]
fn reduced_motion_freezes_loops_and_detects_conflicts() {
    // Reduced motion snaps finite tracks and freezes decorative loops at rest frame.
    let loop_track = TrackKind::Loop {
        keyframes: vec![
            Keyframe {
                offset: 0.0,
                value: 0.45,
            },
            Keyframe {
                offset: 0.5,
                value: 0.85,
            },
            Keyframe {
                offset: 1.0,
                value: 0.45,
            },
        ],
        period_ms: 4000,
        direction: LoopDirection::Forward,
        rest: 0.65,
    };
    let frozen = loop_track.evaluate(EvalRequest {
        start_ms: 0,
        ctx: TrackEvalContext {
            now_ms: 2000,
            reduced_motion: true,
            clock_discontinuity: false,
        },
    });
    assert!((frozen.value - 0.65).abs() < 1e-6);
    assert!(!frozen.active);

    // Single-writer conflict detection.
    let keys_ok = vec![
        PropertyKey::new("sea", "opacity"),
        PropertyKey::new("sea", "fill.points"),
    ];
    assert!(detect_track_conflicts(&keys_ok).is_ok());
    let keys_dup = vec![
        PropertyKey::new("sea", "opacity"),
        PropertyKey::new("sea", "opacity"),
    ];
    assert!(detect_track_conflicts(&keys_dup).is_err());
}

#[test]
fn placement_anchors_clamping_letterbox_sorting_and_snapping() {
    let usable = Rect::new(0.0, 32.0, 1920.0, 1048.0);
    let origin = compute_widget_origin(usable, (320.0, 320.0), WidgetAnchor::TopLeft, (96.0, 90.0));
    assert_eq!(origin, (96.0, 122.0));

    let center = compute_widget_origin(usable, (320.0, 200.0), WidgetAnchor::Center, (0.0, 0.0));
    assert_eq!(center, (800.0, 456.0));

    // Clamp keeps widget inside usable rect.
    let clamped = clamp_widget_rect(usable, Rect::new(1800.0, -20.0, 320.0, 320.0));
    assert_eq!(clamped, Rect::new(1600.0, 32.0, 320.0, 320.0));
    let resolved = resolve_widget_rect(
        usable,
        (320.0, 320.0),
        WidgetAnchor::BottomRight,
        (50.0, 50.0),
    );
    assert_eq!(resolved, Rect::new(1600.0, 760.0, 320.0, 320.0));

    // Uniform aspect fit & letterbox hit exclusion.
    let fit = aspect_fit_rect(Rect::new(0.0, 0.0, 400.0, 200.0), 100.0, 100.0).expect("fit");
    assert_eq!(fit, Rect::new(100.0, 0.0, 200.0, 200.0));
    assert_eq!(
        letterbox_hit_test(
            Rect::new(0.0, 0.0, 400.0, 200.0),
            (100.0, 100.0),
            (50.0, 100.0)
        ),
        None
    );
    assert_eq!(
        letterbox_hit_test(
            Rect::new(0.0, 0.0, 400.0, 200.0),
            (100.0, 100.0),
            (200.0, 100.0)
        ),
        Some((50.0, 50.0))
    );

    // Back-to-front (z, id) sort & reverse hit-test pick.
    assert_sorting_and_picking();

    // 8 px snap to usable edge and bypass when Alt held.
    let snapped = snap_widget_rect(Rect::new(6.0, 38.0, 200.0, 200.0), usable, &[], false);
    assert_eq!((snapped.x, snapped.y), (0.0, 32.0));
    assert_eq!(snapped.guides.len(), 2);

    let bypassed = snap_widget_rect(Rect::new(6.0, 38.0, 200.0, 200.0), usable, &[], true);
    assert_eq!((bypassed.x, bypassed.y), (6.0, 38.0));
    assert!(bypassed.guides.is_empty());
}

fn assert_sorting_and_picking() {
    let mut items = vec![
        WidgetHitItem {
            id: "b".into(),
            z: 10,
            rect: Rect::new(0.0, 0.0, 100.0, 100.0),
            interactive: true,
            visible: true,
        },
        WidgetHitItem {
            id: "a".into(),
            z: 10,
            rect: Rect::new(0.0, 0.0, 100.0, 100.0),
            interactive: true,
            visible: true,
        },
        WidgetHitItem {
            id: "top-hidden".into(),
            z: 20,
            rect: Rect::new(0.0, 0.0, 100.0, 100.0),
            interactive: true,
            visible: false,
        },
    ];
    sort_widgets_back_to_front(&mut items);
    assert_eq!(items[0].id, "a");
    assert_eq!(items[1].id, "b");
    assert_eq!(
        pick_topmost_widget(&items, 50.0, 50.0).map(|w| w.id.as_str()),
        Some("b")
    );
}
