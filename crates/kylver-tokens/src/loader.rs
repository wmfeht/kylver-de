//! Sparse TOML theme overrides, layered system/user config loading, and atomic [`ThemeStore`]
//! reloads.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::color::Rgba;
use crate::error::TokenError;
use crate::presets::{DEFAULT_PRESET_NAME, preset_by_name};
use crate::tokens::{MAX_ROUNDNESS, MIN_ROUNDNESS, SemanticTokens, clamp_roundness};

/// Immutable distribution-level theme override file path.
pub const SYSTEM_THEME_PATH: &str = "/usr/share/kylver/theme.toml";

/// Resolves the per-user theme override path: `$XDG_CONFIG_HOME/kylver/theme.toml` or
/// `~/.config/kylver/theme.toml`.
#[must_use]
pub fn user_theme_path() -> Option<PathBuf> {
    if let Some(config_home) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(config_home).join("kylver/theme.toml"));
    }
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(home).join(".config/kylver/theme.toml"))
}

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
}

/// Sparse transparency & frosted-glass overrides (`[transparency]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TransparencyOverride {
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

    /// Applies this sparse override onto `tokens`, optionally resetting to a bundled preset first
    /// if [`Self::preset`] names a recognized built-in theme.
    ///
    /// Returns the canonical preset slug when [`Self::preset`] resolved to a known preset.
    pub fn apply_to(&self, tokens: &mut SemanticTokens) -> Option<String> {
        let mut resolved_preset = None;
        if let Some(preset_name) = self.preset.as_deref()
            && let Some(preset_tokens) = preset_by_name(preset_name)
        {
            resolved_preset = Some(preset_tokens.name.clone());
            *tokens = preset_tokens;
        }

        if let Some(name) = self.name.as_deref() {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                tokens.name = trimmed.to_owned();
            }
        }
        if let Some(is_light) = self.is_light {
            tokens.is_light = is_light;
        }
        if let Some(base_radius) = self.base_radius {
            tokens.base_radius = base_radius;
        }
        if let Some(roundness) = self.roundness {
            tokens.roundness = clamp_roundness(roundness);
        }

        if let Some(surface) = &self.surface {
            if let Some(v) = surface.base {
                tokens.surface.base = v;
            }
            if let Some(v) = surface.raised {
                tokens.surface.raised = v;
            }
            if let Some(v) = surface.bar {
                tokens.surface.bar = v;
            }
            if let Some(v) = surface.elevated {
                tokens.surface.elevated = v;
            }
            if let Some(v) = surface.overlay {
                tokens.surface.overlay = v;
            }
            if let Some(v) = surface.accent {
                tokens.surface.accent = v;
            }
            if let Some(v) = surface.scrim {
                tokens.surface.scrim = v;
            }
        }

        if let Some(border) = &self.border {
            if let Some(v) = border.subtle {
                tokens.border.subtle = v;
            }
            if let Some(v) = border.base {
                tokens.border.base = v;
            }
            if let Some(v) = border.accent {
                tokens.border.accent = v;
            }
            if let Some(v) = border.danger {
                tokens.border.danger = v;
            }
        }

        if let Some(text) = &self.text {
            if let Some(v) = text.strong {
                tokens.text.strong = v;
            }
            if let Some(v) = text.base {
                tokens.text.base = v;
            }
            if let Some(v) = text.muted {
                tokens.text.muted = v;
            }
            if let Some(v) = text.accent {
                tokens.text.accent = v;
            }
            if let Some(v) = text.danger {
                tokens.text.danger = v;
            }
            if let Some(v) = text.warning {
                tokens.text.warning = v;
            }
            if let Some(v) = text.success {
                tokens.text.success = v;
            }
        }

        if let Some(space) = &self.space {
            if let Some(v) = space.xs {
                tokens.space.xs = v;
            }
            if let Some(v) = space.sm {
                tokens.space.sm = v;
            }
            if let Some(v) = space.md {
                tokens.space.md = v;
            }
            if let Some(v) = space.lg {
                tokens.space.lg = v;
            }
            if let Some(v) = space.xl {
                tokens.space.xl = v;
            }
            if let Some(v) = space.bar_height {
                tokens.space.bar_height = v;
            }
        }

        if let Some(typography) = &self.typography {
            if let Some(sans) = &typography.sans {
                tokens.typography.sans = sans.clone();
            }
            if let Some(mono) = &typography.mono {
                tokens.typography.mono = mono.clone();
            }
            if let Some(base_size) = typography.base_size {
                tokens.typography.base_size = base_size;
            }
        }

        if let Some(motion) = &self.motion {
            if let Some(v) = motion.spring_stiffness {
                tokens.motion.spring_stiffness = v;
            }
            if let Some(v) = motion.spring_damping {
                tokens.motion.spring_damping = v;
            }
            if let Some(v) = motion.animations_enabled {
                tokens.motion.animations_enabled = v;
            }
        }

        if let Some(transparency) = &self.transparency {
            if let Some(v) = transparency.surface_opacity {
                tokens.transparency.surface_opacity = v;
            }
            if let Some(v) = transparency.raised_opacity {
                tokens.transparency.raised_opacity = v;
            }
            if let Some(v) = transparency.frosted_glass {
                tokens.transparency.frosted_glass = v;
            }
            if let Some(v) = transparency.backdrop_blur {
                tokens.transparency.backdrop_blur = v;
            }
            if let Some(v) = transparency.unfocused_multiplier {
                tokens.transparency.unfocused_multiplier = v;
            }
        }

        if let Some(effects) = &self.effects {
            if let Some(v) = effects.shadow_blur {
                tokens.effects.shadow_blur = v;
            }
            if let Some(v) = effects.shadow_spread {
                tokens.effects.shadow_spread = v;
            }
            if let Some(v) = effects.shadow_offset_y {
                tokens.effects.shadow_offset_y = v;
            }
            if let Some(v) = effects.glow_blur {
                tokens.effects.glow_blur = v;
            }
            if let Some(v) = effects.glow_spread {
                tokens.effects.glow_spread = v;
            }
        }

        *tokens = tokens.clone().normalized();
        resolved_preset
    }
}

