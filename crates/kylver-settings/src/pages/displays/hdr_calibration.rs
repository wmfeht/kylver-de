// SPDX-License-Identifier: MIT

use kylver_tokens::hdr::{CalibrationTargetMode, calibration_preset_by_slug};

use crate::host::{CalibrationPatchSetRequest, CalibrationPreflightReport};

#[path = "hdr_calibration_types.rs"]
mod types;
pub use types::*;

const PATCH_TTL_SECS: u32 = 10;

#[must_use]
pub fn reduce(
    state: CalibrationWizardState,
    event: CalibrationEvent,
) -> (CalibrationWizardState, Vec<CalibrationEffect>) {
    match event {
        CalibrationEvent::Start {
            output,
            hdr_enabled,
            session_id,
        } => reduce_start(state, output, hdr_enabled, session_id),
        CalibrationEvent::Cancel
        | CalibrationEvent::WindowClosed
        | CalibrationEvent::DiscardProfile
        | CalibrationEvent::DismissError => to_idle(state),
        CalibrationEvent::OutputDisconnected { output } => reduce_disconnect(state, &output),
        CalibrationEvent::OutputModeChanged {
            output,
            hdr_enabled,
        } => reduce_mode_change(state, &output, hdr_enabled),
        CalibrationEvent::Fail {
            reason,
            recoverable,
        }
        | CalibrationEvent::PreflightFailed {
            reason,
            recoverable,
        } => to_error(state, reason, recoverable),
        CalibrationEvent::Retry => reduce_retry(state),
        CalibrationEvent::PreflightComplete(report) => reduce_preflight_complete(state, report),
        other => reduce_active_event(state, other),
    }
}

fn reduce_start(
    prev: CalibrationWizardState,
    output: String,
    hdr_enabled: bool,
    session_id: u64,
) -> (CalibrationWizardState, Vec<CalibrationEffect>) {
    let mut effects = teardown_effects(&prev);
    effects.push(CalibrationEffect::RunPreflight {
        output: output.clone(),
    });
    let next = CalibrationWizardState {
        output: Some(output),
        session_id,
        output_hdr_enabled: hdr_enabled,
        phase: CalibrationPhase::PreflightCheck { report: None },
    };
    (next, effects)
}

fn reduce_disconnect(
    state: CalibrationWizardState,
    output: &str,
) -> (CalibrationWizardState, Vec<CalibrationEffect>) {
    if state.is_active() && state.output.as_deref() == Some(output) {
        return to_idle(state);
    }
    (state, Vec::new())
}

fn should_abort_on_mode_change(
    state: &CalibrationWizardState,
    output: &str,
    hdr_enabled: bool,
) -> bool {
    let same_output = state.output.as_deref() == Some(output);
    let in_error = matches!(state.phase, CalibrationPhase::Error(_));
    state.is_active() && !in_error && same_output && state.output_hdr_enabled != hdr_enabled
}

fn reduce_mode_change(
    state: CalibrationWizardState,
    output: &str,
    hdr_enabled: bool,
) -> (CalibrationWizardState, Vec<CalibrationEffect>) {
    if should_abort_on_mode_change(&state, output, hdr_enabled) {
        return to_error(
            state,
            format!("Output `{output}` HDR mode changed during calibration"),
            true,
        );
    }
    (state, Vec::new())
}

fn reduce_retry(state: CalibrationWizardState) -> (CalibrationWizardState, Vec<CalibrationEffect>) {
    let Some(output) = state.output.clone() else {
        return to_idle(state);
    };
    let mut effects = teardown_effects(&state);
    effects.push(CalibrationEffect::RunPreflight {
        output: output.clone(),
    });
    let next = CalibrationWizardState {
        output: Some(output),
        session_id: state.session_id.saturating_add(1),
        output_hdr_enabled: state.output_hdr_enabled,
        phase: CalibrationPhase::PreflightCheck { report: None },
    };
    (next, effects)
}

