// SPDX-License-Identifier: MIT

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

const MAX_WALLPAPER_IMPORT_BYTES: u64 = 128 * 1024 * 1024;
const MAX_UNIQUE_ATTEMPTS: u32 = 10_000;
static IMPORT_TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[must_use]
pub fn is_system_wallpaper_dir(path: &Path) -> bool {
    path.starts_with(SYSTEM_WALLPAPERS_DIR)
        || path.starts_with("/usr/local/share/kylver/wallpapers")
}

#[must_use]
pub(crate) fn discover_wallpaper_paths(roots: &[PathBuf]) -> Vec<PathBuf> {
    discover_wallpapers_in_dirs(roots, None, true)
        .into_iter()
        .map(|entry| entry.path)
        .collect()
}

pub fn import_wallpaper_to_dir(src: &Path, dst_dir: &Path) -> Result<PathBuf, ServiceError> {
    let canon_src = validate_import_source(src)?;
    std::fs::create_dir_all(dst_dir)?;
    let canon_dst = std::fs::canonicalize(dst_dir)?;
    if canon_src.parent() == Some(canon_dst.as_path()) {
        return Ok(canon_src);
    }

    let file_name = src
        .file_name()
        .or_else(|| canon_src.file_name())
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty() && !n.starts_with('.'))
        .ok_or_else(|| {
            ServiceError::Config(format!("invalid wallpaper name: {}", src.display()))
        })?;

    let preferred = canon_dst.join(file_name);
    if files_have_same_bytes(&canon_src, &preferred) {
        return Ok(preferred);
    }
    let dest = unique_wallpaper_dest(&canon_dst, file_name)?;
    copy_file_atomic(&canon_src, &canon_dst, &dest)?;
    Ok(dest)
}

fn validate_import_source(src: &Path) -> Result<PathBuf, ServiceError> {
    if !is_supported_wallpaper_path(src) {
        return Err(ServiceError::Config(format!(
            "unsupported wallpaper format: {}",
            src.display()
        )));
    }
    let canon_src = std::fs::canonicalize(src).map_err(|_| {
        ServiceError::Config(format!("wallpaper file not found: {}", src.display()))
    })?;
    if !std::fs::metadata(&canon_src).is_ok_and(|m| m.is_file()) {
        return Err(ServiceError::Config(format!(
            "wallpaper path is not a regular file: {}",
            src.display()
        )));
    }
    Ok(canon_src)
}

