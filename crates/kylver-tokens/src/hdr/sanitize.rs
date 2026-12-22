// SPDX-License-Identifier: MIT

//! Two-stage HDR `f32` sanitization: strict IPC validation and lenient disk load clamping.

use std::fmt;

use super::HdrConfigFile;
use super::patches::{CaptureHdrPatch, HdrContentPatch, OutputHdrPatch, SdrToHdrPatch};
use super::rules::WindowHdrRule;
use super::types::{
    BT1886_MIN_SPAN_NITS, CaptureHdrConfig, ClearableF32, DEFAULT_CUSTOM_GAMMA,
    DEFAULT_GAMUT_EXPANSION, DEFAULT_ITM_PEAK_NITS, DEFAULT_ITM_STRENGTH, DEFAULT_ROLLOFF_KNEE,
    DEFAULT_SDR_WHITE_NITS, HdrContentConfig, MAX_BLACK_LEVEL_OFFSET, MAX_CALIBRATION_DE2000,
    MAX_CUSTOM_GAMMA, MAX_DESKTOP_SDR_WHITE_NITS, MAX_DISPLAY_MIN_NITS, MAX_EXPOSURE_EV,
    MAX_GLOBAL_HDR_SCALE, MAX_HDR_PEAK_NITS, MAX_MAX_FALL_NITS, MAX_MIDTONE_GAMMA,
    MAX_ROLLOFF_KNEE, MAX_SATURATION, MAX_SDR_CONTRAST, MAX_SDR_WHITE_NITS, MIN_BLACK_LEVEL_OFFSET,
    MIN_CALIBRATION_PEAK_NITS, MIN_CUSTOM_GAMMA, MIN_DESKTOP_SDR_WHITE_NITS, MIN_DISPLAY_MIN_NITS,
    MIN_EXPOSURE_EV, MIN_GLOBAL_HDR_SCALE, MIN_HDR_PEAK_NITS, MIN_MAX_FALL_NITS, MIN_MIDTONE_GAMMA,
    MIN_ROLLOFF_KNEE, MIN_SATURATION, MIN_SDR_CONTRAST, MIN_SDR_WHITE_NITS, OutputHdrConfig,
    SdrEotfMode, SdrToHdrConfig,
};

/// Warning emitted by lenient disk sanitization when `hdr.toml` contains non-finite or
/// out-of-range values. Callers with `tracing` (e.g. `kylver-compositor`) should log each entry
/// with `tracing::warn!`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HdrSanitizeWarning {
    /// Dotted field path inside `hdr.toml` (e.g. `"outputs[DP-1].global_hdr_luminance_scale"`).
    pub field: String,
    /// Human-readable description of the repair performed.
    pub message: String,
}

impl fmt::Display for HdrSanitizeWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.message)
    }
}

macro_rules! for_sdr_f32_fields {
    ($cb:ident, $($args:tt)*) => {
        $cb!($($args)*, sdr_white_nits, DEFAULT_SDR_WHITE_NITS, MIN_SDR_WHITE_NITS, MAX_SDR_WHITE_NITS);
        $cb!($($args)*, black_level_offset, 0.0, MIN_BLACK_LEVEL_OFFSET, MAX_BLACK_LEVEL_OFFSET);
        $cb!($($args)*, contrast, 1.0, MIN_SDR_CONTRAST, MAX_SDR_CONTRAST);
        $cb!($($args)*, saturation, 1.0, MIN_SATURATION, MAX_SATURATION);
        $cb!($($args)*, gamut_expansion, DEFAULT_GAMUT_EXPANSION, 0.0, 1.0);
        $cb!($($args)*, itm_peak_nits, DEFAULT_ITM_PEAK_NITS, MIN_SDR_WHITE_NITS, MAX_HDR_PEAK_NITS);
        $cb!($($args)*, itm_knee, DEFAULT_ROLLOFF_KNEE, MIN_ROLLOFF_KNEE, MAX_ROLLOFF_KNEE);
        $cb!($($args)*, itm_strength, DEFAULT_ITM_STRENGTH, 0.0, 1.0);
    };
}

