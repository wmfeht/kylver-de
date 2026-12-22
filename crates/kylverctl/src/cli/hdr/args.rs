// SPDX-License-Identifier: MIT

//! Shared `clap` argument groups and value enums for `kylverctl hdr`.

use std::path::PathBuf;

use clap::{ArgAction, Args, ValueEnum};
use kylver_protocol::ipc::{CalibrationPatchEncoding, HdrPopoverAction, HdrSaveScope};
use kylver_tokens::hdr::{
    CalibrationTargetMode, CaptureHdrPatch, ClearableF32, DEFAULT_PATCH_WINDOW_AREA_FRACTION,
    HdrContentPatch, HdrMetadataMode, InverseToneMapMode, MatchPattern, OutputBpc, OutputHdrPatch,
    RecordingColorMode, ScreenshotColorMode, SdrEotfMode, SdrGamutMapping, SdrToHdrPatch,
    SurfaceColorOverride, ToneMapOperator, WindowHdrMatcher, WindowHdrRule,
};

use super::calibrate::{
    CalibrateJob, CalibrationRunConfig, ColprofMode, DEFAULT_HDR_SETTLE_MS, DEFAULT_PATCH_TTL_SECS,
    DEFAULT_READING_TIMEOUT_SECS, DEFAULT_SDR_SETTLE_MS, SpotSessionConfig,
};
use super::parsers::{
    OutputClearTarget, WindowClearTarget, parse_brightness_scale, parse_desktop_white_nits,
    parse_desktop_white_or_auto, parse_eotf, parse_exposure_ev, parse_hdr_black_level,
    parse_hdr_peak_or_auto, parse_hdr_saturation, parse_itm_peak, parse_knee, parse_lut_size,
    parse_max_fall_or_auto, parse_midtone_gamma, parse_min_nits_or_auto, parse_output_bpc,
    parse_output_clear_field, parse_patch_area, parse_patch_ttl_secs, parse_peak_cap,
    parse_reading_timeout_secs, parse_rgb_triplet, parse_sdr_black_level, parse_sdr_contrast,
    parse_sdr_saturation, parse_sdr_white, parse_settle_ms, parse_unit_factor,
    parse_window_clear_field, parse_window_rule_file, parse_window_rule_json,
};
use crate::cli::{input::parse_cli_bool, parse_non_empty};

/// Binary `on` / `off` argument used by `kylverctl hdr simulate-nested`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OnOffArg {
    /// Enable the feature.
    On,
    /// Disable the feature.
    Off,
}

impl OnOffArg {
    /// Converts this switch into a boolean.
    #[must_use]
    pub const fn as_bool(self) -> bool {
        matches!(self, Self::On)
    }
}

/// Popover action CLI argument (`toggle`, `open`, `close`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PopoverActionArg {
    /// Toggle popover visibility.
    Toggle,
    /// Open popover.
    Open,
    /// Close popover.
    Close,
}

impl From<PopoverActionArg> for HdrPopoverAction {
    fn from(value: PopoverActionArg) -> Self {
        match value {
            PopoverActionArg::Toggle => Self::Toggle,
            PopoverActionArg::Open => Self::Open,
            PopoverActionArg::Close => Self::Close,
        }
    }
}

/// Save scope CLI argument (`app` or `window`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SaveScopeArg {
    /// Persist as an `app_id`-scoped rule.
    App,
    /// Persist as a window rule (`app_id` + `title`).
    Window,
}

impl From<SaveScopeArg> for HdrSaveScope {
    fn from(value: SaveScopeArg) -> Self {
        match value {
            SaveScopeArg::App => Self::App,
            SaveScopeArg::Window => Self::Window,
        }
    }
}

/// SDR gamut mapping CLI argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SdrGamutArg {
    /// Accurate Rec.709 -> BT.2020 colorimetry.
    #[value(name = "rec709", alias = "accurate-rec709")]
    Rec709,
    /// Expand SDR colors toward Display-P3.
    #[value(name = "p3", alias = "expanded-p3")]
    P3,
    /// Expand SDR colors toward BT.2020.
    #[value(name = "vivid", alias = "vivid-bt2020")]
    Vivid,
}

impl From<SdrGamutArg> for SdrGamutMapping {
    fn from(value: SdrGamutArg) -> Self {
        match value {
            SdrGamutArg::Rec709 => Self::AccurateRec709,
            SdrGamutArg::P3 => Self::ExpandedP3,
            SdrGamutArg::Vivid => Self::VividBt2020,
        }
    }
}

/// Inverse tone-mapping mode CLI argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum InverseToneMapArg {
    /// Disable inverse tone mapping.
    Off,
    /// Smooth highlight rollout above `itm_knee`.
    #[value(name = "rollout", alias = "highlight-rollout")]
    Rollout,
    /// Chroma- and luminance-weighted AutoHDR expansion.
    #[value(name = "autohdr", alias = "auto-hdr")]
    AutoHdr,
}

