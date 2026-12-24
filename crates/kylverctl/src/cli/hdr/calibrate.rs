// SPDX-License-Identifier: MIT

use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use kylver_protocol::ipc::{CalibrationPatchEncoding, ControlRequest, ControlResponse, HdrCommand};
use kylver_tokens::hdr::{
    CalibrationPatch, CalibrationPatchCategory, CalibrationPatchPreset, CalibrationPresetKind,
    CalibrationTargetMode, calibration_preset_by_slug, default_calibration_preset,
};
use serde_json::{Value, json};

mod argyll;
mod icc;
mod process;
pub use argyll::*;
pub use icc::{SyntheticIccKind, write_synthetic_source_icc};
pub use process::{SocketPatchIpc, StdProcessRunner};

pub const SPOTREAD_PROGRAM: &str = "spotread";
pub const COLPROF_PROGRAM: &str = "colprof";
pub const COLLINK_PROGRAM: &str = "collink";
pub const DEFAULT_READING_TIMEOUT_SECS: u64 = 15;
pub const DEFAULT_HDR_SETTLE_MS: u64 = 150;
pub const DEFAULT_SDR_SETTLE_MS: u64 = 250;
pub const DEFAULT_PATCH_TTL_SECS: u32 = 10;
pub const MIN_PATCH_TTL_SECS: u32 = 1;
pub const MAX_PATCH_TTL_SECS: u32 = 60;
pub const MIN_PATCH_AREA_FRACTION: f32 = 0.02;
pub const MAX_PATCH_AREA_FRACTION: f32 = 1.0;
pub const LINEAR_BT2020_MAX_NITS: f32 = 10_000.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpotSessionConfig {
    pub display_type: Option<String>,
    pub ccss_path: Option<PathBuf>,
    pub skip_initial_calibration: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpotReading {
    pub xyz: [f32; 3],
    pub yxy: Option<[f32; 3]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MeasuredPatch {
    pub id: String,
    pub category: CalibrationPatchCategory,
    pub rgb: [f32; 3],
    pub xyz: [f32; 3],
    pub yxy: Option<[f32; 3]>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PatchSetSpec {
    pub encoding: CalibrationPatchEncoding,
    pub rgb: [f32; 3],
    pub surround_rgb: [f32; 3],
    pub window_area_fraction: f32,
    pub apply_calibration_lut: bool,
    pub ttl_secs: u32,
}

struct SweepSpec<'a> {
    run: &'a CalibrationRunConfig,
    patches: &'a [CalibrationPatch],
    apply_lut: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CalibrationRunConfig {
    pub output: String,
    pub mode: CalibrationTargetMode,
    pub preset_slug: Option<String>,
    pub session_id: u64,
    pub area_fraction: f32,
    pub ttl_secs: u32,
    pub settle_ms: u64,
    pub reading_timeout_secs: u64,
    pub probe_first: bool,
    pub spotread: SpotSessionConfig,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CalibrateJob {
    pub run: CalibrationRunConfig,
    pub out_base: PathBuf,
    pub colprof_mode: ColprofMode,
    pub source_profile: Option<PathBuf>,
    pub lut_size: u32,
    pub bt1886_black_point: bool,
    pub skip_tools: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CalibrateReport {
    pub output: String,
    pub mode: CalibrationTargetMode,
    pub preset_slug: String,
    pub patch_count: usize,
    pub peak_nits: f32,
    pub min_nits: f32,
    pub ti3_path: PathBuf,
    pub display_profile: Option<PathBuf>,
    pub devlink_profile: Option<PathBuf>,
    pub cube_profile: Option<PathBuf>,
    pub probe: Option<SpotReading>,
    pub samples: Vec<MeasuredPatch>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VerifyReport {
    pub output: String,
    pub mode: CalibrationTargetMode,
    pub preset_slug: String,
    pub patch_count: usize,
    pub peak_nits: f32,
    pub min_nits: f32,
    pub eotf_max_error_pct: f32,
    pub probe: Option<SpotReading>,
    pub samples: Vec<MeasuredPatch>,
}

pub trait PatchIpc {
    fn send(&mut self, request: &ControlRequest) -> Result<ControlResponse, String>;
}

pub trait SpotReadSession {
    fn read_next(&mut self, timeout: Duration) -> Result<SpotReading, String>;
}

pub trait ProcessRunner {
    fn start_spotread(&mut self, args: &[String]) -> Result<Box<dyn SpotReadSession>, String>;
    fn probe_spotread(&mut self, args: &[String]) -> Result<SpotReading, String>;
    fn run_tool(&mut self, program: &str, args: &[String]) -> Result<ToolOutput, String>;
    fn sleep(&mut self, duration: Duration);
}

pub struct PatchLeaseGuard<'a> {
    ipc: &'a mut dyn PatchIpc,
    output: String,
    session_id: u64,
    active: bool,
}

impl<'a> PatchLeaseGuard<'a> {
    pub fn new(ipc: &'a mut dyn PatchIpc, output: String, session_id: u64) -> Self {
        Self {
            ipc,
            output,
            session_id,
            active: false,
        }
    }

    pub fn set_patch(&mut self, spec: &PatchSetSpec) -> Result<(), String> {
        let req = ControlRequest::Hdr {
            command: HdrCommand::CalibrationPatchSet {
                output: self.output.clone(),
                session_id: self.session_id,
                encoding: spec.encoding,
                rgb: spec.rgb,
                surround_rgb: spec.surround_rgb,
                window_area_fraction: spec.window_area_fraction,
                apply_calibration_lut: spec.apply_calibration_lut,
                ttl_secs: spec.ttl_secs,
            },
        };
        match self.ipc.send(&req)? {
            ControlResponse::Ok { .. } => {
                self.active = true;
                Ok(())
            }
            ControlResponse::Err { message } => Err(message),
        }
    }
}

impl Drop for PatchLeaseGuard<'_> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let req = ControlRequest::Hdr {
            command: HdrCommand::CalibrationPatchClear {
                output: self.output.clone(),
                session_id: self.session_id,
            },
        };
        let _ = self.ipc.send(&req);
        self.active = false;
    }
}

pub fn run_calibrate(
    job: &CalibrateJob,
    ipc: &mut dyn PatchIpc,
    runner: &mut dyn ProcessRunner,
) -> Result<CalibrateReport, String> {
    validate_run_config(&job.run)?;
    if !job.skip_tools && !is_valid_lut_size(job.lut_size) {
        return Err(format!("lut-size must be 33 or 65, got {}", job.lut_size));
    }
    let preset = resolve_preset(
        job.run.mode,
        CalibrationPresetKind::Profiling,
        job.run.preset_slug.as_deref(),
    )?;
    check_output_polarity(ipc, &job.run.output, job.run.mode)?;
    let sweep = SweepSpec {
        run: &job.run,
        patches: &preset.patches,
        apply_lut: false,
    };
    let (probe, samples) = sweep_patches(ipc, runner, &sweep)?;
    let (peak_xyz, peak_nits, min_nits) = luminance_extents(&samples);
    let ti3_path = append_ti3_extension(&job.out_base);
    let ti3_text = format_ti3(peak_xyz, &samples)?;
    write_ti3_file(&ti3_path, &ti3_text)?;
    let artifacts = maybe_run_argyll_tools(job, peak_nits, runner)?;
    Ok(CalibrateReport {
        output: job.run.output.clone(),
        mode: job.run.mode,
        preset_slug: preset.slug,
        patch_count: samples.len(),
        peak_nits,
        min_nits,
        ti3_path,
        display_profile: artifacts.display_profile,
        devlink_profile: artifacts.devlink_profile,
        cube_profile: artifacts.cube_profile,
        probe,
        samples,
    })
}

pub fn run_verify(
    run: &CalibrationRunConfig,
    ipc: &mut dyn PatchIpc,
    runner: &mut dyn ProcessRunner,
) -> Result<VerifyReport, String> {
    validate_run_config(run)?;
    let preset = resolve_preset(
        run.mode,
        CalibrationPresetKind::Verification,
        run.preset_slug.as_deref(),
    )?;
    check_output_polarity(ipc, &run.output, run.mode)?;
    let sweep = SweepSpec {
        run,
        patches: &preset.patches,
        apply_lut: true,
    };
    let (probe, samples) = sweep_patches(ipc, runner, &sweep)?;
    let (_, peak_nits, min_nits) = luminance_extents(&samples);
    let eotf_max_error_pct = compute_eotf_max_error_pct(&samples, run.mode, peak_nits);
    Ok(VerifyReport {
        output: run.output.clone(),
        mode: run.mode,
        preset_slug: preset.slug,
        patch_count: samples.len(),
        peak_nits,
        min_nits,
        eotf_max_error_pct,
        probe,
        samples,
    })
}

fn resolve_preset(
    mode: CalibrationTargetMode,
    kind: CalibrationPresetKind,
    slug: Option<&str>,
) -> Result<CalibrationPatchPreset, String> {
    let Some(slug) = slug else {
        return Ok(default_calibration_preset(mode, kind));
    };
    let preset = calibration_preset_by_slug(slug)
        .ok_or_else(|| format!("unknown calibration preset `{slug}`"))?;
    if preset.mode != mode {
        return Err(format!(
            "preset `{}` targets {:?}, which mismatches requested mode {:?}",
            preset.slug, preset.mode, mode
        ));
    }
    if preset.kind != kind {
        return Err(format!(
            "preset `{}` is {:?}, which mismatches requested kind {:?}",
            preset.slug, preset.kind, kind
        ));
    }
    Ok(preset)
}

fn check_output_polarity(
    ipc: &mut dyn PatchIpc,
    output: &str,
    mode: CalibrationTargetMode,
) -> Result<(), String> {
    let req = ControlRequest::Hdr {
        command: HdrCommand::CalibrationStatus {
            output: Some(output.to_owned()),
        },
    };
    let data = match ipc.send(&req)? {
        ControlResponse::Ok { data, .. } => data,
        ControlResponse::Err { message } => return Err(message),
    };
    let Some(hdr_enabled) = data
        .as_ref()
        .and_then(|v| v.get("hdr_enabled"))
        .and_then(Value::as_bool)
    else {
        return Err(format!(
            "missing `hdr_enabled` in calibration status for `{output}`"
        ));
    };
    let expected_hdr = matches!(mode, CalibrationTargetMode::Hdr10Pq);
    if hdr_enabled != expected_hdr {
        let actual = if hdr_enabled { "HDR" } else { "SDR" };
        let wanted = if expected_hdr { "HDR" } else { "SDR" };
        return Err(format!(
            "output `{output}` is in {actual} mode, cannot run {wanted} calibration"
        ));
    }
    Ok(())
}

const fn encoding_for_mode(mode: CalibrationTargetMode) -> CalibrationPatchEncoding {
    match mode {
        CalibrationTargetMode::Hdr10Pq => CalibrationPatchEncoding::PqBt2020,
        CalibrationTargetMode::SdrRgb => CalibrationPatchEncoding::SdrRgb,
    }
}

fn sweep_patches(
    ipc: &mut dyn PatchIpc,
    runner: &mut dyn ProcessRunner,
    sweep: &SweepSpec<'_>,
) -> Result<(Option<SpotReading>, Vec<MeasuredPatch>), String> {
    let run = sweep.run;
    let probe = if run.probe_first {
        let probe_cfg = SpotSessionConfig {
            skip_initial_calibration: false,
            ..run.spotread.clone()
        };
        Some(runner.probe_spotread(&build_spotread_probe_args(&probe_cfg)?)?)
    } else {
        None
    };
    let encoding = encoding_for_mode(run.mode);
    let order = interleave_patch_order(sweep.patches);
    let mut guard = PatchLeaseGuard::new(ipc, run.output.clone(), run.session_id);
    // Display the first patch before spawning spotread so the panel settles in darkness
    // while the sensor runs its initial USB/shutter startup.
    if let Some(&first_idx) = order.first() {
        guard.set_patch(&PatchSetSpec {
            encoding,
            rgb: sweep.patches[first_idx].rgb,
            surround_rgb: [0.0, 0.0, 0.0],
            window_area_fraction: run.area_fraction,
            apply_calibration_lut: sweep.apply_lut,
            ttl_secs: run.ttl_secs.clamp(20, MAX_PATCH_TTL_SECS),
        })?;
    }
    let mut session = runner.start_spotread(&build_spotread_persistent_args(&run.spotread)?)?;
    let settle = Duration::from_millis(run.settle_ms);
    let timeout = Duration::from_secs(run.reading_timeout_secs);
    let mut ordered: Vec<Option<MeasuredPatch>> = vec![None; sweep.patches.len()];
    for (step, &idx) in order.iter().enumerate() {
        let patch = &sweep.patches[idx];
        let ttl = if step == 0 {
            run.ttl_secs.clamp(20, MAX_PATCH_TTL_SECS)
        } else {
            run.ttl_secs
        };
        guard.set_patch(&PatchSetSpec {
            encoding,
            rgb: patch.rgb,
            surround_rgb: [0.0, 0.0, 0.0],
            window_area_fraction: run.area_fraction,
            apply_calibration_lut: sweep.apply_lut,
            ttl_secs: ttl,
        })?;
        runner.sleep(settle);
        let reading = session.read_next(timeout)?;
        ordered[idx] = Some(MeasuredPatch {
            id: patch.id.clone(),
            category: patch.category,
            rgb: patch.rgb,
            xyz: reading.xyz,
            yxy: reading.yxy,
        });
    }
    drop(session);
    drop(guard);
    let samples = ordered.into_iter().flatten().collect();
    Ok((probe, samples))
}

// Alternate dark and bright patches to prevent consecutive high-APL OLED ABL/thermal drift.
fn interleave_patch_order(patches: &[CalibrationPatch]) -> Vec<usize> {
    let mut by_level: Vec<usize> = (0..patches.len()).collect();
    by_level.sort_by(|&a, &b| {
        let sum_a = patches[a].rgb[0] + patches[a].rgb[1] + patches[a].rgb[2];
        let sum_b = patches[b].rgb[0] + patches[b].rgb[1] + patches[b].rgb[2];
        sum_a.total_cmp(&sum_b).then_with(|| a.cmp(&b))
    });
    let mut out = Vec::with_capacity(by_level.len());
    let (mut lo, mut hi) = (0_usize, by_level.len());
    while lo < hi {
        out.push(by_level[lo]);
        lo += 1;
        if lo < hi {
            hi -= 1;
            out.push(by_level[hi]);
        }
    }
    out
}

fn validate_run_config(run: &CalibrationRunConfig) -> Result<(), String> {
    validate_patch_spec(&PatchSetSpec {
        encoding: encoding_for_mode(run.mode),
        rgb: [0.0, 0.0, 0.0],
        surround_rgb: [0.0, 0.0, 0.0],
        window_area_fraction: run.area_fraction,
        apply_calibration_lut: false,
        ttl_secs: run.ttl_secs,
    })?;
    if run.reading_timeout_secs == 0 || run.reading_timeout_secs > 60 {
        return Err(format!(
            "reading-timeout-secs must be in 1..=60, got {}",
            run.reading_timeout_secs
        ));
    }
    Ok(())
}

pub(crate) fn write_ti3_file(path: &Path, text: &str) -> Result<(), String> {
    write_bytes_atomic(path, text.as_bytes())
}

pub(crate) fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if parent != Path::new(".") {
        fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create directory `{}`: {err}", parent.display()))?;
    }
    let (tmp_path, mut file) = create_temp_ti3_file(path, parent)?;
    let write_result = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to write `{}`: {err}", tmp_path.display()));
    }
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "failed to rename `{}` to `{}`: {err}",
            tmp_path.display(),
            path.display()
        ));
    }
    Ok(())
}

