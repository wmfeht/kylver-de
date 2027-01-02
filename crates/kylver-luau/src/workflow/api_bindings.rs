// SPDX-License-Identifier: MIT

use std::{
    collections::{BTreeMap, btree_map::Entry},
    sync::{Arc, Mutex},
};

use kylver_core::KeyChord;
use mlua::{FromLua, FromLuaMulti, Function, IntoLua, Lua, RegistryKey, Table, Value};
use tracing::warn;

use super::{
    WorkflowContext,
    action_parser::{keyboard_delta, keyboard_index, parse_step},
};
use crate::{keybinds::KeybindOverrides, manifest::DefaultValue};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct BindingMeta {
    pub(super) id: Option<String>,
    pub(super) label: Option<String>,
    pub(super) description: Option<String>,
    pub(super) category: Option<String>,
    pub(super) layout: Option<String>,
    pub(super) overridden: Option<bool>,
}

pub(super) struct PendingBinding {
    pub(super) key: RegistryKey,
    pub(super) meta: BindingMeta,
}

type PendingBindings = Arc<Mutex<BTreeMap<KeyChord, PendingBinding>>>;

pub(super) fn build_kylver_api(
    lua: &Lua,
    defaults: &BTreeMap<String, DefaultValue>,
    overrides: &KeybindOverrides,
    pending_bindings: PendingBindings,
) -> mlua::Result<Table> {
    let api = lua.create_table()?;

    let chord_overrides = overrides.clone();
    api.set(
        "chord",
        lua.create_function(move |_, (id, default): (String, String)| {
            Ok(resolve_chord(&chord_overrides, id.trim(), default))
        })?,
    )?;
    register_bindings(lua, &api, pending_bindings)?;
    api.set("action", action_constructors(lua)?)?;
    api.set("defaults", build_defaults_table(lua, defaults)?)?;
    Ok(api)
}

fn resolve_chord(overrides: &KeybindOverrides, id: &str, default: String) -> String {
    let Some(raw) = overrides.bindings.get(id) else {
        return default;
    };
    let candidate = raw.trim();
    if candidate.is_empty() {
        return default;
    }
    if KeyChord::parse(candidate).is_ok() {
        return candidate.to_owned();
    }
    warn!(
        target: super::LOG_TARGET,
        action_id = id,
        override_chord = candidate,
        fallback = %default,
        "ignoring invalid keybind override chord; falling back to default"
    );
    default
}

fn non_empty_string(tbl: &Table, field: &str) -> Option<String> {
    let val: Option<String> = tbl.get(field).ok().flatten();
    val.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn parse_binding_meta(raw: Option<Table>) -> BindingMeta {
    let Some(tbl) = raw else {
        return BindingMeta::default();
    };
    BindingMeta {
        id: non_empty_string(&tbl, "id"),
        label: non_empty_string(&tbl, "label"),
        description: non_empty_string(&tbl, "description"),
        category: non_empty_string(&tbl, "category"),
        layout: non_empty_string(&tbl, "layout"),
        overridden: tbl.get::<Option<bool>>("overridden").ok().flatten(),
    }
}

fn register_bindings(
    lua: &Lua,
    api: &Table,
    pending_bindings: PendingBindings,
) -> mlua::Result<()> {
    let bind_pending = Arc::clone(&pending_bindings);
    let bind_fn = lua.create_function(
        move |lua_ctx, (spec, handler, meta): (String, Function, Option<Table>)| {
            let chord = KeyChord::parse(&spec).map_err(mlua::Error::RuntimeError)?;
            let key = lua_ctx.create_registry_value(handler)?;
            let entry = PendingBinding {
                key,
                meta: parse_binding_meta(meta),
            };
            let unused_key = match bind_pending.lock() {
                Ok(mut guard) => guard.insert(chord, entry).map(|old| old.key),
                Err(_) => Some(entry.key),
            };
            if let Some(old_key) = unused_key {
                let _ = lua_ctx.remove_registry_value(old_key);
            }
            Ok(())
        },
    )?;
    api.set("bind", bind_fn)?;

    let bind_if_unbound_fn = lua.create_function(
        move |lua, (spec, handler, meta): (String, Function, Option<Table>)| {
            let chord = KeyChord::parse(&spec).map_err(mlua::Error::RuntimeError)?;
            bind_if_unbound(
                lua,
                &pending_bindings,
                chord,
                handler,
                parse_binding_meta(meta),
            )
        },
    )?;
    api.set("bind_if_unbound", bind_if_unbound_fn)
}

fn bind_if_unbound(
    lua: &Lua,
    pending_bindings: &PendingBindings,
    chord: KeyChord,
    handler: Function,
    meta: BindingMeta,
) -> mlua::Result<()> {
    let skip = match pending_bindings.lock() {
        Ok(guard) => guard.contains_key(&chord),
        Err(_) => true,
    };
    if skip {
        return Ok(());
    }
    let key = lua.create_registry_value(handler)?;
    let entry = PendingBinding { key, meta };
    let unused_key = match pending_bindings.lock() {
        Ok(mut guard) => match guard.entry(chord) {
            Entry::Vacant(slot) => {
                slot.insert(entry);
                None
            }
            Entry::Occupied(_) => Some(entry.key),
        },
        Err(_) => Some(entry.key),
    };
    if let Some(dropped_key) = unused_key {
        let _ = lua.remove_registry_value(dropped_key);
    }
    Ok(())
}

// Install pure `kylver.action.*` constructors in the order exposed to the VM.
fn action_constructors(lua: &Lua) -> mlua::Result<Table> {
    let actions = ActionBindings {
        lua,
        table: lua.create_table()?,
    };
    actions.simple(&[
        "close_focused",
        "focus_next",
        "focus_prev",
        "swap_master",
        "toggle_floating",
        "toggle_launcher",
    ])?;
    actions.desktop()?;
    actions.windows()?;
    actions.keyboard_layout()?;
    actions.hardware()?;
    actions.shell()?;
    Ok(actions.table)
}

struct ActionBindings<'a> {
    lua: &'a Lua,
    table: Table,
}

