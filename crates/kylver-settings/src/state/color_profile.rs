// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::Instant;

use kylver_services::{
    ColorProfileExportRequest, color_profile::ColorProfileFormat, default_color_profiles_dir,
    default_export_filename, export_color_profile, validate_and_import_color_profile,
};
use kylver_tokens::hdr::{OutputHdrPatch, OutputPatchField};

use super::SettingsState;
use crate::pages::displays::color_profile_state::{
    self, ColorProfileEffect, ColorProfileEvent, ColorProfileOpKind,
};

#[derive(Debug)]
pub(crate) enum ColorProfileWorkerMsg {
    Progress {
        job_id: u64,
        output: String,
        stage: String,
        fraction: f32,
    },
    Done {
        job_id: u64,
        output: String,
        notice: Option<String>,
        needs_reload: bool,
    },
    Failed {
        job_id: u64,
        output: String,
        error: String,
    },
}

pub(crate) struct ColorProfileWorkerHandle {
    pub(crate) job_id: u64,
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) rx: Receiver<ColorProfileWorkerMsg>,
}

impl SettingsState {
    pub fn dispatch_color_profile_event(&mut self, event: ColorProfileEvent) {
        let prev = std::mem::take(&mut self.hardware_ops.color_profile_ui);
        let (next, effects) = color_profile_state::reduce(prev, event);
        self.hardware_ops.color_profile_ui = next;
        for effect in effects {
            match effect {
                ColorProfileEffect::CancelWorker { job_id } => {
                    if let Some(handle) = self.hardware_ops.color_profile_worker.as_ref()
                        && handle.job_id == job_id
                    {
                        handle.cancel.store(true, Ordering::Relaxed);
                        self.hardware_ops.color_profile_worker = None;
                    }
                }
            }
        }
    }

    pub fn cancel_color_profile_op(&mut self) {
        self.dispatch_color_profile_event(ColorProfileEvent::Cancel);
    }

    pub fn toggle_color_profile_enabled(&mut self, output: &str, enabled: bool) {
        if !self.guard_calibration_unlocked(Some(output)) {
            return;
        }
        let patch = OutputHdrPatch {
            calibration_enabled: Some(enabled),
            ..OutputHdrPatch::default()
        };
        self.record_host_result(self.host.hdr_output_set(output, &patch), None);
        let _ = self.host.hdr_calibration_reload(Some(output));
        self.refresh_hdr();
        self.refresh_calibration_status(Some(output));
    }

    pub fn clear_color_profile(&mut self, output: &str) {
        if !self.guard_calibration_unlocked(Some(output)) {
            return;
        }
        let hdr_enabled = self
            .displays
            .outputs
            .iter()
            .find(|o| o.name == output)
            .is_some_and(|o| o.hdr_enabled);
        let field = if hdr_enabled {
            OutputPatchField::CalibrationProfile
        } else {
            OutputPatchField::CalibrationSdrProfile
        };
        let patch = OutputHdrPatch {
            clear_fields: vec![field],
            ..OutputHdrPatch::default()
        };
        self.record_host_result(self.host.hdr_output_set(output, &patch), None);
        let _ = self.host.hdr_calibration_reload(Some(output));
        self.dispatch_color_profile_event(ColorProfileEvent::ClearError {
            output: output.to_owned(),
        });
        self.refresh_hdr();
        self.refresh_calibration_status(Some(output));
    }

    pub fn select_color_profile_from_file(&mut self, output: &str) {
        if !self.guard_calibration_unlocked(Some(output)) {
            return;
        }
        let picked = match self.host.color_profile_pick_open() {
            Ok(Some(path)) => path,
            Ok(None) => return,
            Err(err) => {
                self.hardware_ops
                    .color_profile_ui
                    .last_error_by_output
                    .insert(output.to_owned(), err);
                return;
            }
        };
        self.start_async_color_profile_import(output, picked);
    }

