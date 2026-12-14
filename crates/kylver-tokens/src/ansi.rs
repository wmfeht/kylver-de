//! 16-color ANSI terminal palette ([`AnsiPalette`]), deterministic WCAG-legible fallback
//! derivation from [`SemanticTokens`], and [`ThemeTone`] adaptation.

use serde::{Deserialize, Serialize};

use crate::color::Rgba;
use crate::tokens::SemanticTokens;
use crate::tone::{Oklab, ThemeTone, ensure_contrast, oklab_to_srgb, srgb_to_oklab};

/// Standard 16-color ANSI terminal palette (`color0`–`color15`).
///
/// Embedded optionally on [`SemanticTokens::ansi`]. When a theme omits `[ansi]`,
/// [`SemanticTokens::resolved_ansi`] deterministically derives a balanced, WCAG-legible palette
/// via [`AnsiPalette::derive_from`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnsiPalette {
    /// ANSI color 0: normal black.
    pub black: Rgba,
    /// ANSI color 1: normal red.
    pub red: Rgba,
    /// ANSI color 2: normal green.
    pub green: Rgba,
    /// ANSI color 3: normal yellow.
    pub yellow: Rgba,
    /// ANSI color 4: normal blue.
    pub blue: Rgba,
    /// ANSI color 5: normal magenta.
    pub magenta: Rgba,
    /// ANSI color 6: normal cyan.
    pub cyan: Rgba,
    /// ANSI color 7: normal white.
    pub white: Rgba,
    /// ANSI color 8: bright black (dimmed / comment neutral).
    pub bright_black: Rgba,
    /// ANSI color 9: bright red.
    pub bright_red: Rgba,
    /// ANSI color 10: bright green.
    pub bright_green: Rgba,
    /// ANSI color 11: bright yellow.
    pub bright_yellow: Rgba,
    /// ANSI color 12: bright blue.
    pub bright_blue: Rgba,
    /// ANSI color 13: bright magenta.
    pub bright_magenta: Rgba,
    /// ANSI color 14: bright cyan.
    pub bright_cyan: Rgba,
    /// ANSI color 15: bright white.
    pub bright_white: Rgba,
}

impl Default for AnsiPalette {
    fn default() -> Self {
        Self::kylver_default()
    }
}

impl AnsiPalette {
    /// Curated Arctic Dusk ANSI 16 palette for the canonical `kylver` preset.
    #[must_use]
    pub const fn kylver_default() -> Self {
        Self {
            black: Rgba::from_rgb8(0x1f, 0x2a, 0x35),
            red: Rgba::from_rgb8(0xe4, 0x7f, 0x84),
            green: Rgba::from_rgb8(0x8b, 0xc5, 0x9a),
            yellow: Rgba::from_rgb8(0xdc, 0xbb, 0x7f),
            blue: Rgba::from_rgb8(0x73, 0xba, 0xde),
            magenta: Rgba::from_rgb8(0xc5, 0x96, 0xc7),
            cyan: Rgba::from_rgb8(0x78, 0xc5, 0xc4),
            white: Rgba::from_rgb8(0xbb, 0xc9, 0xd2),
            bright_black: Rgba::from_rgb8(0x63, 0x78, 0x86),
            bright_red: Rgba::from_rgb8(0xf0, 0x96, 0x9a),
            bright_green: Rgba::from_rgb8(0xa2, 0xd6, 0xb0),
            bright_yellow: Rgba::from_rgb8(0xeb, 0xd0, 0x99),
            bright_blue: Rgba::from_rgb8(0x8e, 0xcc, 0xeb),
            bright_magenta: Rgba::from_rgb8(0xd6, 0xad, 0xd8),
            bright_cyan: Rgba::from_rgb8(0x94, 0xd8, 0xd7),
            bright_white: Rgba::from_rgb8(0xd2, 0xde, 0xe4),
        }
    }

    /// Returns all 16 colors ordered by ANSI index `0..=15`.
    #[must_use]
    pub const fn as_array(&self) -> [Rgba; 16] {
        [
            self.black,
            self.red,
            self.green,
            self.yellow,
            self.blue,
            self.magenta,
            self.cyan,
            self.white,
            self.bright_black,
            self.bright_red,
            self.bright_green,
            self.bright_yellow,
            self.bright_blue,
            self.bright_magenta,
            self.bright_cyan,
            self.bright_white,
        ]
    }

    /// Constructs an [`AnsiPalette`] from an array ordered by ANSI index `0..=15`.
    #[must_use]
    pub const fn from_array(colors: [Rgba; 16]) -> Self {
        Self {
            black: colors[0],
            red: colors[1],
            green: colors[2],
            yellow: colors[3],
            blue: colors[4],
            magenta: colors[5],
            cyan: colors[6],
            white: colors[7],
            bright_black: colors[8],
            bright_red: colors[9],
            bright_green: colors[10],
            bright_yellow: colors[11],
            bright_blue: colors[12],
            bright_magenta: colors[13],
            bright_cyan: colors[14],
            bright_white: colors[15],
        }
    }

