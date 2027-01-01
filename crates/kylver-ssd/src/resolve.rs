// SPDX-License-Identifier: MIT

use kylver_core::ColorRef;
pub use kylver_core::{MAX_DECORATION_GRADIENT_STOPS, PLASMA_EFFECT_MARK_BASE};
use kylver_kit::{KylverLook, to_rune_color};
pub use kylver_tokens::{BorderPlacement, GlowPlacement};
use rune::Color;

pub const MAX_BLEED_PX: f32 = 96.0;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum GradientKind {
    #[default]
    Linear,
    Conic,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BorderDashSpec {
    pub dash: f32,
    pub gap: f32,
    pub phase: f32,
    pub speed: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlowPulseSpec {
    pub period_secs: f32,
    pub min_opacity: f32,
    pub max_opacity: f32,
}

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
    pub(crate) fn effective_widths(&self) -> [f32; 4] {
        if self.dash.is_none() && matches!(self.paint, ResolvedBorderPaint::LiquidMetal { .. }) {
            let w = self.max_width();
            if w > 0.01 {
                return [w.clamp(3.0, 16.0); 4];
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
            .filter(|b| b.is_visible() && !b.is_underlay_fx())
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
        ResolvedBorderPaint::Solid(_) => false,
    }
}
