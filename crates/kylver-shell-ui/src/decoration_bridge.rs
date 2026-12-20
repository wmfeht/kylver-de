// SPDX-License-Identifier: MIT

//! Pure-Rust bridge converting declarative [`kylver_core::DecorationSpec`] packs
//! (`decorations/*/decoration.luau`) into Rune-ready [`kylver_kit::ShellDecorationChrome`] specs
//! consumed by status bars, Start Menu, Luau popups/modals/HUDs, notification toasts, and lock
//! cards without linking `kylver-ssd` or GPU crates.

use kylver_core::{
    BorderLayerSpec, BorderPaint, BorderWidths, ColorRef, CornerRadiusSpec, DecorationSpec,
    GlowLayerSpec, GlowPlacement, GradientKind, RadiusKind, ShadowLayerSpec,
};
use kylver_kit::{
    KylverLook, ShellBorderDash, ShellBorderPaint, ShellBorderSpec, ShellDecorationChrome,
    ShellShadowSpec, to_rune_color,
};
use kylver_tokens::SemanticTokens;
use rune::Color;

/// Resolves a pure-Rust [`DecorationSpec`] evaluated from the active window decoration pack
/// (`pack_id`) against live [`SemanticTokens`] and [`KylverLook`].
///
/// Returns `None` when `spec.enabled == false`. Respects `tokens.motion.animations_enabled`
/// (reduced motion settles pulsed glow opacities to their calm midpoint and flags
/// `reduced_motion = true`).
#[must_use]
pub fn resolve_shell_decoration_chrome(
    pack_id: &str,
    spec: &DecorationSpec,
    tokens: &SemanticTokens,
    look: &KylverLook,
) -> Option<ShellDecorationChrome> {
    if !spec.enabled {
        return None;
    }

    let animations_enabled = tokens.motion.normalized().animations_enabled;
    let corner_radius = Some(resolve_uniform_radius(spec.radius, tokens));

    let border = spec
        .borders
        .iter()
        .find(|b| b.enabled && b.opacity > 1e-4 && b.widths.max_width() > 0.01)
        .map(|b| resolve_border_layer(b, look));

    let shadows = spec
        .shadows
        .iter()
        .filter(|s| s.enabled && s.opacity > 1e-4)
        .map(|s| resolve_shadow_layer(s, look))
        .collect();

    let mut reduced_motion = !animations_enabled;
    let glows = spec
        .glows
        .iter()
        .filter(|g| g.enabled && g.opacity > 1e-4)
        .map(|g| {
            if g.pulse.is_some() && !animations_enabled {
                reduced_motion = true;
            }
            resolve_glow_layer(g, look, animations_enabled)
        })
        .collect();

    Some(ShellDecorationChrome {
        pack_id: pack_id.to_owned(),
        corner_radius,
        border,
        shadows,
        glows,
        reduced_motion,
    })
}

fn resolve_uniform_radius(spec: CornerRadiusSpec, tokens: &SemanticTokens) -> f32 {
    let raw = match spec.kind {
        RadiusKind::Fixed(r) => r.into_iter().fold(0.0_f32, f32::max),
        RadiusKind::TokenScaled { scale } => {
            if scale.is_finite() && tokens.base_radius.is_finite() {
                (tokens.base_radius * scale).max(0.0)
            } else {
                0.0
            }
        }
    };
    if spec.scale_with_roundness {
        tokens.scaled_radius(raw).max(0.0)
    } else {
        raw.max(0.0)
    }
}

fn resolve_border_layer(spec: &BorderLayerSpec, look: &KylverLook) -> ShellBorderSpec {
    let widths = match spec.widths {
        BorderWidths::Uniform(w) => [w.max(0.0); 4],
        BorderWidths::Sides {
            top,
            right,
            bottom,
            left,
        } => [top.max(0.0), right.max(0.0), bottom.max(0.0), left.max(0.0)],
    };
    let opacity = spec.opacity.clamp(0.0, 1.0);
    let apply_opacity = |c: Color| Color {
        a: (c.a * opacity).clamp(0.0, 1.0),
        ..c
    };

    let paint = match &spec.paint {
        BorderPaint::Solid(c) => ShellBorderPaint::Solid(apply_opacity(resolve_color_ref(c, look))),
        BorderPaint::Gradient(g) => {
            let resolved_stops: Vec<Color> = g
                .stops
                .iter()
                .map(|s| apply_opacity(resolve_color_ref(&s.color, look)))
                .collect();
            match resolved_stops.as_slice() {
                [] => ShellBorderPaint::Solid(apply_opacity(look.border_base)),
                [only] => ShellBorderPaint::Solid(*only),
                [first, second] => ShellBorderPaint::Gradient {
                    top: *first,
                    bottom: *second,
                },
                stops => {
                    let top = stops[0];
                    let last = stops[stops.len() - 1];
                    // Periodic conic gradients (like `kylver.neon`) repeat `stops[0]` at `pos=1.0`;
                    // pick the interior stop with highest color distance from `top` so Rune's
                    // vertical `El::border_gradient` preserves the multi-tone accent transition.
                    let loops_back =
                        g.kind == GradientKind::Conic || color_distance_sq(top, last) < 1e-4;
                    let bottom = if loops_back {
                        stops[1..stops.len() - 1]
                            .iter()
                            .copied()
                            .max_by(|a, b| {
                                color_distance_sq(top, *a)
                                    .partial_cmp(&color_distance_sq(top, *b))
                                    .unwrap_or(std::cmp::Ordering::Equal)
                            })
                            .unwrap_or(stops[stops.len() / 2])
                    } else {
                        last
                    };
                    ShellBorderPaint::Gradient { top, bottom }
                }
            }
        }
    };

    let dash = spec.dash.map(|d| ShellBorderDash {
        dash: d.dash.max(1.0),
        gap: d.gap.max(1.0),
        phase: if d.phase.is_finite() { d.phase } else { 0.0 },
    });

    ShellBorderSpec {
        widths,
        paint,
        dash,
    }
}

