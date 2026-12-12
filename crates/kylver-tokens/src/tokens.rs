//! Semantic design token structures (`surface.*`, `border.*`, `text.*`, `space.*`,
//! `typography.*`, `motion.*`, `transparency.*`, `effects.*`), parametric roundness, and
//! concentric inner-radius math.

use serde::{Deserialize, Serialize};

use crate::color::Rgba;
use crate::wallpaper::WallpaperFit;

/// Minimum allowed parametric roundness multiplier (`0%`, square corners).
pub const MIN_ROUNDNESS: f32 = 0.0;
/// Maximum allowed parametric roundness multiplier (`200%`, double base radius).
pub const MAX_ROUNDNESS: f32 = 2.0;
/// Default bundled window decoration pack identifier.
pub const DEFAULT_DECORATION_ID: &str = "kylver.default";
/// Default vertical gap in logical pixels between adjacent workspaces during vertical slide
/// transitions.
pub const DEFAULT_WORKSPACE_SLIDE_GAP: f32 = 24.0;
/// Maximum allowed vertical gap in logical pixels between adjacent workspaces during vertical
/// slide transitions.
pub const MAX_WORKSPACE_SLIDE_GAP: f32 = 256.0;

/// Surface background tokens (`surface.*`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SurfaceTokens {
    /// Compositor canvas backdrop (`surface.base`).
    pub base: Rgba,
    /// Slightly lifted chrome container (`surface.raised`).
    pub raised: Rgba,
    /// Top bar & docked chrome surface (`surface.bar`).
    pub bar: Rgba,
    /// Elevated pill/card surface (`surface.elevated`).
    pub elevated: Rgba,
    /// Floating popover, menu, or overlay surface (`surface.overlay`).
    pub overlay: Rgba,
    /// Accent fill (`surface.accent`).
    pub accent: Rgba,
    /// Translucent backdrop dim behind modals (`surface.scrim`).
    pub scrim: Rgba,
}

impl Default for SurfaceTokens {
    fn default() -> Self {
        Self::dark_default()
    }
}

impl SurfaceTokens {
    /// Canonical dark surface tokens for `kylver-dark`.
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

/// Border & hairline tokens (`border.*`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BorderTokens {
    /// Subtle structural hairline (`border.subtle`).
    pub subtle: Rgba,
    /// Standard structural border (`border.base`).
    pub base: Rgba,
    /// Focused/active accent border (`border.accent`).
    pub accent: Rgba,
    /// Destructive/error border (`border.danger`).
    pub danger: Rgba,
}

impl Default for BorderTokens {
    fn default() -> Self {
        Self::dark_default()
    }
}

impl BorderTokens {
    /// Canonical dark border tokens for `kylver-dark`.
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

/// Text foreground tokens (`text.*`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextTokens {
    /// Primary high-contrast ink (`text.strong`).
    pub strong: Rgba,
    /// Standard body ink (`text.base`).
    pub base: Rgba,
    /// Secondary muted ink (`text.muted`).
    pub muted: Rgba,
    /// Accent ink (`text.accent`).
    pub accent: Rgba,
    /// Error / destructive status ink (`text.danger`).
    pub danger: Rgba,
    /// Warning status ink (`text.warning`).
    pub warning: Rgba,
    /// Success status ink (`text.success`).
    pub success: Rgba,
}

impl Default for TextTokens {
    fn default() -> Self {
        Self::dark_default()
    }
}

impl TextTokens {
    /// Canonical dark text tokens for `kylver-dark`.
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

/// Spacing & chrome sizing tokens (`space.*`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpaceTokens {
    /// Extra-small spacing (`4.0`).
    pub xs: f32,
    /// Small spacing (`8.0`).
    pub sm: f32,
    /// Medium spacing (`12.0`).
    pub md: f32,
    /// Large spacing (`16.0`).
    pub lg: f32,
    /// Extra-large spacing (`24.0`).
    pub xl: f32,
    /// Default horizontal top-bar height (`30.0`).
    pub bar_height: f32,
}

impl Default for SpaceTokens {
    fn default() -> Self {
        Self::dark_default()
    }
}

