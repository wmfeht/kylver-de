// SPDX-License-Identifier: MIT

use super::*;
use crate::{
    AnsiPalette, BorderTokens, MotionTokens, SpaceTokens, SurfaceEffectsTokens, SurfaceTokens,
    TextTokens, TransparencyTokens, TypeTokens,
};

fn replace_if_set<T>(field: &mut T, value: Option<T>) {
    if let Some(value) = value {
        *field = value;
    }
}

impl ThemeOverride {
    pub(super) fn apply_fields(&self, tokens: &mut SemanticTokens) {
        self.apply_style(tokens);
        self.apply_wallpaper(tokens);
        self.apply_colors(tokens);
        self.apply_layout_and_effects(tokens);
        self.apply_window_styles_and_origin(tokens);
        if let Some(ansi) = &self.ansi
            && ansi.has_any()
        {
            let mut palette = tokens.resolved_ansi();
            ansi.apply(&mut palette);
            tokens.ansi = Some(palette);
        }
        self.apply_external(tokens);
        *tokens = tokens.clone().normalized();
    }

    fn apply_style(&self, tokens: &mut SemanticTokens) {
        set_nonempty(&mut tokens.name, self.name.as_deref());
        replace_if_set(&mut tokens.is_light, self.is_light);
        replace_if_set(&mut tokens.base_radius, self.base_radius);
        replace_if_set(&mut tokens.roundness, self.roundness.map(clamp_roundness));
        set_nonempty(&mut tokens.decoration, self.decoration.as_deref());
    }

    fn apply_wallpaper(&self, tokens: &mut SemanticTokens) {
        if let Some(wallpaper) = self.wallpaper.as_deref() {
            let trimmed = wallpaper.trim();
            tokens.wallpaper = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }
        if let Some(fit) = self.wallpaper_fit {
            tokens.wallpaper_fit = fit;
        }
    }

    fn apply_colors(&self, tokens: &mut SemanticTokens) {
        if let Some(patch) = &self.surface {
            patch.apply(&mut tokens.surface);
        }
        if let Some(patch) = &self.border {
            patch.apply(&mut tokens.border);
        }
        if let Some(patch) = &self.text {
            patch.apply(&mut tokens.text);
        }
    }

    fn apply_layout_and_effects(&self, tokens: &mut SemanticTokens) {
        if let Some(patch) = &self.space {
            patch.apply(&mut tokens.space);
        }
        if let Some(patch) = &self.typography {
            patch.apply(&mut tokens.typography);
        }
        if let Some(patch) = &self.motion {
            patch.apply(&mut tokens.motion);
        }
        if let Some(patch) = &self.transparency {
            patch.apply(&mut tokens.transparency);
        }
        if let Some(patch) = &self.effects {
            patch.apply(&mut tokens.effects);
        }
    }

    fn apply_window_styles_and_origin(&self, tokens: &mut SemanticTokens) {
        if let Some(defaults) = &self.window_styles_defaults {
            tokens.window_styles.defaults = defaults.clone().normalized();
        }
        if let Some(patch) = &self.window_styles {
            tokens.window_styles.overrides.merge_from(patch);
        }
        if let Some(bar_bg) = &self.bar_background_color {
            tokens.bar_background_color = Some(bar_bg.clone().normalized());
        }
        set_optional_nonempty(&mut tokens.origin_stock, self.origin_stock.as_deref());
        set_optional_nonempty(&mut tokens.cloned_from, self.cloned_from.as_deref());
    }

    fn apply_external(&self, tokens: &mut SemanticTokens) {
        for (target, hints) in &self.external {
            let target_key = target.trim();
            if target_key.is_empty() {
                continue;
            }
            let entry = tokens.external.entry(target_key.to_owned()).or_default();
            merge_hints(entry, hints);
            if entry.is_empty() {
                tokens.external.remove(target_key);
            }
        }
    }
}

fn set_nonempty(field: &mut String, value: Option<&str>) {
    if let Some(trimmed) = value.map(str::trim).filter(|v| !v.is_empty()) {
        *field = trimmed.to_owned();
    }
}

