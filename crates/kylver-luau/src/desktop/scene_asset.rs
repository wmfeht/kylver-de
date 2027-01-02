// SPDX-License-Identifier: MIT

use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path};

use crate::ext_manifest::verify_contained_symlink;

pub const MAX_ASSET_FILE_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_DECODED_ASSET_BYTES: u64 = 8 * 1024 * 1024;

const ALLOWED_IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "svg"];
const SVG_FORBIDDEN_TOKENS: &[&str] = &["<!entity", "<script", "<foreignobject", "javascript:"];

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

    fn read_asset_bounded(&self, resolved: &Path) -> Result<Vec<u8>, String> {
        let meta = fs::metadata(resolved)
            .map_err(|err| self.err(format!("asset '{}' is unreadable: {err}", self.asset)))?;
        if !meta.is_file() {
            return Err(self.err(format!("asset '{}' is not a regular file", self.asset)));
        }
        let file =
            File::open(resolved).map_err(|err| self.err(format!("failed to open asset: {err}")))?;
        let mut bytes = Vec::new();
        file.take(MAX_ASSET_FILE_BYTES.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|err| self.err(format!("failed to read asset: {err}")))?;
        if bytes.len() as u64 > MAX_ASSET_FILE_BYTES {
            return Err(self.err(format!(
                "asset '{}' exceeds file size limit ({MAX_ASSET_FILE_BYTES} bytes)",
                self.asset
            )));
        }
        Ok(bytes)
    }

    fn validate_bytes(&self, bytes: &[u8], ext: &str) -> Result<(), String> {
        match ext {
            "png" => self.check_png(bytes),
            "jpg" | "jpeg" => self.check_jpeg(bytes),
            "webp" => self.check_webp(bytes),
            "svg" => self.check_svg(bytes),
            _ => Err(self.err(format!("unsupported asset extension '{ext}'"))),
        }
    }

    fn check_png(&self, bytes: &[u8]) -> Result<(), String> {
        let valid =
            bytes.len() >= 24 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" && &bytes[12..16] == b"IHDR";
        if !valid {
            return Err(self.err("invalid PNG header or missing IHDR chunk"));
        }
        let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        self.check_decoded_size(width, height)
    }

    fn check_jpeg(&self, bytes: &[u8]) -> Result<(), String> {
        if bytes.len() < 4 || &bytes[0..3] != b"\xff\xd8\xff" {
            return Err(self.err("invalid JPEG header"));
        }
        let (width, height) =
            parse_jpeg_dimensions(bytes).ok_or_else(|| self.err("missing JPEG SOF dimensions"))?;
        self.check_decoded_size(width, height)
    }

    fn check_webp(&self, bytes: &[u8]) -> Result<(), String> {
        let valid = bytes.len() >= 20 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP";
        if !valid {
            return Err(self.err("invalid WebP header"));
        }
        let (width, height) =
            parse_webp_dimensions(bytes).ok_or_else(|| self.err("invalid WebP dimensions"))?;
        self.check_decoded_size(width, height)
    }

    fn check_svg(&self, bytes: &[u8]) -> Result<(), String> {
        let text =
            std::str::from_utf8(bytes).map_err(|_| self.err("SVG asset must be valid UTF-8"))?;
        let lower = text.to_ascii_lowercase();
        if !lower.contains("<svg") {
            return Err(self.err("invalid SVG asset"));
        }
        if let Some(tok) = SVG_FORBIDDEN_TOKENS.iter().find(|t| lower.contains(*t)) {
            return Err(self.err(format!("SVG contains forbidden construct '{tok}'")));
        }
        if has_forbidden_svg_href(&lower) {
            return Err(self.err("SVG contains forbidden external or script href reference"));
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

fn is_jpeg_sof_marker(marker: u8) -> bool {
    matches!(
        marker,
        0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
    )
}

const FORBIDDEN_HREF_PREFIXES: &[&str] = &[
    "http:",
    "https:",
    "file:",
    "//",
    "data:text/html",
    "data:image/svg",
    "data:application/javascript",
];

struct JpegCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JpegCursor<'a> {
    fn next_marker(&mut self) -> Option<u8> {
        if self.pos + 1 >= self.bytes.len() || self.bytes[self.pos] != 0xFF {
            return None;
        }
        while self.pos < self.bytes.len() && self.bytes[self.pos] == 0xFF {
            self.pos += 1;
        }
        let marker = *self.bytes.get(self.pos)?;
        self.pos += 1;
        Some(marker)
    }

    fn read_u16(&self, offset: usize) -> Option<u16> {
        let hi = *self.bytes.get(self.pos + offset)?;
        let lo = *self.bytes.get(self.pos + offset + 1)?;
        Some(u16::from_be_bytes([hi, lo]))
    }

    fn sof_dims(&self) -> Option<(u32, u32)> {
        let h = self.read_u16(3)?;
        let w = self.read_u16(5)?;
        Some((u32::from(w), u32::from(h)))
    }
}

fn parse_jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut cursor = JpegCursor { bytes, pos: 2 };
    while let Some(marker) = cursor.next_marker() {
        if matches!(marker, 0xD9 | 0xDA) {
            return None;
        }
        if matches!(marker, 0xD0..=0xD7 | 0x01) {
            continue;
        }
        let seg_len = cursor.read_u16(0)? as usize;
        if seg_len < 2 || cursor.pos + seg_len > cursor.bytes.len() {
            return None;
        }
        if is_jpeg_sof_marker(marker) {
            return (seg_len >= 7).then(|| cursor.sof_dims()).flatten();
        }
        cursor.pos += seg_len;
    }
    None
}

