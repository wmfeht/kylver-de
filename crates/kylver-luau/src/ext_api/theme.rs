// SPDX-License-Identifier: MIT

use mlua::{Function, Lua, MultiValue, Table, Value};

use super::arguments::{from_lua_json, multi_args_to_json, parse_lua_finite_f64, to_lua_json};
use super::{ApiContext, host_err};
use crate::host_bridge::ServiceDomain;

pub(super) fn build_theme_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    {
        let c = ctx.clone();
        t.set(
            "tokens",
            lua.create_function(move |lua, ()| {
                let val = c.with_host_io(|| c.host.theme_tokens()).map_err(host_err)?;
                to_lua_json(lua, &val)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "on_change",
            lua.create_function(move |lua, cb: Option<Function>| {
                c.subscribe(lua, "theme.changed".to_owned(), cb)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "call",
            lua.create_function(move |lua, (method, params): (String, Option<Value>)| {
                let json_params = match params {
                    Some(v) => from_lua_json(lua, v)?,
                    None => serde_json::Value::Null,
                };
                c.service(ServiceDomain::Theme)
                    .invoke(lua, &method, json_params)
            })?,
        )?;
    }
    for &method in &[
        "list",
        "current",
        "backgrounds",
        "current_background",
        "wallpaper_dirs",
        "choose_wallpaper_image",
        "open_wallpaper_folder",
        "wallpaper_mode",
        "wallpaper_outputs",
        "set_wallpaper_mode",
        "apply",
        "set_background",
        "clear_background",
        "next_background",
        "prefetch_thumbnails",
        "text_size",
    ] {
        let c = ctx.clone();
        t.set(
            method,
            lua.create_function(move |lua, args: MultiValue| {
                let params = multi_args_to_json(lua, args)?;
                c.service(ServiceDomain::Theme).invoke(lua, method, params)
            })?,
        )?;
    }
    register_theme_edits(lua, ctx, &t)?;
    Ok(t)
}

fn parse_theme_preview_colors_args(
    raw: Option<Value>,
    api: &str,
) -> mlua::Result<serde_json::Value> {
    match raw {
        None | Some(Value::Nil) => Ok(serde_json::Value::Null),
        Some(Value::String(s)) => {
            let trimmed = s.to_str()?.trim().to_owned();
            if trimmed.is_empty() {
                Ok(serde_json::Value::Null)
            } else {
                Ok(serde_json::json!(trimmed))
            }
        }
        Some(Value::Table(tbl)) => preview_table(tbl, api),
        Some(other) => Err(mlua::Error::RuntimeError(format!(
            "{api} expects nil, string slug, or {{ slug = string? }}, got {}",
            other.type_name()
        ))),
    }
}

fn preview_table(tbl: Table, api: &str) -> mlua::Result<serde_json::Value> {
    let slug_val: Value = tbl.get("slug")?;
    match slug_val {
        Value::Nil => {
            if let Some(pair) = tbl.pairs::<Value, Value>().next() {
                let _ = pair?;
                return Err(mlua::Error::RuntimeError(format!(
                    "{api} expects optional string `slug`"
                )));
            }
            Ok(serde_json::Value::Null)
        }
        Value::String(s) => {
            let trimmed = s.to_str()?.trim().to_owned();
            if trimmed.is_empty() {
                Ok(serde_json::Value::Null)
            } else {
                Ok(serde_json::json!({ "slug": trimmed }))
            }
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects optional string `slug`, got {}",
            other.type_name()
        ))),
    }
}

fn parse_theme_remove_args(raw: Value, api: &str) -> mlua::Result<serde_json::Value> {
    match raw {
        Value::String(s) => {
            let trimmed = s.to_str()?.trim().to_owned();
            if trimmed.is_empty() {
                return Err(mlua::Error::RuntimeError(format!(
                    "{api} requires non-empty theme slug"
                )));
            }
            Ok(serde_json::json!(trimmed))
        }
        Value::Table(tbl) => remove_table(tbl, api),
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} requires string slug or {{ slug = string }}, got {}",
            other.type_name()
        ))),
    }
}

fn remove_table(tbl: Table, api: &str) -> mlua::Result<serde_json::Value> {
    let slug_val: Value = tbl.get("slug")?;
    match slug_val {
        Value::String(s) => {
            let trimmed = s.to_str()?.trim().to_owned();
            if trimmed.is_empty() {
                return Err(mlua::Error::RuntimeError(format!(
                    "{api} requires non-empty string `slug`"
                )));
            }
            Ok(serde_json::json!({ "slug": trimmed }))
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} requires non-empty string `slug`, got {}",
            other.type_name()
        ))),
    }
}

fn parse_positive_f32_number(val: &Value, api: &str) -> mlua::Result<f64> {
    let n = parse_lua_finite_f64(val, api)?;
    if !(n > 0.0 && n <= f64::from(f32::MAX)) {
        return Err(mlua::Error::RuntimeError(format!(
            "{api} expects positive finite f32-representable number, got {n}"
        )));
    }
    let as_f32 = n as f32;
    if !as_f32.is_finite() || as_f32 <= 0.0 {
        return Err(mlua::Error::RuntimeError(format!(
            "{api} expects positive finite f32-representable number, got {n}"
        )));
    }
    Ok(n)
}

fn parse_theme_set_text_size_args(raw: Value, api: &str) -> mlua::Result<serde_json::Value> {
    match raw {
        Value::Table(tbl) => {
            for key in ["size", "px", "base_size", "value"] {
                let field: Value = tbl.get(key)?;
                if !matches!(field, Value::Nil) {
                    let n = parse_positive_f32_number(&field, api)?;
                    let mut map = serde_json::Map::new();
                    map.insert(key.to_owned(), serde_json::json!(n));
                    return Ok(serde_json::Value::Object(map));
                }
            }
            Err(mlua::Error::RuntimeError(format!(
                "{api} requires positive finite `size`/`px`/`base_size`/`value`"
            )))
        }
        other => {
            let n = parse_positive_f32_number(&other, api)?;
            Ok(serde_json::json!(n))
        }
    }
}

fn register_theme_edits(lua: &Lua, ctx: &ApiContext, t: &Table) -> mlua::Result<()> {
    {
        let c = ctx.clone();
        t.set(
            "preview_colors",
            lua.create_function(move |lua, raw: Option<Value>| {
                let params = parse_theme_preview_colors_args(raw, "shell.theme.preview_colors")?;
                c.service(ServiceDomain::Theme)
                    .invoke(lua, "preview_colors", params)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "remove",
            lua.create_function(move |lua, raw: Value| {
                let params = parse_theme_remove_args(raw, "shell.theme.remove")?;
                c.service(ServiceDomain::Theme)
                    .invoke(lua, "remove", params)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "set_text_size",
            lua.create_function(move |lua, raw: Value| {
                let params = parse_theme_set_text_size_args(raw, "shell.theme.set_text_size")?;
                c.service(ServiceDomain::Theme)
                    .invoke(lua, "set_text_size", params)
            })?,
        )?;
    }
    Ok(())
}
