// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::time::Duration;

use mlua::{Function, Lua, Table, Value};

use super::arguments::lua_value_to_bytes;
use super::{
    ApiContext, HTTP_TIMEOUT_GRACE_MS, MAX_WIDGET_HTTP_TIMEOUT_MS, MIN_WIDGET_HTTP_TIMEOUT_MS,
    host_err, to_lua_value,
};
use crate::ext_manifest::ExtensionCapability;
use crate::host_bridge::HttpRequest;

pub(super) fn build_fs_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    register_file_contents(lua, ctx, &t)?;
    {
        let c = ctx.clone();
        t.set(
            "exists",
            lua.create_function(move |_, path: String| {
                c.require_cap(ExtensionCapability::Fs, "shell.fs.exists")?;
                c.with_host_io(|| c.host.fs_exists(&c.ext_id, &path))
                    .map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "watch",
            lua.create_function(
                move |lua, (path, topic, cb): (String, Option<String>, Option<Function>)| {
                    c.require_cap(ExtensionCapability::Fs, "shell.fs.watch")?;
                    let resolved_topic = topic.unwrap_or_else(|| format!("fs.changed:{path}"));
                    let watch_id = c
                        .with_host_io(|| c.host.fs_watch(&c.ext_id, &path, &resolved_topic))
                        .map_err(host_err)?;
                    c.subscribe(lua, resolved_topic, cb)?;
                    Ok(watch_id)
                },
            )?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "xdg_paths",
            lua.create_function(move |lua, ()| {
                c.require_cap(ExtensionCapability::Fs, "shell.fs.xdg_paths")?;
                let paths = c.with_host_io(|| c.host.xdg_paths()).map_err(host_err)?;
                to_lua_value(lua, &paths)
            })?,
        )?;
    }
    Ok(t)
}

fn register_file_contents(lua: &Lua, ctx: &ApiContext, t: &Table) -> mlua::Result<()> {
    {
        let c = ctx.clone();
        t.set(
            "read",
            lua.create_function(move |_, path: String| {
                c.require_cap(ExtensionCapability::Fs, "shell.fs.read")?;
                c.with_host_io(|| c.host.fs_read(&c.ext_id, &path))
                    .map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "read_bytes",
            lua.create_function(move |lua, path: String| {
                c.require_cap(ExtensionCapability::Fs, "shell.fs.read_bytes")?;
                let bytes = c
                    .with_host_io(|| c.host.fs_read_bytes(&c.ext_id, &path))
                    .map_err(host_err)?;
                lua.create_buffer(&bytes)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "write_atomic",
            lua.create_function(move |_, (path, data): (String, Value)| {
                c.require_cap(ExtensionCapability::Fs, "shell.fs.write_atomic")?;
                let bytes = lua_value_to_bytes(data, "shell.fs.write_atomic")?;
                c.with_host_io(|| c.host.fs_write_atomic(&c.ext_id, &path, &bytes))
                    .map_err(host_err)
            })?,
        )?;
    }
    Ok(())
}
pub(super) fn extract_env_map(table: Option<Table>) -> mlua::Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    if let Some(t) = table {
        for pair in t.pairs::<String, String>() {
            let (k, v) = pair?;
            out.insert(k, v);
        }
    }
    Ok(out)
}

pub(super) fn build_http_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    {
        let c = ctx.clone();
        t.set(
            "get",
            lua.create_function(move |lua, (url, opts): (String, Option<Table>)| {
                c.require_cap(ExtensionCapability::Http, "shell.http.get")?;
                let headers = extract_env_map(
                    opts.as_ref()
                        .map(|o| o.get::<Option<Table>>("headers"))
                        .transpose()?
                        .flatten(),
                )?;
                let timeout_ms = opts
                    .as_ref()
                    .map(|o| o.get::<Option<u64>>("timeout_ms"))
                    .transpose()?
                    .flatten();
                let bounded_timeout = timeout_ms.map(|ms| {
                    let clamped = ms.clamp(MIN_WIDGET_HTTP_TIMEOUT_MS, MAX_WIDGET_HTTP_TIMEOUT_MS);
                    Duration::from_millis(clamped.saturating_add(HTTP_TIMEOUT_GRACE_MS))
                });
                let resp = c
                    .with_host_io_bounded(bounded_timeout, || {
                        c.host.http_get(
                            &c.ext_id,
                            HttpRequest {
                                url,
                                headers,
                                timeout_ms,
                            },
                        )
                    })
                    .map_err(host_err)?;
                to_lua_value(lua, &resp)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "download_cached",
            lua.create_function(move |_, (url, ttl_secs): (String, Option<u64>)| {
                c.require_cap(ExtensionCapability::Http, "shell.http.download_cached")?;
                c.with_host_io(|| {
                    c.host
                        .http_download_cached(&c.ext_id, &url, ttl_secs.unwrap_or(3600))
                })
                .map_err(host_err)
            })?,
        )?;
    }
    Ok(t)
}
