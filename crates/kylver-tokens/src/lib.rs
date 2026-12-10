//! Dark-first semantic token schema (`surface.*`, `border.*`, `text.*`, `type.*`, `space.*`,
//! `motion.*`), `0–200%` parametric roundness with concentric inner-radius math, and theme defaults
//! shared across compositor chrome, `kylver-kit`, and the shell.

/// Linear/sRGB RGBA color in `[0.0, 1.0]`.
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
    /// Creates an RGBA color from `0..=255` sRGB byte channels.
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

    /// Returns a copy of this color with its alpha multiplied/replaced by `alpha`.
    #[must_use]
    pub const fn with_alpha(self, alpha: f32) -> Self {
        Self {
            r: self.r,
            g: self.g,
            b: self.b,
            a: alpha,
        }
    }
}

/// Surface background tokens (`surface.*`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceTokens {
    /// Compositor canvas backdrop (`surface.base`).
    pub base: Rgba,
    /// Top bar & docked chrome surface (`surface.bar`).
    pub bar: Rgba,
    /// Elevated pill/card surface (`surface.elevated`).
    pub elevated: Rgba,
    /// Accent fill (`surface.accent`).
    pub accent: Rgba,
}

/// Border & hairline tokens (`border.*`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BorderTokens {
    /// Subtle structural hairline (`border.subtle`).
    pub subtle: Rgba,
    /// Focused/active accent border (`border.accent`).
    pub accent: Rgba,
}

/// Text foreground tokens (`text.*`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextTokens {
    /// Primary high-contrast ink (`text.strong`).
    pub strong: Rgba,
    /// Secondary muted ink (`text.muted`).
    pub muted: Rgba,
    /// Accent ink (`text.accent`).
    pub accent: Rgba,
}

/// Spacing & chrome sizing tokens (`space.*`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpaceTokens {
    /// Extra-small spacing (`4.0`).
    pub xs: f32,
    /// Small spacing (`8.0`).
    pub sm: f32,
    /// Medium spacing (`12.0`).
    pub md: f32,
    /// Default horizontal top-bar height (`30.0`).
    pub bar_height: f32,
}

/// Dark-first semantic token set driving compositor chrome, `kylver-kit`, and the shell.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SemanticTokens {
    /// Surface backgrounds.
    pub surface: SurfaceTokens,
    /// Hairline and focus borders.
    pub border: BorderTokens,
    /// Text foregrounds.
    pub text: TextTokens,
    /// Spacing and bar dimensions.
    pub space: SpaceTokens,
    /// Base pill/chrome corner radius before parametric roundness scaling.
    pub base_radius: f32,
    /// Parametric roundness multiplier in `[0.0, 2.0]` (`0–200%`).
    pub roundness: f32,
}

impl Default for SemanticTokens {
    fn default() -> Self {
        Self::dark_default()
    }
}

impl SemanticTokens {
    /// Canonical dark-first semantic palette for `kylver-de`.
    #[must_use]
    pub const fn dark_default() -> Self {
        Self {
            surface: SurfaceTokens {
                base: Rgba::from_rgb8(17, 19, 24),
                bar: Rgba::from_rgba8(20, 23, 30, 248),
                elevated: Rgba::from_rgb8(30, 34, 44),
                accent: Rgba::from_rgb8(94, 156, 255),
            },
            border: BorderTokens {
                subtle: Rgba::from_rgb8(46, 53, 68),
                accent: Rgba::from_rgb8(94, 156, 255),
            },
            text: TextTokens {
                strong: Rgba::from_rgb8(232, 236, 244),
                muted: Rgba::from_rgb8(142, 152, 172),
                accent: Rgba::from_rgb8(126, 180, 255),
            },
            space: SpaceTokens {
                xs: 4.0,
                sm: 8.0,
                md: 12.0,
                bar_height: 30.0,
            },
            base_radius: 4.0,
            roundness: 1.0,
        }
    }

    /// Returns the effective corner radius after applying the `0–200%` parametric roundness
    /// multiplier.
    #[must_use]
    pub fn scaled_radius(&self, base: f32) -> f32 {
        (base * self.roundness.clamp(0.0, 2.0)).max(0.0)
    }

    /// Computes concentric inner corner radius: `max(0, outer_radius - padding)`.
    #[must_use]
    pub fn concentric_inner_radius(&self, outer_base: f32, padding: f32) -> f32 {
        (self.scaled_radius(outer_base) - padding.max(0.0)).max(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parametric_roundness_and_concentric_math_clamp_cleanly() {
        let mut tokens = SemanticTokens::dark_default();
        assert_eq!(tokens.scaled_radius(6.0), 6.0);
        assert_eq!(tokens.concentric_inner_radius(8.0, 3.0), 5.0);
        assert_eq!(tokens.concentric_inner_radius(4.0, 8.0), 0.0);

        tokens.roundness = 0.0;
        assert_eq!(tokens.scaled_radius(8.0), 0.0);

        tokens.roundness = 2.0;
        assert_eq!(tokens.scaled_radius(6.0), 12.0);
        assert_eq!(tokens.concentric_inner_radius(6.0, 4.0), 8.0);
    }
}
