// SPDX-License-Identifier: MIT

//! Pure safe-Rust EDID v1.3 / v1.4 base-block and CTA-861 extension parser.
//!
//! Extracts manufacturer PNP ID, product name (`0xFC`), serial string (`0xFF`), alphanumeric ASCII
//! fallback (`0xFE`), physical panel dimensions in millimeters, EDID 1.4 digital color bit depth,
//! base-block CIE 1931 chromaticity coordinates (`25..=34`), and CTA-861 Colorimetry (`0x05`) /
//! HDR Static Metadata (`0x06`) extension data blocks from raw EDID blobs read from DRM connector
//! `"EDID"` properties or `/sys/class/drm/*/edid`.

use std::fmt;

/// Required minimum byte length of a VESA EDID base block.
pub const EDID_BASE_BLOCK_LEN: usize = 128;

/// Fixed 8-byte VESA EDID base-block header magic.
const EDID_HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];

/// Byte offsets of the four 18-byte Detailed Timing / Display Descriptor slots in the base block.
const DESCRIPTOR_OFFSETS: [usize; 4] = [54, 72, 90, 108];

/// Display descriptor tag for Display Product Name (`0xFC`).
const TAG_PRODUCT_NAME: u8 = 0xFC;
/// Display descriptor tag for Alphanumeric Data String (`0xFE`).
const TAG_ASCII_STRING: u8 = 0xFE;
/// Display descriptor tag for Display Product Serial Number (`0xFF`).
const TAG_SERIAL_NUMBER: u8 = 0xFF;

/// Extension block tag for CTA-861 / CEA-861 timing and metadata extensions.
const EXT_TAG_CTA861: u8 = 0x02;
/// CTA-861 Data Block tag code for extended tag data blocks (`7`).
const CTA_TAG_EXTENDED: u8 = 0x07;
/// CTA-861 extended tag code for the Colorimetry Data Block (`0x05`).
const CTA_EXT_TAG_COLORIMETRY: u8 = 0x05;
/// CTA-861 extended tag code for the HDR Static Metadata Data Block (`0x06`).
const CTA_EXT_TAG_HDR_STATIC_METADATA: u8 = 0x06;

/// Errors returned when validating or parsing a raw EDID base block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EdidError {
    /// Input buffer contained fewer than [`EDID_BASE_BLOCK_LEN`] bytes.
    TooShort {
        /// Actual byte length provided.
        len: usize,
    },
    /// Bytes `0..8` did not match the VESA EDID fixed header pattern.
    InvalidHeader,
    /// The 8-bit modular sum of the 128-byte base block was non-zero.
    InvalidChecksum {
        /// Wrapping sum of bytes `0..128`.
        sum: u8,
    },
    /// Base block structure version byte `18` was not EDID `1.x`.
    UnsupportedVersion {
        /// EDID major version byte (`bytes[18]`).
        major: u8,
        /// EDID minor revision byte (`bytes[19]`).
        minor: u8,
    },
}

impl fmt::Display for EdidError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort { len } => {
                write!(
                    f,
                    "EDID blob too short ({len} bytes; need at least {EDID_BASE_BLOCK_LEN})"
                )
            }
            Self::InvalidHeader => write!(f, "EDID header magic mismatch"),
            Self::InvalidChecksum { sum } => {
                write!(f, "EDID base-block checksum failed (sum = 0x{sum:02X})")
            }
            Self::UnsupportedVersion { major, minor } => {
                write!(f, "unsupported EDID structure version {major}.{minor}")
            }
        }
    }
}

impl std::error::Error for EdidError {}

/// 10-bit CIE 1931 xy chromaticity coordinates from EDID base block bytes `25..=34` (`0..=1023`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EdidCieXy10 {
    /// Horizontal CIE 1931 chromaticity coordinate scaled by `1024` (`0..=1023`).
    pub x_1024: u16,
    /// Vertical CIE 1931 chromaticity coordinate scaled by `1024` (`0..=1023`).
    pub y_1024: u16,
}

impl EdidCieXy10 {
    /// Converts fixed-point 10-bit coordinates to floating-point `(x, y)` in `[0.0, 1.0)`.
    #[must_use]
    pub fn to_f32(self) -> (f32, f32) {
        (
            f32::from(self.x_1024) / 1024.0,
            f32::from(self.y_1024) / 1024.0,
        )
    }
}

/// Display panel primaries and white point extracted from EDID base block bytes `25..=34`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EdidChromaticity {
    /// Red primary chromaticity coordinate.
    pub red: EdidCieXy10,
    /// Green primary chromaticity coordinate.
    pub green: EdidCieXy10,
    /// Blue primary chromaticity coordinate.
    pub blue: EdidCieXy10,
    /// Reference white point chromaticity coordinate.
    pub white: EdidCieXy10,
}

