// SPDX-License-Identifier: MIT

use kylver_kit::look::KylverLook;
use rune::Color;

use crate::lock_screen::{
    MIN_LOCK_CONTRAST_RATIO, MIN_LOCK_TEXT_CONTRAST_RATIO, composite_srgb_over, ensure_hue_contrast,
};

struct AuthSurfaces {
    card: Color,
    band: Color,
    field: Color,
    dropdown: Color,
    submit: Color,
}

impl AuthSurfaces {
    fn from_look(look: &KylverLook) -> Self {
        let card = composite_srgb_over(look.transparency.panel_fill(look.bg_overlay), look.bg_base);
        let band_tint = if look.is_light {
            Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.04,
            }
        } else {
            Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.16,
            }
        };
        let band = composite_srgb_over(band_tint, card);
        let field = if look.is_light {
            Color {
                a: 1.0,
                ..look.bg_base
            }
        } else {
            composite_srgb_over(
                Color {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.24,
                },
                card,
            )
        };
        let dropdown = if look.is_light {
            Color {
                a: 1.0,
                ..look.bg_raised
            }
        } else {
            composite_srgb_over(
                Color {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 0.04,
                },
                card,
            )
        };
        let submit = composite_srgb_over(
            look.kit
                .alpha(look.accent, if look.is_light { 0.12 } else { 0.22 }),
            band,
        );
        Self {
            card,
            band,
            field,
            dropdown,
            submit,
        }
    }
}

pub(super) fn resolve_auth_color(key: &str, look: &KylverLook) -> Option<Color> {
    let s = AuthSurfaces::from_look(look);
    let color = match key {
        "auth.surface" => s.card,
        "auth.band" => s.band,
        "auth.divider" => look
            .kit
            .alpha(look.border_base, if look.is_light { 0.85 } else { 0.72 }),
        "auth.icon" => {
            ensure_hue_contrast(look, look.text_accent, &[s.band], MIN_LOCK_CONTRAST_RATIO)
        }
        "auth.muted" => ensure_hue_contrast(
            look,
            look.text_muted,
            &[s.card, s.band, s.field, s.dropdown],
            MIN_LOCK_TEXT_CONTRAST_RATIO,
        ),
        "auth.strong" => ensure_hue_contrast(
            look,
            look.text_strong,
            &[s.card, s.band, s.field, s.dropdown],
            MIN_LOCK_TEXT_CONTRAST_RATIO,
        ),
        "auth.border" => ensure_hue_contrast(
            look,
            look.border_base,
            &[s.card, s.band, s.field, s.dropdown],
            MIN_LOCK_CONTRAST_RATIO,
        ),
        "auth.warning" => ensure_hue_contrast(
            look,
            look.text_warning,
            &[s.card],
            MIN_LOCK_TEXT_CONTRAST_RATIO,
        ),
        "auth.danger" => ensure_hue_contrast(
            look,
            look.text_danger,
            &[s.card],
            MIN_LOCK_TEXT_CONTRAST_RATIO,
        ),
        "auth.field.bg" => s.field,
        "auth.dropdown.bg" => s.dropdown,
        "auth.field.focus" => ensure_hue_contrast(
            look,
            look.kit.c.border_focus,
            &[s.card, s.field],
            MIN_LOCK_CONTRAST_RATIO,
        ),
        "auth.submit.bg" => s.submit,
        "auth.submit.border" => ensure_hue_contrast(
            look,
            look.accent,
            &[s.band, s.submit],
            MIN_LOCK_CONTRAST_RATIO,
        ),
        "auth.submit.fg" => ensure_hue_contrast(
            look,
            look.text_accent,
            &[s.submit],
            MIN_LOCK_TEXT_CONTRAST_RATIO,
        ),
        _ => return None,
    };
    Some(color)
}