impl From<InverseToneMapArg> for InverseToneMapMode {
    fn from(value: InverseToneMapArg) -> Self {
        match value {
            InverseToneMapArg::Off => Self::Off,
            InverseToneMapArg::Rollout => Self::HighlightRollout,
            InverseToneMapArg::AutoHdr => Self::AutoHdr,
        }
    }
}

/// HDR tone-mapping operator CLI argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ToneMapArg {
    /// Pass luminance through unmodified.
    Passthrough,
    /// ITU-R BT.2390-10 Hermite EETF.
    #[value(name = "bt2390", alias = "bt2390-eetf")]
    Bt2390,
    /// Rational shoulder roll-off starting at `rolloff_knee`.
    #[value(name = "spline", alias = "spline-rolloff")]
    Spline,
    /// Hard-clamp RGB channels to `target_peak_nits`.
    #[value(name = "hard-clip")]
    HardClip,
}

impl From<ToneMapArg> for ToneMapOperator {
    fn from(value: ToneMapArg) -> Self {
        match value {
            ToneMapArg::Passthrough => Self::Passthrough,
            ToneMapArg::Bt2390 => Self::Bt2390Eetf,
            ToneMapArg::Spline => Self::SplineRolloff,
            ToneMapArg::HardClip => Self::HardClip,
        }
    }
}

/// Surface color interpretation override CLI argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ColorOverrideArg {
    /// Honor Wayland color protocol metadata.
    Auto,
    /// Force interpretation as SDR Rec.709.
    #[value(name = "sdr", alias = "force-sdr")]
    Sdr,
    /// Force interpretation as ST 2084 PQ BT.2020.
    #[value(name = "pq", alias = "force-hdr-pq-bt2020")]
    Pq,
    /// Force interpretation as extended linear scRGB.
    #[value(name = "scrgb", alias = "force-hdr-sc-rgb")]
    ScRgb,
}

impl From<ColorOverrideArg> for SurfaceColorOverride {
    fn from(value: ColorOverrideArg) -> Self {
        match value {
            ColorOverrideArg::Auto => Self::Auto,
            ColorOverrideArg::Sdr => Self::ForceSdr,
            ColorOverrideArg::Pq => Self::ForceHdrPqBt2020,
            ColorOverrideArg::ScRgb => Self::ForceHdrScRgb,
        }
    }
}

/// Static CTA-861 `HDR_OUTPUT_METADATA` mode CLI argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum MetadataModeArg {
    /// Seed static metadata automatically from EDID CTA-861 blocks.
    #[value(name = "auto-edid")]
    AutoEdid,
    /// Use user-configured calibration metadata explicitly.
    Manual,
}

impl From<MetadataModeArg> for HdrMetadataMode {
    fn from(value: MetadataModeArg) -> Self {
        match value {
            MetadataModeArg::AutoEdid => Self::AutoEdid,
            MetadataModeArg::Manual => Self::Manual,
        }
    }
}

/// Screenshot color mode CLI argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ScreenshotModeArg {
    /// Save both HDR 16-bit PNG and SDR 8-bit PNG.
    Both,
    /// Save only the tone-mapped SDR 8-bit PNG.
    #[value(name = "sdr-only")]
    SdrOnly,
    /// Save only the 16-bit PQ HDR PNG.
    #[value(name = "hdr-only")]
    HdrOnly,
}

impl From<ScreenshotModeArg> for ScreenshotColorMode {
    fn from(value: ScreenshotModeArg) -> Self {
        match value {
            ScreenshotModeArg::Both => Self::Both,
            ScreenshotModeArg::SdrOnly => Self::SdrOnly,
            ScreenshotModeArg::HdrOnly => Self::HdrOnly,
        }
    }
}

/// Native recording color mode CLI argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RecordingModeArg {
    /// Tone-map recordings to SDR BT.709 H.264.
    Sdr,
    /// Record 10-bit PQ BT.2020 HEVC/AV1 on HDR outputs.
    Hdr10,
    /// Record HDR10 on HDR outputs and SDR H.264 on SDR outputs.
    Auto,
}

impl From<RecordingModeArg> for RecordingColorMode {
    fn from(value: RecordingModeArg) -> Self {
        match value {
            RecordingModeArg::Sdr => Self::Sdr,
            RecordingModeArg::Hdr10 => Self::Hdr10,
            RecordingModeArg::Auto => Self::Auto,
        }
    }
}

