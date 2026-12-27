// SPDX-License-Identifier: MIT

use kylver_kit::look::KylverLook;
use rune::Color;

pub const MIN_LOCK_CONTRAST_RATIO: f32 = 3.0;

pub(crate) const MIN_LOCK_TEXT_CONTRAST_RATIO: f32 = 4.5;

const CONTRAST_QUANTIZATION_HEADROOM: f32 = 0.3;

fn unit_channel(c: f32) -> f32 {
    if c.is_finite() {
        c.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

pub(crate) fn linear_to_srgb(c: f32) -> f32 {
    let clamped = unit_channel(c);
    if clamped <= 0.003_130_8 {
        clamped * 12.92
    } else {
        1.055 * clamped.powf(1.0 / 2.4) - 0.055
    }
}

pub(crate) fn srgb_to_linear(c: f32) -> f32 {
    let clamped = unit_channel(c);
    if clamped <= 0.04045 {
        clamped / 12.92
    } else {
        ((clamped + 0.055) / 1.055).powf(2.4)
    }
}

#[must_use]
pub fn composite_srgb_over(fg: Color, bg: Color) -> Color {
    let a = if fg.a.is_finite() {
        fg.a.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let blend = |f: f32, b: f32| {
        let out_srgb = linear_to_srgb(f) * a + linear_to_srgb(b) * (1.0 - a);
        srgb_to_linear(out_srgb)
    };
    Color {
        r: blend(fg.r, bg.r),
        g: blend(fg.g, bg.g),
        b: blend(fg.b, bg.b),
        a: 1.0,
    }
}

#[must_use]
pub fn linear_contrast_ratio(a: Color, b: Color) -> f32 {
    let lum = |c: Color| {
        let [r, g, b_ch] = [c.r, c.g, c.b].map(unit_channel);
        0.2126 * r + 0.7152 * g + 0.0722 * b_ch
    };
    let l1 = lum(a);
    let l2 = lum(b);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

fn mix_srgb(a: Color, b: Color, t: f32) -> Color {
    let u = t.clamp(0.0, 1.0);
    let blend = |x: f32, y: f32| {
        let sx = linear_to_srgb(x);
        let sy = linear_to_srgb(y);
        srgb_to_linear(sx + (sy - sx) * u)
    };
    Color {
        r: blend(a.r, b.r),
        g: blend(a.g, b.g),
        b: blend(a.b, b.b),
        a: 1.0,
    }
}

fn min_contrast_over(ink: Color, surfaces: &[Color]) -> f32 {
    let opaque_ink = Color { a: 1.0, ..ink };
    surfaces
        .iter()
        .map(|&bg| linear_contrast_ratio(opaque_ink, bg))
        .fold(f32::INFINITY, f32::min)
}

fn best_contrast_candidate(candidates: &[Color], surfaces: &[Color]) -> (Color, f32) {
    let mut best = candidates[0];
    let mut best_ratio = min_contrast_over(best, surfaces);
    for &candidate in &candidates[1..] {
        let ratio = min_contrast_over(candidate, surfaces);
        if ratio > best_ratio {
            best = candidate;
            best_ratio = ratio;
        }
    }
    (Color { a: 1.0, ..best }, best_ratio)
}

fn pick_contrast_anchor(look: &KylverLook, surfaces: &[Color], min_ratio: f32) -> Option<Color> {
    let c = &look.kit.c;
    let (theme_ink, theme_ratio) =
        best_contrast_candidate(&[c.text_strong, c.text_inverse, look.text_base], surfaces);
    if theme_ratio >= min_ratio {
        return Some(theme_ink);
    }
    let (extreme_ink, extreme_ratio) =
        best_contrast_candidate(&[Color::BLACK, Color::WHITE], surfaces);
    (extreme_ratio >= min_ratio || extreme_ratio > theme_ratio).then_some(extreme_ink)
}

pub(crate) fn ensure_hue_contrast(
    look: &KylverLook,
    preferred: Color,
    surfaces: &[Color],
    min_ratio: f32,
) -> Color {
    // Leave margin above the WCAG threshold so 8-bit sRGB quantization never drops below it.
    let target_ratio = min_ratio + CONTRAST_QUANTIZATION_HEADROOM;
    let opaque_pref = Color {
        a: 1.0,
        ..preferred
    };
    if min_contrast_over(opaque_pref, surfaces) >= target_ratio {
        return opaque_pref;
    }

    let Some(anchor) = pick_contrast_anchor(look, surfaces, target_ratio) else {
        return opaque_pref;
    };
    if min_contrast_over(anchor, surfaces) < target_ratio {
        return anchor;
    }

    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    for _ in 0..16 {
        let mid = (lo + hi) * 0.5;
        if min_contrast_over(mix_srgb(opaque_pref, anchor, mid), surfaces) >= target_ratio {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    mix_srgb(opaque_pref, anchor, hi)
}

pub(crate) struct InkQuery {
    pub(crate) preferred: Color,
    pub(crate) backdrop: Color,
    pub(crate) fills: [Color; 3],
    pub(crate) min_ratio: f32,
}

impl InkQuery {
    pub(crate) fn resolve(&self, look: &KylverLook) -> Color {
        let opaque_backdrop = composite_srgb_over(self.backdrop, Color::BLACK);
        let surfaces = self
            .fills
            .map(|fill| composite_srgb_over(fill, opaque_backdrop));
        ensure_hue_contrast(look, self.preferred, &surfaces, self.min_ratio)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct LockScreenPalette {
    pub gradient_top: Color,
    pub gradient_bottom: Color,
    pub wallpaper_scrim: Color,
    pub effective_backdrop: Color,
    pub hero_clock_ink: Color,
    pub hero_date_ink: Color,
    pub pill_bg: Color,
    pub pill_hover: Color,
    pub pill_press: Color,
    pub pill_border: Color,
    pub pill_ink: Color,
    pub pill_muted_ink: Color,
    pub footer_hover: Color,
    pub footer_press: Color,
    pub footer_ink: Color,
    pub footer_icon_ink: Color,
    pub card_bg: Color,
    pub card_title_ink: Color,
    pub card_muted_ink: Color,
    pub lock_icon_ink: Color,
    pub divider: Color,
    pub xkb_bg: Color,
    pub xkb_border: Color,
    pub xkb_ink: Color,
    pub xkb_icon_ink: Color,
    pub field_bg: Color,
    pub field_border: Color,
    pub field_error_border: Color,
    pub field_icon_ink: Color,
    pub field_ink: Color,
    pub field_placeholder_ink: Color,
    pub avatar_bg: Color,
    pub avatar_ink: Color,
    pub submit_bg: Color,
    pub submit_hover: Color,
    pub submit_press: Color,
    pub submit_border: Color,
    pub submit_ink: Color,
    pub warning_bg: Color,
    pub warning_border: Color,
    pub warning_ink: Color,
    pub error_bg: Color,
    pub error_border: Color,
    pub error_ink: Color,
    pub error_body_ink: Color,
    pub confirm_bg: Color,
    pub confirm_hover: Color,
    pub confirm_press: Color,
    pub confirm_border: Color,
    pub confirm_ink: Color,
}

struct ControlFills {
    rest: Color,
    hover: Color,
    press: Color,
    border: Color,
}

impl ControlFills {
    fn pill(look: &KylverLook) -> Self {
        let kit = &look.kit;
        let alpha = if look.is_light { 0.86 } else { 0.78 };
        Self {
            rest: kit.alpha(look.bg_overlay, alpha),
            hover: kit.alpha(look.bg_elevated, (alpha + 0.10).min(0.98)),
            press: kit.alpha(look.bg_raised, (alpha + 0.16).min(1.0)),
            border: kit.alpha(look.border_base, if look.is_light { 0.75 } else { 0.65 }),
        }
    }

    fn footer(look: &KylverLook) -> Self {
        let kit = &look.kit;
        Self {
            rest: Color::TRANSPARENT,
            hover: kit.alpha(look.bg_elevated, if look.is_light { 0.72 } else { 0.56 }),
            press: kit.alpha(look.bg_elevated, if look.is_light { 0.90 } else { 0.76 }),
            border: Color::TRANSPARENT,
        }
    }

    fn submit(look: &KylverLook) -> Self {
        let rest = Color {
            a: 1.0,
            ..look.accent
        };
        let target = if look.is_light {
            Color::BLACK
        } else {
            Color::WHITE
        };
        Self {
            rest,
            hover: mix_srgb(rest, target, 0.12),
            press: mix_srgb(rest, target, 0.22),
            border: rest,
        }
    }

    fn confirm(look: &KylverLook) -> Self {
        let kit = &look.kit;
        Self {
            rest: kit.alpha(look.text_danger, if look.is_light { 0.14 } else { 0.20 }),
            hover: kit.alpha(look.text_danger, if look.is_light { 0.22 } else { 0.30 }),
            press: kit.alpha(look.text_danger, if look.is_light { 0.30 } else { 0.40 }),
            border: kit.alpha(look.text_danger, 0.72),
        }
    }

    fn text_ink(&self, look: &KylverLook, preferred: Color, backdrop: Color) -> Color {
        InkQuery {
            preferred,
            backdrop,
            fills: [self.rest, self.hover, self.press],
            min_ratio: MIN_LOCK_TEXT_CONTRAST_RATIO,
        }
        .resolve(look)
    }
}

struct AlertSpec {
    tone: Color,
    fill_alpha: f32,
    border_alpha: f32,
}

impl AlertSpec {
    fn resolve(self, look: &KylverLook, card_bg: Color) -> (Color, Color, Color) {
        let bg = look.kit.alpha(self.tone, self.fill_alpha);
        let border = look.kit.alpha(self.tone, self.border_alpha);
        let ink = static_text_ink(look, self.tone, card_bg, bg);
        (bg, border, ink)
    }
}

fn static_text_ink(look: &KylverLook, preferred: Color, backdrop: Color, fill: Color) -> Color {
    InkQuery {
        preferred,
        backdrop,
        fills: [fill, fill, fill],
        min_ratio: MIN_LOCK_TEXT_CONTRAST_RATIO,
    }
    .resolve(look)
}

fn static_icon_ink(look: &KylverLook, preferred: Color, backdrop: Color, fill: Color) -> Color {
    InkQuery {
        preferred,
        backdrop,
        fills: [fill, fill, fill],
        min_ratio: MIN_LOCK_CONTRAST_RATIO,
    }
    .resolve(look)
}

fn backdrop_gradient(look: &KylverLook) -> (Color, Color, Color) {
    let top = Color {
        a: 1.0,
        ..look.bg_base
    };
    let tint = look
        .kit
        .alpha(look.accent, if look.is_light { 0.14 } else { 0.16 });
    let bottom = composite_srgb_over(tint, top);
    let scrim = if look.is_light {
        Color {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 0.48,
        }
    } else {
        Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.48,
        }
    };
    (top, bottom, scrim)
}

fn card_field_colors(look: &KylverLook, card_bg: Color) -> [Color; 6] {
    let field_bg = composite_srgb_over(
        look.kit
            .alpha(look.bg_base, if look.is_light { 0.96 } else { 0.88 }),
        card_bg,
    );
    let field_border = ensure_hue_contrast(
        look,
        look.kit.c.border_focus,
        &[card_bg, field_bg],
        MIN_LOCK_CONTRAST_RATIO,
    );
    let field_error_border = ensure_hue_contrast(
        look,
        look.border_danger,
        &[card_bg, field_bg],
        MIN_LOCK_CONTRAST_RATIO,
    );
    let field_icon_ink = static_icon_ink(look, look.text_muted, card_bg, field_bg);
    let field_ink = static_text_ink(look, look.text_strong, card_bg, field_bg);
    let field_placeholder_ink = static_text_ink(look, look.text_muted, card_bg, field_bg);
    [
        field_bg,
        field_border,
        field_error_border,
        field_icon_ink,
        field_ink,
        field_placeholder_ink,
    ]
}

fn cue_colors(look: &KylverLook, card_bg: Color) -> [Color; 4] {
    let kit = &look.kit;
    let raw_xkb_bg = kit.alpha(look.fill.muted, if look.is_light { 0.90 } else { 0.88 });
    let xkb_surface = composite_srgb_over(raw_xkb_bg, card_bg);
    // Keep the borderless chip distinct when bg_elevated sits close to bg_overlay.
    let xkb_bg = if linear_contrast_ratio(xkb_surface, card_bg) < 1.12 {
        composite_srgb_over(kit.alpha(look.text_strong, 0.08), xkb_surface)
    } else {
        raw_xkb_bg
    };
    let xkb_border = kit.alpha(look.border_base, if look.is_light { 0.72 } else { 0.52 });
    let xkb_ink = static_text_ink(look, look.text_strong, card_bg, xkb_bg);
    let xkb_icon_ink = static_icon_ink(look, look.text_base, card_bg, xkb_bg);
    [xkb_bg, xkb_border, xkb_ink, xkb_icon_ink]
}

fn footer_inks(look: &KylverLook, backdrop: Color, scrim_bg: Color) -> (ControlFills, Color) {
    let footer = ControlFills::footer(look);
    let surfaces = [
        composite_srgb_over(footer.rest, backdrop),
        composite_srgb_over(footer.hover, backdrop),
        composite_srgb_over(footer.press, backdrop),
        scrim_bg,
    ];
    let ink = ensure_hue_contrast(
        look,
        look.text_base,
        &surfaces,
        MIN_LOCK_TEXT_CONTRAST_RATIO,
    );
    (footer, ink)
}

struct BackdropColors {
    top: Color,
    bottom: Color,
    scrim: Color,
    hero_clock: Color,
    hero_date: Color,
}

impl BackdropColors {
    fn from_look(look: &KylverLook) -> Self {
        let (top, bottom, scrim) = backdrop_gradient(look);
        let scrim_bg = composite_srgb_over(scrim, top);
        let surfaces = [top, bottom, scrim_bg];
        Self {
            top,
            bottom,
            scrim,
            hero_clock: ensure_hue_contrast(
                look,
                look.text_strong,
                &surfaces,
                MIN_LOCK_TEXT_CONTRAST_RATIO,
            ),
            hero_date: ensure_hue_contrast(
                look,
                look.text_muted,
                &surfaces,
                MIN_LOCK_TEXT_CONTRAST_RATIO,
            ),
        }
    }
}

impl LockScreenPalette {
    #[must_use]
    pub fn from_look(look: &KylverLook) -> Self {
        let bg = BackdropColors::from_look(look);
        let scrim_bg = composite_srgb_over(bg.scrim, bg.top);
        let pill = ControlFills::pill(look);
        let footer = footer_inks(look, bg.top, scrim_bg);
        let card_bg = composite_srgb_over(look.transparency.panel_fill(look.bg_overlay), bg.top);

        let mut pal = Self::base(look, bg, pill, footer);
        pal.apply_card_colors(look, card_bg);
        pal.apply_action_colors(look);
        pal
    }

    fn base(
        look: &KylverLook,
        bg: BackdropColors,
        pill: ControlFills,
        (footer, footer_ink): (ControlFills, Color),
    ) -> Self {
        let backdrop = bg.top;
        Self {
            gradient_top: bg.top,
            gradient_bottom: bg.bottom,
            wallpaper_scrim: bg.scrim,
            effective_backdrop: backdrop,
            hero_clock_ink: bg.hero_clock,
            hero_date_ink: bg.hero_date,
            pill_bg: pill.rest,
            pill_hover: pill.hover,
            pill_press: pill.press,
            pill_border: pill.border,
            pill_ink: pill.text_ink(look, look.text_strong, backdrop),
            pill_muted_ink: pill.text_ink(look, look.text_muted, backdrop),
            footer_hover: footer.hover,
            footer_press: footer.press,
            footer_ink,
            footer_icon_ink: footer_ink,
            card_bg: Color::TRANSPARENT,
            card_title_ink: Color::TRANSPARENT,
            card_muted_ink: Color::TRANSPARENT,
            lock_icon_ink: Color::TRANSPARENT,
            divider: Color::TRANSPARENT,
            xkb_bg: Color::TRANSPARENT,
            xkb_border: Color::TRANSPARENT,
            xkb_ink: Color::TRANSPARENT,
            xkb_icon_ink: Color::TRANSPARENT,
            field_bg: Color::TRANSPARENT,
            field_border: Color::TRANSPARENT,
            field_error_border: Color::TRANSPARENT,
            field_icon_ink: Color::TRANSPARENT,
            field_ink: Color::TRANSPARENT,
            field_placeholder_ink: Color::TRANSPARENT,
            avatar_bg: Color::TRANSPARENT,
            avatar_ink: Color::TRANSPARENT,
            submit_bg: Color::TRANSPARENT,
            submit_hover: Color::TRANSPARENT,
            submit_press: Color::TRANSPARENT,
            submit_border: Color::TRANSPARENT,
            submit_ink: Color::TRANSPARENT,
            warning_bg: Color::TRANSPARENT,
            warning_border: Color::TRANSPARENT,
            warning_ink: Color::TRANSPARENT,
            error_bg: Color::TRANSPARENT,
            error_border: Color::TRANSPARENT,
            error_ink: Color::TRANSPARENT,
            error_body_ink: Color::TRANSPARENT,
            confirm_bg: Color::TRANSPARENT,
            confirm_hover: Color::TRANSPARENT,
            confirm_press: Color::TRANSPARENT,
            confirm_border: Color::TRANSPARENT,
            confirm_ink: Color::TRANSPARENT,
        }
    }

    fn apply_card_colors(&mut self, look: &KylverLook, card_bg: Color) {
        let [xkb_bg, xkb_border, xkb_ink, xkb_icon_ink] = cue_colors(look, card_bg);
        let [
            field_bg,
            field_border,
            field_error_border,
            field_icon_ink,
            field_ink,
            field_placeholder_ink,
        ] = card_field_colors(look, card_bg);
        let avatar_bg = look
            .kit
            .alpha(look.accent, if look.is_light { 0.16 } else { 0.22 });
        self.card_bg = card_bg;
        self.card_title_ink = static_text_ink(look, look.text_strong, card_bg, Color::TRANSPARENT);
        self.card_muted_ink = static_text_ink(look, look.text_muted, card_bg, Color::TRANSPARENT);
        self.lock_icon_ink = static_icon_ink(look, look.text_muted, card_bg, Color::TRANSPARENT);
        self.divider = look
            .kit
            .alpha(look.border_base, if look.is_light { 0.85 } else { 0.55 });
        self.xkb_bg = xkb_bg;
        self.xkb_border = xkb_border;
        self.xkb_ink = xkb_ink;
        self.xkb_icon_ink = xkb_icon_ink;
        self.field_bg = field_bg;
        self.field_border = field_border;
        self.field_error_border = field_error_border;
        self.field_icon_ink = field_icon_ink;
        self.field_ink = field_ink;
        self.field_placeholder_ink = field_placeholder_ink;
        self.avatar_bg = avatar_bg;
        self.avatar_ink = static_text_ink(look, look.text_accent, card_bg, avatar_bg);
    }

    fn apply_action_colors(&mut self, look: &KylverLook) {
        let submit = ControlFills::submit(look);
        let confirm = ControlFills::confirm(look);
        let (warning_bg, warning_border, _) = AlertSpec {
            tone: look.text_warning,
            fill_alpha: if look.is_light { 0.12 } else { 0.16 },
            border_alpha: 0.50,
        }
        .resolve(look, self.card_bg);
        let (error_bg, error_border, error_ink) = AlertSpec {
            tone: look.text_danger,
            fill_alpha: if look.is_light { 0.10 } else { 0.12 },
            border_alpha: if look.is_light { 0.42 } else { 0.36 },
        }
        .resolve(look, self.card_bg);

        self.submit_bg = submit.rest;
        self.submit_hover = submit.hover;
        self.submit_press = submit.press;
        self.submit_border = submit.border;
        self.submit_ink = submit.text_ink(look, look.kit.c.text_inverse, self.field_bg);
        self.warning_bg = warning_bg;
        self.warning_border = warning_border;
        self.warning_ink =
            static_text_ink(look, look.text_warning, self.card_bg, Color::TRANSPARENT);
        self.error_bg = error_bg;
        self.error_border = error_border;
        self.error_ink = error_ink;
        self.error_body_ink = static_text_ink(look, look.text_base, self.card_bg, error_bg);
        self.confirm_bg = confirm.rest;
        self.confirm_hover = confirm.hover;
        self.confirm_press = confirm.press;
        self.confirm_border = confirm.border;
        self.confirm_ink = confirm.text_ink(look, look.text_danger, self.effective_backdrop);
    }
}
