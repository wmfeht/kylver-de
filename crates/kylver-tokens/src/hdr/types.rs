// SPDX-License-Identifier: MIT

use std::fmt;
use std::str::FromStr;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub const DEFAULT_SDR_WHITE_NITS: f32 = 203.0;
pub const DEFAULT_ITM_PEAK_NITS: f32 = 400.0;
pub const DEFAULT_ROLLOFF_KNEE: f32 = 0.75;
pub const DEFAULT_ITM_STRENGTH: f32 = 0.60;
pub const DEFAULT_GAMUT_EXPANSION: f32 = 0.50;
pub const DEFAULT_DISPLAY_PEAK_NITS: f32 = 1000.0;
pub const DEFAULT_DISPLAY_MAX_FALL_NITS: f32 = 400.0;
pub const DEFAULT_DISPLAY_MIN_NITS: f32 = 0.0001;
pub const DEFAULT_CUSTOM_GAMMA: f32 = 2.2;
pub const DEFAULT_BT1886_MIN_LUM_NITS: f32 = 0.0;
pub const DEFAULT_BT1886_MAX_LUM_NITS: f32 = 100.0;
pub const BT1886_MIN_SPAN_NITS: f32 = 1e-4;
pub const MIN_CALIBRATION_PEAK_NITS: f32 = MIN_SDR_WHITE_NITS;
pub const MAX_CALIBRATION_DE2000: f32 = 100.0;

pub const MIN_SDR_WHITE_NITS: f32 = 50.0;
pub const MAX_SDR_WHITE_NITS: f32 = 1000.0;
pub const MIN_CUSTOM_GAMMA: f32 = 1.8;
pub const MAX_CUSTOM_GAMMA: f32 = 2.8;
pub const MIN_BLACK_LEVEL_OFFSET: f32 = -0.02;
pub const MAX_BLACK_LEVEL_OFFSET: f32 = 0.02;
pub const MIN_SDR_CONTRAST: f32 = 0.50;
pub const MAX_SDR_CONTRAST: f32 = 2.00;
pub const MIN_SATURATION: f32 = 0.50;
pub const MAX_SATURATION: f32 = 1.50;
pub const MIN_ROLLOFF_KNEE: f32 = 0.50;
pub const MAX_ROLLOFF_KNEE: f32 = 0.95;
pub const MIN_EXPOSURE_EV: f32 = -2.0;
pub const MAX_EXPOSURE_EV: f32 = 2.0;
pub const MIN_MIDTONE_GAMMA: f32 = 0.70;
pub const MAX_MIDTONE_GAMMA: f32 = 1.40;
pub const MIN_HDR_PEAK_NITS: f32 = 100.0;
pub const MAX_HDR_PEAK_NITS: f32 = 10_000.0;
pub const MIN_MAX_FALL_NITS: f32 = 10.0;
pub const MAX_MAX_FALL_NITS: f32 = 10_000.0;
pub const MIN_DISPLAY_MIN_NITS: f32 = 0.0;
pub const MAX_DISPLAY_MIN_NITS: f32 = 10.0;
pub const MIN_GLOBAL_HDR_SCALE: f32 = 0.25;
pub const MAX_GLOBAL_HDR_SCALE: f32 = 1.00;
pub const MIN_DESKTOP_SDR_WHITE_NITS: f32 = 80.0;
pub const MAX_DESKTOP_SDR_WHITE_NITS: f32 = 600.0;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ClearableF32 {
    #[default]
    Auto,
    Value(f32),
}

impl ClearableF32 {
    #[must_use]
    pub const fn as_option(self) -> Option<f32> {
        match self {
            Self::Auto => None,
            Self::Value(v) => Some(v),
        }
    }
}

impl Serialize for ClearableF32 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Auto => serializer.serialize_str("auto"),
            Self::Value(v) => serializer.serialize_f32(*v),
        }
    }
}

struct ClearableF32Visitor;

impl<'de> Visitor<'de> for ClearableF32Visitor {
    type Value = ClearableF32;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("\"auto\", null, or a numeric value")
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
        if value == "auto" {
            Ok(ClearableF32::Auto)
        } else {
            Err(E::invalid_value(de::Unexpected::Str(value), &self))
        }
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(ClearableF32::Auto)
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(ClearableF32::Auto)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        ClearableF32::deserialize(deserializer)
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
        Ok(ClearableF32::Value(value as f32))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
        Ok(ClearableF32::Value(value as f32))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
        Ok(ClearableF32::Value(value as f32))
    }
}

impl<'de> Deserialize<'de> for ClearableF32 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(ClearableF32Visitor)
    }
}

