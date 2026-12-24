// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::fs;
use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use kylver_core::hdr::{MAX_CUBE_FILE_BYTES, parse_cube};

use super::{
    ArgyllToolStatus, COLLINK_PROGRAM, COLPROF_PROGRAM, CalibrationError, CcssEntry, CollinkMode,
    CollinkRequest, CollinkResult, ColprofMode, ColprofRequest, SPOTREAD_PROGRAM, SYSTEM_CCSS_DIRS,
    SensorProbeResult, SpotReading, SpotSessionConfig,
};

const MAX_CCSS_HEADER_BYTES: usize = 4096;

#[must_use]
pub fn discover_tools() -> ArgyllToolStatus {
    let dirs = std::env::var_os("PATH")
        .map(|raw| std::env::split_paths(&raw).collect::<Vec<_>>())
        .unwrap_or_default();
    discover_tools_in_dirs(&dirs)
}

#[must_use]
pub fn discover_tools_in_dirs(dirs: &[PathBuf]) -> ArgyllToolStatus {
    ArgyllToolStatus {
        spotread: find_executable_in_dirs(dirs, SPOTREAD_PROGRAM),
        colprof: find_executable_in_dirs(dirs, COLPROF_PROGRAM),
        collink: find_executable_in_dirs(dirs, COLLINK_PROGRAM),
    }
}

fn find_executable_in_dirs(dirs: &[PathBuf], program: &str) -> Option<PathBuf> {
    dirs.iter()
        .map(|dir| dir.join(program))
        .find(|candidate| is_executable_file(candidate))
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    meta.is_file() && (meta.permissions().mode() & 0o111 != 0)
}

#[must_use]
pub fn default_ccss_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = SYSTEM_CCSS_DIRS.iter().map(PathBuf::from).collect();
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(data_home).join("DisplayCAL/corrections"));
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(home).join(".local/share/DisplayCAL/corrections"));
    }
    dirs
}

#[must_use]
pub fn list_ccss_in_dirs(dirs: &[PathBuf]) -> Vec<CcssEntry> {
    let mut seen = BTreeSet::new();
    let mut entries = Vec::new();
    for dir in dirs {
        let mut scan = CcssScan {
            root: dir,
            seen: &mut seen,
            out: &mut entries,
        };
        scan.scan_dir(dir, 2);
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.path.cmp(&b.path)));
    entries
}

struct CcssScan<'a> {
    root: &'a Path,
    seen: &'a mut BTreeSet<PathBuf>,
    out: &'a mut Vec<CcssEntry>,
}

impl CcssScan<'_> {
    fn scan_dir(&mut self, dir: &Path, depth_left: usize) {
        let Ok(read_dir) = fs::read_dir(dir) else {
            return;
        };
        for item in read_dir.flatten() {
            self.visit_entry(item.path(), depth_left);
        }
    }

    fn visit_entry(&mut self, path: PathBuf, depth_left: usize) {
        if path.is_dir() {
            if depth_left > 0 {
                self.scan_dir(&path, depth_left - 1);
            }
            return;
        }
        if !is_ccss_file(&path) {
            return;
        }
        let key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if !self.seen.insert(key) {
            return;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        let technology = read_ccss_technology(&path);
        self.out.push(CcssEntry {
            name,
            path,
            source_dir: self.root.to_path_buf(),
            technology,
        });
    }
}

fn is_ccss_file(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("ccss"))
}

fn read_ccss_technology(path: &Path) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let mut buf = String::new();
    let _ = file
        .take(MAX_CCSS_HEADER_BYTES as u64)
        .read_to_string(&mut buf)
        .ok()?;
    for line in buf.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("TECHNOLOGY") {
            let value = rest.trim().trim_matches('"').trim();
            if !value.is_empty() {
                return Some(value.to_owned());
            }
        }
    }
    None
}

