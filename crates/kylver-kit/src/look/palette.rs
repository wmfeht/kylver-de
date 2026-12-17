// SPDX-License-Identifier: MIT

//! Convert semantic channels once for both the public look and Rune's widget palette.
use super::{
    BASE_RADIUS, Families, Fills, KylverLook, Ramp, Space, SurfaceEffects, Transparency,
    scale_radii,
};
use crate::{clamp_unit, to_rune_color};
use kylver_tokens::{SemanticTokens, clamp_roundness};
use rune::{Color, TextStyle};
use rune_kit::{Kit, Palette, PaletteFocus, PaletteSeed, StateColors};

struct LookColors {
    bg_base: Color,
    bg_raised: Color,
    bg_bar: Color,
    bg_elevated: Color,
    bg_overlay: Color,
    bg_scrim: Color,
    accent: Color,
    border_subtle: Color,
    border_base: Color,
    border_accent: Color,
    border_danger: Color,
    text_strong: Color,
    text_base: Color,
    text_muted: Color,
    text_accent: Color,
    text_danger: Color,
    text_warning: Color,
    text_success: Color,
}

impl LookColors {
    fn from_tokens(norm: &SemanticTokens) -> Self {
        Self {
            bg_base: to_rune_color(norm.surface.base),
            bg_raised: to_rune_color(norm.surface.raised),
            bg_bar: to_rune_color(norm.surface.bar),
            bg_elevated: to_rune_color(norm.surface.elevated),
            bg_overlay: to_rune_color(norm.surface.overlay),
            bg_scrim: to_rune_color(norm.surface.scrim),
            accent: to_rune_color(norm.surface.accent),
            border_subtle: to_rune_color(norm.border.subtle),
            border_base: to_rune_color(norm.border.base),
            border_accent: to_rune_color(norm.border.accent),
            border_danger: to_rune_color(norm.border.danger),
            text_strong: to_rune_color(norm.text.strong),
            text_base: to_rune_color(norm.text.base),
            text_muted: to_rune_color(norm.text.muted),
            text_accent: to_rune_color(norm.text.accent),
            text_danger: to_rune_color(norm.text.danger),
            text_warning: to_rune_color(norm.text.warning),
            text_success: to_rune_color(norm.text.success),
        }
    }

    fn kit(&self, is_light: bool) -> Kit {
        let mut kit = Kit::from_palette_focus(
            PaletteSeed {
                bg: self.bg_base,
                fg: self.text_base,
                accent: self.accent,
            },
            PaletteFocus::Accent,
        );
        let raised = Kit::from_palette(PaletteSeed {
            bg: self.bg_raised,
            fg: self.text_base,
            accent: self.accent,
        })
        .c;

        let a = |c: Color, alpha: f32| kit.alpha(c, clamp_unit(c.a, 1.0) * clamp_unit(alpha, 1.0));
        let mut p = kit.c;

        p.page = self.bg_base;
        p.bg_base = self.bg_base;
        p.bg_deep = self.bg_raised;
        p.layer_01 = self.bg_raised;
        p.layer_02 = self.bg_elevated;
        p.layer_03 = raised.layer_02;
        p.layer_04 = raised.layer_03;
        p.surface_raised = self.bg_raised;
        p.surface_raised_base = self.bg_raised;
        p.surface_weak = self.bg_raised;

        p.bg_button_neutral = self.bg_elevated;
        p.surface_base = self.bg_elevated;
        p.surface_disabled = a(self.bg_elevated, 0.35);
        p.scrim = self.bg_scrim;

        p.bg_accent = self.accent;
        p.text_accent = self.text_accent;
        p.icon_accent = self.text_accent;
        p.border_active = self.border_accent;
        p.border_focus = self.border_accent;
        p.hover = a(self.accent, 0.14);
        p.surface_hover = p.hover;
        p.surface_raised_hover = p.hover;
        p.pressed = a(self.accent, 0.22);

        p.border_muted = self.border_subtle;
        p.border_base = self.border_base;
        p.border_strong = self.border_base;
        p.border_weak = self.border_base;
        p.border_disabled = a(self.border_subtle, 0.45);
        p.border_hover = a(self.border_accent, 0.68);
        p.std_border = self.border_base;

        self.apply_ink(&mut p, a);
        self.apply_states(&mut p, a);
        kit.dark = !is_light;
        kit.c = p;
        kit
    }

