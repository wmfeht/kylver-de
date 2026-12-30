// SPDX-License-Identifier: MIT

use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use kylver_protocol::ipc::{
    CompositorSnapshot, ControlRequest, ControlResponse, IpcError, send_request,
};
use kylver_tokens::paths::XdgEnv;
use kylver_tokens::{
    NO_SHELL_ENV_VAR, ShellProcessConfig, canonical_kylver_config_path,
    default_shell_process_config_paths, resolve_shell_enabled,
};
use serde_json::{Map, Value};
use toml_edit::{DocumentMut, Item, Value as TomlValue};

pub(crate) const SHELL_SERVICE_UNIT: &str = "kylver-shell.service";
pub(crate) const NOTIFICATIONS_DBUS_FILENAME: &str = "org.kylver.Notifications.service";
pub(crate) const SYSTEM_NOTIFICATIONS_DBUS_PATH: &str =
    "/usr/share/dbus-1/services/org.kylver.Notifications.service";
const MANAGED_MARKER: &str = "# managed-by: kylver";
const DEV_NULL: &str = "/dev/null";

#[derive(Debug, Clone)]
pub(crate) struct ShellControlEnv {
    pub socket_path: PathBuf,
    pub config_paths: Vec<PathBuf>,
    pub target_config_path: Option<PathBuf>,
    pub no_shell_env: Option<String>,
    pub system_dbus_service_path: PathBuf,
    pub user_dbus_service_path: Option<PathBuf>,
}

impl ShellControlEnv {
    #[must_use]
    pub fn from_env(socket_path: PathBuf) -> Self {
        let xdg_env = XdgEnv::from_env();
        let user_dbus_service_path = xdg_env.data_home().map(|dir| {
            dir.join("dbus-1/services")
                .join(NOTIFICATIONS_DBUS_FILENAME)
        });
        Self {
            socket_path,
            config_paths: default_shell_process_config_paths(),
            target_config_path: canonical_kylver_config_path(),
            no_shell_env: std::env::var(NO_SHELL_ENV_VAR).ok(),
            system_dbus_service_path: PathBuf::from(SYSTEM_NOTIFICATIONS_DBUS_PATH),
            user_dbus_service_path,
        }
    }
}

pub(crate) trait SystemdClient {
    fn is_user_systemd_active(&self) -> bool;
    fn is_enabled(&self, unit: &str) -> Option<String>;
    fn is_active(&self, unit: &str) -> Option<String>;
    fn disable_now(&self, unit: &str) -> Result<(), String>;
    fn enable_now(&self, unit: &str) -> Result<(), String>;
}

pub(crate) struct StdSystemdClient;

impl SystemdClient for StdSystemdClient {
    fn is_user_systemd_active(&self) -> bool {
        let Ok(output) = Command::new("systemctl")
            .args(["--user", "is-system-running"])
            .output()
        else {
            return false;
        };
        let state = String::from_utf8_lossy(&output.stdout);
        matches!(
            state.trim(),
            "initializing" | "starting" | "running" | "degraded" | "maintenance"
        )
    }

    fn is_enabled(&self, unit: &str) -> Option<String> {
        query_systemctl_state(&["--user", "is-enabled", unit])
    }

    fn is_active(&self, unit: &str) -> Option<String> {
        query_systemctl_state(&["--user", "is-active", unit])
    }

    fn disable_now(&self, unit: &str) -> Result<(), String> {
        run_systemctl_action(&["--user", "disable", "--now", unit])
    }

    fn enable_now(&self, unit: &str) -> Result<(), String> {
        run_systemctl_action(&["--user", "enable", "--now", unit])
    }
}

