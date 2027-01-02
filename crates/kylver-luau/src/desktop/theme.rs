// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_tokens::ThemeSnapshot;
use serde::{Deserialize, Serialize};

use super::value::DesktopValue;

const BASE_RADIUS_XS: f32 = 3.0;
const BASE_RADIUS_SM: f32 = 5.0;
const BASE_RADIUS_MD: f32 = 6.0;
const BASE_RADIUS_LG: f32 = 9.0;
const BASE_RADIUS_XL: f32 = 14.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopThemeSurface {
    pub base: String,
    pub raised: String,
    pub elevated: String,
    pub bar: String,
    pub overlay: String,
    pub accent: String,
    pub scrim: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopThemeText {
    pub strong: String,
    pub base: String,
    pub muted: String,
    pub accent: String,
    pub success: String,
    pub warning: String,
    pub danger: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopThemeBorder {
    pub subtle: String,
    pub base: String,
    pub accent: String,
    pub danger: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopThemeTypography {
    pub sans: String,
    pub mono: String,
    pub base_size: f32,
    pub font_scale: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DesktopThemeScale {
    pub xs: f32,
    pub sm: f32,
    pub md: f32,
    pub lg: f32,
    pub xl: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DesktopThemeMotion {
    pub animations_enabled: bool,
    pub spring_stiffness: f32,
    pub spring_damping: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DesktopThemeTransparency {
    pub enabled: bool,
    pub surface_opacity: f32,
    pub raised_opacity: f32,
    pub frosted_glass: bool,
    pub backdrop_blur: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DesktopThemeEffects {
    pub shadow_enabled: bool,
    pub shadow_blur: f32,
    pub shadow_spread: f32,
    pub shadow_offset_y: f32,
    pub glow_enabled: bool,
    pub glow_blur: f32,
    pub glow_spread: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopThemeSnapshot {
    pub revision: String,
    pub name: String,
    pub is_light: bool,
    pub surface: DesktopThemeSurface,
    pub text: DesktopThemeText,
    pub border: DesktopThemeBorder,
    pub typography: DesktopThemeTypography,
    pub space: DesktopThemeScale,
    pub radius: DesktopThemeScale,
    pub roundness: f32,
    pub motion: DesktopThemeMotion,
    pub transparency: DesktopThemeTransparency,
    pub effects: DesktopThemeEffects,
}

impl DesktopThemeSnapshot {
    #[must_use]
    pub fn from_snapshot(snapshot: &ThemeSnapshot) -> Self {
        let tokens = snapshot.tokens.clone().normalized();
        Self {
            revision: snapshot.revision.to_string(),
            name: tokens.name.clone(),
            is_light: tokens.is_light,
            surface: surface_from_tokens(&tokens),
            text: text_from_tokens(&tokens),
            border: border_from_tokens(&tokens),
            typography: typography_from_tokens(&tokens),
            space: DesktopThemeScale {
                xs: tokens.space.xs,
                sm: tokens.space.sm,
                md: tokens.space.md,
                lg: tokens.space.lg,
                xl: tokens.space.xl,
            },
            radius: DesktopThemeScale {
                xs: tokens.scaled_radius(BASE_RADIUS_XS),
                sm: tokens.scaled_radius(BASE_RADIUS_SM),
                md: tokens.scaled_radius(BASE_RADIUS_MD),
                lg: tokens.scaled_radius(BASE_RADIUS_LG),
                xl: tokens.scaled_radius(BASE_RADIUS_XL),
            },
            roundness: tokens.roundness,
            motion: DesktopThemeMotion {
                animations_enabled: tokens.motion.animations_enabled,
                spring_stiffness: tokens.motion.spring_stiffness,
                spring_damping: tokens.motion.spring_damping,
            },
            transparency: transparency_from_tokens(&tokens),
            effects: effects_from_tokens(&tokens),
        }
    }

    #[must_use]
    pub fn to_value(&self) -> DesktopValue {
        let mut map = BTreeMap::new();
        map.insert(
            "revision".to_owned(),
            DesktopValue::String(self.revision.clone()),
        );
        map.insert("name".to_owned(), DesktopValue::String(self.name.clone()));
        map.insert("is_light".to_owned(), DesktopValue::Bool(self.is_light));
        map.insert("surface".to_owned(), self.surface_value());
        map.insert("text".to_owned(), self.text_value());
        map.insert("border".to_owned(), self.border_value());
        map.insert("typography".to_owned(), self.typography_value());
        map.insert("space".to_owned(), scale_value(self.space));
        map.insert("radius".to_owned(), scale_value(self.radius));
        map.insert(
            "roundness".to_owned(),
            DesktopValue::Number(f64::from(self.roundness)),
        );
        map.insert("motion".to_owned(), self.motion_value());
        map.insert("transparency".to_owned(), self.transparency_value());
        map.insert("effects".to_owned(), self.effects_value());
        DesktopValue::Record(map)
    }

    fn surface_value(&self) -> DesktopValue {
        record_str(&[
            ("base", &self.surface.base),
            ("raised", &self.surface.raised),
            ("elevated", &self.surface.elevated),
            ("bar", &self.surface.bar),
            ("overlay", &self.surface.overlay),
            ("accent", &self.surface.accent),
            ("scrim", &self.surface.scrim),
        ])
    }

    fn text_value(&self) -> DesktopValue {
        record_str(&[
            ("strong", &self.text.strong),
            ("base", &self.text.base),
            ("muted", &self.text.muted),
            ("accent", &self.text.accent),
            ("success", &self.text.success),
            ("warning", &self.text.warning),
            ("danger", &self.text.danger),
        ])
    }

    fn border_value(&self) -> DesktopValue {
        record_str(&[
            ("subtle", &self.border.subtle),
            ("base", &self.border.base),
            ("accent", &self.border.accent),
            ("danger", &self.border.danger),
        ])
    }

    fn typography_value(&self) -> DesktopValue {
        let mut map = BTreeMap::new();
        map.insert(
            "sans".to_owned(),
            DesktopValue::String(self.typography.sans.clone()),
        );
        map.insert(
            "mono".to_owned(),
            DesktopValue::String(self.typography.mono.clone()),
        );
        map.insert(
            "base_size".to_owned(),
            DesktopValue::Number(f64::from(self.typography.base_size)),
        );
        map.insert(
            "font_scale".to_owned(),
            DesktopValue::Number(f64::from(self.typography.font_scale)),
        );
        DesktopValue::Record(map)
    }

    fn motion_value(&self) -> DesktopValue {
        let mut map = BTreeMap::new();
        map.insert(
            "animations_enabled".to_owned(),
            DesktopValue::Bool(self.motion.animations_enabled),
        );
        map.insert(
            "spring_stiffness".to_owned(),
            DesktopValue::Number(f64::from(self.motion.spring_stiffness)),
        );
        map.insert(
            "spring_damping".to_owned(),
            DesktopValue::Number(f64::from(self.motion.spring_damping)),
        );
        DesktopValue::Record(map)
    }

    fn transparency_value(&self) -> DesktopValue {
        let mut map = BTreeMap::new();
        map.insert(
            "enabled".to_owned(),
            DesktopValue::Bool(self.transparency.enabled),
        );
        map.insert(
            "surface_opacity".to_owned(),
            DesktopValue::Number(f64::from(self.transparency.surface_opacity)),
        );
        map.insert(
            "raised_opacity".to_owned(),
            DesktopValue::Number(f64::from(self.transparency.raised_opacity)),
        );
        map.insert(
            "frosted_glass".to_owned(),
            DesktopValue::Bool(self.transparency.frosted_glass),
        );
        map.insert(
            "backdrop_blur".to_owned(),
            DesktopValue::Number(f64::from(self.transparency.backdrop_blur)),
        );
        DesktopValue::Record(map)
    }

    fn effects_value(&self) -> DesktopValue {
        let mut map = BTreeMap::new();
        map.insert(
            "shadow_enabled".to_owned(),
            DesktopValue::Bool(self.effects.shadow_enabled),
        );
        map.insert(
            "shadow_blur".to_owned(),
            DesktopValue::Number(f64::from(self.effects.shadow_blur)),
        );
        map.insert(
            "shadow_spread".to_owned(),
            DesktopValue::Number(f64::from(self.effects.shadow_spread)),
        );
        map.insert(
            "shadow_offset_y".to_owned(),
            DesktopValue::Number(f64::from(self.effects.shadow_offset_y)),
        );
        map.insert(
            "glow_enabled".to_owned(),
            DesktopValue::Bool(self.effects.glow_enabled),
        );
        map.insert(
            "glow_blur".to_owned(),
            DesktopValue::Number(f64::from(self.effects.glow_blur)),
        );
        map.insert(
            "glow_spread".to_owned(),
            DesktopValue::Number(f64::from(self.effects.glow_spread)),
        );
        DesktopValue::Record(map)
    }
}

fn scale_value(scale: DesktopThemeScale) -> DesktopValue {
    let mut map = BTreeMap::new();
    map.insert("xs".to_owned(), DesktopValue::Number(f64::from(scale.xs)));
    map.insert("sm".to_owned(), DesktopValue::Number(f64::from(scale.sm)));
    map.insert("md".to_owned(), DesktopValue::Number(f64::from(scale.md)));
    map.insert("lg".to_owned(), DesktopValue::Number(f64::from(scale.lg)));
    map.insert("xl".to_owned(), DesktopValue::Number(f64::from(scale.xl)));
    DesktopValue::Record(map)
}

fn record_str(entries: &[(&str, &str)]) -> DesktopValue {
    let mut map = BTreeMap::new();
    for (k, v) in entries {
        map.insert((*k).to_owned(), DesktopValue::String((*v).to_owned()));
    }
    DesktopValue::Record(map)
}

fn surface_from_tokens(tokens: &kylver_tokens::SemanticTokens) -> DesktopThemeSurface {
    DesktopThemeSurface {
        base: tokens.surface.base.to_hex_rgba(),
        raised: tokens.surface.raised.to_hex_rgba(),
        elevated: tokens.surface.elevated.to_hex_rgba(),
        bar: tokens.surface.bar.to_hex_rgba(),
        overlay: tokens.surface.overlay.to_hex_rgba(),
        accent: tokens.surface.accent.to_hex_rgba(),
        scrim: tokens.surface.scrim.to_hex_rgba(),
    }
}

fn text_from_tokens(tokens: &kylver_tokens::SemanticTokens) -> DesktopThemeText {
    DesktopThemeText {
        strong: tokens.text.strong.to_hex_rgba(),
        base: tokens.text.base.to_hex_rgba(),
        muted: tokens.text.muted.to_hex_rgba(),
        accent: tokens.text.accent.to_hex_rgba(),
        success: tokens.text.success.to_hex_rgba(),
        warning: tokens.text.warning.to_hex_rgba(),
        danger: tokens.text.danger.to_hex_rgba(),
    }
}

fn border_from_tokens(tokens: &kylver_tokens::SemanticTokens) -> DesktopThemeBorder {
    DesktopThemeBorder {
        subtle: tokens.border.subtle.to_hex_rgba(),
        base: tokens.border.base.to_hex_rgba(),
        accent: tokens.border.accent.to_hex_rgba(),
        danger: tokens.border.danger.to_hex_rgba(),
    }
}

fn typography_from_tokens(tokens: &kylver_tokens::SemanticTokens) -> DesktopThemeTypography {
    let base_size = tokens.typography.base_size;
    let font_scale = if base_size.is_finite() && base_size > 0.0 {
        (base_size / 12.0).clamp(0.5, 2.5)
    } else {
        1.0
    };
    DesktopThemeTypography {
        sans: tokens.typography.sans.clone(),
        mono: tokens.typography.mono.clone(),
        base_size,
        font_scale,
    }
}

fn transparency_from_tokens(tokens: &kylver_tokens::SemanticTokens) -> DesktopThemeTransparency {
    let enabled = tokens.transparency.is_enabled();
    let frosted_glass = enabled && tokens.transparency.frosted_glass;
    DesktopThemeTransparency {
        enabled,
        surface_opacity: tokens.transparency.effective_surface_opacity(),
        raised_opacity: if enabled {
            tokens.transparency.raised_opacity
        } else {
            1.0
        },
        frosted_glass,
        backdrop_blur: if frosted_glass {
            tokens.transparency.backdrop_blur
        } else {
            0.0
        },
    }
}

fn effects_from_tokens(tokens: &kylver_tokens::SemanticTokens) -> DesktopThemeEffects {
    DesktopThemeEffects {
        shadow_enabled: tokens
            .effects
            .shadow_enabled
            .unwrap_or(tokens.effects.shadow_blur > 0.0),
        shadow_blur: tokens.effects.shadow_blur,
        shadow_spread: tokens.effects.shadow_spread,
        shadow_offset_y: tokens.effects.shadow_offset_y,
        glow_enabled: tokens
            .effects
            .glow_enabled
            .unwrap_or(!tokens.is_light && tokens.effects.glow_blur > 0.0),
        glow_blur: tokens.effects.glow_blur,
        glow_spread: tokens.effects.glow_spread,
    }
}