fn create_temp_ti3_file(path: &Path, parent: &Path) -> Result<(PathBuf, fs::File), String> {
    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);
    let file_name = path
        .file_name()
        .map_or_else(|| "calibration.ti3".into(), |name| name.to_string_lossy());
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(".{file_name}.{pid}.{seq}.tmp"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(file) => return Ok((tmp_path, file)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(format!(
                    "failed to create temp file `{}`: {err}",
                    tmp_path.display()
                ));
            }
        }
    }
    Err(format!(
        "failed to allocate unique temp file for `{}`",
        path.display()
    ))
}

struct ArgyllArtifacts {
    display_profile: Option<PathBuf>,
    devlink_profile: Option<PathBuf>,
    cube_profile: Option<PathBuf>,
}

fn resolve_source_profile(job: &CalibrateJob, peak_nits: f32) -> Result<PathBuf, String> {
    if let Some(path) = &job.source_profile {
        return Ok(path.clone());
    }
    let source_path = append_source_icc_extension(&job.out_base);
    let kind = match job.run.mode {
        CalibrationTargetMode::Hdr10Pq => SyntheticIccKind::Hdr10Pq {
            peak_nits: peak_nits.clamp(10.0, LINEAR_BT2020_MAX_NITS),
        },
        CalibrationTargetMode::SdrRgb => SyntheticIccKind::SdrSrgb,
    };
    write_synthetic_source_icc(&source_path, kind)?;
    Ok(source_path)
}