macro_rules! for_hdr_f32_fields {
    ($cb:ident, $($args:tt)*) => {
        $cb!($($args)*, exposure_ev, 0.0, MIN_EXPOSURE_EV, MAX_EXPOSURE_EV);
        $cb!($($args)*, rolloff_knee, DEFAULT_ROLLOFF_KNEE, MIN_ROLLOFF_KNEE, MAX_ROLLOFF_KNEE);
        $cb!($($args)*, midtone_gamma, 1.0, MIN_MIDTONE_GAMMA, MAX_MIDTONE_GAMMA);
        $cb!($($args)*, black_level_offset, 0.0, MIN_BLACK_LEVEL_OFFSET, MAX_BLACK_LEVEL_OFFSET);
        $cb!($($args)*, saturation, 1.0, MIN_SATURATION, MAX_SATURATION);
    };
}

macro_rules! for_hdr_clearable_fields {
    ($cb:ident, $($args:tt)*) => {
        $cb!($($args)*, target_peak_nits, MIN_HDR_PEAK_NITS, MAX_HDR_PEAK_NITS);
        $cb!($($args)*, source_max_nits_override, MIN_HDR_PEAK_NITS, MAX_HDR_PEAK_NITS);
    };
}

macro_rules! for_output_clearable_fields {
    ($cb:ident, $($args:tt)*) => {
        $cb!($($args)*, peak_luminance_nits, MIN_HDR_PEAK_NITS, MAX_HDR_PEAK_NITS);
        $cb!($($args)*, max_frame_avg_luminance_nits, MIN_MAX_FALL_NITS, MAX_MAX_FALL_NITS);
        $cb!($($args)*, min_luminance_nits, MIN_DISPLAY_MIN_NITS, MAX_DISPLAY_MIN_NITS);
        $cb!($($args)*, output_max_nits_clamp, MIN_HDR_PEAK_NITS, MAX_HDR_PEAK_NITS);
        $cb!($($args)*, calibration_peak_nits, MIN_CALIBRATION_PEAK_NITS, MAX_HDR_PEAK_NITS);
        $cb!($($args)*, calibration_min_nits, MIN_DISPLAY_MIN_NITS, MAX_DISPLAY_MIN_NITS);
        $cb!($($args)*, calibration_avg_de2000, 0.0, MAX_CALIBRATION_DE2000);
        $cb!($($args)*, calibration_max_de2000, 0.0, MAX_CALIBRATION_DE2000);
    };
}

macro_rules! for_output_string_fields {
    ($cb:ident, $($args:tt)*) => {
        $cb!($($args)*, calibration_profile);
        $cb!($($args)*, calibration_sdr_profile);
        $cb!($($args)*, calibration_ccss);
        $cb!($($args)*, calibration_updated_at);
    };
}

macro_rules! for_output_f32_fields {
    ($cb:ident, $($args:tt)*) => {
        $cb!($($args)*, global_hdr_luminance_scale, 1.0, MIN_GLOBAL_HDR_SCALE, MAX_GLOBAL_HDR_SCALE);
        $cb!($($args)*, desktop_sdr_white_nits, DEFAULT_SDR_WHITE_NITS, MIN_DESKTOP_SDR_WHITE_NITS, MAX_DESKTOP_SDR_WHITE_NITS);
    };
}

macro_rules! check_opt_f32_step {
    ($patch:expr, $field:ident, $_default:expr, $min:expr, $max:expr) => {
        check_opt_f32(stringify!($field), $patch.$field, $min, $max)?;
    };
}

macro_rules! check_opt_clearable_step {
    ($patch:expr, $field:ident, $min:expr, $max:expr) => {
        check_opt_clearable(stringify!($field), $patch.$field, $min, $max)?;
    };
}

macro_rules! sanitize_f32_step {
    ($cfg:expr, $prefix:expr, $warnings:expr, $field:ident, $default:expr, $min:expr, $max:expr) => {
        sanitize_f32(
            &mut $cfg.$field,
            FloatBounds {
                default: $default,
                min: $min,
                max: $max,
            },
            FieldPath {
                prefix: $prefix,
                name: stringify!($field),
            },
            $warnings,
        );
    };
}

macro_rules! sanitize_opt_f32_step {
    ($patch:expr, $prefix:expr, $warnings:expr, $field:ident, $default:expr, $min:expr, $max:expr) => {
        sanitize_opt_f32(
            &mut $patch.$field,
            FloatBounds {
                default: $default,
                min: $min,
                max: $max,
            },
            FieldPath {
                prefix: $prefix,
                name: stringify!($field),
            },
            $warnings,
        );
    };
}

