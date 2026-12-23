// SPDX-License-Identifier: MIT

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use kylver_protocol::ipc::CalibrationPatchEncoding;

use super::{
    LINEAR_BT2020_MAX_NITS, MAX_PATCH_AREA_FRACTION, MAX_PATCH_TTL_SECS, MIN_PATCH_AREA_FRACTION,
    MIN_PATCH_TTL_SECS, MeasuredPatch, PatchSetSpec, SpotReading, SpotSessionConfig,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColprofMode {
    XyzClutFallbackMatrix,
    XyzClutDiagnostic,
    ShaperMatrixSdr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollinkMode {
    Hdr10Pq,
    Sdr { bt1886_black_point: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollinkSpec<'a> {
    pub mode: CollinkMode,
    pub lut_size: u32,
    pub source_profile: &'a Path,
    pub display_profile: &'a Path,
    pub devlink_output: &'a Path,
}

const STDERR_PATTERNS: &[(&[&str], &str)] = &[
    (
        &["no instrument", "couldn't find instrument"],
        "no colorimeter instrument found",
    ),
    (
        &["permission denied", "eacces", "udev", "libusb_open"],
        "USB permission denied for colorimeter",
    ),
    (
        &["calibration cap", "dark calibration failed", "shutter"],
        "sensor calibration failed",
    ),
];

#[must_use]
pub fn append_icm_extension(out_base: &Path) -> PathBuf {
    append_suffix(out_base, ".icm")
}

#[must_use]
pub fn append_ti3_extension(out_base: &Path) -> PathBuf {
    append_suffix(out_base, ".ti3")
}

#[must_use]
pub fn append_devlink_extension(out_base: &Path) -> PathBuf {
    append_suffix(out_base, "-devlink.icm")
}

#[must_use]
pub fn append_source_icc_extension(out_base: &Path) -> PathBuf {
    append_suffix(out_base, "-source.icm")
}

#[must_use]
pub fn append_cube_extension(out_base: &Path) -> PathBuf {
    append_suffix(out_base, "-devlink.cube")
}

fn append_suffix(base: &Path, suffix: &str) -> PathBuf {
    let mut path = base.as_os_str().to_owned();
    path.push(suffix);
    PathBuf::from(path)
}

pub fn build_spotread_persistent_args(config: &SpotSessionConfig) -> Result<Vec<String>, String> {
    build_spotread_args_inner(config, false)
}

pub fn build_spotread_probe_args(config: &SpotSessionConfig) -> Result<Vec<String>, String> {
    build_spotread_args_inner(config, true)
}

fn build_spotread_args_inner(
    config: &SpotSessionConfig,
    one_shot: bool,
) -> Result<Vec<String>, String> {
    let mut args = vec!["-e".to_owned()];
    // Omit -O for persistent sessions because ArgyllCMS exits after one reading when -O is set.
    if one_shot {
        args.push("-O".to_owned());
    }
    args.push("-x".to_owned());
    if !one_shot && config.skip_initial_calibration {
        args.push("-N".to_owned());
    }
    if let Some(display_type) = &config.display_type {
        let trimmed = display_type.trim();
        validate_cli_arg("display-type", trimmed)?;
        args.push("-y".to_owned());
        args.push(trimmed.to_owned());
    }
    if let Some(ccss_path) = &config.ccss_path {
        let text = path_to_arg("ccss", ccss_path)?;
        args.push("-X".to_owned());
        args.push(text);
    }
    Ok(args)
}

pub fn build_colprof_args(mode: ColprofMode, out_base: &Path) -> Result<Vec<String>, String> {
    let base = path_to_arg("out-base", out_base)?;
    let out_icm = path_to_arg("out-base", &append_icm_extension(out_base))?;
    let mode_flag = match mode {
        ColprofMode::XyzClutFallbackMatrix => "-aX",
        ColprofMode::XyzClutDiagnostic => "-ax",
        ColprofMode::ShaperMatrixSdr => "-as",
    };
    Ok(vec![
        "-v".to_owned(),
        "-qh".to_owned(),
        mode_flag.to_owned(),
        "-O".to_owned(),
        out_icm,
        base,
    ])
}

pub const fn is_valid_lut_size(size: u32) -> bool {
    matches!(size, 33 | 65)
}

pub fn build_collink_args(spec: &CollinkSpec<'_>) -> Result<Vec<String>, String> {
    if !is_valid_lut_size(spec.lut_size) {
        return Err(format!("lut-size must be 33 or 65, got {}", spec.lut_size));
    }
    let src = path_to_arg("source-profile", spec.source_profile)?;
    let display = path_to_arg("display-profile", spec.display_profile)?;
    let devlink = path_to_arg("devlink-output", spec.devlink_output)?;
    // Place -G before another flag because ArgyllCMS parses -G [file] as an optional path argument.
    let mut args = vec![
        "-v".to_owned(),
        "-qh".to_owned(),
        "-3c".to_owned(),
        "-G".to_owned(),
    ];
    match spec.mode {
        CollinkMode::Hdr10Pq => {
            args.push("-ia".to_owned());
            args.push("-r".to_owned());
            args.push(spec.lut_size.to_string());
        }
        CollinkMode::Sdr { bt1886_black_point } => {
            args.push("-ir".to_owned());
            args.push("-r".to_owned());
            args.push(spec.lut_size.to_string());
            if bt1886_black_point {
                args.push("-B".to_owned());
            }
        }
    }
    args.push(src);
    args.push(display);
    args.push(devlink);
    Ok(args)
}

fn validate_cli_arg(label: &str, value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{label} must not be empty"));
    }
    if value.starts_with('-') {
        return Err(format!("{label} must not start with '-'"));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("{label} must not contain control characters"));
    }
    Ok(())
}

fn path_to_arg(label: &str, path: &Path) -> Result<String, String> {
    let text = path
        .to_str()
        .ok_or_else(|| format!("{label} must be valid UTF-8"))?;
    validate_cli_arg(label, text)?;
    Ok(text.to_owned())
}

pub fn validate_patch_spec(spec: &PatchSetSpec) -> Result<(), String> {
    let max_val = match spec.encoding {
        CalibrationPatchEncoding::PqBt2020 | CalibrationPatchEncoding::SdrRgb => 1.0,
        CalibrationPatchEncoding::LinearBt2020Nits => LINEAR_BT2020_MAX_NITS,
    };
    validate_triplet("rgb", spec.rgb, max_val)?;
    validate_triplet("surround", spec.surround_rgb, max_val)?;
    if !is_valid_area(spec.window_area_fraction) {
        return Err(format!(
            "area must be a finite number in {MIN_PATCH_AREA_FRACTION}..={MAX_PATCH_AREA_FRACTION}, got `{}`",
            spec.window_area_fraction
        ));
    }
    if !(MIN_PATCH_TTL_SECS..=MAX_PATCH_TTL_SECS).contains(&spec.ttl_secs) {
        return Err(format!(
            "ttl-secs must be in {MIN_PATCH_TTL_SECS}..={MAX_PATCH_TTL_SECS}, got `{}`",
            spec.ttl_secs
        ));
    }
    Ok(())
}

fn is_valid_area(area: f32) -> bool {
    area.is_finite() && (MIN_PATCH_AREA_FRACTION..=MAX_PATCH_AREA_FRACTION).contains(&area)
}

fn validate_triplet(label: &str, values: [f32; 3], max_val: f32) -> Result<(), String> {
    for value in values {
        if !value.is_finite() || !(0.0..=max_val).contains(&value) {
            return Err(format!(
                "{label} components must be finite numbers in 0.0..={max_val}, got `{value}`"
            ));
        }
    }
    Ok(())
}

#[derive(Default)]
pub struct SpotReadLineParser {
    pending_xyz: Option<[f32; 3]>,
}

impl SpotReadLineParser {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed_line(&mut self, line: &str) -> Result<Option<SpotReading>, String> {
        let trimmed = line.trim();
        if let Some(after_xyz) = trimmed.strip_prefix("Result is XYZ:") {
            return self.record_xyz_line(after_xyz);
        }
        match self.pending_xyz.take() {
            Some(xyz) => Ok(Some(SpotReading {
                xyz,
                yxy: parse_yxy_line(trimmed)?,
            })),
            None => Ok(None),
        }
    }

    fn record_xyz_line(&mut self, after_xyz: &str) -> Result<Option<SpotReading>, String> {
        let (xyz, inline_yxy) = parse_result_xyz_payload(after_xyz)?;
        if inline_yxy.is_some() {
            self.pending_xyz = None;
            return Ok(Some(SpotReading {
                xyz,
                yxy: inline_yxy,
            }));
        }
        self.pending_xyz = Some(xyz);
        Ok(None)
    }

    #[must_use]
    pub fn finish(self) -> Option<SpotReading> {
        self.pending_xyz.map(|xyz| SpotReading { xyz, yxy: None })
    }
}

pub fn parse_spotread_output(stdout: &str) -> Result<SpotReading, String> {
    let mut parser = SpotReadLineParser::new();
    for line in stdout.lines() {
        if let Some(reading) = parser.feed_line(line)? {
            return Ok(reading);
        }
    }
    parser
        .finish()
        .ok_or_else(|| "spotread output contained no 'Result is XYZ:' line".to_owned())
}

fn parse_result_xyz_payload(payload: &str) -> Result<([f32; 3], Option<[f32; 3]>), String> {
    let (xyz_part, suffix) = match payload.split_once(',') {
        Some((head, tail)) => (head.trim(), Some(tail.trim())),
        None => (payload.trim(), None),
    };
    let xyz = parse_exact_triplet(xyz_part, "XYZ")?;
    let yxy = match suffix {
        None => None,
        Some(tail) if tail.starts_with("Yxy:") => parse_yxy_line(tail)?,
        Some(tail) => {
            return Err(format!(
                "unexpected trailing text in spotread XYZ line: '{tail}'"
            ));
        }
    };
    Ok((xyz, yxy))
}

fn parse_yxy_line(line: &str) -> Result<Option<[f32; 3]>, String> {
    let Some(rest) = line.strip_prefix("Yxy:") else {
        return Ok(None);
    };
    let yxy_part = rest.split(',').next().unwrap_or(rest).trim();
    Ok(Some(parse_exact_triplet(yxy_part, "Yxy")?))
}

fn parse_exact_triplet(text: &str, field: &str) -> Result<[f32; 3], String> {
    let mut parts = text.split_whitespace();
    let a = parse_finite_component(parts.next(), field)?;
    let b = parse_finite_component(parts.next(), field)?;
    let c = parse_finite_component(parts.next(), field)?;
    if parts.next().is_some() {
        return Err(format!(
            "unexpected extra token in spotread {field}: '{text}'"
        ));
    }
    Ok([a, b, c])
}

fn parse_finite_component(token: Option<&str>, field: &str) -> Result<f32, String> {
    let raw = token.ok_or_else(|| format!("missing component in spotread {field}"))?;
    let value = raw
        .parse::<f32>()
        .map_err(|_| format!("invalid number '{raw}' in spotread {field}"))?;
    if !value.is_finite() {
        return Err(format!("non-finite value '{raw}' in spotread {field}"));
    }
    Ok(value)
}

pub(crate) fn classify_stderr(stderr: &str) -> Option<String> {
    let trimmed = stderr.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    STDERR_PATTERNS
        .iter()
        .find(|(keys, _)| keys.iter().any(|k| lower.contains(k)))
        .map(|(_, label)| format!("{label}: {trimmed}"))
}

pub fn format_ti3(luminance_xyz: [f32; 3], samples: &[MeasuredPatch]) -> Result<String, String> {
    if samples.is_empty() {
        return Err("ti3 sample list must not be empty".to_owned());
    }
    if !luminance_xyz.iter().all(|v| v.is_finite()) || luminance_xyz[1] <= 0.0 {
        return Err("ti3 luminance XYZ must be finite with positive Y".to_owned());
    }
    let mut out = String::with_capacity(samples.len() * 64 + 256);
    let _ = writeln!(out, "CTI3");
    let _ = writeln!(
        out,
        "DESCRIPTOR \"Argyll Calibration Target chart information 3\""
    );
    let _ = writeln!(out, "ORIGINATOR \"kylver-de\"");
    let _ = writeln!(out, "DEVICE_CLASS \"DISPLAY\"");
    let _ = writeln!(out, "COLOR_REP \"RGB_XYZ\"");
    let _ = writeln!(
        out,
        "LUMINANCE_XYZ_CDM2 \"{:.6} {:.6} {:.6}\"",
        luminance_xyz[0], luminance_xyz[1], luminance_xyz[2]
    );
    let _ = writeln!(out, "NUMBER_OF_FIELDS 7");
    let _ = writeln!(out, "BEGIN_DATA_FORMAT");
    let _ = writeln!(out, "SAMPLE_ID RGB_R RGB_G RGB_B XYZ_X XYZ_Y XYZ_Z");
    let _ = writeln!(out, "END_DATA_FORMAT");
    let _ = writeln!(out, "NUMBER_OF_SETS {}", samples.len());
    let _ = writeln!(out, "BEGIN_DATA");
    for (idx, sample) in samples.iter().enumerate() {
        validate_triplet("ti3 rgb", sample.rgb, 1.0)?;
        if !sample.xyz.iter().all(|v| v.is_finite()) {
            return Err(format!("ti3 sample {} XYZ must be finite", idx + 1));
        }
        let _ = writeln!(
            out,
            "{} {:.6} {:.6} {:.6} {:.6} {:.6} {:.6}",
            idx + 1,
            sample.rgb[0] * 100.0,
            sample.rgb[1] * 100.0,
            sample.rgb[2] * 100.0,
            sample.xyz[0],
            sample.xyz[1],
            sample.xyz[2]
        );
    }
    let _ = writeln!(out, "END_DATA");
    Ok(out)
}
