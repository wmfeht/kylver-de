// SPDX-License-Identifier: MIT

use mlua::{Lua, Table, Value};

/// Registers the ergonomic `ui` table of declarative node constructors in a Luau VM.
///
/// # Errors
/// Returns an [`mlua::Error`] if creating Luau tables or functions fails.
pub fn register_ui_module(lua: &Lua) -> mlua::Result<Table> {
    let ui = lua.create_table()?;

    // Container constructors supporting (props?, children?) or ({ child1, child2, ... })
    for kind in ["row", "col", "stack", "scroll", "grid", "box"] {
        let f = lua.create_function(
            move |lua, (first, second): (Option<Value>, Option<Value>)| {
                build_container_table(lua, kind, first, second)
            },
        )?;
        ui.set(kind, f)?;
    }

    ui.set("spacer", lua.create_function(spacer)?)?;
    ui.set("text", lua.create_function(text)?)?;
    register_table_nodes(lua, &ui)?;

    // Helper: ui.action(handler, payload?) -> { handler = ..., payload = ... }
    ui.set(
        "action",
        lua.create_function(|lua, (handler, payload): (String, Option<Value>)| {
            let t = lua.create_table()?;
            t.set("handler", handler)?;
            if let Some(p) = payload {
                t.set("payload", p)?;
            }
            Ok(t)
        })?,
    )?;

    ui.set("draw", draw_module(lua)?)?;
    Ok(ui)
}

fn register_table_nodes(lua: &Lua, ui: &Table) -> mlua::Result<()> {
    for kind in [
        "separator",
        "bar_icon_button",
        "icon",
        "marquee",
        "image",
        "dot",
        "button",
        "toggle",
        "slider",
        "dropdown",
        "segmented",
        "text_field",
        "number_field",
        "progress",
        "panel_hero",
        "section_header",
        "menu_row",
        "canvas",
    ] {
        let f = lua.create_function(move |lua, props: Option<Table>| {
            let t = match props {
                Some(p) => clone_shallow(lua, &p)?,
                None => lua.create_table()?,
            };
            t.set("__node", kind)?;
            Ok(t)
        })?;
        ui.set(kind, f)?;
    }
    Ok(())
}

fn draw_module(lua: &Lua) -> mlua::Result<Table> {
    let draw = lua.create_table()?;
    for op_name in [
        "rect", "circle", "arc", "line", "polyline", "polygon", "text", "pixels",
    ] {
        let f = lua.create_function(move |lua, props: Table| {
            let t = clone_shallow(lua, &props)?;
            t.set("op", op_name)?;
            Ok(t)
        })?;
        draw.set(op_name, f)?;
    }
    Ok(draw)
}

// Spacer: ui.spacer() | ui.spacer(flex) | ui.spacer({ flex = ... })
fn spacer(lua: &Lua, arg: Option<Value>) -> mlua::Result<Table> {
    let t = match arg {
        None | Some(Value::Nil) => lua.create_table()?,
        Some(Value::Number(n)) => {
            let t = lua.create_table()?;
            t.set("flex", n)?;
            t
        }
        Some(Value::Integer(n)) => {
            let t = lua.create_table()?;
            t.set("flex", n as f64)?;
            t
        }
        Some(Value::Table(t)) => clone_shallow(lua, &t)?,
        Some(other) => {
            return Err(mlua::Error::RuntimeError(format!(
                "ui.spacer expects number or table, got {}",
                other.type_name()
            )));
        }
    };
    t.set("__node", "spacer")?;
    Ok(t)
}

// Text: ui.text("hi") | ui.text("hi", { color = "accent" }) | ui.text({ text = "hi" })
fn text(lua: &Lua, (first, second): (Value, Option<Table>)) -> mlua::Result<Table> {
    let t = match first {
        Value::String(s) => {
            let t = match second {
                Some(props) => clone_shallow(lua, &props)?,
                None => lua.create_table()?,
            };
            t.set("text", s)?;
            t
        }
        Value::Table(props) => clone_shallow(lua, &props)?,
        other => {
            return Err(mlua::Error::RuntimeError(format!(
                "ui.text expects string or table, got {}",
                other.type_name()
            )));
        }
    };
    t.set("__node", "text")?;
    Ok(t)
}

fn clone_shallow(lua: &Lua, src: &Table) -> mlua::Result<Table> {
    let dst = lua.create_table()?;
    for pair in src.pairs::<Value, Value>() {
        let (k, v) = pair?;
        dst.set(k, v)?;
    }
    Ok(dst)
}

fn build_container_table(
    lua: &Lua,
    kind: &str,
    first: Option<Value>,
    second: Option<Value>,
) -> mlua::Result<Table> {
    let table = match first {
        None | Some(Value::Nil) => lua.create_table()?,
        Some(Value::Table(t)) => clone_shallow(lua, &t)?,
        Some(other) => {
            return Err(mlua::Error::RuntimeError(format!(
                "ui.{kind} expects a table, got {}",
                other.type_name()
            )));
        }
    };

    if let Some(Value::Table(children)) = second {
        table.set("children", children)?;
    } else if let Some(other) = second
        && !matches!(other, Value::Nil)
    {
        return Err(mlua::Error::RuntimeError(format!(
            "ui.{kind} second argument (children) must be a table, got {}",
            other.type_name()
        )));
    }

    table.set("__node", kind)?;
    Ok(table)
}