    /// Deterministically derives a balanced, WCAG-legible 16-color ANSI palette from `tokens`.
    ///
    /// - Seeds `red`, `green`, `yellow`, and (when hue-compatible) `blue`/`magenta`/`cyan` from
    ///   `tokens.text.*`, synthesizing any missing hues in perceptual OKLab matching the theme's
    ///   chromatic lightness and saturation.
    /// - Guarantees ANSI chromatic slots `1..=6` and `9..=14` meet at least `3.0:1` WCAG contrast
    ///   against `tokens.surface.base`, `white` (`7`) meets `>= 4.5:1`, and `bright_white` (`15`)
    ///   meets `>= 7.0:1` on both dark and light themes.
    #[must_use]
    pub fn derive_from(tokens: &SemanticTokens) -> Self {
        let bg = tokens.surface.base.with_alpha(1.0);
        let is_light = tokens.is_light;
        let prefer_lighter = !is_light;

        // Compute representative chromatic lightness and chroma from existing semantic colors.
        let seeds = [
            tokens.text.danger,
            tokens.text.success,
            tokens.text.warning,
            tokens.text.accent,
        ];
        let seed_labs = seeds.map(srgb_to_oklab);
        let avg_l = seed_labs.iter().map(|lab| lab.l).sum::<f32>() / 4.0;
        let avg_c = seed_labs.iter().map(|lab| lab.chroma()).sum::<f32>() / 4.0;
        let synth_l = if is_light {
            avg_l.clamp(0.42, 0.56)
        } else {
            avg_l.clamp(0.68, 0.80)
        };
        let synth_c = avg_c.clamp(0.10, 0.16);

        let accent_opaque = tokens.text.accent.with_alpha(1.0);
        let accent_lab = srgb_to_oklab(accent_opaque);
        let accent_hue_deg = accent_lab.hue_radians().to_degrees().rem_euclid(360.0);
        let accent_is_chromatic = accent_lab.chroma() >= 0.05;

        let synth_hue =
            |deg: f32| oklab_to_srgb(Oklab::from_lch(synth_l, synth_c, deg.to_radians()), 1.0);

        let raw_red = tokens.text.danger.with_alpha(1.0);
        let raw_green = tokens.text.success.with_alpha(1.0);
        let raw_yellow = tokens.text.warning.with_alpha(1.0);
        let raw_blue = if accent_is_chromatic && (215.0..280.0).contains(&accent_hue_deg) {
            accent_opaque
        } else {
            synth_hue(252.0)
        };
        let raw_magenta = if accent_is_chromatic && (280.0..345.0).contains(&accent_hue_deg) {
            accent_opaque
        } else {
            synth_hue(312.0)
        };
        let raw_cyan = if accent_is_chromatic && (170.0..215.0).contains(&accent_hue_deg) {
            accent_opaque
        } else {
            synth_hue(198.0)
        };

        let chroma_floor = 3.2_f32;
        let red = ensure_contrast(raw_red, bg, chroma_floor, prefer_lighter);
        let green = ensure_contrast(raw_green, bg, chroma_floor, prefer_lighter);
        let yellow = ensure_contrast(raw_yellow, bg, chroma_floor, prefer_lighter);
        let blue = ensure_contrast(raw_blue, bg, chroma_floor, prefer_lighter);
        let magenta = ensure_contrast(raw_magenta, bg, chroma_floor, prefer_lighter);
        let cyan = ensure_contrast(raw_cyan, bg, chroma_floor, prefer_lighter);

        let derive_bright = |base_color: Rgba| {
            let shifted = if is_light {
                base_color
                    .shift_oklab_lightness(-0.05)
                    .scale_oklab_chroma(1.12)
            } else {
                base_color
                    .shift_oklab_lightness(0.06)
                    .scale_oklab_chroma(1.08)
            };
            ensure_contrast(shifted.with_alpha(1.0), bg, chroma_floor, prefer_lighter)
        };

        let black = if is_light {
            tokens
                .surface
                .elevated
                .with_alpha(1.0)
                .shift_oklab_lightness(-0.04)
        } else {
            tokens
                .surface
                .bar
                .with_alpha(1.0)
                .shift_oklab_lightness(-0.02)
        };

        let bright_black = if is_light {
            ensure_contrast(tokens.text.muted.with_alpha(1.0), bg, 3.0, false)
        } else {
            let muted_mix = tokens
                .border
                .base
                .with_alpha(1.0)
                .blend(tokens.text.muted.with_alpha(1.0), 0.55);
            ensure_contrast(muted_mix, bg, 2.6, true)
        };

        let white = ensure_contrast(tokens.text.base.with_alpha(1.0), bg, 4.5, prefer_lighter);
        let bright_white =
            ensure_contrast(tokens.text.strong.with_alpha(1.0), bg, 7.0, prefer_lighter);

        Self {
            black,
            red,
            green,
            yellow,
            blue,
            magenta,
            cyan,
            white,
            bright_black,
            bright_red: derive_bright(red),
            bright_green: derive_bright(green),
            bright_yellow: derive_bright(yellow),
            bright_blue: derive_bright(blue),
            bright_magenta: derive_bright(magenta),
            bright_cyan: derive_bright(cyan),
            bright_white,
        }
    }

