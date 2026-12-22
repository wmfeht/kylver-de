// SPDX-License-Identifier: MIT

use super::*;

// ============================================================================
// Suite 1: Direct Scanout + Multi-Plane Evaluator (Pure CPU)
// ============================================================================

pub(super) fn bench_suite_1_direct_scanout(rows: &mut Vec<BenchRow>) {
    let linear_xrgb = ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR);
    let linear_argb = ScanoutFormatModifier::new(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR);
    let linear_abgr = ScanoutFormatModifier::new(DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR);
    let linear_ar30 = ScanoutFormatModifier::new(DRM_FORMAT_ARGB2101010, DRM_FORMAT_MOD_LINEAR);

    let caps_4k = output_caps(linear_xrgb, linear_argb, linear_abgr);
    let candidates = [fullscreen_candidate()];
    let no_blockers: [OverlayBlocker; 0] = [];

    // 1a. Primary direct scanout (4K fullscreen opaque, 0 blockers).
    let verify = evaluate_direct_scanout(&caps_4k, &candidates, &no_blockers);
    assert!(
        verify.is_direct_scanout(),
        "expected DirectScanout for 4K fullscreen opaque candidate, got {verify:?}"
    );

    let samples_1a = measure_samples(WARMUP_ITERS, MEASURED_ITERS, MICRO_BATCH, || {
        let decision = evaluate_direct_scanout(
            black_box(&caps_4k),
            black_box(&candidates),
            black_box(&no_blockers),
        );
        black_box(decision);
    });
    rows.push(BenchRow::from_samples(
        ("1a", "evaluate_direct_scanout (4K fullscreen, 0 blockers)"),
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}×{MICRO_BATCH}"),
        samples_1a,
        "decision=DirectScanout, 0 GPU passes",
    ));

    // 1b. Multi-plane scanout (4K fullscreen + 2 promotable overlays across 4 heterogeneous planes).
    let overlay_planes = overlay_planes(linear_xrgb, linear_ar30, linear_argb, linear_abgr);
    let (blockers, promotable) = overlays(linear_argb, linear_abgr);
    let verify_mp = evaluate_multi_plane_scanout(
        &caps_4k,
        &overlay_planes,
        &candidates,
        &blockers,
        &promotable,
    );
    assert!(
        verify_mp.is_multi_plane(),
        "expected multi-plane DirectScanout promotion, got {verify_mp:?}"
    );

    let samples_1b = measure_samples(WARMUP_ITERS, MEASURED_ITERS, MICRO_BATCH, || {
        let decision = evaluate_multi_plane_scanout(
            black_box(&caps_4k),
            black_box(&overlay_planes),
            black_box(&candidates),
            black_box(&blockers),
            black_box(&promotable),
        );
        black_box(decision);
    });
    rows.push(BenchRow::from_samples(
        (
            "1b",
            "evaluate_multi_plane_scanout (4K + 2 overlays / 4 planes)",
        ),
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}×{MICRO_BATCH}"),
        samples_1b,
        "decision=MultiPlane(2 promoted), 0 GPU passes",
    ));
}

fn output_caps(
    linear_xrgb: ScanoutFormatModifier,
    linear_argb: ScanoutFormatModifier,
    linear_abgr: ScanoutFormatModifier,
) -> OutputScanoutCaps {
    OutputScanoutCaps {
        output_size: Size::new(3840, 2160),
        scale: 1.0,
        transform: OutputTransform::Normal,
        primary_plane_formats: vec![linear_xrgb, linear_argb, linear_abgr],
        supports_explicit_sync: true,
        has_hardware_cursor: true,
        has_ctm_color_override: false,
        supports_async_flip: false,
        tearing_policy: kylver_gpu::TearingPolicy::Off,
        hdr_enabled: false,
        output_transfer: kylver_gpu::ScanoutTransfer::Sdr,
        output_primaries: kylver_gpu::ScanoutPrimaries::Rec709,
        has_output_hdr_shader_override: false,
    }
}

fn fullscreen_candidate() -> ScanoutCandidateSurface {
    ScanoutCandidateSurface {
        window_id: WindowId(1),
        buffer_id: 101,
        rect: Rect::new(0.0, 0.0, 3840.0, 2160.0),
        scale: 1.0,
        rotation: 0.0,
        has_non_uniform_or_3d_transform: false,
        opacity: 1.0,
        is_opaque: true,
        fourcc: DRM_FORMAT_XRGB8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        buffer_transform: OutputTransform::Normal,
        has_ssd: false,
        has_subsurfaces_or_popups: false,
        has_active_animation_or_crossfade: false,
        requires_explicit_sync: true,
        wants_async_flip: false,
        surface_transfer: kylver_gpu::ScanoutTransfer::Sdr,
        surface_primaries: kylver_gpu::ScanoutPrimaries::Rec709,
        surface_range_limited: false,
        has_window_hdr_override: false,
    }
}

