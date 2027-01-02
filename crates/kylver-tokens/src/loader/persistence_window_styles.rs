// SPDX-License-Identifier: MIT

use toml::{Table, Value};

use crate::color::Rgba;
use crate::tokens::SemanticTokens;
use crate::window_styles::{
    BorderStyleOverride, GlowLayerOverride, GlowStyleOverride, ShadowLayerOverride,
    ShadowStyleOverride, StyleColorRef, WindowStateStyleOverride, WindowStylesOverride,
};

use super::schema::{
    AnsiOverride, BorderOverride, MotionOverride, SpaceOverride, SurfaceEffectsOverride,
    SurfaceOverride, TextOverride, ThemeOverride, TransparencyOverride, TypeOverride,
};

pub(super) fn merge_window_styles(table: &mut Table, patch: &WindowStylesOverride) {
    let normalized = patch.clone().normalized();
    if normalized.is_empty() {
        return;
    }
    let root = ensure_subtable(table, "window_styles");
    merge_state_entry(root, "at_rest", normalized.at_rest.as_ref());
    merge_state_entry(root, "focused", normalized.focused.as_ref());
    merge_state_entry(root, "dragging", normalized.dragging.as_ref());
    merge_state_entry(root, "moving", normalized.moving.as_ref());
    if root.is_empty() {
        table.remove("window_styles");
    }
}

pub(super) fn replace_window_styles_in_table(table: &mut Table, styles: &WindowStylesOverride) {
    let normalized = styles.clone().normalized();
    if normalized.is_empty() {
        table.remove("window_styles");
        return;
    }
    if let Ok(Value::Table(serialized)) = Value::try_from(&normalized) {
        if serialized.is_empty() {
            table.remove("window_styles");
        } else {
            table.insert("window_styles".to_owned(), Value::Table(serialized));
        }
    }
}

pub(super) fn write_bar_background_color(table: &mut Table, color: Option<&StyleColorRef>) {
    match color.cloned().map(StyleColorRef::normalized) {
        Some(normalized) if normalized.token_name().is_none_or(|t| !t.is_empty()) => {
            if let Ok(value) = Value::try_from(&normalized) {
                table.insert("bar_background_color".to_owned(), value);
            }
        }
        _ => {
            table.remove("bar_background_color");
        }
    }
}

pub(super) fn write_window_styles_defaults(
    table: &mut Table,
    defaults: &crate::window_styles::WindowStyleDefaults,
) {
    if let Ok(Value::Table(serialized)) = Value::try_from(defaults) {
        table.insert(
            "window_styles_defaults".to_owned(),
            Value::Table(serialized),
        );
    }
}

fn ensure_subtable<'a>(table: &'a mut Table, key: &str) -> &'a mut Table {
    if !table.get(key).is_some_and(Value::is_table) {
        table.insert(key.to_owned(), Value::Table(Table::new()));
    }
    table
        .get_mut(key)
        .and_then(Value::as_table_mut)
        .expect("inserted subtable")
}

fn merge_state_entry(root: &mut Table, key: &str, state: Option<&WindowStateStyleOverride>) {
    let Some(state) = state else {
        return;
    };
    if state.is_empty() {
        return;
    }
    let sub = ensure_subtable(root, key);
    if let Some(use_at_rest) = state.use_at_rest {
        sub.insert("use_at_rest".to_owned(), Value::Boolean(use_at_rest));
    }
    if let Some(ref border) = state.border {
        merge_border(sub, border);
    }
    if let Some(ref glow) = state.glow {
        merge_glow(sub, glow);
    }
    if let Some(ref shadow) = state.shadow {
        merge_shadow(sub, shadow);
    }
}

fn merge_border(state_table: &mut Table, border: &BorderStyleOverride) {
    if border.is_empty() {
        return;
    }
    let sub = ensure_subtable(state_table, "border");
    if let Some(v) = border.enabled {
        sub.insert("enabled".to_owned(), Value::Boolean(v));
    }
    if let Some(ref color) = border.color {
        sub.insert("color".to_owned(), color_ref_to_toml(color));
    }
    insert_f32(sub, "thickness", border.thickness);
    insert_f32(sub, "opacity", border.opacity);
    if let Some(placement) = border.placement {
        sub.insert(
            "placement".to_owned(),
            Value::String(placement.as_str().to_owned()),
        );
    }
    if let Some(edges) = border.edges {
        sub.insert("edges".to_owned(), Value::String(edges.as_str().to_owned()));
    }
    if let Some(effect) = border.effect {
        sub.insert(
            "effect".to_owned(),
            Value::String(effect.as_str().to_owned()),
        );
    }
}

