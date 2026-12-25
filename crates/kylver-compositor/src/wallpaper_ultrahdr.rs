// SPDX-License-Identifier: MIT

use std::io::Cursor;

use image::{ImageFormat, ImageReader, RgbaImage};
use kylver_core::hdr::{
    DEFAULT_SDR_WHITE_NITS, decode_sdr_eotf_rgb, mul_mat3_vec3, rec709_to_bt2020_matrix,
};
use kylver_tokens::hdr::SdrEotfMode;

use crate::wallpaper_hdr::{
    HdrImage, linear_bt2020_hdr_desc, pack_f16_rgba, sanitize_f32_non_neg, sdr_limits,
    validate_hdr_dimensions,
};

const MAX_JPEG_SEGMENTS: usize = 64;
const XMP_PREFIX: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const MPF_PREFIX: &[u8] = b"MPF\0";
const ISO_GAIN_MAP_PREFIX: &[u8] = b"urn:iso:std:iso:ts:21496:-1\0";

#[derive(Debug, Clone, Copy)]
struct GainMapParams {
    min_log2: [f32; 3],
    max_log2: [f32; 3],
    gamma: [f32; 3],
    offset_sdr: [f32; 3],
    offset_hdr: [f32; 3],
}

impl Default for GainMapParams {
    fn default() -> Self {
        Self {
            min_log2: [0.0; 3],
            max_log2: [1.0; 3],
            gamma: [1.0; 3],
            offset_sdr: [1.0 / 64.0; 3],
            offset_hdr: [1.0 / 64.0; 3],
        }
    }
}

struct UltraHdrSegments<'a> {
    params: GainMapParams,
    gain_bytes: &'a [u8],
}

#[derive(Default)]
struct ParsedGainMapMeta {
    iso_params: Option<GainMapParams>,
    xmp_params: Option<GainMapParams>,
    mpf_entry: Option<(usize, usize)>,
}

#[derive(Clone, Copy)]
struct JpegSegment<'a> {
    marker: u8,
    data_start: usize,
    payload: &'a [u8],
}

pub(crate) fn try_decode_ultrahdr_jpeg(bytes: &[u8]) -> Result<Option<HdrImage>, String> {
    let Some(segments) = parse_ultrahdr_segments(bytes)? else {
        return Ok(None);
    };

    let base = decode_jpeg_rgba(bytes, "base")?;
    let gain = decode_jpeg_rgba(segments.gain_bytes, "gain map")?;
    let pixel_count = validate_hdr_dimensions(base.width(), base.height())?;
    let base_size = (base.width(), base.height());
    let to_2020 = rec709_to_bt2020_matrix();
    let mut pixels = Vec::with_capacity(pixel_count * 4);
    let mut max_nits = 0.0_f32;
    for y in 0..base_size.1 {
        for x in 0..base_size.0 {
            let bpx = base.get_pixel(x, y).0;
            let gm = sample_gain_map(&gain, (x, y), base_size);
            let bt2020 = reconstruct_hdr_pixel(bpx, gm, segments.params, to_2020);
            max_nits = max_nits.max(bt2020[0].max(bt2020[1]).max(bt2020[2]));
            pack_f16_rgba(bt2020, bpx[3] as f32 / 255.0, &mut pixels);
        }
    }
    Ok(Some(HdrImage {
        width: base_size.0,
        height: base_size.1,
        pixels,
        color_desc: linear_bt2020_hdr_desc(max_nits, max_nits, 0.0),
    }))
}

fn reconstruct_hdr_pixel(
    base_px: [u8; 4],
    gm: [f32; 3],
    p: GainMapParams,
    to_2020: [[f32; 3]; 3],
) -> [f32; 3] {
    let sdr_lin = decode_sdr_eotf_rgb(
        [
            base_px[0] as f32 / 255.0,
            base_px[1] as f32 / 255.0,
            base_px[2] as f32 / 255.0,
        ],
        SdrEotfMode::SrgbPiecewise,
    );
    let mut hdr_srgb = [0.0_f32; 3];
    for ch in 0..3 {
        let g_inv = p.gamma[ch].max(1e-4).recip();
        let recovery = gm[ch].clamp(0.0, 1.0).powf(g_inv);
        let log_boost = p.min_log2[ch] + recovery * (p.max_log2[ch] - p.min_log2[ch]);
        let boosted = (sdr_lin[ch] + p.offset_sdr[ch]) * log_boost.exp2() - p.offset_hdr[ch];
        hdr_srgb[ch] = sanitize_f32_non_neg(boosted) * DEFAULT_SDR_WHITE_NITS;
    }
    mul_mat3_vec3(to_2020, hdr_srgb).map(sanitize_f32_non_neg)
}

