// SPDX-License-Identifier: MIT

use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use kylver_core::hdr::{
    MAX_CUBE_FILE_BYTES, MAX_ICC_SUPPORTED_BYTES, OutputIccPolarity, parse_cube,
    parse_icc_metadata, synthesize_edid_icc_v4,
};
use sha2::{Digest, Sha256};

use crate::file_chooser::{
    FileChooserDialog, FileChooserFilter, FileChooserFilterRule, OpenFileRequest, SaveFileRequest,
    open_file_via_portal, save_file_via_portal,
};

pub const PROFILES_DIR_REL: &str = "kylver/profiles";
static NEXT_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorProfileFormat {
    Icc,
    Icm,
    Cube,
}

impl ColorProfileFormat {
    #[must_use]
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?;
        if ext.eq_ignore_ascii_case("icc") {
            Some(Self::Icc)
        } else if ext.eq_ignore_ascii_case("icm") {
            Some(Self::Icm)
        } else if ext.eq_ignore_ascii_case("cube") {
            Some(Self::Cube)
        } else {
            None
        }
    }

    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Icc => "icc",
            Self::Icm => "icm",
            Self::Cube => "cube",
        }
    }

    #[must_use]
    pub const fn is_icc(self) -> bool {
        matches!(self, Self::Icc | Self::Icm)
    }

    #[must_use]
    pub const fn max_bytes(self) -> usize {
        if self.is_icc() {
            MAX_ICC_SUPPORTED_BYTES
        } else {
            MAX_CUBE_FILE_BYTES
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImportedColorProfile {
    pub spec: String,
    pub dest_path: PathBuf,
    pub format: ColorProfileFormat,
    pub description: Option<String>,
    pub sha256: [u8; 32],
    pub vcgt_present: bool,
    pub primaries_xy: Option<[[f32; 2]; 4]>,
}

#[derive(Clone, Debug)]
pub struct ColorProfileExportRequest<'a> {
    pub output_name: &'a str,
    pub hdr_enabled: bool,
    pub active_spec: Option<&'a str>,
    pub profiles_dir: Option<&'a Path>,
    pub edid_description: &'a str,
    pub edid_primaries_xy: Option<[[f32; 2]; 4]>,
    pub dest_path: &'a Path,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ColorProfileExportSource {
    ActiveProfile(PathBuf),
    CompanionIcm(PathBuf),
    SynthesizedEdidIccV4,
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
pub fn default_export_filename(
    output_name: &str,
    hdr_enabled: bool,
    active_spec: Option<&str>,
) -> String {
    let slot = OutputIccPolarity::from_hdr_enabled(hdr_enabled).as_str();
    let safe_out = sanitize_slug(output_name);
    let ext = active_spec
        .and_then(|spec| ColorProfileFormat::from_path(Path::new(spec)))
        .map_or("icc", ColorProfileFormat::extension);
    format!("{safe_out}-{slot}.{ext}")
}

#[must_use]
pub fn color_profile_open_filters() -> Vec<FileChooserFilter> {
    vec![
        FileChooserFilter::new(
            "Color Profiles (*.icc, *.icm, *.cube)",
            vec![
                FileChooserFilterRule::glob("*.icc"),
                FileChooserFilterRule::glob("*.icm"),
                FileChooserFilterRule::glob("*.cube"),
                FileChooserFilterRule::mime("application/vnd.iccprofile"),
            ],
        ),
        FileChooserFilter::new(
            "ICC Profiles (*.icc, *.icm)",
            vec![
                FileChooserFilterRule::glob("*.icc"),
                FileChooserFilterRule::glob("*.icm"),
            ],
        ),
        FileChooserFilter::new(
            "3D LUTs (*.cube)",
            vec![FileChooserFilterRule::glob("*.cube")],
        ),
    ]
}

pub async fn choose_color_profile_open_via_portal(
    handle_token: &str,
) -> Result<Option<PathBuf>, String> {
    let req = OpenFileRequest::single(FileChooserDialog::new(
        handle_token,
        "Select Color Profile",
        "Import",
        color_profile_open_filters(),
    ));
    open_file_via_portal(&req).await
}

pub async fn choose_color_profile_save_via_portal(
    handle_token: &str,
    default_name: &str,
) -> Result<Option<PathBuf>, String> {
    let ext = Path::new(default_name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("icc");
    let pattern = format!("*.{ext}");
    let filter_label = if ext.eq_ignore_ascii_case("cube") {
        "3D LUT (*.cube)"
    } else {
        "ICC Profile (*.icc, *.icm)"
    };
    let req = SaveFileRequest::new(
        FileChooserDialog::new(
            handle_token,
            "Export Current Color Profile",
            "Export",
            vec![FileChooserFilter::new(
                filter_label,
                vec![FileChooserFilterRule::glob(pattern)],
            )],
        ),
        default_name,
    );
    save_file_via_portal(&req).await
}

pub fn choose_color_profile_open_blocking(handle_token: &str) -> Result<Option<PathBuf>, String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("failed to start portal runtime: {err}"))?;
    rt.block_on(choose_color_profile_open_via_portal(handle_token))
}

pub fn choose_color_profile_save_blocking(
    handle_token: &str,
    default_name: &str,
) -> Result<Option<PathBuf>, String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("failed to start portal runtime: {err}"))?;
    rt.block_on(choose_color_profile_save_via_portal(
        handle_token,
        default_name,
    ))
}