macro_rules! sanitize_clearable_step {
    ($cfg:expr, $prefix:expr, $warnings:expr, $field:ident, $min:expr, $max:expr) => {
        sanitize_clearable(
            &mut $cfg.$field,
            ($min, $max),
            FieldPath {
                prefix: $prefix,
                name: stringify!($field),
            },
            $warnings,
        );
    };
}

macro_rules! sanitize_opt_clearable_step {
    ($patch:expr, $prefix:expr, $warnings:expr, $field:ident, $min:expr, $max:expr) => {
        sanitize_opt_clearable(
            &mut $patch.$field,
            ($min, $max),
            FieldPath {
                prefix: $prefix,
                name: stringify!($field),
            },
            $warnings,
        );
    };
}

/// Validates an [`SdrToHdrPatch`] received over IPC or CLI, rejecting non-finite or out-of-range
/// floats immediately.
///
/// # Errors
/// Returns a human-readable validation error string if any supplied float is `NaN`, `±Inf`, or
/// outside its allowed range.
pub fn validate_sdr_patch(patch: &SdrToHdrPatch) -> Result<(), String> {
    if let Some(eotf) = patch.eotf {
        validate_sdr_eotf(eotf)?;
    }
    for_sdr_f32_fields!(check_opt_f32_step, patch);
    Ok(())
}

fn validate_sdr_eotf(eotf: SdrEotfMode) -> Result<(), String> {
    match eotf {
        SdrEotfMode::Custom { gamma } => {
            check_f32("eotf.gamma", gamma, MIN_CUSTOM_GAMMA, MAX_CUSTOM_GAMMA)
        }
        SdrEotfMode::Bt1886 { min_lum, max_lum } => {
            check_f32(
                "eotf.min_lum",
                min_lum,
                MIN_DISPLAY_MIN_NITS,
                MAX_DISPLAY_MIN_NITS,
            )?;
            check_f32(
                "eotf.max_lum",
                max_lum,
                BT1886_MIN_SPAN_NITS,
                MAX_HDR_PEAK_NITS,
            )?;
            if max_lum <= min_lum + BT1886_MIN_SPAN_NITS {
                return Err(format!(
                    "`eotf.max_lum` ({max_lum}) must exceed `eotf.min_lum` ({min_lum}) + {BT1886_MIN_SPAN_NITS}"
                ));
            }
            Ok(())
        }
        SdrEotfMode::SrgbPiecewise | SdrEotfMode::Gamma22 | SdrEotfMode::Gamma24 => Ok(()),
    }
}

/// Validates an [`HdrContentPatch`] received over IPC or CLI.
///
/// # Errors
/// Returns a human-readable validation error string if any supplied float is `NaN`, `±Inf`, or
/// outside its allowed range.
pub fn validate_hdr_patch(patch: &HdrContentPatch) -> Result<(), String> {
    for_hdr_f32_fields!(check_opt_f32_step, patch);
    for_hdr_clearable_fields!(check_opt_clearable_step, patch);
    Ok(())
}

/// Validates an [`OutputHdrPatch`] received over IPC or CLI.
///
/// # Errors
/// Returns a human-readable validation error string if any supplied float or nested patch is
/// invalid.
pub fn validate_output_patch(patch: &OutputHdrPatch) -> Result<(), String> {
    for_output_clearable_fields!(check_opt_clearable_step, patch);
    for_output_f32_fields!(check_opt_f32_step, patch);
    macro_rules! check_opt_str_step {
        ($p:expr, $field:ident) => {
            check_opt_non_empty(stringify!($field), $p.$field.as_deref())?;
        };
    }
    for_output_string_fields!(check_opt_str_step, patch);
    if let Some(ref sdr) = patch.sdr_defaults {
        validate_sdr_patch(sdr)?;
    }
    if let Some(ref hdr) = patch.hdr_defaults {
        validate_hdr_patch(hdr)?;
    }
    Ok(())
}

/// Validates a [`CaptureHdrPatch`] received over IPC or CLI.
///
/// # Errors
/// Returns a human-readable validation error string if `sdr_tonemap_white_nits` is non-finite or
/// outside `80.0..=600.0`.
pub fn validate_capture_patch(patch: &CaptureHdrPatch) -> Result<(), String> {
    check_opt_clearable(
        "sdr_tonemap_white_nits",
        patch.sdr_tonemap_white_nits,
        MIN_DESKTOP_SDR_WHITE_NITS,
        MAX_DESKTOP_SDR_WHITE_NITS,
    )
}

