// SPDX-License-Identifier: MIT

//! Core HDR configuration value types, enums, and TOML/JSON nullable float encoding.

use std::fmt;
use std::str::FromStr;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Default SDR diffuse white luminance in cd/m² (ITU-R BT.2408).
pub const DEFAULT_SDR_WHITE_NITS: f32 = 203.0;
/// Default SDR inverse tone-map peak luminance in cd/m².
pub const DEFAULT_ITM_PEAK_NITS: f32 = 400.0;
/// Default SDR highlight roll-off / ITM knee fraction.
pub const DEFAULT_ROLLOFF_KNEE: f32 = 0.75;
/// Default SDR AutoHDR expansion strength.
pub const DEFAULT_ITM_STRENGTH: f32 = 0.60;
/// Default SDR gamut expansion blend factor.
pub const DEFAULT_GAMUT_EXPANSION: f32 = 0.50;
/// Default fallback display peak luminance in cd/m² when EDID omits CTA-861 HDR metadata.
pub const DEFAULT_DISPLAY_PEAK_NITS: f32 = 1000.0;
/// Default fallback display MaxFALL in cd/m² when EDID omits CTA-861 HDR metadata.
pub const DEFAULT_DISPLAY_MAX_FALL_NITS: f32 = 400.0;
/// Default fallback display minimum luminance in cd/m².
pub const DEFAULT_DISPLAY_MIN_NITS: f32 = 0.0001;
/// Default custom SDR EOTF power exponent.
pub const DEFAULT_CUSTOM_GAMMA: f32 = 2.2;
pub const DEFAULT_BT1886_MIN_LUM_NITS: f32 = 0.0;
pub const DEFAULT_BT1886_MAX_LUM_NITS: f32 = 100.0;
pub const BT1886_MIN_SPAN_NITS: f32 = 1e-4;
pub const MIN_CALIBRATION_PEAK_NITS: f32 = MIN_SDR_WHITE_NITS;
pub const MAX_CALIBRATION_DE2000: f32 = 100.0;

/// Minimum allowed SDR diffuse white luminance (cd/m²).
pub const MIN_SDR_WHITE_NITS: f32 = 50.0;
/// Maximum allowed SDR diffuse white luminance (cd/m²).
pub const MAX_SDR_WHITE_NITS: f32 = 1000.0;
/// Minimum allowed custom SDR EOTF power gamma.
pub const MIN_CUSTOM_GAMMA: f32 = 1.8;
/// Maximum allowed custom SDR EOTF power gamma.
pub const MAX_CUSTOM_GAMMA: f32 = 2.8;
/// Minimum allowed perceptual electrical or PQ black-level offset.
pub const MIN_BLACK_LEVEL_OFFSET: f32 = -0.02;
/// Maximum allowed perceptual electrical or PQ black-level offset.
pub const MAX_BLACK_LEVEL_OFFSET: f32 = 0.02;
/// Minimum allowed white-pinned SDR contrast exponent.
pub const MIN_SDR_CONTRAST: f32 = 0.50;
/// Maximum allowed white-pinned SDR contrast exponent.
pub const MAX_SDR_CONTRAST: f32 = 2.00;
/// Minimum allowed saturation multiplier (SDR and HDR).
pub const MIN_SATURATION: f32 = 0.50;
/// Maximum allowed saturation multiplier (SDR and HDR).
pub const MAX_SATURATION: f32 = 1.50;
/// Minimum allowed highlight roll-off / ITM knee fraction.
pub const MIN_ROLLOFF_KNEE: f32 = 0.50;
/// Maximum allowed highlight roll-off / ITM knee fraction.
pub const MAX_ROLLOFF_KNEE: f32 = 0.95;
/// Minimum allowed HDR exposure trim in EV stops.
pub const MIN_EXPOSURE_EV: f32 = -2.0;
/// Maximum allowed HDR exposure trim in EV stops.
pub const MAX_EXPOSURE_EV: f32 = 2.0;
/// Minimum allowed HDR midtone PQ gamma exponent.
pub const MIN_MIDTONE_GAMMA: f32 = 0.70;
/// Maximum allowed HDR midtone PQ gamma exponent.
pub const MAX_MIDTONE_GAMMA: f32 = 1.40;
/// Minimum allowed explicit peak luminance (cd/m²).
pub const MIN_HDR_PEAK_NITS: f32 = 100.0;
/// Maximum allowed explicit peak luminance (cd/m²).
pub const MAX_HDR_PEAK_NITS: f32 = 10_000.0;
/// Minimum allowed explicit sustained MaxFALL (cd/m²).
pub const MIN_MAX_FALL_NITS: f32 = 10.0;
/// Maximum allowed explicit sustained MaxFALL (cd/m²).
pub const MAX_MAX_FALL_NITS: f32 = 10_000.0;
/// Minimum allowed explicit display black floor (cd/m²).
pub const MIN_DISPLAY_MIN_NITS: f32 = 0.0;
/// Maximum allowed explicit display black floor (cd/m²).
pub const MAX_DISPLAY_MIN_NITS: f32 = 10.0;
/// Minimum allowed global software HDR dimmer scale.
pub const MIN_GLOBAL_HDR_SCALE: f32 = 0.25;
/// Maximum allowed global software HDR dimmer scale.
pub const MAX_GLOBAL_HDR_SCALE: f32 = 1.00;
/// Minimum allowed desktop chrome / capture SDR reference white (cd/m²).
pub const MIN_DESKTOP_SDR_WHITE_NITS: f32 = 80.0;
/// Maximum allowed desktop chrome / capture SDR reference white (cd/m²).
pub const MAX_DESKTOP_SDR_WHITE_NITS: f32 = 600.0;

