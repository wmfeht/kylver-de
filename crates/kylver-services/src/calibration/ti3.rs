// SPDX-License-Identifier: MIT

use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use kylver_core::hdr::{
    BT2020_PRIMARIES, ColorPrimaries, D65_WHITE, PQ_MAX_NITS, REC709_PRIMARIES,
    bradford_adapt_xyz_matrix, decode_sdr_eotf_scalar, mul_mat3, pq_to_linear,
    primaries_to_xyz_matrix,
};
use kylver_tokens::hdr::SdrEotfMode;

use super::CalibrationError;

const ICC_HEADER_BYTES: usize = 128;
const ICC_VERSION_2_4: u32 = 0x0240_0000;
const TRC_TABLE_ENTRIES: usize = 4096;
const D50_WHITE_XYZ: [f32; 3] = [0.9642, 1.0, 0.8249];
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq)]
pub struct Ti3Sample {
    pub rgb: [f32; 3],
    pub xyz: [f32; 3],
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ti3Document {
    pub descriptor: String,
    pub originator: String,
    pub luminance_xyz_cdm2: [f32; 3],
    pub samples: Vec<Ti3Sample>,
}

impl Ti3Document {
    #[must_use]
    pub fn new(luminance_xyz_cdm2: [f32; 3], samples: Vec<Ti3Sample>) -> Self {
        Self {
            descriptor: "Argyll Calibration Target chart information 3".to_owned(),
            originator: "kylver-de".to_owned(),
            luminance_xyz_cdm2,
            samples,
        }
    }
}

pub fn format_ti3(doc: &Ti3Document) -> Result<String, CalibrationError> {
    validate_ti3_doc(doc)?;
    let mut out = String::with_capacity(doc.samples.len() * 64 + 256);
    let _ = writeln!(out, "CTI3");
    let _ = writeln!(out, "DESCRIPTOR \"{}\"", sanitize_quoted(&doc.descriptor));
    let _ = writeln!(out, "ORIGINATOR \"{}\"", sanitize_quoted(&doc.originator));
    let _ = writeln!(out, "DEVICE_CLASS \"DISPLAY\"");
    let _ = writeln!(out, "COLOR_REP \"RGB_XYZ\"");
    let _ = writeln!(
        out,
        "LUMINANCE_XYZ_CDM2 \"{:.6} {:.6} {:.6}\"",
        doc.luminance_xyz_cdm2[0], doc.luminance_xyz_cdm2[1], doc.luminance_xyz_cdm2[2]
    );
    let _ = writeln!(out, "NUMBER_OF_FIELDS 7");
    let _ = writeln!(out, "BEGIN_DATA_FORMAT");
    let _ = writeln!(out, "SAMPLE_ID RGB_R RGB_G RGB_B XYZ_X XYZ_Y XYZ_Z");
    let _ = writeln!(out, "END_DATA_FORMAT");
    let _ = writeln!(out, "NUMBER_OF_SETS {}", doc.samples.len());
    let _ = writeln!(out, "BEGIN_DATA");
    for (idx, sample) in doc.samples.iter().enumerate() {
        let _ = writeln!(
            out,
            "{} {:.6} {:.6} {:.6} {:.6} {:.6} {:.6}",
            idx + 1,
            sample.rgb[0] * 100.0,
            sample.rgb[1] * 100.0,
            sample.rgb[2] * 100.0,
            sample.xyz[0],
            sample.xyz[1],
            sample.xyz[2]
        );
    }
    let _ = writeln!(out, "END_DATA");
    Ok(out)
}

pub fn write_ti3(path: &Path, doc: &Ti3Document) -> Result<(), CalibrationError> {
    let text = format_ti3(doc)?;
    write_file_atomic(path, text.as_bytes())
}

fn validate_ti3_doc(doc: &Ti3Document) -> Result<(), CalibrationError> {
    if doc.samples.is_empty() {
        return Err(CalibrationError::InvalidInput(
            "ti3 sample list must not be empty".to_owned(),
        ));
    }
    let lum = doc.luminance_xyz_cdm2;
    if !lum.iter().all(|v| v.is_finite()) || lum[1] <= 0.0 {
        return Err(CalibrationError::InvalidInput(
            "LUMINANCE_XYZ_CDM2 must be finite with positive Y".to_owned(),
        ));
    }
    for (idx, sample) in doc.samples.iter().enumerate() {
        if !sample
            .rgb
            .iter()
            .all(|&c| c.is_finite() && (0.0..=1.0).contains(&c))
        {
            return Err(CalibrationError::InvalidInput(format!(
                "ti3 sample {} RGB must be finite in 0.0..=1.0",
                idx + 1
            )));
        }
        if !sample.xyz.iter().all(|v| v.is_finite()) {
            return Err(CalibrationError::InvalidInput(format!(
                "ti3 sample {} XYZ must be finite",
                idx + 1
            )));
        }
    }
    Ok(())
}

fn sanitize_quoted(input: &str) -> String {
    input
        .chars()
        .map(|ch| match ch {
            '"' | '\n' | '\r' => ' ',
            other => other,
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SyntheticSourceProfile {
    Rec2020St2084Pq { peak_nits: f32 },
    Srgb,
    Rec709Gamma22,
}

impl SyntheticSourceProfile {
    #[must_use]
    pub const fn default_filename(self) -> &'static str {
        match self {
            Self::Rec2020St2084Pq { .. } => "Rec2020_ST2084_PQ.icm",
            Self::Srgb => "sRGB.icm",
            Self::Rec709Gamma22 => "Rec709_Gamma22.icm",
        }
    }
}

pub fn build_synthetic_icc(profile: SyntheticSourceProfile) -> Result<Vec<u8>, CalibrationError> {
    let spec = profile_spec(profile)?;
    let rgb_to_xyz_d50 = primaries_to_d50_matrix(spec.primaries);
    let r_xyz = [
        rgb_to_xyz_d50[0][0],
        rgb_to_xyz_d50[1][0],
        rgb_to_xyz_d50[2][0],
    ];
    let g_xyz = [
        rgb_to_xyz_d50[0][1],
        rgb_to_xyz_d50[1][1],
        rgb_to_xyz_d50[2][1],
    ];
    let b_xyz = [
        rgb_to_xyz_d50[0][2],
        rgb_to_xyz_d50[1][2],
        rgb_to_xyz_d50[2][2],
    ];

    let desc_tag = encode_desc_tag(spec.description);
    let cprt_tag = encode_text_tag("SPDX-License-Identifier: MIT");
    // Media white point is unadapted D65 so collink -ia targets 6504K rather than PCS D50.
    let wtpt_tag = encode_xyz_tag(d65_white_xyz());
    let bkpt_tag = encode_xyz_tag([0.0, 0.0, 0.0]);
    let lumi_tag = encode_xyz_tag([0.0, spec.lumi_nits, 0.0]);
    let r_tag = encode_xyz_tag(r_xyz);
    let g_tag = encode_xyz_tag(g_xyz);
    let b_tag = encode_xyz_tag(b_xyz);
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

    let mut body = Vec::new();
    let mut table: Vec<([u8; 4], u32, u32)> = Vec::with_capacity(11);
    let data_start = ICC_HEADER_BYTES + 4 + 11 * 12;
    let mut trc_entry = (0_u32, 0_u32);

    for (sig, payload) in unique_tags {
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
    let mut bytes = Vec::with_capacity(total_size as usize);
    write_icc_header(&mut bytes, total_size);
    bytes.extend_from_slice(&(table.len() as u32).to_be_bytes());
    for (sig, offset, size) in table {
        bytes.extend_from_slice(&sig);
        bytes.extend_from_slice(&offset.to_be_bytes());
        bytes.extend_from_slice(&size.to_be_bytes());
    }
    bytes.extend_from_slice(&body);
    Ok(bytes)
}

pub fn write_synthetic_icc(
    path: &Path,
    profile: SyntheticSourceProfile,
) -> Result<(), CalibrationError> {
    let bytes = build_synthetic_icc(profile)?;
    write_file_atomic(path, &bytes)
}

struct ProfileSpec {
    description: &'static str,
    primaries: ColorPrimaries,
    lumi_nits: f32,
    trc: Vec<u16>,
}

fn profile_spec(profile: SyntheticSourceProfile) -> Result<ProfileSpec, CalibrationError> {
    match profile {
        SyntheticSourceProfile::Rec2020St2084Pq { peak_nits } => {
            if !is_valid_pq_peak_nits(peak_nits) {
                return Err(CalibrationError::InvalidInput(format!(
                    "PQ synthetic ICC peak_nits must be finite and in (0, {PQ_MAX_NITS}]"
                )));
            }
            let scale = PQ_MAX_NITS / peak_nits;
            let trc = build_trc_table(|v| (pq_to_linear(v) * scale).clamp(0.0, 1.0));
            Ok(ProfileSpec {
                description: "Rec.2020 ST 2084 PQ",
                primaries: BT2020_PRIMARIES,
                lumi_nits: peak_nits,
                trc,
            })
        }
        SyntheticSourceProfile::Srgb => Ok(ProfileSpec {
            description: "sRGB IEC 61966-2-1",
            primaries: REC709_PRIMARIES,
            lumi_nits: 100.0,
            trc: build_trc_table(|v| decode_sdr_eotf_scalar(v, SdrEotfMode::SrgbPiecewise)),
        }),
        SyntheticSourceProfile::Rec709Gamma22 => Ok(ProfileSpec {
            description: "Rec.709 Gamma 2.2",
            primaries: REC709_PRIMARIES,
            lumi_nits: 100.0,
            trc: build_trc_table(|v| decode_sdr_eotf_scalar(v, SdrEotfMode::Gamma22)),
        }),
    }
}

fn is_valid_pq_peak_nits(peak_nits: f32) -> bool {
    if !peak_nits.is_finite() {
        return false;
    }
    peak_nits > 0.0 && peak_nits <= PQ_MAX_NITS
}

fn d65_white_xyz() -> [f32; 3] {
    [
        D65_WHITE.x / D65_WHITE.y,
        1.0,
        (1.0 - D65_WHITE.x - D65_WHITE.y) / D65_WHITE.y,
    ]
}

fn primaries_to_d50_matrix(primaries: ColorPrimaries) -> [[f32; 3]; 3] {
    let adapt = bradford_adapt_xyz_matrix(d65_white_xyz(), D50_WHITE_XYZ);
    mul_mat3(adapt, primaries_to_xyz_matrix(primaries))
}

fn build_trc_table(eval: impl Fn(f32) -> f32) -> Vec<u16> {
    let denom = (TRC_TABLE_ENTRIES - 1) as f32;
    (0..TRC_TABLE_ENTRIES)
        .map(|i| {
            let y = eval(i as f32 / denom).clamp(0.0, 1.0);
            (y * 65535.0).round() as u16
        })
        .collect()
}

fn write_icc_header(out: &mut Vec<u8>, total_size: u32) {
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
    // Empty Unicode and ScriptCode fields required by ICC v2 textDescriptionType.
    out.extend_from_slice(&[0_u8; 78]);
    out
}

fn s15fixed16(val: f32) -> [u8; 4] {
    let clamped = val.clamp(-32768.0, 32767.999);
    ((f64::from(clamped) * 65536.0).round() as i32).to_be_bytes()
}

fn pad_to_4(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), CalibrationError> {
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let (parent, tmp_path) = atomic_parent_and_tmp_path(path, seq)?;
    fs::create_dir_all(&parent).map_err(|err| CalibrationError::Io(err.to_string()))?;
    let write_res = (|| {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&tmp_path, path)
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(CalibrationError::Io(err.to_string()));
    }
    Ok(())
}

pub(crate) fn atomic_parent_and_tmp_path(
    path: &Path,
    seq: u64,
) -> Result<(PathBuf, PathBuf), CalibrationError> {
    let raw_parent = path.parent().ok_or_else(|| {
        CalibrationError::InvalidInput(format!("path '{}' has no parent directory", path.display()))
    })?;
    let parent = if raw_parent.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        raw_parent.to_path_buf()
    };
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("artifact");
    let tmp_path = parent.join(format!(".{name}.tmp.{}.{seq}", std::process::id()));
    Ok((parent, tmp_path))
}
