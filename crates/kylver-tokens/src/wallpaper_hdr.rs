// SPDX-License-Identifier: MIT

use std::fs::File;
use std::io::Read;
use std::path::Path;

const MAX_HEADER_PROBE_BYTES: usize = 256 * 1024;
const MAX_PNG_CHUNKS: usize = 128;
const MAX_JPEG_SEGMENTS: usize = 64;
const MAX_BOX_DEPTH: usize = 8;

const EXR_MAGIC: [u8; 4] = [0x76, 0x2f, 0x31, 0x01];
const PNG_MAGIC: [u8; 8] = *b"\x89PNG\r\n\x1a\n";
const ISO_GAIN_MAP_PREFIX: &[u8] = b"urn:iso:std:iso:ts:21496:-1\0";
const XMP_PREFIX: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";

const TRANSFER_PQ: u8 = 16;
const TRANSFER_HLG: u8 = 18;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AvifColorMetadata {
    pub primaries: u16,
    pub transfer: u16,
    pub matrix: u16,
    pub full_range: bool,
    pub max_cll: Option<u16>,
    pub max_fall: Option<u16>,
    pub mdcv_primaries_xy: Option<[[u16; 2]; 3]>,
    pub mdcv_white_xy: Option<[u16; 2]>,
    pub mdcv_max_lum: Option<u32>,
    pub mdcv_min_lum: Option<u32>,
}

struct HeaderCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> HeaderCursor<'a> {
    const fn new(bytes: &'a [u8], pos: usize) -> Self {
        Self { bytes, pos }
    }

    fn skip_to_marker(&mut self) -> Option<u8> {
        while self.pos < self.bytes.len() && self.bytes[self.pos] != 0xff {
            self.pos += 1;
        }
        while self.pos < self.bytes.len() && self.bytes[self.pos] == 0xff {
            self.pos += 1;
        }
        let &marker = self.bytes.get(self.pos)?;
        self.pos += 1;
        Some(marker)
    }

    fn next_jpeg_segment(&mut self) -> Option<JpegSegment<'a>> {
        loop {
            let marker = self.skip_to_marker()?;
            if matches!(marker, 0xda | 0xd9) {
                return None;
            }
            if matches!(marker, 0xd0..=0xd8 | 0x01) {
                continue;
            }
            let len_bytes = self.bytes.get(self.pos..self.pos + 2)?;
            let seg_len = u16::from_be_bytes([len_bytes[0], len_bytes[1]]) as usize;
            if seg_len < 2 {
                return None;
            }
            let data_start = self.pos + 2;
            let data_end = data_start.checked_add(seg_len - 2)?;
            let payload = self.bytes.get(data_start..data_end)?;
            self.pos = data_end;
            return Some(JpegSegment { marker, payload });
        }
    }

    fn read_box_header(&self) -> Option<BoxHeader> {
        let hdr = self.bytes.get(self.pos..self.pos + 8)?;
        let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
        let kind = [hdr[4], hdr[5], hdr[6], hdr[7]];
        let (data_start, total_size) = match size32 {
            0 => (self.pos + 8, self.bytes.len().saturating_sub(self.pos)),
            1 => {
                let ext = self.bytes.get(self.pos + 8..self.pos + 16)?;
                let sz = u64::from_be_bytes(ext.try_into().ok()?);
                (self.pos + 16, usize::try_from(sz).ok()?)
            }
            n => (self.pos + 8, n),
        };
        let end = self.pos.checked_add(total_size)?.min(self.bytes.len());
        (end >= data_start).then_some(BoxHeader {
            kind,
            data_start,
            end,
        })
    }
}

#[derive(Clone, Copy)]
struct TransferCode(u16);

impl TransferCode {
    const fn is_hdr(self) -> bool {
        self.0 == TRANSFER_PQ as u16 || self.0 == TRANSFER_HLG as u16
    }
}

impl AvifColorMetadata {
    #[must_use]
    pub const fn is_hdr(self) -> bool {
        TransferCode(self.transfer).is_hdr()
    }
}

struct AvifScanState {
    meta: AvifColorMetadata,
    found_colr: bool,
}

