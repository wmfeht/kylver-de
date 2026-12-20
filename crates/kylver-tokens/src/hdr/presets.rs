// SPDX-License-Identifier: MIT

//! Built-in HDR preset definitions shared by compositor, popover, settings, and CLI.

use serde::{Deserialize, Serialize};

use super::patches::{HdrContentPatch, SdrToHdrPatch};
use super::types::{
    ClearableF32, DEFAULT_ITM_PEAK_NITS, DEFAULT_ITM_STRENGTH, DEFAULT_ROLLOFF_KNEE,
    DEFAULT_SDR_WHITE_NITS, InverseToneMapMode, SdrEotfMode, SdrGamutMapping, ToneMapOperator,
};

/// Named HDR preset bundle combining sparse SDR -> HDR and native HDR overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HdrPreset {
    /// Stable lowercase slug (e.g. `"default"`, `"reference"`, `"vivid"`, `"cinema"`, `"night"`).
    pub slug: String,
    /// Short display title shown on preset pills.
    pub label: String,
    /// Concise description of the preset's intent.
    pub description: String,
    /// Sparse SDR -> HDR mapping patch applied by this preset.
    #[serde(default)]
    pub sdr: SdrToHdrPatch,
    /// Sparse native HDR content patch applied by this preset.
    #[serde(default)]
    pub hdr: HdrContentPatch,
}

/// Returns all five built-in HDR presets in canonical UI order.
#[must_use]
pub fn builtin_hdr_presets() -> Vec<HdrPreset> {
    vec![
        default_preset(),
        reference_preset(),
        vivid_preset(),
        cinema_preset(),
        night_preset(),
    ]
}

/// Looks up a built-in HDR preset by case-insensitive slug.
#[must_use]
pub fn hdr_preset_by_slug(slug: &str) -> Option<HdrPreset> {
    let target = slug.trim().to_ascii_lowercase();
    builtin_hdr_presets()
        .into_iter()
        .find(|preset| preset.slug == target)
}

fn default_preset() -> HdrPreset {
    HdrPreset {
        slug: "default".to_owned(),
        label: "Default".to_owned(),
        description: "Balanced BT.2408 203-nit white with Gamma 2.2 OLED shadow tracking."
            .to_owned(),
        sdr: SdrToHdrPatch {
            sdr_white_nits: Some(DEFAULT_SDR_WHITE_NITS),
            eotf: Some(SdrEotfMode::Gamma22),
            black_level_offset: Some(0.0),
            contrast: Some(1.0),
            saturation: Some(1.0),
            gamut_mapping: Some(SdrGamutMapping::AccurateRec709),
            gamut_expansion: Some(0.50),
            inverse_tone_map: Some(InverseToneMapMode::Off),
            itm_peak_nits: Some(DEFAULT_ITM_PEAK_NITS),
            itm_knee: Some(DEFAULT_ROLLOFF_KNEE),
            itm_strength: Some(DEFAULT_ITM_STRENGTH),
            clear_fields: Vec::new(),
        },
        hdr: HdrContentPatch {
            exposure_ev: Some(0.0),
            target_peak_nits: Some(ClearableF32::Auto),
            tone_map: Some(ToneMapOperator::Bt2390Eetf),
            rolloff_knee: Some(DEFAULT_ROLLOFF_KNEE),
            midtone_gamma: Some(1.0),
            black_level_offset: Some(0.0),
            saturation: Some(1.0),
            source_max_nits_override: Some(ClearableF32::Auto),
            clear_fields: Vec::new(),
            color_override: None,
        },
    }
}

