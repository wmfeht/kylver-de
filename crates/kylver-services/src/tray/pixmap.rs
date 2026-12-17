// SPDX-License-Identifier: MIT

//! ARGB pixmap selection, PNG encoding and private disk cache.
use super::*;
const MAX_PIXMAP_DIMENSION: u32 = 4096;

struct Dimensions {
    width: u32,
    height: u32,
}

impl Dimensions {
    fn checked(width: u32, height: u32) -> Option<Self> {
        let bounds = 1..=MAX_PIXMAP_DIMENSION;
        (bounds.contains(&width) && bounds.contains(&height)).then_some(Self { width, height })
    }

    fn png_header(&self) -> [u8; 13] {
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&self.width.to_be_bytes());
        ihdr[4..8].copy_from_slice(&self.height.to_be_bytes());
        ihdr[8] = 8;
        ihdr[9] = 6;
        ihdr[10] = 0;
        ihdr[11] = 0;
        ihdr[12] = 0;

        ihdr
    }

    fn scanlines(&self, rgba: &[u8]) -> Option<Scanlines> {
        let Self { width, height } = *self;
        let w = usize::try_from(width).ok()?;
        let h = usize::try_from(height).ok()?;
        let row_bytes = w.checked_mul(4)?;
        let expected_rgba = row_bytes.checked_mul(h)?;
        if rgba.len() < expected_rgba {
            return None;
        }

        let raw_len = row_bytes.checked_add(1)?.checked_mul(h)?;
        let mut raw = Vec::with_capacity(raw_len);
        for row in 0..h {
            raw.push(0u8);
            let start = row * row_bytes;
            raw.extend_from_slice(&rgba[start..start + row_bytes]);
        }

        Some(Scanlines(raw))
    }

    fn byte_len(&self) -> Option<usize> {
        let width = usize::try_from(self.width).ok()?;
        let height = usize::try_from(self.height).ok()?;
        width.checked_mul(height)?.checked_mul(4)
    }
}

pub(super) struct ArgbPixmap<'a> {
    width: i32,
    height: i32,
    bytes: &'a [u8],
}

impl<'a> From<&'a (i32, i32, Vec<u8>)> for ArgbPixmap<'a> {
    fn from((width, height, bytes): &'a (i32, i32, Vec<u8>)) -> Self {
        Self {
            width: *width,
            height: *height,
            bytes,
        }
    }
}

impl ArgbPixmap<'_> {
    fn dimensions(&self) -> Option<Dimensions> {
        Dimensions::checked(self.width.try_into().ok()?, self.height.try_into().ok()?)
    }

    fn has_complete_pixels(&self) -> bool {
        self.dimensions()
            .and_then(|size| size.byte_len())
            .is_some_and(|need| self.bytes.len() >= need)
    }

    pub(super) fn metadata(&self) -> TrayPixmapMeta {
        TrayPixmapMeta {
            width: self.width,
            height: self.height,
            byte_len: self.bytes.len(),
            has_pixels: self.has_complete_pixels(),
        }
    }

    pub(super) fn selection_rank(&self) -> (u8, (u8, i32)) {
        const TARGET_HIDPI_PIXMAP_PX: i32 = 48;
        let invalid_rank = u8::from(!self.has_complete_pixels());
        let max_dim = self.width.max(self.height);
        let size_rank = if max_dim >= TARGET_HIDPI_PIXMAP_PX {
            (0u8, max_dim - TARGET_HIDPI_PIXMAP_PX)
        } else {
            (1u8, TARGET_HIDPI_PIXMAP_PX - max_dim)
        };
        (invalid_rank, size_rank)
    }
}

/// Converts network-byte-order ARGB32 (as transmitted by SNI `IconPixmap`) to RGBA8888.
#[must_use]
pub fn argb32_to_rgba8888(argb: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(argb.len());
    for &[a, r, g, b] in argb.as_chunks::<4>().0 {
        rgba.push(r);
        rgba.push(g);
        rgba.push(b);
        rgba.push(a);
    }
    rgba
}

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// PNG rows prefixed with their filter byte, including those bytes in the checksum.
struct Scanlines(Vec<u8>);

