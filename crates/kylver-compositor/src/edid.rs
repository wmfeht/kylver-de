// SPDX-License-Identifier: MIT

//! Pure safe-Rust EDID v1.3 / v1.4 base-block parser for monitor identification and physical size.
//!
//! Extracts manufacturer PNP ID, product name (`0xFC`), serial string (`0xFF`), alphanumeric ASCII
//! fallback (`0xFE`), and physical panel dimensions in millimeters from raw 128-byte EDID blocks
//! read from DRM connector `"EDID"` properties or `/sys/class/drm/*/edid`.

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

/// Parsed monitor identification and physical size metadata from an EDID v1.3/v1.4 base block.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedEdid {
    /// Three-character PNP/ISA manufacturer ID decoded from bytes `8..10` (e.g. `"DEL"`, `"SAM"`).
    pub make: String,
    /// Monitor product name from descriptor `0xFC` (or fallback ASCII descriptor `0xFE`).
    pub model: String,
    /// Monitor serial string from descriptor `0xFF` (or non-zero numeric serial bytes `12..16`).
    pub serial: String,
    /// Human-readable display description combining [`Self::make`] and [`Self::model`].
    pub description: String,
    /// Physical panel dimensions `(width_mm, height_mm)`, preferring Detailed Timing Descriptor
    /// millimeter values over the base-block centimeter (`* 10`) fallback.
    pub physical_mm: (u32, u32),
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

/// Parses a 128-byte VESA EDID v1.3/v1.4 base block (ignoring any trailing extension blocks).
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

    Ok(ParsedEdid {
        make,
        model,
        serial,
        description,
        physical_mm: dtd_mm.unwrap_or(fallback_mm),
    })
}

fn validated_base_block(bytes: &[u8]) -> Result<&[u8], EdidError> {
    if bytes.len() < EDID_BASE_BLOCK_LEN {
        return Err(EdidError::TooShort { len: bytes.len() });
    }
    let block = &bytes[..EDID_BASE_BLOCK_LEN];

    if block[..8] != EDID_HEADER {
        return Err(EdidError::InvalidHeader);
    }

    let sum = block.iter().fold(0_u8, |acc, &b| acc.wrapping_add(b));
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
    }
}
