// SPDX-License-Identifier: MIT

use kylver_tokens::Rgba;

use crate::{DecorationStyle, TabPosition, TabStripSpec, WindowId};

pub const MAX_DECORATION_BORDERS: usize = 4;
pub const MAX_DECORATION_SHADOWS: usize = 4;
pub const MAX_DECORATION_GLOWS: usize = 4;
pub const MAX_DECORATION_GRADIENT_STOPS: usize = 8;
pub const MAX_DECORATION_RULES: usize = 64;
pub const MAX_BORDER_WIDTH_PX: f32 = 32.0;
pub const MAX_BLUR_PX: f32 = 64.0;
pub const MAX_SPREAD_PX: f32 = 32.0;
pub const MIN_SPREAD_PX: f32 = -24.0;
pub const MAX_OFFSET_PX: f32 = 64.0;
pub const MAX_RADIUS_PX: f32 = 64.0;
pub const MAX_BLEED_PX: f32 = 96.0;
pub const PLASMA_EFFECT_MARK_BASE: u32 = 0x1000;

#[derive(Debug, Clone, PartialEq)]
pub enum ColorRef {
    Token {
        name: String,
        alpha: Option<f32>,
        lighten: f32,
    },
    Rgba(Rgba),
}

impl ColorRef {
    #[must_use]
    pub fn token(name: impl Into<String>) -> Self {
        Self::Token {
            name: name.into(),
            alpha: None,
            lighten: 0.0,
        }
    }

    #[must_use]
    pub fn token_alpha(name: impl Into<String>, alpha: f32) -> Self {
        Self::Token {
            name: name.into(),
            alpha: Some(clamp_finite(alpha, 0.0, 1.0, 1.0)),
            lighten: 0.0,
        }
    }

    #[must_use]
    pub const fn rgba(color: Rgba) -> Self {
        Self::Rgba(color)
    }

