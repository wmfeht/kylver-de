// SPDX-License-Identifier: MIT

use kylver_core::{
    BorderLayerSpec, BorderPaint, BorderWidths, ColorRef, CornerRadiusSpec, DecorationSpec,
    GlowLayerSpec, GlowPlacement, GradientKind, RadiusKind, ShadowLayerSpec,
};
use kylver_kit::{
    KylverLook, ShellBorderDash, ShellBorderPaint, ShellBorderSpec, ShellDecorationChrome,
    ShellShadowSpec, to_rune_color,
};
use kylver_tokens::{GlowPlacement as TokenGlowPlacement, SemanticTokens, WindowStyleState};
use rune::Color;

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

    let mut chrome = ShellDecorationChrome {
        pack_id: pack_id.to_owned(),
        corner_radius,
        border,
        shadows,
        glows,
        reduced_motion,
    };
    apply_focused_window_style_overrides(pack_id, tokens, &mut chrome);
    Some(chrome)
}

fn apply_focused_window_style_overrides(
    pack_id: &str,
    tokens: &SemanticTokens,
    chrome: &mut ShellDecorationChrome,
) {
    let using_at_rest = tokens
        .window_styles
        .is_using_at_rest(WindowStyleState::Focused);
    let has_custom_defaults = pack_id == kylver_tokens::DEFAULT_DECORATION_ID
        && tokens.window_styles.defaults != kylver_tokens::WindowStyleDefaults::default();
    let effective_state = if using_at_rest {
        WindowStyleState::AtRest
    } else {
        WindowStyleState::Focused
    };
    let ov = tokens.window_styles.overrides.for_state(effective_state);
    let has_overrides = ov.is_some_and(|o| !o.is_empty());
    if !has_custom_defaults && !has_overrides {
        return;
    }

    let resolved = if has_custom_defaults {
        kylver_tokens::resolve_window_style(WindowStyleState::Focused, tokens)
    } else {
        let pack_defaults =
            shell_pack_defaults(effective_state, chrome, &tokens.window_styles.defaults);
        kylver_tokens::resolve_window_style_with_defaults(effective_state, tokens, &pack_defaults)
    };
    apply_shell_override_layers(has_custom_defaults, ov, &resolved, chrome);
}

fn apply_shell_override_layers(
    apply_all: bool,
    ov: Option<&kylver_tokens::WindowStateStyleOverride>,
    resolved: &kylver_tokens::ResolvedWindowStyle,
    chrome: &mut ShellDecorationChrome,
) {
    if apply_all || ov.is_some_and(|o| o.border.as_ref().is_some_and(|b| !b.is_empty())) {
        chrome.border = build_shell_border_override(resolved);
    }
    if apply_all || ov.is_some_and(|o| o.glow.as_ref().is_some_and(|g| !g.is_empty())) {
        chrome.glows = build_shell_glow_overrides(resolved);
    }
    if apply_all || ov.is_some_and(|o| o.shadow.as_ref().is_some_and(|s| !s.is_empty())) {
        chrome.shadows = build_shell_shadow_overrides(resolved);
    }
}

fn build_shell_glow_overrides(
    resolved: &kylver_tokens::ResolvedWindowStyle,
) -> Vec<ShellShadowSpec> {
    map_visible_shell_layers(resolved.glow_enabled, &resolved.glows, |g| {
        (g.opacity > 1e-4).then(|| ShellShadowSpec {
            x: 0.0,
            y: 0.0,
            blur: g.blur.max(0.0),
            spread: g.spread,
            color: to_rune_color(g.effective_rgba()),
            inset: g.placement == TokenGlowPlacement::Inner,
        })
    })
}

fn build_shell_shadow_overrides(
    resolved: &kylver_tokens::ResolvedWindowStyle,
) -> Vec<ShellShadowSpec> {
    map_visible_shell_layers(resolved.shadow_enabled, &resolved.shadows, |s| {
        (s.opacity > 1e-4).then(|| ShellShadowSpec {
            x: s.offset_x,
            y: s.offset_y,
            blur: s.blur.max(0.0),
            spread: s.spread,
            color: to_rune_color(s.effective_rgba()),
            inset: false,
        })
    })
}

fn shell_pack_defaults(
    state: WindowStyleState,
    chrome: &ShellDecorationChrome,
    base: &kylver_tokens::WindowStyleDefaults,
) -> kylver_tokens::WindowStyleDefaults {
    let mut defaults = base.clone();
    let slot = match state {
        WindowStyleState::AtRest => &mut defaults.at_rest,
        WindowStyleState::Focused => &mut defaults.focused,
        WindowStyleState::Dragging => &mut defaults.dragging,
        WindowStyleState::Moving => &mut defaults.moving,
    };
    apply_shell_border_to_defaults(chrome.border.as_ref(), &mut slot.border);
    apply_shell_glows_to_defaults(&chrome.glows, &mut slot.glow);
    apply_shell_shadows_to_defaults(&chrome.shadows, &mut slot.shadow);
    defaults
}