fn unique_wallpaper_dest(dst_dir: &Path, file_name: &str) -> Result<PathBuf, ServiceError> {
    let direct = dst_dir.join(file_name);
    if !direct.exists() {
        return Ok(direct);
    }
    let name_path = Path::new(file_name);
    let stem = name_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("wallpaper");
    let ext = name_path.extension().and_then(|e| e.to_str()).unwrap_or("");
    for suffix in 2..=MAX_UNIQUE_ATTEMPTS {
        let candidate_name = if ext.is_empty() {
            format!("{stem}-{suffix}")
        } else {
            format!("{stem}-{suffix}.{ext}")
        };
        let candidate = dst_dir.join(candidate_name);
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(ServiceError::Config(format!(
        "could not choose unique filename for {file_name}"
    )))
}

fn files_have_same_bytes(a: &Path, b: &Path) -> bool {
    compare_files_equal(a, b).unwrap_or(false)
}

fn compare_files_equal(a: &Path, b: &Path) -> io::Result<bool> {
    let mut fa = File::open(a)?;
    let mut fb = File::open(b)?;
    let ma = fa.metadata()?;
    let mb = fb.metadata()?;
    if !ma.is_file() || !mb.is_file() {
        return Ok(false);
    }
    if ma.len() != mb.len() {
        return Ok(false);
    }
    let mut ba = [0_u8; 8192];
    let mut bb = [0_u8; 8192];
    loop {
        let na = fa.read(&mut ba)?;
        if na == 0 {
            return Ok(true);
        }
        fb.read_exact(&mut bb[..na])?;
        if ba[..na] != bb[..na] {
            return Ok(false);
        }
    }
}

pub(super) fn copy_file_atomic(
    src: &Path,
    dst_dir: &Path,
    dest: &Path,
) -> Result<(), ServiceError> {
    let src_file = File::open(src)?;
    let (tmp_path, tmp_file) = create_temp_file(dst_dir)?;
    let copy_res = (|| -> Result<(), ServiceError> {
        let mut writer = BufWriter::new(tmp_file);
        let copied = io::copy(
            &mut src_file.take(MAX_WALLPAPER_IMPORT_BYTES + 1),
            &mut writer,
        )?;
        if copied > MAX_WALLPAPER_IMPORT_BYTES {
            return Err(ServiceError::Config(format!(
                "wallpaper exceeds maximum import size ({MAX_WALLPAPER_IMPORT_BYTES} bytes)"
            )));
        }
        writer.flush()?;
        drop(writer);
        std::fs::rename(&tmp_path, dest)?;
        Ok(())
    })();
    if copy_res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    copy_res
}

fn create_temp_file(dst_dir: &Path) -> Result<(PathBuf, File), ServiceError> {
    for _ in 0..16 {
        let seq = IMPORT_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = dst_dir.join(format!(".import-{}-{seq}.tmp", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(file) => return Ok((tmp_path, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Err(ServiceError::Config(
        "could not allocate temporary file for wallpaper import".to_owned(),
    ))
}

impl ThemeService {
    pub fn import_wallpaper(&self, src: &Path) -> Result<PathBuf, ServiceError> {
        let dst_dir = self
            .store
            .wallpaper_dirs()
            .iter()
            .find(|dir| !is_system_wallpaper_dir(dir))
            .ok_or_else(|| {
                ServiceError::Config("no user wallpaper directory configured".to_owned())
            })?;
        import_wallpaper_to_dir(src, dst_dir)
    }

    pub(super) fn theme_matched_wallpaper_paths(&self, info: &ThemeCatalogInfo) -> Vec<PathBuf> {
        let mut seen = HashSet::new();
        let mut paths = Vec::new();
        if validate_theme_slug(&info.slug).is_ok() {
            let slugs = kylver_tokens::theme_wallpaper_lookup_slugs(&info.slug);
            for lookup_slug in &slugs {
                for root in self.store.wallpaper_dirs() {
                    paths.extend(
                        themed_wallpapers(root, lookup_slug)
                            .filter(|file| seen.insert(file.clone())),
                    );
                }
            }
        }

        promote_starting_wallpaper(&mut paths, &info.slug);

        // An explicit wallpaper may live outside the roots. Don't reorder a duplicate.
        if let Some(file) = info
            .tokens
            .wallpaper
            .as_deref()
            .and_then(explicit_wallpaper)
            && seen.insert(file.clone())
        {
            paths.insert(0, file);
        }
        paths
    }
}

fn promote_starting_wallpaper(paths: &mut [PathBuf], slug: &str) {
    let Some(preferred) = kylver_tokens::starting_wallpaper_filename(slug) else {
        return;
    };
    let Some(idx) = paths.iter().position(|path| {
        path.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case(preferred))
    }) else {
        return;
    };
    if idx > 0 {
        paths[..=idx].rotate_right(1);
    }
}

fn explicit_wallpaper(value: &str) -> Option<PathBuf> {
    let path = Path::new(value.trim());
    if !path.is_absolute() {
        return None;
    }
    resolve_wallpaper(path, None)
}

fn is_descendant(path: &Path, root: &Path) -> bool {
    path.starts_with(root) && path != root
}

fn resolve_wallpaper(path: &Path, root: Option<&Path>) -> Option<PathBuf> {
    let file = std::fs::canonicalize(path).ok()?;
    if root.is_some_and(|root| !is_descendant(&file, root)) {
        return None;
    }
    if !file.is_file() || !is_supported_wallpaper_path(&file) {
        return None;
    }
    Some(file)
}

fn themed_wallpapers(root: &Path, slug: &str) -> impl Iterator<Item = PathBuf> {
    themed_entries(root, slug)
        .into_iter()
        .flat_map(|(root, entries)| {
            sorted_candidates(entries)
                .into_iter()
                .filter_map(move |(_, path)| resolve_wallpaper(&path, Some(&root)))
        })
}

fn themed_entries(root: &Path, slug: &str) -> Option<(PathBuf, std::fs::ReadDir)> {
    let canonical_root = std::fs::canonicalize(root).ok()?;
    if !canonical_root.is_dir() {
        return None;
    }
    let dir = std::fs::canonicalize(root.join(slug)).ok()?;
    if !is_descendant(&dir, &canonical_root) || !dir.is_dir() {
        return None;
    }
    Some((canonical_root, std::fs::read_dir(dir).ok()?))
}

fn sorted_candidates(entries: std::fs::ReadDir) -> Vec<(String, PathBuf)> {
    let mut candidates: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_name()?.to_str()?.to_owned();
            if name.starts_with('.') {
                return None;
            }
            Some((name, path))
        })
        .collect();
    candidates.sort_by(|(a_name, _), (b_name, _)| {
        a_name
            .to_ascii_lowercase()
            .cmp(&b_name.to_ascii_lowercase())
            .then_with(|| a_name.cmp(b_name))
    });
    candidates
}