fn merge_glow(state_table: &mut Table, glow: &GlowStyleOverride) {
    if glow.is_empty() {
        return;
    }
    let sub = ensure_subtable(state_table, "glow");
    if let Some(v) = glow.enabled {
        sub.insert("enabled".to_owned(), Value::Boolean(v));
    }
    if let Some(ref outer) = glow.outer {
        merge_glow_layer(ensure_subtable(sub, "outer"), outer);
    }
    if let Some(ref inner) = glow.inner {
        merge_glow_layer(ensure_subtable(sub, "inner"), inner);
    }
    if !glow.layers.is_empty()
        && let Ok(val) = Value::try_from(&glow.layers)
    {
        sub.insert("layers".to_owned(), val);
    }
}

fn merge_glow_layer(table: &mut Table, layer: &GlowLayerOverride) {
    if let Some(ref color) = layer.color {
        table.insert("color".to_owned(), color_ref_to_toml(color));
    }
    if let Some(placement) = layer.placement {
        table.insert(
            "placement".to_owned(),
            Value::String(placement.as_str().to_owned()),
        );
    }
    insert_f32(table, "opacity", layer.opacity);
    insert_f32(table, "blur", layer.blur);
    insert_f32(table, "spread", layer.spread);
}

fn merge_shadow(state_table: &mut Table, shadow: &ShadowStyleOverride) {
    if shadow.is_empty() {
        return;
    }
    let sub = ensure_subtable(state_table, "shadow");
    if let Some(v) = shadow.enabled {
        sub.insert("enabled".to_owned(), Value::Boolean(v));
    }
    merge_shadow_layer(sub, &shadow.primary);
    if !shadow.layers.is_empty()
        && let Ok(val) = Value::try_from(&shadow.layers)
    {
        sub.insert("layers".to_owned(), val);
    }
}

fn merge_shadow_layer(table: &mut Table, layer: &ShadowLayerOverride) {
    if let Some(ref color) = layer.color {
        table.insert("color".to_owned(), color_ref_to_toml(color));
    }
    insert_f32(table, "opacity", layer.opacity);
    insert_f32(table, "blur", layer.blur);
    insert_f32(table, "spread", layer.spread);
    insert_f32(table, "offset_x", layer.offset_x);
    insert_f32(table, "offset_y", layer.offset_y);
}

fn color_ref_to_toml(color: &StyleColorRef) -> Value {
    match color {
        StyleColorRef::Hex(rgba) => Value::String(rgba.to_hex_rgb().to_ascii_uppercase()),
        StyleColorRef::Token(name) => {
            let mut tbl = Table::new();
            tbl.insert("token".to_owned(), Value::String(name.clone()));
            Value::Table(tbl)
        }
    }
}

fn insert_f32(table: &mut Table, key: &str, value: Option<f32>) {
    if let Some(v) = value
        && v.is_finite()
    {
        let normalized = if v == 0.0 { 0.0 } else { v };
        let f64_val = normalized
            .to_string()
            .parse::<f64>()
            .unwrap_or_else(|_| f64::from(normalized));
        table.insert(key.to_owned(), Value::Float(f64_val));
    }
}

#[must_use]
pub fn tokens_to_full_override(tokens: &SemanticTokens) -> ThemeOverride {
    let t = tokens.clone().normalized();
    ThemeOverride {
        preset: None,
        name: Some(t.name.clone()),
        is_light: Some(t.is_light),
        base_radius: Some(t.base_radius),
        roundness: Some(t.roundness),
        decoration: Some(t.decoration.clone()),
        wallpaper: t.wallpaper.clone(),
        wallpaper_fit: Some(t.wallpaper_fit),
        surface: Some(surface_to_override(&t.surface)),
        border: Some(border_to_override(&t.border)),
        text: Some(text_to_override(&t.text)),
        space: Some(space_to_override(&t.space)),
        typography: Some(type_to_override(&t.typography)),
        motion: Some(motion_to_override(&t.motion)),
        transparency: Some(transparency_to_override(&t.transparency)),
        effects: Some(effects_to_override(&t.effects)),
        window_styles: (!t.window_styles.overrides.is_empty())
            .then(|| t.window_styles.overrides.clone()),
        window_styles_defaults: Some(t.window_styles.defaults.clone()),
        bar_background_color: t.bar_background_color.clone(),
        origin_stock: t.origin_stock.clone(),
        cloned_from: t.cloned_from.clone(),
        ansi: t.ansi.map(ansi_to_override),
        external: t.external,
    }
}

