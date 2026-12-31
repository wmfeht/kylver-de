// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use kylver_tokens::{SemanticTokens, ThemeWallpaperSelection, normalize_theme_slug};

use crate::ServiceError;

use super::wallpapers::copy_file_atomic;
use super::{ThemeService, is_supported_wallpaper_path};

static STAGE_DIR_COUNTER: AtomicU64 = AtomicU64::new(1);

pub(super) struct BundledWallpaperEntry {
    pub(super) primary: PathBuf,
    pub(super) aliases: Vec<PathBuf>,
}

pub(super) struct StagedWallpaperBundle {
    pub(super) staging_dir: Option<PathBuf>,
    pub(super) final_dir: Option<PathBuf>,
    pub(super) path_map: BTreeMap<PathBuf, PathBuf>,
}

impl StagedWallpaperBundle {
    pub(super) fn commit(mut self) -> Result<Option<PathBuf>, ServiceError> {
        let (Some(staging), Some(final_dir)) = (self.staging_dir.take(), self.final_dir.take())
        else {
            return Ok(None);
        };
        if fs::symlink_metadata(&final_dir).is_ok() {
            let _ = fs::remove_dir_all(&staging);
            return Err(ServiceError::Config(format!(
                "wallpaper directory already exists: {}",
                final_dir.display()
            )));
        }
        fs::rename(&staging, &final_dir).inspect_err(|_| {
            let _ = fs::remove_dir_all(&staging);
        })?;
        Ok(Some(final_dir))
    }

    pub(super) fn merge_into_target(mut self) -> Result<AliasWallpaperCommit, ServiceError> {
        let (Some(staging), Some(final_dir)) = (self.staging_dir.take(), self.final_dir.take())
        else {
            return Ok(AliasWallpaperCommit::default());
        };
        let mut commit = AliasWallpaperCommit::default();
        if fs::symlink_metadata(&final_dir).is_err() {
            fs::rename(&staging, &final_dir).inspect_err(|_| {
                let _ = fs::remove_dir_all(&staging);
            })?;
            commit.created_dir = Some(final_dir);
            return Ok(commit);
        }
        if let Err(err) = move_missing_staged_files(&staging, &final_dir, &mut commit) {
            let _ = fs::remove_dir_all(&staging);
            commit.rollback();
            return Err(err);
        }
        let _ = fs::remove_dir_all(&staging);
        Ok(commit)
    }

    pub(super) fn cleanup(&mut self) {
        if let Some(staging) = self.staging_dir.take() {
            let _ = fs::remove_dir_all(staging);
        }
    }
}

#[derive(Default)]
pub(super) struct AliasWallpaperCommit {
    created_dir: Option<PathBuf>,
    created_files: Vec<PathBuf>,
}