/// Validates a [`WindowHdrRule`] received over IPC or CLI.
///
/// # Errors
/// Returns a human-readable error if `id` is empty, both `app_id` and `title` patterns are
/// empty/whitespace, or any patch float is invalid.
pub fn validate_window_rule(rule: &WindowHdrRule) -> Result<(), String> {
    if rule.id.trim().is_empty() {
        return Err("rule `id` must not be empty".to_owned());
    }
    let app_empty = rule.matcher.app_id.as_str().trim().is_empty();
    let title_empty = rule
        .matcher
        .title
        .as_ref()
        .is_none_or(|t| t.as_str().trim().is_empty());
    if app_empty && title_empty {
        return Err("rule matcher must specify a non-empty `app_id` or `title`".to_owned());
    }
    validate_sdr_patch(&rule.sdr)?;
    validate_hdr_patch(&rule.hdr)?;
    Ok(())
}

/// Leniently sanitizes an entire [`HdrConfigFile`] loaded from disk, replacing non-finite values
/// with safe defaults, clamping out-of-range values, and returning warnings describing repairs.
pub fn sanitize_config_file(cfg: &mut HdrConfigFile) -> Vec<HdrSanitizeWarning> {
    let mut warnings = Vec::new();
    sanitize_capture_config(&mut cfg.capture, "capture", &mut warnings);
    sanitize_sdr_config(&mut cfg.defaults.sdr, "defaults.sdr", &mut warnings);
    sanitize_hdr_config(&mut cfg.defaults.hdr, "defaults.hdr", &mut warnings);
    for (idx, output) in cfg.outputs.iter_mut().enumerate() {
        let prefix = if output.name.trim().is_empty() {
            format!("outputs[{idx}]")
        } else {
            format!("outputs[{}]", output.name)
        };
        sanitize_output_config(output, &prefix, &mut warnings);
    }
    for (idx, rule) in cfg.window_rules.iter_mut().enumerate() {
        let sdr_prefix = format!("window_rules[{idx}].sdr");
        let hdr_prefix = format!("window_rules[{idx}].hdr");
        sanitize_sdr_patch(&mut rule.sdr, &sdr_prefix, &mut warnings);
        sanitize_hdr_patch(&mut rule.hdr, &hdr_prefix, &mut warnings);
        // Tombstones are strictly in-memory Tier 3 state and never belong on disk.
        rule.sdr.clear_fields.clear();
        rule.hdr.clear_fields.clear();
    }
    warnings
}

/// Leniently sanitizes a resolved [`SdrToHdrConfig`] in place.
pub fn sanitize_sdr_config(
    cfg: &mut SdrToHdrConfig,
    prefix: &str,
    warnings: &mut Vec<HdrSanitizeWarning>,
) {
    sanitize_sdr_eotf(&mut cfg.eotf, prefix, warnings);
    for_sdr_f32_fields!(sanitize_f32_step, cfg, prefix, warnings);
}

/// Leniently sanitizes a resolved [`HdrContentConfig`] in place.
pub fn sanitize_hdr_config(
    cfg: &mut HdrContentConfig,
    prefix: &str,
    warnings: &mut Vec<HdrSanitizeWarning>,
) {
    for_hdr_f32_fields!(sanitize_f32_step, cfg, prefix, warnings);
    for_hdr_clearable_fields!(sanitize_clearable_step, cfg, prefix, warnings);
}

/// Leniently sanitizes an [`OutputHdrConfig`] in place.
pub fn sanitize_output_config(
    cfg: &mut OutputHdrConfig,
    prefix: &str,
    warnings: &mut Vec<HdrSanitizeWarning>,
) {
    for_output_clearable_fields!(sanitize_clearable_step, cfg, prefix, warnings);
    for_output_f32_fields!(sanitize_f32_step, cfg, prefix, warnings);
    macro_rules! sanitize_opt_str_step {
        ($c:expr, $p:expr, $w:expr, $field:ident) => {
            sanitize_opt_string(&mut $c.$field, $p, stringify!($field), $w);
        };
    }
    for_output_string_fields!(sanitize_opt_str_step, cfg, prefix, warnings);
    let sdr_prefix = format!("{prefix}.sdr_defaults");
    let hdr_prefix = format!("{prefix}.hdr_defaults");
    sanitize_sdr_patch(&mut cfg.sdr_defaults, &sdr_prefix, warnings);
    sanitize_hdr_patch(&mut cfg.hdr_defaults, &hdr_prefix, warnings);
    cfg.sdr_defaults.clear_fields.clear();
    cfg.hdr_defaults.clear_fields.clear();
}

