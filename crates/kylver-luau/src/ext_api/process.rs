// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::time::Duration;

use mlua::{Function, Lua, Table, Value};

use super::{
    ApiContext, MAX_WIDGET_PROCESS_TIMEOUT_MS, PROCESS_REAP_GRACE_MS, host_err, to_lua_value,
};
use crate::ext_manifest::ExtensionCapability;
use crate::host_bridge::{ProcessRunRequest, ProcessSpawnRequest};

use super::io::extract_env_map;

fn extract_string_list(table: Option<Table>) -> mlua::Result<Vec<String>> {
    let mut out = Vec::new();
    if let Some(t) = table {
        for i in 1..=t.raw_len() {
            let s: String = t.raw_get(i)?;
            out.push(s);
        }
    }
    Ok(out)
}

struct ProcessOptions<'a> {
    command: Option<&'a Table>,
    fallback: Option<&'a Table>,
}

impl ProcessOptions<'_> {
    fn get<T: mlua::FromLua>(&self, key: &str) -> mlua::Result<Option<T>> {
        for table in [self.command, self.fallback].into_iter().flatten() {
            if let Some(value) = table.get::<Option<T>>(key)? {
                return Ok(Some(value));
            }
        }
        Ok(None)
    }
}

fn command(tbl: &Table, api_name: &str) -> mlua::Result<(String, Vec<String>)> {
    if let Some(program) = tbl.get::<Option<String>>("program")? {
        return Ok((program, extract_string_list(tbl.get("args")?)?));
    }
    let mut argv = extract_string_list(Some(tbl.clone()))?.into_iter();
    let program = argv.next().ok_or_else(|| {
        mlua::Error::RuntimeError(format!("{api_name} requires a non-empty command"))
    })?;
    Ok((program, argv.collect()))
}

fn command_error(api_name: &str, other: &Value) -> mlua::Error {
    mlua::Error::RuntimeError(format!(
        "{api_name} expects program string or table, got {}",
        other.type_name()
    ))
}

type ProcessArgs = (Value, Option<Table>, Option<Table>);

fn run_program(
    prog: mlua::String,
    args_opt: Option<Table>,
    opts_opt: Option<Table>,
) -> mlua::Result<ProcessRunRequest> {
    let opts = ProcessOptions {
        command: None,
        fallback: opts_opt.as_ref(),
    };
    let stdin = opts.get("stdin")?;
    let timeout_ms = opts.get("timeout_ms")?;
    let cwd = opts.get("cwd")?;
    let env = extract_env_map(opts.get("env")?)?;
    Ok(ProcessRunRequest {
        program: prog.to_str()?.to_owned(),
        args: extract_string_list(args_opt)?,
        stdin,
        timeout_ms,
        cwd,
        env,
    })
}

fn run_from_table(tbl: &Table, fallback: Option<&Table>) -> mlua::Result<ProcessRunRequest> {
    let opts = ProcessOptions {
        command: Some(tbl),
        fallback,
    };
    let (program, args) = command(tbl, "shell.process.run")?;
    let stdin = opts.get("stdin")?;
    let timeout_ms = opts.get("timeout_ms")?;
    let cwd = opts.get("cwd")?;
    let env_tbl = opts.get("env")?;
    Ok(ProcessRunRequest {
        program,
        args,
        stdin,
        timeout_ms,
        cwd,
        env: extract_env_map(env_tbl)?,
    })
}

fn spawn_program(
    prog: mlua::String,
    args_opt: Option<Table>,
    opts: Option<&Table>,
    detached_default: bool,
) -> mlua::Result<ProcessSpawnRequest> {
    let opts = ProcessOptions {
        command: None,
        fallback: opts,
    };
    let cwd = opts.get("cwd")?;
    let line_topic = opts.get("topic")?;
    let env = extract_env_map(opts.get("env")?)?;
    Ok(ProcessSpawnRequest {
        program: prog.to_str()?.to_owned(),
        args: extract_string_list(args_opt)?,
        detached: detached_default,
        cwd,
        env,
        line_topic,
    })
}

