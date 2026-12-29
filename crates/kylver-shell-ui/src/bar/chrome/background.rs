// SPDX-License-Identifier: MIT

use kylver_kit::look::KylverLook;
use kylver_services::BarBackgroundMode;
use kylver_tokens::SemanticTokens;

#[must_use]
pub fn apply_bar_background_look(
    look: &KylverLook,
    tokens: &SemanticTokens,
    mode: BarBackgroundMode,
) -> Option<KylverLook> {
    if mode == BarBackgroundMode::Transparent {
        return None;
    }
    kylver_tokens::resolve_bar_background_color(tokens)
        .map(|bg| look.clone().with_bar_background(bg))
}

#[must_use]
pub(crate) fn bar_look_from_snapshot(
    snapshot: &kylver_services::ShellSnapshot,
    mode: BarBackgroundMode,
) -> KylverLook {
    let look = crate::look_from_snapshot(snapshot);
    apply_bar_background_look(&look, &snapshot.theme.tokens, mode).unwrap_or(look)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bar::chrome::BarChromePalette;

    #[test]
    fn apply_bar_background_look_respects_modes_and_contrast_polarity() {
        let mut tokens = SemanticTokens::dark_default();
        let base_look = KylverLook::from_tokens(&tokens);

        assert!(
            apply_bar_background_look(&base_look, &tokens, BarBackgroundMode::Opaque).is_none()
        );
        assert!(
            apply_bar_background_look(&base_look, &tokens, BarBackgroundMode::Glassy).is_none()
        );
        assert!(
            apply_bar_background_look(&base_look, &tokens, BarBackgroundMode::Transparent)
                .is_none()
        );

        tokens.bar_background_color = Some(kylver_tokens::StyleColorRef::hex_rgb(0xFF, 0xFF, 0xFF));
        assert!(
            apply_bar_background_look(&base_look, &tokens, BarBackgroundMode::Transparent)
                .is_none()
        );

        let opaque_look = apply_bar_background_look(&base_look, &tokens, BarBackgroundMode::Opaque)
            .expect("opaque override look");
        let opaque_palette = BarChromePalette::from_look(&opaque_look, BarBackgroundMode::Opaque);
        assert!((opaque_palette.bg.r - 1.0).abs() < 1e-4);
        assert!((opaque_palette.bg.g - 1.0).abs() < 1e-4);
        assert!((opaque_palette.bg.b - 1.0).abs() < 1e-4);
        assert!((opaque_palette.bg.a - 1.0).abs() < 1e-4);
        assert!(
            opaque_palette.fg.r < 0.25 && opaque_palette.fg.g < 0.25 && opaque_palette.fg.b < 0.25
        );

        let glassy_look = apply_bar_background_look(&base_look, &tokens, BarBackgroundMode::Glassy)
            .expect("glassy override look");
        let glassy_palette = BarChromePalette::from_look(&glassy_look, BarBackgroundMode::Glassy);
        assert!((glassy_palette.bg.r - 1.0).abs() < 1e-4);
        assert!(glassy_palette.bg.a >= 0.45 && glassy_palette.bg.a <= 0.90);
        assert!(glassy_palette.fg.r < 0.25);

        let mut light_tokens = kylver_tokens::kylver_light();
        light_tokens.bar_background_color =
            Some(kylver_tokens::StyleColorRef::hex_rgb(0x0B, 0x10, 0x1B));
        let light_base = KylverLook::from_tokens(&light_tokens);
        let dark_override =
            apply_bar_background_look(&light_base, &light_tokens, BarBackgroundMode::Opaque)
                .expect("dark override on light theme");
        let dark_palette = BarChromePalette::from_look(&dark_override, BarBackgroundMode::Opaque);
        let linear_contrast = |a: rune::Color, b: rune::Color| {
            let lum = |c: rune::Color| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
            let (hi, lo) = if lum(a) >= lum(b) {
                (lum(a), lum(b))
            } else {
                (lum(b), lum(a))
            };
            (hi + 0.05) / (lo + 0.05)
        };
        assert!(linear_contrast(opaque_palette.fg, opaque_palette.bg) >= 7.0);
        assert!(linear_contrast(dark_palette.fg, dark_palette.bg) >= 7.0);
        assert!(dark_palette.fg.r > 0.25 && dark_palette.fg.g > 0.25 && dark_palette.fg.b > 0.25);

        let transparent_palette =
            BarChromePalette::from_look(&base_look, BarBackgroundMode::Transparent);
        assert_eq!(transparent_palette.bg.a, 0.0);
        assert_eq!(transparent_palette.border.a, 0.0);
    }
}