#[derive(Clone, Copy)]
enum CliArgKind {
    DisplayType,
    CcssPath,
    OutBase,
    SourceProfile,
    DisplayProfile,
    DevlinkOutput,
}

impl CliArgKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::DisplayType => "display_type",
            Self::CcssPath => "ccss_path",
            Self::OutBase => "out_base",
            Self::SourceProfile => "source_profile",
            Self::DisplayProfile => "display_profile",
            Self::DevlinkOutput => "devlink_output",
        }
    }
}

pub fn build_spotread_args(config: &SpotSessionConfig) -> Result<Vec<String>, CalibrationError> {
    build_spotread_args_inner(config, false)
}

pub fn build_spotread_one_shot_args(
    config: &SpotSessionConfig,
) -> Result<Vec<String>, CalibrationError> {
    build_spotread_args_inner(config, true)
}

fn build_spotread_args_inner(
    config: &SpotSessionConfig,
    one_shot: bool,
) -> Result<Vec<String>, CalibrationError> {
    let mut args = vec!["-e".to_owned()];
    // Omit -O for persistent sessions because ArgyllCMS exits after one reading when -O is set.
    if one_shot {
        args.push("-O".to_owned());
    }
    args.push("-x".to_owned());
    if config.skip_initial_calibration {
        args.push("-N".to_owned());
    }
    if let Some(display_type) = &config.display_type {
        let trimmed = display_type.trim();
        validate_cli_arg(CliArgKind::DisplayType, trimmed)?;
        args.push("-y".to_owned());
        args.push(trimmed.to_owned());
    }
    if let Some(ccss_path) = &config.ccss_path {
        let text = path_to_arg(CliArgKind::CcssPath, ccss_path)?;
        args.push("-X".to_owned());
        args.push(text);
    }
    Ok(args)
}

pub(crate) fn append_icm_extension(out_base: &Path) -> PathBuf {
    let mut path = out_base.as_os_str().to_owned();
    path.push(".icm");
    PathBuf::from(path)
}

pub fn build_colprof_args(request: &ColprofRequest) -> Result<Vec<String>, CalibrationError> {
    let out_base = path_to_arg(CliArgKind::OutBase, &request.out_base)?;
    let out_icm = path_to_arg(
        CliArgKind::OutBase,
        &append_icm_extension(&request.out_base),
    )?;
    let mode_flag = match request.mode {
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
        out_base,
    ])
}

