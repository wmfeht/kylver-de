// SPDX-License-Identifier: MIT

//! Shift each surface polarity independently, preserving relative elevation within it.
use super::{Oklab, Rgba, SurfaceTokens, ThemeTone, oklab_to_srgb, srgb_to_oklab};

const BASE: usize = 1;

pub(super) fn transform_surfaces(
    surface: SurfaceTokens,
    is_light: bool,
    tone: ThemeTone,
) -> SurfaceTokens {
    let tiers = [
        surface.bar.sanitized(),
        surface.base.sanitized(),
        surface.raised.sanitized(),
        surface.elevated.sanitized(),
        surface.overlay.sanitized(),
    ];
    let oklabs = tiers.map(srgb_to_oklab);
    let (primary, opposite) = SurfaceGroup::partition(&oklabs, is_light);
    let mut out_tiers = tiers;
    primary.apply(&oklabs, tone, &mut out_tiers);
    if !opposite.indices.is_empty() {
        opposite.apply(&oklabs, tone, &mut out_tiers);
    }

    let scrim = match tone {
        ThemeTone::Default => surface.scrim.sanitized(),
        ThemeTone::Darker => surface.scrim.shift_oklab_lightness(-0.03),
        ThemeTone::Lighter => surface.scrim.shift_oklab_lightness(0.02),
        ThemeTone::Contrast => surface.scrim.shift_oklab_lightness(-0.05),
    };

    SurfaceTokens {
        bar: out_tiers[0],
        base: out_tiers[BASE],
        raised: out_tiers[2],
        elevated: out_tiers[3],
        overlay: out_tiers[4],
        accent: surface.accent.sanitized(),
        scrim,
    }
}

struct SurfaceGroup {
    indices: Vec<usize>,
    base: Option<usize>,
    is_light: bool,
}

impl SurfaceGroup {
    fn partition(oklabs: &[Oklab; 5], is_light: bool) -> (Self, Self) {
        // Partition surfaces by polarity so a dark top bar (`L < 0.5`) on a light theme (or a light
        // chrome surface on a dark theme) stays in its own polarity rather than being bleached or
        // cancelling the primary surface ramp shift. `surface.base` (index 1) always belongs to the
        // primary theme polarity.
        let mut primary_indices = Vec::with_capacity(5);
        let mut opposite_indices = Vec::with_capacity(5);
        for (idx, lab) in oklabs.iter().enumerate() {
            let matches_primary = idx == BASE || if is_light { lab.l >= 0.5 } else { lab.l < 0.5 };
            if matches_primary {
                primary_indices.push(idx);
            } else {
                opposite_indices.push(idx);
            }
        }
        (
            Self {
                indices: primary_indices,
                base: Some(BASE),
                is_light,
            },
            Self {
                indices: opposite_indices,
                base: None,
                is_light: !is_light,
            },
        )
    }

    fn ranks(&self, oklabs: &[Oklab; 5]) -> ([usize; 5], Ramp) {
        let indices = &self.indices;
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

        (
            ranks,
            Ramp {
                original: rank_orig_l,
                base_rank: self.base.map(|idx| ranks[idx]),
            },
        )
    }

    fn apply(&self, oklabs: &[Oklab; 5], tone: ThemeTone, out_tiers: &mut [Rgba; 5]) {
        let (ranks, ramp) = self.ranks(oklabs);
        let new_rank_l = ramp.shifted(self.is_light, tone);
        let chroma_scale = match (self.is_light, tone) {
            (false, ThemeTone::Contrast) => 0.85,
            (true, ThemeTone::Contrast) => 0.80,
            (false, ThemeTone::Darker) => 0.94,
            _ => 1.0,
        };

        for &idx in &self.indices {
            let orig = out_tiers[idx];
            let mut lab = oklabs[idx];
            lab.l = new_rank_l[ranks[idx]];
            lab.a *= chroma_scale;
            lab.b *= chroma_scale;
            out_tiers[idx] = oklab_to_srgb(lab, orig.a);
        }
    }
}

struct Ramp {
    original: Vec<f32>,
    base_rank: Option<usize>,
}

