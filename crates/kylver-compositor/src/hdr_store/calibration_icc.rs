// SPDX-License-Identifier: MIT

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

use kylver_core::hdr::{
    CubeLut, MAX_ICC_SUPPORTED_BYTES, OutputIccLutCache, OutputIccPolarity,
    default_output_icc_lut_size,
};

use super::calibration_files::{
    CalibrationProfileMetadata, canonicalize_profiles_dir, load_profile_meta_contained,
    normalize_profile_rel_path, verify_canonical_contained_file,
};

pub struct LoadedCalibrationProfile {
    pub path: PathBuf,
    pub lut: Arc<CubeLut>,
    pub format: &'static str,
    pub description: Option<String>,
    pub vcgt_present: bool,
    pub cache_hit: bool,
    pub meta: Option<CalibrationProfileMetadata>,
}

#[must_use]
pub fn is_icc_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("icc") || e.eq_ignore_ascii_case("icm"))
}

#[must_use]
pub fn profile_format_label(path: &Path) -> &'static str {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return "cube";
    };
    if ext.eq_ignore_ascii_case("icc") {
        "icc"
    } else if ext.eq_ignore_ascii_case("icm") {
        "icm"
    } else {
        "cube"
    }
}

pub fn load_validated_icc_file(
    profiles_dir: &Path,
    spec: &str,
    hdr_enabled: bool,
    cache: &mut OutputIccLutCache,
) -> Result<LoadedCalibrationProfile, String> {
    let canon_dir = canonicalize_profiles_dir(profiles_dir)?;
    let rel = normalize_profile_rel_path(spec)?;
    let canonical = verify_canonical_contained_file(&canon_dir, &canon_dir.join(rel), spec)?;
    let bytes = read_icc_bytes_capped(&canonical, spec)?;
    let polarity = OutputIccPolarity::from_hdr_enabled(hdr_enabled);
    let lut_size = default_output_icc_lut_size();
    let (compiled, cache_hit) = cache
        .get_or_compile(&bytes, polarity, lut_size)
        .map_err(|err| format!("invalid ICC profile `{spec}`: {err}"))?;
    let mut meta = load_profile_meta_contained(&canon_dir, &canonical).unwrap_or_default();
    if meta.primaries_xy.is_none() {
        meta.primaries_xy = compiled.metadata.primaries_xy;
    }
    if meta.white_point_xy.is_none() {
        meta.white_point_xy = compiled.metadata.white_point_xy;
    }
    let has_meta = meta.primaries_xy.is_some()
        || meta.white_point_xy.is_some()
        || meta.avg_de2000.is_some()
        || meta.max_de2000.is_some();
    Ok(LoadedCalibrationProfile {
        format: profile_format_label(&canonical),
        description: compiled.metadata.description.clone(),
        vcgt_present: compiled.metadata.vcgt_present,
        cache_hit,
        lut: Arc::clone(&compiled.lut),
        path: canonical,
        meta: has_meta.then_some(meta),
    })
}

fn read_icc_bytes_capped(canonical: &Path, spec: &str) -> Result<Vec<u8>, String> {
    let file =
        fs::File::open(canonical).map_err(|err| format!("failed to open `{spec}`: {err}"))?;
    let file_meta = file
        .metadata()
        .map_err(|err| format!("failed to stat `{spec}`: {err}"))?;
    if !file_meta.is_file() {
        return Err(format!("calibration file `{spec}` is not a regular file"));
    }
    let file_len = file_meta.len();
    if file_len == 0 || file_len > MAX_ICC_SUPPORTED_BYTES as u64 {
        return Err(format!(
            "ICC profile `{spec}` size {file_len} bytes outside 1..={MAX_ICC_SUPPORTED_BYTES}"
        ));
    }
    let mut bytes = Vec::with_capacity(file_len as usize);
    file.take(MAX_ICC_SUPPORTED_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| format!("failed to read `{spec}`: {err}"))?;
    if bytes.is_empty() || bytes.len() > MAX_ICC_SUPPORTED_BYTES {
        return Err(format!(
            "ICC profile `{spec}` size {} bytes outside 1..={MAX_ICC_SUPPORTED_BYTES}",
            bytes.len()
        ));
    }
    Ok(bytes)
}