fn apply_shell_border_to_defaults(
    border: Option<&ShellBorderSpec>,
    target: &mut kylver_tokens::BorderStyleConfig,
) {
    let Some(border) = border else {
        return;
    };
    let max_w = border.max_width();
    if max_w <= 1e-4 {
        return;
    }
    target.enabled = true;
    target.thickness = max_w;
    target.edges = infer_shell_border_edges(border.widths);
    if let ShellBorderPaint::Solid(c) = border.paint {
        target.color = kylver_tokens::StyleColorRef::Hex(rune_color_rgb(c));
        target.opacity = c.a.clamp(0.0, 1.0);
    }
}

fn apply_shell_glows_to_defaults(
    glows: &[ShellShadowSpec],
    target: &mut kylver_tokens::GlowStyleConfig,
) {
    if glows.is_empty() {
        return;
    }
    target.enabled = true;
    target.layers = glows
        .iter()
        .map(|g| kylver_tokens::GlowLayerConfig {
            color: kylver_tokens::StyleColorRef::Hex(rune_color_rgb(g.color)),
            placement: if g.inset {
                TokenGlowPlacement::Inner
            } else {
                TokenGlowPlacement::Outer
            },
            opacity: g.color.a.clamp(0.0, 1.0),
            blur: g.blur.max(0.0),
            spread: g.spread,
        })
        .collect();
}

fn apply_shell_shadows_to_defaults(
    shadows: &[ShellShadowSpec],
    target: &mut kylver_tokens::ShadowStyleConfig,
) {
    if shadows.is_empty() {
        return;
    }
    target.enabled = true;
    target.layers = shadows
        .iter()
        .map(|s| kylver_tokens::ShadowLayerConfig {
            color: kylver_tokens::StyleColorRef::Hex(rune_color_rgb(s.color)),
            opacity: s.color.a.clamp(0.0, 1.0),
            blur: s.blur.max(0.0),
            spread: s.spread,
            offset_x: s.x,
            offset_y: s.y,
        })
        .collect();
}

fn rune_color_rgb(c: Color) -> kylver_tokens::Rgba {
    kylver_tokens::Rgba {
        r: c.r.clamp(0.0, 1.0),
        g: c.g.clamp(0.0, 1.0),
        b: c.b.clamp(0.0, 1.0),
        a: 1.0,
    }
}

fn infer_shell_border_edges(widths: [f32; 4]) -> kylver_tokens::BorderEdges {
    match widths.map(|w| w > 1e-4) {
        [true, false, false, false] => kylver_tokens::BorderEdges::Top,
        [false, true, false, false] => kylver_tokens::BorderEdges::Right,
        [false, false, true, false] => kylver_tokens::BorderEdges::Bottom,
        [false, false, false, true] => kylver_tokens::BorderEdges::Left,
        _ => kylver_tokens::BorderEdges::All,
    }
}

fn map_visible_shell_layers<T>(
    enabled: bool,
    layers: &[T],
    convert: impl Fn(&T) -> Option<ShellShadowSpec>,
) -> Vec<ShellShadowSpec> {
    if !enabled {
        return Vec::new();
    }
    layers.iter().filter_map(convert).collect()
}