fn reduce_preflight_complete(
    mut state: CalibrationWizardState,
    report: CalibrationPreflightReport,
) -> (CalibrationWizardState, Vec<CalibrationEffect>) {
    if !matches!(state.phase, CalibrationPhase::PreflightCheck { .. }) {
        return (state, Vec::new());
    }
    if !report.tools.all_present() {
        let missing = report.tools.missing().join(", ");
        return to_error(state, format!("Missing ArgyllCMS tools: {missing}"), true);
    }
    if !report.sensor.connected {
        let detail = if report.sensor.detail.trim().is_empty() {
            "No colorimeter detected".to_owned()
        } else {
            report.sensor.detail
        };
        return to_error(state, detail, true);
    }
    let mode = if report.hdr_enabled {
        CalibrationTargetMode::Hdr10Pq
    } else {
        CalibrationTargetMode::SdrRgb
    };
    state.output_hdr_enabled = report.hdr_enabled;
    state.phase = CalibrationPhase::SelectCorrection {
        preflight: report,
        selection: CalibrationSelection::for_mode(mode),
    };
    (state, Vec::new())
}

fn reduce_active_event(
    state: CalibrationWizardState,
    event: CalibrationEvent,
) -> (CalibrationWizardState, Vec<CalibrationEffect>) {
    match event {
        CalibrationEvent::SelectTargetMode(_)
        | CalibrationEvent::SelectDisplayType(_)
        | CalibrationEvent::SelectCcss { .. }
        | CalibrationEvent::SelectPatchPreset { .. }
        | CalibrationEvent::SelectWindowArea(_)
        | CalibrationEvent::SelectLutSize(_)
        | CalibrationEvent::SelectTetrahedral(_)
        | CalibrationEvent::ContinueToHardwareAdjust => reduce_selection_event(state, event),
        CalibrationEvent::HardwareReading(_)
        | CalibrationEvent::ToggleChecklist { .. }
        | CalibrationEvent::ConfirmHardwareAdjust { .. } => reduce_hardware_event(state, event),
        CalibrationEvent::MeasureProgress(_)
        | CalibrationEvent::MeasureComplete { .. }
        | CalibrationEvent::ComputeComplete { .. }
        | CalibrationEvent::VerifyProgress(_)
        | CalibrationEvent::VerifyComplete(_) => reduce_sweep_event(state, event),
        CalibrationEvent::ActivateProfile => reduce_activate(state),
        _ => (state, Vec::new()),
    }
}

fn reduce_selection_event(
    mut state: CalibrationWizardState,
    event: CalibrationEvent,
) -> (CalibrationWizardState, Vec<CalibrationEffect>) {
    let CalibrationPhase::SelectCorrection { selection, .. } = &mut state.phase else {
        return (state, Vec::new());
    };
    match event {
        CalibrationEvent::SelectTargetMode(mode) => {
            let defaults = CalibrationSelection::for_mode(mode);
            selection.target_mode = mode;
            selection.patch_preset_slug = defaults.patch_preset_slug;
            selection.verify_preset_slug = defaults.verify_preset_slug;
            (state, Vec::new())
        }
        CalibrationEvent::SelectDisplayType(display_type) => {
            selection.display_type = display_type.filter(|s| !s.trim().is_empty());
            (state, Vec::new())
        }
        CalibrationEvent::SelectCcss { name, path } => {
            selection.ccss_name = name;
            selection.ccss_path = path;
            (state, Vec::new())
        }
        CalibrationEvent::SelectPatchPreset { slug } => {
            if calibration_preset_by_slug(&slug).is_some() {
                selection.patch_preset_slug = slug;
            }
            (state, Vec::new())
        }
        CalibrationEvent::SelectWindowArea(area) => {
            selection.window_area = area;
            (state, Vec::new())
        }
        CalibrationEvent::SelectLutSize(size) => {
            selection.lut_size = size;
            (state, Vec::new())
        }
        CalibrationEvent::SelectTetrahedral(enabled) => {
            selection.tetrahedral = enabled;
            (state, Vec::new())
        }
        CalibrationEvent::ContinueToHardwareAdjust => {
            let selection = selection.clone();
            let effects = white_patch_effect(&state, &selection);
            state.phase = CalibrationPhase::HardwareAdjust {
                selection,
                adjust: HardwareAdjustState::default(),
            };
            (state, effects)
        }
        _ => (state, Vec::new()),
    }
}