fn maybe_run_argyll_tools(
    job: &CalibrateJob,
    peak_nits: f32,
    runner: &mut dyn ProcessRunner,
) -> Result<ArgyllArtifacts, String> {
    if job.skip_tools {
        return Ok(ArgyllArtifacts {
            display_profile: None,
            devlink_profile: None,
            cube_profile: None,
        });
    }
    runner.run_tool(
        COLPROF_PROGRAM,
        &build_colprof_args(job.colprof_mode, &job.out_base)?,
    )?;
    let display_profile = append_icm_extension(&job.out_base);
    let source_profile = resolve_source_profile(job, peak_nits)?;
    let devlink_profile = append_devlink_extension(&job.out_base);
    let collink_mode = match job.run.mode {
        CalibrationTargetMode::Hdr10Pq => CollinkMode::Hdr10Pq,
        CalibrationTargetMode::SdrRgb => CollinkMode::Sdr {
            bt1886_black_point: job.bt1886_black_point,
        },
    };
    let collink_args = build_collink_args(&CollinkSpec {
        mode: collink_mode,
        lut_size: job.lut_size,
        source_profile: &source_profile,
        display_profile: &display_profile,
        devlink_output: &devlink_profile,
    })?;
    runner.run_tool(COLLINK_PROGRAM, &collink_args)?;
    let cube_profile = append_cube_extension(&job.out_base);
    Ok(ArgyllArtifacts {
        display_profile: Some(display_profile),
        devlink_profile: Some(devlink_profile),
        cube_profile: Some(cube_profile),
    })
}