impl Ramp {
    fn shifted(&self, is_light: bool, tone: ThemeTone) -> Vec<f32> {
        let mut out = self.original.clone();
        if out.is_empty() {
            return out;
        }
        match (is_light, tone) {
            (_, ThemeTone::Default) => {}
            (false, ThemeTone::Darker) => self.deepen_dark(&mut out),
            (false, ThemeTone::Lighter) => self.lift_dark(&mut out),
            (false, ThemeTone::Contrast) => self.contrast_dark(&mut out),
            (true, ThemeTone::Darker) => self.deepen_light(&mut out),
            (true, ThemeTone::Lighter) => self.lift_light(&mut out),
            (true, ThemeTone::Contrast) => self.contrast_light(&mut out),
        }
        out
    }

    fn deepen_dark(&self, out: &mut [f32]) {
        let k = self.original.len();
        let orig_min = self.original[0];
        let orig_max = self.original[k - 1];
        let floor = orig_min.min(0.075);
        let ceil = 0.48_f32.max(orig_max).min(1.0);
        let min_step = 0.014_f32;
        for level in out.iter_mut() {
            *level = (*level - 0.055).max(floor);
        }
        // Preserve strict monotonic separation without ever lifting any tier above its
        // original lightness (important for pure-black OLED themes).
        for i in 1..k {
            let orig_gap = (self.original[i] - self.original[i - 1]).max(0.0);
            let step = min_step.min(orig_gap);
            out[i] = out[i]
                .max(out[i - 1] + step)
                .min(self.original[i])
                .min(ceil);
        }
    }

    fn lift_dark(&self, out: &mut [f32]) {
        let k = self.original.len();
        let orig_max = self.original[k - 1];
        // Ensure ceil is never below the theme's own highest dark tier (dark saturated
        // blues/purples can have OKLab L up to ~0.563 while still having luminance < 0.179).
        let ceil = 0.53_f32
            .max((orig_max + 0.04).min(0.56))
            .max(orig_max)
            .min(1.0);
        let anchor_rank = self.base_rank.unwrap_or(0);
        let base_cap = self.original[anchor_rank].max(0.45).min(ceil);
        let min_step = 0.014_f32;
        for l in out.iter_mut() {
            *l += 0.055;
        }
        if out[anchor_rank] > base_cap {
            let drop = out[anchor_rank] - base_cap;
            for l in out.iter_mut() {
                *l -= drop;
            }
        }
        for (level, &original) in out.iter_mut().zip(&self.original) {
            *level = level.max(original).min(ceil);
        }
        let floor = out[0].clamp(0.05_f32.min(ceil), ceil);
        enforce_min_step_up(out, min_step, floor, ceil);
    }

    fn contrast_dark(&self, out: &mut [f32]) {
        let k = self.original.len();
        let orig_min = self.original[0];
        let orig_max = self.original[k - 1];
        let floor = orig_min.min(0.055);
        let ceil = 0.45_f32.max(orig_max).min(1.0);
        let anchor_rank = self.base_rank.unwrap_or(0);
        let min_step = 0.016_f32;

        // Push `0..=anchor_rank` (including `bar` and `base`) deeper without ever
        // lightening them above their original lightness, even for pure-black OLED themes.
        for level in &mut out[..=anchor_rank] {
            *level = (*level - 0.075).max(floor);
        }
        for i in 1..=anchor_rank {
            let orig_gap = (self.original[i] - self.original[i - 1]).max(0.0);
            let step = min_step.min(orig_gap);
            out[i] = out[i].max(out[i - 1] + step).min(self.original[i]);
        }

        // Widen elevation tiers strictly above `anchor_rank` upward from `out[anchor_rank]`.
        let base_out = out[anchor_rank];
        let orig_base = self.original[anchor_rank];
        for level in &mut out[anchor_rank + 1..] {
            *level = (base_out + (*level - orig_base) * 1.20).min(ceil);
        }
        if anchor_rank + 1 < k {
            let upper_floor = base_out.min(ceil);
            enforce_min_step_up(&mut out[anchor_rank..], min_step, upper_floor, ceil);
            // Re-pin `out[anchor_rank]` if upper compression nudged it.
            out[anchor_rank] = out[anchor_rank].min(self.original[anchor_rank]);
        }
    }