/// HDR static capabilities decoded from EDID 1.4 base block + CTA-861 extension blocks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EdidHdrCapabilities {
    /// Digital color bit depth (`6`, `8`, `10`, `12`, `14`, `16`), decoded ONLY when
    /// `version == 1 && minor >= 4 && (block[20] & 0x80) != 0`.
    pub color_bit_depth: Option<u8>,
    /// Base-block panel chromaticity (`block[25..=34]`); `None` when all ten bytes are zero.
    pub chromaticity: Option<EdidChromaticity>,
    /// CTA-861 Colorimetry Data Block (ext tag `0x05`): BT.2020 RGB support (`byte[2] & 0x80`).
    pub supports_bt2020_rgb: bool,
    /// CTA-861 Colorimetry Data Block (ext tag `0x05`): BT.2020 YCC support (`byte[2] & 0x40`).
    pub supports_bt2020_ycc: bool,
    /// CTA-861 Colorimetry Data Block (ext tag `0x05`): BT.2020 cYCC support (`byte[2] & 0x20`).
    pub supports_bt2020_cycc: bool,
    /// CTA-861 Colorimetry Data Block (ext tag `0x05`): DCI-P3 support (`len >= 3 && byte[3] & 0x80`).
    pub supports_dci_p3: bool,
    /// CTA-861 HDR Static Metadata Data Block (ext tag `0x06`, `byte[2] & 0x04`): ST 2084 PQ EOTF.
    pub supports_pq_st2084: bool,
    /// CTA-861 HDR Static Metadata Data Block (ext tag `0x06`, `byte[2] & 0x08`): HLG EOTF.
    pub supports_hlg: bool,
    /// CTA-861 HDR Static Metadata Data Block (ext tag `0x06`, `byte[3] & 0x01`): Static Metadata Type 1.
    pub supports_static_metadata_type1: bool,
    /// Raw non-zero CTA-861 desired content max luminance code value (`byte[4]`).
    /// Per CTA-861-G §7.5.13, `CV == 0` means "unspecified" and MUST decode to `None` (NOT 50 nits).
    pub max_luminance_cv: Option<u8>,
    /// Raw non-zero CTA-861 desired content max frame-average luminance code value (`byte[5]`).
    /// Per CTA-861-G §7.5.13, `CV == 0` means "unspecified" and MUST decode to `None` (NOT 50 nits).
    pub max_frame_avg_luminance_cv: Option<u8>,
    /// Raw non-zero CTA-861 desired content min luminance code value (`byte[6]`).
    /// Per CTA-861-G §7.5.13, `CV == 0` means "unspecified" and MUST decode to `None`.
    pub min_luminance_cv: Option<u8>,
}

impl EdidHdrCapabilities {
    /// Decodes [`Self::max_luminance_cv`] to cd/m² (nits) using `50 * 2^(CV / 32)`.
    #[must_use]
    pub fn max_luminance_nits(&self) -> Option<f32> {
        self.max_luminance_cv
            .map(|cv| 50.0 * 2.0_f32.powf(f32::from(cv) / 32.0))
    }

    /// Decodes [`Self::max_frame_avg_luminance_cv`] to cd/m² (nits) using `50 * 2^(CV / 32)`.
    #[must_use]
    pub fn max_frame_avg_luminance_nits(&self) -> Option<f32> {
        self.max_frame_avg_luminance_cv
            .map(|cv| 50.0 * 2.0_f32.powf(f32::from(cv) / 32.0))
    }

    /// Decodes [`Self::min_luminance_cv`] to cd/m² (nits) using
    /// `max_lum * (CV / 255)^2 / 100`.
    #[must_use]
    pub fn min_luminance_nits(&self) -> Option<f32> {
        let max_lum = self.max_luminance_nits()?;
        let cv = self.min_luminance_cv?;
        Some(max_lum * (f32::from(cv) / 255.0).powi(2) / 100.0)
    }

    /// True when EDID advertises SMPTE ST 2084 PQ and Static Metadata Type 1.
    /// Does NOT hard-require HDMI Colorimetry DB (`0x05`) so DP/eDP HDR panels negotiating BT.2020
    /// via DP VSC SDP / KMS `"Colorspace"` are not falsely rejected.
    #[must_use]
    pub fn is_hdr_capable(&self) -> bool {
        self.supports_pq_st2084 && self.supports_static_metadata_type1
    }
}

/// Parsed monitor identification, physical size, and HDR static metadata from an EDID v1.3/v1.4
/// base block and any valid CTA-861 extension blocks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedEdid {
    /// Three-character PNP/ISA manufacturer ID decoded from bytes `8..10` (e.g. `"DEL"`, `"SAM"`).
    pub make: String,
    /// EDID product code (`bytes[10..12]` little-endian).
    pub product_code: Option<u16>,
    /// EDID manufacture week (`bytes[16]`, excluding `0`/`0xFF` sentinel values).
    pub manufacture_week: Option<u8>,
    /// EDID manufacture year (`1990 + bytes[17]`, excluding model-year sentinel when `week == 0xFF`).
    pub manufacture_year: Option<u16>,
    /// Deterministic 64-bit FNV-1a hash of the raw EDID bytes.
    pub edid_hash: Option<u64>,
    /// Monitor product name from descriptor `0xFC` (or fallback ASCII descriptor `0xFE`).
    pub model: String,
    /// Monitor serial string from descriptor `0xFF` (or non-zero numeric serial bytes `12..16`).
    pub serial: String,
    /// Human-readable display description combining [`Self::make`] and [`Self::model`].
    pub description: String,
    /// Physical panel dimensions `(width_mm, height_mm)`, preferring Detailed Timing Descriptor
    /// millimeter values over the base-block centimeter (`* 10`) fallback.
    pub physical_mm: (u32, u32),
    /// HDR static capabilities decoded from the base block and CTA-861 extension blocks.
    pub hdr_caps: EdidHdrCapabilities,
}

impl ParsedEdid {
    /// Formats a human-readable output description annotated with `connector` (e.g.
    /// `"DEL U2723QE (DP-1)"`), falling back to `connector` when both make and model are empty.
    #[must_use]
    pub fn description_with_connector(&self, connector: &str) -> String {
        if self.description.is_empty() {
            connector.to_owned()
        } else if connector.trim().is_empty() {
            self.description.clone()
        } else {
            format!("{} ({connector})", self.description)
        }
    }
}