impl Scanlines {
    fn adler32(&self) -> u32 {
        const MOD_ADLER: u32 = 65_521;
        let mut s1: u32 = 1;
        let mut s2: u32 = 0;
        for &byte in &self.0 {
            s1 = (s1 + u32::from(byte)) % MOD_ADLER;
            s2 = (s2 + s1) % MOD_ADLER;
        }
        (s2 << 16) | s1
    }

    fn stored_zlib(&self) -> Option<Vec<u8>> {
        let raw = &self.0;
        const MAX_STORED_BLOCK: usize = 65_535;
        let num_blocks = raw.len().div_ceil(MAX_STORED_BLOCK).max(1);
        let mut zlib = Vec::with_capacity(2 + raw.len() + num_blocks * 5 + 4);
        zlib.push(0x78);
        zlib.push(0x01);

        let mut offset = 0usize;
        while offset < raw.len() {
            let remaining = raw.len() - offset;
            let block_len = remaining.min(MAX_STORED_BLOCK);
            let is_final = offset + block_len >= raw.len();
            zlib.push(u8::from(is_final));
            let len_u16 = u16::try_from(block_len).ok()?;
            let nlen_u16 = !len_u16;
            zlib.extend_from_slice(&len_u16.to_le_bytes());
            zlib.extend_from_slice(&nlen_u16.to_le_bytes());
            zlib.extend_from_slice(&raw[offset..offset + block_len]);
            offset += block_len;
        }
        zlib.extend_from_slice(&self.adler32().to_be_bytes());

        Some(zlib)
    }
}

struct PngChunk<'a> {
    kind: [u8; 4],
    data: &'a [u8],
}

impl PngChunk<'_> {
    fn crc32_ieee(&self) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &byte in self.kind.iter().chain(self.data) {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    fn write_to(&self, out: &mut Vec<u8>) {
        let len = u32::try_from(self.data.len()).unwrap_or(u32::MAX);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&self.kind);
        out.extend_from_slice(self.data);
        out.extend_from_slice(&self.crc32_ieee().to_be_bytes());
    }
}

/// Encodes straight RGBA8888 pixel data into a standards-compliant 8-bit RGBA PNG using
/// uncompressed DEFLATE stored blocks inside a zlib stream.
#[must_use]
pub fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let size = Dimensions::checked(width, height)?;
    let raw = size.scanlines(rgba)?;
    let zlib = raw.stored_zlib()?;
    let ihdr = size.png_header();
    let mut png = Vec::with_capacity(8 + 25 + 12 + zlib.len() + 12);
    png.extend_from_slice(&PNG_SIGNATURE);
    for chunk in [
        PngChunk {
            kind: *b"IHDR",
            data: &ihdr,
        },
        PngChunk {
            kind: *b"IDAT",
            data: &zlib,
        },
        PngChunk {
            kind: *b"IEND",
            data: &[],
        },
    ] {
        chunk.write_to(&mut png);
    }
    Some(png)
}

const MAX_CACHED_TRAY_ICONS: usize = 256;

/// Default cache directory for PNG files synthesized from SNI `IconPixmap` / `AttentionIconPixmap`
/// buffers (`$XDG_CACHE_HOME/kylver/tray-icons` or `~/.cache/kylver/tray-icons`).
#[must_use]
pub fn default_tray_icon_cache_dir() -> PathBuf {
    kylver_cache_dir()
        .map(|d| d.join("tray-icons"))
        .unwrap_or_else(|| {
            std::env::temp_dir()
                .join(format!("kylver-{}", std::process::id()))
                .join("tray-icons")
        })
}

fn is_nonempty_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