fn reduce_hardware_event(
    mut state: CalibrationWizardState,
    event: CalibrationEvent,
) -> (CalibrationWizardState, Vec<CalibrationEffect>) {
    let CalibrationPhase::HardwareAdjust { selection, adjust } = &mut state.phase else {
        return (state, Vec::new());
    };
    match event {
        CalibrationEvent::HardwareReading(reading) => {
            adjust.rgb_gain_balance = reading.rgb_gain_balance;
            adjust.cct_k = reading.cct_k;
            adjust.luminance_nits = reading.luminance_nits;
            adjust.dtm_warning = reading.dtm_warning;
            (state, Vec::new())
        }
        CalibrationEvent::ToggleChecklist {
            dtm_disabled,
            hgig_enabled,
            true_black_enabled,
        } => {
            if let Some(v) = dtm_disabled {
                adjust.dtm_disabled_confirmed = v;
            }
            if let Some(v) = hgig_enabled {
                adjust.hgig_confirmed = v;
            }
            if let Some(v) = true_black_enabled {
                adjust.true_black_confirmed = v;
            }
            (state, Vec::new())
        }
        CalibrationEvent::ConfirmHardwareAdjust { total_patches } => {
            let selection = selection.clone();
            let progress = initial_progress(&selection.patch_preset_slug, total_patches);
            let mut effects = vec![CalibrationEffect::InhibitIdle(true)];
            if let Some(patch) =
                PatchTarget::from_state(&state, &selection).request(progress.target_rgb, false)
            {
                effects.push(CalibrationEffect::SetPatch(patch));
            }
            state.phase = CalibrationPhase::Measuring {
                selection,
                progress,
            };
            (state, effects)
        }
        _ => (state, Vec::new()),
    }
}

fn reduce_sweep_event(
    mut state: CalibrationWizardState,
    event: CalibrationEvent,
) -> (CalibrationWizardState, Vec<CalibrationEffect>) {
    match event {
        CalibrationEvent::MeasureProgress(next) => reduce_progress_event(state, next, false),
        CalibrationEvent::VerifyProgress(next) => reduce_progress_event(state, next, true),
        CalibrationEvent::MeasureComplete { stage } => {
            let CalibrationPhase::Measuring { selection, .. } = &state.phase else {
                return (state, Vec::new());
            };
            let selection = selection.clone();
            let effects = clear_patch_effects(&state);
            state.phase = CalibrationPhase::Computing { selection, stage };
            (state, effects)
        }
        CalibrationEvent::ComputeComplete {
            total_verify_patches,
        } => {
            let CalibrationPhase::Computing { selection, .. } = &state.phase else {
                return (state, Vec::new());
            };
            let selection = selection.clone();
            let progress = initial_progress(&selection.verify_preset_slug, total_verify_patches);
            let effects = patch_effect_from_target(
                PatchTarget::from_state(&state, &selection),
                &progress,
                true,
            );
            state.phase = CalibrationPhase::Verifying {
                selection,
                progress,
            };
            (state, effects)
        }
        CalibrationEvent::VerifyComplete(review) => {
            let CalibrationPhase::Verifying { selection, .. } = &state.phase else {
                return (state, Vec::new());
            };
            let selection = selection.clone();
            let mut effects = clear_patch_effects(&state);
            effects.push(CalibrationEffect::InhibitIdle(false));
            state.phase = CalibrationPhase::ReviewAndActivate { selection, review };
            (state, effects)
        }
        _ => (state, Vec::new()),
    }
}

fn reduce_progress_event(
    mut state: CalibrationWizardState,
    next_progress: SweepProgress,
    apply_lut: bool,
) -> (CalibrationWizardState, Vec<CalibrationEffect>) {
    let slot = match (&mut state.phase, apply_lut) {
        (
            CalibrationPhase::Measuring {
                selection,
                progress,
            },
            false,
        )
        | (
            CalibrationPhase::Verifying {
                selection,
                progress,
            },
            true,
        ) => (selection, progress),
        _ => return (state, Vec::new()),
    };
    *slot.1 = next_progress;
    let target = PatchTarget {
        output: state.output.as_deref(),
        session_id: state.session_id,
        selection: slot.0,
    };
    let effects = patch_effect_from_target(target, slot.1, apply_lut);
    (state, effects)
}

fn reduce_activate(
    state: CalibrationWizardState,
) -> (CalibrationWizardState, Vec<CalibrationEffect>) {
    let CalibrationPhase::ReviewAndActivate { selection, review } = &state.phase else {
        return (state, Vec::new());
    };
    let mut effects = teardown_effects(&state);
    if let Some(output) = state.output.clone() {
        effects.push(CalibrationEffect::ActivateProfile {
            output: output.clone(),
            target_mode: selection.target_mode,
            profile_path: review.profile_path.clone(),
            ccss: selection.ccss_name.clone(),
            tetrahedral: selection.tetrahedral,
            summary: review.after.clone(),
        });
        effects.push(CalibrationEffect::ReloadCalibration {
            output: output.clone(),
        });
        effects.push(CalibrationEffect::RefreshCalibrationStatus { output });
    }
    (CalibrationWizardState::default(), effects)
}

