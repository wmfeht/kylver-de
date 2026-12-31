// SPDX-License-Identifier: MIT

mod assets_config;
pub mod automation;
mod binaries;
mod compositor_ipc;
mod hardware_seat;
pub(crate) mod install_source;
mod live_diagnostics;
mod multi_gpu;
mod runtime_env;
mod systemd_dbus;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use kylver_protocol::ipc::socket_path_for_display;
use kylver_tokens::paths::XdgEnv;
use kylver_tokens::{LockProcessConfig, ShellProcessConfig, default_shell_process_config_paths};
use serde_json::{Map, Value};

use assets_config::check_assets_config;
use binaries::check_binaries;
use compositor_ipc::check_compositor_ipc;
use hardware_seat::check_hardware_seat;
use install_source::check_install_source;
use runtime_env::check_runtime_env;
use systemd_dbus::check_systemd_dbus;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
}

impl CheckStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Warn => "WARN",
            Self::Fail => "FAIL",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorCheck {
    pub id: &'static str,
    pub category: &'static str,
    pub status: CheckStatus,
    pub summary: String,
    pub detail: Option<String>,
    pub remediation: Option<String>,
}

impl DoctorCheck {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorReport {
    automation: Option<Box<kylver_protocol::automation::DoctorAutomationReport>>,
    pub live_diagnostics: Option<kylver_protocol::ipc::DiagnosticReport>,
    pub overall: CheckStatus,
    pub checks: Vec<DoctorCheck>,
}

impl DoctorReport {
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
            live_diagnostics: None,
        }
    }

    #[must_use]
    pub fn with_live_diagnostics(
        mut self,
        report: Option<kylver_protocol::ipc::DiagnosticReport>,
    ) -> Self {
        if let Some(ref diag) = report {
            let live_overall = live_diagnostics::worst_status(diag);
            if live_overall > self.overall {
                self.overall = live_overall;
            }
        }
        self.live_diagnostics = report;
        self
    }

    #[must_use = "propagate the doctor exit code to the process"]
    pub const fn exit_code(&self, strict: bool) -> ExitCode {
        match self.overall {
            CheckStatus::Pass => ExitCode::SUCCESS,
            CheckStatus::Warn if !strict => ExitCode::SUCCESS,
            CheckStatus::Warn | CheckStatus::Fail => ExitCode::FAILURE,
        }
    }

    #[must_use]
    pub fn to_json_value(&self) -> Value {
        let mut obj = Map::new();
        if let Some(report) = &self.automation {
            obj.insert("automation".into(), serde_json::json!(report));
        }
        if let Some(diag) = &self.live_diagnostics {
            obj.insert("diagnostics".into(), serde_json::json!(diag));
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

    pub fn to_json_pretty(&self) -> Result<String> {
        serde_json::to_string_pretty(&self.to_json_value())
            .context("failed to serialize doctor report as JSON")
    }
}

#[derive(Debug, Clone)]
pub struct DoctorContext {
    pub broker_path: Option<PathBuf>,
    pub path_dirs: Vec<PathBuf>,
    pub xdg_runtime_dir: Option<PathBuf>,
    pub wayland_display: Option<String>,
    pub display: Option<String>,
    pub kylver_socket_env: Option<PathBuf>,
    pub socket_path: PathBuf,
    pub xdg_current_desktop: Option<String>,
    pub xdg_session_type: Option<String>,
    pub dbus_session_bus_address: Option<String>,
    pub dri_dir: PathBuf,
    pub sys_dir: PathBuf,
    pub vulkan_icd_dirs: Vec<PathBuf>,
    pub vk_icd_filenames: Option<String>,
    pub systemd_seats_dir: PathBuf,
    pub seatd_socket_path: PathBuf,
    pub libseat_backend: Option<String>,
    pub xdg_env: XdgEnv,
    pub wayland_sessions_dirs: Vec<PathBuf>,
    pub systemd_user_dirs: Vec<PathBuf>,
    pub dbus_service_dirs: Vec<PathBuf>,
    pub shell_process_config: ShellProcessConfig,
    pub lock_process_config: LockProcessConfig,
    pub include_dev_tree: bool,
}

impl DoctorContext {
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
        let process_config_paths = default_shell_process_config_paths();
        let shell_process_config = ShellProcessConfig::load_layered(&process_config_paths);
        let lock_process_config = LockProcessConfig::load_layered(&process_config_paths);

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
            sys_dir: PathBuf::from("/sys"),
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
            shell_process_config,
            lock_process_config,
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

#[must_use]
pub fn run_doctor(ctx: &DoctorContext) -> DoctorReport {
    let mut checks = Vec::new();

    // Probe compositor IPC first so `runtime_env` knows whether a live Kylver session is active,
    // while still emitting diagnostic groups in canonical report order.
    let (ipc_checks, live_session) = check_compositor_ipc(ctx);

    checks.extend(check_binaries(ctx));
    checks.extend(check_install_source());
    checks.extend(check_runtime_env(ctx, live_session));
    checks.extend(ipc_checks);
    checks.extend(check_hardware_seat(ctx));
    checks.extend(check_assets_config(ctx));
    checks.extend(check_systemd_dbus(ctx));

    let live_diag = if live_session {
        live_diagnostics::try_live_diagnostics(&ctx.socket_path)
    } else {
        None
    };

    DoctorReport::from_checks(checks).with_live_diagnostics(live_diag)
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
