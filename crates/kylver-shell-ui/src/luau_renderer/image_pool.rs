// SPDX-License-Identifier: MIT

//! Bounded image cache, freshness checks and source path normalization.

use rune::Pixels;
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use super::decode::decode_image_file;

/// Default maximum decoded images cached in a [`ScaledImagePool`].
pub const DEFAULT_IMAGE_POOL_CAPACITY: usize = 48;

/// Default maximum total RGBA8 pixel bytes cached in a [`ScaledImagePool`] (`16 MiB`).
pub const DEFAULT_IMAGE_POOL_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Upper bound on requested/output decode width/height in pixels.
pub(super) const MAX_DECODE_DIMENSION: u32 = 1024;

/// Decoded RGBA8 pixel buffer cached in [`ScaledImagePool`].
#[derive(Clone, Debug)]
pub struct CachedPixels {
    /// Pixel buffer width.
    pub width: u32,
    /// Pixel buffer height.
    pub height: u32,
    /// Raw RGBA8 bytes (`width * height * 4`).
    pub rgba: Arc<[u8]>,
    /// Stable Rune [`Pixels`] handle sharing `rgba` with zero per-frame copy or atlas churn.
    pixels: Pixels,
}

impl CachedPixels {
    /// Constructs a [`CachedPixels`] backed by a shared zero-copy Rune [`Pixels`] handle.
    #[must_use]
    pub fn new(width: u32, height: u32, rgba: Arc<[u8]>) -> Self {
        let pixels = Pixels::from_shared(width, height, Arc::clone(&rgba));
        Self {
            width,
            height,
            rgba,
            pixels,
        }
    }

    /// Returns a cheap clone of the cached Rune [`Pixels`] handle populated with this RGBA8 image.
    ///
    /// Keeping a stable [`Pixels`] identity across frames lets Rune's `ImageAtlas` keep the
    /// uploaded slot resident without copying or re-uploading pixels on every animation frame.
    #[must_use]
    pub fn to_rune_pixels(&self) -> Pixels {
        self.pixels.clone()
    }
}

/// Cache lookup state returned by [`ScaledImagePool::get_or_load`].
#[derive(Clone, Debug)]
pub enum ScaledImageStatus {
    /// Decoded RGBA8 buffer ready for rendering.
    Ready(CachedPixels),
    /// Image path could not be read or decoded.
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ImageCacheKey {
    source: String,
    decode_w: u32,
    decode_h: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
}

#[derive(Clone, Debug)]
struct PoolEntry {
    status: ScaledImageStatus,
    stamp: Option<FileStamp>,
    synthetic: bool,
}

struct ImagePoolInner {
    capacity: usize,
    max_bytes: usize,
    total_bytes: usize,
    entries: HashMap<ImageCacheKey, PoolEntry>,
    order: VecDeque<ImageCacheKey>,
}

fn entry_bytes(entry: &PoolEntry) -> usize {
    match &entry.status {
        ScaledImageStatus::Ready(px) => px.rgba.len(),
        ScaledImageStatus::Failed => 0,
    }
}

/// Bounded LRU image cache decoding local raster (PNG, JPEG, WebP, BMP, GIF, ICO) and vector
/// (SVG, SVGZ) assets on demand, scaling them to the requested logical decode dimensions and
/// automatically invalidating entries when the underlying file changes on disk.
pub struct ScaledImagePool {
    inner: Mutex<ImagePoolInner>,
}

impl std::fmt::Debug for ScaledImagePool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScaledImagePool")
            .field("len", &self.len())
            .finish()
    }
}

impl Default for ScaledImagePool {
    fn default() -> Self {
        Self::new(DEFAULT_IMAGE_POOL_CAPACITY)
    }
}

