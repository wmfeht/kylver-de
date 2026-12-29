// SPDX-License-Identifier: MIT

use kylver_tokens::{SemanticTokens, SurfaceEffectsTokens, TransparencyTokens, clamp_roundness};
use rune::{Color, El, Shadow, TextStyle};
use rune_kit::{Kit, Radius};

use crate::clamp_unit;
use crate::icons::{self, IconName};

mod bar_bg;
mod palette;

#[inline]
const fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

#[inline]
const fn finite_non_neg(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

pub const BASE_RADIUS: Radius = Radius {
    xs: 3.0,
    sm: 5.0,
    md: 6.0,
    lg: 9.0,
    xl: 14.0,
};

pub const OVERLAY_ALPHA_FLOOR_FROSTED: f32 = 0.0;

pub const OVERLAY_ALPHA_FLOOR_PLAIN: f32 = 0.0;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Families {
    pub sans: String,
    pub mono: String,
}

impl Default for Families {
    fn default() -> Self {
        let tokens = SemanticTokens::dark_default();
        Self {
            sans: tokens.typography.sans,
            mono: tokens.typography.mono,
        }
    }
}

impl Families {
    #[must_use]
    pub fn new(sans: impl Into<String>, mono: impl Into<String>) -> Self {
        Self {
            sans: sans.into(),
            mono: mono.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Space {
    pub xxs: f32,
    pub xs: f32,
    pub sm: f32,
    pub md: f32,
    pub lg: f32,
    pub xl: f32,
    pub xxl: f32,
    pub bar_height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ramp {
    pub title: TextStyle,
    pub heading: TextStyle,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fills {
    pub muted: Color,
    pub highlight: Color,
    pub panel_scrim: Color,
    pub tile: Color,
    pub folder_header: Color,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transparency {
    pub enabled: bool,
    pub surface_opacity: f32,
    pub raised_opacity: f32,
    pub overlay_opacity: f32,
    pub frosted_glass: bool,
    pub backdrop_blur: f32,
    pub frost_border: Color,
}

impl Default for Transparency {
    fn default() -> Self {
        Self::disabled()
    }
}

impl Transparency {
    #[must_use]
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            surface_opacity: 1.0,
            raised_opacity: 1.0,
            overlay_opacity: 1.0,
            frosted_glass: false,
            backdrop_blur: 0.0,
            frost_border: Color::TRANSPARENT,
        }
    }

    #[must_use]
    pub fn from_tokens(tokens: &TransparencyTokens, is_light: bool, focused: bool) -> Self {
        let norm = tokens.normalized();
        if norm.enabled == Some(false) {
            return Self::disabled();
        }
        let focus_mult = if focused {
            1.0
        } else {
            norm.unfocused_multiplier
        };

        let bg_trans = ((1.0 - norm.surface_opacity) * focus_mult).clamp(0.0, 1.0);
        let raised_trans = ((1.0 - norm.raised_opacity) * focus_mult).clamp(0.0, 1.0);
        let surface_opacity = (1.0 - bg_trans).clamp(0.0, 1.0);
        let raised_opacity = (1.0 - raised_trans).clamp(0.0, 1.0);

        let enabled = surface_opacity < 0.999 || raised_opacity < 0.999 || norm.frosted_glass;
        if !enabled {
            return Self::disabled();
        }

        let floor = if norm.frosted_glass {
            OVERLAY_ALPHA_FLOOR_FROSTED
        } else {
            OVERLAY_ALPHA_FLOOR_PLAIN
        };
        let overlay_opacity = surface_opacity
            .min(raised_opacity)
            .max(floor)
            .clamp(0.0, 1.0);
        let (backdrop_blur, frost_border) = if norm.frosted_glass {
            let rim = Color {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: if is_light { 0.45 } else { 0.16 },
            };
            (norm.backdrop_blur, rim)
        } else {
            (0.0, Color::TRANSPARENT)
        };

        Self {
            enabled: true,
            surface_opacity,
            raised_opacity,
            overlay_opacity,
            frosted_glass: norm.frosted_glass,
            backdrop_blur,
            frost_border,
        }
    }

    #[must_use]
    pub fn frosted_border(self, border: Color) -> Color {
        let base_a = clamp_unit(border.a, 1.0);
        if !self.frosted_glass {
            return Color {
                a: base_a,
                ..border
            };
        }
        let [l, a, b, _] = border.to_oklab();
        let lifted_l = if l.is_finite() {
            (l + 0.06).clamp(0.0, 1.0)
        } else {
            0.06
        };
        let safe_a = finite_or(a, 0.0);
        let safe_b = finite_or(b, 0.0);
        let rim_a = clamp_unit(self.frost_border.a, 0.0);
        Color::from_oklab([lifted_l, safe_a, safe_b, base_a.max(rim_a)])
    }

    #[must_use]
    pub fn panel_fill(self, base: Color) -> Color {
        if !self.enabled {
            return Color { a: 1.0, ..base };
        }
        let base_a = clamp_unit(base.a, 1.0);
        let factor = clamp_unit(self.overlay_opacity, 1.0);
        Color {
            a: clamp_unit(base_a * factor, 1.0),
            ..base
        }
    }

    #[must_use]
    pub const fn overlay_color(self, color: Color) -> Color {
        if self.enabled {
            Color {
                a: clamp_unit(self.overlay_opacity, 1.0),
                ..color
            }
        } else {
            Color {
                a: clamp_unit(color.a, 1.0),
                ..color
            }
        }
    }

    #[must_use]
    pub const fn opaque(self, color: Color) -> Color {
        if self.enabled {
            Color { a: 1.0, ..color }
        } else {
            Color {
                a: clamp_unit(color.a, 1.0),
                ..color
            }
        }
    }

    #[must_use]
    pub fn apply_backdrop(self, el: El) -> El {
        if self.frosted_glass && finite_non_neg(self.backdrop_blur) > 0.0 {
            el.backdrop_blur(self.backdrop_blur)
        } else {
            el
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceEffects {
    pub glow_on: bool,
    pub glow_color: Color,
    pub glow_opacity: f32,
    pub glow_blur: f32,
    pub glow_spread: f32,
    pub glow_offset_x: f32,
    pub glow_offset_y: f32,
    pub bar_glow: bool,
    pub shadow_on: bool,
    pub shadow_color: Color,
    pub shadow_opacity: f32,
    pub shadow_blur: f32,
    pub shadow_spread: f32,
    pub shadow_offset_x: f32,
    pub shadow_offset_y: f32,
    pub bar_shadow: bool,
    pub bar_border: bool,
    pub panel_border: bool,
    pub panel_border_color: Option<Color>,
    pub panel_border_width: Option<f32>,
    pub bar_decoration_effects: bool,
    pub shell_inherit_decorations: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ShellBorderPaint {
    Solid(Color),
    Gradient { top: Color, bottom: Color },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShellBorderDash {
    pub dash: f32,
    pub gap: f32,
    pub phase: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShellBorderSpec {
    pub widths: [f32; 4],
    pub paint: ShellBorderPaint,
    pub dash: Option<ShellBorderDash>,
}

impl ShellBorderSpec {
    #[must_use]
    pub fn max_width(&self) -> f32 {
        self.widths
            .into_iter()
            .map(finite_non_neg)
            .fold(0.0_f32, f32::max)
    }

    #[must_use]
    pub fn is_uniform(&self) -> bool {
        let w = finite_non_neg(self.widths[0]);
        (finite_non_neg(self.widths[1]) - w).abs() < 1e-3
            && (finite_non_neg(self.widths[2]) - w).abs() < 1e-3
            && (finite_non_neg(self.widths[3]) - w).abs() < 1e-3
    }

    #[must_use]
    pub fn apply_to(&self, mut el: El) -> El {
        let max_w = self.max_width();
        if max_w <= 0.0 {
            return el;
        }
        el = match self.paint {
            ShellBorderPaint::Solid(color) if self.is_uniform() => el.border(max_w, color),
            ShellBorderPaint::Solid(color) => {
                el.border_sides(self.widths.map(finite_non_neg), color)
            }
            ShellBorderPaint::Gradient { top, bottom } => el.border_gradient(max_w, top, bottom),
        };
        match self.dash {
            Some(dash) => dash.apply_to(el),
            None => el,
        }
    }
}

impl ShellBorderDash {
    fn apply_to(self, el: El) -> El {
        let dash = finite_non_neg(self.dash);
        let gap = finite_non_neg(self.gap);
        if dash > 0.0 && gap > 0.0 {
            el.border_dash(dash, gap)
                .border_dash_phase(finite_or(self.phase, 0.0))
        } else {
            el
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShellShadowSpec {
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
    pub inset: bool,
}

impl ShellShadowSpec {
    #[must_use]
    pub fn to_rune_shadow(self) -> Shadow {
        Shadow {
            x: finite_or(self.x, 0.0),
            y: finite_or(self.y, 0.0),
            blur: finite_non_neg(self.blur),
            spread: finite_or(self.spread, 0.0),
            color: Color {
                a: clamp_unit(self.color.a, 0.0),
                ..self.color
            },
            inset: self.inset,
        }
    }

    #[must_use]
    pub fn outward_bleed_px(self) -> f32 {
        if self.inset || clamp_unit(self.color.a, 0.0) <= 1e-4 {
            return 0.0;
        }
        shadow_extent(self.blur, self.spread, self.x, self.y).max(0.0)
    }
}

fn shadow_extent(blur: f32, spread: f32, x: f32, y: f32) -> f32 {
    let ox = finite_or(x, 0.0).abs();
    let oy = finite_or(y, 0.0).abs();
    finite_non_neg(blur) * 1.5 + finite_non_neg(spread) + ox.max(oy)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShellDecorationChrome {
    pub pack_id: String,
    pub corner_radius: Option<f32>,
    pub border: Option<ShellBorderSpec>,
    pub shadows: Vec<ShellShadowSpec>,
    pub glows: Vec<ShellShadowSpec>,
    pub reduced_motion: bool,
}

impl ShellDecorationChrome {
    #[must_use]
    pub fn has_visible_effects(&self) -> bool {
        self.shadows
            .iter()
            .chain(self.glows.iter())
            .any(|layer| clamp_unit(layer.color.a, 0.0) > 1e-4)
    }

    #[must_use]
    pub fn max_bleed_px(&self) -> f32 {
        let mut max_ext = 0.0_f32;
        for layer in self.shadows.iter().chain(self.glows.iter()) {
            max_ext = max_ext.max(layer.outward_bleed_px());
        }
        max_ext.ceil().clamp(0.0, 64.0)
    }

    #[must_use]
    pub fn apply_effects_to(&self, mut el: El) -> El {
        for layer in self.shadows.iter().rev().chain(self.glows.iter().rev()) {
            if clamp_unit(layer.color.a, 0.0) > 1e-4 {
                el = el.box_shadow(layer.to_rune_shadow());
            }
        }
        el
    }
}

impl SurfaceEffects {
    pub const DEFAULT_GLOW_OPACITY: f32 = 0.20;

    #[must_use]
    pub fn from_tokens(tokens: &SurfaceEffectsTokens, accent: Color, is_light: bool) -> Self {
        let norm = tokens.normalized();
        let glow_on = norm
            .glow_enabled
            .unwrap_or(!is_light && norm.glow_blur > 0.0);
        let shadow_on = norm.shadow_enabled.unwrap_or(norm.shadow_blur > 0.0);
        Self {
            glow_on,
            glow_color: accent,
            glow_opacity: if is_light {
                0.12
            } else {
                Self::DEFAULT_GLOW_OPACITY
            },
            glow_blur: norm.glow_blur,
            glow_spread: norm.glow_spread,
            glow_offset_x: 0.0,
            glow_offset_y: 0.0,
            bar_glow: norm.bar_glow,
            shadow_on,
            shadow_color: Color::BLACK,
            shadow_opacity: if is_light { 0.22 } else { 0.45 },
            shadow_blur: norm.shadow_blur,
            shadow_spread: norm.shadow_spread,
            shadow_offset_x: 0.0,
            shadow_offset_y: norm.shadow_offset_y,
            bar_shadow: norm.bar_shadow,
            bar_border: norm.bar_border,
            panel_border: norm.panel_border,
            panel_border_color: None,
            panel_border_width: None,
            bar_decoration_effects: norm.bar_decoration_effects,
            shell_inherit_decorations: norm.shell_inherit_decorations,
        }
    }

    #[must_use]
    pub const fn with_panel_border(mut self, color: Option<Color>, width: Option<f32>) -> Self {
        if self.panel_border {
            self.panel_border_color = color;
            self.panel_border_width = width;
        } else {
            self.panel_border_color = None;
            self.panel_border_width = None;
        }
        self
    }

    #[must_use]
    pub const fn for_bar(&self) -> Self {
        Self {
            glow_on: self.glow_on && self.bar_glow,
            shadow_on: self.shadow_on && self.bar_shadow,
            ..*self
        }
    }

    #[must_use]
    pub fn max_bleed_px(&self) -> f32 {
        if !self.glow_on && !self.shadow_on {
            return 0.0;
        }

        let mut max_ext = 0.0_f32;
        if self.glow_on {
            max_ext = max_ext.max(shadow_extent(
                self.glow_blur,
                self.glow_spread,
                self.glow_offset_x,
                self.glow_offset_y,
            ));
        }
        if self.shadow_on {
            max_ext = max_ext.max(shadow_extent(
                self.shadow_blur,
                self.shadow_spread,
                self.shadow_offset_x,
                self.shadow_offset_y,
            ));
        }
        max_ext.ceil().clamp(0.0, 64.0)
    }

    #[must_use]
    pub fn apply_to(&self, mut el: El) -> El {
        if self.shadow_on {
            el = el.box_shadow(Shadow {
                x: finite_or(self.shadow_offset_x, 0.0),
                y: finite_or(self.shadow_offset_y, 0.0),
                blur: finite_non_neg(self.shadow_blur),
                spread: finite_or(self.shadow_spread, 0.0),
                color: self
                    .shadow_color
                    .alpha(clamp_unit(self.shadow_opacity, 0.0)),
                inset: false,
            });
        }
        if self.glow_on {
            el = el.box_shadow(Shadow {
                x: finite_or(self.glow_offset_x, 0.0),
                y: finite_or(self.glow_offset_y, 0.0),
                blur: finite_non_neg(self.glow_blur),
                spread: finite_or(self.glow_spread, 0.0),
                color: self.glow_color.alpha(clamp_unit(self.glow_opacity, 0.0)),
                inset: false,
            });
        }
        el
    }
}

#[derive(Clone, Debug)]
pub struct KylverLook {
    pub name: String,
    pub is_light: bool,
    pub kit: Kit,
    pub bg_base: Color,
    pub bg_raised: Color,
    pub bg_bar: Color,
    pub bg_elevated: Color,
    pub bg_overlay: Color,
    pub bg_scrim: Color,
    pub accent: Color,
    pub border_subtle: Color,
    pub border_base: Color,
    pub border_accent: Color,
    pub border_danger: Color,
    pub text_strong: Color,
    pub text_base: Color,
    pub text_muted: Color,
    pub text_accent: Color,
    pub text_danger: Color,
    pub text_warning: Color,
    pub text_success: Color,
    pub families: Families,
    pub base_font_size: f32,
    pub base_radius: f32,
    pub roundness: f32,
    pub animations: bool,
    pub space: Space,
    pub ty: Ramp,
    pub fill: Fills,
    pub effects: SurfaceEffects,
    pub transparency: Transparency,
    pub scrollbar_hover_width: Option<f32>,
    pub decoration: Option<ShellDecorationChrome>,
}

impl Default for KylverLook {
    fn default() -> Self {
        Self::from_tokens(&SemanticTokens::default())
    }
}

impl KylverLook {
    #[must_use]
    pub fn from_tokens(tokens: &SemanticTokens) -> Self {
        Self::from_tokens_with_focus(tokens, true)
    }

    #[must_use]
    pub fn round(&self, base: f32) -> f32 {
        scale_radius(base, self.roundness)
    }

    #[must_use]
    pub fn concentric_round(&self, outer_base: f32, padding: f32) -> f32 {
        let pad = if padding.is_finite() {
            padding.max(0.0)
        } else {
            0.0
        };
        (self.round(outer_base) - pad).max(0.0)
    }

    #[must_use]
    pub fn font_scale(&self) -> f32 {
        if self.base_font_size.is_finite() && self.base_font_size > 0.0 {
            (self.base_font_size / 12.0).clamp(0.5, 2.5)
        } else {
            1.0
        }
    }

    #[must_use]
    pub fn font_families(&self) -> (&str, &str) {
        (self.families.sans.as_str(), self.families.mono.as_str())
    }

    #[must_use]
    pub fn with_scrollbar_hover_width(mut self, width: Option<f32>) -> Self {
        self.scrollbar_hover_width = width
            .filter(|w| w.is_finite() && *w > 0.0)
            .map(|w| w.clamp(6.0, 24.0));
        self
    }

    #[must_use]
    pub fn with_decoration(mut self, decoration: Option<ShellDecorationChrome>) -> Self {
        self.decoration = decoration;
        self
    }

    #[must_use]
    pub fn active_panel_decoration(&self) -> Option<&ShellDecorationChrome> {
        if self.effects.shell_inherit_decorations {
            self.decoration.as_ref()
        } else {
            None
        }
    }

    #[must_use]
    pub fn active_bar_decoration_effects(&self, floating: bool) -> Option<&ShellDecorationChrome> {
        if self.effects.bar_decoration_effects {
            self.decoration.as_ref()
        } else {
            self.active_bar_decoration_border(floating)
        }
    }

    #[must_use]
    pub fn active_bar_decoration_border(&self, floating: bool) -> Option<&ShellDecorationChrome> {
        if floating && self.effects.shell_inherit_decorations {
            self.decoration.as_ref()
        } else {
            None
        }
    }

    #[must_use]
    pub fn bar_shadow_bleed_px(&self, floating: bool, transparent: bool) -> f32 {
        if transparent {
            return 0.0;
        }
        if let Some(dec) = self.active_bar_decoration_effects(floating) {
            dec.max_bleed_px()
        } else {
            self.effects.for_bar().max_bleed_px()
        }
    }

    #[must_use]
    pub fn apply_panel_effects(&self, el: El) -> El {
        if let Some(dec) = self.active_panel_decoration() {
            dec.apply_effects_to(el)
        } else {
            self.effects.apply_to(el)
        }
    }

    #[must_use]
    pub fn panel_corner_radius(&self, default_radius: f32) -> f32 {
        let fallback = finite_non_neg(default_radius);
        if fallback <= 0.0 || self.roundness <= 0.0 {
            return 0.0;
        }
        if let Some(dec) = self.active_panel_decoration()
            && let Some(r) = dec.corner_radius
        {
            return finite_non_neg(r);
        }
        fallback
    }

    #[must_use]
    pub fn panel_card_border_width(&self, default_width: f32) -> f32 {
        if let Some(dec) = self.active_panel_decoration() {
            if self.effects.panel_border
                && let Some(border) = dec.border.as_ref()
            {
                return border.max_width();
            }
            return 0.0;
        }
        if !self.effects.panel_border {
            return 0.0;
        }
        self.effects
            .panel_border_width
            .filter(|w| w.is_finite() && *w > 0.0)
            .unwrap_or_else(|| finite_non_neg(default_width))
    }

    #[must_use]
    pub fn icon_el(&self, name: IconName, size: f32, color: Color) -> El {
        icons::icon_el(name, size, color)
    }
}

fn scale_radius(base: f32, factor: f32) -> f32 {
    if !base.is_finite() || base <= 0.0 {
        return 0.0;
    }
    let f = clamp_roundness(factor);
    ((base * f) * 100.0).round() / 100.0
}

fn scale_radii(base: Radius, factor: f32) -> Radius {
    Radius {
        xs: scale_radius(base.xs, factor),
        sm: scale_radius(base.sm, factor),
        md: scale_radius(base.md, factor),
        lg: scale_radius(base.lg, factor),
        xl: scale_radius(base.xl, factor),
    }
}

#[cfg(test)]
mod tests;