    fn apply_ink(&self, p: &mut Palette, a: impl Fn(Color, f32) -> Color) {
        p.text_strong = self.text_strong;
        p.text_base = self.text_base;
        p.std_text = self.text_base;
        p.icon_base = self.text_base;
        p.std_icon_strong = self.text_strong;

        p.text_muted = self.text_muted;
        p.text_weak = self.text_muted;
        p.text_faint = a(self.text_muted, 0.72);
        p.icon_muted = self.text_muted;
        p.icon_faint = a(self.text_muted, 0.72);
        p.icon_weaker = a(self.text_muted, 0.58);
        p.std_icon = self.text_muted;

        let inverse = contrasting_ink(self.accent, self.bg_base, self.text_strong);
        for c in [
            &mut p.text_inverse,
            &mut p.text_contrast,
            &mut p.text_invert_strong,
            &mut p.icon_inverse,
            &mut p.icon_contrast,
            &mut p.std_icon_invert,
            &mut p.submit_fg,
            &mut p.submit_icon,
        ] {
            *c = inverse;
        }
    }

    fn apply_states(&self, p: &mut Palette, a: impl Fn(Color, f32) -> Color) {
        p.danger = StateColors {
            bg: a(self.text_danger, 0.14),
            fg: self.text_danger,
            border: a(self.border_danger, 0.48),
            icon: self.text_danger,
        };
        p.warning = StateColors {
            bg: a(self.text_warning, 0.14),
            fg: self.text_warning,
            border: a(self.text_warning, 0.42),
            icon: self.text_warning,
        };
        p.success = StateColors {
            bg: a(self.text_success, 0.14),
            fg: self.text_success,
            border: a(self.text_success, 0.42),
            icon: self.text_success,
        };
        p.info = StateColors {
            bg: a(self.accent, 0.12),
            fg: self.text_accent,
            border: a(self.border_accent, 0.42),
            icon: self.text_accent,
        };
    }

    fn fills(&self, kit: &Kit, transparency: Transparency) -> Fills {
        let tile_alpha = if transparency.enabled {
            (0.72 * transparency.overlay_opacity).clamp(0.0, 1.0)
        } else {
            0.72
        };
        Fills {
            muted: self.bg_elevated,
            highlight: kit.alpha(self.accent, 0.18),
            panel_scrim: self.bg_scrim,
            tile: kit.alpha(self.bg_elevated, tile_alpha),
            folder_header: kit.alpha(self.accent, 0.11),
        }
    }
}