pub fn validate_and_import_color_profile(
    source_path: &Path,
    profiles_dir: &Path,
    target_stem_hint: Option<&str>,
) -> Result<ImportedColorProfile, String> {
    let format = ColorProfileFormat::from_path(source_path)
        .ok_or_else(|| "supported color profile extensions are .icc, .icm, and .cube".to_owned())?;
    let bytes = read_regular_capped(source_path, format.max_bytes())?;
    let summary = validate_profile_bytes(format, &bytes)?;
    let sha256: [u8; 32] = Sha256::digest(&bytes).into();

    fs::create_dir_all(profiles_dir).map_err(|err| {
        format!(
            "failed to create profiles directory `{}`: {err}",
            profiles_dir.display()
        )
    })?;
    let canon_dir = fs::canonicalize(profiles_dir).map_err(|err| {
        format!(
            "profiles directory `{}` is unavailable: {err}",
            profiles_dir.display()
        )
    })?;
    let filename = build_dest_filename(source_path, target_stem_hint, format)?;
    let dest_path = canon_dir.join(&filename);
    if dest_path.parent() != Some(canon_dir.as_path()) || !dest_path.starts_with(&canon_dir) {
        return Err("destination profile path escapes profiles directory".to_owned());
    }
    write_file_atomic(&dest_path, &bytes)?;

    Ok(ImportedColorProfile {
        spec: format!("profiles/{filename}"),
        dest_path,
        format,
        description: summary.description,
        sha256,
        vcgt_present: summary.vcgt_present,
        primaries_xy: summary.primaries_xy,
    })
}

pub fn export_color_profile(
    req: &ColorProfileExportRequest<'_>,
) -> Result<ColorProfileExportSource, String> {
    let (bytes, source) = resolve_export_bytes(req)?;
    write_file_atomic(req.dest_path, &bytes)?;
    Ok(source)
}

fn resolve_export_bytes(
    req: &ColorProfileExportRequest<'_>,
) -> Result<(Vec<u8>, ColorProfileExportSource), String> {
    if let Some(found) = try_read_active_export(req) {
        return Ok(found);
    }
    let desc = if req.edid_description.trim().is_empty() {
        format!("{} (EDID)", req.output_name)
    } else {
        req.edid_description.trim().to_owned()
    };
    let synthesized = synthesize_edid_icc_v4(&desc, req.edid_primaries_xy, req.hdr_enabled)
        .map_err(|err| format!("failed to synthesize EDID ICC v4 profile: {err}"))?;
    Ok((synthesized, ColorProfileExportSource::SynthesizedEdidIccV4))
}

fn wants_icc_extension(path: &Path) -> bool {
    ColorProfileFormat::from_path(path).is_some_and(ColorProfileFormat::is_icc)
}

fn try_read_active_export(
    req: &ColorProfileExportRequest<'_>,
) -> Option<(Vec<u8>, ColorProfileExportSource)> {
    let spec = req.active_spec.map(str::trim).filter(|s| !s.is_empty())?;
    let dir = req.profiles_dir?;
    let (canon_dir, path) = resolve_contained_profile(dir, spec).ok()?;
    let format = ColorProfileFormat::from_path(&path).unwrap_or(ColorProfileFormat::Icc);
    if format == ColorProfileFormat::Cube && wants_icc_extension(req.dest_path) {
        let companion = path.with_extension("icm");
        if let Ok(canon) = resolve_contained_profile_path(&canon_dir, &companion)
            && let Ok(bytes) = read_regular_capped(&canon, MAX_ICC_SUPPORTED_BYTES)
        {
            return Some((bytes, ColorProfileExportSource::CompanionIcm(canon)));
        }
    }
    let bytes = read_regular_capped(&path, format.max_bytes()).ok()?;
    Some((bytes, ColorProfileExportSource::ActiveProfile(path)))
}

struct ValidatedProfileSummary {
    description: Option<String>,
    vcgt_present: bool,
    primaries_xy: Option<[[f32; 2]; 4]>,
}

