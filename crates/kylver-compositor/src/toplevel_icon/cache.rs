// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    fs::{self, DirBuilder, OpenOptions},
    io::Write as _,
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use kylver_core::WindowId;
use tracing::warn;

use super::decode::encode_rgba_png;

pub const MAX_ICON_NAME_BYTES: usize = 255;
const MAX_NAMED_ICON_CACHE_ENTRIES: usize = 256;

static CACHE_INSTANCE_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CachedPngRef {
    pub hash: u64,
    pub file_id: u64,
}

#[derive(Debug)]
struct CachedPngFile {
    file_id: u64,
    width: u32,
    height: u32,
    png_len: u64,
    path: PathBuf,
    ref_count: usize,
}

pub(super) struct PngSpec<'a> {
    pub window_id: WindowId,
    pub hash: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: &'a [u8],
}

#[derive(Debug, Default)]
pub(super) struct PngCache {
    cache_dir: Option<PathBuf>,
    next_file_seq: u64,
    files_by_hash: HashMap<u64, Vec<CachedPngFile>>,
    named_icon_cache: HashMap<String, Option<String>>,
}

impl PngCache {
    pub(super) fn new() -> Self {
        Self {
            cache_dir: None,
            next_file_seq: 1,
            files_by_hash: HashMap::new(),
            named_icon_cache: HashMap::new(),
        }
    }

    pub(super) fn cached_file_count(&self) -> usize {
        self.files_by_hash.values().map(Vec::len).sum()
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.files_by_hash.is_empty()
    }

    #[cfg(test)]
    pub(super) fn insert_named_cache_entry(&mut self, name: String, path: Option<String>) {
        self.named_icon_cache.insert(name, path);
    }

    pub(super) fn resolve_named_icon_png(&mut self, icon_name: &str) -> Option<String> {
        if let Some(cached) = self.named_icon_cache.get(icon_name) {
            return cached.clone();
        }
        let sanitized = sanitize_icon_name(icon_name)?;
        let resolved = lookup_xdg_hicolor_png(&sanitized);
        if self.named_icon_cache.len() >= MAX_NAMED_ICON_CACHE_ENTRIES {
            self.named_icon_cache.clear();
        }
        self.named_icon_cache.insert(sanitized, resolved.clone());
        resolved
    }

    pub(super) fn acquire_png_file(
        &mut self,
        spec: &PngSpec<'_>,
    ) -> Option<(CachedPngRef, String)> {
        let encoded = encode_rgba_png(spec.width, spec.height, spec.rgba)?;
        let encoded_len = encoded.len() as u64;
        if let Some(found) = self.find_matching_cached(spec, &encoded, encoded_len) {
            return Some(found);
        }
        let (file_id, path) = self.write_cached_png(spec.window_id, &encoded)?;
        let path_str = path.to_string_lossy().into_owned();
        self.files_by_hash
            .entry(spec.hash)
            .or_default()
            .push(CachedPngFile {
                file_id,
                width: spec.width,
                height: spec.height,
                png_len: encoded_len,
                path,
                ref_count: 1,
            });
        Some((
            CachedPngRef {
                hash: spec.hash,
                file_id,
            },
            path_str,
        ))
    }

    fn find_matching_cached(
        &mut self,
        spec: &PngSpec<'_>,
        encoded: &[u8],
        encoded_len: u64,
    ) -> Option<(CachedPngRef, String)> {
        let bucket = self.files_by_hash.get_mut(&spec.hash)?;
        let existing = bucket.iter_mut().find(|entry| {
            entry.width == spec.width
                && entry.height == spec.height
                && entry.png_len == encoded_len
                && fs::read(&entry.path).ok().as_deref() == Some(encoded)
        })?;
        existing.ref_count = existing.ref_count.saturating_add(1);
        Some((
            CachedPngRef {
                hash: spec.hash,
                file_id: existing.file_id,
            },
            existing.path.to_string_lossy().into_owned(),
        ))
    }

    pub(super) fn release_png_ref(&mut self, png_ref: Option<CachedPngRef>) {
        let Some(png_ref) = png_ref else {
            return;
        };
        let remove_path = self.decrement_png_entry(png_ref);
        remove_cached_file(remove_path);
    }

    fn decrement_png_entry(&mut self, png_ref: CachedPngRef) -> Option<PathBuf> {
        let bucket = self.files_by_hash.get_mut(&png_ref.hash)?;
        let pos = bucket
            .iter()
            .position(|entry| entry.file_id == png_ref.file_id)?;
        let removed = if bucket[pos].ref_count > 1 {
            bucket[pos].ref_count -= 1;
            None
        } else {
            Some(bucket.swap_remove(pos).path)
        };
        if bucket.is_empty() {
            self.files_by_hash.remove(&png_ref.hash);
        }
        removed
    }

