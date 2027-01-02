// SPDX-License-Identifier: MIT

use std::fs;
use std::path::{Component, Path};

use crate::ext_manifest::verify_contained_symlink;

pub const MAX_ASSET_FILE_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_DECODED_ASSET_BYTES: u64 = 8 * 1024 * 1024;

const ALLOWED_IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "svg"];

struct AssetCheck<'a> {
    asset: &'a str,
    path: &'a str,
}

impl<'a> AssetCheck<'a> {
    fn err(&self, detail: impl std::fmt::Display) -> String {
        format!("{}: {detail}", self.path)
    }

    fn check_relative_image_path(&self) -> Result<String, String> {
        if self.asset.trim().is_empty() || self.asset.contains('\0') {
            return Err(self.err("invalid empty or NUL asset path"));
        }
        let rel = Path::new(self.asset);
        let escapes = rel.is_absolute()
            || rel.components().any(|c| {
                matches!(
                    c,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            });
        if escapes {
            return Err(self.err(format!("asset path escapes package root: '{}'", self.asset)));
        }
        let ext = rel
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .ok_or_else(|| {
                self.err(format!(
                    "asset '{}' is missing a supported image extension",
                    self.asset
                ))
            })?;
        if !ALLOWED_IMAGE_EXTS.contains(&ext.as_str()) {
            return Err(self.err(format!(
                "unsupported image format '.{ext}' (allowed: png, jpg, jpeg, webp, svg)"
            )));
        }
        Ok(ext)
    }

    fn check_metadata(&self, resolved: &Path) -> Result<(), String> {
        let meta = fs::metadata(resolved)
            .map_err(|err| self.err(format!("asset '{}' is unreadable: {err}", self.asset)))?;
        if !meta.is_file() {
            return Err(self.err(format!("asset '{}' is not a regular file", self.asset)));
        }
        if meta.len() > MAX_ASSET_FILE_BYTES {
            return Err(self.err(format!(
                "asset '{}' exceeds file size limit ({MAX_ASSET_FILE_BYTES} bytes)",
                self.asset
            )));
        }
        Ok(())
    }

    fn validate_header(&self, resolved: &Path, ext: &str) -> Result<(), String> {
        let bytes =
            fs::read(resolved).map_err(|err| self.err(format!("failed to read asset: {err}")))?;
        match ext {
            "png" => self.check_png(&bytes),
            "jpg" | "jpeg" => self.check_jpeg(&bytes),
            "webp" => self.check_webp(&bytes),
            "svg" => self.check_svg(&bytes),
            _ => Err(self.err(format!("unsupported asset extension '{ext}'"))),
        }
    }

    fn check_png(&self, bytes: &[u8]) -> Result<(), String> {
        if bytes.len() < 24 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" {
            return Err(self.err("invalid PNG header"));
        }
        let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        self.check_decoded_size(width, height)
    }

    fn check_jpeg(&self, bytes: &[u8]) -> Result<(), String> {
        if bytes.len() < 3 || &bytes[0..3] != b"\xff\xd8\xff" {
            return Err(self.err("invalid JPEG header"));
        }
        Ok(())
    }

    fn check_webp(&self, bytes: &[u8]) -> Result<(), String> {
        let valid = bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP";
        if !valid {
            return Err(self.err("invalid WebP header"));
        }
        Ok(())
    }

    fn check_svg(&self, bytes: &[u8]) -> Result<(), String> {
        let text =
            std::str::from_utf8(bytes).map_err(|_| self.err("SVG asset must be valid UTF-8"))?;
        if !text.contains("<svg") {
            return Err(self.err("invalid SVG asset"));
        }
        Ok(())
    }

    fn check_decoded_size(&self, width: u32, height: u32) -> Result<(), String> {
        if width == 0 || height == 0 {
            return Err(self.err("image dimensions must be non-zero"));
        }
        let decoded = u64::from(width)
            .checked_mul(u64::from(height))
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| self.err("image dimensions overflow decoded byte limit"))?;
        if decoded > MAX_DECODED_ASSET_BYTES {
            return Err(self.err(format!(
                "decoded image size ({decoded} bytes) exceeds limit ({MAX_DECODED_ASSET_BYTES} bytes)"
            )));
        }
        Ok(())
    }
}

pub(super) fn validate_local_asset(
    package_root: Option<&Path>,
    asset: &str,
    path: &str,
) -> Result<(), String> {
    let check = AssetCheck { asset, path };
    let ext = check.check_relative_image_path()?;
    let Some(root) = package_root.filter(|r| !r.as_os_str().is_empty()) else {
        return Ok(());
    };
    let canonical_root = fs::canonicalize(root)
        .map_err(|err| check.err(format!("unreadable package root: {err}")))?;
    let resolved = verify_contained_symlink(&canonical_root, &canonical_root.join(asset))
        .map_err(|err| check.err(err))?;
    check.check_metadata(&resolved)?;
    check.validate_header(&resolved, &ext)
}