fn set_optional_nonempty(field: &mut Option<String>, value: Option<&str>) {
    if let Some(raw) = value {
        let trimmed = raw.trim();
        *field = (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
}

fn merge_hints(entry: &mut BTreeMap<String, String>, hints: &BTreeMap<String, String>) {
    for (k, v) in hints {
        let key = k.trim();
        if key.is_empty() {
            continue;
        }
        let val = v.trim();
        if val.is_empty() {
            entry.remove(key);
        } else {
            entry.insert(key.to_owned(), val.to_owned());
        }
    }
}

impl SurfaceOverride {
    fn apply(&self, target: &mut SurfaceTokens) {
        replace_if_set(&mut target.base, self.base);
        replace_if_set(&mut target.raised, self.raised);
        replace_if_set(&mut target.bar, self.bar);
        replace_if_set(&mut target.elevated, self.elevated);
        replace_if_set(&mut target.overlay, self.overlay);
        replace_if_set(&mut target.accent, self.accent);
        replace_if_set(&mut target.scrim, self.scrim);
    }
}

impl BorderOverride {
    fn apply(&self, target: &mut BorderTokens) {
        replace_if_set(&mut target.subtle, self.subtle);
        replace_if_set(&mut target.base, self.base);
        replace_if_set(&mut target.accent, self.accent);
        replace_if_set(&mut target.danger, self.danger);
    }
}

impl TextOverride {
    fn apply(&self, target: &mut TextTokens) {
        replace_if_set(&mut target.strong, self.strong);
        replace_if_set(&mut target.base, self.base);
        replace_if_set(&mut target.muted, self.muted);
        replace_if_set(&mut target.accent, self.accent);
        replace_if_set(&mut target.danger, self.danger);
        replace_if_set(&mut target.warning, self.warning);
        replace_if_set(&mut target.success, self.success);
    }
}

impl SpaceOverride {
    fn apply(&self, target: &mut SpaceTokens) {
        replace_if_set(&mut target.xs, self.xs);
        replace_if_set(&mut target.sm, self.sm);
        replace_if_set(&mut target.md, self.md);
        replace_if_set(&mut target.lg, self.lg);
        replace_if_set(&mut target.xl, self.xl);
        replace_if_set(&mut target.bar_height, self.bar_height);
        replace_if_set(&mut target.inner_gap, self.inner_gap);
        replace_if_set(&mut target.outer_gap, self.outer_gap);
    }
}

impl TypeOverride {
    fn apply(&self, target: &mut TypeTokens) {
        replace_if_set(&mut target.sans, self.sans.clone());
        replace_if_set(&mut target.mono, self.mono.clone());
        replace_if_set(&mut target.base_size, self.base_size);
    }
}

impl MotionOverride {
    fn apply(&self, target: &mut MotionTokens) {
        replace_if_set(&mut target.spring_stiffness, self.spring_stiffness);
        replace_if_set(&mut target.spring_damping, self.spring_damping);
        replace_if_set(&mut target.animations_enabled, self.animations_enabled);
        replace_if_set(&mut target.workspace_slide_gap, self.workspace_slide_gap);
    }
}

impl TransparencyOverride {
    fn apply(&self, target: &mut TransparencyTokens) {
        replace_if_set(&mut target.enabled, self.enabled.map(Some));
        replace_if_set(&mut target.surface_opacity, self.surface_opacity);
        replace_if_set(&mut target.raised_opacity, self.raised_opacity);
        replace_if_set(&mut target.frosted_glass, self.frosted_glass);
        replace_if_set(&mut target.backdrop_blur, self.backdrop_blur);
        replace_if_set(&mut target.unfocused_multiplier, self.unfocused_multiplier);
    }
}

impl SurfaceEffectsOverride {
    fn apply(&self, target: &mut SurfaceEffectsTokens) {
        replace_if_set(&mut target.shadow_blur, self.shadow_blur);
        replace_if_set(&mut target.shadow_spread, self.shadow_spread);
        replace_if_set(&mut target.shadow_offset_y, self.shadow_offset_y);
        replace_if_set(&mut target.glow_blur, self.glow_blur);
        replace_if_set(&mut target.glow_spread, self.glow_spread);
        replace_if_set(&mut target.glow_enabled, self.glow_enabled.map(Some));
        replace_if_set(&mut target.bar_glow, self.bar_glow);
        replace_if_set(&mut target.shadow_enabled, self.shadow_enabled.map(Some));
        replace_if_set(&mut target.bar_shadow, self.bar_shadow);
        replace_if_set(&mut target.panel_border, self.panel_border);
        replace_if_set(&mut target.bar_border, self.bar_border);
        replace_if_set(
            &mut target.bar_decoration_effects,
            self.bar_decoration_effects,
        );
        replace_if_set(
            &mut target.shell_inherit_decorations,
            self.shell_inherit_decorations,
        );
        replace_if_set(&mut target.dock_use_at_rest, self.dock_use_at_rest);
    }
}

impl AnsiOverride {
    fn apply(&self, target: &mut AnsiPalette) {
        replace_if_set(&mut target.black, self.black);
        replace_if_set(&mut target.red, self.red);
        replace_if_set(&mut target.green, self.green);
        replace_if_set(&mut target.yellow, self.yellow);
        replace_if_set(&mut target.blue, self.blue);
        replace_if_set(&mut target.magenta, self.magenta);
        replace_if_set(&mut target.cyan, self.cyan);
        replace_if_set(&mut target.white, self.white);
        replace_if_set(&mut target.bright_black, self.bright_black);
        replace_if_set(&mut target.bright_red, self.bright_red);
        replace_if_set(&mut target.bright_green, self.bright_green);
        replace_if_set(&mut target.bright_yellow, self.bright_yellow);
        replace_if_set(&mut target.bright_blue, self.bright_blue);
        replace_if_set(&mut target.bright_magenta, self.bright_magenta);
        replace_if_set(&mut target.bright_cyan, self.bright_cyan);
        replace_if_set(&mut target.bright_white, self.bright_white);
    }
}