/// Shared SDR -> HDR patch flags used across `output set`, `defaults set`, `window set`, and
/// `rules upsert`.
#[derive(Debug, Clone, Default, PartialEq, Args)]
pub struct SdrPatchArgs {
    /// SDR diffuse white level in cd/m² (`50.0..=1000.0`).
    #[arg(long = "sdr-white", value_name = "NITS", allow_hyphen_values = true, value_parser = parse_sdr_white)]
    pub sdr_white: Option<f32>,

    /// SDR EOTF decode curve (`srgb`, `gamma22`, `gamma24`, or `custom:<1.8..=2.8>`).
    #[arg(long = "eotf", value_name = "CURVE", value_parser = parse_eotf)]
    pub eotf: Option<SdrEotfMode>,

    /// White-pinned SDR perceptual black-level trim (`-0.02..=0.02`).
    #[arg(long = "sdr-black-level", value_name = "OFFSET", allow_hyphen_values = true, value_parser = parse_sdr_black_level)]
    pub sdr_black_level: Option<f32>,

    /// White-pinned SDR mid-gray contrast exponent (`0.50..=2.00`).
    #[arg(long = "sdr-contrast", value_name = "FACTOR", allow_hyphen_values = true, value_parser = parse_sdr_contrast)]
    pub sdr_contrast: Option<f32>,

    /// SDR luminance-preserving saturation multiplier (`0.50..=1.50`).
    #[arg(long = "sdr-saturation", value_name = "FACTOR", allow_hyphen_values = true, value_parser = parse_sdr_saturation)]
    pub sdr_saturation: Option<f32>,

    /// SDR gamut mapping into BT.2020 (`rec709`, `p3`, or `vivid`).
    #[arg(long = "gamut", value_enum)]
    pub gamut: Option<SdrGamutArg>,

    /// SDR gamut expansion blend weight (`0.0..=1.0`).
    #[arg(long = "gamut-expansion", value_name = "WEIGHT", allow_hyphen_values = true, value_parser = parse_unit_factor)]
    pub gamut_expansion: Option<f32>,

    /// Inverse tone-mapping mode (`off`, `rollout`, or `autohdr`).
    #[arg(long = "itm", value_enum)]
    pub itm: Option<InverseToneMapArg>,

    /// Inverse tone-mapping peak luminance target in cd/m² (`50.0..=10000.0`).
    #[arg(long = "itm-peak", value_name = "NITS", allow_hyphen_values = true, value_parser = parse_itm_peak)]
    pub itm_peak: Option<f32>,

    /// Inverse tone-mapping relative luminance knee (`0.50..=0.95`).
    #[arg(long = "itm-knee", value_name = "KNEE", allow_hyphen_values = true, value_parser = parse_knee)]
    pub itm_knee: Option<f32>,

    /// AutoHDR inverse tone-mapping strength (`0.0..=1.0`).
    #[arg(long = "itm-strength", value_name = "STRENGTH", allow_hyphen_values = true, value_parser = parse_unit_factor)]
    pub itm_strength: Option<f32>,
}

impl SdrPatchArgs {
    /// Converts these flags into an [`SdrToHdrPatch`] (returning `None` when empty).
    #[must_use]
    pub fn to_patch(&self) -> Option<SdrToHdrPatch> {
        let patch = SdrToHdrPatch {
            sdr_white_nits: self.sdr_white,
            eotf: self.eotf,
            black_level_offset: self.sdr_black_level,
            contrast: self.sdr_contrast,
            saturation: self.sdr_saturation,
            gamut_mapping: self.gamut.map(Into::into),
            gamut_expansion: self.gamut_expansion,
            inverse_tone_map: self.itm.map(Into::into),
            itm_peak_nits: self.itm_peak,
            itm_knee: self.itm_knee,
            itm_strength: self.itm_strength,
            clear_fields: Vec::new(),
        };
        (!patch.is_empty()).then_some(patch)
    }
}

/// Shared native HDR content patch flags used across `output set`, `defaults set`, `window set`,
/// and `rules upsert`.
#[derive(Debug, Clone, Default, PartialEq, Args)]
pub struct HdrPatchArgs {
    /// Exposure trim in EV stops before tone mapping (`-2.0..=2.0`).
    #[arg(long = "exposure-ev", value_name = "EV", allow_hyphen_values = true, value_parser = parse_exposure_ev)]
    pub exposure_ev: Option<f32>,

    /// Target peak luminance in cd/m² (`100.0..=10000.0`) or `auto`.
    #[arg(long = "target-peak", value_name = "NITS|auto", allow_hyphen_values = true, value_parser = parse_hdr_peak_or_auto)]
    pub target_peak: Option<ClearableF32>,

    /// Highlight tone-mapping operator (`passthrough`, `bt2390`, `spline`, or `hard-clip`).
    #[arg(long = "tone-map", value_enum)]
    pub tone_map: Option<ToneMapArg>,

