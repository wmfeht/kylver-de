// SPDX-License-Identifier: MIT

use mlua::{Function, Lua, Table, Value};

use super::arguments::{
    from_lua_json, is_integer, parse_lua_bool, parse_lua_non_empty_string, to_lua_json,
};
use super::{ApiContext, host_err};
use crate::error::HostResult;
use crate::ext_manifest::ExtensionCapability;
use crate::host_bridge::ServiceDomain;

const MAX_NOTIFICATION_HISTORY_LIMIT: usize = 500;

fn parse_lua_notification_id(val: Value, api: &str) -> mlua::Result<u32> {
    match val {
        Value::Integer(i) => {
            if i < 1 {
                return Err(mlua::Error::RuntimeError(format!(
                    "{api} expects positive integer notification id (1..={}), got {i}",
                    u32::MAX
                )));
            }
            u32::try_from(i).map_err(|_| {
                mlua::Error::RuntimeError(format!(
                    "{api} expects notification id in 1..={}, got {i}",
                    u32::MAX
                ))
            })
        }
        Value::Number(n) => {
            if !is_integer(n) || !(1.0..=f64::from(u32::MAX)).contains(&n) {
                return Err(mlua::Error::RuntimeError(format!(
                    "{api} expects positive integer notification id (1..={}), got {n}",
                    u32::MAX
                )));
            }
            Ok(n as u32)
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects positive integer notification id (1..={}), got {}",
            u32::MAX,
            other.type_name()
        ))),
    }
}

fn parse_lua_optional_notification_id(val: Option<Value>, api: &str) -> mlua::Result<Option<u32>> {
    match val {
        None | Some(Value::Nil) => Ok(None),
        Some(other) => parse_lua_notification_id(other, api).map(Some),
    }
}

fn parse_lua_notification_ids(val: Value, api: &str) -> mlua::Result<Vec<u32>> {
    let Value::Table(tbl) = val else {
        return Err(mlua::Error::RuntimeError(format!(
            "{api} expects array of positive integer notification ids, got {}",
            val.type_name()
        )));
    };
    let len = tbl.raw_len();
    if len > MAX_NOTIFICATION_HISTORY_LIMIT {
        return Err(mlua::Error::RuntimeError(format!(
            "{api} accepts at most {MAX_NOTIFICATION_HISTORY_LIMIT} ids, got {len}"
        )));
    }
    let mut ids = Vec::with_capacity(len);
    for idx in 1..=len {
        let item: Value = tbl.raw_get(idx)?;
        ids.push(parse_lua_notification_id(item, api)?);
    }
    Ok(ids)
}

fn parse_lua_history_limit(val: Option<Value>, api: &str) -> mlua::Result<Option<usize>> {
    match val {
        None | Some(Value::Nil) => Ok(None),
        Some(Value::Integer(i)) => {
            if i < 1 {
                return Err(mlua::Error::RuntimeError(format!(
                    "{api} expects positive integer limit (>= 1), got {i}"
                )));
            }
            let clamped = usize::try_from(i)
                .unwrap_or(MAX_NOTIFICATION_HISTORY_LIMIT)
                .min(MAX_NOTIFICATION_HISTORY_LIMIT);
            Ok(Some(clamped))
        }
        Some(Value::Number(n)) => {
            if !is_integer(n) || n < 1.0 {
                return Err(mlua::Error::RuntimeError(format!(
                    "{api} expects positive integer limit (>= 1), got {n}"
                )));
            }
            if n >= MAX_NOTIFICATION_HISTORY_LIMIT as f64 {
                Ok(Some(MAX_NOTIFICATION_HISTORY_LIMIT))
            } else {
                Ok(Some(n as usize))
            }
        }
        Some(other) => Err(mlua::Error::RuntimeError(format!(
            "{api} expects positive integer limit (>= 1), got {}",
            other.type_name()
        ))),
    }
}

