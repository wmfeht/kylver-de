// SPDX-License-Identifier: MIT

use kylver_tokens::hdr::{CalibrationTargetMode, ClearableF32, OutputHdrPatch};

use crate::pages::displays::hdr_calibration::{
    self, CalibrationEffect, CalibrationEvent, CalibrationWizardState,
};
use crate::state::SettingsState;

impl SettingsState {
    #[must_use]
    pub fn is_calibration_mutation_locked(&self, output: Option<&str>) -> bool {
        self.hdr.calibration_wizard.is_mutation_locked(output)
    }

    #[must_use]
    pub fn calibration_wizard(&self) -> &CalibrationWizardState {
        &self.hdr.calibration_wizard
    }

    pub fn start_hdr_calibration(&mut self, output: &str, hdr_enabled: bool) {
        let session_id = self.hdr.calibration_wizard.session_id.saturating_add(1);
        self.dispatch_calibration_event(CalibrationEvent::Start {
            output: output.to_owned(),
            hdr_enabled,
            session_id,
        });
    }

    pub fn dispatch_calibration_event(&mut self, event: CalibrationEvent) {
        let prev = std::mem::take(&mut self.hdr.calibration_wizard);
        let (next, effects) = hdr_calibration::reduce(prev, event);
        self.hdr.calibration_wizard = next;
        for effect in effects {
            self.execute_calibration_effect(effect);
        }
    }

    pub fn cancel_hdr_calibration(&mut self) {
        self.dispatch_calibration_event(CalibrationEvent::Cancel);
    }

    pub fn notify_calibration_window_closed(&mut self) {
        self.dispatch_calibration_event(CalibrationEvent::WindowClosed);
    }

    pub fn notify_calibration_output_disconnected(&mut self, output: &str) {
        self.dispatch_calibration_event(CalibrationEvent::OutputDisconnected {
            output: output.to_owned(),
        });
    }

    pub fn notify_calibration_output_mode_changed(&mut self, output: &str, hdr_enabled: bool) {
        self.dispatch_calibration_event(CalibrationEvent::OutputModeChanged {
            output: output.to_owned(),
            hdr_enabled,
        });
    }

    pub fn refresh_calibration_status(&mut self, output: Option<&str>) {
        match self.host.hdr_calibration_status(output) {
            Ok(statuses) => {
                for status in statuses {
                    self.hdr
                        .calibration_status
                        .insert(status.output.clone(), status);
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "calibration status refresh failed");
            }
        }
    }

    pub(in crate::state) fn guard_calibration_unlocked(&mut self, output: Option<&str>) -> bool {
        if self.is_calibration_mutation_locked(output) {
            self.save_error = Some(
                "HDR settings are locked while calibration measurement or verification is active"
                    .to_owned(),
            );
            self.clear_status_banner();
            return false;
        }
        true
    }

    fn execute_calibration_effect(&mut self, effect: CalibrationEffect) {
        match effect {
            CalibrationEffect::RunPreflight { output } => {
                match self.host.hdr_calibration_preflight(&output) {
                    Ok(report) => {
                        self.dispatch_calibration_event(CalibrationEvent::PreflightComplete(report))
                    }
                    Err(reason) => {
                        self.dispatch_calibration_event(CalibrationEvent::PreflightFailed {
                            reason,
                            recoverable: true,
                        });
                    }
                }
            }
            CalibrationEffect::SetPatch(req) => {
                if let Err(reason) = self.host.hdr_calibration_patch_set(&req) {
                    self.dispatch_calibration_event(CalibrationEvent::Fail {
                        reason,
                        recoverable: true,
                    });
                }
            }
            CalibrationEffect::ClearPatch { output, session_id } => {
                if let Err(err) = self.host.hdr_calibration_patch_clear(&output, session_id) {
                    tracing::warn!(error = %err, output, session_id, "calibration patch clear failed");
                }
            }
            CalibrationEffect::ActivateProfile {
                output,
                target_mode,
                profile_path,
                ccss,
                tetrahedral,
                summary,
            } => {
                let patch = build_activation_patch(ActivationArgs {
                    target_mode,
                    profile_path,
                    ccss,
                    tetrahedral,
                    summary: &summary,
                });
                self.record_host_result(
                    self.host.hdr_output_set(&output, &patch),
                    Some("Activated calibration profile".to_owned()),
                );
                self.refresh_hdr();
            }
            CalibrationEffect::ReloadCalibration { output } => {
                if let Err(err) = self.host.hdr_calibration_reload(Some(&output)) {
                    self.save_error = Some(err);
                }
            }
            CalibrationEffect::RefreshCalibrationStatus { output } => {
                self.refresh_calibration_status(Some(&output));
            }
            CalibrationEffect::InhibitIdle(enabled) => {
                self.set_calibration_stay_awake(enabled);
            }
        }
    }

    fn set_calibration_stay_awake(&mut self, enabled: bool) {
        if enabled {
            let already_awake = self.calibration_owns_stay_awake || self.power_lock.stay_awake;
            if already_awake || self.host.load_power_lock().stay_awake {
                return;
            }
            if self.host.power_set_stay_awake(true).is_ok() {
                self.calibration_owns_stay_awake = true;
                self.power_lock.stay_awake = true;
            }
        } else if self.calibration_owns_stay_awake {
            self.calibration_owns_stay_awake = false;
            let _ = self.host.power_set_stay_awake(false);
            self.power_lock.stay_awake = false;
        }
    }
}

struct ActivationArgs<'a> {
    target_mode: CalibrationTargetMode,
    profile_path: String,
    ccss: Option<String>,
    tetrahedral: bool,
    summary: &'a kylver_services::calibration::VerificationSummary,
}

fn build_activation_patch(args: ActivationArgs<'_>) -> OutputHdrPatch {
    let (calibration_profile, calibration_sdr_profile) = match args.target_mode {
        CalibrationTargetMode::Hdr10Pq => (Some(args.profile_path), None),
        CalibrationTargetMode::SdrRgb => (None, Some(args.profile_path)),
    };
    OutputHdrPatch {
        calibration_enabled: Some(true),
        calibration_profile,
        calibration_sdr_profile,
        calibration_ccss: args.ccss,
        calibration_tetrahedral: Some(args.tetrahedral),
        calibration_peak_nits: Some(ClearableF32::Value(args.summary.peak_nits)),
        calibration_min_nits: Some(ClearableF32::Value(args.summary.min_nits)),
        calibration_avg_de2000: Some(ClearableF32::Value(args.summary.avg_de2000)),
        calibration_max_de2000: Some(ClearableF32::Value(args.summary.max_de2000)),
        ..OutputHdrPatch::default()
    }
}