impl AvifScanState {
    fn scan_boxes(&mut self, bytes: &[u8], depth: usize) {
        if depth >= MAX_BOX_DEPTH {
            return;
        }
        let mut cursor = HeaderCursor::new(bytes, 0);
        while cursor.pos + 8 <= bytes.len() {
            let Some(hdr) = cursor.read_box_header() else {
                break;
            };
            if hdr.end <= cursor.pos {
                break;
            }
            let payload = &bytes[hdr.data_start..hdr.end];
            match &hdr.kind {
                b"meta" if payload.len() >= 4 => self.scan_boxes(&payload[4..], depth + 1),
                b"iprp" | b"ipco" => self.scan_boxes(payload, depth + 1),
                b"colr" => self.parse_colr(payload),
                b"clli" => self.parse_clli(payload),
                b"mdcv" => self.parse_mdcv(payload),
                _ => {}
            }
            cursor.pos = hdr.end;
        }
    }

    fn parse_colr(&mut self, payload: &[u8]) {
        if payload.len() < 11 || &payload[0..4] != b"nclx" {
            return;
        }
        let transfer = TransferCode(u16::from_be_bytes([payload[6], payload[7]]));
        if self.found_colr && !transfer.is_hdr() {
            return;
        }
        self.meta.primaries = u16::from_be_bytes([payload[4], payload[5]]);
        self.meta.transfer = transfer.0;
        self.meta.matrix = u16::from_be_bytes([payload[8], payload[9]]);
        self.meta.full_range = (payload[10] & 0x80) != 0;
        self.found_colr = true;
    }

    fn parse_clli(&mut self, payload: &[u8]) {
        if payload.len() < 4 {
            return;
        }
        self.meta.max_cll = Some(u16::from_be_bytes([payload[0], payload[1]]));
        self.meta.max_fall = Some(u16::from_be_bytes([payload[2], payload[3]]));
    }

    fn parse_mdcv(&mut self, payload: &[u8]) {
        if payload.len() < 24 {
            return;
        }
        let u16_at = |idx: usize| u16::from_be_bytes([payload[idx], payload[idx + 1]]);
        let u32_at = |idx: usize| {
            u32::from_be_bytes([
                payload[idx],
                payload[idx + 1],
                payload[idx + 2],
                payload[idx + 3],
            ])
        };
        self.meta.mdcv_primaries_xy = Some([
            [u16_at(0), u16_at(2)],
            [u16_at(4), u16_at(6)],
            [u16_at(8), u16_at(10)],
        ]);
        self.meta.mdcv_white_xy = Some([u16_at(12), u16_at(14)]);
        self.meta.mdcv_max_lum = Some(u32_at(16));
        self.meta.mdcv_min_lum = Some(u32_at(20));
    }
}

#[derive(Clone, Copy)]
struct BoxHeader {
    kind: [u8; 4],
    data_start: usize,
    end: usize,
}

#[derive(Clone, Copy)]
struct JpegSegment<'a> {
    marker: u8,
    payload: &'a [u8],
}

struct PngHeaderProbe<'a>(&'a [u8]);

impl PngHeaderProbe<'_> {
    fn has_hdr_cicp(&self) -> bool {
        let mut pos = PNG_MAGIC.len();
        for _ in 0..MAX_PNG_CHUNKS {
            let Some(header) = self.0.get(pos..pos + 8) else {
                return false;
            };
            let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
            let kind = &header[4..8];
            if matches!(kind, b"IDAT" | b"PLTE" | b"IEND") {
                return false;
            }
            let data_start = pos + 8;
            let Some(next) = data_start.checked_add(len).and_then(|e| e.checked_add(4)) else {
                return false;
            };
            if kind == b"cICP" && len == 4 {
                return self
                    .0
                    .get(data_start + 1)
                    .is_some_and(|&tf| TransferCode(u16::from(tf)).is_hdr());
            }
            pos = next;
        }
        false
    }
}

struct JpegHeaderProbe<'a>(&'a [u8]);

