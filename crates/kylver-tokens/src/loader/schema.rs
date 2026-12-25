// SPDX-License-Identifier: MIT

//! Sparse TOML schema and roundness decoding.
use super::*;
use crate::tokens::{MAX_ROUNDNESS, MIN_ROUNDNESS};
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;

/// Sparse surface color overrides (`[surface]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SurfaceOverride {
    /// Override for `surface.base`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<Rgba>,
    /// Override for `surface.raised`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raised: Option<Rgba>,
    /// Override for `surface.bar`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar: Option<Rgba>,
    /// Override for `surface.elevated`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elevated: Option<Rgba>,
    /// Override for `surface.overlay`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overlay: Option<Rgba>,
    /// Override for `surface.accent`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent: Option<Rgba>,
    /// Override for `surface.scrim`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scrim: Option<Rgba>,
}

/// Sparse border color overrides (`[border]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BorderOverride {
    /// Override for `border.subtle`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtle: Option<Rgba>,
    /// Override for `border.base`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<Rgba>,
    /// Override for `border.accent`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent: Option<Rgba>,
    /// Override for `border.danger`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub danger: Option<Rgba>,
}

/// Sparse text color overrides (`[text]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextOverride {
    /// Override for `text.strong`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strong: Option<Rgba>,
    /// Override for `text.base`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<Rgba>,
    /// Override for `text.muted`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub muted: Option<Rgba>,
    /// Override for `text.accent`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent: Option<Rgba>,
    /// Override for `text.danger`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub danger: Option<Rgba>,
    /// Override for `text.warning`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<Rgba>,
    /// Override for `text.success`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub success: Option<Rgba>,
}

/// Sparse spacing overrides (`[space]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpaceOverride {
    /// Override for `space.xs`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xs: Option<f32>,
    /// Override for `space.sm`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sm: Option<f32>,
    /// Override for `space.md`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub md: Option<f32>,
    /// Override for `space.lg`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lg: Option<f32>,
    /// Override for `space.xl`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xl: Option<f32>,
    /// Override for `space.bar_height`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_height: Option<f32>,
    /// Override for `space.inner_gap` (`0..=64` px).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inner_gap: Option<f32>,
    /// Override for `space.outer_gap` (`0..=64` px).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outer_gap: Option<f32>,
}

/// Sparse typography overrides (`[typography]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TypeOverride {
    /// Override for `typography.sans`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sans: Option<String>,
    /// Override for `typography.mono`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mono: Option<String>,
    /// Override for `typography.base_size`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_size: Option<f32>,
}

/// Sparse motion overrides (`[motion]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MotionOverride {
    /// Override for `motion.spring_stiffness`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spring_stiffness: Option<f32>,
    /// Override for `motion.spring_damping`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spring_damping: Option<f32>,
    /// Override for `motion.animations_enabled`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub animations_enabled: Option<bool>,
    /// Override for `motion.workspace_slide_gap`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_slide_gap: Option<f32>,
}

/// Sparse transparency & frosted-glass overrides (`[transparency]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TransparencyOverride {
    /// Override for `transparency.enabled`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Override for `transparency.surface_opacity`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surface_opacity: Option<f32>,
    /// Override for `transparency.raised_opacity`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raised_opacity: Option<f32>,
    /// Override for `transparency.frosted_glass`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frosted_glass: Option<bool>,
    /// Override for `transparency.backdrop_blur`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backdrop_blur: Option<f32>,
    /// Override for `transparency.unfocused_multiplier`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unfocused_multiplier: Option<f32>,
}

/// Sparse drop-shadow & glow effect overrides (`[effects]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SurfaceEffectsOverride {
    /// Override for `effects.shadow_blur`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow_blur: Option<f32>,
    /// Override for `effects.shadow_spread`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow_spread: Option<f32>,
    /// Override for `effects.shadow_offset_y`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow_offset_y: Option<f32>,
    /// Override for `effects.glow_blur`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub glow_blur: Option<f32>,
    /// Override for `effects.glow_spread`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub glow_spread: Option<f32>,
    /// Override for `effects.glow_enabled`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub glow_enabled: Option<bool>,
    /// Override for `effects.bar_glow`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_glow: Option<bool>,
    /// Override for `effects.shadow_enabled`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow_enabled: Option<bool>,
    /// Override for `effects.bar_shadow`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_shadow: Option<bool>,
    /// Override for `effects.panel_border`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub panel_border: Option<bool>,
    /// Override for `effects.bar_border`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_border: Option<bool>,
    /// Override for `effects.bar_decoration_effects`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_decoration_effects: Option<bool>,
    /// Override for `effects.shell_inherit_decorations`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell_inherit_decorations: Option<bool>,
}

/// Sparse 16-color ANSI terminal palette overrides (`[ansi]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnsiOverride {
    /// Override for ANSI color 0 (`black`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub black: Option<Rgba>,
    /// Override for ANSI color 1 (`red`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub red: Option<Rgba>,
    /// Override for ANSI color 2 (`green`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub green: Option<Rgba>,
    /// Override for ANSI color 3 (`yellow`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub yellow: Option<Rgba>,
    /// Override for ANSI color 4 (`blue`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blue: Option<Rgba>,
    /// Override for ANSI color 5 (`magenta`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub magenta: Option<Rgba>,
    /// Override for ANSI color 6 (`cyan`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cyan: Option<Rgba>,
    /// Override for ANSI color 7 (`white`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub white: Option<Rgba>,
    /// Override for ANSI color 8 (`bright_black`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_black: Option<Rgba>,
    /// Override for ANSI color 9 (`bright_red`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_red: Option<Rgba>,
    /// Override for ANSI color 10 (`bright_green`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_green: Option<Rgba>,
    /// Override for ANSI color 11 (`bright_yellow`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_yellow: Option<Rgba>,
    /// Override for ANSI color 12 (`bright_blue`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_blue: Option<Rgba>,
    /// Override for ANSI color 13 (`bright_magenta`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_magenta: Option<Rgba>,
    /// Override for ANSI color 14 (`bright_cyan`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_cyan: Option<Rgba>,
    /// Override for ANSI color 15 (`bright_white`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_white: Option<Rgba>,
}

