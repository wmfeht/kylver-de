// SPDX-License-Identifier: MIT

use std::fmt;

use super::color::{
    BT2020_PRIMARIES, D65_WHITE, PQ_MAX_NITS, invert_mat3, linear_to_pq, mul_mat3_vec3,
    primaries_to_xyz_matrix, xy_to_xyz,
};

pub const MAX_CUBE_FILE_BYTES: usize = 16 * 1024 * 1024;
pub const MIN_LUT_1D_SIZE: usize = 2;
pub const MAX_LUT_1D_SIZE: usize = 4096;
pub const MIN_LUT_3D_SIZE: usize = 17;
pub const MAX_LUT_3D_SIZE: usize = 65;
pub const MIN_DOMAIN_SPAN: f32 = 1e-6;

#[cfg(test)]
const MIN_LUT_3D_SIZE_TEST: usize = 2;
const F16_ONE_BITS: u16 = 0x3c00;
const CIE_EPSILON: f64 = 216.0 / 24389.0;
const CIE_KAPPA: f64 = 24389.0 / 27.0;
const POW_25_7: f64 = 6_103_515_625.0;
const BT2124_SCALE: f64 = 720.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CubeOutputBounds {
    DisplayEncoded,
    LinearHdr { max_value: f32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CubeParseError {
    FileTooLarge {
        bytes: usize,
        max_bytes: usize,
    },
    InvalidOutputBound,
    InvalidKeyword {
        line: usize,
        keyword: String,
    },
    DuplicateKeyword {
        line: usize,
        keyword: &'static str,
    },
    HeaderAfterData {
        line: usize,
        keyword: &'static str,
    },
    InvalidTableOrder {
        line: usize,
    },
    InvalidLut1dSize {
        line: usize,
        value: String,
    },
    InvalidLut3dSize {
        line: usize,
        value: String,
    },
    InvalidDomain {
        line: usize,
        keyword: &'static str,
    },
    NonMonotonicDomain {
        axis: usize,
    },
    MissingLut3dSize,
    InvalidEntry {
        line: usize,
    },
    NonFiniteValue {
        line: usize,
    },
    TrailingData {
        line: usize,
    },
    EntryCountMismatch {
        table: &'static str,
        expected: usize,
        actual: usize,
    },
}

impl fmt::Display for CubeParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FileTooLarge { bytes, max_bytes } => {
                write!(f, ".cube file size {bytes} bytes exceeds limit {max_bytes}")
            }
            Self::InvalidOutputBound => f.write_str("invalid linear HDR LUT upper bound"),
            Self::InvalidKeyword { line, keyword } => {
                write!(f, "line {line}: unrecognized keyword '{keyword}'")
            }
            Self::DuplicateKeyword { line, keyword } => {
                write!(f, "line {line}: duplicate keyword '{keyword}'")
            }
            Self::HeaderAfterData { line, keyword } => {
                write!(f, "line {line}: keyword '{keyword}' appeared after data")
            }
            Self::InvalidTableOrder { line } => {
                write!(
                    f,
                    "line {line}: LUT_1D_SIZE must precede LUT_3D_SIZE in combined files"
                )
            }
            Self::InvalidLut1dSize { line, value } => {
                write!(f, "line {line}: invalid LUT_1D_SIZE '{value}'")
            }
            Self::InvalidLut3dSize { line, value } => {
                write!(f, "line {line}: invalid LUT_3D_SIZE '{value}'")
            }
            Self::InvalidDomain { line, keyword } => {
                write!(f, "line {line}: invalid {keyword} triplet")
            }
            Self::NonMonotonicDomain { axis } => {
                write!(
                    f,
                    "domain axis {axis} must satisfy max > min + {MIN_DOMAIN_SPAN}"
                )
            }
            Self::MissingLut3dSize => f.write_str("missing required LUT_3D_SIZE declaration"),
            Self::InvalidEntry { line } => write!(f, "line {line}: expected 3 numeric channels"),
            Self::NonFiniteValue { line } => write!(f, "line {line}: non-finite value rejected"),
            Self::TrailingData { line } => write!(f, "line {line}: unexpected trailing data"),
            Self::EntryCountMismatch {
                table,
                expected,
                actual,
            } => {
                write!(f, "{table} expected {expected} entries, found {actual}")
            }
        }
    }
}

impl std::error::Error for CubeParseError {}

#[derive(Debug, Clone, PartialEq)]
pub struct CubeLut {
    title: Option<String>,
    domain_min: [f32; 3],
    domain_max: [f32; 3],
    shaper_1d_size: usize,
    shaper_1d: Vec<[f32; 3]>,
    lut_3d_size: usize,
    data_3d: Vec<[f32; 3]>,
}

pub struct CubeLutParts {
    pub title: Option<String>,
    pub domain_min: [f32; 3],
    pub domain_max: [f32; 3],
    pub shaper_1d: Vec<[f32; 3]>,
    pub lut_3d_size: usize,
    pub data_3d: Vec<[f32; 3]>,
}

fn validate_lut_parts_sizes(parts: &CubeLutParts) -> Result<(), CubeParseError> {
    if !(MIN_LUT_3D_SIZE..=MAX_LUT_3D_SIZE).contains(&parts.lut_3d_size) {
        return Err(CubeParseError::InvalidLut3dSize {
            line: 0,
            value: parts.lut_3d_size.to_string(),
        });
    }
    let expected_3d = parts.lut_3d_size * parts.lut_3d_size * parts.lut_3d_size;
    if parts.data_3d.len() != expected_3d {
        return Err(CubeParseError::EntryCountMismatch {
            table: "3D LUT",
            expected: expected_3d,
            actual: parts.data_3d.len(),
        });
    }
    let bad_shaper = !parts.shaper_1d.is_empty()
        && !(MIN_LUT_1D_SIZE..=MAX_LUT_1D_SIZE).contains(&parts.shaper_1d.len());
    if bad_shaper {
        return Err(CubeParseError::InvalidLut1dSize {
            line: 0,
            value: parts.shaper_1d.len().to_string(),
        });
    }
    Ok(())
}

fn validate_lut_domain_bounds(min: [f32; 3], max: [f32; 3]) -> Result<(), CubeParseError> {
    for axis in 0..3 {
        let valid = min[axis].is_finite()
            && max[axis].is_finite()
            && max[axis] > min[axis] + MIN_DOMAIN_SPAN;
        if !valid {
            return Err(CubeParseError::NonMonotonicDomain { axis });
        }
    }
    Ok(())
}

impl CubeLut {
    pub fn from_parts(parts: CubeLutParts) -> Result<Self, CubeParseError> {
        validate_lut_parts_sizes(&parts)?;
        validate_lut_domain_bounds(parts.domain_min, parts.domain_max)?;
        if parts
            .shaper_1d
            .iter()
            .chain(parts.data_3d.iter())
            .flatten()
            .any(|v| !v.is_finite())
        {
            return Err(CubeParseError::NonFiniteValue { line: 0 });
        }
        Ok(Self {
            title: parts.title,
            domain_min: parts.domain_min,
            domain_max: parts.domain_max,
            shaper_1d_size: parts.shaper_1d.len(),
            shaper_1d: parts.shaper_1d,
            lut_3d_size: parts.lut_3d_size,
            data_3d: parts.data_3d,
        })
    }

