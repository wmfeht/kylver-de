//! Two-stage HDR `f32` sanitization: strict IPC validation and lenient disk load clamping.

use std::fmt;

use super::HdrConfigFile;
use super::patches::{CaptureHdrPatch, HdrContentPatch, OutputHdrPatch, SdrToHdrPatch};
use super::rules::WindowHdrRule;
use super::types::{
    CaptureHdrConfig, ClearableF32, DEFAULT_CUSTOM_GAMMA, DEFAULT_GAMUT_EXPANSION,
    DEFAULT_ITM_PEAK_NITS, DEFAULT_ITM_STRENGTH, DEFAULT_ROLLOFF_KNEE, DEFAULT_SDR_WHITE_NITS,
    HdrContentConfig, MAX_BLACK_LEVEL_OFFSET, MAX_CUSTOM_GAMMA, MAX_DESKTOP_SDR_WHITE_NITS,
    MAX_DISPLAY_MIN_NITS, MAX_EXPOSURE_EV, MAX_GLOBAL_HDR_SCALE, MAX_HDR_PEAK_NITS,
    MAX_MAX_FALL_NITS, MAX_MIDTONE_GAMMA, MAX_ROLLOFF_KNEE, MAX_SATURATION, MAX_SDR_CONTRAST,
    MAX_SDR_WHITE_NITS, MIN_BLACK_LEVEL_OFFSET, MIN_CUSTOM_GAMMA, MIN_DESKTOP_SDR_WHITE_NITS,
    MIN_DISPLAY_MIN_NITS, MIN_EXPOSURE_EV, MIN_GLOBAL_HDR_SCALE, MIN_HDR_PEAK_NITS,
    MIN_MAX_FALL_NITS, MIN_MIDTONE_GAMMA, MIN_ROLLOFF_KNEE, MIN_SATURATION, MIN_SDR_CONTRAST,
    MIN_SDR_WHITE_NITS, OutputHdrConfig, SdrEotfMode, SdrToHdrConfig,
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

/// Validates an [`SdrToHdrPatch`] received over IPC or CLI, rejecting non-finite or out-of-range
/// floats immediately.
///
/// # Errors
/// Returns a human-readable validation error string if any supplied float is `NaN`, `±Inf`, or
/// outside its allowed range.
pub fn validate_sdr_patch(patch: &SdrToHdrPatch) -> Result<(), String> {
    check_opt_f32(
        "sdr_white_nits",
        patch.sdr_white_nits,
        MIN_SDR_WHITE_NITS,
        MAX_SDR_WHITE_NITS,
    )?;
    if let Some(SdrEotfMode::Custom { gamma }) = patch.eotf {
        check_f32("eotf.gamma", gamma, MIN_CUSTOM_GAMMA, MAX_CUSTOM_GAMMA)?;
    }
    check_opt_f32(
        "black_level_offset",
        patch.black_level_offset,
        MIN_BLACK_LEVEL_OFFSET,
        MAX_BLACK_LEVEL_OFFSET,
    )?;
    check_opt_f32(
        "contrast",
        patch.contrast,
        MIN_SDR_CONTRAST,
        MAX_SDR_CONTRAST,
    )?;
    check_opt_f32(
        "saturation",
        patch.saturation,
        MIN_SATURATION,
        MAX_SATURATION,
    )?;
    check_opt_f32("gamut_expansion", patch.gamut_expansion, 0.0, 1.0)?;
    check_opt_f32(
        "itm_peak_nits",
        patch.itm_peak_nits,
        MIN_SDR_WHITE_NITS,
        MAX_HDR_PEAK_NITS,
    )?;
    check_opt_f32(
        "itm_knee",
        patch.itm_knee,
        MIN_ROLLOFF_KNEE,
        MAX_ROLLOFF_KNEE,
    )?;
    check_opt_f32("itm_strength", patch.itm_strength, 0.0, 1.0)?;
    Ok(())
}

/// Validates an [`HdrContentPatch`] received over IPC or CLI.
///
/// # Errors
/// Returns a human-readable validation error string if any supplied float is `NaN`, `±Inf`, or
/// outside its allowed range.
pub fn validate_hdr_patch(patch: &HdrContentPatch) -> Result<(), String> {
    check_opt_f32(
        "exposure_ev",
        patch.exposure_ev,
        MIN_EXPOSURE_EV,
        MAX_EXPOSURE_EV,
    )?;
    check_opt_clearable(
        "target_peak_nits",
        patch.target_peak_nits,
        MIN_HDR_PEAK_NITS,
        MAX_HDR_PEAK_NITS,
    )?;
    check_opt_f32(
        "rolloff_knee",
        patch.rolloff_knee,
        MIN_ROLLOFF_KNEE,
        MAX_ROLLOFF_KNEE,
    )?;
    check_opt_f32(
        "midtone_gamma",
        patch.midtone_gamma,
        MIN_MIDTONE_GAMMA,
        MAX_MIDTONE_GAMMA,
    )?;
    check_opt_f32(
        "black_level_offset",
        patch.black_level_offset,
        MIN_BLACK_LEVEL_OFFSET,
        MAX_BLACK_LEVEL_OFFSET,
    )?;
    check_opt_f32(
        "saturation",
        patch.saturation,
        MIN_SATURATION,
        MAX_SATURATION,
    )?;
    check_opt_clearable(
        "source_max_nits_override",
        patch.source_max_nits_override,
        MIN_HDR_PEAK_NITS,
        MAX_HDR_PEAK_NITS,
    )?;
    Ok(())
}

/// Validates an [`OutputHdrPatch`] received over IPC or CLI.
///
/// # Errors
/// Returns a human-readable validation error string if any supplied float or nested patch is
/// invalid.
pub fn validate_output_patch(patch: &OutputHdrPatch) -> Result<(), String> {
    check_opt_clearable(
        "peak_luminance_nits",
        patch.peak_luminance_nits,
        MIN_HDR_PEAK_NITS,
        MAX_HDR_PEAK_NITS,
    )?;
    check_opt_clearable(
        "max_frame_avg_luminance_nits",
        patch.max_frame_avg_luminance_nits,
        MIN_MAX_FALL_NITS,
        MAX_MAX_FALL_NITS,
    )?;
    check_opt_clearable(
        "min_luminance_nits",
        patch.min_luminance_nits,
        MIN_DISPLAY_MIN_NITS,
        MAX_DISPLAY_MIN_NITS,
    )?;
    check_opt_clearable(
        "output_max_nits_clamp",
        patch.output_max_nits_clamp,
        MIN_HDR_PEAK_NITS,
        MAX_HDR_PEAK_NITS,
    )?;
    check_opt_f32(
        "global_hdr_luminance_scale",
        patch.global_hdr_luminance_scale,
        MIN_GLOBAL_HDR_SCALE,
        MAX_GLOBAL_HDR_SCALE,
    )?;
    check_opt_f32(
        "desktop_sdr_white_nits",
        patch.desktop_sdr_white_nits,
        MIN_DESKTOP_SDR_WHITE_NITS,
        MAX_DESKTOP_SDR_WHITE_NITS,
    )?;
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
        let prefix = format!("window_rules[{idx}]");
        sanitize_sdr_patch(&mut rule.sdr, &format!("{prefix}.sdr"), &mut warnings);
        sanitize_hdr_patch(&mut rule.hdr, &format!("{prefix}.hdr"), &mut warnings);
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
    sanitize_f32(
        &mut cfg.sdr_white_nits,
        DEFAULT_SDR_WHITE_NITS,
        MIN_SDR_WHITE_NITS,
        MAX_SDR_WHITE_NITS,
        &format!("{prefix}.sdr_white_nits"),
        warnings,
    );
    if let SdrEotfMode::Custom { ref mut gamma } = cfg.eotf {
        sanitize_f32(
            gamma,
            DEFAULT_CUSTOM_GAMMA,
            MIN_CUSTOM_GAMMA,
            MAX_CUSTOM_GAMMA,
            &format!("{prefix}.eotf.gamma"),
            warnings,
        );
    }
    sanitize_f32(
        &mut cfg.black_level_offset,
        0.0,
        MIN_BLACK_LEVEL_OFFSET,
        MAX_BLACK_LEVEL_OFFSET,
        &format!("{prefix}.black_level_offset"),
        warnings,
    );
    sanitize_f32(
        &mut cfg.contrast,
        1.0,
        MIN_SDR_CONTRAST,
        MAX_SDR_CONTRAST,
        &format!("{prefix}.contrast"),
        warnings,
    );
    sanitize_f32(
        &mut cfg.saturation,
        1.0,
        MIN_SATURATION,
        MAX_SATURATION,
        &format!("{prefix}.saturation"),
        warnings,
    );
    sanitize_f32(
        &mut cfg.gamut_expansion,
        DEFAULT_GAMUT_EXPANSION,
        0.0,
        1.0,
        &format!("{prefix}.gamut_expansion"),
        warnings,
    );
    sanitize_f32(
        &mut cfg.itm_peak_nits,
        DEFAULT_ITM_PEAK_NITS,
        MIN_SDR_WHITE_NITS,
        MAX_HDR_PEAK_NITS,
        &format!("{prefix}.itm_peak_nits"),
        warnings,
    );
    sanitize_f32(
        &mut cfg.itm_knee,
        DEFAULT_ROLLOFF_KNEE,
        MIN_ROLLOFF_KNEE,
        MAX_ROLLOFF_KNEE,
        &format!("{prefix}.itm_knee"),
        warnings,
    );
    sanitize_f32(
        &mut cfg.itm_strength,
        DEFAULT_ITM_STRENGTH,
        0.0,
        1.0,
        &format!("{prefix}.itm_strength"),
        warnings,
    );
}

/// Leniently sanitizes a resolved [`HdrContentConfig`] in place.
pub fn sanitize_hdr_config(
    cfg: &mut HdrContentConfig,
    prefix: &str,
    warnings: &mut Vec<HdrSanitizeWarning>,
) {
    sanitize_f32(
        &mut cfg.exposure_ev,
        0.0,
        MIN_EXPOSURE_EV,
        MAX_EXPOSURE_EV,
        &format!("{prefix}.exposure_ev"),
        warnings,
    );
    sanitize_clearable(
        &mut cfg.target_peak_nits,
        MIN_HDR_PEAK_NITS,
        MAX_HDR_PEAK_NITS,
        &format!("{prefix}.target_peak_nits"),
        warnings,
    );
    sanitize_f32(
        &mut cfg.rolloff_knee,
        DEFAULT_ROLLOFF_KNEE,
        MIN_ROLLOFF_KNEE,
        MAX_ROLLOFF_KNEE,
        &format!("{prefix}.rolloff_knee"),
        warnings,
    );
    sanitize_f32(
        &mut cfg.midtone_gamma,
        1.0,
        MIN_MIDTONE_GAMMA,
        MAX_MIDTONE_GAMMA,
        &format!("{prefix}.midtone_gamma"),
        warnings,
    );
    sanitize_f32(
        &mut cfg.black_level_offset,
        0.0,
        MIN_BLACK_LEVEL_OFFSET,
        MAX_BLACK_LEVEL_OFFSET,
        &format!("{prefix}.black_level_offset"),
        warnings,
    );
    sanitize_f32(
        &mut cfg.saturation,
        1.0,
        MIN_SATURATION,
        MAX_SATURATION,
        &format!("{prefix}.saturation"),
        warnings,
    );
    sanitize_clearable(
        &mut cfg.source_max_nits_override,
        MIN_HDR_PEAK_NITS,
        MAX_HDR_PEAK_NITS,
        &format!("{prefix}.source_max_nits_override"),
        warnings,
    );
}

/// Leniently sanitizes an [`OutputHdrConfig`] in place.
pub fn sanitize_output_config(
    cfg: &mut OutputHdrConfig,
    prefix: &str,
    warnings: &mut Vec<HdrSanitizeWarning>,
) {
    sanitize_clearable(
        &mut cfg.peak_luminance_nits,
        MIN_HDR_PEAK_NITS,
        MAX_HDR_PEAK_NITS,
        &format!("{prefix}.peak_luminance_nits"),
        warnings,
    );
    sanitize_clearable(
        &mut cfg.max_frame_avg_luminance_nits,
        MIN_MAX_FALL_NITS,
        MAX_MAX_FALL_NITS,
        &format!("{prefix}.max_frame_avg_luminance_nits"),
        warnings,
    );
    sanitize_clearable(
        &mut cfg.min_luminance_nits,
        MIN_DISPLAY_MIN_NITS,
        MAX_DISPLAY_MIN_NITS,
        &format!("{prefix}.min_luminance_nits"),
        warnings,
    );
    sanitize_clearable(
        &mut cfg.output_max_nits_clamp,
        MIN_HDR_PEAK_NITS,
        MAX_HDR_PEAK_NITS,
        &format!("{prefix}.output_max_nits_clamp"),
        warnings,
    );
    sanitize_f32(
        &mut cfg.global_hdr_luminance_scale,
        1.0,
        MIN_GLOBAL_HDR_SCALE,
        MAX_GLOBAL_HDR_SCALE,
        &format!("{prefix}.global_hdr_luminance_scale"),
        warnings,
    );
    sanitize_f32(
        &mut cfg.desktop_sdr_white_nits,
        DEFAULT_SDR_WHITE_NITS,
        MIN_DESKTOP_SDR_WHITE_NITS,
        MAX_DESKTOP_SDR_WHITE_NITS,
        &format!("{prefix}.desktop_sdr_white_nits"),
        warnings,
    );
    sanitize_sdr_patch(
        &mut cfg.sdr_defaults,
        &format!("{prefix}.sdr_defaults"),
        warnings,
    );
    sanitize_hdr_patch(
        &mut cfg.hdr_defaults,
        &format!("{prefix}.hdr_defaults"),
        warnings,
    );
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
        MIN_DESKTOP_SDR_WHITE_NITS,
        MAX_DESKTOP_SDR_WHITE_NITS,
        &format!("{prefix}.sdr_tonemap_white_nits"),
        warnings,
    );
}