fn prune_tray_icon_cache(cache_dir: &Path, keep: &Path) {
    if cache_dir.as_os_str().is_empty() {
        return;
    }
    let Ok(read_dir) = std::fs::read_dir(cache_dir) else {
        return;
    };
    let mut pngs: Vec<_> = read_dir.flatten().filter_map(cached_png).collect();
    if pngs.len() <= MAX_CACHED_TRAY_ICONS {
        return;
    }
    pngs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let to_remove = pngs.len() - MAX_CACHED_TRAY_ICONS;
    let mut removed = 0usize;
    for (_, path) in pngs {
        if removed >= to_remove {
            break;
        }
        if path == keep {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
}

impl CompletePixmap<'_> {
    pub(super) fn fnv1a_128_pixmap_hash(&self) -> String {
        let Dimensions { width, height } = self.size;
        const OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
        const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
        let mut hash = OFFSET_BASIS;
        for byte in width
            .to_be_bytes()
            .into_iter()
            .chain(height.to_be_bytes())
            .chain(self.pixels.iter().copied())
        {
            hash ^= u128::from(byte);
            hash = hash.wrapping_mul(PRIME);
        }
        format!("{hash:032x}")
    }
}

/// Converts a big-endian ARGB32 SNI pixmap into an RGBA8 PNG and caches it atomically under
/// `cache_dir/<hash>.png`.
///
/// # Errors
/// Returns [`ServiceError`] if the pixmap dimensions or byte length are invalid, or if disk I/O
/// fails.
pub fn cache_pixmap_png(
    cache_dir: &Path,
    width: i32,
    height: i32,
    argb32: &[u8],
) -> Result<PathBuf, ServiceError> {
    if cache_dir.as_os_str().is_empty() {
        return Err(ServiceError::InvalidArgs(
            "tray icon cache directory is empty".to_owned(),
        ));
    }
    let pixmap = ArgbPixmap {
        width,
        height,
        bytes: argb32,
    };
    pixmap.complete()?.cache(cache_dir)
}

impl ArgbPixmap<'_> {
    pub(super) fn complete(&self) -> Result<CompletePixmap<'_>, ServiceError> {
        let Self { width, height, .. } = *self;
        if !self.has_complete_pixels() {
            return Err(ServiceError::InvalidArgs(format!(
                "invalid SNI pixmap dimensions or length: {width}x{height} ({} bytes)",
                self.bytes.len()
            )));
        }
        let w = u32::try_from(width)
            .map_err(|_| ServiceError::InvalidArgs(format!("invalid pixmap width: {width}")))?;
        let h = u32::try_from(height)
            .map_err(|_| ServiceError::InvalidArgs(format!("invalid pixmap height: {height}")))?;
        let size = Dimensions {
            width: w,
            height: h,
        };
        let pixel_bytes = size
            .byte_len()
            .ok_or_else(|| ServiceError::InvalidArgs("pixmap byte size overflow".to_owned()))?;
        Ok(CompletePixmap {
            size,
            pixels: &self.bytes[..pixel_bytes],
        })
    }
}

pub(super) struct CompletePixmap<'a> {
    size: Dimensions,
    pixels: &'a [u8],
}

impl CompletePixmap<'_> {
    fn png(&self) -> Result<Vec<u8>, ServiceError> {
        let rgba = argb32_to_rgba8888(self.pixels);
        encode_rgba_png(self.size.width, self.size.height, &rgba)
            .ok_or_else(|| ServiceError::InvalidArgs("failed to encode pixmap as PNG".to_owned()))
    }

    fn cache(&self, cache_dir: &Path) -> Result<PathBuf, ServiceError> {
        let hash = self.fnv1a_128_pixmap_hash();
        let dest = cache_dir.join(format!("{hash}.png"));
        if is_nonempty_file(&dest) {
            return Ok(dest);
        }

        let png_bytes = self.png()?;
        write_file_atomic_private(&dest, &png_bytes)?;
        prune_tray_icon_cache(cache_dir, &dest);
        Ok(dest)
    }
}

fn cached_png(entry: std::fs::DirEntry) -> Option<(SystemTime, PathBuf)> {
    let path = entry.path();
    if path.extension().and_then(|e| e.to_str()) != Some("png") {
        return None;
    }
    let meta = entry.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    Some((meta.modified().unwrap_or(UNIX_EPOCH), path))
}