    #[must_use]
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    #[must_use]
    pub const fn domain_min(&self) -> [f32; 3] {
        self.domain_min
    }

    #[must_use]
    pub const fn domain_max(&self) -> [f32; 3] {
        self.domain_max
    }

    #[must_use]
    pub fn domain_span(&self) -> [f32; 3] {
        [
            self.domain_max[0] - self.domain_min[0],
            self.domain_max[1] - self.domain_min[1],
            self.domain_max[2] - self.domain_min[2],
        ]
    }

    #[must_use]
    pub const fn shaper_1d_size(&self) -> usize {
        self.shaper_1d_size
    }

    #[must_use]
    pub fn shaper_1d(&self) -> &[[f32; 3]] {
        &self.shaper_1d
    }

    #[must_use]
    pub const fn lut_3d_size(&self) -> usize {
        self.lut_3d_size
    }

    #[must_use]
    pub fn data_3d(&self) -> &[[f32; 3]] {
        &self.data_3d
    }

    #[must_use]
    pub const fn index_3d(size: usize, r: usize, g: usize, b: usize) -> usize {
        (b * size + g) * size + r
    }

    #[must_use]
    pub fn entry_3d(&self, r: usize, g: usize, b: usize) -> Option<[f32; 3]> {
        if r.max(g).max(b) >= self.lut_3d_size {
            return None;
        }
        self.data_3d
            .get(Self::index_3d(self.lut_3d_size, r, g, b))
            .copied()
    }

    #[must_use]
    pub fn sample(&self, rgb: [f32; 3], tetrahedral: bool) -> [f32; 3] {
        let u1 = self.apply_shaper_domain(rgb);
        if tetrahedral {
            self.sample_tetrahedral(u1)
        } else {
            self.sample_trilinear(u1)
        }
    }

    fn apply_shaper_domain(&self, rgb: [f32; 3]) -> [f32; 3] {
        let dmin = self.domain_min;
        let dspan = self.domain_span();
        let norm = [
            clamp01_finite((rgb[0] - dmin[0]) / dspan[0].max(1e-6)),
            clamp01_finite((rgb[1] - dmin[1]) / dspan[1].max(1e-6)),
            clamp01_finite((rgb[2] - dmin[2]) / dspan[2].max(1e-6)),
        ];
        if self.shaper_1d.len() <= 1 {
            return norm;
        }
        let max_idx = self.shaper_1d.len() - 1;
        let sample_ch = |v: f32, ch: usize| {
            let p = v * (max_idx as f32);
            let i0 = (p.floor() as usize).min(max_idx);
            let i1 = (i0 + 1).min(max_idx);
            let f = p - (i0 as f32);
            let a = self.shaper_1d[i0][ch];
            let b = self.shaper_1d[i1][ch];
            clamp01_finite(a + f * (b - a))
        };
        [
            sample_ch(norm[0], 0),
            sample_ch(norm[1], 1),
            sample_ch(norm[2], 2),
        ]
    }

    fn lut_texel(&self, r: usize, g: usize, b: usize) -> [f32; 3] {
        self.entry_3d(r, g, b).unwrap_or([0.0; 3])
    }

    fn sample_trilinear(&self, u1: [f32; 3]) -> [f32; 3] {
        let max_idx = self.lut_3d_size.saturating_sub(1);
        if max_idx == 0 {
            return self.lut_texel(0, 0, 0);
        }
        let [(r0, r1, fr), (g0, g1, fg), (b0, b1, fb)] = lut_lattice_coords(u1, max_idx);
        let lerp3 = |a: [f32; 3], b: [f32; 3], t: f32| {
            [
                a[0] + t * (b[0] - a[0]),
                a[1] + t * (b[1] - a[1]),
                a[2] + t * (b[2] - a[2]),
            ]
        };
        let c00 = lerp3(self.lut_texel(r0, g0, b0), self.lut_texel(r1, g0, b0), fr);
        let c10 = lerp3(self.lut_texel(r0, g1, b0), self.lut_texel(r1, g1, b0), fr);
        let c01 = lerp3(self.lut_texel(r0, g0, b1), self.lut_texel(r1, g0, b1), fr);
        let c11 = lerp3(self.lut_texel(r0, g1, b1), self.lut_texel(r1, g1, b1), fr);
        lerp3(lerp3(c00, c10, fg), lerp3(c01, c11, fg), fb)
    }

    fn sample_tetrahedral(&self, u1: [f32; 3]) -> [f32; 3] {
        let max_idx = self.lut_3d_size.saturating_sub(1);
        if max_idx == 0 {
            return self.lut_texel(0, 0, 0);
        }
        let [(r0, r1, fr), (g0, g1, fg), (b0, b1, fb)] = lut_lattice_coords(u1, max_idx);
        let lo = [r0, g0, b0];
        let hi = [r1, g1, b1];
        let mut order = [(0_usize, fr), (1, fg), (2, fb)];
        if order[0].1 < order[1].1 {
            order.swap(0, 1);
        }
        if order[1].1 < order[2].1 {
            order.swap(1, 2);
        }
        if order[0].1 < order[1].1 {
            order.swap(0, 1);
        }
        let mut i1 = lo;
        i1[order[0].0] = hi[order[0].0];
        let mut i2 = i1;
        i2[order[1].0] = hi[order[1].0];
        let c000 = self.lut_texel(r0, g0, b0);
        let p1 = self.lut_texel(i1[0], i1[1], i1[2]);
        let p2 = self.lut_texel(i2[0], i2[1], i2[2]);
        let c111 = self.lut_texel(r1, g1, b1);
        let (w1, w2, w3) = (order[0].1, order[1].1, order[2].1);
        [
            c000[0] + w1 * (p1[0] - c000[0]) + w2 * (p2[0] - p1[0]) + w3 * (c111[0] - p2[0]),
            c000[1] + w1 * (p1[1] - c000[1]) + w2 * (p2[1] - p1[1]) + w3 * (c111[1] - p2[1]),
            c000[2] + w1 * (p1[2] - c000[2]) + w2 * (p2[2] - p1[2]) + w3 * (c111[2] - p2[2]),
        ]
    }

    #[must_use]
    pub fn pack_3d_rgba_f32(&self) -> Vec<[f32; 4]> {
        pack_entries_rgba_f32(&self.data_3d)
    }

    #[must_use]
    pub fn pack_shaper_rgba_f32(&self) -> Vec<[f32; 4]> {
        pack_entries_rgba_f32(&self.shaper_1d)
    }

    #[must_use]
    pub fn pack_3d_rgba16f(&self) -> Vec<[u16; 4]> {
        pack_entries_rgba16f(&self.data_3d)
    }

    #[must_use]
    pub fn pack_shaper_rgba16f(&self) -> Vec<[u16; 4]> {
        pack_entries_rgba16f(&self.shaper_1d)
    }

    #[must_use]
    pub fn pack_3d_rgba16f_bytes(&self) -> Vec<u8> {
        pack_entries_rgba16f_bytes(&self.data_3d)
    }

    #[must_use]
    pub fn pack_shaper_rgba16f_bytes(&self) -> Vec<u8> {
        pack_entries_rgba16f_bytes(&self.shaper_1d)
    }
}

fn clamp01_finite(v: f32) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) }
}

