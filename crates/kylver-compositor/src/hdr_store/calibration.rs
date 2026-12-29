// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use kylver_core::{
    OutputId,
    hdr::{CubeLut, OutputIccLutCache},
};
use kylver_gpu::{CalibrationPatchParams, LutShaperMode, compute_calibration_patch_rect};
use kylver_protocol::ipc::CalibrationPatchEncoding;
use kylver_tokens::hdr::OutputHdrConfig;
use serde::Serialize;
use tracing::warn;

use super::calibration_files::{CalibrationProfileMetadata, load_validated_cube_file};
use super::calibration_icc::{LoadedCalibrationProfile, is_icc_extension, load_validated_icc_file};

pub const MIN_PATCH_WINDOW_AREA_FRACTION: f32 = 0.02;
pub const MAX_PATCH_WINDOW_AREA_FRACTION: f32 = 1.0;
pub const MIN_PATCH_TTL_SECS: u32 = 1;
pub const MAX_PATCH_TTL_SECS: u32 = 60;
const LINEAR_BT2020_MAX_NITS: f32 = 10_000.0;

#[derive(Debug, Clone)]
pub struct OutputCalibrationLutState {
    pub generation: u64,
    pub path: PathBuf,
    pub profile_name: String,
    pub profile_description: Option<String>,
    pub profile_format: &'static str,
    pub vcgt_present: bool,
    pub lut: Arc<CubeLut>,
    pub shaper_mode: LutShaperMode,
    pub tetrahedral: bool,
    pub output_is_encoded: bool,
    pub meta: Option<CalibrationProfileMetadata>,
}

impl OutputCalibrationLutState {
    #[must_use]
    pub fn measured_primaries(&self) -> Option<[[f32; 2]; 4]> {
        self.meta
            .as_ref()
            .and_then(CalibrationProfileMetadata::measured_primaries)
    }
}

#[derive(Debug, Clone)]
pub struct OutputCalibrationPatchState {
    pub output_name: String,
    pub session_id: u64,
    pub revision: u64,
    pub encoding: CalibrationPatchEncoding,
    pub rgb: [f32; 3],
    pub surround_rgb: [f32; 3],
    pub window_area_fraction: f32,
    pub apply_calibration_lut: bool,
    pub expires_at: Instant,
}

impl OutputCalibrationPatchState {
    #[must_use]
    pub fn to_gpu_params(&self, output_size: (u32, u32)) -> CalibrationPatchParams {
        CalibrationPatchParams {
            rect_px: compute_calibration_patch_rect(output_size, self.window_area_fraction),
            rgb: self.rgb,
            surround_rgb: self.surround_rgb,
            encoding: self.encoding,
            apply_calibration_lut: self.apply_calibration_lut,
        }
    }

    #[must_use]
    pub fn remaining_ms(&self, now: Instant) -> u64 {
        self.expires_at
            .saturating_duration_since(now)
            .as_millis()
            .min(u64::MAX as u128) as u64
    }
}

#[derive(Debug, Clone)]
pub struct LutReloadRequest<'a> {
    pub output_id: OutputId,
    pub hdr_enabled: bool,
    pub config: Option<&'a OutputHdrConfig>,
    pub profiles_dir: Option<&'a Path>,
}

#[derive(Debug, Clone, Copy)]
pub struct CalibrationStatusQuery<'a> {
    pub output_id: OutputId,
    pub output_name: &'a str,
    pub hdr_enabled: bool,
    pub calibration_enabled: bool,
    pub now: Instant,
}