fn color_distance_sq(a: Color, b: Color) -> f32 {
    let dr = a.r - b.r;
    let dg = a.g - b.g;
    let db = a.b - b.b;
    let da = a.a - b.a;
    dr * dr + dg * dg + db * db + da * da
}

fn resolve_shadow_layer(spec: &ShadowLayerSpec, look: &KylverLook) -> ShellShadowSpec {
    let base = resolve_color_ref(&spec.color, look);
    let alpha = (base.a * spec.opacity.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    ShellShadowSpec {
        x: spec.x,
        y: spec.y,
        blur: spec.blur.max(0.0),
        spread: spec.spread,
        color: Color { a: alpha, ..base },
        inset: false,
    }
}

fn resolve_glow_layer(
    spec: &GlowLayerSpec,
    look: &KylverLook,
    animations_enabled: bool,
) -> ShellShadowSpec {
    let base = resolve_color_ref(&spec.color, look);
    let eff_opacity = match (spec.pulse, animations_enabled) {
        (Some(pulse), false) => ((pulse.min_opacity + pulse.max_opacity) * 0.5).clamp(0.0, 1.0),
        _ => spec.opacity.clamp(0.0, 1.0),
    };
    let alpha = (base.a * eff_opacity).clamp(0.0, 1.0);
    ShellShadowSpec {
        x: spec.x,
        y: spec.y,
        blur: spec.blur.max(0.0),
        spread: spec.spread,
        color: Color { a: alpha, ..base },
        inset: spec.placement == GlowPlacement::Inner,
    }
}

/// Resolves a [`ColorRef`] into a linear [`rune::Color`] using [`KylverLook`], supporting
/// semantic token names, OKLab lightness shifts, explicit alpha overrides, and RGBA literals.
#[must_use]
pub fn resolve_color_ref(color_ref: &ColorRef, look: &KylverLook) -> Color {
    match color_ref {
        ColorRef::Rgba(rgba) => to_rune_color(*rgba),
        ColorRef::Token {
            name,
            alpha,
            lighten,
        } => {
            let mut base = shift_lightness(lookup_token_color(name, look), *lighten);
            if let Some(a) = alpha {
                base = base.alpha(a.clamp(0.0, 1.0));
            }
            base
        }
    }
}

fn shift_lightness(base: Color, amount: f32) -> Color {
    if !amount.is_finite() || amount.abs() <= 1e-4 {
        return base;
    }
    let [l, a, b, alpha] = base.to_oklab();
    if ![l, a, b].into_iter().all(f32::is_finite) {
        return base;
    }
    Color::from_oklab([(l + amount).clamp(0.0, 1.0), a, b, alpha])
}

fn lookup_token_color(name: &str, look: &KylverLook) -> Color {
    match name {
        "surface.base" | "bg.base" => look.bg_base,
        "surface.raised" | "bg.raised" => look.bg_raised,
        "surface.bar" | "bg.bar" => look.bg_bar,
        "surface.elevated" | "bg.elevated" => look.bg_elevated,
        "surface.overlay" | "bg.overlay" => look.bg_overlay,
        "surface.accent" | "accent" => look.accent,
        "surface.scrim" | "scrim" => look.bg_scrim,
        "border.subtle" => look.border_subtle,
        "border.base" | "border" => look.border_base,
        "border.accent" => look.border_accent,
        "border.danger" => look.border_danger,
        "text.strong" => look.text_strong,
        "text.base" | "text" => look.text_base,
        "text.muted" => look.text_muted,
        "text.accent" => look.text_accent,
        "text.danger" | "danger" => look.text_danger,
        "text.warning" | "warning" => look.text_warning,
        "text.success" | "success" => look.text_success,
        "transparent" | "none" => Color::TRANSPARENT,
        "white" => Color::WHITE,
        "black" => Color::BLACK,
        _ => look.border_base,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use kylver_core::{DecorationProvider, DecorationStyle, WindowDecorationContext};
    use kylver_luau::DecorationPluginRegistry;
    use kylver_tokens::SemanticTokens;

    use super::*;

    fn load_bundled_spec(pack_id: &str) -> DecorationSpec {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../decorations");
        let mut reg = DecorationPluginRegistry::discover(vec![root], Some(pack_id));
        let ctx = WindowDecorationContext {
            focused: true,
            decoration_style: DecorationStyle::TilingBorder,
            app_id: "kylver-shell",
            title: "Kylver Shell",
            ..WindowDecorationContext::default()
        };
        reg.resolve(&ctx, 1)
    }

    #[test]
    fn bundled_default_neon_and_minimal_packs_resolve_into_distinct_shell_chrome() {
        let tokens = SemanticTokens::dark_default();
        let look = KylverLook::from_tokens(&tokens);

        // 1. `kylver.default`: 2px solid accent border, drop shadow, outer & inner glow.
        let default_spec = load_bundled_spec("kylver.default");
        let default_chrome =
            resolve_shell_decoration_chrome("kylver.default", &default_spec, &tokens, &look)
                .expect("default pack resolves");
        assert_eq!(default_chrome.pack_id, "kylver.default");
        let def_border = default_chrome.border.expect("default border");
        assert_eq!(def_border.max_width(), 2.0);
        assert_eq!(
            def_border.paint,
            ShellBorderPaint::Solid(look.border_accent)
        );
        assert_eq!(default_chrome.shadows.len(), 1);
        assert!(!default_chrome.shadows[0].inset);
        assert_eq!(default_chrome.glows.len(), 2);
        assert!(default_chrome.glows.iter().any(|g| !g.inset));
        assert!(default_chrome.glows.iter().any(|g| g.inset));
        assert!(default_chrome.max_bleed_px() >= 38.0);

        // 2. `kylver.neon`: 2.5px gradient border (non-degenerate top != bottom), drop shadow,
        //    outer pulsed glow + inner rim glow.
        let neon_spec = load_bundled_spec("kylver.neon");
        let neon_chrome =
            resolve_shell_decoration_chrome("kylver.neon", &neon_spec, &tokens, &look)
                .expect("neon pack resolves");
        assert!(!neon_chrome.reduced_motion);
        let neon_border = neon_chrome.border.expect("neon border");
        assert_eq!(neon_border.max_width(), 2.5);
        match neon_border.paint {
            ShellBorderPaint::Gradient { top, bottom } => {
                assert_ne!(
                    top, bottom,
                    "conic neon gradient must preserve distinct top/bottom stops"
                );
            }
            ShellBorderPaint::Solid(_) => panic!("expected neon gradient border"),
        }
        assert_eq!(neon_chrome.shadows.len(), 1);
        assert_eq!(neon_chrome.glows.len(), 2);
        assert!((neon_chrome.glows[0].color.a - 0.34).abs() < 1e-4);
        assert!(neon_chrome.max_bleed_px() >= 46.0);

        // 3. `kylver.minimal`: 1px crisp hairline accent border, zero shadows, zero glows, zero bleed.
        let min_spec = load_bundled_spec("kylver.minimal");
        let min_chrome =
            resolve_shell_decoration_chrome("kylver.minimal", &min_spec, &tokens, &look)
                .expect("minimal pack resolves");
        let min_border = min_chrome.border.expect("minimal border");
        assert_eq!(min_border.max_width(), 1.0);
        assert_eq!(
            min_border.paint,
            ShellBorderPaint::Solid(look.border_accent)
        );
        assert!(min_chrome.shadows.is_empty());
        assert!(min_chrome.glows.is_empty());
        assert_eq!(min_chrome.max_bleed_px(), 0.0);
    }

    #[test]
    fn reduced_motion_settles_neon_glow_pulse_to_calm_midpoint() {
        let mut tokens = SemanticTokens::dark_default();
        tokens.motion.animations_enabled = false;
        let look = KylverLook::from_tokens(&tokens);

        let neon_spec = load_bundled_spec("kylver.neon");
        let chrome = resolve_shell_decoration_chrome("kylver.neon", &neon_spec, &tokens, &look)
            .expect("neon resolves under reduced motion");
        assert!(chrome.reduced_motion);
        // `neon` pulse is `min_opacity = 0.24, max_opacity = 0.40` -> calm midpoint `0.32`.
        assert!(
            (chrome.glows[0].color.a - 0.32).abs() < 1e-4,
            "expected calm midpoint 0.32, got {}",
            chrome.glows[0].color.a
        );
    }

    #[test]
    fn disabled_decoration_spec_resolves_to_none() {
        let tokens = SemanticTokens::dark_default();
        let look = KylverLook::from_tokens(&tokens);
        assert!(
            resolve_shell_decoration_chrome(
                "kylver.none",
                &DecorationSpec::disabled(),
                &tokens,
                &look
            )
            .is_none()
        );
    }
}
