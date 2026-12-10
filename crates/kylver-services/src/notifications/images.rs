//! Strict memory-safe notification image & icon resolution.
//!
//! Enforces Freedesktop `image-data` bounds before allocation, immediately downsamples inline RGBA
//! buffers to bounded `<= 128px` thumbnails (`<= 64 KiB`), validates `image-path` / `file://`
//! paths against traversal and sensitive system trees, snapshots ephemeral `/tmp` files on
//! arrival, and shares [`XdgIconCache`] with the tray service.

use std::fs::{self, File};
use std::io::{Cursor, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use image::{ImageReader, Limits};

use crate::config::{kylver_cache_dir, write_file_atomic_private};
use crate::icon_lookup::{
    DEFAULT_ICON_CACHE_CAPACITY, XdgIconCache, has_file_uri_prefix, is_symbolic_icon,
    parse_icon_file_uri,
};

/// Maximum accepted width or height (in pixels) for D-Bus `image-data` hints.
pub const MAX_IMAGE_DATA_DIM: u32 = 2048;
/// Maximum accepted raw byte payload (16 MiB) for D-Bus `image-data` hints or local image files.
pub const MAX_IMAGE_DATA_BYTES: usize = 16 * 1024 * 1024;
/// Maximum edge length (in pixels) for downsampled in-memory toast thumbnails (`<= 64 KiB` RGBA).
pub const MAX_THUMBNAIL_DIM: u32 = 128;
const MAX_EPHEMERAL_COPY_BYTES: usize = 512 * 1024;
const MAX_EPHEMERAL_CACHE_FILES: usize = 64;

/// Bounded downsampled RGBA8888 thumbnail carried by live [`super::ActiveToast`] cards.
///
/// Never stored inside persistent notification history entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationImageData {
    /// Thumbnail width in pixels (`<= MAX_THUMBNAIL_DIM`).
    pub width: u32,
    /// Thumbnail height in pixels (`<= MAX_THUMBNAIL_DIM`).
    pub height: u32,
    /// Tightly packed RGBA8888 pixel buffer (`width * height * 4` bytes).
    pub rgba: Arc<[u8]>,
}

/// Raw Freedesktop `image-data` / `image_data` / `icon_data` D-Bus tuple `(iiibiiay)`.
#[derive(Clone, Debug)]
pub struct RawImageData {
    /// Image width in pixels.
    pub width: i32,
    /// Image height in pixels.
    pub height: i32,
    /// Byte stride between consecutive scanlines.
    pub rowstride: i32,
    /// Whether an alpha channel is present.
    pub has_alpha: bool,
    /// Bits per color sample (must be `8`).
    pub bits_per_sample: i32,
    /// Number of channels (`3` for RGB, `4` for RGBA).
    pub channels: i32,
    /// Raw pixel payload bytes.
    pub data: Vec<u8>,
}

/// Resolved visual assets for an incoming notification.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedNotificationImages {
    /// Bounded `<= 128px` RGBA thumbnail (from `image-data` or snapshotted ephemeral `/tmp` image).
    pub image_data: Option<NotificationImageData>,
    /// Validated persistent local path for `image-path` (omitted for ephemeral `/tmp` files already
    /// snapshotted into `image_data`).
    pub image_path: Option<String>,
    /// Resolved on-disk path for the app header badge (`app_icon` or `desktop-entry`).
    pub app_icon_path: Option<String>,
    /// `true` when the resolved app icon follows the freedesktop `*-symbolic` convention.
    pub app_icon_symbolic: bool,
}

