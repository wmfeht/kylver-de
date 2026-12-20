// SPDX-License-Identifier: MIT

use kylver_core::LayoutWindow;

use super::*;

pub(super) fn build_defaults_table(
    lua: &Lua,
    defaults: &BTreeMap<String, DefaultValue>,
) -> mlua::Result<Table> {
    let defaults_tbl = lua.create_table_with_capacity(0, defaults.len())?;
    for (k, v) in defaults {
        match v {
            DefaultValue::Bool(b) => defaults_tbl.set(k.as_str(), *b)?,
            DefaultValue::Int(i) => defaults_tbl.set(k.as_str(), *i)?,
            DefaultValue::Float(f) => defaults_tbl.set(k.as_str(), *f)?,
            DefaultValue::String(s) => defaults_tbl.set(k.as_str(), s.as_str())?,
        }
    }
    defaults_tbl.set_readonly(true);
    Ok(defaults_tbl)
}

// Every visible output can use the same plugin in one pass. Keep the most recent
// workspaces, not a history of every visited ID. Dropping an mlua Table releases
// its VM reference immediately on replacement, eviction or plugin reload.
pub(super) const MAX_CACHED_CONTEXTS: usize = 8;

pub(super) fn get_or_build_layout_ctx(
    lua: &Lua,
    input: &LayoutInput,
    defaults_key: &RegistryKey,
    cache: &mut VecDeque<(LayoutInput, Table)>,
) -> mlua::Result<Table> {
    let slot = cache
        .iter()
        .position(|(old, _)| old.workspace.max(1) == input.workspace.max(1));
    let previous = slot.map(|i| &cache[i]);
    if let Some((old, ctx)) = previous
        && old == input
    {
        let hit = ctx.clone();
        if let Some(entry) = slot.and_then(|i| cache.remove(i)) {
            cache.push_back(entry);
        }
        return Ok(hit);
    }

    let defaults_tbl: Table = lua.registry_value(defaults_key)?;
    let windows = build_windows(lua, input, previous)?;
    let ctx = build_layout_ctx(lua, input, defaults_tbl, windows)?;
    if let Some(i) = slot {
        cache.remove(i);
    } else if cache.len() == MAX_CACHED_CONTEXTS {
        cache.pop_front();
    }
    cache.push_back((input.clone(), ctx.clone()));
    Ok(ctx)
}

fn build_layout_ctx(
    lua: &Lua,
    input: &LayoutInput,
    defaults_tbl: Table,
    windows: Table,
) -> mlua::Result<Table> {
    let ctx = lua.create_table_with_capacity(0, 7)?;
    ctx.set("workspace", input.workspace.max(1))?;

    let output = lua.create_table_with_capacity(0, 2)?;
    output.set("width", input.output_size.width)?;
    output.set("height", input.output_size.height)?;
    output.set_readonly(true);
    ctx.set("output", output)?;

    let gaps = lua.create_table_with_capacity(0, 3)?;
    gaps.set("outer", input.outer_gap)?;
    gaps.set("inner", input.inner_gap)?;
    gaps.set("top_inset", input.top_inset)?;
    gaps.set_readonly(true);
    ctx.set("gaps", gaps)?;

    ctx.set("master_ratio", f64::from(input.master_ratio))?;
    match input.focused {
        Some(id) => ctx.set("focused_id", id.0)?,
        None => ctx.set("focused_id", Value::Nil)?,
    }

    ctx.set("windows", windows)?;

    ctx.set("defaults", defaults_tbl)?;
    ctx.set_readonly(true);

    Ok(ctx)
}

// Share only frozen values from the last snapshot. Plugins can retain old contexts, so
// changing focus must never mutate a previously published window or its nested tables.
fn build_windows(
    lua: &Lua,
    input: &LayoutInput,
    cached: Option<&(LayoutInput, Table)>,
) -> mlua::Result<Table> {
    let previous = match cached {
        Some((old, ctx)) => Some((&old.windows, ctx.get::<Table>("windows")?)),
        _ => None,
    };
    let windows = lua.create_table_with_capacity(input.windows.len(), 0)?;
    for (idx, win) in input.windows.iter().enumerate() {
        // Slot matters: Luau's one-based order is derived from the array index.
        let prior = previous.as_ref().and_then(|(old, entries)| {
            old.get(idx)
                .filter(|w| w.id == win.id)
                .map(|w| (w, entries))
        });
        windows.set(idx + 1, window_entry(lua, idx + 1, win, prior)?)?;
    }
    windows.set_readonly(true);
    Ok(windows)
}

