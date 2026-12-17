// SPDX-License-Identifier: MIT

//! WCAG contrast search and foreground adjustments for a tone-adjusted surface.
use super::{Oklab, Rgba, ThemeTone, oklab_to_srgb, srgb_to_oklab};
use crate::tokens::{BorderTokens, TextTokens};

/// Adjusts `fg` along perceptual OKLab lightness (preserving hue and alpha) until its WCAG 2.1
/// contrast ratio against `bg` meets `min_ratio` (or reaches the highest achievable contrast).
///
/// When `prefer_lighter` is `true`, lightness is raised toward white; when `false`, lightness is
/// lowered toward black.
#[must_use]
pub(crate) fn ensure_contrast(fg: Rgba, bg: Rgba, min_ratio: f32, prefer_lighter: bool) -> Rgba {
    let fg = fg.sanitized();
    let bg_opaque = bg.sanitized().with_alpha(1.0);
    // Include a small quantization cushion so #rrggbb round-trips stay strictly above `min_ratio`.
    let target_ratio = if min_ratio.is_finite() {
        (min_ratio.max(1.0) + 0.06).min(21.0)
    } else {
        1.0
    };
    if fg.contrast_ratio(bg_opaque) >= target_ratio {
        return fg;
    }

    let search = ContrastSearch {
        lab: srgb_to_oklab(fg),
        alpha: fg.a,
        bg: bg_opaque,
        target_ratio,
    };
    let primary = search.toward(prefer_lighter);
    if primary.contrast_ratio(bg_opaque) >= target_ratio {
        return primary;
    }
    let fallback = search.toward(!prefer_lighter);
    if fallback.contrast_ratio(bg_opaque) > primary.contrast_ratio(bg_opaque) {
        fallback
    } else {
        primary
    }
}

struct ContrastSearch {
    lab: Oklab,
    alpha: f32,
    bg: Rgba,
    target_ratio: f32,
}