/// Computes target thumbnail dimensions capped at `max_dim` while preserving aspect ratio.
#[must_use]
pub fn fit_dimensions(width: u32, height: u32, max_dim: u32) -> (u32, u32) {
    if width == 0 || height == 0 || max_dim == 0 {
        return (1, 1);
    }
    if width <= max_dim && height <= max_dim {
        return (width, height);
    }
    if width >= height {
        let dst_w = max_dim;
        let dst_h = ((u64::from(height) * u64::from(max_dim) + u64::from(width) / 2)
            / u64::from(width))
        .clamp(1, u64::from(max_dim)) as u32;
        (dst_w, dst_h)
    } else {
        let dst_h = max_dim;
        let dst_w = ((u64::from(width) * u64::from(max_dim) + u64::from(height) / 2)
            / u64::from(height))
        .clamp(1, u64::from(max_dim)) as u32;
        (dst_w, dst_h)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ValidatedImageHeader {
    pub width: u32,
    pub height: u32,
    pub rowstride: usize,
    pub channels: usize,
}

#[must_use]
pub(crate) fn validate_image_data_header(
    width: i32,
    height: i32,
    rowstride: i32,
    has_alpha: bool,
    bits_per_sample: i32,
    channels: i32,
    data_len: usize,
) -> Option<ValidatedImageHeader> {
    if data_len > MAX_IMAGE_DATA_BYTES {
        return None;
    }
    let width = u32::try_from(width).ok()?;
    let height = u32::try_from(height).ok()?;
    if width == 0 || height == 0 || width > MAX_IMAGE_DATA_DIM || height > MAX_IMAGE_DATA_DIM {
        return None;
    }
    if bits_per_sample != 8 {
        return None;
    }
    let channels = usize::try_from(channels).ok()?;
    if channels != 3 && channels != 4 {
        return None;
    }
    if has_alpha && channels != 4 {
        return None;
    }
    let rowstride = usize::try_from(rowstride).ok()?;
    let w_usize = usize::try_from(width).ok()?;
    let h_usize = usize::try_from(height).ok()?;
    let min_row_bytes = w_usize.checked_mul(channels)?;
    if rowstride < min_row_bytes {
        return None;
    }
    let required_len = h_usize
        .checked_sub(1)?
        .checked_mul(rowstride)?
        .checked_add(min_row_bytes)?;
    if data_len < required_len {
        return None;
    }
    Some(ValidatedImageHeader {
        width,
        height,
        rowstride,
        channels,
    })
}

/// Validates a Freedesktop `image-data` payload against strict dimension, channel, stride, and
/// byte-length bounds before any allocation, then immediately downsamples it into a bounded
/// `<= 128px` RGBA8888 [`NotificationImageData`].
#[must_use]
pub fn validate_and_downsample_image_data(raw: &RawImageData) -> Option<NotificationImageData> {
    let hdr = validate_image_data_header(
        raw.width,
        raw.height,
        raw.rowstride,
        raw.has_alpha,
        raw.bits_per_sample,
        raw.channels,
        raw.data.len(),
    )?;
    let width = hdr.width;
    let height = hdr.height;
    let rowstride = hdr.rowstride;
    let channels = hdr.channels;
    let w_usize = usize::try_from(width).ok()?;
    let h_usize = usize::try_from(height).ok()?;

    let (dst_w, dst_h) = fit_dimensions(width, height, MAX_THUMBNAIL_DIM);
    let dst_w_u = usize::try_from(dst_w).ok()?;
    let dst_h_u = usize::try_from(dst_h).ok()?;
    let out_len = dst_w_u.checked_mul(dst_h_u)?.checked_mul(4)?;
    let mut out = vec![0u8; out_len];

    if dst_w == width && dst_h == height {
        for y in 0..h_usize {
            let src_row = y * rowstride;
            let dst_row = y * dst_w_u * 4;
            for x in 0..w_usize {
                let s = src_row + x * channels;
                let d = dst_row + x * 4;
                out[d] = raw.data[s];
                out[d + 1] = raw.data[s + 1];
                out[d + 2] = raw.data[s + 2];
                out[d + 3] = if raw.has_alpha && channels == 4 {
                    raw.data[s + 3]
                } else {
                    255
                };
            }
        }
    } else {
        for dy in 0..dst_h_u {
            let y0 = dy * h_usize / dst_h_u;
            let y1 = ((dy + 1) * h_usize / dst_h_u).max(y0 + 1).min(h_usize);
            for dx in 0..dst_w_u {
                let x0 = dx * w_usize / dst_w_u;
                let x1 = ((dx + 1) * w_usize / dst_w_u).max(x0 + 1).min(w_usize);
                let mut r_sum: u64 = 0;
                let mut g_sum: u64 = 0;
                let mut b_sum: u64 = 0;
                let mut a_sum: u64 = 0;
                let mut count: u64 = 0;
                for sy in y0..y1 {
                    let row_off = sy * rowstride;
                    for sx in x0..x1 {
                        let s = row_off + sx * channels;
                        r_sum += u64::from(raw.data[s]);
                        g_sum += u64::from(raw.data[s + 1]);
                        b_sum += u64::from(raw.data[s + 2]);
                        let a = if raw.has_alpha && channels == 4 {
                            raw.data[s + 3]
                        } else {
                            255
                        };
                        a_sum += u64::from(a);
                        count += 1;
                    }
                }
                let d = (dy * dst_w_u + dx) * 4;
                let denom = count.max(1);
                out[d] = ((r_sum + denom / 2) / denom) as u8;
                out[d + 1] = ((g_sum + denom / 2) / denom) as u8;
                out[d + 2] = ((b_sum + denom / 2) / denom) as u8;
                out[d + 3] = ((a_sum + denom / 2) / denom) as u8;
            }
        }
    }

    Some(NotificationImageData {
        width: dst_w,
        height: dst_h,
        rgba: Arc::from(out),
    })
}

/// Returns `true` if `path` is outside forbidden system paths (`/proc`, `/sys`, `/dev`, `/etc`,
/// `/boot`, `/root`, and non-user `/run`) and contains no parent-directory (`..`) components.
#[must_use]
pub fn is_safe_local_file_path(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    if path
        .to_str()
        .is_some_and(|s| s.contains('\0') || s.chars().any(char::is_control))
    {
        return false;
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir | Component::Prefix(_)) {
            return false;
        }
    }
    !is_forbidden_system_path(path)
}

fn is_forbidden_system_path(path: &Path) -> bool {
    const FORBIDDEN_PREFIXES: &[&str] = &["/proc", "/sys", "/dev", "/etc", "/boot", "/root"];
    for prefix in FORBIDDEN_PREFIXES {
        if path.starts_with(prefix) {
            return true;
        }
    }
    if path.starts_with("/run") {
        if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            && runtime_dir.is_absolute()
            && path.starts_with(&runtime_dir)
        {
            return false;
        }
        return true;
    }
    false
}

/// Validates a local `image-path` or `file://` URI, verifying path hygiene, symlink canonical
/// target safety, regular-file type, and `<= 16 MiB` size bound.
#[must_use]
pub fn validate_local_image_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('\0')
        || trimmed.chars().any(char::is_control)
        || trimmed.len() > 4096
    {
        return None;
    }

    let candidate = if has_file_uri_prefix(trimmed) {
        parse_icon_file_uri(trimmed)?
    } else {
        let p = Path::new(trimmed);
        if !p.is_absolute() {
            return None;
        }
        p.to_path_buf()
    };

    if !is_safe_local_file_path(&candidate) {
        return None;
    }

    let canonical = fs::canonicalize(&candidate).ok()?;
    if !is_safe_local_file_path(&canonical) {
        return None;
    }
    let meta = fs::metadata(&canonical).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_IMAGE_DATA_BYTES as u64 {
        return None;
    }
    Some(canonical)
}

