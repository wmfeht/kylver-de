// SPDX-License-Identifier: MIT

use kylver_compositor::xwayland::{
    XSETTINGS_UNSCALED_DPI, XWaylandOutputEntry, XWaylandOutputSpace, XWaylandOutputSpec,
    XWaylandScaleMode, compute_xwayland_scale, is_valid_cursor_theme, sanitize_cursor_theme,
    should_hide_x11_window, x11_hidden_transition, xft_dpi_for_scale,
};
use kylver_core::{OutputId, Rect};
use smithay::utils::{Logical, Rectangle};
use tear_host::Failure;

pub struct OutputLayoutArgs {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_120: u32,
    pub transform: u8,
}

pub fn check_output_space_invariants(space: &XWaylandOutputSpace) -> Result<(), Failure> {
    let entries = space.entries();
    for (idx, a) in entries.iter().enumerate() {
        check_entry_validity(a)?;
        check_no_overlaps(a, &entries[idx + 1..])?;
        check_entry_roundtrips(space, a, entries)?;
    }
    Ok(())
}

fn check_no_overlaps(
    entry: &XWaylandOutputEntry,
    others: &[XWaylandOutputEntry],
) -> Result<(), Failure> {
    for other in others {
        if rects_overlap(entry.x11_rect, other.x11_rect) {
            return Err(Failure::assert(
                "xwayland-crtc-no-overlap",
                format!(
                    "X11 CRTC rects overlap: {:?} ({:?}) and {:?} ({:?})",
                    entry.output_id, entry.x11_rect, other.output_id, other.x11_rect
                ),
            ));
        }
    }
    Ok(())
}

fn check_entry_validity(entry: &XWaylandOutputEntry) -> Result<(), Failure> {
    if entry.x11_rect.loc.x < 0 || entry.x11_rect.loc.y < 0 {
        return Err(Failure::assert(
            "xwayland-crtc-non-negative",
            format!("negative X11 CRTC origin: {:?}", entry.x11_rect),
        ));
    }
    if entry.x11_rect.size.w < 1 || entry.x11_rect.size.h < 1 {
        return Err(Failure::assert(
            "xwayland-crtc-positive-size",
            format!("non-positive X11 CRTC size: {:?}", entry.x11_rect),
        ));
    }
    if !has_valid_scale(entry) {
        return Err(Failure::assert(
            "xwayland-scale-positive-finite",
            format!(
                "invalid output scale ({}, {}) for {:?}",
                entry.scale_x, entry.scale_y, entry.output_id
            ),
        ));
    }
    Ok(())
}

fn has_valid_scale(entry: &XWaylandOutputEntry) -> bool {
    entry.scale_x.is_finite()
        && entry.scale_y.is_finite()
        && entry.scale_x > 0.0
        && entry.scale_y > 0.0
}

fn check_entry_roundtrips(
    space: &XWaylandOutputSpace,
    entry: &XWaylandOutputEntry,
    all: &[XWaylandOutputEntry],
) -> Result<(), Failure> {
    let probe = inner_probe_rect(entry.logical_rect);
    let x11 = space.logical_rect_to_x11(probe, Some(entry.output_id));
    let back = space.x11_rect_to_logical(x11, Some(entry.output_id));
    let tol = roundtrip_tolerance(entry);
    if rect_drifted(probe, back, tol) {
        return Err(Failure::assert(
            "xwayland-coord-roundtrip",
            format!(
                "roundtrip drifted beyond {tol:?}: probe={probe:?} -> x11={x11:?} -> back={back:?}"
            ),
        ));
    }
    if is_exclusive_logical(probe, entry.output_id, all) {
        check_auto_roundtrip(space, probe, x11, tol)?;
    }
    check_size_zero_clamping(space, entry.output_id)
}

fn inner_probe_rect(lr: Rect) -> Rect {
    let margin_x = (lr.width * 0.15).max(1.0);
    let margin_y = (lr.height * 0.15).max(1.0);
    Rect::new(
        lr.x + margin_x,
        lr.y + margin_y,
        (lr.width * 0.5).max(1.0),
        (lr.height * 0.5).max(1.0),
    )
}

fn roundtrip_tolerance(entry: &XWaylandOutputEntry) -> (f32, f32) {
    (
        (1.5 / entry.scale_x).max(1.0) as f32,
        (1.5 / entry.scale_y).max(1.0) as f32,
    )
}