/// Immutable snapshot of the resolved theme published atomically by [`ThemeStore`].
#[derive(Debug, Clone, PartialEq)]
pub struct ThemeSnapshot {
    /// Resolved semantic design tokens.
    pub tokens: SemanticTokens,
    /// Monotonically increasing revision counter bumped on every reload or update.
    pub revision: u64,
    /// Active built-in preset slug (`"kylver-dark"` by default).
    pub active_preset: String,
}

/// Loads layered theme overrides from `system_path` and `user_path` onto the built-in default
/// (`kylver-dark`).
///
/// Missing, unreadable, or malformed TOML files are skipped gracefully so a broken edit never
/// prevents the compositor or shell from rendering with a valid theme.
#[must_use]
pub fn load_merged_from_paths(
    system_path: Option<&Path>,
    user_path: Option<&Path>,
) -> ThemeSnapshot {
    let mut tokens = SemanticTokens::dark_default();
    let mut active_preset = DEFAULT_PRESET_NAME.to_owned();

    if let Some(path) = system_path
        && let Ok(ov) = ThemeOverride::from_toml_file(path)
        && let Some(preset) = ov.apply_to(&mut tokens)
    {
        active_preset = preset;
    }

    if let Some(path) = user_path
        && let Ok(ov) = ThemeOverride::from_toml_file(path)
        && let Some(preset) = ov.apply_to(&mut tokens)
    {
        active_preset = preset;
    }

    ThemeSnapshot {
        tokens: tokens.normalized(),
        revision: 1,
        active_preset,
    }
}