fn is_ephemeral_tmp_path(path: &Path) -> bool {
    path.starts_with("/tmp") || path.starts_with("/var/tmp")
}

#[must_use]
pub(crate) fn read_bounded_file(path: &Path, max_bytes: usize) -> Option<Vec<u8>> {
    let file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let cap = usize::try_from(meta.len())
        .unwrap_or(max_bytes)
        .min(max_bytes);
    let mut buf = Vec::with_capacity(cap);
    let limit = u64::try_from(max_bytes.saturating_add(1)).ok()?;
    file.take(limit).read_to_end(&mut buf).ok()?;
    if buf.is_empty() || buf.len() > max_bytes {
        return None;
    }
    Some(buf)
}

/// Decodes a validated raster image file under strict `image::Limits` and downsamples directly to
/// a bounded `<= 128px` [`NotificationImageData`].
#[must_use]
pub fn decode_and_downsample_file(path: &Path) -> Option<NotificationImageData> {
    let bytes = read_bounded_file(path, MAX_IMAGE_DATA_BYTES)?;
    let mut reader = ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DATA_DIM);
    limits.max_image_height = Some(MAX_IMAGE_DATA_DIM);
    limits.max_alloc = Some(MAX_IMAGE_DATA_BYTES as u64);
    reader.limits(limits);

    let decoded = reader.decode().ok()?;
    let rgba_img = decoded.to_rgba8();
    let (w, h) = rgba_img.dimensions();
    let raw = RawImageData {
        width: i32::try_from(w).ok()?,
        height: i32::try_from(h).ok()?,
        rowstride: i32::try_from(w.checked_mul(4)?).ok()?,
        has_alpha: true,
        bits_per_sample: 8,
        channels: 4,
        data: rgba_img.into_raw(),
    };
    validate_and_downsample_image_data(&raw)
}

