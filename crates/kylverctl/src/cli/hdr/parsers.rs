// SPDX-License-Identifier: MIT

use std::fs;
use std::ops::RangeInclusive;
use std::path::Path;

use kylver_tokens::hdr::{
    ClearableF32, HdrPatchField, MAX_BLACK_LEVEL_OFFSET, MAX_CUSTOM_GAMMA,
    MAX_DESKTOP_SDR_WHITE_NITS, MAX_DISPLAY_MIN_NITS, MAX_EXPOSURE_EV, MAX_GLOBAL_HDR_SCALE,
    MAX_HDR_PEAK_NITS, MAX_MAX_FALL_NITS, MAX_MIDTONE_GAMMA, MAX_ROLLOFF_KNEE, MAX_SATURATION,
    MAX_SDR_CONTRAST, MAX_SDR_WHITE_NITS, MIN_BLACK_LEVEL_OFFSET, MIN_CUSTOM_GAMMA,
    MIN_DESKTOP_SDR_WHITE_NITS, MIN_DISPLAY_MIN_NITS, MIN_EXPOSURE_EV, MIN_GLOBAL_HDR_SCALE,
    MIN_HDR_PEAK_NITS, MIN_MAX_FALL_NITS, MIN_MIDTONE_GAMMA, MIN_ROLLOFF_KNEE, MIN_SATURATION,
    MIN_SDR_CONTRAST, MIN_SDR_WHITE_NITS, OutputBpc, OutputPatchField, SdrEotfMode, SdrPatchField,
    WindowHdrRule, validate_window_rule,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputClearTarget {
    Output(OutputPatchField),
    SdrDefault(SdrPatchField),
    HdrDefault(HdrPatchField),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowClearTarget {
    Sdr(SdrPatchField),
    Hdr(HdrPatchField),
}

fn parse_bounded_f32(raw: &str, name: &str, range: RangeInclusive<f32>) -> Result<f32, String> {
    let (min, max) = (*range.start(), *range.end());
    let value: f32 = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid {name} `{raw}` (expected number in {min}..={max})"))?;
    if !value.is_finite() || !range.contains(&value) {
        return Err(format!(
            "{name} must be a finite number in {min}..={max}, got `{raw}`"
        ));
    }
    Ok(value)
}

fn parse_clearable(
    raw: &str,
    name: &str,
    range: RangeInclusive<f32>,
    allow_off: bool,
) -> Result<ClearableF32, String> {
    let lower = raw.trim().to_ascii_lowercase();
    if is_clearable_auto(&lower, allow_off) {
        return Ok(ClearableF32::Auto);
    }
    parse_bounded_f32(raw, name, range).map(ClearableF32::Value)
}

fn is_clearable_auto(lower: &str, allow_off: bool) -> bool {
    lower == "auto" || (allow_off && lower == "off")
}

pub(super) fn parse_sdr_white(raw: &str) -> Result<f32, String> {
    parse_bounded_f32(raw, "sdr-white", MIN_SDR_WHITE_NITS..=MAX_SDR_WHITE_NITS)
}

pub(super) fn parse_sdr_black_level(raw: &str) -> Result<f32, String> {
    parse_bounded_f32(
        raw,
        "sdr-black-level",
        MIN_BLACK_LEVEL_OFFSET..=MAX_BLACK_LEVEL_OFFSET,
    )
}

pub(super) fn parse_sdr_contrast(raw: &str) -> Result<f32, String> {
    parse_bounded_f32(raw, "sdr-contrast", MIN_SDR_CONTRAST..=MAX_SDR_CONTRAST)
}

pub(super) fn parse_sdr_saturation(raw: &str) -> Result<f32, String> {
    parse_bounded_f32(raw, "sdr-saturation", MIN_SATURATION..=MAX_SATURATION)
}

pub(super) fn parse_unit_factor(raw: &str) -> Result<f32, String> {
    parse_bounded_f32(raw, "factor", 0.0..=1.0)
}

pub(super) fn parse_itm_peak(raw: &str) -> Result<f32, String> {
    parse_bounded_f32(raw, "itm-peak", MIN_SDR_WHITE_NITS..=MAX_HDR_PEAK_NITS)
}

pub(super) fn parse_knee(raw: &str) -> Result<f32, String> {
    parse_bounded_f32(raw, "knee", MIN_ROLLOFF_KNEE..=MAX_ROLLOFF_KNEE)
}

pub(super) fn parse_exposure_ev(raw: &str) -> Result<f32, String> {
    parse_bounded_f32(raw, "exposure-ev", MIN_EXPOSURE_EV..=MAX_EXPOSURE_EV)
}

pub(super) fn parse_midtone_gamma(raw: &str) -> Result<f32, String> {
    parse_bounded_f32(raw, "midtone-gamma", MIN_MIDTONE_GAMMA..=MAX_MIDTONE_GAMMA)
}

pub(super) fn parse_hdr_black_level(raw: &str) -> Result<f32, String> {
    parse_bounded_f32(
        raw,
        "hdr-black-level",
        MIN_BLACK_LEVEL_OFFSET..=MAX_BLACK_LEVEL_OFFSET,
    )
}

pub(super) fn parse_hdr_saturation(raw: &str) -> Result<f32, String> {
    parse_bounded_f32(raw, "hdr-saturation", MIN_SATURATION..=MAX_SATURATION)
}

pub(super) fn parse_brightness_scale(raw: &str) -> Result<f32, String> {
    parse_bounded_f32(
        raw,
        "brightness-scale",
        MIN_GLOBAL_HDR_SCALE..=MAX_GLOBAL_HDR_SCALE,
    )
}

pub(super) fn parse_desktop_white_nits(raw: &str) -> Result<f32, String> {
    parse_bounded_f32(
        raw,
        "desktop-white-nits",
        MIN_DESKTOP_SDR_WHITE_NITS..=MAX_DESKTOP_SDR_WHITE_NITS,
    )
}

pub(super) fn parse_hdr_peak_or_auto(raw: &str) -> Result<ClearableF32, String> {
    parse_clearable(
        raw,
        "peak-nits",
        MIN_HDR_PEAK_NITS..=MAX_HDR_PEAK_NITS,
        false,
    )
}

pub(super) fn parse_peak_cap(raw: &str) -> Result<ClearableF32, String> {
    parse_clearable(raw, "peak-cap", MIN_HDR_PEAK_NITS..=MAX_HDR_PEAK_NITS, true)
}

pub(super) fn parse_max_fall_or_auto(raw: &str) -> Result<ClearableF32, String> {
    parse_clearable(
        raw,
        "max-fall",
        MIN_MAX_FALL_NITS..=MAX_MAX_FALL_NITS,
        false,
    )
}

pub(super) fn parse_min_nits_or_auto(raw: &str) -> Result<ClearableF32, String> {
    parse_clearable(
        raw,
        "min-nits",
        MIN_DISPLAY_MIN_NITS..=MAX_DISPLAY_MIN_NITS,
        false,
    )
}

pub(super) fn parse_desktop_white_or_auto(raw: &str) -> Result<ClearableF32, String> {
    parse_clearable(
        raw,
        "sdr-tonemap-white",
        MIN_DESKTOP_SDR_WHITE_NITS..=MAX_DESKTOP_SDR_WHITE_NITS,
        false,
    )
}

pub(super) fn parse_output_bpc(raw: &str) -> Result<OutputBpc, String> {
    raw.parse()
}

pub(super) fn parse_eotf(raw: &str) -> Result<SdrEotfMode, String> {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "srgb" | "srgb-piecewise" => Ok(SdrEotfMode::SrgbPiecewise),
        "gamma22" | "gamma-2.2" | "gamma2.2" => Ok(SdrEotfMode::Gamma22),
        "gamma24" | "gamma-2.4" | "gamma2.4" => Ok(SdrEotfMode::Gamma24),
        _ => {
            if let Some(g) = lower.strip_prefix("custom:") {
                let gamma =
                    parse_bounded_f32(g, "eotf custom gamma", MIN_CUSTOM_GAMMA..=MAX_CUSTOM_GAMMA)?;
                Ok(SdrEotfMode::Custom { gamma })
            } else {
                Err(format!(
                    "invalid eotf `{raw}` (expected `srgb`, `gamma22`, `gamma24`, or `custom:<1.8..=2.8>`)"
                ))
            }
        }
    }
}

pub(super) fn parse_window_rule_json(raw: &str) -> Result<WindowHdrRule, String> {
    let rule: WindowHdrRule =
        serde_json::from_str(raw).map_err(|err| format!("invalid window rule JSON: {err}"))?;
    validate_window_rule(&rule)?;
    Ok(rule)
}

pub(super) fn parse_window_rule_file(raw: &str) -> Result<WindowHdrRule, String> {
    let path = Path::new(raw.trim());
    if raw.trim().is_empty() {
        return Err("rule file path must not be empty".to_owned());
    }
    let text = fs::read_to_string(path)
        .map_err(|err| format!("failed to read rule file `{}`: {err}", path.display()))?;
    parse_window_rule_json(&text)
}

fn normalize_field_name(raw: &str) -> String {
    raw.trim().to_ascii_lowercase().replace('_', "-")
}

fn parse_sdr_patch_field(key: &str) -> Option<SdrPatchField> {
    match key {
        "sdr-white-nits" | "sdr-white" | "sdr.sdr-white-nits" | "sdr.sdr-white" => {
            Some(SdrPatchField::SdrWhiteNits)
        }
        "eotf" | "sdr-eotf" | "sdr.eotf" => Some(SdrPatchField::Eotf),
        "sdr-black-level"
        | "sdr-black-level-offset"
        | "sdr.black-level-offset"
        | "sdr.black-level" => Some(SdrPatchField::BlackLevelOffset),
        "sdr-contrast" | "sdr.contrast" => Some(SdrPatchField::Contrast),
        "sdr-saturation" | "sdr.saturation" => Some(SdrPatchField::Saturation),
        "gamut-mapping" | "gamut" | "sdr.gamut-mapping" => Some(SdrPatchField::GamutMapping),
        "gamut-expansion" | "sdr.gamut-expansion" => Some(SdrPatchField::GamutExpansion),
        "inverse-tone-map" | "itm" | "sdr.inverse-tone-map" => Some(SdrPatchField::InverseToneMap),
        "itm-peak-nits" | "itm-peak" | "sdr.itm-peak-nits" => Some(SdrPatchField::ItmPeakNits),
        "itm-knee" | "sdr.itm-knee" => Some(SdrPatchField::ItmKnee),
        "itm-strength" | "sdr.itm-strength" => Some(SdrPatchField::ItmStrength),
        _ => None,
    }
}

fn parse_hdr_patch_field(key: &str) -> Option<HdrPatchField> {
    match key {
        "exposure-ev" | "hdr.exposure-ev" => Some(HdrPatchField::ExposureEv),
        "target-peak-nits" | "target-peak" | "hdr.target-peak-nits" => {
            Some(HdrPatchField::TargetPeakNits)
        }
        "tone-map" | "hdr.tone-map" => Some(HdrPatchField::ToneMap),
        "rolloff-knee" | "hdr.rolloff-knee" => Some(HdrPatchField::RolloffKnee),
        "midtone-gamma" | "hdr.midtone-gamma" => Some(HdrPatchField::MidtoneGamma),
        "hdr-black-level"
        | "hdr-black-level-offset"
        | "hdr.black-level-offset"
        | "hdr.black-level" => Some(HdrPatchField::BlackLevelOffset),
        "hdr-saturation" | "hdr.saturation" => Some(HdrPatchField::Saturation),
        "source-max-nits-override" | "source-max-nits" | "hdr.source-max-nits-override" => {
            Some(HdrPatchField::SourceMaxNitsOverride)
        }
        "color-override" | "hdr.color-override" => Some(HdrPatchField::ColorOverride),
        _ => None,
    }
}

fn parse_output_only_field(key: &str) -> Option<OutputPatchField> {
    match key {
        "peak-luminance-nits" | "peak-nits" => Some(OutputPatchField::PeakLuminanceNits),
        "max-frame-avg-luminance-nits" | "max-fall" => {
            Some(OutputPatchField::MaxFrameAvgLuminanceNits)
        }
        "min-luminance-nits" | "min-nits" => Some(OutputPatchField::MinLuminanceNits),
        "output-max-nits-clamp" | "peak-cap" => Some(OutputPatchField::OutputMaxNitsClamp),
        "hdr-metadata-mode" | "metadata-mode" => Some(OutputPatchField::HdrMetadataMode),
        "output-bpc" | "bpc" => Some(OutputPatchField::OutputBpc),
        "global-hdr-luminance-scale" | "brightness-scale" => {
            Some(OutputPatchField::GlobalHdrLuminanceScale)
        }
        "desktop-sdr-white-nits" | "desktop-white-nits" => {
            Some(OutputPatchField::DesktopSdrWhiteNits)
        }
        "link-desktop-to-sdr-default" | "link-desktop" => {
            Some(OutputPatchField::LinkDesktopToSdrDefault)
        }
        "force-hdr-capable" | "force-capable" => Some(OutputPatchField::ForceHdrCapable),
        "sdr-defaults" => Some(OutputPatchField::SdrDefaults),
        "hdr-defaults" => Some(OutputPatchField::HdrDefaults),
        _ => None,
    }
}

fn ambiguous_field_hint(key: &str) -> Option<&'static str> {
    match key {
        "black-level" | "black-level-offset" => {
            Some("specify `sdr-black-level` or `hdr-black-level`")
        }
        "saturation" => Some("specify `sdr-saturation` or `hdr-saturation`"),
        _ => None,
    }
}

