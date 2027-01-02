// SPDX-License-Identifier: MIT

use mlua::{Lua, Table, Value};

const NODE_CONSTRUCTORS: &[&str] = &[
    "scene", "group", "row", "column", "stack", "rect", "circle", "arc", "path", "polyline",
    "text", "icon", "image", "button", "slider", "toggle",
];

pub(super) fn build_desktop_api(lua: &Lua) -> mlua::Result<Table> {
    let api = lua.create_table()?;
    register_node_ctors(lua, &api)?;
    register_mesh_and_linear(lua, &api)?;
    register_radial_and_conic(lua, &api)?;
    api.set_readonly(true);
    Ok(api)
}

fn register_node_ctors(lua: &Lua, api: &Table) -> mlua::Result<()> {
    for &kind in NODE_CONSTRUCTORS {
        let ctor = lua.create_function(move |lua, props: Table| {
            let out = lua.create_table()?;
            for pair in props.pairs::<Value, Value>() {
                let (k, v) = pair?;
                out.set(k, v)?;
            }
            out.set("kind", kind)?;
            Ok(out)
        })?;
        api.set(kind, ctor)?;
    }
    Ok(())
}

fn set_opt_num(table: &Table, key: &str, value: Option<f64>) -> mlua::Result<()> {
    if let Some(v) = value {
        table.set(key, v)?;
    }
    Ok(())
}

fn register_mesh_and_linear(lua: &Lua, api: &Table) -> mlua::Result<()> {
    let mesh = lua.create_function(|lua, (rows, cols, points): (i64, i64, Table)| {
        let out = lua.create_table()?;
        out.set("kind", "mesh")?;
        out.set("rows", rows)?;
        out.set("cols", cols)?;
        out.set("points", points)?;
        Ok(out)
    })?;
    let linear = lua.create_function(|lua, (stops, angle_deg): (Table, Option<f64>)| {
        let out = lua.create_table()?;
        out.set("kind", "linear")?;
        out.set("stops", stops)?;
        set_opt_num(&out, "angle_deg", angle_deg)?;
        Ok(out)
    })?;
    api.set("mesh", mesh)?;
    api.set("linear", linear)?;
    Ok(())
}

fn register_radial_and_conic(lua: &Lua, api: &Table) -> mlua::Result<()> {
    let radial = lua.create_function(
        |lua, (stops, cx, cy, r): (Table, Option<f64>, Option<f64>, Option<f64>)| {
            let out = lua.create_table()?;
            out.set("kind", "radial")?;
            out.set("stops", stops)?;
            set_opt_num(&out, "cx", cx)?;
            set_opt_num(&out, "cy", cy)?;
            set_opt_num(&out, "r", r)?;
            Ok(out)
        },
    )?;
    let conic = lua.create_function(
        |lua, (stops, cx, cy, start_deg): (Table, Option<f64>, Option<f64>, Option<f64>)| {
            let out = lua.create_table()?;
            out.set("kind", "conic")?;
            out.set("stops", stops)?;
            set_opt_num(&out, "cx", cx)?;
            set_opt_num(&out, "cy", cy)?;
            set_opt_num(&out, "start_deg", start_deg)?;
            Ok(out)
        },
    )?;
    api.set("radial", radial)?;
    api.set("conic", conic)?;
    Ok(())
}
