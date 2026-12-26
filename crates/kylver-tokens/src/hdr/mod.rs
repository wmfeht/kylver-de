// SPDX-License-Identifier: MIT

mod calibration;
mod patches;
mod presets;
mod rules;
mod sanitize;
mod types;

#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};

pub use self::calibration::{
    CalibrationPatch, CalibrationPatchCategory, CalibrationPatchPreset, CalibrationPresetKind,
    CalibrationTargetMode, DEFAULT_PATCH_WINDOW_AREA_FRACTION, builtin_calibration_presets,
    calibration_preset_by_slug, calibration_presets_for, default_calibration_preset,
};
pub use self::patches::{
    CaptureHdrPatch, HdrContentPatch, HdrPatchField, OutputHdrPatch, OutputPatchField,
    SdrPatchField, SdrToHdrPatch, diff_hdr_config, diff_sdr_config,
};
pub use self::presets::{HdrPreset, builtin_hdr_presets, hdr_preset_by_slug};
pub use self::rules::{MatchPattern, WindowHdrMatcher, WindowHdrRule};
pub use self::sanitize::{
    HdrSanitizeWarning, sanitize_capture_config, sanitize_config_file, sanitize_hdr_config,
    sanitize_hdr_patch, sanitize_output_config, sanitize_sdr_config, sanitize_sdr_patch,
    validate_capture_patch, validate_hdr_patch, validate_output_patch, validate_sdr_patch,
    validate_window_rule,
};
pub use self::types::{
    BT1886_MIN_SPAN_NITS, CaptureHdrConfig, ClearableF32, DEFAULT_BT1886_MAX_LUM_NITS,
    DEFAULT_BT1886_MIN_LUM_NITS, DEFAULT_CUSTOM_GAMMA, DEFAULT_DISPLAY_MAX_FALL_NITS,
    DEFAULT_DISPLAY_MIN_NITS, DEFAULT_DISPLAY_PEAK_NITS, DEFAULT_GAMUT_EXPANSION,
    DEFAULT_ITM_PEAK_NITS, DEFAULT_ITM_STRENGTH, DEFAULT_ROLLOFF_KNEE, DEFAULT_SDR_WHITE_NITS,
    HdrContentConfig, HdrMetadataMode, InverseToneMapMode, MAX_BLACK_LEVEL_OFFSET,
    MAX_CALIBRATION_DE2000, MAX_CUSTOM_GAMMA, MAX_DESKTOP_SDR_WHITE_NITS, MAX_DISPLAY_MIN_NITS,
    MAX_EXPOSURE_EV, MAX_GLOBAL_HDR_SCALE, MAX_HDR_PEAK_NITS, MAX_MAX_FALL_NITS, MAX_MIDTONE_GAMMA,
    MAX_ROLLOFF_KNEE, MAX_SATURATION, MAX_SDR_CONTRAST, MAX_SDR_WHITE_NITS, MIN_BLACK_LEVEL_OFFSET,
    MIN_CALIBRATION_PEAK_NITS, MIN_CUSTOM_GAMMA, MIN_DESKTOP_SDR_WHITE_NITS, MIN_DISPLAY_MIN_NITS,
    MIN_EXPOSURE_EV, MIN_GLOBAL_HDR_SCALE, MIN_HDR_PEAK_NITS, MIN_MAX_FALL_NITS, MIN_MIDTONE_GAMMA,
    MIN_ROLLOFF_KNEE, MIN_SATURATION, MIN_SDR_CONTRAST, MIN_SDR_WHITE_NITS, OutputBpc,
    OutputHdrConfig, RecordingColorMode, ScreenshotColorMode, SdrEotfMode, SdrGamutMapping,
    SdrToHdrConfig, SurfaceColorOverride, ToneMapOperator, deserialize_present_clearable_f32,
};

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HdrDefaultsConfig {
    pub sdr: SdrToHdrConfig,
    pub hdr: HdrContentConfig,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HdrConfigFile {
    pub capture: CaptureHdrConfig,
    pub defaults: HdrDefaultsConfig,
    pub outputs: Vec<OutputHdrConfig>,
    pub window_rules: Vec<WindowHdrRule>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HdrRuleSource {
    #[default]
    OutputDefault,
    SavedRule,
    SessionOverride,
}

impl HdrRuleSource {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OutputDefault => "output-default",
            Self::SavedRule => "saved-rule",
            Self::SessionOverride => "session-override",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverriddenFieldMask {
    pub sdr_bits: u32,
    pub hdr_bits: u32,
    pub session_sdr_bits: u32,
    pub session_hdr_bits: u32,
}

impl OverriddenFieldMask {
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.sdr_bits == 0 && self.hdr_bits == 0
    }

    #[must_use]
    pub const fn is_sdr_overridden(self, field: SdrPatchField) -> bool {
        (self.sdr_bits & field.bit()) != 0
    }

    #[must_use]
    pub const fn is_hdr_overridden(self, field: HdrPatchField) -> bool {
        (self.hdr_bits & field.bit()) != 0
    }

    pub const fn set_sdr_overridden(&mut self, field: SdrPatchField, overridden: bool) {
        if overridden {
            self.sdr_bits |= field.bit();
        } else {
            self.sdr_bits &= !field.bit();
            self.session_sdr_bits &= !field.bit();
        }
    }

    pub const fn set_hdr_overridden(&mut self, field: HdrPatchField, overridden: bool) {
        if overridden {
            self.hdr_bits |= field.bit();
        } else {
            self.hdr_bits &= !field.bit();
            self.session_hdr_bits &= !field.bit();
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SaveScopeAvailability {
    pub app_global: bool,
    pub app_output: bool,
    pub window_global: bool,
    pub window_output: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EffectiveOutputCalibration {
    pub peak_luminance_nits: f32,
    pub effective_peak_nits: f32,
    pub max_frame_avg_luminance_nits: f32,
    pub min_luminance_nits: f32,
    pub global_hdr_luminance_scale: f32,
    pub desktop_sdr_white_nits: f32,
    pub hdr_metadata_mode: HdrMetadataMode,
    pub output_bpc: OutputBpc,
    pub force_hdr_capable: bool,
}

impl Default for EffectiveOutputCalibration {
    fn default() -> Self {
        Self {
            peak_luminance_nits: DEFAULT_DISPLAY_PEAK_NITS,
            effective_peak_nits: DEFAULT_DISPLAY_PEAK_NITS,
            max_frame_avg_luminance_nits: DEFAULT_DISPLAY_MAX_FALL_NITS,
            min_luminance_nits: DEFAULT_DISPLAY_MIN_NITS,
            global_hdr_luminance_scale: 1.0,
            desktop_sdr_white_nits: DEFAULT_SDR_WHITE_NITS,
            hdr_metadata_mode: HdrMetadataMode::AutoEdid,
            output_bpc: OutputBpc::Auto,
            force_hdr_capable: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ResolvedWindowHdr {
    pub sdr: SdrToHdrConfig,
    pub hdr: HdrContentConfig,
    pub source: HdrRuleSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_rule_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_rule_label: Option<String>,
    pub overridden_fields: OverriddenFieldMask,
    pub ab_compare_bypass: bool,
    pub effective_peak_nits: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_session_gen: Option<u64>,
}
