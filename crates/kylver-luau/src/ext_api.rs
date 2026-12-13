//! Capability-checked Luau `shell.*` API module exposed to sandboxed shell extensions.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use mlua::{Function, Lua, LuaSerdeExt, MultiValue, SerializeOptions, Table, Value};
use serde::Serialize;

use crate::{
    error::{HostError, HostResult},
    ext_manifest::ExtensionCapability,
    ext_runtime::InterruptBudget,
    host_bridge::{
        HostBridge, HttpRequest, MAX_TIMER_MS, MAX_TIMERS_PER_EXT, OverlayInputMode,
        ProcessRunRequest, ProcessSpawnRequest, ServiceDomain, TimerSpec, UiCommand,
    },
};

pub(crate) const TOPIC_HANDLERS_KEY: &str = "__kylver_ext_topic_handlers";
pub(crate) const IPC_HANDLERS_KEY: &str = "__kylver_ext_ipc_handlers";

/// Per-extension subscription and IPC registration metadata populated from Luau calls.
#[derive(Debug, Default)]
pub struct ExtensionBindings {
    /// Event topic names or wildcard patterns registered via `shell.on` / `shell.*.on_change`.
    pub subscribed_topics: BTreeSet<String>,
    /// IPC target identifiers registered via `shell.ipc.register`.
    pub ipc_targets: BTreeSet<String>,
}

/// Entry tracked inside [`LocalTimerQueue`] when the host bridge delegates timer ticking to
/// [`crate::ExtensionManager::tick_timers`].
#[derive(Debug, Clone)]
pub(crate) struct ScheduledLocalTimer {
    pub(crate) id: String,
    pub(crate) ext_id: String,
    pub(crate) spec: TimerSpec,
    pub(crate) next_fire: Instant,
}

/// In-process timer queue used as a fallback when [`HostBridge::timer_schedule`] returns
/// [`HostError::Unsupported`], enabling deterministic ticking via
/// [`crate::ExtensionManager::tick_timers`].
#[derive(Debug, Default)]
pub(crate) struct LocalTimerQueue {
    next_id: u64,
    timers: Vec<ScheduledLocalTimer>,
}

impl LocalTimerQueue {
    pub(crate) fn schedule(
        &mut self,
        ext_id: &str,
        spec: TimerSpec,
        now: Instant,
    ) -> Result<String, HostError> {
        let active_for_ext = self.timers.iter().filter(|t| t.ext_id == ext_id).count();
        if active_for_ext >= MAX_TIMERS_PER_EXT {
            return Err(HostError::OperationFailed(format!(
                "extension '{ext_id}' exceeded maximum active timers ({MAX_TIMERS_PER_EXT})"
            )));
        }
        self.next_id = self.next_id.wrapping_add(1);
        let id = format!("timer-{}-{ext_id}", self.next_id);
        let delay = timer_spec_duration(&spec);
        self.timers.push(ScheduledLocalTimer {
            id: id.clone(),
            ext_id: ext_id.to_owned(),
            spec,
            next_fire: now + delay,
        });
        Ok(id)
    }

    pub(crate) fn cancel(&mut self, ext_id: &str, timer_id: &str) -> bool {
        let before = self.timers.len();
        self.timers
            .retain(|t| !(t.ext_id == ext_id && t.id == timer_id));
        self.timers.len() != before
    }

    pub(crate) fn cancel_all(&mut self, ext_id: &str) -> usize {
        let before = self.timers.len();
        self.timers.retain(|t| t.ext_id != ext_id);
        before - self.timers.len()
    }

    /// Collects all timers due at or before `now`, removing one-shot timers and rescheduling
    /// repeating timers.
    pub(crate) fn pop_due(&mut self, now: Instant) -> Vec<(String, String, String)> {
        let mut fired = Vec::new();
        let mut remaining = Vec::with_capacity(self.timers.len());
        for mut timer in self.timers.drain(..) {
            if timer.next_fire <= now {
                let topic = timer.spec.topic().to_owned();
                fired.push((timer.ext_id.clone(), timer.id.clone(), topic));
                match &timer.spec {
                    TimerSpec::AfterMs { .. } => {
                        // One-shot timer is consumed.
                    }
                    TimerSpec::EveryMs { interval_ms, .. } => {
                        timer.next_fire = now + Duration::from_millis(*interval_ms);
                        remaining.push(timer);
                    }
                    TimerSpec::WallClock { step_ms, .. } => {
                        timer.next_fire = now + Duration::from_millis(*step_ms);
                        remaining.push(timer);
                    }
                }
            } else {
                remaining.push(timer);
            }
        }
        self.timers = remaining;
        fired
    }
}

fn timer_spec_duration(spec: &TimerSpec) -> Duration {
    match spec {
        TimerSpec::AfterMs { delay_ms, .. } => Duration::from_millis(*delay_ms),
        TimerSpec::EveryMs { interval_ms, .. } => Duration::from_millis(*interval_ms),
        TimerSpec::WallClock { step_ms, .. } => Duration::from_millis(*step_ms),
    }
}

/// Immutable per-extension context captured by `shell.*` closures.
#[derive(Clone)]
struct ApiContext {
    ext_id: Arc<str>,
    capabilities: Arc<HashSet<ExtensionCapability>>,
    defaults: Arc<serde_json::Map<String, serde_json::Value>>,
    host: Arc<dyn HostBridge>,
    bindings: Arc<Mutex<ExtensionBindings>>,
    interrupt_budget: Arc<InterruptBudget>,
    local_timers: Arc<Mutex<LocalTimerQueue>>,
}

impl ApiContext {
    fn with_host_io<T>(&self, f: impl FnOnce() -> HostResult<T>) -> HostResult<T> {
        let _pause = self.interrupt_budget.pause();
        match catch_unwind(AssertUnwindSafe(f)) {
            Ok(result) => result,
            Err(payload) => {
                let detail = panic_payload_to_string(payload.as_ref());
                tracing::error!(
                    extension = %self.ext_id,
                    panic = %detail,
                    "isolated host bridge panic during Luau extension call"
                );
                Err(HostError::OperationFailed(format!(
                    "host call panicked: {detail}"
                )))
            }
        }
    }

    fn require_cap(&self, cap: ExtensionCapability, api: &str) -> mlua::Result<()> {
        if self.capabilities.contains(&cap) {
            Ok(())
        } else {
            Err(mlua::Error::RuntimeError(format!(
                "capability denied: extension '{}' is missing required capability '{}' for {}",
                self.ext_id,
                cap.as_str(),
                api
            )))
        }
    }

    fn subscribe(&self, lua: &Lua, topic: String, handler: Option<Function>) -> mlua::Result<()> {
        if let Ok(mut guard) = self.bindings.lock() {
            guard.subscribed_topics.insert(topic.clone());
        }
        if let Some(cb) = handler {
            let handlers: Table = lua.named_registry_value(TOPIC_HANDLERS_KEY)?;
            let list: Table = match handlers.get::<Value>(topic.as_str())? {
                Value::Table(t) => t,
                _ => {
                    let t = lua.create_table()?;
                    handlers.set(topic.as_str(), t.clone())?;
                    t
                }
            };
            let next_idx = list.raw_len() + 1;
            list.raw_set(next_idx, cb)?;
        }
        Ok(())
    }
}

fn panic_payload_to_string(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(msg) = payload.downcast_ref::<&str>() {
        (*msg).to_owned()
    } else if let Some(msg) = payload.downcast_ref::<String>() {
        msg.clone()
    } else {
        "unknown panic payload".to_owned()
    }
}

fn host_err(err: HostError) -> mlua::Error {
    mlua::Error::RuntimeError(err.to_string())
}

/// Serializes a Rust value into a Luau [`Value`], mapping `Option::None` and unit/`null`
/// to Luau `nil` rather than the truthy `Value::NULL` userdata sentinel.
pub(crate) fn to_lua_value<T: Serialize + ?Sized>(lua: &Lua, value: &T) -> mlua::Result<Value> {
    let opts = SerializeOptions::new()
        .serialize_none_to_null(false)
        .serialize_unit_to_null(false);
    lua.to_value_with(value, opts)
}

/// Merges manifest `defaults` under runtime configuration `overrides`.
pub(crate) fn merge_config(
    defaults: &serde_json::Map<String, serde_json::Value>,
    overrides: serde_json::Value,
) -> serde_json::Value {
    let mut merged = defaults.clone();
    if let serde_json::Value::Object(map) = overrides {
        for (k, v) in map {
            merged.insert(k, v);
        }
    }
    serde_json::Value::Object(merged)
}

/// Returns the [`ExtensionCapability`] required to subscribe to or receive events on `topic`, if
/// any.
pub(crate) fn required_capability_for_topic(topic: &str) -> Option<ExtensionCapability> {
    let matches_ns = |ns: &str| {
        topic == ns
            || topic
                .strip_prefix(ns)
                .is_some_and(|rest| rest.starts_with('.'))
    };
    if matches_ns("compositor") || matches_ns("monitor") {
        Some(ExtensionCapability::Compositor)
    } else if matches_ns("clock") {
        Some(ExtensionCapability::Clock)
    } else if matches_ns("launcher") {
        Some(ExtensionCapability::Launcher)
    } else if matches_ns("notifications") {
        Some(ExtensionCapability::Notifications)
    } else if matches_ns("capture") {
        Some(ExtensionCapability::Capture)
    } else if matches_ns("tray") {
        Some(ExtensionCapability::Tray)
    } else if matches_ns("media") || matches_ns("mpris") {
        Some(ExtensionCapability::Media)
    } else if matches_ns("network") {
        Some(ExtensionCapability::Network)
    } else if matches_ns("power")
        || matches_ns("upower")
        || matches_ns("power_profiles")
        || matches_ns("power-profiles")
    {
        Some(ExtensionCapability::Power)
    } else if matches_ns("pipewire") {
        Some(ExtensionCapability::PipeWire)
    } else if matches_ns("idle") {
        Some(ExtensionCapability::Idle)
    } else if matches_ns("fcitx5") {
        Some(ExtensionCapability::Fcitx5)
    } else if matches_ns("bluetooth") {
        Some(ExtensionCapability::Bluetooth)
    } else if matches_ns("clipboard") {
        Some(ExtensionCapability::Clipboard)
    } else if matches_ns("polkit") {
        Some(ExtensionCapability::Polkit)
    } else if matches_ns("portal") {
        Some(ExtensionCapability::Portal)
    } else if matches_ns("lock") {
        Some(ExtensionCapability::Lock)
    } else if matches_ns("osd") {
        Some(ExtensionCapability::Ui)
    } else if matches_ns("fs") {
        Some(ExtensionCapability::Fs)
    } else {
        None
    }
}

/// Checks whether an extension with capability predicate `has_cap` is permitted to subscribe to or
/// receive events for `topic`.
pub(crate) fn check_topic_capability(
    topic: &str,
    has_cap: impl Fn(ExtensionCapability) -> bool,
) -> Result<(), ExtensionCapability> {
    let Some(primary) = required_capability_for_topic(topic) else {
        return Ok(());
    };
    if has_cap(primary) {
        return Ok(());
    }
    Err(primary)
}