pub(super) fn parse_window_clear_field(raw: &str) -> Result<WindowClearTarget, String> {
    let key = normalize_field_name(raw);
    if let Some(hint) = ambiguous_field_hint(&key) {
        return Err(format!("ambiguous field `{raw}` ({hint})"));
    }
    if let Some(field) = parse_sdr_patch_field(&key) {
        return Ok(WindowClearTarget::Sdr(field));
    }
    if let Some(field) = parse_hdr_patch_field(&key) {
        return Ok(WindowClearTarget::Hdr(field));
    }
    Err(format!(
        "unknown clearable HDR/SDR field `{raw}` (examples: `sdr-white`, `eotf`, `sdr-black-level`, `exposure-ev`, `target-peak`, `hdr-black-level`, `color-override`)"
    ))
}

pub(super) fn parse_output_clear_field(raw: &str) -> Result<OutputClearTarget, String> {
    let key = normalize_field_name(raw);
    if let Some(hint) = ambiguous_field_hint(&key) {
        return Err(format!("ambiguous field `{raw}` ({hint})"));
    }
    if let Some(field) = parse_output_only_field(&key) {
        return Ok(OutputClearTarget::Output(field));
    }
    if let Some(field) = parse_sdr_patch_field(&key) {
        return Ok(OutputClearTarget::SdrDefault(field));
    }
    if let Some(field) = parse_hdr_patch_field(&key) {
        return Ok(OutputClearTarget::HdrDefault(field));
    }
    Err(format!(
        "unknown clearable output HDR field `{raw}` (examples: `peak-nits`, `max-fall`, `min-nits`, `peak-cap`, `brightness-scale`, `bpc`, `sdr-white`, `exposure-ev`, `sdr-defaults`, `hdr-defaults`)"
    ))
}

