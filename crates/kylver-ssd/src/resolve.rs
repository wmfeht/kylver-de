// SPDX-License-Identifier: MIT

//! Semantic token resolution, parametric roundness scaling, and outward bleed computation for
//! declarative [`kylver_core::DecorationSpec`]s.

use kylver_core::{
    BorderDashSpec, BorderLayerSpec, BorderPaint, BorderPlacement, BorderWidths, ColorRef,
    CornerRadiusSpec, DecorationSpec, GlowLayerSpec, GlowPlacement, GlowPulseSpec, GradientKind,
    MAX_BLEED_PX, RadiusKind, ShadowLayerSpec,
};
use kylver_kit::{KylverLook, to_rune_color};
use kylver_tokens::SemanticTokens;
use rune::Color;

/// Outward pixel bleed required around a window's logical client rectangle so borders, shadows,
/// and outer glows render without clipping.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct BleedInsets {
    /// Leftward bleed in integer logical pixels.
    pub left: u32,
    /// Upward bleed in integer logical pixels.
    pub top: u32,
    /// Rightward bleed in integer logical pixels.
    pub right: u32,
    /// Downward bleed in integer logical pixels.
    pub bottom: u32,
}

impl BleedInsets {
    /// Returns the union (element-wise maximum) of two bleed regions.
    #[must_use]
    pub fn max(self, other: Self) -> Self {
        Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    /// Returns `true` if all four bleed margins are zero.
    #[must_use]
    pub const fn is_zero(self) -> bool {
        self.left == 0 && self.top == 0 && self.right == 0 && self.bottom == 0
    }
}

/// Concrete gradient stop with linear [`rune::Color`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedGradientStop {
    /// Normalized stop position in `[0.0, 1.0]`.
    pub pos: f32,
    /// Resolved linear Rune color.
    pub color: Color,
}

/// Concrete resolved paint for a border ring.
#[derive(Debug, Clone, PartialEq)]
pub enum ResolvedBorderPaint {
    /// Solid linear color.
    Solid(Color),
    /// Multi-stop linear or conic gradient.
    Gradient {
        /// Linear or conic gradient mode.
        kind: GradientKind,
        /// Base angle in degrees.
        angle_deg: f32,
        /// Optional continuous rotation speed in degrees per second.
        speed_deg_per_sec: f32,
        /// Ordered gradient stops (`2..=8`).
        stops: Vec<ResolvedGradientStop>,
    },
}

/// Concrete resolved border ring ready for spring blending and Rune compilation.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedBorderLayer {
    /// Per-side `[top, right, bottom, left]` widths in logical pixels.
    pub widths: [f32; 4],
    /// Alignment relative to the client rectangle.
    pub placement: BorderPlacement,
    /// Radial inset offset in logical pixels.
    pub inset: f32,
    /// Resolved solid or gradient paint.
    pub paint: ResolvedBorderPaint,
    /// Optional dashed stroke parameters.
    pub dash: Option<BorderDashSpec>,
    /// Ring opacity in `[0.0, 1.0]`.
    pub opacity: f32,
}

impl ResolvedBorderLayer {
    /// Returns the widest edge stroke width.
    #[must_use]
    pub fn max_width(&self) -> f32 {
        self.widths[0]
            .max(self.widths[1])
            .max(self.widths[2])
            .max(self.widths[3])
            .max(0.0)
    }

    /// Returns `true` if all four edges share the same width.
    #[must_use]
    pub fn is_uniform_width(&self) -> bool {
        let w = self.widths[0];
        (self.widths[1] - w).abs() < 1e-3
            && (self.widths[2] - w).abs() < 1e-3
            && (self.widths[3] - w).abs() < 1e-3
    }

    /// Computes `[left, top, right, bottom]` outward expansion past the client rectangle.
    #[must_use]
    pub fn outward_extent(&self) -> [f32; 4] {
        let [t, r, b, l] = self.widths;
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

/// Concrete resolved drop shadow layer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedShadowLayer {
    /// Horizontal offset in logical pixels.
    pub x: f32,
    /// Vertical offset in logical pixels.
    pub y: f32,
    /// Gaussian blur radius in logical pixels.
    pub blur: f32,
    /// Spread radius in logical pixels.
    pub spread: f32,
    /// Linear shadow base color.
    pub color: Color,
    /// Effective shadow opacity in `[0.0, 1.0]`.
    pub opacity: f32,
    /// Whether the window interior is punched out for translucent windows.
    pub punch_out: bool,
}

/// Concrete resolved outer or inner glow layer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedGlowLayer {
    /// Outer halo vs. inner rim placement.
    pub placement: GlowPlacement,
    /// Horizontal offset in logical pixels.
    pub x: f32,
    /// Vertical offset in logical pixels.
    pub y: f32,
    /// Gaussian blur radius in logical pixels.
    pub blur: f32,
    /// Spread radius in logical pixels.
    pub spread: f32,
    /// Linear glow base color.
    pub color: Color,
    /// Base glow opacity in `[0.0, 1.0]`.
    pub opacity: f32,
    /// Optional breathing pulse specification.
    pub pulse: Option<GlowPulseSpec>,
}

