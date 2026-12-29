// SPDX-License-Identifier: MIT

use super::icc::{ICC_TRC_TABLE_LEN, IccParseError, sample_trc_1d};

const ICC_TAG_COUNT_OFFSET: usize = 128;
const ICC_TAG_TABLE_OFFSET: usize = 132;
const ICC_TAG_ENTRY_LEN: usize = 12;
const VCGT_TAG_SIG: &[u8; 4] = b"vcgt";
const VCGT_HEADER_LEN: usize = 12;
const VCGT_TYPE_TABLE: u32 = 0;
const VCGT_TYPE_FORMULA: u32 = 1;
const VCGT_TABLE_HEADER_LEN: usize = 18;
const VCGT_FORMULA_LEN: usize = 48;
const FIXED_16_16_SCALE: f32 = 65_536.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VcgtChannel {
    Red = 0,
    Green = 1,
    Blue = 2,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VcgtCurves {
    tables: Box<[[f32; ICC_TRC_TABLE_LEN]; 3]>,
}

impl VcgtCurves {
    #[must_use]
    pub fn evaluate_channel(&self, channel: VcgtChannel, value: f32) -> f32 {
        sample_trc_1d(&self.tables[channel as usize], value)
    }

    #[must_use]
    pub fn apply(&self, rgb: [f32; 3]) -> [f32; 3] {
        [
            self.evaluate_channel(VcgtChannel::Red, rgb[0]),
            self.evaluate_channel(VcgtChannel::Green, rgb[1]),
            self.evaluate_channel(VcgtChannel::Blue, rgb[2]),
        ]
    }
}

pub fn parse_vcgt_tag(bytes: &[u8]) -> Result<Option<VcgtCurves>, IccParseError> {
    let Some(tag_slice) = find_icc_tag(bytes, VCGT_TAG_SIG)? else {
        return Ok(None);
    };
    if tag_slice.len() < VCGT_HEADER_LEN {
        return Err(malformed("vcgt tag truncated"));
    }
    if &tag_slice[0..4] != VCGT_TAG_SIG {
        return Err(malformed("vcgt tag has invalid type signature"));
    }
    let gamma_type = BeCursor::at(tag_slice, TagOffset(8)).next_u32()?;
    match gamma_type {
        VCGT_TYPE_TABLE => parse_vcgt_table(tag_slice).map(Some),
        VCGT_TYPE_FORMULA => parse_vcgt_formula(tag_slice).map(Some),
        _ => Err(IccParseError::Unsupported {
            reason: "unsupported vcgt gamma type",
        }),
    }
}

fn find_icc_tag<'a>(bytes: &'a [u8], target: &[u8; 4]) -> Result<Option<&'a [u8]>, IccParseError> {
    if bytes.len() < ICC_TAG_TABLE_OFFSET {
        return Err(malformed("truncated ICC header"));
    }
    let tag_count = BeCursor::at(bytes, TagOffset(ICC_TAG_COUNT_OFFSET)).next_u32()? as usize;
    let table_bytes = tag_count
        .checked_mul(ICC_TAG_ENTRY_LEN)
        .and_then(|len| ICC_TAG_TABLE_OFFSET.checked_add(len))
        .ok_or_else(|| malformed("ICC tag table overflow"))?;
    if table_bytes > bytes.len() {
        return Err(malformed("ICC tag table truncated"));
    }
    for i in 0..tag_count {
        let entry = ICC_TAG_TABLE_OFFSET + i * ICC_TAG_ENTRY_LEN;
        if &bytes[entry..entry + 4] != target {
            continue;
        }
        let mut entry_cursor = BeCursor::at(bytes, TagOffset(entry + 4));
        let offset = entry_cursor.next_u32()? as usize;
        let size = entry_cursor.next_u32()? as usize;
        let end = offset
            .checked_add(size)
            .ok_or_else(|| malformed("vcgt tag offset overflow"))?;
        if end > bytes.len() {
            return Err(malformed("vcgt tag exceeds profile length"));
        }
        return Ok(Some(&bytes[offset..end]));
    }
    Ok(None)
}

struct VcgtTableSpec {
    channels: usize,
    entry_count: usize,
    entry_size: usize,
}