fn is_white_patch(rgb: [f32; 3]) -> bool {
    rgb.iter().all(|&c| (c - 1.0).abs() <= 1e-4)
}

fn luminance_extents(samples: &[MeasuredPatch]) -> ([f32; 3], f32, f32) {
    let mut peak_xyz = [0.0_f32; 3];
    let mut white_xyz: Option<[f32; 3]> = None;
    let mut min_y = f32::INFINITY;
    for sample in samples {
        if sample.xyz[1] > peak_xyz[1] {
            peak_xyz = sample.xyz;
        }
        if is_white_patch(sample.rgb) && white_xyz.is_none_or(|w| sample.xyz[1] > w[1]) {
            white_xyz = Some(sample.xyz);
        }
        min_y = min_y.min(sample.xyz[1]);
    }
    // Prefer the 100% white patch so source ICC lumi matches colprof's normalized display lumi.
    let reference_xyz = white_xyz.filter(|w| w[1] > 0.0).unwrap_or(peak_xyz);
    let min_nits = if min_y.is_finite() {
        min_y.max(0.0)
    } else {
        0.0
    };
    (reference_xyz, reference_xyz[1].max(0.0), min_nits)
}

pub(crate) fn pq_to_nits(pq: f32) -> f32 {
    const M1_INV: f32 = 16384.0 / 2610.0;
    const M2_INV: f32 = 4096.0 / (2523.0 * 128.0);
    const C1: f32 = 3424.0 / 4096.0;
    const C2: f32 = (2413.0 / 4096.0) * 32.0;
    const C3: f32 = (2392.0 / 4096.0) * 32.0;
    let vp = pq.clamp(0.0, 1.0).powf(M2_INV);
    let num = (vp - C1).max(0.0);
    let den = (C2 - C3 * vp).max(1e-6);
    (num / den).powf(M1_INV) * LINEAR_BT2020_MAX_NITS
}