fn spawn_from_table(
    tbl: &Table,
    fallback: Option<&Table>,
    detached_default: bool,
    api_name: &str,
) -> mlua::Result<ProcessSpawnRequest> {
    let opts = ProcessOptions {
        command: Some(tbl),
        fallback,
    };
    let (program, args) = command(tbl, api_name)?;
    let detached = opts.get("detached")?.unwrap_or(detached_default);
    let cwd = opts.get("cwd")?;
    let env_tbl = opts.get("env")?;
    let line_topic = opts.get("topic")?;
    Ok(ProcessSpawnRequest {
        program,
        args,
        detached,
        cwd,
        env: extract_env_map(env_tbl)?,
        line_topic,
    })
}

pub(super) fn build_process_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    {
        let c = ctx.clone();
        t.set(
            "run",
            lua.create_function(move |lua, args: ProcessArgs| {
                c.require_cap(ExtensionCapability::Process, "shell.process.run")?;
                let (cmd, args, opts) = args;
                let req = match cmd {
                    Value::String(prog) => run_program(prog, args, opts)?,
                    Value::Table(tbl) => run_from_table(&tbl, opts.as_ref().or(args.as_ref()))?,
                    other => return Err(command_error("shell.process.run", &other)),
                };
                let bounded_timeout = req.timeout_ms.map(|ms| {
                    let clamped = ms.clamp(1, MAX_WIDGET_PROCESS_TIMEOUT_MS);
                    Duration::from_millis(clamped.saturating_add(PROCESS_REAP_GRACE_MS))
                });
                let out = c
                    .with_host_io_bounded(bounded_timeout, || c.host.process_run(&c.ext_id, req))
                    .map_err(host_err)?;
                to_lua_value(lua, &out)
            })?,
        )?;
    }

    t.set("spawn", spawn_fn(lua, ctx, false, "shell.process.spawn")?)?;
    t.set(
        "spawn_detached",
        spawn_fn(lua, ctx, true, "shell.process.spawn_detached")?,
    )?;
    register_watch_lines(lua, ctx, &t)?;
    Ok(t)
}

fn spawn_fn(
    lua: &Lua,
    ctx: &ApiContext,
    detached_default: bool,
    api_name: &'static str,
) -> mlua::Result<Function> {
    let c = ctx.clone();
    lua.create_function(move |lua, args: ProcessArgs| {
        c.require_cap(ExtensionCapability::Process, api_name)?;
        let (cmd, args, opts) = args;
        let req = match cmd {
            Value::String(prog) => spawn_program(prog, args, opts.as_ref(), detached_default)?,
            Value::Table(tbl) => spawn_from_table(
                &tbl,
                opts.as_ref().or(args.as_ref()),
                detached_default,
                api_name,
            )?,
            other => return Err(command_error(api_name, &other)),
        };
        let subscribe_topic = req.line_topic.clone();
        let pid = c
            .with_host_io(|| c.host.process_spawn(&c.ext_id, req))
            .map_err(host_err)?;
        if let Some(topic) = subscribe_topic {
            c.subscribe(lua, topic, None)?;
        }
        Ok(pid)
    })
}

fn register_watch_lines(lua: &Lua, ctx: &ApiContext, t: &Table) -> mlua::Result<()> {
    {
        let c = ctx.clone();
        t.set(
            "watch_lines",
            lua.create_function(
                move |lua,
                      (program, args, topic, cb): (
                    String,
                    Option<Table>,
                    String,
                    Option<Function>,
                )| {
                    c.require_cap(ExtensionCapability::Process, "shell.process.watch_lines")?;
                    let req = ProcessSpawnRequest {
                        program,
                        args: extract_string_list(args)?,
                        detached: false,
                        cwd: None,
                        env: BTreeMap::new(),
                        line_topic: Some(topic.clone()),
                    };
                    let pid = c
                        .with_host_io(|| c.host.process_spawn(&c.ext_id, req))
                        .map_err(host_err)?;
                    c.subscribe(lua, topic, cb)?;
                    Ok(pid)
                },
            )?,
        )?;
    }
    Ok(())
}