pub(super) fn build_notifications_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;

    {
        let c = ctx.clone();
        t.set(
            "call",
            lua.create_function(move |lua, (method, params): (Value, Option<Value>)| {
                c.require_cap(
                    ExtensionCapability::Notifications,
                    "shell.notifications.call",
                )?;
                let method_name =
                    parse_lua_non_empty_string(method, "method", "shell.notifications.call")?;
                let json_params = match params {
                    Some(v) => from_lua_json(lua, v)?,
                    None => serde_json::Value::Null,
                };
                c.service(ServiceDomain::Notifications)
                    .invoke(lua, &method_name, json_params)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "on_change",
            lua.create_function(move |lua, cb: Option<Value>| {
                c.require_cap(
                    ExtensionCapability::Notifications,
                    "shell.notifications.on_change",
                )?;
                let callback = match cb {
                    None | Some(Value::Nil) => None,
                    Some(Value::Function(f)) => Some(f),
                    Some(other) => {
                        return Err(mlua::Error::RuntimeError(format!(
                            "shell.notifications.on_change expects optional callback function, got {}",
                            other.type_name()
                        )));
                    }
                };
                c.subscribe(lua, "notifications.changed".to_owned(), callback)
            })?,
        )?;
    }
    register_queries(lua, ctx, &t)?;
    register_dnd(lua, ctx, &t)?;
    register_dismissal(lua, ctx, &t)?;
    register_actions(lua, ctx, &t)?;
    register_history(lua, ctx, &t)?;
    register_app_controls(lua, ctx, &t)?;

    Ok(t)
}

fn register_queries(lua: &Lua, ctx: &ApiContext, t: &Table) -> mlua::Result<()> {
    {
        let c = ctx.clone();
        t.set(
            "status",
            lua.create_function(move |lua, ()| {
                c.require_cap(
                    ExtensionCapability::Notifications,
                    "shell.notifications.status",
                )?;
                let res = c
                    .with_host_io(|| c.host.notifications_status(&c.ext_id))
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "list_active",
            lua.create_function(move |lua, ()| {
                c.require_cap(
                    ExtensionCapability::Notifications,
                    "shell.notifications.list_active",
                )?;
                let res = c
                    .with_host_io(|| c.host.notifications_list_active(&c.ext_id))
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "list_history",
            lua.create_function(move |lua, limit: Option<Value>| {
                c.require_cap(
                    ExtensionCapability::Notifications,
                    "shell.notifications.list_history",
                )?;
                let parsed_limit =
                    parse_lua_history_limit(limit, "shell.notifications.list_history")?;
                let res = c
                    .with_host_io(|| c.host.notifications_list_history(&c.ext_id, parsed_limit))
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    Ok(())
}

fn notification_command<R: mlua::IntoLuaMulti + 'static>(
    lua: &Lua,
    ctx: &ApiContext,
    api: &'static str,
    run: fn(&ApiContext) -> HostResult<R>,
) -> mlua::Result<Function> {
    let c = ctx.clone();
    lua.create_function(move |_, ()| {
        c.require_cap(ExtensionCapability::Notifications, api)?;
        c.with_host_io(|| run(&c)).map_err(host_err)
    })
}

fn register_dnd(lua: &Lua, ctx: &ApiContext, t: &Table) -> mlua::Result<()> {
    t.set(
        "is_dnd",
        notification_command(lua, ctx, "shell.notifications.is_dnd", |c| {
            c.host.notifications_is_dnd(&c.ext_id)
        })?,
    )?;
    {
        let c = ctx.clone();
        t.set(
            "set_dnd",
            lua.create_function(move |_, enabled: Value| {
                c.require_cap(
                    ExtensionCapability::Notifications,
                    "shell.notifications.set_dnd",
                )?;
                let flag = parse_lua_bool(enabled, "enabled", "shell.notifications.set_dnd")?;
                c.with_host_io(|| c.host.notifications_set_dnd(&c.ext_id, flag))
                    .map_err(host_err)
            })?,
        )?;
    }
    t.set(
        "toggle_dnd",
        notification_command(lua, ctx, "shell.notifications.toggle_dnd", |c| {
            c.host.notifications_toggle_dnd(&c.ext_id)
        })?,
    )?;
    Ok(())
}

fn register_dismissal(lua: &Lua, ctx: &ApiContext, t: &Table) -> mlua::Result<()> {
    {
        let c = ctx.clone();
        t.set(
            "dismiss",
            lua.create_function(move |_, id: Option<Value>| {
                c.require_cap(
                    ExtensionCapability::Notifications,
                    "shell.notifications.dismiss",
                )?;
                let parsed_id =
                    parse_lua_optional_notification_id(id, "shell.notifications.dismiss")?;
                c.with_host_io(|| c.host.notifications_dismiss(&c.ext_id, parsed_id))
                    .map_err(host_err)
            })?,
        )?;
    }
    t.set(
        "dismiss_all",
        notification_command(lua, ctx, "shell.notifications.dismiss_all", |c| {
            c.host.notifications_dismiss_all(&c.ext_id)
        })?,
    )?;
    Ok(())
}

fn register_actions(lua: &Lua, ctx: &ApiContext, t: &Table) -> mlua::Result<()> {
    {
        let c = ctx.clone();
        t.set(
            "invoke",
            lua.create_function(move |_, id: Option<Value>| {
                c.require_cap(
                    ExtensionCapability::Notifications,
                    "shell.notifications.invoke",
                )?;
                let parsed_id =
                    parse_lua_optional_notification_id(id, "shell.notifications.invoke")?;
                c.with_host_io(|| c.host.notifications_invoke(&c.ext_id, parsed_id))
                    .map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "invoke_action",
            lua.create_function(move |_, (id, key): (Value, Value)| {
                c.require_cap(
                    ExtensionCapability::Notifications,
                    "shell.notifications.invoke_action",
                )?;
                let parsed_id = parse_lua_notification_id(id, "shell.notifications.invoke_action")?;
                let parsed_key =
                    parse_lua_non_empty_string(key, "key", "shell.notifications.invoke_action")?;
                c.with_host_io(|| {
                    c.host
                        .notifications_invoke_action(&c.ext_id, parsed_id, &parsed_key)
                })
                .map_err(host_err)
            })?,
        )?;
    }
    Ok(())
}

fn register_history(lua: &Lua, ctx: &ApiContext, t: &Table) -> mlua::Result<()> {
    {
        let c = ctx.clone();
        t.set(
            "mark_read",
            lua.create_function(move |_, id: Value| {
                const API: &str = "shell.notifications.mark_read";
                c.require_cap(ExtensionCapability::Notifications, API)?;
                let parsed_id = parse_lua_notification_id(id, API)?;
                c.with_host_io(|| c.host.notifications_mark_read(&c.ext_id, parsed_id))
                    .map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "mark_read_ids",
            lua.create_function(move |_, ids: Value| {
                const API: &str = "shell.notifications.mark_read_ids";
                c.require_cap(ExtensionCapability::Notifications, API)?;
                let parsed_ids = parse_lua_notification_ids(ids, API)?;
                c.with_host_io(|| c.host.notifications_mark_read_ids(&c.ext_id, &parsed_ids))
                    .map_err(host_err)
            })?,
        )?;
    }
    t.set(
        "mark_all_read",
        notification_command(lua, ctx, "shell.notifications.mark_all_read", |c| {
            c.host.notifications_mark_all_read(&c.ext_id)
        })?,
    )?;
    let c = ctx.clone();
    t.set(
        "remove_history",
        lua.create_function(move |_, id: Value| {
            const API: &str = "shell.notifications.remove_history";
            c.require_cap(ExtensionCapability::Notifications, API)?;
            let parsed_id = parse_lua_notification_id(id, API)?;
            c.with_host_io(|| c.host.notifications_remove_history(&c.ext_id, parsed_id))
                .map_err(host_err)
        })?,
    )?;
    t.set(
        "clear_history",
        notification_command(lua, ctx, "shell.notifications.clear_history", |c| {
            c.host.notifications_clear_history(&c.ext_id)
        })?,
    )?;
    Ok(())
}

fn register_app_controls(lua: &Lua, ctx: &ApiContext, t: &Table) -> mlua::Result<()> {
    {
        let c = ctx.clone();
        t.set(
            "set_app_muted",
            lua.create_function(move |_, (app_name, muted): (Value, Value)| {
                c.require_cap(
                    ExtensionCapability::Notifications,
                    "shell.notifications.set_app_muted",
                )?;
                let parsed_app = parse_lua_non_empty_string(
                    app_name,
                    "app_name",
                    "shell.notifications.set_app_muted",
                )?;
                let parsed_muted =
                    parse_lua_bool(muted, "muted", "shell.notifications.set_app_muted")?;
                c.with_host_io(|| {
                    c.host
                        .notifications_set_app_muted(&c.ext_id, &parsed_app, parsed_muted)
                })
                .map_err(host_err)
            })?,
        )?;
    }
    t.set(
        "send_test",
        notification_command(lua, ctx, "shell.notifications.send_test", |c| {
            c.host.notifications_send_test(&c.ext_id)
        })?,
    )?;
    Ok(())
}