/// Leniently sanitizes a [`CaptureHdrConfig`] in place.
pub fn sanitize_capture_config(
    cfg: &mut CaptureHdrConfig,
    prefix: &str,
    warnings: &mut Vec<HdrSanitizeWarning>,
) {
    sanitize_clearable(
        &mut cfg.sdr_tonemap_white_nits,
        (MIN_DESKTOP_SDR_WHITE_NITS, MAX_DESKTOP_SDR_WHITE_NITS),
        FieldPath {
            prefix,
            name: "sdr_tonemap_white_nits",
        },
        warnings,
    );
}

/// Leniently sanitizes an [`SdrToHdrPatch`] in place.
pub fn sanitize_sdr_patch(
    patch: &mut SdrToHdrPatch,
    prefix: &str,
    warnings: &mut Vec<HdrSanitizeWarning>,
) {
    if let Some(ref mut eotf) = patch.eotf {
        sanitize_sdr_eotf(eotf, prefix, warnings);
    }
    for_sdr_f32_fields!(sanitize_opt_f32_step, patch, prefix, warnings);
}

fn sanitize_sdr_eotf(eotf: &mut SdrEotfMode, prefix: &str, warnings: &mut Vec<HdrSanitizeWarning>) {
    if let SdrEotfMode::Bt1886 { min_lum, max_lum } = *eotf {
        sanitize_bt1886(eotf, (min_lum, max_lum), prefix, warnings);
        return;
    }
    if let SdrEotfMode::Custom { ref mut gamma } = *eotf {
        sanitize_f32(
            gamma,
            FloatBounds {
                default: DEFAULT_CUSTOM_GAMMA,
                min: MIN_CUSTOM_GAMMA,
                max: MAX_CUSTOM_GAMMA,
            },
            FieldPath {
                prefix,
                name: "eotf.gamma",
            },
            warnings,
        );
    }
}

fn sanitize_bt1886(
    eotf: &mut SdrEotfMode,
    bounds: (f32, f32),
    prefix: &str,
    warnings: &mut Vec<HdrSanitizeWarning>,
) {
    let (raw_min, raw_max) = bounds;
    if !raw_min.is_finite() || !raw_max.is_finite() {
        warnings.push(HdrSanitizeWarning {
            field: format!("{prefix}.eotf"),
            message: format!(
                "non-finite BT.1886 luminance ({raw_min}, {raw_max}) replaced with gamma24"
            ),
        });
        *eotf = SdrEotfMode::Gamma24;
        return;
    }
    let min_lum = clamp_warn(
        raw_min,
        (MIN_DISPLAY_MIN_NITS, MAX_DISPLAY_MIN_NITS),
        FieldPath {
            prefix,
            name: "eotf.min_lum",
        },
        warnings,
    );
    let max_lum = clamp_warn(
        raw_max,
        (0.0, MAX_HDR_PEAK_NITS),
        FieldPath {
            prefix,
            name: "eotf.max_lum",
        },
        warnings,
    );
    if max_lum <= min_lum + BT1886_MIN_SPAN_NITS {
        warnings.push(HdrSanitizeWarning {
            field: format!("{prefix}.eotf"),
            message: format!(
                "BT.1886 max_lum ({max_lum}) <= min_lum ({min_lum}) + {BT1886_MIN_SPAN_NITS}; falling back to gamma24"
            ),
        });
        *eotf = SdrEotfMode::Gamma24;
    } else {
        *eotf = SdrEotfMode::Bt1886 { min_lum, max_lum };
    }
}

fn clamp_warn(
    val: f32,
    range: (f32, f32),
    path: FieldPath<'_>,
    warnings: &mut Vec<HdrSanitizeWarning>,
) -> f32 {
    let (min, max) = range;
    if val < min || val > max {
        let clamped = val.clamp(min, max);
        warnings.push(HdrSanitizeWarning {
            field: format!("{}.{}", path.prefix, path.name),
            message: format!("value {val} clamped to {clamped} ({min}..={max})"),
        });
        clamped
    } else {
        val
    }
}