fn surface_to_override(s: &crate::tokens::SurfaceTokens) -> SurfaceOverride {
    SurfaceOverride {
        base: Some(s.base),
        raised: Some(s.raised),
        bar: Some(s.bar),
        elevated: Some(s.elevated),
        overlay: Some(s.overlay),
        accent: Some(s.accent),
        scrim: Some(s.scrim),
    }
}

fn border_to_override(b: &crate::tokens::BorderTokens) -> BorderOverride {
    BorderOverride {
        subtle: Some(b.subtle),
        base: Some(b.base),
        accent: Some(b.accent),
        danger: Some(b.danger),
    }
}

fn text_to_override(t: &crate::tokens::TextTokens) -> TextOverride {
    TextOverride {
        strong: Some(t.strong),
        base: Some(t.base),
        muted: Some(t.muted),
        accent: Some(t.accent),
        danger: Some(t.danger),
        warning: Some(t.warning),
        success: Some(t.success),
    }
}

fn space_to_override(s: &crate::tokens::SpaceTokens) -> SpaceOverride {
    SpaceOverride {
        xs: Some(s.xs),
        sm: Some(s.sm),
        md: Some(s.md),
        lg: Some(s.lg),
        xl: Some(s.xl),
        bar_height: Some(s.bar_height),
        inner_gap: Some(s.inner_gap),
        outer_gap: Some(s.outer_gap),
    }
}

fn type_to_override(t: &crate::tokens::TypeTokens) -> TypeOverride {
    TypeOverride {
        sans: Some(t.sans.clone()),
        mono: Some(t.mono.clone()),
        base_size: Some(t.base_size),
    }
}

fn motion_to_override(m: &crate::tokens::MotionTokens) -> MotionOverride {
    MotionOverride {
        spring_stiffness: Some(m.spring_stiffness),
        spring_damping: Some(m.spring_damping),
        animations_enabled: Some(m.animations_enabled),
        workspace_slide_gap: Some(m.workspace_slide_gap),
    }
}

fn transparency_to_override(t: &crate::tokens::TransparencyTokens) -> TransparencyOverride {
    TransparencyOverride {
        enabled: t.enabled,
        surface_opacity: Some(t.surface_opacity),
        raised_opacity: Some(t.raised_opacity),
        frosted_glass: Some(t.frosted_glass),
        backdrop_blur: Some(t.backdrop_blur),
        unfocused_multiplier: Some(t.unfocused_multiplier),
    }
}

fn effects_to_override(e: &crate::tokens::SurfaceEffectsTokens) -> SurfaceEffectsOverride {
    SurfaceEffectsOverride {
        shadow_blur: Some(e.shadow_blur),
        shadow_spread: Some(e.shadow_spread),
        shadow_offset_y: Some(e.shadow_offset_y),
        glow_blur: Some(e.glow_blur),
        glow_spread: Some(e.glow_spread),
        glow_enabled: e.glow_enabled,
        bar_glow: Some(e.bar_glow),
        shadow_enabled: e.shadow_enabled,
        bar_shadow: Some(e.bar_shadow),
        panel_border: Some(e.panel_border),
        bar_border: Some(e.bar_border),
        bar_decoration_effects: Some(e.bar_decoration_effects),
        shell_inherit_decorations: Some(e.shell_inherit_decorations),
        dock_use_at_rest: Some(e.dock_use_at_rest),
    }
}

fn ansi_to_override(ansi: crate::ansi::AnsiPalette) -> AnsiOverride {
    fn opt(c: Rgba) -> Option<Rgba> {
        Some(c)
    }
    AnsiOverride {
        black: opt(ansi.black),
        red: opt(ansi.red),
        green: opt(ansi.green),
        yellow: opt(ansi.yellow),
        blue: opt(ansi.blue),
        magenta: opt(ansi.magenta),
        cyan: opt(ansi.cyan),
        white: opt(ansi.white),
        bright_black: opt(ansi.bright_black),
        bright_red: opt(ansi.bright_red),
        bright_green: opt(ansi.bright_green),
        bright_yellow: opt(ansi.bright_yellow),
        bright_blue: opt(ansi.bright_blue),
        bright_magenta: opt(ansi.bright_magenta),
        bright_cyan: opt(ansi.bright_cyan),
        bright_white: opt(ansi.bright_white),
    }
}