/// Nullable float setting that serializes identically in both TOML (which lacks `null`) and JSON.
///
/// Deserialization accepts:
/// - `"auto"`, unit (`()` / JSON `null`), or `None` -> [`ClearableF32::Auto`]
/// - finite or non-finite floats (`f64`) and integers (`i64`, `u64`) -> [`ClearableF32::Value`]
///   so TOML integers like `peak_luminance_nits = 1000` deserialize cleanly and TOML `nan`/`inf`
///   pass through to the two-stage sanitizer rather than discarding the entire file.
///
/// Serialization writes `"auto"` for [`ClearableF32::Auto`] and float `v` for
/// [`ClearableF32::Value`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ClearableF32 {
    /// Inherit or derive automatically from display EDID, output default, or surface metadata.
    #[default]
    Auto,
    /// Explicit numeric value in field-specific units.
    Value(f32),
}

impl ClearableF32 {
    /// Converts this value into an `Option<f32>` (`None` for [`Self::Auto`]).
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

/// Serde field deserializer distinguishing an absent key (`None`) from a present `"auto"` or
/// JSON `null` (`Some(ClearableF32::Auto)`).
///
/// Pair with `#[serde(default, skip_serializing_if = "Option::is_none")]` so omitted fields leave
/// inherited values untouched while explicit `"auto"` or `null` resets back to Auto.
///
/// # Errors
/// Returns a deserialization error if the present field is neither `"auto"`, `null`, nor a number.
pub fn deserialize_present_clearable_f32<'de, D>(
    deserializer: D,
) -> Result<Option<ClearableF32>, D::Error>
where
    D: Deserializer<'de>,
{
    ClearableF32::deserialize(deserializer).map(Some)
}

/// Electro-optical transfer function (EOTF) used to decode SDR content into linear light.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum SdrEotfMode {
    /// Piecewise sRGB electro-optical transfer curve.
    SrgbPiecewise,
    /// Pure power-law gamma 2.2 (default; avoids washed-out dark grays on OLEDs).
    #[default]
    Gamma22,
    /// Pure power-law gamma 2.4 (BT.1886-style dim-room cinema curve).
    Gamma24,
    /// User-specified power-law gamma clamped to `1.8..=2.8`.
    Custom {
        /// Custom power exponent (`1.8..=2.8`).
        gamma: f32,
    },
    Bt1886 {
        min_lum: f32,
        max_lum: f32,
    },
}

/// Gamut mapping mode applied when converting SDR Rec.709 content into linear BT.2020.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SdrGamutMapping {
    /// Colorimetrically accurate Rec.709 -> BT.2020 conversion.
    #[default]
    AccurateRec709,
    /// Expand SDR saturation toward Display-P3 by `gamut_expansion`.
    ExpandedP3,
    /// Expand SDR saturation toward BT.2020 by `gamut_expansion`.
    VividBt2020,
}

