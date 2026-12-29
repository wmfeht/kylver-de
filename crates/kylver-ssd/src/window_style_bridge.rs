// SPDX-License-Identifier: MIT

use kylver_core::{
    BorderPlacement as CoreBorderPlacement, DecorationProvider, DecorationStyle,
    GlowPlacement as CoreGlowPlacement, WindowDecorationContext,
};
use kylver_kit::{KylverLook, to_rune_color};
use kylver_tokens::{
    BorderEdges, BorderEffect, BorderPlacement, BorderStyleConfig, GlowLayerConfig, GlowPlacement,
    GlowStyleConfig, ResolvedWindowStyle, Rgba, SemanticTokens, ShadowLayerConfig,
    ShadowStyleConfig, StyleColorRef, WindowStateStyleConfig, WindowStyleDefaults,
    WindowStyleState, resolve_window_style, resolve_window_style_with_defaults,
};

use crate::ThemeRef;
use crate::resolve::{
    ResolvedBorderLayer, ResolvedBorderPaint, ResolvedDecoration, ResolvedGlowLayer,
    ResolvedShadowLayer, resolve_spec,
};

pub(crate) fn resolve_window_decoration(
    provider: &mut impl DecorationProvider,
    ctx: &WindowDecorationContext<'_>,
    theme: ThemeRef<'_>,
    look: &KylverLook,
) -> ResolvedDecoration {
    let bypass = ctx.in_overview
        || ctx.drop_target
        || ctx.fullscreen
        || ctx.decoration_style == DecorationStyle::None;
    let state = WindowStyleState::from_flags(ctx.grabbed, ctx.moving, ctx.focused);
    let effective_state = if !bypass && theme.tokens.window_styles.is_using_at_rest(state) {
        WindowStyleState::AtRest
    } else {
        state
    };
    let spec = if bypass {
        provider.resolve(ctx, theme.revision)
    } else {
        resolve_spec_for_state(provider, ctx, effective_state, theme.revision)
    };
    let mut resolved = resolve_spec(&spec, theme.tokens, look);
    if !bypass {
        apply_state_overrides(effective_state, theme.tokens, &mut resolved);
    }
    resolved
}

fn resolve_spec_for_state(
    provider: &mut impl DecorationProvider,
    ctx: &WindowDecorationContext<'_>,
    state: WindowStyleState,
    revision: u64,
) -> kylver_core::DecorationSpec {
    let any_active_state = ctx.focused || ctx.moving || ctx.grabbed;
    match state {
        WindowStyleState::AtRest if any_active_state => {
            let at_rest_ctx = WindowDecorationContext {
                focused: false,
                moving: false,
                grabbed: false,
                ..ctx.clone()
            };
            provider.resolve(&at_rest_ctx, revision)
        }
        WindowStyleState::Moving if ctx.focused => {
            let moving_ctx = WindowDecorationContext {
                focused: false,
                ..ctx.clone()
            };
            provider.resolve(&moving_ctx, revision)
        }
        _ => provider.resolve(ctx, revision),
    }
}

pub(crate) fn apply_state_overrides(
    state: WindowStyleState,
    tokens: &SemanticTokens,
    resolved: &mut ResolvedDecoration,
) {
    if !resolved.enabled {
        return;
    }
    let has_custom_defaults = tokens.decoration == kylver_tokens::DEFAULT_DECORATION_ID
        && tokens.window_styles.defaults != WindowStyleDefaults::default();
    let ov = tokens.window_styles.overrides.for_state(state);
    let has_overrides = ov.is_some_and(|o| !o.is_empty());
    if !has_custom_defaults && !has_overrides {
        return;
    }

    if has_custom_defaults {
        let style = resolve_window_style(state, tokens);
        apply_all_resolved_layers(&style, tokens.is_light, resolved);
        return;
    }

    let Some(ov) = ov else {
        return;
    };
    let pack_defaults = derive_pack_defaults(state, resolved, &tokens.window_styles.defaults);
    let style = resolve_window_style_with_defaults(state, tokens, &pack_defaults);
    apply_resolved_layers(&style, ov, tokens.is_light, resolved);
}

fn apply_all_resolved_layers(
    style: &ResolvedWindowStyle,
    is_light: bool,
    resolved: &mut ResolvedDecoration,
) {
    resolved.borders = build_border_override(style, is_light);
    resolved.glows = collect_ssd_glows(style);
    resolved.shadows = collect_ssd_shadows(style);
}

