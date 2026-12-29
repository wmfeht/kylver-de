// SPDX-License-Identifier: MIT

use std::{
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
};

use kylver_core::hdr::{CubeLut, MAX_CUBE_FILE_BYTES, parse_cube};
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::write_atomic;

pub const PROFILES_DIR_REL: &str = "kylver/profiles";
const MAX_META_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CalibrationProfileMetadata {
    pub primaries_xy: Option<[[f32; 2]; 4]>,
    pub white_point_xy: Option<[f32; 2]>,
    pub peak_nits: Option<f32>,
    pub min_nits: Option<f32>,
    pub avg_de2000: Option<f32>,
    pub max_de2000: Option<f32>,
    pub ccss: Option<String>,
    pub argyll_version: Option<String>,
    pub patch_count: Option<u32>,
    pub timestamp: Option<String>,
}

impl CalibrationProfileMetadata {
    #[must_use]
    pub fn measured_primaries(&self) -> Option<[[f32; 2]; 4]> {
        let mut primaries = self.primaries_xy?;
        if let Some(wp) = self.white_point_xy {
            primaries[3] = wp;
        }
        let all_finite = primaries
            .iter()
            .all(|xy| xy[0].is_finite() && xy[1].is_finite());
        all_finite.then_some(primaries)
    }
}

pub struct LoadedCubeProfile {
    pub path: PathBuf,
    pub lut: CubeLut,
    pub meta: Option<CalibrationProfileMetadata>,
}

#[must_use]
pub fn default_profiles_dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join(PROFILES_DIR_REL));
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".config").join(PROFILES_DIR_REL))
}

#[must_use]
pub fn profiles_dir_for_config_path(hdr_toml_path: Option<&Path>) -> Option<PathBuf> {
    hdr_toml_path
        .and_then(Path::parent)
        .filter(|p| !p.as_os_str().is_empty())
        .map(|parent| parent.join("profiles"))
        .or_else(default_profiles_dir)
}

#[must_use]
pub fn companion_meta_path(cube_path: &Path) -> PathBuf {
    let stem = cube_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("profile");
    cube_path.with_file_name(format!("{stem}.meta.json"))
}

pub fn resolve_profile_path(profiles_dir: &Path, spec: &str) -> Result<PathBuf, String> {
    let rel = normalize_profile_rel_path(spec)?;
    let canon_dir = canonicalize_profiles_dir(profiles_dir)?;
    verify_canonical_contained_file(&canon_dir, &canon_dir.join(rel), spec)
}

pub(super) fn normalize_profile_rel_path(spec: &str) -> Result<&Path, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("calibration profile path is invalid".to_owned());
    }
    let stripped = trimmed.strip_prefix("profiles/").unwrap_or(trimmed);
    let path = Path::new(stripped);
    if path.is_absolute() {
        return Err(format!(
            "calibration profile path `{trimmed}` must be relative to profiles/"
        ));
    }
    let mut has_normal = false;
    for comp in path.components() {
        match comp {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "calibration profile path `{trimmed}` escapes profiles/"
                ));
            }
        }
    }
    if !has_normal {
        return Err(format!("calibration profile path `{trimmed}` is invalid"));
    }
    Ok(path)
}

pub(super) fn canonicalize_profiles_dir(profiles_dir: &Path) -> Result<PathBuf, String> {
    let canon = fs::canonicalize(profiles_dir).map_err(|err| {
        format!(
            "profiles directory `{}` is unavailable: {err}",
            profiles_dir.display()
        )
    })?;
    if !canon.is_dir() {
        return Err(format!(
            "profiles path `{}` is not a directory",
            profiles_dir.display()
        ));
    }
    Ok(canon)
}

pub(super) fn verify_canonical_contained_file(
    canon_dir: &Path,
    candidate: &Path,
    display_name: &str,
) -> Result<PathBuf, String> {
    let canonical = fs::canonicalize(candidate)
        .map_err(|err| format!("calibration file `{display_name}` is unavailable: {err}"))?;
    if canonical == canon_dir || !canonical.starts_with(canon_dir) {
        return Err(format!(
            "calibration file `{display_name}` escapes profiles directory"
        ));
    }
    let meta = fs::metadata(&canonical)
        .map_err(|err| format!("failed to stat calibration file `{display_name}`: {err}"))?;
    if !meta.is_file() {
        return Err(format!(
            "calibration file `{display_name}` is not a regular file"
        ));
    }
    Ok(canonical)
}

