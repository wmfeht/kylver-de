// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::time::Duration;

use kylver_core::hdr::{ciede2000_xyz_d65, d65_reference_white_xyz, delta_e_itp};
use serde::{Deserialize, Serialize};

mod argyll;
mod memory;
mod ti3;
mod transport;

#[cfg(test)]
mod tests;

pub use argyll::*;
pub use memory::*;
pub use ti3::*;
pub use transport::*;

pub const SPOTREAD_PROGRAM: &str = "spotread";
pub const COLPROF_PROGRAM: &str = "colprof";
pub const COLLINK_PROGRAM: &str = "collink";

pub const DEFAULT_SPOTREAD_TIMEOUT: Duration = Duration::from_secs(15);
pub const DEFAULT_SENSOR_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
pub const DEFAULT_PROCESS_TIMEOUT: Duration = Duration::from_secs(900);

pub const SYSTEM_CCSS_DIRS: &[&str] = &[
    "/usr/share/color/argyll/ref",
    "/usr/share/argyllcms/ref",
    "/usr/share/DisplayCAL/corrections",
];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArgyllToolStatus {
    pub spotread: Option<PathBuf>,
    pub colprof: Option<PathBuf>,
    pub collink: Option<PathBuf>,
}

impl ArgyllToolStatus {
    #[must_use]
    pub const fn all_present(&self) -> bool {
        self.spotread.is_some() && self.colprof.is_some() && self.collink.is_some()
    }