fn rect_drifted(probe: Rect, back: Rect, (tol_x, tol_y): (f32, f32)) -> bool {
    let loc_bad = (back.x - probe.x).abs() > tol_x || (back.y - probe.y).abs() > tol_y;
    let size_bad = (back.width - probe.width).abs() > tol_x * 2.0
        || (back.height - probe.height).abs() > tol_y * 2.0;
    loc_bad || size_bad
}

fn is_exclusive_logical(probe: Rect, id: OutputId, all: &[XWaylandOutputEntry]) -> bool {
    all.iter()
        .all(|other| other.output_id == id || !logical_rects_overlap(probe, other.logical_rect))
}

fn check_auto_roundtrip(
    space: &XWaylandOutputSpace,
    probe: Rect,
    expected_x11: Rectangle<i32, Logical>,
    (tol_x, tol_y): (f32, f32),
) -> Result<(), Failure> {
    let auto_x11 = space.logical_rect_to_x11(probe, None);
    if auto_x11 != expected_x11 {
        return Err(Failure::assert(
            "xwayland-auto-output-matches-preferred",
            format!("logical_rect_to_x11(None)={auto_x11:?} != preferred={expected_x11:?}"),
        ));
    }
    let auto_back = space.x11_rect_to_logical(auto_x11, None);
    if (auto_back.x - probe.x).abs() > tol_x || (auto_back.y - probe.y).abs() > tol_y {
        return Err(Failure::assert(
            "xwayland-auto-reverse-roundtrip",
            format!("x11_rect_to_logical(None) drifted: probe={probe:?} -> {auto_back:?}"),
        ));
    }
    Ok(())
}

fn check_size_zero_clamping(space: &XWaylandOutputSpace, id: OutputId) -> Result<(), Failure> {
    let (zero_w, zero_h) = space.x11_size_to_logical(0, -5, Some(id), true);
    if zero_w != 0 || zero_h != 0 {
        return Err(Failure::assert(
            "xwayland-size-preserve-zero",
            format!("preserve_zero=true returned ({zero_w}, {zero_h})"),
        ));
    }
    let (clamped_w, clamped_h) = space.x11_size_to_logical(0, -5, Some(id), false);
    if clamped_w < 1 || clamped_h < 1 {
        return Err(Failure::assert(
            "xwayland-size-min-one",
            format!("preserve_zero=false returned ({clamped_w}, {clamped_h})"),
        ));
    }
    Ok(())
}

fn rects_overlap(a: Rectangle<i32, Logical>, b: Rectangle<i32, Logical>) -> bool {
    a.loc.x < b.loc.x + b.size.w
        && b.loc.x < a.loc.x + a.size.w
        && a.loc.y < b.loc.y + b.size.h
        && b.loc.y < a.loc.y + a.size.h
}

fn logical_rects_overlap(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
}

pub fn check_scale_and_dpi_math(scale_120: u32) -> Result<(), Failure> {
    let unscaled = compute_xwayland_scale(scale_120, XWaylandScaleMode::Unscaled);
    if (unscaled - 1.0).abs() > f64::EPSILON {
        return Err(Failure::assert(
            "xwayland-unscaled-always-one",
            format!("Unscaled mode returned {unscaled} for scale_120={scale_120}"),
        ));
    }
    let native = compute_xwayland_scale(scale_120, XWaylandScaleMode::Native);
    let auto = compute_xwayland_scale(scale_120, XWaylandScaleMode::Auto);
    if !(1.0..=4.0).contains(&native) || !(1.0..=4.0).contains(&auto) {
        return Err(Failure::assert(
            "xwayland-scale-range",
            format!("scale out of [1,4]: native={native}, auto={auto}"),
        ));
    }
    if (auto - auto.round()).abs() > f64::EPSILON || auto + f64::EPSILON < native {
        return Err(Failure::assert(
            "xwayland-auto-ceil-of-native",
            format!("Auto scale {auto} must be integer >= Native {native}"),
        ));
    }
    check_dpi_samples(&[native, auto, 0.0, -2.0, 99.0, f64::NAN, f64::INFINITY])
}

