// SPDX-License-Identifier: MIT

//! Capability-checked Luau `shell.*` API module exposed to sandboxed shell extensions.

use std::{
    collections::{BTreeSet, HashSet},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use mlua::{Function, Lua, MultiValue, Table, Value};

use crate::{
    error::{HostError, HostResult},
    ext_manifest::ExtensionCapability,
    ext_runtime::InterruptBudget,
    host_bridge::{HostBridge, ServiceDomain, TimerSpec},
};

mod arguments;
mod clipboard;
mod io;
mod monitor;
mod notifications;
mod process;
mod services;
mod sockets;
mod theme;
mod timers;
mod ui;

pub(crate) use arguments::to_lua_value;
use arguments::{from_lua_json, multi_args_to_json, to_lua_json};

pub(crate) const TOPIC_HANDLERS_KEY: &str = "__kylver_ext_topic_handlers";
pub(crate) const IPC_HANDLERS_KEY: &str = "__kylver_ext_ipc_handlers";

/// Maximum permitted `timeout_ms` for widget `shell.process.run` calls (15 s).
pub const MAX_WIDGET_PROCESS_TIMEOUT_MS: u64 = 15_000;
/// Grace window added to `process.run` outer waits for process-group termination (750 ms).
pub const PROCESS_REAP_GRACE_MS: u64 = 750;
/// Minimum permitted `timeout_ms` for widget `shell.http.get` calls (100 ms).
pub const MIN_WIDGET_HTTP_TIMEOUT_MS: u64 = 100;
/// Maximum permitted `timeout_ms` for widget `shell.http.get` calls (15 s).
pub const MAX_WIDGET_HTTP_TIMEOUT_MS: u64 = 15_000;
/// Grace window added to `http.get` outer waits (500 ms).
pub const HTTP_TIMEOUT_GRACE_MS: u64 = 500;
/// Explicit upper bound for interactive PolicyKit/PAM submission waits (60 s).
pub const POLKIT_SUBMIT_TIMEOUT: Duration = Duration::from_secs(60);
const POLKIT_SUBMIT_WALL_GRACE: Duration = Duration::from_secs(1);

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
        self.with_host_io_bounded(None, f)
    }

    fn with_host_io_bounded<T>(
        &self,
        explicit_timeout: Option<Duration>,
        f: impl FnOnce() -> HostResult<T>,
    ) -> HostResult<T> {
        let elapsed_before = match self.interrupt_budget.begin_host_call(explicit_timeout) {
            Ok(elapsed) => elapsed,
            Err(wall) => {
                return Err(HostError::OperationFailed(format!(
                    "Luau execution exceeded wall-clock budget ({}ms)",
                    wall.as_millis()
                )));
            }
        };
        let _pause = self.interrupt_budget.pause();
        let outcome = match catch_unwind(AssertUnwindSafe(f)) {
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
        };
        if let Some(wall) = self
            .interrupt_budget
            .finish_host_call(elapsed_before, explicit_timeout)
        {
            return Err(HostError::OperationFailed(format!(
                "Luau execution exceeded wall-clock budget ({}ms)",
                wall.as_millis()
            )));
        }
        outcome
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
    const TOPICS: &[(&str, ExtensionCapability)] = &[
        ("compositor", ExtensionCapability::Compositor),
        ("monitor", ExtensionCapability::Compositor),
        ("clock", ExtensionCapability::Clock),
        ("launcher", ExtensionCapability::Launcher),
        ("notifications", ExtensionCapability::Notifications),
        ("capture", ExtensionCapability::Capture),
        ("tray", ExtensionCapability::Tray),
        ("media", ExtensionCapability::Media),
        ("mpris", ExtensionCapability::Media),
        ("network", ExtensionCapability::Network),
        ("power", ExtensionCapability::Power),
        ("upower", ExtensionCapability::Power),
        ("power_profiles", ExtensionCapability::Power),
        ("power-profiles", ExtensionCapability::Power),
        ("pipewire", ExtensionCapability::PipeWire),
        ("idle", ExtensionCapability::Idle),
        ("fcitx5", ExtensionCapability::Fcitx5),
        ("bluetooth", ExtensionCapability::Bluetooth),
        ("clipboard", ExtensionCapability::Clipboard),
        ("polkit", ExtensionCapability::Polkit),
        ("portal", ExtensionCapability::Portal),
        ("lock", ExtensionCapability::Lock),
        ("osd", ExtensionCapability::Ui),
        ("fs", ExtensionCapability::Fs),
    ];
    let namespace = topic.split_once('.').map_or(topic, |(ns, _)| ns);
    TOPICS
        .iter()
        .find_map(|&(name, cap)| (namespace == name).then_some(cap))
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
        ShellMetadata {
            ext_id,
            capabilities,
            defaults,
        },
        ShellRuntimeHandles {
            host,
            bindings,
            interrupt_budget: InterruptBudget::new(),
            local_timers: Arc::new(Mutex::new(LocalTimerQueue::default())),
        },
    )
}

/// Manifest fields borrowed while registering the `shell` API.
pub(crate) struct ShellMetadata<'a> {
    pub(crate) ext_id: &'a str,
    pub(crate) capabilities: &'a [ExtensionCapability],
    pub(crate) defaults: &'a serde_json::Map<String, serde_json::Value>,
}

