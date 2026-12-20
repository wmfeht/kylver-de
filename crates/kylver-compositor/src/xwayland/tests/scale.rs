// SPDX-License-Identifier: MIT

use crate::xwayland::{
    XSETTINGS_UNSCALED_DPI, XWaylandScaleMode, compute_xwayland_scale, xft_dpi_for_scale,
};
#[test]
fn compute_xwayland_scale_respects_modes_and_clamping() {
    for (scale, mode, expected) in [
        (60, XWaylandScaleMode::Auto, 1.0),
        (120, XWaylandScaleMode::Auto, 1.0),
        (150, XWaylandScaleMode::Auto, 2.0),
        (180, XWaylandScaleMode::Auto, 2.0),
        (240, XWaylandScaleMode::Auto, 2.0),
        (300, XWaylandScaleMode::Auto, 3.0),
        (480, XWaylandScaleMode::Auto, 4.0),
        (720, XWaylandScaleMode::Auto, 4.0),
        (60, XWaylandScaleMode::Native, 1.0),
        (120, XWaylandScaleMode::Native, 1.0),
        (150, XWaylandScaleMode::Native, 1.25),
        (180, XWaylandScaleMode::Native, 1.5),
        (240, XWaylandScaleMode::Native, 2.0),
        (600, XWaylandScaleMode::Native, 4.0),
        (120, XWaylandScaleMode::Unscaled, 1.0),
        (240, XWaylandScaleMode::Unscaled, 1.0),
        (480, XWaylandScaleMode::Unscaled, 1.0),
    ] {
        assert!((compute_xwayland_scale(scale, mode) - expected).abs() < 1e-9);
    }
}

#[test]
fn xft_dpi_for_scale_computes_xsettings_values_and_sanitizes_bounds() {
    for (scale, dpi, factor) in [
        (1.0, 98_304, 1),
        (1.25, 122_880, 1),
        (1.5, 147_456, 2),
        (2.0, 196_608, 2),
        (3.0, 294_912, 3),
        (4.0, 393_216, 4),
        (0.25, 98_304, 1),
        (10.0, 393_216, 4),
        (f64::NAN, 98_304, 1),
        (f64::INFINITY, 98_304, 1),
    ] {
        assert_eq!(
            xft_dpi_for_scale(scale),
            (dpi, factor, XSETTINGS_UNSCALED_DPI)
        );
    }
}

#[test]
fn xwayland_scale_mode_defaults_to_native_per_output_space() {
    assert_eq!(XWaylandScaleMode::default(), XWaylandScaleMode::Native);
    assert!(XWaylandScaleMode::Native.uses_per_output_native_space());
    assert!(!XWaylandScaleMode::Auto.uses_per_output_native_space());
    assert!(!XWaylandScaleMode::Unscaled.uses_per_output_native_space());
}
