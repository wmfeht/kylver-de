// SPDX-License-Identifier: MIT

use super::super::plan::compute_gaussian_taps;
use super::super::{compute_scissor_rect, logical_rect_to_physical_transformed};
use super::*;
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_tokens::{Rgba, SurfaceEffectsTokens, TransparencyTokens};

#[test]
fn compute_scissor_rect_clamps_handles_offscreen_and_degenerate_inputs() {
    // Basic centered rect with halo
    assert_eq!(
        compute_scissor_rect(Rect::new(64.0, 64.0, 128.0, 128.0), 12, 256, 256),
        Some([52, 52, 152, 152])
    );

    // Edge clamping at (0, 0) and (output_w, output_h)
    assert_eq!(
        compute_scissor_rect(Rect::new(4.0, 4.0, 40.0, 30.0), 16, 256, 256),
        Some([0, 0, 60, 50])
    );
    assert_eq!(
        compute_scissor_rect(Rect::new(230.0, 220.0, 50.0, 50.0), 16, 256, 256),
        Some([214, 204, 42, 52])
    );

    // 360x456 Control Center card at 4K touches ~2% of screen pixels
    let scissor_4k = compute_scissor_rect(Rect::new(100.0, 40.0, 360.0, 456.0), 16, 3840, 2160)
        .expect("4K scissor");
    let stats = BlurPassStats {
        blur_passes_executed: 2,
        shadow_passes_executed: 0,
        total_blur_pixels: u64::from(scissor_4k[2]) * u64::from(scissor_4k[3]),
        output_pixels: 3840 * 2160,
        ..BlurPassStats::default()
    };
    assert!(
        stats.blur_coverage_ratio() < 0.03,
        "4K floating card scissor coverage should stay under 3%, got {:.4}",
        stats.blur_coverage_ratio()
    );

    // Off-screen and degenerate cases return None
    for region in [
        Rect::new(300.0, 300.0, 40.0, 40.0),
        Rect::new(-100.0, 0.0, 40.0, 40.0),
        Rect::new(10.0, 10.0, 0.0, 40.0),
        Rect::new(10.0, 10.0, 40.0, -5.0),
        Rect::new(f32::NAN, 10.0, 40.0, 40.0),
    ] {
        assert_eq!(compute_scissor_rect(region, 12, 256, 256), None);
    }
    assert_eq!(
        compute_scissor_rect(Rect::new(10.0, 10.0, 40.0, 40.0), 12, 0, 256),
        None
    );
}

#[test]
fn region_from_tokens_respects_frosted_glass_toggle() {
    let rect = Rect::new(10.0, 20.0, 300.0, 200.0);
    let glass = PanelGlassSpec {
        blur_px: 16,
        opacity_u8: 220,
    };
    let mut transparency = TransparencyTokens::dark_default();
    let effects = SurfaceEffectsTokens::dark_default();

    let enabled = BackdropBlurRegion::from_tokens(
        rect,
        12.0,
        glass,
        &transparency,
        &effects,
        Rgba::from_rgba8(20, 24, 32, 80),
        Rgba::from_rgba8(0, 0, 0, 140),
    );
    assert_eq!(enabled.blur_px, 16);
    assert_eq!(enabled.opacity_u8, 220);
    assert!((enabled.shadow_radius_px - effects.shadow_blur).abs() < f32::EPSILON);

    transparency.frosted_glass = false;
    let disabled = BackdropBlurRegion::from_tokens(
        rect,
        12.0,
        glass,
        &transparency,
        &effects,
        Rgba::from_rgba8(20, 24, 32, 80),
        Rgba::from_rgba8(0, 0, 0, 140),
    );
    assert_eq!(disabled.blur_px, 0);
}