fn apply_resolved_layers(
    style: &ResolvedWindowStyle,
    ov: &kylver_tokens::WindowStateStyleOverride,
    is_light: bool,
    resolved: &mut ResolvedDecoration,
) {
    if ov.border.as_ref().is_some_and(|b| !b.is_empty()) {
        resolved.borders = build_border_override(style, is_light);
    }
    if ov.glow.as_ref().is_some_and(|g| !g.is_empty()) {
        resolved.glows = collect_ssd_glows(style);
    }
    if ov.shadow.as_ref().is_some_and(|s| !s.is_empty()) {
        resolved.shadows = collect_ssd_shadows(style);
    }
}

fn collect_ssd_glows(style: &ResolvedWindowStyle) -> Vec<ResolvedGlowLayer> {
    if !style.glow_enabled {
        return Vec::new();
    }
    let mut out = Vec::new();
    for g in &style.glows {
        if g.opacity > 1e-4 {
            out.push(ResolvedGlowLayer {
                placement: map_glow_placement(g.placement),
                x: 0.0,
                y: 0.0,
                blur: g.blur.max(0.0),
                spread: g.spread,
                color: to_rune_color(g.color),
                opacity: g.opacity.clamp(0.0, 1.0),
                pulse: None,
            });
        }
    }
    out
}

fn collect_ssd_shadows(style: &ResolvedWindowStyle) -> Vec<ResolvedShadowLayer> {
    style
        .shadow_enabled
        .then_some(style.shadows.as_slice())
        .into_iter()
        .flatten()
        .filter(|s| s.opacity > 1e-4)
        .map(|s| ResolvedShadowLayer {
            x: s.offset_x,
            y: s.offset_y,
            blur: s.blur.max(0.0),
            spread: s.spread,
            color: to_rune_color(s.color),
            opacity: s.opacity.clamp(0.0, 1.0),
            punch_out: true,
        })
        .collect()
}

fn derive_pack_defaults(
    state: WindowStyleState,
    resolved: &ResolvedDecoration,
    base_defaults: &WindowStyleDefaults,
) -> WindowStyleDefaults {
    let mut defaults = base_defaults.clone();
    let fallback = base_defaults.for_state(state);
    let slot = match state {
        WindowStyleState::AtRest => &mut defaults.at_rest,
        WindowStyleState::Focused => &mut defaults.focused,
        WindowStyleState::Dragging => &mut defaults.dragging,
        WindowStyleState::Moving => &mut defaults.moving,
    };
    *slot = WindowStateStyleConfig {
        use_at_rest: fallback.use_at_rest,
        border: pack_border_config(resolved, &fallback.border),
        glow: map_non_empty_or(&resolved.glows, &fallback.glow, |layers| GlowStyleConfig {
            enabled: true,
            layers: layers
                .iter()
                .map(|g| GlowLayerConfig {
                    color: StyleColorRef::Hex(rune_color_to_rgba(g.color)),
                    placement: unmap_glow_placement(g.placement),
                    opacity: g.opacity.clamp(0.0, 1.0),
                    blur: g.blur.max(0.0),
                    spread: g.spread,
                })
                .collect(),
        }),
        shadow: map_non_empty_or(&resolved.shadows, &fallback.shadow, |layers| {
            ShadowStyleConfig {
                enabled: true,
                layers: layers
                    .iter()
                    .map(|s| ShadowLayerConfig {
                        color: StyleColorRef::Hex(rune_color_to_rgba(s.color)),
                        opacity: s.opacity.clamp(0.0, 1.0),
                        blur: s.blur.max(0.0),
                        spread: s.spread,
                        offset_x: s.x,
                        offset_y: s.y,
                    })
                    .collect(),
            }
        }),
    };
    defaults
}

fn map_non_empty_or<T, Out: Clone>(
    items: &[T],
    fallback: &Out,
    build: impl FnOnce(&[T]) -> Out,
) -> Out {
    if items.is_empty() {
        fallback.clone()
    } else {
        build(items)
    }
}