    #[must_use]
    pub fn sanitized(self) -> Self {
        match self {
            Self::Token {
                name,
                alpha,
                lighten,
            } => Self::Token {
                name: name.trim().to_owned(),
                alpha: alpha.map(|a| clamp_finite(a, 0.0, 1.0, 1.0)),
                lighten: clamp_finite(lighten, -0.5, 0.5, 0.0),
            },
            Self::Rgba(c) => Self::Rgba(Rgba {
                r: clamp_finite(c.r, 0.0, 1.0, 0.0),
                g: clamp_finite(c.g, 0.0, 1.0, 0.0),
                b: clamp_finite(c.b, 0.0, 1.0, 0.0),
                a: clamp_finite(c.a, 0.0, 1.0, 1.0),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RadiusKind {
    Fixed([f32; 4]),
    TokenScaled { scale: f32 },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CornerRadiusSpec {
    pub kind: RadiusKind,
    pub continuous: bool,
    pub scale_with_roundness: bool,
}

impl Default for CornerRadiusSpec {
    fn default() -> Self {
        Self {
            kind: RadiusKind::TokenScaled { scale: 2.0 },
            continuous: true,
            scale_with_roundness: true,
        }
    }
}

impl CornerRadiusSpec {
    #[must_use]
    pub const fn zero() -> Self {
        Self {
            kind: RadiusKind::Fixed([0.0; 4]),
            continuous: false,
            scale_with_roundness: false,
        }
    }

    #[must_use]
    pub const fn uniform(radius: f32) -> Self {
        Self {
            kind: RadiusKind::Fixed([radius; 4]),
            continuous: true,
            scale_with_roundness: true,
        }
    }

    #[must_use]
    pub fn sanitized(self) -> Self {
        let kind = match self.kind {
            RadiusKind::Fixed(r) => RadiusKind::Fixed([
                clamp_finite(r[0], 0.0, MAX_RADIUS_PX, 0.0),
                clamp_finite(r[1], 0.0, MAX_RADIUS_PX, 0.0),
                clamp_finite(r[2], 0.0, MAX_RADIUS_PX, 0.0),
                clamp_finite(r[3], 0.0, MAX_RADIUS_PX, 0.0),
            ]),
            RadiusKind::TokenScaled { scale } => RadiusKind::TokenScaled {
                scale: clamp_finite(scale, 0.0, 16.0, 2.0),
            },
        };
        Self {
            kind,
            continuous: self.continuous,
            scale_with_roundness: self.scale_with_roundness,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum BorderPlacement {
    #[default]
    Outside,
    Center,
    Inside,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BorderWidths {
    Uniform(f32),
    Sides {
        top: f32,
        right: f32,
        bottom: f32,
        left: f32,
    },
}

impl Default for BorderWidths {
    fn default() -> Self {
        Self::Uniform(2.0)
    }
}

impl BorderWidths {
    #[must_use]
    pub const fn as_trbl(self) -> [f32; 4] {
        match self {
            Self::Uniform(w) => [w, w, w, w],
            Self::Sides {
                top,
                right,
                bottom,
                left,
            } => [top, right, bottom, left],
        }
    }

    #[must_use]
    pub fn max_width(self) -> f32 {
        let [t, r, b, l] = self.as_trbl();
        t.max(r).max(b).max(l).max(0.0)
    }

    #[must_use]
    pub fn is_uniform(self) -> bool {
        match self {
            Self::Uniform(_) => true,
            Self::Sides {
                top,
                right,
                bottom,
                left,
            } => {
                (top - right).abs() < 1e-4
                    && (top - bottom).abs() < 1e-4
                    && (top - left).abs() < 1e-4
            }
        }
    }

    #[must_use]
    pub fn sanitized(self) -> Self {
        match self {
            Self::Uniform(w) => Self::Uniform(clamp_finite(w, 0.0, MAX_BORDER_WIDTH_PX, 0.0)),
            Self::Sides {
                top,
                right,
                bottom,
                left,
            } => Self::Sides {
                top: clamp_finite(top, 0.0, MAX_BORDER_WIDTH_PX, 0.0),
                right: clamp_finite(right, 0.0, MAX_BORDER_WIDTH_PX, 0.0),
                bottom: clamp_finite(bottom, 0.0, MAX_BORDER_WIDTH_PX, 0.0),
                left: clamp_finite(left, 0.0, MAX_BORDER_WIDTH_PX, 0.0),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum GradientKind {
    #[default]
    Linear,
    Conic,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GradientStopSpec {
    pub pos: f32,
    pub color: ColorRef,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BorderGradientSpec {
    pub kind: GradientKind,
    pub angle_deg: f32,
    pub speed_deg_per_sec: f32,
    pub stops: Vec<GradientStopSpec>,
}

impl BorderGradientSpec {
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.angle_deg = if self.angle_deg.is_finite() {
            self.angle_deg.rem_euclid(360.0)
        } else {
            90.0
        };
        self.speed_deg_per_sec = clamp_finite(self.speed_deg_per_sec, -720.0, 720.0, 0.0);
        self.stops.truncate(MAX_DECORATION_GRADIENT_STOPS);
        for stop in &mut self.stops {
            stop.pos = clamp_finite(stop.pos, 0.0, 1.0, 0.0);
            stop.color = stop.color.clone().sanitized();
        }
        self.stops.sort_by(|a, b| {
            a.pos
                .partial_cmp(&b.pos)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BorderPlasmaSpec {
    pub color: ColorRef,
    pub intensity: f32,
    pub speed: f32,
}

impl BorderPlasmaSpec {
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            color: self.color.sanitized(),
            intensity: clamp_finite(self.intensity, 0.0, 3.0, 1.0),
            speed: clamp_finite(self.speed, 0.0, 5.0, 1.0),
        }
    }
}

pub type BorderFireSpec = BorderPlasmaSpec;
pub type BorderLiquidMetalSpec = BorderPlasmaSpec;
pub type BorderBrushedMetalSpec = BorderPlasmaSpec;

#[derive(Debug, Clone, PartialEq)]
pub enum BorderPaint {
    Solid(ColorRef),
    Gradient(BorderGradientSpec),
    PlasmaLightning(BorderPlasmaSpec),
    Fire(BorderFireSpec),
    LiquidMetal(BorderLiquidMetalSpec),
    BrushedMetal(BorderBrushedMetalSpec),
}

impl BorderPaint {
    #[must_use]
    pub fn sanitized(self) -> Self {
        match self {
            Self::Solid(c) => Self::Solid(c.sanitized()),
            Self::Gradient(g) => {
                let g = g.sanitized();
                if g.stops.len() < 2 {
                    let fallback = g
                        .stops
                        .into_iter()
                        .next()
                        .map_or_else(|| ColorRef::token("border.base"), |s| s.color);
                    Self::Solid(fallback)
                } else {
                    Self::Gradient(g)
                }
            }
            Self::PlasmaLightning(p) => Self::PlasmaLightning(p.sanitized()),
            Self::Fire(f) => Self::Fire(f.sanitized()),
            Self::LiquidMetal(m) => Self::LiquidMetal(m.sanitized()),
            Self::BrushedMetal(b) => Self::BrushedMetal(b.sanitized()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BorderDashSpec {
    pub dash: f32,
    pub gap: f32,
    pub phase: f32,
    pub speed: f32,
}

impl BorderDashSpec {
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            dash: clamp_finite(self.dash, 1.0, 256.0, 8.0),
            gap: clamp_finite(self.gap, 1.0, 256.0, 6.0),
            phase: if self.phase.is_finite() {
                self.phase
            } else {
                0.0
            },
            speed: clamp_finite(self.speed, -512.0, 512.0, 0.0),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BorderLayerSpec {
    pub enabled: bool,
    pub widths: BorderWidths,
    pub placement: BorderPlacement,
    pub inset: f32,
    pub paint: BorderPaint,
    pub dash: Option<BorderDashSpec>,
    pub opacity: f32,
}

impl Default for BorderLayerSpec {
    fn default() -> Self {
        Self::solid(2.0, "border.subtle")
    }
}

impl BorderLayerSpec {
    fn solid(width: f32, token: &str) -> Self {
        Self {
            enabled: true,
            widths: BorderWidths::Uniform(width),
            placement: BorderPlacement::Outside,
            inset: 0.0,
            paint: BorderPaint::Solid(ColorRef::token(token)),
            dash: None,
            opacity: 1.0,
        }
    }

    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            enabled: self.enabled,
            widths: self.widths.sanitized(),
            placement: self.placement,
            inset: clamp_finite(self.inset, -32.0, 32.0, 0.0),
            paint: self.paint.sanitized(),
            dash: self.dash.map(BorderDashSpec::sanitized),
            opacity: clamp_finite(self.opacity, 0.0, 1.0, 1.0),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ShadowLayerSpec {
    pub enabled: bool,
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: ColorRef,
    pub opacity: f32,
    pub punch_out: bool,
}

impl Default for ShadowLayerSpec {
    fn default() -> Self {
        Self {
            enabled: true,
            x: 0.0,
            y: 8.0,
            blur: 20.0,
            spread: 0.0,
            color: ColorRef::rgba(Rgba::from_rgb8(0, 0, 0)),
            opacity: 0.38,
            punch_out: true,
        }
    }
}

fn sanitize_layer_geometry(x: &mut f32, y: &mut f32, blur: &mut f32, spread: &mut f32) {
    *x = clamp_finite(*x, -MAX_OFFSET_PX, MAX_OFFSET_PX, 0.0);
    *y = clamp_finite(*y, -MAX_OFFSET_PX, MAX_OFFSET_PX, 0.0);
    *blur = clamp_finite(*blur, 0.0, MAX_BLUR_PX, 0.0);
    *spread = clamp_finite(*spread, MIN_SPREAD_PX, MAX_SPREAD_PX, 0.0);
}

impl ShadowLayerSpec {
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        sanitize_layer_geometry(&mut self.x, &mut self.y, &mut self.blur, &mut self.spread);
        Self {
            color: self.color.sanitized(),
            opacity: clamp_finite(self.opacity, 0.0, 1.0, 0.38),
            ..self
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum GlowPlacement {
    #[default]
    Outer,
    Inner,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlowPulseSpec {
    pub period_secs: f32,
    pub min_opacity: f32,
    pub max_opacity: f32,
}

impl GlowPulseSpec {
    #[must_use]
    pub fn sanitized(self) -> Self {
        let min_op = clamp_finite(self.min_opacity, 0.0, 1.0, 0.15);
        let max_op = clamp_finite(self.max_opacity, 0.0, 1.0, 0.35);
        Self {
            period_secs: clamp_finite(self.period_secs, 0.2, 60.0, 3.0),
            min_opacity: min_op.min(max_op),
            max_opacity: min_op.max(max_op),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GlowLayerSpec {
    pub enabled: bool,
    pub placement: GlowPlacement,
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: ColorRef,
    pub opacity: f32,
    pub pulse: Option<GlowPulseSpec>,
}

impl Default for GlowLayerSpec {
    fn default() -> Self {
        Self {
            enabled: true,
            placement: GlowPlacement::Outer,
            x: 0.0,
            y: 0.0,
            blur: 18.0,
            spread: 1.0,
            color: ColorRef::token("surface.accent"),
            opacity: 0.26,
            pulse: None,
        }
    }
}

impl GlowLayerSpec {
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        sanitize_layer_geometry(&mut self.x, &mut self.y, &mut self.blur, &mut self.spread);
        Self {
            color: self.color.sanitized(),
            opacity: clamp_finite(self.opacity, 0.0, 1.0, 0.26),
            pulse: self.pulse.map(GlowPulseSpec::sanitized),
            ..self
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecorationTransitionSpec {
    pub enabled: bool,
    pub stiffness: Option<f32>,
    pub damping: Option<f32>,
}

impl Default for DecorationTransitionSpec {
    fn default() -> Self {
        Self {
            enabled: true,
            stiffness: None,
            damping: None,
        }
    }
}

impl DecorationTransitionSpec {
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            enabled: self.enabled,
            stiffness: self.stiffness.map(|s| clamp_finite(s, 10.0, 5000.0, 420.0)),
            damping: self.damping.map(|d| clamp_finite(d, 1.0, 500.0, 34.0)),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DecorationSpec {
    pub enabled: bool,
    pub radius: CornerRadiusSpec,
    pub borders: Vec<BorderLayerSpec>,
    pub shadows: Vec<ShadowLayerSpec>,
    pub glows: Vec<GlowLayerSpec>,
    pub transition: DecorationTransitionSpec,
}

impl Default for DecorationSpec {
    fn default() -> Self {
        Self {
            enabled: true,
            radius: CornerRadiusSpec::default(),
            borders: vec![BorderLayerSpec::default()],
            shadows: vec![ShadowLayerSpec::default()],
            glows: Vec::new(),
            transition: DecorationTransitionSpec::default(),
        }
    }
}

impl DecorationSpec {
    #[must_use]
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            radius: CornerRadiusSpec::zero(),
            borders: Vec::new(),
            shadows: Vec::new(),
            glows: Vec::new(),
            transition: DecorationTransitionSpec {
                enabled: false,
                stiffness: None,
                damping: None,
            },
        }
    }

    pub fn apply_patch(&mut self, patch: &DecorationPatch) {
        if let Some(enabled) = patch.enabled {
            self.enabled = enabled;
        }
        if let Some(radius) = patch.radius {
            self.radius = radius;
        }
        if let Some(borders) = &patch.borders {
            self.borders.clone_from(borders);
        }
        if let Some(shadows) = &patch.shadows {
            self.shadows.clone_from(shadows);
        }
        if let Some(glows) = &patch.glows {
            self.glows.clone_from(glows);
        }
        if let Some(transition) = patch.transition {
            self.transition = transition;
        }
    }

    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.radius = self.radius.sanitized();
        self.borders.truncate(MAX_DECORATION_BORDERS);
        self.borders = self
            .borders
            .into_iter()
            .map(BorderLayerSpec::sanitized)
            .collect();
        self.shadows.truncate(MAX_DECORATION_SHADOWS);
        self.shadows = self
            .shadows
            .into_iter()
            .map(ShadowLayerSpec::sanitized)
            .collect();
        self.glows.truncate(MAX_DECORATION_GLOWS);
        self.glows = self
            .glows
            .into_iter()
            .map(GlowLayerSpec::sanitized)
            .collect();
        self.transition = self.transition.sanitized();
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DecorationPatch {
    pub enabled: Option<bool>,
    pub radius: Option<CornerRadiusSpec>,
    pub borders: Option<Vec<BorderLayerSpec>>,
    pub shadows: Option<Vec<ShadowLayerSpec>>,
    pub glows: Option<Vec<GlowLayerSpec>>,
    pub transition: Option<DecorationTransitionSpec>,
}

impl DecorationPatch {
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.radius = self.radius.map(CornerRadiusSpec::sanitized);
        if let Some(mut borders) = self.borders {
            borders.truncate(MAX_DECORATION_BORDERS);
            self.borders = Some(
                borders
                    .into_iter()
                    .map(BorderLayerSpec::sanitized)
                    .collect(),
            );
        }
        if let Some(mut shadows) = self.shadows {
            shadows.truncate(MAX_DECORATION_SHADOWS);
            self.shadows = Some(
                shadows
                    .into_iter()
                    .map(ShadowLayerSpec::sanitized)
                    .collect(),
            );
        }
        if let Some(mut glows) = self.glows {
            glows.truncate(MAX_DECORATION_GLOWS);
            self.glows = Some(glows.into_iter().map(GlowLayerSpec::sanitized).collect());
        }
        self.transition = self.transition.map(DecorationTransitionSpec::sanitized);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StringMatcher {
    pattern: String,
    has_wildcard: bool,
}

impl StringMatcher {
    #[must_use]
    pub fn new(pattern: impl Into<String>) -> Self {
        let pattern = pattern.into();
        let has_wildcard = pattern.contains('*');
        Self {
            pattern,
            has_wildcard,
        }
    }

    #[must_use]
    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    #[must_use]
    pub fn matches(&self, candidate: &str) -> bool {
        if !self.has_wildcard {
            return candidate.eq_ignore_ascii_case(&self.pattern);
        }
        wildcard_match_ascii_icase(&self.pattern, candidate)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RulePredicate {
    pub focused: Option<bool>,
    pub moving: Option<bool>,
    pub grabbed: Option<bool>,
    pub drop_target: Option<bool>,
    pub floating: Option<bool>,
    pub tiled: Option<bool>,
    pub fullscreen: Option<bool>,
    pub urgent: Option<bool>,
    pub solo: Option<bool>,
    pub xwayland: Option<bool>,
    pub is_light: Option<bool>,
    pub decoration_styles: Option<Vec<DecorationStyle>>,
    pub layout_ids: Option<Vec<StringMatcher>>,
    pub app_ids: Option<Vec<StringMatcher>>,
    pub titles: Option<Vec<StringMatcher>>,
    pub workspaces: Option<Vec<u32>>,
}

impl RulePredicate {
    #[must_use]
    pub fn matches(&self, ctx: &WindowDecorationContext<'_>) -> bool {
        self.matches_interaction(ctx)
            && self.matches_placement(ctx)
            && self.matches_window_state(ctx)
            && self.matches_selectors(ctx)
    }

    fn matches_interaction(&self, ctx: &WindowDecorationContext<'_>) -> bool {
        self.focused.is_none_or(|v| v == ctx.focused)
            && self.moving.is_none_or(|v| v == ctx.moving)
            && self.grabbed.is_none_or(|v| v == ctx.grabbed)
            && self.drop_target.is_none_or(|v| v == ctx.drop_target)
    }

    fn matches_placement(&self, ctx: &WindowDecorationContext<'_>) -> bool {
        if self.floating.is_some_and(|v| v != ctx.floating) {
            return false;
        }
        let is_tiled = !ctx.floating && !ctx.fullscreen;
        self.tiled.is_none_or(|v| v == is_tiled)
            && self.fullscreen.is_none_or(|v| v == ctx.fullscreen)
    }

    fn matches_window_state(&self, ctx: &WindowDecorationContext<'_>) -> bool {
        if self.urgent.is_some_and(|v| v != ctx.urgent) {
            return false;
        }
        let is_solo = ctx.window_count == 1;
        self.solo.is_none_or(|v| v == is_solo)
            && self.xwayland.is_none_or(|v| v == ctx.xwayland)
            && self.is_light.is_none_or(|v| v == ctx.is_light)
    }

    fn matches_selectors(&self, ctx: &WindowDecorationContext<'_>) -> bool {
        if let Some(styles) = &self.decoration_styles
            && !styles.contains(&ctx.decoration_style)
        {
            return false;
        }
        let accepts = |patterns: Option<&[StringMatcher]>, value: &str| {
            patterns.is_none_or(|list| list.iter().any(|m| m.matches(value)))
        };
        accepts(self.layout_ids.as_deref(), ctx.layout_id)
            && accepts(self.app_ids.as_deref(), ctx.app_id)
            && accepts(self.titles.as_deref(), ctx.title)
            && self
                .workspaces
                .as_ref()
                .is_none_or(|ids| ids.contains(&ctx.workspace))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DecorationRule {
    pub when: RulePredicate,
    pub patch: DecorationPatch,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompiledDecorationSet {
    pub base: DecorationSpec,
    pub rules: Vec<DecorationRule>,
}

impl Default for CompiledDecorationSet {
    fn default() -> Self {
        Self::builtin_default()
    }
}

impl CompiledDecorationSet {
    #[must_use]
    pub fn evaluate(&self, ctx: &WindowDecorationContext<'_>) -> DecorationSpec {
        let mut spec = self.base.clone();
        for rule in &self.rules {
            if rule.when.matches(ctx) {
                spec.apply_patch(&rule.patch);
            }
        }
        spec.sanitized()
    }

    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.base = self.base.sanitized();
        self.rules.truncate(MAX_DECORATION_RULES);
        for rule in &mut self.rules {
            rule.patch = rule.patch.clone().sanitized();
        }
        self
    }

    #[must_use]
    pub fn builtin_default() -> Self {
        Self {
            base: DecorationSpec {
                enabled: true,
                radius: CornerRadiusSpec {
                    kind: RadiusKind::TokenScaled { scale: 2.0 },
                    continuous: true,
                    scale_with_roundness: true,
                },
                borders: vec![BorderLayerSpec::solid(1.0, "border.base")],
                shadows: vec![
                    ShadowLayerSpec {
                        y: 2.0,
                        blur: 5.0,
                        spread: -1.0,
                        color: ColorRef::rgba(Rgba::from_rgb8(0x0f, 0x18, 0x21)),
                        opacity: 0.24,
                        ..ShadowLayerSpec::default()
                    },
                    ShadowLayerSpec {
                        y: 7.0,
                        blur: 22.0,
                        spread: -1.0,
                        color: ColorRef::rgba(Rgba::from_rgb8(0x0f, 0x18, 0x21)),
                        opacity: 0.26,
                        ..ShadowLayerSpec::default()
                    },
                ],
                glows: Vec::new(),
                transition: DecorationTransitionSpec::default(),
            },
            rules: vec![
                DecorationRule::focused(),
                DecorationRule::moving(),
                DecorationRule::grabbed(),
                DecorationRule::drop_target(),
                DecorationRule::floating(),
                DecorationRule::disable_when(RulePredicate {
                    fullscreen: Some(true),
                    ..RulePredicate::default()
                }),
                DecorationRule::disable_when(RulePredicate {
                    decoration_styles: Some(vec![DecorationStyle::None]),
                    ..RulePredicate::default()
                }),
            ],
        }
    }
}

impl DecorationRule {
    fn inner_glow(token: &str, blur: f32, opacity: f32) -> GlowLayerSpec {
        GlowLayerSpec {
            enabled: true,
            placement: GlowPlacement::Inner,
            x: 0.0,
            y: 0.0,
            blur,
            spread: 0.0,
            color: ColorRef::token(token),
            opacity,
            pulse: None,
        }
    }

    fn focused() -> Self {
        DecorationRule {
            when: RulePredicate {
                focused: Some(true),
                ..RulePredicate::default()
            },
            patch: DecorationPatch {
                borders: Some(Vec::new()),
                shadows: Some(vec![
                    ShadowLayerSpec {
                        y: 2.0,
                        blur: 5.0,
                        spread: 1.0,
                        color: ColorRef::rgba(Rgba::from_rgb8(0x10, 0x1c, 0x26)),
                        opacity: 0.65,
                        ..ShadowLayerSpec::default()
                    },
                    ShadowLayerSpec {
                        y: 8.0,
                        blur: 22.0,
                        spread: 2.0,
                        color: ColorRef::rgba(Rgba::from_rgb8(0x10, 0x1c, 0x26)),
                        opacity: 0.45,
                        ..ShadowLayerSpec::default()
                    },
                ]),
                glows: Some(Vec::new()),
                ..DecorationPatch::default()
            },
        }
    }

    fn moving() -> Self {
        DecorationRule {
            when: RulePredicate {
                moving: Some(true),
                ..RulePredicate::default()
            },
            patch: DecorationPatch {
                borders: Some(vec![BorderLayerSpec::solid(1.0, "text.muted")]),
                shadows: Some(vec![
                    ShadowLayerSpec {
                        y: 1.0,
                        blur: 4.0,
                        spread: -1.0,
                        color: ColorRef::rgba(Rgba::from_rgb8(0x0f, 0x18, 0x21)),
                        opacity: 0.18,
                        ..ShadowLayerSpec::default()
                    },
                    ShadowLayerSpec {
                        y: 4.0,
                        blur: 12.0,
                        spread: -1.0,
                        color: ColorRef::rgba(Rgba::from_rgb8(0x0f, 0x18, 0x21)),
                        opacity: 0.18,
                        ..ShadowLayerSpec::default()
                    },
                ]),
                glows: Some(Vec::new()),
                ..DecorationPatch::default()
            },
        }
    }

    fn grabbed() -> Self {
        DecorationRule {
            when: RulePredicate {
                grabbed: Some(true),
                ..RulePredicate::default()
            },
            patch: DecorationPatch {
                borders: Some(vec![BorderLayerSpec::solid(2.0, "text.warning")]),
                shadows: Some(vec![
                    ShadowLayerSpec {
                        y: 4.0,
                        blur: 9.0,
                        spread: -1.0,
                        color: ColorRef::rgba(Rgba::from_rgb8(0x0f, 0x18, 0x21)),
                        opacity: 0.30,
                        ..ShadowLayerSpec::default()
                    },
                    ShadowLayerSpec {
                        y: 14.0,
                        blur: 32.0,
                        spread: -3.0,
                        color: ColorRef::rgba(Rgba::from_rgb8(0x0f, 0x18, 0x21)),
                        opacity: 0.38,
                        ..ShadowLayerSpec::default()
                    },
                ]),
                glows: Some(Vec::new()),
                ..DecorationPatch::default()
            },
        }
    }

    fn drop_target() -> Self {
        DecorationRule {
            when: RulePredicate {
                drop_target: Some(true),
                ..RulePredicate::default()
            },
            patch: DecorationPatch {
                borders: Some(vec![BorderLayerSpec::solid(3.0, "text.success")]),
                glows: Some(vec![
                    GlowLayerSpec {
                        enabled: true,
                        placement: GlowPlacement::Outer,
                        x: 0.0,
                        y: 0.0,
                        blur: 18.0,
                        spread: 1.5,
                        color: ColorRef::token("text.success"),
                        opacity: 0.30,
                        pulse: Some(GlowPulseSpec {
                            period_secs: 1.8,
                            min_opacity: 0.22,
                            max_opacity: 0.38,
                        }),
                    },
                    Self::inner_glow("text.success", 6.0, 0.16),
                ]),
                ..DecorationPatch::default()
            },
        }
    }

    fn floating() -> Self {
        DecorationRule {
            when: RulePredicate {
                floating: Some(true),
                ..RulePredicate::default()
            },
            patch: DecorationPatch {
                shadows: Some(vec![
                    ShadowLayerSpec {
                        y: 14.0,
                        blur: 30.0,
                        opacity: 0.48,
                        ..ShadowLayerSpec::default()
                    },
                    ShadowLayerSpec {
                        y: 3.0,
                        blur: 8.0,
                        opacity: 0.28,
                        ..ShadowLayerSpec::default()
                    },
                ]),
                ..DecorationPatch::default()
            },
        }
    }

    fn disable_when(when: RulePredicate) -> Self {
        Self {
            when,
            patch: DecorationPatch {
                enabled: Some(false),
                ..DecorationPatch::default()
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowDecorationContext<'a> {
    pub window_id: WindowId,
    pub focused: bool,
    pub moving: bool,
    pub grabbed: bool,
    pub drop_target: bool,
    pub floating: bool,
    pub fullscreen: bool,
    pub urgent: bool,
    pub xwayland: bool,
    pub is_light: bool,
    pub decoration_style: DecorationStyle,
    pub layout_id: &'a str,
    pub workspace: u32,
    pub window_count: usize,
    pub app_id: &'a str,
    pub title: &'a str,
    pub in_overview: bool,
    pub overview_selected: bool,
    pub overview_hovered: bool,
    pub scale: f32,
    pub tab_strip: Option<&'a TabStripSpec>,
}

impl Default for WindowDecorationContext<'_> {
    fn default() -> Self {
        Self {
            window_id: WindowId(0),
            focused: false,
            moving: false,
            grabbed: false,
            drop_target: false,
            floating: false,
            fullscreen: false,
            urgent: false,
            xwayland: false,
            is_light: false,
            decoration_style: DecorationStyle::TilingBorder,
            layout_id: crate::DEFAULT_LAYOUT_ID,
            workspace: 1,
            window_count: 1,
            app_id: "",
            title: "",
            in_overview: false,
            overview_selected: false,
            overview_hovered: false,
            scale: 1.0,
            tab_strip: None,
        }
    }
}

impl WindowDecorationContext<'_> {
    fn state_flags(&self) -> u64 {
        u64::from(self.focused)
            | (u64::from(self.grabbed) << 1)
            | (u64::from(self.drop_target) << 2)
            | (u64::from(self.floating) << 3)
            | (u64::from(self.fullscreen) << 4)
            | (u64::from(self.urgent) << 5)
            | (u64::from(self.xwayland) << 6)
            | (u64::from(self.is_light) << 7)
            | (u64::from(self.window_count == 1) << 8)
            | (u64::from(self.in_overview) << 9)
            | (u64::from(self.overview_selected) << 10)
            | (u64::from(self.overview_hovered) << 11)
            | (u64::from(self.moving) << 12)
    }

    #[must_use]
    pub fn state_fingerprint(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mix_u64 = |h: &mut u64, v: u64| {
            for b in v.to_le_bytes() {
                *h ^= u64::from(b);
                *h = h.wrapping_mul(0x0100_0000_01b3);
            }
        };
        let mix_str = |h: &mut u64, s: &str| {
            mix_u64(h, s.len() as u64);
            for &b in s.as_bytes() {
                *h ^= u64::from(b);
                *h = h.wrapping_mul(0x0100_0000_01b3);
            }
        };

        mix_u64(&mut h, self.window_id.0);
        mix_u64(&mut h, self.state_flags());
        mix_u64(
            &mut h,
            match self.decoration_style {
                DecorationStyle::None => 0,
                DecorationStyle::TilingBorder => 1,
                DecorationStyle::TabStrip => 2,
                DecorationStyle::FloatingTitlebar => 3,
            },
        );
        mix_u64(&mut h, u64::from(self.workspace));
        mix_u64(&mut h, self.window_count as u64);
        let quantized_scale = if self.scale.is_finite() {
            (self.scale.clamp(0.0, 10.0) * 1000.0).round() as u64
        } else {
            1000
        };
        mix_u64(&mut h, quantized_scale);
        if let Some(strip) = self.tab_strip {
            mix_u64(&mut h, 1);
            mix_u64(
                &mut h,
                match strip.position {
                    TabPosition::Left => 0,
                    TabPosition::Right => 1,
                    TabPosition::Top => 2,
                    TabPosition::Bottom => 3,
                },
            );
            mix_u64(&mut h, u64::from(strip.place_within_column));
            mix_u64(&mut h, strip.tabs.len() as u64);
            for tab in &strip.tabs {
                mix_u64(&mut h, tab.id.0);
                mix_u64(&mut h, u64::from(tab.active) | (u64::from(tab.urgent) << 1));
            }
        } else {
            mix_u64(&mut h, 0);
        }
        mix_str(&mut h, self.layout_id);
        mix_str(&mut h, self.app_id);
        mix_str(&mut h, self.title);
        h
    }
}

pub trait DecorationProvider {
    fn resolve(&mut self, ctx: &WindowDecorationContext<'_>, theme_revision: u64)
    -> DecorationSpec;
}

impl DecorationProvider for CompiledDecorationSet {
    fn resolve(
        &mut self,
        ctx: &WindowDecorationContext<'_>,
        _theme_revision: u64,
    ) -> DecorationSpec {
        self.evaluate(ctx)
    }
}

fn clamp_finite(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

fn wildcard_match_ascii_icase(pattern: &str, text: &str) -> bool {
    let pat = pattern.as_bytes();
    let txt = text.as_bytes();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < txt.len() {
        if pi < pat.len() && pat[pi] == b'*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if pi < pat.len() && pat[pi].eq_ignore_ascii_case(&txt[ti]) {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    pat[pi..].iter().all(|&byte| byte == b'*')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_solid_paint(spec: &DecorationSpec, token: &str) {
        assert_eq!(
            spec.borders[0].paint,
            BorderPaint::Solid(ColorRef::token(token))
        );
    }

    fn assert_drop_target_border(spec: &DecorationSpec) {
        assert_eq!(spec.borders.len(), 1);
        assert!(spec.borders[0].dash.is_none());
        assert_eq!(spec.borders[0].widths, BorderWidths::Uniform(3.0));
        assert_solid_paint(spec, "text.success");
    }

    fn assert_drop_target_glows(spec: &DecorationSpec) {
        assert_eq!(spec.glows.len(), 2);
        let outer = &spec.glows[0];
        assert_eq!(outer.placement, GlowPlacement::Outer);
        assert!(outer.pulse.is_some());
        let inner = &spec.glows[1];
        assert_eq!(inner.placement, GlowPlacement::Inner);
        assert!(inner.pulse.is_none());
    }

    #[test]
    fn builtin_default_cascade_resolves_window_states() {
        let set = CompiledDecorationSet::builtin_default();

        // Unfocused tiled window gets 1px base border + dual shadow + no glow
        let unfocused = WindowDecorationContext {
            window_id: WindowId(1),
            focused: false,
            ..WindowDecorationContext::default()
        };
        let u_spec = set.evaluate(&unfocused);
        assert!(u_spec.enabled);
        assert_eq!(u_spec.borders.len(), 1);
        assert_solid_paint(&u_spec, "border.base");
        assert_eq!(u_spec.shadows.len(), 2);
        assert!(u_spec.glows.is_empty());

        // Focused window (Everfjord default) is borderless with deeper dual shadow
        let focused = WindowDecorationContext {
            focused: true,
            ..unfocused.clone()
        };
        let f_spec = set.evaluate(&focused);
        assert!(f_spec.borders.is_empty());
        assert_eq!(f_spec.shadows.len(), 2);
        assert!(f_spec.glows.is_empty());

        // Drop target gets solid undashed accent border + breathing outer glow + inner rim glow
        let drop = WindowDecorationContext {
            drop_target: true,
            ..unfocused.clone()
        };
        let d_spec = set.evaluate(&drop);
        assert_drop_target_border(&d_spec);
        assert_drop_target_glows(&d_spec);

        // Fullscreen disables decorations cleanly
        let fs = WindowDecorationContext {
            fullscreen: true,
            ..focused
        };
        assert!(!set.evaluate(&fs).enabled);
    }

    #[test]
    fn wildcard_matcher_handles_exact_prefix_suffix_and_contains() {
        for (pattern, candidate, expected) in [
            ("firefox", "Firefox", true),
            ("firefox", "firefox-beta", false),
            ("org.kde.*", "org.kde.dolphin", true),
            ("*ghostty*", "com.mitchellh.ghostty", true),
            ("*", "anything", true),
            ("alacritty*", "foot", false),
        ] {
            assert_eq!(
                StringMatcher::new(pattern).matches(candidate),
                expected,
                "{pattern} vs {candidate}"
            );
        }
    }

    fn oversized_decoration() -> DecorationSpec {
        DecorationSpec {
            enabled: true,
            radius: CornerRadiusSpec::uniform(f32::NAN),
            borders: (0..10)
                .map(|_| BorderLayerSpec {
                    widths: BorderWidths::Uniform(999.0),
                    opacity: f32::INFINITY,
                    ..BorderLayerSpec::default()
                })
                .collect(),
            shadows: (0..10)
                .map(|_| ShadowLayerSpec {
                    blur: 999.0,
                    x: -999.0,
                    spread: 500.0,
                    ..ShadowLayerSpec::default()
                })
                .collect(),
            glows: (0..10)
                .map(|_| GlowLayerSpec {
                    blur: f32::NEG_INFINITY,
                    ..GlowLayerSpec::default()
                })
                .collect(),
            transition: DecorationTransitionSpec {
                enabled: true,
                stiffness: Some(f32::NAN),
                damping: Some(-5.0),
            },
        }
    }

    fn assert_layer_caps(spec: &DecorationSpec) {
        assert_eq!(spec.borders.len(), MAX_DECORATION_BORDERS);
        assert_eq!(spec.shadows.len(), MAX_DECORATION_SHADOWS);
        assert_eq!(spec.glows.len(), MAX_DECORATION_GLOWS);
    }

    #[test]
    fn sanitization_enforces_caps_and_clamps_non_finite_values() {
        let spec = oversized_decoration().sanitized();
        assert_layer_caps(&spec);
        assert_eq!(spec.borders[0].widths.max_width(), MAX_BORDER_WIDTH_PX);
        assert_eq!(spec.borders[0].opacity, 1.0);
        assert_clamped_shadow(&spec.shadows[0]);
        assert_eq!(spec.glows[0].blur, 0.0);
        assert_eq!(spec.radius.kind, RadiusKind::Fixed([0.0; 4]));
        assert_eq!(spec.transition.damping, Some(1.0));
    }

    fn assert_clamped_shadow(shadow: &ShadowLayerSpec) {
        assert_eq!(shadow.blur, MAX_BLUR_PX);
        assert_eq!(shadow.x, -MAX_OFFSET_PX);
        assert_eq!(shadow.spread, MAX_SPREAD_PX);
    }

    #[test]
    fn context_fingerprint_changes_on_state_mutations() {
        let base = WindowDecorationContext::default();
        let mut focused = base.clone();
        focused.focused = true;
        let mut titled = base.clone();
        titled.title = "Terminal";
        assert_ne!(base.state_fingerprint(), focused.state_fingerprint());
        assert_ne!(base.state_fingerprint(), titled.state_fingerprint());
    }
}