fn lut_lattice_coords(u1: [f32; 3], max_idx: usize) -> [(usize, usize, f32); 3] {
    let scale = max_idx as f32;
    let axis = |v: f32| {
        let p = clamp01_finite(v) * scale;
        let i0 = (p.floor() as usize).min(max_idx);
        let i1 = (i0 + 1).min(max_idx);
        (i0, i1, p - (i0 as f32))
    };
    [axis(u1[0]), axis(u1[1]), axis(u1[2])]
}

pub fn parse_cube(input: &str) -> Result<CubeLut, CubeParseError> {
    parse_cube_inner(input, CubeOutputBounds::DisplayEncoded, MIN_LUT_3D_SIZE)
}

pub fn parse_cube_with_bounds(
    input: &str,
    bounds: CubeOutputBounds,
) -> Result<CubeLut, CubeParseError> {
    parse_cube_inner(input, bounds, MIN_LUT_3D_SIZE)
}

#[cfg(test)]
fn parse_cube_unrestricted(
    input: &str,
    bounds: CubeOutputBounds,
) -> Result<CubeLut, CubeParseError> {
    parse_cube_inner(input, bounds, MIN_LUT_3D_SIZE_TEST)
}

struct CubeParserState {
    title: Option<String>,
    domain_min: Option<[f32; 3]>,
    domain_max: Option<[f32; 3]>,
    shaper_1d_size: Option<usize>,
    lut_3d_size: Option<usize>,
    shaper_1d: Vec<[f32; 3]>,
    data_3d: Vec<[f32; 3]>,
    min_3d_size: usize,
    upper_bound: f32,
}

impl CubeParserState {
    fn new(min_3d_size: usize, upper_bound: f32) -> Self {
        Self {
            title: None,
            domain_min: None,
            domain_max: None,
            shaper_1d_size: None,
            lut_3d_size: None,
            shaper_1d: Vec::new(),
            data_3d: Vec::new(),
            min_3d_size,
            upper_bound,
        }
    }

    fn has_any_data(&self) -> bool {
        !self.shaper_1d.is_empty() || !self.data_3d.is_empty()
    }

    fn process_line(&mut self, line: usize, raw: &str) -> Result<(), CubeParseError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return Ok(());
        }
        if let Some(rest) = strip_keyword(trimmed, "TITLE") {
            return self.set_title(line, rest);
        }
        let content = strip_inline_comment(trimmed).trim();
        if content.is_empty() {
            return Ok(());
        }
        let (first, rest) = split_keyword(content);
        if is_keyword_token(first) {
            return self.parse_keyword(line, first, rest);
        }
        self.push_triplet(line, content)
    }

    fn parse_keyword(
        &mut self,
        line: usize,
        keyword: &str,
        rest: &str,
    ) -> Result<(), CubeParseError> {
        match keyword {
            "LUT_1D_SIZE" => self.set_lut_1d_size(line, rest),
            "LUT_3D_SIZE" => self.set_lut_3d_size(line, rest),
            "DOMAIN_MIN" => self.set_domain_min(line, rest),
            "DOMAIN_MAX" => self.set_domain_max(line, rest),
            _ => Err(CubeParseError::InvalidKeyword {
                line,
                keyword: keyword.to_owned(),
            }),
        }
    }

    fn set_title(&mut self, line: usize, rest: &str) -> Result<(), CubeParseError> {
        if self.has_any_data() {
            return Err(CubeParseError::HeaderAfterData {
                line,
                keyword: "TITLE",
            });
        }
        if self.title.is_some() {
            return Err(CubeParseError::DuplicateKeyword {
                line,
                keyword: "TITLE",
            });
        }
        self.title = Some(unquote_title(rest));
        Ok(())
    }

    fn set_lut_1d_size(&mut self, line: usize, rest: &str) -> Result<(), CubeParseError> {
        if self.has_any_data() {
            return Err(CubeParseError::HeaderAfterData {
                line,
                keyword: "LUT_1D_SIZE",
            });
        }
        if self.lut_3d_size.is_some() {
            return Err(CubeParseError::InvalidTableOrder { line });
        }
        if self.shaper_1d_size.is_some() {
            return Err(CubeParseError::DuplicateKeyword {
                line,
                keyword: "LUT_1D_SIZE",
            });
        }
        let spec = SizeSpec {
            min: MIN_LUT_1D_SIZE,
            max: MAX_LUT_1D_SIZE,
            make_err: |l, value| CubeParseError::InvalidLut1dSize { line: l, value },
        };
        let size = parse_size(line, rest, spec)?;
        self.shaper_1d_size = Some(size);
        self.shaper_1d.reserve(size);
        Ok(())
    }

    fn shaper_in_progress(&self) -> bool {
        self.shaper_1d_size
            .is_some_and(|expected| (1..expected).contains(&self.shaper_1d.len()))
    }

    fn set_lut_3d_size(&mut self, line: usize, rest: &str) -> Result<(), CubeParseError> {
        if !self.data_3d.is_empty() || self.shaper_in_progress() {
            return Err(CubeParseError::HeaderAfterData {
                line,
                keyword: "LUT_3D_SIZE",
            });
        }
        if self.lut_3d_size.is_some() {
            return Err(CubeParseError::DuplicateKeyword {
                line,
                keyword: "LUT_3D_SIZE",
            });
        }
        let spec = SizeSpec {
            min: self.min_3d_size,
            max: MAX_LUT_3D_SIZE,
            make_err: |l, value| CubeParseError::InvalidLut3dSize { line: l, value },
        };
        let size = parse_size(line, rest, spec)?;
        self.lut_3d_size = Some(size);
        self.data_3d.reserve(size * size * size);
        Ok(())
    }

    fn set_domain_min(&mut self, line: usize, rest: &str) -> Result<(), CubeParseError> {
        if self.has_any_data() {
            return Err(CubeParseError::HeaderAfterData {
                line,
                keyword: "DOMAIN_MIN",
            });
        }
        assign_domain(&mut self.domain_min, line, "DOMAIN_MIN", rest)
    }

    fn set_domain_max(&mut self, line: usize, rest: &str) -> Result<(), CubeParseError> {
        if self.has_any_data() {
            return Err(CubeParseError::HeaderAfterData {
                line,
                keyword: "DOMAIN_MAX",
            });
        }
        assign_domain(&mut self.domain_max, line, "DOMAIN_MAX", rest)
    }

    fn push_triplet(&mut self, line: usize, content: &str) -> Result<(), CubeParseError> {
        let raw = parse_triplet(line, content)?;
        if let Some(expected_1d) = self.shaper_1d_size
            && self.shaper_1d.len() < expected_1d
        {
            self.shaper_1d.push(clamp_triplet(raw, 1.0));
            return Ok(());
        }
        let Some(size_3d) = self.lut_3d_size else {
            return Err(CubeParseError::TrailingData { line });
        };
        let expected_3d = size_3d * size_3d * size_3d;
        if self.data_3d.len() >= expected_3d {
            return Err(CubeParseError::TrailingData { line });
        }
        self.data_3d.push(clamp_triplet(raw, self.upper_bound));
        Ok(())
    }

    fn finish(self) -> Result<CubeLut, CubeParseError> {
        let domain_min = self.domain_min.unwrap_or([0.0, 0.0, 0.0]);
        let domain_max = self.domain_max.unwrap_or([1.0, 1.0, 1.0]);
        validate_domain(domain_min, domain_max)?;
        let lut_3d_size = self.lut_3d_size.ok_or(CubeParseError::MissingLut3dSize)?;
        let shaper_1d_size = self.shaper_1d_size.unwrap_or(0);
        if self.shaper_1d.len() != shaper_1d_size {
            return Err(CubeParseError::EntryCountMismatch {
                table: "LUT_1D_SIZE",
                expected: shaper_1d_size,
                actual: self.shaper_1d.len(),
            });
        }
        let expected_3d = lut_3d_size * lut_3d_size * lut_3d_size;
        if self.data_3d.len() != expected_3d {
            return Err(CubeParseError::EntryCountMismatch {
                table: "LUT_3D_SIZE",
                expected: expected_3d,
                actual: self.data_3d.len(),
            });
        }
        Ok(CubeLut {
            title: self.title,
            domain_min,
            domain_max,
            shaper_1d_size,
            shaper_1d: self.shaper_1d,
            lut_3d_size,
            data_3d: self.data_3d,
        })
    }
}

