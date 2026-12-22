// SPDX-License-Identifier: MIT

//! Sparse HDR configuration patches and explicit per-field unset (`clear_fields`) helpers.

use serde::{Deserialize, Serialize};

use super::types::{
    CaptureHdrConfig, ClearableF32, HdrContentConfig, HdrMetadataMode, InverseToneMapMode,
    OutputBpc, OutputHdrConfig, RecordingColorMode, ScreenshotColorMode, SdrEotfMode,
    SdrGamutMapping, SdrToHdrConfig, SurfaceColorOverride, ToneMapOperator,
    deserialize_present_clearable_f32,
};

fn set_and_unclear<T: Copy, F: Copy + PartialEq>(
    dst: &mut Option<T>,
    src: Option<T>,
    clears: &mut Vec<F>,
    entry: (F, bool),
) {
    let (field, track_clears) = entry;
    if let Some(value) = src {
        *dst = Some(value);
        if track_clears {
            clears.retain(|&existing| existing != field);
        }
    }
}

macro_rules! impl_clearable_patch {
    (
        patch = $patch:ident,
        config = $cfg:ident,
        field_enum = $field_enum:ident,
        diff_fn = $diff_fn:ident,
        fields = [ $( ($field:ident, $variant:ident) ),+ $(,)? ]
    ) => {
        impl $patch {
            /// Returns `true` when no field is set and [`Self::clear_fields`] is empty.
            #[must_use]
            pub const fn is_empty(&self) -> bool {
                $( self.$field.is_none() && )+ self.clear_fields.is_empty()
            }

            /// Returns the bitmask of fields explicitly set to `Some(_)` in this patch.
            #[must_use]
            pub const fn set_field_bits(&self) -> u32 {
                let mut bits = 0_u32;
                $(
                    if self.$field.is_some() {
                        bits |= $field_enum::$variant.bit();
                    }
                )+
                bits
            }

            /// Clears a single field back to `None`.
            pub const fn unset_field(&mut self, field: $field_enum) {
                match field {
                    $( $field_enum::$variant => self.$field = None, )+
                }
            }

            /// Overlays `self` onto `target`, resetting [`Self::clear_fields`] from
            /// `output_default`.
            pub fn apply_to(&self, target: &mut $cfg, output_default: &$cfg) {
                for &field in &self.clear_fields {
                    match field {
                        $( $field_enum::$variant => target.$field = output_default.$field, )+
                    }
                }
                $(
                    if let Some(value) = self.$field {
                        target.$field = value;
                    }
                )+
            }

            /// Merges `incoming` into `self` while preserving `clear_fields` tombstones for live
            /// Tier 3 session overrides.
            pub fn merge_preserving_clears(&mut self, incoming: &Self) {
                for &field in &incoming.clear_fields {
                    self.unset_field(field);
                    if !self.clear_fields.contains(&field) {
                        self.clear_fields.push(field);
                    }
                }
                self.overlay_values(incoming, true);
            }

            /// Merges `incoming` into `self` and strips `clear_fields` so tombstones are never
            /// persisted to disk in `hdr.toml` or output defaults.
            pub fn merge_stripping_clears(&mut self, incoming: &Self) {
                for &field in &incoming.clear_fields {
                    self.unset_field(field);
                }
                self.overlay_values(incoming, false);
                self.clear_fields.clear();
            }

            fn overlay_values(&mut self, incoming: &Self, track_clears: bool) {
                $(
                    set_and_unclear(
                        &mut self.$field,
                        incoming.$field,
                        &mut self.clear_fields,
                        ($field_enum::$variant, track_clears),
                    );
                )+
            }
        }

        /// Computes a sparse patch containing fields where `effective` differs from `base`.
        #[must_use]
        pub fn $diff_fn(effective: &$cfg, base: &$cfg) -> $patch {
            $patch {
                $( $field: (effective.$field != base.$field).then_some(effective.$field), )+
                clear_fields: Vec::new(),
            }
        }
    };
}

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

impl_clearable_patch!(
    patch = SdrToHdrPatch,
    config = SdrToHdrConfig,
    field_enum = SdrPatchField,
    diff_fn = diff_sdr_config,
    fields = [
        (sdr_white_nits, SdrWhiteNits),
        (eotf, Eotf),
        (black_level_offset, BlackLevelOffset),
        (contrast, Contrast),
        (saturation, Saturation),
        (gamut_mapping, GamutMapping),
        (gamut_expansion, GamutExpansion),
        (inverse_tone_map, InverseToneMap),
        (itm_peak_nits, ItmPeakNits),
        (itm_knee, ItmKnee),
        (itm_strength, ItmStrength),
    ]
);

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