fn decode_jpeg_rgba(bytes: &[u8], label: &str) -> Result<RgbaImage, String> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Jpeg);
    reader.limits(sdr_limits());
    reader
        .decode()
        .map(image::DynamicImage::into_rgba8)
        .map_err(|err| format!("decode Ultra HDR {label} JPEG: {err}"))
}

fn sample_gain_map(gain: &RgbaImage, (x, y): (u32, u32), (base_w, base_h): (u32, u32)) -> [f32; 3] {
    let (gw, gh) = (gain.width(), gain.height());
    if gw == 0 || gh == 0 {
        return [0.0; 3];
    }
    if gw == base_w && gh == base_h {
        let p = gain.get_pixel(x, y).0;
        return [
            p[0] as f32 / 255.0,
            p[1] as f32 / 255.0,
            p[2] as f32 / 255.0,
        ];
    }
    let u = ((x as f32 + 0.5) * (gw as f32) / (base_w.max(1) as f32) - 0.5)
        .clamp(0.0, gw.saturating_sub(1) as f32);
    let v = ((y as f32 + 0.5) * (gh as f32) / (base_h.max(1) as f32) - 0.5)
        .clamp(0.0, gh.saturating_sub(1) as f32);
    let x0 = u.floor() as u32;
    let y0 = v.floor() as u32;
    let x1 = (x0 + 1).min(gw - 1);
    let y1 = (y0 + 1).min(gh - 1);
    let (fx, fy) = (u - x0 as f32, v - y0 as f32);
    let p00 = gain.get_pixel(x0, y0).0;
    let p10 = gain.get_pixel(x1, y0).0;
    let p01 = gain.get_pixel(x0, y1).0;
    let p11 = gain.get_pixel(x1, y1).0;
    let mut out = [0.0_f32; 3];
    for ch in 0..3 {
        let top = p00[ch] as f32 + (p10[ch] as f32 - p00[ch] as f32) * fx;
        let bot = p01[ch] as f32 + (p11[ch] as f32 - p01[ch] as f32) * fx;
        out[ch] = (top + (bot - top) * fy) / 255.0;
    }
    out
}

fn skip_to_marker(bytes: &[u8], pos: &mut usize) -> Option<u8> {
    while *pos < bytes.len() && bytes[*pos] != 0xff {
        *pos += 1;
    }
    while *pos < bytes.len() && bytes[*pos] == 0xff {
        *pos += 1;
    }
    let &marker = bytes.get(*pos)?;
    *pos += 1;
    Some(marker)
}

fn next_jpeg_segment<'a>(bytes: &'a [u8], pos: &mut usize) -> Option<JpegSegment<'a>> {
    loop {
        let marker = skip_to_marker(bytes, pos)?;
        if matches!(marker, 0xda | 0xd9) {
            return None;
        }
        if matches!(marker, 0xd0..=0xd8 | 0x01) {
            continue;
        }
        let len_bytes = bytes.get(*pos..*pos + 2)?;
        let seg_len = u16::from_be_bytes([len_bytes[0], len_bytes[1]]) as usize;
        if seg_len < 2 {
            return None;
        }
        let data_start = *pos + 2;
        let data_end = data_start.checked_add(seg_len - 2)?;
        let payload = bytes.get(data_start..data_end)?;
        *pos = data_end;
        return Some(JpegSegment {
            marker,
            data_start,
            payload,
        });
    }
}

fn inspect_app1_segment(seg: JpegSegment<'_>, meta: &mut ParsedGainMapMeta) {
    if meta.xmp_params.is_some() {
        return;
    }
    meta.xmp_params = seg
        .payload
        .strip_prefix(XMP_PREFIX)
        .and_then(|xml| std::str::from_utf8(xml).ok())
        .and_then(parse_hdrgm_xmp);
}

