// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_protocol::ipc::CalibrationPatchEncoding;
use kylver_services::calibration::{LutSize, VerificationSummary};
use kylver_tokens::hdr::{
    CalibrationPresetKind, CalibrationTargetMode, DEFAULT_PATCH_WINDOW_AREA_FRACTION,
    default_calibration_preset,
};

use crate::host::{CalibrationPatchSetRequest, CalibrationPreflightReport};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CalibrationWindowArea {
    Pct5,
    #[default]
    Pct10,
    Pct18,
}

impl CalibrationWindowArea {
    #[must_use]
    pub const fn as_fraction(self) -> f32 {
        match self {
            Self::Pct5 => 0.05,
            Self::Pct10 => DEFAULT_PATCH_WINDOW_AREA_FRACTION,
            Self::Pct18 => 0.18,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pct5 => "5%",
            Self::Pct10 => "10%",
            Self::Pct18 => "18%",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CalibrationLutOption {
    #[default]
    Size33,
    Size65,
}

impl CalibrationLutOption {
    #[must_use]
    pub const fn to_service(self) -> LutSize {
        match self {
            Self::Size33 => LutSize::Size33,
            Self::Size65 => LutSize::Size65,
        }
    }

    #[must_use]
    pub const fn as_u32(self) -> u32 {
        self.to_service().as_u32()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalibrationStepKind {
    Idle,
    PreflightCheck,
    SelectCorrection,
    HardwareAdjust,
    Measuring,
    Computing,
    Verifying,
    ReviewAndActivate,
    Error,
}

impl CalibrationStepKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::PreflightCheck => "Preflight",
            Self::SelectCorrection => "Correction",
            Self::HardwareAdjust => "Adjust",
            Self::Measuring => "Measure",
            Self::Computing => "Compute",
            Self::Verifying => "Verify",
            Self::ReviewAndActivate => "Review",
            Self::Error => "Error",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CalibrationSelection {
    pub target_mode: CalibrationTargetMode,
    pub display_type: Option<String>,
    pub ccss_path: Option<PathBuf>,
    pub ccss_name: Option<String>,
    pub patch_preset_slug: String,
    pub verify_preset_slug: String,
    pub window_area: CalibrationWindowArea,
    pub lut_size: CalibrationLutOption,
    pub tetrahedral: bool,
}

impl Default for CalibrationSelection {
    fn default() -> Self {
        Self::for_mode(CalibrationTargetMode::Hdr10Pq)
    }
}

impl CalibrationSelection {
    #[must_use]
    pub fn for_mode(target_mode: CalibrationTargetMode) -> Self {
        let profile = default_calibration_preset(target_mode, CalibrationPresetKind::Profiling);
        let verify = default_calibration_preset(target_mode, CalibrationPresetKind::Verification);
        Self {
            target_mode,
            display_type: None,
            ccss_path: None,
            ccss_name: None,
            patch_preset_slug: profile.slug,
            verify_preset_slug: verify.slug,
            window_area: CalibrationWindowArea::Pct10,
            lut_size: CalibrationLutOption::Size33,
            tetrahedral: false,
        }
    }

    #[must_use]
    pub const fn patch_encoding(&self) -> CalibrationPatchEncoding {
        match self.target_mode {
            CalibrationTargetMode::Hdr10Pq => CalibrationPatchEncoding::PqBt2020,
            CalibrationTargetMode::SdrRgb => CalibrationPatchEncoding::SdrRgb,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HardwareAdjustState {
    pub rgb_gain_balance: Option<[f32; 3]>,
    pub cct_k: Option<f32>,
    pub luminance_nits: Option<f32>,
    pub dtm_warning: bool,
    pub dtm_disabled_confirmed: bool,
    pub hgig_confirmed: bool,
    pub true_black_confirmed: bool,
}

impl HardwareAdjustState {
    #[must_use]
    pub const fn checklist_complete(&self, target_mode: CalibrationTargetMode) -> bool {
        let hgig_ok = match target_mode {
            CalibrationTargetMode::Hdr10Pq => self.hgig_confirmed,
            CalibrationTargetMode::SdrRgb => true,
        };
        self.dtm_disabled_confirmed && hgig_ok && self.true_black_confirmed
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SweepProgress {
    pub completed: usize,
    pub total: usize,
    pub current_patch_id: String,
    pub target_rgb: [f32; 3],
    pub last_measured_xyz: Option<[f32; 3]>,
    pub eta_secs: u32,
}

impl SweepProgress {
    #[must_use]
    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            return 0.0;
        }
        (self.completed as f32 / self.total as f32).clamp(0.0, 1.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalibrationErrorState {
    pub reason: String,
    pub recoverable: bool,
    pub last_step: CalibrationStepKind,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CalibrationReviewData {
    pub profile_path: String,
    pub lut_size: usize,
    pub before: Option<VerificationSummary>,
    pub after: VerificationSummary,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum CalibrationPhase {
    #[default]
    Idle,
    PreflightCheck {
        report: Option<CalibrationPreflightReport>,
    },
    SelectCorrection {
        preflight: CalibrationPreflightReport,
        selection: CalibrationSelection,
    },
    HardwareAdjust {
        selection: CalibrationSelection,
        adjust: HardwareAdjustState,
    },
    Measuring {
        selection: CalibrationSelection,
        progress: SweepProgress,
    },
    Computing {
        selection: CalibrationSelection,
        stage: String,
    },
    Verifying {
        selection: CalibrationSelection,
        progress: SweepProgress,
    },
    ReviewAndActivate {
        selection: CalibrationSelection,
        review: CalibrationReviewData,
    },
    Error(CalibrationErrorState),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CalibrationWizardState {
    pub output: Option<String>,
    pub session_id: u64,
    pub output_hdr_enabled: bool,
    pub phase: CalibrationPhase,
}

impl CalibrationWizardState {
    #[must_use]
    pub const fn is_active(&self) -> bool {
        !matches!(self.phase, CalibrationPhase::Idle)
    }

    #[must_use]
    pub const fn holds_idle_inhibition(&self) -> bool {
        matches!(
            self.phase,
            CalibrationPhase::Measuring { .. }
                | CalibrationPhase::Computing { .. }
                | CalibrationPhase::Verifying { .. }
        )
    }

    #[must_use]
    pub fn is_mutation_locked(&self, output: Option<&str>) -> bool {
        let sweep_active = matches!(
            self.phase,
            CalibrationPhase::Measuring { .. } | CalibrationPhase::Verifying { .. }
        );
        if !sweep_active {
            return false;
        }
        match (output, self.output.as_deref()) {
            (None, _) => true,
            (Some(target), Some(active)) => target == active,
            (Some(_), None) => false,
        }
    }

    #[must_use]
    pub const fn step_kind(&self) -> CalibrationStepKind {
        match self.phase {
            CalibrationPhase::Idle => CalibrationStepKind::Idle,
            CalibrationPhase::PreflightCheck { .. } => CalibrationStepKind::PreflightCheck,
            CalibrationPhase::SelectCorrection { .. } => CalibrationStepKind::SelectCorrection,
            CalibrationPhase::HardwareAdjust { .. } => CalibrationStepKind::HardwareAdjust,
            CalibrationPhase::Measuring { .. } => CalibrationStepKind::Measuring,
            CalibrationPhase::Computing { .. } => CalibrationStepKind::Computing,
            CalibrationPhase::Verifying { .. } => CalibrationStepKind::Verifying,
            CalibrationPhase::ReviewAndActivate { .. } => CalibrationStepKind::ReviewAndActivate,
            CalibrationPhase::Error(_) => CalibrationStepKind::Error,
        }
    }

    #[must_use]
    pub fn active_output(&self) -> Option<&str> {
        self.output.as_deref()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CalibrationEvent {
    Start {
        output: String,
        hdr_enabled: bool,
        session_id: u64,
    },
    PreflightComplete(CalibrationPreflightReport),
    PreflightFailed {
        reason: String,
        recoverable: bool,
    },
    SelectTargetMode(CalibrationTargetMode),
    SelectDisplayType(Option<String>),
    SelectCcss {
        name: Option<String>,
        path: Option<PathBuf>,
    },
    SelectPatchPreset {
        slug: String,
    },
    SelectWindowArea(CalibrationWindowArea),
    SelectLutSize(CalibrationLutOption),
    SelectTetrahedral(bool),
    ContinueToHardwareAdjust,
    HardwareReading(HardwareAdjustState),
    ToggleChecklist {
        dtm_disabled: Option<bool>,
        hgig_enabled: Option<bool>,
        true_black_enabled: Option<bool>,
    },
    ConfirmHardwareAdjust {
        total_patches: usize,
    },
    MeasureProgress(SweepProgress),
    MeasureComplete {
        stage: String,
    },
    ComputeComplete {
        total_verify_patches: usize,
    },
    VerifyProgress(SweepProgress),
    VerifyComplete(CalibrationReviewData),
    ActivateProfile,
    DiscardProfile,
    Cancel,
    WindowClosed,
    OutputDisconnected {
        output: String,
    },
    OutputModeChanged {
        output: String,
        hdr_enabled: bool,
    },
    Fail {
        reason: String,
        recoverable: bool,
    },
    Retry,
    DismissError,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CalibrationEffect {
    RunPreflight {
        output: String,
    },
    SetPatch(CalibrationPatchSetRequest),
    ClearPatch {
        output: String,
        session_id: u64,
    },
    ActivateProfile {
        output: String,
        target_mode: CalibrationTargetMode,
        profile_path: String,
        ccss: Option<String>,
        tetrahedral: bool,
        summary: VerificationSummary,
    },
    ReloadCalibration {
        output: String,
    },
    RefreshCalibrationStatus {
        output: String,
    },
    InhibitIdle(bool),
}