fn check_dpi_samples(samples: &[f64]) -> Result<(), Failure> {
    for &scale in samples {
        let (dpi, gdk, unscaled_dpi) = xft_dpi_for_scale(scale);
        let valid = (96 * 1024..=384 * 1024).contains(&dpi)
            && (1..=4).contains(&gdk)
            && unscaled_dpi == XSETTINGS_UNSCALED_DPI;
        if !valid {
            return Err(Failure::assert(
                "xwayland-dpi-bounds",
                format!("xft_dpi_for_scale({scale}) returned ({dpi}, {gdk}, {unscaled_dpi})"),
            ));
        }
    }
    Ok(())
}

pub fn check_cursor_and_visibility_helpers() -> Result<(), Failure> {
    check_cursor_sanitization()?;
    check_visibility_truth_table()?;
    check_hidden_transitions()
}

fn check_cursor_sanitization() -> Result<(), Failure> {
    for bad in ["", " ", ".", "..", "a/b", "a\\b", "a=b", "bad\nname"] {
        if is_valid_cursor_theme(bad) || sanitize_cursor_theme(bad) != "default" {
            return Err(Failure::assert(
                "cursor-theme-sanitization",
                format!("invalid cursor theme {bad:?} was not sanitized"),
            ));
        }
    }
    let long = "x".repeat(200);
    if is_valid_cursor_theme(&long) || sanitize_cursor_theme(&long) != "default" {
        return Err(Failure::assert(
            "cursor-theme-max-len",
            "oversized cursor theme was not rejected",
        ));
    }
    if !is_valid_cursor_theme("Adwaita")
        || sanitize_cursor_theme(" Bibata-Modern ") != "Bibata-Modern"
    {
        return Err(Failure::assert(
            "cursor-theme-valid-preserved",
            "valid cursor theme was not preserved",
        ));
    }
    Ok(())
}

fn check_visibility_truth_table() -> Result<(), Failure> {
    let cases = [
        (false, false, false, true),
        (false, false, true, false),
        (false, true, false, false),
        (false, true, true, false),
        (true, false, false, false),
        (true, false, true, false),
        (true, true, false, false),
        (true, true, true, false),
    ];
    for (vis, ov, cap, expected) in cases {
        if should_hide_x11_window(vis, ov, cap) != expected {
            return Err(Failure::assert(
                "x11-hidden-predicate",
                format!("should_hide_x11_window({vis}, {ov}, {cap}) != {expected}"),
            ));
        }
    }
    Ok(())
}

fn check_hidden_transitions() -> Result<(), Failure> {
    let pairs = [
        (false, false, None),
        (false, true, Some(true)),
        (true, false, Some(false)),
        (true, true, None),
    ];
    for (cur, next, expected) in pairs {
        if x11_hidden_transition(cur, next) != expected {
            return Err(Failure::assert(
                "x11-hidden-transition",
                format!("x11_hidden_transition({cur}, {next}) != {expected:?}"),
            ));
        }
    }
    Ok(())
}

pub fn build_topology_specs(preset: u8) -> Vec<XWaylandOutputSpec> {
    match preset {
        0 => vec![
            spec(1, (0.0, 0.0), (1920, 1080), 120),
            spec(2, (1920.0, 0.0), (3840, 2160), 180),
        ],
        1 => vec![
            spec(1, (-1920.0, -300.0), (2560, 1440), 150),
            spec(2, (0.0, 0.0), (3840, 2160), 240),
            spec(3, (1600.0, 200.0), (1920, 1080), 120),
        ],
        2 => vec![
            spec(1, (0.0, -1080.0), (2560, 1440), 160),
            spec(2, (0.0, 0.0), (3840, 2160), 210),
            spec(3, (-1280.0, 0.0), (1920, 1080), 150),
            spec(4, (1829.0, 0.0), (1440, 2560), 150),
        ],
        3 => vec![
            spec(1, (-500.0, -500.0), (1920, 1080), 120),
            spec(2, (-400.0, -400.0), (2560, 1440), 180),
        ],
        _ => vec![spec(1, (-1200.0, -800.0), (3840, 2160), 150)],
    }
}

fn spec(id: u32, origin: (f32, f32), physical: (i32, i32), scale_120: u32) -> XWaylandOutputSpec {
    let scale = f64::from(scale_120) / 120.0;
    let lw = (f64::from(physical.0) / scale).round().max(1.0) as f32;
    let lh = (f64::from(physical.1) / scale).round().max(1.0) as f32;
    XWaylandOutputSpec {
        output_id: OutputId(id),
        logical_rect: Rect::new(origin.0, origin.1, lw, lh),
        physical_size: physical,
        scale_120,
    }
}