fn validate_profile_bytes(
    format: ColorProfileFormat,
    bytes: &[u8],
) -> Result<ValidatedProfileSummary, String> {
    if format.is_icc() {
        let meta =
            parse_icc_metadata(bytes).map_err(|err| format!("invalid ICC profile: {err}"))?;
        Ok(ValidatedProfileSummary {
            description: meta.description,
            vcgt_present: meta.vcgt_present,
            primaries_xy: meta.primaries_xy,
        })
    } else {
        let text = std::str::from_utf8(bytes)
            .map_err(|err| format!(".cube profile is not valid UTF-8: {err}"))?;
        let lut = parse_cube(text).map_err(|err| format!("invalid .cube profile: {err}"))?;
        Ok(ValidatedProfileSummary {
            description: lut.title().map(str::to_owned),
            vcgt_present: false,
            primaries_xy: None,
        })
    }
}

fn read_regular_capped(path: &Path, max_bytes: usize) -> Result<Vec<u8>, String> {
    let meta =
        fs::metadata(path).map_err(|err| format!("failed to stat `{}`: {err}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("`{}` is not a regular file", path.display()));
    }
    if meta.len() > max_bytes as u64 {
        return Err(format!(
            "`{}` size {} bytes exceeds limit {max_bytes}",
            path.display(),
            meta.len()
        ));
    }
    let file = fs::File::open(path)
        .map_err(|err| format!("failed to open `{}`: {err}", path.display()))?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| format!("failed to read `{}`: {err}", path.display()))?;
    if bytes.is_empty() || bytes.len() > max_bytes {
        return Err(format!(
            "`{}` size {} bytes outside 1..={max_bytes}",
            path.display(),
            bytes.len()
        ));
    }
    Ok(bytes)
}

fn resolve_contained_profile(
    profiles_dir: &Path,
    spec: &str,
) -> Result<(PathBuf, PathBuf), String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("profile path is invalid".to_owned());
    }
    let stripped = trimmed.strip_prefix("profiles/").unwrap_or(trimmed);
    let rel = Path::new(stripped);
    if rel.is_absolute() {
        return Err("profile path must be relative to profiles/".to_owned());
    }
    let mut has_normal = false;
    for comp in rel.components() {
        match comp {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("profile path escapes profiles/".to_owned());
            }
        }
    }
    if !has_normal {
        return Err("profile path is empty".to_owned());
    }
    let canon_dir = fs::canonicalize(profiles_dir)
        .map_err(|err| format!("profiles directory unavailable: {err}"))?;
    let file_path = resolve_contained_profile_path(&canon_dir, &canon_dir.join(rel))?;
    Ok((canon_dir, file_path))
}

fn resolve_contained_profile_path(canon_dir: &Path, candidate: &Path) -> Result<PathBuf, String> {
    let canonical =
        fs::canonicalize(candidate).map_err(|err| format!("profile file unavailable: {err}"))?;
    if canonical == canon_dir || !canonical.starts_with(canon_dir) {
        return Err("profile file escapes profiles directory".to_owned());
    }
    let meta = fs::metadata(&canonical).map_err(|err| format!("failed to stat profile: {err}"))?;
    if !meta.is_file() {
        return Err("profile path is not a regular file".to_owned());
    }
    Ok(canonical)
}

fn build_dest_filename(
    source_path: &Path,
    stem_hint: Option<&str>,
    format: ColorProfileFormat,
) -> Result<String, String> {
    let raw_stem = stem_hint
        .filter(|s| !s.trim().is_empty())
        .or_else(|| source_path.file_stem().and_then(|s| s.to_str()))
        .ok_or_else(|| "could not determine destination filename".to_owned())?;
    let stem = sanitize_slug(raw_stem);
    Ok(format!("{stem}.{}", format.extension()))
}

fn is_slug_separator(ch: char) -> bool {
    matches!(ch, '-' | '.') || ch.is_whitespace()
}

fn should_push_dash(ch: char, last_dash: bool, out: &str) -> bool {
    is_slug_separator(ch) && !last_dash && !out.is_empty()
}