fn inspect_app2_segment(
    seg: JpegSegment<'_>,
    file_len: usize,
    meta: &mut ParsedGainMapMeta,
    scan_mpf: bool,
) {
    if let Some(iso_payload) = seg.payload.strip_prefix(ISO_GAIN_MAP_PREFIX) {
        if meta.iso_params.is_none() {
            meta.iso_params = parse_iso_21496_payload(iso_payload);
        }
        return;
    }
    if !scan_mpf || meta.mpf_entry.is_some() {
        return;
    }
    if seg.payload.starts_with(MPF_PREFIX) {
        meta.mpf_entry = parse_mpf_secondary_image(seg.payload, seg.data_start, file_len);
    }
}

fn scan_jpeg_segments(bytes: &[u8], scan_mpf: bool) -> ParsedGainMapMeta {
    let mut pos = 2;
    let mut meta = ParsedGainMapMeta::default();
    for _ in 0..MAX_JPEG_SEGMENTS {
        let Some(seg) = next_jpeg_segment(bytes, &mut pos) else {
            break;
        };
        match seg.marker {
            0xe1 => inspect_app1_segment(seg, &mut meta),
            0xe2 => inspect_app2_segment(seg, bytes.len(), &mut meta, scan_mpf),
            _ => {}
        }
    }
    meta
}

fn parse_ultrahdr_segments(bytes: &[u8]) -> Result<Option<UltraHdrSegments<'_>>, String> {
    let primary = scan_jpeg_segments(bytes, true);
    let Some((secondary_jpeg_offset, secondary_jpeg_len)) = primary.mpf_entry else {
        return Ok(None);
    };
    let end = secondary_jpeg_offset
        .checked_add(secondary_jpeg_len)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| "Ultra HDR gain map offset out of bounds".to_owned())?;
    let gain_bytes = &bytes[secondary_jpeg_offset..end];
    if !gain_bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Ok(None);
    }
    let secondary = scan_jpeg_segments(gain_bytes, false);
    let Some(params) = secondary
        .iso_params
        .or(primary.iso_params)
        .or(secondary.xmp_params)
        .or(primary.xmp_params)
    else {
        return Ok(None);
    };
    Ok(Some(UltraHdrSegments { params, gain_bytes }))
}

fn parse_hdrgm_xmp(xml: &str) -> Option<GainMapParams> {
    let is_hdrgm =
        xml.contains("http://ns.adobe.com/hdr-gain-map/1.0/") || xml.contains("hdrgm:GainMapMax");
    if !is_hdrgm {
        return None;
    }
    let mut p = GainMapParams::default();
    let mut found_param = false;
    if let Some(v) = extract_xmp_floats(xml, "hdrgm:GainMapMin") {
        p.min_log2 = v;
        found_param = true;
    }
    if let Some(v) = extract_xmp_floats(xml, "hdrgm:GainMapMax") {
        p.max_log2 = v;
        found_param = true;
    }
    if let Some(v) = extract_xmp_floats(xml, "hdrgm:Gamma") {
        p.gamma = v;
        found_param = true;
    }
    if let Some(v) = extract_xmp_floats(xml, "hdrgm:OffsetSDR") {
        p.offset_sdr = v;
        found_param = true;
    }
    if let Some(v) = extract_xmp_floats(xml, "hdrgm:OffsetHDR") {
        p.offset_hdr = v;
        found_param = true;
    }
    found_param.then_some(p)
}

fn parse_xmp_li_values(body: &str) -> Vec<f32> {
    let mut vals = Vec::new();
    let mut cursor = body;
    while let Some(li_start) = cursor.find("<rdf:li") {
        let Some(gt) = cursor[li_start..].find('>') else {
            break;
        };
        let rest = &cursor[li_start + gt + 1..];
        let Some(li_end) = rest.find("</rdf:li>") else {
            break;
        };
        if let Ok(v) = rest[..li_end].trim().parse::<f32>()
            && v.is_finite()
        {
            vals.push(v);
        }
        cursor = &rest[li_end..];
    }
    vals
}