fn overlay_planes(
    linear_xrgb: ScanoutFormatModifier,
    linear_ar30: ScanoutFormatModifier,
    linear_argb: ScanoutFormatModifier,
    linear_abgr: ScanoutFormatModifier,
) -> [OverlayPlaneCaps; 4] {
    [
        OverlayPlaneCaps {
            plane_index: 0,
            formats: vec![linear_xrgb],
            supports_alpha: false,
        },
        OverlayPlaneCaps {
            plane_index: 1,
            formats: vec![linear_ar30],
            supports_alpha: true,
        },
        OverlayPlaneCaps {
            plane_index: 2,
            formats: vec![linear_argb],
            supports_alpha: true,
        },
        OverlayPlaneCaps {
            plane_index: 3,
            formats: vec![linear_argb, linear_abgr],
            supports_alpha: true,
        },
    ]
}

fn overlays(
    linear_argb: ScanoutFormatModifier,
    linear_abgr: ScanoutFormatModifier,
) -> ([OverlayBlocker; 2], [OverlayPromotionCandidate; 2]) {
    let hud_rect = Rect::new(1720.0, 1940.0, 400.0, 84.0);
    let toast_rect = Rect::new(3420.0, 56.0, 380.0, 104.0);

    let blockers = [
        OverlayBlocker {
            kind: OverlayBlockerKind::HudOrOsd,
            rect: hud_rect,
            visible: true,
            blur_px: 0,
            opacity_u8: u8::MAX,
        },
        OverlayBlocker {
            kind: OverlayBlockerKind::NotificationToast,
            rect: toast_rect,
            visible: true,
            blur_px: 0,
            opacity_u8: u8::MAX,
        },
    ];

    let promotable = [
        OverlayPromotionCandidate {
            panel_id: 10,
            kind: OverlayBlockerKind::HudOrOsd,
            rect: hud_rect,
            blur_px: 0,
            opacity_u8: u8::MAX,
            format: linear_argb,
            has_dmabuf: true,
        },
        OverlayPromotionCandidate {
            panel_id: 11,
            kind: OverlayBlockerKind::NotificationToast,
            rect: toast_rect,
            blur_px: 0,
            opacity_u8: u8::MAX,
            format: linear_abgr,
            has_dmabuf: true,
        },
    ];
    (blockers, promotable)
}

// ============================================================================
// Suite 2: `kylver-ssd` Steady-State Sync & Hit-Testing (Pure CPU)
// ============================================================================

pub(super) fn build_ssd_bench_specs() -> Vec<SsdWindowSpec> {
    let mut specs = Vec::with_capacity(8);

    add_tiled_windows(&mut specs);
    add_floating_windows(&mut specs);
    specs
}

fn add_tiled_windows(specs: &mut Vec<SsdWindowSpec>) {
    // 4 tiled windows (2×2 grid on 1920×1080 below 34px bar).
    let tiled_rects = [
        Rect::new(8.0, 42.0, 948.0, 510.0),
        Rect::new(964.0, 42.0, 948.0, 510.0),
        Rect::new(8.0, 560.0, 948.0, 512.0),
        Rect::new(964.0, 560.0, 948.0, 512.0),
    ];
    for (idx, rect) in tiled_rects.into_iter().enumerate() {
        specs.push(window_spec(idx, rect, (1.0, 0.0), false));
    }
}

fn add_floating_windows(specs: &mut Vec<SsdWindowSpec>) {
    // 4 floating windows (including rotated & scaled poses for inverse-transform hit-testing).
    let floating_configs = [
        (Rect::new(140.0, 120.0, 620.0, 420.0), 1.0_f32, 0.0_f32),
        (Rect::new(480.0, 180.0, 580.0, 390.0), 0.92_f32, 0.18_f32),
        (Rect::new(860.0, 240.0, 640.0, 440.0), 1.08_f32, -0.22_f32),
        (Rect::new(1120.0, 300.0, 560.0, 380.0), 0.85_f32, 0.35_f32),
    ];
    for (idx, (rect, scale, rotation)) in floating_configs.into_iter().enumerate() {
        specs.push(window_spec(idx, rect, (scale, rotation), true));
    }
}