#[derive(Debug, Clone)]
pub struct PatchSetRequest {
    pub output_id: OutputId,
    pub output_name: String,
    pub hdr_enabled: bool,
    pub session_id: u64,
    pub encoding: CalibrationPatchEncoding,
    pub rgb: [f32; 3],
    pub surround_rgb: [f32; 3],
    pub window_area_fraction: f32,
    pub apply_calibration_lut: bool,
    pub ttl_secs: u32,
    pub now: Instant,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CalibrationReloadResult {
    pub output_id: OutputId,
    pub hdr_enabled: bool,
    pub active: bool,
    pub generation: Option<u64>,
    pub measured_primaries: Option<[[f32; 2]; 4]>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CalibrationLutStatus {
    pub profile: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<&'static str>,
    #[serde(default)]
    pub vcgt_present: bool,
    pub generation: u64,
    pub lut_3d_size: usize,
    pub shaper_1d_size: usize,
    pub shaper_mode: &'static str,
    pub tetrahedral: bool,
    pub output_is_encoded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<CalibrationProfileMetadata>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CalibrationPatchStatus {
    pub session_id: u64,
    pub revision: u64,
    pub encoding: CalibrationPatchEncoding,
    pub rgb: [f32; 3],
    pub surround_rgb: [f32; 3],
    pub window_area_fraction: f32,
    pub apply_calibration_lut: bool,
    pub remaining_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct OutputCalibrationStatus {
    pub output: String,
    pub hdr_enabled: bool,
    pub calibration_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_lut: Option<CalibrationLutStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_patch: Option<CalibrationPatchStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

struct InstallLutArgs<'a> {
    output_id: OutputId,
    hdr_enabled: bool,
    spec: &'a str,
    tetrahedral: bool,
}

#[derive(Debug, Default)]
pub struct CalibrationRuntimeState {
    next_lut_generation: u64,
    next_patch_revision: u64,
    hdr_luts: HashMap<OutputId, OutputCalibrationLutState>,
    sdr_luts: HashMap<OutputId, OutputCalibrationLutState>,
    last_errors: HashMap<(OutputId, bool), String>,
    patches: HashMap<OutputId, OutputCalibrationPatchState>,
    icc_cache: OutputIccLutCache,
}

impl CalibrationRuntimeState {
    #[must_use]
    pub fn active_lut(
        &self,
        output_id: OutputId,
        hdr_enabled: bool,
    ) -> Option<&OutputCalibrationLutState> {
        let map = if hdr_enabled {
            &self.hdr_luts
        } else {
            &self.sdr_luts
        };
        map.get(&output_id)
    }

    #[must_use]
    pub fn has_active_lut(&self, output_id: OutputId, hdr_enabled: bool) -> bool {
        self.active_lut(output_id, hdr_enabled).is_some()
    }

    #[must_use]
    pub fn active_patch(&self, output_id: OutputId) -> Option<&OutputCalibrationPatchState> {
        self.patches.get(&output_id)
    }

    #[must_use]
    pub fn has_active_patch(&self, output_id: OutputId) -> bool {
        self.patches.contains_key(&output_id)
    }

    #[must_use]
    pub fn has_any_active_patch(&self) -> bool {
        !self.patches.is_empty()
    }

    #[must_use]
    pub fn last_error(&self, output_id: OutputId, hdr_enabled: bool) -> Option<&str> {
        self.last_errors
            .get(&(output_id, hdr_enabled))
            .map(String::as_str)
    }

    #[cfg(test)]
    pub(super) fn set_lut_shaper_mode_for_test(
        &mut self,
        output_id: OutputId,
        hdr_enabled: bool,
        mode: LutShaperMode,
    ) {
        let map = if hdr_enabled {
            &mut self.hdr_luts
        } else {
            &mut self.sdr_luts
        };
        if let Some(lut) = map.get_mut(&output_id) {
            lut.shaper_mode = mode;
        }
    }

    pub fn reload_output_lut(&mut self, req: LutReloadRequest<'_>) -> CalibrationReloadResult {
        let (enabled, profile_spec, tetrahedral) =
            extract_profile_selection(req.hdr_enabled, req.config);
        if !enabled || profile_spec.is_none() {
            self.clear_slot_lut(req.output_id, req.hdr_enabled);
            self.last_errors.remove(&(req.output_id, req.hdr_enabled));
            return CalibrationReloadResult {
                output_id: req.output_id,
                hdr_enabled: req.hdr_enabled,
                active: false,
                generation: None,
                measured_primaries: None,
                error: None,
            };
        }

        let spec = profile_spec.unwrap_or_default();
        let Some(dir) = req.profiles_dir else {
            return self.record_reload_failure(
                req.output_id,
                req.hdr_enabled,
                "profiles directory could not be resolved".to_owned(),
            );
        };
        let is_icc = is_icc_extension(Path::new(spec));
        let loaded = if is_icc {
            load_validated_icc_file(dir, spec, req.hdr_enabled, &mut self.icc_cache)
        } else {
            load_validated_cube_file(dir, spec).map(|cube| LoadedCalibrationProfile {
                path: cube.path,
                lut: Arc::new(cube.lut),
                format: "cube",
                description: None,
                vcgt_present: false,
                cache_hit: false,
                meta: cube.meta,
            })
        };
        match loaded {
            Ok(profile) => self.install_loaded_lut(
                InstallLutArgs {
                    output_id: req.output_id,
                    hdr_enabled: req.hdr_enabled,
                    spec,
                    tetrahedral,
                },
                profile,
                is_icc,
            ),
            Err(err) => {
                if is_icc {
                    // Fall back safely to uncalibrated output for missing/corrupt ICC profiles.
                    self.clear_slot_lut(req.output_id, req.hdr_enabled);
                }
                self.record_reload_failure(req.output_id, req.hdr_enabled, err)
            }
        }
    }

    fn install_loaded_lut(
        &mut self,
        args: InstallLutArgs<'_>,
        loaded: LoadedCalibrationProfile,
        is_icc: bool,
    ) -> CalibrationReloadResult {
        self.next_lut_generation = self.next_lut_generation.saturating_add(1).max(1);
        let generation = self.next_lut_generation;
        let shaper_mode = match (args.hdr_enabled, is_icc) {
            (true, _) => LutShaperMode::Pq,
            (false, true) => LutShaperMode::Linear,
            (false, false) => LutShaperMode::SdrElectrical,
        };
        let measured = loaded
            .meta
            .as_ref()
            .and_then(CalibrationProfileMetadata::measured_primaries);
        let state = OutputCalibrationLutState {
            generation,
            path: loaded.path,
            profile_name: args.spec.to_owned(),
            profile_description: loaded.description,
            profile_format: loaded.format,
            vcgt_present: loaded.vcgt_present,
            lut: loaded.lut,
            shaper_mode,
            tetrahedral: args.tetrahedral,
            output_is_encoded: true,
            meta: loaded.meta,
        };
        let map = if args.hdr_enabled {
            &mut self.hdr_luts
        } else {
            &mut self.sdr_luts
        };
        map.insert(args.output_id, state);
        self.last_errors.remove(&(args.output_id, args.hdr_enabled));
        CalibrationReloadResult {
            output_id: args.output_id,
            hdr_enabled: args.hdr_enabled,
            active: true,
            generation: Some(generation),
            measured_primaries: measured,
            error: None,
        }
    }

    fn record_reload_failure(
        &mut self,
        output_id: OutputId,
        hdr_enabled: bool,
        error: String,
    ) -> CalibrationReloadResult {
        warn!(?output_id, hdr_enabled, %error, "calibration LUT reload failed closed");
        self.last_errors
            .insert((output_id, hdr_enabled), error.clone());
        let prev = self.active_lut(output_id, hdr_enabled);
        CalibrationReloadResult {
            output_id,
            hdr_enabled,
            active: prev.is_some(),
            generation: prev.map(|l| l.generation),
            measured_primaries: prev.and_then(OutputCalibrationLutState::measured_primaries),
            error: Some(error),
        }
    }

    fn clear_slot_lut(&mut self, output_id: OutputId, hdr_enabled: bool) {
        if hdr_enabled {
            self.hdr_luts.remove(&output_id);
        } else {
            self.sdr_luts.remove(&output_id);
        }
    }

    pub fn set_patch(
        &mut self,
        req: PatchSetRequest,
    ) -> Result<OutputCalibrationPatchState, String> {
        self.prune_expired_patches(req.now);
        validate_patch_request(&req)?;
        if req.apply_calibration_lut {
            self.validate_patch_lut_match(req.output_id, req.hdr_enabled, req.encoding)?;
        }
        if let Some(existing) = self.patches.get(&req.output_id)
            && existing.session_id != req.session_id
        {
            return Err(format!(
                "output `{}` already has an active calibration patch lease held by session {}",
                req.output_name, existing.session_id
            ));
        }

        let fraction = sanitize_patch_fraction(req.window_area_fraction)?;
        let ttl_secs = req.ttl_secs.clamp(MIN_PATCH_TTL_SECS, MAX_PATCH_TTL_SECS);
        self.next_patch_revision = self.next_patch_revision.saturating_add(1).max(1);
        let lease = OutputCalibrationPatchState {
            output_name: req.output_name,
            session_id: req.session_id,
            revision: self.next_patch_revision,
            encoding: req.encoding,
            rgb: req.rgb,
            surround_rgb: req.surround_rgb,
            window_area_fraction: fraction,
            apply_calibration_lut: req.apply_calibration_lut,
            expires_at: req.now + Duration::from_secs(u64::from(ttl_secs)),
        };
        self.patches.insert(req.output_id, lease.clone());
        Ok(lease)
    }

    fn validate_patch_lut_match(
        &self,
        output_id: OutputId,
        hdr_enabled: bool,
        encoding: CalibrationPatchEncoding,
    ) -> Result<(), String> {
        let Some(lut) = self.active_lut(output_id, hdr_enabled) else {
            return Err(
                "apply_calibration_lut requires an active calibration LUT for this output polarity"
                    .to_owned(),
            );
        };
        let expected_shaper = match encoding {
            CalibrationPatchEncoding::PqBt2020 | CalibrationPatchEncoding::LinearBt2020Nits => {
                LutShaperMode::Pq
            }
            CalibrationPatchEncoding::SdrRgb => LutShaperMode::SdrElectrical,
        };
        if lut.shaper_mode != expected_shaper {
            return Err(format!(
                "active LUT shaper mode {:?} does not match patch encoding {:?}",
                lut.shaper_mode, encoding
            ));
        }
        Ok(())
    }

    pub fn clear_patch(
        &mut self,
        output_id: OutputId,
        session_id: u64,
        now: Instant,
    ) -> Result<bool, String> {
        self.prune_expired_patches(now);
        let Some(existing) = self.patches.get(&output_id) else {
            return Ok(false);
        };
        if existing.session_id != session_id {
            return Err(format!(
                "output `{}` patch lease is owned by session {}, not {}",
                existing.output_name, existing.session_id, session_id
            ));
        }
        self.patches.remove(&output_id);
        Ok(true)
    }

    pub fn force_clear_patch(&mut self, output_id: OutputId) -> bool {
        self.patches.remove(&output_id).is_some()
    }

    pub fn force_clear_all_patches(&mut self) -> Vec<OutputId> {
        self.patches.drain().map(|(id, _)| id).collect()
    }

    pub fn prune_expired_patches(&mut self, now: Instant) -> Vec<OutputId> {
        let expired: Vec<OutputId> = self
            .patches
            .iter()
            .filter(|(_, lease)| now >= lease.expires_at)
            .map(|(&id, _)| id)
            .collect();
        for id in &expired {
            self.patches.remove(id);
        }
        expired
    }

    pub fn remove_output(&mut self, output_id: OutputId) -> bool {
        let removed_hdr = self.hdr_luts.remove(&output_id).is_some();
        let removed_sdr = self.sdr_luts.remove(&output_id).is_some();
        let removed_hdr_err = self.last_errors.remove(&(output_id, true)).is_some();
        let removed_sdr_err = self.last_errors.remove(&(output_id, false)).is_some();
        let removed_patch = self.patches.remove(&output_id).is_some();
        removed_hdr || removed_sdr || removed_hdr_err || removed_sdr_err || removed_patch
    }

    #[must_use]
    pub fn status_for(&self, query: CalibrationStatusQuery<'_>) -> OutputCalibrationStatus {
        let active_lut = self
            .active_lut(query.output_id, query.hdr_enabled)
            .map(lut_status_from_state);
        let active_patch = self
            .patches
            .get(&query.output_id)
            .and_then(|patch| patch_status_if_live(patch, query.now));
        OutputCalibrationStatus {
            output: query.output_name.to_owned(),
            hdr_enabled: query.hdr_enabled,
            calibration_enabled: query.calibration_enabled,
            active_lut,
            active_patch,
            last_error: self
                .last_errors
                .get(&(query.output_id, query.hdr_enabled))
                .cloned(),
        }
    }
}

fn lut_status_from_state(lut: &OutputCalibrationLutState) -> CalibrationLutStatus {
    let shaper_mode = match lut.shaper_mode {
        LutShaperMode::Linear => "linear",
        LutShaperMode::Pq => "pq",
        LutShaperMode::SdrElectrical => "sdr-electrical",
    };
    CalibrationLutStatus {
        profile: lut.profile_name.clone(),
        path: lut.path.display().to_string(),
        description: lut.profile_description.clone(),
        format: Some(lut.profile_format),
        vcgt_present: lut.vcgt_present,
        generation: lut.generation,
        lut_3d_size: lut.lut.lut_3d_size(),
        shaper_1d_size: lut.lut.shaper_1d_size(),
        shaper_mode,
        tetrahedral: lut.tetrahedral,
        output_is_encoded: lut.output_is_encoded,
        meta: lut.meta.clone(),
    }
}

fn patch_status_if_live(
    patch: &OutputCalibrationPatchState,
    now: Instant,
) -> Option<CalibrationPatchStatus> {
    (now < patch.expires_at).then(|| CalibrationPatchStatus {
        session_id: patch.session_id,
        revision: patch.revision,
        encoding: patch.encoding,
        rgb: patch.rgb,
        surround_rgb: patch.surround_rgb,
        window_area_fraction: patch.window_area_fraction,
        apply_calibration_lut: patch.apply_calibration_lut,
        remaining_ms: patch.remaining_ms(now),
    })
}

fn extract_profile_selection(
    hdr_enabled: bool,
    cfg: Option<&OutputHdrConfig>,
) -> (bool, Option<&str>, bool) {
    let Some(c) = cfg else {
        return (false, None, false);
    };
    if !c.calibration_enabled {
        return (false, None, c.calibration_tetrahedral);
    }
    let raw = if hdr_enabled {
        c.calibration_profile.as_deref()
    } else {
        c.calibration_sdr_profile.as_deref()
    };
    let profile = raw.map(str::trim).filter(|s| !s.is_empty());
    (true, profile, c.calibration_tetrahedral)
}

fn sanitize_patch_fraction(value: f32) -> Result<f32, String> {
    if !value.is_finite() {
        return Err("window_area_fraction must be finite".to_owned());
    }
    Ok(value.clamp(
        MIN_PATCH_WINDOW_AREA_FRACTION,
        MAX_PATCH_WINDOW_AREA_FRACTION,
    ))
}

fn validate_patch_request(req: &PatchSetRequest) -> Result<(), String> {
    validate_patch_polarity(req.hdr_enabled, req.encoding)?;
    validate_patch_color_values(req.encoding, req.rgb, "rgb")?;
    validate_patch_color_values(req.encoding, req.surround_rgb, "surround_rgb")
}

fn encoding_kebab_name(encoding: CalibrationPatchEncoding) -> &'static str {
    match encoding {
        CalibrationPatchEncoding::PqBt2020 => "pq-bt2020",
        CalibrationPatchEncoding::LinearBt2020Nits => "linear-bt2020-nits",
        CalibrationPatchEncoding::SdrRgb => "sdr-rgb",
    }
}

fn validate_patch_polarity(
    hdr_enabled: bool,
    encoding: CalibrationPatchEncoding,
) -> Result<(), String> {
    match (hdr_enabled, encoding) {
        (true, CalibrationPatchEncoding::SdrRgb) => Err(format!(
            "patch encoding `{}` is not valid on an HDR output",
            encoding_kebab_name(encoding)
        )),
        (
            false,
            CalibrationPatchEncoding::PqBt2020 | CalibrationPatchEncoding::LinearBt2020Nits,
        ) => Err(format!(
            "patch encoding `{}` is not valid on an SDR output",
            encoding_kebab_name(encoding)
        )),
        _ => Ok(()),
    }
}

fn in_finite_range(value: f32, max_val: f32) -> bool {
    value.is_finite() && (0.0..=max_val).contains(&value)
}

fn validate_patch_color_values(
    encoding: CalibrationPatchEncoding,
    rgb: [f32; 3],
    field: &str,
) -> Result<(), String> {
    let max_val = match encoding {
        CalibrationPatchEncoding::LinearBt2020Nits => LINEAR_BT2020_MAX_NITS,
        CalibrationPatchEncoding::PqBt2020 | CalibrationPatchEncoding::SdrRgb => 1.0,
    };
    for (idx, value) in rgb.into_iter().enumerate() {
        if !in_finite_range(value, max_val) {
            return Err(format!(
                "{field}[{idx}] must be finite within 0.0..={max_val}"
            ));
        }
    }
    Ok(())
}