pub(super) fn parse_rgb_triplet(raw: &str) -> Result<[f32; 3], String> {
    let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
    if parts.len() != 3 {
        return Err(format!(
            "expected 3 comma-separated numbers `r,g,b`, got `{raw}`"
        ));
    }
    let mut out = [0.0_f32; 3];
    for (slot, part) in out.iter_mut().zip(parts) {
        let value = part
            .parse::<f32>()
            .map_err(|_| format!("invalid color component `{part}` in `{raw}`"))?;
        if !value.is_finite() {
            return Err(format!("color component must be finite, got `{part}`"));
        }
        *slot = value;
    }
    Ok(out)
}

pub(super) fn parse_patch_area(raw: &str) -> Result<f32, String> {
    parse_bounded_f32(
        raw,
        "area",
        super::calibrate::MIN_PATCH_AREA_FRACTION..=super::calibrate::MAX_PATCH_AREA_FRACTION,
    )
}

pub(super) fn parse_patch_ttl_secs(raw: &str) -> Result<u32, String> {
    let value: u32 = raw.trim().parse().map_err(|_| {
        format!(
            "invalid ttl-secs `{raw}` (expected integer in {}..={})",
            super::calibrate::MIN_PATCH_TTL_SECS,
            super::calibrate::MAX_PATCH_TTL_SECS
        )
    })?;
    if !(super::calibrate::MIN_PATCH_TTL_SECS..=super::calibrate::MAX_PATCH_TTL_SECS)
        .contains(&value)
    {
        return Err(format!(
            "ttl-secs must be in {}..={}, got `{raw}`",
            super::calibrate::MIN_PATCH_TTL_SECS,
            super::calibrate::MAX_PATCH_TTL_SECS
        ));
    }
    Ok(value)
}

pub(super) fn parse_lut_size(raw: &str) -> Result<u32, String> {
    match raw.trim().parse::<u32>() {
        Ok(33) => Ok(33),
        Ok(65) => Ok(65),
        _ => Err(format!("lut-size must be 33 or 65, got `{raw}`")),
    }
}

pub(super) fn parse_reading_timeout_secs(raw: &str) -> Result<u64, String> {
    let value: u64 = raw.trim().parse().map_err(|_| {
        format!("invalid reading-timeout-secs `{raw}` (expected integer in 1..=60)")
    })?;
    if value == 0 || value > 60 {
        return Err(format!(
            "reading-timeout-secs must be in 1..=60, got `{raw}`"
        ));
    }
    Ok(value)
}

pub(super) fn parse_settle_ms(raw: &str) -> Result<u64, String> {
    let value: u64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid settle-ms `{raw}` (expected integer in 0..=5000)"))?;
    if value > 5000 {
        return Err(format!("settle-ms must be in 0..=5000, got `{raw}`"));
    }
    Ok(value)
}
