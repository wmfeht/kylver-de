//! Sparse HDR configuration patches and explicit per-field unset (`clear_fields`) helpers.

use serde::{Deserialize, Serialize};

use super::types::{
    CaptureHdrConfig, ClearableF32, HdrContentConfig, HdrMetadataMode, InverseToneMapMode,
    OutputBpc, OutputHdrConfig, RecordingColorMode, ScreenshotColorMode, SdrEotfMode,
    SdrGamutMapping, SdrToHdrConfig, SurfaceColorOverride, ToneMapOperator,
    deserialize_present_clearable_f32,
};

/// Field identifier for explicit per-field unset in [`SdrToHdrPatch::clear_fields`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SdrPatchField {
    /// [`SdrToHdrConfig::sdr_white_nits`].
    SdrWhiteNits,
    /// [`SdrToHdrConfig::eotf`].
    Eotf,
    /// [`SdrToHdrConfig::black_level_offset`].
    BlackLevelOffset,
    /// [`SdrToHdrConfig::contrast`].
    Contrast,
    /// [`SdrToHdrConfig::saturation`].
    Saturation,
    /// [`SdrToHdrConfig::gamut_mapping`].
    GamutMapping,
    /// [`SdrToHdrConfig::gamut_expansion`].
    GamutExpansion,
    /// [`SdrToHdrConfig::inverse_tone_map`].
    InverseToneMap,
    /// [`SdrToHdrConfig::itm_peak_nits`].
    ItmPeakNits,
    /// [`SdrToHdrConfig::itm_knee`].
    ItmKnee,
    /// [`SdrToHdrConfig::itm_strength`].
    ItmStrength,
}

impl SdrPatchField {
    /// Zero-based bit index used in [`super::OverriddenFieldMask::sdr_bits`].
    #[must_use]
    pub const fn bit(self) -> u32 {
        1_u32 << (self as u32)
    }
}

/// Sparse patch for [`SdrToHdrConfig`].
///
/// Absent keys leave the inherited value untouched; entries in [`Self::clear_fields`] explicitly
/// unset a field (acting as Tier 3 tombstones in live session overrides).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SdrToHdrPatch {
    /// Optional SDR diffuse white override (`50.0..=1000.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdr_white_nits: Option<f32>,
    /// Optional SDR EOTF curve override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eotf: Option<SdrEotfMode>,
    /// Optional perceptual black-floor trim override (`-0.02..=+0.02`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub black_level_offset: Option<f32>,
    /// Optional white-pinned contrast override (`0.50..=2.00`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contrast: Option<f32>,
    /// Optional saturation multiplier override (`0.50..=1.50`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saturation: Option<f32>,
    /// Optional gamut mapping override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gamut_mapping: Option<SdrGamutMapping>,
    /// Optional gamut expansion weight override (`0.0..=1.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gamut_expansion: Option<f32>,
    /// Optional inverse tone-mapping mode override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inverse_tone_map: Option<InverseToneMapMode>,
    /// Optional ITM peak luminance override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub itm_peak_nits: Option<f32>,
    /// Optional ITM knee fraction override (`0.50..=0.95`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub itm_knee: Option<f32>,
    /// Optional AutoHDR strength override (`0.0..=1.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub itm_strength: Option<f32>,
    /// Fields explicitly unset back to the base/default tier (never persisted in `hdr.toml`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clear_fields: Vec<SdrPatchField>,
}