    /// Shoulder roll-off knee fraction (`0.50..=0.95`).
    #[arg(long = "rolloff-knee", value_name = "KNEE", allow_hyphen_values = true, value_parser = parse_knee)]
    pub rolloff_knee: Option<f32>,

    /// Perceptual PQ midtone gamma exponent (`0.70..=1.40`).
    #[arg(long = "midtone-gamma", value_name = "GAMMA", allow_hyphen_values = true, value_parser = parse_midtone_gamma)]
    pub midtone_gamma: Option<f32>,

    /// White-pinned PQ black-level trim (`-0.02..=0.02`).
    #[arg(long = "hdr-black-level", value_name = "OFFSET", allow_hyphen_values = true, value_parser = parse_hdr_black_level)]
    pub hdr_black_level: Option<f32>,

    /// Linear BT.2020 saturation multiplier (`0.50..=1.50`).
    #[arg(long = "hdr-saturation", value_name = "FACTOR", allow_hyphen_values = true, value_parser = parse_hdr_saturation)]
    pub hdr_saturation: Option<f32>,

    /// Override source `MaxCLL` in cd/m² (`100.0..=10000.0`) or `auto`.
    #[arg(long = "source-max-nits", value_name = "NITS|auto", allow_hyphen_values = true, value_parser = parse_hdr_peak_or_auto)]
    pub source_max_nits: Option<ClearableF32>,

    /// Surface color-space interpretation override (`auto`, `sdr`, `pq`, or `scrgb`).
    #[arg(long = "color-override", value_enum)]
    pub color_override: Option<ColorOverrideArg>,
}

impl HdrPatchArgs {
    /// Converts these flags into an [`HdrContentPatch`] (returning `None` when empty).
    #[must_use]
    pub fn to_patch(&self) -> Option<HdrContentPatch> {
        let patch = HdrContentPatch {
            exposure_ev: self.exposure_ev,
            target_peak_nits: self.target_peak,
            tone_map: self.tone_map.map(Into::into),
            rolloff_knee: self.rolloff_knee,
            midtone_gamma: self.midtone_gamma,
            black_level_offset: self.hdr_black_level,
            saturation: self.hdr_saturation,
            source_max_nits_override: self.source_max_nits,
            color_override: self.color_override.map(Into::into),
            clear_fields: Vec::new(),
        };
        (!patch.is_empty()).then_some(patch)
    }
}

/// Shared SDR/HDR patch flags plus `--clear <FIELD>` for `defaults set` and `window set`.
#[derive(Debug, Clone, Default, PartialEq, Args)]
pub struct WindowPatchArgs {
    /// SDR -> HDR override flags.
    #[command(flatten)]
    pub sdr: SdrPatchArgs,

    /// Native HDR content override flags.
    #[command(flatten)]
    pub hdr: HdrPatchArgs,

    /// Explicitly unset one or more fields (repeatable or comma-separated).
    #[arg(long = "clear", value_name = "FIELD", action = ArgAction::Append, value_delimiter = ',', value_parser = parse_window_clear_field)]
    pub clear: Vec<WindowClearTarget>,
}

impl WindowPatchArgs {
    /// Builds optional sparse `(sdr, hdr)` patches incorporating `--clear` entries.
    #[must_use]
    pub fn to_patches(&self) -> (Option<SdrToHdrPatch>, Option<HdrContentPatch>) {
        let mut sdr = self.sdr.to_patch();
        let mut hdr = self.hdr.to_patch();
        for target in &self.clear {
            match *target {
                WindowClearTarget::Sdr(field) => {
                    push_unique(
                        &mut sdr.get_or_insert_with(SdrToHdrPatch::default).clear_fields,
                        field,
                    );
                }
                WindowClearTarget::Hdr(field) => {
                    push_unique(
                        &mut hdr
                            .get_or_insert_with(HdrContentPatch::default)
                            .clear_fields,
                        field,
                    );
                }
            }
        }
        (sdr, hdr)
    }
}

/// Arguments for `kylverctl hdr output set <NAME>`.
#[derive(Debug, Clone, PartialEq, Args)]
pub struct HdrOutputSetArgs {
    /// Wayland output connector name (e.g. `DP-1`, `eDP-1`).
    #[arg(value_name = "NAME", value_parser = parse_non_empty)]
    pub name: String,

    /// Override panel peak luminance (`100.0..=10000.0` or `auto`).
    #[arg(long = "peak-nits", value_name = "NITS|auto", allow_hyphen_values = true, value_parser = parse_hdr_peak_or_auto)]
    pub peak_nits: Option<ClearableF32>,

    /// Override panel sustained `MaxFALL` (`10.0..=10000.0` or `auto`).
    #[arg(long = "max-fall", value_name = "NITS|auto", allow_hyphen_values = true, value_parser = parse_max_fall_or_auto)]
    pub max_fall: Option<ClearableF32>,

