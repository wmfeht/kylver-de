// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

pub const DEFAULT_PATCH_WINDOW_AREA_FRACTION: f32 = 0.10;

const PRIMARIES: [(&str, [f32; 3]); 3] = [
    ("red", [1.0, 0.0, 0.0]),
    ("green", [0.0, 1.0, 0.0]),
    ("blue", [0.0, 0.0, 1.0]),
];

const SECONDARIES: [(&str, [f32; 3]); 3] = [
    ("cyan", [0.0, 1.0, 1.0]),
    ("magenta", [1.0, 0.0, 1.0]),
    ("yellow", [1.0, 1.0, 0.0]),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CalibrationTargetMode {
    Hdr10Pq,
    SdrRgb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CalibrationPatchCategory {
    Grayscale,
    Shadow,
    Primary,
    Secondary,
    SkinTone,
    Grid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CalibrationPresetKind {
    Profiling,
    Verification,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalibrationPatch {
    pub id: String,
    pub category: CalibrationPatchCategory,
    pub rgb: [f32; 3],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalibrationPatchPreset {
    pub slug: String,
    pub label: String,
    pub description: String,
    pub mode: CalibrationTargetMode,
    pub kind: CalibrationPresetKind,
    pub window_area_fraction: f32,
    pub patches: Vec<CalibrationPatch>,
}

struct PresetSpec<'a> {
    slug: &'a str,
    label: &'a str,
    description: &'a str,
    mode: CalibrationTargetMode,
    kind: CalibrationPresetKind,
    gray: &'a [f32],
    shadow: &'a [f32],
    accent_levels: &'a [f32],
    tag_scale: f32,
    skin: &'a [[f32; 3]],
    extra_triplets: &'a [[f32; 3]],
    grid_levels: &'a [f32],
}

struct PatchBuilder {
    encode: fn(f32) -> f32,
    patches: Vec<CalibrationPatch>,
}

struct AccentGroup {
    prefix: &'static str,
    category: CalibrationPatchCategory,
    entries: &'static [(&'static str, [f32; 3])],
}

impl PatchBuilder {
    fn new(encode: fn(f32) -> f32) -> Self {
        Self {
            encode,
            patches: Vec::new(),
        }
    }

    fn push(&mut self, id: String, category: CalibrationPatchCategory, rgb: [f32; 3]) {
        self.patches.push(CalibrationPatch { id, category, rgb });
    }

    fn gray(&mut self, prefix: &str, category: CalibrationPatchCategory, levels: &[f32]) {
        for (idx, &level) in levels.iter().enumerate() {
            let v = (self.encode)(level);
            self.push(format!("{prefix}-{idx:02}"), category, [v, v, v]);
        }
    }

    fn accents(&mut self, levels: &[f32], tag_scale: f32) {
        let primary = AccentGroup {
            prefix: "pri",
            category: CalibrationPatchCategory::Primary,
            entries: &PRIMARIES,
        };
        let secondary = AccentGroup {
            prefix: "sec",
            category: CalibrationPatchCategory::Secondary,
            entries: &SECONDARIES,
        };
        for &level in levels {
            let v = (self.encode)(level);
            let tag = (level * tag_scale).round() as u32;
            self.push_group(&primary, tag, v);
            self.push_group(&secondary, tag, v);
        }
    }

    fn push_group(&mut self, group: &AccentGroup, tag: u32, v: f32) {
        for &(name, mask) in group.entries {
            let rgb = [mask[0] * v, mask[1] * v, mask[2] * v];
            let id = format!("{}-{name}-{tag:04}", group.prefix);
            self.push(id, group.category, rgb);
        }
    }

    fn triplets(&mut self, prefix: &str, category: CalibrationPatchCategory, list: &[[f32; 3]]) {
        for (idx, &rgb) in list.iter().enumerate() {
            self.push(format!("{prefix}-{idx:02}"), category, rgb);
        }
    }

    fn mixed_grid(&mut self, levels: &[f32]) {
        let n = levels.len();
        if n == 0 {
            return;
        }
        let plane = n * n;
        for idx in 0..(plane * n) {
            let (ri, gi, bi) = (idx / plane, (idx / n) % n, idx % n);
            let rgb = [levels[ri], levels[gi], levels[bi]];
            if is_mixed_triple(rgb) {
                self.push(
                    format!("grid-{ri}{gi}{bi}"),
                    CalibrationPatchCategory::Grid,
                    rgb,
                );
            }
        }
    }
}

fn is_mixed_triple(rgb: [f32; 3]) -> bool {
    let [r, g, b] = rgb;
    let all_equal = r == g && g == b;
    let zeros = usize::from(r == 0.0) + usize::from(g == 0.0) + usize::from(b == 0.0);
    let pure_primary = zeros == 2;
    let pure_secondary = zeros == 1 && (r == g || g == b || r == b);
    !all_equal && !pure_primary && !pure_secondary
}

fn build_preset(spec: PresetSpec<'_>) -> CalibrationPatchPreset {
    let encode = match spec.mode {
        CalibrationTargetMode::Hdr10Pq => nits_to_pq,
        CalibrationTargetMode::SdrRgb => identity,
    };
    let mut builder = PatchBuilder::new(encode);
    builder.gray("gray", CalibrationPatchCategory::Grayscale, spec.gray);
    builder.gray("shadow", CalibrationPatchCategory::Shadow, spec.shadow);
    builder.accents(spec.accent_levels, spec.tag_scale);
    builder.triplets("skin", CalibrationPatchCategory::SkinTone, spec.skin);
    builder.triplets("mid", CalibrationPatchCategory::Grid, spec.extra_triplets);
    builder.mixed_grid(spec.grid_levels);
    CalibrationPatchPreset {
        slug: spec.slug.to_owned(),
        label: spec.label.to_owned(),
        description: spec.description.to_owned(),
        mode: spec.mode,
        kind: spec.kind,
        window_area_fraction: DEFAULT_PATCH_WINDOW_AREA_FRACTION,
        patches: builder.patches,
    }
}

fn nits_to_pq(nits: f32) -> f32 {
    if !nits.is_finite() || nits <= 0.0 {
        return 0.0;
    }
    const M1: f32 = 2610.0 / 16384.0;
    const M2: f32 = (2523.0 / 4096.0) * 128.0;
    const C1: f32 = 3424.0 / 4096.0;
    const C2: f32 = (2413.0 / 4096.0) * 32.0;
    const C3: f32 = (2392.0 / 4096.0) * 32.0;

    let y = (nits / 10_000.0).clamp(0.0, 1.0);
    let ym1 = y.powf(M1);
    ((C1 + C2 * ym1) / (1.0 + C3 * ym1)).powf(M2)
}

fn identity(v: f32) -> f32 {
    v
}

const HDR10_PROFILE_SPEC: PresetSpec<'static> = PresetSpec {
    slug: "hdr10-profile-standard",
    label: "HDR10 Profile (Standard)",
    description: "BT.2020 ST 2084 PQ profiling sweep with full 0-100% corners, 6x6x6 PQ grid, shadow, primary, secondary, and skin patches.",
    mode: CalibrationTargetMode::Hdr10Pq,
    kind: CalibrationPresetKind::Profiling,
    gray: &[
        0.0, 0.5, 2.0, 5.0, 10.0, 25.0, 50.0, 100.0, 203.0, 350.0, 500.0, 700.0, 1000.0, 2000.0,
        4000.0, 10_000.0,
    ],
    shadow: &[0.1, 0.25, 1.0, 3.0, 7.5],
    accent_levels: &[25.0, 100.0, 203.0, 400.0, 700.0, 1000.0, 10_000.0],
    tag_scale: 1.0,
    skin: &[
        [0.54, 0.45, 0.39],
        [0.49, 0.40, 0.34],
        [0.43, 0.34, 0.28],
        [0.37, 0.29, 0.24],
    ],
    // Near-neutral +/-3% perturbations capture the local WRGB subpixel slope around R=G=B.
    extra_triplets: &[
        [0.29, 0.32, 0.32],
        [0.35, 0.32, 0.32],
        [0.32, 0.29, 0.32],
        [0.32, 0.35, 0.32],
        [0.32, 0.32, 0.29],
        [0.32, 0.32, 0.35],
        [0.45, 0.48, 0.48],
        [0.51, 0.48, 0.48],
        [0.48, 0.45, 0.48],
        [0.48, 0.51, 0.48],
        [0.48, 0.48, 0.45],
        [0.48, 0.48, 0.51],
        [0.59, 0.62, 0.62],
        [0.65, 0.62, 0.62],
        [0.62, 0.59, 0.62],
        [0.62, 0.65, 0.62],
        [0.62, 0.62, 0.59],
        [0.62, 0.62, 0.65],
    ],
    // Uniform electrical PQ spacing avoids empty 3D cLUT regions and spline ringing in colprof.
    grid_levels: &[0.0, 0.20, 0.40, 0.60, 0.80, 1.0],
};

const HDR10_VERIFY_SPEC: PresetSpec<'static> = PresetSpec {
    slug: "hdr10-verify-standard",
    label: "HDR10 Verify (Standard)",
    description: "Independent 36-patch BT.2020 ST 2084 PQ verification set disjoint from profiling.",
    mode: CalibrationTargetMode::Hdr10Pq,
    kind: CalibrationPresetKind::Verification,
    gray: &[0.15, 0.75, 1.5, 4.0, 15.0, 60.0, 140.0, 280.0, 550.0, 850.0],
    shadow: &[0.35, 0.6, 2.5, 6.0],
    accent_levels: &[150.0, 600.0],
    tag_scale: 1.0,
    skin: &[
        [0.57, 0.48, 0.42],
        [0.52, 0.42, 0.36],
        [0.47, 0.37, 0.31],
        [0.41, 0.32, 0.26],
        [0.35, 0.27, 0.22],
        [0.30, 0.23, 0.19],
    ],
    extra_triplets: &[
        [0.55, 0.32, 0.20],
        [0.22, 0.52, 0.34],
        [0.26, 0.34, 0.58],
        [0.62, 0.56, 0.28],
    ],
    grid_levels: &[],
};