fn window_entry(
    lua: &Lua,
    slot: usize,
    win: &LayoutWindow,
    prior: Option<(&LayoutWindow, &Table)>,
) -> mlua::Result<Table> {
    if let Some((old, entries)) = prior
        && old == win
    {
        return entries.raw_get(slot);
    }
    let entry = lua.create_table_with_capacity(0, 14)?;
    entry.set("id", win.id.0)?;
    entry.set("order", slot)?;
    entry.set("focused", win.focused)?;
    entry.set("weight", f64::from(win.weight))?;
    entry.set("app_id", win.app_id.as_str())?;
    entry.set("title", win.title.as_str())?;
    entry.set("floating", win.floating)?;
    entry.set("fullscreen", win.fullscreen)?;
    entry.set("min_width", win.min_width)?;
    entry.set("min_height", win.min_height)?;
    entry.set("max_width", win.max_width)?;
    entry.set("max_height", win.max_height)?;

    let committed = lua.create_table_with_capacity(0, 2)?;
    committed.set("width", win.committed_size.width)?;
    committed.set("height", win.committed_size.height)?;
    committed.set_readonly(true);
    entry.set("committed", committed)?;

    // A window keeps its saved bounds even after returning to tiled mode.
    if let Some(fr) = win.floating_rect {
        let rect = match prior {
            Some((old, entries)) if old.floating_rect == Some(fr) => entries
                .raw_get::<Table>(slot)?
                .get::<Table>("floating_rect")?,
            _ => floating_rect(lua, fr)?,
        };
        entry.set("floating_rect", rect)?;
    }
    entry.set_readonly(true);
    Ok(entry)
}

fn floating_rect(lua: &Lua, fr: Rect) -> mlua::Result<Table> {
    let rect = lua.create_table_with_capacity(0, 4)?;
    rect.set("x", f64::from(fr.x))?;
    rect.set("y", f64::from(fr.y))?;
    rect.set("width", f64::from(fr.width))?;
    rect.set("height", f64::from(fr.height))?;
    rect.set_readonly(true);
    Ok(rect)
}

pub(super) fn build_overview_ctx(
    lua: &Lua,
    input: &OverviewLayoutInput,
    defaults_tbl: Table,
) -> mlua::Result<Table> {
    let ctx = lua.create_table_with_capacity(0, 12)?;
    ctx.set("workspace", input.workspace.max(1))?;

    let output = lua.create_table_with_capacity(0, 2)?;
    output.set("width", input.output_size.width)?;
    output.set("height", input.output_size.height)?;
    output.set_readonly(true);
    ctx.set("output", output)?;

    ctx.set("top_inset", input.top_inset)?;
    ctx.set("top_hud_inset", f64::from(input.top_hud_inset))?;
    ctx.set("camera_x", f64::from(input.camera_x))?;
    ctx.set("manual_pan", input.manual_pan)?;
    ctx.set("zoom", f64::from(input.zoom))?;
    ctx.set("card_gap", f64::from(input.card_gap))?;
    ctx.set("label_height", f64::from(input.label_height))?;
    ctx.set("label_gap", f64::from(input.label_gap))?;

    let items = lua.create_table_with_capacity(input.items.len(), 0)?;
    for (idx, win) in input.items.iter().enumerate() {
        let entry = lua.create_table_with_capacity(0, 8)?;
        entry.set("id", win.id.0)?;
        entry.set("width", f64::from(win.width))?;
        entry.set("height", f64::from(win.height))?;
        entry.set("selected", win.selected)?;
        entry.set("hovered", win.hovered)?;
        entry.set("floating", win.floating)?;
        entry.set("app_id", win.app_id.as_str())?;
        entry.set("title", win.title.as_str())?;
        entry.set_readonly(true);
        items.set(idx + 1, entry)?;
    }
    items.set_readonly(true);
    ctx.set("items", items)?;

    ctx.set("defaults", defaults_tbl)?;
    ctx.set_readonly(true);

    Ok(ctx)
}