impl ActionBindings<'_> {
    fn register<A: FromLuaMulti>(
        &self,
        name: &str,
        constructor: impl Fn(&Lua, A) -> mlua::Result<Table> + Send + 'static,
    ) -> mlua::Result<()> {
        self.table.set(name, self.lua.create_function(constructor)?)
    }

    fn simple(&self, names: &[&'static str]) -> mlua::Result<()> {
        for &name in names {
            self.register(name, move |lua, ()| descriptor(lua, name))?;
        }
        Ok(())
    }

    fn field<T: FromLua + IntoLua + 'static>(
        &self,
        name: &'static str,
        field: &'static str,
    ) -> mlua::Result<()> {
        self.register(name, move |lua, value: T| {
            let tbl = descriptor(lua, name)?;
            tbl.set(field, value)?;
            Ok(tbl)
        })
    }

    fn optional_string(&self, name: &'static str, field: &'static str) -> mlua::Result<()> {
        self.register(name, move |lua, value: Option<String>| {
            let tbl = descriptor(lua, name)?;
            set_optional(&tbl, field, value)?;
            Ok(tbl)
        })
    }

    fn with_args(&self, name: &'static str, field: &'static str) -> mlua::Result<()> {
        self.register(name, move |lua, (value, args): (String, Option<Table>)| {
            let tbl = descriptor(lua, name)?;
            tbl.set(field, value)?;
            set_optional(&tbl, "args", args)?;
            Ok(tbl)
        })
    }

    fn desktop(&self) -> mlua::Result<()> {
        self.optional_string("open_settings", "page")?;
        self.simple(&["open_wallpaper_picker", "next_wallpaper"])?;
        self.optional_string("open_capture_overlay", "mode")?;
        self.simple(&["toggle_recording", "lock_session", "quit"])
    }

    fn windows(&self) -> mlua::Result<()> {
        self.register("resize_focused", |lua, (dx, dy): (f64, f64)| {
            let tbl = descriptor(lua, "resize_focused")?;
            tbl.set("dx", dx)?;
            tbl.set("dy", dy)?;
            Ok(tbl)
        })?;
        self.field::<f64>("resize_master", "delta")?;
        self.field::<u32>("switch_workspace", "workspace")?;
        self.field::<u32>("move_to_workspace", "workspace")?;
        self.with_args("spawn", "program")?;
        self.simple(&[
            "toggle_overview",
            "stash_focused",
            "minimize_focused",
            "restore_last_minimized",
        ])?;
        self.field::<String>("focus_direction", "dir")?;
        self.field::<String>("move_direction", "dir")?;
        self.simple(&["cycle_workspace_layout"])?;
        self.simple(&["toggle_fullscreen", "switch_focus_floating_tiling"])?;
        self.field::<i32>("focus_workspace_delta", "delta")?;
        self.simple(&["focus_workspace_previous"])?;
        self.with_args("layout_command", "command")
    }

    fn keyboard_layout(&self) -> mlua::Result<()> {
        self.register("cycle_keyboard_layout", |lua, delta: Option<f64>| {
            let resolved = keyboard_delta(delta)?;
            let tbl = descriptor(lua, "cycle_keyboard_layout")?;
            tbl.set("delta", resolved)?;
            Ok(tbl)
        })?;
        self.register("set_keyboard_layout", |lua, index: f64| {
            let resolved = keyboard_index(index)?;
            let tbl = descriptor(lua, "set_keyboard_layout")?;
            tbl.set("index", resolved)?;
            Ok(tbl)
        })
    }

    fn step(&self, name: &'static str) -> mlua::Result<()> {
        self.register(name, move |lua, delta_pct: f64| {
            let resolved = parse_step(name, delta_pct)?;
            let tbl = descriptor(lua, name)?;
            tbl.set("delta_pct", i32::from(resolved))?;
            Ok(tbl)
        })
    }

    fn hardware(&self) -> mlua::Result<()> {
        self.step("audio_volume_step")?;
        self.simple(&[
            "audio_toggle_mute",
            "audio_toggle_mic_mute",
            "media_play_pause",
            "media_play",
            "media_pause",
            "media_next",
            "media_prev",
            "media_stop",
        ])?;
        self.step("brightness_step")?;
        self.step("kbd_brightness_step")?;
        self.simple(&["toggle_focused_output_hdr"])
    }

    fn shell(&self) -> mlua::Result<()> {
        self.simple(&[
            "notifications_toggle_dnd",
            "notifications_dismiss",
            "notifications_dismiss_all",
            "toggle_bar",
            "open_power_menu",
            "toggle_hdr_popover",
        ])?;
        self.register(
            "open_shell_modal",
            |lua, (modal_id, args): (String, Option<Table>)| {
                let trimmed = modal_id.trim();
                if trimmed.is_empty() {
                    return Err(mlua::Error::RuntimeError(
                        "open_shell_modal: `modal_id` must not be empty".to_owned(),
                    ));
                }
                let tbl = descriptor(lua, "open_shell_modal")?;
                tbl.set("modal_id", trimmed)?;
                set_optional(&tbl, "args", args)?;
                Ok(tbl)
            },
        )
    }
}