impl SdrToHdrPatch {
    /// Returns `true` when no field is set and [`Self::clear_fields`] is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.sdr_white_nits.is_none()
            && self.eotf.is_none()
            && self.black_level_offset.is_none()
            && self.contrast.is_none()
            && self.saturation.is_none()
            && self.gamut_mapping.is_none()
            && self.gamut_expansion.is_none()
            && self.inverse_tone_map.is_none()
            && self.itm_peak_nits.is_none()
            && self.itm_knee.is_none()
            && self.itm_strength.is_none()
            && self.clear_fields.is_empty()
    }

    /// Returns the bitmask of fields explicitly set to `Some(_)` in this patch.
    #[must_use]
    pub const fn set_field_bits(&self) -> u32 {
        let mut bits = 0_u32;
        if self.sdr_white_nits.is_some() {
            bits |= SdrPatchField::SdrWhiteNits.bit();
        }
        if self.eotf.is_some() {
            bits |= SdrPatchField::Eotf.bit();
        }
        if self.black_level_offset.is_some() {
            bits |= SdrPatchField::BlackLevelOffset.bit();
        }
        if self.contrast.is_some() {
            bits |= SdrPatchField::Contrast.bit();
        }
        if self.saturation.is_some() {
            bits |= SdrPatchField::Saturation.bit();
        }
        if self.gamut_mapping.is_some() {
            bits |= SdrPatchField::GamutMapping.bit();
        }
        if self.gamut_expansion.is_some() {
            bits |= SdrPatchField::GamutExpansion.bit();
        }
        if self.inverse_tone_map.is_some() {
            bits |= SdrPatchField::InverseToneMap.bit();
        }
        if self.itm_peak_nits.is_some() {
            bits |= SdrPatchField::ItmPeakNits.bit();
        }
        if self.itm_knee.is_some() {
            bits |= SdrPatchField::ItmKnee.bit();
        }
        if self.itm_strength.is_some() {
            bits |= SdrPatchField::ItmStrength.bit();
        }
        bits
    }

    /// Clears a single field back to `None`.
    pub const fn unset_field(&mut self, field: SdrPatchField) {
        match field {
            SdrPatchField::SdrWhiteNits => self.sdr_white_nits = None,
            SdrPatchField::Eotf => self.eotf = None,
            SdrPatchField::BlackLevelOffset => self.black_level_offset = None,
            SdrPatchField::Contrast => self.contrast = None,
            SdrPatchField::Saturation => self.saturation = None,
            SdrPatchField::GamutMapping => self.gamut_mapping = None,
            SdrPatchField::GamutExpansion => self.gamut_expansion = None,
            SdrPatchField::InverseToneMap => self.inverse_tone_map = None,
            SdrPatchField::ItmPeakNits => self.itm_peak_nits = None,
            SdrPatchField::ItmKnee => self.itm_knee = None,
            SdrPatchField::ItmStrength => self.itm_strength = None,
        }
    }

    /// Overlays `self` onto `target`, optionally resetting [`Self::clear_fields`] from `output_default`.
    pub fn apply_to(&self, target: &mut SdrToHdrConfig, output_default: &SdrToHdrConfig) {
        for &field in &self.clear_fields {
            reset_sdr_field(target, output_default, field);
        }
        apply_sdr_some_fields(target, self);
    }

    /// Merges `incoming` into `self` while preserving `clear_fields` tombstones for live Tier 3
    /// session overrides.
    pub fn merge_preserving_clears(&mut self, incoming: &Self) {
        for &field in &incoming.clear_fields {
            self.unset_field(field);
            if !self.clear_fields.contains(&field) {
                self.clear_fields.push(field);
            }
        }
        overlay_sdr_patch_values(self, incoming, true);
    }

    /// Merges `incoming` into `self` and strips `clear_fields` so tombstones are never persisted
    /// to disk in `hdr.toml` or output defaults.
    pub fn merge_stripping_clears(&mut self, incoming: &Self) {
        for &field in &incoming.clear_fields {
            self.unset_field(field);
        }
        overlay_sdr_patch_values(self, incoming, false);
        self.clear_fields.clear();
    }
}

fn reset_sdr_field(target: &mut SdrToHdrConfig, default: &SdrToHdrConfig, field: SdrPatchField) {
    match field {
        SdrPatchField::SdrWhiteNits => target.sdr_white_nits = default.sdr_white_nits,
        SdrPatchField::Eotf => target.eotf = default.eotf,
        SdrPatchField::BlackLevelOffset => target.black_level_offset = default.black_level_offset,
        SdrPatchField::Contrast => target.contrast = default.contrast,
        SdrPatchField::Saturation => target.saturation = default.saturation,
        SdrPatchField::GamutMapping => target.gamut_mapping = default.gamut_mapping,
        SdrPatchField::GamutExpansion => target.gamut_expansion = default.gamut_expansion,
        SdrPatchField::InverseToneMap => target.inverse_tone_map = default.inverse_tone_map,
        SdrPatchField::ItmPeakNits => target.itm_peak_nits = default.itm_peak_nits,
        SdrPatchField::ItmKnee => target.itm_knee = default.itm_knee,
        SdrPatchField::ItmStrength => target.itm_strength = default.itm_strength,
    }
}