impl AnsiOverride {
    /// Returns `true` if at least one ANSI color override is set.
    #[must_use]
    pub const fn has_any(&self) -> bool {
        let Self {
            black: None,
            red: None,
            green: None,
            yellow: None,
            blue: None,
            magenta: None,
            cyan: None,
            white: None,
            bright_black: None,
            bright_red: None,
            bright_green: None,
            bright_yellow: None,
            bright_blue: None,
            bright_magenta: None,
            bright_cyan: None,
            bright_white: None,
        } = self
        else {
            return true;
        };
        false
    }
}

/// Sparse TOML theme override document layered on top of a built-in preset or base theme.
///
/// Colors accept `#RGB`, `#RRGGBB`, or `#RRGGBBAA` hex strings. `roundness` accepts either a
/// floating-point multiplier (`0.0..=2.0`) or an integer percentage (`0..=200`), both clamped
/// safely into `[0.0, 2.0]`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeOverride {
    /// Optional built-in preset slug to start from (e.g. `"tokyo-night"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// Optional custom display name override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional light/dark polarity override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_light: Option<bool>,
    /// Optional base corner radius override in logical pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_radius: Option<f32>,
    /// Optional parametric roundness override (`0.0..=2.0` float or `0..=200` integer percent).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_roundness"
    )]
    pub roundness: Option<f32>,
    /// Optional window decoration pack identifier override (e.g. `"kylver.default"`,
    /// `"kylver.neon"`, `"kylver.minimal"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decoration: Option<String>,
    /// Optional desktop wallpaper image path override (empty string clears wallpaper).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wallpaper: Option<String>,
    /// Optional desktop wallpaper scaling/alignment fit mode override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wallpaper_fit: Option<WallpaperFit>,
    /// Sparse surface color overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surface: Option<SurfaceOverride>,
    /// Sparse border color overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub border: Option<BorderOverride>,
    /// Sparse text color overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<TextOverride>,
    /// Sparse spacing overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space: Option<SpaceOverride>,
    /// Sparse typography overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub typography: Option<TypeOverride>,
    /// Sparse motion overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub motion: Option<MotionOverride>,
    /// Sparse transparency overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transparency: Option<TransparencyOverride>,
    /// Sparse drop-shadow and glow overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effects: Option<SurfaceEffectsOverride>,
    /// Sparse 16-color ANSI terminal palette overrides (`[ansi]`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ansi: Option<AnsiOverride>,
    /// Sparse per-target external theme hints (`[external.<target>]`), merged per target key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub external: BTreeMap<String, BTreeMap<String, String>>,
}

impl ThemeOverride {
    /// Parses a sparse [`ThemeOverride`] from a TOML string.
    ///
    /// # Errors
    ///
    /// Returns [`TokenError::InvalidToml`] if the TOML syntax or field types are invalid.
    pub fn from_toml_str(raw: &str) -> Result<Self, TokenError> {
        toml::from_str(raw).map_err(|err| TokenError::InvalidToml(err.to_string()))
    }

    /// Reads and parses a sparse [`ThemeOverride`] from a TOML file on disk.
    ///
    /// # Errors
    ///
    /// Returns [`TokenError::Io`] if reading fails, or [`TokenError::InvalidToml`] if parsing
    /// fails.
    pub fn from_toml_file(path: &Path) -> Result<Self, TokenError> {
        let raw = fs::read_to_string(path).map_err(|err| TokenError::Io {
            path: path.display().to_string(),
            message: err.to_string(),
        })?;
        Self::from_toml_str(&raw)
    }
}

fn deserialize_optional_roundness<'de, D>(deserializer: D) -> Result<Option<f32>, D::Error>
where
    D: Deserializer<'de>,
{
    struct RoundnessVisitor;

    impl<'de> Visitor<'de> for RoundnessVisitor {
        type Value = Option<f32>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a float multiplier in 0.0..=2.0 or an integer percentage in 0..=200")
        }

        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D2: Deserializer<'de>>(
            self,
            deserializer: D2,
        ) -> Result<Self::Value, D2::Error> {
            deserializer.deserialize_any(self)
        }

        fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
            Ok(Some(normalize_integer_roundness(value)))
        }

        fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
            let clamped = i64::try_from(value).unwrap_or(i64::MAX);
            Ok(Some(normalize_integer_roundness(clamped)))
        }

        fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
            if !value.is_finite() {
                return Ok(Some(1.0));
            }
            let clamped = value.clamp(f64::from(MIN_ROUNDNESS), f64::from(MAX_ROUNDNESS)) as f32;
            Ok(Some(clamped))
        }
    }

    deserializer.deserialize_any(RoundnessVisitor)
}

fn normalize_integer_roundness(value: i64) -> f32 {
    if value <= 0 {
        0.0
    } else if value <= 2 {
        value as f32
    } else {
        (value.min(200) as f32) / 100.0
    }
}