impl JpegHeaderProbe<'_> {
    fn has_ultrahdr(&self) -> bool {
        let mut cursor = HeaderCursor::new(self.0, 2);
        for _ in 0..MAX_JPEG_SEGMENTS {
            let Some(seg) = cursor.next_jpeg_segment() else {
                return false;
            };
            if seg.is_ultrahdr() {
                return true;
            }
        }
        false
    }
}

impl JpegSegment<'_> {
    fn is_ultrahdr(self) -> bool {
        match self.marker {
            0xe1 => self.xmp_has_hdr_gain_map(),
            0xe2 => self.payload.starts_with(ISO_GAIN_MAP_PREFIX),
            _ => false,
        }
    }

    fn xmp_has_hdr_gain_map(self) -> bool {
        let Some(xml_bytes) = self.payload.strip_prefix(XMP_PREFIX) else {
            return false;
        };
        let Ok(xml) = std::str::from_utf8(xml_bytes) else {
            return false;
        };
        xml.contains("http://ns.adobe.com/hdr-gain-map/1.0/")
            || xml.contains("hdrgm:GainMapMax")
            || xml.contains("hdrgm:Version")
    }
}

struct ProbeSpec<'a> {
    path: &'a Path,
    limit: usize,
}

impl ProbeSpec<'_> {
    fn read(&self) -> std::io::Result<Vec<u8>> {
        let mut file = File::open(self.path)?;
        let mut buf = vec![0u8; self.limit];
        let mut total = 0;
        while total < self.limit {
            match file.read(&mut buf[total..]) {
                Ok(0) => break,
                Ok(n) => total += n,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
        buf.truncate(total);
        Ok(buf)
    }
}

#[must_use]
pub fn is_hdr_wallpaper_path(path: &Path) -> bool {
    let Ok(bytes) = (ProbeSpec {
        path,
        limit: MAX_HEADER_PROBE_BYTES,
    })
    .read() else {
        return false;
    };
    is_hdr_image_bytes(&bytes)
}

#[must_use]
pub fn is_hdr_image_bytes(bytes: &[u8]) -> bool {
    if bytes.starts_with(&EXR_MAGIC) {
        return true;
    }
    if bytes.starts_with(&PNG_MAGIC) {
        return PngHeaderProbe(bytes).has_hdr_cicp();
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return JpegHeaderProbe(bytes).has_ultrahdr();
    }
    if is_avif_header(bytes) {
        return parse_avif_color_metadata(bytes).is_some_and(AvifColorMetadata::is_hdr);
    }
    false
}

#[must_use]
pub fn is_avif_header(bytes: &[u8]) -> bool {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return false;
    }
    let box_size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let end = box_size.min(bytes.len());
    if end < 12 {
        return false;
    }
    if matches!(&bytes[8..12], b"avif" | b"avis") {
        return true;
    }
    bytes.get(16..end).is_some_and(|rest| {
        rest.as_chunks::<4>()
            .0
            .iter()
            .any(|b| matches!(b, b"avif" | b"avis"))
    })
}