    /// Override panel black floor (`0.0..=10.0` or `auto`).
    #[arg(long = "min-nits", value_name = "NITS|auto", allow_hyphen_values = true, value_parser = parse_min_nits_or_auto)]
    pub min_nits: Option<ClearableF32>,

    /// Static `HDR_OUTPUT_METADATA` policy (`auto-edid` or `manual`).
    #[arg(long = "metadata-mode", value_enum)]
    pub metadata_mode: Option<MetadataModeArg>,

    /// Preferred connector `"max bpc"` bit depth (`auto`, `10`, or `12`).
    #[arg(long = "bpc", value_name = "auto|10|12", value_parser = parse_output_bpc)]
    pub bpc: Option<OutputBpc>,

    /// Global software master HDR dimmer scale (`0.25..=1.0`).
    #[arg(long = "brightness-scale", value_name = "SCALE", allow_hyphen_values = true, value_parser = parse_brightness_scale)]
    pub brightness_scale: Option<f32>,

    /// Optional software peak ceiling cap (`100.0..=10000.0`, `auto`, or `off`).
    #[arg(long = "peak-cap", value_name = "NITS|auto|off", allow_hyphen_values = true, value_parser = parse_peak_cap)]
    pub peak_cap: Option<ClearableF32>,

    /// Desktop chrome SDR white level in cd/m² (`80.0..=600.0`).
    #[arg(long = "desktop-white-nits", value_name = "NITS", allow_hyphen_values = true, value_parser = parse_desktop_white_nits)]
    pub desktop_white_nits: Option<f32>,

    /// Link desktop chrome white to the output's SDR default white level (`true`/`false`).
    #[arg(long = "link-desktop", value_name = "BOOL", value_parser = parse_cli_bool)]
    pub link_desktop: Option<bool>,

    /// Force HDR capability when EDID lacks CTA-861 HDR metadata (`true`/`false`).
    #[arg(long = "force-capable", value_name = "BOOL", value_parser = parse_cli_bool)]
    pub force_capable: Option<bool>,

    /// Output-level SDR -> HDR default override flags.
    #[command(flatten)]
    pub sdr: SdrPatchArgs,

    /// Output-level native HDR default override flags.
    #[command(flatten)]
    pub hdr: HdrPatchArgs,

    /// Reset output fields or unset output default overrides (repeatable or comma-separated).
    #[arg(long = "clear", value_name = "FIELD", action = ArgAction::Append, value_delimiter = ',', value_parser = parse_output_clear_field)]
    pub clear: Vec<OutputClearTarget>,
}

impl HdrOutputSetArgs {
    /// Converts these arguments into an [`OutputHdrPatch`].
    #[must_use]
    pub fn to_patch(&self) -> OutputHdrPatch {
        let mut patch = OutputHdrPatch {
            peak_luminance_nits: self.peak_nits,
            max_frame_avg_luminance_nits: self.max_fall,
            min_luminance_nits: self.min_nits,
            output_max_nits_clamp: self.peak_cap,
            hdr_metadata_mode: self.metadata_mode.map(Into::into),
            output_bpc: self.bpc,
            global_hdr_luminance_scale: self.brightness_scale,
            desktop_sdr_white_nits: self.desktop_white_nits,
            link_desktop_to_sdr_default: self.link_desktop,
            force_hdr_capable: self.force_capable,
            sdr_defaults: self.sdr.to_patch(),
            hdr_defaults: self.hdr.to_patch(),
            clear_fields: Vec::new(),
            ..OutputHdrPatch::default()
        };
        for target in &self.clear {
            match *target {
                OutputClearTarget::Output(field) => push_unique(&mut patch.clear_fields, field),
                OutputClearTarget::SdrDefault(field) => push_unique(
                    &mut patch
                        .sdr_defaults
                        .get_or_insert_with(SdrToHdrPatch::default)
                        .clear_fields,
                    field,
                ),
                OutputClearTarget::HdrDefault(field) => push_unique(
                    &mut patch
                        .hdr_defaults
                        .get_or_insert_with(HdrContentPatch::default)
                        .clear_fields,
                    field,
                ),
            }
        }
        patch
    }
}

/// Arguments for `kylverctl hdr capture set`.
#[derive(Debug, Clone, PartialEq, Args)]
pub struct HdrCaptureSetArgs {
    /// Screenshot emission mode on HDR outputs (`both`, `sdr-only`, or `hdr-only`).
    #[arg(long = "screenshot-mode", value_enum)]
    pub screenshot_mode: Option<ScreenshotModeArg>,

    /// Native compositor video recording color mode (`sdr`, `hdr10`, or `auto`).
    #[arg(long = "recording-mode", value_enum)]
    pub recording_mode: Option<RecordingModeArg>,

