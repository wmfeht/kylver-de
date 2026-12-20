// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn resolve_target_region_clamps_and_enforces_even_dimensions_for_video() {
    let out = CoreSize::new(1920, 1080);
    let (rect, win) = resolve_target_region(
        CaptureTarget::Region {
            x: 100,
            y: 50,
            width: 301,
            height: 205,
        },
        out,
        &[],
        true,
    )
    .expect("region should resolve");
    assert_eq!(rect, [100, 50, 300, 204]);
    assert!(win.is_none());
}

#[test]
fn resolve_target_region_uses_window_geometry() {
    let out = CoreSize::new(1920, 1080);
    let windows = vec![WindowSummary {
        id: 42,
        app_id: "foot".to_owned(),
        title: "Terminal".to_owned(),
        workspace_id: 1,
        focused: true,
        floating: false,
        fullscreen: false,
        maximized: false,
        urgent: false,
        geometry: [12, 48, 940, 1020],
        ..WindowSummary::default()
    }];
    let (rect, win) = resolve_target_region(CaptureTarget::Window { id: 42 }, out, &windows, false)
        .expect("window should resolve");
    assert_eq!(rect, [12, 48, 940, 1020]);
    assert_eq!(win, Some(WindowId(42)));

    // Stashed windows must be rejected so capture never crops stale pre-stash coordinates.
    let stashed_windows = vec![WindowSummary {
        id: 99,
        app_id: "firefox".to_owned(),
        title: "Stashed".to_owned(),
        workspace_id: 2,
        geometry: [12, 48, 940, 1020],
        stashed: true,
        suspend_state: "process_frozen".to_owned(),
        ..WindowSummary::default()
    }];
    let err = resolve_target_region(
        CaptureTarget::Window { id: 99 },
        out,
        &stashed_windows,
        false,
    )
    .expect_err("stashed window must be rejected by resolve_target_region");
    assert!(
        err.contains("stashed"),
        "expected stashed rejection error, got: {err}"
    );
}

fn assert_valid_crop(rect: [i32; 4], out: CoreSize) {
    let crop = CaptureCropRect::new(
        u32::try_from(rect[0]).expect("x must be non-negative"),
        u32::try_from(rect[1]).expect("y must be non-negative"),
        u32::try_from(rect[2]).expect("width must be positive"),
        u32::try_from(rect[3]).expect("height must be positive"),
    );
    let src_size = (
        u32::try_from(out.width).expect("output width must be positive"),
        u32::try_from(out.height).expect("output height must be positive"),
    );
    crop.validate(src_size)
        .expect("resolved region must pass CaptureCropRect::validate");
}

fn window_with_geometry(id: u64, geometry: [i32; 4]) -> WindowSummary {
    WindowSummary {
        id,
        app_id: "foot".to_owned(),
        title: "Terminal".to_owned(),
        workspace_id: 1,
        focused: true,
        floating: false,
        fullscreen: false,
        maximized: false,
        urgent: false,
        geometry,
        ..WindowSummary::default()
    }
}

#[test]
fn resolve_target_region_handles_1x1_and_small_outputs() {
    let one_by_one = CoreSize::new(1, 1);
    let (rect, win) = resolve_target_region(CaptureTarget::FullScreen, one_by_one, &[], false)
        .expect("1x1 fullscreen screenshot should resolve");
    assert_eq!(rect, [0, 0, 1, 1]);
    assert!(win.is_none());
    assert_valid_crop(rect, one_by_one);

    // Even-dimension video capture requires at least 2x2 output bounds.
    for small in [
        CoreSize::new(1, 1),
        CoreSize::new(1, 100),
        CoreSize::new(100, 1),
    ] {
        let err = resolve_target_region(CaptureTarget::FullScreen, small, &[], true)
            .expect_err("sub-2x2 output must fail when even_dimensions is true");
        assert!(err.contains("2x2"), "unexpected error: {err}");
    }
}

#[test]
fn resolve_target_region_rejects_non_positive_outputs() {
    for invalid in [
        CoreSize::new(0, 0),
        CoreSize::new(0, 1080),
        CoreSize::new(1920, 0),
        CoreSize::new(-10, 1080),
        CoreSize::new(1920, -10),
        CoreSize::new(i32::MIN, i32::MIN),
    ] {
        for even_dimensions in [false, true] {
            assert!(
                resolve_target_region(CaptureTarget::FullScreen, invalid, &[], even_dimensions,)
                    .is_err(),
                "non-positive output {invalid:?} (even={even_dimensions}) must fail"
            );
        }
    }
}