fn parse_webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let chunk = &bytes[12..16];
    let payload = &bytes[20..];
    match chunk {
        b"VP8X" if payload.len() >= 10 => {
            let w = 1
                + (u32::from(payload[4])
                    | (u32::from(payload[5]) << 8)
                    | (u32::from(payload[6]) << 16));
            let h = 1
                + (u32::from(payload[7])
                    | (u32::from(payload[8]) << 8)
                    | (u32::from(payload[9]) << 16));
            Some((w, h))
        }
        b"VP8L" if payload.len() >= 5 && payload[0] == 0x2F => {
            let bits = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
            let w = 1 + (bits & 0x3FFF);
            let h = 1 + ((bits >> 14) & 0x3FFF);
            Some((w, h))
        }
        b"VP8 " if payload.len() >= 10 && payload[3..6] == [0x9D, 0x01, 0x2A] => {
            let w = u32::from(u16::from_le_bytes([payload[6], payload[7]]) & 0x3FFF);
            let h = u32::from(u16::from_le_bytes([payload[8], payload[9]]) & 0x3FFF);
            Some((w, h))
        }
        _ => None,
    }
}

fn has_forbidden_svg_href(lower_svg: &str) -> bool {
    has_bad_attr_href(lower_svg)
        || has_bad_css_url(lower_svg)
        || has_inline_event_handler(lower_svg)
}

fn has_bad_attr_href(lower_svg: &str) -> bool {
    let mut rest = lower_svg;
    while let Some(pos) = rest.find("href") {
        let after = rest[pos + 4..].trim_start();
        let Some(rhs) = after.strip_prefix('=') else {
            rest = &rest[pos + 4..];
            continue;
        };
        let val = strip_attr_quote(rhs.trim_start());
        if FORBIDDEN_HREF_PREFIXES.iter().any(|p| val.starts_with(p)) {
            return true;
        }
        rest = rhs;
    }
    false
}

fn has_bad_css_url(lower_svg: &str) -> bool {
    let mut rest = lower_svg;
    while let Some(pos) = rest.find("url(") {
        let val = strip_attr_quote(rest[pos + 4..].trim_start());
        if FORBIDDEN_HREF_PREFIXES.iter().any(|p| val.starts_with(p)) {
            return true;
        }
        rest = &rest[pos + 4..];
    }
    false
}

fn has_inline_event_handler(lower_svg: &str) -> bool {
    for tag in lower_svg.split('<').skip(1) {
        let Some(header) = tag.split('>').next() else {
            continue;
        };
        if header_has_on_attr(header) {
            return true;
        }
    }
    false
}

const SVG_EVENT_ATTRS: &[&str] = &[
    "onactivate",
    "onanimation",
    "onbegin",
    "onblur",
    "onchange",
    "onclick",
    "ondblclick",
    "onend",
    "onerror",
    "onfocus",
    "oninput",
    "onkeydown",
    "onkeypress",
    "onkeyup",
    "onload",
    "onmousedown",
    "onmousemove",
    "onmouseout",
    "onmouseover",
    "onmouseup",
    "onpointer",
    "onrepeat",
    "onsubmit",
    "ontouch",
    "ontransition",
    "onwheel",
];

fn header_has_on_attr(header: &str) -> bool {
    header.split_whitespace().skip(1).any(|part| {
        let name = part.split('=').next().unwrap_or(part);
        SVG_EVENT_ATTRS.iter().any(|ev| name.starts_with(ev))
    })
}

fn strip_attr_quote(raw: &str) -> &str {
    raw.strip_prefix(['"', '\'']).unwrap_or(raw).trim_start()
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
    let bytes = check.read_asset_bounded(&resolved)?;
    check.validate_bytes(&bytes, &ext)
}
