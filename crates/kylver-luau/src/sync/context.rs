// SPDX-License-Identifier: MIT

use crate::{ext_api::to_lua_value, sync_plan::SyncContextInput};
use kylver_tokens::{AnsiPalette, BorderTokens, Rgba, SurfaceTokens, TextTokens};
use mlua::{Lua, Table, Value};
use std::collections::BTreeMap;
const MAX_FREEZE_DEPTH: usize = 32;

pub(super) fn build_sync_context_table(
    lua: &Lua,
    ctx: &SyncContextInput,
    resolved_settings: &serde_json::Map<String, serde_json::Value>,
    templates: &BTreeMap<String, String>,
) -> mlua::Result<Table> {
    let root = lua.create_table()?;

    root.set("theme", build_theme_table(lua, ctx)?)?;

    // ctx.wallpaper
    let wallpaper_tbl = lua.create_table()?;
    if let Some(path) = &ctx.wallpaper.path {
        wallpaper_tbl.set("path", path.as_str())?;
    }
    wallpaper_tbl.set("fit", ctx.wallpaper.fit.as_str())?;
    root.set("wallpaper", wallpaper_tbl)?;

    // ctx.input
    let input_tbl = lua.create_table()?;
    input_tbl.set("cursor_theme", ctx.input.cursor_theme.as_str())?;
    input_tbl.set("cursor_size", i64::from(ctx.input.cursor_size))?;
    input_tbl.set("repeat_delay_ms", i64::from(ctx.input.repeat_delay_ms))?;
    input_tbl.set("repeat_rate", i64::from(ctx.input.repeat_rate))?;
    root.set("input", input_tbl)?;

    // ctx.appearance
    let appearance_tbl = lua.create_table()?;
    appearance_tbl.set("color_scheme", ctx.appearance.color_scheme.as_str())?;
    appearance_tbl.set("accent", ctx.appearance.accent.as_str())?;
    appearance_tbl.set("high_contrast", ctx.appearance.high_contrast)?;
    appearance_tbl.set("reduce_motion", ctx.appearance.reduce_motion)?;
    if let Some(icon_theme) = &ctx.appearance.icon_theme {
        appearance_tbl.set("icon_theme", icon_theme.as_str())?;
    }
    appearance_tbl.set("font_dpi", ctx.appearance.font_dpi)?;
    root.set("appearance", appearance_tbl)?;

    // ctx.paths
    let paths_tbl = lua.create_table()?;
    paths_tbl.set("home", ctx.paths.home.as_str())?;
    paths_tbl.set("config_home", ctx.paths.config_home.as_str())?;
    paths_tbl.set("data_home", ctx.paths.data_home.as_str())?;
    paths_tbl.set("cache_home", ctx.paths.cache_home.as_str())?;
    paths_tbl.set("state_home", ctx.paths.state_home.as_str())?;
    root.set("paths", paths_tbl)?;

    // ctx.files
    let files_tbl = lua.create_table()?;
    for (k, v) in &ctx.files {
        files_tbl.set(k.as_str(), v.as_str())?;
    }
    root.set("files", files_tbl)?;

    // ctx.settings
    let settings_val = to_lua_value(lua, resolved_settings)?;
    root.set("settings", settings_val)?;

    // ctx.templates
    let templates_tbl = lua.create_table()?;
    for (k, v) in templates {
        templates_tbl.set(k.as_str(), v.as_str())?;
    }
    root.set("templates", templates_tbl)?;

    freeze_table_recursive(&root, 0)?;
    Ok(root)
}

fn build_theme_table(lua: &Lua, ctx: &SyncContextInput) -> mlua::Result<Table> {
    let theme_tbl = lua.create_table()?;
    theme_tbl.set("name", ctx.theme.name.as_str())?;
    theme_tbl.set("slug", ctx.theme_slug.as_str())?;
    theme_tbl.set("is_light", ctx.theme.is_light)?;
    theme_tbl.set("tone", ctx.tone.as_str())?;
    theme_tbl.set("roundness", f64::from(ctx.theme.roundness))?;
    theme_tbl.set("base_radius", f64::from(ctx.theme.base_radius))?;
    theme_tbl.set("surface", build_surface_table(lua, &ctx.theme.surface)?)?;
    theme_tbl.set("border", build_border_table(lua, &ctx.theme.border)?)?;
    theme_tbl.set("text", build_text_table(lua, &ctx.theme.text)?)?;

    let palette_tbl = lua.create_table()?;
    for (k, v) in &ctx.palette {
        palette_tbl.set(k.as_str(), v.as_str())?;
    }
    theme_tbl.set("palette", palette_tbl)?;

    let ansi = ctx.theme.resolved_ansi();
    theme_tbl.set("ansi", build_ansi_table(lua, &ansi)?)?;

    let typo_tbl = lua.create_table()?;
    typo_tbl.set("sans", ctx.theme.typography.sans.as_str())?;
    typo_tbl.set("mono", ctx.theme.typography.mono.as_str())?;
    typo_tbl.set("base_size", f64::from(ctx.theme.typography.base_size))?;
    theme_tbl.set("typography", typo_tbl)?;

    let space_tbl = lua.create_table()?;
    space_tbl.set("xs", f64::from(ctx.theme.space.xs))?;
    space_tbl.set("sm", f64::from(ctx.theme.space.sm))?;
    space_tbl.set("md", f64::from(ctx.theme.space.md))?;
    space_tbl.set("lg", f64::from(ctx.theme.space.lg))?;
    space_tbl.set("xl", f64::from(ctx.theme.space.xl))?;
    space_tbl.set("bar_height", f64::from(ctx.theme.space.bar_height))?;
    space_tbl.set("inner_gap", f64::from(ctx.theme.space.inner_gap))?;
    space_tbl.set("outer_gap", f64::from(ctx.theme.space.outer_gap))?;
    theme_tbl.set("space", space_tbl)?;

    let motion_tbl = lua.create_table()?;
    motion_tbl.set("animations_enabled", ctx.theme.motion.animations_enabled)?;
    motion_tbl.set(
        "spring_stiffness",
        f64::from(ctx.theme.motion.spring_stiffness),
    )?;
    motion_tbl.set("spring_damping", f64::from(ctx.theme.motion.spring_damping))?;
    theme_tbl.set("motion", motion_tbl)?;

    add_theme_details(lua, ctx, &theme_tbl)?;
    Ok(theme_tbl)
}

