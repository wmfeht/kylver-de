// SPDX-License-Identifier: MIT

use super::*;
use crate::tokens::{MAX_ROUNDNESS, MIN_ROUNDNESS};
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SurfaceOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raised: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elevated: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overlay: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scrim: Option<Rgba>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BorderOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtle: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub danger: Option<Rgba>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strong: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub muted: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub danger: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub success: Option<Rgba>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpaceOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xs: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sm: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub md: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lg: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xl: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_height: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inner_gap: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outer_gap: Option<f32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TypeOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sans: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mono: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_size: Option<f32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MotionOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spring_stiffness: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spring_damping: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub animations_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_slide_gap: Option<f32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TransparencyOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surface_opacity: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raised_opacity: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frosted_glass: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backdrop_blur: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unfocused_multiplier: Option<f32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SurfaceEffectsOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow_blur: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow_spread: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow_offset_y: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub glow_blur: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub glow_spread: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub glow_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_glow: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_shadow: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub panel_border: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_border: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_decoration_effects: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell_inherit_decorations: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dock_use_at_rest: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnsiOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub black: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub red: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub green: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub yellow: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blue: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub magenta: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cyan: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub white: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_black: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_red: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_green: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_yellow: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_blue: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_magenta: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_cyan: Option<Rgba>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_white: Option<Rgba>,
}

impl AnsiOverride {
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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_light: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_radius: Option<f32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_roundness"
    )]
    pub roundness: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decoration: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wallpaper: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wallpaper_fit: Option<WallpaperFit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surface: Option<SurfaceOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub border: Option<BorderOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<TextOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space: Option<SpaceOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub typography: Option<TypeOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub motion: Option<MotionOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transparency: Option<TransparencyOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effects: Option<SurfaceEffectsOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_styles: Option<crate::window_styles::WindowStylesOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_styles_defaults: Option<crate::window_styles::WindowStyleDefaults>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_background_color: Option<crate::window_styles::StyleColorRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_stock: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cloned_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ansi: Option<AnsiOverride>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub external: BTreeMap<String, BTreeMap<String, String>>,
}

impl ThemeOverride {
    pub fn from_toml_str(raw: &str) -> Result<Self, TokenError> {
        toml::from_str(raw).map_err(|err| TokenError::InvalidToml(err.to_string()))
    }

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