fn compute_eotf_max_error_pct(
    samples: &[MeasuredPatch],
    mode: CalibrationTargetMode,
    peak_nits: f32,
) -> f32 {
    if mode != CalibrationTargetMode::Hdr10Pq {
        return 0.0;
    }
    // Evaluate PQ tracking up to the panel's physical knee (exclude highlights clipped by peak).
    let upper_nits = (peak_nits * 0.98).max(10.0);
    samples
        .iter()
        .filter(|s| s.category == CalibrationPatchCategory::Grayscale)
        .filter_map(|s| {
            let target = pq_to_nits(s.rgb[1]);
            (target >= 10.0 && target <= upper_nits)
                .then(|| ((s.xyz[1] - target).abs() / target) * 100.0)
        })
        .fold(0.0_f32, f32::max)
}

pub fn format_calibrate_report(report: &CalibrateReport, as_json: bool) -> Result<String, String> {
    if as_json {
        let payload = json!({
            "output": report.output,
            "mode": mode_str(report.mode),
            "preset": report.preset_slug,
            "patch_count": report.patch_count,
            "peak_nits": report.peak_nits,
            "min_nits": report.min_nits,
            "ti3_path": report.ti3_path.display().to_string(),
            "display_profile": report.display_profile.as_ref().map(|p| p.display().to_string()),
            "devlink_profile": report.devlink_profile.as_ref().map(|p| p.display().to_string()),
            "cube_profile": report.cube_profile.as_ref().map(|p| p.display().to_string()),
            "probe_xyz": report.probe.map(|p| p.xyz),
            "samples": samples_to_json(&report.samples),
        });
        return serde_json::to_string_pretty(&payload).map_err(|e| e.to_string());
    }
    let mut out = format!(
        "Calibrated {} ({}, preset {}, {} patches, peak {:.2} nits, min {:.4} nits)\n  ti3: {}",
        report.output,
        mode_str(report.mode),
        report.preset_slug,
        report.patch_count,
        report.peak_nits,
        report.min_nits,
        report.ti3_path.display(),
    );
    if let Some(profile) = &report.display_profile {
        let _ = write!(out, "\n  icc: {}", profile.display());
    }
    if let Some(devlink) = &report.devlink_profile {
        let _ = write!(out, "\n  devlink: {}", devlink.display());
    }
    if let Some(cube) = &report.cube_profile {
        let _ = write!(out, "\n  cube: {}", cube.display());
    }
    Ok(out)
}

