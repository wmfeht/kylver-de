// SPDX-License-Identifier: MIT

//! Local environment, asset, packaging, hardware, and live compositor diagnostics for
//! `kylverctl doctor`.
//!
//! Every check operates solely through an injectable [`DoctorContext`] so all 6 diagnostic groups
//! are 100% hermetic in `TempDir`-backed unit tests without probing the host operating system.

mod assets_config;
pub mod automation;
mod binaries;
mod compositor_ipc;
mod hardware_seat;
mod runtime_env;
mod systemd_dbus;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use kylver_protocol::ipc::socket_path_for_display;
use kylver_tokens::paths::XdgEnv;
use serde_json::{Map, Value};

use assets_config::check_assets_config;
use binaries::check_binaries;
use compositor_ipc::check_compositor_ipc;
use hardware_seat::check_hardware_seat;
use runtime_env::check_runtime_env;
use systemd_dbus::check_systemd_dbus;

/// Outcome severity for a single [`DoctorCheck`] or an aggregate [`DoctorReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CheckStatus {
    /// Check succeeded with no issues detected.
    Pass,
    /// Non-fatal issue, offline session, or optional component absent.
    Warn,
    /// Critical misconfiguration, invalid syntax, or missing required dependency.
    Fail,
}

impl CheckStatus {
    /// Returns the kebab-case JSON string representation (`"pass"`, `"warn"`, or `"fail"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }

    /// Returns the uppercase fixed-width human-readable badge (`"PASS"`, `"WARN"`, or `"FAIL"`).
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Warn => "WARN",
            Self::Fail => "FAIL",
        }
    }
}

/// Result of a single diagnostic check emitted by `kylverctl doctor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorCheck {
    /// Stable dotted check identifier (for example: `"binaries.required"`).
    pub id: &'static str,
    /// Diagnostic group name (`"binaries"`, `"runtime_env"`, `"compositor_ipc"`,
    /// `"hardware_seat"`, `"assets_config"`, or `"systemd_dbus"`).
    pub category: &'static str,
    /// Outcome severity for this check.
    pub status: CheckStatus,
    /// Concise single-line human summary.
    pub summary: String,
    /// Optional supplementary diagnostic details.
    pub detail: Option<String>,
    /// Optional actionable remediation hint for warnings and failures.
    pub remediation: Option<String>,
}

impl DoctorCheck {
    /// Serializes this check into the structured JSON schema expected by `kylverctl doctor --json`.
    #[must_use]
    pub fn to_json_value(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("id".to_owned(), Value::String(self.id.to_owned()));
        obj.insert(
            "category".to_owned(),
            Value::String(self.category.to_owned()),
        );
        obj.insert(
            "status".to_owned(),
            Value::String(self.status.as_str().to_owned()),
        );
        obj.insert("summary".to_owned(), Value::String(self.summary.clone()));
        if let Some(ref detail) = self.detail {
            obj.insert("detail".to_owned(), Value::String(detail.clone()));
        }
        if let Some(ref remediation) = self.remediation {
            obj.insert("remediation".to_owned(), Value::String(remediation.clone()));
        }
        Value::Object(obj)
    }
}

/// Aggregate diagnostic report returned by [`run_doctor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorReport {
    automation: Option<Box<kylver_protocol::automation::DoctorAutomationReport>>,
    /// Worst [`CheckStatus`] across all checks (`Fail` > `Warn` > `Pass`).
    pub overall: CheckStatus,
    /// Ordered list of individual diagnostic check outcomes.
    pub checks: Vec<DoctorCheck>,
}

impl DoctorReport {
    /// Builds a [`DoctorReport`] from an ordered check list, computing [`Self::overall`] as the
    /// highest severity present (defaulting to [`CheckStatus::Pass`] when empty).
    #[must_use]
    pub fn from_checks(checks: Vec<DoctorCheck>) -> Self {
        let overall = checks
            .iter()
            .map(|check| check.status)
            .max()
            .unwrap_or(CheckStatus::Pass);
        Self {
            overall,
            checks,
            automation: None,
        }
    }

    /// Computes the process [`ExitCode`] according to the strictness policy:
    ///
    /// - `Pass` -> `ExitCode::SUCCESS`
    /// - `Warn` with `strict == false` -> `ExitCode::SUCCESS`
    /// - `Warn` with `strict == true` -> `ExitCode::FAILURE`
    /// - `Fail` -> `ExitCode::FAILURE`
    #[must_use = "propagate the doctor exit code to the process"]
    pub const fn exit_code(&self, strict: bool) -> ExitCode {
        match self.overall {
            CheckStatus::Pass => ExitCode::SUCCESS,
            CheckStatus::Warn if !strict => ExitCode::SUCCESS,
            CheckStatus::Warn | CheckStatus::Fail => ExitCode::FAILURE,
        }
    }