fn pack_border_config(
    resolved: &ResolvedDecoration,
    fallback: &BorderStyleConfig,
) -> BorderStyleConfig {
    let Some(layer) = resolved.borders.first() else {
        return fallback.clone();
    };
    let max_w = layer.widths.into_iter().fold(0.0_f32, f32::max);
    if max_w <= 1e-4 {
        return fallback.clone();
    }
    let (color, effect) = match &layer.paint {
        ResolvedBorderPaint::Solid(c) => (
            StyleColorRef::Hex(rune_color_to_rgba(*c)),
            BorderEffect::Solid,
        ),
        ResolvedBorderPaint::PlasmaLightning { color, .. } => (
            StyleColorRef::Hex(rune_color_to_rgba(*color)),
            BorderEffect::PlasmaLightning,
        ),
        ResolvedBorderPaint::Fire { color, .. } => (
            StyleColorRef::Hex(rune_color_to_rgba(*color)),
            BorderEffect::Fire,
        ),
        ResolvedBorderPaint::LiquidMetal { color, .. } => (
            StyleColorRef::Hex(rune_color_to_rgba(*color)),
            BorderEffect::LiquidMetal,
        ),
        ResolvedBorderPaint::BrushedMetal { color, .. } => (
            StyleColorRef::Hex(rune_color_to_rgba(*color)),
            BorderEffect::BrushedMetal,
        ),
        ResolvedBorderPaint::Gradient { .. } => (fallback.color.clone(), BorderEffect::Solid),
    };
    BorderStyleConfig {
        enabled: true,
        color,
        thickness: max_w,
        opacity: layer.opacity.clamp(0.0, 1.0),
        placement: unmap_border_placement(layer.placement),
        edges: infer_border_edges(layer.widths),
        effect,
    }
}

fn rune_color_to_rgba(c: rune::Color) -> Rgba {
    Rgba {
        r: c.r.clamp(0.0, 1.0),
        g: c.g.clamp(0.0, 1.0),
        b: c.b.clamp(0.0, 1.0),
        a: 1.0,
    }
}

fn infer_border_edges(widths: [f32; 4]) -> BorderEdges {
    let active = widths.map(|w| w > 1e-4);
    match active {
        [true, false, false, false] => BorderEdges::Top,
        [false, true, false, false] => BorderEdges::Right,
        [false, false, true, false] => BorderEdges::Bottom,
        [false, false, false, true] => BorderEdges::Left,
        _ => BorderEdges::All,
    }
}

const fn unmap_border_placement(placement: CoreBorderPlacement) -> BorderPlacement {
    match placement {
        CoreBorderPlacement::Outside => BorderPlacement::Outside,
        CoreBorderPlacement::Inside => BorderPlacement::Inside,
        CoreBorderPlacement::Center => BorderPlacement::Center,
    }
}

const fn unmap_glow_placement(placement: CoreGlowPlacement) -> GlowPlacement {
    match placement {
        CoreGlowPlacement::Outer => GlowPlacement::Outer,
        CoreGlowPlacement::Inner => GlowPlacement::Inner,
    }
}

fn build_border_override(style: &ResolvedWindowStyle, is_light: bool) -> Vec<ResolvedBorderLayer> {
    if !style.border.is_visible() {
        return Vec::new();
    }
    let color = to_rune_color(style.border.color);
    let paint = match style.border.effect {
        BorderEffect::Solid => ResolvedBorderPaint::Solid(color),
        BorderEffect::PlasmaLightning => ResolvedBorderPaint::PlasmaLightning {
            color,
            intensity: 1.0,
            speed: 1.0,
            is_light,
        },
        BorderEffect::Fire => ResolvedBorderPaint::Fire {
            color,
            intensity: 1.0,
            speed: 1.0,
            is_light,
        },
        BorderEffect::LiquidMetal => ResolvedBorderPaint::LiquidMetal {
            color,
            intensity: 1.0,
            speed: 1.0,
            is_light,
        },
        BorderEffect::BrushedMetal => ResolvedBorderPaint::BrushedMetal {
            color,
            intensity: 1.0,
            is_light,
        },
    };
    let (widths, placement) = match style.border.effect {
        BorderEffect::Solid => (
            style.border.edges.widths(style.border.thickness),
            map_border_placement(style.border.placement),
        ),
        BorderEffect::PlasmaLightning => (
            [style.border.thickness.max(2.0); 4],
            CoreBorderPlacement::Outside,
        ),
        BorderEffect::Fire => (
            [style.border.thickness.max(2.0), 0.0, 0.0, 0.0],
            CoreBorderPlacement::Outside,
        ),
        BorderEffect::LiquidMetal => (
            [style.border.thickness.max(3.0); 4],
            map_border_placement(style.border.placement),
        ),
        BorderEffect::BrushedMetal => (
            [style.border.thickness.max(2.0); 4],
            map_border_placement(style.border.placement),
        ),
    };
    vec![ResolvedBorderLayer {
        widths,
        placement,
        inset: 0.0,
        paint,
        dash: None,
        opacity: style.border.opacity.clamp(0.0, 1.0),
    }]
}

