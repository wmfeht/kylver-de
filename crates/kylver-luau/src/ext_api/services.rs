// SPDX-License-Identifier: MIT

use mlua::{Function, Lua, Table, Value};

use super::ApiContext;
use super::arguments::{
    parse_lua_bool, parse_lua_non_empty_string, parse_lua_strict_i64, parse_lua_strict_non_neg_i64,
    parse_lua_strict_u32,
};
use crate::ext_manifest::ExtensionCapability;
use crate::host_bridge::ServiceDomain;

fn parse_session_action_args(
    first: Value,
    second: Option<Value>,
    api: &str,
) -> mlua::Result<serde_json::Value> {
    let (raw_action, skip_val) = match first {
        Value::String(s) => (s.to_str()?.to_owned(), second.unwrap_or(Value::Nil)),
        Value::Table(tbl) => {
            let act_val: Value = tbl.get("action")?;
            let act = match act_val {
                Value::String(s) => s.to_str()?.to_owned(),
                other => {
                    return Err(mlua::Error::RuntimeError(format!(
                        "{api} expects string `action`, got {}",
                        other.type_name()
                    )));
                }
            };
            let skip: Value = tbl.get("skip_confirm")?;
            (act, skip)
        }
        other => {
            return Err(mlua::Error::RuntimeError(format!(
                "{api} expects string `action` or options table, got {}",
                other.type_name()
            )));
        }
    };

    let canonical = match raw_action.trim().to_ascii_lowercase().as_str() {
        "lock" => "lock",
        "logout" => "logout",
        "suspend" => "suspend",
        "reboot" => "reboot",
        "shutdown" | "poweroff" => "shutdown",
        _ => {
            return Err(mlua::Error::RuntimeError(format!(
                "{api} unsupported session action `{raw_action}` (expected lock, logout, suspend, reboot, or shutdown)"
            )));
        }
    };

    let skip_confirm = match skip_val {
        Value::Nil => false,
        Value::Boolean(b) => b,
        other => {
            return Err(mlua::Error::RuntimeError(format!(
                "{api} expects optional boolean `skip_confirm`, got {}",
                other.type_name()
            )));
        }
    };

    Ok(serde_json::json!({
        "action": canonical,
        "skip_confirm": skip_confirm,
    }))
}

pub(super) fn build_capture_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = ctx.service(ServiceDomain::Capture).build_table(
        lua,
        &[
            "status",
            "open_overlay",
            "close_overlay",
            "screenshot",
            "record_start",
            "record_stop",
            "record_toggle",
            "recent",
            "open_path",
            "open_folder",
        ],
        "capture.changed",
    )?;
    let c = ctx.clone();
    t.set(
        "on_event",
        lua.create_function(move |lua, cb: Option<Function>| {
            c.require_cap(ExtensionCapability::Capture, "shell.capture.on_event")?;
            c.subscribe(lua, "capture.event".to_owned(), cb)
        })?,
    )?;
    Ok(t)
}

pub(super) fn build_clock_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    const METHODS: &[&str] = &["now", "format"];
    ctx.service(ServiceDomain::Clock)
        .build_table(lua, METHODS, "clock.changed")
}

pub(super) fn build_launcher_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = ctx.service(ServiceDomain::Launcher).build_table(
        lua,
        &["toggle", "summon", "close", "settings", "is_visible"],
        "launcher.visibility",
    )?;
    let c = ctx.clone();
    t.set(
        "on_visibility_change",
        lua.create_function(move |lua, cb: Option<Function>| {
            c.require_cap(
                ExtensionCapability::Launcher,
                "shell.launcher.on_visibility_change",
            )?;
            c.subscribe(lua, "launcher.visibility".to_owned(), cb)
        })?,
    )?;
    Ok(t)
}

pub(super) fn build_tray_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    const METHODS: &[&str] = &[
        "items",
        "activate",
        "secondary_activate",
        "scroll",
        "open_dbusmenu",
        "click_menu_item",
        "context_menu_fallback",
    ];
    ctx.service(ServiceDomain::Tray)
        .build_table(lua, METHODS, "tray.changed")
}