#[test]
fn compute_gaussian_taps_normalizes_and_is_monotonic_for_all_supported_radii() {
    for radius in 1..=32_u32 {
        let sigma = ((radius as f32) * 0.5).max(0.5);
        let (center_weight, tap_count, packed) = compute_gaussian_taps(radius, sigma);
        assert!(
            (1..=16).contains(&tap_count),
            "radius={radius} produced invalid tap_count={tap_count}"
        );
        assert!(
            center_weight.is_finite() && center_weight > 0.0,
            "radius={radius} produced invalid center_weight={center_weight}"
        );

        let mut weight_sum = f64::from(center_weight);
        let mut prev_offset = 0.0_f32;
        for t in 0..(tap_count as usize) {
            let slot = t / 2;
            let (offset, weight) = if t % 2 == 0 {
                (packed[slot][0], packed[slot][1])
            } else {
                (packed[slot][2], packed[slot][3])
            };
            assert!(
                offset.is_finite() && offset > prev_offset && offset <= (radius as f32) + 1e-4,
                "radius={radius} tap={t} non-monotonic or out-of-range offset={offset} (prev={prev_offset})"
            );
            assert!(
                weight.is_finite() && weight >= 0.0,
                "radius={radius} tap={t} invalid weight={weight}"
            );
            prev_offset = offset;
            weight_sum += 2.0 * f64::from(weight);
        }

        assert!(
            (weight_sum - 1.0).abs() < 1e-5,
            "radius={radius} total normalized weight sum drifted from 1.0: {weight_sum}"
        );
    }
}

#[test]
fn logical_rect_to_physical_transformed_maps_all_eight_orientations_and_fractional_scales() {
    let phys = (1920_u32, 1080_u32);
    let scale = 1.5_f32;
    let swapped_logical = [720.0_f32, 1280.0_f32];

    // Non-symmetric panel in logical space so every rotation/flip produces a unique physical rect.
    let rect_swapped = Rect::new(40.0, 20.0, 200.0, 60.0);

    check_orientations(rect_swapped, phys, scale);
    assert_scale_fallbacks(rect_swapped, phys, scale);
    // Shadow offset, corner radius, blur radius, and shadow spread transform consistently.
    let logical_region = BackdropBlurRegion {
        rect: rect_swapped,
        corner_radii_px: [2.0, 4.0, 6.0, 8.0],
        blur_px: 10,
        opacity_u8: 200,
        tint_rgba: [0.1, 0.2, 0.3, 0.25],
        shadow_radius_px: 12.0,
        shadow_offset: [2.0, 6.0],
        shadow_color: [0.0, 0.0, 0.0, 0.4],
    };
    let phys_region = logical_region.to_physical_transformed(
        swapped_logical,
        phys,
        scale,
        OutputTransform::Rotate90,
    );
    assert_rect_close(
        phys_region.rect,
        Rect::new(30.0, 720.0, 90.0, 300.0),
        "region rect",
    );
    assert_eq!(phys_region.corner_radii_px, [6.0, 9.0, 12.0, 3.0]);
    assert_eq!(phys_region.blur_px, 15);
    assert_transformed_shadow(&phys_region);

    let expected_radii = [
        (OutputTransform::Normal, [3.0, 6.0, 9.0, 12.0]),
        (OutputTransform::Rotate90, [6.0, 9.0, 12.0, 3.0]),
        (OutputTransform::Rotate180, [9.0, 12.0, 3.0, 6.0]),
        (OutputTransform::Rotate270, [12.0, 3.0, 6.0, 9.0]),
        (OutputTransform::Flipped, [6.0, 3.0, 12.0, 9.0]),
        (OutputTransform::Flipped90, [3.0, 12.0, 9.0, 6.0]),
        (OutputTransform::Flipped180, [12.0, 9.0, 6.0, 3.0]),
        (OutputTransform::Flipped270, [9.0, 6.0, 3.0, 12.0]),
    ];
    for (transform, expected) in expected_radii {
        let mapped =
            logical_region.to_physical_transformed(swapped_logical, phys, scale, transform);
        assert_eq!(mapped.corner_radii_px, expected, "transform {transform:?}");
    }
}

fn assert_rect_close(actual: Rect, expected: Rect, label: &str) {
    assert!(
        (actual.x - expected.x).abs() < 1e-3
            && (actual.y - expected.y).abs() < 1e-3
            && (actual.width - expected.width).abs() < 1e-3
            && (actual.height - expected.height).abs() < 1e-3,
        "{label}: expected {expected:?}, got {actual:?}"
    );
}