fn default_ephemeral_cache_dir() -> PathBuf {
    kylver_cache_dir()
        .map(|d| d.join("notif-images"))
        .unwrap_or_else(|| {
            std::env::temp_dir().join(format!("kylver-notif-images-{}", std::process::id()))
        })
}

fn fnv1a_128_hex(bytes: &[u8]) -> String {
    const OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut hash = OFFSET_BASIS;
    for &b in bytes {
        hash ^= u128::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    format!("{hash:032x}")
}

fn snapshot_ephemeral_nonraster(cache_dir: &Path, src: &Path) -> Option<PathBuf> {
    if cache_dir.as_os_str().is_empty() {
        return None;
    }
    let ext = src
        .extension()
        .and_then(|e| e.to_str())?
        .to_ascii_lowercase();
    if ext != "svg" {
        return None;
    }
    let bytes = read_bounded_file(src, MAX_EPHEMERAL_COPY_BYTES)?;
    let hash = fnv1a_128_hex(&bytes);
    let dest = cache_dir.join(format!("{hash}.svg"));
    if dest.is_file() {
        return Some(dest);
    }
    write_file_atomic_private(&dest, &bytes).ok()?;
    prune_ephemeral_cache(cache_dir, MAX_EPHEMERAL_CACHE_FILES, &dest);
    Some(dest)
}

fn prune_ephemeral_cache(cache_dir: &Path, max_files: usize, keep: &Path) {
    if cache_dir.as_os_str().is_empty() {
        return;
    }
    let Ok(rd) = fs::read_dir(cache_dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, PathBuf)> = rd
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let meta = entry.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            Some((meta.modified().unwrap_or(UNIX_EPOCH), path))
        })
        .collect();
    if files.len() <= max_files {
        return;
    }
    files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let to_remove = files.len() - max_files;
    let mut removed = 0usize;
    for (_, path) in files {
        if removed >= to_remove {
            break;
        }
        if path == keep {
            continue;
        }
        if fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
}

/// Bounded notification icon & thumbnail resolver sharing [`XdgIconCache`] (128 entries).
pub struct NotificationImageResolver {
    icon_cache: XdgIconCache,
    ephemeral_cache_dir: PathBuf,
}

impl NotificationImageResolver {
    /// Creates a resolver backed by live XDG icon directories and the default cache directory.
    #[must_use]
    pub fn new() -> Self {
        Self {
            icon_cache: XdgIconCache::new(DEFAULT_ICON_CACHE_CAPACITY),
            ephemeral_cache_dir: default_ephemeral_cache_dir(),
        }
    }

    /// Creates an isolated resolver with explicit XDG icon roots and ephemeral snapshot cache dir
    /// (for deterministic offline tests).
    #[must_use]
    pub fn with_roots_and_cache(
        icon_roots: Vec<PathBuf>,
        explicit_themes: Option<Vec<String>>,
        ephemeral_cache_dir: PathBuf,
    ) -> Self {
        Self {
            icon_cache: XdgIconCache::with_roots(
                DEFAULT_ICON_CACHE_CAPACITY,
                icon_roots,
                explicit_themes,
            ),
            ephemeral_cache_dir,
        }
    }

    /// Clears the bounded 128-entry XDG icon cache (e.g. after theme reload).
    pub fn invalidate_icon_cache(&self) {
        self.icon_cache.invalidate();
    }

    /// Returns the number of cached icon lookups.
    #[must_use]
    pub fn icon_cache_len(&self) -> usize {
        self.icon_cache.len()
    }