/// Concrete, token-resolved window decoration ready for animation and Rune compilation.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedDecoration {
    /// Master enable flag.
    pub enabled: bool,
    /// Resolved per-corner `[tl, tr, br, bl]` logical radii after applying theme roundness.
    pub radii: [f32; 4],
    /// Whether corners use Rune's continuous squircle curve.
    pub continuous_corners: bool,
    /// Active resolved border rings.
    pub borders: Vec<ResolvedBorderLayer>,
    /// Active resolved drop shadows.
    pub shadows: Vec<ResolvedShadowLayer>,
    /// Active resolved outer and inner glows.
    pub glows: Vec<ResolvedGlowLayer>,
    /// Spring transition enable flag.
    pub transition_enabled: bool,
    /// Resolved spring stiffness.
    pub spring_stiffness: f32,
    /// Resolved spring damping.
    pub spring_damping: f32,
}

impl ResolvedDecoration {
    /// Empty disabled resolved decoration.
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

    /// Returns the client surface rounding radii (`[0; 4]` when decorations are disabled).
    #[must_use]
    pub const fn client_radii(&self) -> [f32; 4] {
        if self.enabled { self.radii } else { [0.0; 4] }
    }

    /// Returns `true` if any enabled border or glow has continuous time-driven animation.
    #[must_use]
    pub fn has_continuous_animation(&self) -> bool {
        if !self.enabled {
            return false;
        }
        let border_anim = self.borders.iter().any(|b| {
            let dash_anim = b.dash.is_some_and(|d| d.speed.abs() > 1e-3);
            let grad_anim = matches!(
                b.paint,
                ResolvedBorderPaint::Gradient {
                    speed_deg_per_sec,
                    ..
                } if speed_deg_per_sec.abs() > 1e-3
            );
            b.opacity > 1e-4 && (dash_anim || grad_anim)
        });
        let glow_anim = self
            .glows
            .iter()
            .any(|g| g.opacity > 1e-4 && g.pulse.is_some());
        border_anim || glow_anim
    }

    /// Computes outward bleed margins for the underlay pass (shadows + outer glows).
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

        BleedInsets {
            left: l.clamp(0.0, MAX_BLEED_PX).ceil() as u32,
            top: t.clamp(0.0, MAX_BLEED_PX).ceil() as u32,
            right: r.clamp(0.0, MAX_BLEED_PX).ceil() as u32,
            bottom: b.clamp(0.0, MAX_BLEED_PX).ceil() as u32,
        }
    }

    /// Computes outward bleed margins for the overlay pass (borders + inner glows).
    #[must_use]
    pub fn overlay_bleed(&self) -> BleedInsets {
        if !self.enabled {
            return BleedInsets::default();
        }
        let mut l = 0.0_f32;
        let mut t = 0.0_f32;
        let mut r = 0.0_f32;
        let mut b = 0.0_f32;

        for border in &self.borders {
            if border.opacity <= 1e-4 || border.max_width() <= 0.0 {
                continue;
            }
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

    /// Returns `true` if the underlay pass has at least one visible shadow or outer glow.
    #[must_use]
    pub fn has_underlay(&self) -> bool {
        if !self.enabled {
            return false;
        }
        self.visible_shadows().next().is_some()
            || self.visible_glows(GlowPlacement::Outer).next().is_some()
    }

    /// Returns `true` if the overlay pass has at least one visible border or inner glow.
    #[must_use]
    pub fn has_overlay(&self) -> bool {
        if !self.enabled {
            return false;
        }
        self.borders
            .iter()
            .any(|b| b.opacity > 1e-4 && b.max_width() > 0.01)
            || self.visible_glows(GlowPlacement::Inner).next().is_some()
    }
}

/// Resolves a pure-Rust declarative [`DecorationSpec`] against live [`SemanticTokens`] and
/// [`KylverLook`].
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

/// Resolves a [`ColorRef`] into a linear [`rune::Color`] using [`KylverLook`].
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
