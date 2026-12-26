// SPDX-License-Identifier: MIT

use kylver_tokens::hdr::{
    CaptureHdrPatch, DEFAULT_PATCH_WINDOW_AREA_FRACTION, EffectiveOutputCalibration,
    HdrContentPatch, HdrPreset, OutputHdrConfig, OutputHdrPatch, OverriddenFieldMask,
    ResolvedWindowHdr, SaveScopeAvailability, SdrToHdrPatch, WindowHdrRule,
};
use serde::{Deserialize, Serialize};

const DEFAULT_PATCH_TTL_SECS: u32 = 10;

const fn default_patch_window_area_fraction() -> f32 {
    DEFAULT_PATCH_WINDOW_AREA_FRACTION
}

const fn default_patch_ttl_secs() -> u32 {
    DEFAULT_PATCH_TTL_SECS
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CalibrationPatchEncoding {
    PqBt2020,
    LinearBt2020Nits,
    SdrRgb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HdrPopoverAction {
    Toggle,
    Open,
    Close,
}

impl HdrPopoverAction {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Toggle => "toggle",
            Self::Open => "open",
            Self::Close => "close",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HdrSaveScope {
    App,
    Window,
}

impl HdrSaveScope {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Window => "window",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum HdrPresetTarget {
    Defaults,
    Output { name: String },
    Window { window_id: u64 },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum HdrCommand {
    Status,
    Reload,
    Popover {
        action: HdrPopoverAction,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<u64>,
    },
    OutputGet {
        output: String,
    },
    OutputSet {
        output: String,
        patch: OutputHdrPatch,
    },
    DefaultsSet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sdr: Option<SdrToHdrPatch>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hdr: Option<HdrContentPatch>,
    },
    CaptureGet,
    CaptureSet {
        patch: CaptureHdrPatch,
    },
    WindowGet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<u64>,
    },
    WindowSet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sdr: Option<SdrToHdrPatch>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hdr: Option<HdrContentPatch>,
    },
    WindowSave {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<u64>,
        scope: HdrSaveScope,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default)]
        output_scoped: bool,
    },
    WindowReset {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<u64>,
        #[serde(default)]
        delete_saved: bool,
    },
    RuleList,
    RuleUpsert {
        rule: WindowHdrRule,
    },
    RuleDelete {
        id: String,
    },
    PresetList,
    PresetApply {
        target: HdrPresetTarget,
        slug: String,
    },
    SimulateNested {
        enabled: bool,
    },
    CalibrationStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    CalibrationReload {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    CalibrationPatchSet {
        output: String,
        session_id: u64,
        encoding: CalibrationPatchEncoding,
        rgb: [f32; 3],
        #[serde(default)]
        surround_rgb: [f32; 3],
        #[serde(default = "default_patch_window_area_fraction")]
        window_area_fraction: f32,
        #[serde(default)]
        apply_calibration_lut: bool,
        #[serde(default = "default_patch_ttl_secs")]
        ttl_secs: u32,
    },
    CalibrationPatchClear {
        output: String,
        session_id: u64,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HdrRevertPendingSnapshot {
    pub output_name: String,
    pub remaining_secs: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HdrPopoverStateSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_window_id: Option<u64>,
    pub target_window_title: String,
    pub target_app_id: String,
    pub target_content_is_hdr: bool,
    pub target_content_transfer: String,
    pub target_content_primaries: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_content_max_nits: Option<u32>,
    pub output_name: String,
    pub output_hdr_capable: bool,
    pub output_hdr_enabled: bool,
    pub output_hdr_active: bool,
    pub output_effective_peak_nits: u32,
    pub output_config: OutputHdrConfig,
    pub output_calibration: EffectiveOutputCalibration,
    pub resolved_window: ResolvedWindowHdr,
    pub overridden_fields: OverriddenFieldMask,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_from_window_title: Option<String>,
    pub save_scope_availability: SaveScopeAvailability,
    pub can_delete_saved_rule: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revert_pending: Option<HdrRevertPendingSnapshot>,
    pub ab_bypass: bool,
    pub presets: Vec<HdrPreset>,
}