fn apply_sdr_some_fields(target: &mut SdrToHdrConfig, patch: &SdrToHdrPatch) {
    if let Some(v) = patch.sdr_white_nits {
        target.sdr_white_nits = v;
    }
    if let Some(v) = patch.eotf {
        target.eotf = v;
    }
    if let Some(v) = patch.black_level_offset {
        target.black_level_offset = v;
    }
    if let Some(v) = patch.contrast {
        target.contrast = v;
    }
    if let Some(v) = patch.saturation {
        target.saturation = v;
    }
    if let Some(v) = patch.gamut_mapping {
        target.gamut_mapping = v;
    }
    if let Some(v) = patch.gamut_expansion {
        target.gamut_expansion = v;
    }
    if let Some(v) = patch.inverse_tone_map {
        target.inverse_tone_map = v;
    }
    if let Some(v) = patch.itm_peak_nits {
        target.itm_peak_nits = v;
    }
    if let Some(v) = patch.itm_knee {
        target.itm_knee = v;
    }
    if let Some(v) = patch.itm_strength {
        target.itm_strength = v;
    }
}

fn set_and_unclear_sdr<T: Copy>(
    dst: &mut Option<T>,
    src: Option<T>,
    clears: &mut Vec<SdrPatchField>,
    field: SdrPatchField,
    track_clears: bool,
) {
    if let Some(v) = src {
        *dst = Some(v);
        if track_clears {
            clears.retain(|&f| f != field);
        }
    }
}

fn overlay_sdr_patch_values(dst: &mut SdrToHdrPatch, src: &SdrToHdrPatch, track: bool) {
    let clears = &mut dst.clear_fields;
    set_and_unclear_sdr(
        &mut dst.sdr_white_nits,
        src.sdr_white_nits,
        clears,
        SdrPatchField::SdrWhiteNits,
        track,
    );
    set_and_unclear_sdr(&mut dst.eotf, src.eotf, clears, SdrPatchField::Eotf, track);
    set_and_unclear_sdr(
        &mut dst.black_level_offset,
        src.black_level_offset,
        clears,
        SdrPatchField::BlackLevelOffset,
        track,
    );
    set_and_unclear_sdr(
        &mut dst.contrast,
        src.contrast,
        clears,
        SdrPatchField::Contrast,
        track,
    );
    set_and_unclear_sdr(
        &mut dst.saturation,
        src.saturation,
        clears,
        SdrPatchField::Saturation,
        track,
    );
    set_and_unclear_sdr(
        &mut dst.gamut_mapping,
        src.gamut_mapping,
        clears,
        SdrPatchField::GamutMapping,
        track,
    );
    set_and_unclear_sdr(
        &mut dst.gamut_expansion,
        src.gamut_expansion,
        clears,
        SdrPatchField::GamutExpansion,
        track,
    );
    set_and_unclear_sdr(
        &mut dst.inverse_tone_map,
        src.inverse_tone_map,
        clears,
        SdrPatchField::InverseToneMap,
        track,
    );
    set_and_unclear_sdr(
        &mut dst.itm_peak_nits,
        src.itm_peak_nits,
        clears,
        SdrPatchField::ItmPeakNits,
        track,
    );
    set_and_unclear_sdr(
        &mut dst.itm_knee,
        src.itm_knee,
        clears,
        SdrPatchField::ItmKnee,
        track,
    );
    set_and_unclear_sdr(
        &mut dst.itm_strength,
        src.itm_strength,
        clears,
        SdrPatchField::ItmStrength,
        track,
    );
}