fn parse_cube_inner(
    input: &str,
    bounds: CubeOutputBounds,
    min_3d_size: usize,
) -> Result<CubeLut, CubeParseError> {
    if input.len() > MAX_CUBE_FILE_BYTES {
        return Err(CubeParseError::FileTooLarge {
            bytes: input.len(),
            max_bytes: MAX_CUBE_FILE_BYTES,
        });
    }
    let upper_bound = validate_output_bound(bounds)?;
    let mut state = CubeParserState::new(min_3d_size, upper_bound);
    for (idx, line) in input.lines().enumerate() {
        state.process_line(idx + 1, line)?;
    }
    state.finish()
}

fn validate_output_bound(bounds: CubeOutputBounds) -> Result<f32, CubeParseError> {
    match bounds {
        CubeOutputBounds::DisplayEncoded => Ok(1.0),
        CubeOutputBounds::LinearHdr { max_value } if max_value.is_finite() && max_value > 0.0 => {
            Ok(max_value)
        }
        CubeOutputBounds::LinearHdr { .. } => Err(CubeParseError::InvalidOutputBound),
    }
}

fn validate_domain(min: [f32; 3], max: [f32; 3]) -> Result<(), CubeParseError> {
    for axis in 0..3 {
        if !domain_axis_valid(min[axis], max[axis]) {
            return Err(CubeParseError::NonMonotonicDomain { axis });
        }
    }
    Ok(())
}

fn clamp_triplet(raw: [f32; 3], upper_bound: f32) -> [f32; 3] {
    [
        raw[0].clamp(0.0, upper_bound),
        raw[1].clamp(0.0, upper_bound),
        raw[2].clamp(0.0, upper_bound),
    ]
}

fn domain_axis_valid(min: f32, max: f32) -> bool {
    if !min.is_finite() || !max.is_finite() {
        return false;
    }
    let span = max - min;
    span.is_finite() && span > MIN_DOMAIN_SPAN
}

struct SizeSpec {
    min: usize,
    max: usize,
    make_err: fn(usize, String) -> CubeParseError,
}

fn assign_domain(
    target: &mut Option<[f32; 3]>,
    line: usize,
    keyword: &'static str,
    rest: &str,
) -> Result<(), CubeParseError> {
    if target.is_some() {
        return Err(CubeParseError::DuplicateKeyword { line, keyword });
    }
    *target = Some(parse_domain_triplet(line, keyword, rest)?);
    Ok(())
}

fn strip_inline_comment(line: &str) -> &str {
    line.split_once('#').map_or(line, |(head, _)| head)
}

fn strip_keyword<'a>(line: &'a str, keyword: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(keyword)?;
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        Some(rest.trim())
    } else {
        None
    }
}

fn is_keyword_token(token: &str) -> bool {
    let is_word = token
        .as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_');
    is_word && token.parse::<f32>().is_err()
}

fn split_keyword(line: &str) -> (&str, &str) {
    match line.find(char::is_whitespace) {
        Some(idx) => (&line[..idx], line[idx..].trim()),
        None => (line, ""),
    }
}

fn unquote_title(raw: &str) -> String {
    let stripped = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(raw);
    stripped.to_owned()
}

fn parse_size(line: usize, value: &str, spec: SizeSpec) -> Result<usize, CubeParseError> {
    let mut parts = value.split_whitespace();
    let Some(token) = parts.next() else {
        return Err((spec.make_err)(line, value.to_owned()));
    };
    if parts.next().is_some() {
        return Err((spec.make_err)(line, value.to_owned()));
    }
    let parsed = token
        .parse::<usize>()
        .map_err(|_| (spec.make_err)(line, value.to_owned()))?;
    if !(spec.min..=spec.max).contains(&parsed) {
        return Err((spec.make_err)(line, value.to_owned()));
    }
    Ok(parsed)
}

fn parse_domain_triplet(
    line: usize,
    keyword: &'static str,
    text: &str,
) -> Result<[f32; 3], CubeParseError> {
    parse_triplet(line, text).map_err(|err| match err {
        CubeParseError::NonFiniteValue { .. } => err,
        _ => CubeParseError::InvalidDomain { line, keyword },
    })
}

fn parse_triplet(line: usize, text: &str) -> Result<[f32; 3], CubeParseError> {
    let mut parts = text.split_whitespace();
    let r = parse_finite_channel(line, parts.next())?;
    let g = parse_finite_channel(line, parts.next())?;
    let b = parse_finite_channel(line, parts.next())?;
    if parts.next().is_some() {
        return Err(CubeParseError::InvalidEntry { line });
    }
    Ok([r, g, b])
}

fn parse_finite_channel(line: usize, token: Option<&str>) -> Result<f32, CubeParseError> {
    let Some(raw) = token else {
        return Err(CubeParseError::InvalidEntry { line });
    };
    let val = raw
        .parse::<f32>()
        .map_err(|_| CubeParseError::InvalidEntry { line })?;
    if !val.is_finite() {
        return Err(CubeParseError::NonFiniteValue { line });
    }
    Ok(val)
}

fn pack_entries_rgba_f32(entries: &[[f32; 3]]) -> Vec<[f32; 4]> {
    entries.iter().map(|&[r, g, b]| [r, g, b, 1.0]).collect()
}

fn pack_entries_rgba16f(entries: &[[f32; 3]]) -> Vec<[u16; 4]> {
    entries
        .iter()
        .map(|&[r, g, b]| {
            [
                f32_to_f16_bits(r),
                f32_to_f16_bits(g),
                f32_to_f16_bits(b),
                F16_ONE_BITS,
            ]
        })
        .collect()
}