    fn ensure_cache_dir(&mut self) -> Option<&Path> {
        if self.cache_dir.is_none() {
            self.cache_dir = create_cache_dir(self.next_file_seq);
        }
        self.cache_dir.as_deref()
    }

    fn write_cached_png(&mut self, id: WindowId, png_bytes: &[u8]) -> Option<(u64, PathBuf)> {
        let seq = self.next_file_seq;
        self.next_file_seq = self.next_file_seq.wrapping_add(1);
        let dir = self.ensure_cache_dir()?;
        let path = dir.join(format!("win-{}-{seq}.png", id.0));
        let mut opts = OpenOptions::new();
        opts.write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW);
        let mut file = match opts.open(&path) {
            Ok(file) => file,
            Err(err) => {
                warn!(error = %err, path = %path.display(), "failed to create cached toplevel icon PNG");
                return None;
            }
        };
        if let Err(err) = file.write_all(png_bytes).and_then(|()| file.flush()) {
            warn!(error = %err, path = %path.display(), "failed to write cached toplevel icon PNG");
            drop(file);
            let _ = fs::remove_file(&path);
            return None;
        }
        Some((seq, path))
    }
}

impl Drop for PngCache {
    fn drop(&mut self) {
        for (_, bucket) in self.files_by_hash.drain() {
            for file in bucket {
                remove_cached_file(Some(file.path));
            }
        }
        if let Some(dir) = self.cache_dir.take() {
            let _ = fs::remove_dir(dir);
        }
    }
}

fn create_cache_dir(fallback_seq: u64) -> Option<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map_or_else(std::env::temp_dir, PathBuf::from);
    let seq = CACHE_INSTANCE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let dir = base.join(format!("kylver-toplevel-icons-{pid}-{seq}"));
    let mut builder = DirBuilder::new();
    builder.mode(0o700);
    match builder.create(&dir) {
        Ok(()) => Some(dir),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            let unique = base.join(format!("kylver-toplevel-icons-{pid}-{seq}-{fallback_seq}"));
            match builder.create(&unique) {
                Ok(()) => Some(unique),
                Err(create_err) => {
                    warn!(error = %create_err, "failed to create toplevel icon cache directory");
                    None
                }
            }
        }
        Err(err) => {
            warn!(error = %err, "failed to create toplevel icon cache directory");
            None
        }
    }
}

fn remove_cached_file(path: Option<PathBuf>) {
    if let Some(path) = path {
        let _ = fs::remove_file(path);
    }
}

fn xdg_icon_base_dirs() -> Vec<PathBuf> {
    let mut base_dirs = Vec::new();
    if let Some(home) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        base_dirs.push(PathBuf::from(home));
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        base_dirs.push(PathBuf::from(home).join(".local/share"));
    }
    if let Some(dirs) = std::env::var_os("XDG_DATA_DIRS").filter(|v| !v.is_empty()) {
        base_dirs.extend(std::env::split_paths(&dirs));
    } else {
        base_dirs.push(PathBuf::from("/usr/local/share"));
        base_dirs.push(PathBuf::from("/usr/share"));
    }
    base_dirs
}

fn lookup_xdg_hicolor_png(icon_name: &str) -> Option<String> {
    const SIZES: &[&str] = &["64x64", "48x48", "32x32", "128x128", "256x256", "16x16"];
    let file_name = format!("{icon_name}.png");
    for base in xdg_icon_base_dirs() {
        for size in SIZES {
            let candidate = base
                .join("icons/hicolor")
                .join(size)
                .join("apps")
                .join(&file_name);
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
        let pixmap = base.join("pixmaps").join(&file_name);
        if pixmap.is_file() {
            return Some(pixmap.to_string_lossy().into_owned());
        }
    }
    None
}

fn has_unsafe_icon_name_syntax(name: &str) -> bool {
    let has_path_sep = name.contains('/') || name.contains('\\');
    let has_dot_escape = name.starts_with('.') || name.contains("..");
    has_path_sep || has_dot_escape || name.chars().any(char::is_control)
}

#[must_use]
pub fn sanitize_icon_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ICON_NAME_BYTES {
        return None;
    }
    if has_unsafe_icon_name_syntax(trimmed) {
        return None;
    }
    Some(trimmed.to_owned())
}