impl ScaledImagePool {
    /// Creates a bounded [`ScaledImagePool`] holding at most `capacity` entries (`>= 1`) and
    /// [`DEFAULT_IMAGE_POOL_MAX_BYTES`] total decoded RGBA8 bytes.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self::with_limits(capacity, DEFAULT_IMAGE_POOL_MAX_BYTES)
    }

    /// Creates a bounded [`ScaledImagePool`] enforcing both an entry-count cap (`capacity >= 1`)
    /// and a total decoded RGBA8 byte budget (`max_bytes >= 1`).
    #[must_use]
    pub fn with_limits(capacity: usize, max_bytes: usize) -> Self {
        Self {
            inner: Mutex::new(ImagePoolInner {
                capacity: capacity.max(1),
                max_bytes: max_bytes.max(1),
                total_bytes: 0,
                entries: HashMap::new(),
                order: VecDeque::new(),
            }),
        }
    }

    /// Returns the total decoded RGBA8 pixel bytes currently cached.
    #[must_use]
    pub fn total_bytes(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .total_bytes
    }

    /// Returns the number of currently cached entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .len()
    }

    /// Returns `true` when the pool has no cached entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Evicts all decoded image buffers (e.g. when a panel or modal closes).
    pub fn clear(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.entries.clear();
        inner.entries.shrink_to_fit();
        inner.order.clear();
        inner.order.shrink_to_fit();
        inner.total_bytes = 0;
    }

    pub(super) fn insert_synthetic(
        &self,
        source: String,
        (decode_w, decode_h): (u32, u32),
        data: CachedPixels,
    ) {
        let key = ImageCacheKey {
            source,
            decode_w,
            decode_h,
        };
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.insert(
            key,
            PoolEntry {
                status: ScaledImageStatus::Ready(data),
                stamp: None,
                synthetic: true,
            },
        );
    }

    /// Looks up or synchronously decodes and caches a local raster or SVG/SVGZ image path.
    ///
    /// Disk-backed entries are validated against the live filesystem stamp (`len`, `mtime`, and on
    /// Unix `ino`/`ctime`) so in-place icon updates (e.g. dynamic system tray badges) invalidate
    /// stale pixels while unchanged files retain their exact [`Pixels`] handle with zero atlas
    /// re-upload.
    #[must_use]
    pub fn get_or_load(
        &self,
        source: &str,
        decode_w: Option<f32>,
        decode_h: Option<f32>,
    ) -> ScaledImageStatus {
        let Some(normalized_path) = normalize_image_source_path(source) else {
            return ScaledImageStatus::Failed;
        };
        let target_w = decode_w
            .filter(|v| v.is_finite() && *v > 0.0)
            .map_or(0, |v| (v.ceil() as u32).min(MAX_DECODE_DIMENSION));
        let target_h = decode_h
            .filter(|v| v.is_finite() && *v > 0.0)
            .map_or(0, |v| (v.ceil() as u32).min(MAX_DECODE_DIMENSION));

        let key = ImageCacheKey {
            source: normalized_path.clone(),
            decode_w: target_w,
            decode_h: target_h,
        };

        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(status) = inner.touch_and_get_synthetic(&key) {
                return status;
            }
        }

        let path = Path::new(&normalized_path);
        let live_stamp = read_file_stamp(path);

        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(status) = inner.touch_and_get_if_fresh(&key, live_stamp) {
                return status;
            }
        }

        let decoded = if live_stamp.is_some() {
            decode_image_file(path, (target_w, target_h))
                .map_or(ScaledImageStatus::Failed, ScaledImageStatus::Ready)
        } else {
            ScaledImageStatus::Failed
        };

        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.insert(
            key,
            PoolEntry {
                status: decoded.clone(),
                stamp: live_stamp,
                synthetic: false,
            },
        );
        decoded
    }
}

impl ImagePoolInner {
    fn touch(&mut self, key: &ImageCacheKey) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            let _ = self.order.remove(pos);
        }
        self.order.push_back(key.clone());
    }

    fn touch_and_get_synthetic(&mut self, key: &ImageCacheKey) -> Option<ScaledImageStatus> {
        let entry = self.entries.get(key)?;
        if !entry.synthetic {
            return None;
        }
        let status = entry.status.clone();
        self.touch(key);
        Some(status)
    }

    fn touch_and_get_if_fresh(
        &mut self,
        key: &ImageCacheKey,
        live_stamp: Option<FileStamp>,
    ) -> Option<ScaledImageStatus> {
        let entry = self.entries.get(key)?;
        if entry.synthetic || entry.stamp != live_stamp {
            return None;
        }
        let status = entry.status.clone();
        self.touch(key);
        Some(status)
    }

    fn remove_key(&mut self, key: &ImageCacheKey) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            let _ = self.order.remove(pos);
        }
        if let Some(removed) = self.entries.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(entry_bytes(&removed));
        }
    }

    fn insert(&mut self, key: ImageCacheKey, entry: PoolEntry) {
        let bytes = entry_bytes(&entry);
        self.remove_key(&key);
        if bytes > self.max_bytes {
            return;
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.insert(key.clone(), entry);
        self.order.push_back(key);
        while self.entries.len() > self.capacity || self.total_bytes > self.max_bytes {
            if let Some(oldest) = self.order.pop_front() {
                if let Some(removed) = self.entries.remove(&oldest) {
                    self.total_bytes = self.total_bytes.saturating_sub(entry_bytes(&removed));
                }
            } else {
                break;
            }
        }
    }
}

fn read_file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(FileStamp {
            len: meta.len(),
            modified: meta.modified().ok(),
            ino: meta.ino(),
            ctime: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
        })
    }
    #[cfg(not(unix))]
    {
        Some(FileStamp {
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }
}

fn escaped_byte(bytes: &[u8]) -> Option<u8> {
    let [b'%', hi, lo, ..] = bytes else {
        return None;
    };
    if !hi.is_ascii_hexdigit() || !lo.is_ascii_hexdigit() {
        return None;
    }
    u8::from_str_radix(std::str::from_utf8(&bytes[1..3]).ok()?, 16).ok()
}

fn percent_decode_uri_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if let Some(decoded) = escaped_byte(&bytes[i..]) {
            out.push(decoded);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_owned())
}

fn normalize_image_source_path(source: &str) -> Option<String> {
    let trimmed = source.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let is_file_uri = trimmed
        .as_bytes()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"file://"));
    if is_file_uri {
        let rest = &trimmed[7..];
        let path_part = if let Some(after_host) = rest.strip_prefix("localhost/") {
            format!("/{after_host}")
        } else {
            rest.to_owned()
        };
        let decoded = percent_decode_uri_path(&path_part);
        if decoded.trim().is_empty() || decoded.contains('\0') {
            return None;
        }
        return Some(decoded);
    }
    Some(trimmed.to_owned())
}

/// Creates a shared bounded [`ScaledImagePool`] with `capacity`.
#[must_use]
pub fn create_image_cache(capacity: usize) -> Arc<ScaledImagePool> {
    Arc::new(ScaledImagePool::new(capacity))
}

/// Creates a shared [`ScaledImagePool`] with [`DEFAULT_IMAGE_POOL_CAPACITY`].
#[must_use]
pub fn default_image_cache() -> Arc<ScaledImagePool> {
    create_image_cache(DEFAULT_IMAGE_POOL_CAPACITY)
}