fn build_shell_border_override(
    resolved: &kylver_tokens::ResolvedWindowStyle,
) -> Option<ShellBorderSpec> {
    if !resolved.border.is_visible() {
        return None;
    }
    let rgba = resolved.border.effective_rgba();
    let widths = match resolved.border.effect {
        kylver_tokens::BorderEffect::Solid => {
            resolved.border.edges.widths(resolved.border.thickness)
        }
        kylver_tokens::BorderEffect::PlasmaLightning => [resolved.border.thickness.max(2.0); 4],
        kylver_tokens::BorderEffect::Fire => [resolved.border.thickness.max(2.0), 0.0, 0.0, 0.0],
        kylver_tokens::BorderEffect::LiquidMetal => [resolved.border.thickness.max(3.0); 4],
        kylver_tokens::BorderEffect::BrushedMetal => [resolved.border.thickness.max(2.0); 4],
    };
    Some(ShellBorderSpec {
        widths,
        paint: ShellBorderPaint::Solid(to_rune_color(rgba)),
        dash: None,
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
        BorderPaint::PlasmaLightning(p)
        | BorderPaint::Fire(p)
        | BorderPaint::LiquidMetal(p)
        | BorderPaint::BrushedMetal(p) => {
            ShellBorderPaint::Solid(apply_opacity(resolve_color_ref(&p.color, look)))
        }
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
    use kylver_tokens::{SemanticTokens, WindowStyleState};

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

        // 1. `kylver.default` (Everfjord): borderless focused lift with dual drop shadows.
        let default_spec = load_bundled_spec("kylver.default");
        let default_chrome =
            resolve_shell_decoration_chrome("kylver.default", &default_spec, &tokens, &look)
                .expect("default pack resolves");
        assert_eq!(default_chrome.pack_id, "kylver.default");
        assert!(default_chrome.border.is_none());
        assert_eq!(default_chrome.shadows.len(), 2);
        assert!(default_chrome.shadows.iter().all(|s| !s.inset));
        assert!(default_chrome.glows.is_empty());
        assert!(default_chrome.max_bleed_px() >= 32.0);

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

    #[test]
    fn focused_window_style_override_and_use_at_rest_propagate_to_shell_chrome() {
        let mut tokens = SemanticTokens::dark_default();
        tokens
            .window_styles
            .overrides
            .for_state_mut(WindowStyleState::Focused)
            .border = Some(kylver_tokens::BorderStyleOverride {
            color: Some(kylver_tokens::StyleColorRef::hex_rgb(0xc5, 0xa3, 0xff)),
            thickness: Some(4.0),
            ..kylver_tokens::BorderStyleOverride::default()
        });
        let look = KylverLook::from_tokens(&tokens);
        let default_spec = load_bundled_spec("kylver.default");
        let chrome =
            resolve_shell_decoration_chrome("kylver.default", &default_spec, &tokens, &look)
                .expect("focused override resolves");
        let border = chrome.border.expect("border present");
        assert_eq!(border.max_width(), 4.0);
        assert_eq!(
            border.paint,
            ShellBorderPaint::Solid(to_rune_color(kylver_tokens::Rgba::from_rgb8(
                0xc5, 0xa3, 0xff
            )))
        );
    }

    #[test]
    fn minimal_pack_preserves_hairline_and_zero_effects_under_use_at_rest_and_partial_override() {
        let mut tokens = SemanticTokens::dark_default();
        tokens
            .window_styles
            .overrides
            .for_state_mut(WindowStyleState::Focused)
            .use_at_rest = Some(true);
        let look = KylverLook::from_tokens(&tokens);
        let minimal_spec = load_bundled_spec("kylver.minimal");
        let linked =
            resolve_shell_decoration_chrome("kylver.minimal", &minimal_spec, &tokens, &look)
                .expect("minimal linked resolves");
        assert_eq!(linked.border.expect("border").max_width(), 1.0);
        assert!(linked.shadows.is_empty());
        assert!(linked.glows.is_empty());

        let mut partial = SemanticTokens::dark_default();
        partial
            .window_styles
            .overrides
            .for_state_mut(WindowStyleState::Focused)
            .border = Some(kylver_tokens::BorderStyleOverride {
            edges: Some(kylver_tokens::BorderEdges::Top),
            ..kylver_tokens::BorderStyleOverride::default()
        });
        let partial_chrome =
            resolve_shell_decoration_chrome("kylver.minimal", &minimal_spec, &partial, &look)
                .expect("minimal partial resolves");
        assert_eq!(
            partial_chrome.border.expect("border").widths,
            [1.0, 0.0, 0.0, 0.0]
        );
        assert!(partial_chrome.shadows.is_empty());
        assert!(partial_chrome.glows.is_empty());
    }

    #[test]
    fn animated_border_effects_inherit_minimum_width_floor() {
        let cases = [
            (kylver_tokens::BorderEffect::PlasmaLightning, [2.0; 4]),
            (kylver_tokens::BorderEffect::Fire, [2.0, 0.0, 0.0, 0.0]),
            (kylver_tokens::BorderEffect::LiquidMetal, [3.0; 4]),
            (kylver_tokens::BorderEffect::BrushedMetal, [2.0; 4]),
        ];
        let default_spec = load_bundled_spec("kylver.default");
        for (effect, expected_widths) in cases {
            let mut tokens = SemanticTokens::dark_default();
            tokens
                .window_styles
                .overrides
                .for_state_mut(WindowStyleState::Focused)
                .border = Some(kylver_tokens::BorderStyleOverride {
                enabled: Some(true),
                thickness: Some(0.0),
                edges: Some(kylver_tokens::BorderEdges::Top),
                effect: Some(effect),
                ..kylver_tokens::BorderStyleOverride::default()
            });
            let look = KylverLook::from_tokens(&tokens);
            let chrome =
                resolve_shell_decoration_chrome("kylver.default", &default_spec, &tokens, &look)
                    .expect("animated effect shell chrome");
            assert_eq!(chrome.border.expect("border").widths, expected_widths);
        }
    }
}