fn pack_entries_rgba16f_bytes(entries: &[[f32; 3]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(entries.len() * 8);
    for &[r, g, b] in entries {
        for bits in [
            f32_to_f16_bits(r),
            f32_to_f16_bits(g),
            f32_to_f16_bits(b),
            F16_ONE_BITS,
        ] {
            out.extend_from_slice(&bits.to_le_bytes());
        }
    }
    out
}

#[must_use]
pub fn f32_to_f16_bits(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let raw_exp = (bits >> 23) & 0xff;
    let mant = bits & 0x007f_ffff;
    if raw_exp == 0xff {
        return sign | if mant != 0 { 0x7e00 } else { 0x7c00 };
    }
    let exp = raw_exp as i32 - 127 + 15;
    if exp >= 31 {
        return sign | 0x7c00;
    }
    if exp <= 0 {
        return pack_f16_subnormal(sign, exp, mant);
    }
    let shifted = mant >> 13;
    let round_up = (mant & 0x1000) != 0 && ((mant & 0x0fff) != 0 || (shifted & 1) != 0);
    sign | (((exp as u32) << 10) + shifted + u32::from(round_up)) as u16
}

fn pack_f16_subnormal(sign: u16, exp: i32, mant: u32) -> u16 {
    if exp < -10 {
        return sign;
    }
    let full = mant | 0x0080_0000;
    let shift = (14 - exp) as u32;
    let half = 1_u32 << (shift - 1);
    let shifted = full >> shift;
    let round_up = (full & half) != 0 && ((full & (half - 1)) != 0 || (shifted & 1) != 0);
    sign | (shifted + u32::from(round_up)) as u16
}

#[must_use]
pub fn d65_reference_white_xyz(y_nits: f32) -> [f32; 3] {
    let unit = xy_to_xyz(D65_WHITE);
    [unit[0] * y_nits, y_nits, unit[2] * y_nits]
}

#[must_use]
pub fn xyz_to_lab_d65(xyz: [f32; 3], ref_white_xyz: [f32; 3]) -> [f32; 3] {
    if !is_valid_reference_white(ref_white_xyz) {
        return [0.0, 0.0, 0.0];
    }
    if !is_finite_vec3(xyz) {
        return [0.0, 0.0, 0.0];
    }
    let fx = lab_f((f64::from(xyz[0]) / f64::from(ref_white_xyz[0])).max(0.0));
    let fy = lab_f((f64::from(xyz[1]) / f64::from(ref_white_xyz[1])).max(0.0));
    let fz = lab_f((f64::from(xyz[2]) / f64::from(ref_white_xyz[2])).max(0.0));
    [
        (116.0 * fy - 16.0) as f32,
        (500.0 * (fx - fy)) as f32,
        (200.0 * (fy - fz)) as f32,
    ]
}

fn is_valid_reference_white(w: [f32; 3]) -> bool {
    w.iter().all(|c| c.is_finite() && *c > 0.0)
}

fn is_finite_vec3(v: [f32; 3]) -> bool {
    v.iter().all(|c| c.is_finite())
}

fn lab_f(t: f64) -> f64 {
    if t > CIE_EPSILON {
        t.cbrt()
    } else {
        (CIE_KAPPA * t + 16.0) / 116.0
    }
}

#[must_use]
pub fn ciede2000_xyz_d65(xyz1: [f32; 3], xyz2: [f32; 3], ref_white_xyz: [f32; 3]) -> f32 {
    if !is_valid_reference_white(ref_white_xyz) {
        return 0.0;
    }
    if !is_finite_vec3(xyz1) || !is_finite_vec3(xyz2) {
        return 0.0;
    }
    let lab1 = xyz_to_lab_d65(xyz1, ref_white_xyz);
    let lab2 = xyz_to_lab_d65(xyz2, ref_white_xyz);
    ciede2000(lab1, lab2)
}

#[must_use]
pub fn ciede2000(lab1: [f32; 3], lab2: [f32; 3]) -> f32 {
    if lab1.iter().chain(lab2.iter()).any(|v| !v.is_finite()) {
        return 0.0;
    }
    let (l1, a1, b1) = (f64::from(lab1[0]), f64::from(lab1[1]), f64::from(lab1[2]));
    let (l2, a2, b2) = (f64::from(lab2[0]), f64::from(lab2[1]), f64::from(lab2[2]));
    let g = chroma_g_factor(a1, b1, a2, b2);
    let (c1p, h1p) = prime_polar((1.0 + g) * a1, b1);
    let (c2p, h2p) = prime_polar((1.0 + g) * a2, b2);
    let c_bar_p = 0.5 * (c1p + c2p);
    let l_bar_p = 0.5 * (l1 + l2);
    let h_bar_p = mean_hue_deg(c1p, c2p, h1p, h2p);
    let dh_p = delta_hue_deg(c1p, c2p, h1p, h2p);

    let dl = l2 - l1;
    let dc = c2p - c1p;
    let dh = 2.0 * (c1p * c2p).sqrt() * (dh_p * 0.5).to_radians().sin();
    let sl = lightness_weight(l_bar_p);
    let sc = 1.0 + 0.045 * c_bar_p;
    let sh = 1.0 + 0.015 * c_bar_p * hue_weight_t(h_bar_p);
    let rt = rotation_factor(h_bar_p, c_bar_p);

    let term_l = dl / sl;
    let term_c = dc / sc;
    let term_h = dh / sh;
    (term_l * term_l + term_c * term_c + term_h * term_h + rt * term_c * term_h)
        .max(0.0)
        .sqrt() as f32
}

fn chroma_g_factor(a1: f64, b1: f64, a2: f64, b2: f64) -> f64 {
    let c_bar = 0.5 * (a1.hypot(b1) + a2.hypot(b2));
    let c_bar_7 = c_bar.powi(7);
    0.5 * (1.0 - (c_bar_7 / (c_bar_7 + POW_25_7)).sqrt())
}

fn prime_polar(ap: f64, b: f64) -> (f64, f64) {
    let c = ap.hypot(b);
    if c == 0.0 {
        return (0.0, 0.0);
    }
    let deg = b.atan2(ap).to_degrees();
    (c, if deg < 0.0 { deg + 360.0 } else { deg })
}

fn delta_hue_deg(c1p: f64, c2p: f64, h1p: f64, h2p: f64) -> f64 {
    if c1p * c2p == 0.0 {
        return 0.0;
    }
    let diff = h2p - h1p;
    if diff.abs() <= 180.0 {
        diff
    } else if diff > 180.0 {
        diff - 360.0
    } else {
        diff + 360.0
    }
}

fn mean_hue_deg(c1p: f64, c2p: f64, h1p: f64, h2p: f64) -> f64 {
    if c1p * c2p == 0.0 {
        return h1p + h2p;
    }
    let sum = h1p + h2p;
    if (h1p - h2p).abs() <= 180.0 {
        0.5 * sum
    } else if sum < 360.0 {
        0.5 * (sum + 360.0)
    } else {
        0.5 * (sum - 360.0)
    }
}

fn lightness_weight(l_bar_p: f64) -> f64 {
    let d = l_bar_p - 50.0;
    let d2 = d * d;
    1.0 + (0.015 * d2) / (20.0 + d2).sqrt()
}

fn hue_weight_t(h_bar_p: f64) -> f64 {
    1.0 - 0.17 * (h_bar_p - 30.0).to_radians().cos()
        + 0.24 * (2.0 * h_bar_p).to_radians().cos()
        + 0.32 * (3.0 * h_bar_p + 6.0).to_radians().cos()
        - 0.20 * (4.0 * h_bar_p - 63.0).to_radians().cos()
}

fn rotation_factor(h_bar_p: f64, c_bar_p: f64) -> f64 {
    let c_bar_7 = c_bar_p.powi(7);
    let rc = 2.0 * (c_bar_7 / (c_bar_7 + POW_25_7)).sqrt();
    let d_theta = 30.0 * (-((h_bar_p - 275.0) / 25.0).powi(2)).exp();
    -(2.0 * d_theta).to_radians().sin() * rc
}

#[must_use]
pub fn xyz_to_itp(xyz_nits: [f32; 3]) -> [f32; 3] {
    if xyz_nits.iter().any(|c| !c.is_finite()) {
        return [0.0, 0.0, 0.0];
    }
    let Some(xyz_to_bt2020) = invert_mat3(primaries_to_xyz_matrix(BT2020_PRIMARIES)) else {
        return [0.0, 0.0, 0.0];
    };
    let rgb = mul_mat3_vec3(xyz_to_bt2020, xyz_nits);
    let (r, g, b) = (f64::from(rgb[0]), f64::from(rgb[1]), f64::from(rgb[2]));
    // Exact ITU-R BT.2100-2 Table 7 rational BT.2020 -> LMS coefficients (includes 4% crosstalk).
    let l = (1688.0 * r + 2146.0 * g + 262.0 * b) / 4096.0;
    let m = (683.0 * r + 2951.0 * g + 462.0 * b) / 4096.0;
    let s = (99.0 * r + 309.0 * g + 3688.0 * b) / 4096.0;
    let inv_peak = 1.0 / f64::from(PQ_MAX_NITS);
    let lp = f64::from(linear_to_pq((l * inv_peak) as f32));
    let mp = f64::from(linear_to_pq((m * inv_peak) as f32));
    let sp = f64::from(linear_to_pq((s * inv_peak) as f32));
    let i = (2048.0 * lp + 2048.0 * mp) / 4096.0;
    let ct = (6610.0 * lp - 13613.0 * mp + 7003.0 * sp) / 4096.0;
    let cp = (17933.0 * lp - 17390.0 * mp - 543.0 * sp) / 4096.0;
    [i as f32, (0.5 * ct) as f32, cp as f32]
}

#[must_use]
pub fn delta_e_itp(xyz1_nits: [f32; 3], xyz2_nits: [f32; 3]) -> f32 {
    if !is_finite_vec3(xyz1_nits) || !is_finite_vec3(xyz2_nits) {
        return 0.0;
    }
    let a = xyz_to_itp(xyz1_nits);
    let b = xyz_to_itp(xyz2_nits);
    let di = f64::from(a[0]) - f64::from(b[0]);
    let dt = f64::from(a[1]) - f64::from(b[1]);
    let dp = f64::from(a[2]) - f64::from(b[2]);
    (BT2124_SCALE * (di * di + dt * dt + dp * dp).sqrt()) as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    fn append_identity_3d_entries(out: &mut String, size: usize) {
        let denom = (size - 1) as f32;
        for b in 0..size {
            for g in 0..size {
                for r in 0..size {
                    let _ = writeln!(
                        out,
                        "{:.6} {:.6} {:.6}",
                        r as f32 / denom,
                        g as f32 / denom,
                        b as f32 / denom
                    );
                }
            }
        }
    }

    fn build_3d_cube(size: usize, header_extra: &str) -> String {
        let mut out = String::with_capacity(size * size * size * 20 + 128);
        let _ = writeln!(out, "LUT_3D_SIZE {size}");
        if !header_extra.is_empty() {
            out.push_str(header_extra);
            if !header_extra.ends_with('\n') {
                out.push('\n');
            }
        }
        append_identity_3d_entries(&mut out, size);
        out
    }

    fn build_combined_cube(
        shaper_size: usize,
        lut_size: usize,
        domain: Option<([f32; 3], [f32; 3])>,
    ) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "TITLE \"Combined #1\"");
        let _ = writeln!(out, "LUT_1D_SIZE {shaper_size}");
        let _ = writeln!(out, "LUT_3D_SIZE {lut_size}");
        if let Some((dmin, dmax)) = domain {
            let _ = writeln!(out, "DOMAIN_MIN {} {} {}", dmin[0], dmin[1], dmin[2]);
            let _ = writeln!(out, "DOMAIN_MAX {} {} {}", dmax[0], dmax[1], dmax[2]);
        }
        let sd = (shaper_size - 1) as f32;
        for i in 0..shaper_size {
            let v = i as f32 / sd;
            let _ = writeln!(out, "{v:.6} {v:.6} {v:.6}");
        }
        append_identity_3d_entries(&mut out, lut_size);
        out
    }

    fn assert_close(actual: f32, expected: f32, tol: f32) {
        assert!(
            (actual - expected).abs() < tol,
            "expected {expected}, got {actual} (diff {})",
            (actual - expected).abs()
        );
    }

    fn assert_vec3_close(actual: [f32; 3], expected: [f32; 3], tol: f32) {
        for (a, e) in actual.into_iter().zip(expected) {
            assert_close(a, e, tol);
        }
    }

    #[test]
    fn parses_3d_only_cube_sizes_17_33_65() {
        for size in [17_usize, 33, 65] {
            let cube = build_3d_cube(size, "# sample comment\n\nTITLE \"Ramp\"\n");
            let parsed = parse_cube(&cube).expect("valid 3D cube");
            assert_eq!(
                (
                    parsed.title(),
                    parsed.lut_3d_size(),
                    parsed.shaper_1d_size(),
                    parsed.data_3d().len()
                ),
                (Some("Ramp"), size, 0, size * size * size)
            );
            assert_eq!(
                (parsed.domain_min(), parsed.domain_max()),
                ([0.0, 0.0, 0.0], [1.0, 1.0, 1.0])
            );
            let corner = parsed.entry_3d(size - 1, 0, size - 1).expect("corner");
            assert_vec3_close(corner, [1.0, 0.0, 1.0], 1e-5);
        }
    }

    #[test]
    fn parses_combined_1d_and_3d_with_domain() {
        let cube = build_combined_cube(16, 17, Some(([0.05, 0.1, 0.0], [0.95, 1.0, 1.2])));
        let parsed = parse_cube(&cube).expect("valid combined cube");
        assert_eq!(
            (
                parsed.title(),
                parsed.shaper_1d_size(),
                parsed.lut_3d_size()
            ),
            (Some("Combined #1"), 16, 17)
        );
        assert_eq!(
            (parsed.domain_min(), parsed.domain_max()),
            ([0.05, 0.1, 0.0], [0.95, 1.0, 1.2])
        );
        assert_vec3_close(parsed.domain_span(), [0.90, 0.90, 1.20], 1e-5);
    }

    #[test]
    fn parses_sectioned_combined_1d_then_3d() {
        let text = "\
LUT_1D_SIZE 2
0.0 0.0 0.0
1.0 1.0 1.0
LUT_3D_SIZE 2
0.0 0.0 0.0
1.0 0.0 0.0
0.0 1.0 0.0
1.0 1.0 0.0
0.0 0.0 1.0
1.0 0.0 1.0
0.0 1.0 1.0
1.0 1.0 1.0
";
        let parsed =
            parse_cube_unrestricted(text, CubeOutputBounds::DisplayEncoded).expect("sectioned");
        assert_eq!((parsed.shaper_1d_size(), parsed.lut_3d_size()), (2, 2));
        assert_eq!(
            [
                parsed.entry_3d(1, 0, 0),
                parsed.entry_3d(0, 1, 0),
                parsed.entry_3d(0, 0, 1),
                parsed.entry_3d(2, 0, 0),
            ],
            [
                Some([1.0, 0.0, 0.0]),
                Some([0.0, 1.0, 0.0]),
                Some([0.0, 0.0, 1.0]),
                None,
            ]
        );
    }

    #[test]
    fn clamps_display_encoded_and_allows_linear_hdr_upper_bound() {
        let text = "\
LUT_3D_SIZE 2
-0.2 0.5 1.8
0.0 0.0 0.0
0.0 0.0 0.0
0.0 0.0 0.0
0.0 0.0 0.0
0.0 0.0 0.0
0.0 0.0 0.0
2.5 5.0 100.0
";
        let display =
            parse_cube_unrestricted(text, CubeOutputBounds::DisplayEncoded).expect("display clamp");
        assert_eq!(
            (display.entry_3d(0, 0, 0), display.entry_3d(1, 1, 1)),
            (Some([0.0, 0.5, 1.0]), Some([1.0, 1.0, 1.0]))
        );

        let linear = parse_cube_unrestricted(text, CubeOutputBounds::LinearHdr { max_value: 10.0 })
            .expect("linear clamp");
        assert_eq!(
            (linear.entry_3d(0, 0, 0), linear.entry_3d(1, 1, 1)),
            (Some([0.0, 0.5, 1.8]), Some([2.5, 5.0, 10.0]))
        );

        assert_eq!(
            (
                parse_cube_unrestricted(text, CubeOutputBounds::LinearHdr { max_value: 0.0 }),
                parse_cube_unrestricted(
                    text,
                    CubeOutputBounds::LinearHdr {
                        max_value: f32::NAN
                    }
                ),
            ),
            (
                Err(CubeParseError::InvalidOutputBound),
                Err(CubeParseError::InvalidOutputBound),
            )
        );
    }

    #[test]
    fn rejects_invalid_sizes_and_table_order() {
        let too_small = build_3d_cube(16, "");
        assert!(matches!(
            parse_cube(&too_small),
            Err(CubeParseError::InvalidLut3dSize { .. })
        ));
        assert!(matches!(
            parse_cube("LUT_3D_SIZE 66\n"),
            Err(CubeParseError::InvalidLut3dSize { .. })
        ));
        assert!(matches!(
            parse_cube_unrestricted(
                "LUT_3D_SIZE 2\nLUT_1D_SIZE 2\n",
                CubeOutputBounds::DisplayEncoded
            ),
            Err(CubeParseError::InvalidTableOrder { .. })
        ));
        assert!(matches!(
            parse_cube("TITLE \"No 3D\"\n"),
            Err(CubeParseError::MissingLut3dSize)
        ));
    }

    #[test]
    fn rejects_file_larger_than_16_mib() {
        let oversized = " ".repeat(MAX_CUBE_FILE_BYTES + 1);
        assert_eq!(
            parse_cube(&oversized),
            Err(CubeParseError::FileTooLarge {
                bytes: MAX_CUBE_FILE_BYTES + 1,
                max_bytes: MAX_CUBE_FILE_BYTES,
            })
        );
    }

    #[test]
    fn rejects_non_finite_values_in_entries() {
        let with_nan = "LUT_3D_SIZE 2\nNaN 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n";
        assert!(matches!(
            parse_cube_unrestricted(with_nan, CubeOutputBounds::DisplayEncoded),
            Err(CubeParseError::NonFiniteValue { line: 2 })
        ));
        let with_inf = "LUT_3D_SIZE 2\ninf 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n";
        assert!(matches!(
            parse_cube_unrestricted(with_inf, CubeOutputBounds::DisplayEncoded),
            Err(CubeParseError::NonFiniteValue { line: 2 })
        ));
        let with_neg_inf =
            "LUT_3D_SIZE 2\n-inf 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n";
        assert!(matches!(
            parse_cube_unrestricted(with_neg_inf, CubeOutputBounds::DisplayEncoded),
            Err(CubeParseError::NonFiniteValue { line: 2 })
        ));
    }

    #[test]
    fn rejects_truncated_trailing_and_non_monotonic_domain() {
        let truncated = "LUT_3D_SIZE 2\n0 0 0\n1 1 1\n";
        assert!(matches!(
            parse_cube_unrestricted(truncated, CubeOutputBounds::DisplayEncoded),
            Err(CubeParseError::EntryCountMismatch {
                table: "LUT_3D_SIZE",
                expected: 8,
                actual: 2
            })
        ));
        let trailing =
            "LUT_3D_SIZE 2\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\ngarbage\n";
        assert!(matches!(
            parse_cube_unrestricted(trailing, CubeOutputBounds::DisplayEncoded),
            Err(CubeParseError::InvalidKeyword { line: 10, .. })
        ));
        let extra =
            "LUT_3D_SIZE 2\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n";
        assert!(matches!(
            parse_cube_unrestricted(extra, CubeOutputBounds::DisplayEncoded),
            Err(CubeParseError::TrailingData { line: 10 })
        ));
        let bad_domain = "LUT_3D_SIZE 2\nDOMAIN_MIN 0.5 0.0 0.0\nDOMAIN_MAX 0.5 1.0 1.0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n";
        assert_eq!(
            parse_cube_unrestricted(bad_domain, CubeOutputBounds::DisplayEncoded),
            Err(CubeParseError::NonMonotonicDomain { axis: 0 })
        );
    }

    #[test]
    fn rejects_overflowed_domain_span() {
        let text = "\
LUT_3D_SIZE 2
DOMAIN_MIN -3.0e38 0.0 0.0
DOMAIN_MAX 3.0e38 1.0 1.0
0 0 0
0 0 0
0 0 0
0 0 0
0 0 0
0 0 0
0 0 0
0 0 0
";
        assert_eq!(
            parse_cube_unrestricted(text, CubeOutputBounds::DisplayEncoded),
            Err(CubeParseError::NonMonotonicDomain { axis: 0 })
        );
    }

    #[test]
    fn clamps_shaper_1d_to_unit_range_for_linear_hdr() {
        let text = "\
LUT_1D_SIZE 2
LUT_3D_SIZE 2
-0.2 0.5 2.5
0.1 1.5 10.0
-0.2 0.5 1.8
0.0 0.0 0.0
0.0 0.0 0.0
0.0 0.0 0.0
0.0 0.0 0.0
0.0 0.0 0.0
0.0 0.0 0.0
2.5 5.0 100.0
";
        let lut = parse_cube_unrestricted(text, CubeOutputBounds::LinearHdr { max_value: 10.0 })
            .expect("combined linear HDR LUT");
        assert_eq!(lut.shaper_1d(), &[[0.0, 0.5, 1.0], [0.1, 1.0, 1.0]]);
        assert_eq!(
            (lut.entry_3d(0, 0, 0), lut.entry_3d(1, 1, 1)),
            (Some([0.0, 0.5, 1.8]), Some([2.5, 5.0, 10.0]))
        );
    }

    #[test]
    fn f16_conversion_matches_ieee754() {
        assert_eq!(
            [
                f32_to_f16_bits(0.0),
                f32_to_f16_bits(-0.0),
                f32_to_f16_bits(1.0),
                f32_to_f16_bits(0.5),
                f32_to_f16_bits(f32::INFINITY),
                f32_to_f16_bits(f32::NEG_INFINITY),
            ],
            [0x0000, 0x8000, 0x3c00, 0x3800, 0x7c00, 0xfc00]
        );
        let nan_bits = f32_to_f16_bits(f32::NAN);
        assert!(nan_bits & 0x7c00 == 0x7c00 && nan_bits & 0x03ff != 0);
        assert_ne!(f32_to_f16_bits(1e-5), 0x0000);
    }

    #[test]
    fn gpu_packing_emits_rgba_with_unit_alpha() {
        let text = "\
LUT_1D_SIZE 2
0.0 0.5 1.0
1.0 0.5 0.0
LUT_3D_SIZE 2
0.0 0.0 0.0
1.0 0.0 0.0
0.0 1.0 0.0
1.0 1.0 0.0
0.0 0.0 1.0
1.0 0.0 1.0
0.0 1.0 1.0
1.0 1.0 1.0
";
        let lut = parse_cube_unrestricted(text, CubeOutputBounds::DisplayEncoded).expect("lut");
        let rgba_f32 = lut.pack_3d_rgba_f32();
        assert_eq!((rgba_f32.len(), rgba_f32[1]), (8, [1.0, 0.0, 0.0, 1.0]));
        assert_eq!(
            (lut.pack_3d_rgba16f()[1], lut.pack_shaper_rgba16f()[0]),
            (
                [0x3c00, 0x0000, 0x0000, 0x3c00],
                [0x0000, 0x3800, 0x3c00, 0x3c00],
            )
        );
        assert_eq!(
            (
                lut.pack_3d_rgba16f_bytes().len(),
                lut.pack_shaper_rgba16f_bytes().len(),
                lut.pack_shaper_rgba_f32()[0],
            ),
            (64, 16, [0.0, 0.5, 1.0, 1.0])
        );
    }

    #[test]
    fn ciede2000_matches_sharma_wu_dalal_vectors() {
        let cases: &[([f32; 3], [f32; 3], f32)] = &[
            ([50.0, 2.6772, -79.7751], [50.0, 0.0, -82.7485], 2.0425),
            ([50.0, 3.1571, -77.2803], [50.0, 0.0, -82.7485], 2.8615),
            ([50.0, 2.8361, -74.0200], [50.0, 0.0, -82.7485], 3.4412),
            ([50.0, 0.0, 0.0], [50.0, -1.0, 2.0], 2.3669),
            ([50.0, 2.49, -0.001], [50.0, -2.49, 0.0009], 7.1792),
            ([50.0, 0.0009, -2.49], [50.0, -0.001, 2.49], 4.8045),
            ([50.0, 2.5, 0.0], [73.0, 25.0, -18.0], 27.1492),
            (
                [60.2574, -34.0099, 36.2677],
                [60.4626, -34.1751, 39.4387],
                1.2644,
            ),
        ];
        for &(lab1, lab2, expected) in cases {
            assert_close(ciede2000(lab1, lab2), expected, 1e-4);
            assert_close(ciede2000(lab2, lab1), expected, 1e-4);
        }
        assert_eq!(ciede2000([50.0, 0.0, 0.0], [50.0, 0.0, 0.0]), 0.0);
        assert_eq!(ciede2000([f32::NAN, 0.0, 0.0], [50.0, 0.0, 0.0]), 0.0);
    }

    #[test]
    fn xyz_to_lab_and_delta_e_itp_behave_consistently() {
        let white_203 = d65_reference_white_xyz(203.0);
        let white_lab = xyz_to_lab_d65(white_203, white_203);
        assert_close(white_lab[0], 100.0, 1e-4);
        assert_close(white_lab[1], 0.0, 1e-4);
        assert_close(white_lab[2], 0.0, 1e-4);
        assert_close(
            ciede2000_xyz_d65(white_203, white_203, white_203),
            0.0,
            1e-6,
        );

        let w100 = d65_reference_white_xyz(100.0);
        let w1000 = d65_reference_white_xyz(1000.0);
        let w10 = d65_reference_white_xyz(10.0);
        assert_close(delta_e_itp(w100, w100), 0.0, 1e-6);
        let diff_bright = delta_e_itp(w1000, d65_reference_white_xyz(1050.0));
        let diff_dark = delta_e_itp(w10, d65_reference_white_xyz(15.0));
        assert!(diff_bright > 0.0 && diff_dark > diff_bright);
        assert_close(xyz_to_itp(d65_reference_white_xyz(10_000.0))[0], 1.0, 1e-3);
    }

    #[test]
    fn delta_e_returns_zero_for_one_sided_non_finite_inputs() {
        let white = d65_reference_white_xyz(203.0);
        for bad in [
            [f32::NAN, 0.0, 0.0],
            [0.0, f32::INFINITY, 0.0],
            [0.0, 0.0, f32::NEG_INFINITY],
        ] {
            assert_eq!(ciede2000_xyz_d65(white, bad, white), 0.0);
            assert_eq!(ciede2000_xyz_d65(bad, white, white), 0.0);
            assert_eq!(delta_e_itp(white, bad), 0.0);
            assert_eq!(delta_e_itp(bad, white), 0.0);
        }
        assert_eq!(ciede2000_xyz_d65(white, white, [0.0, 203.0, 203.0]), 0.0);
        assert_eq!(
            ciede2000_xyz_d65(white, white, [f32::NAN, 203.0, 203.0]),
            0.0
        );
    }

    #[test]
    fn sample_identity_and_non_linear_lut_trilinear_and_tetrahedral() {
        let id = parse_cube(&build_3d_cube(17, "")).expect("identity cube");
        for rgb in [
            [0.0, 0.0, 0.0],
            [1.0, 1.0, 1.0],
            [0.25, 0.5, 0.75],
            [0.83, 0.19, 0.41],
            [0.12, 0.67, 0.34],
            [0.55, 0.21, 0.91],
        ] {
            assert_vec3_close(id.sample(rgb, false), rgb, 1e-5);
            assert_vec3_close(id.sample(rgb, true), rgb, 1e-5);
        }
        assert_vec3_close(id.sample([-0.5, 1.5, 0.5], true), [0.0, 1.0, 0.5], 1e-5);
        assert_vec3_close(
            id.sample([f32::NAN, f32::INFINITY, f32::NEG_INFINITY], true),
            [0.0, 1.0, 0.0],
            1e-5,
        );
        assert_vec3_close(
            id.sample([f32::NAN, 0.5, f32::NAN], false),
            [0.0, 0.5, 0.0],
            1e-5,
        );

        let text = "\
LUT_1D_SIZE 3
0.0 0.0 0.0
0.25 0.5 0.75
1.0 1.0 1.0
LUT_3D_SIZE 2
0.0 0.0 0.0
0.5 0.0 0.0
0.0 0.8 0.0
0.5 0.8 0.0
0.0 0.0 1.0
0.5 0.0 1.0
0.0 0.8 1.0
0.5 0.8 1.0
";
        let lut = parse_cube_unrestricted(text, CubeOutputBounds::DisplayEncoded).expect("lut");
        assert_vec3_close(lut.sample([0.5, 0.5, 0.5], false), [0.125, 0.4, 0.75], 1e-5);
        assert_vec3_close(lut.sample([0.5, 0.5, 0.5], true), [0.125, 0.4, 0.75], 1e-5);
    }
}