fn first_field(tbl: &Table, keys: &[&'static str]) -> mlua::Result<Option<(&'static str, Value)>> {
    for &key in keys {
        let value: Value = tbl.get(key)?;
        if !matches!(value, Value::Nil) {
            return Ok(Some((key, value)));
        }
    }
    Ok(None)
}

enum MediaTime {
    Offset,
    Position,
}

impl MediaTime {
    fn parse(&self, raw: Value, api: &str) -> mlua::Result<i64> {
        let parse = |value: &Value| match self {
            Self::Offset => parse_lua_strict_i64(value, api),
            Self::Position => parse_lua_strict_non_neg_i64(value, api),
        };
        let Value::Table(tbl) = raw else {
            return parse(&raw);
        };
        let (keys, required): (&[&str], _) = match self {
            Self::Offset => (
                &["offset_us", "offset", "delta_us", "delta"],
                "finite 64-bit integer `offset_us`",
            ),
            Self::Position => (
                &["position_us", "position"],
                "non-negative finite 64-bit integer `position_us`",
            ),
        };
        let (_, value) = first_field(&tbl, keys)?
            .ok_or_else(|| mlua::Error::RuntimeError(format!("{api} requires {required}")))?;
        parse(&value)
    }
}

enum NamedTarget {
    Vpn,
    InputMethod,
}

impl NamedTarget {
    fn parse(&self, raw: Value, api: &str) -> mlua::Result<String> {
        match raw {
            Value::String(_) => {
                let field = match self {
                    Self::Vpn => "uuid_or_name",
                    Self::InputMethod => "name",
                };
                parse_lua_non_empty_string(raw, field, api)
            }
            Value::Table(tbl) => {
                let (keys, required): (&[&str], _) = match self {
                    Self::Vpn => (
                        &["uuid", "name", "id", "vpn"],
                        "non-empty string `uuid` or `name`",
                    ),
                    Self::InputMethod => {
                        (&["im_name", "im", "name"], "non-empty input method name")
                    }
                };
                let (key, value) = first_field(&tbl, keys)?.ok_or_else(|| {
                    mlua::Error::RuntimeError(format!("{api} requires {required}"))
                })?;
                parse_lua_non_empty_string(value, key, api)
            }
            other => {
                let target = match self {
                    Self::Vpn => "string VPN uuid/name",
                    Self::InputMethod => "input method name",
                };
                Err(mlua::Error::RuntimeError(format!(
                    "{api} expects non-empty {target} or table, got {}",
                    other.type_name()
                )))
            }
        }
    }
}

fn parse_charge_limit_percent(val: &Value, api: &str) -> mlua::Result<u8> {
    let pct = parse_lua_strict_u32(val, api)?;
    if !(50..=95).contains(&pct) {
        return Err(mlua::Error::RuntimeError(format!(
            "{api} expects charge limit percent in 50..=95, got {pct}"
        )));
    }
    Ok(pct as u8)
}

fn parse_charge_limit_args(
    first: Value,
    second: Option<Value>,
    api: &str,
) -> mlua::Result<serde_json::Value> {
    match first {
        Value::Boolean(enabled) => match second {
            None | Some(Value::Nil) => Ok(serde_json::json!([enabled])),
            Some(pct_val) => {
                let pct = parse_charge_limit_percent(&pct_val, api)?;
                Ok(serde_json::json!([enabled, pct]))
            }
        },
        Value::Table(tbl) => {
            let enabled_val: Value = tbl.get("enabled")?;
            let enabled = parse_lua_bool(enabled_val, "enabled", api)?;
            let pct_val: Value = tbl.get("percent")?;
            if matches!(pct_val, Value::Nil) {
                Ok(serde_json::json!({ "enabled": enabled }))
            } else {
                let pct = parse_charge_limit_percent(&pct_val, api)?;
                Ok(serde_json::json!({ "enabled": enabled, "percent": pct }))
            }
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects boolean `enabled` or options table, got {}",
            other.type_name()
        ))),
    }
}

pub(super) fn build_media_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = ctx.service(ServiceDomain::Media).build_table(
        lua,
        &[
            "players",
            "active",
            "select",
            "play_pause",
            "play",
            "pause",
            "next",
            "previous",
            "refresh_position",
        ],
        "media.changed",
    )?;
    {
        let c = ctx.clone();
        t.set(
            "seek",
            lua.create_function(move |lua, raw: Value| {
                c.require_cap(ExtensionCapability::Media, "shell.media.seek")?;
                let offset_us = MediaTime::Offset.parse(raw, "shell.media.seek")?;
                c.service(ServiceDomain::Media).invoke(
                    lua,
                    "seek",
                    serde_json::json!({ "offset_us": offset_us }),
                )
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "set_position",
            lua.create_function(move |lua, raw: Value| {
                c.require_cap(ExtensionCapability::Media, "shell.media.set_position")?;
                let position_us = MediaTime::Position.parse(raw, "shell.media.set_position")?;
                c.service(ServiceDomain::Media).invoke(
                    lua,
                    "set_position",
                    serde_json::json!({ "position_us": position_us }),
                )
            })?,
        )?;
    }
    Ok(t)
}

pub(super) fn build_network_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = ctx.service(ServiceDomain::Network).build_table(
        lua,
        &[
            "status",
            "wifi_list",
            "vpn_list",
            "scan",
            "connect",
            "disconnect",
            "forget",
            "set_radio",
            "stats",
        ],
        "network.changed",
    )?;
    for &method in &["vpn_connect", "vpn_disconnect"] {
        let c = ctx.clone();
        let api = format!("shell.network.{method}");
        t.set(
            method,
            lua.create_function(move |lua, raw: Value| {
                c.require_cap(ExtensionCapability::Network, &api)?;
                let target = NamedTarget::Vpn.parse(raw, &api)?;
                c.service(ServiceDomain::Network).invoke(
                    lua,
                    method,
                    serde_json::json!({ "uuid": target }),
                )
            })?,
        )?;
    }
    let c = ctx.clone();
    t.set(
        "on_connectivity",
        lua.create_function(move |lua, cb: Option<Function>| {
            c.require_cap(
                ExtensionCapability::Network,
                "shell.network.on_connectivity",
            )?;
            c.subscribe(lua, "network.connectivity".to_owned(), cb)
        })?,
    )?;
    Ok(t)
}