fn descriptor(lua: &Lua, kind: &str) -> mlua::Result<Table> {
    let tbl = lua.create_table()?;
    tbl.set("type", kind)?;
    Ok(tbl)
}

fn set_optional(tbl: &Table, field: &str, value: Option<impl IntoLua>) -> mlua::Result<()> {
    if let Some(value) = value {
        tbl.set(field, value)?;
    }
    Ok(())
}

pub(super) fn build_workflow_ctx(
    lua: &Lua,
    ctx: &WorkflowContext,
    defaults: &BTreeMap<String, DefaultValue>,
) -> mlua::Result<Table> {
    let tbl = lua.create_table()?;
    tbl.set("terminal", ctx.terminal.as_str())?;
    match ctx.focused_id {
        Some(id) => tbl.set("focused_id", id.0)?,
        None => tbl.set("focused_id", Value::Nil)?,
    }
    tbl.set("window_count", ctx.window_count)?;
    tbl.set("master_ratio", f64::from(ctx.master_ratio))?;
    tbl.set("focused_floating", ctx.focused_floating)?;
    tbl.set("active_layout", ctx.active_layout.as_str())?;
    tbl.set("overview_active", ctx.overview_active)?;
    tbl.set("defaults", build_defaults_table(lua, defaults)?)?;
    Ok(tbl)
}

fn build_defaults_table(
    lua: &Lua,
    defaults: &BTreeMap<String, DefaultValue>,
) -> mlua::Result<Table> {
    let tbl = lua.create_table()?;
    for (k, v) in defaults {
        match v {
            DefaultValue::Bool(b) => tbl.set(k.as_str(), *b)?,
            DefaultValue::Int(i) => tbl.set(k.as_str(), *i)?,
            DefaultValue::Float(f) => tbl.set(k.as_str(), *f)?,
            DefaultValue::String(s) => tbl.set(k.as_str(), s.as_str())?,
        }
    }
    Ok(tbl)
}