/// Runtime handles shared with the extension's `shell` closures.
pub(crate) struct ShellRuntimeHandles {
    pub(crate) host: Arc<dyn HostBridge>,
    pub(crate) bindings: Arc<Mutex<ExtensionBindings>>,
    pub(crate) interrupt_budget: Arc<InterruptBudget>,
    pub(crate) local_timers: Arc<Mutex<LocalTimerQueue>>,
}

pub(crate) fn register_shell_module_with_runtime(
    lua: &Lua,
    metadata: ShellMetadata<'_>,
    runtime: ShellRuntimeHandles,
) -> mlua::Result<Table> {
    let ShellRuntimeHandles {
        host,
        bindings,
        interrupt_budget,
        local_timers,
    } = runtime;
    lua.set_named_registry_value(TOPIC_HANDLERS_KEY, lua.create_table()?)?;
    lua.set_named_registry_value(IPC_HANDLERS_KEY, lua.create_table()?)?;

    let ctx = ApiContext {
        ext_id: Arc::from(metadata.ext_id),
        capabilities: Arc::new(metadata.capabilities.iter().copied().collect()),
        defaults: Arc::new(metadata.defaults.clone()),
        host,
        bindings,
        interrupt_budget,
        local_timers,
    };

    build_shell(lua, ctx)
}

fn build_shell(lua: &Lua, ctx: ApiContext) -> mlua::Result<Table> {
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
    shell.set("theme", theme::build_theme_table(lua, &ctx)?)?;
    shell.set("ui", ui::build_ui_table(lua, &ctx)?)?;
    shell.set("clipboard", clipboard::build_clipboard_table(lua, &ctx)?)?;
    shell.set("ipc", build_ipc_table(lua, &ctx)?)?;
    shell.set("timer", timers::build_timer_table(lua, &ctx)?)?;
    shell.set("fs", io::build_fs_table(lua, &ctx)?)?;
    shell.set("process", process::build_process_table(lua, &ctx)?)?;
    shell.set("http", io::build_http_table(lua, &ctx)?)?;
    shell.set("socket", sockets::build_socket_table(lua, &ctx)?)?;
    shell.set("tz", build_tz_table(lua, &ctx)?)?;

    // Kylver-native desktop & system service domains
    shell.set("compositor", monitor::build_compositor_table(lua, &ctx)?)?;
    shell.set("monitor", monitor::build_monitor_table(lua, &ctx)?)?;
    shell.set("clock", services::build_clock_table(lua, &ctx)?)?;
    shell.set("launcher", services::build_launcher_table(lua, &ctx)?)?;
    shell.set(
        "notifications",
        notifications::build_notifications_table(lua, &ctx)?,
    )?;
    shell.set("tray", services::build_tray_table(lua, &ctx)?)?;
    shell.set("media", services::build_media_table(lua, &ctx)?)?;
    shell.set("network", services::build_network_table(lua, &ctx)?)?;
    shell.set("power", services::build_power_table(lua, &ctx)?)?;
    shell.set("pipewire", services::build_pipewire_table(lua, &ctx)?)?;
    shell.set("idle", services::build_idle_table(lua, &ctx)?)?;
    shell.set("fcitx5", services::build_fcitx5_table(lua, &ctx)?)?;
    shell.set("bluetooth", services::build_bluetooth_table(lua, &ctx)?)?;
    shell.set("capture", services::build_capture_table(lua, &ctx)?)?;
    shell.set("polkit", services::build_polkit_table(lua, &ctx)?)?;
    shell.set("portal", services::build_portal_table(lua, &ctx)?)?;
    shell.set("lock", services::build_lock_table(lua, &ctx)?)?;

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
                c.service(ServiceDomain::Config)
                    .invoke(lua, &method, json_params)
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

fn build_ipc_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    {
        let c = ctx.clone();
        t.set(
            "register",
            lua.create_function(move |lua, (target, handler): (String, Option<Function>)| {
                c.require_cap(ExtensionCapability::Ipc, "shell.ipc.register")?;
                c.with_host_io(|| c.host.ipc_register(&c.ext_id, &target))
                    .map_err(host_err)?;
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
                    .with_host_io(|| c.host.tz_query(&c.ext_id, &action, json_params))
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

struct Service<'a> {
    ctx: &'a ApiContext,
    domain: ServiceDomain,
}

impl ApiContext {
    fn service(&self, domain: ServiceDomain) -> Service<'_> {
        Service { ctx: self, domain }
    }
}

impl Service<'_> {
    fn invoke(self, lua: &Lua, method: &str, params: serde_json::Value) -> mlua::Result<Value> {
        let Self { ctx, domain } = self;
        let api = format!("shell.{}.{}", domain.as_str(), method);
        ctx.require_cap(domain.required_capability(), &api)?;
        let bounded_timeout = matches!(
            (domain, method),
            (ServiceDomain::Polkit, "submit" | "respond")
        )
        .then(|| POLKIT_SUBMIT_TIMEOUT.saturating_add(POLKIT_SUBMIT_WALL_GRACE));
        let res = ctx
            .with_host_io_bounded(bounded_timeout, || match domain {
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

    fn build_table(
        self,
        lua: &Lua,
        methods: &[&'static str],
        change_topic: &'static str,
    ) -> mlua::Result<Table> {
        let Self { ctx, domain } = self;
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
                    c.service(domain).invoke(lua, &method, json_params)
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
                    c.service(domain).invoke(lua, method, params)
                })?,
            )?;
        }

        Ok(t)
    }
}

#[cfg(test)]
mod tests;
