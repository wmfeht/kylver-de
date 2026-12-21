// SPDX-License-Identifier: MIT

use mlua::{Lua, Table, Value};

use super::arguments::{from_lua_json, to_lua_json};
use super::{ApiContext, host_err};
use crate::ext_manifest::ExtensionCapability;
use crate::host_bridge::{OverlayInputMode, UiCommand};

pub(super) fn build_ui_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;

    register_panels(lua, ctx, &t)?;
    register_modals(lua, ctx, &t)?;
    register_overlay(lua, ctx, &t)?;
    register_tooltips(lua, ctx, &t)?;
    {
        let c = ctx.clone();
        t.set(
            "open_settings",
            lua.create_function(move |lua, page: Option<String>| {
                c.require_cap(ExtensionCapability::Ui, "shell.ui.open_settings")?;
                let payload = match page {
                    Some(p) if !p.trim().is_empty() => serde_json::json!({ "page": p }),
                    _ => serde_json::Value::Null,
                };
                let res = c
                    .with_host_io(|| {
                        c.host.ui_command(
                            &c.ext_id,
                            UiCommand::Custom {
                                name: "open_settings".to_owned(),
                                payload,
                            },
                        )
                    })
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "command",
            lua.create_function(move |lua, (name, payload): (String, Option<Value>)| {
                c.require_cap(ExtensionCapability::Ui, "shell.ui.command")?;
                let json_payload = match payload {
                    Some(v) => from_lua_json(lua, v)?,
                    None => serde_json::Value::Null,
                };
                let res = c
                    .with_host_io(|| {
                        c.host.ui_command(
                            &c.ext_id,
                            UiCommand::Custom {
                                name,
                                payload: json_payload,
                            },
                        )
                    })
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    Ok(t)
}

fn register_panels(lua: &Lua, ctx: &ApiContext, t: &Table) -> mlua::Result<()> {
    let register_panel_fn = |table: &Table,
                             name: &'static str,
                             builder: fn(Option<String>, Option<String>) -> UiCommand|
     -> mlua::Result<()> {
        let c = ctx.clone();
        let api = format!("shell.ui.{name}");
        table.set(
            name,
            lua.create_function(
                move |lua, (id, monitor): (Option<String>, Option<String>)| {
                    c.require_cap(ExtensionCapability::Ui, &api)?;
                    let res = c
                        .with_host_io(|| c.host.ui_command(&c.ext_id, builder(id, monitor)))
                        .map_err(host_err)?;
                    to_lua_json(lua, &res)
                },
            )?,
        )
    };

    register_panel_fn(t, "toggle_panel", |panel_id, monitor| {
        UiCommand::TogglePanel { panel_id, monitor }
    })?;
    register_panel_fn(t, "open_panel", |panel_id, monitor| UiCommand::OpenPanel {
        panel_id,
        monitor,
    })?;
    register_panel_fn(t, "toggle_popup", |popup_id, monitor| {
        UiCommand::TogglePopup { popup_id, monitor }
    })?;
    register_panel_fn(t, "open_popup", |popup_id, monitor| UiCommand::OpenPopup {
        popup_id,
        monitor,
    })?;

    {
        let c = ctx.clone();
        t.set(
            "close_panel",
            lua.create_function(move |lua, panel_id: Option<String>| {
                c.require_cap(ExtensionCapability::Ui, "shell.ui.close_panel")?;
                let res = c
                    .with_host_io(|| {
                        c.host
                            .ui_command(&c.ext_id, UiCommand::ClosePanel { panel_id })
                    })
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "close_popup",
            lua.create_function(move |lua, popup_id: Option<String>| {
                c.require_cap(ExtensionCapability::Ui, "shell.ui.close_popup")?;
                let res = c
                    .with_host_io(|| {
                        c.host
                            .ui_command(&c.ext_id, UiCommand::ClosePopup { popup_id })
                    })
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    Ok(())
}

fn modal_args(lua: &Lua, args: Option<Value>) -> mlua::Result<serde_json::Value> {
    match args {
        Some(v) => from_lua_json(lua, v),
        None => Ok(serde_json::Value::Null),
    }
}

fn register_modals(lua: &Lua, ctx: &ApiContext, t: &Table) -> mlua::Result<()> {
    {
        let c = ctx.clone();
        t.set(
            "open_modal",
            lua.create_function(
                move |lua, (modal_id, args, monitor): (String, Option<Value>, Option<String>)| {
                    c.require_cap(ExtensionCapability::Ui, "shell.ui.open_modal")?;
                    let json_args = modal_args(lua, args)?;
                    let res = c
                        .with_host_io(|| {
                            c.host.ui_command(
                                &c.ext_id,
                                UiCommand::OpenModal {
                                    modal_id,
                                    args: json_args,
                                    monitor,
                                },
                            )
                        })
                        .map_err(host_err)?;
                    to_lua_json(lua, &res)
                },
            )?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "toggle_modal",
            lua.create_function(
                move |lua, (modal_id, args, monitor): (String, Option<Value>, Option<String>)| {
                    c.require_cap(ExtensionCapability::Ui, "shell.ui.toggle_modal")?;
                    let json_args = modal_args(lua, args)?;
                    let res = c
                        .with_host_io(|| {
                            c.host.ui_command(
                                &c.ext_id,
                                UiCommand::ToggleModal {
                                    modal_id,
                                    args: json_args,
                                    monitor,
                                },
                            )
                        })
                        .map_err(host_err)?;
                    to_lua_json(lua, &res)
                },
            )?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "close_modal",
            lua.create_function(
                move |lua, (modal_id, reason): (Option<String>, Option<String>)| {
                    c.require_cap(ExtensionCapability::Ui, "shell.ui.close_modal")?;
                    let res = c
                        .with_host_io(|| {
                            c.host
                                .ui_command(&c.ext_id, UiCommand::CloseModal { modal_id, reason })
                        })
                        .map_err(host_err)?;
                    to_lua_json(lua, &res)
                },
            )?,
        )?;
    }
    Ok(())
}

fn register_overlay(lua: &Lua, ctx: &ApiContext, t: &Table) -> mlua::Result<()> {
    {
        let c = ctx.clone();
        t.set(
            "set_overlay",
            lua.create_function(move |lua, (visible, monitor): (bool, Option<String>)| {
                c.require_cap(ExtensionCapability::Ui, "shell.ui.set_overlay")?;
                let res = c
                    .with_host_io(|| {
                        c.host
                            .ui_command(&c.ext_id, UiCommand::SetOverlay { visible, monitor })
                    })
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "set_input_mode",
            lua.create_function(move |lua, mode_str: String| {
                c.require_cap(ExtensionCapability::Ui, "shell.ui.set_input_mode")?;
                let mode = match mode_str.as_str() {
                    "none" => OverlayInputMode::None,
                    "regions" => OverlayInputMode::Regions,
                    "all" => OverlayInputMode::All,
                    other => {
                        return Err(mlua::Error::RuntimeError(format!(
                            "invalid input mode '{other}', expected 'none', 'regions', or 'all'"
                        )));
                    }
                };
                let res = c
                    .with_host_io(|| {
                        c.host
                            .ui_command(&c.ext_id, UiCommand::SetInputMode { mode })
                    })
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    Ok(())
}

fn register_tooltips(lua: &Lua, ctx: &ApiContext, t: &Table) -> mlua::Result<()> {
    {
        let c = ctx.clone();
        t.set(
            "show_tooltip",
            lua.create_function(move |lua, text: String| {
                c.require_cap(ExtensionCapability::Ui, "shell.ui.show_tooltip")?;
                let res = c
                    .with_host_io(|| {
                        c.host
                            .ui_command(&c.ext_id, UiCommand::ShowTooltip { text })
                    })
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "hide_tooltip",
            lua.create_function(move |lua, ()| {
                c.require_cap(ExtensionCapability::Ui, "shell.ui.hide_tooltip")?;
                let res = c
                    .with_host_io(|| c.host.ui_command(&c.ext_id, UiCommand::HideTooltip))
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    Ok(())
}