    fn deepen_light(&self, out: &mut [f32]) {
        let k = self.original.len();
        let orig_min = self.original[0];
        let orig_max = self.original[k - 1];
        let floor = orig_min.min(0.68);
        let ceil = 0.99_f32.max(orig_max).min(1.0);
        let min_step = 0.012_f32;
        for l in out.iter_mut() {
            *l -= 0.045;
        }
        if out[0] < floor {
            let lift = floor - out[0];
            for l in out.iter_mut() {
                *l += lift;
            }
        }
        enforce_min_step_up(out, min_step, floor, ceil);
    }

    fn lift_light(&self, out: &mut [f32]) {
        let k = self.original.len();
        let orig_min = self.original[0];
        let orig_max = self.original[k - 1];
        let min_step = 0.009_f32;
        if orig_max + 0.035 <= 1.0 {
            for l in out.iter_mut() {
                *l += 0.035;
            }
            let floor = out[0].clamp(0.65, 1.0);
            enforce_min_step_up(out, min_step, floor, 1.0);
        } else {
            for level in out.iter_mut() {
                *level = 1.0 - (1.0 - *level) * 0.68;
            }
            let floor = orig_min.min(0.65);
            enforce_min_step_down(out, min_step, floor, 1.0);
        }
    }

    fn contrast_light(&self, out: &mut [f32]) {
        let k = self.original.len();
        let orig_min = self.original[0];
        let orig_max = self.original[k - 1];
        let min_step = 0.016_f32;
        let anchor_rank = self.base_rank.unwrap_or(k - 1);
        let above = k - 1 - anchor_rank;
        let max_base = (1.0 - (above as f32) * min_step).max(0.5);
        let orig_base = self.original[anchor_rank];
        let new_base = (orig_base + 0.012).min(max_base);
        out[anchor_rank] = new_base;

        for level in &mut out[anchor_rank + 1..] {
            let orig_span = (orig_max - orig_base).max(1e-4);
            let frac = (*level - orig_base) / orig_span;
            *level = new_base + frac * (1.0 - new_base);
        }
        let floor = orig_min.min(0.70);
        for level in &mut out[..anchor_rank] {
            *level = (new_base - (orig_base - *level) * 1.45).max(floor);
        }
        enforce_min_step_down(out, min_step, floor, 1.0);
    }
}

struct Spacing {
    step: f32,
    floor: f32,
    ceil: f32,
}

impl Spacing {
    fn fitted(self, k: usize) -> Self {
        let Self {
            step: min_step,
            floor,
            ceil,
        } = self;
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
        Self {
            step: effective_step,
            floor,
            ceil,
        }
    }

    fn enforce(self, levels: &mut [f32], sweep: Sweep) {
        let k = levels.len();
        if k == 0 {
            return;
        }
        let spacing = self.fitted(k);
        let anchor = match sweep {
            Sweep::Up => 0,
            Sweep::Down => k - 1,
        };
        levels[anchor] = levels[anchor].clamp(spacing.floor, spacing.ceil);
        match sweep {
            Sweep::Up => {
                spacing.ascend(levels);
                if levels[k - 1] >= spacing.ceil {
                    levels[k - 1] = spacing.ceil;
                    spacing.descend(levels);
                }
            }
            Sweep::Down => {
                spacing.descend(levels);
                if levels[0] <= spacing.floor {
                    levels[0] = spacing.floor;
                    spacing.ascend(levels);
                }
            }
        }
    }

    fn ascend(&self, levels: &mut [f32]) {
        for i in 1..levels.len() {
            let min_allowed = levels[i - 1] + self.step;
            levels[i] = levels[i].max(min_allowed).min(self.ceil);
        }
    }

    fn descend(&self, levels: &mut [f32]) {
        for i in (0..levels.len() - 1).rev() {
            let max_allowed = levels[i + 1] - self.step;
            levels[i] = levels[i].min(max_allowed).max(self.floor);
        }
    }
}

enum Sweep {
    Up,
    Down,
}

pub(super) fn enforce_min_step_up(levels: &mut [f32], step: f32, floor: f32, ceil: f32) {
    Spacing { step, floor, ceil }.enforce(levels, Sweep::Up);
}

pub(super) fn enforce_min_step_down(levels: &mut [f32], step: f32, floor: f32, ceil: f32) {
    Spacing { step, floor, ceil }.enforce(levels, Sweep::Down);
}
