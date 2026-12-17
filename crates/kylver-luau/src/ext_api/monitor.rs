// SPDX-License-Identifier: MIT

use mlua::{Function, Lua, Table, Value};

use super::ApiContext;
use super::arguments::{from_lua_json, parse_lua_strict_i32, parse_lua_strict_u32};
use crate::ext_manifest::ExtensionCapability;
use crate::host_bridge::ServiceDomain;

fn parse_kbd_brightness_percent(raw: Value, api: &str) -> mlua::Result<u32> {
    let pct = match raw {
        Value::Table(tbl) => {
            let val: Value = tbl.get("percent")?;
            parse_lua_strict_u32(&val, api)?
        }
        other => parse_lua_strict_u32(&other, api)?,
    };
    if pct > 100 {
        return Err(mlua::Error::RuntimeError(format!(
            "{api} expects percent in 0..=100, got {pct}"
        )));
    }
    Ok(pct)
}

fn parse_kbd_brightness_delta(raw: Value, api: &str) -> mlua::Result<i32> {
    let delta = match raw {
        Value::Table(tbl) => {
            let delta_val: Value = tbl.get("delta")?;
            if !matches!(delta_val, Value::Nil) {
                parse_lua_strict_i32(&delta_val, api)?
            } else {
                let step_val: Value = tbl.get("step")?;
                parse_lua_strict_i32(&step_val, api)?
            }
        }
        other => parse_lua_strict_i32(&other, api)?,
    };
    if !(-100..=100).contains(&delta) {
        return Err(mlua::Error::RuntimeError(format!(
            "{api} expects delta in -100..=100, got {delta}"
        )));
    }
    Ok(delta)
}

fn parse_night_light_set_args(
    first: Value,
    second: Option<Value>,
    api: &str,
) -> mlua::Result<serde_json::Value> {
    match first {
        Value::Boolean(enabled) => {
            let mut map = serde_json::Map::new();
            map.insert("enabled".to_owned(), serde_json::Value::Bool(enabled));
            if let Some(kelvin_val) = second
                && !matches!(kelvin_val, Value::Nil)
            {
                let kelvin = parse_lua_strict_u32(&kelvin_val, api)?;
                map.insert("kelvin".to_owned(), serde_json::json!(kelvin));
            }
            Ok(serde_json::Value::Object(map))
        }
        Value::Table(tbl) => night_light_patch(tbl, api),
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects boolean `enabled` or patch table, got {}",
            other.type_name()
        ))),
    }
}

fn night_light_patch(tbl: Table, api: &str) -> mlua::Result<serde_json::Value> {
    let mut map = serde_json::Map::new();
    let enabled_val: Value = tbl.get("enabled")?;
    match enabled_val {
        Value::Nil => {}
        Value::Boolean(b) => {
            map.insert("enabled".to_owned(), serde_json::Value::Bool(b));
        }
        other => {
            return Err(mlua::Error::RuntimeError(format!(
                "{api} expects boolean `enabled`, got {}",
                other.type_name()
            )));
        }
    }
    let mode_val: Value = tbl.get("mode")?;
    match mode_val {
        Value::Nil => {}
        Value::String(s) => {
            map.insert(
                "mode".to_owned(),
                serde_json::Value::String(s.to_str()?.to_owned()),
            );
        }
        other => {
            return Err(mlua::Error::RuntimeError(format!(
                "{api} expects string `mode`, got {}",
                other.type_name()
            )));
        }
    }
    for key in [
        "temperature_k",
        "temperature",
        "temp",
        "kelvin",
        "target_night_kelvin",
    ] {
        let raw_k: Value = tbl.get(key)?;
        if !matches!(raw_k, Value::Nil) {
            let kelvin = parse_lua_strict_u32(&raw_k, api)?;
            map.insert(key.to_owned(), serde_json::json!(kelvin));
        }
    }
    Ok(serde_json::Value::Object(map))
}

fn parse_optional_output_arg(val: Option<Value>, api: &str) -> mlua::Result<Option<String>> {
    match val {
        None | Some(Value::Nil) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.to_str()?.trim().to_owned();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed))
            }
        }
        Some(other) => Err(mlua::Error::RuntimeError(format!(
            "{api} expects optional string connector/output, got {}",
            other.type_name()
        ))),
    }
}