fn to_lua_json(lua: &Lua, value: &serde_json::Value) -> mlua::Result<Value> {
    to_lua_value(lua, value)
}

fn from_lua_json(lua: &Lua, value: Value) -> mlua::Result<serde_json::Value> {
    if matches!(value, Value::Nil) {
        return Ok(serde_json::Value::Null);
    }
    lua.from_value(value)
}

fn lua_value_to_bytes(val: Value, api: &str) -> mlua::Result<Vec<u8>> {
    match val {
        Value::Buffer(buf) => Ok(buf.to_vec()),
        Value::String(s) => Ok(s.as_bytes().to_vec()),
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects a Luau buffer or string, got {}",
            other.type_name()
        ))),
    }
}

/// Builds and returns the `shell` Luau API table for a single extension VM.
///
/// # Errors
/// Returns an [`mlua::Error`] if registering registry tables or closures fails.
pub fn register_shell_module(
    lua: &Lua,
    ext_id: &str,
    capabilities: &[ExtensionCapability],
    defaults: &serde_json::Map<String, serde_json::Value>,
    host: Arc<dyn HostBridge>,
    bindings: Arc<Mutex<ExtensionBindings>>,
) -> mlua::Result<Table> {
    register_shell_module_with_runtime(
        lua,
        ext_id,
        capabilities,
        defaults,
        host,
        bindings,
        InterruptBudget::new(),
        Arc::new(Mutex::new(LocalTimerQueue::default())),
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper threading per-extension runtime handles cleanly"
)]
pub(crate) fn register_shell_module_with_runtime(
    lua: &Lua,
    ext_id: &str,
    capabilities: &[ExtensionCapability],
    defaults: &serde_json::Map<String, serde_json::Value>,
    host: Arc<dyn HostBridge>,
    bindings: Arc<Mutex<ExtensionBindings>>,
    interrupt_budget: Arc<InterruptBudget>,
    local_timers: Arc<Mutex<LocalTimerQueue>>,
) -> mlua::Result<Table> {
    lua.set_named_registry_value(TOPIC_HANDLERS_KEY, lua.create_table()?)?;
    lua.set_named_registry_value(IPC_HANDLERS_KEY, lua.create_table()?)?;

    let ctx = ApiContext {
        ext_id: Arc::from(ext_id),
        capabilities: Arc::new(capabilities.iter().copied().collect()),
        defaults: Arc::new(defaults.clone()),
        host,
        bindings,
        interrupt_budget,
        local_timers,
    };

    let shell = lua.create_table()?;

    // shell.on(topic, callback?)
    {
        let c = ctx.clone();
        shell.set(
            "on",
            lua.create_function(move |lua, (topic, cb): (String, Option<Function>)| {
                if let Err(cap) =
                    check_topic_capability(&topic, |cap| c.capabilities.contains(&cap))
                {
                    c.require_cap(cap, &format!("shell.on({topic})"))?;
                }
                c.subscribe(lua, topic, cb)
            })?,
        )?;
    }

    shell.set("log", build_log_table(lua, &ctx)?)?;
    shell.set("config", build_config_table(lua, &ctx)?)?;
    shell.set("theme", build_theme_table(lua, &ctx)?)?;
    shell.set("ui", build_ui_table(lua, &ctx)?)?;
    shell.set("clipboard", build_clipboard_table(lua, &ctx)?)?;
    shell.set("ipc", build_ipc_table(lua, &ctx)?)?;
    shell.set("timer", build_timer_table(lua, &ctx)?)?;
    shell.set("fs", build_fs_table(lua, &ctx)?)?;
    shell.set("process", build_process_table(lua, &ctx)?)?;
    shell.set("http", build_http_table(lua, &ctx)?)?;
    shell.set("socket", build_socket_table(lua, &ctx)?)?;
    shell.set("tz", build_tz_table(lua, &ctx)?)?;

    // Kylver-native desktop & system service domains
    shell.set("compositor", build_compositor_table(lua, &ctx)?)?;
    shell.set("monitor", build_monitor_table(lua, &ctx)?)?;
    shell.set("clock", build_clock_table(lua, &ctx)?)?;
    shell.set("launcher", build_launcher_table(lua, &ctx)?)?;
    shell.set("notifications", build_notifications_table(lua, &ctx)?)?;
    shell.set("tray", build_tray_table(lua, &ctx)?)?;
    shell.set("media", build_media_table(lua, &ctx)?)?;
    shell.set("network", build_network_table(lua, &ctx)?)?;
    shell.set("power", build_power_table(lua, &ctx)?)?;
    shell.set("pipewire", build_pipewire_table(lua, &ctx)?)?;
    shell.set("idle", build_idle_table(lua, &ctx)?)?;
    shell.set("fcitx5", build_fcitx5_table(lua, &ctx)?)?;
    shell.set("bluetooth", build_bluetooth_table(lua, &ctx)?)?;
    shell.set("capture", build_capture_table(lua, &ctx)?)?;
    shell.set("polkit", build_polkit_table(lua, &ctx)?)?;
    shell.set("portal", build_portal_table(lua, &ctx)?)?;
    shell.set("lock", build_lock_table(lua, &ctx)?)?;

    Ok(shell)
}

fn build_log_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    for level in ["debug", "info", "warn", "error"] {
        let ext_id = ctx.ext_id.clone();
        let lvl = level;
        t.set(
            level,
            lua.create_function(move |_, msg: String| {
                match lvl {
                    "debug" => tracing::debug!(extension = %ext_id, "{msg}"),
                    "info" => tracing::info!(extension = %ext_id, "{msg}"),
                    "warn" => tracing::warn!(extension = %ext_id, "{msg}"),
                    _ => tracing::error!(extension = %ext_id, "{msg}"),
                }
                Ok(())
            })?,
        )?;
    }
    Ok(t)
}