impl VcgtTableSpec {
    fn parse(tag: &[u8]) -> Result<Self, IccParseError> {
        if tag.len() < VCGT_TABLE_HEADER_LEN {
            return Err(malformed("vcgt table header truncated"));
        }
        let mut cursor = BeCursor::at(tag, TagOffset(12));
        let channels = cursor.next_u16()? as usize;
        let entry_count = cursor.next_u16()? as usize;
        let entry_size = cursor.next_u16()? as usize;
        if !matches!(channels, 1 | 3) {
            return Err(malformed("vcgt table channel count must be 1 or 3"));
        }
        if entry_count < 2 {
            return Err(malformed("vcgt table must have at least 2 entries"));
        }
        if !matches!(entry_size, 1 | 2) {
            return Err(malformed("vcgt table entry size must be 1 or 2 bytes"));
        }
        let data_len = channels
            .checked_mul(entry_count)
            .and_then(|n| n.checked_mul(entry_size))
            .and_then(|n| VCGT_TABLE_HEADER_LEN.checked_add(n))
            .ok_or_else(|| malformed("vcgt table size overflow"))?;
        if tag.len() < data_len {
            return Err(malformed("vcgt table data truncated"));
        }
        Ok(Self {
            channels,
            entry_count,
            entry_size,
        })
    }

    fn channel_slice<'a>(&self, data: &'a [u8], ch: usize) -> &'a [u8] {
        let src_ch = if self.channels == 1 { 0 } else { ch };
        let offset = src_ch * self.entry_count * self.entry_size;
        &data[offset..]
    }

    fn read_norm(&self, data: &[u8], idx: usize) -> Result<f32, IccParseError> {
        let off = idx * self.entry_size;
        if self.entry_size == 1 {
            let v = *data.get(off).ok_or_else(|| malformed("vcgt u8 overflow"))?;
            Ok(f32::from(v) / 255.0)
        } else {
            let v = BeCursor::at(data, TagOffset(off)).next_u16()?;
            Ok(f32::from(v) / 65_535.0)
        }
    }

    fn resample(&self, data: &[u8]) -> Result<[f32; ICC_TRC_TABLE_LEN], IccParseError> {
        let denom = (self.entry_count - 1) as f32;
        let out_denom = (ICC_TRC_TABLE_LEN - 1) as f32;
        let mut out = [0.0_f32; ICC_TRC_TABLE_LEN];
        for (i, slot) in out.iter_mut().enumerate() {
            let pos = (i as f32 / out_denom) * denom;
            let i0 = pos.floor() as usize;
            let i1 = (i0 + 1).min(self.entry_count - 1);
            let t = pos - i0 as f32;
            let v0 = self.read_norm(data, i0)?;
            let v1 = self.read_norm(data, i1)?;
            let val = v0 + (v1 - v0) * t;
            if !val.is_finite() {
                return Err(IccParseError::NonFiniteValue {
                    stage: "vcgt table",
                });
            }
            *slot = val.clamp(0.0, 1.0);
        }
        Ok(out)
    }
}

fn parse_vcgt_table(tag: &[u8]) -> Result<VcgtCurves, IccParseError> {
    let spec = VcgtTableSpec::parse(tag)?;
    let data = &tag[VCGT_TABLE_HEADER_LEN..];
    let mut tables = Box::new([[0.0_f32; ICC_TRC_TABLE_LEN]; 3]);
    for (ch, table) in tables.iter_mut().enumerate() {
        *table = spec.resample(spec.channel_slice(data, ch))?;
    }
    Ok(VcgtCurves { tables })
}

fn parse_vcgt_formula(tag: &[u8]) -> Result<VcgtCurves, IccParseError> {
    if tag.len() < VCGT_FORMULA_LEN {
        return Err(malformed("vcgt formula truncated"));
    }
    let mut cursor = BeCursor::at(tag, TagOffset(VCGT_HEADER_LEN));
    let mut tables = Box::new([[0.0_f32; ICC_TRC_TABLE_LEN]; 3]);
    for table in tables.iter_mut() {
        let params = VcgtFormulaParams::parse(&mut cursor)?;
        *table = params.sample_table()?;
    }
    Ok(VcgtCurves { tables })
}

struct VcgtFormulaParams {
    gamma: f32,
    min_val: f32,
    max_val: f32,
}

impl VcgtFormulaParams {
    fn parse(cursor: &mut BeCursor<'_>) -> Result<Self, IccParseError> {
        let gamma = cursor.next_s15fixed16()?;
        let min_val = cursor.next_s15fixed16()?;
        let max_val = cursor.next_s15fixed16()?;
        if !gamma.is_finite() || gamma <= 0.0 {
            return Err(malformed("vcgt formula gamma must be finite and positive"));
        }
        let valid_bounds = min_val.is_finite() && max_val.is_finite() && max_val >= min_val;
        if !valid_bounds {
            return Err(malformed("vcgt formula min/max range is invalid"));
        }
        Ok(Self {
            gamma,
            min_val,
            max_val,
        })
    }

