//! Perceptual OKLab color math and Strata-style [`ThemeTone`] palette transforms.
//!
//! Provides pure-Rust, zero-`unsafe` sRGB ↔ OKLab conversion with hue-preserving gamut clamping
//! and [`SemanticTokens::with_tone`], which shifts surface luminance ramps while preserving
//! monotonic elevation separation and enforcing WCAG 2.1 contrast floors across text, borders,
//! accents, and ANSI palettes.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::ansi::AnsiPalette;
use crate::color::Rgba;
use crate::error::TokenError;
use crate::tokens::{BorderTokens, SemanticTokens, SurfaceTokens, TextTokens};

/// Global tone/contrast modifier applied to resolved [`SemanticTokens`] and derived palettes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeTone {
    /// Unmodified base theme tokens and derived ramps.
    #[default]
    Default,
    /// Deeper surface luminance ramp (OLED-friendly / richer darks; slightly toned-down glare on
    /// light themes) while preserving monotonic elevation steps and WCAG text contrast.
    Darker,
    /// Lifted, softer surface luminance ramp (reduces harsh contrast on dark themes; airier bright
    /// surfaces on light themes) while keeping elevation separation and WCAG AA legibility intact.
    Lighter,
    /// High-contrast separation: pushes surfaces toward deeper/crisper extremes, sharpens borders
    /// and muted ink to meet elevated WCAG floors (`>= 10.0:1` strong text, `>= 7.0:1` base text,
    /// `>= 4.5:1` muted/status/accent ink, `>= 3.0:1` structural borders), and increases ANSI
    /// clarity.
    Contrast,
}

impl ThemeTone {
    /// All [`ThemeTone`] variants in canonical display order.
    pub const ALL: [ThemeTone; 4] = [Self::Default, Self::Darker, Self::Lighter, Self::Contrast];

    /// Returns the canonical kebab-case wire/TOML slug for this tone.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Darker => "darker",
            Self::Lighter => "lighter",
            Self::Contrast => "contrast",
        }
    }
}

impl fmt::Display for ThemeTone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ThemeTone {
    type Err = TokenError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "default" => Ok(Self::Default),
            "darker" => Ok(Self::Darker),
            "lighter" => Ok(Self::Lighter),
            "contrast" => Ok(Self::Contrast),
            _ => Err(TokenError::InvalidValue(format!(
                "unknown theme tone `{raw}` (expected default, darker, lighter, or contrast)"
            ))),
        }
    }
}

/// Perceptual OKLab color coordinates (`L` in `[0.0, 1.0]`, chromaticity axes `a` and `b`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Oklab {
    /// Perceptual lightness in `[0.0, 1.0]` (`0.0` = black, `1.0` = white).
    pub l: f32,
    /// Green–red chromaticity axis.
    pub a: f32,
    /// Blue–yellow chromaticity axis.
    pub b: f32,
}

impl Oklab {
    /// Returns the perceptual chroma magnitude `sqrt(a^2 + b^2)`.
    #[must_use]
    pub fn chroma(self) -> f32 {
        self.a.hypot(self.b)
    }

    /// Returns the hue angle in radians (`atan2(b, a)`).
    #[must_use]
    pub fn hue_radians(self) -> f32 {
        self.b.atan2(self.a)
    }

