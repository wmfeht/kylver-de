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

pub(super) fn get_or_build_layout_ctx(
    lua: &Lua,
    input: &LayoutInput,
    defaults_key: &RegistryKey,
    cached_ctx: &mut Option<(LayoutInput, RegistryKey)>,
) -> mlua::Result<Table> {
    if let Some((cached_input, key)) = cached_ctx.as_ref()
        && cached_input == input
    {
        return lua.registry_value::<Table>(key);
    }

    let defaults_tbl: Table = lua.registry_value(defaults_key)?;
    let ctx = build_layout_ctx(lua, input, defaults_tbl)?;
    let key = lua.create_registry_value(ctx.clone())?;
    if let Some((_, old_key)) = cached_ctx.replace((input.clone(), key)) {
        let _ = lua.remove_registry_value(old_key);
    }
    Ok(ctx)
}

fn build_layout_ctx(lua: &Lua, input: &LayoutInput, defaults_tbl: Table) -> mlua::Result<Table> {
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

    let windows = lua.create_table_with_capacity(input.windows.len(), 0)?;
    for (idx, win) in input.windows.iter().enumerate() {
        let entry = lua.create_table_with_capacity(0, 14)?;
        entry.set("id", win.id.0)?;
        entry.set("order", idx + 1)?; // 1-based for idiomatic Luau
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

        if let Some(fr) = win.floating_rect {
            let rect_tbl = lua.create_table_with_capacity(0, 4)?;
            rect_tbl.set("x", f64::from(fr.x))?;
            rect_tbl.set("y", f64::from(fr.y))?;
            rect_tbl.set("width", f64::from(fr.width))?;
            rect_tbl.set("height", f64::from(fr.height))?;
            rect_tbl.set_readonly(true);
            entry.set("floating_rect", rect_tbl)?;
        } else {
            entry.set("floating_rect", Value::Nil)?;
        }

        entry.set_readonly(true);
        windows.set(idx + 1, entry)?;
    }
    windows.set_readonly(true);
    ctx.set("windows", windows)?;

    ctx.set("defaults", defaults_tbl)?;
    ctx.set_readonly(true);

    Ok(ctx)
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
