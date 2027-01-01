// SPDX-License-Identifier: MIT

use std::{
    fs::{self, OpenOptions},
    io::{Cursor, Read},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Component, Path, PathBuf},
};

use image::{DynamicImage, ImageFormat, ImageReader, Limits, imageops::FilterType};
use thiserror::Error;

pub const MAX_WALLPAPER_URI_BYTES: usize = 8192;
pub const MAX_WALLPAPER_PATH_BYTES: usize = 4096;
pub const MAX_WALLPAPER_FILE_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_WALLPAPER_DIM: u32 = 16_384;
pub const MAX_WALLPAPER_ALLOC_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_PREVIEW_WIDTH: u32 = 960;
pub const MAX_PREVIEW_HEIGHT: u32 = 540;

#[derive(Debug, Error)]
pub enum WallpaperValidationError {
    #[error("invalid wallpaper URI: {0}")]
    InvalidUri(String),
    #[error("invalid wallpaper file path: {0}")]
    InvalidPath(String),
    #[error("wallpaper file exceeds {limit} byte limit (got {actual} bytes)")]
    FileTooLarge { limit: u64, actual: u64 },
    #[error("unsupported or corrupt wallpaper image: {0}")]
    UnsupportedImage(String),
    #[error("wallpaper I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug)]
pub struct ValidatedWallpaper {
    pub canonical_path: PathBuf,
    pub filename: String,
    pub extension: String,
    pub validated_bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub preview_png: Option<Vec<u8>>,
}

fn decode_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_strict(raw: &str) -> Result<Vec<u8>, WallpaperValidationError> {
    let src = raw.as_bytes();
    let mut out = Vec::with_capacity(src.len());
    let mut idx = 0;
    while idx < src.len() {
        let byte = src[idx];
        if byte == b'%' {
            if idx + 2 >= src.len() {
                return Err(WallpaperValidationError::InvalidUri(
                    "truncated percent-encoding".to_owned(),
                ));
            }
            let hi = decode_hex_nibble(src[idx + 1]).ok_or_else(|| {
                WallpaperValidationError::InvalidUri("invalid percent-encoding digit".to_owned())
            })?;
            let lo = decode_hex_nibble(src[idx + 2]).ok_or_else(|| {
                WallpaperValidationError::InvalidUri("invalid percent-encoding digit".to_owned())
            })?;
            let decoded = (hi << 4) | lo;
            if decoded == 0 || decoded < 0x20 || decoded == 0x7f {
                return Err(WallpaperValidationError::InvalidUri(
                    "decoded URI contains NUL or control byte".to_owned(),
                ));
            }
            out.push(decoded);
            idx += 3;
        } else {
            if byte == 0 || byte < 0x20 || byte == 0x7f {
                return Err(WallpaperValidationError::InvalidUri(
                    "URI contains NUL or control byte".to_owned(),
                ));
            }
            out.push(byte);
            idx += 1;
        }
    }
    Ok(out)
}

pub fn parse_file_uri(uri: &str) -> Result<PathBuf, WallpaperValidationError> {
    if uri.is_empty() || uri.len() > MAX_WALLPAPER_URI_BYTES {
        return Err(WallpaperValidationError::InvalidUri(
            "URI is empty or exceeds length limit".to_owned(),
        ));
    }
    if uri.chars().any(char::is_control) {
        return Err(WallpaperValidationError::InvalidUri(
            "URI contains control characters".to_owned(),
        ));
    }
    if uri.len() < 7 || !uri[..7].eq_ignore_ascii_case("file://") {
        return Err(WallpaperValidationError::InvalidUri(
            "only file:// URIs are allowed".to_owned(),
        ));
    }
    let rest = &uri[7..];
    if rest.contains(['?', '#']) {
        return Err(WallpaperValidationError::InvalidUri(
            "file:// URI must not include query or fragment components".to_owned(),
        ));
    }
    let slash_idx = rest.find('/').ok_or_else(|| {
        WallpaperValidationError::InvalidUri("file:// URI must contain an absolute path".to_owned())
    })?;
    let authority = &rest[..slash_idx];
    if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
        return Err(WallpaperValidationError::InvalidUri(
            "non-local file:// URI authority is not allowed".to_owned(),
        ));
    }
    let raw_path = &rest[slash_idx..];
    let decoded_bytes = percent_decode_strict(raw_path)?;
    let decoded = String::from_utf8(decoded_bytes).map_err(|_| {
        WallpaperValidationError::InvalidUri("decoded path is not valid UTF-8".to_owned())
    })?;
    if decoded.len() > MAX_WALLPAPER_PATH_BYTES {
        return Err(WallpaperValidationError::InvalidPath(
            "path exceeds length limit".to_owned(),
        ));
    }
    if decoded.chars().any(char::is_control) {
        return Err(WallpaperValidationError::InvalidPath(
            "decoded path contains control characters".to_owned(),
        ));
    }
    let path = PathBuf::from(decoded);
    if !path.is_absolute() {
        return Err(WallpaperValidationError::InvalidPath(
            "path must be absolute".to_owned(),
        ));
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(WallpaperValidationError::InvalidPath(
            "path must not contain parent traversal components".to_owned(),
        ));
    }
    Ok(path)
}

