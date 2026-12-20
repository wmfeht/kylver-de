// SPDX-License-Identifier: MIT

//! sRGB [`Rgba`] color representation, hex parsing/formatting, blending, and WCAG 2.1 contrast
//! utilities.

use std::fmt;
use std::str::FromStr;

use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::TokenError;

/// WCAG 2.1 relative luminance threshold separating light and dark colors.
///
/// At `0.179`, a color achieves equal contrast (`~4.58:1`) against pure black and pure white.
pub const LIGHT_LUMINANCE_THRESHOLD: f32 = 0.179;

/// sRGB RGBA color with normalized channels in `[0.0, 1.0]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    /// Red channel in `[0.0, 1.0]`.
    pub r: f32,
    /// Green channel in `[0.0, 1.0]`.
    pub g: f32,
    /// Blue channel in `[0.0, 1.0]`.
    pub b: f32,
    /// Alpha channel in `[0.0, 1.0]`.
    pub a: f32,
}

impl Rgba {
    /// Creates an opaque RGBA color from `0..=255` sRGB byte channels.
    #[must_use]
    pub const fn from_rgb8(r: u8, g: u8, b: u8) -> Self {
        Self::from_rgba8(r, g, b, 255)
    }

    /// Creates an RGBA color from `0..=255` sRGB byte channels with alpha.
    #[must_use]
    pub const fn from_rgba8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a: a as f32 / 255.0,
        }
    }

    /// Returns a copy of this color with its alpha replaced by `alpha`.
    #[must_use]
    pub const fn with_alpha(self, alpha: f32) -> Self {
        Self {
            r: self.r,
            g: self.g,
            b: self.b,
            a: alpha,
        }
    }

    /// Parses a `#RGB`, `#RRGGBB`, or `#RRGGBBAA` hexadecimal color string.
    ///
    /// Leading and trailing ASCII whitespace is ignored.
    ///
    /// # Errors
    ///
    /// Returns [`TokenError::InvalidHexColor`] if the string does not start with `#`, contains
    /// non-hex characters, or has a digit length other than 3, 6, or 8.
    pub fn from_hex(raw: &str) -> Result<Self, TokenError> {
        let trimmed = raw.trim();
        let Some(hex) = trimmed.strip_prefix('#') else {
            return Err(TokenError::InvalidHexColor(raw.to_owned()));
        };
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(TokenError::InvalidHexColor(raw.to_owned()));
        }

        let parse_pair = |slice: &str| {
            u8::from_str_radix(slice, 16).map_err(|_| TokenError::InvalidHexColor(raw.to_owned()))
        };

        match hex.len() {
            3 => {
                let r = parse_pair(&hex[0..1])? * 17;
                let g = parse_pair(&hex[1..2])? * 17;
                let b = parse_pair(&hex[2..3])? * 17;
                Ok(Self::from_rgb8(r, g, b))
            }
            6 => {
                let r = parse_pair(&hex[0..2])?;
                let g = parse_pair(&hex[2..4])?;
                let b = parse_pair(&hex[4..6])?;
                Ok(Self::from_rgb8(r, g, b))
            }
            8 => {
                let r = parse_pair(&hex[0..2])?;
                let g = parse_pair(&hex[2..4])?;
                let b = parse_pair(&hex[4..6])?;
                let a = parse_pair(&hex[6..8])?;
                Ok(Self::from_rgba8(r, g, b, a))
            }
            _ => Err(TokenError::InvalidHexColor(raw.to_owned())),
        }
    }

    pub(crate) fn sanitized(self) -> Self {
        Self {
            r: self.r.unit_or_zero(),
            g: self.g.unit_or_zero(),
            b: self.b.unit_or_zero(),
            a: self.a.unit_or_opaque(),
        }
    }

    fn rgb_bytes(self) -> [u8; 3] {
        [self.r, self.g, self.b].map(Channel::byte)
    }

    fn canonical_hex(self) -> String {
        if self.a.byte() == 255 {
            self.to_hex_rgb()
        } else {
            self.to_hex_rgba()
        }
    }

    /// Formats the RGB channels as lowercase `#rrggbb`.
    #[must_use]
    pub fn to_hex_rgb(self) -> String {
        let [r, g, b] = self.rgb_bytes();
        format!("#{r:02x}{g:02x}{b:02x}")
    }

    /// Formats all four RGBA channels as lowercase `#rrggbbaa`.
    #[must_use]
    pub fn to_hex_rgba(self) -> String {
        let [r, g, b] = self.rgb_bytes();
        let a = self.a.byte();
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    }

    /// Linearly blends `over` on top of `self` by `alpha` (clamped to `[0.0, 1.0]`).
    ///
    /// `alpha == 0.0` returns `self`; `alpha == 1.0` returns `over`. Non-finite `alpha` values
    /// are treated as `0.0`.
    #[must_use]
    pub fn blend(self, over: Self, alpha: f32) -> Self {
        let t = alpha.unit_or_zero();
        Self {
            r: self.r + (over.r - self.r) * t,
            g: self.g + (over.g - self.g) * t,
            b: self.b + (over.b - self.b) * t,
            a: self.a + (over.a - self.a) * t,
        }
    }

    fn linear_rgb(self) -> [f32; 3] {
        [self.r, self.g, self.b].map(|channel| {
            let c = channel.unit_or_zero();
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        })
    }

    /// Computes the WCAG 2.1 relative luminance of the sRGB channels in `[0.0, 1.0]`.
    #[must_use]
    pub fn luminance(self) -> f32 {
        let [r, g, b] = self.linear_rgb();
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    /// Returns `true` when this color's relative luminance exceeds [`LIGHT_LUMINANCE_THRESHOLD`].
    #[must_use]
    pub fn is_light(self) -> bool {
        self.luminance() > LIGHT_LUMINANCE_THRESHOLD
    }

    /// Computes the WCAG 2.1 contrast ratio between `self` and `other` in `[1.0, 21.0]`.
    #[must_use]
    pub fn contrast_ratio(self, other: Self) -> f32 {
        let l1 = self.luminance();
        let l2 = other.luminance();
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }
}