fn query_systemctl_state(args: &[&str]) -> Option<String> {
    let output = Command::new("systemctl").args(args).output().ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn run_systemctl_action(args: &[&str]) -> Result<(), String> {
    let output = Command::new("systemctl")
        .args(args)
        .output()
        .map_err(|err| format!("failed to invoke systemctl: {err}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let detail = if !stderr.trim().is_empty() {
        stderr.trim()
    } else if !stdout.trim().is_empty() {
        stdout.trim()
    } else {
        "systemctl exited with non-zero status"
    };
    Err(detail.to_owned())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShellStatusReport {
    pub source: String,
    pub config_enabled: Option<bool>,
    pub ownership_mode: String,
    pub disable_reason: Option<String>,
    pub connected: bool,
    pub supervisor_state: Option<String>,
    pub restart_count: Option<u32>,
    pub panel_count: usize,
    pub layer_surface_count: usize,
    pub systemd_enabled: Option<String>,
    pub systemd_active: Option<String>,
}

impl ShellStatusReport {
    #[must_use]
    pub fn to_json_value(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("source".to_owned(), Value::String(self.source.clone()));
        if let Some(config_enabled) = self.config_enabled {
            obj.insert("config_enabled".to_owned(), Value::Bool(config_enabled));
        }
        obj.insert(
            "ownership_mode".to_owned(),
            Value::String(self.ownership_mode.clone()),
        );
        if let Some(ref reason) = self.disable_reason {
            obj.insert("disable_reason".to_owned(), Value::String(reason.clone()));
        }
        obj.insert("connected".to_owned(), Value::Bool(self.connected));
        if let Some(ref supervisor) = self.supervisor_state {
            obj.insert(
                "supervisor_state".to_owned(),
                Value::String(supervisor.clone()),
            );
        }
        if let Some(restarts) = self.restart_count {
            obj.insert("restart_count".to_owned(), Value::from(restarts));
        }
        obj.insert("panel_count".to_owned(), Value::from(self.panel_count));
        obj.insert(
            "layer_surface_count".to_owned(),
            Value::from(self.layer_surface_count),
        );
        if let Some(ref enabled) = self.systemd_enabled {
            obj.insert("systemd_enabled".to_owned(), Value::String(enabled.clone()));
        }
        if let Some(ref active) = self.systemd_active {
            obj.insert("systemd_active".to_owned(), Value::String(active.clone()));
        }
        Value::Object(obj)
    }

    #[must_use]
    pub fn from_ipc_value(value: &Value) -> Option<Self> {
        let obj = value.as_object()?;
        if !has_shell_status_key(obj) {
            return None;
        }
        if obj.contains_key("ownership_mode")
            || obj.contains_key("panel_count")
            || obj.contains_key("layer_surface_count")
            || obj.contains_key("active_layer_surface_count")
        {
            return Some(parse_compact_shell_status(obj));
        }
        let snapshot = serde_json::from_value::<CompositorSnapshot>(value.clone()).ok()?;
        Some(Self::from_snapshot(&snapshot))
    }

    #[must_use]
    pub fn from_snapshot(snapshot: &CompositorSnapshot) -> Self {
        let ownership_mode = snapshot
            .shell_ownership_mode
            .clone()
            .unwrap_or_else(|| "unknown".to_owned());
        let layer_surface_count = snapshot
            .layer_surfaces
            .iter()
            .filter(|layer| layer.mapped)
            .count();
        Self {
            source: "compositor".to_owned(),
            config_enabled: None,
            ownership_mode,
            disable_reason: snapshot.shell_disable_reason.clone(),
            connected: snapshot.shell_connected,
            supervisor_state: snapshot.shell_supervisor_state.clone(),
            restart_count: snapshot.shell_restart_count,
            panel_count: snapshot.panels.len(),
            layer_surface_count,
            systemd_enabled: None,
            systemd_active: None,
        }
    }
}

fn has_shell_status_key(obj: &Map<String, Value>) -> bool {
    [
        "ownership_mode",
        "shell_ownership_mode",
        "shell_connected",
        "connected",
        "panel_count",
        "layer_surface_count",
        "active_layer_surface_count",
        "wayland_display",
        "panels",
        "layer_surfaces",
    ]
    .iter()
    .any(|key| obj.contains_key(*key))
}

fn parse_compact_shell_status(obj: &Map<String, Value>) -> ShellStatusReport {
    let ownership_mode = obj
        .get("ownership_mode")
        .or_else(|| obj.get("shell_ownership_mode"))
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let disable_reason = obj
        .get("disable_reason")
        .or_else(|| obj.get("shell_disable_reason"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let connected = obj
        .get("connected")
        .or_else(|| obj.get("shell_connected"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let supervisor_state = obj
        .get("supervisor_state")
        .or_else(|| obj.get("shell_supervisor_state"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let restart_count = obj
        .get("restart_count")
        .or_else(|| obj.get("shell_restart_count"))
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let panel_count = obj
        .get("panel_count")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .or_else(|| obj.get("panels").and_then(Value::as_array).map(Vec::len))
        .unwrap_or(0);
    let layer_surface_count = obj
        .get("active_layer_surface_count")
        .or_else(|| obj.get("layer_surface_count"))
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .or_else(|| {
            obj.get("layer_surfaces")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter(|item| item.get("mapped").and_then(Value::as_bool).unwrap_or(true))
                        .count()
                })
        })
        .unwrap_or(0);
    ShellStatusReport {
        source: obj
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or("compositor")
            .to_owned(),
        config_enabled: obj.get("config_enabled").and_then(Value::as_bool),
        ownership_mode,
        disable_reason,
        connected,
        supervisor_state,
        restart_count,
        panel_count,
        layer_surface_count,
        systemd_enabled: obj
            .get("systemd_enabled")
            .and_then(Value::as_str)
            .map(str::to_owned),
        systemd_active: obj
            .get("systemd_active")
            .and_then(Value::as_str)
            .map(str::to_owned),
    }
}

pub(crate) fn query_shell_status(
    env: &ShellControlEnv,
    systemd: &dyn SystemdClient,
) -> ShellStatusReport {
    let config_enabled = ShellProcessConfig::load_layered(&env.config_paths).enabled;
    let systemd_enabled = systemd.is_enabled(SHELL_SERVICE_UNIT);
    let systemd_active = systemd.is_active(SHELL_SERVICE_UNIT);

    if let Some(mut live) = query_live_shell_status(&env.socket_path) {
        live.config_enabled = Some(config_enabled);
        if live.systemd_enabled.is_none() {
            live.systemd_enabled = systemd_enabled;
        }
        if live.systemd_active.is_none() {
            live.systemd_active = systemd_active;
        }
        return live;
    }

    let (enabled, reason) =
        resolve_shell_enabled(false, env.no_shell_env.as_deref(), &env.config_paths);
    ShellStatusReport {
        source: "offline".to_owned(),
        config_enabled: Some(config_enabled),
        ownership_mode: if enabled {
            "offline".to_owned()
        } else {
            "disabled".to_owned()
        },
        disable_reason: reason.map(|r| r.as_str().to_owned()),
        connected: false,
        supervisor_state: None,
        restart_count: None,
        panel_count: 0,
        layer_surface_count: 0,
        systemd_enabled,
        systemd_active,
    }
}

fn query_live_shell_status(socket_path: &Path) -> Option<ShellStatusReport> {
    match send_request(socket_path, &ControlRequest::ShellStatus) {
        Ok(ControlResponse::Ok {
            data: Some(value), ..
        }) => {
            if let Some(report) = ShellStatusReport::from_ipc_value(&value) {
                return Some(report);
            }
        }
        Err(IpcError::Connect { .. }) => return None,
        Ok(_) | Err(_) => {}
    }

    match send_request(socket_path, &ControlRequest::Status) {
        Ok(ControlResponse::Ok {
            data: Some(value), ..
        }) => ShellStatusReport::from_ipc_value(&value),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DbusAction {
    Shadowed,
    AlreadyShadowed,
    Removed,
    RemovedShadow,
    AlreadyPresent,
    NotPresent,
    LeftUnmanaged,
    SkippedNoDataHome,
}

impl DbusAction {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shadowed => "shadowed",
            Self::AlreadyShadowed => "already-shadowed",
            Self::Removed => "removed",
            Self::RemovedShadow => "removed-shadow",
            Self::AlreadyPresent => "already-present",
            Self::NotPresent => "not-present",
            Self::LeftUnmanaged => "left-unmanaged",
            Self::SkippedNoDataHome => "skipped-no-data-home",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SystemdAction {
    DisabledNow,
    EnabledNow,
    SkippedInactive,
    UnitNotFound,
}

impl SystemdAction {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DisabledNow => "disabled-now",
            Self::EnabledNow => "enabled-now",
            Self::SkippedInactive => "skipped-inactive",
            Self::UnitNotFound => "unit-not-found",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShellToggleOutcome {
    pub enabled: bool,
    pub config_path: PathBuf,
    pub dbus_action: DbusAction,
    pub systemd_action: SystemdAction,
    pub notes: Vec<String>,
}

impl ShellToggleOutcome {
    #[must_use]
    pub fn summary(&self) -> String {
        let verb = if self.enabled { "enabled" } else { "disabled" };
        format!(
            "kylver-shell {verb} (config: {}, dbus: {}, systemd: {})",
            self.config_path.display(),
            self.dbus_action.as_str(),
            self.systemd_action.as_str()
        )
    }

    #[must_use]
    pub fn to_json_value(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("enabled".to_owned(), Value::Bool(self.enabled));
        obj.insert(
            "config_path".to_owned(),
            Value::String(self.config_path.display().to_string()),
        );
        obj.insert(
            "dbus_action".to_owned(),
            Value::String(self.dbus_action.as_str().to_owned()),
        );
        obj.insert(
            "systemd_action".to_owned(),
            Value::String(self.systemd_action.as_str().to_owned()),
        );
        if !self.notes.is_empty() {
            obj.insert(
                "notes".to_owned(),
                Value::Array(self.notes.iter().cloned().map(Value::String).collect()),
            );
        }
        Value::Object(obj)
    }
}

pub(crate) fn set_shell_enabled(
    env: &ShellControlEnv,
    systemd: &dyn SystemdClient,
    enabled: bool,
) -> Result<ShellToggleOutcome> {
    let Some(ref config_path) = env.target_config_path else {
        bail!("could not resolve ~/.config/kylver/kylver.toml (set HOME or XDG_CONFIG_HOME)");
    };

    let existing = read_existing_config(config_path)?;
    let updated = set_shell_enabled_in_toml(existing.as_deref(), enabled)?;
    write_config_atomic(config_path, updated.as_bytes())?;

    let mut notes = Vec::new();
    let dbus_action = if enabled {
        unshadow_notifications_dbus(
            &env.system_dbus_service_path,
            env.user_dbus_service_path.as_deref(),
            &mut notes,
        )?
    } else {
        disable_notifications_dbus(
            &env.system_dbus_service_path,
            env.user_dbus_service_path.as_deref(),
            &mut notes,
        )?
    };

    let systemd_action = apply_systemd_toggle(systemd, enabled, &mut notes)?;

    if !enabled
        && env
            .no_shell_env
            .as_deref()
            .is_some_and(kylver_tokens::parse_no_shell_env)
    {
        notes.push(format!(
            "{NO_SHELL_ENV_VAR} is currently set in this environment"
        ));
    }

    Ok(ShellToggleOutcome {
        enabled,
        config_path: config_path.clone(),
        dbus_action,
        systemd_action,
        notes,
    })
}

pub(crate) fn set_shell_enabled_in_toml(raw: Option<&str>, enabled: bool) -> Result<String> {
    let mut doc = raw
        .unwrap_or("")
        .parse::<DocumentMut>()
        .context("failed to parse existing kylver.toml")?;

    let shell_item = doc.entry("shell").or_insert_with(toml_edit::table);
    let Some(shell_table) = shell_item.as_table_like_mut() else {
        bail!("expected [shell] in kylver.toml to be a table");
    };

    if let Some(existing_val) = shell_table.get_mut("enabled").and_then(Item::as_value_mut) {
        let mut replacement = TomlValue::from(enabled);
        *replacement.decor_mut() = existing_val.decor().clone();
        *existing_val = replacement;
    } else {
        shell_table.insert("enabled", toml_edit::value(enabled));
    }

    let rendered = doc.to_string();
    let _: toml::Table =
        toml::from_str(&rendered).context("updated kylver.toml failed validation")?;
    Ok(rendered)
}

pub(crate) fn is_dev_null_symlink(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    meta.file_type().is_symlink()
        && fs::read_link(path).is_ok_and(|target| target == Path::new(DEV_NULL))
}

fn disable_notifications_dbus(
    system_path: &Path,
    user_path: Option<&Path>,
    notes: &mut Vec<String>,
) -> Result<DbusAction> {
    let Some(user_path) = user_path else {
        notes.push("could not resolve XDG_DATA_HOME for D-Bus notification service".to_owned());
        return Ok(DbusAction::SkippedNoDataHome);
    };
    let system_exists = fs::symlink_metadata(system_path).is_ok();
    if is_dev_null_symlink(user_path) {
        return Ok(DbusAction::AlreadyShadowed);
    }
    if system_exists {
        return shadow_with_dev_null(user_path, notes);
    }
    remove_managed_user_dbus(user_path, notes)
}

fn shadow_with_dev_null(user_path: &Path, notes: &mut Vec<String>) -> Result<DbusAction> {
    if let Ok(meta) = fs::symlink_metadata(user_path) {
        if meta.file_type().is_file() && is_managed_kylver_file(user_path) {
            fs::remove_file(user_path)
                .with_context(|| format!("failed to replace {}", user_path.display()))?;
        } else {
            notes.push(format!(
                "left unmanaged D-Bus service file untouched at {}",
                user_path.display()
            ));
            return Ok(DbusAction::LeftUnmanaged);
        }
    }
    if let Some(parent) = user_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }
    symlink(DEV_NULL, user_path).with_context(|| {
        format!(
            "failed to create D-Bus shadow symlink {} -> {DEV_NULL}",
            user_path.display()
        )
    })?;
    Ok(DbusAction::Shadowed)
}

fn remove_managed_user_dbus(user_path: &Path, notes: &mut Vec<String>) -> Result<DbusAction> {
    let meta = match fs::symlink_metadata(user_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(DbusAction::NotPresent),
        Err(err) => {
            return Err(err).with_context(|| format!("failed to stat {}", user_path.display()));
        }
    };
    if meta.file_type().is_file() && is_managed_kylver_file(user_path) {
        fs::remove_file(user_path)
            .with_context(|| format!("failed to remove {}", user_path.display()))?;
        Ok(DbusAction::Removed)
    } else {
        notes.push(format!(
            "left unmanaged D-Bus service file untouched at {}",
            user_path.display()
        ));
        Ok(DbusAction::LeftUnmanaged)
    }
}

fn unshadow_notifications_dbus(
    system_path: &Path,
    user_path: Option<&Path>,
    notes: &mut Vec<String>,
) -> Result<DbusAction> {
    let Some(user_path) = user_path else {
        return Ok(DbusAction::SkippedNoDataHome);
    };
    if is_dev_null_symlink(user_path) {
        fs::remove_file(user_path)
            .with_context(|| format!("failed to remove shadow symlink {}", user_path.display()))?;
        return Ok(DbusAction::RemovedShadow);
    }
    match fs::symlink_metadata(user_path) {
        Ok(meta) if meta.file_type().is_file() => Ok(DbusAction::AlreadyPresent),
        Ok(_) => {
            notes.push(format!(
                "left non-shadow D-Bus service entry untouched at {}",
                user_path.display()
            ));
            Ok(DbusAction::LeftUnmanaged)
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            if fs::symlink_metadata(system_path).is_err() {
                notes.push(
                    "org.kylver.Notifications.service is absent; run `mise run install-local` to restore local D-Bus activation"
                        .to_owned(),
                );
            }
            Ok(DbusAction::NotPresent)
        }
        Err(err) => Err(err).with_context(|| format!("failed to stat {}", user_path.display())),
    }
}

fn apply_systemd_toggle(
    systemd: &dyn SystemdClient,
    enabled: bool,
    notes: &mut Vec<String>,
) -> Result<SystemdAction> {
    if !systemd.is_user_systemd_active() {
        return Ok(SystemdAction::SkippedInactive);
    }
    let state = systemd.is_enabled(SHELL_SERVICE_UNIT);
    if matches!(state.as_deref(), None | Some("not-found")) {
        notes.push(format!("{SHELL_SERVICE_UNIT} is not installed"));
        return Ok(SystemdAction::UnitNotFound);
    }
    if enabled {
        systemd
            .enable_now(SHELL_SERVICE_UNIT)
            .map_err(|msg| anyhow::anyhow!("failed to enable {SHELL_SERVICE_UNIT}: {msg}"))?;
        Ok(SystemdAction::EnabledNow)
    } else {
        systemd
            .disable_now(SHELL_SERVICE_UNIT)
            .map_err(|msg| anyhow::anyhow!("failed to disable {SHELL_SERVICE_UNIT}: {msg}"))?;
        Ok(SystemdAction::DisabledNow)
    }
}

fn is_managed_kylver_file(path: &Path) -> bool {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| raw.lines().next().map(|line| line.trim() == MANAGED_MARKER))
        .unwrap_or(false)
}

fn read_existing_config(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("failed to stat {}", path.display())),
        Ok(_) => {}
    }
    let raw =
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
    Ok(Some(raw))
}

fn write_config_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }
    let existing_mode = fs::metadata(path)
        .ok()
        .filter(|meta| meta.is_file())
        .map(|meta| meta.permissions().mode() & 0o777);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("kylver.toml");
    let pid = std::process::id();
    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_file_name(format!(".{file_name}.{pid}.{seq}.tmp"));

    let result =
        write_temp_file(&tmp_path, bytes, existing_mode).and_then(|()| fs::rename(&tmp_path, path));
    if let Err(err) = result {
        let _ = fs::remove_file(&tmp_path);
        return Err(err).with_context(|| format!("failed to write {}", path.display()));
    }
    Ok(())
}

fn write_temp_file(path: &Path, bytes: &[u8], mode: Option<u32>) -> std::io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    if let Some(mode) = mode {
        file.set_permissions(fs::Permissions::from_mode(mode))?;
    }
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests;