/// Parses a VESA EDID v1.3/v1.4 base block plus any valid CTA-861 Colorimetry / HDR Static
/// Metadata extension blocks.
///
/// Bad extension checksums, DisplayID (`0x70`), Block Map (`0xF0`), and truncated extension blocks
/// are skipped cleanly without failing base-block parsing.
///
/// # Errors
/// Returns [`EdidError`] if `bytes` is shorter than 128 bytes, lacks the EDID magic header,
/// fails the 8-bit wrapping checksum, or reports a non-`1.x` structure version.
pub fn parse_edid(bytes: &[u8]) -> Result<ParsedEdid, EdidError> {
    let block = validated_base_block(bytes)?;
    let make = decode_pnp_manufacturer(block[8], block[9]);
    let fallback_mm = base_size_mm(block);
    let Descriptors {
        dtd_mm,
        product_name,
        serial_str,
        ascii_str,
    } = Descriptors::read(block);

    let model = if !product_name.is_empty() {
        product_name
    } else {
        ascii_str
    };
    let serial = if serial_str.is_empty() {
        numeric_serial_text(block)
    } else {
        serial_str
    };
    let description = match (make.is_empty(), model.is_empty()) {
        (false, false) => format!("{make} {model}"),
        (true, false) => model.clone(),
        (false, true) => make.clone(),
        (true, true) => String::new(),
    };
    let hdr_caps = parse_hdr_capabilities(bytes, block);
    let product_code = Some(u16::from_le_bytes([block[10], block[11]])).filter(|&p| p != 0);
    let raw_week = block[16];
    let manufacture_week = (raw_week != 0 && raw_week != 0xFF).then_some(raw_week);
    let manufacture_year = (raw_week != 0xFF && block[17] > 0)
        .then_some(1990_u16.saturating_add(u16::from(block[17])));
    let edid_hash = Some(fnv1a_64(bytes));

    Ok(ParsedEdid {
        make,
        product_code,
        manufacture_week,
        manufacture_year,
        edid_hash,
        model,
        serial,
        description,
        physical_mm: dtd_mm.unwrap_or(fallback_mm),
        hdr_caps,
    })
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3_u64);
    }
    hash
}

fn block_checksum_sum(block: &[u8]) -> u8 {
    block.iter().fold(0_u8, |acc, &b| acc.wrapping_add(b))
}

fn validated_base_block(bytes: &[u8]) -> Result<&[u8], EdidError> {
    if bytes.len() < EDID_BASE_BLOCK_LEN {
        return Err(EdidError::TooShort { len: bytes.len() });
    }
    let block = &bytes[..EDID_BASE_BLOCK_LEN];

    if block[..8] != EDID_HEADER {
        return Err(EdidError::InvalidHeader);
    }

    let sum = block_checksum_sum(block);
    if sum != 0 {
        return Err(EdidError::InvalidChecksum { sum });
    }

    let major = block[18];
    let minor = block[19];
    if major != 1 {
        return Err(EdidError::UnsupportedVersion { major, minor });
    }

    Ok(block)
}

fn decode_color_bit_depth(block: &[u8]) -> Option<u8> {
    // EDID 1.4 byte 20: bit 7 selects digital interface; bits 6..=4 encode primary bit depth.
    if block[18] != 1 || block[19] < 4 || (block[20] & 0x80) == 0 {
        return None;
    }
    match (block[20] >> 4) & 0x07 {
        0b001 => Some(6),
        0b010 => Some(8),
        0b011 => Some(10),
        0b100 => Some(12),
        0b101 => Some(14),
        0b110 => Some(16),
        _ => None,
    }
}

fn decode_chromaticity(block: &[u8]) -> Option<EdidChromaticity> {
    let raw = &block[25..=34];
    if raw.iter().all(|&b| b == 0) {
        return None;
    }
    let rg_lo = raw[0];
    let bw_lo = raw[1];
    let pair = |hi_x: u8, hi_y: u8, lo_bits: u8, shift_x: u8| EdidCieXy10 {
        x_1024: (u16::from(hi_x) << 2) | u16::from((lo_bits >> shift_x) & 0x03),
        y_1024: (u16::from(hi_y) << 2) | u16::from((lo_bits >> (shift_x - 2)) & 0x03),
    };
    Some(EdidChromaticity {
        red: pair(raw[2], raw[3], rg_lo, 6),
        green: pair(raw[4], raw[5], rg_lo, 2),
        blue: pair(raw[6], raw[7], bw_lo, 6),
        white: pair(raw[8], raw[9], bw_lo, 2),
    })
}

fn parse_hdr_capabilities(bytes: &[u8], base: &[u8]) -> EdidHdrCapabilities {
    let mut caps = EdidHdrCapabilities {
        color_bit_depth: decode_color_bit_depth(base),
        chromaticity: decode_chromaticity(base),
        ..EdidHdrCapabilities::default()
    };
    let ext_count = usize::from(base[126]);
    for ext_idx in 1..=ext_count {
        let Some(ext) = ext_idx.checked_mul(EDID_BASE_BLOCK_LEN).and_then(|offset| {
            let end = offset.checked_add(EDID_BASE_BLOCK_LEN)?;
            bytes.get(offset..end)
        }) else {
            break;
        };
        parse_cta861_extension(ext, &mut caps);
    }
    caps
}

fn parse_cta861_extension(ext: &[u8], caps: &mut EdidHdrCapabilities) {
    if ext.len() != EDID_BASE_BLOCK_LEN || block_checksum_sum(ext) != 0 {
        return;
    }
    if ext[0] != EXT_TAG_CTA861 || ext[1] < 3 {
        return;
    }
    let dtd_offset = usize::from(ext[2]);
    if !(4..=127).contains(&dtd_offset) {
        return;
    }
    let mut pos = 4_usize;
    while pos < dtd_offset {
        let header = ext[pos];
        let tag = header >> 5;
        let len = usize::from(header & 0x1F);
        let next = pos + 1 + len;
        if next > dtd_offset {
            break;
        }
        if tag == CTA_TAG_EXTENDED && len >= 1 {
            parse_cta_extended_data_block(&ext[pos..next], caps);
        }
        pos = next;
    }
}

fn parse_cta_extended_data_block(db: &[u8], caps: &mut EdidHdrCapabilities) {
    match db[1] {
        CTA_EXT_TAG_COLORIMETRY => parse_colorimetry_db(db, caps),
        CTA_EXT_TAG_HDR_STATIC_METADATA => parse_hdr_static_metadata_db(db, caps),
        _ => {}
    }
}