pub fn deserialize_present_clearable_f32<'de, D>(
    deserializer: D,
) -> Result<Option<ClearableF32>, D::Error>
where
    D: Deserializer<'de>,
{
    ClearableF32::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum SdrEotfMode {
    SrgbPiecewise,
    #[default]
    Gamma22,
    Gamma24,
    Custom {
        gamma: f32,
    },
    Bt1886 {
        min_lum: f32,
        max_lum: f32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SdrGamutMapping {
    #[default]
    AccurateRec709,
    ExpandedP3,
    VividBt2020,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum InverseToneMapMode {
    #[default]
    Off,
    HighlightRollout,
    AutoHdr,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SdrToHdrConfig {
    pub sdr_white_nits: f32,
    pub eotf: SdrEotfMode,
    pub black_level_offset: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub gamut_mapping: SdrGamutMapping,
    pub gamut_expansion: f32,
    pub inverse_tone_map: InverseToneMapMode,
    pub itm_peak_nits: f32,
    pub itm_knee: f32,
    pub itm_strength: f32,
}

impl Default for SdrToHdrConfig {
    fn default() -> Self {
        Self {
            sdr_white_nits: DEFAULT_SDR_WHITE_NITS,
            eotf: SdrEotfMode::Gamma22,
            black_level_offset: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            gamut_mapping: SdrGamutMapping::AccurateRec709,
            gamut_expansion: DEFAULT_GAMUT_EXPANSION,
            inverse_tone_map: InverseToneMapMode::Off,
            itm_peak_nits: DEFAULT_ITM_PEAK_NITS,
            itm_knee: DEFAULT_ROLLOFF_KNEE,
            itm_strength: DEFAULT_ITM_STRENGTH,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ToneMapOperator {
    Passthrough,
    #[default]
    Bt2390Eetf,
    SplineRolloff,
    HardClip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SurfaceColorOverride {
    #[default]
    Auto,
    ForceSdr,
    ForceHdrPqBt2020,
    ForceHdrScRgb,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HdrContentConfig {
    pub exposure_ev: f32,
    pub target_peak_nits: ClearableF32,
    pub tone_map: ToneMapOperator,
    pub rolloff_knee: f32,
    pub midtone_gamma: f32,
    pub black_level_offset: f32,
    pub saturation: f32,
    pub source_max_nits_override: ClearableF32,
    pub color_override: SurfaceColorOverride,
}

impl Default for HdrContentConfig {
    fn default() -> Self {
        Self {
            exposure_ev: 0.0,
            target_peak_nits: ClearableF32::Auto,
            tone_map: ToneMapOperator::Bt2390Eetf,
            rolloff_knee: DEFAULT_ROLLOFF_KNEE,
            midtone_gamma: 1.0,
            black_level_offset: 0.0,
            saturation: 1.0,
            source_max_nits_override: ClearableF32::Auto,
            color_override: SurfaceColorOverride::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum HdrMetadataMode {
    #[default]
    AutoEdid,
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum OutputBpc {
    #[default]
    Auto,
    #[serde(alias = "10")]
    Bpc10,
    #[serde(alias = "12")]
    Bpc12,
}

impl OutputBpc {
    #[must_use]
    pub const fn as_u8(self) -> Option<u8> {
        match self {
            Self::Auto => None,
            Self::Bpc10 => Some(10),
            Self::Bpc12 => Some(12),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Bpc10 => "bpc10",
            Self::Bpc12 => "bpc12",
        }
    }
}

impl FromStr for OutputBpc {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "10" | "bpc10" | "10bpc" => Ok(Self::Bpc10),
            "12" | "bpc12" | "12bpc" => Ok(Self::Bpc12),
            other => Err(format!(
                "invalid output_bpc `{other}` (expected `auto`, `10`, or `12`)"
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputHdrConfig {
    pub name: String,
    pub serial: String,
    pub peak_luminance_nits: ClearableF32,
    pub max_frame_avg_luminance_nits: ClearableF32,
    pub min_luminance_nits: ClearableF32,
    pub output_max_nits_clamp: ClearableF32,
    pub hdr_metadata_mode: HdrMetadataMode,
    pub output_bpc: OutputBpc,
    pub global_hdr_luminance_scale: f32,
    pub desktop_sdr_white_nits: f32,
    pub link_desktop_to_sdr_default: bool,
    pub force_hdr_capable: bool,
    pub sdr_defaults: super::patches::SdrToHdrPatch,
    pub hdr_defaults: super::patches::HdrContentPatch,
    pub calibration_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibration_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibration_sdr_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibration_ccss: Option<String>,
    pub calibration_tetrahedral: bool,
    pub calibration_peak_nits: ClearableF32,
    pub calibration_min_nits: ClearableF32,
    pub calibration_avg_de2000: ClearableF32,
    pub calibration_max_de2000: ClearableF32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibration_updated_at: Option<String>,
}

impl Default for OutputHdrConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            serial: String::new(),
            peak_luminance_nits: ClearableF32::Auto,
            max_frame_avg_luminance_nits: ClearableF32::Auto,
            min_luminance_nits: ClearableF32::Auto,
            output_max_nits_clamp: ClearableF32::Auto,
            hdr_metadata_mode: HdrMetadataMode::AutoEdid,
            output_bpc: OutputBpc::Auto,
            global_hdr_luminance_scale: 1.0,
            desktop_sdr_white_nits: DEFAULT_SDR_WHITE_NITS,
            link_desktop_to_sdr_default: true,
            force_hdr_capable: false,
            sdr_defaults: super::patches::SdrToHdrPatch::default(),
            hdr_defaults: super::patches::HdrContentPatch::default(),
            calibration_enabled: false,
            calibration_profile: None,
            calibration_sdr_profile: None,
            calibration_ccss: None,
            calibration_tetrahedral: false,
            calibration_peak_nits: ClearableF32::Auto,
            calibration_min_nits: ClearableF32::Auto,
            calibration_avg_de2000: ClearableF32::Auto,
            calibration_max_de2000: ClearableF32::Auto,
            calibration_updated_at: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ScreenshotColorMode {
    #[default]
    Both,
    SdrOnly,
    HdrOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum RecordingColorMode {
    #[default]
    Sdr,
    Hdr10,
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptureHdrConfig {
    pub screenshot_mode: ScreenshotColorMode,
    pub recording_color_mode: RecordingColorMode,
    pub sdr_tonemap_white_nits: ClearableF32,
    pub bypass_sdr_to_hdr_on_window_capture: bool,
}

impl Default for CaptureHdrConfig {
    fn default() -> Self {
        Self {
            screenshot_mode: ScreenshotColorMode::Both,
            recording_color_mode: RecordingColorMode::Sdr,
            sdr_tonemap_white_nits: ClearableF32::Auto,
            bypass_sdr_to_hdr_on_window_capture: true,
        }
    }
}