/// Computes a sparse [`SdrToHdrPatch`] containing fields where `effective` differs from `base`.
#[must_use]
pub fn diff_sdr_config(effective: &SdrToHdrConfig, base: &SdrToHdrConfig) -> SdrToHdrPatch {
    SdrToHdrPatch {
        sdr_white_nits: (effective.sdr_white_nits != base.sdr_white_nits)
            .then_some(effective.sdr_white_nits),
        eotf: (effective.eotf != base.eotf).then_some(effective.eotf),
        black_level_offset: (effective.black_level_offset != base.black_level_offset)
            .then_some(effective.black_level_offset),
        contrast: (effective.contrast != base.contrast).then_some(effective.contrast),
        saturation: (effective.saturation != base.saturation).then_some(effective.saturation),
        gamut_mapping: (effective.gamut_mapping != base.gamut_mapping)
            .then_some(effective.gamut_mapping),
        gamut_expansion: (effective.gamut_expansion != base.gamut_expansion)
            .then_some(effective.gamut_expansion),
        inverse_tone_map: (effective.inverse_tone_map != base.inverse_tone_map)
            .then_some(effective.inverse_tone_map),
        itm_peak_nits: (effective.itm_peak_nits != base.itm_peak_nits)
            .then_some(effective.itm_peak_nits),
        itm_knee: (effective.itm_knee != base.itm_knee).then_some(effective.itm_knee),
        itm_strength: (effective.itm_strength != base.itm_strength)
            .then_some(effective.itm_strength),
        clear_fields: Vec::new(),
    }
}

/// Field identifier for explicit per-field unset in [`HdrContentPatch::clear_fields`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HdrPatchField {
    /// [`HdrContentConfig::exposure_ev`].
    ExposureEv,
    /// [`HdrContentConfig::target_peak_nits`].
    TargetPeakNits,
    /// [`HdrContentConfig::tone_map`].
    ToneMap,
    /// [`HdrContentConfig::rolloff_knee`].
    RolloffKnee,
    /// [`HdrContentConfig::midtone_gamma`].
    MidtoneGamma,
    /// [`HdrContentConfig::black_level_offset`].
    BlackLevelOffset,
    /// [`HdrContentConfig::saturation`].
    Saturation,
    /// [`HdrContentConfig::source_max_nits_override`].
    SourceMaxNitsOverride,
    /// [`HdrContentConfig::color_override`].
    ColorOverride,
}

impl HdrPatchField {
    /// Zero-based bit index used in [`super::OverriddenFieldMask::hdr_bits`].
    #[must_use]
    pub const fn bit(self) -> u32 {
        1_u32 << (self as u32)
    }
}

/// Sparse patch for [`HdrContentConfig`].
///
/// Nullable fields (`target_peak_nits`, `source_max_nits_override`) use
/// [`deserialize_present_clearable_f32`] so absent leaves inherited values untouched while `"auto"`
/// or JSON `null` explicitly resets back to [`ClearableF32::Auto`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HdrContentPatch {
    /// Optional exposure trim override (`-2.0..=+2.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exposure_ev: Option<f32>,
    /// Optional target peak override (`"auto"` / `null` -> `Some(Auto)`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_clearable_f32"
    )]
    pub target_peak_nits: Option<ClearableF32>,
    /// Optional tone-mapping operator override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone_map: Option<ToneMapOperator>,
    /// Optional shoulder roll-off knee fraction override (`0.50..=0.95`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rolloff_knee: Option<f32>,
    /// Optional PQ midtone gamma override (`0.70..=1.40`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midtone_gamma: Option<f32>,
    /// Optional PQ black-floor trim override (`-0.02..=+0.02`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub black_level_offset: Option<f32>,
    /// Optional saturation multiplier override (`0.50..=1.50`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saturation: Option<f32>,
    /// Optional source `MaxCLL` override (`"auto"` / `null` -> `Some(Auto)`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_clearable_f32"
    )]
    pub source_max_nits_override: Option<ClearableF32>,
    /// Optional surface color-space interpretation override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_override: Option<SurfaceColorOverride>,
    /// Fields explicitly unset back to the base/default tier (never persisted in `hdr.toml`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clear_fields: Vec<HdrPatchField>,
}

