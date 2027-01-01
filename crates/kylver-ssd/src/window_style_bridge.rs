// SPDX-License-Identifier: MIT

use kylver_core::WindowDecorationContext;
use kylver_kit::{KylverLook, to_rune_color};
use kylver_tokens::{
    BorderEffect, BorderPlacement, GlowPlacement, ResolvedWindowStyle, SemanticTokens,
    WindowStyleState, resolve_window_style,
};
use rune::Color;

use crate::ThemeRef;
use crate::resolve::{
    GlowPulseSpec, ResolvedBorderLayer, ResolvedBorderPaint, ResolvedDecoration, ResolvedGlowLayer,
    ResolvedShadowLayer,
};

const FLOATING_SHADOW_OFFSET_Y_DELTA: f32 = 4.0;
const FLOATING_SHADOW_BLUR_DELTA: f32 = 8.0;
const FLOATING_SHADOW_OPACITY_DELTA: f32 = 0.08;

pub(crate) fn resolve_window_decoration(
    ctx: &WindowDecorationContext<'_>,
    theme: ThemeRef<'_>,
    look: &KylverLook,
) -> ResolvedDecoration {
    if ctx.fullscreen {
        return ResolvedDecoration::disabled();
    }

    let tokens = theme.tokens;
    let motion = tokens.motion.normalized();
    let outer_base = if tokens.base_radius.is_finite() {
        tokens.base_radius.clamp(0.0, 32.0) * 2.0
    } else {
        8.0
    };
    let radius = tokens.scaled_radius(outer_base);
    let mut resolved = ResolvedDecoration {
        enabled: true,
        radii: [radius; 4],
        continuous_corners: tokens.roundness.is_finite() && tokens.roundness > 0.0,
        borders: Vec::new(),
        shadows: Vec::new(),
        glows: Vec::new(),
        transition_enabled: motion.animations_enabled,
        spring_stiffness: motion.spring_stiffness,
        spring_damping: motion.spring_damping,
    };

    if ctx.in_overview {
        apply_overview_style(ctx, tokens, look, &mut resolved);
        return resolved;
    }

    if ctx.drop_target {
        apply_drop_target_style(ctx, tokens, look, &mut resolved);
        return resolved;
    }

    let state = WindowStyleState::from_flags(ctx.grabbed, ctx.moving, ctx.focused);
    let style = resolve_window_style(state, tokens);
    resolved.borders = build_border_layers(&style, tokens.is_light);
    resolved.glows = collect_ssd_glows(&style);
    resolved.shadows = collect_ssd_shadows(&style);

    if ctx.floating && style.shadow_enabled {
        apply_floating_elevation(&mut resolved.shadows);
    }

    resolved
}

fn solid_border(width: f32, color: Color, opacity: f32) -> ResolvedBorderLayer {
    ResolvedBorderLayer {
        widths: [width; 4],
        placement: BorderPlacement::Outside,
        inset: 0.0,
        paint: ResolvedBorderPaint::Solid(color),
        dash: None,
        opacity: opacity.clamp(0.0, 1.0),
    }
}

fn apply_overview_style(
    ctx: &WindowDecorationContext<'_>,
    tokens: &SemanticTokens,
    look: &KylverLook,
    resolved: &mut ResolvedDecoration,
) {
    let focused_style = resolve_window_style(WindowStyleState::Focused, tokens);
    let rest_style = resolve_window_style(WindowStyleState::AtRest, tokens);
    if ctx.overview_selected {
        let width = focused_style.border.thickness.max(3.0);
        resolved.borders = vec![solid_border(width, look.border_accent, 1.0)];
        let outer_boost = if focused_style.glow_enabled {
            0.04
        } else {
            0.0
        };
        resolved.glows = vec![
            ResolvedGlowLayer {
                placement: GlowPlacement::Outer,
                x: 0.0,
                y: 0.0,
                blur: 22.0,
                spread: 2.0,
                color: look.accent,
                opacity: (0.34_f32 + outer_boost).min(1.0),
                pulse: None,
            },
            ResolvedGlowLayer {
                placement: GlowPlacement::Inner,
                x: 0.0,
                y: 0.0,
                blur: 5.0,
                spread: 0.0,
                color: look.border_accent,
                opacity: 0.18,
                pulse: None,
            },
        ];
    } else if ctx.overview_hovered {
        resolved.borders = vec![solid_border(2.0, look.border_accent, 0.72)];
        resolved.glows = vec![ResolvedGlowLayer {
            placement: GlowPlacement::Outer,
            x: 0.0,
            y: 0.0,
            blur: 14.0,
            spread: 1.0,
            color: look.accent,
            opacity: 0.16,
            pulse: None,
        }];
    } else {
        let width = rest_style.border.thickness.clamp(1.0, 2.0);
        resolved.borders = vec![solid_border(width, look.border_subtle, 1.0)];
    }
    resolved.shadows = collect_ssd_shadows(&rest_style);
}