#[must_use]
pub fn parse_avif_color_metadata(bytes: &[u8]) -> Option<AvifColorMetadata> {
    let mut state = AvifScanState {
        meta: AvifColorMetadata::default(),
        found_colr: false,
    };
    state.scan_boxes(bytes, 0);
    state.found_colr.then_some(state.meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len() + 12);
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&[0; 4]);
        out
    }

    #[test]
    fn detects_png_cicp_pq_and_hlg_only() {
        let mut pq = PNG_MAGIC.to_vec();
        pq.extend(png_chunk(b"IHDR", &[0; 13]));
        pq.extend(png_chunk(b"cICP", &[9, 16, 0, 1]));
        pq.extend(png_chunk(b"IDAT", &[]));
        assert!(is_hdr_image_bytes(&pq));

        let mut hlg = PNG_MAGIC.to_vec();
        hlg.extend(png_chunk(b"IHDR", &[0; 13]));
        hlg.extend(png_chunk(b"cICP", &[9, 18, 0, 1]));
        hlg.extend(png_chunk(b"IDAT", &[]));
        assert!(is_hdr_image_bytes(&hlg));

        let mut sdr = PNG_MAGIC.to_vec();
        sdr.extend(png_chunk(b"IHDR", &[0; 13]));
        sdr.extend(png_chunk(b"cICP", &[1, 13, 0, 1]));
        sdr.extend(png_chunk(b"IDAT", &[]));
        assert!(!is_hdr_image_bytes(&sdr));
    }

    #[test]
    fn detects_exr_and_ultrahdr_jpeg_headers() {
        assert!(is_hdr_image_bytes(&[0x76, 0x2f, 0x31, 0x01, 2, 0, 0, 0]));

        let xmp = b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta xmlns:hdrgm=\"http://ns.adobe.com/hdr-gain-map/1.0/\"/>";
        let mut jpg = vec![0xff, 0xd8, 0xff, 0xe1];
        jpg.extend_from_slice(&((xmp.len() + 2) as u16).to_be_bytes());
        jpg.extend_from_slice(xmp);
        jpg.extend_from_slice(&[0xff, 0xda, 0x00, 0x02]);
        assert!(is_hdr_image_bytes(&jpg));

        let iso = b"urn:iso:std:iso:ts:21496:-1\0\x00\x00";
        let mut jpg_iso = vec![0xff, 0xd8, 0xff, 0xe2];
        jpg_iso.extend_from_slice(&((iso.len() + 2) as u16).to_be_bytes());
        jpg_iso.extend_from_slice(iso);
        jpg_iso.extend_from_slice(&[0xff, 0xda, 0x00, 0x02]);
        assert!(is_hdr_image_bytes(&jpg_iso));

        let plain_jpg = [0xff, 0xd8, 0xff, 0xe0, 0x00, 0x02, 0xff, 0xda];
        assert!(!is_hdr_image_bytes(&plain_jpg));
    }

    #[test]
    fn parses_avif_nclx_clli_and_mdcv_boxes() {
        fn make_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(8 + payload.len());
            out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(payload);
            out
        }
        let colr = make_box(b"colr", &[b'n', b'c', b'l', b'x', 0, 9, 0, 16, 0, 9, 0x80]);
        let clli = make_box(b"clli", &[0x03, 0xe8, 0x01, 0x90]);
        let mut ipco_payload = Vec::new();
        ipco_payload.extend(colr);
        ipco_payload.extend(clli);
        let ipco = make_box(b"ipco", &ipco_payload);
        let iprp = make_box(b"iprp", &ipco);
        let mut meta_payload = vec![0, 0, 0, 0];
        meta_payload.extend(iprp);
        let meta = make_box(b"meta", &meta_payload);
        let ftyp = make_box(b"ftyp", b"avif\0\0\0\0mif1avif");
        let mut avif = Vec::new();
        avif.extend(ftyp);
        avif.extend(meta);
        assert!(is_hdr_image_bytes(&avif));
        let parsed = parse_avif_color_metadata(&avif).expect("avif colr");
        assert_eq!(parsed.primaries, 9);
        assert_eq!(parsed.transfer, 16);
        assert!(parsed.full_range);
        assert_eq!(parsed.max_cll, Some(1000));
        assert_eq!(parsed.max_fall, Some(400));
    }

    #[test]
    fn is_avif_header_requires_avif_brand_for_generic_containers() {
        fn make_ftyp(major: &[u8; 4], compat: &[u8]) -> Vec<u8> {
            let len = 16 + compat.len();
            let mut out = Vec::with_capacity(len);
            out.extend_from_slice(&(len as u32).to_be_bytes());
            out.extend_from_slice(b"ftyp");
            out.extend_from_slice(major);
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(compat);
            out
        }
        assert!(is_avif_header(&make_ftyp(b"avif", b"mif1")));
        assert!(is_avif_header(&make_ftyp(b"avis", b"mif1")));
        assert!(is_avif_header(&make_ftyp(b"mif1", b"miafavif")));
        assert!(is_avif_header(&make_ftyp(b"miaf", b"avis")));
        assert!(is_avif_header(&make_ftyp(b"msf1", b"mif1avif")));
        assert!(!is_avif_header(&make_ftyp(b"mif1", b"heicheix")));
        assert!(!is_avif_header(&make_ftyp(b"miaf", b"heic")));
        assert!(!is_avif_header(&make_ftyp(b"msf1", b"hevc")));
    }
}