    fn build_slot_patch(hdr_enabled: bool, spec: String) -> OutputHdrPatch {
        if hdr_enabled {
            OutputHdrPatch {
                calibration_enabled: Some(true),
                calibration_profile: Some(spec),
                ..OutputHdrPatch::default()
            }
        } else {
            OutputHdrPatch {
                calibration_enabled: Some(true),
                calibration_sdr_profile: Some(spec),
                ..OutputHdrPatch::default()
            }
        }
    }

    pub fn start_async_color_profile_import(&mut self, output: &str, source_path: PathBuf) {
        let now = Instant::now();
        self.dispatch_color_profile_event(ColorProfileEvent::Start {
            output: output.to_owned(),
            kind: ColorProfileOpKind::Import,
            stage: "Validating color profile".to_owned(),
            now,
        });
        let Some(job_id) = self
            .hardware_ops
            .color_profile_ui
            .active_job
            .as_ref()
            .map(|j| j.job_id)
        else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        let (tx, rx) = mpsc::channel();
        let output_owned = output.to_owned();
        let hdr_enabled = self
            .displays
            .outputs
            .iter()
            .find(|o| o.name == output)
            .is_some_and(|o| o.hdr_enabled);
        let host = Arc::clone(&self.host);

        self.hardware_ops.color_profile_worker =
            Some(ColorProfileWorkerHandle { job_id, cancel, rx });

        std::thread::spawn(move || {
            let ctx = ImportWorkerCtx {
                job_id,
                output: output_owned,
                source_path,
                hdr_enabled,
                host,
                cancel: cancel_bg,
                tx,
            };
            if let Err(error) = run_import_worker(&ctx) {
                let _ = ctx.tx.send(ColorProfileWorkerMsg::Failed {
                    job_id: ctx.job_id,
                    output: ctx.output,
                    error,
                });
            }
        });
    }

    pub fn export_current_color_profile(&mut self, output: &str) {
        let cfg = self.hdr_output_config(output);
        let out_summary = self.displays.outputs.iter().find(|o| o.name == output);
        let hdr_enabled = out_summary.is_some_and(|o| o.hdr_enabled);
        let active_spec = if hdr_enabled {
            cfg.calibration_profile.as_deref()
        } else {
            cfg.calibration_sdr_profile.as_deref()
        };
        let default_name = default_export_filename(output, hdr_enabled, active_spec);
        let dest_path = match self.host.color_profile_pick_save(&default_name) {
            Ok(Some(path)) => path,
            Ok(None) => return,
            Err(err) => {
                self.hardware_ops
                    .color_profile_ui
                    .last_error_by_output
                    .insert(output.to_owned(), err);
                return;
            }
        };
        let edid_desc = out_summary
            .filter(|o| !o.model.trim().is_empty())
            .map_or_else(
                || format!("{output} (EDID)"),
                |o| format!("{} (EDID)", o.model.trim()),
            );
        let profiles_dir = default_color_profiles_dir();
        let req = ColorProfileExportRequest {
            output_name: output,
            hdr_enabled,
            active_spec,
            profiles_dir: profiles_dir.as_deref(),
            edid_description: &edid_desc,
            edid_primaries_xy: None,
            dest_path: &dest_path,
        };
        match export_color_profile(&req) {
            Ok(_) => {
                self.hardware_ops
                    .color_profile_ui
                    .last_error_by_output
                    .remove(output);
                self.hardware_ops.color_profile_ui.status_notice =
                    Some(format!("Exported color profile to {}", dest_path.display()));
            }
            Err(err) => {
                self.hardware_ops
                    .color_profile_ui
                    .last_error_by_output
                    .insert(output.to_owned(), err);
            }
        }
    }

    fn clear_finished_worker(&mut self, job_id: u64) {
        if self
            .hardware_ops
            .color_profile_worker
            .as_ref()
            .is_some_and(|w| w.job_id == job_id)
        {
            self.hardware_ops.color_profile_worker = None;
        }
    }