fn extract_xmp_floats(xml: &str, key: &str) -> Option<[f32; 3]> {
    if let Some(v) = extract_xmp_attr(xml, key)
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
    {
        return Some([v, v, v]);
    }
    let open = format!("<{key}");
    let start = xml.find(&open)?;
    let close = format!("</{key}>");
    let end = xml[start..].find(&close)?;
    let vals = parse_xmp_li_values(&xml[start..start + end]);
    match vals.as_slice() {
        [a] => Some([*a, *a, *a]),
        [r, g, b, ..] => Some([*r, *g, *b]),
        _ => None,
    }
}

fn extract_xmp_attr<'a>(xml: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("{key}=\"");
    let start = xml.find(&needle)? + needle.len();
    let end = xml[start..].find('"')?;
    Some(&xml[start..start + end])
}

fn parse_iso_21496_channel(chunk: &[u8]) -> (f32, f32, f32, f32, f32) {
    let read_srat = |off: usize| -> f32 {
        let num = i32::from_be_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        let den = u32::from_be_bytes([
            chunk[off + 4],
            chunk[off + 5],
            chunk[off + 6],
            chunk[off + 7],
        ])
        .max(1);
        num as f32 / den as f32
    };
    let read_urat = |off: usize| -> f32 {
        let num = u32::from_be_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        let den = u32::from_be_bytes([
            chunk[off + 4],
            chunk[off + 5],
            chunk[off + 6],
            chunk[off + 7],
        ])
        .max(1);
        num as f32 / den as f32
    };
    (
        read_srat(0),
        read_srat(8),
        read_urat(16).max(1e-4),
        read_srat(24),
        read_srat(32),
    )
}

fn parse_iso_21496_payload(payload: &[u8]) -> Option<GainMapParams> {
    if payload.len() < 61 {
        return None;
    }
    let is_multichannel = (payload[4] & 0x80) != 0;
    let channels = if is_multichannel { 3 } else { 1 };
    let mut p = GainMapParams::default();
    for ch in 0..channels {
        let start = 21 + ch * 40;
        let (min, max, gamma, off_sdr, off_hdr) =
            parse_iso_21496_channel(payload.get(start..start + 40)?);
        if is_multichannel {
            p.min_log2[ch] = min;
            p.max_log2[ch] = max;
            p.gamma[ch] = gamma;
            p.offset_sdr[ch] = off_sdr;
            p.offset_hdr[ch] = off_hdr;
        } else {
            p.min_log2 = [min; 3];
            p.max_log2 = [max; 3];
            p.gamma = [gamma; 3];
            p.offset_sdr = [off_sdr; 3];
            p.offset_hdr = [off_hdr; 3];
        }
    }
    Some(p)
}

struct TiffReader<'a> {
    bytes: &'a [u8],
    big_endian: bool,
}

impl<'a> TiffReader<'a> {
    fn new(tiff: &'a [u8]) -> Option<Self> {
        let big_endian = match tiff.get(0..4)? {
            b"MM\x00\x2a" => true,
            b"II\x2a\x00" => false,
            _ => return None,
        };
        Some(Self {
            bytes: tiff,
            big_endian,
        })
    }

    fn u16_at(&self, off: usize) -> Option<u16> {
        let b = self.bytes.get(off..off + 2)?;
        Some(if self.big_endian {
            u16::from_be_bytes([b[0], b[1]])
        } else {
            u16::from_le_bytes([b[0], b[1]])
        })
    }

    fn u32_at(&self, off: usize) -> Option<u32> {
        let b = self.bytes.get(off..off + 4)?;
        Some(if self.big_endian {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        })
    }

    fn find_mp_entry_table(&self) -> Option<(usize, usize)> {
        let ifd_off = self.u32_at(4)? as usize;
        let count = self.u16_at(ifd_off)? as usize;
        for i in 0..count {
            let entry = ifd_off + 2 + i * 12;
            if self.u16_at(entry)? == 0xb002 {
                return Some((
                    self.u32_at(entry + 8)? as usize,
                    self.u32_at(entry + 4)? as usize,
                ));
            }
        }
        None
    }
}

