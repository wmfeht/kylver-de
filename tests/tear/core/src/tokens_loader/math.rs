// SPDX-License-Identifier: MIT

use super::TokensAction;
use kylver_tokens::{
    LIGHT_LUMINANCE_THRESHOLD, MAX_ROUNDNESS, MIN_ROUNDNESS, Rgba, SemanticTokens,
};
use tear_host::Choice;

pub(super) fn check_colors(
    c1: [u8; 4],
    c2: [u8; 4],
    alpha_pct: i32,
    hex_input: &str,
) -> Result<(), (String, String)> {
    let a = Rgba::from_rgba8(c1[0], c1[1], c1[2], c1[3]);
    let b = Rgba::from_rgba8(c2[0], c2[1], c2[2], c2[3]);
    check_display(a)?;
    check_luminance(a, b)?;
    check_contrast(a, b)?;
    check_blend(a, b, alpha_pct)?;
    check_hex(hex_input)
}

fn check_display(a: Rgba) -> Result<(), (String, String)> {
    // Hex Display -> from_hex round-trip
    let disp = a.to_string();
    match Rgba::from_hex(&disp) {
        Ok(reparsed) => {
            if reparsed.to_hex_rgba() != a.to_hex_rgba() {
                return Err((
                    "color-display-roundtrip".to_owned(),
                    format!("{a:?} -> {disp:?} -> {reparsed:?}"),
                ));
            }
        }
        Err(e) => {
            return Err((
                "color-display-reparses".to_owned(),
                format!("Rgba::to_string() {disp:?} failed to reparse: {e}"),
            ));
        }
    }
    Ok(())
}

fn check_luminance(a: Rgba, b: Rgba) -> Result<(), (String, String)> {
    let l1 = a.luminance();
    let l2 = b.luminance();
    if !(0.0..=1.0).contains(&l1) || !(0.0..=1.0).contains(&l2) {
        return Err((
            "color-luminance-bounds".to_owned(),
            format!("luminance out of [0,1]: l1={l1}, l2={l2}"),
        ));
    }
    if a.is_light() != (l1 > LIGHT_LUMINANCE_THRESHOLD) {
        return Err((
            "color-is-light-threshold".to_owned(),
            format!("is_light disagrees with threshold for l={l1}"),
        ));
    }
    Ok(())
}

fn check_contrast(a: Rgba, b: Rgba) -> Result<(), (String, String)> {
    let cr_ab = a.contrast_ratio(b);
    let cr_ba = b.contrast_ratio(a);
    if !(1.0..=21.001).contains(&cr_ab) || (cr_ab - cr_ba).abs() > 1e-4 {
        return Err((
            "color-contrast-symmetric-bounded".to_owned(),
            format!("contrast_ratio invalid: ab={cr_ab}, ba={cr_ba}"),
        ));
    }
    if (a.contrast_ratio(a) - 1.0).abs() > 1e-5 {
        return Err((
            "color-self-contrast-one".to_owned(),
            format!("self contrast_ratio != 1.0: {}", a.contrast_ratio(a)),
        ));
    }
    Ok(())
}

fn rgba_close(x: Rgba, y: Rgba) -> bool {
    (x.r - y.r).abs() <= 1e-5
        && (x.g - y.g).abs() <= 1e-5
        && (x.b - y.b).abs() <= 1e-5
        && (x.a - y.a).abs() <= 1e-5
}

fn check_blend(a: Rgba, b: Rgba, alpha_pct: i32) -> Result<(), (String, String)> {
    let t = alpha_pct as f32 / 100.0;
    let blended = a.blend(b, t);
    if ![blended.r, blended.g, blended.b, blended.a]
        .into_iter()
        .all(f32::is_finite)
    {
        return Err((
            "color-blend-finite".to_owned(),
            format!("blend produced non-finite: {blended:?}"),
        ));
    }
    let endpoints = [(f32::NAN, a), (f32::INFINITY, a), (0.0, a), (1.0, b)];
    if !endpoints
        .into_iter()
        .all(|(t, expected)| rgba_close(a.blend(b, t), expected))
    {
        return Err((
            "color-blend-endpoints".to_owned(),
            format!("blend endpoints violated for a={a:?}, b={b:?}"),
        ));
    }
    Ok(())
}