fn parse_brightness_get_args(raw: Option<Value>, api: &str) -> mlua::Result<serde_json::Value> {
    match raw {
        None | Some(Value::Nil) => Ok(serde_json::Value::Null),
        Some(Value::String(_)) => {
            if let Some(output) = parse_optional_output_arg(raw, api)? {
                Ok(serde_json::json!(output))
            } else {
                Ok(serde_json::Value::Null)
            }
        }
        Some(Value::Table(tbl)) => brightness_query(&tbl, api),
        Some(other) => Err(mlua::Error::RuntimeError(format!(
            "{api} expects nil, string output/connector, or table, got {}",
            other.type_name()
        ))),
    }
}

const OUTPUT_KEYS: [&str; 4] = ["connector", "monitor", "name", "output"];

// Validate every supplied alias, even after finding the preferred one.
fn first_valid_alias<T>(
    tbl: &Table,
    keys: &[&'static str],
    parse: impl Fn(Value) -> mlua::Result<Option<T>>,
) -> mlua::Result<Option<(&'static str, T)>> {
    let mut matched = None;
    for &key in keys {
        let raw: Value = tbl.get(key)?;
        if matches!(raw, Value::Nil) {
            continue;
        }
        let parsed = parse(raw)?;
        if matched.is_none()
            && let Some(value) = parsed
        {
            matched = Some((key, value));
        }
    }
    Ok(matched)
}

fn output_field(tbl: &Table, api: &str) -> mlua::Result<Option<(&'static str, String)>> {
    first_valid_alias(tbl, &OUTPUT_KEYS, |raw| {
        parse_optional_output_arg(Some(raw), api)
    })
}

fn brightness_query(tbl: &Table, api: &str) -> mlua::Result<serde_json::Value> {
    if let Some((key, val)) = output_field(tbl, api)? {
        return Ok(serde_json::json!({(key):val}));
    }
    for pair in tbl.pairs::<Value, Value>() {
        let (key, _) = pair?;
        let known = matches!(key, Value::String(ref s)
            if s.to_str().ok().is_some_and(|k| OUTPUT_KEYS.contains(&k.as_ref())));
        if !known {
            return Err(mlua::Error::RuntimeError(format!(
                "{api} expects optional string `connector`/`monitor`/`name`/`output`"
            )));
        }
    }
    Ok(serde_json::Value::Null)
}

enum BrightnessChange {
    Set,
    Adjust,
}

impl BrightnessChange {
    fn number(&self, raw: &Value, api: &str) -> mlua::Result<serde_json::Value> {
        match self {
            Self::Set => {
                let n = parse_lua_strict_u32(raw, api)?;
                if n > 100 {
                    return Err(mlua::Error::RuntimeError(format!(
                        "{api} expects integer percent in 0..=100, got {n}"
                    )));
                }
                Ok(serde_json::json!(n))
            }
            Self::Adjust => {
                let n = parse_lua_strict_i32(raw, api)?;
                if !(-100..=100).contains(&n) {
                    return Err(mlua::Error::RuntimeError(format!(
                        "{api} expects integer delta in -100..=100, got {n}"
                    )));
                }
                Ok(serde_json::json!(n))
            }
        }
    }

    fn parse(
        &self,
        first: Value,
        second: Option<Value>,
        api: &str,
    ) -> mlua::Result<serde_json::Value> {
        let Value::Table(tbl) = first else {
            let n = self.number(&first, api)?;
            return match parse_optional_output_arg(second, api)? {
                Some(output) => Ok(serde_json::json!([n, output])),
                None => Ok(n),
            };
        };
        let (keys, required): (&[&str], _) = match self {
            Self::Set => (
                &["percent", "value", "brightness"],
                "integer `percent` in 0..=100",
            ),
            Self::Adjust => (&["delta", "step"], "integer `delta` in -100..=100"),
        };
        let (key, n) = first_valid_alias(&tbl, keys, |v| self.number(&v, api).map(Some))?
            .ok_or_else(|| mlua::Error::RuntimeError(format!("{api} requires {required}")))?;
        let output = output_field(&tbl, api)?;
        let mut map = serde_json::Map::new();
        map.insert(key.to_owned(), n);
        if let Some((key, val)) = output {
            map.insert(key.to_owned(), serde_json::json!(val));
        }
        Ok(serde_json::Value::Object(map))
    }
}

fn parse_switch_keyboard_layout_args(
    raw: Option<Value>,
    api: &str,
) -> mlua::Result<serde_json::Value> {
    match raw {
        None | Some(Value::Nil) => Ok(serde_json::Value::Null),
        Some(Value::Table(tbl)) => {
            let delta_val: Value = tbl.get("delta")?;
            if matches!(delta_val, Value::Nil) {
                if let Some(pair) = tbl.pairs::<Value, Value>().next() {
                    let _ = pair?;
                    return Err(mlua::Error::RuntimeError(format!(
                        "{api} expects optional finite 32-bit integer `delta`"
                    )));
                }
                Ok(serde_json::Value::Null)
            } else {
                let delta = parse_lua_strict_i32(&delta_val, api)?;
                Ok(serde_json::json!({ "delta": delta }))
            }
        }
        Some(other) => {
            let delta = parse_lua_strict_i32(&other, api)?;
            Ok(serde_json::json!(delta))
        }
    }
}

fn parse_set_keyboard_layout_args(raw: Value, api: &str) -> mlua::Result<serde_json::Value> {
    match raw {
        Value::Table(tbl) => {
            let idx_val: Value = tbl.get("index")?;
            let index = parse_lua_strict_u32(&idx_val, api)?;
            Ok(serde_json::json!({ "index": index }))
        }
        other => {
            let index = parse_lua_strict_u32(&other, api)?;
            Ok(serde_json::json!(index))
        }
    }
}

fn attach_monitor_control_methods(
    lua: &Lua,
    ctx: &ApiContext,
    t: &Table,
    prefix: &'static str,
) -> mlua::Result<()> {
    register_brightness(lua, ctx, t, prefix)?;
    register_keyboard_brightness(lua, ctx, t, prefix)?;
    {
        let c = ctx.clone();
        t.set(
            "night_light_status",
            lua.create_function(move |lua, ()| {
                c.service(ServiceDomain::Compositor).invoke(
                    lua,
                    "night_light_get",
                    serde_json::Value::Null,
                )
            })?,
        )?;
    }
    for &method_name in &["night_light_set", "set_night_light"] {
        let c = ctx.clone();
        let api = format!("{prefix}.{method_name}");
        t.set(
            method_name,
            lua.create_function(move |lua, (first, second): (Value, Option<Value>)| {
                let params = parse_night_light_set_args(first, second, &api)?;
                c.service(ServiceDomain::Compositor)
                    .invoke(lua, "night_light_set", params)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "toggle_night_light",
            lua.create_function(move |lua, ()| {
                c.service(ServiceDomain::Compositor).invoke(
                    lua,
                    "toggle_night_light",
                    serde_json::Value::Null,
                )
            })?,
        )?;
    }
    Ok(())
}

fn register_brightness(
    lua: &Lua,
    ctx: &ApiContext,
    t: &Table,
    prefix: &'static str,
) -> mlua::Result<()> {
    {
        let c = ctx.clone();
        let api = format!("{prefix}.brightness_get");
        t.set(
            "brightness_get",
            lua.create_function(move |lua, raw: Option<Value>| {
                let params = parse_brightness_get_args(raw, &api)?;
                c.service(ServiceDomain::Compositor)
                    .invoke(lua, "brightness_get", params)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        let api = format!("{prefix}.brightness_set");
        t.set(
            "brightness_set",
            lua.create_function(move |lua, (first, second): (Value, Option<Value>)| {
                let params = BrightnessChange::Set.parse(first, second, &api)?;
                c.service(ServiceDomain::Compositor)
                    .invoke(lua, "brightness_set", params)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        let api = format!("{prefix}.brightness_adjust");
        t.set(
            "brightness_adjust",
            lua.create_function(move |lua, (first, second): (Value, Option<Value>)| {
                let params = BrightnessChange::Adjust.parse(first, second, &api)?;
                c.service(ServiceDomain::Compositor)
                    .invoke(lua, "brightness_adjust", params)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "brightness_list",
            lua.create_function(move |lua, ()| {
                c.service(ServiceDomain::Compositor).invoke(
                    lua,
                    "brightness_list",
                    serde_json::Value::Null,
                )
            })?,
        )?;
    }
    Ok(())
}

fn register_keyboard_brightness(
    lua: &Lua,
    ctx: &ApiContext,
    t: &Table,
    prefix: &'static str,
) -> mlua::Result<()> {
    {
        let c = ctx.clone();
        let api = format!("{prefix}.kbd_brightness_set");
        t.set(
            "kbd_brightness_set",
            lua.create_function(move |lua, raw: Value| {
                let pct = parse_kbd_brightness_percent(raw, &api)?;
                c.service(ServiceDomain::Compositor).invoke(
                    lua,
                    "kbd_brightness_set",
                    serde_json::json!({ "percent": pct }),
                )
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        let api = format!("{prefix}.kbd_brightness_adjust");
        t.set(
            "kbd_brightness_adjust",
            lua.create_function(move |lua, raw: Value| {
                let delta = parse_kbd_brightness_delta(raw, &api)?;
                c.service(ServiceDomain::Compositor).invoke(
                    lua,
                    "kbd_brightness_adjust",
                    serde_json::json!({ "delta": delta }),
                )
            })?,
        )?;
    }
    Ok(())
}

pub(super) fn build_compositor_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = ctx.service(ServiceDomain::Compositor).build_table(
        lua,
        &[
            "snapshot",
            "input_snapshot",
            "monitor_snapshot",
            "workspaces",
            "outputs",
            "windows",
            "active_window",
            "active_layout",
            "switch_workspace",
            "cycle_layout",
            "set_layout",
            "focus_window",
            "close_window",
            "toggle_float",
            "set_monitor",
            "kbd_brightness_get",
            "night_light_get",
            "keybinds",
        ],
        "compositor.changed",
    )?;
    attach_monitor_control_methods(lua, ctx, &t, "shell.compositor")?;
    register_keyboard_layout(lua, ctx, &t)?;
    let c = ctx.clone();
    t.set(
        "on_event",
        lua.create_function(
            move |lua, (event_or_cb, cb_opt): (Value, Option<Function>)| {
                c.require_cap(ExtensionCapability::Compositor, "shell.compositor.on_event")?;
                match event_or_cb {
                    Value::String(ev) => {
                        let topic = format!("compositor.{}", ev.to_str()?);
                        c.subscribe(lua, topic, cb_opt)
                    }
                    Value::Function(cb) => c.subscribe(lua, "compositor.*".to_owned(), Some(cb)),
                    Value::Nil => c.subscribe(lua, "compositor.*".to_owned(), None),
                    other => Err(mlua::Error::RuntimeError(format!(
                        "shell.compositor.on_event expects event name or callback, got {}",
                        other.type_name()
                    ))),
                }
            },
        )?,
    )?;
    Ok(t)
}

pub(super) fn build_monitor_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = ctx.service(ServiceDomain::Compositor).build_table(
        lua,
        &["kbd_brightness_get", "night_light_get"],
        "monitor.changed",
    )?;
    {
        let c = ctx.clone();
        t.set(
            "call",
            lua.create_function(move |lua, (method, params): (String, Option<Value>)| {
                let normalized = if method == "snapshot" {
                    "monitor_snapshot"
                } else {
                    method.as_str()
                };
                let json_params = match params {
                    Some(v) => from_lua_json(lua, v)?,
                    None => serde_json::Value::Null,
                };
                c.service(ServiceDomain::Compositor)
                    .invoke(lua, normalized, json_params)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "snapshot",
            lua.create_function(move |lua, ()| {
                c.service(ServiceDomain::Compositor).invoke(
                    lua,
                    "monitor_snapshot",
                    serde_json::Value::Null,
                )
            })?,
        )?;
    }
    attach_monitor_control_methods(lua, ctx, &t, "shell.monitor")?;
    Ok(t)
}

fn register_keyboard_layout(lua: &Lua, ctx: &ApiContext, t: &Table) -> mlua::Result<()> {
    for &method_name in &["switch_keyboard_layout", "cycle_xkb_layout"] {
        let c = ctx.clone();
        let api = format!("shell.compositor.{method_name}");
        t.set(
            method_name,
            lua.create_function(move |lua, raw: Option<Value>| {
                let params = parse_switch_keyboard_layout_args(raw, &api)?;
                c.service(ServiceDomain::Compositor)
                    .invoke(lua, "switch_keyboard_layout", params)
            })?,
        )?;
    }
    for &method_name in &["set_keyboard_layout", "set_xkb_layout"] {
        let c = ctx.clone();
        let api = format!("shell.compositor.{method_name}");
        t.set(
            method_name,
            lua.create_function(move |lua, raw: Value| {
                let params = parse_set_keyboard_layout_args(raw, &api)?;
                c.service(ServiceDomain::Compositor)
                    .invoke(lua, "set_keyboard_layout", params)
            })?,
        )?;
    }
    Ok(())
}