    /// SDR tone-map reference white for HDR captures (`80.0..=600.0` or `auto`).
    #[arg(long = "sdr-tonemap-white", value_name = "NITS|auto", allow_hyphen_values = true, value_parser = parse_desktop_white_or_auto)]
    pub sdr_tonemap_white: Option<ClearableF32>,

    /// Bypass SDR -> HDR boost when capturing/streaming an isolated SDR window (`true`/`false`).
    #[arg(long = "bypass-sdr-window", value_name = "BOOL", value_parser = parse_cli_bool)]
    pub bypass_sdr_window: Option<bool>,
}

impl HdrCaptureSetArgs {
    /// Converts these arguments into a [`CaptureHdrPatch`].
    #[must_use]
    pub fn to_patch(&self) -> CaptureHdrPatch {
        CaptureHdrPatch {
            screenshot_mode: self.screenshot_mode.map(Into::into),
            recording_color_mode: self.recording_mode.map(Into::into),
            sdr_tonemap_white_nits: self.sdr_tonemap_white,
            bypass_sdr_to_hdr_on_window_capture: self.bypass_sdr_window,
        }
    }
}

/// Arguments for `kylverctl hdr rules upsert` (either JSON/file payload or explicit flags).
#[derive(Debug, Clone, PartialEq, Args)]
pub struct HdrRuleUpsertArgs {
    /// Inline JSON representation of a [`WindowHdrRule`].
    #[arg(
        long = "rule-json",
        value_name = "JSON",
        conflicts_with_all = [
            "file", "id", "label", "enabled", "app_id", "app_id_glob", "title", "title_glob",
            "output_name", "output_serial",
            "sdr_white", "eotf", "sdr_black_level", "sdr_contrast", "sdr_saturation", "gamut",
            "gamut_expansion", "itm", "itm_peak", "itm_knee", "itm_strength",
            "exposure_ev", "target_peak", "tone_map", "rolloff_knee", "midtone_gamma",
            "hdr_black_level", "hdr_saturation", "source_max_nits", "color_override",
        ],
        required_unless_present_any = ["file", "id"],
        value_parser = parse_window_rule_json
    )]
    pub rule_json: Option<WindowHdrRule>,

    /// Path to a JSON file containing a [`WindowHdrRule`].
    #[arg(
        long = "file",
        value_name = "PATH",
        conflicts_with_all = [
            "rule_json", "id", "label", "enabled", "app_id", "app_id_glob", "title", "title_glob",
            "output_name", "output_serial",
            "sdr_white", "eotf", "sdr_black_level", "sdr_contrast", "sdr_saturation", "gamut",
            "gamut_expansion", "itm", "itm_peak", "itm_knee", "itm_strength",
            "exposure_ev", "target_peak", "tone_map", "rolloff_knee", "midtone_gamma",
            "hdr_black_level", "hdr_saturation", "source_max_nits", "color_override",
        ],
        required_unless_present_any = ["rule_json", "id"],
        value_parser = parse_window_rule_file
    )]
    pub file: Option<WindowHdrRule>,

    /// Stable unique rule ID (e.g. `app:mpv` or `win:firefox-youtube`).
    #[arg(long = "id", value_name = "ID", required_unless_present_any = ["rule_json", "file"], value_parser = parse_non_empty)]
    pub id: Option<String>,

    /// Human-readable label shown in `kylver-settings` and the live popover.
    #[arg(long = "label", value_name = "TEXT")]
    pub label: Option<String>,

    /// Whether this rule participates in resolution (`true`/`false`, defaults to `true`).
    #[arg(long = "enabled", value_name = "BOOL", value_parser = parse_cli_bool)]
    pub enabled: Option<bool>,

    /// Exact case-insensitive `app_id` matcher.
    #[arg(
        long = "app-id",
        value_name = "PATTERN",
        conflicts_with = "app_id_glob",
        required_unless_present_any = ["rule_json", "file", "app_id_glob", "title", "title_glob"],
        value_parser = parse_non_empty
    )]
    pub app_id: Option<String>,

    /// Glob `app_id` matcher (`*`, `?`, backslash escapes).
    #[arg(long = "app-id-glob", value_name = "GLOB", value_parser = parse_non_empty)]
    pub app_id_glob: Option<String>,

    /// Optional exact case-insensitive window title matcher.
    #[arg(long = "title", value_name = "PATTERN", conflicts_with = "title_glob", value_parser = parse_non_empty)]
    pub title: Option<String>,

    /// Optional glob window title matcher (`*`, `?`, backslash escapes).
    #[arg(long = "title-glob", value_name = "GLOB", value_parser = parse_non_empty)]
    pub title_glob: Option<String>,

    /// Optional connector name output scope fallback.
    #[arg(long = "output-name", value_name = "NAME", value_parser = parse_non_empty)]
    pub output_name: Option<String>,

    /// Optional EDID serial output scope (matched ahead of `--output-name`).
    #[arg(long = "output-serial", value_name = "SERIAL", value_parser = parse_non_empty)]
    pub output_serial: Option<String>,

    /// Sparse SDR -> HDR override flags for inline rule creation.
    #[command(flatten)]
    pub sdr: SdrPatchArgs,

    /// Sparse native HDR content override flags for inline rule creation.
    #[command(flatten)]
    pub hdr: HdrPatchArgs,
}