fn window_spec(
    idx: usize,
    rect: Rect,
    (scale, rotation): (f32, f32),
    is_floating: bool,
) -> SsdWindowSpec {
    let (offset, title, app_id, style, focused) = if is_floating {
        (
            4,
            "Floating Inspector",
            "org.kylver.settings",
            DecorationStyle::FloatingTitlebar,
            3,
        )
    } else {
        (
            0,
            "Terminal Tile",
            "org.kylver.terminal",
            DecorationStyle::TilingBorder,
            0,
        )
    };
    SsdWindowSpec {
        window_id: WindowId(idx as u64 + offset + 1),
        title: format!("{title} {}", idx + 1),
        app_id: app_id.to_owned(),
        style,
        state: if idx == focused {
            SsdWindowState::Focused
        } else {
            SsdWindowState::Normal
        },
        is_floating,
        is_maximized: false,
        pose: WindowPose {
            rect,
            scale,
            anchor: Anchor::default(),
            rotation,
            z_index: idx as i32 + offset as i32,
            opacity: 1.0,
            decorations: style,
            ..WindowPose::default()
        },
        tabs: Vec::new(),
        hovered_zone: None,
    }
}

pub(super) fn bench_suite_2_kylver_ssd(rows: &mut Vec<BenchRow>) {
    let tokens = SemanticTokens::dark_default().normalized();
    let theme_revision = 1_u64;
    let specs = build_ssd_bench_specs();
    let mut builder = SsdSceneBuilder::new();

    // Prime all 8 windows into the per-window dirty cache.
    for spec in &specs {
        let inst = builder.sync_window(spec, &tokens, theme_revision);
        assert!(
            !inst.is_empty(),
            "SSD window {:?} should compile non-empty Rune instances",
            spec.window_id
        );
    }
    let misses_after_prime = builder.cache_misses();
    let hits_before_bench = builder.cache_hits();

    // 2a. Steady-state sync_window across 8 windows (4 tiled + 4 floating, 100% cache hit).
    let samples_2a = measure_samples(WARMUP_ITERS, MEASURED_ITERS, MICRO_BATCH, || {
        let mut total_inst = 0_usize;
        for spec in &specs {
            total_inst += builder
                .sync_window(black_box(spec), black_box(&tokens), theme_revision)
                .len();
        }
        black_box(total_inst);
    });
    let new_misses = builder.cache_misses() - misses_after_prime;
    let new_hits = builder.cache_hits() - hits_before_bench;
    assert_eq!(
        new_misses, 0,
        "steady-state SSD sync must have 0 cache misses"
    );
    rows.push(BenchRow::from_samples(
        (
            "2a",
            "SsdSceneBuilder::sync_window (8 windows: 4 tiled + 4 floating)",
        ),
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}×{MICRO_BATCH}"),
        samples_2a,
        format!("cache_hits={new_hits}, cache_misses={new_misses}"),
    ));

    bench_hit_tests(rows, &specs, &tokens);
}

fn bench_hit_tests(rows: &mut Vec<BenchRow>, specs: &[SsdWindowSpec], tokens: &SemanticTokens) {
    // 2b. hit_test_window across 8 windows (including rotated/scaled poses).
    // Pick a point near each window's center (guaranteed hit under any rotation around CENTER).
    let test_points: Vec<(f32, f32)> = specs
        .iter()
        .map(|s| {
            (
                s.pose.rect.x + s.pose.rect.width * 0.5,
                s.pose.rect.y + s.pose.rect.height * 0.5,
            )
        })
        .collect();
    verify_hit_points(specs, tokens, &test_points);

    let samples_2b = measure_samples(WARMUP_ITERS, MEASURED_ITERS, MICRO_BATCH, || {
        let mut hit_count = 0_usize;
        for (spec, &(px, py)) in specs.iter().zip(test_points.iter()) {
            if hit_test_window(
                black_box(spec),
                black_box(tokens),
                black_box(px),
                black_box(py),
            )
            .is_some()
            {
                hit_count += 1;
            }
        }
        black_box(hit_count);
    });
    rows.push(BenchRow::from_samples(
        (
            "2b",
            "kylver_ssd::hit_test_window (8 windows incl. rotated/scaled)",
        ),
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}×{MICRO_BATCH}"),
        samples_2b,
        "hits=8/8 (3 rotated/scaled poses)",
    ));
}

fn verify_hit_points(specs: &[SsdWindowSpec], tokens: &SemanticTokens, test_points: &[(f32, f32)]) {
    let mut initial_hits = 0_usize;
    for (spec, &(px, py)) in specs.iter().zip(test_points.iter()) {
        if hit_test_window(spec, tokens, px, py).is_some() {
            initial_hits += 1;
        }
    }
    assert_eq!(initial_hits, 8, "all 8 bench windows must register hits");
}