#[test]
fn resolve_target_region_rejects_disjoint_and_touching_regions() {
    let out = CoreSize::new(1920, 1080);
    let disjoint_regions = [
        // Completely off-screen in every direction
        (-500, 100, 100, 100),
        (5000, 100, 100, 100),
        (100, -500, 100, 100),
        (100, 5000, 100, 100),
        (-500, -500, 100, 100),
        (5000, 5000, 100, 100),
        // Touching output edges with zero overlap
        (-100, 0, 100, 100),
        (0, -100, 100, 100),
        (1920, 0, 100, 100),
        (0, 1080, 100, 100),
        // Large u32 width that still terminates right at x = 0
        (i32::MIN, 0, 0x8000_0000, 100),
        // Positive overflow beyond i32::MAX while starting past out_w
        (i32::MAX - 10, 0, u32::MAX, 100),
    ];

    for (x, y, width, height) in disjoint_regions {
        for even_dimensions in [false, true] {
            let res = resolve_target_region(
                CaptureTarget::Region {
                    x,
                    y,
                    width,
                    height,
                },
                out,
                &[],
                even_dimensions,
            );
            assert!(
                res.is_err(),
                "disjoint region ({x}, {y}, {width}, {height}) (even={even_dimensions}) must fail, got {res:?}"
            );
        }
    }
}

#[test]
fn resolve_target_region_rejects_offscreen_windows_and_clips_partial_windows() {
    let out = CoreSize::new(1920, 1080);
    let offscreen_geometries = [
        [-400, 100, 300, 200],
        [2000, 100, 300, 200],
        [100, -400, 300, 200],
        [100, 1200, 300, 200],
        [-300, 0, 300, 200],
        [1920, 0, 300, 200],
    ];
    for (idx, geom) in offscreen_geometries.into_iter().enumerate() {
        let id = u64::try_from(idx + 1).expect("index fits in u64");
        let windows = vec![window_with_geometry(id, geom)];
        for even_dimensions in [false, true] {
            let res =
                resolve_target_region(CaptureTarget::Window { id }, out, &windows, even_dimensions);
            assert!(
                res.is_err(),
                "off-screen window {geom:?} (even={even_dimensions}) must fail, got {res:?}"
            );
        }
    }

    // Partially overlapping window clips to its visible intersection.
    let windows = vec![window_with_geometry(7, [-100, 50, 300, 200])];
    let (rect, win) = resolve_target_region(CaptureTarget::Window { id: 7 }, out, &windows, false)
        .expect("partially visible window should resolve");
    assert_eq!(rect, [0, 50, 200, 200]);
    assert_eq!(win, Some(WindowId(7)));
    assert_valid_crop(rect, out);
}

#[test]
fn resolve_target_region_handles_u32_max_spans_without_truncation() {
    let out = CoreSize::new(1920, 1080);
    for even_dimensions in [false, true] {
        let (rect, win) = resolve_target_region(
            CaptureTarget::Region {
                x: -100,
                y: -50,
                width: u32::MAX,
                height: u32::MAX,
            },
            out,
            &[],
            even_dimensions,
        )
        .expect("negative origin with u32::MAX span should cover full output");
        assert_eq!(rect, [0, 0, 1920, 1080]);
        assert!(win.is_none());
        assert_valid_crop(rect, out);
    }

    let (rect_min, _) = resolve_target_region(
        CaptureTarget::Region {
            x: i32::MIN,
            y: i32::MIN,
            width: u32::MAX,
            height: u32::MAX,
        },
        out,
        &[],
        false,
    )
    .expect("i32::MIN origin with u32::MAX span should cover full output");
    assert_eq!(rect_min, [0, 0, 1920, 1080]);
    assert_valid_crop(rect_min, out);

    let (rect_pos, _) = resolve_target_region(
        CaptureTarget::Region {
            x: 10,
            y: 20,
            width: u32::MAX,
            height: u32::MAX,
        },
        out,
        &[],
        false,
    )
    .expect("positive origin with u32::MAX span should clamp to output edge");
    assert_eq!(rect_pos, [10, 20, 1910, 1060]);
    assert_valid_crop(rect_pos, out);
}