    /// Serializes this report into the structured JSON object `{ "overall": ..., "checks": [...] }`.
    #[must_use]
    pub fn to_json_value(&self) -> Value {
        let mut obj = Map::new();
        if let Some(report) = &self.automation {
            obj.insert("automation".into(), serde_json::json!(report));
        }
        obj.insert(
            "overall".to_owned(),
            Value::String(self.overall.as_str().to_owned()),
        );
        obj.insert(
            "checks".to_owned(),
            Value::Array(self.checks.iter().map(DoctorCheck::to_json_value).collect()),
        );
        Value::Object(obj)
    }

    /// Pretty-prints this report as formatted JSON.
    ///
    /// # Errors
    /// Returns an error if `serde_json` serialization fails.
    pub fn to_json_pretty(&self) -> Result<String> {
        serde_json::to_string_pretty(&self.to_json_value())
            .context("failed to serialize doctor report as JSON")
    }
}

/// Injectable environment and filesystem context for [`run_doctor`].
///
/// Production code constructs this via [`DoctorContext::from_env`]; unit tests populate every path
/// and variable inside a `TempDir` so diagnostic logic never inspects the host OS.
#[derive(Debug, Clone)]
pub struct DoctorContext {
    pub broker_path: Option<PathBuf>,
    /// Directories searched for required and optional executables (typically `$PATH`).
    pub path_dirs: Vec<PathBuf>,
    /// Value of `$XDG_RUNTIME_DIR`, if set and non-empty.
    pub xdg_runtime_dir: Option<PathBuf>,
    /// Value of `$WAYLAND_DISPLAY`, if set and non-empty.
    pub wayland_display: Option<String>,
    /// Value of `$DISPLAY`, if set and non-empty.
    pub display: Option<String>,
    /// Value of `$KYLVER_SOCKET`, if set and non-empty.
    pub kylver_socket_env: Option<PathBuf>,
    /// Resolved compositor Unix control socket path to probe.
    pub socket_path: PathBuf,
    /// Value of `$XDG_CURRENT_DESKTOP`, if set and non-empty.
    pub xdg_current_desktop: Option<String>,
    /// Value of `$XDG_SESSION_TYPE`, if set and non-empty.
    pub xdg_session_type: Option<String>,
    /// Value of `$DBUS_SESSION_BUS_ADDRESS`, if set and non-empty.
    pub dbus_session_bus_address: Option<String>,
    /// Directory containing DRM device nodes (defaults to `/dev/dri`).
    pub dri_dir: PathBuf,
    /// Directories searched for Vulkan ICD JSON manifests (defaults to `/etc/vulkan/icd.d` and
    /// `/usr/share/vulkan/icd.d`).
    pub vulkan_icd_dirs: Vec<PathBuf>,
    /// Value of `$VK_ICD_FILENAMES`, if set and non-empty.
    pub vk_icd_filenames: Option<String>,
    /// Path to `systemd-logind` seats directory (defaults to `/run/systemd/seats`).
    pub systemd_seats_dir: PathBuf,
    /// Path to the `seatd` Unix socket (defaults to `/run/seatd.sock`).
    pub seatd_socket_path: PathBuf,
    /// Value of `$LIBSEAT_BACKEND`, if set and non-empty.
    pub libseat_backend: Option<String>,
    /// XDG Base Directory snapshot used for bundled asset and user config discovery.
    pub xdg_env: XdgEnv,
    /// Directories searched for `kylver.desktop` Wayland session entries.
    pub wayland_sessions_dirs: Vec<PathBuf>,
    /// Directories searched for systemd user units in descending precedence.
    pub systemd_user_dirs: Vec<PathBuf>,
    /// Directories searched for D-Bus session activation `.service` files in descending precedence.
    pub dbus_service_dirs: Vec<PathBuf>,
    /// Whether to include development checkout directories (`<exe_dir>/../..` and `<cwd>`) when
    /// searching for bundled assets via [`kylver_tokens::paths::kylver_layered_asset_dirs`].
    pub include_dev_tree: bool,
}