    #[must_use]
    pub fn missing(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.spotread.is_none() {
            out.push(SPOTREAD_PROGRAM);
        }
        if self.colprof.is_none() {
            out.push(COLPROF_PROGRAM);
        }
        if self.collink.is_none() {
            out.push(COLLINK_PROGRAM);
        }
        out
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SensorProbeResult {
    pub connected: bool,
    pub instrument_name: Option<String>,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CcssEntry {
    pub name: String,
    pub path: PathBuf,
    pub source_dir: PathBuf,
    pub technology: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpotSessionConfig {
    pub display_type: Option<String>,
    pub ccss_path: Option<PathBuf>,
    pub skip_initial_calibration: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpotMeasureRequest {
    pub session: SpotSessionConfig,
    pub settle_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpotReading {
    pub xyz: [f32; 3],
    pub yxy: Option<[f32; 3]>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ColprofMode {
    #[default]
    XyzClutFallbackMatrix,
    XyzClutDiagnostic,
    ShaperMatrixSdr,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColprofRequest {
    pub out_base: PathBuf,
    pub mode: ColprofMode,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LutSize {
    #[default]
    Size33,
    Size65,
}

impl LutSize {
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::Size33 => 33,
            Self::Size65 => 65,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CollinkMode {
    Hdr10Pq,
    Sdr { bt1886_black_point: bool },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollinkRequest {
    pub mode: CollinkMode,
    pub lut_size: LutSize,
    pub source_profile: PathBuf,
    pub display_profile: PathBuf,
    pub devlink_output: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollinkResult {
    pub devlink_path: PathBuf,
    pub cube_path: PathBuf,
    pub lut_size: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VerificationPatchInput {
    pub id: String,
    pub target_xyz: [f32; 3],
    pub measured_xyz: [f32; 3],
    pub is_neutral: bool,
    pub is_white_point: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VerificationPatchResult {
    pub id: String,
    pub target_xyz: [f32; 3],
    pub measured_xyz: [f32; 3],
    pub de2000: f32,
    pub de_itp: f32,
    pub eotf_error_pct: Option<f32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VerificationSummary {
    pub avg_de2000: f32,
    pub max_de2000: f32,
    pub p95_de2000: f32,
    pub avg_de_itp: f32,
    pub max_de_itp: f32,
    pub white_point_cct_k: f32,
    pub white_point_de2000: f32,
    pub peak_nits: f32,
    pub min_nits: f32,
    pub eotf_max_error_pct: f32,
    pub patches: Vec<VerificationPatchResult>,
}

pub fn compute_verification_summary(
    inputs: &[VerificationPatchInput],
    ref_white_y_nits: f32,
) -> Result<VerificationSummary, CalibrationError> {
    if inputs.is_empty() {
        return Err(CalibrationError::InvalidInput(
            "verification patch set must not be empty".to_owned(),
        ));
    }
    if !ref_white_y_nits.is_finite() || ref_white_y_nits <= 0.0 {
        return Err(CalibrationError::InvalidInput(
            "reference white luminance must be finite and positive".to_owned(),
        ));
    }
    let ref_white = d65_reference_white_xyz(ref_white_y_nits);
    let mut patches = Vec::with_capacity(inputs.len());
    let mut de2000_values = Vec::with_capacity(inputs.len());
    let mut stats = VerificationAccum::default();

    for input in inputs {
        let result = evaluate_verification_patch(input, ref_white)?;
        de2000_values.push(result.de2000);
        stats.record(input, &result);
        patches.push(result);
    }

    let count = patches.len() as f32;
    Ok(VerificationSummary {
        avg_de2000: stats.de2000_sum / count,
        max_de2000: stats.max_de2000,
        p95_de2000: percentile_95(&mut de2000_values),
        avg_de_itp: stats.de_itp_sum / count,
        max_de_itp: stats.max_de_itp,
        white_point_cct_k: stats.white_point.map_or(0.0, |(xyz, _)| cct_from_xyz(xyz)),
        white_point_de2000: stats.white_point.map_or(0.0, |(_, de)| de),
        peak_nits: stats.peak_nits,
        min_nits: stats.min_nits,
        eotf_max_error_pct: stats.eotf_max_error_pct,
        patches,
    })
}

struct VerificationAccum {
    de2000_sum: f32,
    max_de2000: f32,
    de_itp_sum: f32,
    max_de_itp: f32,
    peak_nits: f32,
    min_nits: f32,
    eotf_max_error_pct: f32,
    white_point: Option<([f32; 3], f32)>,
}

impl Default for VerificationAccum {
    fn default() -> Self {
        Self {
            de2000_sum: 0.0,
            max_de2000: 0.0,
            de_itp_sum: 0.0,
            max_de_itp: 0.0,
            peak_nits: 0.0,
            min_nits: f32::INFINITY,
            eotf_max_error_pct: 0.0,
            white_point: None,
        }
    }
}

impl VerificationAccum {
    fn record(&mut self, input: &VerificationPatchInput, result: &VerificationPatchResult) {
        let measured_y = input.measured_xyz[1].max(0.0);
        self.de2000_sum += result.de2000;
        self.max_de2000 = self.max_de2000.max(result.de2000);
        self.de_itp_sum += result.de_itp;
        self.max_de_itp = self.max_de_itp.max(result.de_itp);
        self.peak_nits = self.peak_nits.max(measured_y);
        self.min_nits = self.min_nits.min(measured_y);
        if let Some(err_pct) = result.eotf_error_pct {
            self.eotf_max_error_pct = self.eotf_max_error_pct.max(err_pct);
        }
        if input.is_white_point {
            self.white_point = Some((input.measured_xyz, result.de2000));
        }
    }
}

fn evaluate_verification_patch(
    input: &VerificationPatchInput,
    ref_white: [f32; 3],
) -> Result<VerificationPatchResult, CalibrationError> {
    if !is_finite_xyz(input.target_xyz) || !is_finite_xyz(input.measured_xyz) {
        return Err(CalibrationError::InvalidInput(format!(
            "patch '{}' contains non-finite XYZ values",
            input.id
        )));
    }
    let de2000 = ciede2000_xyz_d65(input.target_xyz, input.measured_xyz, ref_white);
    let de_itp = delta_e_itp(input.target_xyz, input.measured_xyz);
    let eotf_error_pct = if input.is_neutral && input.target_xyz[1] > 0.01 {
        Some(((input.measured_xyz[1] - input.target_xyz[1]).abs() / input.target_xyz[1]) * 100.0)
    } else {
        None
    };
    Ok(VerificationPatchResult {
        id: input.id.clone(),
        target_xyz: input.target_xyz,
        measured_xyz: input.measured_xyz,
        de2000,
        de_itp,
        eotf_error_pct,
    })
}

fn percentile_95(values: &mut [f32]) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(f32::total_cmp);
    let rank = ((values.len() as f64) * 0.95).ceil() as usize;
    values[rank.saturating_sub(1).min(values.len() - 1)]
}

fn is_finite_xyz(xyz: [f32; 3]) -> bool {
    xyz.iter().all(|v| v.is_finite())
}

#[must_use]
pub fn cct_from_xyz(xyz: [f32; 3]) -> f32 {
    if !is_finite_xyz(xyz) {
        return 0.0;
    }
    let sum = f64::from(xyz[0]) + f64::from(xyz[1]) + f64::from(xyz[2]);
    if !sum.is_finite() || sum <= 1e-6 {
        return 0.0;
    }
    let x = f64::from(xyz[0]) / sum;
    let y = f64::from(xyz[1]) / sum;
    let denom = 0.1858 - y;
    if denom.abs() <= 1e-6 {
        return 0.0;
    }
    // McCamy correlated color temperature approximation.
    let n = (x - 0.3320) / denom;
    let cct = 449.0 * n.powi(3) + 3525.0 * n.powi(2) + 6823.3 * n + 5520.33;
    if cct.is_finite() && cct > 0.0 {
        cct as f32
    } else {
        0.0
    }
}