impl fmt::Display for Rgba {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical_hex())
    }
}

impl FromStr for Rgba {
    type Err = TokenError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_hex(s)
    }
}

impl Serialize for Rgba {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.canonical_hex())
    }
}

impl<'de> Deserialize<'de> for Rgba {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RgbaVisitor;

        impl<'de> Visitor<'de> for RgbaVisitor {
            type Value = Rgba;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a hex color string (#RGB, #RRGGBB, or #RRGGBBAA) or RGBA table")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Rgba::from_hex(value).map_err(E::custom)
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut r: Option<f32> = None;
                let mut g: Option<f32> = None;
                let mut b: Option<f32> = None;
                let mut a: Option<f32> = None;

                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "r" => r = Some(map.next_value()?),
                        "g" => g = Some(map.next_value()?),
                        "b" => b = Some(map.next_value()?),
                        "a" => a = Some(map.next_value()?),
                        _ => {
                            let _: de::IgnoredAny = map.next_value()?;
                        }
                    }
                }

                Ok(Rgba {
                    r: r.ok_or_else(|| de::Error::missing_field("r"))?,
                    g: g.ok_or_else(|| de::Error::missing_field("g"))?,
                    b: b.ok_or_else(|| de::Error::missing_field("b"))?,
                    a: a.unwrap_or(1.0),
                }
                .sanitized())
            }
        }

        deserializer.deserialize_any(RgbaVisitor)
    }
}

pub(crate) trait Channel {
    fn unit_or_zero(self) -> f32;
    fn unit_or_opaque(self) -> f32;
    fn byte(self) -> u8;
}

impl Channel for f32 {
    fn unit_or_zero(self) -> f32 {
        if self.is_finite() {
            self.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    fn unit_or_opaque(self) -> f32 {
        if self.is_finite() {
            self.clamp(0.0, 1.0)
        } else {
            1.0
        }
    }

    fn byte(self) -> u8 {
        if !self.is_finite() {
            return 0;
        }
        (self.clamp(0.0, 1.0) * 255.0).round() as u8
    }
}
