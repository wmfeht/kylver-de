// SPDX-License-Identifier: MIT

use super::{ClipboardEntry, ClipboardEntryType};
use std::collections::HashSet;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

fn is_direct_regular_child(path: &Path, image_dir: &Path, canonical_dir: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return false;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    if parent == image_dir {
        return true;
    }
    parent
        .canonicalize()
        .is_ok_and(|canon_parent| canon_parent == canonical_dir)
}

fn image_paths<'a>(
    entries: impl Iterator<Item = &'a ClipboardEntry>,
) -> impl Iterator<Item = &'a str> {
    entries
        .filter(|e| e.entry_type == ClipboardEntryType::Image)
        .filter_map(|e| e.path.as_deref())
}

#[derive(Default)]
struct RetainedImages<'a> {
    paths: HashSet<&'a str>,
    canonical: HashSet<PathBuf>,
}

impl<'a> RetainedImages<'a> {
    fn from_entries(entries: &'a [ClipboardEntry]) -> Self {
        let mut kept = Self::default();
        for p in image_paths(entries.iter()) {
            kept.paths.insert(p);
            if let Ok(canon) = Path::new(p).canonicalize() {
                kept.canonical.insert(canon);
            }
        }
        kept
    }

    fn contains_path(&self, path: &Path) -> bool {
        path.to_str().is_some_and(|s| self.paths.contains(s))
    }

    fn collect_unlisted(&self, dir: &Path, candidates: &mut Vec<PathBuf>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for entry in rd.flatten() {
            let path = entry.path();
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.starts_with('.'))
            {
                continue;
            }
            if !self.contains_path(&path) {
                candidates.push(path);
            }
        }
    }

    fn protects(&self, path: &Path) -> bool {
        self.contains_path(path)
            || path
                .canonicalize()
                .ok()
                .is_some_and(|canon| self.canonical.contains(&canon))
    }
}

pub(super) fn cleanup<'a>(
    dir: &Path,
    previous: impl Iterator<Item = &'a ClipboardEntry>,
    next: &[ClipboardEntry],
    sweep_dir: bool,
) {
    let kept = RetainedImages::from_entries(next);
    let canonical_dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let mut candidates: Vec<_> = image_paths(previous)
        .filter(|p| !kept.paths.contains(p))
        .map(PathBuf::from)
        .collect();
    if sweep_dir {
        kept.collect_unlisted(dir, &mut candidates);
    }
    let mut seen = HashSet::new();
    for path in candidates {
        if !seen.insert(path.clone()) {
            continue;
        }
        if !is_direct_regular_child(&path, dir, &canonical_dir) {
            continue;
        }
        if !kept.protects(&path) {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Maximum image width or height accepted when probing header dimensions.
const MAX_PROBED_IMAGE_DIMENSION: u32 = 65_536;

/// Maximum allocation budget for header-only image dimension probing (4 MiB).
const MAX_HEADER_PROBE_ALLOC_BYTES: u64 = 4 * 1024 * 1024;

/// Maximum header prefix bytes read from disk when backfilling missing image metadata (256 KiB).
const MAX_DISK_HEADER_PROBE_BYTES: usize = 256 * 1024;

fn image_format_for_mime(mime: &str) -> Option<image::ImageFormat> {
    let normalized = mime.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "image/png" => Some(image::ImageFormat::Png),
        "image/jpeg" | "image/jpg" => Some(image::ImageFormat::Jpeg),
        "image/webp" => Some(image::ImageFormat::WebP),
        "image/gif" => Some(image::ImageFormat::Gif),
        "image/bmp" => Some(image::ImageFormat::Bmp),
        _ => None,
    }
}

/// Extracts image dimensions from header bytes only (without full pixel decode) under strict
/// [`image::Limits`], returning `None` for unrecognized, truncated, corrupt, or zero-sized inputs.
pub(super) fn extract_image_dimensions(bytes: &[u8], mime: Option<&str>) -> Option<(u32, u32)> {
    if bytes.is_empty() {
        return None;
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_PROBED_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_PROBED_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_HEADER_PROBE_ALLOC_BYTES);

    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    if reader.format().is_none()
        && let Some(fmt) = mime.and_then(image_format_for_mime)
    {
        reader.set_format(fmt);
    }
    reader.format()?;
    reader.limits(limits);
    let (width, height) = reader.into_dimensions().ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height))
}

/// Backfills missing `size_bytes` and header-only `width`/`height` for existing regular image
/// blobs stored directly inside `image_dir`.
pub(super) fn backfill_image_metadata(entries: &mut [ClipboardEntry], image_dir: &Path) {
    let canonical_dir = image_dir
        .canonicalize()
        .unwrap_or_else(|_| image_dir.to_path_buf());
    for entry in entries
        .iter_mut()
        .filter(|entry| entry.entry_type == ClipboardEntryType::Image)
    {
        backfill_entry(entry, image_dir, &canonical_dir);
    }
}

fn backfill_entry(entry: &mut ClipboardEntry, image_dir: &Path, canonical_dir: &Path) {
    let needs_size = entry.size_bytes.is_none();
    let needs_dims = entry.width.is_none() || entry.height.is_none();
    if !needs_size && !needs_dims {
        return;
    }
    let Some(path) = blob_path(entry.path.as_deref(), image_dir, canonical_dir) else {
        return;
    };

    if needs_size {
        entry.size_bytes = fs::symlink_metadata(path)
            .ok()
            .map(|m| m.len())
            .filter(|&size| size > 0);
    }
    if needs_dims && let Some((w, h)) = probe_dimensions(path, entry.mime.as_deref()) {
        entry.width = Some(w);
        entry.height = Some(h);
    }
}

fn probe_dimensions(path: &Path, mime: Option<&str>) -> Option<(u32, u32)> {
    let mut buf = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_DISK_HEADER_PROBE_BYTES as u64)
        .read_to_end(&mut buf)
        .ok()?;
    extract_image_dimensions(&buf, mime)
}

fn blob_path<'a>(
    path: Option<&'a str>,
    image_dir: &Path,
    canonical_dir: &Path,
) -> Option<&'a Path> {
    let path = Path::new(path?);
    is_direct_regular_child(path, image_dir, canonical_dir).then_some(path)
}