    /// Constructs an [`Oklab`] color from lightness `l`, chroma `c`, and hue angle in radians.
    #[must_use]
    pub fn from_lch(l: f32, c: f32, hue_rad: f32) -> Self {
        let l = if l.is_finite() {
            l.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let c = if c.is_finite() { c.max(0.0) } else { 0.0 };
        let h = if hue_rad.is_finite() { hue_rad } else { 0.0 };
        Self {
            l,
            a: c * h.cos(),
            b: c * h.sin(),
        }
    }
}

/// Converts an sRGB [`Rgba`] color into perceptual [`Oklab`] coordinates (ignoring alpha).
#[must_use]
pub fn srgb_to_oklab(color: Rgba) -> Oklab {
    let r = srgb_to_linear_f64(color.r);
    let g = srgb_to_linear_f64(color.g);
    let b = srgb_to_linear_f64(color.b);

    let l = 0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b;
    let m = 0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b;
    let s = 0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b;

    let l_ = l.cbrt();
    let m_ = m.cbrt();
    let s_ = s.cbrt();

    let ok_l = 0.210_454_255_3 * l_ + 0.793_617_785_0 * m_ - 0.004_072_046_8 * s_;
    let ok_a = 1.977_998_495_1 * l_ - 2.428_592_205_0 * m_ + 0.450_593_709_9 * s_;
    let ok_b = 0.025_904_037_1 * l_ + 0.782_771_766_2 * m_ - 0.808_675_766_0 * s_;

    Oklab {
        l: ok_l.clamp(0.0, 1.0) as f32,
        a: ok_a as f32,
        b: ok_b as f32,
    }
}

/// Converts perceptual [`Oklab`] coordinates and an alpha value back into a gamut-clamped sRGB
/// [`Rgba`] color.
///
/// Out-of-gamut colors are mapped back into the sRGB cube by reducing chroma along constant
/// lightness `L` and hue angle so hues do not skew when pushing colors lighter or darker.
#[must_use]
pub fn oklab_to_srgb(lab: Oklab, alpha: f32) -> Rgba {
    let a_clamped = if alpha.is_finite() {
        alpha.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let l = if lab.l.is_finite() {
        f64::from(lab.l).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (mut a, mut b) = if lab.a.is_finite() && lab.b.is_finite() {
        (f64::from(lab.a), f64::from(lab.b))
    } else {
        (0.0, 0.0)
    };

    if l <= 0.0 {
        return Rgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: a_clamped,
        };
    }
    if l >= 1.0 {
        return Rgba {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: a_clamped,
        };
    }

    // Pre-cap extreme chroma onto the unit circle along the exact same hue angle before bisection.
    // All in-gamut sRGB colors have OKLab chroma < 0.33, so any chroma > 1.0 is strictly out of
    // gamut and capping prevents overflow or precision collapse to gray during binary search.
    let chroma = a.hypot(b);
    if !chroma.is_finite() {
        a = 0.0;
        b = 0.0;
    } else if chroma > 1.0 {
        a /= chroma;
        b /= chroma;
    }

    let (mut lr, mut lg, mut lb) = oklab_to_linear_srgb(l, a, b);
    if !in_unit_gamut(lr, lg, lb) {
        let mut lo = 0.0_f64;
        let mut hi = 1.0_f64;
        for _ in 0..18 {
            let mid = 0.5 * (lo + hi);
            let (tr, tg, tb) = oklab_to_linear_srgb(l, a * mid, b * mid);
            if in_unit_gamut(tr, tg, tb) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        (lr, lg, lb) = oklab_to_linear_srgb(l, a * lo, b * lo);
    }

    Rgba {
        r: linear_to_srgb_f32(lr),
        g: linear_to_srgb_f32(lg),
        b: linear_to_srgb_f32(lb),
        a: a_clamped,
    }
}

fn sanitize_rgba(color: Rgba) -> Rgba {
    let clamp_c = |v: f32, fallback: f32| {
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            fallback
        }
    };
    Rgba {
        r: clamp_c(color.r, 0.0),
        g: clamp_c(color.g, 0.0),
        b: clamp_c(color.b, 0.0),
        a: clamp_c(color.a, 1.0),
    }
}

impl Rgba {
    /// Shifts this color's perceptual OKLab lightness by `delta_l` while preserving hue, alpha,
    /// and sRGB gamut bounds.
    #[must_use]
    pub fn shift_oklab_lightness(self, delta_l: f32) -> Self {
        let base = sanitize_rgba(self);
        if !delta_l.is_finite() || delta_l == 0.0 {
            return base;
        }
        let mut lab = srgb_to_oklab(base);
        lab.l = (lab.l + delta_l).clamp(0.0, 1.0);
        oklab_to_srgb(lab, base.a)
    }

    /// Scales this color's perceptual OKLab chroma by `factor` (clamped non-negative) while
    /// preserving lightness, hue, alpha, and sRGB gamut bounds.
    #[must_use]
    pub fn scale_oklab_chroma(self, factor: f32) -> Self {
        let base = sanitize_rgba(self);
        if !factor.is_finite() || (factor - 1.0).abs() < f32::EPSILON {
            return base;
        }
        let scale = f64::from(factor.max(0.0));
        let mut lab = srgb_to_oklab(base);
        let c = f64::from(lab.a).hypot(f64::from(lab.b));
        if c > 0.0 {
            let target_c = (c * scale).min(1.0);
            let ratio = target_c / c;
            lab.a = (f64::from(lab.a) * ratio) as f32;
            lab.b = (f64::from(lab.b) * ratio) as f32;
        }
        oklab_to_srgb(lab, base.a)
    }
}

/// Adjusts `fg` along perceptual OKLab lightness (preserving hue and alpha) until its WCAG 2.1
/// contrast ratio against `bg` meets `min_ratio` (or reaches the highest achievable contrast).
///
/// When `prefer_lighter` is `true`, lightness is raised toward white; when `false`, lightness is
/// lowered toward black.
#[must_use]
pub(crate) fn ensure_contrast(fg: Rgba, bg: Rgba, min_ratio: f32, prefer_lighter: bool) -> Rgba {
    let fg = sanitize_rgba(fg);
    let bg_opaque = sanitize_rgba(bg).with_alpha(1.0);
    // Include a small quantization cushion so #rrggbb round-trips stay strictly above `min_ratio`.
    let target_ratio = if min_ratio.is_finite() {
        (min_ratio.max(1.0) + 0.06).min(21.0)
    } else {
        1.0
    };
    if fg.contrast_ratio(bg_opaque) >= target_ratio {
        return fg;
    }

    let lab = srgb_to_oklab(fg);

    let search_direction = |go_lighter: bool| -> Rgba {
        let extreme_l = if go_lighter { 1.0_f32 } else { 0.0_f32 };
        let extreme = oklab_to_srgb(
            Oklab {
                l: extreme_l,
                a: lab.a,
                b: lab.b,
            },
            fg.a,
        );
        if extreme.contrast_ratio(bg_opaque) < target_ratio {
            return extreme;
        }

        let mut lo = if go_lighter { lab.l } else { 0.0 };
        let mut hi = if go_lighter { 1.0 } else { lab.l };
        for _ in 0..24 {
            let mid = 0.5 * (lo + hi);
            let candidate = oklab_to_srgb(
                Oklab {
                    l: mid,
                    a: lab.a,
                    b: lab.b,
                },
                fg.a,
            );
            let meets = candidate.contrast_ratio(bg_opaque) >= target_ratio;
            if go_lighter {
                if meets {
                    hi = mid;
                } else {
                    lo = mid;
                }
            } else if meets {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let best_l = if go_lighter { hi } else { lo };
        oklab_to_srgb(
            Oklab {
                l: best_l,
                a: lab.a,
                b: lab.b,
            },
            fg.a,
        )
    };

    let primary = search_direction(prefer_lighter);
    if primary.contrast_ratio(bg_opaque) >= target_ratio {
        return primary;
    }
    let fallback = search_direction(!prefer_lighter);
    if fallback.contrast_ratio(bg_opaque) > primary.contrast_ratio(bg_opaque) {
        fallback
    } else {
        primary
    }
}

impl SemanticTokens {
    /// Returns a copy of these tokens transformed according to `tone`.
    ///
    /// - [`ThemeTone::Default`] returns an unmodified clone.
    /// - [`ThemeTone::Darker`] deepens the surface ramp while preserving monotonic elevation
    ///   ordering and WCAG contrast floors.
    /// - [`ThemeTone::Lighter`] gently lifts the surface ramp while preserving monotonic elevation
    ///   ordering and WCAG contrast floors.
    /// - [`ThemeTone::Contrast`] widens surface, text, border, and accent separation to meet
    ///   boosted WCAG contrast floors (`text.strong >= 10.0`, `text.base >= 7.0`,
    ///   `text.muted >= 4.5`, `border.subtle`/`border.base >= 3.0`, accents/status `>= 4.5`).
    ///
    /// For non-default tones, [`Self::ansi`] is materialized and transformed via
    /// [`AnsiPalette::with_tone`] against the tone-adjusted `surface.base` (deriving first from
    /// the tone-adjusted tokens when [`Self::ansi`] was `None`).
    #[must_use]
    pub fn with_tone(&self, tone: ThemeTone) -> Self {
        if tone == ThemeTone::Default {
            return self.clone();
        }

        let is_light = self.is_light;
        let prefer_lighter = !is_light;

        let surface = transform_surfaces(self.surface, is_light, tone);
        let base_bg = surface.base;
        let border = transform_borders(self.border, base_bg, is_light, tone);
        let text = transform_text(self.text, base_bg, is_light, tone);

        // Enforce accent contrast on Contrast mode and keep it visible across all tones.
        let mut final_surface = surface;
        final_surface.accent = match tone {
            ThemeTone::Default => final_surface.accent,
            ThemeTone::Darker => ensure_contrast(
                final_surface
                    .accent
                    .shift_oklab_lightness(if is_light { -0.02 } else { -0.015 }),
                base_bg,
                3.5,
                prefer_lighter,
            ),
            ThemeTone::Lighter => ensure_contrast(
                final_surface
                    .accent
                    .shift_oklab_lightness(if is_light { 0.015 } else { 0.02 }),
                base_bg,
                3.5,
                prefer_lighter,
            ),
            ThemeTone::Contrast => ensure_contrast(
                final_surface.accent.scale_oklab_chroma(1.12),
                base_bg,
                4.5,
                prefer_lighter,
            ),
        };

        let mut toned = Self {
            name: self.name.clone(),
            is_light: self.is_light,
            base_radius: self.base_radius,
            roundness: self.roundness,
            decoration: self.decoration.clone(),
            wallpaper: self.wallpaper.clone(),
            wallpaper_fit: self.wallpaper_fit,
            surface: final_surface,
            border,
            text,
            space: self.space,
            typography: self.typography.clone(),
            motion: self.motion,
            transparency: self.transparency,
            effects: self.effects,
            ansi: None,
            external: self.external.clone(),
        };

        let base_ansi = self
            .ansi
            .unwrap_or_else(|| AnsiPalette::derive_from(&toned));
        toned.ansi = Some(base_ansi.with_tone(base_bg, is_light, tone));
        toned
    }
}

fn transform_surfaces(surface: SurfaceTokens, is_light: bool, tone: ThemeTone) -> SurfaceTokens {
    let tiers = [
        sanitize_rgba(surface.bar),
        sanitize_rgba(surface.base),
        sanitize_rgba(surface.raised),
        sanitize_rgba(surface.elevated),
        sanitize_rgba(surface.overlay),
    ];
    let oklabs = tiers.map(srgb_to_oklab);

    // Partition surfaces by polarity so a dark top bar (`L < 0.5`) on a light theme (or a light
    // chrome surface on a dark theme) stays in its own polarity rather than being bleached or
    // cancelling the primary surface ramp shift. `surface.base` (index 1) always belongs to the
    // primary theme polarity.
    let mut primary_indices = Vec::with_capacity(5);
    let mut opposite_indices = Vec::with_capacity(5);
    for (idx, lab) in oklabs.iter().enumerate() {
        let matches_primary = idx == 1 || (is_light && lab.l >= 0.5) || (!is_light && lab.l < 0.5);
        if matches_primary {
            primary_indices.push(idx);
        } else {
            opposite_indices.push(idx);
        }
    }

    let mut out_tiers = tiers;
    apply_surface_group(
        &primary_indices,
        Some(1),
        is_light,
        tone,
        &tiers,
        &oklabs,
        &mut out_tiers,
    );
    if !opposite_indices.is_empty() {
        apply_surface_group(
            &opposite_indices,
            None,
            !is_light,
            tone,
            &tiers,
            &oklabs,
            &mut out_tiers,
        );
    }

    let scrim = match tone {
        ThemeTone::Default => sanitize_rgba(surface.scrim),
        ThemeTone::Darker => surface.scrim.shift_oklab_lightness(-0.03),
        ThemeTone::Lighter => surface.scrim.shift_oklab_lightness(0.02),
        ThemeTone::Contrast => surface.scrim.shift_oklab_lightness(-0.05),
    };

    SurfaceTokens {
        bar: out_tiers[0],
        base: out_tiers[1],
        raised: out_tiers[2],
        elevated: out_tiers[3],
        overlay: out_tiers[4],
        accent: sanitize_rgba(surface.accent),
        scrim,
    }
}

fn apply_surface_group(
    indices: &[usize],
    base_tier_idx: Option<usize>,
    group_is_light: bool,
    tone: ThemeTone,
    tiers: &[Rgba; 5],
    oklabs: &[Oklab; 5],
    out_tiers: &mut [Rgba; 5],
) {
    if indices.is_empty() {
        return;
    }

    let mut sorted_idx = indices.to_vec();
    sorted_idx.sort_by(|&a, &b| oklabs[a].l.total_cmp(&oklabs[b].l));

    let mut ranks = [0usize; 5];
    let mut rank_orig_l: Vec<f32> = Vec::with_capacity(indices.len());
    for &idx in &sorted_idx {
        let l = oklabs[idx].l;
        if let Some(&prev_l) = rank_orig_l.last()
            && (l - prev_l).abs() <= 1e-4
        {
            ranks[idx] = rank_orig_l.len() - 1;
        } else {
            ranks[idx] = rank_orig_l.len();
            rank_orig_l.push(l);
        }
    }

    let base_rank = base_tier_idx.map(|idx| ranks[idx]);
    let new_rank_l = shift_surface_ranks(&rank_orig_l, base_rank, group_is_light, tone);
    let chroma_scale = match (group_is_light, tone) {
        (false, ThemeTone::Contrast) => 0.85,
        (true, ThemeTone::Contrast) => 0.80,
        (false, ThemeTone::Darker) => 0.94,
        _ => 1.0,
    };

    for &idx in indices {
        let orig = tiers[idx];
        let mut lab = oklabs[idx];
        lab.l = new_rank_l[ranks[idx]];
        lab.a *= chroma_scale;
        lab.b *= chroma_scale;
        out_tiers[idx] = oklab_to_srgb(lab, orig.a);
    }
}

fn shift_surface_ranks(
    rank_orig_l: &[f32],
    base_rank: Option<usize>,
    is_light: bool,
    tone: ThemeTone,
) -> Vec<f32> {
    let k = rank_orig_l.len();
    if k == 0 {
        return Vec::new();
    }

    let mut out: Vec<f32> = rank_orig_l.to_vec();
    let orig_min = rank_orig_l[0];
    let orig_max = rank_orig_l[k - 1];

    if !is_light {
        match tone {
            ThemeTone::Default => {}
            ThemeTone::Darker => {
                let floor = orig_min.min(0.075);
                let ceil = 0.48_f32.max(orig_max).min(1.0);
                let min_step = 0.014_f32;
                for i in 0..k {
                    out[i] = (rank_orig_l[i] - 0.055).max(floor);
                }
                // Preserve strict monotonic separation without ever lifting any tier above its
                // original lightness (important for pure-black OLED themes).
                for i in 1..k {
                    let orig_gap = (rank_orig_l[i] - rank_orig_l[i - 1]).max(0.0);
                    let step = min_step.min(orig_gap);
                    out[i] = out[i].max(out[i - 1] + step).min(rank_orig_l[i]).min(ceil);
                }
            }
            ThemeTone::Lighter => {
                // Ensure ceil is never below the theme's own highest dark tier (dark saturated
                // blues/purples can have OKLab L up to ~0.563 while still having luminance < 0.179).
                let ceil = 0.53_f32
                    .max((orig_max + 0.04).min(0.56))
                    .max(orig_max)
                    .min(1.0);
                let anchor_rank = base_rank.unwrap_or(0);
                let base_cap = rank_orig_l[anchor_rank].max(0.45).min(ceil);
                let min_step = 0.014_f32;
                for l in &mut out {
                    *l += 0.055;
                }
                if out[anchor_rank] > base_cap {
                    let drop = out[anchor_rank] - base_cap;
                    for l in &mut out {
                        *l -= drop;
                    }
                }
                for i in 0..k {
                    out[i] = out[i].max(rank_orig_l[i]).min(ceil);
                }
                let floor = out[0].clamp(0.05_f32.min(ceil), ceil);
                enforce_min_step_up(&mut out, min_step, floor, ceil);
            }
            ThemeTone::Contrast => {
                let floor = orig_min.min(0.055);
                let ceil = 0.45_f32.max(orig_max).min(1.0);
                let anchor_rank = base_rank.unwrap_or(0);
                let min_step = 0.016_f32;

                // Push `0..=anchor_rank` (including `bar` and `base`) deeper without ever
                // lightening them above their original lightness, even for pure-black OLED themes.
                for i in 0..=anchor_rank {
                    out[i] = (rank_orig_l[i] - 0.075).max(floor);
                }
                for i in 1..=anchor_rank {
                    let orig_gap = (rank_orig_l[i] - rank_orig_l[i - 1]).max(0.0);
                    let step = min_step.min(orig_gap);
                    out[i] = out[i].max(out[i - 1] + step).min(rank_orig_l[i]);
                }

                // Widen elevation tiers strictly above `anchor_rank` upward from `out[anchor_rank]`.
                let base_out = out[anchor_rank];
                let orig_base = rank_orig_l[anchor_rank];
                for i in (anchor_rank + 1)..k {
                    out[i] = (base_out + (rank_orig_l[i] - orig_base) * 1.20).min(ceil);
                }
                if anchor_rank + 1 < k {
                    let upper_floor = base_out.min(ceil);
                    enforce_min_step_up(&mut out[anchor_rank..], min_step, upper_floor, ceil);
                    // Re-pin `out[anchor_rank]` if upper compression nudged it.
                    out[anchor_rank] = out[anchor_rank].min(rank_orig_l[anchor_rank]);
                }
            }
        }
    } else {
        match tone {
            ThemeTone::Default => {}
            ThemeTone::Darker => {
                let floor = orig_min.min(0.68);
                let ceil = 0.99_f32.max(orig_max).min(1.0);
                let min_step = 0.012_f32;
                for l in &mut out {
                    *l -= 0.045;
                }
                if out[0] < floor {
                    let lift = floor - out[0];
                    for l in &mut out {
                        *l += lift;
                    }
                }
                enforce_min_step_up(&mut out, min_step, floor, ceil);
            }
            ThemeTone::Lighter => {
                let min_step = 0.009_f32;
                if orig_max + 0.035 <= 1.0 {
                    for l in &mut out {
                        *l += 0.035;
                    }
                    let floor = out[0].clamp(0.65, 1.0);
                    enforce_min_step_up(&mut out, min_step, floor, 1.0);
                } else {
                    for i in 0..k {
                        out[i] = 1.0 - (1.0 - rank_orig_l[i]) * 0.68;
                    }
                    let floor = orig_min.min(0.65);
                    enforce_min_step_down(&mut out, min_step, floor, 1.0);
                }
            }
            ThemeTone::Contrast => {
                let min_step = 0.016_f32;
                let anchor_rank = base_rank.unwrap_or(k - 1);
                let above = k - 1 - anchor_rank;
                let max_base = (1.0 - (above as f32) * min_step).max(0.5);
                let orig_base = rank_orig_l[anchor_rank];
                let new_base = (orig_base + 0.012).min(max_base);
                out[anchor_rank] = new_base;

                for i in (anchor_rank + 1)..k {
                    let orig_span = (orig_max - orig_base).max(1e-4);
                    let frac = (rank_orig_l[i] - orig_base) / orig_span;
                    out[i] = new_base + frac * (1.0 - new_base);
                }
                let floor = orig_min.min(0.70);
                for i in 0..anchor_rank {
                    out[i] = (new_base - (orig_base - rank_orig_l[i]) * 1.45).max(floor);
                }
                enforce_min_step_down(&mut out, min_step, floor, 1.0);
            }
        }
    }

    out
}

fn enforce_min_step_up(levels: &mut [f32], min_step: f32, floor: f32, ceil: f32) {
    let k = levels.len();
    if k == 0 {
        return;
    }
    let ceil = if ceil.is_finite() {
        ceil.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let floor = if floor.is_finite() {
        floor.clamp(0.0, ceil)
    } else {
        0.0
    };
    let effective_step = if k > 1 {
        min_step
            .max(0.0)
            .min(((ceil - floor) / (k - 1) as f32).max(0.0))
    } else {
        0.0
    };
    levels[0] = levels[0].clamp(floor, ceil);
    for i in 1..k {
        let min_allowed = levels[i - 1] + effective_step;
        levels[i] = levels[i].max(min_allowed).min(ceil);
    }
    if levels[k - 1] >= ceil {
        levels[k - 1] = ceil;
        for i in (0..k - 1).rev() {
            let max_allowed = levels[i + 1] - effective_step;
            levels[i] = levels[i].min(max_allowed).max(floor);
        }
    }
}

fn enforce_min_step_down(levels: &mut [f32], min_step: f32, floor: f32, ceil: f32) {
    let k = levels.len();
    if k == 0 {
        return;
    }
    let ceil = if ceil.is_finite() {
        ceil.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let floor = if floor.is_finite() {
        floor.clamp(0.0, ceil)
    } else {
        0.0
    };
    let effective_step = if k > 1 {
        min_step
            .max(0.0)
            .min(((ceil - floor) / (k - 1) as f32).max(0.0))
    } else {
        0.0
    };
    levels[k - 1] = levels[k - 1].clamp(floor, ceil);
    for i in (0..k - 1).rev() {
        let max_allowed = levels[i + 1] - effective_step;
        levels[i] = levels[i].min(max_allowed).max(floor);
    }
    if levels[0] <= floor {
        levels[0] = floor;
        for i in 1..k {
            let min_allowed = levels[i - 1] + effective_step;
            levels[i] = levels[i].max(min_allowed).min(ceil);
        }
    }
}

fn transform_borders(
    border: BorderTokens,
    base_bg: Rgba,
    is_light: bool,
    tone: ThemeTone,
) -> BorderTokens {
    let prefer_lighter = !is_light;
    let dir = if prefer_lighter { 1.0_f32 } else { -1.0_f32 };

    match tone {
        ThemeTone::Default => border,
        ThemeTone::Darker => {
            let shift = if is_light { -0.04 } else { -0.03 };
            let subtle = ensure_contrast(
                border.subtle.shift_oklab_lightness(shift),
                base_bg,
                1.25,
                prefer_lighter,
            );
            let base_floor = (subtle.contrast_ratio(base_bg) + 0.15).max(1.6);
            let base = ensure_contrast(
                border.base.shift_oklab_lightness(shift),
                base_bg,
                base_floor,
                prefer_lighter,
            );
            let accent = ensure_contrast(
                border.accent.shift_oklab_lightness(shift * 0.5),
                base_bg,
                3.0,
                prefer_lighter,
            );
            let danger = ensure_contrast(
                border.danger.shift_oklab_lightness(shift * 0.5),
                base_bg,
                3.0,
                prefer_lighter,
            );
            BorderTokens {
                subtle,
                base,
                accent,
                danger,
            }
        }
        ThemeTone::Lighter => {
            let shift = if is_light { 0.02 } else { 0.04 };
            let subtle = ensure_contrast(
                border.subtle.shift_oklab_lightness(shift),
                base_bg,
                1.25,
                prefer_lighter,
            );
            let base_floor = (subtle.contrast_ratio(base_bg) + 0.15).max(1.6);
            let base = ensure_contrast(
                border.base.shift_oklab_lightness(shift),
                base_bg,
                base_floor,
                prefer_lighter,
            );
            let accent = ensure_contrast(
                border.accent.shift_oklab_lightness(shift * 0.5),
                base_bg,
                3.0,
                prefer_lighter,
            );
            let danger = ensure_contrast(
                border.danger.shift_oklab_lightness(shift * 0.5),
                base_bg,
                3.0,
                prefer_lighter,
            );
            BorderTokens {
                subtle,
                base,
                accent,
                danger,
            }
        }
        ThemeTone::Contrast => {
            let subtle = ensure_contrast(
                border.subtle.shift_oklab_lightness(dir * 0.12),
                base_bg,
                3.0,
                prefer_lighter,
            );
            let base_floor = (subtle.contrast_ratio(base_bg) + 0.5).max(3.6);
            let base = ensure_contrast(
                border.base.shift_oklab_lightness(dir * 0.14),
                base_bg,
                base_floor,
                prefer_lighter,
            );
            let accent = ensure_contrast(
                border
                    .accent
                    .scale_oklab_chroma(1.12)
                    .shift_oklab_lightness(dir * 0.04),
                base_bg,
                4.5,
                prefer_lighter,
            );
            let danger = ensure_contrast(
                border
                    .danger
                    .scale_oklab_chroma(1.12)
                    .shift_oklab_lightness(dir * 0.04),
                base_bg,
                4.5,
                prefer_lighter,
            );
            BorderTokens {
                subtle,
                base,
                accent,
                danger,
            }
        }
    }
}

fn transform_text(text: TextTokens, base_bg: Rgba, is_light: bool, tone: ThemeTone) -> TextTokens {
    let prefer_lighter = !is_light;
    let dir = if prefer_lighter { 1.0_f32 } else { -1.0_f32 };

    match tone {
        ThemeTone::Default => text,
        ThemeTone::Darker | ThemeTone::Lighter => {
            let strong = ensure_contrast(text.strong, base_bg, 7.0, prefer_lighter);
            let base = ensure_contrast(text.base, base_bg, 4.5, prefer_lighter);
            let muted = ensure_contrast(text.muted, base_bg, 3.5, prefer_lighter);
            let accent = ensure_contrast(text.accent, base_bg, 4.0, prefer_lighter);
            let danger = ensure_contrast(text.danger, base_bg, 4.0, prefer_lighter);
            let warning = ensure_contrast(text.warning, base_bg, 4.0, prefer_lighter);
            let success = ensure_contrast(text.success, base_bg, 4.0, prefer_lighter);
            TextTokens {
                strong,
                base,
                muted,
                accent,
                danger,
                warning,
                success,
            }
        }
        ThemeTone::Contrast => {
            let base = ensure_contrast(
                text.base.shift_oklab_lightness(dir * 0.05),
                base_bg,
                7.0,
                prefer_lighter,
            );
            let strong_floor = base.contrast_ratio(base_bg).max(10.0);
            let mut strong = ensure_contrast(
                text.strong.shift_oklab_lightness(dir * 0.06),
                base_bg,
                strong_floor,
                prefer_lighter,
            );
            // Guarantee `text.strong` never inverts behind `text.base` in lightness or contrast.
            let base_l = srgb_to_oklab(base).l;
            let mut strong_lab = srgb_to_oklab(strong);
            if (prefer_lighter && strong_lab.l < base_l)
                || (!prefer_lighter && strong_lab.l > base_l)
            {
                strong_lab.l = base_l;
                strong = oklab_to_srgb(strong_lab, strong.a);
            }
            if strong.contrast_ratio(base_bg) < base.contrast_ratio(base_bg) {
                strong = ensure_contrast(
                    strong,
                    base_bg,
                    base.contrast_ratio(base_bg),
                    prefer_lighter,
                );
            }
            let muted = ensure_contrast(
                text.muted.shift_oklab_lightness(dir * 0.08),
                base_bg,
                4.5,
                prefer_lighter,
            );
            let accent = ensure_contrast(
                text.accent
                    .scale_oklab_chroma(1.10)
                    .shift_oklab_lightness(dir * 0.04),
                base_bg,
                4.5,
                prefer_lighter,
            );
            let danger = ensure_contrast(
                text.danger
                    .scale_oklab_chroma(1.10)
                    .shift_oklab_lightness(dir * 0.04),
                base_bg,
                4.5,
                prefer_lighter,
            );
            let warning = ensure_contrast(
                text.warning
                    .scale_oklab_chroma(1.10)
                    .shift_oklab_lightness(dir * 0.04),
                base_bg,
                4.5,
                prefer_lighter,
            );
            let success = ensure_contrast(
                text.success
                    .scale_oklab_chroma(1.10)
                    .shift_oklab_lightness(dir * 0.04),
                base_bg,
                4.5,
                prefer_lighter,
            );
            TextTokens {
                strong,
                base,
                muted,
                accent,
                danger,
                warning,
                success,
            }
        }
    }
}

fn oklab_to_linear_srgb(l: f64, a: f64, b: f64) -> (f64, f64, f64) {
    let l_ = l + 0.396_337_777_4 * a + 0.215_803_757_3 * b;
    let m_ = l - 0.105_561_345_8 * a - 0.063_854_172_8 * b;
    let s_ = l - 0.089_484_177_5 * a - 1.291_485_548_0 * b;

    let l_cubed = l_ * l_ * l_;
    let m_cubed = m_ * m_ * m_;
    let s_cubed = s_ * s_ * s_;

    let r = 4.076_741_662_1 * l_cubed - 3.307_711_591_3 * m_cubed + 0.230_969_929_2 * s_cubed;
    let g = -1.268_438_004_6 * l_cubed + 2.609_757_401_1 * m_cubed - 0.341_319_396_5 * s_cubed;
    let b_out = -0.004_196_086_3 * l_cubed - 0.703_418_614_7 * m_cubed + 1.707_614_701_0 * s_cubed;
    (r, g, b_out)
}

fn in_unit_gamut(r: f64, g: f64, b: f64) -> bool {
    const EPS: f64 = 1e-6;
    (-EPS..=1.0 + EPS).contains(&r)
        && (-EPS..=1.0 + EPS).contains(&g)
        && (-EPS..=1.0 + EPS).contains(&b)
}

fn srgb_to_linear_f64(channel: f32) -> f64 {
    let c = if channel.is_finite() {
        f64::from(channel).clamp(0.0, 1.0)
    } else {
        0.0
    };
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb_f32(channel: f64) -> f32 {
    let c = if channel.is_finite() {
        channel.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let srgb = if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    srgb.clamp(0.0, 1.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presets::bundled_presets;

    #[test]
    fn theme_tone_parse_display_and_serde_round_trip() {
        assert_eq!(ThemeTone::ALL.len(), 4);
        for tone in ThemeTone::ALL {
            let slug = tone.as_str();
            assert_eq!(tone.to_string(), slug);
            assert_eq!(slug.parse::<ThemeTone>().expect("valid tone"), tone);
            assert_eq!(
                format!("  {} ", slug.to_ascii_uppercase())
                    .parse::<ThemeTone>()
                    .expect("case-insensitive tone"),
                tone
            );

            #[derive(Serialize, Deserialize)]
            struct Wrapper {
                tone: ThemeTone,
            }
            let encoded = toml::to_string(&Wrapper { tone }).expect("serialize tone");
            assert!(encoded.contains(&format!("tone = \"{slug}\"")));
            let decoded: Wrapper = toml::from_str(&encoded).expect("deserialize tone");
            assert_eq!(decoded.tone, tone);
        }

        assert!(matches!(
            "ultra".parse::<ThemeTone>(),
            Err(TokenError::InvalidValue(_))
        ));
    }

    #[test]
    fn oklab_round_trip_accuracy_and_gamut_clamping() {
        let samples = [
            Rgba::from_rgb8(0, 0, 0),
            Rgba::from_rgb8(255, 255, 255),
            Rgba::from_rgb8(255, 0, 0),
            Rgba::from_rgb8(0, 255, 0),
            Rgba::from_rgb8(0, 0, 255),
            Rgba::from_rgb8(0x28, 0x36, 0x41),
            Rgba::from_rgb8(0x73, 0xba, 0xde),
            Rgba::from_rgb8(0xf7, 0x76, 0x8e),
            Rgba::from_rgb8(0xdc, 0xbb, 0x7f),
            Rgba::from_rgba8(0x89, 0xb4, 0xfa, 0x80),
        ];

        for orig in samples {
            let lab = srgb_to_oklab(orig);
            let round = oklab_to_srgb(lab, orig.a);
            assert!(
                (round.r - orig.r).abs() < 1e-4
                    && (round.g - orig.g).abs() < 1e-4
                    && (round.b - orig.b).abs() < 1e-4
                    && (round.a - orig.a).abs() < 1e-6,
                "round-trip drift for {orig}: got {round} via {lab:?}"
            );
        }

        // Out-of-gamut OKLab coordinates must clamp cleanly into [0, 1] without NaN/Inf.
        let wild = oklab_to_srgb(
            Oklab {
                l: 0.72,
                a: 0.9,
                b: -0.9,
            },
            0.75,
        );
        assert!((0.0..=1.0).contains(&wild.r) && wild.r.is_finite());
        assert!((0.0..=1.0).contains(&wild.g) && wild.g.is_finite());
        assert!((0.0..=1.0).contains(&wild.b) && wild.b.is_finite());
        assert!((wild.a - 0.75).abs() < 1e-6);

        // Extreme lightness clamps cleanly to pure black and pure white.
        assert_eq!(
            oklab_to_srgb(
                Oklab {
                    l: -0.5,
                    a: 0.2,
                    b: 0.2
                },
                1.0
            ),
            Rgba::from_rgb8(0, 0, 0)
        );
        assert_eq!(
            oklab_to_srgb(
                Oklab {
                    l: 1.5,
                    a: 0.2,
                    b: -0.2
                },
                1.0
            ),
            Rgba::from_rgb8(255, 255, 255)
        );

        // Rgba OKLab helpers preserve alpha and respond monotonically.
        let base = Rgba::from_rgba8(0x28, 0x36, 0x41, 0xf0);
        let lighter = base.shift_oklab_lightness(0.10);
        let darker = base.shift_oklab_lightness(-0.10);
        assert!(lighter.luminance() > base.luminance());
        assert!(darker.luminance() < base.luminance());
        assert!((lighter.a - base.a).abs() < 1e-6);

        let vivid = Rgba::from_rgb8(0x73, 0xba, 0xde);
        let muted = vivid.scale_oklab_chroma(0.25);
        assert!(srgb_to_oklab(muted).chroma() < srgb_to_oklab(vivid).chroma());
    }

    #[test]
    fn all_presets_across_all_tones_preserve_elevation_and_wcag_floors() {
        for preset in bundled_presets() {
            let orig_tiers = [
                preset.surface.bar,
                preset.surface.base,
                preset.surface.raised,
                preset.surface.elevated,
                preset.surface.overlay,
            ];
            let orig_l = orig_tiers.map(|c| srgb_to_oklab(c).l);

            assert_eq!(preset.with_tone(ThemeTone::Default), preset);

            for tone in ThemeTone::ALL {
                let toned = preset.with_tone(tone);
                let bg = toned.surface.base;
                assert_eq!(
                    bg.is_light(),
                    preset.is_light,
                    "preset `{}` tone `{tone}` flipped light/dark polarity",
                    preset.name
                );

                // Verify strict preservation of relative elevation ordering across all 5 tiers.
                let new_tiers = [
                    toned.surface.bar,
                    toned.surface.base,
                    toned.surface.raised,
                    toned.surface.elevated,
                    toned.surface.overlay,
                ];
                let new_l = new_tiers.map(|c| srgb_to_oklab(c).l);
                for i in 0..5 {
                    for j in 0..5 {
                        if orig_l[i] + 1e-4 < orig_l[j] {
                            assert!(
                                new_l[i] < new_l[j],
                                "preset `{}` tone `{tone}` collapsed elevation ordering between tier {i} ({}) and tier {j} ({})",
                                preset.name,
                                new_l[i],
                                new_l[j]
                            );
                        }
                    }
                }

                // Verify direction of surface shift for Darker / Lighter.
                if tone == ThemeTone::Darker {
                    assert!(
                        srgb_to_oklab(bg).l < srgb_to_oklab(preset.surface.base).l,
                        "preset `{}` Darker must lower surface.base lightness",
                        preset.name
                    );
                }
                if tone == ThemeTone::Lighter {
                    assert!(
                        srgb_to_oklab(bg).l > srgb_to_oklab(preset.surface.base).l,
                        "preset `{}` Lighter must raise surface.base lightness",
                        preset.name
                    );
                }

                // Verify WCAG floors.
                let strong_cr = bg.contrast_ratio(toned.text.strong);
                let base_cr = bg.contrast_ratio(toned.text.base);
                let muted_cr = bg.contrast_ratio(toned.text.muted);
                let border_subtle_cr = bg.contrast_ratio(toned.border.subtle);
                let border_base_cr = bg.contrast_ratio(toned.border.base);

                if tone == ThemeTone::Contrast {
                    assert!(
                        strong_cr >= 10.0,
                        "preset `{}` Contrast text.strong={strong_cr:.2} < 10.0",
                        preset.name
                    );
                    assert!(
                        base_cr >= 7.0,
                        "preset `{}` Contrast text.base={base_cr:.2} < 7.0",
                        preset.name
                    );
                    assert!(
                        muted_cr >= 4.5,
                        "preset `{}` Contrast text.muted={muted_cr:.2} < 4.5",
                        preset.name
                    );
                    assert!(
                        border_subtle_cr >= 3.0,
                        "preset `{}` Contrast border.subtle={border_subtle_cr:.2} < 3.0",
                        preset.name
                    );
                    assert!(
                        border_base_cr >= 3.0,
                        "preset `{}` Contrast border.base={border_base_cr:.2} < 3.0",
                        preset.name
                    );
                    for (label, color) in [
                        ("surface.accent", toned.surface.accent),
                        ("border.accent", toned.border.accent),
                        ("border.danger", toned.border.danger),
                        ("text.accent", toned.text.accent),
                        ("text.danger", toned.text.danger),
                        ("text.warning", toned.text.warning),
                        ("text.success", toned.text.success),
                    ] {
                        let cr = bg.contrast_ratio(color);
                        assert!(
                            cr >= 4.5,
                            "preset `{}` Contrast {label}={cr:.2} < 4.5",
                            preset.name
                        );
                    }
                    // Contrast mode must strictly boost border and muted contrast over Default.
                    assert!(
                        border_base_cr > preset.surface.base.contrast_ratio(preset.border.base),
                        "preset `{}` Contrast should boost border.base contrast",
                        preset.name
                    );
                    assert!(
                        muted_cr >= preset.surface.base.contrast_ratio(preset.text.muted),
                        "preset `{}` Contrast should not lower text.muted contrast",
                        preset.name
                    );
                } else {
                    assert!(
                        strong_cr >= 7.0,
                        "preset `{}` tone `{tone}` text.strong={strong_cr:.2} < 7.0",
                        preset.name
                    );
                    assert!(
                        base_cr >= 4.5,
                        "preset `{}` tone `{tone}` text.base={base_cr:.2} < 4.5",
                        preset.name
                    );
                    assert!(
                        muted_cr >= 3.5,
                        "preset `{}` tone `{tone}` text.muted={muted_cr:.2} < 3.5",
                        preset.name
                    );
                    assert!(
                        border_subtle_cr >= 1.1,
                        "preset `{}` tone `{tone}` border.subtle={border_subtle_cr:.2} invisible",
                        preset.name
                    );
                    assert!(
                        border_base_cr >= 1.4,
                        "preset `{}` tone `{tone}` border.base={border_base_cr:.2} invisible",
                        preset.name
                    );
                }
            }
        }
    }

    #[test]
    fn regression_high_l_dark_theme_and_inverted_clamp_bounds_never_panic() {
        // Direct guard tests: floor > ceil or non-finite bounds must never panic.
        let mut up = [0.6_f32, 0.7, 0.8];
        enforce_min_step_up(&mut up, 0.02, 0.8, 0.5);
        assert!(up.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));

        let mut down = [0.6_f32, 0.7, 0.8];
        enforce_min_step_down(&mut down, 0.02, 0.9, 0.4);
        assert!(
            down.iter()
                .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
        );

        let mut nan_bounds = [0.3_f32, 0.5];
        enforce_min_step_up(&mut nan_bounds, 0.02, f32::NAN, f32::INFINITY);
        assert!(nan_bounds.iter().all(|v| v.is_finite()));

        // Valid dark theme whose saturated indigo/blue surfaces have OKLab L in 0.53..0.563
        // while still having WCAG relative luminance <= 0.179 (`is_light() == false`).
        let mut high_l_dark = SemanticTokens::dark_default();
        high_l_dark.is_light = false;
        high_l_dark.surface.bar = Rgba::from_rgb8(0x5e, 0x62, 0x9b);
        high_l_dark.surface.base = Rgba::from_rgb8(0x63, 0x67, 0xa3);
        high_l_dark.surface.raised = Rgba::from_rgb8(0x69, 0x6d, 0xac);
        high_l_dark.surface.elevated = Rgba::from_rgb8(0x70, 0x74, 0xb5);
        high_l_dark.surface.overlay = high_l_dark.surface.base;
        assert!(
            !high_l_dark.surface.base.is_light(),
            "test fixture surface.base must remain dark (lum={})",
            high_l_dark.surface.base.luminance()
        );
        let orig_base_l = srgb_to_oklab(high_l_dark.surface.base).l;
        let orig_elev_l = srgb_to_oklab(high_l_dark.surface.elevated).l;
        assert!(
            orig_base_l > 0.52 && orig_elev_l > 0.53,
            "fixture must exercise L > 0.53 (base={orig_base_l}, elev={orig_elev_l})"
        );

        for tone in ThemeTone::ALL {
            let toned = high_l_dark.with_tone(tone);
            assert!(srgb_to_oklab(toned.surface.base).l.is_finite());
            if tone == ThemeTone::Lighter {
                assert!(
                    srgb_to_oklab(toned.surface.base).l >= orig_base_l - 1e-4,
                    "Lighter must never darken a high-L dark theme's surface.base"
                );
                assert!(
                    srgb_to_oklab(toned.surface.elevated).l >= orig_elev_l - 1e-4,
                    "Lighter must never darken a high-L dark theme's surface.elevated"
                );
            }
        }
    }

    #[test]
    fn regression_with_tone_materializes_and_transforms_ansi_when_none() {
        let mut dark = SemanticTokens::dark_default();
        dark.ansi = None;
        let mut light = crate::presets::kylver_light();
        light.ansi = None;

        for theme in [&dark, &light] {
            // Default preserves `ansi: None`.
            assert!(theme.with_tone(ThemeTone::Default).ansi.is_none());

            // Non-default tones materialize `ansi` and apply `AnsiPalette::with_tone`.
            for tone in [ThemeTone::Darker, ThemeTone::Lighter, ThemeTone::Contrast] {
                let toned = theme.with_tone(tone);
                assert!(
                    toned.ansi.is_some(),
                    "with_tone({tone}) must materialize toned ansi when self.ansi is None"
                );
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
                        "None-ansi theme `{}` tone `{tone}` ANSI {idx} cr={cr:.2} < {chroma_floor}",
                        theme.name
                    );
                }
                assert!(bg.contrast_ratio(ansi.white) >= white_floor);
                assert!(bg.contrast_ratio(ansi.bright_white) >= bright_white_floor);
                if tone == ThemeTone::Contrast {
                    assert!(bg.contrast_ratio(ansi.bright_black) >= 3.5);
                }
            }
        }
    }

    #[test]
    fn regression_ensure_contrast_quantization_cushion_and_nan_sanitization() {
        // Construct a razor-edge gray whose unrounded contrast is >= 4.500 (so an early return at
        // `>= min_ratio` would skip it) yet whose direct 8-bit hex rounding dips below 4.50.
        let (bg, razor_fg) = (0x10_u8..=0x38_u8)
            .find_map(|b| {
                let candidate_bg = Rgba::from_rgb8(b, b, b.saturating_add(8));
                let target_lum = 4.501 * (candidate_bg.luminance() + 0.05) - 0.05;
                let ch = linear_to_srgb_f32(f64::from(target_lum));
                let fg = Rgba {
                    r: ch,
                    g: ch,
                    b: ch,
                    a: 1.0,
                };
                let hex_fg = Rgba::from_hex(&fg.to_hex_rgb()).expect("valid hex");
                (candidate_bg.contrast_ratio(fg) >= 4.5
                    && candidate_bg.contrast_ratio(fg) < 4.52
                    && candidate_bg.contrast_ratio(hex_fg) < 4.5)
                    .then_some((candidate_bg, fg))
            })
            .expect("must find razor-edge bg/fg pair");
        let adjusted = ensure_contrast(razor_fg, bg, 4.5, true);
        let quantized = Rgba::from_hex(&adjusted.to_hex_rgb()).expect("valid hex");
        assert!(
            bg.contrast_ratio(quantized) >= 4.5,
            "8-bit quantized contrast must stay >= 4.5, got {}",
            bg.contrast_ratio(quantized)
        );

        // Non-finite channels must be sanitized cleanly even on early-return paths.
        let nan_color = Rgba {
            r: f32::NAN,
            g: f32::INFINITY,
            b: f32::NEG_INFINITY,
            a: f32::NAN,
        };
        for out in [
            nan_color.shift_oklab_lightness(0.0),
            nan_color.shift_oklab_lightness(f32::NAN),
            nan_color.shift_oklab_lightness(0.1),
            nan_color.scale_oklab_chroma(1.0),
            nan_color.scale_oklab_chroma(f32::NAN),
            nan_color.scale_oklab_chroma(1.5),
            ensure_contrast(nan_color, bg, 4.5, true),
        ] {
            assert!(
                out.r.is_finite()
                    && out.g.is_finite()
                    && out.b.is_finite()
                    && out.a.is_finite()
                    && (0.0..=1.0).contains(&out.r)
                    && (0.0..=1.0).contains(&out.g)
                    && (0.0..=1.0).contains(&out.b)
                    && (0.0..=1.0).contains(&out.a),
                "non-finite color was not sanitized: {out:?}"
            );
        }
    }

    #[test]
    fn regression_oled_pure_black_dark_theme_and_light_theme_with_dark_bar() {
        // 1. Pure-black OLED dark theme: Contrast and Darker must never lighten `surface.base`.
        let mut oled = SemanticTokens::dark_default();
        oled.is_light = false;
        oled.surface.bar = Rgba::from_rgb8(0x00, 0x00, 0x00);
        oled.surface.base = Rgba::from_rgb8(0x05, 0x05, 0x05);
        oled.surface.raised = Rgba::from_rgb8(0x10, 0x10, 0x10);
        oled.surface.elevated = Rgba::from_rgb8(0x1c, 0x1c, 0x1c);
        oled.surface.overlay = oled.surface.base;
        let orig_base_l = srgb_to_oklab(oled.surface.base).l;

        for tone in [ThemeTone::Darker, ThemeTone::Contrast] {
            let toned = oled.with_tone(tone);
            let bar_l = srgb_to_oklab(toned.surface.bar).l;
            let base_l = srgb_to_oklab(toned.surface.base).l;
            let raised_l = srgb_to_oklab(toned.surface.raised).l;
            let elevated_l = srgb_to_oklab(toned.surface.elevated).l;
            assert!(
                base_l <= orig_base_l + 1e-5,
                "OLED {tone} lightened surface.base ({orig_base_l} -> {base_l})"
            );
            assert!(
                bar_l < base_l && base_l < raised_l && raised_l < elevated_l,
                "OLED {tone} broke monotonic ramp: bar={bar_l}, base={base_l}, raised={raised_l}, elevated={elevated_l}"
            );
        }

        // 2. Light theme with a dark top bar (`#282828`, L < 0.5).
        let mut mixed = crate::presets::kylver_light();
        mixed.surface.bar = Rgba::from_rgb8(0x28, 0x28, 0x28);
        let orig_light_base_l = srgb_to_oklab(mixed.surface.base).l;

        for tone in [ThemeTone::Darker, ThemeTone::Lighter, ThemeTone::Contrast] {
            let toned = mixed.with_tone(tone);
            assert!(
                !toned.surface.bar.is_light(),
                "light theme with dark bar bleached bar under {tone}: {}",
                toned.surface.bar
            );
            assert!(
                toned.surface.base.is_light(),
                "light theme surface.base must stay light under {tone}"
            );
        }
        let mixed_darker = mixed.with_tone(ThemeTone::Darker);
        assert!(
            srgb_to_oklab(mixed_darker.surface.base).l < orig_light_base_l - 0.02,
            "dark top bar must not cancel Darker shift for light surface.base"
        );
    }

    #[test]
    fn regression_oklab_partial_nan_chromaticity_and_extreme_chroma() {
        // Partial non-finite chromaticity must zero BOTH `a` and `b` (exact neutral gray, no 90°
        // hue rotation).
        for lab in [
            Oklab {
                l: 0.6,
                a: f32::NAN,
                b: 0.2,
            },
            Oklab {
                l: 0.6,
                a: 0.2,
                b: f32::INFINITY,
            },
            Oklab {
                l: 0.6,
                a: f32::NEG_INFINITY,
                b: -0.15,
            },
        ] {
            let rgb = oklab_to_srgb(lab, 1.0);
            assert!(
                (rgb.r - rgb.g).abs() < 1e-5 && (rgb.g - rgb.b).abs() < 1e-5,
                "partial non-finite {lab:?} rotated hue instead of neutral gray: {rgb:?}"
            );
        }

        // Extreme chroma must preserve hue and stay chromatic rather than overflowing or collapsing
        // to gray.
        let extreme = oklab_to_srgb(
            Oklab {
                l: 0.65,
                a: 1e38,
                b: -1e38,
            },
            1.0,
        );
        assert!(extreme.r.is_finite() && extreme.g.is_finite() && extreme.b.is_finite());
        assert!(
            srgb_to_oklab(extreme).chroma() > 0.08,
            "extreme chroma collapsed to gray: {extreme:?}"
        );

        let blue = Rgba::from_rgb8(0x5e, 0x9c, 0xff);
        let orig_hue = srgb_to_oklab(blue).hue_radians();
        for factor in [1e38_f32, f32::MAX] {
            let saturated = blue.scale_oklab_chroma(factor);
            let sat_lab = srgb_to_oklab(saturated);
            assert!(
                sat_lab.chroma() > 0.08,
                "scale_oklab_chroma({factor}) collapsed to gray: {saturated:?}"
            );
            let hue_diff = (sat_lab.hue_radians() - orig_hue)
                .rem_euclid(std::f32::consts::TAU)
                .min(
                    std::f32::consts::TAU
                        - (sat_lab.hue_radians() - orig_hue).rem_euclid(std::f32::consts::TAU),
                );
            assert!(
                hue_diff < 0.08,
                "scale_oklab_chroma({factor}) skewed hue by {hue_diff} rad"
            );
        }
    }

    #[test]
    fn regression_contrast_text_strong_never_inverts_behind_text_base() {
        // Dark theme with `text.strong` and `text.base` starting very close.
        let mut close_dark = SemanticTokens::dark_default();
        close_dark.text.strong = Rgba::from_rgb8(0xd0, 0xd4, 0xdc);
        close_dark.text.base = Rgba::from_rgb8(0xcd, 0xd1, 0xd9);
        let toned_dark = close_dark.with_tone(ThemeTone::Contrast);
        assert!(
            toned_dark
                .surface
                .base
                .contrast_ratio(toned_dark.text.strong)
                >= toned_dark.surface.base.contrast_ratio(toned_dark.text.base),
            "dark Contrast inverted text.strong contrast behind text.base"
        );
        assert!(
            srgb_to_oklab(toned_dark.text.strong).l >= srgb_to_oklab(toned_dark.text.base).l - 1e-5,
            "dark Contrast inverted text.strong lightness behind text.base"
        );

        // Light theme with `text.strong` and `text.base` starting very close.
        let mut close_light = crate::presets::kylver_light();
        close_light.text.strong = Rgba::from_rgb8(0x24, 0x28, 0x30);
        close_light.text.base = Rgba::from_rgb8(0x27, 0x2b, 0x33);
        let toned_light = close_light.with_tone(ThemeTone::Contrast);
        assert!(
            toned_light
                .surface
                .base
                .contrast_ratio(toned_light.text.strong)
                >= toned_light
                    .surface
                    .base
                    .contrast_ratio(toned_light.text.base),
            "light Contrast inverted text.strong contrast behind text.base"
        );
        assert!(
            srgb_to_oklab(toned_light.text.strong).l
                <= srgb_to_oklab(toned_light.text.base).l + 1e-5,
            "light Contrast inverted text.strong lightness behind text.base"
        );
    }
}