fn reference_preset() -> HdrPreset {
    HdrPreset {
        slug: "reference".to_owned(),
        label: "Reference".to_owned(),
        description: "Color-accurate piecewise sRGB and neutral BT.2390 tone mapping.".to_owned(),
        sdr: SdrToHdrPatch {
            sdr_white_nits: Some(DEFAULT_SDR_WHITE_NITS),
            eotf: Some(SdrEotfMode::SrgbPiecewise),
            black_level_offset: Some(0.0),
            contrast: Some(1.0),
            saturation: Some(1.0),
            gamut_mapping: Some(SdrGamutMapping::AccurateRec709),
            inverse_tone_map: Some(InverseToneMapMode::Off),
            ..SdrToHdrPatch::default()
        },
        hdr: HdrContentPatch {
            exposure_ev: Some(0.0),
            target_peak_nits: Some(ClearableF32::Auto),
            tone_map: Some(ToneMapOperator::Bt2390Eetf),
            midtone_gamma: Some(1.0),
            black_level_offset: Some(0.0),
            saturation: Some(1.0),
            ..HdrContentPatch::default()
        },
    }
}

fn vivid_preset() -> HdrPreset {
    HdrPreset {
        slug: "vivid".to_owned(),
        label: "Vivid".to_owned(),
        description: "Brighter 250-nit SDR white, P3 expansion, and AutoHDR highlight boost."
            .to_owned(),
        sdr: SdrToHdrPatch {
            sdr_white_nits: Some(250.0),
            eotf: Some(SdrEotfMode::Gamma22),
            black_level_offset: Some(0.0),
            contrast: Some(1.08),
            saturation: Some(1.15),
            gamut_mapping: Some(SdrGamutMapping::ExpandedP3),
            gamut_expansion: Some(0.65),
            inverse_tone_map: Some(InverseToneMapMode::AutoHdr),
            itm_peak_nits: Some(500.0),
            itm_knee: Some(0.72),
            itm_strength: Some(0.65),
            clear_fields: Vec::new(),
        },
        hdr: HdrContentPatch {
            exposure_ev: Some(0.10),
            tone_map: Some(ToneMapOperator::Bt2390Eetf),
            midtone_gamma: Some(0.95),
            black_level_offset: Some(0.0),
            saturation: Some(1.12),
            ..HdrContentPatch::default()
        },
    }
}

fn cinema_preset() -> HdrPreset {
    HdrPreset {
        slug: "cinema".to_owned(),
        label: "Cinema".to_owned(),
        description: "Dim-room 120-nit reference with Gamma 2.4 shadows and rich midtones."
            .to_owned(),
        sdr: SdrToHdrPatch {
            sdr_white_nits: Some(120.0),
            eotf: Some(SdrEotfMode::Gamma24),
            black_level_offset: Some(0.0),
            contrast: Some(1.04),
            saturation: Some(1.0),
            gamut_mapping: Some(SdrGamutMapping::AccurateRec709),
            inverse_tone_map: Some(InverseToneMapMode::Off),
            ..SdrToHdrPatch::default()
        },
        hdr: HdrContentPatch {
            exposure_ev: Some(0.0),
            target_peak_nits: Some(ClearableF32::Auto),
            tone_map: Some(ToneMapOperator::Bt2390Eetf),
            midtone_gamma: Some(1.05),
            black_level_offset: Some(0.0),
            saturation: Some(1.0),
            ..HdrContentPatch::default()
        },
    }
}

fn night_preset() -> HdrPreset {
    HdrPreset {
        slug: "night".to_owned(),
        label: "Night".to_owned(),
        description: "Relaxed 100-nit evening luminance with gentler exposure and contrast."
            .to_owned(),
        sdr: SdrToHdrPatch {
            sdr_white_nits: Some(100.0),
            eotf: Some(SdrEotfMode::Gamma22),
            black_level_offset: Some(0.0),
            contrast: Some(0.95),
            saturation: Some(0.95),
            gamut_mapping: Some(SdrGamutMapping::AccurateRec709),
            inverse_tone_map: Some(InverseToneMapMode::Off),
            ..SdrToHdrPatch::default()
        },
        hdr: HdrContentPatch {
            exposure_ev: Some(-0.35),
            target_peak_nits: Some(ClearableF32::Auto),
            tone_map: Some(ToneMapOperator::Bt2390Eetf),
            midtone_gamma: Some(1.08),
            black_level_offset: Some(0.0),
            saturation: Some(0.95),
            ..HdrContentPatch::default()
        },
    }
}