fn to_idle(state: CalibrationWizardState) -> (CalibrationWizardState, Vec<CalibrationEffect>) {
    let effects = teardown_effects(&state);
    (CalibrationWizardState::default(), effects)
}

fn to_error(
    state: CalibrationWizardState,
    reason: String,
    recoverable: bool,
) -> (CalibrationWizardState, Vec<CalibrationEffect>) {
    let last_step = state.step_kind();
    let effects = teardown_effects(&state);
    let next = CalibrationWizardState {
        output: state.output,
        session_id: state.session_id,
        output_hdr_enabled: state.output_hdr_enabled,
        phase: CalibrationPhase::Error(CalibrationErrorState {
            reason,
            recoverable,
            last_step,
        }),
    };
    (next, effects)
}

fn teardown_effects(state: &CalibrationWizardState) -> Vec<CalibrationEffect> {
    let mut effects = clear_patch_effects(state);
    if state.holds_idle_inhibition() {
        effects.push(CalibrationEffect::InhibitIdle(false));
    }
    effects
}

fn clear_patch_effects(state: &CalibrationWizardState) -> Vec<CalibrationEffect> {
    state
        .output
        .clone()
        .map(|output| {
            vec![CalibrationEffect::ClearPatch {
                output,
                session_id: state.session_id,
            }]
        })
        .unwrap_or_default()
}

struct PatchTarget<'a> {
    output: Option<&'a str>,
    session_id: u64,
    selection: &'a CalibrationSelection,
}

impl<'a> PatchTarget<'a> {
    fn from_state(state: &'a CalibrationWizardState, selection: &'a CalibrationSelection) -> Self {
        Self {
            output: state.output.as_deref(),
            session_id: state.session_id,
            selection,
        }
    }

    fn request(
        self,
        rgb: [f32; 3],
        apply_calibration_lut: bool,
    ) -> Option<CalibrationPatchSetRequest> {
        Some(CalibrationPatchSetRequest {
            output: self.output?.to_owned(),
            session_id: self.session_id,
            encoding: self.selection.patch_encoding(),
            rgb,
            surround_rgb: [0.0, 0.0, 0.0],
            window_area_fraction: self.selection.window_area.as_fraction(),
            apply_calibration_lut,
            ttl_secs: PATCH_TTL_SECS,
        })
    }
}

fn white_patch_effect(
    state: &CalibrationWizardState,
    selection: &CalibrationSelection,
) -> Vec<CalibrationEffect> {
    let white = match selection.target_mode {
        CalibrationTargetMode::Hdr10Pq => [0.7518, 0.7518, 0.7518],
        CalibrationTargetMode::SdrRgb => [1.0, 1.0, 1.0],
    };
    PatchTarget::from_state(state, selection)
        .request(white, false)
        .map(|req| vec![CalibrationEffect::SetPatch(req)])
        .unwrap_or_default()
}

fn patch_effect_from_target(
    target: PatchTarget<'_>,
    progress: &SweepProgress,
    apply_calibration_lut: bool,
) -> Vec<CalibrationEffect> {
    target
        .request(progress.target_rgb, apply_calibration_lut)
        .map(|req| vec![CalibrationEffect::SetPatch(req)])
        .unwrap_or_default()
}

fn initial_progress(preset_slug: &str, fallback_total: usize) -> SweepProgress {
    let preset = calibration_preset_by_slug(preset_slug);
    let total = if fallback_total > 0 {
        fallback_total
    } else {
        preset.as_ref().map_or(0, |p| p.patches.len())
    };
    let (current_patch_id, target_rgb) = preset
        .and_then(|p| p.patches.into_iter().next())
        .map_or_else(
            || ("patch-00".to_owned(), [0.0, 0.0, 0.0]),
            |patch| (patch.id, patch.rgb),
        );
    SweepProgress {
        completed: 0,
        total,
        current_patch_id,
        target_rgb,
        last_measured_xyz: None,
        eta_secs: 0,
    }
}
