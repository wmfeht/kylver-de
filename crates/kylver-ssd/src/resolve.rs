// SPDX-License-Identifier: MIT

use kylver_core::{
    BorderDashSpec, BorderLayerSpec, BorderPaint, BorderPlacement, BorderWidths, ColorRef,
    CornerRadiusSpec, DecorationSpec, GlowLayerSpec, GlowPlacement, GlowPulseSpec, GradientKind,
    MAX_BLEED_PX, RadiusKind, ShadowLayerSpec,
};
use kylver_kit::{KylverLook, to_rune_color};
use kylver_tokens::SemanticTokens;
use rune::Color;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct BleedInsets {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

impl BleedInsets {
    #[must_use]
    pub fn max(self, other: Self) -> Self {
        Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    #[must_use]
    pub const fn is_zero(self) -> bool {
        self.left == 0 && self.top == 0 && self.right == 0 && self.bottom == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedGradientStop {
    pub pos: f32,
    pub color: Color,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ResolvedBorderPaint {
    Solid(Color),
    Gradient {
        kind: GradientKind,
        angle_deg: f32,
        speed_deg_per_sec: f32,
        stops: Vec<ResolvedGradientStop>,
    },
    PlasmaLightning {
        color: Color,
        intensity: f32,
        speed: f32,
        is_light: bool,
    },
    Fire {
        color: Color,
        intensity: f32,
        speed: f32,
        is_light: bool,
    },
    LiquidMetal {
        color: Color,
        intensity: f32,
        speed: f32,
        is_light: bool,
    },
    BrushedMetal {
        color: Color,
        intensity: f32,
        is_light: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedBorderLayer {
    pub widths: [f32; 4],
    pub placement: BorderPlacement,
    pub inset: f32,
    pub paint: ResolvedBorderPaint,
    pub dash: Option<BorderDashSpec>,
    pub opacity: f32,
}

impl ResolvedBorderLayer {
    #[must_use]
    pub fn max_width(&self) -> f32 {
        self.widths[0]
            .max(self.widths[1])
            .max(self.widths[2])
            .max(self.widths[3])
            .max(0.0)
    }

    #[must_use]
    pub fn is_uniform_width(&self) -> bool {
        let w = self.widths[0];
        (self.widths[1] - w).abs() < 1e-3
            && (self.widths[2] - w).abs() < 1e-3
            && (self.widths[3] - w).abs() < 1e-3
    }

    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.opacity > 1e-4 && self.max_width() > 0.01
    }

    #[must_use]
    pub fn is_underlay_fx(&self) -> bool {
        self.dash.is_none() && matches!(self.paint, ResolvedBorderPaint::Fire { .. })
    }

    #[must_use]
    pub fn is_compositor_brushed_metal(&self) -> bool {
        self.dash.is_none() && matches!(self.paint, ResolvedBorderPaint::BrushedMetal { .. })
    }

    #[must_use]
    pub(crate) fn effective_widths(&self) -> [f32; 4] {
        if self.dash.is_none() {
            let w = self.max_width();
            if w > 0.01 {
                if matches!(self.paint, ResolvedBorderPaint::LiquidMetal { .. }) {
                    return [w.clamp(3.0, 16.0); 4];
                }
                if matches!(self.paint, ResolvedBorderPaint::BrushedMetal { .. }) {
                    return [w.clamp(2.0, 16.0); 4];
                }
            }
        }
        self.widths
    }

    #[must_use]
    pub fn outward_extent(&self) -> [f32; 4] {
        if self.dash.is_none() {
            match self.paint {
                ResolvedBorderPaint::PlasmaLightning { .. } => {
                    let reach = (56.0 + self.max_width() * 2.2).clamp(60.0, 92.0);
                    return [reach; 4];
                }
                ResolvedBorderPaint::Fire { .. } => {
                    let top = (62.0 + self.max_width() * 2.0).clamp(64.0, 94.0);
                    return [24.0, top, 24.0, 0.0];
                }
                _ => {}
            }
        }
        let [t, r, b, l] = self.effective_widths();
        let factor = match self.placement {
            BorderPlacement::Outside => 1.0,
            BorderPlacement::Center => 0.5,
            BorderPlacement::Inside => 0.0,
        };
        [
            (l * factor - self.inset).max(0.0),
            (t * factor - self.inset).max(0.0),
            (r * factor - self.inset).max(0.0),
            (b * factor - self.inset).max(0.0),
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedShadowLayer {
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
    pub opacity: f32,
    pub punch_out: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedGlowLayer {
    pub placement: GlowPlacement,
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
    pub opacity: f32,
    pub pulse: Option<GlowPulseSpec>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedDecoration {
    pub enabled: bool,
    pub radii: [f32; 4],
    pub continuous_corners: bool,
    pub borders: Vec<ResolvedBorderLayer>,
    pub shadows: Vec<ResolvedShadowLayer>,
    pub glows: Vec<ResolvedGlowLayer>,
    pub transition_enabled: bool,
    pub spring_stiffness: f32,
    pub spring_damping: f32,
}

impl ResolvedDecoration {
    #[must_use]
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            radii: [0.0; 4],
            continuous_corners: false,
            borders: Vec::new(),
            shadows: Vec::new(),
            glows: Vec::new(),
            transition_enabled: false,
            spring_stiffness: 420.0,
            spring_damping: 34.0,
        }
    }

    #[must_use]
    pub const fn client_radii(&self) -> [f32; 4] {
        if self.enabled { self.radii } else { [0.0; 4] }
    }

    #[must_use]
    pub fn has_continuous_animation(&self) -> bool {
        if !self.enabled {
            return false;
        }
        let border_anim = self.borders.iter().any(border_layer_is_animated);
        let glow_anim = self
            .glows
            .iter()
            .any(|g| g.opacity > 1e-4 && g.pulse.is_some());
        border_anim || glow_anim
    }

    #[must_use]
    pub fn underlay_bleed(&self) -> BleedInsets {
        if !self.enabled {
            return BleedInsets::default();
        }
        let mut l = 0.0_f32;
        let mut t = 0.0_f32;
        let mut r = 0.0_f32;
        let mut b = 0.0_f32;

        let mut grow = |x: f32, y: f32, blur: f32, spread: f32| {
            let reach = (blur.max(0.0) * 1.5 + spread.max(0.0) + 2.0).max(0.0);
            l = l.max(reach - x);
            r = r.max(reach + x);
            t = t.max(reach - y);
            b = b.max(reach + y);
        };

        for s in self.visible_shadows() {
            grow(s.x, s.y, s.blur, s.spread);
        }
        for g in self.visible_glows(GlowPlacement::Outer) {
            grow(g.x, g.y, g.blur, g.spread);
        }
        for border in self.visible_underlay_borders() {
            let [el, et, er, eb] = border.outward_extent();
            l = l.max(pad_nonzero(el));
            t = t.max(pad_nonzero(et));
            r = r.max(pad_nonzero(er));
            b = b.max(pad_nonzero(eb));
        }

        BleedInsets {
            left: l.clamp(0.0, MAX_BLEED_PX).ceil() as u32,
            top: t.clamp(0.0, MAX_BLEED_PX).ceil() as u32,
            right: r.clamp(0.0, MAX_BLEED_PX).ceil() as u32,
            bottom: b.clamp(0.0, MAX_BLEED_PX).ceil() as u32,
        }
    }

    #[must_use]
    pub fn overlay_bleed(&self) -> BleedInsets {
        if !self.enabled {
            return BleedInsets::default();
        }
        let mut l = 0.0_f32;
        let mut t = 0.0_f32;
        let mut r = 0.0_f32;
        let mut b = 0.0_f32;

        for border in self.visible_overlay_borders() {
            let [el, et, er, eb] = border.outward_extent();
            // +1px anti-aliasing guard around outer border rings
            l = l.max(el + 1.0);
            t = t.max(et + 1.0);
            r = r.max(er + 1.0);
            b = b.max(eb + 1.0);
        }

        BleedInsets {
            left: l.clamp(0.0, MAX_BLEED_PX).ceil() as u32,
            top: t.clamp(0.0, MAX_BLEED_PX).ceil() as u32,
            right: r.clamp(0.0, MAX_BLEED_PX).ceil() as u32,
            bottom: b.clamp(0.0, MAX_BLEED_PX).ceil() as u32,
        }
    }

    fn visible_shadows(&self) -> impl Iterator<Item = &ResolvedShadowLayer> {
        self.shadows.iter().filter(|s| s.opacity > 1e-4)
    }

    fn visible_glows(&self, placement: GlowPlacement) -> impl Iterator<Item = &ResolvedGlowLayer> {
        self.glows
            .iter()
            .filter(move |g| g.placement == placement && g.opacity > 1e-4)
    }

    pub(crate) fn visible_underlay_borders(&self) -> impl Iterator<Item = &ResolvedBorderLayer> {
        self.borders
            .iter()
            .filter(|b| b.is_visible() && b.is_underlay_fx())
    }

    pub(crate) fn visible_overlay_borders(&self) -> impl Iterator<Item = &ResolvedBorderLayer> {
        self.borders
            .iter()
            .filter(|b| b.is_visible() && !b.is_underlay_fx() && !b.is_compositor_brushed_metal())
    }

    pub(crate) fn visible_brushed_metal_borders(
        &self,
    ) -> impl Iterator<Item = &ResolvedBorderLayer> {
        self.borders
            .iter()
            .filter(|b| b.is_visible() && b.is_compositor_brushed_metal())
    }

    #[must_use]
    pub fn has_underlay(&self) -> bool {
        if !self.enabled {
            return false;
        }
        self.visible_shadows().next().is_some()
            || self.visible_glows(GlowPlacement::Outer).next().is_some()
            || self.visible_underlay_borders().next().is_some()
    }

    #[must_use]
    pub fn has_overlay(&self) -> bool {
        if !self.enabled {
            return false;
        }
        self.visible_overlay_borders().next().is_some()
            || self.visible_glows(GlowPlacement::Inner).next().is_some()
    }
}

#[must_use]
pub fn resolve_spec(
    spec: &DecorationSpec,
    tokens: &SemanticTokens,
    look: &KylverLook,
) -> ResolvedDecoration {
    if !spec.enabled {
        return ResolvedDecoration::disabled();
    }

    let radii = resolve_radii(spec.radius, tokens);

    let borders = spec
        .borders
        .iter()
        .filter(|b| b.enabled && b.opacity > 1e-4 && b.widths.max_width() > 0.01)
        .map(|b| resolve_border(b, look))
        .collect();

    let shadows = spec
        .shadows
        .iter()
        .filter(|s| s.enabled && s.opacity > 1e-4)
        .map(|s| resolve_shadow(s, look))
        .collect();

    let glows = spec
        .glows
        .iter()
        .filter(|g| g.enabled && g.opacity > 1e-4)
        .map(|g| resolve_glow(g, look))
        .collect();

    let motion = tokens.motion.normalized();
    ResolvedDecoration {
        enabled: true,
        radii,
        continuous_corners: spec.radius.continuous,
        borders,
        shadows,
        glows,
        transition_enabled: spec.transition.enabled && motion.animations_enabled,
        spring_stiffness: spec.transition.stiffness.unwrap_or(motion.spring_stiffness),
        spring_damping: spec.transition.damping.unwrap_or(motion.spring_damping),
    }
}

fn resolve_radii(spec: CornerRadiusSpec, tokens: &SemanticTokens) -> [f32; 4] {
    let raw = match spec.kind {
        RadiusKind::Fixed(r) => r,
        RadiusKind::TokenScaled { scale } => [tokens.base_radius * scale; 4],
    };
    raw.map(|r| {
        if spec.scale_with_roundness {
            tokens.scaled_radius(r)
        } else {
            r.max(0.0)
        }
    })
}

fn resolve_border(spec: &BorderLayerSpec, look: &KylverLook) -> ResolvedBorderLayer {
    let widths = match spec.widths {
        BorderWidths::Uniform(w) => [w; 4],
        BorderWidths::Sides {
            top,
            right,
            bottom,
            left,
        } => [top, right, bottom, left],
    };

    let paint = match &spec.paint {
        BorderPaint::Solid(c) => ResolvedBorderPaint::Solid(resolve_color(c, look)),
        BorderPaint::PlasmaLightning(p) => ResolvedBorderPaint::PlasmaLightning {
            color: resolve_color(&p.color, look),
            intensity: p.intensity,
            speed: p.speed,
            is_light: look.is_light,
        },
        BorderPaint::Fire(f) => ResolvedBorderPaint::Fire {
            color: resolve_color(&f.color, look),
            intensity: f.intensity,
            speed: f.speed,
            is_light: look.is_light,
        },
        BorderPaint::LiquidMetal(m) => ResolvedBorderPaint::LiquidMetal {
            color: resolve_color(&m.color, look),
            intensity: m.intensity,
            speed: m.speed,
            is_light: look.is_light,
        },
        BorderPaint::BrushedMetal(b) => ResolvedBorderPaint::BrushedMetal {
            color: resolve_color(&b.color, look),
            intensity: b.intensity,
            is_light: look.is_light,
        },
        BorderPaint::Gradient(g) => ResolvedBorderPaint::Gradient {
            kind: g.kind,
            angle_deg: g.angle_deg,
            speed_deg_per_sec: g.speed_deg_per_sec,
            stops: g
                .stops
                .iter()
                .map(|s| ResolvedGradientStop {
                    pos: s.pos,
                    color: resolve_color(&s.color, look),
                })
                .collect(),
        },
    };

    ResolvedBorderLayer {
        widths,
        placement: spec.placement,
        inset: spec.inset,
        paint,
        dash: spec.dash,
        opacity: spec.opacity.clamp(0.0, 1.0),
    }
}

fn resolve_effect(
    blur: f32,
    color: &ColorRef,
    opacity: f32,
    look: &KylverLook,
) -> (f32, Color, f32) {
    (
        blur.max(0.0),
        resolve_color(color, look),
        opacity.clamp(0.0, 1.0),
    )
}

fn resolve_shadow(spec: &ShadowLayerSpec, look: &KylverLook) -> ResolvedShadowLayer {
    let (blur, color, opacity) = resolve_effect(spec.blur, &spec.color, spec.opacity, look);
    ResolvedShadowLayer {
        x: spec.x,
        y: spec.y,
        blur,
        spread: spec.spread,
        color,
        opacity,
        punch_out: spec.punch_out,
    }
}

fn resolve_glow(spec: &GlowLayerSpec, look: &KylverLook) -> ResolvedGlowLayer {
    let (blur, color, opacity) = resolve_effect(spec.blur, &spec.color, spec.opacity, look);
    ResolvedGlowLayer {
        placement: spec.placement,
        x: spec.x,
        y: spec.y,
        blur,
        spread: spec.spread,
        color,
        opacity,
        pulse: spec.pulse,
    }
}

#[must_use]
pub fn resolve_color(color_ref: &ColorRef, look: &KylverLook) -> Color {
    match color_ref {
        ColorRef::Rgba(rgba) => to_rune_color(*rgba),
        ColorRef::Token {
            name,
            alpha,
            lighten,
        } => {
            let mut base = lookup_token_color(name, look);
            if lighten.abs() > 1e-4 {
                let [l, a, b, orig_a] = base.to_oklab();
                if [l, a, b].into_iter().all(f32::is_finite) {
                    base = Color::from_oklab([(l + lighten).clamp(0.0, 1.0), a, b, orig_a]);
                }
            }
            if let Some(a) = alpha {
                base = base.alpha(a.clamp(0.0, 1.0));
            }
            base
        }
    }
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

fn pad_nonzero(v: f32) -> f32 {
    if v > 0.0 { v + 1.0 } else { 0.0 }
}

fn border_layer_is_animated(layer: &ResolvedBorderLayer) -> bool {
    if layer.opacity <= 1e-4 || layer.max_width() <= 0.01 {
        return false;
    }
    if let Some(dash) = layer.dash {
        return dash.speed.abs() > 1e-3;
    }
    match layer.paint {
        ResolvedBorderPaint::Gradient {
            speed_deg_per_sec, ..
        } => speed_deg_per_sec.abs() > 1e-3,
        ResolvedBorderPaint::PlasmaLightning {
            intensity, speed, ..
        }
        | ResolvedBorderPaint::Fire {
            intensity, speed, ..
        }
        | ResolvedBorderPaint::LiquidMetal {
            intensity, speed, ..
        } => intensity > 1e-4 && speed.abs() > 1e-3,
        ResolvedBorderPaint::Solid(_) | ResolvedBorderPaint::BrushedMetal { .. } => false,
    }
}