fn apply_drop_target_style(
    ctx: &WindowDecorationContext<'_>,
    tokens: &SemanticTokens,
    look: &KylverLook,
    resolved: &mut ResolvedDecoration,
) {
    let state = WindowStyleState::from_flags(ctx.grabbed, ctx.moving, ctx.focused);
    let base_style = resolve_window_style(state, tokens);
    resolved.borders = vec![solid_border(3.0, look.text_success, 1.0)];
    resolved.glows = vec![
        ResolvedGlowLayer {
            placement: GlowPlacement::Outer,
            x: 0.0,
            y: 0.0,
            blur: 18.0,
            spread: 1.5,
            color: look.text_success,
            opacity: 0.30,
            pulse: Some(GlowPulseSpec {
                period_secs: 1.8,
                min_opacity: 0.22,
                max_opacity: 0.38,
            }),
        },
        ResolvedGlowLayer {
            placement: GlowPlacement::Inner,
            x: 0.0,
            y: 0.0,
            blur: 6.0,
            spread: 0.0,
            color: look.text_success,
            opacity: 0.16,
            pulse: None,
        },
    ];
    resolved.shadows = collect_ssd_shadows(&base_style);
}

fn apply_floating_elevation(shadows: &mut Vec<ResolvedShadowLayer>) {
    if shadows.is_empty() {
        shadows.push(ResolvedShadowLayer {
            x: 0.0,
            y: 6.0,
            blur: 16.0,
            spread: 0.0,
            color: Color::BLACK,
            opacity: 0.22,
            punch_out: true,
        });
        return;
    }
    for layer in shadows {
        layer.y += FLOATING_SHADOW_OFFSET_Y_DELTA;
        layer.blur += FLOATING_SHADOW_BLUR_DELTA;
        layer.opacity = (layer.opacity + FLOATING_SHADOW_OPACITY_DELTA).clamp(0.0, 0.65);
    }
}

