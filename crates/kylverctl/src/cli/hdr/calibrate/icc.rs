// SPDX-License-Identifier: MIT

use std::path::Path;

use super::{LINEAR_BT2020_MAX_NITS, pq_to_nits, write_bytes_atomic};

const ICC_HEADER_BYTES: usize = 128;
const ICC_VERSION_2_4: u32 = 0x0240_0000;
const TRC_TABLE_ENTRIES: usize = 4096;
const D50_WHITE_XYZ: [f32; 3] = [0.9642, 1.0, 0.8249];
const D65_WHITE_XYZ: [f32; 3] = [0.950_454_7, 1.0, 1.089_050_3];

// Bradford D65 -> D50 adapted primary matrices matching ArgyllCMS reference ICC profiles.
const BT2020_D50_XYZ: [[f32; 3]; 3] = [
    [0.673_477_2, 0.279_037_5, -0.001_937_9],
    [0.165_679_9, 0.675_354, 0.029_983_5],
    [0.125_045_8, 0.045_608_5, 0.796_859_7],
];

const REC709_D50_XYZ: [[f32; 3]; 3] = [
    [0.436_074_7, 0.222_504_5, 0.013_932_2],
    [0.385_064_9, 0.716_878_6, 0.097_104_5],
    [0.143_080_4, 0.060_616_9, 0.714_173_3],
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SyntheticIccKind {
    Hdr10Pq { peak_nits: f32 },
    SdrSrgb,
}

struct IccSpec {
    description: &'static str,
    primaries_d50: [[f32; 3]; 3],
    lumi_nits: f32,
    trc: Vec<u16>,
}

pub fn write_synthetic_source_icc(path: &Path, kind: SyntheticIccKind) -> Result<(), String> {
    let bytes = build_synthetic_source_icc(kind)?;
    write_bytes_atomic(path, &bytes)
}

pub fn build_synthetic_source_icc(kind: SyntheticIccKind) -> Result<Vec<u8>, String> {
    let spec = build_spec(kind)?;
    let desc_tag = encode_desc_tag(spec.description);
    let cprt_tag = encode_text_tag("SPDX-License-Identifier: MIT");
    // Unadapted D65 media white ensures collink -ia targets D65 rather than PCS D50.
    let wtpt_tag = encode_xyz_tag(D65_WHITE_XYZ);
    let bkpt_tag = encode_xyz_tag([0.0, 0.0, 0.0]);
    let lumi_tag = encode_xyz_tag([0.0, spec.lumi_nits, 0.0]);
    let r_tag = encode_xyz_tag(spec.primaries_d50[0]);
    let g_tag = encode_xyz_tag(spec.primaries_d50[1]);
    let b_tag = encode_xyz_tag(spec.primaries_d50[2]);
    let trc_tag = encode_curv_tag(&spec.trc);

    let unique_tags: [([u8; 4], &[u8]); 9] = [
        (*b"desc", &desc_tag),
        (*b"cprt", &cprt_tag),
        (*b"wtpt", &wtpt_tag),
        (*b"bkpt", &bkpt_tag),
        (*b"lumi", &lumi_tag),
        (*b"rXYZ", &r_tag),
        (*b"gXYZ", &g_tag),
        (*b"bXYZ", &b_tag),
        (*b"rTRC", &trc_tag),
    ];
    Ok(assemble_icc(&unique_tags))
}

fn is_valid_pq_peak_nits(peak_nits: f32) -> bool {
    if !peak_nits.is_finite() {
        return false;
    }
    peak_nits > 0.0 && peak_nits <= LINEAR_BT2020_MAX_NITS
}

fn build_spec(kind: SyntheticIccKind) -> Result<IccSpec, String> {
    match kind {
        SyntheticIccKind::Hdr10Pq { peak_nits } => {
            if !is_valid_pq_peak_nits(peak_nits) {
                return Err(format!(
                    "synthetic PQ ICC peak_nits must be finite in (0, {LINEAR_BT2020_MAX_NITS}], got {peak_nits}"
                ));
            }
            let trc = build_trc_table(|v| (pq_to_nits(v) / peak_nits).clamp(0.0, 1.0));
            Ok(IccSpec {
                description: "Rec.2020 ST 2084 PQ (D65)",
                primaries_d50: BT2020_D50_XYZ,
                lumi_nits: peak_nits,
                trc,
            })
        }
        SyntheticIccKind::SdrSrgb => Ok(IccSpec {
            description: "sRGB IEC 61966-2-1",
            primaries_d50: REC709_D50_XYZ,
            lumi_nits: 100.0,
            trc: build_trc_table(srgb_eotf),
        }),
    }
}

fn assemble_icc(unique_tags: &[([u8; 4], &[u8]); 9]) -> Vec<u8> {
    let mut body = Vec::new();
    let mut table: Vec<([u8; 4], u32, u32)> = Vec::with_capacity(11);
    let data_start = ICC_HEADER_BYTES + 4 + 11 * 12;
    let mut trc_entry = (0_u32, 0_u32);

    for &(sig, payload) in unique_tags {
        let offset = (data_start + body.len()) as u32;
        let size = payload.len() as u32;
        body.extend_from_slice(payload);
        pad_to_4(&mut body);
        table.push((sig, offset, size));
        if sig == *b"rTRC" {
            trc_entry = (offset, size);
        }
    }
    table.push((*b"gTRC", trc_entry.0, trc_entry.1));
    table.push((*b"bTRC", trc_entry.0, trc_entry.1));

    let total_size = (data_start + body.len()) as u32;
    let mut out = Vec::with_capacity(total_size as usize);
    write_header(&mut out, total_size);
    out.extend_from_slice(&(table.len() as u32).to_be_bytes());
    for (sig, offset, size) in table {
        out.extend_from_slice(&sig);
        out.extend_from_slice(&offset.to_be_bytes());
        out.extend_from_slice(&size.to_be_bytes());
    }
    out.extend_from_slice(&body);
    out
}

fn write_header(out: &mut Vec<u8>, total_size: u32) {
    let mut header = [0_u8; ICC_HEADER_BYTES];
    header[0..4].copy_from_slice(&total_size.to_be_bytes());
    header[4..8].copy_from_slice(b"    ");
    header[8..12].copy_from_slice(&ICC_VERSION_2_4.to_be_bytes());
    header[12..16].copy_from_slice(b"mntr");
    header[16..20].copy_from_slice(b"RGB ");
    header[20..24].copy_from_slice(b"XYZ ");
    header[24..26].copy_from_slice(&2026_u16.to_be_bytes());
    header[26..28].copy_from_slice(&1_u16.to_be_bytes());
    header[28..30].copy_from_slice(&1_u16.to_be_bytes());
    header[36..40].copy_from_slice(b"acsp");
    header[68..72].copy_from_slice(&s15fixed16(D50_WHITE_XYZ[0]));
    header[72..76].copy_from_slice(&s15fixed16(D50_WHITE_XYZ[1]));
    header[76..80].copy_from_slice(&s15fixed16(D50_WHITE_XYZ[2]));
    header[80..84].copy_from_slice(b"KYLV");
    out.extend_from_slice(&header);
}

fn build_trc_table(eval: impl Fn(f32) -> f32) -> Vec<u16> {
    let denom = (TRC_TABLE_ENTRIES - 1) as f32;
    (0..TRC_TABLE_ENTRIES)
        .map(|i| {
            let y = eval(i as f32 / denom).clamp(0.0, 1.0);
            (y * 65_535.0).round() as u16
        })
        .collect()
}

fn srgb_eotf(v: f32) -> f32 {
    let x = v.clamp(0.0, 1.0);
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

fn encode_xyz_tag(xyz: [f32; 3]) -> Vec<u8> {
    let mut out = Vec::with_capacity(20);
    out.extend_from_slice(b"XYZ ");
    out.extend_from_slice(&0_u32.to_be_bytes());
    out.extend_from_slice(&s15fixed16(xyz[0]));
    out.extend_from_slice(&s15fixed16(xyz[1]));
    out.extend_from_slice(&s15fixed16(xyz[2]));
    out
}

fn encode_curv_tag(entries: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + entries.len() * 2);
    out.extend_from_slice(b"curv");
    out.extend_from_slice(&0_u32.to_be_bytes());
    out.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    for &entry in entries {
        out.extend_from_slice(&entry.to_be_bytes());
    }
    out
}

fn encode_text_tag(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + text.len());
    out.extend_from_slice(b"text");
    out.extend_from_slice(&0_u32.to_be_bytes());
    out.extend_from_slice(text.as_bytes());
    out.push(0);
    out
}

fn encode_desc_tag(text: &str) -> Vec<u8> {
    let ascii_len = (text.len() + 1) as u32;
    let mut out = Vec::with_capacity(90 + text.len());
    out.extend_from_slice(b"desc");
    out.extend_from_slice(&0_u32.to_be_bytes());
    out.extend_from_slice(&ascii_len.to_be_bytes());
    out.extend_from_slice(text.as_bytes());
    out.push(0);
    out.extend_from_slice(&[0_u8; 78]);
    out
}

fn s15fixed16(val: f32) -> [u8; 4] {
    let clamped = val.clamp(-32_768.0, 32_767.999);
    ((f64::from(clamped) * 65_536.0).round() as i32).to_be_bytes()
}

fn pad_to_4(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}