const SDR_PROFILE_SPEC: PresetSpec<'static> = PresetSpec {
    slug: "sdr-profile-standard",
    label: "SDR Profile (Standard)",
    description: "SDR RGB profiling sweep with 5x5x5 grid, shadow, primary, secondary, and skin patches.",
    mode: CalibrationTargetMode::SdrRgb,
    kind: CalibrationPresetKind::Profiling,
    gray: &[0.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0],
    shadow: &[0.02, 0.04, 0.06, 0.08, 0.12, 0.16],
    accent_levels: &[0.25, 0.5, 0.75, 1.0],
    tag_scale: 100.0,
    skin: &[
        [0.86, 0.68, 0.56],
        [0.74, 0.54, 0.41],
        [0.58, 0.40, 0.30],
        [0.39, 0.27, 0.20],
    ],
    extra_triplets: &[],
    grid_levels: &[0.0, 0.25, 0.5, 0.75, 1.0],
};

const SDR_VERIFY_SPEC: PresetSpec<'static> = PresetSpec {
    slug: "sdr-verify-standard",
    label: "SDR Verify (Standard)",
    description: "Independent 32-patch SDR RGB verification set disjoint from profiling.",
    mode: CalibrationTargetMode::SdrRgb,
    kind: CalibrationPresetKind::Verification,
    gray: &[0.05, 0.15, 0.25, 0.35, 0.45, 0.55, 0.65, 0.85],
    shadow: &[0.03, 0.07, 0.11, 0.14],
    accent_levels: &[0.38, 0.82],
    tag_scale: 100.0,
    skin: &[
        [0.91, 0.75, 0.64],
        [0.80, 0.61, 0.49],
        [0.67, 0.47, 0.36],
        [0.52, 0.35, 0.26],
        [0.44, 0.30, 0.22],
        [0.31, 0.21, 0.16],
    ],
    extra_triplets: &[[0.72, 0.44, 0.28], [0.28, 0.62, 0.46]],
    grid_levels: &[],
};