impl SpaceTokens {
    /// Canonical spacing tokens.
    #[must_use]
    pub const fn dark_default() -> Self {
        Self {
            xs: 4.0,
            sm: 8.0,
            md: 12.0,
            lg: 16.0,
            xl: 24.0,
            bar_height: 30.0,
        }
    }

    /// Clamps spacing values into safe non-negative bounds.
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
        }
    }
}

/// Typography tokens (`typography.*`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TypeTokens {
    /// Primary proportional UI sans-serif family.
    pub sans: String,
    /// Monospace family for code, badges, and numeric readouts.
    pub mono: String,
    /// Base UI font size in logical pixels (`12.0`).
    pub base_size: f32,
}

impl Default for TypeTokens {
    fn default() -> Self {
        Self {
            sans: "Inter".to_owned(),
            mono: "JetBrainsMono Nerd Font".to_owned(),
            base_size: 12.0,
        }
    }
}

impl TypeTokens {
    /// Normalizes font names (falling back to defaults when blank) and clamps `base_size`.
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

/// Motion & spring physics tokens (`motion.*`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MotionTokens {
    /// Spring stiffness constant for interactive UI transitions.
    pub spring_stiffness: f32,
    /// Spring damping coefficient for interactive UI transitions.
    pub spring_damping: f32,
    /// Master switch enabling or disabling UI animations.
    pub animations_enabled: bool,
    /// Vertical gap in logical pixels between adjacent workspaces during vertical slide
    /// transitions.
    pub workspace_slide_gap: f32,
}

impl Default for MotionTokens {
    fn default() -> Self {
        Self::dark_default()
    }
}

impl MotionTokens {
    /// Canonical snappy spring motion defaults.
    #[must_use]
    pub const fn dark_default() -> Self {
        Self {
            spring_stiffness: 420.0,
            spring_damping: 34.0,
            animations_enabled: true,
            workspace_slide_gap: DEFAULT_WORKSPACE_SLIDE_GAP,
        }
    }

    /// Clamps spring constants and workspace slide gap into stable bounds.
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

/// Surface transparency & frosted-glass tokens (`transparency.*`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TransparencyTokens {
    /// Opacity for primary shell surfaces in `[0.0, 1.0]`.
    pub surface_opacity: f32,
    /// Opacity for raised cards, inputs, and chrome in `[0.0, 1.0]`.
    pub raised_opacity: f32,
    /// Enables frosted-glass backdrop blur and subtle rim highlights.
    pub frosted_glass: bool,
    /// Backdrop blur radius in logical pixels (`0.0..=64.0`).
    pub backdrop_blur: f32,
    /// Transparency multiplier applied when a surface is unfocused (`0.0..=2.0`).
    pub unfocused_multiplier: f32,
}

impl Default for TransparencyTokens {
    fn default() -> Self {
        Self::dark_default()
    }
}

impl TransparencyTokens {
    /// Canonical transparency and frosted-glass defaults.
    #[must_use]
    pub const fn dark_default() -> Self {
        Self {
            surface_opacity: 0.94,
            raised_opacity: 0.96,
            frosted_glass: true,
            backdrop_blur: 20.0,
            unfocused_multiplier: 1.0,
        }
    }

    /// Clamps opacities, blur radius, and unfocused multiplier into valid ranges.
    #[must_use]
    pub fn normalized(self) -> Self {
        let defaults = Self::dark_default();
        Self {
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

/// Drop-shadow and accent-glow surface effect tokens (`effects.*`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SurfaceEffectsTokens {
    /// Drop-shadow blur radius in logical pixels (`0.0..=48.0`).
    pub shadow_blur: f32,
    /// Drop-shadow spread radius in logical pixels (`-12.0..=24.0`).
    pub shadow_spread: f32,
    /// Drop-shadow vertical offset in logical pixels (`-24.0..=24.0`).
    pub shadow_offset_y: f32,
    /// Accent glow blur radius in logical pixels (`0.0..=48.0`).
    pub glow_blur: f32,
    /// Accent glow spread radius in logical pixels (`-12.0..=24.0`).
    pub glow_spread: f32,
    /// Explicit accent glow toggle (`None` derives `!is_light && glow_blur > 0.0`, while
    /// `Some(bool)` toggles glow on/off without erasing [`Self::glow_blur`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glow_enabled: Option<bool>,
    /// Whether docked status bars also inherit ambient accent glow.
    #[serde(default)]
    pub bar_glow: bool,
    /// Explicit drop-shadow toggle (`None` derives `shadow_blur > 0.0`, while `Some(bool)` toggles
    /// drop shadows on/off without erasing [`Self::shadow_blur`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow_enabled: Option<bool>,
    /// Whether docked status bars also inherit drop shadows.
    #[serde(default)]
    pub bar_shadow: bool,
    /// Whether floating panels and popovers render a structural border.
    #[serde(default = "default_true")]
    pub panel_border: bool,
    /// Whether docked status bars render a structural border.
    #[serde(default = "default_true")]
    pub bar_border: bool,
}

impl Default for SurfaceEffectsTokens {
    fn default() -> Self {
        Self::dark_default()
    }
}

impl SurfaceEffectsTokens {
    /// Canonical drop-shadow and glow effect defaults.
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
        }
    }