impl HdrContentPatch {
    /// Returns `true` when no field is set and [`Self::clear_fields`] is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.exposure_ev.is_none()
            && self.target_peak_nits.is_none()
            && self.tone_map.is_none()
            && self.rolloff_knee.is_none()
            && self.midtone_gamma.is_none()
            && self.black_level_offset.is_none()
            && self.saturation.is_none()
            && self.source_max_nits_override.is_none()
            && self.color_override.is_none()
            && self.clear_fields.is_empty()
    }

    /// Returns the bitmask of fields explicitly set to `Some(_)` in this patch.
    #[must_use]
    pub const fn set_field_bits(&self) -> u32 {
        let mut bits = 0_u32;
        if self.exposure_ev.is_some() {
            bits |= HdrPatchField::ExposureEv.bit();
        }
        if self.target_peak_nits.is_some() {
            bits |= HdrPatchField::TargetPeakNits.bit();
        }
        if self.tone_map.is_some() {
            bits |= HdrPatchField::ToneMap.bit();
        }
        if self.rolloff_knee.is_some() {
            bits |= HdrPatchField::RolloffKnee.bit();
        }
        if self.midtone_gamma.is_some() {
            bits |= HdrPatchField::MidtoneGamma.bit();
        }
        if self.black_level_offset.is_some() {
            bits |= HdrPatchField::BlackLevelOffset.bit();
        }
        if self.saturation.is_some() {
            bits |= HdrPatchField::Saturation.bit();
        }
        if self.source_max_nits_override.is_some() {
            bits |= HdrPatchField::SourceMaxNitsOverride.bit();
        }
        if self.color_override.is_some() {
            bits |= HdrPatchField::ColorOverride.bit();
        }
        bits
    }

    /// Clears a single field back to `None`.
    pub const fn unset_field(&mut self, field: HdrPatchField) {
        match field {
            HdrPatchField::ExposureEv => self.exposure_ev = None,
            HdrPatchField::TargetPeakNits => self.target_peak_nits = None,
            HdrPatchField::ToneMap => self.tone_map = None,
            HdrPatchField::RolloffKnee => self.rolloff_knee = None,
            HdrPatchField::MidtoneGamma => self.midtone_gamma = None,
            HdrPatchField::BlackLevelOffset => self.black_level_offset = None,
            HdrPatchField::Saturation => self.saturation = None,
            HdrPatchField::SourceMaxNitsOverride => self.source_max_nits_override = None,
            HdrPatchField::ColorOverride => self.color_override = None,
        }
    }

    /// Overlays `self` onto `target`, resetting [`Self::clear_fields`] from `output_default`.
    pub fn apply_to(&self, target: &mut HdrContentConfig, output_default: &HdrContentConfig) {
        for &field in &self.clear_fields {
            reset_hdr_field(target, output_default, field);
        }
        apply_hdr_some_fields(target, self);
    }

    /// Merges `incoming` into `self` while preserving `clear_fields` tombstones for live Tier 3
    /// session overrides.
    pub fn merge_preserving_clears(&mut self, incoming: &Self) {
        for &field in &incoming.clear_fields {
            self.unset_field(field);
            if !self.clear_fields.contains(&field) {
                self.clear_fields.push(field);
            }
        }
        overlay_hdr_patch_values(self, incoming, true);
    }

    /// Merges `incoming` into `self` and strips `clear_fields` so tombstones are never persisted.
    pub fn merge_stripping_clears(&mut self, incoming: &Self) {
        for &field in &incoming.clear_fields {
            self.unset_field(field);
        }
        overlay_hdr_patch_values(self, incoming, false);
        self.clear_fields.clear();
    }
}

fn reset_hdr_field(
    target: &mut HdrContentConfig,
    default: &HdrContentConfig,
    field: HdrPatchField,
) {
    match field {
        HdrPatchField::ExposureEv => target.exposure_ev = default.exposure_ev,
        HdrPatchField::TargetPeakNits => target.target_peak_nits = default.target_peak_nits,
        HdrPatchField::ToneMap => target.tone_map = default.tone_map,
        HdrPatchField::RolloffKnee => target.rolloff_knee = default.rolloff_knee,
        HdrPatchField::MidtoneGamma => target.midtone_gamma = default.midtone_gamma,
        HdrPatchField::BlackLevelOffset => target.black_level_offset = default.black_level_offset,
        HdrPatchField::Saturation => target.saturation = default.saturation,
        HdrPatchField::SourceMaxNitsOverride => {
            target.source_max_nits_override = default.source_max_nits_override;
        }
        HdrPatchField::ColorOverride => target.color_override = default.color_override,
    }
}