fn check_hex(hex_input: &str) -> Result<(), (String, String)> {
    // Arbitrary hex parsing: if Ok, channels must be in [0,1] and roundtrip through to_hex_rgba
    if let Ok(parsed) = Rgba::from_hex(hex_input) {
        let s = parsed.to_hex_rgba();
        if Rgba::from_hex(&s) != Ok(parsed) {
            return Err((
                "color-hex-roundtrip".to_owned(),
                format!("parsed {hex_input:?} -> {parsed:?} -> {s:?} failed roundtrip"),
            ));
        }
    }
    Ok(())
}

pub(super) fn check_roundness(
    roundness_pct: i32,
    outer_base: i32,
    padding: i32,
) -> Result<(), (String, String)> {
    let mut t = SemanticTokens::dark_default();
    t.roundness = roundness_pct as f32 / 100.0;
    let outer = outer_base as f32;
    let pad = padding as f32;
    check_radii(&t, outer, pad)?;
    check_nonfinite(&t, outer)?;
    // roundness_from_percent bounds
    let rfp = SemanticTokens::roundness_from_percent(roundness_pct.clamp(0, 500) as u16);
    if !(MIN_ROUNDNESS..=MAX_ROUNDNESS).contains(&rfp) {
        return Err((
            "roundness-from-percent-bounds".to_owned(),
            format!("roundness_from_percent out of bounds: {rfp}"),
        ));
    }
    Ok(())
}

fn check_radii(t: &SemanticTokens, outer: f32, pad: f32) -> Result<(), (String, String)> {
    let scaled = t.scaled_radius(outer);
    let inner = t.concentric_inner_radius(outer, pad);
    if !scaled.is_finite() || scaled < 0.0 {
        return Err((
            "scaled-radius-nonneg".to_owned(),
            format!("scaled_radius({outer}) with r={} = {scaled}", t.roundness),
        ));
    }
    let invalid_inner = !inner.is_finite() || inner < 0.0 || inner > scaled + 1e-5;
    if invalid_inner {
        return Err((
            "concentric-inner-bounds".to_owned(),
            format!("concentric_inner_radius({outer}, {pad})={inner} > scaled={scaled}"),
        ));
    }
    Ok(())
}

fn check_nonfinite(t: &SemanticTokens, outer: f32) -> Result<(), (String, String)> {
    // Non-finite inputs must never produce NaN/Inf
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        if t.scaled_radius(bad) != 0.0 {
            return Err((
                "scaled-radius-nonfinite".to_owned(),
                format!("scaled_radius({bad}) != 0.0"),
            ));
        }
        let ci = t.concentric_inner_radius(outer, bad);
        if !ci.is_finite() || ci < 0.0 {
            return Err((
                "concentric-inner-nonfinite-pad".to_owned(),
                format!("concentric_inner_radius({outer}, {bad}) = {ci}"),
            ));
        }
    }
    Ok(())
}

pub(super) fn choices(out: &mut Vec<Choice<TokensAction>>) {
    out.push(Choice::exact(TokensAction::CheckColorMath {
        c1: [0, 0, 0, 255],
        c2: [255, 255, 255, 255],
        alpha_pct: 50,
        hex_input: "#f0a".to_owned(),
    }));
    out.push(Choice::exact(TokensAction::CheckColorMath {
        c1: [20, 23, 30, 128],
        c2: [94, 156, 255, 240],
        alpha_pct: -20,
        hex_input: "#14171ef8".to_owned(),
    }));
    out.push(Choice::exact(TokensAction::CheckColorMath {
        c1: [120, 200, 50, 0],
        c2: [240, 104, 114, 255],
        alpha_pct: 250,
        hex_input: "not-a-hex".to_owned(),
    }));

    for (r, base, pad) in [(0, 8, 4), (100, 12, 3), (200, 6, 10), (350, -5, -2)] {
        out.push(Choice::exact(TokensAction::CheckRoundnessMath {
            roundness_pct: r,
            outer_base: base,
            padding: pad,
        }));
    }
}