impl KylverLook {
    /// Derives a complete [`KylverLook`] from [`SemanticTokens`] and explicit window focus state.
    #[must_use]
    pub fn from_tokens_with_focus(tokens: &SemanticTokens, focused: bool) -> Self {
        let norm = tokens.clone().normalized();
        let roundness = clamp_roundness(norm.roundness);

        let colors = LookColors::from_tokens(&norm);
        let mut kit = colors.kit(norm.is_light);
        kit.radius = scale_radii(BASE_RADIUS, roundness);

        let transparency = Transparency::from_tokens(&norm.transparency, norm.is_light, focused);
        if transparency.enabled {
            apply_transparency(&mut kit, transparency);
        }

        let ty = base_ramp(&kit);
        let space = Space {
            xxs: (norm.space.xs * 0.5).max(1.0),
            xs: norm.space.xs,
            sm: norm.space.sm,
            md: norm.space.md,
            lg: norm.space.lg,
            xl: norm.space.xl,
            xxl: norm.space.xl * 1.5,
            bar_height: norm.space.bar_height,
        };

        let fill = colors.fills(&kit, transparency);
        let effects = SurfaceEffects::from_tokens(&norm.effects, colors.accent, norm.is_light);
        let families = Families::new(norm.typography.sans, norm.typography.mono);

        Self {
            name: norm.name,
            is_light: norm.is_light,
            kit,
            bg_base: colors.bg_base,
            bg_raised: colors.bg_raised,
            bg_bar: colors.bg_bar,
            bg_elevated: colors.bg_elevated,
            bg_overlay: colors.bg_overlay,
            bg_scrim: colors.bg_scrim,
            accent: colors.accent,
            border_subtle: colors.border_subtle,
            border_base: colors.border_base,
            border_accent: colors.border_accent,
            border_danger: colors.border_danger,
            text_strong: colors.text_strong,
            text_base: colors.text_base,
            text_muted: colors.text_muted,
            text_accent: colors.text_accent,
            text_danger: colors.text_danger,
            text_warning: colors.text_warning,
            text_success: colors.text_success,
            families,
            base_font_size: norm.typography.base_size,
            base_radius: norm.base_radius,
            roundness,
            animations: norm.motion.animations_enabled,
            space,
            ty,
            fill,
            effects,
            transparency,
            scrollbar_hover_width: Some(8.0),
            decoration: None,
        }
    }
}
// Canonical unscaled base ramp matching `kit.ty` so callers scaling via
// `PanelStyle::font_scale` (or `look.font_scale()`) scale each style exactly once.
fn base_ramp(kit: &Kit) -> Ramp {
    Ramp {
        title: TextStyle {
            size: 14.0,
            weight: 600.0,
            ..kit.ty.ui
        }
        .lh(20.0),
        heading: TextStyle {
            size: 11.0,
            weight: 600.0,
            tracking: 1.2,
            ..kit.ty.small_medium
        }
        .lh(16.0),
    }
}

fn contrasting_ink(surface: Color, candidate_a: Color, candidate_b: Color) -> Color {
    let contrast = |x: Color, y: Color| {
        let lx = x.luminance();
        let ly = y.luminance();
        let (hi, lo) = if lx >= ly { (lx, ly) } else { (ly, lx) };
        (hi + 0.05) / (lo + 0.05)
    };
    let best_theme = if contrast(surface, candidate_a) >= contrast(surface, candidate_b) {
        candidate_a
    } else {
        candidate_b
    };
    if contrast(surface, best_theme) >= 4.5 {
        return best_theme;
    }
    if contrast(surface, Color::BLACK) >= contrast(surface, Color::WHITE) {
        Color::BLACK
    } else {
        Color::WHITE
    }
}

fn scale_alpha(color: Color, factor: f32) -> Color {
    Color {
        a: clamp_unit(clamp_unit(color.a, 1.0) * clamp_unit(factor, 1.0), 1.0),
        ..color
    }
}

fn apply_transparency(kit: &mut Kit, transparency: Transparency) {
    let p = &mut kit.c;
    p.page = scale_alpha(p.page, transparency.surface_opacity);
    p.bg_base = scale_alpha(p.bg_base, transparency.surface_opacity);

    p.bg_deep = scale_alpha(p.bg_deep, transparency.raised_opacity);
    p.surface_raised = scale_alpha(p.surface_raised, transparency.raised_opacity);
    p.surface_raised_base = scale_alpha(p.surface_raised_base, transparency.raised_opacity);
    p.surface_weak = scale_alpha(p.surface_weak, transparency.raised_opacity);
    p.layer_01 = scale_alpha(p.layer_01, transparency.raised_opacity);
    p.layer_02 = scale_alpha(p.layer_02, transparency.raised_opacity);
    p.layer_03 = scale_alpha(p.layer_03, transparency.raised_opacity);
    p.layer_04 = scale_alpha(p.layer_04, transparency.raised_opacity);
}