impl ContrastSearch {
    fn toward(&self, go_lighter: bool) -> Rgba {
        let at = |l| oklab_to_srgb(Oklab { l, ..self.lab }, self.alpha);
        let extreme = at(if go_lighter { 1.0 } else { 0.0 });
        if extreme.contrast_ratio(self.bg) < self.target_ratio {
            return extreme;
        }
        let (mut lo, mut hi) = if go_lighter {
            (self.lab.l, 1.0)
        } else {
            (0.0, self.lab.l)
        };
        for _ in 0..24 {
            let mid = 0.5 * (lo + hi);
            let meets = at(mid).contrast_ratio(self.bg) >= self.target_ratio;
            // A passing lighter candidate or a failing darker one sets the upper bound.
            if meets == go_lighter {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        at(if go_lighter { hi } else { lo })
    }
}

pub(super) struct Foreground {
    pub(super) bg: Rgba,
    pub(super) prefer_lighter: bool,
}

impl Foreground {
    pub(super) fn surface_accent(&self, accent: Rgba, tone: ThemeTone) -> Rgba {
        match tone {
            ThemeTone::Default => accent,
            ThemeTone::Darker => self.legible(
                accent.shift_oklab_lightness(if self.prefer_lighter { -0.015 } else { -0.02 }),
                3.5,
            ),
            ThemeTone::Lighter => self.legible(
                accent.shift_oklab_lightness(if self.prefer_lighter { 0.02 } else { 0.015 }),
                3.5,
            ),
            ThemeTone::Contrast => self.legible(accent.scale_oklab_chroma(1.12), 4.5),
        }
    }

    fn legible(&self, color: Rgba, floor: f32) -> Rgba {
        ensure_contrast(color, self.bg, floor, self.prefer_lighter)
    }

    fn direction(&self) -> f32 {
        if self.prefer_lighter { 1.0 } else { -1.0 }
    }

    pub(super) fn borders(&self, border: BorderTokens, tone: ThemeTone) -> BorderTokens {
        let shift = match (tone, self.prefer_lighter) {
            (ThemeTone::Default, _) => return border,
            (ThemeTone::Contrast, _) => return self.contrast_borders(border),
            (ThemeTone::Darker, false) => -0.04,
            (ThemeTone::Darker, true) => -0.03,
            (ThemeTone::Lighter, false) => 0.02,
            (ThemeTone::Lighter, true) => 0.04,
        };
        let subtle = self.legible(border.subtle.shift_oklab_lightness(shift), 1.25);
        let base_floor = (subtle.contrast_ratio(self.bg) + 0.15).max(1.6);
        let status = |color: Rgba| self.legible(color.shift_oklab_lightness(shift * 0.5), 3.0);
        BorderTokens {
            subtle,
            base: self.legible(border.base.shift_oklab_lightness(shift), base_floor),
            accent: status(border.accent),
            danger: status(border.danger),
        }
    }

    fn contrast_borders(&self, border: BorderTokens) -> BorderTokens {
        let dir = self.direction();
        let subtle = self.legible(border.subtle.shift_oklab_lightness(dir * 0.12), 3.0);
        let base_floor = (subtle.contrast_ratio(self.bg) + 0.5).max(3.6);
        BorderTokens {
            subtle,
            base: self.legible(border.base.shift_oklab_lightness(dir * 0.14), base_floor),
            accent: self.boost_accent(border.accent, 1.12),
            danger: self.boost_accent(border.danger, 1.12),
        }
    }

    fn boost_accent(&self, color: Rgba, chroma: f32) -> Rgba {
        self.legible(
            color
                .scale_oklab_chroma(chroma)
                .shift_oklab_lightness(self.direction() * 0.04),
            4.5,
        )
    }

    pub(super) fn text(&self, text: TextTokens, tone: ThemeTone) -> TextTokens {
        match tone {
            ThemeTone::Default => text,
            ThemeTone::Darker | ThemeTone::Lighter => TextTokens {
                strong: self.legible(text.strong, 7.0),
                base: self.legible(text.base, 4.5),
                muted: self.legible(text.muted, 3.5),
                accent: self.legible(text.accent, 4.0),
                danger: self.legible(text.danger, 4.0),
                warning: self.legible(text.warning, 4.0),
                success: self.legible(text.success, 4.0),
            },
            ThemeTone::Contrast => self.contrast_text(text),
        }
    }

    fn contrast_text(&self, text: TextTokens) -> TextTokens {
        let dir = self.direction();
        let base = self.legible(text.base.shift_oklab_lightness(dir * 0.05), 7.0);
        TextTokens {
            strong: self.strong_text(text.strong, base),
            base,
            muted: self.legible(text.muted.shift_oklab_lightness(dir * 0.08), 4.5),
            accent: self.boost_accent(text.accent, 1.10),
            danger: self.boost_accent(text.danger, 1.10),
            warning: self.boost_accent(text.warning, 1.10),
            success: self.boost_accent(text.success, 1.10),
        }
    }

    fn strong_text(&self, color: Rgba, base: Rgba) -> Rgba {
        let strong_floor = base.contrast_ratio(self.bg).max(10.0);
        let mut strong = self.legible(
            color.shift_oklab_lightness(self.direction() * 0.06),
            strong_floor,
        );
        // Guarantee `text.strong` never inverts behind `text.base` in lightness or contrast.
        let base_l = srgb_to_oklab(base).l;
        let mut strong_lab = srgb_to_oklab(strong);
        let inverted = if self.prefer_lighter {
            strong_lab.l < base_l
        } else {
            strong_lab.l > base_l
        };
        if inverted {
            strong_lab.l = base_l;
            strong = oklab_to_srgb(strong_lab, strong.a);
        }
        if strong.contrast_ratio(self.bg) < base.contrast_ratio(self.bg) {
            strong = self.legible(strong, base.contrast_ratio(self.bg));
        }
        strong
    }
}