impl AliasWallpaperCommit {
    pub(super) fn rollback(self) {
        for file in self.created_files {
            let _ = fs::remove_file(file);
        }
        if let Some(dir) = self.created_dir {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

fn move_missing_staged_files(
    staging: &Path,
    final_dir: &Path,
    commit: &mut AliasWallpaperCommit,
) -> Result<(), ServiceError> {
    for entry in fs::read_dir(staging)? {
        let entry = entry?;
        let dest = final_dir.join(entry.file_name());
        if fs::symlink_metadata(&dest).is_err() {
            fs::rename(entry.path(), &dest)?;
            commit.created_files.push(dest);
        }
    }
    Ok(())
}

impl Drop for StagedWallpaperBundle {
    fn drop(&mut self) {
        self.cleanup();
    }
}

pub(super) fn primary_user_wallpaper_dir(service: &ThemeService) -> Option<PathBuf> {
    service
        .store
        .user_path()
        .and_then(Path::parent)
        .map(|parent| parent.join("wallpapers"))
}

pub(super) fn collect_bundled_wallpapers(
    service: &ThemeService,
    slug: &str,
    only_non_user_roots: bool,
) -> Vec<BundledWallpaperEntry> {
    let lookup_slugs = kylver_tokens::theme_wallpaper_lookup_slugs(slug);
    let user_root = primary_user_wallpaper_dir(service);
    let user_canon = user_root.as_deref().and_then(|p| fs::canonicalize(p).ok());
    let mut seen_names: HashMap<String, usize> = HashMap::new();
    let mut entries: Vec<BundledWallpaperEntry> = Vec::new();

    for lookup_slug in &lookup_slugs {
        for root in service.store.wallpaper_dirs() {
            let is_user_root = user_root.as_deref() == Some(root.as_path())
                || user_canon
                    .as_deref()
                    .is_some_and(|u| fs::canonicalize(root).ok().as_deref() == Some(u));
            if only_non_user_roots && is_user_root {
                continue;
            }
            for file in normalized_themed_wallpapers(root, lookup_slug) {
                record_bundled_wallpaper(&mut entries, &mut seen_names, file);
            }
        }
    }
    entries
}

fn record_bundled_wallpaper(
    entries: &mut Vec<BundledWallpaperEntry>,
    seen_names: &mut HashMap<String, usize>,
    file: PathBuf,
) {
    let key = file
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| file.to_string_lossy().to_ascii_lowercase());
    if let Some(&idx) = seen_names.get(&key) {
        if entries[idx].primary != file && !entries[idx].aliases.contains(&file) {
            entries[idx].aliases.push(file);
        }
    } else {
        seen_names.insert(key, entries.len());
        entries.push(BundledWallpaperEntry {
            primary: file,
            aliases: Vec::new(),
        });
    }
}

pub(super) fn validate_referenced_wallpapers_exist(
    tokens: &SemanticTokens,
    selection: Option<&ThemeWallpaperSelection>,
) -> Result<(), ServiceError> {
    if let Some(wp) = tokens.wallpaper.as_deref() {
        ensure_wallpaper_exists(wp)?;
    }
    if let Some(sel) = selection {
        ensure_wallpaper_exists(&sel.path)?;
        if let Some(ref span) = sel.span {
            ensure_wallpaper_exists(&span.path)?;
        }
        for out in &sel.outputs {
            ensure_wallpaper_exists(&out.path)?;
        }
    }
    Ok(())
}

fn ensure_wallpaper_exists(raw: &str) -> Result<(), ServiceError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let path = Path::new(trimmed);
    if !path.is_file() {
        return Err(ServiceError::Config(format!(
            "referenced wallpaper `{trimmed}` is missing or unreadable"
        )));
    }
    Ok(())
}

pub(super) fn stage_bundled_wallpapers(
    user_wallpaper_root: &Path,
    target_slug: &str,
    sources: &[BundledWallpaperEntry],
) -> Result<StagedWallpaperBundle, ServiceError> {
    if sources.is_empty() {
        return Ok(StagedWallpaperBundle {
            staging_dir: None,
            final_dir: None,
            path_map: BTreeMap::new(),
        });
    }

    fs::create_dir_all(user_wallpaper_root)?;
    let canon_root = fs::canonicalize(user_wallpaper_root)?;
    let final_dir = canon_root.join(target_slug);
    let seq = STAGE_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
    let staging_dir = canon_root.join(format!(
        ".clone-{target_slug}-{}-{seq}.tmp",
        std::process::id()
    ));
    fs::create_dir_all(&staging_dir)?;

    let mut bundle = StagedWallpaperBundle {
        staging_dir: Some(staging_dir.clone()),
        final_dir: Some(final_dir.clone()),
        path_map: BTreeMap::new(),
    };
    let mut used_names: HashSet<String> = HashSet::new();

    for entry in sources {
        let canon_src = fs::canonicalize(&entry.primary).map_err(|err| {
            ServiceError::Config(format!(
                "bundled wallpaper `{}` is missing or unreadable: {err}",
                entry.primary.display()
            ))
        })?;
        let base_name = canon_src
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty() && !n.starts_with('.'))
            .unwrap_or("wallpaper.png");
        let dest_name = deduplicate_name(&mut used_names, base_name);
        let staged_dest = staging_dir.join(&dest_name);
        copy_file_atomic(&canon_src, &staging_dir, &staged_dest)?;
        let final_dest = final_dir.join(&dest_name);
        bundle.path_map.insert(canon_src, final_dest.clone());
        for alias in &entry.aliases {
            let canon_alias = fs::canonicalize(alias).unwrap_or_else(|_| alias.clone());
            bundle.path_map.insert(canon_alias, final_dest.clone());
        }
    }

    Ok(bundle)
}

pub(super) fn rewrite_wallpaper_path(raw: &str, path_map: &BTreeMap<PathBuf, PathBuf>) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || path_map.is_empty() {
        return trimmed.to_owned();
    }
    let path = Path::new(trimmed);
    let key = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    path_map.get(&key).map_or_else(
        || trimmed.to_owned(),
        |mapped| mapped.to_string_lossy().into_owned(),
    )
}