impl_clearable_patch!(
    patch = HdrContentPatch,
    config = HdrContentConfig,
    field_enum = HdrPatchField,
    diff_fn = diff_hdr_config,
    fields = [
        (exposure_ev, ExposureEv),
        (target_peak_nits, TargetPeakNits),
        (tone_map, ToneMap),
        (rolloff_knee, RolloffKnee),
        (midtone_gamma, MidtoneGamma),
        (black_level_offset, BlackLevelOffset),
        (saturation, Saturation),
        (source_max_nits_override, SourceMaxNitsOverride),
        (color_override, ColorOverride),
    ]
);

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
    CalibrationEnabled,
    CalibrationProfile,
    CalibrationSdrProfile,
    CalibrationCcss,
    CalibrationTetrahedral,
    CalibrationPeakNits,
    CalibrationMinNits,
    CalibrationAvgDe2000,
    CalibrationMaxDe2000,
    CalibrationUpdatedAt,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibration_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibration_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibration_sdr_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibration_ccss: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibration_tetrahedral: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_clearable_f32"
    )]
    pub calibration_peak_nits: Option<ClearableF32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_clearable_f32"
    )]
    pub calibration_min_nits: Option<ClearableF32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_clearable_f32"
    )]
    pub calibration_avg_de2000: Option<ClearableF32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_clearable_f32"
    )]
    pub calibration_max_de2000: Option<ClearableF32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibration_updated_at: Option<String>,
    /// Concrete output fields explicitly reset back to [`OutputHdrConfig::default()`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clear_fields: Vec<OutputPatchField>,
}

macro_rules! for_output_scalar_fields {
    ($apply:ident) => {
        $apply!(peak_luminance_nits, PeakLuminanceNits);
        $apply!(max_frame_avg_luminance_nits, MaxFrameAvgLuminanceNits);
        $apply!(min_luminance_nits, MinLuminanceNits);
        $apply!(output_max_nits_clamp, OutputMaxNitsClamp);
        $apply!(hdr_metadata_mode, HdrMetadataMode);
        $apply!(output_bpc, OutputBpc);
        $apply!(global_hdr_luminance_scale, GlobalHdrLuminanceScale);
        $apply!(desktop_sdr_white_nits, DesktopSdrWhiteNits);
        $apply!(link_desktop_to_sdr_default, LinkDesktopToSdrDefault);
        $apply!(force_hdr_capable, ForceHdrCapable);
        $apply!(calibration_enabled, CalibrationEnabled);
        $apply!(calibration_tetrahedral, CalibrationTetrahedral);
        $apply!(calibration_peak_nits, CalibrationPeakNits);
        $apply!(calibration_min_nits, CalibrationMinNits);
        $apply!(calibration_avg_de2000, CalibrationAvgDe2000);
        $apply!(calibration_max_de2000, CalibrationMaxDe2000);
    };
}

macro_rules! for_output_string_fields {
    ($apply:ident) => {
        $apply!(calibration_profile, CalibrationProfile);
        $apply!(calibration_sdr_profile, CalibrationSdrProfile);
        $apply!(calibration_ccss, CalibrationCcss);
        $apply!(calibration_updated_at, CalibrationUpdatedAt);
    };
}

impl OutputHdrPatch {
    /// Applies this sparse patch onto `target`, resetting listed `clear_fields` to defaults first
    /// and unsetting nested `sdr_defaults`/`hdr_defaults` clears back to `[defaults]`.
    pub fn apply_to(&self, target: &mut OutputHdrConfig) {
        let defaults = OutputHdrConfig::default();
        for &field in &self.clear_fields {
            reset_output_field(target, &defaults, field);
        }
        macro_rules! copy_some {
            ($field:ident, $variant:ident) => {
                if let Some(value) = self.$field {
                    target.$field = value;
                }
            };
        }
        for_output_scalar_fields!(copy_some);
        macro_rules! clone_some_str {
            ($field:ident, $variant:ident) => {
                if let Some(ref value) = self.$field {
                    target.$field = Some(value.clone());
                }
            };
        }
        for_output_string_fields!(clone_some_str);
        if let Some(ref sdr_patch) = self.sdr_defaults {
            target.sdr_defaults.merge_stripping_clears(sdr_patch);
        }
        if let Some(ref hdr_patch) = self.hdr_defaults {
            target.hdr_defaults.merge_stripping_clears(hdr_patch);
        }
    }
}

fn reset_output_field(
    target: &mut OutputHdrConfig,
    defaults: &OutputHdrConfig,
    field: OutputPatchField,
) {
    macro_rules! match_reset {
        ($f:ident, $v:ident) => {
            if field == OutputPatchField::$v {
                target.$f = defaults.$f;
                return;
            }
        };
    }
    for_output_scalar_fields!(match_reset);
    macro_rules! match_reset_str {
        ($f:ident, $v:ident) => {
            if field == OutputPatchField::$v {
                target.$f = defaults.$f.clone();
                return;
            }
        };
    }
    for_output_string_fields!(match_reset_str);
    match field {
        OutputPatchField::SdrDefaults => target.sdr_defaults = SdrToHdrPatch::default(),
        OutputPatchField::HdrDefaults => target.hdr_defaults = HdrContentPatch::default(),
        _ => {}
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
