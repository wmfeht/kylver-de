// SPDX-License-Identifier: MIT

mod color_ref;
mod overrides;
mod resolve;

#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};

pub use color_ref::{
    BAR_BG_COLOR_TOKENS, ResolvedStyleColor, StyleColorGroup, StyleColorRef, StyleColorTokenEntry,
    WINDOW_STYLE_COLOR_TOKENS, resolve_bar_background_color, resolve_style_color,
    resolve_token_color, token_display_label,
};
pub use overrides::{
    BorderStyleOverride, GlowLayerOverride, GlowStyleOverride, ShadowLayerOverride,
    ShadowStyleOverride, WindowStateStyleOverride, WindowStyleField, WindowStylesOverride,
};
pub use resolve::{
    ResolvedBorderStyle, ResolvedGlowLayer, ResolvedShadowLayer, ResolvedWindowStyle,
    resolve_window_style, resolve_window_style_with_defaults,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowStyleState {
    AtRest,
    Focused,
    Dragging,
    Moving,
}

impl WindowStyleState {
    pub const ALL: [Self; 4] = [Self::AtRest, Self::Focused, Self::Dragging, Self::Moving];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AtRest => "at_rest",
            Self::Focused => "focused",
            Self::Dragging => "dragging",
            Self::Moving => "moving",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::AtRest => "At rest",
            Self::Focused => "Focused",
            Self::Dragging => "Dragging",
            Self::Moving => "Moving",
        }
    }

    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::AtRest => "Unfocused windows that are staying in place.",
            Self::Focused => {
                "The active window, bar widgets and other shell surfaces use this style."
            }
            Self::Dragging => "The window you're dragging.",
            Self::Moving => "Other windows shifting to make room while you drag.",
        }
    }

    #[must_use]
    pub const fn linked_description(self) -> &'static str {
        match self {
            Self::Focused => {
                "The active window, bar widgets and other shell surfaces now use At rest."
            }
            _ => self.description(),
        }
    }

    #[must_use]
    pub const fn can_use_at_rest(self) -> bool {
        !matches!(self, Self::AtRest)
    }

    #[must_use]
    pub fn from_slug(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "at_rest" | "atrest" | "base" => Some(Self::AtRest),
            "focused" => Some(Self::Focused),
            "dragging" | "grabbed" => Some(Self::Dragging),
            "moving" => Some(Self::Moving),
            _ => None,
        }
    }

    #[must_use]
    pub const fn from_flags(dragging: bool, moving: bool, focused: bool) -> Self {
        if dragging {
            Self::Dragging
        } else if moving {
            Self::Moving
        } else if focused {
            Self::Focused
        } else {
            Self::AtRest
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BorderPlacement {
    #[default]
    Outside,
    Inside,
    Center,
}

impl BorderPlacement {
    pub const ALL: [Self; 3] = [Self::Outside, Self::Inside, Self::Center];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Outside => "outside",
            Self::Inside => "inside",
            Self::Center => "center",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Outside => "Outside",
            Self::Inside => "Inside",
            Self::Center => "Center",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GlowPlacement {
    #[default]
    Outer,
    Inner,
}

impl GlowPlacement {
    pub const ALL: [Self; 2] = [Self::Outer, Self::Inner];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Outer => "outer",
            Self::Inner => "inner",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Outer => "Outer",
            Self::Inner => "Inner",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BorderEdges {
    #[default]
    All,
    Top,
    Bottom,
    Left,
    Right,
}

impl BorderEdges {
    pub const ALL: [Self; 5] = [Self::All, Self::Top, Self::Bottom, Self::Left, Self::Right];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Top => "top",
            Self::Bottom => "bottom",
            Self::Left => "left",
            Self::Right => "right",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All edges",
            Self::Top => "Top only",
            Self::Bottom => "Bottom only",
            Self::Left => "Left only",
            Self::Right => "Right only",
        }
    }

    #[must_use]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Top => "Top",
            Self::Bottom => "Bottom",
            Self::Left => "Left",
            Self::Right => "Right",
        }
    }

    #[must_use]
    pub const fn widths(self, thickness: f32) -> [f32; 4] {
        match self {
            Self::All => [thickness; 4],
            Self::Top => [thickness, 0.0, 0.0, 0.0],
            Self::Right => [0.0, thickness, 0.0, 0.0],
            Self::Bottom => [0.0, 0.0, thickness, 0.0],
            Self::Left => [0.0, 0.0, 0.0, thickness],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BorderEffect {
    #[default]
    Solid,
    PlasmaLightning,
    Fire,
    LiquidMetal,
    BrushedMetal,
}

impl BorderEffect {
    pub const ALL: [Self; 5] = [
        Self::Solid,
        Self::PlasmaLightning,
        Self::Fire,
        Self::LiquidMetal,
        Self::BrushedMetal,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Solid => "solid",
            Self::PlasmaLightning => "plasma_lightning",
            Self::Fire => "fire",
            Self::LiquidMetal => "liquid_metal",
            Self::BrushedMetal => "brushed_metal",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Solid => "Solid",
            Self::PlasmaLightning => "Plasma lightning",
            Self::Fire => "Fire",
            Self::LiquidMetal => "Liquid metal",
            Self::BrushedMetal => "Brushed metal",
        }
    }

    #[must_use]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Solid => "Solid",
            Self::PlasmaLightning => "Plasma",
            Self::Fire => "Fire",
            Self::LiquidMetal => "Metal",
            Self::BrushedMetal => "Brushed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BorderStyleConfig {
    pub enabled: bool,
    pub color: StyleColorRef,
    pub thickness: f32,
    pub opacity: f32,
    pub placement: BorderPlacement,
    pub edges: BorderEdges,
    pub effect: BorderEffect,
}

impl Default for BorderStyleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            color: StyleColorRef::token("border.subtle"),
            thickness: 2.0,
            opacity: 1.0,
            placement: BorderPlacement::Outside,
            edges: BorderEdges::All,
            effect: BorderEffect::Solid,
        }
    }
}