pub fn format_verify_report(report: &VerifyReport, as_json: bool) -> Result<String, String> {
    if as_json {
        let payload = json!({
            "output": report.output,
            "mode": mode_str(report.mode),
            "preset": report.preset_slug,
            "patch_count": report.patch_count,
            "peak_nits": report.peak_nits,
            "min_nits": report.min_nits,
            "eotf_max_error_pct": report.eotf_max_error_pct,
            "probe_xyz": report.probe.map(|p| p.xyz),
            "samples": samples_to_json(&report.samples),
        });
        return serde_json::to_string_pretty(&payload).map_err(|e| e.to_string());
    }
    Ok(format!(
        "Verified {} ({}, preset {}, {} patches, peak {:.2} nits, min {:.4} nits, max EOTF error {:.2}%)",
        report.output,
        mode_str(report.mode),
        report.preset_slug,
        report.patch_count,
        report.peak_nits,
        report.min_nits,
        report.eotf_max_error_pct,
    ))
}

fn samples_to_json(samples: &[MeasuredPatch]) -> Vec<Value> {
    samples
        .iter()
        .map(|s| {
            json!({
                "id": s.id,
                "category": s.category,
                "rgb": s.rgb,
                "xyz": s.xyz,
                "yxy": s.yxy,
            })
        })
        .collect()
}

const fn mode_str(mode: CalibrationTargetMode) -> &'static str {
    match mode {
        CalibrationTargetMode::Hdr10Pq => "hdr10-pq",
        CalibrationTargetMode::SdrRgb => "sdr-rgb",
    }
}
