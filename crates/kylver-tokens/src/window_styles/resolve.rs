// SPDX-License-Identifier: MIT

use crate::color::Rgba;
use crate::tokens::SemanticTokens;

use super::{
    BorderEdges, BorderEffect, BorderPlacement, GlowLayerConfig, GlowPlacement, ShadowLayerConfig,
    StyleColorRef, WindowStateStyleConfig, WindowStyleDefaults, WindowStyleState,
    resolve_style_color,
};

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedBorderStyle {
    pub enabled: bool,
    pub color_ref: StyleColorRef,
    pub color: Rgba,
    pub thickness: f32,
    pub opacity: f32,
    pub placement: BorderPlacement,
    pub edges: BorderEdges,
    pub effect: BorderEffect,
}

impl ResolvedBorderStyle {
    #[must_use]
    pub fn effective_rgba(&self) -> Rgba {
        Rgba {
            r: self.color.r,
            g: self.color.g,
            b: self.color.b,
            a: self.opacity,
        }
    }

    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.enabled
            && self.opacity > 0.0
            && (self.thickness > 0.0 || self.effect != BorderEffect::Solid)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedGlowLayer {
    pub color_ref: StyleColorRef,
    pub color: Rgba,
    pub placement: GlowPlacement,
    pub opacity: f32,
    pub blur: f32,
    pub spread: f32,
}

impl ResolvedGlowLayer {
    #[must_use]
    pub fn effective_rgba(&self) -> Rgba {
        Rgba {
            r: self.color.r,
            g: self.color.g,
            b: self.color.b,
            a: self.opacity,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedShadowLayer {
    pub color_ref: StyleColorRef,
    pub color: Rgba,
    pub opacity: f32,
    pub blur: f32,
    pub spread: f32,
    pub offset_x: f32,
    pub offset_y: f32,
}

impl ResolvedShadowLayer {
    #[must_use]
    pub fn effective_rgba(&self) -> Rgba {
        Rgba {
            r: self.color.r,
            g: self.color.g,
            b: self.color.b,
            a: self.opacity,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedWindowStyle {
    pub state: WindowStyleState,
    pub inherited_from_at_rest: bool,
    pub border: ResolvedBorderStyle,
    pub glow_enabled: bool,
    pub glows: Vec<ResolvedGlowLayer>,
    pub shadow_enabled: bool,
    pub shadows: Vec<ResolvedShadowLayer>,
    pub missing_tokens: Vec<String>,
}

impl ResolvedWindowStyle {
    #[must_use]
    pub fn overview_subtitle(&self) -> String {
        if !self.border.is_visible() {
            return "No border".to_owned();
        }
        let px = self.border.thickness.round() as u32;
        let color = self.border.color_ref.short_label();
        match self.border.effect {
            BorderEffect::PlasmaLightning => return format!("Plasma · {color}"),
            BorderEffect::Fire => return format!("Fire · {color}"),
            BorderEffect::LiquidMetal => return format!("Metal · {color}"),
            BorderEffect::BrushedMetal => return format!("Brushed · {color}"),
            BorderEffect::Solid => {}
        }
        match self.border.edges {
            BorderEdges::All => format!("{px} px · {color}"),
            edge => format!("{px} px {} · {color}", edge.short_label()),
        }
    }
}

#[must_use]
pub fn resolve_window_style(
    state: WindowStyleState,
    tokens: &SemanticTokens,
) -> ResolvedWindowStyle {
    resolve_window_style_with_defaults(state, tokens, &tokens.window_styles.defaults)
}

#[must_use]
pub fn resolve_window_style_with_defaults(
    state: WindowStyleState,
    tokens: &SemanticTokens,
    defaults: &WindowStyleDefaults,
) -> ResolvedWindowStyle {
    let ov = tokens.window_styles.overrides.for_state(state);
    let base = defaults.for_state(state);
    let use_at_rest =
        state.can_use_at_rest() && ov.and_then(|o| o.use_at_rest).unwrap_or(base.use_at_rest);

    if use_at_rest {
        let mut inherited = resolve_state_direct(WindowStyleState::AtRest, tokens, defaults);
        inherited.state = state;
        inherited.inherited_from_at_rest = true;
        return inherited;
    }

    resolve_state_direct(state, tokens, defaults)
}

struct ColorResolver<'a> {
    tokens: &'a SemanticTokens,
    missing_tokens: Vec<String>,
}

impl<'a> ColorResolver<'a> {
    fn new(tokens: &'a SemanticTokens) -> Self {
        Self {
            tokens,
            missing_tokens: Vec::new(),
        }
    }

    fn resolve(&mut self, color: &StyleColorRef, fallback: &StyleColorRef) -> Rgba {
        let resolved = resolve_style_color(color, self.tokens, fallback);
        if let Some(name) = resolved.missing_token
            && !self.missing_tokens.iter().any(|existing| existing == &name)
        {
            self.missing_tokens.push(name);
        }
        resolved.color
    }
}

fn resolve_border_style(
    colors: &mut ColorResolver<'_>,
    base: &super::BorderStyleConfig,
    ov: Option<&super::BorderStyleOverride>,
) -> ResolvedBorderStyle {
    let cfg = ov.map_or_else(|| base.clone(), |b| b.apply_to(base));
    let color = colors.resolve(&cfg.color, &base.color);
    ResolvedBorderStyle {
        enabled: cfg.enabled,
        color_ref: cfg.color,
        color,
        thickness: cfg.thickness,
        opacity: cfg.opacity,
        placement: cfg.placement,
        edges: cfg.edges,
        effect: cfg.effect,
    }
}

fn resolve_glows(
    colors: &mut ColorResolver<'_>,
    base: &super::GlowStyleConfig,
    ov: Option<&super::GlowStyleOverride>,
) -> (bool, Vec<ResolvedGlowLayer>) {
    let cfg = ov.map_or_else(|| base.clone(), |g| g.apply_to(base));
    let fb = GlowLayerConfig::default().color;
    let out = cfg
        .layers
        .into_iter()
        .enumerate()
        .map(|(idx, l)| ResolvedGlowLayer {
            color: colors.resolve(&l.color, base.layers.get(idx).map_or(&fb, |b| &b.color)),
            color_ref: l.color,
            placement: l.placement,
            opacity: l.opacity,
            blur: l.blur,
            spread: l.spread,
        })
        .collect();
    (cfg.enabled, out)
}

fn resolve_state_direct(
    state: WindowStyleState,
    tokens: &SemanticTokens,
    defaults: &WindowStyleDefaults,
) -> ResolvedWindowStyle {
    let base: &WindowStateStyleConfig = defaults.for_state(state);
    let ov = tokens.window_styles.overrides.for_state(state);
    let mut colors = ColorResolver::new(tokens);
    let border = resolve_border_style(
        &mut colors,
        &base.border,
        ov.and_then(|o| o.border.as_ref()),
    );
    let (glow_enabled, glows) =
        resolve_glows(&mut colors, &base.glow, ov.and_then(|o| o.glow.as_ref()));

    let shadow_cfg = ov
        .and_then(|o| o.shadow.as_ref())
        .map_or_else(|| base.shadow.clone(), |s| s.apply_to(&base.shadow));
    let shadow_fb = ShadowLayerConfig::default().color;
    let shadows = shadow_cfg
        .layers
        .into_iter()
        .enumerate()
        .map(|(idx, l)| ResolvedShadowLayer {
            color: colors.resolve(
                &l.color,
                base.shadow.layers.get(idx).map_or(&shadow_fb, |b| &b.color),
            ),
            color_ref: l.color,
            opacity: l.opacity,
            blur: l.blur,
            spread: l.spread,
            offset_x: l.offset_x,
            offset_y: l.offset_y,
        })
        .collect();

    ResolvedWindowStyle {
        state,
        inherited_from_at_rest: false,
        border,
        glow_enabled,
        glows,
        shadow_enabled: shadow_cfg.enabled,
        shadows,
        missing_tokens: colors.missing_tokens,
    }
}