fn parse_colorimetry_db(db: &[u8], caps: &mut EdidHdrCapabilities) {
    if let Some(&flags) = db.get(2) {
        caps.supports_bt2020_rgb |= (flags & 0x80) != 0;
        caps.supports_bt2020_ycc |= (flags & 0x40) != 0;
        caps.supports_bt2020_cycc |= (flags & 0x20) != 0;
    }
    if let Some(&ext_flags) = db.get(3) {
        caps.supports_dci_p3 |= (ext_flags & 0x80) != 0;
    }
}

fn parse_hdr_static_metadata_db(db: &[u8], caps: &mut EdidHdrCapabilities) {
    if let Some(&eotfs) = db.get(2) {
        caps.supports_pq_st2084 |= (eotfs & 0x04) != 0;
        caps.supports_hlg |= (eotfs & 0x08) != 0;
    }
    if let Some(&sm) = db.get(3) {
        caps.supports_static_metadata_type1 |= (sm & 0x01) != 0;
    }
    let nonzero = |b: u8| (b != 0).then_some(b);
    if let Some(cv) = db.get(4).copied().and_then(nonzero) {
        caps.max_luminance_cv = caps.max_luminance_cv.or(Some(cv));
    }
    if let Some(cv) = db.get(5).copied().and_then(nonzero) {
        caps.max_frame_avg_luminance_cv = caps.max_frame_avg_luminance_cv.or(Some(cv));
    }
    if let Some(cv) = db.get(6).copied().and_then(nonzero) {
        caps.min_luminance_cv = caps.min_luminance_cv.or(Some(cv));
    }
}

fn base_size_mm(block: &[u8]) -> (u32, u32) {
    // EDID 1.4 uses `0` in either byte 21 or 22 to signal aspect-ratio encoding instead of cm.
    let cm_w = block[21];
    let cm_h = block[22];
    if cm_w > 0 && cm_h > 0 {
        (u32::from(cm_w) * 10, u32::from(cm_h) * 10)
    } else {
        (0, 0)
    }
}

fn numeric_serial_text(block: &[u8]) -> String {
    let numeric_serial = u32::from_le_bytes([block[12], block[13], block[14], block[15]]);
    if numeric_serial != 0 {
        numeric_serial.to_string()
    } else {
        String::new()
    }
}

#[derive(Default)]
struct Descriptors {
    dtd_mm: Option<(u32, u32)>,
    product_name: String,
    serial_str: String,
    ascii_str: String,
}

impl Descriptors {
    fn read(block: &[u8]) -> Self {
        let mut fields = Self::default();
        for offset in DESCRIPTOR_OFFSETS {
            let desc = &block[offset..offset + 18];
            if desc[0] != 0 || desc[1] != 0 {
                fields.dtd_mm = fields.dtd_mm.or_else(|| timing_size_mm(desc));
            } else if desc[2] == 0 {
                fields.read_text(desc);
            }
        }
        fields
    }

    fn read_text(&mut self, desc: &[u8]) {
        let field = match desc[3] {
            TAG_PRODUCT_NAME => &mut self.product_name,
            TAG_SERIAL_NUMBER => &mut self.serial_str,
            TAG_ASCII_STRING => &mut self.ascii_str,
            _ => return,
        };
        if field.is_empty() {
            *field = decode_descriptor_text(&desc[5..18]);
        }
    }
}

fn timing_size_mm(desc: &[u8]) -> Option<(u32, u32)> {
    // Detailed Timing Descriptor: bytes 12..15 encode exact millimeter size.
    let h_mm = u32::from(desc[12]) | (u32::from(desc[14] & 0xF0) << 4);
    let v_mm = u32::from(desc[13]) | (u32::from(desc[14] & 0x0F) << 8);
    (h_mm > 0 && v_mm > 0).then_some((h_mm, v_mm))
}

fn decode_pnp_manufacturer(hi: u8, lo: u8) -> String {
    let raw = u16::from_be_bytes([hi, lo]);
    let letters = [
        ((raw >> 10) & 0x1F) as u8,
        ((raw >> 5) & 0x1F) as u8,
        (raw & 0x1F) as u8,
    ];
    let mut out = String::with_capacity(3);
    for code in letters {
        if !(1..=26).contains(&code) {
            return String::new();
        }
        out.push(char::from(b'A' + (code - 1)));
    }
    out
}