    fn apply_worker_msg(&mut self, msg: ColorProfileWorkerMsg, now: Instant) {
        match msg {
            ColorProfileWorkerMsg::Progress {
                job_id,
                output,
                stage,
                fraction,
            } => self.dispatch_color_profile_event(ColorProfileEvent::Progress {
                job_id,
                output,
                stage,
                fraction,
                now,
            }),
            ColorProfileWorkerMsg::Done {
                job_id,
                output,
                notice,
                needs_reload,
            } => {
                self.clear_finished_worker(job_id);
                self.dispatch_color_profile_event(ColorProfileEvent::Complete {
                    job_id,
                    output: output.clone(),
                    notice,
                });
                if needs_reload {
                    self.refresh_hdr();
                    self.refresh_calibration_status(Some(&output));
                }
            }
            ColorProfileWorkerMsg::Failed {
                job_id,
                output,
                error,
            } => {
                self.clear_finished_worker(job_id);
                self.dispatch_color_profile_event(ColorProfileEvent::Fail {
                    job_id,
                    output,
                    error,
                });
            }
        }
    }

    pub(crate) fn drain_color_profile_progress(&mut self, now: Instant) -> bool {
        let mut changed = false;
        let had_visible = self.hardware_ops.color_profile_ui.visible_modal().is_some();
        if self.hardware_ops.color_profile_ui.active_job.is_some() {
            self.dispatch_color_profile_event(ColorProfileEvent::Tick { now });
            changed |= self.hardware_ops.color_profile_ui.visible_modal().is_some() != had_visible;
        }
        let msgs: Vec<ColorProfileWorkerMsg> = self
            .hardware_ops
            .color_profile_worker
            .as_ref()
            .map(|worker| worker.rx.try_iter().collect())
            .unwrap_or_default();
        for msg in msgs {
            changed = true;
            self.apply_worker_msg(msg, now);
        }
        changed
    }
}

struct ImportWorkerCtx {
    job_id: u64,
    output: String,
    source_path: PathBuf,
    hdr_enabled: bool,
    host: Arc<dyn crate::host::KylverSettingsHost>,
    cancel: Arc<AtomicBool>,
    tx: mpsc::Sender<ColorProfileWorkerMsg>,
}

impl ImportWorkerCtx {
    fn is_canceled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn send_progress(&self, stage: &str, fraction: f32) {
        let _ = self.tx.send(ColorProfileWorkerMsg::Progress {
            job_id: self.job_id,
            output: self.output.clone(),
            stage: stage.to_owned(),
            fraction,
        });
    }
}

fn run_import_worker(ctx: &ImportWorkerCtx) -> Result<(), String> {
    let profiles_dir = default_color_profiles_dir()
        .ok_or_else(|| "could not resolve ~/.config/kylver/profiles directory".to_owned())?;
    ctx.send_progress("Validating & copying profile", 0.25);
    if ctx.is_canceled() {
        return Ok(());
    }
    let slot = if ctx.hdr_enabled { "hdr" } else { "sdr" };
    let stem_hint = format!("{}-{slot}", ctx.output);
    let imported =
        validate_and_import_color_profile(&ctx.source_path, &profiles_dir, Some(&stem_hint))?;
    if ctx.is_canceled() {
        return Ok(());
    }
    let stage = if imported.format == ColorProfileFormat::Cube {
        "Applying 3D LUT"
    } else {
        "Building 3D LUT & uploading to GPU"
    };
    ctx.send_progress(stage, 0.65);
    let patch = SettingsState::build_slot_patch(ctx.hdr_enabled, imported.spec.clone());
    ctx.host.hdr_output_set(&ctx.output, &patch)?;
    if ctx.is_canceled() {
        return Ok(());
    }
    ctx.host.hdr_calibration_reload(Some(&ctx.output))?;
    let _ = ctx.tx.send(ColorProfileWorkerMsg::Done {
        job_id: ctx.job_id,
        output: ctx.output.clone(),
        notice: Some(format!("Applied color profile {}", imported.spec)),
        needs_reload: true,
    });
    Ok(())
}