    fn sample_table(&self) -> Result<[f32; ICC_TRC_TABLE_LEN], IccParseError> {
        let mut table = [0.0_f32; ICC_TRC_TABLE_LEN];
        let denom = (ICC_TRC_TABLE_LEN - 1) as f32;
        for (i, slot) in table.iter_mut().enumerate() {
            let x = i as f32 / denom;
            let y = self.min_val + (self.max_val - self.min_val) * x.powf(self.gamma);
            if !y.is_finite() {
                return Err(IccParseError::NonFiniteValue {
                    stage: "vcgt formula",
                });
            }
            *slot = y.clamp(0.0, 1.0);
        }
        Ok(table)
    }
}

#[derive(Clone, Copy)]
struct TagOffset(usize);

#[derive(Clone, Copy)]
struct BeCursor<'a>(&'a [u8]);

impl<'a> BeCursor<'a> {
    fn at(bytes: &'a [u8], offset: TagOffset) -> Self {
        Self(bytes.get(offset.0..).unwrap_or(&[]))
    }

    fn next_u16(&mut self) -> Result<u16, IccParseError> {
        let slice = self
            .0
            .get(..2)
            .ok_or_else(|| malformed("unexpected EOF reading u16"))?;
        self.0 = &self.0[2..];
        Ok(u16::from_be_bytes([slice[0], slice[1]]))
    }