fn apply_hdr_some_fields(target: &mut HdrContentConfig, patch: &HdrContentPatch) {
    if let Some(v) = patch.exposure_ev {
        target.exposure_ev = v;
    }
    if let Some(v) = patch.target_peak_nits {
        target.target_peak_nits = v;
    }
    if let Some(v) = patch.tone_map {
        target.tone_map = v;
    }
    if let Some(v) = patch.rolloff_knee {
        target.rolloff_knee = v;
    }
    if let Some(v) = patch.midtone_gamma {
        target.midtone_gamma = v;
    }
    if let Some(v) = patch.black_level_offset {
        target.black_level_offset = v;
    }
    if let Some(v) = patch.saturation {
        target.saturation = v;
    }
    if let Some(v) = patch.source_max_nits_override {
        target.source_max_nits_override = v;
    }
    if let Some(v) = patch.color_override {
        target.color_override = v;
    }
}

fn set_and_unclear_hdr<T: Copy>(
    dst: &mut Option<T>,
    src: Option<T>,
    clears: &mut Vec<HdrPatchField>,
    field: HdrPatchField,
    track_clears: bool,
) {
    if let Some(v) = src {
        *dst = Some(v);
        if track_clears {
            clears.retain(|&f| f != field);
        }
    }
}

fn overlay_hdr_patch_values(dst: &mut HdrContentPatch, src: &HdrContentPatch, track: bool) {
    let clears = &mut dst.clear_fields;
    set_and_unclear_hdr(
        &mut dst.exposure_ev,
        src.exposure_ev,
        clears,
        HdrPatchField::ExposureEv,
        track,
    );
    set_and_unclear_hdr(
        &mut dst.target_peak_nits,
        src.target_peak_nits,
        clears,
        HdrPatchField::TargetPeakNits,
        track,
    );
    set_and_unclear_hdr(
        &mut dst.tone_map,
        src.tone_map,
        clears,
        HdrPatchField::ToneMap,
        track,
    );
    set_and_unclear_hdr(
        &mut dst.rolloff_knee,
        src.rolloff_knee,
        clears,
        HdrPatchField::RolloffKnee,
        track,
    );
    set_and_unclear_hdr(
        &mut dst.midtone_gamma,
        src.midtone_gamma,
        clears,
        HdrPatchField::MidtoneGamma,
        track,
    );
    set_and_unclear_hdr(
        &mut dst.black_level_offset,
        src.black_level_offset,
        clears,
        HdrPatchField::BlackLevelOffset,
        track,
    );
    set_and_unclear_hdr(
        &mut dst.saturation,
        src.saturation,
        clears,
        HdrPatchField::Saturation,
        track,
    );
    set_and_unclear_hdr(
        &mut dst.source_max_nits_override,
        src.source_max_nits_override,
        clears,
        HdrPatchField::SourceMaxNitsOverride,
        track,
    );
    set_and_unclear_hdr(
        &mut dst.color_override,
        src.color_override,
        clears,
        HdrPatchField::ColorOverride,
        track,
    );
}

/// Computes a sparse [`HdrContentPatch`] containing fields where `effective` differs from `base`.
#[must_use]
pub fn diff_hdr_config(effective: &HdrContentConfig, base: &HdrContentConfig) -> HdrContentPatch {
    HdrContentPatch {
        exposure_ev: (effective.exposure_ev != base.exposure_ev).then_some(effective.exposure_ev),
        target_peak_nits: (effective.target_peak_nits != base.target_peak_nits)
            .then_some(effective.target_peak_nits),
        tone_map: (effective.tone_map != base.tone_map).then_some(effective.tone_map),
        rolloff_knee: (effective.rolloff_knee != base.rolloff_knee)
            .then_some(effective.rolloff_knee),
        midtone_gamma: (effective.midtone_gamma != base.midtone_gamma)
            .then_some(effective.midtone_gamma),
        black_level_offset: (effective.black_level_offset != base.black_level_offset)
            .then_some(effective.black_level_offset),
        saturation: (effective.saturation != base.saturation).then_some(effective.saturation),
        source_max_nits_override: (effective.source_max_nits_override
            != base.source_max_nits_override)
            .then_some(effective.source_max_nits_override),
        color_override: (effective.color_override != base.color_override)
            .then_some(effective.color_override),
        clear_fields: Vec::new(),
    }
}