fn assert_scale_fallbacks(rect_swapped: Rect, phys: (u32, u32), scale: f32) {
    // Non-exact fractional rounding (2560x1440 @ 1.5x -> logical 1707x960): fullscreen panel
    // covers exact physical [0..2560, 0..1440] with zero gap.
    assert_rect_close(
        logical_rect_to_physical_transformed(
            Rect::new(0.0, 0.0, 1707.0, 960.0),
            [1707.0, 960.0],
            (2560, 1440),
            1.5,
            OutputTransform::Normal,
        ),
        Rect::new(0.0, 0.0, 2560.0, 1440.0),
        "2560x1440@1.5x fullscreen",
    );

    // Zero logical_size fallback derives logical size from phys_size / scale / transform.
    assert_rect_close(
        logical_rect_to_physical_transformed(
            rect_swapped,
            [0.0, 0.0],
            phys,
            scale,
            OutputTransform::Rotate90,
        ),
        Rect::new(30.0, 720.0, 90.0, 300.0),
        "Rotate90 derived logical_size",
    );

    // Out-of-range scales clamp to [0.5, 4.0] matching compute_output_ndc_basis.
    assert_rect_close(
        logical_rect_to_physical_transformed(
            Rect::new(10.0, 20.0, 30.0, 40.0),
            [0.0, 0.0],
            (1920, 1080),
            0.25,
            OutputTransform::Normal,
        ),
        Rect::new(5.0, 10.0, 15.0, 20.0),
        "scale clamped to 0.5",
    );
    assert_rect_close(
        logical_rect_to_physical_transformed(
            Rect::new(10.0, 20.0, 30.0, 40.0),
            [0.0, 0.0],
            (1920, 1080),
            8.0,
            OutputTransform::Normal,
        ),
        Rect::new(40.0, 80.0, 120.0, 160.0),
        "scale clamped to 4.0",
    );
}

fn assert_transformed_shadow(phys_region: &BackdropBlurRegion) {
    assert!((phys_region.shadow_radius_px - 18.0).abs() < 1e-3);
    assert!((phys_region.shadow_offset[0] - 9.0).abs() < 1e-3);
    assert!((phys_region.shadow_offset[1] - (-3.0)).abs() < 1e-3);
}

fn check_orientations(rect: Rect, phys: (u32, u32), scale: f32) {
    // Unswapped logical: 1280 x 720; swapped (90/270): 720 x 1280.
    let unswapped_logical = [1280.0_f32, 720.0_f32];
    let swapped_logical = [720.0_f32, 1280.0_f32];

    for (logical, transform, expected, label) in [
        // Normal: (40*1.5, 20*1.5, 200*1.5, 60*1.5) = (60, 30, 300, 90)
        (
            unswapped_logical,
            OutputTransform::Normal,
            Rect::new(60.0, 30.0, 300.0, 90.0),
            "Normal",
        ),
        // Rotate90 (CCW): px = y*1.5 -> [30, 120], py = 1080 - x*1.5 -> [720, 1020]
        (
            swapped_logical,
            OutputTransform::Rotate90,
            Rect::new(30.0, 720.0, 90.0, 300.0),
            "Rotate90",
        ),
        // Rotate180: px = 1920 - x*1.5 -> [1560, 1860], py = 1080 - y*1.5 -> [960, 1050]
        (
            unswapped_logical,
            OutputTransform::Rotate180,
            Rect::new(1560.0, 960.0, 300.0, 90.0),
            "Rotate180",
        ),
        // Rotate270 (CCW): px = 1920 - y*1.5 -> [1800, 1890], py = x*1.5 -> [60, 360]
        (
            swapped_logical,
            OutputTransform::Rotate270,
            Rect::new(1800.0, 60.0, 90.0, 300.0),
            "Rotate270",
        ),
        // Flipped: px = 1920 - x*1.5 -> [1560, 1860], py = y*1.5 -> [30, 120]
        (
            unswapped_logical,
            OutputTransform::Flipped,
            Rect::new(1560.0, 30.0, 300.0, 90.0),
            "Flipped",
        ),
        // Flipped90 (CCW): px = y*1.5 -> [30, 120], py = x*1.5 -> [60, 360]
        (
            swapped_logical,
            OutputTransform::Flipped90,
            Rect::new(30.0, 60.0, 90.0, 300.0),
            "Flipped90",
        ),
        // Flipped180: px = x*1.5 -> [60, 360], py = 1080 - y*1.5 -> [960, 1050]
        (
            unswapped_logical,
            OutputTransform::Flipped180,
            Rect::new(60.0, 960.0, 300.0, 90.0),
            "Flipped180",
        ),
        // Flipped270 (CCW): px = 1920 - y*1.5 -> [1800, 1890], py = 1080 - x*1.5 -> [720, 1020]
        (
            swapped_logical,
            OutputTransform::Flipped270,
            Rect::new(1800.0, 720.0, 90.0, 300.0),
            "Flipped270",
        ),
    ] {
        assert_rect_close(
            logical_rect_to_physical_transformed(rect, logical, phys, scale, transform),
            expected,
            label,
        );
    }
}