fn decode_descriptor_text(raw: &[u8]) -> String {
    let end = raw
        .iter()
        .position(|&b| b == 0x0A || b == 0x00)
        .unwrap_or(raw.len());
    let mut s = String::with_capacity(end);
    for &b in &raw[..end] {
        if (0x20..=0x7E).contains(&b) {
            s.push(char::from(b));
        }
    }
    s.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_pnp(chars: [u8; 3]) -> [u8; 2] {
        let a = u16::from(chars[0] - b'A' + 1);
        let b = u16::from(chars[1] - b'A' + 1);
        let c = u16::from(chars[2] - b'A' + 1);
        ((a << 10) | (b << 5) | c).to_be_bytes()
    }

    fn write_text_descriptor(block: &mut [u8], offset: usize, tag: u8, text: &str) {
        block[offset..offset + 5].copy_from_slice(&[0x00, 0x00, 0x00, tag, 0x00]);
        let bytes = text.as_bytes();
        let copy_len = bytes.len().min(13);
        block[offset + 5..offset + 5 + copy_len].copy_from_slice(&bytes[..copy_len]);
        if copy_len < 13 {
            block[offset + 5 + copy_len] = 0x0A;
            for b in &mut block[offset + 5 + copy_len + 1..offset + 18] {
                *b = 0x20;
            }
        }
    }

    fn write_dtd_mm(block: &mut [u8], offset: usize, h_mm: u32, v_mm: u32) {
        // Non-zero pixel clock marks this 18-byte slot as a Detailed Timing Descriptor.
        block[offset] = 0x36;
        block[offset + 1] = 0x6C;
        block[offset + 12] = (h_mm & 0xFF) as u8;
        block[offset + 13] = (v_mm & 0xFF) as u8;
        block[offset + 14] = (((h_mm >> 8) & 0x0F) << 4 | ((v_mm >> 8) & 0x0F)) as u8;
    }

    fn finalize_checksum(block: &mut [u8; 128]) {
        block[127] = 0;
        let sum = block[..127]
            .iter()
            .fold(0_u8, |acc, &b| acc.wrapping_add(b));
        block[127] = 0_u8.wrapping_sub(sum);
    }

    fn build_base_edid(
        pnp: [u8; 3],
        (cm_w, cm_h): (u8, u8),
        numeric_serial: u32,
        minor: u8,
    ) -> [u8; 128] {
        let mut block = [0_u8; 128];
        block[..8].copy_from_slice(&EDID_HEADER);
        block[8..10].copy_from_slice(&encode_pnp(pnp));
        block[12..16].copy_from_slice(&numeric_serial.to_le_bytes());
        block[18] = 1;
        block[19] = minor;
        block[21] = cm_w;
        block[22] = cm_h;
        block
    }

    #[test]
    fn parses_valid_edid_v14_with_dtd_mm_model_and_serial() {
        let mut block = build_base_edid(*b"DEL", (60, 34), 0, 4);
        write_dtd_mm(&mut block, 54, 597, 336);
        write_text_descriptor(&mut block, 72, TAG_PRODUCT_NAME, "U2723QE");
        write_text_descriptor(&mut block, 90, TAG_SERIAL_NUMBER, "CN0X92K4");
        finalize_checksum(&mut block);

        let parsed = parse_edid(&block).expect("valid EDID must parse");
        assert_eq!(parsed.make, "DEL");
        assert_eq!(parsed.model, "U2723QE");
        assert_eq!(parsed.serial, "CN0X92K4");
        assert_eq!(parsed.description, "DEL U2723QE");
        assert_eq!(parsed.physical_mm, (597, 336));
        assert_eq!(
            parsed.description_with_connector("DP-1"),
            "DEL U2723QE (DP-1)"
        );
    }

    #[test]
    fn falls_back_to_base_block_cm_to_mm_and_ascii_descriptor() {
        let mut block = build_base_edid(*b"SAM", (53, 30), 0, 3);
        write_text_descriptor(&mut block, 54, TAG_ASCII_STRING, "Odyssey G7");
        finalize_checksum(&mut block);

        let parsed = parse_edid(&block).expect("valid EDID v1.3 must parse");
        assert_eq!(parsed.make, "SAM");
        assert_eq!(parsed.model, "Odyssey G7");
        assert_eq!(parsed.serial, "");
        assert_eq!(parsed.description, "SAM Odyssey G7");
        assert_eq!(parsed.physical_mm, (530, 300));
    }

    #[test]
    fn handles_missing_serial_and_edid_v14_aspect_ratio_zero_size() {
        let mut block = build_base_edid(*b"LEN", (0, 79), 0, 4);
        write_text_descriptor(&mut block, 54, TAG_PRODUCT_NAME, "ThinkVision");
        finalize_checksum(&mut block);

        let parsed = parse_edid(&block).expect("valid EDID without serial must parse");
        assert_eq!(parsed.make, "LEN");
        assert_eq!(parsed.model, "ThinkVision");
        assert!(parsed.serial.is_empty());
        assert_eq!(parsed.physical_mm, (0, 0));
    }

    #[test]
    fn falls_back_to_numeric_serial_when_ff_descriptor_is_absent() {
        let mut block = build_base_edid(*b"GSM", (60, 34), 42_1234, 4);
        write_text_descriptor(&mut block, 54, TAG_PRODUCT_NAME, "LG UltraGear");
        finalize_checksum(&mut block);

        let parsed = parse_edid(&block).expect("valid EDID with numeric serial must parse");
        assert_eq!(parsed.serial, "421234");
    }

    #[test]
    fn rejects_truncated_bad_header_bad_checksum_and_bad_version() {
        assert_eq!(
            parse_edid(&[0_u8; 64]),
            Err(EdidError::TooShort { len: 64 })
        );

        let mut bad_header = build_base_edid(*b"DEL", (60, 34), 0, 4);
        bad_header[0] = 0xAA;
        finalize_checksum(&mut bad_header);
        assert_eq!(parse_edid(&bad_header), Err(EdidError::InvalidHeader));

        let mut bad_checksum = build_base_edid(*b"DEL", (60, 34), 0, 4);
        finalize_checksum(&mut bad_checksum);
        bad_checksum[127] = bad_checksum[127].wrapping_add(1);
        assert_eq!(
            parse_edid(&bad_checksum),
            Err(EdidError::InvalidChecksum { sum: 1 })
        );

        let mut bad_version = build_base_edid(*b"DEL", (60, 34), 0, 4);
        bad_version[18] = 2;
        bad_version[19] = 0;
        finalize_checksum(&mut bad_version);
        assert_eq!(
            parse_edid(&bad_version),
            Err(EdidError::UnsupportedVersion { major: 2, minor: 0 })
        );
    }

    #[test]
    fn ignores_trailing_cea_extension_blocks() {
        let mut base = build_base_edid(*b"AUS", (60, 34), 0, 4);
        write_text_descriptor(&mut base, 54, TAG_PRODUCT_NAME, "PG279QM");
        finalize_checksum(&mut base);

        let mut extended = Vec::with_capacity(256);
        extended.extend_from_slice(&base);
        extended.extend_from_slice(&[0x02; 128]);

        let parsed = parse_edid(&extended).expect("256-byte EDID with extension must parse");
        assert_eq!(parsed.make, "AUS");
        assert_eq!(parsed.model, "PG279QM");
        assert_eq!(parsed.hdr_caps, EdidHdrCapabilities::default());
    }

    fn write_chromaticity(
        block: &mut [u8; 128],
        r: (u16, u16),
        g: (u16, u16),
        b: (u16, u16),
        w: (u16, u16),
    ) {
        block[25] =
            (((r.0 & 0x03) << 6) | ((r.1 & 0x03) << 4) | ((g.0 & 0x03) << 2) | (g.1 & 0x03)) as u8;
        block[26] =
            (((b.0 & 0x03) << 6) | ((b.1 & 0x03) << 4) | ((w.0 & 0x03) << 2) | (w.1 & 0x03)) as u8;
        block[27] = (r.0 >> 2) as u8;
        block[28] = (r.1 >> 2) as u8;
        block[29] = (g.0 >> 2) as u8;
        block[30] = (g.1 >> 2) as u8;
        block[31] = (b.0 >> 2) as u8;
        block[32] = (b.1 >> 2) as u8;
        block[33] = (w.0 >> 2) as u8;
        block[34] = (w.1 >> 2) as u8;
    }

    fn cta_ext_block(revision: u8, dtd_offset: u8, data_blocks: &[u8]) -> [u8; 128] {
        let mut ext = [0_u8; 128];
        ext[0] = EXT_TAG_CTA861;
        ext[1] = revision;
        ext[2] = dtd_offset;
        ext[4..4 + data_blocks.len()].copy_from_slice(data_blocks);
        finalize_checksum(&mut ext);
        ext
    }

    fn colorimetry_db(byte2: u8, byte3: Option<u8>) -> Vec<u8> {
        let mut db = match byte3 {
            Some(b3) => vec![0, CTA_EXT_TAG_COLORIMETRY, byte2, b3],
            None => vec![0, CTA_EXT_TAG_COLORIMETRY, byte2],
        };
        db[0] = (CTA_TAG_EXTENDED << 5) | ((db.len() - 1) as u8);
        db
    }

    fn hdr_static_metadata_db(payload: &[u8]) -> Vec<u8> {
        let mut db = Vec::with_capacity(2 + payload.len());
        db.push((CTA_TAG_EXTENDED << 5) | ((payload.len() + 1) as u8));
        db.push(CTA_EXT_TAG_HDR_STATIC_METADATA);
        db.extend_from_slice(payload);
        db
    }

    fn assemble_edid(mut base: [u8; 128], exts: &[[u8; 128]]) -> Vec<u8> {
        base[126] = exts.len() as u8;
        finalize_checksum(&mut base);
        let mut out = Vec::with_capacity(128 * (1 + exts.len()));
        out.extend_from_slice(&base);
        for ext in exts {
            out.extend_from_slice(ext);
        }
        out
    }

    fn assert_approx(actual: f32, expected: f32, tol: f32) {
        assert!(
            (actual - expected).abs() <= tol,
            "expected {expected} ± {tol}, got {actual}"
        );
    }

    #[test]
    fn parses_oled_1000_nit_cta861_with_bt2020_and_dcip3() {
        let mut base = build_base_edid(*b"GSM", (122, 68), 0, 4);
        base[20] = 0x80 | (0b011 << 4); // digital, 10-bit
        // BT.2020 primaries + D65 white point (10-bit fixed-point).
        write_chromaticity(&mut base, (725, 299), (174, 816), (134, 47), (320, 337));
        write_text_descriptor(&mut base, 54, TAG_PRODUCT_NAME, "OLED C3");

        let mut dbs = colorimetry_db(0xE0, Some(0x80)); // BT.2020 RGB/YCC/cYCC + DCI-P3
        dbs.extend(hdr_static_metadata_db(&[0x0C, 0x01, 138, 72, 0])); // PQ+HLG, Type 1, CV_min=0
        let ext = cta_ext_block(3, (4 + dbs.len()) as u8, &dbs);
        let parsed = parse_edid(&assemble_edid(base, &[ext])).expect("OLED EDID must parse");
        let caps = &parsed.hdr_caps;

        assert_eq!(caps.color_bit_depth, Some(10));
        assert!(caps.supports_bt2020_rgb && caps.supports_bt2020_ycc && caps.supports_bt2020_cycc);
        assert!(caps.supports_dci_p3);
        assert!(
            caps.supports_pq_st2084 && caps.supports_hlg && caps.supports_static_metadata_type1
        );
        assert!(caps.is_hdr_capable());
        assert_eq!(caps.max_luminance_cv, Some(138));
        assert_eq!(caps.max_frame_avg_luminance_cv, Some(72));
        assert_eq!(caps.min_luminance_cv, None);
        assert_eq!(caps.min_luminance_nits(), None);
        assert_approx(caps.max_luminance_nits().expect("max nits"), 993.49, 0.2);
        assert_approx(
            caps.max_frame_avg_luminance_nits().expect("fall nits"),
            237.84,
            0.2,
        );
        let chrom = caps.chromaticity.expect("chromaticity present");
        assert_eq!(
            chrom.red,
            EdidCieXy10 {
                x_1024: 725,
                y_1024: 299
            }
        );
        assert_eq!(
            chrom.green,
            EdidCieXy10 {
                x_1024: 174,
                y_1024: 816
            }
        );
        assert_eq!(
            chrom.blue,
            EdidCieXy10 {
                x_1024: 134,
                y_1024: 47
            }
        );
        assert_eq!(
            chrom.white,
            EdidCieXy10 {
                x_1024: 320,
                y_1024: 337
            }
        );
    }

    #[test]
    fn parses_displayhdr_400_lcd_exact_luminances() {
        let mut base = build_base_edid(*b"DEL", (60, 34), 0, 4);
        base[20] = 0x80 | (0b010 << 4); // digital, 8-bit
        let mut dbs = colorimetry_db(0x80, None); // BT.2020 RGB only (len == 2)
        // CV_max=96 -> 400.0 nits exact; CV_fall=64 -> 200.0 nits exact; CV_min=255 -> 4.0 nits exact.
        dbs.extend(hdr_static_metadata_db(&[0x04, 0x01, 96, 64, 255]));
        let ext = cta_ext_block(3, (4 + dbs.len()) as u8, &dbs);
        let caps = parse_edid(&assemble_edid(base, &[ext]))
            .expect("DisplayHDR 400 EDID must parse")
            .hdr_caps;

        assert_eq!(caps.color_bit_depth, Some(8));
        assert!(caps.supports_bt2020_rgb && !caps.supports_bt2020_ycc && !caps.supports_dci_p3);
        assert!(
            caps.supports_pq_st2084 && !caps.supports_hlg && caps.supports_static_metadata_type1
        );
        assert!(caps.is_hdr_capable());
        assert_approx(caps.max_luminance_nits().expect("max nits"), 400.0, 1e-4);
        assert_approx(
            caps.max_frame_avg_luminance_nits().expect("fall nits"),
            200.0,
            1e-4,
        );
        assert_approx(caps.min_luminance_nits().expect("min nits"), 4.0, 1e-4);
    }

    #[test]
    fn accepts_dp_edp_hdr_without_colorimetry_db_and_rejects_incomplete_hdr_flags() {
        let base = build_base_edid(*b"BOE", (34, 19), 0, 4);
        let dbs = hdr_static_metadata_db(&[0x04, 0x01, 96]); // PQ + Type 1, no 0x05 block
        let ext = cta_ext_block(3, (4 + dbs.len()) as u8, &dbs);
        let caps = parse_edid(&assemble_edid(base, &[ext]))
            .expect("DP/eDP HDR EDID must parse")
            .hdr_caps;
        assert!(!caps.supports_bt2020_rgb);
        assert!(caps.is_hdr_capable());
        assert_eq!(caps.max_frame_avg_luminance_cv, None);
        assert_eq!(caps.min_luminance_cv, None);

        // Missing Type 1 -> not HDR capable.
        let no_sm = hdr_static_metadata_db(&[0x04, 0x00, 96]);
        let ext_no_sm = cta_ext_block(3, (4 + no_sm.len()) as u8, &no_sm);
        assert!(
            !parse_edid(&assemble_edid(base, &[ext_no_sm]))
                .expect("missing Type 1 EDID must parse")
                .hdr_caps
                .is_hdr_capable()
        );

        // HLG without PQ -> not HDR capable.
        let hlg_only = hdr_static_metadata_db(&[0x08, 0x01, 96]);
        let ext_hlg = cta_ext_block(3, (4 + hlg_only.len()) as u8, &hlg_only);
        assert!(
            !parse_edid(&assemble_edid(base, &[ext_hlg]))
                .expect("HLG-only EDID must parse")
                .hdr_caps
                .is_hdr_capable()
        );
    }

    #[test]
    fn skips_displayid_block_map_and_bad_checksum_without_failing_base_parse() {
        let base = build_base_edid(*b"SAM", (60, 34), 0, 4);
        let mut display_id = [0_u8; 128];
        display_id[0] = 0x70;
        display_id[1] = 0x20;
        finalize_checksum(&mut display_id);

        let mut block_map = [0_u8; 128];
        block_map[0] = 0xF0;
        finalize_checksum(&mut block_map);

        let dbs = hdr_static_metadata_db(&[0x04, 0x01, 128]);
        let mut corrupt_cta = cta_ext_block(3, (4 + dbs.len()) as u8, &dbs);
        corrupt_cta[127] = corrupt_cta[127].wrapping_add(1);

        let parsed = parse_edid(&assemble_edid(base, &[display_id, block_map, corrupt_cta]))
            .expect("DisplayID / Block Map / corrupt CTA must be skipped cleanly");
        assert_eq!(parsed.make, "SAM");
        assert_eq!(parsed.hdr_caps, EdidHdrCapabilities::default());

        // Valid CTA block AFTER a DisplayID 0x70 block is still decoded.
        let valid_cta = cta_ext_block(3, (4 + dbs.len()) as u8, &dbs);
        let caps = parse_edid(&assemble_edid(base, &[display_id, valid_cta]))
            .expect("valid CTA after DisplayID must parse")
            .hdr_caps;
        assert!(caps.is_hdr_capable());
        assert_approx(caps.max_luminance_nits().expect("max nits"), 800.0, 1e-4);
    }

    #[test]
    fn decodes_zero_cv_as_none_and_guards_bad_dtd_offsets_and_truncation() {
        let base = build_base_edid(*b"AUS", (60, 34), 0, 4);
        let zero_cv = hdr_static_metadata_db(&[0x04, 0x01, 0, 0, 0]);
        let ext_zero = cta_ext_block(3, (4 + zero_cv.len()) as u8, &zero_cv);
        let caps = parse_edid(&assemble_edid(base, &[ext_zero]))
            .expect("zero CV EDID must parse")
            .hdr_caps;
        assert_eq!(caps.max_luminance_cv, None);
        assert_eq!(caps.max_frame_avg_luminance_cv, None);
        assert_eq!(caps.min_luminance_cv, None);
        assert_eq!(caps.max_luminance_nits(), None);
        assert_eq!(caps.max_frame_avg_luminance_nits(), None);
        assert_eq!(caps.min_luminance_nits(), None);

        // `min_luminance_cv` without `max_luminance_cv` cannot compute nits.
        let min_only = hdr_static_metadata_db(&[0x04, 0x01, 0, 0, 42]);
        let ext_min_only = cta_ext_block(3, (4 + min_only.len()) as u8, &min_only);
        let min_caps = parse_edid(&assemble_edid(base, &[ext_min_only]))
            .expect("min-only CV EDID must parse")
            .hdr_caps;
        assert_eq!(min_caps.min_luminance_cv, Some(42));
        assert_eq!(min_caps.min_luminance_nits(), None);

        // Invalid `dtd_offset < 4` and `dtd_offset == 128` (checksum byte) must be skipped.
        let valid_db = hdr_static_metadata_db(&[0x04, 0x01, 96]);
        for bad_offset in [0_u8, 3, 4, 128] {
            let ext_bad = cta_ext_block(3, bad_offset, &valid_db);
            let parsed = parse_edid(&assemble_edid(base, &[ext_bad])).expect("bad dtd ignored");
            assert!(!parsed.hdr_caps.is_hdr_capable());
        }

        // Valid `dtd_offset == 127` ending right before checksum byte 127 must be parsed.
        let mut padded_dbs = vec![0_u8; 123 - valid_db.len()];
        padded_dbs.extend_from_slice(&valid_db);
        let ext_127 = cta_ext_block(3, 127, &padded_dbs);
        let caps_127 = parse_edid(&assemble_edid(base, &[ext_127]))
            .expect("dtd_offset 127 must parse")
            .hdr_caps;
        assert!(caps_127.is_hdr_capable());
        assert_eq!(caps_127.max_luminance_cv, Some(96));

        // Short 0x06 blocks (`len == 2`, `len == 3`, `len == 5`) leave absent fields as `None`.
        let len2_db = hdr_static_metadata_db(&[0x04]);
        let len2_caps = parse_edid(&assemble_edid(
            base,
            &[cta_ext_block(3, (4 + len2_db.len()) as u8, &len2_db)],
        ))
        .expect("len 2 HDR DB must parse")
        .hdr_caps;
        assert!(len2_caps.supports_pq_st2084 && !len2_caps.supports_static_metadata_type1);
        assert_eq!(len2_caps.max_luminance_cv, None);

        let len5_db = hdr_static_metadata_db(&[0x04, 0x01, 96, 64]);
        let len5_caps = parse_edid(&assemble_edid(
            base,
            &[cta_ext_block(3, (4 + len5_db.len()) as u8, &len5_db)],
        ))
        .expect("len 5 HDR DB must parse")
        .hdr_caps;
        assert_eq!(len5_caps.max_luminance_cv, Some(96));
        assert_eq!(len5_caps.max_frame_avg_luminance_cv, Some(64));
        assert_eq!(len5_caps.min_luminance_cv, None);

        // Valid colorimetry DB followed by a truncated HDR DB length extending past `dtd_offset`.
        let mut mixed = colorimetry_db(0x80, None);
        let truncated_pos = mixed.len();
        mixed.push((CTA_TAG_EXTENDED << 5) | 6); // claims 6 payload bytes
        mixed.push(CTA_EXT_TAG_HDR_STATIC_METADATA);
        mixed.push(0x04);
        let ext_trunc = cta_ext_block(3, (4 + truncated_pos + 3) as u8, &mixed);
        let trunc_caps = parse_edid(&assemble_edid(base, &[ext_trunc]))
            .expect("truncated data block must break cleanly")
            .hdr_caps;
        assert!(trunc_caps.supports_bt2020_rgb);
        assert!(!trunc_caps.supports_pq_st2084);
        assert!(!trunc_caps.is_hdr_capable());
    }

    #[test]
    fn decodes_edid14_bit_depth_and_rec709_chromaticity_strictly() {
        // EDID 1.3 must never decode byte 20 as EDID 1.4 color bit depth.
        let mut v13 = build_base_edid(*b"LEN", (53, 30), 0, 3);
        v13[20] = 0x80 | (0b011 << 4);
        finalize_checksum(&mut v13);
        assert_eq!(
            parse_edid(&v13)
                .expect("v1.3 parses")
                .hdr_caps
                .color_bit_depth,
            None
        );

        // Analog EDID 1.4 (bit 7 == 0) must return None.
        let mut analog = build_base_edid(*b"LEN", (53, 30), 0, 4);
        analog[20] = 0b011 << 4;
        finalize_checksum(&mut analog);
        assert_eq!(
            parse_edid(&analog)
                .expect("analog parses")
                .hdr_caps
                .color_bit_depth,
            None
        );

        for (code, expected) in [
            (0b000, None),
            (0b001, Some(6)),
            (0b010, Some(8)),
            (0b011, Some(10)),
            (0b100, Some(12)),
            (0b101, Some(14)),
            (0b110, Some(16)),
            (0b111, None),
        ] {
            let mut v14 = build_base_edid(*b"LEN", (53, 30), 0, 4);
            v14[20] = 0x80 | (code << 4);
            finalize_checksum(&mut v14);
            assert_eq!(
                parse_edid(&v14)
                    .expect("v1.4 parses")
                    .hdr_caps
                    .color_bit_depth,
                expected
            );
        }

        // Rec.709 / sRGB primaries + D65 white point exercise every low-bit nibble in bytes 25..=26.
        let mut rec709 = build_base_edid(*b"ACR", (60, 34), 0, 4);
        write_chromaticity(&mut rec709, (655, 338), (307, 614), (154, 61), (320, 337));
        finalize_checksum(&mut rec709);
        let chrom = parse_edid(&rec709)
            .expect("rec709 EDID parses")
            .hdr_caps
            .chromaticity
            .expect("chromaticity present");
        assert_eq!(
            chrom.red,
            EdidCieXy10 {
                x_1024: 655,
                y_1024: 338
            }
        );
        assert_eq!(
            chrom.green,
            EdidCieXy10 {
                x_1024: 307,
                y_1024: 614
            }
        );
        assert_eq!(
            chrom.blue,
            EdidCieXy10 {
                x_1024: 154,
                y_1024: 61
            }
        );
        assert_eq!(
            chrom.white,
            EdidCieXy10 {
                x_1024: 320,
                y_1024: 337
            }
        );
        let (rx, ry) = chrom.red.to_f32();
        assert_approx(rx, 0.640, 0.001);
        assert_approx(ry, 0.330, 0.001);
    }

    #[test]
    fn stops_safely_when_extension_count_exceeds_buffer_length() {
        let mut base = build_base_edid(*b"DEL", (60, 34), 0, 4);
        base[126] = 3;
        finalize_checksum(&mut base);
        let parsed = parse_edid(&base).expect("truncated extension count must not fail");
        assert_eq!(parsed.make, "DEL");
        assert_eq!(parsed.hdr_caps, EdidHdrCapabilities::default());
    }
}
