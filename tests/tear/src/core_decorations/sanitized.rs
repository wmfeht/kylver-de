// SPDX-License-Identifier: MIT

use kylver_core::{
    BorderDashSpec, BorderGradientSpec, BorderLayerSpec, BorderPaint, DecorationSpec,
    GlowLayerSpec, GlowPulseSpec, MAX_BLUR_PX, MAX_BORDER_WIDTH_PX, MAX_DECORATION_BORDERS,
    MAX_DECORATION_GLOWS, MAX_DECORATION_GRADIENT_STOPS, MAX_DECORATION_SHADOWS, MAX_OFFSET_PX,
    MAX_RADIUS_PX, MAX_SPREAD_PX, MIN_SPREAD_PX, RadiusKind, ShadowLayerSpec,
};
use std::ops::RangeInclusive;

pub(super) fn verify_spec_sanitized(spec: &DecorationSpec) -> Result<(), (String, String)> {
    check_layer_caps(spec)?;
    check_radius(spec.radius.kind)?;
    spec.borders.iter().try_for_each(check_border)?;
    spec.shadows.iter().try_for_each(check_shadow)?;
    spec.glows.iter().try_for_each(check_glow)?;
    check_idempotence(spec)
}

fn check_shadow(s: &ShadowLayerSpec) -> Result<(), (String, String)> {
    if !valid_effect(s.x, s.y, s.blur, s.spread) || !bounded(s.opacity, 0.0..=1.0) {
        return Err((
            "shadow-bounds".to_owned(),
            format!("shadow out of bounds: {s:?}"),
        ));
    }
    Ok(())
}

fn check_idempotence(spec: &DecorationSpec) -> Result<(), (String, String)> {
    let resanitized = spec.clone().sanitized();
    if *spec != resanitized {
        return Err((
            "sanitize-idempotent".to_owned(),
            format!("spec != spec.sanitized():\n orig={spec:?}\n sani={resanitized:?}"),
        ));
    }
    Ok(())
}

fn bounded(value: f32, range: RangeInclusive<f32>) -> bool {
    value.is_finite() && range.contains(&value)
}

fn valid_effect(x: f32, y: f32, blur: f32, spread: f32) -> bool {
    bounded(x, -MAX_OFFSET_PX..=MAX_OFFSET_PX)
        && bounded(y, -MAX_OFFSET_PX..=MAX_OFFSET_PX)
        && bounded(blur, 0.0..=MAX_BLUR_PX)
        && bounded(spread, MIN_SPREAD_PX..=MAX_SPREAD_PX)
}

fn valid_pulse(p: GlowPulseSpec) -> bool {
    bounded(p.period_secs, 0.2..=60.0)
        && p.min_opacity.is_finite()
        && valid_opacity_range(p.min_opacity, p.max_opacity)
}

fn valid_opacity_range(min: f32, max: f32) -> bool {
    min.is_finite() && max.is_finite() && min >= 0.0 && max <= 1.0 && min <= max
}

fn check_glow(g: &GlowLayerSpec) -> Result<(), (String, String)> {
    if !valid_effect(g.x, g.y, g.blur, g.spread) || !bounded(g.opacity, 0.0..=1.0) {
        return Err((
            "glow-bounds".to_owned(),
            format!("glow out of bounds: {g:?}"),
        ));
    }
    if let Some(p) = g.pulse
        && !valid_pulse(p)
    {
        return Err((
            "glow-pulse-bounds".to_owned(),
            format!("glow pulse invalid: {p:?}"),
        ));
    }
    Ok(())
}

fn check_layer_caps(spec: &DecorationSpec) -> Result<(), (String, String)> {
    check_cap("borders", spec.borders.len(), MAX_DECORATION_BORDERS)?;
    check_cap("shadows", spec.shadows.len(), MAX_DECORATION_SHADOWS)?;
    check_cap("glows", spec.glows.len(), MAX_DECORATION_GLOWS)
}

fn check_cap(layer: &str, len: usize, cap: usize) -> Result<(), (String, String)> {
    if len > cap {
        return Err((format!("cap-{layer}"), format!("{layer} len {len} > {cap}")));
    }
    Ok(())
}

fn check_radius(kind: RadiusKind) -> Result<(), (String, String)> {
    match kind {
        RadiusKind::Fixed(r) => r.into_iter().try_for_each(check_corner)?,
        RadiusKind::TokenScaled { scale } => {
            if !bounded(scale, 0.0..=16.0) {
                return Err((
                    "radius-scale-bounds".to_owned(),
                    format!("token scale {scale} out of [0, 16]"),
                ));
            }
        }
    }
    Ok(())
}

fn check_corner(v: f32) -> Result<(), (String, String)> {
    if !bounded(v, 0.0..=MAX_RADIUS_PX) {
        return Err((
            "radius-bounds".to_owned(),
            format!("fixed radius {v} out of [0, {MAX_RADIUS_PX}]"),
        ));
    }
    Ok(())
}

fn check_border(b: &BorderLayerSpec) -> Result<(), (String, String)> {
    b.widths.as_trbl().into_iter().try_for_each(check_width)?;
    if !bounded(b.inset, -32.0..=32.0) {
        return Err((
            "border-inset-bounds".to_owned(),
            format!("border inset {} out of bounds", b.inset),
        ));
    }
    if !bounded(b.opacity, 0.0..=1.0) {
        return Err((
            "border-opacity-bounds".to_owned(),
            format!("border opacity {} out of [0,1]", b.opacity),
        ));
    }
    check_paint(b)
}

fn check_width(w: f32) -> Result<(), (String, String)> {
    if !bounded(w, 0.0..=MAX_BORDER_WIDTH_PX) {
        return Err((
            "border-width-bounds".to_owned(),
            format!("border width {w} out of [0, {MAX_BORDER_WIDTH_PX}]"),
        ));
    }
    Ok(())
}

fn check_paint(b: &BorderLayerSpec) -> Result<(), (String, String)> {
    if let BorderPaint::Gradient(g) = &b.paint {
        check_gradient(g)?;
    }
    if let Some(d) = b.dash
        && !valid_dash(d)
    {
        return Err((
            "dash-bounds".to_owned(),
            format!("border dash invalid: {d:?}"),
        ));
    }
    Ok(())
}

fn valid_dash(d: BorderDashSpec) -> bool {
    bounded(d.dash, 1.0..=256.0)
        && bounded(d.gap, 1.0..=256.0)
        && d.phase.is_finite()
        && bounded(d.speed, -512.0..=512.0)
}

fn check_gradient(g: &BorderGradientSpec) -> Result<(), (String, String)> {
    if g.stops.len() < 2 || g.stops.len() > MAX_DECORATION_GRADIENT_STOPS {
        return Err((
            "gradient-stop-count".to_owned(),
            format!("gradient stops len {} invalid", g.stops.len()),
        ));
    }
    if !g.angle_deg.is_finite() || !(0.0..360.0).contains(&g.angle_deg) {
        return Err((
            "gradient-angle-bounds".to_owned(),
            format!("gradient angle_deg {} not in [0, 360)", g.angle_deg),
        ));
    }
    check_stop_order(g)
}

fn check_stop_order(g: &BorderGradientSpec) -> Result<(), (String, String)> {
    for win in g.stops.windows(2) {
        if win[0].pos > win[1].pos {
            return Err((
                "gradient-stops-sorted".to_owned(),
                format!("gradient stops unsorted: {} > {}", win[0].pos, win[1].pos),
            ));
        }
    }
    Ok(())
}
