// SPDX-License-Identifier: MIT

//! HDR IPC commands and live popover state snapshot schemas re-exported by
//! [`crate::ipc`].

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

/// Action sent to the live HDR overlay popover (`HdrPopoverSurface`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HdrPopoverAction {
    /// Toggle popover visibility.
    Toggle,
    /// Open popover (updating target window/output when already visible).
    Open,
    /// Close popover and clear A/B bypass.
    Close,
}

impl HdrPopoverAction {
    /// Returns the canonical wire string used in `kylver_shell_manager_v1.hdr_popover_command`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Toggle => "toggle",
            Self::Open => "open",
            Self::Close => "close",
        }
    }
}

/// Persistence scope for saving a window's effective HDR overrides into `hdr.toml`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HdrSaveScope {
    /// Persist as an `app_id`-scoped rule (Tier 4).
    App,
    /// Persist as a window title rule (Tier 6, or Tier 3 when `app_id` is empty).
    Window,
}

impl HdrSaveScope {
    /// Returns the canonical wire string used in `kylver_shell_manager_v1.save_window_hdr`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Window => "window",
        }
    }
}

/// Target receiving an applied built-in HDR preset via [`HdrCommand::PresetApply`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum HdrPresetTarget {
    /// Apply preset patch onto global `[defaults]`.
    Defaults,
    /// Apply preset patch onto a specific output's `sdr_defaults`/`hdr_defaults`.
    Output {
        /// Target Wayland output connector name.
        name: String,
    },
    /// Apply preset patch as a live session override onto a window.
    Window {
        /// Target 64-bit compositor window ID.
        window_id: u64,
    },
}