    /// Clamps blur, spread, and offset fields into valid bounds.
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
        }
    }
}

const fn default_true() -> bool {
    true
}

/// Dark-first semantic token set driving compositor chrome, `kylver-kit`, and the shell.
///
/// Scalar fields are ordered ahead of nested tables so TOML serialization succeeds directly via
/// `toml::to_string` without encountering `ValueAfterTable` errors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SemanticTokens {
    /// Theme slug or display identifier (e.g. `"kylver-dark"`).
    pub name: String,
    /// Whether this theme is authored for light surfaces (`false` for dark-first themes).
    pub is_light: bool,
    /// Base pill/chrome corner radius before parametric roundness scaling.
    pub base_radius: f32,
    /// Parametric roundness multiplier in `[0.0, 2.0]` (`0–200%`).
    pub roundness: f32,
    /// Active window decoration pack ID (e.g. `"kylver.default"`, `"kylver.neon"`,
    /// `"kylver.minimal"`).
    pub decoration: String,
    /// Optional active desktop wallpaper image path associated with this theme.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wallpaper: Option<String>,
    /// Scaling and alignment mode applied to [`Self::wallpaper`].
    #[serde(default)]
    pub wallpaper_fit: WallpaperFit,
    /// Surface backgrounds.
    pub surface: SurfaceTokens,
    /// Hairline and focus borders.
    pub border: BorderTokens,
    /// Text foregrounds.
    pub text: TextTokens,
    /// Spacing and bar dimensions.
    pub space: SpaceTokens,
    /// Typography families and base scale.
    pub typography: TypeTokens,
    /// Motion and spring physics settings.
    pub motion: MotionTokens,
    /// Surface opacity and frosted-glass backdrop settings.
    pub transparency: TransparencyTokens,
    /// Drop-shadow and accent-glow parameters.
    pub effects: SurfaceEffectsTokens,
}

impl Default for SemanticTokens {
    fn default() -> Self {
        crate::presets::kylver()
    }
}

impl SemanticTokens {
    /// Canonical dark-first semantic palette for `kylver-de` (`kylver-dark`).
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
        }
    }

    /// Returns a normalized copy with all numeric fields safely clamped within valid bounds.
    #[must_use]
    pub fn normalized(self) -> Self {
        let name = self.name.trim();
        let decoration = self.decoration.trim();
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
        }
    }

    /// Converts a `0..=200` percentage into a clamped `[0.0, 2.0]` roundness multiplier.
    #[must_use]
    pub fn roundness_from_percent(percent: u16) -> f32 {
        f32::from(percent.min(200)) / 100.0
    }

    /// Returns the effective corner radius after applying the `0–200%` parametric roundness
    /// multiplier.
    #[must_use]
    pub fn scaled_radius(&self, base: f32) -> f32 {
        if !base.is_finite() {
            return 0.0;
        }
        (base * clamp_roundness(self.roundness)).max(0.0)
    }

    /// Computes concentric inner corner radius: `max(0, outer_radius - padding)`.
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

/// Clamps a roundness multiplier into `[MIN_ROUNDNESS, MAX_ROUNDNESS]` (`0.0..=2.0`).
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