/// Leniently sanitizes an [`HdrContentPatch`] in place.
pub fn sanitize_hdr_patch(
    patch: &mut HdrContentPatch,
    prefix: &str,
    warnings: &mut Vec<HdrSanitizeWarning>,
) {
    for_hdr_f32_fields!(sanitize_opt_f32_step, patch, prefix, warnings);
    for_hdr_clearable_fields!(sanitize_opt_clearable_step, patch, prefix, warnings);
}

fn check_f32(field: &str, value: f32, min: f32, max: f32) -> Result<(), String> {
    if !value.is_finite() {
        return Err(format!("`{field}` must be a finite number, got {value}"));
    }
    if !(min..=max).contains(&value) {
        return Err(format!("`{field}` must be in {min}..={max}, got {value}"));
    }
    Ok(())
}

fn check_opt_f32(field: &str, value: Option<f32>, min: f32, max: f32) -> Result<(), String> {
    match value {
        Some(v) => check_f32(field, v, min, max),
        None => Ok(()),
    }
}

fn check_opt_clearable(
    field: &str,
    value: Option<ClearableF32>,
    min: f32,
    max: f32,
) -> Result<(), String> {
    match value {
        Some(ClearableF32::Value(v)) => check_f32(field, v, min, max),
        Some(ClearableF32::Auto) | None => Ok(()),
    }
}

fn check_opt_non_empty(field: &str, value: Option<&str>) -> Result<(), String> {
    if let Some(s) = value
        && s.trim().is_empty()
    {
        return Err(format!("`{field}` must not be empty"));
    }
    Ok(())
}

fn sanitize_opt_string(
    slot: &mut Option<String>,
    prefix: &str,
    name: &str,
    warnings: &mut Vec<HdrSanitizeWarning>,
) {
    let Some(val) = slot.as_deref() else {
        return;
    };
    let trimmed = val.trim();
    if trimmed.is_empty() {
        warnings.push(HdrSanitizeWarning {
            field: format!("{prefix}.{name}"),
            message: "empty value cleared".to_owned(),
        });
        *slot = None;
    } else if trimmed.len() != val.len() {
        *slot = Some(trimmed.to_owned());
    }
}

#[derive(Clone, Copy)]
struct FloatBounds {
    default: f32,
    min: f32,
    max: f32,
}

#[derive(Clone, Copy)]
struct FieldPath<'a> {
    prefix: &'a str,
    name: &'a str,
}

fn sanitize_f32(
    slot: &mut f32,
    bounds: FloatBounds,
    path: FieldPath<'_>,
    warnings: &mut Vec<HdrSanitizeWarning>,
) {
    if !slot.is_finite() {
        warnings.push(HdrSanitizeWarning {
            field: format!("{}.{}", path.prefix, path.name),
            message: format!(
                "non-finite value {} replaced with default {}",
                *slot, bounds.default
            ),
        });
        *slot = bounds.default;
    } else {
        *slot = clamp_warn(*slot, (bounds.min, bounds.max), path, warnings);
    }
}

fn sanitize_opt_f32(
    slot: &mut Option<f32>,
    bounds: FloatBounds,
    path: FieldPath<'_>,
    warnings: &mut Vec<HdrSanitizeWarning>,
) {
    if let Some(val) = slot {
        sanitize_f32(val, bounds, path, warnings);
    }
}

fn sanitize_clearable(
    slot: &mut ClearableF32,
    range: (f32, f32),
    path: FieldPath<'_>,
    warnings: &mut Vec<HdrSanitizeWarning>,
) {
    let (min, max) = range;
    if let ClearableF32::Value(val) = *slot {
        if !val.is_finite() {
            warnings.push(HdrSanitizeWarning {
                field: format!("{}.{}", path.prefix, path.name),
                message: format!("non-finite value {val} reset to \"auto\""),
            });
            *slot = ClearableF32::Auto;
        } else {
            let clamped = clamp_warn(val, (min, max), path, warnings);
            *slot = ClearableF32::Value(clamped);
        }
    }
}

fn sanitize_opt_clearable(
    slot: &mut Option<ClearableF32>,
    range: (f32, f32),
    path: FieldPath<'_>,
    warnings: &mut Vec<HdrSanitizeWarning>,
) {
    if let Some(val) = slot {
        sanitize_clearable(val, range, path, warnings);
    }
}