/// Leniently sanitizes an [`SdrToHdrPatch`] in place.
pub fn sanitize_sdr_patch(
    patch: &mut SdrToHdrPatch,
    prefix: &str,
    warnings: &mut Vec<HdrSanitizeWarning>,
) {
    sanitize_opt_f32(
        &mut patch.sdr_white_nits,
        DEFAULT_SDR_WHITE_NITS,
        MIN_SDR_WHITE_NITS,
        MAX_SDR_WHITE_NITS,
        &format!("{prefix}.sdr_white_nits"),
        warnings,
    );
    if let Some(SdrEotfMode::Custom { ref mut gamma }) = patch.eotf {
        sanitize_f32(
            gamma,
            DEFAULT_CUSTOM_GAMMA,
            MIN_CUSTOM_GAMMA,
            MAX_CUSTOM_GAMMA,
            &format!("{prefix}.eotf.gamma"),
            warnings,
        );
    }
    sanitize_opt_f32(
        &mut patch.black_level_offset,
        0.0,
        MIN_BLACK_LEVEL_OFFSET,
        MAX_BLACK_LEVEL_OFFSET,
        &format!("{prefix}.black_level_offset"),
        warnings,
    );
    sanitize_opt_f32(
        &mut patch.contrast,
        1.0,
        MIN_SDR_CONTRAST,
        MAX_SDR_CONTRAST,
        &format!("{prefix}.contrast"),
        warnings,
    );
    sanitize_opt_f32(
        &mut patch.saturation,
        1.0,
        MIN_SATURATION,
        MAX_SATURATION,
        &format!("{prefix}.saturation"),
        warnings,
    );
    sanitize_opt_f32(
        &mut patch.gamut_expansion,
        DEFAULT_GAMUT_EXPANSION,
        0.0,
        1.0,
        &format!("{prefix}.gamut_expansion"),
        warnings,
    );
    sanitize_opt_f32(
        &mut patch.itm_peak_nits,
        DEFAULT_ITM_PEAK_NITS,
        MIN_SDR_WHITE_NITS,
        MAX_HDR_PEAK_NITS,
        &format!("{prefix}.itm_peak_nits"),
        warnings,
    );
    sanitize_opt_f32(
        &mut patch.itm_knee,
        DEFAULT_ROLLOFF_KNEE,
        MIN_ROLLOFF_KNEE,
        MAX_ROLLOFF_KNEE,
        &format!("{prefix}.itm_knee"),
        warnings,
    );
    sanitize_opt_f32(
        &mut patch.itm_strength,
        DEFAULT_ITM_STRENGTH,
        0.0,
        1.0,
        &format!("{prefix}.itm_strength"),
        warnings,
    );
}