const fn map_border_placement(placement: BorderPlacement) -> CoreBorderPlacement {
    match placement {
        BorderPlacement::Outside => CoreBorderPlacement::Outside,
        BorderPlacement::Inside => CoreBorderPlacement::Inside,
        BorderPlacement::Center => CoreBorderPlacement::Center,
    }
}

const fn map_glow_placement(placement: GlowPlacement) -> CoreGlowPlacement {
    match placement {
        GlowPlacement::Outer => CoreGlowPlacement::Outer,
        GlowPlacement::Inner => CoreGlowPlacement::Inner,
    }
}

#[cfg(test)]
mod tests {
    use kylver_core::{
        BorderPlacement as CoreBP, DecorationProvider, DecorationSpec, WindowDecorationContext,
    };
    use kylver_kit::KylverLook;
    use kylver_tokens::{
        BorderEdges, BorderPlacement, BorderStyleOverride, SemanticTokens, StyleColorRef,
        WindowStyleState,
    };

    use super::*;

    struct StubProvider;

    impl DecorationProvider for StubProvider {
        fn resolve(
            &mut self,
            _ctx: &WindowDecorationContext<'_>,
            _theme_revision: u64,
        ) -> DecorationSpec {
            DecorationSpec::default()
        }
    }

    #[test]
    fn use_at_rest_resolves_focused_to_at_rest_style_and_applies_overrides() {
        let mut tokens = SemanticTokens::dark_default();
        tokens
            .window_styles
            .overrides
            .for_state_mut(WindowStyleState::AtRest)
            .border = Some(BorderStyleOverride {
            color: Some(StyleColorRef::hex_rgb(0x88, 0xaa, 0xcc)),
            thickness: Some(4.0),
            placement: Some(BorderPlacement::Inside),
            ..BorderStyleOverride::default()
        });
        tokens
            .window_styles
            .overrides
            .for_state_mut(WindowStyleState::Focused)
            .use_at_rest = Some(true);

        let look = KylverLook::from_tokens(&tokens);
        let mut provider = StubProvider;
        let ctx = WindowDecorationContext {
            focused: true,
            ..WindowDecorationContext::default()
        };
        let resolved =
            resolve_window_decoration(&mut provider, &ctx, ThemeRef::new(&tokens, 1), &look);
        assert_eq!(resolved.borders.len(), 1);
        assert_eq!(resolved.borders[0].widths, [4.0; 4]);
        assert_eq!(resolved.borders[0].placement, CoreBP::Inside);
    }

    #[test]
    fn dragging_and_moving_precedence_applies_highest_priority_state_override() {
        let mut tokens = SemanticTokens::dark_default();
        tokens
            .window_styles
            .overrides
            .for_state_mut(WindowStyleState::Moving)
            .border = Some(BorderStyleOverride {
            thickness: Some(5.0),
            ..BorderStyleOverride::default()
        });
        tokens
            .window_styles
            .overrides
            .for_state_mut(WindowStyleState::Dragging)
            .border = Some(BorderStyleOverride {
            thickness: Some(7.0),
            edges: Some(BorderEdges::Top),
            ..BorderStyleOverride::default()
        });
        let look = KylverLook::from_tokens(&tokens);
        let mut provider = StubProvider;

        let moving_ctx = WindowDecorationContext {
            focused: true,
            moving: true,
            ..WindowDecorationContext::default()
        };
        let moving_res =
            resolve_window_decoration(&mut provider, &moving_ctx, ThemeRef::new(&tokens, 1), &look);
        assert_eq!(moving_res.borders[0].widths, [5.0; 4]);

        let drag_ctx = WindowDecorationContext {
            focused: true,
            moving: true,
            grabbed: true,
            ..WindowDecorationContext::default()
        };
        let drag_res =
            resolve_window_decoration(&mut provider, &drag_ctx, ThemeRef::new(&tokens, 1), &look);
        assert_eq!(drag_res.borders[0].widths, [7.0, 0.0, 0.0, 0.0]);
    }
}