#[must_use]
pub fn is_supported_wallpaper_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif"
    )
}

fn is_supported_format(format: ImageFormat) -> bool {
    matches!(
        format,
        ImageFormat::Png
            | ImageFormat::Jpeg
            | ImageFormat::WebP
            | ImageFormat::Bmp
            | ImageFormat::Gif
    )
}

fn read_regular_file_bounded(path: &Path) -> Result<(Vec<u8>, PathBuf), WallpaperValidationError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|err| {
            if err.raw_os_error() == Some(libc::ELOOP) {
                WallpaperValidationError::InvalidPath("refusing symlink wallpaper path".to_owned())
            } else {
                WallpaperValidationError::Io(err)
            }
        })?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(WallpaperValidationError::InvalidPath(
            "wallpaper path must be a regular file".to_owned(),
        ));
    }
    let len = meta.len();
    if len == 0 {
        return Err(WallpaperValidationError::UnsupportedImage(
            "wallpaper file is empty".to_owned(),
        ));
    }
    if len > MAX_WALLPAPER_FILE_BYTES {
        return Err(WallpaperValidationError::FileTooLarge {
            limit: MAX_WALLPAPER_FILE_BYTES,
            actual: len,
        });
    }
    let fd_link = format!("/proc/self/fd/{}", file.as_raw_fd());
    let canonical_path = fs::read_link(&fd_link).map_err(|err| {
        WallpaperValidationError::InvalidPath(format!("failed to resolve opened fd: {err}"))
    })?;
    if canonical_path
        .as_os_str()
        .as_encoded_bytes()
        .ends_with(b" (deleted)")
    {
        return Err(WallpaperValidationError::InvalidPath(
            "wallpaper file was unlinked during validation".to_owned(),
        ));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0).min(1024 * 1024));
    let read_limit = MAX_WALLPAPER_FILE_BYTES + 1;
    let _ = file.take(read_limit).read_to_end(&mut bytes)?;
    let actual = bytes.len() as u64;
    if actual > MAX_WALLPAPER_FILE_BYTES {
        return Err(WallpaperValidationError::FileTooLarge {
            limit: MAX_WALLPAPER_FILE_BYTES,
            actual,
        });
    }
    Ok((bytes, canonical_path))
}

fn validate_dimensions(width: u32, height: u32) -> Result<(), WallpaperValidationError> {
    if !(1..=MAX_WALLPAPER_DIM).contains(&width) || !(1..=MAX_WALLPAPER_DIM).contains(&height) {
        return Err(WallpaperValidationError::UnsupportedImage(format!(
            "image dimensions out of bounds: {width}x{height}"
        )));
    }
    let decoded_bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| {
            WallpaperValidationError::UnsupportedImage("image dimensions overflow".to_owned())
        })?;
    if decoded_bytes > MAX_WALLPAPER_ALLOC_BYTES {
        return Err(WallpaperValidationError::UnsupportedImage(format!(
            "image dimensions {width}x{height} exceed memory budget"
        )));
    }
    Ok(())
}