fn add_theme_details(lua: &Lua, ctx: &SyncContextInput, theme_tbl: &Table) -> mlua::Result<()> {
    let transp_tbl = lua.create_table()?;
    transp_tbl.set(
        "surface_opacity",
        f64::from(ctx.theme.transparency.surface_opacity),
    )?;
    transp_tbl.set(
        "raised_opacity",
        f64::from(ctx.theme.transparency.raised_opacity),
    )?;
    transp_tbl.set("frosted_glass", ctx.theme.transparency.frosted_glass)?;
    transp_tbl.set(
        "backdrop_blur",
        f64::from(ctx.theme.transparency.backdrop_blur),
    )?;
    theme_tbl.set("transparency", transp_tbl)?;

    let external_tbl = lua.create_table()?;
    for (target, map) in &ctx.theme.external {
        let entry_tbl = lua.create_table()?;
        for (k, v) in map {
            entry_tbl.set(k.as_str(), v.as_str())?;
        }
        external_tbl.set(target.as_str(), entry_tbl)?;
    }
    theme_tbl.set("external", external_tbl)?;

    let raw_tbl = lua.create_table()?;
    raw_tbl.set("surface", build_surface_table(lua, &ctx.raw.surface)?)?;
    raw_tbl.set("border", build_border_table(lua, &ctx.raw.border)?)?;
    raw_tbl.set("text", build_text_table(lua, &ctx.raw.text)?)?;
    theme_tbl.set("raw", raw_tbl)?;
    Ok(())
}

fn freeze_table_recursive(table: &Table, depth: usize) -> mlua::Result<()> {
    if depth >= MAX_FREEZE_DEPTH || table.is_readonly() {
        return Ok(());
    }
    for pair in table.pairs::<Value, Value>() {
        let (_k, v) = pair?;
        if let Value::Table(child) = v {
            freeze_table_recursive(&child, depth + 1)?;
        }
    }
    table.set_readonly(true);
    Ok(())
}

fn color_table(lua: &Lua, colors: &[(&str, Rgba)]) -> mlua::Result<Table> {
    let tbl = lua.create_table()?;
    for (name, color) in colors {
        tbl.set(*name, color.to_string())?;
    }
    Ok(tbl)
}

fn build_surface_table(lua: &Lua, s: &SurfaceTokens) -> mlua::Result<Table> {
    color_table(
        lua,
        &[
            ("base", s.base),
            ("raised", s.raised),
            ("bar", s.bar),
            ("elevated", s.elevated),
            ("overlay", s.overlay),
            ("accent", s.accent),
            ("scrim", s.scrim),
        ],
    )
}

fn build_border_table(lua: &Lua, b: &BorderTokens) -> mlua::Result<Table> {
    color_table(
        lua,
        &[
            ("subtle", b.subtle),
            ("base", b.base),
            ("accent", b.accent),
            ("danger", b.danger),
        ],
    )
}

fn build_text_table(lua: &Lua, t: &TextTokens) -> mlua::Result<Table> {
    color_table(
        lua,
        &[
            ("strong", t.strong),
            ("base", t.base),
            ("muted", t.muted),
            ("accent", t.accent),
            ("danger", t.danger),
            ("warning", t.warning),
            ("success", t.success),
        ],
    )
}

fn build_ansi_table(lua: &Lua, ansi: &AnsiPalette) -> mlua::Result<Table> {
    const NAMES: [&str; 16] = [
        "black",
        "red",
        "green",
        "yellow",
        "blue",
        "magenta",
        "cyan",
        "white",
        "bright_black",
        "bright_red",
        "bright_green",
        "bright_yellow",
        "bright_blue",
        "bright_magenta",
        "bright_cyan",
        "bright_white",
    ];

    let tbl = lua.create_table()?;
    for (idx, color) in ansi.as_array().iter().enumerate() {
        let hex = color.to_hex_rgb();
        tbl.set(idx as i64, hex.as_str())?;
        tbl.set(NAMES[idx], hex.as_str())?;
    }
    Ok(tbl)
}