fn sanitize_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.chars().take(64) {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
            last_dash = false;
        } else if should_push_dash(ch, last_dash, &out) {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "profile".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn write_file_atomic(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|err| format!("failed to create `{}`: {err}", parent.display()))?;
    let seq = NEXT_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp_name = format!(
        ".{}.tmp-{pid}-{seq}",
        dest.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("profile")
    );
    let tmp_path = parent.join(tmp_name);
    let result = (|| {
        let mut file = fs::File::create(&tmp_path)
            .map_err(|err| format!("failed to create temp file `{}`: {err}", tmp_path.display()))?;
        file.write_all(bytes)
            .map_err(|err| format!("failed to write temp file `{}`: {err}", tmp_path.display()))?;
        file.sync_all()
            .map_err(|err| format!("failed to sync temp file `{}`: {err}", tmp_path.display()))?;
        drop(file);
        fs::rename(&tmp_path, dest)
            .map_err(|err| format!("failed to rename into `{}`: {err}", dest.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_valid_icc_atomically_and_rejects_bad_files() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let src_dir = tmp.path().join("src");
        let profiles_dir = tmp.path().join("profiles");
        fs::create_dir_all(&src_dir).expect("mkdir");

        let valid_bytes = synthesize_edid_icc_v4("Import Test", None, false).expect("synth ICC");
        let src_icc = src_dir.join("My Monitor.icc");
        fs::write(&src_icc, &valid_bytes).expect("write ICC");

        let imported = validate_and_import_color_profile(&src_icc, &profiles_dir, Some("DP-1-sdr"))
            .expect("import ICC");
        assert_eq!(imported.spec, "profiles/DP-1-sdr.icc");
        assert_eq!(imported.format, ColorProfileFormat::Icc);
        assert_eq!(imported.description.as_deref(), Some("Import Test"));
        assert_eq!(fs::read(&imported.dest_path).expect("read"), valid_bytes);

        let bad_icc = src_dir.join("bad.icc");
        fs::write(&bad_icc, [0xde, 0xad, 0xbe, 0xef]).expect("write bad");
        assert!(validate_and_import_color_profile(&bad_icc, &profiles_dir, None).is_err());

        let huge_icc = src_dir.join("huge.icc");
        fs::write(&huge_icc, vec![0u8; MAX_ICC_SUPPORTED_BYTES + 1]).expect("write huge");
        assert!(validate_and_import_color_profile(&huge_icc, &profiles_dir, None).is_err());
    }

    #[test]
    fn rejects_symlink_escaping_profiles_dir_on_export_and_synthesizes_fallback() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let profiles_dir = tmp.path().join("profiles");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&profiles_dir).expect("mkdir profiles");
        fs::create_dir_all(&outside).expect("mkdir outside");
        let secret = outside.join("secret.icc");
        fs::write(
            &secret,
            synthesize_edid_icc_v4("Secret", None, false).expect("icc"),
        )
        .expect("write secret");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&secret, profiles_dir.join("escape.icc")).expect("symlink");

        let dest = tmp.path().join("exported.icc");
        let source = export_color_profile(&ColorProfileExportRequest {
            output_name: "DP-1",
            hdr_enabled: false,
            active_spec: Some("profiles/escape.icc"),
            profiles_dir: Some(&profiles_dir),
            edid_description: "DP-1 EDID",
            edid_primaries_xy: None,
            dest_path: &dest,
        })
        .expect("export falls back safely");
        assert_eq!(source, ColorProfileExportSource::SynthesizedEdidIccV4);
        let meta = parse_icc_metadata(&fs::read(&dest).expect("read")).expect("valid synth ICC");
        assert_eq!(meta.description.as_deref(), Some("DP-1 EDID"));
    }

    #[test]
    fn builds_default_export_filenames() {
        assert_eq!(default_export_filename("DP-1", false, None), "DP-1-sdr.icc");
        assert_eq!(
            default_export_filename("HDMI-A-1", true, Some("profiles/panel.cube")),
            "HDMI-A-1-hdr.cube"
        );
        assert_eq!(
            default_export_filename("DP-2", true, Some("profiles/panel.icm")),
            "DP-2-hdr.icm"
        );
    }

    #[cfg(unix)]
    #[test]
    fn exports_companion_icm_when_profiles_dir_has_symlink_ancestor() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let real_root = tmp.path().join("real");
        let real_profiles = real_root.join("profiles");
        fs::create_dir_all(&real_profiles).expect("mkdir real profiles");
        let link_root = tmp.path().join("link");
        std::os::unix::fs::symlink(&real_root, &link_root).expect("symlink root");

        let icm_bytes = synthesize_edid_icc_v4("Companion ICM", None, false).expect("synth ICM");
        fs::write(real_profiles.join("panel.cube"), "LUT_3D_SIZE 17\n").expect("write cube");
        fs::write(real_profiles.join("panel.icm"), &icm_bytes).expect("write icm");

        let dest = tmp.path().join("exported.icc");
        let symlinked_profiles = link_root.join("profiles");
        let source = export_color_profile(&ColorProfileExportRequest {
            output_name: "DP-1",
            hdr_enabled: false,
            active_spec: Some("profiles/panel.cube"),
            profiles_dir: Some(&symlinked_profiles),
            edid_description: "DP-1 EDID",
            edid_primaries_xy: None,
            dest_path: &dest,
        })
        .expect("export companion through symlink ancestor");
        assert!(matches!(source, ColorProfileExportSource::CompanionIcm(_)));
        assert_eq!(fs::read(&dest).expect("read exported"), icm_bytes);
    }
}