/// Optional inverse tone-mapping mode for expanding SDR highlights above diffuse white.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum InverseToneMapMode {
    /// Disable inverse tone mapping; diffuse white stays at `sdr_white_nits`.
    #[default]
    Off,
    /// Smoothly roll highlights above `itm_knee` up to `itm_peak_nits`.
    HighlightRollout,
    /// Chroma- and luminance-weighted AutoHDR expansion scaled by `itm_strength`.
    AutoHdr,
}

/// Resolved SDR -> HDR mapping configuration for a window or output default.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SdrToHdrConfig {
    /// SDR diffuse white level in cd/m² (`50.0..=1000.0`, default `203.0`).
    pub sdr_white_nits: f32,
    /// SDR EOTF decode curve (default [`SdrEotfMode::Gamma22`]).
    pub eotf: SdrEotfMode,
    /// White-pinned perceptual electrical black-floor trim (`-0.02..=+0.02`, default `0.0`).
    pub black_level_offset: f32,
    /// White-pinned mid-gray contrast S-curve exponent (`0.50..=2.00`, default `1.0`).
    pub contrast: f32,
    /// Luminance-preserving saturation multiplier (`0.50..=1.50`, default `1.0`).
    pub saturation: f32,
    /// Gamut mapping mode into linear BT.2020.
    pub gamut_mapping: SdrGamutMapping,
    /// Gamut expansion blend weight (`0.0..=1.0`, default `0.50`).
    pub gamut_expansion: f32,
    /// Optional inverse tone-mapping operator.
    pub inverse_tone_map: InverseToneMapMode,
    /// Peak luminance target for inverse tone mapping (clamped `>= sdr_white_nits` post-resolution).
    pub itm_peak_nits: f32,
    /// Relative luminance knee where inverse tone mapping starts (`0.50..=0.95`, default `0.75`).
    pub itm_knee: f32,
    /// AutoHDR inverse tone-mapping strength (`0.0..=1.0`, default `0.60`).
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

/// Tone-mapping operator applied to native HDR surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ToneMapOperator {
    /// Pass luminance through unmodified without shoulder compression.
    Passthrough,
    /// True-black-anchored ITU-R BT.2390-10 Hermite EETF (default).
    #[default]
    Bt2390Eetf,
    /// C¹ rational shoulder roll-off starting at `rolloff_knee * target_peak_nits`.
    SplineRolloff,
    /// Hard-clamp RGB channels to `target_peak_nits`.
    HardClip,
}

/// Per-window override for how a Wayland surface's incoming color encoding is interpreted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SurfaceColorOverride {
    /// Honor protocol metadata (`wp_color_management_v1` / `frog_color_management_v1`).
    #[default]
    Auto,
    /// Force interpretation as SDR Rec.709.
    ForceSdr,
    /// Force interpretation as ST 2084 PQ BT.2020.
    ForceHdrPqBt2020,
    /// Force interpretation as extended linear scRGB.
    ForceHdrScRgb,
}

/// Resolved native HDR content mapping configuration for a window or output default.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HdrContentConfig {
    /// Exposure trim in EV stops applied before tone mapping (`-2.0..=+2.0`, default `0.0`).
    pub exposure_ev: f32,
    /// Target peak luminance (`Auto` = output peak, or `100.0..=10000.0` cd/m²).
    pub target_peak_nits: ClearableF32,
    /// Highlight tone-mapping operator (default [`ToneMapOperator::Bt2390Eetf`]).
    pub tone_map: ToneMapOperator,
    /// Shoulder roll-off knee fraction for [`ToneMapOperator::SplineRolloff`] (`0.50..=0.95`).
    pub rolloff_knee: f32,
    /// Perceptual PQ midtone gamma exponent (`0.70..=1.40`, default `1.0`).
    pub midtone_gamma: f32,
    /// White-pinned PQ black-floor trim (`-0.02..=+0.02`, default `0.0`).
    pub black_level_offset: f32,
    /// Linear BT.2020 saturation multiplier (`0.50..=1.50`, default `1.0`).
    pub saturation: f32,
    /// Optional override for surface source `MaxCLL` (`Auto` or `100.0..=10000.0` cd/m²).
    pub source_max_nits_override: ClearableF32,
    /// Optional surface color-space interpretation override.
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

/// Static CTA-861 `HDR_OUTPUT_METADATA` signaling policy for an output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum HdrMetadataMode {
    /// Seed static mastering metadata automatically from EDID CTA-861 blocks.
    #[default]
    AutoEdid,
    /// Use user-configured calibration values explicitly for static metadata.
    Manual,
}