fn collect_ssd_glows(style: &ResolvedWindowStyle) -> Vec<ResolvedGlowLayer> {
    if !style.glow_enabled {
        return Vec::new();
    }
    style
        .glows
        .iter()
        .filter(|g| g.opacity > 1e-4)
        .map(|g| ResolvedGlowLayer {
            placement: g.placement,
            x: 0.0,
            y: 0.0,
            blur: g.blur.max(0.0),
            spread: g.spread,
            color: to_rune_color(g.color),
            opacity: g.opacity.clamp(0.0, 1.0),
            pulse: None,
        })
        .collect()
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

fn build_border_layers(style: &ResolvedWindowStyle, is_light: bool) -> Vec<ResolvedBorderLayer> {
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
    };
    let (widths, placement) = match style.border.effect {
        BorderEffect::Solid => (
            style.border.edges.widths(style.border.thickness),
            style.border.placement,
        ),
        BorderEffect::PlasmaLightning => (
            [style.border.thickness.max(2.0); 4],
            BorderPlacement::Outside,
        ),
        BorderEffect::Fire => (
            [style.border.thickness.max(2.0), 0.0, 0.0, 0.0],
            BorderPlacement::Outside,
        ),
        BorderEffect::LiquidMetal => ([style.border.thickness.max(3.0); 4], style.border.placement),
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

#[cfg(test)]
mod tests {
    use kylver_core::WindowDecorationContext;
    use kylver_kit::KylverLook;
    use kylver_tokens::{
        BorderEdges, BorderPlacement, BorderStyleOverride, SemanticTokens, StyleColorRef,
        WindowStyleState,
    };

    use super::*;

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
        let ctx = WindowDecorationContext {
            focused: true,
            ..WindowDecorationContext::default()
        };
        let resolved = resolve_window_decoration(&ctx, ThemeRef::new(&tokens, 1), &look);
        assert_eq!(resolved.borders.len(), 1);
        assert_eq!(resolved.borders[0].widths, [4.0; 4]);
        assert_eq!(resolved.borders[0].placement, BorderPlacement::Inside);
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

        let moving_ctx = WindowDecorationContext {
            focused: true,
            moving: true,
            ..WindowDecorationContext::default()
        };
        let moving_res = resolve_window_decoration(&moving_ctx, ThemeRef::new(&tokens, 1), &look);
        assert_eq!(moving_res.borders[0].widths, [5.0; 4]);

        let drag_ctx = WindowDecorationContext {
            focused: true,
            moving: true,
            grabbed: true,
            ..WindowDecorationContext::default()
        };
        let drag_res = resolve_window_decoration(&drag_ctx, ThemeRef::new(&tokens, 1), &look);
        assert_eq!(drag_res.borders[0].widths, [7.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn overview_drop_target_and_floating_elevation_derive_from_tokens() {
        let tokens = SemanticTokens::dark_default();
        let look = KylverLook::from_tokens(&tokens);

        let selected = resolve_window_decoration(
            &WindowDecorationContext {
                in_overview: true,
                overview_selected: true,
                ..WindowDecorationContext::default()
            },
            ThemeRef::new(&tokens, 1),
            &look,
        );
        assert_eq!(selected.borders[0].widths, [3.0; 4]);
        assert_eq!(
            selected.borders[0].paint,
            ResolvedBorderPaint::Solid(look.border_accent)
        );
        assert_eq!(selected.glows.len(), 2);

        let hovered = resolve_window_decoration(
            &WindowDecorationContext {
                in_overview: true,
                overview_hovered: true,
                ..WindowDecorationContext::default()
            },
            ThemeRef::new(&tokens, 1),
            &look,
        );
        assert_eq!(hovered.borders[0].widths, [2.0; 4]);
        assert_eq!(hovered.glows.len(), 1);

        let unselected = resolve_window_decoration(
            &WindowDecorationContext {
                in_overview: true,
                ..WindowDecorationContext::default()
            },
            ThemeRef::new(&tokens, 1),
            &look,
        );
        assert_eq!(
            unselected.borders[0].paint,
            ResolvedBorderPaint::Solid(look.border_subtle)
        );
        assert!(unselected.glows.is_empty());

        let drop_target = resolve_window_decoration(
            &WindowDecorationContext {
                drop_target: true,
                ..WindowDecorationContext::default()
            },
            ThemeRef::new(&tokens, 1),
            &look,
        );
        assert_eq!(drop_target.borders[0].widths, [3.0; 4]);
        assert_eq!(
            drop_target.borders[0].paint,
            ResolvedBorderPaint::Solid(look.text_success)
        );
        assert!(drop_target.glows[0].pulse.is_some());

        let tiled = resolve_window_decoration(
            &WindowDecorationContext::default(),
            ThemeRef::new(&tokens, 1),
            &look,
        );
        let floating = resolve_window_decoration(
            &WindowDecorationContext {
                floating: true,
                ..WindowDecorationContext::default()
            },
            ThemeRef::new(&tokens, 1),
            &look,
        );
        assert!(floating.shadows[0].y > tiled.shadows[0].y);
        assert!(floating.shadows[0].blur > tiled.shadows[0].blur);
    }

    #[test]
    fn fullscreen_disables_frame_and_roundness_controls_radii() {
        let mut tokens = SemanticTokens::dark_default();
        tokens.base_radius = 6.0;
        tokens.roundness = 1.0;
        tokens.motion.spring_stiffness = 500.0;
        tokens.motion.spring_damping = 38.0;
        let look = KylverLook::from_tokens(&tokens);

        let normal = resolve_window_decoration(
            &WindowDecorationContext::default(),
            ThemeRef::new(&tokens, 1),
            &look,
        );
        assert_eq!(normal.radii, [12.0; 4]);
        assert_eq!(normal.spring_stiffness, 500.0);
        assert_eq!(normal.spring_damping, 38.0);

        let fs = resolve_window_decoration(
            &WindowDecorationContext {
                fullscreen: true,
                ..WindowDecorationContext::default()
            },
            ThemeRef::new(&tokens, 1),
            &look,
        );
        assert!(!fs.enabled);
    }
}