pub fn build_collink_args(request: &CollinkRequest) -> Result<Vec<String>, CalibrationError> {
    let src = path_to_arg(CliArgKind::SourceProfile, &request.source_profile)?;
    let display = path_to_arg(CliArgKind::DisplayProfile, &request.display_profile)?;
    let devlink = path_to_arg(CliArgKind::DevlinkOutput, &request.devlink_output)?;

    // Place -G before another flag because ArgyllCMS treats -G [file] as taking an optional path.
    let mut args = vec![
        "-v".to_owned(),
        "-qh".to_owned(),
        "-3c".to_owned(),
        "-G".to_owned(),
    ];
    match request.mode {
        CollinkMode::Hdr10Pq => {
            args.push("-ia".to_owned());
            args.push("-r".to_owned());
            args.push(request.lut_size.as_u32().to_string());
        }
        CollinkMode::Sdr { bt1886_black_point } => {
            args.push("-ir".to_owned());
            args.push("-r".to_owned());
            args.push(request.lut_size.as_u32().to_string());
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

fn validate_cli_arg(kind: CliArgKind, value: &str) -> Result<(), CalibrationError> {
    let label = kind.as_str();
    if value.is_empty() {
        return Err(CalibrationError::InvalidInput(format!(
            "{label} must not be empty"
        )));
    }
    if value.starts_with('-') {
        return Err(CalibrationError::InvalidInput(format!(
            "{label} must not start with '-'"
        )));
    }
    if value.chars().any(char::is_control) {
        return Err(CalibrationError::InvalidInput(format!(
            "{label} must not contain control characters"
        )));
    }
    Ok(())
}

fn path_to_arg(kind: CliArgKind, path: &Path) -> Result<String, CalibrationError> {
    let text = path.to_str().ok_or_else(|| {
        CalibrationError::InvalidInput(format!("{} must be valid UTF-8", kind.as_str()))
    })?;
    validate_cli_arg(kind, text)?;
    Ok(text.to_owned())
}

pub fn locate_and_validate_cube(devlink_path: &Path) -> Result<CollinkResult, CalibrationError> {
    let cube_path = find_sidecar_cube(devlink_path).ok_or_else(|| {
        CalibrationError::CommandFailed(format!(
            "collink did not produce a sidecar .cube next to '{}'",
            devlink_path.display()
        ))
    })?;
    let meta = fs::metadata(&cube_path).map_err(|err| CalibrationError::Io(err.to_string()))?;
    let len = usize::try_from(meta.len()).unwrap_or(usize::MAX);
    if len > MAX_CUBE_FILE_BYTES {
        return Err(CalibrationError::InvalidOutput(format!(
            "sidecar .cube exceeds {MAX_CUBE_FILE_BYTES} bytes"
        )));
    }
    let content =
        fs::read_to_string(&cube_path).map_err(|err| CalibrationError::Io(err.to_string()))?;
    let lut = parse_cube(&content)
        .map_err(|err| CalibrationError::InvalidOutput(format!("invalid .cube output: {err}")))?;
    Ok(CollinkResult {
        devlink_path: devlink_path.to_path_buf(),
        cube_path,
        lut_size: lut.lut_3d_size(),
    })
}

fn find_sidecar_cube(devlink_path: &Path) -> Option<PathBuf> {
    let with_replaced_ext = devlink_path.with_extension("cube");
    if with_replaced_ext.is_file() {
        return Some(with_replaced_ext);
    }
    let mut appended = devlink_path.as_os_str().to_owned();
    appended.push(".cube");
    let appended_path = PathBuf::from(appended);
    appended_path.is_file().then_some(appended_path)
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

    pub fn feed_line(&mut self, line: &str) -> Result<Option<SpotReading>, CalibrationError> {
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

    fn record_xyz_line(
        &mut self,
        after_xyz: &str,
    ) -> Result<Option<SpotReading>, CalibrationError> {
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

    pub fn finish(self) -> Option<SpotReading> {
        self.pending_xyz.map(|xyz| SpotReading { xyz, yxy: None })
    }
}

pub fn parse_spotread_output(stdout: &str) -> Result<SpotReading, CalibrationError> {
    let mut parser = SpotReadLineParser::new();
    for line in stdout.lines() {
        if let Some(reading) = parser.feed_line(line)? {
            return Ok(reading);
        }
    }
    parser.finish().ok_or_else(|| {
        CalibrationError::InvalidOutput("spotread output contained no 'Result is XYZ:' line".into())
    })
}

#[derive(Clone, Copy)]
enum SpotField {
    Xyz,
    Yxy,
}

impl SpotField {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Xyz => "XYZ",
            Self::Yxy => "Yxy",
        }
    }
}

fn parse_result_xyz_payload(
    payload: &str,
) -> Result<([f32; 3], Option<[f32; 3]>), CalibrationError> {
    let (xyz_part, suffix) = match payload.split_once(',') {
        Some((head, tail)) => (head.trim(), Some(tail.trim())),
        None => (payload.trim(), None),
    };
    let xyz = parse_exact_triplet(xyz_part, SpotField::Xyz)?;
    let yxy = match suffix {
        Some(tail) if tail.starts_with("Yxy:") => parse_yxy_line(tail)?,
        _ => None,
    };
    Ok((xyz, yxy))
}

fn parse_yxy_line(line: &str) -> Result<Option<[f32; 3]>, CalibrationError> {
    let Some(rest) = line.strip_prefix("Yxy:") else {
        return Ok(None);
    };
    let yxy_part = rest.split(',').next().unwrap_or(rest).trim();
    Ok(Some(parse_exact_triplet(yxy_part, SpotField::Yxy)?))
}

fn parse_exact_triplet(text: &str, field: SpotField) -> Result<[f32; 3], CalibrationError> {
    let mut parts = text.split_whitespace();
    let a = parse_finite_f32(parts.next(), field.as_str())?;
    let b = parse_finite_f32(parts.next(), field.as_str())?;
    let c = parse_finite_f32(parts.next(), field.as_str())?;
    if parts.next().is_some() {
        return Err(CalibrationError::InvalidOutput(format!(
            "unexpected extra token in spotread {}: '{text}'",
            field.as_str()
        )));
    }
    Ok([a, b, c])
}

fn parse_finite_f32(token: Option<&str>, label: &'static str) -> Result<f32, CalibrationError> {
    let raw = token.ok_or_else(|| {
        CalibrationError::InvalidOutput(format!("missing component in spotread {label}"))
    })?;
    let val = raw.parse::<f32>().map_err(|_| {
        CalibrationError::InvalidOutput(format!("invalid number '{raw}' in spotread {label}"))
    })?;
    if !val.is_finite() {
        return Err(CalibrationError::InvalidOutput(format!(
            "non-finite value '{raw}' in spotread {label}"
        )));
    }
    Ok(val)
}

#[must_use]
pub fn classify_spotread_error(stderr: &str) -> Option<CalibrationError> {
    let trimmed = stderr.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if is_no_instrument_message(&lower) {
        return Some(CalibrationError::NoInstrument(trimmed.to_owned()));
    }
    if is_usb_permission_message(&lower) {
        return Some(CalibrationError::PermissionDenied(trimmed.to_owned()));
    }
    if is_calibration_cap_error(&lower) {
        return Some(CalibrationError::CalibrationCap(trimmed.to_owned()));
    }
    None
}

fn is_no_instrument_message(lower: &str) -> bool {
    lower.contains("no instrument found")
        || lower.contains("no instruments found")
        || lower.contains("failed to find any instrument")
        || lower.contains("couldn't find instrument")
}

fn is_usb_permission_message(lower: &str) -> bool {
    lower.contains("permission denied")
        || lower.contains("eacces")
        || lower.contains("libusb_open")
        || lower.contains("udev")
        || (lower.contains("instrument access failed") && lower.contains("usb"))
        || lower.contains("cannot open usb")
        || lower.contains("could not open usb")
}

fn is_calibration_cap_error(lower: &str) -> bool {
    lower.contains("calibration cap")
        || lower.contains("dark calibration failed")
        || lower.contains("shutter")
        || lower.contains("calibration failed")
        || lower.contains("sensor calibration error")
}

pub fn parse_sensor_probe_output(stdout: &str, stderr: &str) -> SensorProbeResult {
    if let Some(err) = classify_spotread_error(stderr) {
        return SensorProbeResult {
            connected: false,
            instrument_name: None,
            detail: err.to_string(),
        };
    }
    let combined = format!("{stdout}\n{stderr}");
    let instrument_name = extract_instrument_name(&combined);
    let connected = instrument_name.is_some();
    let detail = instrument_name
        .clone()
        .unwrap_or_else(|| combined.trim().to_owned());
    SensorProbeResult {
        connected,
        instrument_name,
        detail,
    }
}

fn extract_instrument_name(text: &str) -> Option<String> {
    text.lines().find_map(strip_instrument_prefix)
}

fn strip_instrument_prefix(line: &str) -> Option<String> {
    let trimmed = line.trim();
    ["Instrument Type:", "Instrument:", "Detected:"]
        .into_iter()
        .find_map(|prefix| trimmed.strip_prefix(prefix))
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}