impl HdrRuleUpsertArgs {
    /// Builds the [`WindowHdrRule`] from either JSON/file input or explicit matcher/patch flags.
    #[must_use]
    pub fn to_rule(&self) -> WindowHdrRule {
        if let Some(ref rule) = self.rule_json {
            return rule.clone();
        }
        if let Some(ref rule) = self.file {
            return rule.clone();
        }
        let app_id = match (&self.app_id, &self.app_id_glob) {
            (Some(exact), _) => MatchPattern::Exact(exact.clone()),
            (None, Some(glob)) => MatchPattern::Glob(glob.clone()),
            (None, None) => MatchPattern::Glob("*".to_owned()),
        };
        let title = match (&self.title, &self.title_glob) {
            (Some(exact), _) => Some(MatchPattern::Exact(exact.clone())),
            (None, Some(glob)) => Some(MatchPattern::Glob(glob.clone())),
            (None, None) => None,
        };
        WindowHdrRule {
            id: self.id.clone().unwrap_or_default(),
            label: self.label.clone().unwrap_or_default(),
            enabled: self.enabled.unwrap_or(true),
            matcher: WindowHdrMatcher {
                app_id,
                title,
                output_name: self.output_name.clone(),
                output_serial: self.output_serial.clone(),
            },
            sdr: self.sdr.to_patch().unwrap_or_default(),
            hdr: self.hdr.to_patch().unwrap_or_default(),
            session_gen: 0,
        }
    }
}