    /// Transforms this ANSI 16 palette for `tone` against the tone-adjusted `base_surface`.
    ///
    /// - [`ThemeTone::Default`] returns `*self` unmodified.
    /// - [`ThemeTone::Darker`] and [`ThemeTone::Lighter`] apply subtle OKLab lightness shifts and
    ///   preserve WCAG legibility against `base_surface` (`>= 3.0:1` for chromatic colors,
    ///   `>= 4.5:1` for `white`, `>= 7.0:1` for `bright_white`).
    /// - [`ThemeTone::Contrast`] boosts chromatic separation and enforces stricter floors
    ///   (`>= 4.5:1` for all chromatic slots `1..=6` and `9..=14`, `>= 3.5:1` for `bright_black`,
    ///   `>= 7.0:1` for `white`, and `>= 10.0:1` for `bright_white`).
    #[must_use]
    pub fn with_tone(&self, base_surface: Rgba, is_light: bool, tone: ThemeTone) -> Self {
        if tone == ThemeTone::Default {
            return *self;
        }

        let bg = base_surface.with_alpha(1.0);
        let prefer_lighter = !is_light;
        let dir = if prefer_lighter { 1.0_f32 } else { -1.0_f32 };
        let mut colors = self.as_array();

        match tone {
            ThemeTone::Default => {}
            ThemeTone::Darker => {
                let shift = if is_light { -0.03 } else { -0.02 };
                colors[0] = colors[0].with_alpha(1.0).shift_oklab_lightness(-0.04);
                for idx in [1, 2, 3, 4, 5, 6, 9, 10, 11, 12, 13, 14] {
                    colors[idx] = ensure_contrast(
                        colors[idx].with_alpha(1.0).shift_oklab_lightness(shift),
                        bg,
                        3.0,
                        prefer_lighter,
                    );
                }
                colors[8] = ensure_contrast(
                    colors[8].with_alpha(1.0).shift_oklab_lightness(shift),
                    bg,
                    2.2,
                    prefer_lighter,
                );
                colors[7] = ensure_contrast(colors[7].with_alpha(1.0), bg, 4.5, prefer_lighter);
                colors[15] = ensure_contrast(colors[15].with_alpha(1.0), bg, 7.0, prefer_lighter);
            }
            ThemeTone::Lighter => {
                let shift = if is_light { 0.015 } else { 0.025 };
                colors[0] = colors[0]
                    .with_alpha(1.0)
                    .shift_oklab_lightness(if is_light { 0.02 } else { 0.035 });
                for idx in [1, 2, 3, 4, 5, 6, 9, 10, 11, 12, 13, 14] {
                    colors[idx] = ensure_contrast(
                        colors[idx].with_alpha(1.0).shift_oklab_lightness(shift),
                        bg,
                        3.0,
                        prefer_lighter,
                    );
                }
                colors[8] = ensure_contrast(
                    colors[8].with_alpha(1.0).shift_oklab_lightness(shift),
                    bg,
                    2.2,
                    prefer_lighter,
                );
                colors[7] = ensure_contrast(colors[7].with_alpha(1.0), bg, 4.5, prefer_lighter);
                colors[15] = ensure_contrast(colors[15].with_alpha(1.0), bg, 7.0, prefer_lighter);
            }
            ThemeTone::Contrast => {
                colors[0] = colors[0].with_alpha(1.0).shift_oklab_lightness(-0.05);
                for idx in [1, 2, 3, 4, 5, 6, 9, 10, 11, 12, 13, 14] {
                    colors[idx] = ensure_contrast(
                        colors[idx]
                            .with_alpha(1.0)
                            .scale_oklab_chroma(1.12)
                            .shift_oklab_lightness(dir * 0.045),
                        bg,
                        4.5,
                        prefer_lighter,
                    );
                }
                colors[8] = ensure_contrast(
                    colors[8].with_alpha(1.0).shift_oklab_lightness(dir * 0.08),
                    bg,
                    3.5,
                    prefer_lighter,
                );
                colors[7] = ensure_contrast(
                    colors[7].with_alpha(1.0).shift_oklab_lightness(dir * 0.05),
                    bg,
                    7.0,
                    prefer_lighter,
                );
                colors[15] = ensure_contrast(
                    colors[15].with_alpha(1.0).shift_oklab_lightness(dir * 0.05),
                    bg,
                    10.0,
                    prefer_lighter,
                );
            }
        }

        Self::from_array(colors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presets::{bundled_presets, kylver_light};

    #[test]
    fn ansi_palette_array_and_serde_round_trip() {
        let palette = AnsiPalette::default();
        let arr = palette.as_array();
        assert_eq!(AnsiPalette::from_array(arr), palette);

        let serialized = toml::to_string_pretty(&palette).expect("serialize AnsiPalette");
        let parsed: AnsiPalette = toml::from_str(&serialized).expect("deserialize AnsiPalette");
        assert_eq!(parsed, palette);
    }

    #[test]
    fn derive_from_meets_wcag_on_dark_and_light_custom_themes() {
        // Minimal custom dark theme with a non-blue pink accent.
        let mut custom_dark = SemanticTokens::dark_default();
        custom_dark.ansi = None;
        custom_dark.surface.base = Rgba::from_rgb8(0x1c, 0x1e, 0x24);
        custom_dark.text.accent = Rgba::from_rgb8(0xff, 0x55, 0xaa);

        // Minimal custom light theme.
        let mut custom_light = kylver_light();
        custom_light.ansi = None;
        custom_light.surface.base = Rgba::from_rgb8(0xf6, 0xf4, 0xee);
        custom_light.text.accent = Rgba::from_rgb8(0x0f, 0x76, 0x6e);

        for theme in [&custom_dark, &custom_light] {
            let derived = AnsiPalette::derive_from(theme);
            let bg = theme.surface.base;
            let colors = derived.as_array();

            for idx in [1, 2, 3, 4, 5, 6, 9, 10, 11, 12, 13, 14] {
                let cr = bg.contrast_ratio(colors[idx]);
                assert!(
                    cr >= 3.0,
                    "derived ANSI color {idx} on `{}` had contrast {cr:.2} < 3.0",
                    theme.name
                );
            }
            assert!(
                bg.contrast_ratio(derived.white) >= 4.5,
                "derived white on `{}` must meet >= 4.5:1",
                theme.name
            );
            assert!(
                bg.contrast_ratio(derived.bright_white) >= 7.0,
                "derived bright_white on `{}` must meet >= 7.0:1",
                theme.name
            );
        }
    }

    #[test]
    fn ansi_with_tone_enforces_legibility_for_all_presets_and_tones() {
        for preset in bundled_presets() {
            let explicit = preset
                .ansi
                .expect("bundled preset should ship curated ansi");
            assert_eq!(preset.resolved_ansi(), explicit);
            assert_eq!(
                explicit.with_tone(preset.surface.base, preset.is_light, ThemeTone::Default),
                explicit
            );

            for tone in ThemeTone::ALL {
                let toned = preset.with_tone(tone);
                let ansi = toned.resolved_ansi();
                let bg = toned.surface.base;
                let colors = ansi.as_array();

                let chroma_floor = if tone == ThemeTone::Contrast {
                    4.5
                } else {
                    3.0
                };
                let white_floor = if tone == ThemeTone::Contrast {
                    7.0
                } else {
                    4.5
                };
                let bright_white_floor = if tone == ThemeTone::Contrast {
                    10.0
                } else {
                    7.0
                };

                for idx in [1, 2, 3, 4, 5, 6, 9, 10, 11, 12, 13, 14] {
                    let cr = bg.contrast_ratio(colors[idx]);
                    assert!(
                        cr >= chroma_floor,
                        "preset `{}` tone `{tone}` ANSI {idx} contrast {cr:.2} < {chroma_floor}",
                        preset.name
                    );
                }
                assert!(
                    bg.contrast_ratio(ansi.white) >= white_floor,
                    "preset `{}` tone `{tone}` ANSI white contrast {:.2} < {white_floor}",
                    preset.name,
                    bg.contrast_ratio(ansi.white)
                );
                assert!(
                    bg.contrast_ratio(ansi.bright_white) >= bright_white_floor,
                    "preset `{}` tone `{tone}` ANSI bright_white contrast {:.2} < {bright_white_floor}",
                    preset.name,
                    bg.contrast_ratio(ansi.bright_white)
                );
                if tone == ThemeTone::Contrast {
                    assert!(
                        bg.contrast_ratio(ansi.bright_black) >= 3.5,
                        "preset `{}` Contrast ANSI bright_black contrast {:.2} < 3.5",
                        preset.name,
                        bg.contrast_ratio(ansi.bright_black)
                    );
                }
            }
        }
    }
}