/// HDR inspection, live override, rule persistence, capture policy, and preset subcommands
/// dispatched via [`crate::ipc::ControlRequest::Hdr`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum HdrCommand {
    /// Return complete HDR status across outputs, defaults, capture config, and rules.
    Status,
    /// Reload `hdr.toml` from disk immediately.
    Reload,
    /// Toggle, open, or close `HdrPopoverSurface`.
    Popover {
        /// Popover action (`toggle`, `open`, or `close`).
        action: HdrPopoverAction,
        /// Optional target window ID (`None` targets focused window or empty output tab).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<u64>,
    },
    /// Inspect calibration and defaults for a single output.
    OutputGet {
        /// Wayland output connector name.
        output: String,
    },
    /// Apply a sparse [`OutputHdrPatch`] onto a single output.
    OutputSet {
        /// Wayland output connector name.
        output: String,
        /// Sparse calibration and default override patch.
        patch: OutputHdrPatch,
    },
    /// Update global `[defaults.sdr]` and/or `[defaults.hdr]`.
    DefaultsSet {
        /// Optional sparse SDR -> HDR defaults patch.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sdr: Option<SdrToHdrPatch>,
        /// Optional sparse native HDR defaults patch.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hdr: Option<HdrContentPatch>,
    },
    /// Return current `[capture]` HDR screenshot and recording configuration.
    CaptureGet,
    /// Update `[capture]` HDR screenshot and recording configuration.
    CaptureSet {
        /// Sparse capture HDR patch.
        patch: CaptureHdrPatch,
    },
    /// Inspect resolved HDR profile and provenance for a window.
    WindowGet {
        /// Optional window ID (`None` targets the focused window).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<u64>,
    },
    /// Apply a live Tier 3 session override patch to a window (zero disk I/O).
    WindowSet {
        /// Optional window ID (`None` targets the focused window).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<u64>,
        /// Optional sparse SDR -> HDR session patch.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sdr: Option<SdrToHdrPatch>,
        /// Optional sparse native HDR content session patch.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hdr: Option<HdrContentPatch>,
    },
    /// Persist a window's effective HDR overrides as an `app` or `window` rule in `hdr.toml`.
    WindowSave {
        /// Optional window ID (`None` targets the focused window).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<u64>,
        /// Rule scope (`app` or `window`).
        scope: HdrSaveScope,
        /// Optional human-readable label.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        /// Scope rule strictly to the window's current output when `true`.
        #[serde(default)]
        output_scoped: bool,
    },
    /// Clear a window's live session override and optionally delete its non-inherited saved rule.
    WindowReset {
        /// Optional window ID (`None` targets the focused window).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<u64>,
        /// Delete the active persisted rule when `true` and not inheriting from an ancestor.
        #[serde(default)]
        delete_saved: bool,
    },
    /// List all persisted `[[window_rules]]` entries.
    RuleList,
    /// Insert or update a persisted [`WindowHdrRule`] by `id`.
    RuleUpsert {
        /// Rule definition to upsert.
        rule: WindowHdrRule,
    },
    /// Delete a persisted [`WindowHdrRule`] by `id`.
    RuleDelete {
        /// Stable unique rule identifier.
        id: String,
    },
    /// List all built-in HDR presets.
    PresetList,
    /// Apply a built-in HDR preset to global defaults, an output, or a live window.
    PresetApply {
        /// Target receiving the preset patch.
        target: HdrPresetTarget,
        /// Built-in preset slug (e.g. `"default"`, `"reference"`, `"vivid"`, `"cinema"`, `"night"`).
        slug: String,
    },
    /// Toggle simulated HDR preview mode on the nested development backend.
    SimulateNested {
        /// Enable or disable simulated HDR mode.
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

/// Active 15-second compositor-authoritative HDR revert countdown payload inside
/// [`HdrPopoverStateSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HdrRevertPendingSnapshot {
    /// Connector name awaiting confirmation.
    pub output_name: String,
    /// Seconds remaining before automatic revert (`0` when cleared/reverted).
    pub remaining_secs: u8,
    /// Optional atomic validation or modeset error message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

/// Complete live HDR state snapshot pushed from the compositor to `kylver-shell` over
/// `kylver_shell_manager_v1.hdr_state_snapshot(_fd)`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HdrPopoverStateSnapshot {
    /// Locked target window ID (`None` when opened on an empty workspace).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_window_id: Option<u64>,
    /// Target window title.
    pub target_window_title: String,
    /// Target window Wayland `app_id` or X11 class.
    pub target_app_id: String,
    /// Whether the target window currently submits native HDR content.
    pub target_content_is_hdr: bool,
    /// Human-readable surface transfer function label (e.g. `"PQ"`, `"HLG"`, `"scRGB"`, `"sRGB"`).
    pub target_content_transfer: String,
    /// Human-readable surface primaries label (e.g. `"BT.2020"`, `"Display-P3"`, `"Rec.709"`).
    pub target_content_primaries: String,
    /// Surface-declared peak luminance in cd/m², if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_content_max_nits: Option<u32>,
    /// Target output connector name.
    pub output_name: String,
    /// Whether the target output supports HDR (EDID or `force_hdr_capable`).
    pub output_hdr_capable: bool,
    /// Whether binary HDR mode is enabled on the target output.
    pub output_hdr_enabled: bool,
    /// Whether 10-bit PQ HDR scanout is actively running on the target output.
    pub output_hdr_active: bool,
    /// Effective display peak luminance in cd/m².
    pub output_effective_peak_nits: u32,
    /// Raw persisted output HDR config for editing calibration controls.
    pub output_config: OutputHdrConfig,
    /// Post-invariant effective calibration applied on the target output.
    pub output_calibration: EffectiveOutputCalibration,
    /// Resolved HDR profile for `(target_window, target_output)`.
    pub resolved_window: ResolvedWindowHdr,
    /// Field override bitmask relative to Tier 1 Output Default.
    pub overridden_fields: OverriddenFieldMask,
    /// Nearest transient ancestor window title when inheriting from a parent window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_from_window_title: Option<String>,
    /// Target-dominance flags indicating which Save scopes will win after clearing session state.
    pub save_scope_availability: SaveScopeAvailability,
    /// Whether `"Delete Saved Rule"` is permitted (`false` while inheriting from an ancestor).
    pub can_delete_saved_rule: bool,
    /// Active 15-second HDR revert confirmation countdown, if pending on the target output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revert_pending: Option<HdrRevertPendingSnapshot>,
    /// Whether live before/after `Space` A/B bypass is currently engaged.
    pub ab_bypass: bool,
    /// Built-in HDR preset definitions displayed as quick-select pills.
    pub presets: Vec<HdrPreset>,
}
