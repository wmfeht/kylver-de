// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use rune::{Color, El, row, text};

use super::{card_surface, readable_accent_ink, readable_body_ink, row_desc_font};

#[must_use]
pub fn shell_disabled_banner(look: &KylverLook, key: impl Into<String>, message: &str) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let fill = kit.alpha(c.bg_accent, 0.12);
    let border = kit.alpha(c.bg_accent, 0.42);
    let backdrop = look.transparency.opaque(c.bg_base);
    let icon_color = readable_accent_ink(look, backdrop, fill, c.text_accent);
    let text_color = readable_body_ink(look, backdrop, fill, c.text_base);

    row()
        .key(key.into())
        .role("status")
        .w_full()
        .min_w(0.0)
        .mb(12.0)
        .px(14.0)
        .py(10.0)
        .gap(10.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(1.0, border)
        .child(look.icon_el(IconName::Info, 16.0, icon_color))
        .child(
            text(message.to_owned())
                .font(row_desc_font(look))
                .color(text_color)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .wrap(),
        )
}

#[must_use]
pub fn shell_disabled_notice_row(look: &KylverLook, key: impl Into<String>, message: &str) -> El {
    let c = &look.kit.c;
    let backdrop = card_surface(look);
    let icon_color = readable_accent_ink(look, backdrop, Color::TRANSPARENT, c.text_accent);
    let text_color = readable_body_ink(look, backdrop, Color::TRANSPARENT, c.text_base);

    row()
        .key(key.into())
        .role("status")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(10.0)
        .gap(10.0)
        .items_center()
        .child(look.icon_el(IconName::Info, 15.0, icon_color))
        .child(
            text(message.to_owned())
                .font(row_desc_font(look))
                .color(text_color)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .wrap(),
        )
}

#[cfg(test)]
mod tests {
    use kylver_tokens::bundled_presets;

    use super::*;
    use crate::controls::{MIN_BODY_CONTRAST, composite_srgb_over, linear_contrast_ratio};

    const MIN_ICON_CONTRAST: f32 = 3.0;

    #[test]
    fn shell_disabled_banner_meets_wcag_contrast_across_presets() {
        for tokens in bundled_presets() {
            let look = KylverLook::from_tokens_with_focus(&tokens, true);
            let c = &look.kit.c;
            let fill = look.kit.alpha(c.bg_accent, 0.12);
            let base_bg = look.transparency.opaque(c.bg_base);
            let surface = composite_srgb_over(fill, base_bg);
            let icon_color = readable_accent_ink(&look, base_bg, fill, c.text_accent);
            let text_color = readable_body_ink(&look, base_bg, fill, c.text_base);

            let text_ratio =
                linear_contrast_ratio(composite_srgb_over(text_color, surface), surface);
            let icon_ratio =
                linear_contrast_ratio(composite_srgb_over(icon_color, surface), surface);
            assert!(
                text_ratio >= MIN_BODY_CONTRAST,
                "{}: banner text contrast {text_ratio:.2} < {MIN_BODY_CONTRAST}",
                tokens.name
            );
            assert!(
                icon_ratio >= MIN_ICON_CONTRAST,
                "{}: banner icon contrast {icon_ratio:.2} < {MIN_ICON_CONTRAST}",
                tokens.name
            );

            let row_bg = composite_srgb_over(card_surface(&look), base_bg);
            let row_icon = readable_accent_ink(
                &look,
                card_surface(&look),
                Color::TRANSPARENT,
                c.text_accent,
            );
            let row_text =
                readable_body_ink(&look, card_surface(&look), Color::TRANSPARENT, c.text_base);
            let row_text_ratio =
                linear_contrast_ratio(composite_srgb_over(row_text, row_bg), row_bg);
            let row_icon_ratio =
                linear_contrast_ratio(composite_srgb_over(row_icon, row_bg), row_bg);
            assert!(
                row_text_ratio >= MIN_BODY_CONTRAST,
                "{}: notice row text contrast {row_text_ratio:.2} < {MIN_BODY_CONTRAST}",
                tokens.name
            );
            assert!(
                row_icon_ratio >= MIN_ICON_CONTRAST,
                "{}: notice row icon contrast {row_icon_ratio:.2} < {MIN_ICON_CONTRAST}",
                tokens.name
            );
        }
    }
}
