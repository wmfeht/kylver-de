// SPDX-License-Identifier: MIT

use mlua::{Lua, MultiValue, Table, Value};

use super::arguments::{
    from_lua_json, multi_args_to_json, parse_lua_non_empty_string, to_lua_json,
};
use super::{ApiContext, host_err};
use crate::ext_manifest::ExtensionCapability;
use crate::host_bridge::{ServiceDomain, UiCommand};

fn parse_clipboard_entry_id(raw: Value, api: &str) -> mlua::Result<String> {
    match raw {
        Value::String(_) => parse_lua_non_empty_string(raw, "id", api),
        Value::Table(tbl) => {
            let id_val: Value = tbl.get("id")?;
            if !matches!(id_val, Value::Nil) {
                parse_lua_non_empty_string(id_val, "id", api)
            } else {
                let entry_id_val: Value = tbl.get("entry_id")?;
                parse_lua_non_empty_string(entry_id_val, "id", api)
            }
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects non-empty string id or table, got {}",
            other.type_name()
        ))),
    }
}

fn parse_clipboard_clear_include_pinned(raw: Option<Value>, api: &str) -> mlua::Result<bool> {
    match raw {
        None | Some(Value::Nil) => Ok(false),
        Some(Value::Boolean(b)) => Ok(b),
        Some(Value::Table(tbl)) => {
            let val: Value = tbl.get("include_pinned")?;
            match val {
                Value::Nil => Ok(false),
                Value::Boolean(b) => Ok(b),
                other => Err(mlua::Error::RuntimeError(format!(
                    "{api} expects optional boolean `include_pinned`, got {}",
                    other.type_name()
                ))),
            }
        }
        Some(other) => Err(mlua::Error::RuntimeError(format!(
            "{api} expects optional boolean `include_pinned`, got {}",
            other.type_name()
        ))),
    }
}

pub(super) fn build_clipboard_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = ctx.service(ServiceDomain::Clipboard).build_table(
        lua,
        &["list", "delete"],
        "clipboard.changed",
    )?;
    for &method in &["pin", "unpin", "toggle_pin"] {
        let c = ctx.clone();
        let api = format!("shell.clipboard.{method}");
        t.set(
            method,
            lua.create_function(move |lua, raw: Value| {
                c.require_cap(ExtensionCapability::Clipboard, &api)?;
                let id = parse_clipboard_entry_id(raw, &api)?;
                c.service(ServiceDomain::Clipboard).invoke(
                    lua,
                    method,
                    serde_json::json!({ "id": id }),
                )
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "clear",
            lua.create_function(move |lua, raw: Option<Value>| {
                c.require_cap(ExtensionCapability::Clipboard, "shell.clipboard.clear")?;
                let include_pinned =
                    parse_clipboard_clear_include_pinned(raw, "shell.clipboard.clear")?;
                c.service(ServiceDomain::Clipboard).invoke(
                    lua,
                    "clear",
                    serde_json::json!({ "include_pinned": include_pinned }),
                )
            })?,
        )?;
    }
    register_copy_methods(lua, ctx, &t)?;
    {
        let c = ctx.clone();
        t.set(
            "read",
            lua.create_function(move |lua, ()| {
                c.require_cap(ExtensionCapability::Clipboard, "shell.clipboard.read")?;
                let res = c
                    .with_host_io(|| c.host.ui_command(&c.ext_id, UiCommand::ClipboardRead))
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    Ok(t)
}

fn register_copy_methods(lua: &Lua, ctx: &ApiContext, t: &Table) -> mlua::Result<()> {
    {
        let c = ctx.clone();
        t.set(
            "copy_entry",
            lua.create_function(move |lua, args: MultiValue| {
                let params = multi_args_to_json(lua, args)?;
                c.service(ServiceDomain::Clipboard)
                    .invoke(lua, "copy", params)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "paste_entry",
            lua.create_function(move |lua, raw: Value| {
                c.require_cap(
                    ExtensionCapability::Clipboard,
                    "shell.clipboard.paste_entry",
                )?;
                let id = parse_clipboard_entry_id(raw, "shell.clipboard.paste_entry")?;
                c.service(ServiceDomain::Clipboard).invoke(
                    lua,
                    "paste",
                    serde_json::json!({ "id": id }),
                )
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "copy",
            lua.create_function(move |lua, arg: Value| {
                c.require_cap(ExtensionCapability::Clipboard, "shell.clipboard.copy")?;
                match arg {
                    Value::String(s) => {
                        let text = s.to_str()?.to_owned();
                        let res = c
                            .with_host_io(|| {
                                c.host
                                    .ui_command(&c.ext_id, UiCommand::ClipboardCopy { text })
                            })
                            .map_err(host_err)?;
                        to_lua_json(lua, &res)
                    }
                    Value::Table(_) => {
                        let params = from_lua_json(lua, arg)?;
                        c.service(ServiceDomain::Clipboard)
                            .invoke(lua, "copy", params)
                    }
                    other => Err(mlua::Error::RuntimeError(format!(
                        "shell.clipboard.copy expects string or table, got {}",
                        other.type_name()
                    ))),
                }
            })?,
        )?;
    }
    Ok(())
}
