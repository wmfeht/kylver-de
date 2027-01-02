// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ansi::AnsiPalette;
use crate::color::Rgba;
use crate::wallpaper::WallpaperFit;

pub const MIN_ROUNDNESS: f32 = 0.0;
pub const MAX_ROUNDNESS: f32 = 2.0;
pub const DEFAULT_DECORATION_ID: &str = "kylver.default";
pub const DEFAULT_WORKSPACE_SLIDE_GAP: f32 = 24.0;
pub const MAX_WORKSPACE_SLIDE_GAP: f32 = 256.0;
pub const DEFAULT_WINDOW_INNER_GAP: f32 = 10.0;
pub const DEFAULT_WINDOW_OUTER_GAP: f32 = 12.0;
pub const MAX_WINDOW_GAP: f32 = 64.0;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SurfaceTokens {
    pub base: Rgba,
    pub raised: Rgba,
    pub bar: Rgba,
    pub elevated: Rgba,
    pub overlay: Rgba,
    pub accent: Rgba,
    pub scrim: Rgba,
}

impl Default for SurfaceTokens {
    fn default() -> Self {
        Self::dark_default()
    }
}

impl SurfaceTokens {
    #[must_use]
    pub const fn dark_default() -> Self {
        Self {
            base: Rgba::from_rgb8(17, 19, 24),
            raised: Rgba::from_rgb8(24, 27, 35),
            bar: Rgba::from_rgba8(20, 23, 30, 248),
            elevated: Rgba::from_rgb8(30, 34, 44),
            overlay: Rgba::from_rgba8(24, 28, 37, 242),
            accent: Rgba::from_rgb8(94, 156, 255),
            scrim: Rgba::from_rgba8(8, 10, 14, 140),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BorderTokens {
    pub subtle: Rgba,
    pub base: Rgba,
    pub accent: Rgba,
    pub danger: Rgba,
}

impl Default for BorderTokens {
    fn default() -> Self {
        Self::dark_default()
    }
}

impl BorderTokens {
    #[must_use]
    pub const fn dark_default() -> Self {
        Self {
            subtle: Rgba::from_rgb8(46, 53, 68),
            base: Rgba::from_rgb8(62, 72, 92),
            accent: Rgba::from_rgb8(94, 156, 255),
            danger: Rgba::from_rgb8(240, 104, 114),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextTokens {
    pub strong: Rgba,
    pub base: Rgba,
    pub muted: Rgba,
    pub accent: Rgba,
    pub danger: Rgba,
    pub warning: Rgba,
    pub success: Rgba,
}

impl Default for TextTokens {
    fn default() -> Self {
        Self::dark_default()
    }
}

impl TextTokens {
    #[must_use]
    pub const fn dark_default() -> Self {
        Self {
            strong: Rgba::from_rgb8(232, 236, 244),
            base: Rgba::from_rgb8(204, 211, 224),
            muted: Rgba::from_rgb8(142, 152, 172),
            accent: Rgba::from_rgb8(126, 180, 255),
            danger: Rgba::from_rgb8(247, 118, 142),
            warning: Rgba::from_rgb8(224, 175, 104),
            success: Rgba::from_rgb8(158, 206, 106),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpaceTokens {
    pub xs: f32,
    pub sm: f32,
    pub md: f32,
    pub lg: f32,
    pub xl: f32,
    pub bar_height: f32,
    pub inner_gap: f32,
    pub outer_gap: f32,
}

impl Default for SpaceTokens {
    fn default() -> Self {
        Self::dark_default()
    }
}

impl SpaceTokens {
    #[must_use]
    pub const fn dark_default() -> Self {
        Self {
            xs: 4.0,
            sm: 8.0,
            md: 12.0,
            lg: 16.0,
            xl: 24.0,
            bar_height: 30.0,
            inner_gap: DEFAULT_WINDOW_INNER_GAP,
            outer_gap: DEFAULT_WINDOW_OUTER_GAP,
        }
    }

    #[must_use]
    pub fn normalized(self) -> Self {
        let defaults = Self::dark_default();
        Self {
            xs: clamp_finite(self.xs, 0.0, 64.0, defaults.xs),
            sm: clamp_finite(self.sm, 0.0, 64.0, defaults.sm),
            md: clamp_finite(self.md, 0.0, 96.0, defaults.md),
            lg: clamp_finite(self.lg, 0.0, 128.0, defaults.lg),
            xl: clamp_finite(self.xl, 0.0, 160.0, defaults.xl),
            bar_height: clamp_finite(self.bar_height, 16.0, 96.0, defaults.bar_height),
            inner_gap: clamp_finite(self.inner_gap, 0.0, MAX_WINDOW_GAP, defaults.inner_gap)
                .round(),
            outer_gap: clamp_finite(self.outer_gap, 0.0, MAX_WINDOW_GAP, defaults.outer_gap)
                .round(),
        }
    }

    #[must_use]
    pub fn inner_gap_px(self) -> i32 {
        clamp_finite(
            self.inner_gap,
            0.0,
            MAX_WINDOW_GAP,
            DEFAULT_WINDOW_INNER_GAP,
        )
        .round() as i32
    }

    #[must_use]
    pub fn outer_gap_px(self) -> i32 {
        clamp_finite(
            self.outer_gap,
            0.0,
            MAX_WINDOW_GAP,
            DEFAULT_WINDOW_OUTER_GAP,
        )
        .round() as i32
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TypeTokens {
    pub sans: String,
    pub mono: String,
    pub base_size: f32,
}

impl Default for TypeTokens {
    fn default() -> Self {
        Self {
            sans: "Inter".to_owned(),
            mono: "FiraCode Nerd Font".to_owned(),
            base_size: 12.0,
        }
    }
}

impl TypeTokens {
    #[must_use]
    pub fn normalized(self) -> Self {
        let defaults = Self::default();
        let sans = self.sans.trim();
        let mono = self.mono.trim();
        Self {
            sans: if sans.is_empty() {
                defaults.sans
            } else {
                sans.to_owned()
            },
            mono: if mono.is_empty() {
                defaults.mono
            } else {
                mono.to_owned()
            },
            base_size: clamp_finite(self.base_size, 6.0, 48.0, defaults.base_size),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MotionTokens {
    pub spring_stiffness: f32,
    pub spring_damping: f32,
    pub animations_enabled: bool,
    pub workspace_slide_gap: f32,
}

impl Default for MotionTokens {
    fn default() -> Self {
        Self::dark_default()
    }
}

impl MotionTokens {
    #[must_use]
    pub const fn dark_default() -> Self {
        Self {
            spring_stiffness: 420.0,
            spring_damping: 34.0,
            animations_enabled: true,
            workspace_slide_gap: DEFAULT_WORKSPACE_SLIDE_GAP,
        }
    }

    #[must_use]
    pub fn normalized(self) -> Self {
        let defaults = Self::dark_default();
        Self {
            spring_stiffness: clamp_finite(
                self.spring_stiffness,
                10.0,
                5000.0,
                defaults.spring_stiffness,
            ),
            spring_damping: clamp_finite(self.spring_damping, 1.0, 500.0, defaults.spring_damping),
            animations_enabled: self.animations_enabled,
            workspace_slide_gap: clamp_finite(
                self.workspace_slide_gap,
                0.0,
                MAX_WORKSPACE_SLIDE_GAP,
                defaults.workspace_slide_gap,
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TransparencyTokens {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    pub surface_opacity: f32,
    pub raised_opacity: f32,
    pub frosted_glass: bool,
    pub backdrop_blur: f32,
    pub unfocused_multiplier: f32,
}

impl Default for TransparencyTokens {
    fn default() -> Self {
        Self::dark_default()
    }
}

impl TransparencyTokens {
    #[must_use]
    pub const fn dark_default() -> Self {
        Self {
            enabled: None,
            surface_opacity: 0.94,
            raised_opacity: 0.96,
            frosted_glass: true,
            backdrop_blur: 20.0,
            unfocused_multiplier: 1.0,
        }
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        if self.enabled == Some(false) {
            return false;
        }
        self.surface_opacity < 0.999 || self.raised_opacity < 0.999 || self.frosted_glass
    }

    #[must_use]
    pub fn effective_surface_opacity(&self) -> f32 {
        if self.is_enabled() {
            self.surface_opacity
        } else {
            1.0
        }
    }

    #[must_use]
    pub fn normalized(self) -> Self {
        let defaults = Self::dark_default();
        Self {
            enabled: self.enabled,
            surface_opacity: clamp_finite(self.surface_opacity, 0.0, 1.0, defaults.surface_opacity),
            raised_opacity: clamp_finite(self.raised_opacity, 0.0, 1.0, defaults.raised_opacity),
            frosted_glass: self.frosted_glass,
            backdrop_blur: clamp_finite(self.backdrop_blur, 0.0, 64.0, defaults.backdrop_blur),
            unfocused_multiplier: clamp_finite(
                self.unfocused_multiplier,
                0.0,
                2.0,
                defaults.unfocused_multiplier,
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SurfaceEffectsTokens {
    pub shadow_blur: f32,
    pub shadow_spread: f32,
    pub shadow_offset_y: f32,
    pub glow_blur: f32,
    pub glow_spread: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glow_enabled: Option<bool>,
    #[serde(default)]
    pub bar_glow: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow_enabled: Option<bool>,
    #[serde(default)]
    pub bar_shadow: bool,
    #[serde(default = "default_true")]
    pub panel_border: bool,
    #[serde(default = "default_true")]
    pub bar_border: bool,
    #[serde(default)]
    pub bar_decoration_effects: bool,
    #[serde(default)]
    pub shell_inherit_decorations: bool,
    #[serde(default = "default_true")]
    pub dock_use_at_rest: bool,
}

impl Default for SurfaceEffectsTokens {
    fn default() -> Self {
        Self::dark_default()
    }
}

impl SurfaceEffectsTokens {
    #[must_use]
    pub const fn dark_default() -> Self {
        Self {
            shadow_blur: 20.0,
            shadow_spread: 0.0,
            shadow_offset_y: 6.0,
            glow_blur: 18.0,
            glow_spread: 0.0,
            glow_enabled: None,
            bar_glow: false,
            shadow_enabled: None,
            bar_shadow: false,
            panel_border: true,
            bar_border: true,
            bar_decoration_effects: false,
            shell_inherit_decorations: false,
            dock_use_at_rest: true,
        }
    }

    #[must_use]
    pub fn normalized(self) -> Self {
        let defaults = Self::dark_default();
        Self {
            shadow_blur: clamp_finite(self.shadow_blur, 0.0, 48.0, defaults.shadow_blur),
            shadow_spread: clamp_finite(self.shadow_spread, -12.0, 24.0, defaults.shadow_spread),
            shadow_offset_y: clamp_finite(
                self.shadow_offset_y,
                -24.0,
                24.0,
                defaults.shadow_offset_y,
            ),
            glow_blur: clamp_finite(self.glow_blur, 0.0, 48.0, defaults.glow_blur),
            glow_spread: clamp_finite(self.glow_spread, -12.0, 24.0, defaults.glow_spread),
            glow_enabled: self.glow_enabled,
            bar_glow: self.bar_glow,
            shadow_enabled: self.shadow_enabled,
            bar_shadow: self.bar_shadow,
            panel_border: self.panel_border,
            bar_border: self.bar_border,
            bar_decoration_effects: self.bar_decoration_effects,
            shell_inherit_decorations: self.shell_inherit_decorations,
            dock_use_at_rest: self.dock_use_at_rest,
        }
    }
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SemanticTokens {
    pub name: String,
    pub is_light: bool,
    pub base_radius: f32,
    pub roundness: f32,
    pub decoration: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wallpaper: Option<String>,
    #[serde(default)]
    pub wallpaper_fit: WallpaperFit,
    pub surface: SurfaceTokens,
    pub border: BorderTokens,
    pub text: TextTokens,
    pub space: SpaceTokens,
    pub typography: TypeTokens,
    pub motion: MotionTokens,
    pub transparency: TransparencyTokens,
    pub effects: SurfaceEffectsTokens,
    #[serde(default)]
    pub window_styles: crate::window_styles::WindowStylesTokens,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bar_background_color: Option<crate::window_styles::StyleColorRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_stock: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloned_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ansi: Option<AnsiPalette>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub external: BTreeMap<String, BTreeMap<String, String>>,
}

impl Default for SemanticTokens {
    fn default() -> Self {
        crate::presets::everfjord()
    }
}

impl SemanticTokens {
    #[must_use]
    pub fn dark_default() -> Self {
        Self {
            name: "kylver-dark".to_owned(),
            is_light: false,
            base_radius: 4.0,
            roundness: 1.0,
            decoration: DEFAULT_DECORATION_ID.to_owned(),
            wallpaper: None,
            wallpaper_fit: WallpaperFit::Cover,
            surface: SurfaceTokens::dark_default(),
            border: BorderTokens::dark_default(),
            text: TextTokens::dark_default(),
            space: SpaceTokens::dark_default(),
            typography: TypeTokens::default(),
            motion: MotionTokens::dark_default(),
            transparency: TransparencyTokens::dark_default(),
            effects: SurfaceEffectsTokens::dark_default(),
            window_styles: crate::window_styles::WindowStylesTokens::default(),
            bar_background_color: None,
            origin_stock: None,
            cloned_from: None,
            ansi: Some(AnsiPalette {
                black: Rgba::from_rgb8(0x14, 0x17, 0x1e),
                red: Rgba::from_rgb8(0xf7, 0x76, 0x8e),
                green: Rgba::from_rgb8(0x9e, 0xce, 0x6a),
                yellow: Rgba::from_rgb8(0xe0, 0xaf, 0x68),
                blue: Rgba::from_rgb8(0x5e, 0x9c, 0xff),
                magenta: Rgba::from_rgb8(0xc0, 0x99, 0xff),
                cyan: Rgba::from_rgb8(0x67, 0xd4, 0xf1),
                white: Rgba::from_rgb8(0xcc, 0xd3, 0xe0),
                bright_black: Rgba::from_rgb8(0x5a, 0x65, 0x7d),
                bright_red: Rgba::from_rgb8(0xff, 0x92, 0xa6),
                bright_green: Rgba::from_rgb8(0xb7, 0xe2, 0x87),
                bright_yellow: Rgba::from_rgb8(0xf2, 0xc6, 0x85),
                bright_blue: Rgba::from_rgb8(0x7e, 0xb4, 0xff),
                bright_magenta: Rgba::from_rgb8(0xd4, 0xb5, 0xff),
                bright_cyan: Rgba::from_rgb8(0x8b, 0xe3, 0xfa),
                bright_white: Rgba::from_rgb8(0xe8, 0xec, 0xf4),
            }),
            external: BTreeMap::from([
                (
                    "neovim".to_owned(),
                    BTreeMap::from([
                        ("colorscheme".to_owned(), "habamax".to_owned()),
                        ("background".to_owned(), "dark".to_owned()),
                    ]),
                ),
                (
                    "zed".to_owned(),
                    BTreeMap::from([("theme".to_owned(), "One Dark".to_owned())]),
                ),
                (
                    "vscode".to_owned(),
                    BTreeMap::from([("theme".to_owned(), "Default Dark Modern".to_owned())]),
                ),
            ]),
        }
    }

    #[must_use]
    pub fn resolved_ansi(&self) -> AnsiPalette {
        self.ansi.unwrap_or_else(|| AnsiPalette::derive_from(self))
    }

    #[must_use]
    pub fn normalized(self) -> Self {
        let name = self.name.trim();
        let decoration = self.decoration.trim();
        let external = normalize_external_hints(self.external);
        Self {
            name: if name.is_empty() {
                crate::presets::DEFAULT_PRESET_NAME.to_owned()
            } else {
                name.to_owned()
            },
            is_light: self.is_light,
            base_radius: clamp_finite(self.base_radius, 0.0, 32.0, 4.0),
            roundness: clamp_roundness(self.roundness),
            decoration: if decoration.is_empty() {
                DEFAULT_DECORATION_ID.to_owned()
            } else {
                decoration.to_owned()
            },
            wallpaper: self.wallpaper.and_then(|raw| {
                let trimmed = raw.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }),
            wallpaper_fit: self.wallpaper_fit,
            surface: self.surface,
            border: self.border,
            text: self.text,
            space: self.space.normalized(),
            typography: self.typography.normalized(),
            motion: self.motion.normalized(),
            transparency: self.transparency.normalized(),
            effects: self.effects.normalized(),
            window_styles: self.window_styles.normalized(),
            bar_background_color: self
                .bar_background_color
                .map(crate::window_styles::StyleColorRef::normalized)
                .filter(|c| c.token_name().is_none_or(|t| !t.is_empty())),
            origin_stock: self.origin_stock.and_then(normalize_optional_slug),
            cloned_from: self.cloned_from.and_then(normalize_optional_slug),
            ansi: self.ansi,
            external,
        }
    }

    #[must_use]
    pub fn roundness_from_percent(percent: u16) -> f32 {
        f32::from(percent.min(200)) / 100.0
    }

    #[must_use]
    pub fn scaled_radius(&self, base: f32) -> f32 {
        if !base.is_finite() {
            return 0.0;
        }
        (base * clamp_roundness(self.roundness)).max(0.0)
    }

    #[must_use]
    pub fn window_outer_base_radius(&self) -> f32 {
        if self.base_radius.is_finite() {
            self.base_radius.clamp(0.0, 32.0) * 2.0
        } else {
            8.0
        }
    }

    #[must_use]
    pub fn concentric_inner_radius(&self, outer_base: f32, padding: f32) -> f32 {
        let pad = if padding.is_finite() {
            padding.max(0.0)
        } else {
            0.0
        };
        (self.scaled_radius(outer_base) - pad).max(0.0)
    }
}

type ExternalHints = BTreeMap<String, BTreeMap<String, String>>;

fn normalize_external_hints(hints: ExternalHints) -> ExternalHints {
    let mut normalized = ExternalHints::new();
    for (target, entries) in hints {
        let target = target.trim();
        if target.is_empty() {
            continue;
        }
        // Merge targets that trim to the same name, preserving map order for collisions.
        for (key, value) in entries.into_iter().filter_map(normalize_hint) {
            normalized
                .entry(target.to_owned())
                .or_default()
                .insert(key, value);
        }
    }
    normalized
}

fn normalize_optional_slug(raw: String) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn normalize_hint((key, value): (String, String)) -> Option<(String, String)> {
    let key = key.trim();
    let value = value.trim();
    (!key.is_empty() && !value.is_empty()).then(|| (key.to_owned(), value.to_owned()))
}

#[must_use]
pub fn clamp_roundness(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(MIN_ROUNDNESS, MAX_ROUNDNESS)
    } else {
        1.0
    }
}

fn clamp_finite(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}