fn parse_mpf_secondary_image(
    payload: &[u8],
    app2_data_start: usize,
    file_len: usize,
) -> Option<(usize, usize)> {
    let reader = TiffReader::new(payload.strip_prefix(MPF_PREFIX)?)?;
    let (entries_start, mp_entry_len) = reader.find_mp_entry_table()?;
    if mp_entry_len < 32 {
        return None;
    }
    let size = reader.u32_at(entries_start + 20)? as usize;
    let rel_offset = reader.u32_at(entries_start + 24)? as usize;
    let abs_offset = (app2_data_start + MPF_PREFIX.len()).checked_add(rel_offset)?;
    let valid = size > 0 && abs_offset.checked_add(size).is_some_and(|e| e <= file_len);
    valid.then_some((abs_offset, size))
}

#[cfg(test)]
mod tests {
    use image::Rgb;
    use kylver_gpu::f16_to_f32;

    use super::*;

    fn encode_jpeg(rgb: [u8; 3], size: u32) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(size, size, Rgb(rgb));
        let mut bytes = Vec::new();
        img.write_to(&mut Cursor::new(&mut bytes), ImageFormat::Jpeg)
            .expect("encode jpeg");
        bytes
    }

    fn app_segment(marker: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + payload.len());
        out.push(0xff);
        out.push(marker);
        out.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn xmp_app1(body: &str) -> Vec<u8> {
        let mut payload = XMP_PREFIX.to_vec();
        payload.extend_from_slice(body.as_bytes());
        app_segment(0xe1, &payload)
    }

    fn iso_app2_payload(max_log2_num: i32) -> Vec<u8> {
        let mut p = ISO_GAIN_MAP_PREFIX.to_vec();
        p.extend_from_slice(&[0u8; 4]);
        p.push(0x00);
        p.extend_from_slice(&[0u8; 16]);
        let mut push_rat = |num: i32, den: u32| {
            p.extend_from_slice(&num.to_be_bytes());
            p.extend_from_slice(&den.to_be_bytes());
        };
        push_rat(0, 1);
        push_rat(max_log2_num, 1);
        push_rat(1, 1);
        push_rat(0, 1);
        push_rat(0, 1);
        app_segment(0xe2, &p)
    }

    fn iso_version_stub_app2() -> Vec<u8> {
        let mut p = ISO_GAIN_MAP_PREFIX.to_vec();
        p.extend_from_slice(&[0u8; 4]);
        app_segment(0xe2, &p)
    }

    fn insert_after_soi(jpeg: &[u8], segments: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&jpeg[0..2]);
        for seg in segments {
            out.extend_from_slice(seg);
        }
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    fn assemble_ultrahdr(primary_segs: &[Vec<u8>], gain_jpg: &[u8]) -> Vec<u8> {
        let base_jpg = encode_jpeg([255, 255, 255], 2);
        let prefix_len: usize = primary_segs.iter().map(Vec::len).sum();
        let mut mpf = Vec::new();
        mpf.extend_from_slice(MPF_PREFIX);
        mpf.extend_from_slice(b"MM\x00\x2a");
        mpf.extend_from_slice(&8u32.to_be_bytes());
        mpf.extend_from_slice(&1u16.to_be_bytes());
        mpf.extend_from_slice(&0xb002u16.to_be_bytes());
        mpf.extend_from_slice(&7u16.to_be_bytes());
        mpf.extend_from_slice(&32u32.to_be_bytes());
        mpf.extend_from_slice(&26u32.to_be_bytes());
        mpf.extend_from_slice(&0u32.to_be_bytes());
        mpf.extend_from_slice(&[0u8; 16]);
        let off_pos = mpf.len() + 8;
        mpf.extend_from_slice(&0u32.to_be_bytes());
        mpf.extend_from_slice(&(gain_jpg.len() as u32).to_be_bytes());
        mpf.extend_from_slice(&0u32.to_be_bytes());
        mpf.extend_from_slice(&0u32.to_be_bytes());

        let mpf_seg_len = 4 + mpf.len();
        let tiff_base = 2 + prefix_len + 4 + MPF_PREFIX.len();
        let gain_abs = 2 + prefix_len + mpf_seg_len + (base_jpg.len() - 2);
        let rel = (gain_abs - tiff_base) as u32;
        mpf[off_pos..off_pos + 4].copy_from_slice(&rel.to_be_bytes());

        let mut segs = primary_segs.to_vec();
        segs.push(app_segment(0xe2, &mpf));
        let mut out = insert_after_soi(&base_jpg, &segs);
        out.extend_from_slice(gain_jpg);
        out
    }

    #[test]
    fn parses_xmp_metadata_from_secondary_gain_map_when_primary_has_version_only() {
        let primary_xmp = xmp_app1(
            r#"<rdf:Description xmlns:hdrgm="http://ns.adobe.com/hdr-gain-map/1.0/" hdrgm:Version="1.0"/>"#,
        );
        let secondary_xmp = xmp_app1(
            r#"<rdf:Description xmlns:hdrgm="http://ns.adobe.com/hdr-gain-map/1.0/" hdrgm:Version="1.0" hdrgm:GainMapMin="0.0" hdrgm:GainMapMax="3.0" hdrgm:Gamma="1.0" hdrgm:OffsetSDR="0.0" hdrgm:OffsetHDR="0.0"/>"#,
        );
        let gain = insert_after_soi(&encode_jpeg([255, 255, 255], 2), &[secondary_xmp]);
        let bytes = assemble_ultrahdr(&[primary_xmp], &gain);
        let hdr = try_decode_ultrahdr_jpeg(&bytes)
            .expect("decode")
            .expect("hdr");
        let r = f16_to_f32(hdr.pixels[0]);
        let expected = DEFAULT_SDR_WHITE_NITS * 8.0;
        assert!(
            (r - expected).abs() < 40.0,
            "expected ~{expected} nits from secondary XMP 3-stop gain map, got {r}"
        );
    }

    #[test]
    fn parses_iso_21496_from_secondary_and_prioritizes_over_xmp() {
        let stub_xmp = xmp_app1(
            r#"<rdf:Description xmlns:hdrgm="http://ns.adobe.com/hdr-gain-map/1.0/" hdrgm:Version="1.0" hdrgm:GainMapMax="1.0" hdrgm:OffsetSDR="0.0" hdrgm:OffsetHDR="0.0"/>"#,
        );
        let gain = insert_after_soi(&encode_jpeg([255, 255, 255], 2), &[iso_app2_payload(3)]);
        let bytes = assemble_ultrahdr(&[iso_version_stub_app2(), stub_xmp], &gain);
        let segs = parse_ultrahdr_segments(&bytes)
            .expect("parse")
            .expect("segments");
        assert!((segs.params.max_log2[0] - 3.0).abs() < 1e-4);
    }

    #[test]
    fn primary_iso_21496_is_not_overwritten_by_trailing_xmp() {
        let xmp = xmp_app1(
            r#"<rdf:Description xmlns:hdrgm="http://ns.adobe.com/hdr-gain-map/1.0/" hdrgm:GainMapMax="1.0"/>"#,
        );
        let gain = encode_jpeg([255, 255, 255], 2);
        let bytes = assemble_ultrahdr(&[iso_app2_payload(2), xmp], &gain);
        let segs = parse_ultrahdr_segments(&bytes)
            .expect("parse")
            .expect("segments");
        assert!((segs.params.max_log2[0] - 2.0).abs() < 1e-4);
    }

    #[test]
    fn secondary_iso_beats_primary_iso_and_version_only_xmp_returns_none() {
        let gain_iso = insert_after_soi(&encode_jpeg([255, 255, 255], 2), &[iso_app2_payload(4)]);
        let bytes = assemble_ultrahdr(&[iso_app2_payload(1)], &gain_iso);
        let segs = parse_ultrahdr_segments(&bytes)
            .expect("parse")
            .expect("segments");
        assert!((segs.params.max_log2[0] - 4.0).abs() < 1e-4);

        let version_only = xmp_app1(
            r#"<rdf:Description xmlns:hdrgm="http://ns.adobe.com/hdr-gain-map/1.0/" hdrgm:Version="1.0"/>"#,
        );
        let plain_gain = encode_jpeg([255, 255, 255], 2);
        let stripped = assemble_ultrahdr(&[version_only], &plain_gain);
        assert!(parse_ultrahdr_segments(&stripped).expect("parse").is_none());
    }
}