/// Leniently sanitizes an [`HdrContentPatch`] in place.
pub fn sanitize_hdr_patch(
    patch: &mut HdrContentPatch,
    prefix: &str,
    warnings: &mut Vec<HdrSanitizeWarning>,
) {
    sanitize_opt_f32(
        &mut patch.exposure_ev,
        0.0,
        MIN_EXPOSURE_EV,
        MAX_EXPOSURE_EV,
        &format!("{prefix}.exposure_ev"),
        warnings,
    );
    sanitize_opt_clearable(
        &mut patch.target_peak_nits,
        MIN_HDR_PEAK_NITS,
        MAX_HDR_PEAK_NITS,
        &format!("{prefix}.target_peak_nits"),
        warnings,
    );
    sanitize_opt_f32(
        &mut patch.rolloff_knee,
        DEFAULT_ROLLOFF_KNEE,
        MIN_ROLLOFF_KNEE,
        MAX_ROLLOFF_KNEE,
        &format!("{prefix}.rolloff_knee"),
        warnings,
    );
    sanitize_opt_f32(
        &mut patch.midtone_gamma,
        1.0,
        MIN_MIDTONE_GAMMA,
        MAX_MIDTONE_GAMMA,
        &format!("{prefix}.midtone_gamma"),
        warnings,
    );
    sanitize_opt_f32(
        &mut patch.black_level_offset,
        0.0,
        MIN_BLACK_LEVEL_OFFSET,
        MAX_BLACK_LEVEL_OFFSET,
        &format!("{prefix}.black_level_offset"),
        warnings,
    );
    sanitize_opt_f32(
        &mut patch.saturation,
        1.0,
        MIN_SATURATION,
        MAX_SATURATION,
        &format!("{prefix}.saturation"),
        warnings,
    );
    sanitize_opt_clearable(
        &mut patch.source_max_nits_override,
        MIN_HDR_PEAK_NITS,
        MAX_HDR_PEAK_NITS,
        &format!("{prefix}.source_max_nits_override"),
        warnings,
    );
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

fn sanitize_f32(
    slot: &mut f32,
    default: f32,
    min: f32,
    max: f32,
    field: &str,
    warnings: &mut Vec<HdrSanitizeWarning>,
) {
    if !slot.is_finite() {
        warnings.push(HdrSanitizeWarning {
            field: field.to_owned(),
            message: format!("non-finite value {} replaced with default {default}", *slot),
        });
        *slot = default;
    } else if *slot < min || *slot > max {
        let clamped = slot.clamp(min, max);
        warnings.push(HdrSanitizeWarning {
            field: field.to_owned(),
            message: format!("value {} clamped to {clamped} ({min}..={max})", *slot),
        });
        *slot = clamped;
    }
}

fn sanitize_opt_f32(
    slot: &mut Option<f32>,
    default: f32,
    min: f32,
    max: f32,
    field: &str,
    warnings: &mut Vec<HdrSanitizeWarning>,
) {
    if let Some(val) = slot {
        sanitize_f32(val, default, min, max, field, warnings);
    }
}

fn sanitize_clearable(
    slot: &mut ClearableF32,
    min: f32,
    max: f32,
    field: &str,
    warnings: &mut Vec<HdrSanitizeWarning>,
) {
    if let ClearableF32::Value(val) = *slot {
        if !val.is_finite() {
            warnings.push(HdrSanitizeWarning {
                field: field.to_owned(),
                message: format!("non-finite value {val} reset to \"auto\""),
            });
            *slot = ClearableF32::Auto;
        } else if val < min || val > max {
            let clamped = val.clamp(min, max);
            warnings.push(HdrSanitizeWarning {
                field: field.to_owned(),
                message: format!("value {val} clamped to {clamped} ({min}..={max})"),
            });
            *slot = ClearableF32::Value(clamped);
        }
    }
}

fn sanitize_opt_clearable(
    slot: &mut Option<ClearableF32>,
    min: f32,
    max: f32,
    field: &str,
    warnings: &mut Vec<HdrSanitizeWarning>,
) {
    if let Some(val) = slot {
        sanitize_clearable(val, min, max, field, warnings);
    }
}
