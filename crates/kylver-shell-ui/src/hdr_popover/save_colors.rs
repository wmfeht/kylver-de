// SPDX-License-Identifier: MIT

use kylver_kit::look::KylverLook;
use rune::Color;

pub(super) const MIN_TEXT_CONTRAST: f32 = 4.5;
pub(super) const MIN_SECONDARY_TEXT_CONTRAST: f32 = 5.0;
pub(super) const MIN_NON_TEXT_CONTRAST: f32 = 3.0;
const MIN_DIVIDER_CONTRAST: f32 = 1.55;

pub(super) struct SaveMenuColors {
    pub(super) card_bg: Color,
    pub(super) menu_bg: Color,
    pub(super) menu_border: Color,
    pub(super) row_focus_fill: Color,
    #[cfg(test)]
    pub(super) row_focus_bg: Color,
    pub(super) row_focus_border: Color,
    pub(super) row_text: Color,
    pub(super) row_text_focus: Color,
    pub(super) row_meta: Color,
    pub(super) row_meta_focus: Color,
    pub(super) row_text_disabled: Color,
    pub(super) divider: Color,
    pub(super) keycap_fill: Color,
    pub(super) keycap_border: Color,
    pub(super) keycap_text: Color,
    pub(super) hint_text: Color,
    pub(super) save_btn_fill: Color,
    pub(super) save_btn_hover_fill: Color,
    pub(super) save_btn_border: Color,
    pub(super) save_btn_text: Color,
    pub(super) save_btn_focus_border: Color,
}

fn opaque(color: Color) -> Color {
    crate::composite_srgb_over(color, Color::BLACK)
}

fn blend_candidate(target: Color, base: Color, bgs: &[Color], min_ratio: f32) -> Option<Color> {
    let flat_target = Color { a: 1.0, ..target };
    let passes = |fg: Color| {
        bgs.iter()
            .all(|&bg| crate::linear_contrast_ratio(fg, opaque(bg)) >= min_ratio)
    };
    (1..=20)
        .map(|step| {
            crate::composite_srgb_over(
                Color {
                    a: step as f32 * 0.05,
                    ..flat_target
                },
                base,
            )
        })
        .find(|&blended| passes(blended))
}

pub(super) fn ensure_contrast(
    preferred: Color,
    candidates: &[Color],
    bgs: &[Color],
    min_ratio: f32,
) -> Color {
    let flat_pref = crate::composite_srgb_over(preferred, opaque(bgs[0]));
    if bgs
        .iter()
        .all(|&bg| crate::linear_contrast_ratio(flat_pref, opaque(bg)) >= min_ratio)
    {
        return flat_pref;
    }
    for &target in candidates {
        if let Some(blended) = blend_candidate(target, flat_pref, bgs, min_ratio) {
            return blended;
        }
    }
    let min_for = |fg: Color| {
        bgs.iter()
            .map(|&bg| crate::linear_contrast_ratio(fg, opaque(bg)))
            .fold(f32::INFINITY, f32::min)
    };
    if min_for(Color::WHITE) >= min_for(Color::BLACK) {
        Color::WHITE
    } else {
        Color::BLACK
    }
}

fn save_button_colors(look: &KylverLook, card_bg: Color) -> (Color, Color, Color, Color, Color) {
    let kit = &look.kit;
    let c = &kit.c;
    let fill = kit.alpha(c.bg_accent, 0.22);
    let hover = kit.alpha(c.bg_accent, 0.30);
    let bg = crate::composite_srgb_over(fill, card_bg);
    let hover_bg = crate::composite_srgb_over(hover, card_bg);
    let border_fb = [c.text_accent, c.text_strong, c.text_base];
    let border = ensure_contrast(
        c.border_active,
        &border_fb,
        &[card_bg, bg],
        MIN_NON_TEXT_CONTRAST,
    );
    let focus_border = ensure_contrast(
        c.border_focus,
        &border_fb,
        &[card_bg, bg],
        MIN_NON_TEXT_CONTRAST,
    );
    let text = ensure_contrast(
        c.text_accent,
        &[c.text_strong, c.text_base],
        &[bg, hover_bg],
        MIN_SECONDARY_TEXT_CONTRAST,
    );
    (fill, hover, border, text, focus_border)
}

fn keycap_colors(look: &KylverLook, menu_bg: Color) -> (Color, Color, Color) {
    let c = &look.kit.c;
    let fill = crate::composite_srgb_over(look.kit.alpha(look.bg_raised, 0.72), menu_bg);
    let border = ensure_contrast(
        look.kit.alpha(c.std_border, 1.0),
        &[c.text_base, c.text_strong],
        &[menu_bg, fill],
        MIN_NON_TEXT_CONTRAST,
    );
    let text = ensure_contrast(c.text_strong, &[c.text_base], &[fill], MIN_TEXT_CONTRAST);
    (fill, border, text)
}

fn muted_text(look: &KylverLook, bg: Color) -> Color {
    let c = &look.kit.c;
    ensure_contrast(
        c.text_muted,
        &[c.text_base, c.text_strong],
        &[bg],
        MIN_SECONDARY_TEXT_CONTRAST,
    )
}

pub(super) fn save_menu_colors(look: &KylverLook) -> SaveMenuColors {
    let kit = &look.kit;
    let c = &kit.c;
    let card_bg = crate::composite_srgb_over(
        look.transparency.panel_fill(look.bg_overlay),
        opaque(look.bg_base),
    );
    let menu_bg = crate::composite_srgb_over(look.fill.muted, card_bg);
    let row_focus_fill = kit.alpha(c.bg_accent, 0.16);
    let row_focus_bg = crate::composite_srgb_over(row_focus_fill, menu_bg);
    let border_fb = [c.text_accent, c.text_strong, c.text_base];
    let hairline = kit.alpha(c.std_border, c.std_border.a * 0.55);
    let divider = ensure_contrast(
        kit.alpha(c.std_border, 1.0),
        &[c.text_muted, c.text_base],
        &[menu_bg],
        MIN_DIVIDER_CONTRAST,
    );
    let (keycap_fill, keycap_border, keycap_text) = keycap_colors(look, menu_bg);
    let (save_btn_fill, save_btn_hover_fill, save_btn_border, save_btn_text, save_btn_focus_border) =
        save_button_colors(look, card_bg);

    SaveMenuColors {
        card_bg,
        menu_bg,
        menu_border: hairline,
        row_focus_fill,
        #[cfg(test)]
        row_focus_bg,
        row_focus_border: ensure_contrast(
            c.border_focus,
            &border_fb,
            &[menu_bg, row_focus_bg],
            MIN_NON_TEXT_CONTRAST,
        ),
        row_text: ensure_contrast(c.text_base, &[c.text_strong], &[menu_bg], MIN_TEXT_CONTRAST),
        row_text_focus: ensure_contrast(
            c.text_strong,
            &[c.text_base],
            &[row_focus_bg],
            MIN_TEXT_CONTRAST,
        ),
        row_meta: muted_text(look, menu_bg),
        row_meta_focus: muted_text(look, row_focus_bg),
        row_text_disabled: c.text_muted,
        divider,
        keycap_fill,
        keycap_border,
        keycap_text,
        hint_text: muted_text(look, menu_bg),
        save_btn_fill,
        save_btn_hover_fill,
        save_btn_border,
        save_btn_text,
        save_btn_focus_border,
    }
}