impl DoctorContext {
    /// Captures the live process environment and standard Linux system paths.
    #[must_use]
    pub fn from_env(socket_override: Option<PathBuf>) -> Self {
        let xdg_env = XdgEnv::from_env();
        let path_dirs = std::env::var_os("PATH")
            .map(|raw| {
                std::env::split_paths(&raw)
                    .filter(|dir| !dir.as_os_str().is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let xdg_runtime_dir = read_non_empty_path("XDG_RUNTIME_DIR");
        let wayland_display = read_non_empty_string("WAYLAND_DISPLAY");
        let display = read_non_empty_string("DISPLAY");
        let kylver_socket_env = read_non_empty_path("KYLVER_SOCKET");

        let broker_path = crate::drive::socket_path(socket_override.clone());
        let socket_path = socket_override.unwrap_or_else(|| {
            kylver_socket_env.clone().unwrap_or_else(|| {
                socket_path_for_display(xdg_runtime_dir.as_deref(), wayland_display.as_deref())
            })
        });

        let wayland_sessions_dirs = wayland_sessions_dirs(&xdg_env);
        let systemd_user_dirs = systemd_user_dirs(&xdg_env);
        let dbus_service_dirs = dbus_service_dirs(&xdg_env);

        Self {
            broker_path,
            path_dirs,
            xdg_runtime_dir,
            wayland_display,
            display,
            kylver_socket_env,
            socket_path,
            xdg_current_desktop: read_non_empty_string("XDG_CURRENT_DESKTOP"),
            xdg_session_type: read_non_empty_string("XDG_SESSION_TYPE"),
            dbus_session_bus_address: read_non_empty_string("DBUS_SESSION_BUS_ADDRESS"),
            dri_dir: PathBuf::from("/dev/dri"),
            vulkan_icd_dirs: vec![
                PathBuf::from("/etc/vulkan/icd.d"),
                PathBuf::from("/usr/share/vulkan/icd.d"),
            ],
            vk_icd_filenames: read_non_empty_string("VK_ICD_FILENAMES"),
            systemd_seats_dir: PathBuf::from("/run/systemd/seats"),
            seatd_socket_path: PathBuf::from("/run/seatd.sock"),
            libseat_backend: read_non_empty_string("LIBSEAT_BACKEND"),
            xdg_env,
            wayland_sessions_dirs,
            systemd_user_dirs,
            dbus_service_dirs,
            include_dev_tree: true,
        }
    }
}

fn wayland_sessions_dirs(env: &XdgEnv) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for data_dir in env.data_dirs() {
        push_unique(&mut dirs, data_dir.join("wayland-sessions"));
    }
    push_unique(&mut dirs, PathBuf::from("/usr/share/wayland-sessions"));
    dirs
}

fn systemd_user_dirs(env: &XdgEnv) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(config_home) = env.config_home() {
        push_unique(&mut dirs, config_home.join("systemd/user"));
    }
    push_unique(&mut dirs, PathBuf::from("/etc/systemd/user"));
    push_unique(&mut dirs, PathBuf::from("/usr/local/lib/systemd/user"));
    push_unique(&mut dirs, PathBuf::from("/usr/lib/systemd/user"));
    dirs
}

fn dbus_service_dirs(env: &XdgEnv) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(data_home) = env.data_home() {
        push_unique(&mut dirs, data_home.join("dbus-1/services"));
    }
    push_unique(&mut dirs, PathBuf::from("/usr/local/share/dbus-1/services"));
    push_unique(&mut dirs, PathBuf::from("/usr/share/dbus-1/services"));
    dirs
}

/// Runs all 6 diagnostic groups against `ctx` and returns a structured [`DoctorReport`].
#[must_use]
pub fn run_doctor(ctx: &DoctorContext) -> DoctorReport {
    let mut checks = Vec::new();

    // Probe compositor IPC first so `runtime_env` knows whether a live Kylver session is active,
    // while still emitting diagnostic groups in canonical report order.
    let (ipc_checks, live_session) = check_compositor_ipc(ctx);

    checks.extend(check_binaries(ctx));
    checks.extend(check_runtime_env(ctx, live_session));
    checks.extend(ipc_checks);
    checks.extend(check_hardware_seat(ctx));
    checks.extend(check_assets_config(ctx));
    checks.extend(check_systemd_dbus(ctx));

    DoctorReport::from_checks(checks)
}

fn read_non_empty_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn read_non_empty_string(var: &str) -> Option<String> {
    std::env::var(var).ok().filter(|value| !value.is_empty())
}

fn push_unique(out: &mut Vec<PathBuf>, path: PathBuf) {
    if !out.contains(&path) {
        out.push(path);
    }
}

#[cfg(test)]
mod tests;