    fn next_u32(&mut self) -> Result<u32, IccParseError> {
        let slice = self
            .0
            .get(..4)
            .ok_or_else(|| malformed("unexpected EOF reading u32"))?;
        self.0 = &self.0[4..];
        Ok(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    fn next_s15fixed16(&mut self) -> Result<f32, IccParseError> {
        let raw = self.next_u32()? as i32;
        Ok(raw as f32 / FIXED_16_16_SCALE)
    }
}

fn malformed(msg: &str) -> IccParseError {
    IccParseError::Malformed {
        detail: msg.to_owned(),
    }
}

#[cfg(test)]
pub(super) fn append_icc_tag(profile_bytes: &mut Vec<u8>, sig: &[u8; 4], payload: &[u8]) {
    while !profile_bytes.len().is_multiple_of(4) {
        profile_bytes.push(0);
    }
    let tag_offset = profile_bytes.len();
    let tag_size = payload.len();
    profile_bytes.extend_from_slice(payload);
    while !profile_bytes.len().is_multiple_of(4) {
        profile_bytes.push(0);
    }

    let tag_count = u32::from_be_bytes([
        profile_bytes[128],
        profile_bytes[129],
        profile_bytes[130],
        profile_bytes[131],
    ]) as usize;
    let insert_pos = ICC_TAG_TABLE_OFFSET + tag_count * ICC_TAG_ENTRY_LEN;
    let mut entry = [0u8; ICC_TAG_ENTRY_LEN];
    entry[0..4].copy_from_slice(sig);
    entry[4..8].copy_from_slice(&((tag_offset + ICC_TAG_ENTRY_LEN) as u32).to_be_bytes());
    entry[8..12].copy_from_slice(&(tag_size as u32).to_be_bytes());

    // Shift existing tag offsets after inserting the new 12-byte directory entry.
    for i in 0..tag_count {
        let pos = ICC_TAG_TABLE_OFFSET + i * ICC_TAG_ENTRY_LEN + 4;
        let old = u32::from_be_bytes([
            profile_bytes[pos],
            profile_bytes[pos + 1],
            profile_bytes[pos + 2],
            profile_bytes[pos + 3],
        ]);
        profile_bytes[pos..pos + 4]
            .copy_from_slice(&(old + ICC_TAG_ENTRY_LEN as u32).to_be_bytes());
    }

    profile_bytes.splice(insert_pos..insert_pos, entry);
    let new_count = (tag_count as u32) + 1;
    profile_bytes[128..132].copy_from_slice(&new_count.to_be_bytes());
    let total_len = profile_bytes.len() as u32;
    profile_bytes[0..4].copy_from_slice(&total_len.to_be_bytes());
}

#[cfg(test)]
pub(super) fn build_vcgt_formula_payload(params: [(f32, f32, f32); 3]) -> Vec<u8> {
    let mut out = Vec::with_capacity(VCGT_FORMULA_LEN);
    out.extend_from_slice(VCGT_TAG_SIG);
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&VCGT_TYPE_FORMULA.to_be_bytes());
    for (gamma, min_v, max_v) in params {
        for v in [gamma, min_v, max_v] {
            let fixed = (v * FIXED_16_16_SCALE).round() as i32;
            out.extend_from_slice(&fixed.to_be_bytes());
        }
    }
    out
}

#[cfg(test)]
pub(super) fn build_vcgt_table_payload(channels: u16, entries_u16: &[u16]) -> Vec<u8> {
    let entry_count = (entries_u16.len() / usize::from(channels)) as u16;
    let mut out = Vec::with_capacity(VCGT_TABLE_HEADER_LEN + entries_u16.len() * 2);
    out.extend_from_slice(VCGT_TAG_SIG);
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&VCGT_TYPE_TABLE.to_be_bytes());
    out.extend_from_slice(&channels.to_be_bytes());
    out.extend_from_slice(&entry_count.to_be_bytes());
    out.extend_from_slice(&2u16.to_be_bytes());
    for &v in entries_u16 {
        out.extend_from_slice(&v.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use moxcms::ColorProfile;

    use super::*;

    fn base_srgb() -> Vec<u8> {
        ColorProfile::new_srgb().encode().expect("encode sRGB")
    }

    #[test]
    fn returns_none_when_vcgt_absent() {
        let bytes = base_srgb();
        assert!(parse_vcgt_tag(&bytes).expect("parse").is_none());
    }

    #[test]
    fn parses_vcgt_table_u16_rgb_and_single_channel() {
        let mut bytes = base_srgb();
        let entries = [0u16, 16384, 65535, 0, 32768, 65535, 0, 49152, 65535];
        append_icc_tag(
            &mut bytes,
            VCGT_TAG_SIG,
            &build_vcgt_table_payload(3, &entries),
        );
        let vcgt = parse_vcgt_tag(&bytes)
            .expect("parse")
            .expect("vcgt present");
        let mid = vcgt.apply([0.5, 0.5, 0.5]);
        assert!((mid[0] - 0.25).abs() < 2e-3);
        assert!((mid[1] - 0.5).abs() < 2e-3);
        assert!((mid[2] - 0.75).abs() < 2e-3);

        let mut mono = base_srgb();
        append_icc_tag(
            &mut mono,
            VCGT_TAG_SIG,
            &build_vcgt_table_payload(1, &[0, 32768, 65535]),
        );
        let vcgt_mono = parse_vcgt_tag(&mono).expect("parse").expect("vcgt present");
        assert!((vcgt_mono.apply([0.5, 0.5, 0.5])[0] - 0.5).abs() < 2e-3);
        assert!((vcgt_mono.apply([0.5, 0.5, 0.5])[2] - 0.5).abs() < 2e-3);
    }

    #[test]
    fn parses_vcgt_table_u8_entries() {
        let mut bytes = base_srgb();
        let mut payload = Vec::with_capacity(VCGT_TABLE_HEADER_LEN + 9);
        payload.extend_from_slice(VCGT_TAG_SIG);
        payload.extend_from_slice(&0u32.to_be_bytes());
        payload.extend_from_slice(&VCGT_TYPE_TABLE.to_be_bytes());
        payload.extend_from_slice(&3u16.to_be_bytes());
        payload.extend_from_slice(&3u16.to_be_bytes());
        payload.extend_from_slice(&1u16.to_be_bytes());
        payload.extend_from_slice(&[0u8, 64, 255, 0, 128, 255, 0, 192, 255]);
        append_icc_tag(&mut bytes, VCGT_TAG_SIG, &payload);
        let vcgt = parse_vcgt_tag(&bytes)
            .expect("parse")
            .expect("vcgt present");
        let mid = vcgt.apply([0.5, 0.5, 0.5]);
        assert!((mid[0] - 64.0 / 255.0).abs() < 5e-3);
        assert!((mid[1] - 128.0 / 255.0).abs() < 5e-3);
        assert!((mid[2] - 192.0 / 255.0).abs() < 5e-3);
    }

    #[test]
    fn parses_vcgt_formula_and_rejects_invalid_params() {
        let mut bytes = base_srgb();
        let payload =
            build_vcgt_formula_payload([(1.0, 0.0, 1.0), (2.0, 0.0, 1.0), (1.0, 0.1, 0.9)]);
        append_icc_tag(&mut bytes, VCGT_TAG_SIG, &payload);
        let vcgt = parse_vcgt_tag(&bytes)
            .expect("parse")
            .expect("vcgt present");
        let out = vcgt.apply([0.5, 0.5, 0.5]);
        assert!((out[0] - 0.5).abs() < 2e-3);
        assert!((out[1] - 0.25).abs() < 2e-3);
        assert!((out[2] - 0.5).abs() < 2e-3);
        assert!((vcgt.apply([0.0, 0.0, 0.0])[2] - 0.1).abs() < 2e-3);
        assert!((vcgt.apply([1.0, 1.0, 1.0])[2] - 0.9).abs() < 2e-3);

        let mut bad = base_srgb();
        append_icc_tag(
            &mut bad,
            VCGT_TAG_SIG,
            &build_vcgt_formula_payload([(0.0, 0.0, 1.0); 3]),
        );
        assert!(matches!(
            parse_vcgt_tag(&bad),
            Err(IccParseError::Malformed { .. })
        ));
    }
}