pub fn load_profile_meta_contained(
    canon_dir: &Path,
    cube_path: &Path,
) -> Option<CalibrationProfileMetadata> {
    let meta_path = companion_meta_path(cube_path);
    let label = meta_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "profile.meta.json".to_owned());
    let canonical = verify_canonical_contained_file(canon_dir, &meta_path, &label).ok()?;
    let meta = fs::metadata(&canonical).ok()?;
    if meta.len() > MAX_META_FILE_BYTES {
        warn!(path = %canonical.display(), "calibration meta.json exceeds size cap; ignoring");
        return None;
    }
    let bytes = fs::read(&canonical).ok()?;
    match serde_json::from_slice::<CalibrationProfileMetadata>(&bytes) {
        Ok(parsed) => Some(parsed),
        Err(err) => {
            warn!(path = %canonical.display(), error = %err, "invalid calibration meta.json; ignoring");
            None
        }
    }
}

pub fn write_profile_meta_atomic(
    profiles_dir: &Path,
    profile_spec: &str,
    meta: &CalibrationProfileMetadata,
) -> Result<PathBuf, String> {
    let rel = normalize_profile_rel_path(profile_spec)?;
    let canon_dir = canonicalize_profiles_dir(profiles_dir)?;
    let cube_path =
        verify_canonical_contained_file(&canon_dir, &canon_dir.join(rel), profile_spec)?;
    let meta_path = companion_meta_path(&cube_path);
    if meta_path.parent() != cube_path.parent() || !meta_path.starts_with(&canon_dir) {
        return Err("companion metadata path escapes profiles directory".to_owned());
    }
    let bytes = serde_json::to_vec_pretty(meta)
        .map_err(|err| format!("failed to serialize calibration metadata: {err}"))?;
    write_atomic(&meta_path, &bytes)
        .map_err(|err| format!("failed to write {}: {err}", meta_path.display()))?;
    Ok(meta_path)
}

pub fn load_validated_cube_file(
    profiles_dir: &Path,
    spec: &str,
) -> Result<LoadedCubeProfile, String> {
    let canon_dir = canonicalize_profiles_dir(profiles_dir)?;
    let rel = normalize_profile_rel_path(spec)?;
    let canonical = verify_canonical_contained_file(&canon_dir, &canon_dir.join(rel), spec)?;
    let file =
        fs::File::open(&canonical).map_err(|err| format!("failed to open `{spec}`: {err}"))?;
    let file_meta = file
        .metadata()
        .map_err(|err| format!("failed to stat `{spec}`: {err}"))?;
    if !file_meta.is_file() {
        return Err(format!("calibration file `{spec}` is not a regular file"));
    }
    let file_len = file_meta.len();
    if file_len > MAX_CUBE_FILE_BYTES as u64 {
        return Err(format!(
            ".cube file `{spec}` size {file_len} bytes exceeds limit {MAX_CUBE_FILE_BYTES}"
        ));
    }
    let mut bytes = Vec::with_capacity(file_len as usize);
    file.take(MAX_CUBE_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| format!("failed to read `{spec}`: {err}"))?;
    if bytes.len() > MAX_CUBE_FILE_BYTES {
        return Err(format!(
            ".cube file `{spec}` size {} bytes exceeds limit {MAX_CUBE_FILE_BYTES}",
            bytes.len()
        ));
    }
    let raw = String::from_utf8(bytes)
        .map_err(|err| format!("failed to read `{spec}` as UTF-8: {err}"))?;
    let lut = parse_cube(&raw).map_err(|err| format!("invalid .cube `{spec}`: {err}"))?;
    let meta = load_profile_meta_contained(&canon_dir, &canonical);
    Ok(LoadedCubeProfile {
        path: canonical,
        lut,
        meta,
    })
}
