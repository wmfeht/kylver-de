// SPDX-License-Identifier: MIT

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelCoord {
    pub x: u32,
    pub y: u32,
}

impl PixelCoord {
    #[must_use]
    pub const fn new(x: u32, y: u32) -> Self {
        Self { x, y }
    }

    // Stable widget-space noise in [-0.5/255, +0.5/255] for low-precision SDR output.
    #[must_use]
    pub fn dither_noise(self) -> f32 {
        let mut h = self.x.wrapping_mul(0x9E37_79B9) ^ self.y.wrapping_mul(0x85EB_CA6B);
        h ^= h >> 16;
        h = h.wrapping_mul(0x7FEB_352D);
        h ^= h >> 15;
        let unit = (h & 0xFFFF) as f32 / 65535.0;
        (unit - 0.5) / 255.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DitherMode {
    Off,
    WidgetSpace,
}

impl DitherMode {
    #[must_use]
    pub const fn from_bool(enabled: bool) -> Self {
        if enabled {
            Self::WidgetSpace
        } else {
            Self::Off
        }
    }

    #[must_use]
    fn offset_for(self, pixel: PixelCoord) -> f32 {
        match self {
            Self::Off => 0.0,
            Self::WidgetSpace => pixel.dither_noise(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Opacity(pub f32);

impl Opacity {
    #[must_use]
    pub fn clamped(self) -> f32 {
        self.0.clamp(0.0, 1.0)
    }

    #[must_use]
    pub fn is_valid(self) -> bool {
        self.0.is_finite() && (0.0..=1.0).contains(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Channel(pub f32);

impl Channel {
    #[must_use]
    pub fn clamped(self) -> f32 {
        self.0.clamp(0.0, 1.0)
    }

    #[must_use]
    pub fn is_valid(self) -> bool {
        self.0.is_finite() && (0.0..=1.0).contains(&self.0)
    }

    #[must_use]
    pub fn to_linear(self) -> Self {
        let v = self.clamped();
        let lin = if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        };
        Self(lin)
    }

    #[must_use]
    pub fn to_srgb(self) -> Self {
        let v = self.clamped();
        let srgb = if v <= 0.003_130_8 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        };
        Self(srgb)
    }

    #[must_use]
    pub fn quantize_u8(self) -> u8 {
        (self.clamped() * 255.0).round() as u8
    }
}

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
    pub const fn from_array(channels: [f32; 4]) -> Self {
        Self {
            r: channels[0],
            g: channels[1],
            b: channels[2],
            a: channels[3],
        }
    }

    #[must_use]
    pub fn from_rgba8(bytes: [u8; 4]) -> Self {
        Self::from_array([
            f32::from(bytes[0]) / 255.0,
            f32::from(bytes[1]) / 255.0,
            f32::from(bytes[2]) / 255.0,
            f32::from(bytes[3]) / 255.0,
        ])
    }

    #[must_use]
    pub fn is_valid(self) -> bool {
        [self.r, self.g, self.b, self.a]
            .into_iter()
            .all(|v| Channel(v).is_valid())
    }

    #[must_use]
    pub fn to_premul_linear(self) -> PremulRgba {
        let a = Opacity(self.a).clamped();
        PremulRgba {
            r: Channel(self.r).to_linear().0 * a,
            g: Channel(self.g).to_linear().0 * a,
            b: Channel(self.b).to_linear().0 * a,
            a,
        }
    }

    #[must_use]
    pub fn to_rgba8(self) -> [u8; 4] {
        [
            Channel(self.r).quantize_u8(),
            Channel(self.g).quantize_u8(),
            Channel(self.b).quantize_u8(),
            Channel(self.a).quantize_u8(),
        ]
    }

    fn parse_pair(pair: [u8; 2]) -> Result<u8, ColorParseError> {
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
    pub const fn from_array(channels: [f32; 4]) -> Self {
        Self {
            r: channels[0],
            g: channels[1],
            b: channels[2],
            a: channels[3],
        }
    }

    #[must_use]
    pub fn scale_opacity(self, opacity: Opacity) -> Self {
        let s = opacity.clamped();
        Self {
            r: self.r * s,
            g: self.g * s,
            b: self.b * s,
            a: self.a * s,
        }
    }

    #[must_use]
    pub fn lerp(self, other: Self, t: Channel) -> Self {
        let u = t.0;
        let inv = 1.0 - u;
        Self {
            r: self.r * inv + other.r * u,
            g: self.g * inv + other.g * u,
            b: self.b * inv + other.b * u,
            a: self.a * inv + other.a * u,
        }
    }

    #[must_use]
    pub fn source_over(self, dst: Self) -> Self {
        let inv_a = 1.0 - Opacity(self.a).clamped();
        Self {
            r: self.r + dst.r * inv_a,
            g: self.g + dst.g * inv_a,
            b: self.b + dst.b * inv_a,
            a: self.a + dst.a * inv_a,
        }
    }

    #[must_use]
    pub fn to_srgba(self) -> Rgba {
        let a = Opacity(self.a).clamped();
        if a <= 0.0 {
            return Rgba::TRANSPARENT;
        }
        Rgba {
            r: Channel(self.r / a).to_srgb().0,
            g: Channel(self.g / a).to_srgb().0,
            b: Channel(self.b / a).to_srgb().0,
            a,
        }
    }

    #[must_use]
    pub fn to_srgba8_dithered(self, pixel: PixelCoord, mode: DitherMode) -> [u8; 4] {
        let c = self.to_srgba();
        let d = mode.offset_for(pixel);
        [
            Channel(c.r + d).quantize_u8(),
            Channel(c.g + d).quantize_u8(),
            Channel(c.b + d).quantize_u8(),
            Channel(c.a).quantize_u8(),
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
    let r = Rgba::parse_pair([bytes[0], bytes[1]])?;
    let g = Rgba::parse_pair([bytes[2], bytes[3]])?;
    let b = Rgba::parse_pair([bytes[4], bytes[5]])?;
    let a = if bytes.len() == 8 {
        Rgba::parse_pair([bytes[6], bytes[7]])?
    } else {
        255
    };
    Ok(Rgba::from_rgba8([r, g, b, a]))
}

#[must_use]
pub fn srgb_to_linear(c: Channel) -> f32 {
    c.to_linear().0
}

#[must_use]
pub fn linear_to_srgb(c: Channel) -> f32 {
    c.to_srgb().0
}

#[must_use]
pub fn smoothstep(t: Channel) -> f32 {
    let x = t.clamped();
    x * x * (3.0 - 2.0 * x)
}

#[must_use]
pub fn composite_isolated_group(
    dst: PremulRgba,
    layers: &[PremulRgba],
    group_opacity: Opacity,
) -> PremulRgba {
    let mut group = PremulRgba::TRANSPARENT;
    for &layer in layers {
        group = layer.source_over(group);
    }
    group.scale_opacity(group_opacity).source_over(dst)
}

#[must_use]
pub fn deterministic_dither(pixel: PixelCoord) -> f32 {
    pixel.dither_noise()
}