/// Thread-safe, atomic theme store supporting lock-light reads and live TOML reloads.
#[derive(Debug, Clone)]
pub struct ThemeStore {
    snapshot: Arc<RwLock<Arc<ThemeSnapshot>>>,
    system_path: Option<PathBuf>,
    user_path: Option<PathBuf>,
}

impl Default for ThemeStore {
    fn default() -> Self {
        Self::new(SemanticTokens::dark_default())
    }
}

impl ThemeStore {
    /// Creates a store seeded with `tokens` at revision `1` using the default system/user paths.
    #[must_use]
    pub fn new(tokens: SemanticTokens) -> Self {
        let normalized = tokens.normalized();
        let active_preset = preset_by_name(&normalized.name)
            .map_or_else(|| DEFAULT_PRESET_NAME.to_owned(), |preset| preset.name);
        let initial = Arc::new(ThemeSnapshot {
            tokens: normalized,
            revision: 1,
            active_preset,
        });
        Self {
            snapshot: Arc::new(RwLock::new(initial)),
            system_path: Some(PathBuf::from(SYSTEM_THEME_PATH)),
            user_path: user_theme_path(),
        }
    }

    /// Loads the layered theme from [`SYSTEM_THEME_PATH`] and [`user_theme_path`].
    #[must_use]
    pub fn load_default() -> Self {
        Self::load_from_paths(Some(PathBuf::from(SYSTEM_THEME_PATH)), user_theme_path())
    }

    /// Loads the layered theme from explicit system and user override paths.
    #[must_use]
    pub fn load_from_paths(system_path: Option<PathBuf>, user_path: Option<PathBuf>) -> Self {
        let initial = Arc::new(load_merged_from_paths(
            system_path.as_deref(),
            user_path.as_deref(),
        ));
        Self {
            snapshot: Arc::new(RwLock::new(initial)),
            system_path,
            user_path,
        }
    }

    /// Returns a cheap cloned handle to the current immutable [`ThemeSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> Arc<ThemeSnapshot> {
        let guard = self
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(&guard)
    }

    /// Returns the current monotonic theme revision counter.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.snapshot().revision
    }

    /// Reloads the configured system and user TOML paths, atomically swaps the active snapshot,
    /// and bumps [`ThemeSnapshot::revision`].
    #[must_use]
    pub fn reload(&self) -> Arc<ThemeSnapshot> {
        let loaded = load_merged_from_paths(self.system_path.as_deref(), self.user_path.as_deref());
        let mut guard = self
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next = Arc::new(ThemeSnapshot {
            tokens: loaded.tokens,
            revision: guard.revision.saturating_add(1),
            active_preset: loaded.active_preset,
        });
        *guard = Arc::clone(&next);
        next
    }

    /// Applies an in-memory [`ThemeOverride`] onto the current snapshot, atomically swapping and
    /// bumping [`ThemeSnapshot::revision`].
    #[must_use]
    pub fn apply_override(&self, ov: &ThemeOverride) -> Arc<ThemeSnapshot> {
        let mut guard = self
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut tokens = guard.tokens.clone();
        let active_preset = ov
            .apply_to(&mut tokens)
            .unwrap_or_else(|| guard.active_preset.clone());
        let next = Arc::new(ThemeSnapshot {
            tokens,
            revision: guard.revision.saturating_add(1),
            active_preset,
        });
        *guard = Arc::clone(&next);
        next
    }

    /// Replaces the stored tokens directly, atomically swapping and bumping
    /// [`ThemeSnapshot::revision`].
    #[must_use]
    pub fn replace(&self, tokens: SemanticTokens) -> Arc<ThemeSnapshot> {
        let normalized = tokens.normalized();
        let active_preset = preset_by_name(&normalized.name)
            .map_or_else(|| DEFAULT_PRESET_NAME.to_owned(), |preset| preset.name);
        let mut guard = self
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next = Arc::new(ThemeSnapshot {
            tokens: normalized,
            revision: guard.revision.saturating_add(1),
            active_preset,
        });
        *guard = Arc::clone(&next);
        next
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
