// SPDX-License-Identifier: MIT

use mlua::{Lua, Table, Value};

use super::arguments::lua_value_to_bytes;
use super::{ApiContext, host_err};
use crate::ext_manifest::ExtensionCapability;

pub(super) fn build_socket_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let socket = lua.create_table()?;

    socket.set("tcp", build_tcp(lua, ctx)?)?;
    socket.set("unix", build_unix(lua, ctx)?)?;
    // Convenience connect aliases
    {
        let c = ctx.clone();
        socket.set(
            "tcp_connect",
            lua.create_function(move |_, (host, port, opts): (String, u16, Option<Table>)| {
                c.require_cap(ExtensionCapability::SocketTcp, "shell.socket.tcp_connect")?;
                let nodelay = opts
                    .as_ref()
                    .map(|o| o.get::<Option<bool>>("nodelay"))
                    .transpose()?
                    .flatten()
                    .unwrap_or(true);
                c.with_host_io(|| c.host.socket_tcp_connect(&c.ext_id, &host, port, nodelay))
                    .map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        socket.set(
            "unix_connect",
            lua.create_function(move |_, path: String| {
                c.require_cap(ExtensionCapability::SocketUnix, "shell.socket.unix_connect")?;
                c.with_host_io(|| c.host.socket_unix_connect(&c.ext_id, &path))
                    .map_err(host_err)
            })?,
        )?;
    }

    Ok(socket)
}

fn build_tcp(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let tcp = lua.create_table()?;
    {
        let c = ctx.clone();
        tcp.set(
            "connect",
            lua.create_function(move |_, (host, port, opts): (String, u16, Option<Table>)| {
                c.require_cap(ExtensionCapability::SocketTcp, "shell.socket.tcp.connect")?;
                let nodelay = opts
                    .as_ref()
                    .map(|o| o.get::<Option<bool>>("nodelay"))
                    .transpose()?
                    .flatten()
                    .unwrap_or(true);
                c.with_host_io(|| c.host.socket_tcp_connect(&c.ext_id, &host, port, nodelay))
                    .map_err(host_err)
            })?,
        )?;
    }
    for fn_name in ["send_bytes", "send"] {
        let c = ctx.clone();
        let api = format!("shell.socket.tcp.{fn_name}");
        tcp.set(
            fn_name,
            lua.create_function(move |_, (handle, data): (String, Value)| {
                c.require_cap(ExtensionCapability::SocketTcp, &api)?;
                let bytes = lua_value_to_bytes(data, &api)?;
                c.with_host_io(|| c.host.socket_tcp_send_bytes(&c.ext_id, &handle, &bytes))
                    .map_err(host_err)
            })?,
        )?;
    }
    for fn_name in ["recv_bytes", "recv"] {
        let c = ctx.clone();
        let api = format!("shell.socket.tcp.{fn_name}");
        tcp.set(
            fn_name,
            lua.create_function(
                move |lua, (handle, max_bytes, timeout_ms): (String, Option<usize>, Option<u64>)| {
                    c.require_cap(ExtensionCapability::SocketTcp, &api)?;
                    let bytes = c
                        .with_host_io(|| {
                            c.host.socket_tcp_recv_bytes(
                                &c.ext_id,
                                &handle,
                                max_bytes.unwrap_or(65_536),
                                timeout_ms,
                            )
                        })
                        .map_err(host_err)?;
                    lua.create_buffer(&bytes)
                },
            )?,
        )?;
    }
    {
        let c = ctx.clone();
        tcp.set(
            "close",
            lua.create_function(move |_, handle: String| {
                c.require_cap(ExtensionCapability::SocketTcp, "shell.socket.tcp.close")?;
                c.host
                    .socket_tcp_close(&c.ext_id, &handle)
                    .map_err(host_err)
            })?,
        )?;
    }
    Ok(tcp)
}

fn build_unix(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let unix = lua.create_table()?;
    {
        let c = ctx.clone();
        unix.set(
            "connect",
            lua.create_function(move |_, path: String| {
                c.require_cap(ExtensionCapability::SocketUnix, "shell.socket.unix.connect")?;
                c.with_host_io(|| c.host.socket_unix_connect(&c.ext_id, &path))
                    .map_err(host_err)
            })?,
        )?;
    }
    for fn_name in ["send_bytes", "send"] {
        let c = ctx.clone();
        let api = format!("shell.socket.unix.{fn_name}");
        unix.set(
            fn_name,
            lua.create_function(move |_, (handle, data): (String, Value)| {
                c.require_cap(ExtensionCapability::SocketUnix, &api)?;
                let bytes = lua_value_to_bytes(data, &api)?;
                c.with_host_io(|| c.host.socket_unix_send_bytes(&c.ext_id, &handle, &bytes))
                    .map_err(host_err)
            })?,
        )?;
    }
    for fn_name in ["recv_bytes", "recv"] {
        let c = ctx.clone();
        let api = format!("shell.socket.unix.{fn_name}");
        unix.set(
            fn_name,
            lua.create_function(
                move |lua, (handle, max_bytes, timeout_ms): (String, Option<usize>, Option<u64>)| {
                    c.require_cap(ExtensionCapability::SocketUnix, &api)?;
                    let bytes = c
                        .with_host_io(|| {
                            c.host.socket_unix_recv_bytes(
                                &c.ext_id,
                                &handle,
                                max_bytes.unwrap_or(65_536),
                                timeout_ms,
                            )
                        })
                        .map_err(host_err)?;
                    lua.create_buffer(&bytes)
                },
            )?,
        )?;
    }
    {
        let c = ctx.clone();
        unix.set(
            "close",
            lua.create_function(move |_, handle: String| {
                c.require_cap(ExtensionCapability::SocketUnix, "shell.socket.unix.close")?;
                c.host
                    .socket_unix_close(&c.ext_id, &handle)
                    .map_err(host_err)
            })?,
        )?;
    }
    Ok(unix)
}