#[test]
fn resolve_target_region_even_dimensions_near_edges_stays_in_bounds() {
    let out = CoreSize::new(1920, 1080);
    // 1px overlap at bottom-right corner shifts left/up by 1 to produce an in-bounds 2x2 rect.
    let (corner, _) = resolve_target_region(
        CaptureTarget::Region {
            x: 1919,
            y: 1079,
            width: 100,
            height: 100,
        },
        out,
        &[],
        true,
    )
    .expect("1px corner overlap should adjust to in-bounds 2x2");
    assert_eq!(corner, [1918, 1078, 2, 2]);
    assert_valid_crop(corner, out);

    // Odd region near bottom-right corner rounds down to even dimensions without shifting past edge.
    let (near_edge, _) = resolve_target_region(
        CaptureTarget::Region {
            x: 1917,
            y: 1077,
            width: 3,
            height: 3,
        },
        out,
        &[],
        true,
    )
    .expect("3x3 region at edge should round down to 2x2");
    assert_eq!(near_edge, [1917, 1077, 2, 2]);
    assert_valid_crop(near_edge, out);

    // 1px overlap at top-left corner expands to [0, 0, 2, 2].
    let (top_left, _) = resolve_target_region(
        CaptureTarget::Region {
            x: -5,
            y: -5,
            width: 6,
            height: 6,
        },
        out,
        &[],
        true,
    )
    .expect("1px top-left overlap should adjust to [0, 0, 2, 2]");
    assert_eq!(top_left, [0, 0, 2, 2]);
    assert_valid_crop(top_left, out);

    assert_odd_output_crops();
}

fn assert_odd_output_crops() {
    // Odd 3x3 output with FullScreen and corner 1x1 region.
    let odd_out = CoreSize::new(3, 3);
    let (odd_full_even, _) = resolve_target_region(CaptureTarget::FullScreen, odd_out, &[], true)
        .expect("3x3 fullscreen with even_dimensions should resolve to 2x2");
    assert_eq!(odd_full_even, [0, 0, 2, 2]);
    assert_valid_crop(odd_full_even, odd_out);

    let (odd_full_raw, _) = resolve_target_region(CaptureTarget::FullScreen, odd_out, &[], false)
        .expect("3x3 fullscreen without even_dimensions should resolve to 3x3");
    assert_eq!(odd_full_raw, [0, 0, 3, 3]);
    assert_valid_crop(odd_full_raw, odd_out);

    let (odd_corner, _) = resolve_target_region(
        CaptureTarget::Region {
            x: 2,
            y: 2,
            width: 1,
            height: 1,
        },
        odd_out,
        &[],
        true,
    )
    .expect("1x1 corner on 3x3 output with even_dimensions should shift to [1, 1, 2, 2]");
    assert_eq!(odd_corner, [1, 1, 2, 2]);
    assert_valid_crop(odd_corner, odd_out);
}

#[test]
fn even_physical_crop_rounds_and_clamps_to_output() {
    let crop = region::even_physical_crop(CaptureCropRect::new(201, 101, 301, 205), (3840, 2160))
        .expect("even crop");
    assert_eq!(
        (crop.x, crop.y, crop.width, crop.height),
        (201, 101, 300, 204)
    );

    let corner = region::even_physical_crop(CaptureCropRect::new(1919, 1079, 1, 1), (1920, 1080))
        .expect("1px corner shifts inside output");
    assert_eq!(
        (corner.x, corner.y, corner.width, corner.height),
        (1918, 1078, 2, 2)
    );

    assert!(region::even_physical_crop(CaptureCropRect::new(0, 0, 1, 1), (1, 100)).is_err());
    assert!(region::even_physical_crop(CaptureCropRect::new(0, 0, 1, 1), (100, 1)).is_err());
}

#[test]
fn fit_fixed_size_crop_tracks_position_and_rejects_smaller_output() {
    let moved =
        region::fit_fixed_size_crop(CaptureCropRect::new(300, 200, 80, 60), 160, 120, (480, 320))
            .expect("crop fits");
    assert_eq!(
        (moved.x, moved.y, moved.width, moved.height),
        (300, 200, 160, 120)
    );

    let clamped =
        region::fit_fixed_size_crop(CaptureCropRect::new(420, 280, 60, 40), 160, 120, (480, 320))
            .expect("crop clamps to output edge");
    assert_eq!(
        (clamped.x, clamped.y, clamped.width, clamped.height),
        (320, 200, 160, 120)
    );

    assert!(
        region::fit_fixed_size_crop(CaptureCropRect::new(0, 0, 160, 120), 160, 120, (158, 120))
            .is_none()
    );
}