/// Preferred KMS connector `"max bpc"` bit depth under HDR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum OutputBpc {
    /// Let the compositor/driver choose (`10` bpc minimum when available).
    #[default]
    Auto,
    /// Request 10 bits per channel.
    #[serde(alias = "10")]
    Bpc10,
    /// Request 12 bits per channel when advertised by the connector.
    #[serde(alias = "12")]
    Bpc12,
}

impl OutputBpc {
    /// Returns the explicit bit-depth target (`None` for [`Self::Auto`]).
    #[must_use]
    pub const fn as_u8(self) -> Option<u8> {
        match self {
            Self::Auto => None,
            Self::Bpc10 => Some(10),
            Self::Bpc12 => Some(12),
        }
    }

    /// Returns the canonical kebab-case configuration string.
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

/// Per-output HDR calibration and default mapping configuration persisted in `[[outputs]]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputHdrConfig {
    /// Wayland connector name (e.g. `"DP-1"`).
    pub name: String,
    /// EDID monitor serial string used for serial-first matching across MST renumbering.
    pub serial: String,
    /// Override peak luminance (`Auto` = EDID or fallback `1000.0`, else `100.0..=10000.0`).
    pub peak_luminance_nits: ClearableF32,
    /// Override sustained `MaxFALL` (`Auto` = EDID or fallback `400.0`, else `10.0..=10000.0`).
    pub max_frame_avg_luminance_nits: ClearableF32,
    /// Override panel black floor (`Auto` = EDID or fallback `0.0001`, else `0.0..=10.0`).
    pub min_luminance_nits: ClearableF32,
    /// Optional software peak ceiling cap (`Auto` = uncapped, else `100.0..=10000.0`).
    pub output_max_nits_clamp: ClearableF32,
    /// Static `HDR_OUTPUT_METADATA` policy (`auto-edid` or `manual`).
    pub hdr_metadata_mode: HdrMetadataMode,
    /// Preferred connector `"max bpc"` target.
    pub output_bpc: OutputBpc,
    /// Global software master HDR dimmer scale (`0.25..=1.00`, default `1.0`).
    pub global_hdr_luminance_scale: f32,
    /// Desktop chrome SDR white luminance in cd/m² (`80.0..=600.0`, default `203.0`).
    pub desktop_sdr_white_nits: f32,
    /// Keep `desktop_sdr_white_nits` linked to the output's default SDR white level.
    pub link_desktop_to_sdr_default: bool,
    /// Escape hatch enabling HDR on displays missing CTA-861 HDR metadata blocks.
    pub force_hdr_capable: bool,
    /// Output-level sparse overrides overlaid onto global `[defaults.sdr]`.
    pub sdr_defaults: super::patches::SdrToHdrPatch,
    /// Output-level sparse overrides overlaid onto global `[defaults.hdr]`.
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

/// Output policy for native screenshots taken on HDR-enabled displays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ScreenshotColorMode {
    /// Save both `<stem>-hdr.png` (16-bit PQ) and `<stem>.png` (8-bit Rec.709, clipboard).
    #[default]
    Both,
    /// Save only `<stem>.png` (8-bit Rec.709 tone-mapped companion).
    SdrOnly,
    /// Save only `<stem>-hdr.png` (16-bit PQ BT.2020 master).
    HdrOnly,
}

/// Color mode for native compositor video recordings (`ffmpeg`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum RecordingColorMode {
    /// Tone-map recordings to SDR BT.709 H.264 for universal playback/sharing.
    #[default]
    Sdr,
    /// Record 10-bit ST 2084 PQ BT.2020 HEVC/AV1 on HDR outputs.
    Hdr10,
    /// Record HDR10 on HDR outputs and SDR H.264 on SDR outputs.
    Auto,
}

/// Capture and streaming HDR configuration persisted under `[capture]` in `hdr.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptureHdrConfig {
    /// Dual/SDR/HDR screenshot emission policy (default [`ScreenshotColorMode::Both`]).
    pub screenshot_mode: ScreenshotColorMode,
    /// Native compositor video recording color mode (default [`RecordingColorMode::Sdr`]).
    pub recording_color_mode: RecordingColorMode,
    /// SDR reference white used for HDR -> SDR capture tone mapping (`Auto` = desktop white, else `80.0..=600.0`).
    pub sdr_tonemap_white_nits: ClearableF32,
    /// Bypass SDR -> HDR boost when capturing or streaming an isolated SDR window.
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