#[must_use]
pub fn builtin_calibration_presets() -> Vec<CalibrationPatchPreset> {
    vec![
        build_preset(HDR10_PROFILE_SPEC),
        build_preset(HDR10_VERIFY_SPEC),
        build_preset(SDR_PROFILE_SPEC),
        build_preset(SDR_VERIFY_SPEC),
    ]
}

#[must_use]
pub fn calibration_preset_by_slug(slug: &str) -> Option<CalibrationPatchPreset> {
    let target = slug.trim().to_ascii_lowercase();
    builtin_calibration_presets()
        .into_iter()
        .find(|preset| preset.slug == target)
}

#[must_use]
pub fn calibration_presets_for(
    mode: CalibrationTargetMode,
    kind: CalibrationPresetKind,
) -> Vec<CalibrationPatchPreset> {
    builtin_calibration_presets()
        .into_iter()
        .filter(|preset| preset.mode == mode && preset.kind == kind)
        .collect()
}

#[must_use]
pub fn default_calibration_preset(
    mode: CalibrationTargetMode,
    kind: CalibrationPresetKind,
) -> CalibrationPatchPreset {
    let spec = match (mode, kind) {
        (CalibrationTargetMode::Hdr10Pq, CalibrationPresetKind::Profiling) => HDR10_PROFILE_SPEC,
        (CalibrationTargetMode::Hdr10Pq, CalibrationPresetKind::Verification) => HDR10_VERIFY_SPEC,
        (CalibrationTargetMode::SdrRgb, CalibrationPresetKind::Profiling) => SDR_PROFILE_SPEC,
        (CalibrationTargetMode::SdrRgb, CalibrationPresetKind::Verification) => SDR_VERIFY_SPEC,
    };
    build_preset(spec)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn has_core_categories(patches: &[CalibrationPatch]) -> bool {
        let required = [
            CalibrationPatchCategory::Grayscale,
            CalibrationPatchCategory::Shadow,
            CalibrationPatchCategory::Primary,
            CalibrationPatchCategory::Secondary,
            CalibrationPatchCategory::SkinTone,
        ];
        required
            .iter()
            .all(|&cat| patches.iter().any(|p| p.category == cat))
    }

    fn rgb_collides(prof: &[CalibrationPatch], ver: &[CalibrationPatch]) -> bool {
        ver.iter().any(|vp| {
            prof.iter().any(|pp| {
                (vp.rgb[0] - pp.rgb[0])
                    .abs()
                    .max((vp.rgb[1] - pp.rgb[1]).abs())
                    .max((vp.rgb[2] - pp.rgb[2]).abs())
                    <= 1e-3
            })
        })
    }

    #[test]
    fn calibration_presets_are_valid_unique_and_disjoint_from_verification() {
        let all = builtin_calibration_presets();
        let slugs: HashSet<&str> = all.iter().map(|p| p.slug.as_str()).collect();
        assert_eq!(slugs.len(), all.len());

        for preset in &all {
            assert!(calibration_preset_by_slug(&preset.slug.to_ascii_uppercase()).is_some());
            assert!((0.02..=1.0).contains(&preset.window_area_fraction));
            let ids: HashSet<&str> = preset.patches.iter().map(|p| p.id.as_str()).collect();
            assert_eq!(ids.len(), preset.patches.len());
            let valid = preset
                .patches
                .iter()
                .flat_map(|p| p.rgb)
                .all(|c| c.is_finite() && (0.0..=1.0).contains(&c));
            assert!(valid && has_core_categories(&preset.patches));
        }

        for mode in [
            CalibrationTargetMode::Hdr10Pq,
            CalibrationTargetMode::SdrRgb,
        ] {
            let prof = default_calibration_preset(mode, CalibrationPresetKind::Profiling);
            let ver = default_calibration_preset(mode, CalibrationPresetKind::Verification);
            assert_eq!(
                calibration_presets_for(mode, CalibrationPresetKind::Profiling).len(),
                1
            );
            assert_eq!(
                calibration_presets_for(mode, CalibrationPresetKind::Verification).len(),
                1
            );
            assert!((24..=48).contains(&ver.patches.len()));
            assert!(!rgb_collides(&prof.patches, &ver.patches));
            assert!(
                prof.patches.iter().any(|p| p.rgb == [0.0, 0.0, 0.0]),
                "{mode:?} profiling preset must include black patch"
            );
            assert!(
                prof.patches
                    .iter()
                    .any(|p| p.rgb.iter().all(|&c| (c - 1.0).abs() <= 1e-5)),
                "{mode:?} profiling preset must include 100% white patch for colprof"
            );
        }
    }

    #[test]
    fn hdr10_zero_nit_patch_encodes_exact_black() {
        let prof = default_calibration_preset(
            CalibrationTargetMode::Hdr10Pq,
            CalibrationPresetKind::Profiling,
        );
        let black = prof
            .patches
            .iter()
            .find(|p| p.id == "gray-00")
            .expect("HDR10 black patch");
        assert_eq!(black.rgb, [0.0, 0.0, 0.0]);
        assert_eq!(nits_to_pq(0.0), 0.0);
        assert_eq!(nits_to_pq(-1.0), 0.0);
        assert_eq!(nits_to_pq(f32::NAN), 0.0);
        assert_eq!(nits_to_pq(f32::INFINITY), 0.0);
        assert_eq!(nits_to_pq(f32::NEG_INFINITY), 0.0);
    }
}