pub(super) fn rewrite_wallpaper_selection(
    selection: &ThemeWallpaperSelection,
    path_map: &BTreeMap<PathBuf, PathBuf>,
) -> ThemeWallpaperSelection {
    let mut out = selection.clone();
    if !out.path.trim().is_empty() {
        out.path = rewrite_wallpaper_path(&out.path, path_map);
    }
    if let Some(ref mut span) = out.span {
        span.path = rewrite_wallpaper_path(&span.path, path_map);
    }
    if let Some(ref mut lockscreen) = out.lockscreen {
        lockscreen.path = rewrite_wallpaper_path(&lockscreen.path, path_map);
    }
    for output in &mut out.outputs {
        output.path = rewrite_wallpaper_path(&output.path, path_map);
    }
    out
}

pub(super) fn remove_private_theme_wallpaper_dir(
    user_wallpaper_root: &Path,
    normalized_slug: &str,
) -> Result<(), ServiceError> {
    let Ok(canon_root) = fs::canonicalize(user_wallpaper_root) else {
        return Ok(());
    };
    let Ok(entries) = fs::read_dir(&canon_root) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        if let Some(target) =
            private_theme_dir_to_remove(&entry.path(), &canon_root, normalized_slug)
        {
            fs::remove_dir_all(&target)?;
        }
    }
    Ok(())
}

fn private_theme_dir_to_remove(
    candidate: &Path,
    canon_root: &Path,
    normalized_slug: &str,
) -> Option<PathBuf> {
    let name = candidate.file_name().and_then(|n| n.to_str())?;
    if normalize_theme_slug(name) != normalized_slug {
        return None;
    }
    let meta = fs::symlink_metadata(candidate).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return None;
    }
    let canon_candidate = fs::canonicalize(candidate).ok()?;
    (canon_candidate.parent() == Some(canon_root)).then_some(canon_candidate)
}

fn normalized_themed_wallpapers(root: &Path, normalized_slug: &str) -> Vec<PathBuf> {
    let Ok(canon_root) = fs::canonicalize(root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for dir in matching_theme_subdirs(&canon_root, normalized_slug) {
        collect_valid_wallpapers_in_dir(&dir, &canon_root, &mut out);
    }
    out
}

fn matching_theme_subdirs(canon_root: &Path, normalized_slug: &str) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(canon_root) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| is_matching_theme_dir(path, normalized_slug))
        .collect();
    dirs.sort();
    dirs
}

fn is_matching_theme_dir(path: &Path, normalized_slug: &str) -> bool {
    path.is_dir()
        && path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| normalize_theme_slug(name) == normalized_slug)
}

fn collect_valid_wallpapers_in_dir(dir: &Path, canon_root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(canon_dir) = fs::canonicalize(dir) else {
        return;
    };
    if !canon_dir.starts_with(canon_root) || canon_dir == canon_root {
        return;
    }
    let Ok(files) = fs::read_dir(&canon_dir) else {
        return;
    };
    let mut sorted: Vec<PathBuf> = files
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_visible_entry(p))
        .collect();
    sorted.sort();
    for file in sorted {
        if let Some(valid) = validated_wallpaper_file(&file, canon_root) {
            out.push(valid);
        }
    }
}

fn is_visible_entry(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| !n.starts_with('.'))
}

fn validated_wallpaper_file(file: &Path, canon_root: &Path) -> Option<PathBuf> {
    let canon_file = fs::canonicalize(file).ok()?;
    let inside_root = canon_file.starts_with(canon_root) && canon_file.is_file();
    (inside_root && is_supported_wallpaper_path(&canon_file)).then_some(canon_file)
}

fn deduplicate_name(used: &mut HashSet<String>, file_name: &str) -> String {
    let lower = file_name.to_ascii_lowercase();
    if used.insert(lower) {
        return file_name.to_owned();
    }
    let path = Path::new(file_name);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("wallpaper");
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    for suffix in 2..=10_000_u32 {
        let candidate = if ext.is_empty() {
            format!("{stem}-{suffix}")
        } else {
            format!("{stem}-{suffix}.{ext}")
        };
        if used.insert(candidate.to_ascii_lowercase()) {
            return candidate;
        }
    }
    file_name.to_owned()
}