fn build_config_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    {
        let c = ctx.clone();
        t.set(
            "get",
            lua.create_function(move |lua, ()| {
                let val = c
                    .with_host_io(|| c.host.config_get(&c.ext_id))
                    .map_err(host_err)?;
                let merged = merge_config(&c.defaults, val);
                to_lua_json(lua, &merged)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "update_self",
            lua.create_function(move |lua, patch: Value| {
                c.require_cap(ExtensionCapability::Config, "shell.config.update_self")?;
                let json_patch = from_lua_json(lua, patch)?;
                let updated = c
                    .with_host_io(|| c.host.config_update_self(&c.ext_id, json_patch))
                    .map_err(host_err)?;
                let merged = merge_config(&c.defaults, updated);
                to_lua_json(lua, &merged)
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
                invoke_service(lua, &c, ServiceDomain::Config, &method, json_params)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "on_change",
            lua.create_function(move |lua, cb: Option<Function>| {
                c.subscribe(lua, "config.changed".to_owned(), cb)
            })?,
        )?;
    }
    Ok(t)
}

fn build_theme_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    {
        let c = ctx.clone();
        t.set(
            "tokens",
            lua.create_function(move |lua, ()| {
                let val = c.host.theme_tokens().map_err(host_err)?;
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
                invoke_service(lua, &c, ServiceDomain::Theme, &method, json_params)
            })?,
        )?;
    }
    for &method in &[
        "list",
        "current",
        "backgrounds",
        "current_background",
        "apply",
        "set_background",
        "next_background",
        "prefetch_thumbnails",
        "text_size",
    ] {
        let c = ctx.clone();
        t.set(
            method,
            lua.create_function(move |lua, args: MultiValue| {
                let params = multi_args_to_json(lua, args)?;
                invoke_service(lua, &c, ServiceDomain::Theme, method, params)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "preview_colors",
            lua.create_function(move |lua, raw: Option<Value>| {
                let params = parse_theme_preview_colors_args(raw, "shell.theme.preview_colors")?;
                invoke_service(lua, &c, ServiceDomain::Theme, "preview_colors", params)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "remove",
            lua.create_function(move |lua, raw: Value| {
                let params = parse_theme_remove_args(raw, "shell.theme.remove")?;
                invoke_service(lua, &c, ServiceDomain::Theme, "remove", params)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "set_text_size",
            lua.create_function(move |lua, raw: Value| {
                let params = parse_theme_set_text_size_args(raw, "shell.theme.set_text_size")?;
                invoke_service(lua, &c, ServiceDomain::Theme, "set_text_size", params)
            })?,
        )?;
    }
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
        Some(Value::Table(tbl)) => {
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
        Some(other) => Err(mlua::Error::RuntimeError(format!(
            "{api} expects nil, string slug, or {{ slug = string? }}, got {}",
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
        Value::Table(tbl) => {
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
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} requires string slug or {{ slug = string }}, got {}",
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

fn build_ui_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;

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
                        .host
                        .ui_command(&c.ext_id, builder(id, monitor))
                        .map_err(host_err)?;
                    to_lua_json(lua, &res)
                },
            )?,
        )
    };

    register_panel_fn(&t, "toggle_panel", |panel_id, monitor| {
        UiCommand::TogglePanel { panel_id, monitor }
    })?;
    register_panel_fn(&t, "open_panel", |panel_id, monitor| UiCommand::OpenPanel {
        panel_id,
        monitor,
    })?;
    register_panel_fn(&t, "toggle_popup", |popup_id, monitor| {
        UiCommand::TogglePopup { popup_id, monitor }
    })?;
    register_panel_fn(&t, "open_popup", |popup_id, monitor| UiCommand::OpenPopup {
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
                    .host
                    .ui_command(&c.ext_id, UiCommand::ClosePanel { panel_id })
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
                    .host
                    .ui_command(&c.ext_id, UiCommand::ClosePopup { popup_id })
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "open_modal",
            lua.create_function(
                move |lua, (modal_id, args, monitor): (String, Option<Value>, Option<String>)| {
                    c.require_cap(ExtensionCapability::Ui, "shell.ui.open_modal")?;
                    let json_args = match args {
                        Some(v) => from_lua_json(lua, v)?,
                        None => serde_json::Value::Null,
                    };
                    let res = c
                        .host
                        .ui_command(
                            &c.ext_id,
                            UiCommand::OpenModal {
                                modal_id,
                                args: json_args,
                                monitor,
                            },
                        )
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
                    let json_args = match args {
                        Some(v) => from_lua_json(lua, v)?,
                        None => serde_json::Value::Null,
                    };
                    let res = c
                        .host
                        .ui_command(
                            &c.ext_id,
                            UiCommand::ToggleModal {
                                modal_id,
                                args: json_args,
                                monitor,
                            },
                        )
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
                        .host
                        .ui_command(&c.ext_id, UiCommand::CloseModal { modal_id, reason })
                        .map_err(host_err)?;
                    to_lua_json(lua, &res)
                },
            )?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "set_overlay",
            lua.create_function(move |lua, (visible, monitor): (bool, Option<String>)| {
                c.require_cap(ExtensionCapability::Ui, "shell.ui.set_overlay")?;
                let res = c
                    .host
                    .ui_command(&c.ext_id, UiCommand::SetOverlay { visible, monitor })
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
                    .host
                    .ui_command(&c.ext_id, UiCommand::SetInputMode { mode })
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "show_tooltip",
            lua.create_function(move |lua, text: String| {
                c.require_cap(ExtensionCapability::Ui, "shell.ui.show_tooltip")?;
                let res = c
                    .host
                    .ui_command(&c.ext_id, UiCommand::ShowTooltip { text })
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
                    .host
                    .ui_command(&c.ext_id, UiCommand::HideTooltip)
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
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
                    .host
                    .ui_command(
                        &c.ext_id,
                        UiCommand::Custom {
                            name: "open_settings".to_owned(),
                            payload,
                        },
                    )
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
                    .host
                    .ui_command(
                        &c.ext_id,
                        UiCommand::Custom {
                            name,
                            payload: json_payload,
                        },
                    )
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    Ok(t)
}

fn parse_clipboard_entry_id(raw: Value, api: &str) -> mlua::Result<String> {
    match raw {
        Value::String(_) => parse_lua_non_empty_string(raw, "id", api),
        Value::Table(tbl) => {
            let id_val: Value = tbl.get("id")?;
            if !matches!(id_val, Value::Nil) {
                parse_lua_non_empty_string(id_val, "id", api)
            } else {
                let entry_id_val: Value = tbl.get("entry_id")?;
                parse_lua_non_empty_string(entry_id_val, "id", api)
            }
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects non-empty string id or table, got {}",
            other.type_name()
        ))),
    }
}

fn parse_clipboard_clear_include_pinned(raw: Option<Value>, api: &str) -> mlua::Result<bool> {
    match raw {
        None | Some(Value::Nil) => Ok(false),
        Some(Value::Boolean(b)) => Ok(b),
        Some(Value::Table(tbl)) => {
            let val: Value = tbl.get("include_pinned")?;
            match val {
                Value::Nil => Ok(false),
                Value::Boolean(b) => Ok(b),
                other => Err(mlua::Error::RuntimeError(format!(
                    "{api} expects optional boolean `include_pinned`, got {}",
                    other.type_name()
                ))),
            }
        }
        Some(other) => Err(mlua::Error::RuntimeError(format!(
            "{api} expects optional boolean `include_pinned`, got {}",
            other.type_name()
        ))),
    }
}

fn build_clipboard_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = build_service_base(
        lua,
        ctx,
        ServiceDomain::Clipboard,
        &["list", "delete"],
        "clipboard.changed",
    )?;
    for &method in &["pin", "unpin", "toggle_pin"] {
        let c = ctx.clone();
        let api = format!("shell.clipboard.{method}");
        t.set(
            method,
            lua.create_function(move |lua, raw: Value| {
                c.require_cap(ExtensionCapability::Clipboard, &api)?;
                let id = parse_clipboard_entry_id(raw, &api)?;
                invoke_service(
                    lua,
                    &c,
                    ServiceDomain::Clipboard,
                    method,
                    serde_json::json!({ "id": id }),
                )
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "clear",
            lua.create_function(move |lua, raw: Option<Value>| {
                c.require_cap(ExtensionCapability::Clipboard, "shell.clipboard.clear")?;
                let include_pinned =
                    parse_clipboard_clear_include_pinned(raw, "shell.clipboard.clear")?;
                invoke_service(
                    lua,
                    &c,
                    ServiceDomain::Clipboard,
                    "clear",
                    serde_json::json!({ "include_pinned": include_pinned }),
                )
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "copy_entry",
            lua.create_function(move |lua, args: MultiValue| {
                let params = multi_args_to_json(lua, args)?;
                invoke_service(lua, &c, ServiceDomain::Clipboard, "copy", params)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "copy",
            lua.create_function(move |lua, arg: Value| {
                c.require_cap(ExtensionCapability::Clipboard, "shell.clipboard.copy")?;
                match arg {
                    Value::String(s) => {
                        let text = s.to_str()?.to_owned();
                        let res = c
                            .with_host_io(|| {
                                c.host
                                    .ui_command(&c.ext_id, UiCommand::ClipboardCopy { text })
                            })
                            .map_err(host_err)?;
                        to_lua_json(lua, &res)
                    }
                    Value::Table(_) => {
                        let params = from_lua_json(lua, arg)?;
                        invoke_service(lua, &c, ServiceDomain::Clipboard, "copy", params)
                    }
                    other => Err(mlua::Error::RuntimeError(format!(
                        "shell.clipboard.copy expects string or table, got {}",
                        other.type_name()
                    ))),
                }
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "read",
            lua.create_function(move |lua, ()| {
                c.require_cap(ExtensionCapability::Clipboard, "shell.clipboard.read")?;
                let res = c
                    .with_host_io(|| c.host.ui_command(&c.ext_id, UiCommand::ClipboardRead))
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    Ok(t)
}

fn build_ipc_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    {
        let c = ctx.clone();
        t.set(
            "register",
            lua.create_function(move |lua, (target, handler): (String, Option<Function>)| {
                c.require_cap(ExtensionCapability::Ipc, "shell.ipc.register")?;
                c.host.ipc_register(&c.ext_id, &target).map_err(host_err)?;
                if let Ok(mut guard) = c.bindings.lock() {
                    guard.ipc_targets.insert(target.clone());
                }
                if let Some(cb) = handler {
                    let handlers: Table = lua.named_registry_value(IPC_HANDLERS_KEY)?;
                    handlers.set(target, cb)?;
                }
                Ok(())
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "call",
            lua.create_function(
                move |lua, (target, action, args): (String, String, Option<Table>)| {
                    c.require_cap(ExtensionCapability::Ipc, "shell.ipc.call")?;
                    let mut json_args = Vec::new();
                    if let Some(list) = args {
                        for i in 1..=list.raw_len() {
                            let val: Value = list.raw_get(i)?;
                            json_args.push(from_lua_json(lua, val)?);
                        }
                    }
                    let res = c
                        .with_host_io(|| c.host.ipc_call(&c.ext_id, &target, &action, json_args))
                        .map_err(host_err)?;
                    to_lua_json(lua, &res)
                },
            )?,
        )?;
    }
    Ok(t)
}

fn sanitize_luau_timer_ms(raw: f64) -> u64 {
    if raw.is_nan() || raw <= 0.0 {
        0
    } else if !raw.is_finite() || raw > MAX_TIMER_MS as f64 {
        u64::MAX
    } else {
        raw.floor() as u64
    }
}

fn schedule_timer_with_fallback(ctx: &ApiContext, spec: TimerSpec) -> mlua::Result<String> {
    match ctx.host.timer_schedule(&ctx.ext_id, spec.clone()) {
        Ok(id) => Ok(id),
        Err(HostError::Unsupported(_)) => {
            let mut queue = ctx
                .local_timers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            queue
                .schedule(&ctx.ext_id, spec, Instant::now())
                .map_err(host_err)
        }
        Err(err) => Err(host_err(err)),
    }
}

fn build_timer_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    {
        let c = ctx.clone();
        t.set(
            "after_ms",
            lua.create_function(
                move |lua, (delay_ms, topic, cb): (f64, String, Option<Function>)| {
                    c.require_cap(ExtensionCapability::Timer, "shell.timer.after_ms")?;
                    let spec = TimerSpec::AfterMs {
                        delay_ms: sanitize_luau_timer_ms(delay_ms),
                        topic: topic.clone(),
                    }
                    .clamp_with_warn(&c.ext_id);
                    let timer_id = schedule_timer_with_fallback(&c, spec)?;
                    c.subscribe(lua, topic, cb)?;
                    Ok(timer_id)
                },
            )?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "every_ms",
            lua.create_function(
                move |lua, (interval_ms, topic, cb): (f64, String, Option<Function>)| {
                    c.require_cap(ExtensionCapability::Timer, "shell.timer.every_ms")?;
                    let spec = TimerSpec::EveryMs {
                        interval_ms: sanitize_luau_timer_ms(interval_ms),
                        topic: topic.clone(),
                    }
                    .clamp_with_warn(&c.ext_id);
                    let timer_id = schedule_timer_with_fallback(&c, spec)?;
                    c.subscribe(lua, topic, cb)?;
                    Ok(timer_id)
                },
            )?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "wall_clock",
            lua.create_function(
                move |lua, (step_ms, topic, cb): (f64, Option<String>, Option<Function>)| {
                    c.require_cap(ExtensionCapability::Timer, "shell.timer.wall_clock")?;
                    let resolved_topic = topic.unwrap_or_else(|| "timer.wall_clock".to_owned());
                    let spec = TimerSpec::WallClock {
                        step_ms: sanitize_luau_timer_ms(step_ms),
                        topic: resolved_topic.clone(),
                    }
                    .clamp_with_warn(&c.ext_id);
                    let timer_id = schedule_timer_with_fallback(&c, spec)?;
                    c.subscribe(lua, resolved_topic, cb)?;
                    Ok(timer_id)
                },
            )?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "cancel",
            lua.create_function(move |_, timer_id: String| {
                c.require_cap(ExtensionCapability::Timer, "shell.timer.cancel")?;
                match c.host.timer_cancel(&c.ext_id, &timer_id) {
                    Ok(removed) => Ok(removed),
                    Err(HostError::Unsupported(_)) => {
                        let mut queue = c
                            .local_timers
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        Ok(queue.cancel(&c.ext_id, &timer_id))
                    }
                    Err(err) => Err(host_err(err)),
                }
            })?,
        )?;
    }
    Ok(t)
}

fn build_fs_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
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
    {
        let c = ctx.clone();
        t.set(
            "exists",
            lua.create_function(move |_, path: String| {
                c.require_cap(ExtensionCapability::Fs, "shell.fs.exists")?;
                c.host.fs_exists(&c.ext_id, &path).map_err(host_err)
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
                        .host
                        .fs_watch(&c.ext_id, &path, &resolved_topic)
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
                let paths = c.host.xdg_paths().map_err(host_err)?;
                to_lua_value(lua, &paths)
            })?,
        )?;
    }
    Ok(t)
}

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

fn extract_env_map(table: Option<Table>) -> mlua::Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    if let Some(t) = table {
        for pair in t.pairs::<String, String>() {
            let (k, v) = pair?;
            out.insert(k, v);
        }
    }
    Ok(out)
}

fn build_process_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    {
        let c = ctx.clone();
        t.set(
            "run",
            lua.create_function(
                move |lua,
                      (cmd_or_opts, args_opt, opts_opt): (Value, Option<Table>, Option<Table>)| {
                    c.require_cap(ExtensionCapability::Process, "shell.process.run")?;
                    let req = match cmd_or_opts {
                        Value::String(prog) => {
                            let opts = opts_opt;
                            let stdin = opts
                                .as_ref()
                                .map(|o| o.get::<Option<String>>("stdin"))
                                .transpose()?
                                .flatten();
                            let timeout_ms = opts
                                .as_ref()
                                .map(|o| o.get::<Option<u64>>("timeout_ms"))
                                .transpose()?
                                .flatten();
                            let cwd = opts
                                .as_ref()
                                .map(|o| o.get::<Option<String>>("cwd"))
                                .transpose()?
                                .flatten();
                            let env = extract_env_map(
                                opts.as_ref()
                                    .map(|o| o.get::<Option<Table>>("env"))
                                    .transpose()?
                                    .flatten(),
                            )?;
                            ProcessRunRequest {
                                program: prog.to_str()?.to_owned(),
                                args: extract_string_list(args_opt)?,
                                stdin,
                                timeout_ms,
                                cwd,
                                env,
                            }
                        }
                        Value::Table(tbl) => {
                            let fallback_opts = opts_opt.as_ref().or(args_opt.as_ref());
                            let (program, args) =
                                if let Some(p) = tbl.get::<Option<String>>("program")? {
                                    (p, extract_string_list(tbl.get::<Option<Table>>("args")?)?)
                                } else {
                                    let argv = extract_string_list(Some(tbl.clone()))?;
                                    let Some((first, rest)) = argv.split_first() else {
                                        return Err(mlua::Error::RuntimeError(
                                            "shell.process.run requires a non-empty command"
                                                .to_owned(),
                                        ));
                                    };
                                    (first.clone(), rest.to_vec())
                                };
                            let stdin = match tbl.get::<Option<String>>("stdin")? {
                                Some(v) => Some(v),
                                None => fallback_opts
                                    .map(|o| o.get::<Option<String>>("stdin"))
                                    .transpose()?
                                    .flatten(),
                            };
                            let timeout_ms = match tbl.get::<Option<u64>>("timeout_ms")? {
                                Some(v) => Some(v),
                                None => fallback_opts
                                    .map(|o| o.get::<Option<u64>>("timeout_ms"))
                                    .transpose()?
                                    .flatten(),
                            };
                            let cwd = match tbl.get::<Option<String>>("cwd")? {
                                Some(v) => Some(v),
                                None => fallback_opts
                                    .map(|o| o.get::<Option<String>>("cwd"))
                                    .transpose()?
                                    .flatten(),
                            };
                            let env_tbl = match tbl.get::<Option<Table>>("env")? {
                                Some(t) => Some(t),
                                None => fallback_opts
                                    .map(|o| o.get::<Option<Table>>("env"))
                                    .transpose()?
                                    .flatten(),
                            };
                            ProcessRunRequest {
                                program,
                                args,
                                stdin,
                                timeout_ms,
                                cwd,
                                env: extract_env_map(env_tbl)?,
                            }
                        }
                        other => {
                            return Err(mlua::Error::RuntimeError(format!(
                                "shell.process.run expects program string or table, got {}",
                                other.type_name()
                            )));
                        }
                    };
                    let out = c
                        .with_host_io(|| c.host.process_run(&c.ext_id, req))
                        .map_err(host_err)?;
                    to_lua_value(lua, &out)
                },
            )?,
        )?;
    }

    let spawn_fn = |detached_default: bool, api_name: &'static str| -> mlua::Result<Function> {
        let c = ctx.clone();
        lua.create_function(
            move |lua, (cmd_or_opts, args_opt, opts_opt): (Value, Option<Table>, Option<Table>)| {
                c.require_cap(ExtensionCapability::Process, api_name)?;
                let req = match cmd_or_opts {
                    Value::String(prog) => {
                        let cwd = opts_opt
                            .as_ref()
                            .map(|o| o.get::<Option<String>>("cwd"))
                            .transpose()?
                            .flatten();
                        let line_topic = opts_opt
                            .as_ref()
                            .map(|o| o.get::<Option<String>>("topic"))
                            .transpose()?
                            .flatten();
                        let env = extract_env_map(
                            opts_opt
                                .as_ref()
                                .map(|o| o.get::<Option<Table>>("env"))
                                .transpose()?
                                .flatten(),
                        )?;
                        ProcessSpawnRequest {
                            program: prog.to_str()?.to_owned(),
                            args: extract_string_list(args_opt)?,
                            detached: detached_default,
                            cwd,
                            env,
                            line_topic,
                        }
                    }
                    Value::Table(tbl) => {
                        let fallback_opts = opts_opt.as_ref().or(args_opt.as_ref());
                        let (program, args) =
                            if let Some(p) = tbl.get::<Option<String>>("program")? {
                                (p, extract_string_list(tbl.get::<Option<Table>>("args")?)?)
                            } else {
                                let argv = extract_string_list(Some(tbl.clone()))?;
                                let Some((first, rest)) = argv.split_first() else {
                                    return Err(mlua::Error::RuntimeError(format!(
                                        "{api_name} requires a non-empty command"
                                    )));
                                };
                                (first.clone(), rest.to_vec())
                            };
                        let detached = match tbl.get::<Option<bool>>("detached")? {
                            Some(v) => v,
                            None => fallback_opts
                                .map(|o| o.get::<Option<bool>>("detached"))
                                .transpose()?
                                .flatten()
                                .unwrap_or(detached_default),
                        };
                        let cwd = match tbl.get::<Option<String>>("cwd")? {
                            Some(v) => Some(v),
                            None => fallback_opts
                                .map(|o| o.get::<Option<String>>("cwd"))
                                .transpose()?
                                .flatten(),
                        };
                        let env_tbl = match tbl.get::<Option<Table>>("env")? {
                            Some(t) => Some(t),
                            None => fallback_opts
                                .map(|o| o.get::<Option<Table>>("env"))
                                .transpose()?
                                .flatten(),
                        };
                        let line_topic = match tbl.get::<Option<String>>("topic")? {
                            Some(v) => Some(v),
                            None => fallback_opts
                                .map(|o| o.get::<Option<String>>("topic"))
                                .transpose()?
                                .flatten(),
                        };
                        ProcessSpawnRequest {
                            program,
                            args,
                            detached,
                            cwd,
                            env: extract_env_map(env_tbl)?,
                            line_topic,
                        }
                    }
                    other => {
                        return Err(mlua::Error::RuntimeError(format!(
                            "{api_name} expects program string or table, got {}",
                            other.type_name()
                        )));
                    }
                };
                let subscribe_topic = req.line_topic.clone();
                let pid = c
                    .with_host_io(|| c.host.process_spawn(&c.ext_id, req))
                    .map_err(host_err)?;
                if let Some(topic) = subscribe_topic {
                    c.subscribe(lua, topic, None)?;
                }
                Ok(pid)
            },
        )
    };

    t.set("spawn", spawn_fn(false, "shell.process.spawn")?)?;
    t.set(
        "spawn_detached",
        spawn_fn(true, "shell.process.spawn_detached")?,
    )?;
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
    Ok(t)
}

fn build_http_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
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
                let resp = c
                    .with_host_io(|| {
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

fn build_socket_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let socket = lua.create_table()?;

    // shell.socket.tcp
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
    socket.set("tcp", tcp)?;

    // shell.socket.unix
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
    socket.set("unix", unix)?;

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

fn build_tz_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    {
        let c = ctx.clone();
        t.set(
            "query",
            lua.create_function(move |lua, (action, params): (String, Option<Value>)| {
                c.require_cap(ExtensionCapability::Tz, "shell.tz.query")?;
                let json_params = match params {
                    Some(v) => from_lua_json(lua, v)?,
                    None => serde_json::Value::Null,
                };
                let res = c
                    .host
                    .tz_query(&c.ext_id, &action, json_params)
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    for action in [
        "offset",
        "list_zones",
        "coordinates",
        "transitions",
        "local_zone",
    ] {
        let c = ctx.clone();
        let act = action.to_owned();
        let api = format!("shell.tz.{action}");
        t.set(
            action,
            lua.create_function(move |lua, params: Option<Value>| {
                c.require_cap(ExtensionCapability::Tz, &api)?;
                let json_params = match params {
                    Some(v) => from_lua_json(lua, v)?,
                    None => serde_json::Value::Null,
                };
                let res = c
                    .with_host_io(|| c.host.tz_query(&c.ext_id, &act, json_params))
                    .map_err(host_err)?;
                to_lua_json(lua, &res)
            })?,
        )?;
    }
    Ok(t)
}

// ============================================================================
// Desktop / System Service Domain Bindings
// ============================================================================

fn invoke_service(
    lua: &Lua,
    ctx: &ApiContext,
    domain: ServiceDomain,
    method: &str,
    params: serde_json::Value,
) -> mlua::Result<Value> {
    let api = format!("shell.{}.{}", domain.as_str(), method);
    ctx.require_cap(domain.required_capability(), &api)?;
    let res = ctx
        .with_host_io(|| match domain {
            ServiceDomain::Compositor => ctx.host.compositor_call(&ctx.ext_id, method, params),
            ServiceDomain::Theme => ctx.host.theme_call(&ctx.ext_id, method, params),
            ServiceDomain::Clock => ctx.host.clock_call(&ctx.ext_id, method, params),
            ServiceDomain::Config => ctx.host.config_call(&ctx.ext_id, method, params),
            ServiceDomain::Launcher => ctx.host.launcher_call(&ctx.ext_id, method, params),
            ServiceDomain::Tray => ctx.host.tray_call(&ctx.ext_id, method, params),
            ServiceDomain::Media => ctx.host.media_call(&ctx.ext_id, method, params),
            ServiceDomain::Network => ctx.host.network_call(&ctx.ext_id, method, params),
            ServiceDomain::Power => ctx.host.power_call(&ctx.ext_id, method, params),
            ServiceDomain::PipeWire => ctx.host.pipewire_call(&ctx.ext_id, method, params),
            ServiceDomain::Idle => ctx.host.idle_call(&ctx.ext_id, method, params),
            ServiceDomain::Fcitx5 => ctx.host.fcitx5_call(&ctx.ext_id, method, params),
            ServiceDomain::Bluetooth => ctx.host.bluetooth_call(&ctx.ext_id, method, params),
            ServiceDomain::Clipboard => ctx.host.clipboard_call(&ctx.ext_id, method, params),
            ServiceDomain::Notifications => {
                ctx.host.notifications_call(&ctx.ext_id, method, params)
            }
            ServiceDomain::Capture => ctx.host.capture_call(&ctx.ext_id, method, params),
            ServiceDomain::Polkit => ctx.host.polkit_call(&ctx.ext_id, method, params),
            ServiceDomain::Portal => ctx.host.portal_call(&ctx.ext_id, method, params),
            ServiceDomain::Lock => ctx.host.lock_call(&ctx.ext_id, method, params),
        })
        .map_err(host_err)?;
    to_lua_json(lua, &res)
}

fn build_service_base(
    lua: &Lua,
    ctx: &ApiContext,
    domain: ServiceDomain,
    methods: &[&'static str],
    change_topic: &'static str,
) -> mlua::Result<Table> {
    let t = lua.create_table()?;

    // Generic `.call(method, params?)`
    {
        let c = ctx.clone();
        t.set(
            "call",
            lua.create_function(move |lua, (method, params): (String, Option<Value>)| {
                let json_params = match params {
                    Some(v) => from_lua_json(lua, v)?,
                    None => serde_json::Value::Null,
                };
                invoke_service(lua, &c, domain, &method, json_params)
            })?,
        )?;
    }

    // Standard `.on_change(cb?)`
    {
        let c = ctx.clone();
        let topic = change_topic.to_owned();
        let api = format!("shell.{}.on_change", domain.as_str());
        t.set(
            "on_change",
            lua.create_function(move |lua, cb: Option<Function>| {
                c.require_cap(domain.required_capability(), &api)?;
                c.subscribe(lua, topic.clone(), cb)
            })?,
        )?;
    }

    // Named convenience methods forwarding positional args or single param table cleanly
    for &method in methods {
        let c = ctx.clone();
        t.set(
            method,
            lua.create_function(move |lua, args: MultiValue| {
                let params = multi_args_to_json(lua, args)?;
                invoke_service(lua, &c, domain, method, params)
            })?,
        )?;
    }

    Ok(t)
}

fn multi_args_to_json(lua: &Lua, args: MultiValue) -> mlua::Result<serde_json::Value> {
    let mut iter = args.into_iter();
    let Some(first) = iter.next() else {
        return Ok(serde_json::Value::Null);
    };
    let rest: Vec<Value> = iter.collect();
    if rest.is_empty() {
        from_lua_json(lua, first)
    } else {
        let mut arr = Vec::with_capacity(1 + rest.len());
        arr.push(from_lua_json(lua, first)?);
        for v in rest {
            arr.push(from_lua_json(lua, v)?);
        }
        Ok(serde_json::Value::Array(arr))
    }
}

fn parse_lua_strict_i32(val: &Value, api: &str) -> mlua::Result<i32> {
    match val {
        Value::Integer(i) => i32::try_from(*i).map_err(|_| {
            mlua::Error::RuntimeError(format!("{api} expects a finite 32-bit integer, got {i}"))
        }),
        Value::Number(n) => {
            if !n.is_finite()
                || n.fract() != 0.0
                || *n < f64::from(i32::MIN)
                || *n > f64::from(i32::MAX)
            {
                return Err(mlua::Error::RuntimeError(format!(
                    "{api} expects a finite 32-bit integer, got {n}"
                )));
            }
            Ok(*n as i32)
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects a finite 32-bit integer, got {}",
            other.type_name()
        ))),
    }
}

fn parse_lua_strict_u32(val: &Value, api: &str) -> mlua::Result<u32> {
    match val {
        Value::Integer(i) => u32::try_from(*i).map_err(|_| {
            mlua::Error::RuntimeError(format!(
                "{api} expects a non-negative 32-bit integer, got {i}"
            ))
        }),
        Value::Number(n) => {
            if !n.is_finite() || n.fract() != 0.0 || *n < 0.0 || *n > f64::from(u32::MAX) {
                return Err(mlua::Error::RuntimeError(format!(
                    "{api} expects a non-negative 32-bit integer, got {n}"
                )));
            }
            Ok(*n as u32)
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects a non-negative 32-bit integer, got {}",
            other.type_name()
        ))),
    }
}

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
        Value::Table(tbl) => {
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
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects boolean `enabled` or patch table, got {}",
            other.type_name()
        ))),
    }
}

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

fn parse_lua_strict_i64(val: &Value, api: &str) -> mlua::Result<i64> {
    match val {
        Value::Integer(i) => Ok(*i),
        Value::Number(n) => {
            // 2^63 as f64 is exact (9223372036854775808.0); i64::MAX is strictly less than 2^63.
            const MIN_I64_F64: f64 = -9_223_372_036_854_775_808.0;
            const TWO_POW_63_F64: f64 = 9_223_372_036_854_775_808.0;
            if !n.is_finite() || n.fract() != 0.0 || *n < MIN_I64_F64 || *n >= TWO_POW_63_F64 {
                return Err(mlua::Error::RuntimeError(format!(
                    "{api} expects a finite 64-bit integer, got {n}"
                )));
            }
            Ok(*n as i64)
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects a finite 64-bit integer, got {}",
            other.type_name()
        ))),
    }
}

fn parse_lua_strict_non_neg_i64(val: &Value, api: &str) -> mlua::Result<i64> {
    let parsed = parse_lua_strict_i64(val, api)?;
    if parsed < 0 {
        return Err(mlua::Error::RuntimeError(format!(
            "{api} expects a non-negative finite 64-bit integer, got {parsed}"
        )));
    }
    Ok(parsed)
}

fn parse_lua_finite_f64(val: &Value, api: &str) -> mlua::Result<f64> {
    match val {
        Value::Integer(i) => Ok(*i as f64),
        Value::Number(n) if n.is_finite() => Ok(*n),
        Value::Number(n) => Err(mlua::Error::RuntimeError(format!(
            "{api} expects a finite number, got {n}"
        ))),
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects a finite number, got {}",
            other.type_name()
        ))),
    }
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
        Some(Value::Table(tbl)) => {
            let mut matched: Option<(&'static str, String)> = None;
            for key in ["connector", "monitor", "name", "output"] {
                let field: Value = tbl.get(key)?;
                if !matches!(field, Value::Nil) {
                    let parsed = parse_optional_output_arg(Some(field), api)?;
                    if matched.is_none()
                        && let Some(val) = parsed
                    {
                        matched = Some((key, val));
                    }
                }
            }
            if let Some((key, val)) = matched {
                let mut map = serde_json::Map::new();
                map.insert(key.to_owned(), serde_json::json!(val));
                Ok(serde_json::Value::Object(map))
            } else {
                for pair in tbl.pairs::<Value, Value>() {
                    let (k, _) = pair?;
                    let is_known = matches!(
                        k,
                        Value::String(ref s)
                            if matches!(
                                s.to_str().ok().as_deref(),
                                Some("connector" | "monitor" | "name" | "output")
                            )
                    );
                    if !is_known {
                        return Err(mlua::Error::RuntimeError(format!(
                            "{api} expects optional string `connector`/`monitor`/`name`/`output`"
                        )));
                    }
                }
                Ok(serde_json::Value::Null)
            }
        }
        Some(other) => Err(mlua::Error::RuntimeError(format!(
            "{api} expects nil, string output/connector, or table, got {}",
            other.type_name()
        ))),
    }
}

fn parse_brightness_set_args(
    first: Value,
    second: Option<Value>,
    api: &str,
) -> mlua::Result<serde_json::Value> {
    match first {
        Value::Table(tbl) => {
            let mut matched_num: Option<(&'static str, u32)> = None;
            for key in ["percent", "value", "brightness"] {
                let raw: Value = tbl.get(key)?;
                if !matches!(raw, Value::Nil) {
                    let n = parse_lua_strict_u32(&raw, api)?;
                    if n > 100 {
                        return Err(mlua::Error::RuntimeError(format!(
                            "{api} expects integer percent in 0..=100, got {n}"
                        )));
                    }
                    if matched_num.is_none() {
                        matched_num = Some((key, n));
                    }
                }
            }
            let (num_key, num_val) = matched_num.ok_or_else(|| {
                mlua::Error::RuntimeError(format!("{api} requires integer `percent` in 0..=100"))
            })?;
            let mut matched_output: Option<(&'static str, String)> = None;
            for key in ["connector", "monitor", "name", "output"] {
                let raw: Value = tbl.get(key)?;
                if !matches!(raw, Value::Nil) {
                    let parsed = parse_optional_output_arg(Some(raw), api)?;
                    if matched_output.is_none()
                        && let Some(val) = parsed
                    {
                        matched_output = Some((key, val));
                    }
                }
            }
            let mut map = serde_json::Map::new();
            map.insert(num_key.to_owned(), serde_json::json!(num_val));
            if let Some((out_key, out_val)) = matched_output {
                map.insert(out_key.to_owned(), serde_json::json!(out_val));
            }
            Ok(serde_json::Value::Object(map))
        }
        other => {
            let n = parse_lua_strict_u32(&other, api)?;
            if n > 100 {
                return Err(mlua::Error::RuntimeError(format!(
                    "{api} expects integer percent in 0..=100, got {n}"
                )));
            }
            if let Some(output) = parse_optional_output_arg(second, api)? {
                Ok(serde_json::json!([n, output]))
            } else {
                Ok(serde_json::json!(n))
            }
        }
    }
}

fn parse_brightness_adjust_args(
    first: Value,
    second: Option<Value>,
    api: &str,
) -> mlua::Result<serde_json::Value> {
    match first {
        Value::Table(tbl) => {
            let mut matched_num: Option<(&'static str, i32)> = None;
            for key in ["delta", "step"] {
                let raw: Value = tbl.get(key)?;
                if !matches!(raw, Value::Nil) {
                    let n = parse_lua_strict_i32(&raw, api)?;
                    if !(-100..=100).contains(&n) {
                        return Err(mlua::Error::RuntimeError(format!(
                            "{api} expects integer delta in -100..=100, got {n}"
                        )));
                    }
                    if matched_num.is_none() {
                        matched_num = Some((key, n));
                    }
                }
            }
            let (num_key, num_val) = matched_num.ok_or_else(|| {
                mlua::Error::RuntimeError(format!("{api} requires integer `delta` in -100..=100"))
            })?;
            let mut matched_output: Option<(&'static str, String)> = None;
            for key in ["connector", "monitor", "name", "output"] {
                let raw: Value = tbl.get(key)?;
                if !matches!(raw, Value::Nil) {
                    let parsed = parse_optional_output_arg(Some(raw), api)?;
                    if matched_output.is_none()
                        && let Some(val) = parsed
                    {
                        matched_output = Some((key, val));
                    }
                }
            }
            let mut map = serde_json::Map::new();
            map.insert(num_key.to_owned(), serde_json::json!(num_val));
            if let Some((out_key, out_val)) = matched_output {
                map.insert(out_key.to_owned(), serde_json::json!(out_val));
            }
            Ok(serde_json::Value::Object(map))
        }
        other => {
            let n = parse_lua_strict_i32(&other, api)?;
            if !(-100..=100).contains(&n) {
                return Err(mlua::Error::RuntimeError(format!(
                    "{api} expects integer delta in -100..=100, got {n}"
                )));
            }
            if let Some(output) = parse_optional_output_arg(second, api)? {
                Ok(serde_json::json!([n, output]))
            } else {
                Ok(serde_json::json!(n))
            }
        }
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
    {
        let c = ctx.clone();
        let api = format!("{prefix}.brightness_get");
        t.set(
            "brightness_get",
            lua.create_function(move |lua, raw: Option<Value>| {
                let params = parse_brightness_get_args(raw, &api)?;
                invoke_service(lua, &c, ServiceDomain::Compositor, "brightness_get", params)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        let api = format!("{prefix}.brightness_set");
        t.set(
            "brightness_set",
            lua.create_function(move |lua, (first, second): (Value, Option<Value>)| {
                let params = parse_brightness_set_args(first, second, &api)?;
                invoke_service(lua, &c, ServiceDomain::Compositor, "brightness_set", params)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        let api = format!("{prefix}.brightness_adjust");
        t.set(
            "brightness_adjust",
            lua.create_function(move |lua, (first, second): (Value, Option<Value>)| {
                let params = parse_brightness_adjust_args(first, second, &api)?;
                invoke_service(
                    lua,
                    &c,
                    ServiceDomain::Compositor,
                    "brightness_adjust",
                    params,
                )
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "brightness_list",
            lua.create_function(move |lua, ()| {
                invoke_service(
                    lua,
                    &c,
                    ServiceDomain::Compositor,
                    "brightness_list",
                    serde_json::Value::Null,
                )
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        let api = format!("{prefix}.kbd_brightness_set");
        t.set(
            "kbd_brightness_set",
            lua.create_function(move |lua, raw: Value| {
                let pct = parse_kbd_brightness_percent(raw, &api)?;
                invoke_service(
                    lua,
                    &c,
                    ServiceDomain::Compositor,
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
                invoke_service(
                    lua,
                    &c,
                    ServiceDomain::Compositor,
                    "kbd_brightness_adjust",
                    serde_json::json!({ "delta": delta }),
                )
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "night_light_status",
            lua.create_function(move |lua, ()| {
                invoke_service(
                    lua,
                    &c,
                    ServiceDomain::Compositor,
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
                invoke_service(
                    lua,
                    &c,
                    ServiceDomain::Compositor,
                    "night_light_set",
                    params,
                )
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "toggle_night_light",
            lua.create_function(move |lua, ()| {
                invoke_service(
                    lua,
                    &c,
                    ServiceDomain::Compositor,
                    "toggle_night_light",
                    serde_json::Value::Null,
                )
            })?,
        )?;
    }
    Ok(())
}

fn build_compositor_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = build_service_base(
        lua,
        ctx,
        ServiceDomain::Compositor,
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
    for &method_name in &["switch_keyboard_layout", "cycle_xkb_layout"] {
        let c = ctx.clone();
        let api = format!("shell.compositor.{method_name}");
        t.set(
            method_name,
            lua.create_function(move |lua, raw: Option<Value>| {
                let params = parse_switch_keyboard_layout_args(raw, &api)?;
                invoke_service(
                    lua,
                    &c,
                    ServiceDomain::Compositor,
                    "switch_keyboard_layout",
                    params,
                )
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
                invoke_service(
                    lua,
                    &c,
                    ServiceDomain::Compositor,
                    "set_keyboard_layout",
                    params,
                )
            })?,
        )?;
    }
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

fn build_monitor_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = build_service_base(
        lua,
        ctx,
        ServiceDomain::Compositor,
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
                invoke_service(lua, &c, ServiceDomain::Compositor, normalized, json_params)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "snapshot",
            lua.create_function(move |lua, ()| {
                invoke_service(
                    lua,
                    &c,
                    ServiceDomain::Compositor,
                    "monitor_snapshot",
                    serde_json::Value::Null,
                )
            })?,
        )?;
    }
    attach_monitor_control_methods(lua, ctx, &t, "shell.monitor")?;
    Ok(t)
}

fn build_capture_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = build_service_base(
        lua,
        ctx,
        ServiceDomain::Capture,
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

fn build_clock_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    build_service_base(
        lua,
        ctx,
        ServiceDomain::Clock,
        &["now", "format"],
        "clock.changed",
    )
}

fn build_launcher_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = build_service_base(
        lua,
        ctx,
        ServiceDomain::Launcher,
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
            if !n.is_finite() || n.fract() != 0.0 || n < 1.0 || n > f64::from(u32::MAX) {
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
            if !n.is_finite() || n.fract() != 0.0 || n < 1.0 {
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

fn parse_lua_non_empty_string(val: Value, field: &str, api: &str) -> mlua::Result<String> {
    match val {
        Value::String(s) => {
            let text = s.to_str()?.to_owned();
            if text.trim().is_empty() {
                return Err(mlua::Error::RuntimeError(format!(
                    "{api} expects non-empty {field}"
                )));
            }
            Ok(text)
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects string {field}, got {}",
            other.type_name()
        ))),
    }
}

fn parse_lua_bool(val: Value, field: &str, api: &str) -> mlua::Result<bool> {
    match val {
        Value::Boolean(b) => Ok(b),
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects boolean {field}, got {}",
            other.type_name()
        ))),
    }
}

fn build_notifications_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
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
                invoke_service(
                    lua,
                    &c,
                    ServiceDomain::Notifications,
                    &method_name,
                    json_params,
                )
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
    {
        let c = ctx.clone();
        t.set(
            "is_dnd",
            lua.create_function(move |_, ()| {
                c.require_cap(
                    ExtensionCapability::Notifications,
                    "shell.notifications.is_dnd",
                )?;
                c.with_host_io(|| c.host.notifications_is_dnd(&c.ext_id))
                    .map_err(host_err)
            })?,
        )?;
    }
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
    {
        let c = ctx.clone();
        t.set(
            "toggle_dnd",
            lua.create_function(move |_, ()| {
                c.require_cap(
                    ExtensionCapability::Notifications,
                    "shell.notifications.toggle_dnd",
                )?;
                c.with_host_io(|| c.host.notifications_toggle_dnd(&c.ext_id))
                    .map_err(host_err)
            })?,
        )?;
    }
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
    {
        let c = ctx.clone();
        t.set(
            "dismiss_all",
            lua.create_function(move |_, ()| {
                c.require_cap(
                    ExtensionCapability::Notifications,
                    "shell.notifications.dismiss_all",
                )?;
                c.with_host_io(|| c.host.notifications_dismiss_all(&c.ext_id))
                    .map_err(host_err)
            })?,
        )?;
    }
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
    {
        let c = ctx.clone();
        t.set(
            "mark_all_read",
            lua.create_function(move |_, ()| {
                c.require_cap(
                    ExtensionCapability::Notifications,
                    "shell.notifications.mark_all_read",
                )?;
                c.with_host_io(|| c.host.notifications_mark_all_read(&c.ext_id))
                    .map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "remove_history",
            lua.create_function(move |_, id: Value| {
                c.require_cap(
                    ExtensionCapability::Notifications,
                    "shell.notifications.remove_history",
                )?;
                let parsed_id =
                    parse_lua_notification_id(id, "shell.notifications.remove_history")?;
                c.with_host_io(|| c.host.notifications_remove_history(&c.ext_id, parsed_id))
                    .map_err(host_err)
            })?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "clear_history",
            lua.create_function(move |_, ()| {
                c.require_cap(
                    ExtensionCapability::Notifications,
                    "shell.notifications.clear_history",
                )?;
                c.with_host_io(|| c.host.notifications_clear_history(&c.ext_id))
                    .map_err(host_err)
            })?,
        )?;
    }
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
    {
        let c = ctx.clone();
        t.set(
            "send_test",
            lua.create_function(move |_, ()| {
                c.require_cap(
                    ExtensionCapability::Notifications,
                    "shell.notifications.send_test",
                )?;
                c.with_host_io(|| c.host.notifications_send_test(&c.ext_id))
                    .map_err(host_err)
            })?,
        )?;
    }

    Ok(t)
}

fn build_tray_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    build_service_base(
        lua,
        ctx,
        ServiceDomain::Tray,
        &[
            "items",
            "activate",
            "secondary_activate",
            "scroll",
            "open_dbusmenu",
            "click_menu_item",
            "context_menu_fallback",
        ],
        "tray.changed",
    )
}

fn parse_media_seek_offset_us(raw: Value, api: &str) -> mlua::Result<i64> {
    match raw {
        Value::Table(tbl) => {
            for key in ["offset_us", "offset", "delta_us", "delta"] {
                let v: Value = tbl.get(key)?;
                if !matches!(v, Value::Nil) {
                    return parse_lua_strict_i64(&v, api);
                }
            }
            Err(mlua::Error::RuntimeError(format!(
                "{api} requires finite 64-bit integer `offset_us`"
            )))
        }
        other => parse_lua_strict_i64(&other, api),
    }
}

fn parse_media_position_us(raw: Value, api: &str) -> mlua::Result<i64> {
    match raw {
        Value::Table(tbl) => {
            for key in ["position_us", "position"] {
                let v: Value = tbl.get(key)?;
                if !matches!(v, Value::Nil) {
                    return parse_lua_strict_non_neg_i64(&v, api);
                }
            }
            Err(mlua::Error::RuntimeError(format!(
                "{api} requires non-negative finite 64-bit integer `position_us`"
            )))
        }
        other => parse_lua_strict_non_neg_i64(&other, api),
    }
}

fn parse_vpn_target(raw: Value, api: &str) -> mlua::Result<String> {
    match raw {
        Value::String(_) => parse_lua_non_empty_string(raw, "uuid_or_name", api),
        Value::Table(tbl) => {
            for key in ["uuid", "name", "id", "vpn"] {
                let v: Value = tbl.get(key)?;
                if !matches!(v, Value::Nil) {
                    return parse_lua_non_empty_string(v, key, api);
                }
            }
            Err(mlua::Error::RuntimeError(format!(
                "{api} requires non-empty string `uuid` or `name`"
            )))
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects non-empty string VPN uuid/name or table, got {}",
            other.type_name()
        ))),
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

fn parse_fcitx5_im_name(raw: Value, api: &str) -> mlua::Result<String> {
    match raw {
        Value::String(_) => parse_lua_non_empty_string(raw, "name", api),
        Value::Table(tbl) => {
            for key in ["im_name", "im", "name"] {
                let v: Value = tbl.get(key)?;
                if !matches!(v, Value::Nil) {
                    return parse_lua_non_empty_string(v, key, api);
                }
            }
            Err(mlua::Error::RuntimeError(format!(
                "{api} requires non-empty input method name"
            )))
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "{api} expects non-empty input method name or table, got {}",
            other.type_name()
        ))),
    }
}

fn build_media_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = build_service_base(
        lua,
        ctx,
        ServiceDomain::Media,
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
                let offset_us = parse_media_seek_offset_us(raw, "shell.media.seek")?;
                invoke_service(
                    lua,
                    &c,
                    ServiceDomain::Media,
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
                let position_us = parse_media_position_us(raw, "shell.media.set_position")?;
                invoke_service(
                    lua,
                    &c,
                    ServiceDomain::Media,
                    "set_position",
                    serde_json::json!({ "position_us": position_us }),
                )
            })?,
        )?;
    }
    Ok(t)
}

fn build_network_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = build_service_base(
        lua,
        ctx,
        ServiceDomain::Network,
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
                let target = parse_vpn_target(raw, &api)?;
                invoke_service(
                    lua,
                    &c,
                    ServiceDomain::Network,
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

fn build_power_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = build_service_base(
        lua,
        ctx,
        ServiceDomain::Power,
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
                invoke_service(lua, &c, ServiceDomain::Power, "set_charge_limit", params)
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
                invoke_service(lua, &c, ServiceDomain::Power, "session_action", params)
            })?,
        )?;
    }
    Ok(t)
}

fn build_pipewire_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    build_service_base(
        lua,
        ctx,
        ServiceDomain::PipeWire,
        &[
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
        ],
        "pipewire.changed",
    )
}

fn build_idle_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    build_service_base(
        lua,
        ctx,
        ServiceDomain::Idle,
        &[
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
        ],
        "idle.changed",
    )
}

fn build_fcitx5_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = build_service_base(
        lua,
        ctx,
        ServiceDomain::Fcitx5,
        &["state", "status", "cycle", "toggle", "set_current_im"],
        "fcitx5.changed",
    )?;
    {
        let c = ctx.clone();
        t.set(
            "set_im",
            lua.create_function(move |lua, raw: Value| {
                c.require_cap(ExtensionCapability::Fcitx5, "shell.fcitx5.set_im")?;
                let name = parse_fcitx5_im_name(raw, "shell.fcitx5.set_im")?;
                invoke_service(
                    lua,
                    &c,
                    ServiceDomain::Fcitx5,
                    "set_current_im",
                    serde_json::json!(name),
                )
            })?,
        )?;
    }
    Ok(t)
}

fn build_bluetooth_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    build_service_base(
        lua,
        ctx,
        ServiceDomain::Bluetooth,
        &[
            "status",
            "set_powered",
            "set_discovery",
            "connect",
            "disconnect",
            "pair",
            "remove",
            "set_trusted",
        ],
        "bluetooth.changed",
    )
}

fn build_polkit_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    build_service_base(
        lua,
        ctx,
        ServiceDomain::Polkit,
        &[
            "snapshot",
            "state",
            "status",
            "active",
            "queue",
            "respond",
            "submit",
            "cancel",
            "select_identity",
            "unlock_drive",
        ],
        "polkit.changed",
    )
}

fn build_portal_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    build_service_base(
        lua,
        ctx,
        ServiceDomain::Portal,
        &["snapshot", "active", "confirm", "cancel"],
        "portal.changed",
    )
}

fn build_lock_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    build_service_base(
        lua,
        ctx,
        ServiceDomain::Lock,
        &["status", "is_locked", "lock"],
        "lock.changed",
    )
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use mlua::Lua;
    use serde_json::{Value, json};

    use super::*;
    use crate::host_bridge::HostBridge;

    #[derive(Default)]
    struct RecordingBridge {
        calls: Mutex<Vec<(String, String, Value)>>,
    }

    impl RecordingBridge {
        fn take_calls(&self) -> Vec<(String, String, Value)> {
            let mut guard = self
                .calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        }
    }

    impl HostBridge for RecordingBridge {
        fn compositor_call(
            &self,
            _ext_id: &str,
            method: &str,
            params: Value,
        ) -> crate::HostResult<Value> {
            self.calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(("compositor".to_owned(), method.to_owned(), params));
            Ok(json!({ "ok": true }))
        }

        fn power_call(
            &self,
            _ext_id: &str,
            method: &str,
            params: Value,
        ) -> crate::HostResult<Value> {
            self.calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(("power".to_owned(), method.to_owned(), params));
            Ok(json!({ "ok": true }))
        }

        fn media_call(
            &self,
            _ext_id: &str,
            method: &str,
            params: Value,
        ) -> crate::HostResult<Value> {
            self.calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(("media".to_owned(), method.to_owned(), params));
            Ok(json!({ "ok": true }))
        }

        fn clipboard_call(
            &self,
            _ext_id: &str,
            method: &str,
            params: Value,
        ) -> crate::HostResult<Value> {
            self.calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(("clipboard".to_owned(), method.to_owned(), params));
            Ok(json!({ "ok": true }))
        }

        fn network_call(
            &self,
            _ext_id: &str,
            method: &str,
            params: Value,
        ) -> crate::HostResult<Value> {
            self.calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(("network".to_owned(), method.to_owned(), params));
            Ok(json!({ "ok": true }))
        }

        fn fcitx5_call(
            &self,
            _ext_id: &str,
            method: &str,
            params: Value,
        ) -> crate::HostResult<Value> {
            self.calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(("fcitx5".to_owned(), method.to_owned(), params));
            Ok(json!({ "ok": true }))
        }

        fn theme_call(
            &self,
            _ext_id: &str,
            method: &str,
            params: Value,
        ) -> crate::HostResult<Value> {
            self.calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(("theme".to_owned(), method.to_owned(), params));
            Ok(json!({ "ok": true }))
        }
    }

    fn setup_shell(
        caps: &[ExtensionCapability],
    ) -> (Lua, Arc<RecordingBridge>, Arc<Mutex<ExtensionBindings>>) {
        let lua = Lua::new();
        let bridge = Arc::new(RecordingBridge::default());
        let bindings = Arc::new(Mutex::new(ExtensionBindings::default()));
        let shell = register_shell_module(
            &lua,
            "test.ext",
            caps,
            &serde_json::Map::new(),
            Arc::clone(&bridge) as Arc<dyn HostBridge>,
            Arc::clone(&bindings),
        )
        .expect("register shell module");
        lua.globals().set("shell", shell).expect("set shell global");
        (lua, bridge, bindings)
    }

    #[test]
    fn monitor_topic_requires_compositor_capability() {
        assert_eq!(
            required_capability_for_topic("monitor.changed"),
            Some(ExtensionCapability::Compositor)
        );
        let (lua_denied, _, _) = setup_shell(&[]);
        assert!(
            lua_denied
                .load(r#"shell.on("monitor.changed")"#)
                .exec()
                .is_err()
        );

        let (lua_allowed, _, bindings) = setup_shell(&[ExtensionCapability::Compositor]);
        lua_allowed
            .load(r#"shell.on("monitor.changed")"#)
            .exec()
            .expect("subscribe monitor.changed");
        assert!(
            bindings
                .lock()
                .expect("lock bindings")
                .subscribed_topics
                .contains("monitor.changed")
        );
    }

    #[test]
    fn kbd_brightness_and_night_light_enforce_strict_finite_integer_validation() {
        let (lua, bridge, _) = setup_shell(&[ExtensionCapability::Compositor]);

        lua.load(
            r#"
            shell.compositor.kbd_brightness_set(0)
            shell.compositor.kbd_brightness_set(100)
            shell.monitor.kbd_brightness_set({ percent = 50 })
            shell.compositor.kbd_brightness_adjust(-25)
            shell.monitor.kbd_brightness_adjust({ delta = 25 })
            shell.compositor.night_light_set(true, 3800)
            shell.monitor.night_light_set(false)
            shell.compositor.night_light_set({ enabled = true, temperature_k = 4200, mode = "manual" })
            shell.monitor.snapshot()
            shell.monitor.call("snapshot")
            shell.compositor.keybinds()
            "#,
        )
        .exec()
        .expect("valid monitor/compositor calls");

        let calls = bridge.take_calls();
        assert_eq!(
            calls,
            vec![
                (
                    "compositor".to_owned(),
                    "kbd_brightness_set".to_owned(),
                    json!({ "percent": 0 })
                ),
                (
                    "compositor".to_owned(),
                    "kbd_brightness_set".to_owned(),
                    json!({ "percent": 100 })
                ),
                (
                    "compositor".to_owned(),
                    "kbd_brightness_set".to_owned(),
                    json!({ "percent": 50 })
                ),
                (
                    "compositor".to_owned(),
                    "kbd_brightness_adjust".to_owned(),
                    json!({ "delta": -25 })
                ),
                (
                    "compositor".to_owned(),
                    "kbd_brightness_adjust".to_owned(),
                    json!({ "delta": 25 })
                ),
                (
                    "compositor".to_owned(),
                    "night_light_set".to_owned(),
                    json!({ "enabled": true, "kelvin": 3800 })
                ),
                (
                    "compositor".to_owned(),
                    "night_light_set".to_owned(),
                    json!({ "enabled": false })
                ),
                (
                    "compositor".to_owned(),
                    "night_light_set".to_owned(),
                    json!({ "enabled": true, "mode": "manual", "temperature_k": 4200 })
                ),
                (
                    "compositor".to_owned(),
                    "monitor_snapshot".to_owned(),
                    Value::Null
                ),
                (
                    "compositor".to_owned(),
                    "monitor_snapshot".to_owned(),
                    Value::Null
                ),
                ("compositor".to_owned(), "keybinds".to_owned(), Value::Null),
            ]
        );

        // Reject NaN, Inf, fractional, and out-of-range values with zero silent coercion.
        for bad_script in [
            "shell.compositor.kbd_brightness_set(0/0)",
            "shell.compositor.kbd_brightness_set(math.huge)",
            "shell.compositor.kbd_brightness_set(-1)",
            "shell.compositor.kbd_brightness_set(101)",
            "shell.compositor.kbd_brightness_set(12.5)",
            "shell.compositor.kbd_brightness_adjust(0/0)",
            "shell.compositor.kbd_brightness_adjust(math.huge)",
            "shell.compositor.kbd_brightness_adjust(101)",
            "shell.compositor.kbd_brightness_adjust(-101)",
            "shell.compositor.kbd_brightness_adjust(5.5)",
            "shell.compositor.night_light_set(true, 0/0)",
            "shell.compositor.night_light_set(true, math.huge)",
            "shell.compositor.night_light_set(true, -3500)",
            "shell.compositor.night_light_set({ enabled = true, kelvin = 0/0 })",
            "shell.compositor.night_light_set('manual')",
        ] {
            assert!(
                lua.load(bad_script).exec().is_err(),
                "expected strict rejection for `{bad_script}`"
            );
        }
        assert!(bridge.take_calls().is_empty());
    }

    #[test]
    fn power_session_action_and_capabilities_enforce_validation_and_capability_gating() {
        let (lua_denied, _, _) = setup_shell(&[]);
        assert!(
            lua_denied
                .load("shell.power.capabilities()")
                .exec()
                .is_err()
        );
        assert!(
            lua_denied
                .load(r#"shell.power.session_action("reboot", false)"#)
                .exec()
                .is_err()
        );

        let (lua, bridge, _) = setup_shell(&[ExtensionCapability::Power]);
        lua.load(
            r#"
            shell.power.capabilities()
            shell.power.session_action("logout")
            shell.power.session_action("reboot", true)
            shell.power.session_action({ action = "shutdown", skip_confirm = false })
            shell.power.session_action("poweroff", true)
            "#,
        )
        .exec()
        .expect("valid power calls");

        assert_eq!(
            bridge.take_calls(),
            vec![
                ("power".to_owned(), "capabilities".to_owned(), Value::Null),
                (
                    "power".to_owned(),
                    "session_action".to_owned(),
                    json!({ "action": "logout", "skip_confirm": false })
                ),
                (
                    "power".to_owned(),
                    "session_action".to_owned(),
                    json!({ "action": "reboot", "skip_confirm": true })
                ),
                (
                    "power".to_owned(),
                    "session_action".to_owned(),
                    json!({ "action": "shutdown", "skip_confirm": false })
                ),
                (
                    "power".to_owned(),
                    "session_action".to_owned(),
                    json!({ "action": "shutdown", "skip_confirm": true })
                ),
            ]
        );

        for bad_script in [
            r#"shell.power.session_action("hibernate")"#,
            r#"shell.power.session_action("")"#,
            r#"shell.power.session_action(123)"#,
            r#"shell.power.session_action("reboot", 1)"#,
            r#"shell.power.session_action("reboot", "true")"#,
            r#"shell.power.session_action({ action = "reboot", skip_confirm = "yes" })"#,
        ] {
            assert!(
                lua.load(bad_script).exec().is_err(),
                "expected strict rejection for `{bad_script}`"
            );
        }
        assert!(bridge.take_calls().is_empty());
    }

    #[test]
    fn wave8_bindings_enforce_strict_validation_and_capability_gating() {
        // Capability denial when capabilities are missing.
        let (lua_denied, _, _) = setup_shell(&[]);
        for denied_script in [
            "shell.media.seek(5000000)",
            "shell.media.set_position(1000000)",
            "shell.media.refresh_position()",
            r#"shell.clipboard.pin("abc")"#,
            r#"shell.clipboard.unpin("abc")"#,
            r#"shell.clipboard.toggle_pin("abc")"#,
            "shell.clipboard.clear(true)",
            "shell.network.vpn_list()",
            r#"shell.network.vpn_connect("wg0")"#,
            r#"shell.network.vpn_disconnect("wg0")"#,
            "shell.power.set_charge_limit(true, 80)",
            "shell.power.top_up_once()",
            "shell.power.cancel_top_up()",
            r#"shell.fcitx5.set_im("mozc")"#,
            "shell.compositor.brightness_list()",
            "shell.compositor.night_light_status()",
            "shell.compositor.set_night_light(true, 3800)",
            "shell.compositor.toggle_night_light()",
            "shell.compositor.cycle_xkb_layout(1)",
            "shell.compositor.set_xkb_layout(0)",
        ] {
            assert!(
                lua_denied.load(denied_script).exec().is_err(),
                "expected capability denial for `{denied_script}`"
            );
        }

        // Valid calls with all capabilities enabled.
        let (lua, bridge, _) = setup_shell(&[
            ExtensionCapability::Media,
            ExtensionCapability::Clipboard,
            ExtensionCapability::Network,
            ExtensionCapability::Power,
            ExtensionCapability::Fcitx5,
            ExtensionCapability::Compositor,
            ExtensionCapability::Theme,
        ]);
        lua.load(
            r#"
            shell.media.seek(-5000000)
            shell.media.seek({ offset_us = 10000000 })
            shell.media.set_position(0)
            shell.media.set_position({ position_us = 42000000 })
            shell.media.refresh_position()
            shell.clipboard.pin("entry-1")
            shell.clipboard.unpin("entry-1")
            shell.clipboard.toggle_pin("entry-2")
            shell.clipboard.clear()
            shell.clipboard.clear(true)
            shell.clipboard.clear({ include_pinned = false })
            shell.network.vpn_list()
            shell.network.vpn_connect("vpn-uuid-1")
            shell.network.vpn_disconnect({ uuid = "vpn-uuid-1" })
            shell.power.set_charge_limit(true, 80)
            shell.power.set_charge_limit(false)
            shell.power.set_charge_limit({ enabled = true, percent = 95 })
            shell.power.top_up_once()
            shell.power.cancel_top_up()
            shell.fcitx5.set_im("mozc")
            shell.compositor.brightness_list()
            shell.compositor.brightness_get()
            shell.compositor.brightness_get("DP-1")
            shell.compositor.brightness_get({ output = "eDP-1" })
            shell.compositor.brightness_set(70, "DP-1")
            shell.compositor.brightness_adjust(-10, "eDP-1")
            shell.compositor.night_light_status()
            shell.compositor.set_night_light(true, 4000)
            shell.compositor.toggle_night_light()
            shell.compositor.cycle_xkb_layout()
            shell.compositor.cycle_xkb_layout(-1)
            shell.compositor.set_xkb_layout(1)
            shell.theme.preview_colors("nord")
            shell.theme.preview_colors()
            shell.theme.remove("my-theme")
            shell.theme.set_text_size(14.5)
            shell.theme.set_text_size({ size = 16 })
            "#,
        )
        .exec()
        .expect("valid wave 8.1 calls");

        assert_eq!(
            bridge.take_calls(),
            vec![
                (
                    "media".to_owned(),
                    "seek".to_owned(),
                    json!({ "offset_us": -5_000_000 })
                ),
                (
                    "media".to_owned(),
                    "seek".to_owned(),
                    json!({ "offset_us": 10_000_000 })
                ),
                (
                    "media".to_owned(),
                    "set_position".to_owned(),
                    json!({ "position_us": 0 })
                ),
                (
                    "media".to_owned(),
                    "set_position".to_owned(),
                    json!({ "position_us": 42_000_000 })
                ),
                (
                    "media".to_owned(),
                    "refresh_position".to_owned(),
                    Value::Null
                ),
                (
                    "clipboard".to_owned(),
                    "pin".to_owned(),
                    json!({ "id": "entry-1" })
                ),
                (
                    "clipboard".to_owned(),
                    "unpin".to_owned(),
                    json!({ "id": "entry-1" })
                ),
                (
                    "clipboard".to_owned(),
                    "toggle_pin".to_owned(),
                    json!({ "id": "entry-2" })
                ),
                (
                    "clipboard".to_owned(),
                    "clear".to_owned(),
                    json!({ "include_pinned": false })
                ),
                (
                    "clipboard".to_owned(),
                    "clear".to_owned(),
                    json!({ "include_pinned": true })
                ),
                (
                    "clipboard".to_owned(),
                    "clear".to_owned(),
                    json!({ "include_pinned": false })
                ),
                ("network".to_owned(), "vpn_list".to_owned(), Value::Null),
                (
                    "network".to_owned(),
                    "vpn_connect".to_owned(),
                    json!({ "uuid": "vpn-uuid-1" })
                ),
                (
                    "network".to_owned(),
                    "vpn_disconnect".to_owned(),
                    json!({ "uuid": "vpn-uuid-1" })
                ),
                (
                    "power".to_owned(),
                    "set_charge_limit".to_owned(),
                    json!([true, 80])
                ),
                (
                    "power".to_owned(),
                    "set_charge_limit".to_owned(),
                    json!([false])
                ),
                (
                    "power".to_owned(),
                    "set_charge_limit".to_owned(),
                    json!({ "enabled": true, "percent": 95 })
                ),
                ("power".to_owned(), "top_up_once".to_owned(), Value::Null),
                ("power".to_owned(), "cancel_top_up".to_owned(), Value::Null),
                (
                    "fcitx5".to_owned(),
                    "set_current_im".to_owned(),
                    json!("mozc")
                ),
                (
                    "compositor".to_owned(),
                    "brightness_list".to_owned(),
                    Value::Null
                ),
                (
                    "compositor".to_owned(),
                    "brightness_get".to_owned(),
                    Value::Null
                ),
                (
                    "compositor".to_owned(),
                    "brightness_get".to_owned(),
                    json!("DP-1")
                ),
                (
                    "compositor".to_owned(),
                    "brightness_get".to_owned(),
                    json!({ "output": "eDP-1" })
                ),
                (
                    "compositor".to_owned(),
                    "brightness_set".to_owned(),
                    json!([70, "DP-1"])
                ),
                (
                    "compositor".to_owned(),
                    "brightness_adjust".to_owned(),
                    json!([-10, "eDP-1"])
                ),
                (
                    "compositor".to_owned(),
                    "night_light_get".to_owned(),
                    Value::Null
                ),
                (
                    "compositor".to_owned(),
                    "night_light_set".to_owned(),
                    json!({ "enabled": true, "kelvin": 4000 })
                ),
                (
                    "compositor".to_owned(),
                    "toggle_night_light".to_owned(),
                    Value::Null
                ),
                (
                    "compositor".to_owned(),
                    "switch_keyboard_layout".to_owned(),
                    Value::Null
                ),
                (
                    "compositor".to_owned(),
                    "switch_keyboard_layout".to_owned(),
                    json!(-1)
                ),
                (
                    "compositor".to_owned(),
                    "set_keyboard_layout".to_owned(),
                    json!(1)
                ),
                (
                    "theme".to_owned(),
                    "preview_colors".to_owned(),
                    json!("nord")
                ),
                ("theme".to_owned(), "preview_colors".to_owned(), Value::Null),
                ("theme".to_owned(), "remove".to_owned(), json!("my-theme")),
                ("theme".to_owned(), "set_text_size".to_owned(), json!(14.5)),
                (
                    "theme".to_owned(),
                    "set_text_size".to_owned(),
                    json!({ "size": 16.0 })
                ),
            ]
        );

        // Strict rejection of NaN, Inf, fractional, negative, out-of-bounds, and wrong-type args.
        for bad_script in [
            "shell.media.seek(0/0)",
            "shell.media.seek(math.huge)",
            "shell.media.seek(1.5)",
            r#"shell.media.seek("100")"#,
            "shell.media.set_position(-1)",
            "shell.media.set_position(0/0)",
            "shell.media.set_position(math.huge)",
            "shell.media.set_position(2.5)",
            r#"shell.clipboard.pin("")"#,
            r#"shell.clipboard.unpin("   ")"#,
            "shell.clipboard.toggle_pin(123)",
            r#"shell.clipboard.clear("yes")"#,
            r#"shell.clipboard.clear({ include_pinned = 1 })"#,
            r#"shell.network.vpn_connect("")"#,
            "shell.network.vpn_disconnect(42)",
            "shell.power.set_charge_limit(true, 49)",
            "shell.power.set_charge_limit(true, 96)",
            "shell.power.set_charge_limit(true, 0/0)",
            "shell.power.set_charge_limit(true, math.huge)",
            "shell.power.set_charge_limit(true, 75.5)",
            r#"shell.power.set_charge_limit("true", 80)"#,
            r#"shell.fcitx5.set_im("")"#,
            "shell.fcitx5.set_im(99)",
            "shell.compositor.brightness_get(0/0)",
            "shell.compositor.brightness_get(math.huge)",
            "shell.compositor.brightness_get(123)",
            "shell.compositor.brightness_get({ output = 0/0 })",
            "shell.compositor.brightness_set(0/0)",
            "shell.compositor.brightness_set(math.huge)",
            "shell.compositor.brightness_set(101)",
            "shell.compositor.brightness_set(-1)",
            "shell.compositor.brightness_set(50.5)",
            "shell.compositor.brightness_set({ percent = 50.5 })",
            "shell.compositor.brightness_set({ percent = 50, output = 123 })",
            "shell.compositor.brightness_set({ percent = 50, connector = 0/0 })",
            "shell.compositor.brightness_adjust(0/0)",
            "shell.compositor.brightness_adjust(101)",
            "shell.compositor.brightness_adjust(5.5)",
            "shell.compositor.brightness_adjust({ delta = 5, output = 123 })",
            "shell.compositor.cycle_xkb_layout(0/0)",
            "shell.compositor.cycle_xkb_layout(1.5)",
            "shell.compositor.set_xkb_layout(-1)",
            "shell.compositor.set_xkb_layout(0/0)",
            "shell.compositor.set_night_light(true, 0/0)",
            "shell.theme.preview_colors(0/0)",
            "shell.theme.preview_colors(math.huge)",
            "shell.theme.preview_colors(true)",
            "shell.theme.preview_colors({ slug = 123 })",
            r#"shell.theme.remove("")"#,
            "shell.theme.remove(0/0)",
            "shell.theme.set_text_size(0/0)",
            "shell.theme.set_text_size(math.huge)",
            "shell.theme.set_text_size(1e300)",
            "shell.theme.set_text_size(0)",
            "shell.theme.set_text_size(-12)",
            "shell.theme.set_text_size({ size = 0/0 })",
        ] {
            assert!(
                lua.load(bad_script).exec().is_err(),
                "expected strict rejection for `{bad_script}`"
            );
        }
        assert!(bridge.take_calls().is_empty());
    }
}