pub(super) fn build_power_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = ctx.service(ServiceDomain::Power).build_table(
        lua,
        &[
            "state",
            "capabilities",
            "top_up_once",
            "cancel_top_up",
            "profiles",
            "active_profile",
            "set_profile",
        ],
        "power.changed",
    )?;
    {
        let c = ctx.clone();
        t.set(
            "set_charge_limit",
            lua.create_function(move |lua, (first, second): (Value, Option<Value>)| {
                c.require_cap(ExtensionCapability::Power, "shell.power.set_charge_limit")?;
                let params =
                    parse_charge_limit_args(first, second, "shell.power.set_charge_limit")?;
                c.service(ServiceDomain::Power)
                    .invoke(lua, "set_charge_limit", params)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "session_action",
            lua.create_function(move |lua, (first, second): (Value, Option<Value>)| {
                let params =
                    parse_session_action_args(first, second, "shell.power.session_action")?;
                c.service(ServiceDomain::Power)
                    .invoke(lua, "session_action", params)
            })?,
        )?;
    }
    Ok(t)
}

pub(super) fn build_pipewire_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    const METHODS: &[&str] = &[
        "nodes",
        "peak_level",
        "state",
        "snapshot",
        "audio_status",
        "sinks",
        "sources",
        "streams",
        "set_default_sink",
        "set_default_source",
        "set_volume",
        "set_muted",
        "toggle_mute",
        "set_stream_volume",
        "set_stream_muted",
    ];
    ctx.service(ServiceDomain::PipeWire)
        .build_table(lua, METHODS, "pipewire.changed")
}

pub(super) fn build_idle_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    const METHODS: &[&str] = &[
        "status",
        "is_inhibited",
        "set_inhibited",
        "set_stay_awake",
        "toggle",
        "toggle_stay_awake",
        "monitor_status",
        "set_enabled",
        "toggle_enabled",
        "set_config",
    ];
    ctx.service(ServiceDomain::Idle)
        .build_table(lua, METHODS, "idle.changed")
}

pub(super) fn build_fcitx5_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = ctx.service(ServiceDomain::Fcitx5).build_table(
        lua,
        &["state", "status", "cycle", "toggle", "set_current_im"],
        "fcitx5.changed",
    )?;
    {
        let c = ctx.clone();
        t.set(
            "set_im",
            lua.create_function(move |lua, raw: Value| {
                c.require_cap(ExtensionCapability::Fcitx5, "shell.fcitx5.set_im")?;
                let name = NamedTarget::InputMethod.parse(raw, "shell.fcitx5.set_im")?;
                c.service(ServiceDomain::Fcitx5).invoke(
                    lua,
                    "set_current_im",
                    serde_json::json!(name),
                )
            })?,
        )?;
    }
    Ok(t)
}

pub(super) fn build_bluetooth_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    const METHODS: &[&str] = &[
        "status",
        "set_powered",
        "set_discovery",
        "connect",
        "disconnect",
        "pair",
        "remove",
        "set_trusted",
    ];
    let t = ctx
        .service(ServiceDomain::Bluetooth)
        .build_table(lua, METHODS, "bluetooth.changed")?;
    let c = ctx.clone();
    t.set(
        "on_error",
        lua.create_function(move |lua, cb: Option<Function>| {
            c.require_cap(ExtensionCapability::Bluetooth, "shell.bluetooth.on_error")?;
            c.subscribe(lua, "bluetooth.error".to_owned(), cb)
        })?,
    )?;
    Ok(t)
}

pub(super) fn build_polkit_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    const METHODS: &[&str] = &[
        "snapshot",
        "state",
        "status",
        "active",
        "queue",
        "respond",
        "submit",
        "retry",
        "cancel",
        "select_identity",
        "unlock_drive",
    ];
    ctx.service(ServiceDomain::Polkit)
        .build_table(lua, METHODS, "polkit.changed")
}

pub(super) fn build_portal_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    const METHODS: &[&str] = &["snapshot", "active", "confirm", "cancel"];
    ctx.service(ServiceDomain::Portal)
        .build_table(lua, METHODS, "portal.changed")
}

pub(super) fn build_lock_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    const METHODS: &[&str] = &["status", "is_locked", "lock"];
    ctx.service(ServiceDomain::Lock)
        .build_table(lua, METHODS, "lock.changed")
}