fn encode_preview_png(image: &DynamicImage) -> Result<Vec<u8>, WallpaperValidationError> {
    let preview = if image.width() > MAX_PREVIEW_WIDTH || image.height() > MAX_PREVIEW_HEIGHT {
        image.resize(MAX_PREVIEW_WIDTH, MAX_PREVIEW_HEIGHT, FilterType::Triangle)
    } else {
        image.clone()
    };
    let rgba = preview.into_rgba8();
    let mut out = Vec::new();
    let mut cursor = Cursor::new(&mut out);
    DynamicImage::ImageRgba8(rgba)
        .write_to(&mut cursor, ImageFormat::Png)
        .map_err(|err| {
            WallpaperValidationError::UnsupportedImage(format!(
                "failed to encode preview PNG: {err}"
            ))
        })?;
    Ok(out)
}

fn is_unsafe_filename_char(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{2069}'
                | '\u{feff}'
        )
}

fn format_extension(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
        ImageFormat::WebP => "webp",
        ImageFormat::Bmp => "bmp",
        ImageFormat::Gif => "gif",
        _ => "img",
    }
}

pub fn validate_wallpaper_file(
    path: &Path,
    build_preview: bool,
) -> Result<ValidatedWallpaper, WallpaperValidationError> {
    if !is_supported_wallpaper_extension(path) {
        return Err(WallpaperValidationError::UnsupportedImage(
            "unsupported wallpaper file extension".to_owned(),
        ));
    }
    let (bytes, canonical_path) = read_regular_file_bounded(path)?;
    let mut header_reader = ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|err| WallpaperValidationError::UnsupportedImage(err.to_string()))?;
    let Some(format) = header_reader.format() else {
        return Err(WallpaperValidationError::UnsupportedImage(
            "unrecognized image format".to_owned(),
        ));
    };
    if !is_supported_format(format) {
        return Err(WallpaperValidationError::UnsupportedImage(format!(
            "unsupported image format: {format:?}"
        )));
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_WALLPAPER_DIM);
    limits.max_image_height = Some(MAX_WALLPAPER_DIM);
    limits.max_alloc = Some(MAX_WALLPAPER_ALLOC_BYTES);
    header_reader.limits(limits.clone());
    let (width, height) = header_reader
        .into_dimensions()
        .map_err(|err| WallpaperValidationError::UnsupportedImage(err.to_string()))?;
    validate_dimensions(width, height)?;

    let mut decode_reader = ImageReader::with_format(Cursor::new(&bytes), format);
    decode_reader.limits(limits);
    let image = decode_reader
        .decode()
        .map_err(|err| WallpaperValidationError::UnsupportedImage(err.to_string()))?;
    let preview_png = if build_preview {
        Some(encode_preview_png(&image)?)
    } else {
        None
    };

    let canonical_str = canonical_path.to_str().ok_or_else(|| {
        WallpaperValidationError::InvalidPath("canonical path is not valid UTF-8".to_owned())
    })?;
    if canonical_str.len() > MAX_WALLPAPER_PATH_BYTES || canonical_str.chars().any(char::is_control)
    {
        return Err(WallpaperValidationError::InvalidPath(
            "canonical path exceeds limits or contains control characters".to_owned(),
        ));
    }
    let filename = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("wallpaper")
        .chars()
        .filter(|&ch| !is_unsafe_filename_char(ch))
        .take(256)
        .collect();

    Ok(ValidatedWallpaper {
        canonical_path,
        filename,
        extension: format_extension(format).to_owned(),
        validated_bytes: bytes,
        width,
        height,
        preview_png,
    })
}