/// Concrete field identifier for explicit resets in [`OutputHdrPatch::clear_fields`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutputPatchField {
    /// [`OutputHdrConfig::peak_luminance_nits`].
    PeakLuminanceNits,
    /// [`OutputHdrConfig::max_frame_avg_luminance_nits`].
    MaxFrameAvgLuminanceNits,
    /// [`OutputHdrConfig::min_luminance_nits`].
    MinLuminanceNits,
    /// [`OutputHdrConfig::output_max_nits_clamp`].
    OutputMaxNitsClamp,
    /// [`OutputHdrConfig::hdr_metadata_mode`].
    HdrMetadataMode,
    /// [`OutputHdrConfig::output_bpc`].
    OutputBpc,
    /// [`OutputHdrConfig::global_hdr_luminance_scale`].
    GlobalHdrLuminanceScale,
    /// [`OutputHdrConfig::desktop_sdr_white_nits`].
    DesktopSdrWhiteNits,
    /// [`OutputHdrConfig::link_desktop_to_sdr_default`].
    LinkDesktopToSdrDefault,
    /// [`OutputHdrConfig::force_hdr_capable`].
    ForceHdrCapable,
    /// [`OutputHdrConfig::sdr_defaults`].
    SdrDefaults,
    /// [`OutputHdrConfig::hdr_defaults`].
    HdrDefaults,
}

/// Sparse patch for [`OutputHdrConfig`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputHdrPatch {
    /// Optional peak luminance override (`"auto"` / `null` -> `Some(Auto)`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_clearable_f32"
    )]
    pub peak_luminance_nits: Option<ClearableF32>,
    /// Optional sustained `MaxFALL` override (`"auto"` / `null` -> `Some(Auto)`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_clearable_f32"
    )]
    pub max_frame_avg_luminance_nits: Option<ClearableF32>,
    /// Optional display black floor override (`"auto"` / `null` -> `Some(Auto)`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_clearable_f32"
    )]
    pub min_luminance_nits: Option<ClearableF32>,
    /// Optional output peak ceiling cap (`"auto"` / `null` -> `Some(Auto)`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_clearable_f32"
    )]
    pub output_max_nits_clamp: Option<ClearableF32>,
    /// Optional static metadata policy override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr_metadata_mode: Option<HdrMetadataMode>,
    /// Optional preferred connector `"max bpc"` override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_bpc: Option<OutputBpc>,
    /// Optional global software HDR dimmer scale (`0.25..=1.00`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_hdr_luminance_scale: Option<f32>,
    /// Optional desktop chrome SDR white luminance (`80.0..=600.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_sdr_white_nits: Option<f32>,
    /// Optional toggle linking desktop white to the output's SDR default white level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_desktop_to_sdr_default: Option<bool>,
    /// Optional `force_hdr_capable` escape hatch override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force_hdr_capable: Option<bool>,
    /// Optional nested sparse patch for [`OutputHdrConfig::sdr_defaults`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdr_defaults: Option<SdrToHdrPatch>,
    /// Optional nested sparse patch for [`OutputHdrConfig::hdr_defaults`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr_defaults: Option<HdrContentPatch>,
    /// Concrete output fields explicitly reset back to [`OutputHdrConfig::default()`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clear_fields: Vec<OutputPatchField>,
}

impl OutputHdrPatch {
    /// Applies this sparse patch onto `target`, resetting listed `clear_fields` to defaults first
    /// and unsetting nested `sdr_defaults`/`hdr_defaults` clears back to `[defaults]`.
    pub fn apply_to(&self, target: &mut OutputHdrConfig) {
        let defaults = OutputHdrConfig::default();
        for &field in &self.clear_fields {
            reset_output_field(target, &defaults, field);
        }
        apply_output_some_fields(target, self);
    }
}

