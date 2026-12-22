// SPDX-License-Identifier: MIT

//! Pure Layer 0 HDR configuration schema, sparse patches, rules, presets, resolution outputs,
//! and two-stage `f32` sanitization shared across all workspace crates without pulling
//! `kylver-core` into `kylver-protocol`, `kylver-shell-core`, `kylver-settings`, or `kylverctl`.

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

/// Global `[defaults]` section inside `~/.config/kylver/hdr.toml`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HdrDefaultsConfig {
    /// Default SDR -> HDR mapping parameters.
    pub sdr: SdrToHdrConfig,
    /// Default native HDR content mapping parameters.
    pub hdr: HdrContentConfig,
}

/// Top-level `~/.config/kylver/hdr.toml` persistence document.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HdrConfigFile {
    /// Screenshot and recording/streaming color settings (`[capture]`).
    pub capture: CaptureHdrConfig,
    /// Global SDR/HDR defaults (`[defaults]`).
    pub defaults: HdrDefaultsConfig,
    /// Serial-first per-output calibration and default overrides (`[[outputs]]`).
    pub outputs: Vec<OutputHdrConfig>,
    /// Ordered per-window HDR override rules (`[[window_rules]]`).
    pub window_rules: Vec<WindowHdrRule>,
}

/// Provenance tier that produced a window's effective HDR profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HdrRuleSource {
    /// Inherited strictly from Tier 1 Output Default (global `[defaults]` + `[[outputs]]`).
    #[default]
    OutputDefault,
    /// Matched a persisted Tier 2 rule in `hdr.toml` (`[[window_rules]]`).
    SavedRule,
    /// Modified by a live Tier 3 in-memory session override.
    SessionOverride,
}

impl HdrRuleSource {
    /// Returns the canonical kebab-case wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OutputDefault => "output-default",
            Self::SavedRule => "saved-rule",
            Self::SessionOverride => "session-override",
        }
    }
}

/// Bitmask identifying which SDR/HDR fields are overridden above Tier 1 Output Default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverriddenFieldMask {
    /// Bitmask of overridden [`SdrPatchField`] entries (saved rule or session override).
    pub sdr_bits: u32,
    /// Bitmask of overridden [`HdrPatchField`] entries (saved rule or session override).
    pub hdr_bits: u32,
    /// Subset of [`Self::sdr_bits`] actively set by a live Tier 3 session override.
    pub session_sdr_bits: u32,
    /// Subset of [`Self::hdr_bits`] actively set by a live Tier 3 session override.
    pub session_hdr_bits: u32,
}

impl OverriddenFieldMask {
    /// Returns `true` when no SDR or HDR field is overridden.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.sdr_bits == 0 && self.hdr_bits == 0
    }

    /// Returns `true` when `field` is overridden by either a saved rule or session override.
    #[must_use]
    pub const fn is_sdr_overridden(self, field: SdrPatchField) -> bool {
        (self.sdr_bits & field.bit()) != 0
    }

    /// Returns `true` when `field` is overridden by either a saved rule or session override.
    #[must_use]
    pub const fn is_hdr_overridden(self, field: HdrPatchField) -> bool {
        (self.hdr_bits & field.bit()) != 0
    }

    /// Marks or clears `field` in [`Self::sdr_bits`] (and clears session bit when unsetting).
    pub const fn set_sdr_overridden(&mut self, field: SdrPatchField, overridden: bool) {
        if overridden {
            self.sdr_bits |= field.bit();
        } else {
            self.sdr_bits &= !field.bit();
            self.session_sdr_bits &= !field.bit();
        }
    }

    /// Marks or clears `field` in [`Self::hdr_bits`] (and clears session bit when unsetting).
    pub const fn set_hdr_overridden(&mut self, field: HdrPatchField, overridden: bool) {
        if overridden {
            self.hdr_bits |= field.bit();
        } else {
            self.hdr_bits &= !field.bit();
            self.session_hdr_bits &= !field.bit();
        }
    }
}

/// Target-dominance availability flags indicating which `save_window_hdr` scopes will actually
/// win resolution once `session_overrides[window_id]` is cleared.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SaveScopeAvailability {
    /// Whether saving an unscoped `app` rule (Tier 4 global) will win for this window.
    pub app_global: bool,
    /// Whether saving an output-scoped `app` rule (Tier 4 output) will win for this window.
    pub app_output: bool,
    /// Whether saving an unscoped `window` rule (Tier 6/3 global) will win for this window.
    pub window_global: bool,
    /// Whether saving an output-scoped `window` rule (Tier 6/3 output) will win for this window.
    pub window_output: bool,
}

/// Effective post-invariant display calibration derived from `OutputHdrConfig` and EDID metadata.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EffectiveOutputCalibration {
    /// Raw calibrated peak luminance before `output_max_nits_clamp` (cd/m²).
    pub peak_luminance_nits: f32,
    /// Effective peak luminance after clamping (`>= 100.0`, cd/m²).
    pub effective_peak_nits: f32,
    /// Sustained `MaxFALL` guaranteed `<= effective_peak_nits` (cd/m²).
    pub max_frame_avg_luminance_nits: f32,
    /// Panel black floor guaranteed `0.0 <= min <= effective_peak_nits - 1.0` (cd/m²).
    pub min_luminance_nits: f32,
    /// Global software master HDR dimmer scale (`0.25..=1.00`).
    pub global_hdr_luminance_scale: f32,
    /// Desktop chrome SDR diffuse white luminance (`80.0..=600.0`, cd/m²).
    pub desktop_sdr_white_nits: f32,
    /// Static `HDR_OUTPUT_METADATA` signaling policy.
    pub hdr_metadata_mode: HdrMetadataMode,
    /// Preferred connector `"max bpc"` bit depth.
    pub output_bpc: OutputBpc,
    /// Escape hatch forcing HDR capability when EDID lacks CTA-861 HDR blocks.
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

/// Complete resolved HDR profile for a `(window, rendering_output)` pair.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ResolvedWindowHdr {
    /// Effective SDR -> HDR mapping config (post-invariant: `itm_peak_nits >= sdr_white_nits`).
    pub sdr: SdrToHdrConfig,
    /// Effective native HDR content mapping config.
    pub hdr: HdrContentConfig,
    /// Highest provenance tier that contributed to this profile.
    pub source: HdrRuleSource,
    /// Winning persisted Tier 2 rule ID, when active or inherited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_rule_id: Option<String>,
    /// Winning persisted Tier 2 rule label, when active or inherited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_rule_label: Option<String>,
    /// Bitmask of overridden fields relative to Tier 1 Output Default.
    pub overridden_fields: OverriddenFieldMask,
    /// Whether live A/B before/after comparison bypass is currently active for this window.
    ///
    /// Sliders retain `sdr`/`hdr` values so the popover UI stays steady while holding `Space`;
    /// the compositor substitutes the output default when rendering bypassed frames.
    pub ab_compare_bypass: bool,
    /// Resolved effective target peak luminance (guaranteed `>= min_luminance_nits + 10.0`).
    pub effective_peak_nits: f32,
    /// Propagated live session-override generation across transient lineage chains.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_session_gen: Option<u64>,
}
