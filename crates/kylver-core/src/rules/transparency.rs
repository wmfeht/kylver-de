// SPDX-License-Identifier: MIT

use kylver_tokens::rules::{TransparencyMode, TransparencyRuleSection};

pub const MAX_TRANSPARENCY_BLUR_PX: u32 = 64;

pub const OPACITY_SYNC_PLUGIN_SPECS: &[(&str, &str, bool)] = &[
    ("kylver.foot", "sync_opacity", true),
    ("kylver.ghostty", "sync_opacity", true),
    ("kylver.kitty", "sync_opacity", true),
    ("kylver.alacritty", "sync_opacity", true),
    ("kylver.strata", "sync_transparency", false),
];

#[must_use]
pub fn sync_plugin_for_app_id(app_id: &str) -> Option<&'static str> {
    match app_id.trim().to_ascii_lowercase().as_str() {
        "foot" | "footclient" | "org.codeberg.dnkl.foot" => Some("kylver.foot"),
        "ghostty" | "com.mitchellh.ghostty" => Some("kylver.ghostty"),
        "kitty" => Some("kylver.kitty"),
        "alacritty" | "org.alacritty" => Some("kylver.alacritty"),
        "strata" | "com.kylver.strata" | "io.kylver.strata" | "org.kylver.strata" => {
            Some("kylver.strata")
        }
        _ => None,
    }
}

#[must_use]
pub fn opacity_sync_setting_for_plugin(plugin_id: &str) -> Option<(&'static str, bool)> {
    OPACITY_SYNC_PLUGIN_SPECS
        .iter()
        .find(|&&(id, _, _)| id == plugin_id)
        .map(|&(_, key, default)| (key, default))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NativeTransparencySource {
    #[default]
    None,
    RuneSurface,
    SyncPlugin(&'static str),
    RuleNative,
}

#[derive(Debug, Clone, Copy)]
pub struct TransparencyContext<'a> {
    pub is_focused: bool,
    pub is_fullscreen: bool,
    pub is_rune_surface: bool,
    pub active_sync_plugins: &'a [String],
    pub theme_surface_opacity: f32,
    pub theme_unfocused_multiplier: f32,
    pub theme_backdrop_blur_px: u32,
}

impl<'a> TransparencyContext<'a> {
    #[must_use]
    pub fn is_sync_plugin_active(&self, plugin_id: &str) -> bool {
        self.active_sync_plugins.iter().any(|id| id == plugin_id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EffectiveWindowTransparency {
    pub ruled: bool,
    pub opacity_multiplier: f32,
    pub blur_enabled: bool,
    pub blur_px: u32,
    pub native_source: NativeTransparencySource,
    pub fullscreen_exempted: bool,
}

impl EffectiveWindowTransparency {
    pub const OPAQUE: Self = Self {
        ruled: false,
        opacity_multiplier: 1.0,
        blur_enabled: false,
        blur_px: 0,
        native_source: NativeTransparencySource::None,
        fullscreen_exempted: false,
    };

    #[must_use]
    pub fn combined_opacity(self, pose_opacity: f32) -> f32 {
        let base = if pose_opacity.is_finite() {
            pose_opacity.clamp(0.0, 1.0)
        } else {
            0.0
        };
        (base * self.opacity_multiplier).clamp(0.0, 1.0)
    }

    #[must_use]
    pub const fn forces_compositing(self) -> bool {
        self.opacity_multiplier < 0.999 || (self.blur_enabled && self.blur_px > 0)
    }

    #[must_use]
    pub const fn overrides_client_alpha_modifier(self) -> bool {
        self.ruled
            && !self.fullscreen_exempted
            && matches!(self.native_source, NativeTransparencySource::None)
    }
}

impl Default for EffectiveWindowTransparency {
    fn default() -> Self {
        Self::OPAQUE
    }
}

fn sanitize_unit(value: Option<f32>, fallback: f32) -> f32 {
    let fb = if fallback.is_finite() {
        fallback.clamp(0.0, 1.0)
    } else {
        1.0
    };
    value
        .filter(|v| v.is_finite())
        .map_or(fb, |v| v.clamp(0.0, 1.0))
}

fn sanitize_multiplier(value: Option<f32>, fallback: f32) -> f32 {
    let fb = if fallback.is_finite() {
        fallback.clamp(0.0, 2.0)
    } else {
        1.0
    };
    value
        .filter(|v| v.is_finite())
        .map_or(fb, |v| v.clamp(0.0, 2.0))
}

fn detect_native_source(
    section: &TransparencyRuleSection,
    app_id: &str,
    ctx: &TransparencyContext<'_>,
) -> NativeTransparencySource {
    if ctx.is_rune_surface {
        return NativeTransparencySource::RuneSurface;
    }
    if let Some(plugin_id) = sync_plugin_for_app_id(app_id)
        && ctx.is_sync_plugin_active(plugin_id)
    {
        return NativeTransparencySource::SyncPlugin(plugin_id);
    }
    if section.mode == Some(TransparencyMode::Native) {
        return NativeTransparencySource::RuleNative;
    }
    NativeTransparencySource::None
}

#[must_use]
pub fn resolve_effective_transparency(
    rule: Option<&TransparencyRuleSection>,
    app_id: &str,
    ctx: &TransparencyContext<'_>,
) -> EffectiveWindowTransparency {
    let Some(section) = rule else {
        return EffectiveWindowTransparency::OPAQUE;
    };
    if ctx.is_fullscreen && section.fullscreen_exempt {
        return EffectiveWindowTransparency {
            ruled: true,
            fullscreen_exempted: true,
            ..EffectiveWindowTransparency::OPAQUE
        };
    }

    let native_source = if section.mode == Some(TransparencyMode::Compositor) {
        NativeTransparencySource::None
    } else {
        detect_native_source(section, app_id, ctx)
    };
    let skip_compositor_opacity = match section.mode {
        Some(TransparencyMode::Native) => true,
        Some(TransparencyMode::Compositor) => false,
        None => native_source != NativeTransparencySource::None,
    };

    let opacity_multiplier = if skip_compositor_opacity {
        1.0
    } else {
        let base = sanitize_unit(section.opacity, ctx.theme_surface_opacity);
        let focus_mult = if ctx.is_focused {
            1.0
        } else {
            sanitize_multiplier(section.unfocused_multiplier, ctx.theme_unfocused_multiplier)
        };
        (base * focus_mult).clamp(0.0, 1.0)
    };

    let blur_px = if section.blur == Some(true) {
        ctx.theme_backdrop_blur_px.min(MAX_TRANSPARENCY_BLUR_PX)
    } else {
        0
    };

    EffectiveWindowTransparency {
        ruled: true,
        opacity_multiplier,
        blur_enabled: blur_px > 0,
        blur_px,
        native_source,
        fullscreen_exempted: false,
    }
}