fn reset_output_field(
    target: &mut OutputHdrConfig,
    defaults: &OutputHdrConfig,
    field: OutputPatchField,
) {
    match field {
        OutputPatchField::PeakLuminanceNits => {
            target.peak_luminance_nits = defaults.peak_luminance_nits;
        }
        OutputPatchField::MaxFrameAvgLuminanceNits => {
            target.max_frame_avg_luminance_nits = defaults.max_frame_avg_luminance_nits;
        }
        OutputPatchField::MinLuminanceNits => {
            target.min_luminance_nits = defaults.min_luminance_nits;
        }
        OutputPatchField::OutputMaxNitsClamp => {
            target.output_max_nits_clamp = defaults.output_max_nits_clamp;
        }
        OutputPatchField::HdrMetadataMode => target.hdr_metadata_mode = defaults.hdr_metadata_mode,
        OutputPatchField::OutputBpc => target.output_bpc = defaults.output_bpc,
        OutputPatchField::GlobalHdrLuminanceScale => {
            target.global_hdr_luminance_scale = defaults.global_hdr_luminance_scale;
        }
        OutputPatchField::DesktopSdrWhiteNits => {
            target.desktop_sdr_white_nits = defaults.desktop_sdr_white_nits;
        }
        OutputPatchField::LinkDesktopToSdrDefault => {
            target.link_desktop_to_sdr_default = defaults.link_desktop_to_sdr_default;
        }
        OutputPatchField::ForceHdrCapable => target.force_hdr_capable = defaults.force_hdr_capable,
        OutputPatchField::SdrDefaults => target.sdr_defaults = SdrToHdrPatch::default(),
        OutputPatchField::HdrDefaults => target.hdr_defaults = HdrContentPatch::default(),
    }
}

fn apply_output_some_fields(target: &mut OutputHdrConfig, patch: &OutputHdrPatch) {
    if let Some(v) = patch.peak_luminance_nits {
        target.peak_luminance_nits = v;
    }
    if let Some(v) = patch.max_frame_avg_luminance_nits {
        target.max_frame_avg_luminance_nits = v;
    }
    if let Some(v) = patch.min_luminance_nits {
        target.min_luminance_nits = v;
    }
    if let Some(v) = patch.output_max_nits_clamp {
        target.output_max_nits_clamp = v;
    }
    if let Some(v) = patch.hdr_metadata_mode {
        target.hdr_metadata_mode = v;
    }
    if let Some(v) = patch.output_bpc {
        target.output_bpc = v;
    }
    if let Some(v) = patch.global_hdr_luminance_scale {
        target.global_hdr_luminance_scale = v;
    }
    if let Some(v) = patch.desktop_sdr_white_nits {
        target.desktop_sdr_white_nits = v;
    }
    if let Some(v) = patch.link_desktop_to_sdr_default {
        target.link_desktop_to_sdr_default = v;
    }
    if let Some(v) = patch.force_hdr_capable {
        target.force_hdr_capable = v;
    }
    if let Some(ref sdr_patch) = patch.sdr_defaults {
        target.sdr_defaults.merge_stripping_clears(sdr_patch);
    }
    if let Some(ref hdr_patch) = patch.hdr_defaults {
        target.hdr_defaults.merge_stripping_clears(hdr_patch);
    }
}

/// Sparse patch for [`CaptureHdrConfig`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptureHdrPatch {
    /// Optional screenshot emission mode override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_mode: Option<ScreenshotColorMode>,
    /// Optional recording color mode override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_color_mode: Option<RecordingColorMode>,
    /// Optional SDR tone-map reference white (`"auto"` / `null` -> `Some(Auto)`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_clearable_f32"
    )]
    pub sdr_tonemap_white_nits: Option<ClearableF32>,
    /// Optional isolated SDR window reversal toggle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bypass_sdr_to_hdr_on_window_capture: Option<bool>,
}

impl CaptureHdrPatch {
    /// Applies present patch fields onto `target`.
    pub const fn apply_to(&self, target: &mut CaptureHdrConfig) {
        if let Some(v) = self.screenshot_mode {
            target.screenshot_mode = v;
        }
        if let Some(v) = self.recording_color_mode {
            target.recording_color_mode = v;
        }
        if let Some(v) = self.sdr_tonemap_white_nits {
            target.sdr_tonemap_white_nits = v;
        }
        if let Some(v) = self.bypass_sdr_to_hdr_on_window_capture {
            target.bypass_sdr_to_hdr_on_window_capture = v;
        }
    }
}