fn push_unique<T: PartialEq>(items: &mut Vec<T>, item: T) {
    if !items.contains(&item) {
        items.push(item);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CalibrationEncodingArg {
    #[value(name = "pq-bt2020")]
    PqBt2020,
    #[value(name = "linear-bt2020-nits")]
    LinearBt2020Nits,
    #[value(name = "sdr-rgb")]
    SdrRgb,
}

impl From<CalibrationEncodingArg> for CalibrationPatchEncoding {
    fn from(value: CalibrationEncodingArg) -> Self {
        match value {
            CalibrationEncodingArg::PqBt2020 => Self::PqBt2020,
            CalibrationEncodingArg::LinearBt2020Nits => Self::LinearBt2020Nits,
            CalibrationEncodingArg::SdrRgb => Self::SdrRgb,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CalibrationModeArg {
    #[value(name = "hdr10-pq", alias = "hdr")]
    Hdr10Pq,
    #[value(name = "sdr-rgb", alias = "sdr")]
    SdrRgb,
}

impl From<CalibrationModeArg> for CalibrationTargetMode {
    fn from(value: CalibrationModeArg) -> Self {
        match value {
            CalibrationModeArg::Hdr10Pq => Self::Hdr10Pq,
            CalibrationModeArg::SdrRgb => Self::SdrRgb,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ColprofModeArg {
    #[value(name = "xyz-clut")]
    XyzClut,
    #[value(name = "xyz-clut-diagnostic")]
    XyzClutDiagnostic,
    #[value(name = "shaper-matrix")]
    ShaperMatrix,
}

impl From<ColprofModeArg> for ColprofMode {
    fn from(value: ColprofModeArg) -> Self {
        match value {
            ColprofModeArg::XyzClut => Self::XyzClutFallbackMatrix,
            ColprofModeArg::XyzClutDiagnostic => Self::XyzClutDiagnostic,
            ColprofModeArg::ShaperMatrix => Self::ShaperMatrixSdr,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Args)]
pub struct HdrCalibrationPatchArgs {
    #[arg(long = "output", value_name = "NAME", value_parser = parse_non_empty)]
    pub output: String,

    #[arg(long = "session-id", value_name = "ID")]
    pub session_id: u64,

    #[arg(long = "encoding", value_enum)]
    pub encoding: CalibrationEncodingArg,

    #[arg(long = "rgb", value_name = "R,G,B", allow_hyphen_values = true, value_parser = parse_rgb_triplet)]
    pub rgb: [f32; 3],

    #[arg(long = "surround", value_name = "R,G,B", allow_hyphen_values = true, default_value = "0,0,0", value_parser = parse_rgb_triplet)]
    pub surround: [f32; 3],

    #[arg(long = "area", value_name = "FRACTION", allow_hyphen_values = true, default_value_t = DEFAULT_PATCH_WINDOW_AREA_FRACTION, value_parser = parse_patch_area)]
    pub area: f32,

    #[arg(long = "ttl-secs", value_name = "SECS", allow_hyphen_values = true, default_value_t = DEFAULT_PATCH_TTL_SECS, value_parser = parse_patch_ttl_secs)]
    pub ttl_secs: u32,

    #[arg(long = "apply-lut")]
    pub apply_lut: bool,
}

#[derive(Debug, Clone, PartialEq, Args)]
pub struct HdrCalibrationRunArgs {
    #[arg(long = "output", value_name = "NAME", value_parser = parse_non_empty)]
    pub output: String,

    #[arg(long = "mode", value_enum, default_value_t = CalibrationModeArg::Hdr10Pq)]
    pub mode: CalibrationModeArg,

    #[arg(long = "preset", value_name = "SLUG", value_parser = parse_non_empty)]
    pub preset: Option<String>,

    #[arg(long = "session-id", value_name = "ID", default_value_t = 1)]
    pub session_id: u64,

    #[arg(long = "area", value_name = "FRACTION", allow_hyphen_values = true, default_value_t = DEFAULT_PATCH_WINDOW_AREA_FRACTION, value_parser = parse_patch_area)]
    pub area: f32,

    #[arg(long = "ttl-secs", value_name = "SECS", allow_hyphen_values = true, default_value_t = DEFAULT_PATCH_TTL_SECS, value_parser = parse_patch_ttl_secs)]
    pub ttl_secs: u32,

    #[arg(long = "settle-ms", value_name = "MS", value_parser = parse_settle_ms)]
    pub settle_ms: Option<u64>,

    #[arg(long = "reading-timeout-secs", value_name = "SECS", default_value_t = DEFAULT_READING_TIMEOUT_SECS, value_parser = parse_reading_timeout_secs)]
    pub reading_timeout_secs: u64,

    #[arg(long = "display-type", value_name = "CODE", value_parser = parse_non_empty)]
    pub display_type: Option<String>,

    #[arg(long = "ccss", value_name = "PATH")]
    pub ccss: Option<PathBuf>,

    #[arg(long = "skip-initial-cal")]
    pub skip_initial_cal: bool,

    #[arg(long = "probe")]
    pub probe: bool,
}

impl HdrCalibrationRunArgs {
    #[must_use]
    pub fn to_run_config(&self) -> CalibrationRunConfig {
        let mode: CalibrationTargetMode = self.mode.into();
        let default_settle = match mode {
            CalibrationTargetMode::Hdr10Pq => DEFAULT_HDR_SETTLE_MS,
            CalibrationTargetMode::SdrRgb => DEFAULT_SDR_SETTLE_MS,
        };
        CalibrationRunConfig {
            output: self.output.clone(),
            mode,
            preset_slug: self.preset.clone(),
            session_id: self.session_id,
            area_fraction: self.area,
            ttl_secs: self.ttl_secs,
            settle_ms: self.settle_ms.unwrap_or(default_settle),
            reading_timeout_secs: self.reading_timeout_secs,
            probe_first: self.probe,
            spotread: SpotSessionConfig {
                display_type: self.display_type.clone(),
                ccss_path: self.ccss.clone(),
                skip_initial_calibration: self.skip_initial_cal,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Args)]
pub struct HdrCalibrateArgs {
    #[command(flatten)]
    pub run: HdrCalibrationRunArgs,

    #[arg(long = "out-base", value_name = "PATH")]
    pub out_base: PathBuf,

    #[arg(long = "colprof-mode", value_enum, default_value_t = ColprofModeArg::XyzClut)]
    pub colprof_mode: ColprofModeArg,

    #[arg(long = "source-profile", value_name = "ICM")]
    pub source_profile: Option<PathBuf>,

    #[arg(long = "lut-size", value_name = "33|65", default_value_t = 33, value_parser = parse_lut_size)]
    pub lut_size: u32,

    #[arg(long = "bt1886-black-point")]
    pub bt1886_black_point: bool,

    #[arg(long = "ti3-only")]
    pub ti3_only: bool,
}

impl HdrCalibrateArgs {
    #[must_use]
    pub fn to_job(&self) -> CalibrateJob {
        CalibrateJob {
            run: self.run.to_run_config(),
            out_base: self.out_base.clone(),
            colprof_mode: self.colprof_mode.into(),
            source_profile: self.source_profile.clone(),
            lut_size: self.lut_size,
            bt1886_black_point: self.bt1886_black_point,
            skip_tools: self.ti3_only,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Args)]
pub struct HdrVerifyArgs {
    #[command(flatten)]
    pub run: HdrCalibrationRunArgs,
}
