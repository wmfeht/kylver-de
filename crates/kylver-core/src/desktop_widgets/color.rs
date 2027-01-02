// SPDX-License-Identifier: MIT

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const TRANSPARENT: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };

    #[must_use]
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    #[must_use]
    pub fn is_valid(self) -> bool {
        [self.r, self.g, self.b, self.a]
            .into_iter()
            .all(|v| v.is_finite() && (0.0..=1.0).contains(&v))
    }

    #[must_use]
    pub fn to_premul_linear(self) -> PremulRgba {
        let a = self.a.clamp(0.0, 1.0);
        PremulRgba {
            r: srgb_to_linear(self.r) * a,
            g: srgb_to_linear(self.g) * a,
            b: srgb_to_linear(self.b) * a,
            a,
        }
    }

    #[must_use]
    pub fn to_rgba8(self) -> [u8; 4] {
        [
            Self::quantize(self.r),
            Self::quantize(self.g),
            Self::quantize(self.b),
            Self::quantize(self.a),
        ]
    }

    #[must_use]
    pub fn from_rgba8(bytes: [u8; 4]) -> Self {
        Self::new(
            f32::from(bytes[0]) / 255.0,
            f32::from(bytes[1]) / 255.0,
            f32::from(bytes[2]) / 255.0,
            f32::from(bytes[3]) / 255.0,
        )
    }

    fn quantize(v: f32) -> u8 {
        (v.clamp(0.0, 1.0) * 255.0).round() as u8
    }

    fn parse_pair(pair: &[u8]) -> Result<u8, ColorParseError> {
        let nibble = |b: u8| match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            b'A'..=b'F' => Ok(b - b'A' + 10),
            _ => Err(ColorParseError::InvalidDigit),
        };
        Ok((nibble(pair[0])? << 4) | nibble(pair[1])?)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PremulRgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl PremulRgba {
    pub const TRANSPARENT: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };

    #[must_use]
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    #[must_use]
    pub fn scale_opacity(self, opacity: f32) -> Self {
        let s = opacity.clamp(0.0, 1.0);
        Self {
            r: self.r * s,
            g: self.g * s,
            b: self.b * s,
            a: self.a * s,
        }
    }

    #[must_use]
    pub fn lerp(self, other: Self, t: f32) -> Self {
        let inv = 1.0 - t;
        Self {
            r: self.r * inv + other.r * t,
            g: self.g * inv + other.g * t,
            b: self.b * inv + other.b * t,
            a: self.a * inv + other.a * t,
        }
    }

    #[must_use]
    pub fn source_over(self, dst: Self) -> Self {
        let inv_a = 1.0 - self.a.clamp(0.0, 1.0);
        Self {
            r: self.r + dst.r * inv_a,
            g: self.g + dst.g * inv_a,
            b: self.b + dst.b * inv_a,
            a: self.a + dst.a * inv_a,
        }
    }

    #[must_use]
    pub fn to_srgba(self) -> Rgba {
        let a = self.a.clamp(0.0, 1.0);
        if a <= 0.0 {
            return Rgba::TRANSPARENT;
        }
        Rgba {
            r: linear_to_srgb((self.r / a).clamp(0.0, 1.0)),
            g: linear_to_srgb((self.g / a).clamp(0.0, 1.0)),
            b: linear_to_srgb((self.b / a).clamp(0.0, 1.0)),
            a,
        }
    }

    #[must_use]
    pub fn to_srgba8_dithered(self, pixel: (u32, u32), dither: bool) -> [u8; 4] {
        let c = self.to_srgba();
        let d = if dither {
            deterministic_dither(pixel.0, pixel.1)
        } else {
            0.0
        };
        [
            Rgba::quantize(c.r + d),
            Rgba::quantize(c.g + d),
            Rgba::quantize(c.b + d),
            Rgba::quantize(c.a),
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorParseError {
    MissingHash,
    InvalidLength,
    InvalidDigit,
}

pub fn parse_hex_color(input: &str) -> Result<Rgba, ColorParseError> {
    let hex = input
        .strip_prefix('#')
        .ok_or(ColorParseError::MissingHash)?;
    let bytes = hex.as_bytes();
    if bytes.len() != 6 && bytes.len() != 8 {
        return Err(ColorParseError::InvalidLength);
    }
    let r = Rgba::parse_pair(&bytes[0..2])?;
    let g = Rgba::parse_pair(&bytes[2..4])?;
    let b = Rgba::parse_pair(&bytes[4..6])?;
    let a = if bytes.len() == 8 {
        Rgba::parse_pair(&bytes[6..8])?
    } else {
        255
    };
    Ok(Rgba::from_rgba8([r, g, b, a]))
}

#[must_use]
pub fn srgb_to_linear(c: f32) -> f32 {
    let v = c.clamp(0.0, 1.0);
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

#[must_use]
pub fn linear_to_srgb(c: f32) -> f32 {
    let v = c.clamp(0.0, 1.0);
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

#[must_use]
pub fn smoothstep(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

#[must_use]
pub fn composite_isolated_group(
    dst: PremulRgba,
    layers: &[PremulRgba],
    group_opacity: f32,
) -> PremulRgba {
    let mut group = PremulRgba::TRANSPARENT;
    for &layer in layers {
        group = layer.source_over(group);
    }
    group.scale_opacity(group_opacity).source_over(dst)
}

// Stable widget-space noise in [-0.5/255, +0.5/255] for low-precision SDR output.
#[must_use]
pub fn deterministic_dither(x: u32, y: u32) -> f32 {
    let mut h = x.wrapping_mul(0x9E37_79B9) ^ y.wrapping_mul(0x85EB_CA6B);
    h ^= h >> 16;
    h = h.wrapping_mul(0x7FEB_352D);
    h ^= h >> 15;
    let unit = (h & 0xFFFF) as f32 / 65535.0;
    (unit - 0.5) / 255.0
}
