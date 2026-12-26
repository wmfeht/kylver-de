// SPDX-License-Identifier: MIT

use std::sync::{Arc, RwLock};

use mlua::{Lua, LuaSerdeExt, Table, Value};

use crate::search_manifest::{SearchCapability, SearchProviderManifest};
use crate::search_plan::SearchHostData;

pub(crate) type HostSlot = Arc<RwLock<Option<Arc<dyn SearchHostData>>>>;

pub(crate) struct HostSlotGuard {
    pub(crate) slot: HostSlot,
}

impl Drop for HostSlotGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.slot.write() {
            *guard = None;
        }
    }
}

fn with_host<R>(slot: &HostSlot, f: impl FnOnce(&dyn SearchHostData) -> R) -> mlua::Result<R> {
    let host = slot
        .read()
        .map_err(|_| mlua::Error::RuntimeError("search host unavailable".to_owned()))?
        .clone()
        .ok_or_else(|| mlua::Error::RuntimeError("search host unavailable".to_owned()))?;
    Ok(f(host.as_ref()))
}

pub(crate) fn register_search_api(
    lua: &Lua,
    manifest: &SearchProviderManifest,
    host: HostSlot,
) -> mlua::Result<()> {
    let search = lua.create_table()?;
    register_pure_helpers(lua, &search, &host)?;
    register_data_helpers(lua, &search, manifest, &host)?;
    let kylver = lua.create_table()?;
    kylver.set("search", search)?;
    lua.globals().set("kylver", kylver)?;
    Ok(())
}

fn register_pure_helpers(lua: &Lua, search: &Table, host: &HostSlot) -> mlua::Result<()> {
    let h = Arc::clone(host);
    search.set(
        "fzf_score",
        lua.create_function(move |lua, (query, text): (String, String)| {
            match with_host(&h, |d| d.fzf_score(&query, &text))? {
                Some(hit) => lua.to_value(&hit),
                None => Ok(Value::Nil),
            }
        })?,
    )?;
    let h = Arc::clone(host);
    search.set(
        "normalize_phrase",
        lua.create_function(move |_, value: String| with_host(&h, |d| d.normalize_phrase(&value)))?,
    )?;
    let h = Arc::clone(host);
    search.set(
        "searchable_token",
        lua.create_function(move |_, value: String| with_host(&h, |d| d.searchable_token(&value)))?,
    )?;
    let h = Arc::clone(host);
    search.set(
        "relative_time",
        lua.create_function(move |_, (ts, now): (i64, u64)| {
            with_host(&h, |d| d.relative_time(ts, now))
        })?,
    )?;
    Ok(())
}

fn register_data_helpers(
    lua: &Lua,
    search: &Table,
    manifest: &SearchProviderManifest,
    host: &HostSlot,
) -> mlua::Result<()> {
    if manifest.has_capability(SearchCapability::Apps) {
        register_apps_api(lua, search, host)?;
    }
    if manifest.has_capability(SearchCapability::Menu) {
        let h = Arc::clone(host);
        search.set(
            "menu_items",
            lua.create_function(move |lua, scope: String| {
                let items = with_host(&h, |d| d.menu_items(&scope))?;
                lua.to_value(&items)
            })?,
        )?;
    }
    if manifest.has_capability(SearchCapability::Windows) {
        let h = Arc::clone(host);
        search.set(
            "windows",
            lua.create_function(move |lua, ()| {
                let items = with_host(&h, |d| d.windows())?;
                lua.to_value(&items)
            })?,
        )?;
    }
    if manifest.has_capability(SearchCapability::RecentFiles) {
        let h = Arc::clone(host);
        search.set(
            "recent_files",
            lua.create_function(move |lua, ()| {
                let items = with_host(&h, |d| d.recent_files())?;
                lua.to_value(&items)
            })?,
        )?;
    }
    if manifest.has_capability(SearchCapability::Files) {
        let h = Arc::clone(host);
        search.set(
            "search_files",
            lua.create_function(move |lua, (query, limit): (String, usize)| {
                let items = with_host(&h, |d| d.search_files(&query, limit.min(64)))?;
                lua.to_value(&items)
            })?,
        )?;
    }
    if manifest.has_capability(SearchCapability::Calculator) {
        register_calc_api(lua, search, host)?;
    }
    if manifest.has_capability(SearchCapability::CommandRunner) {
        register_command_api(lua, search, host)?;
    }
    Ok(())
}

fn register_apps_api(lua: &Lua, search: &Table, host: &HostSlot) -> mlua::Result<()> {
    let h = Arc::clone(host);
    search.set(
        "apps",
        lua.create_function(move |lua, ()| {
            let items = with_host(&h, |d| d.apps())?;
            lua.to_value(&items)
        })?,
    )?;
    let h = Arc::clone(host);
    search.set(
        "frecency_boost",
        lua.create_function(move |_, (app_id, now): (String, u64)| {
            with_host(&h, |d| d.frecency_boost(&app_id, now))
        })?,
    )?;
    let h = Arc::clone(host);
    search.set(
        "last_launched",
        lua.create_function(move |_, app_id: String| with_host(&h, |d| d.last_launched(&app_id)))?,
    )?;
    Ok(())
}

fn register_calc_api(lua: &Lua, search: &Table, host: &HostSlot) -> mlua::Result<()> {
    let h = Arc::clone(host);
    search.set(
        "is_calc_expression",
        lua.create_function(move |_, query: String| {
            with_host(&h, |d| d.is_calc_expression(&query))
        })?,
    )?;
    let h = Arc::clone(host);
    search.set(
        "eval_calc",
        lua.create_function(move |lua, query: String| {
            match with_host(&h, |d| d.eval_calc(&query))? {
                Some(out) => lua.to_value(&out),
                None => Ok(Value::Nil),
            }
        })?,
    )?;
    Ok(())
}

fn register_command_api(lua: &Lua, search: &Table, host: &HostSlot) -> mlua::Result<()> {
    let h = Arc::clone(host);
    search.set(
        "parse_command",
        lua.create_function(move |_, query: String| with_host(&h, |d| d.parse_command(&query)))?,
    )?;
    let h = Arc::clone(host);
    search.set(
        "command_history",
        lua.create_function(move |lua, ()| {
            let items = with_host(&h, |d| d.command_history())?;
            lua.to_value(&items)
        })?,
    )?;
    let h = Arc::clone(host);
    search.set(
        "path_executables",
        lua.create_function(move |lua, (prefix, limit): (String, usize)| {
            let items = with_host(&h, |d| d.path_executables(&prefix, limit.min(64)))?;
            lua.to_value(&items)
        })?,
    )?;
    Ok(())
}