    /// Resolves thumbnail media (`image-data` > `image-path`) and header badge icon
    /// (`app_icon` > `desktop-entry`) for a single notification.
    #[must_use]
    pub fn resolve(
        &self,
        raw_image_data: Option<&RawImageData>,
        image_path_hint: Option<&str>,
        app_icon: &str,
        desktop_entry: Option<&str>,
    ) -> ResolvedNotificationImages {
        let mut image_data = raw_image_data.and_then(validate_and_downsample_image_data);
        let mut image_path: Option<String> = None;

        if image_data.is_none()
            && let Some(raw_path) = image_path_hint.map(str::trim).filter(|s| !s.is_empty())
        {
            if has_file_uri_prefix(raw_path) || Path::new(raw_path).is_absolute() {
                if let Some(validated) = validate_local_image_path(raw_path) {
                    if is_ephemeral_tmp_path(&validated) {
                        if let Some(thumb) = decode_and_downsample_file(&validated) {
                            image_data = Some(thumb);
                        } else if let Some(cached) =
                            snapshot_ephemeral_nonraster(&self.ephemeral_cache_dir, &validated)
                        {
                            image_path = Some(cached.to_string_lossy().into_owned());
                        }
                    } else {
                        image_path = Some(validated.to_string_lossy().into_owned());
                    }
                }
            } else if let Some(resolved_icon) = self.icon_cache.resolve(raw_path, None) {
                image_path = Some(resolved_icon.to_string_lossy().into_owned());
            }
        }

        let (app_icon_path, app_icon_symbolic) =
            self.resolve_app_badge_icon(app_icon, desktop_entry);

        ResolvedNotificationImages {
            image_data,
            image_path,
            app_icon_path,
            app_icon_symbolic,
        }
    }

    fn resolve_app_badge_icon(
        &self,
        app_icon: &str,
        desktop_entry: Option<&str>,
    ) -> (Option<String>, bool) {
        let mut candidates: Vec<String> = Vec::with_capacity(3);
        let trimmed_app = app_icon.trim();
        if !trimmed_app.is_empty() {
            candidates.push(trimmed_app.to_owned());
        }
        if let Some(entry) = desktop_entry.map(str::trim).filter(|s| !s.is_empty()) {
            let clean = entry.strip_suffix(".desktop").unwrap_or(entry);
            if !candidates.iter().any(|c| c == clean) {
                candidates.push(clean.to_owned());
            }
            let lower = clean.to_ascii_lowercase();
            if !candidates.iter().any(|c| c == &lower) {
                candidates.push(lower);
            }
        }

        for candidate in &candidates {
            if has_file_uri_prefix(candidate) || Path::new(candidate).is_absolute() {
                if let Some(valid) = validate_local_image_path(candidate) {
                    let path_str = valid.to_string_lossy().into_owned();
                    let sym = is_symbolic_icon(candidate) || is_symbolic_icon(&path_str);
                    return (Some(path_str), sym);
                }
            } else if let Some(found) = self.icon_cache.resolve(candidate, None) {
                let path_str = found.to_string_lossy().into_owned();
                let sym = is_symbolic_icon(candidate) || is_symbolic_icon(&path_str);
                return (Some(path_str), sym);
            }
        }

        let fallback_sym = candidates.first().is_some_and(|c| is_symbolic_icon(c));
        (None, fallback_sym)
    }
}

impl Default for NotificationImageResolver {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_cache_dir_never_writes_ephemeral_svg_to_cwd() {
        let dir = tempfile::tempdir().expect("tempdir");
        let svg_path = dir.path().join("ephemeral.svg");
        let svg_bytes = b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>";
        fs::write(&svg_path, svg_bytes).expect("write svg");

        let hash = fnv1a_128_hex(svg_bytes);
        let cwd_candidate = PathBuf::from(format!("{hash}.svg"));
        assert!(
            !cwd_candidate.exists(),
            "test precondition: hashed svg should not exist in CWD"
        );

        assert_eq!(snapshot_ephemeral_nonraster(Path::new(""), &svg_path), None);
        assert!(
            !cwd_candidate.exists(),
            "empty cache_dir must not create files in CWD"
        );
    }
}