impl BorderStyleConfig {
    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            enabled: self.enabled,
            color: self.color.normalized(),
            thickness: clamp_finite(self.thickness, 0.0, 16.0, 2.0),
            opacity: clamp_finite(self.opacity, 0.0, 1.0, 1.0),
            placement: self.placement,
            edges: self.edges,
            effect: self.effect,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GlowLayerConfig {
    pub color: StyleColorRef,
    pub placement: GlowPlacement,
    pub opacity: f32,
    pub blur: f32,
    pub spread: f32,
}

impl Default for GlowLayerConfig {
    fn default() -> Self {
        Self {
            color: StyleColorRef::token("surface.accent"),
            placement: GlowPlacement::Outer,
            opacity: 0.26,
            blur: 18.0,
            spread: 1.0,
        }
    }
}

impl GlowLayerConfig {
    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            color: self.color.normalized(),
            placement: self.placement,
            opacity: clamp_finite(self.opacity, 0.0, 1.0, 0.26),
            blur: clamp_finite(self.blur, 0.0, 64.0, 18.0),
            spread: clamp_finite(self.spread, -16.0, 32.0, 0.0),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GlowStyleConfig {
    pub enabled: bool,
    pub layers: Vec<GlowLayerConfig>,
}

impl GlowStyleConfig {
    #[must_use]
    pub fn normalized(self) -> Self {
        let layers = self
            .layers
            .into_iter()
            .map(GlowLayerConfig::normalized)
            .collect();
        Self {
            enabled: self.enabled,
            layers,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShadowLayerConfig {
    pub color: StyleColorRef,
    pub opacity: f32,
    pub blur: f32,
    pub spread: f32,
    pub offset_x: f32,
    pub offset_y: f32,
}

impl Default for ShadowLayerConfig {
    fn default() -> Self {
        Self {
            color: StyleColorRef::Hex(crate::color::Rgba::from_rgb8(0, 0, 0)),
            opacity: 0.38,
            blur: 20.0,
            spread: 0.0,
            offset_x: 0.0,
            offset_y: 8.0,
        }
    }
}

impl ShadowLayerConfig {
    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            color: self.color.normalized(),
            opacity: clamp_finite(self.opacity, 0.0, 1.0, 0.38),
            blur: clamp_finite(self.blur, 0.0, 96.0, 20.0),
            spread: clamp_finite(self.spread, -24.0, 32.0, 0.0),
            offset_x: clamp_finite(self.offset_x, -48.0, 48.0, 0.0),
            offset_y: clamp_finite(self.offset_y, -48.0, 48.0, 8.0),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShadowStyleConfig {
    pub enabled: bool,
    pub layers: Vec<ShadowLayerConfig>,
}

impl Default for ShadowStyleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            layers: vec![ShadowLayerConfig::default()],
        }
    }
}

impl ShadowStyleConfig {
    #[must_use]
    pub fn normalized(self) -> Self {
        let layers = self
            .layers
            .into_iter()
            .map(ShadowLayerConfig::normalized)
            .collect();
        Self {
            enabled: self.enabled,
            layers,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowStateStyleConfig {
    pub use_at_rest: bool,
    pub border: BorderStyleConfig,
    pub glow: GlowStyleConfig,
    pub shadow: ShadowStyleConfig,
}

impl Default for WindowStateStyleConfig {
    fn default() -> Self {
        Self::at_rest_default()
    }
}

fn state_style_preset(
    border_token: &str,
    thickness: f32,
    glow_layers: Vec<GlowLayerConfig>,
    shadow_layer: ShadowLayerConfig,
) -> WindowStateStyleConfig {
    WindowStateStyleConfig {
        use_at_rest: false,
        border: BorderStyleConfig {
            enabled: true,
            color: StyleColorRef::token(border_token),
            thickness,
            opacity: 1.0,
            placement: BorderPlacement::Outside,
            edges: BorderEdges::All,
            effect: BorderEffect::Solid,
        },
        glow: GlowStyleConfig {
            enabled: !glow_layers.is_empty(),
            layers: glow_layers,
        },
        shadow: ShadowStyleConfig {
            enabled: true,
            layers: vec![shadow_layer],
        },
    }
}

fn black_shadow(opacity: f32, blur: f32, spread: f32, offset_y: f32) -> ShadowLayerConfig {
    ShadowLayerConfig {
        color: StyleColorRef::Hex(crate::color::Rgba::from_rgb8(0, 0, 0)),
        opacity,
        blur,
        spread,
        offset_x: 0.0,
        offset_y,
    }
}

impl WindowStateStyleConfig {
    #[must_use]
    pub fn at_rest_default() -> Self {
        state_style_preset(
            "border.subtle",
            2.0,
            Vec::new(),
            black_shadow(0.38, 20.0, 0.0, 8.0),
        )
    }

    #[must_use]
    pub fn focused_default() -> Self {
        let glows = vec![
            GlowLayerConfig {
                color: StyleColorRef::token("surface.accent"),
                placement: GlowPlacement::Outer,
                opacity: 0.26,
                blur: 18.0,
                spread: 1.0,
            },
            GlowLayerConfig {
                color: StyleColorRef::token("border.accent"),
                placement: GlowPlacement::Inner,
                opacity: 0.14,
                blur: 4.0,
                spread: 0.0,
            },
        ];
        state_style_preset(
            "border.accent",
            2.0,
            glows,
            black_shadow(0.38, 20.0, 0.0, 8.0),
        )
    }

    #[must_use]
    pub fn dragging_default() -> Self {
        let glows = vec![GlowLayerConfig {
            color: StyleColorRef::token("text.warning"),
            placement: GlowPlacement::Outer,
            opacity: 0.32,
            blur: 22.0,
            spread: 2.0,
        }];
        state_style_preset(
            "text.warning",
            3.0,
            glows,
            black_shadow(0.55, 32.0, 2.0, 16.0),
        )
    }

    #[must_use]
    pub fn moving_default() -> Self {
        state_style_preset(
            "text.muted",
            1.0,
            Vec::new(),
            black_shadow(0.24, 10.0, 0.0, 4.0),
        )
    }

    #[must_use]
    pub fn normalized(self, state: WindowStyleState) -> Self {
        Self {
            use_at_rest: state.can_use_at_rest() && self.use_at_rest,
            border: self.border.normalized(),
            glow: self.glow.normalized(),
            shadow: self.shadow.normalized(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowStyleDefaults {
    pub at_rest: WindowStateStyleConfig,
    pub focused: WindowStateStyleConfig,
    pub dragging: WindowStateStyleConfig,
    pub moving: WindowStateStyleConfig,
}

impl Default for WindowStyleDefaults {
    fn default() -> Self {
        Self {
            at_rest: WindowStateStyleConfig::at_rest_default(),
            focused: WindowStateStyleConfig::focused_default(),
            dragging: WindowStateStyleConfig::dragging_default(),
            moving: WindowStateStyleConfig::moving_default(),
        }
    }
}

impl WindowStyleDefaults {
    #[must_use]
    pub fn for_state(&self, state: WindowStyleState) -> &WindowStateStyleConfig {
        match state {
            WindowStyleState::AtRest => &self.at_rest,
            WindowStyleState::Focused => &self.focused,
            WindowStyleState::Dragging => &self.dragging,
            WindowStyleState::Moving => &self.moving,
        }
    }

    #[must_use]
    pub fn for_state_mut(&mut self, state: WindowStyleState) -> &mut WindowStateStyleConfig {
        match state {
            WindowStyleState::AtRest => &mut self.at_rest,
            WindowStyleState::Focused => &mut self.focused,
            WindowStyleState::Dragging => &mut self.dragging,
            WindowStyleState::Moving => &mut self.moving,
        }
    }

    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            at_rest: self.at_rest.normalized(WindowStyleState::AtRest),
            focused: self.focused.normalized(WindowStyleState::Focused),
            dragging: self.dragging.normalized(WindowStyleState::Dragging),
            moving: self.moving.normalized(WindowStyleState::Moving),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowStylesTokens {
    pub defaults: WindowStyleDefaults,
    pub overrides: WindowStylesOverride,
}

impl WindowStylesTokens {
    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            defaults: self.defaults.normalized(),
            overrides: self.overrides.normalized(),
        }
    }

    #[must_use]
    pub fn is_using_at_rest(&self, state: WindowStyleState) -> bool {
        if !state.can_use_at_rest() {
            return false;
        }
        self.overrides
            .for_state(state)
            .and_then(|ov| ov.use_at_rest)
            .unwrap_or(self.defaults.for_state(state).use_at_rest)
    }

    #[must_use]
    pub fn has_state_overrides(&self, state: WindowStyleState) -> bool {
        let base = self.defaults.for_state(state);
        self.overrides
            .for_state(state)
            .is_some_and(|ov| ov.has_effective_changes(state, base))
    }

    #[must_use]
    pub fn overridden_fields(&self, state: WindowStyleState) -> Vec<WindowStyleField> {
        let base = self.defaults.for_state(state);
        self.overrides
            .for_state(state)
            .map(|ov| ov.overridden_fields(state, base))
            .unwrap_or_default()
    }
}

pub(crate) fn clamp_finite(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}
