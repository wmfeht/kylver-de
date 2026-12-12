//! Local environment, asset, packaging, hardware, and live compositor diagnostics for
//! `kylverctl doctor`.
//!
//! Every check operates solely through an injectable [`DoctorContext`] so all 6 diagnostic groups
//! are 100% hermetic in `TempDir`-backed unit tests without probing the host operating system.

use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use kylver_protocol::ipc::{
    CompositorSnapshot, ControlRequest, ControlResponse, send_request, socket_path_for_display,
};
use kylver_tokens::ThemeOverride;
use kylver_tokens::paths::{XdgEnv, kylver_data_file_candidates, kylver_layered_asset_dirs};
use serde_json::{Map, Value};

/// Required Kylver workspace binaries that must exist and be executable on `PATH`.
const REQUIRED_BINARIES: &[&str] = &["kylver", "kylver-shell", "kylver-settings", "kylverctl"];

/// Optional runtime helper binaries that unlock XWayland, clipboard, capture, session env sync,
/// systemd user units, and secret keyring integration.
const OPTIONAL_BINARIES: &[&str] = &[
    "Xwayland",
    "wl-copy",
    "wl-paste",
    "ffmpeg",
    "dbus-update-activation-environment",
    "systemctl",
    "gnome-keyring-daemon",
];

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
        Self { overall, checks }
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
    /// searching for bundled assets via [`kylver_layered_asset_dirs`].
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

        let socket_path = socket_override.unwrap_or_else(|| {
            kylver_socket_env.clone().unwrap_or_else(|| {
                socket_path_for_display(xdg_runtime_dir.as_deref(), wayland_display.as_deref())
            })
        });

        let mut wayland_sessions_dirs = Vec::new();
        for data_dir in xdg_env.data_dirs() {
            push_unique(
                &mut wayland_sessions_dirs,
                data_dir.join("wayland-sessions"),
            );
        }
        push_unique(
            &mut wayland_sessions_dirs,
            PathBuf::from("/usr/share/wayland-sessions"),
        );

        let mut systemd_user_dirs = Vec::new();
        if let Some(config_home) = xdg_env.config_home() {
            push_unique(&mut systemd_user_dirs, config_home.join("systemd/user"));
        }
        push_unique(&mut systemd_user_dirs, PathBuf::from("/etc/systemd/user"));
        push_unique(
            &mut systemd_user_dirs,
            PathBuf::from("/usr/local/lib/systemd/user"),
        );
        push_unique(
            &mut systemd_user_dirs,
            PathBuf::from("/usr/lib/systemd/user"),
        );

        let mut dbus_service_dirs = Vec::new();
        if let Some(data_home) = xdg_env.data_home() {
            push_unique(&mut dbus_service_dirs, data_home.join("dbus-1/services"));
        }
        push_unique(
            &mut dbus_service_dirs,
            PathBuf::from("/usr/local/share/dbus-1/services"),
        );
        push_unique(
            &mut dbus_service_dirs,
            PathBuf::from("/usr/share/dbus-1/services"),
        );

        Self {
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

// ---------------------------------------------------------------------------
// Group 1: binaries
// ---------------------------------------------------------------------------

fn check_binaries(ctx: &DoctorContext) -> Vec<DoctorCheck> {
    let mut found_req = Vec::new();
    let mut missing_req = Vec::new();
    for &bin in REQUIRED_BINARIES {
        if let Some(path) = find_executable(bin, &ctx.path_dirs) {
            found_req.push(format!("{bin}={}", path.display()));
        } else {
            missing_req.push(bin);
        }
    }

    let required_check = if missing_req.is_empty() {
        DoctorCheck {
            id: "binaries.required",
            category: "binaries",
            status: CheckStatus::Pass,
            summary: format!(
                "All {} required Kylver binaries found and executable",
                REQUIRED_BINARIES.len()
            ),
            detail: Some(found_req.join(", ")),
            remediation: None,
        }
    } else {
        DoctorCheck {
            id: "binaries.required",
            category: "binaries",
            status: CheckStatus::Fail,
            summary: format!("Missing required binaries: {}", missing_req.join(", ")),
            detail: if found_req.is_empty() {
                Some("No required Kylver binaries found on PATH".to_owned())
            } else {
                Some(format!("Found: {}", found_req.join(", ")))
            },
            remediation: Some(
                "Install Kylver binaries (`mise run install-local` or system package) and ensure their bin directory is in PATH"
                    .to_owned(),
            ),
        }
    };

    let mut found_opt = Vec::new();
    let mut missing_opt = Vec::new();
    for &bin in OPTIONAL_BINARIES {
        if let Some(path) = find_executable(bin, &ctx.path_dirs) {
            found_opt.push(format!("{bin}={}", path.display()));
        } else {
            missing_opt.push(bin);
        }
    }

    let optional_check = if missing_opt.is_empty() {
        DoctorCheck {
            id: "binaries.optional",
            category: "binaries",
            status: CheckStatus::Pass,
            summary: format!(
                "All {} optional session helper binaries found",
                OPTIONAL_BINARIES.len()
            ),
            detail: Some(found_opt.join(", ")),
            remediation: None,
        }
    } else {
        DoctorCheck {
            id: "binaries.optional",
            category: "binaries",
            status: CheckStatus::Warn,
            summary: format!("Missing optional tools: {}", missing_opt.join(", ")),
            detail: if found_opt.is_empty() {
                Some("No optional helper binaries found on PATH".to_owned())
            } else {
                Some(format!("Found: {}", found_opt.join(", ")))
            },
            remediation: Some(
                "Install missing optional packages for XWayland, Wayland clipboard, screen recording, systemd/D-Bus activation, and keyring support"
                    .to_owned(),
            ),
        }
    };

    vec![required_check, optional_check]
}

fn find_executable(name: &str, path_dirs: &[PathBuf]) -> Option<PathBuf> {
    for dir in path_dirs {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
}

// ---------------------------------------------------------------------------
// Group 2: runtime_env
// ---------------------------------------------------------------------------

fn check_runtime_env(ctx: &DoctorContext, live_session: bool) -> Vec<DoctorCheck> {
    let xdg_runtime_check = check_xdg_runtime_dir(ctx.xdg_runtime_dir.as_deref());
    let session_vars_check = check_session_env_vars(ctx, live_session);
    let dbus_check = check_dbus_env_var(ctx.dbus_session_bus_address.as_deref());

    vec![xdg_runtime_check, session_vars_check, dbus_check]
}

fn check_xdg_runtime_dir(runtime_dir: Option<&Path>) -> DoctorCheck {
    let Some(dir) = runtime_dir.filter(|p| !p.as_os_str().is_empty()) else {
        return DoctorCheck {
            id: "runtime_env.xdg_runtime_dir",
            category: "runtime_env",
            status: CheckStatus::Fail,
            summary: "XDG_RUNTIME_DIR is not set".to_owned(),
            detail: None,
            remediation: Some(
                "Ensure pam_systemd or your session manager exports a private XDG_RUNTIME_DIR with mode 0700"
                    .to_owned(),
            ),
        };
    };

    let meta = match fs::metadata(dir) {
        Ok(meta) => meta,
        Err(err) => {
            return DoctorCheck {
                id: "runtime_env.xdg_runtime_dir",
                category: "runtime_env",
                status: CheckStatus::Fail,
                summary: format!("XDG_RUNTIME_DIR is inaccessible: {}", dir.display()),
                detail: Some(err.to_string()),
                remediation: Some(format!(
                    "Create {} owned by your user with mode 0700",
                    dir.display()
                )),
            };
        }
    };

    if !meta.is_dir() {
        return DoctorCheck {
            id: "runtime_env.xdg_runtime_dir",
            category: "runtime_env",
            status: CheckStatus::Fail,
            summary: format!("XDG_RUNTIME_DIR is not a directory: {}", dir.display()),
            detail: None,
            remediation: Some(format!(
                "Replace {} with a private directory (mode 0700)",
                dir.display()
            )),
        };
    }

    let mode = meta.permissions().mode() & 0o777;
    if mode != 0o700 {
        let exposure = if mode & 0o077 != 0 {
            "group/world accessible"
        } else {
            "unexpected owner permissions"
        };
        return DoctorCheck {
            id: "runtime_env.xdg_runtime_dir",
            category: "runtime_env",
            status: CheckStatus::Fail,
            summary: format!(
                "XDG_RUNTIME_DIR {} has mode {:04o} ({exposure}; expected 0700)",
                dir.display(),
                mode
            ),
            detail: Some(format!("Observed permissions: {:04o}", mode)),
            remediation: Some(format!("Run `chmod 0700 {}`", dir.display())),
        };
    }

    DoctorCheck {
        id: "runtime_env.xdg_runtime_dir",
        category: "runtime_env",
        status: CheckStatus::Pass,
        summary: format!("XDG_RUNTIME_DIR {} exists with mode 0700", dir.display()),
        detail: None,
        remediation: None,
    }
}

fn check_session_env_vars(ctx: &DoctorContext, live_session: bool) -> DoctorCheck {
    let wayland = ctx.wayland_display.as_deref().unwrap_or("<unset>");
    let x11 = ctx.display.as_deref().unwrap_or("<unset>");
    let sock_env = ctx
        .kylver_socket_env
        .as_deref()
        .map_or_else(|| "<unset>".to_owned(), |p| p.display().to_string());
    let desktop = ctx.xdg_current_desktop.as_deref().unwrap_or("<unset>");
    let session_type = ctx.xdg_session_type.as_deref().unwrap_or("<unset>");

    let detail = format!(
        "WAYLAND_DISPLAY={wayland}, DISPLAY={x11}, KYLVER_SOCKET={sock_env}, XDG_CURRENT_DESKTOP={desktop}, XDG_SESSION_TYPE={session_type}"
    );

    if !live_session {
        return DoctorCheck {
            id: "runtime_env.session",
            category: "runtime_env",
            status: CheckStatus::Pass,
            summary: "Session display/desktop variables inspected (no live Kylver session)"
                .to_owned(),
            detail: Some(detail),
            remediation: None,
        };
    }

    let mut warnings = Vec::new();
    if ctx.wayland_display.is_none() {
        warnings.push("WAYLAND_DISPLAY is unset");
    }
    let has_kylver_desktop = ctx
        .xdg_current_desktop
        .as_deref()
        .is_some_and(|val| val.split(':').any(|segment| segment == "kylver"));
    if !has_kylver_desktop {
        warnings.push("XDG_CURRENT_DESKTOP is not `kylver`");
    }
    if ctx.xdg_session_type.as_deref() != Some("wayland") {
        warnings.push("XDG_SESSION_TYPE is not `wayland`");
    }

    if warnings.is_empty() {
        DoctorCheck {
            id: "runtime_env.session",
            category: "runtime_env",
            status: CheckStatus::Pass,
            summary: format!(
                "Live session environment configured (WAYLAND_DISPLAY={wayland}, XDG_CURRENT_DESKTOP={desktop})"
            ),
            detail: Some(detail),
            remediation: None,
        }
    } else {
        DoctorCheck {
            id: "runtime_env.session",
            category: "runtime_env",
            status: CheckStatus::Warn,
            summary: format!("Live session environment issues: {}", warnings.join("; ")),
            detail: Some(detail),
            remediation: Some(
                "Launch Kylver via `kylver --session` or `kylver-session.target` so desktop environment variables are exported"
                    .to_owned(),
            ),
        }
    }
}

fn check_dbus_env_var(dbus_addr: Option<&str>) -> DoctorCheck {
    match dbus_addr.filter(|s| !s.trim().is_empty()) {
        Some(addr) => DoctorCheck {
            id: "runtime_env.dbus",
            category: "runtime_env",
            status: CheckStatus::Pass,
            summary: "DBUS_SESSION_BUS_ADDRESS is set".to_owned(),
            detail: Some(addr.to_owned()),
            remediation: None,
        },
        None => DoctorCheck {
            id: "runtime_env.dbus",
            category: "runtime_env",
            status: CheckStatus::Warn,
            summary: "DBUS_SESSION_BUS_ADDRESS is not set".to_owned(),
            detail: None,
            remediation: Some(
                "Start the session with systemd user D-Bus activation or `dbus-run-session`"
                    .to_owned(),
            ),
        },
    }
}

// ---------------------------------------------------------------------------
// Group 3: compositor_ipc
// ---------------------------------------------------------------------------

fn check_compositor_ipc(ctx: &DoctorContext) -> (Vec<DoctorCheck>, bool) {
    let response = match send_request(&ctx.socket_path, &ControlRequest::Status) {
        Ok(resp) => resp,
        Err(err) => {
            let check = DoctorCheck {
                id: "compositor_ipc.status",
                category: "compositor_ipc",
                status: CheckStatus::Warn,
                summary: format!(
                    "Compositor IPC offline at {} (no running session)",
                    ctx.socket_path.display()
                ),
                detail: Some(err.to_string()),
                remediation: Some(
                    "Start a Kylver session (`kylver --session` or `systemctl --user start kylver-session.target`) or pass `--socket <PATH>`"
                        .to_owned(),
                ),
            };
            return (vec![check], false);
        }
    };

    let ControlResponse::Ok { data, .. } = response else {
        let message = match response {
            ControlResponse::Err { message } => message,
            ControlResponse::Ok { .. } => String::new(),
        };
        let check = DoctorCheck {
            id: "compositor_ipc.status",
            category: "compositor_ipc",
            status: CheckStatus::Fail,
            summary: "Compositor IPC returned an error for status query".to_owned(),
            detail: Some(message),
            remediation: Some(
                "Inspect compositor logs (`journalctl --user -u kylver.service`)".to_owned(),
            ),
        };
        return (vec![check], true);
    };

    let Some(snapshot) =
        data.and_then(|val| serde_json::from_value::<CompositorSnapshot>(val).ok())
    else {
        let check = DoctorCheck {
            id: "compositor_ipc.status",
            category: "compositor_ipc",
            status: CheckStatus::Warn,
            summary: format!(
                "Compositor reachable at {}, but status snapshot payload could not be decoded",
                ctx.socket_path.display()
            ),
            detail: None,
            remediation: Some(
                "Verify `kylver` and `kylverctl` are built from matching versions".to_owned(),
            ),
        };
        return (vec![check], true);
    };

    let active_layout = if snapshot.active_layout.trim().is_empty() {
        "unknown"
    } else {
        snapshot.active_layout.as_str()
    };

    let mut status_details = vec![
        format!(
            "wayland_display={}",
            if snapshot.wayland_display.is_empty() {
                "none"
            } else {
                snapshot.wayland_display.as_str()
            }
        ),
        format!("active_workspace={}", snapshot.active_workspace),
        format!("active_layout={active_layout}"),
        format!("outputs={}", snapshot.outputs.len()),
        format!("windows={}", snapshot.windows.len()),
    ];
    if let Some(ref xdisp) = snapshot.xwayland_display {
        status_details.push(format!("xwayland_display={xdisp}"));
    }
    if let Some(ref mode) = snapshot.shell_ownership_mode {
        status_details.push(format!("shell_ownership_mode={mode}"));
    }
    if let Some(ref sup) = snapshot.shell_supervisor_state {
        status_details.push(format!("shell_supervisor_state={sup}"));
    }
    if let Some(restarts) = snapshot.shell_restart_count {
        status_details.push(format!("shell_restart_count={restarts}"));
    }

    let status_check = DoctorCheck {
        id: "compositor_ipc.status",
        category: "compositor_ipc",
        status: CheckStatus::Pass,
        summary: format!(
            "Compositor reachable at {} (layout: {active_layout}, {} output(s), {} workspace(s))",
            ctx.socket_path.display(),
            snapshot.outputs.len(),
            snapshot.workspaces.len()
        ),
        detail: Some(status_details.join(", ")),
        remediation: None,
    };

    let shell_check = check_live_shell_health(&snapshot);
    (vec![status_check, shell_check], true)
}

fn check_live_shell_health(snapshot: &CompositorSnapshot) -> DoctorCheck {
    let ownership = snapshot
        .shell_ownership_mode
        .as_deref()
        .unwrap_or("unknown");
    let supervisor = snapshot
        .shell_supervisor_state
        .as_deref()
        .unwrap_or("unknown");
    let restarts = snapshot.shell_restart_count.unwrap_or(0);
    let detail = format!(
        "shell_connected={}, ownership={ownership}, supervisor_state={supervisor}, restarts={restarts}, panels={}",
        snapshot.shell_connected,
        snapshot.panels.len()
    );

    if supervisor == "circuit-open" {
        return DoctorCheck {
            id: "compositor_ipc.shell",
            category: "compositor_ipc",
            status: CheckStatus::Fail,
            summary: "kylver-shell supervisor circuit breaker is open".to_owned(),
            detail: Some(detail),
            remediation: Some(
                "Inspect kylver-shell crash logs and run `kylverctl shell restart` to reset the circuit breaker"
                    .to_owned(),
            ),
        };
    }

    if ownership == "disabled" || supervisor == "disabled" {
        return DoctorCheck {
            id: "compositor_ipc.shell",
            category: "compositor_ipc",
            status: CheckStatus::Warn,
            summary: "kylver-shell is disabled (--no-shell)".to_owned(),
            detail: Some(detail),
            remediation: Some(
                "Restart kylver without `--no-shell` to enable the desktop shell".to_owned(),
            ),
        };
    }

    if !snapshot.shell_connected {
        let remediation = if ownership == "external-systemd" {
            "Run `systemctl --user restart kylver-shell.service` and check `journalctl --user -u kylver-shell.service`"
        } else {
            "Run `kylverctl shell restart` and inspect kylver-shell logs"
        };
        return DoctorCheck {
            id: "compositor_ipc.shell",
            category: "compositor_ipc",
            status: CheckStatus::Fail,
            summary: "kylver-shell is disconnected from the compositor".to_owned(),
            detail: Some(detail),
            remediation: Some(remediation.to_owned()),
        };
    }

    DoctorCheck {
        id: "compositor_ipc.shell",
        category: "compositor_ipc",
        status: CheckStatus::Pass,
        summary: format!(
            "kylver-shell connected ({} panel(s), supervisor: {supervisor})",
            snapshot.panels.len()
        ),
        detail: Some(detail),
        remediation: None,
    }
}

// ---------------------------------------------------------------------------
// Group 4: hardware_seat
// ---------------------------------------------------------------------------

fn check_hardware_seat(ctx: &DoctorContext) -> Vec<DoctorCheck> {
    vec![
        check_drm_devices(&ctx.dri_dir),
        check_vulkan_icds(&ctx.vulkan_icd_dirs, ctx.vk_icd_filenames.as_deref()),
        check_seat_provider(
            &ctx.systemd_seats_dir,
            &ctx.seatd_socket_path,
            ctx.libseat_backend.as_deref(),
        ),
    ]
}

fn check_drm_devices(dri_dir: &Path) -> DoctorCheck {
    let entries = match fs::read_dir(dri_dir) {
        Ok(entries) => entries,
        Err(err) => {
            return DoctorCheck {
                id: "hardware_seat.drm",
                category: "hardware_seat",
                status: CheckStatus::Warn,
                summary: format!(
                    "DRM device directory {} is unavailable (headless backend only)",
                    dri_dir.display()
                ),
                detail: Some(err.to_string()),
                remediation: Some(
                    "Verify GPU kernel drivers are loaded and `/dev/dri` exists for KMS sessions"
                        .to_owned(),
                ),
            };
        }
    };

    let mut readable_cards = Vec::new();
    let mut unreadable_cards = Vec::new();
    let mut readable_renders = Vec::new();
    let mut unreadable_renders = Vec::new();

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if name.starts_with("card") {
            if File::open(&path).is_ok() {
                readable_cards.push(name);
            } else {
                unreadable_cards.push(name);
            }
        } else if name.starts_with("renderD") {
            if File::open(&path).is_ok() {
                readable_renders.push(name);
            } else {
                unreadable_renders.push(name);
            }
        }
    }

    readable_cards.sort();
    unreadable_cards.sort();
    readable_renders.sort();
    unreadable_renders.sort();

    if readable_cards.is_empty()
        && unreadable_cards.is_empty()
        && readable_renders.is_empty()
        && unreadable_renders.is_empty()
    {
        return DoctorCheck {
            id: "hardware_seat.drm",
            category: "hardware_seat",
            status: CheckStatus::Warn,
            summary: format!(
                "No DRM card* or renderD* nodes found in {}",
                dri_dir.display()
            ),
            detail: None,
            remediation: Some(
                "Ensure DRM/KMS GPU drivers are loaded (`ls -l /dev/dri`)".to_owned(),
            ),
        };
    }

    let mut detail_parts = Vec::new();
    if !readable_cards.is_empty() {
        detail_parts.push(format!("readable cards: {}", readable_cards.join(", ")));
    }
    if !unreadable_cards.is_empty() {
        detail_parts.push(format!("unreadable cards: {}", unreadable_cards.join(", ")));
    }
    if !readable_renders.is_empty() {
        detail_parts.push(format!(
            "readable render nodes: {}",
            readable_renders.join(", ")
        ));
    }
    if !unreadable_renders.is_empty() {
        detail_parts.push(format!(
            "unreadable render nodes: {}",
            unreadable_renders.join(", ")
        ));
    }

    if !readable_cards.is_empty()
        && !readable_renders.is_empty()
        && unreadable_cards.is_empty()
        && unreadable_renders.is_empty()
    {
        DoctorCheck {
            id: "hardware_seat.drm",
            category: "hardware_seat",
            status: CheckStatus::Pass,
            summary: format!(
                "DRM devices readable ({} card(s), {} render node(s))",
                readable_cards.len(),
                readable_renders.len()
            ),
            detail: Some(detail_parts.join("; ")),
            remediation: None,
        }
    } else {
        DoctorCheck {
            id: "hardware_seat.drm",
            category: "hardware_seat",
            status: CheckStatus::Warn,
            summary: format!("Incomplete DRM device access in {}", dri_dir.display()),
            detail: Some(detail_parts.join("; ")),
            remediation: Some(
                "Add your user to the `video` and `render` groups or launch via systemd-logind/seatd"
                    .to_owned(),
            ),
        }
    }
}

fn check_vulkan_icds(icd_dirs: &[PathBuf], vk_icd_filenames: Option<&str>) -> DoctorCheck {
    let mut valid_manifests = Vec::new();
    let mut invalid_explicit = Vec::new();

    if let Some(raw) = vk_icd_filenames.filter(|s| !s.trim().is_empty()) {
        for entry in raw.split(':').filter(|s| !s.trim().is_empty()) {
            let path = PathBuf::from(entry);
            if is_valid_json_file(&path) {
                push_unique(&mut valid_manifests, path);
            } else {
                invalid_explicit.push(entry.to_owned());
            }
        }
    }

    for dir in icd_dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        let mut dir_paths: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
            .collect();
        dir_paths.sort();
        for path in dir_paths {
            if is_valid_json_file(&path) {
                push_unique(&mut valid_manifests, path);
            }
        }
    }

    let valid_list: Vec<String> = valid_manifests
        .iter()
        .map(|p| p.display().to_string())
        .collect();

    if !valid_manifests.is_empty() && invalid_explicit.is_empty() {
        return DoctorCheck {
            id: "hardware_seat.vulkan_icd",
            category: "hardware_seat",
            status: CheckStatus::Pass,
            summary: format!(
                "Found {} Vulkan ICD JSON manifest(s)",
                valid_manifests.len()
            ),
            detail: Some(valid_list.join(", ")),
            remediation: None,
        };
    }

    if !valid_manifests.is_empty() {
        return DoctorCheck {
            id: "hardware_seat.vulkan_icd",
            category: "hardware_seat",
            status: CheckStatus::Warn,
            summary: format!(
                "Found {} valid Vulkan ICD manifest(s), but VK_ICD_FILENAMES has invalid entries",
                valid_manifests.len()
            ),
            detail: Some(format!(
                "valid: {}; invalid VK_ICD_FILENAMES: {}",
                valid_list.join(", "),
                invalid_explicit.join(", ")
            )),
            remediation: Some(
                "Fix or unset VK_ICD_FILENAMES so every path points to a readable Vulkan ICD JSON file"
                    .to_owned(),
            ),
        };
    }

    if !invalid_explicit.is_empty() {
        return DoctorCheck {
            id: "hardware_seat.vulkan_icd",
            category: "hardware_seat",
            status: CheckStatus::Fail,
            summary: "VK_ICD_FILENAMES points to missing or invalid Vulkan ICD JSON manifests"
                .to_owned(),
            detail: Some(format!("invalid: {}", invalid_explicit.join(", "))),
            remediation: Some(
                "Fix or unset VK_ICD_FILENAMES and install Vulkan GPU driver ICD packages"
                    .to_owned(),
            ),
        };
    }

    DoctorCheck {
        id: "hardware_seat.vulkan_icd",
        category: "hardware_seat",
        status: CheckStatus::Warn,
        summary: "No Vulkan ICD JSON manifests found".to_owned(),
        detail: Some(format!(
            "Searched: {}",
            icd_dirs
                .iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
        remediation: Some(
            "Install Vulkan drivers for your GPU (e.g. vulkan-radeon, vulkan-intel, nvidia-utils, or vulkan-swrast)"
                .to_owned(),
        ),
    }
}

fn is_valid_json_file(path: &Path) -> bool {
    fs::read_to_string(path)
        .ok()
        .is_some_and(|text| serde_json::from_str::<Value>(&text).is_ok())
}

fn check_seat_provider(
    systemd_seats_dir: &Path,
    seatd_socket_path: &Path,
    libseat_backend: Option<&str>,
) -> DoctorCheck {
    let has_logind = systemd_seats_dir.is_dir();
    let has_seatd = fs::metadata(seatd_socket_path).is_ok_and(|meta| !meta.is_dir());

    let mut providers = Vec::new();
    if has_logind {
        providers.push(format!("systemd-logind ({})", systemd_seats_dir.display()));
    }
    if has_seatd {
        providers.push(format!("seatd ({})", seatd_socket_path.display()));
    }

    let backend_note = libseat_backend
        .filter(|s| !s.trim().is_empty())
        .map(|b| format!("LIBSEAT_BACKEND={b}"));

    if let Some(backend) = libseat_backend.filter(|s| !s.trim().is_empty()) {
        if backend == "seatd" && !has_seatd {
            return DoctorCheck {
                id: "hardware_seat.seat_provider",
                category: "hardware_seat",
                status: CheckStatus::Warn,
                summary: format!(
                    "LIBSEAT_BACKEND=seatd is set, but {} was not found",
                    seatd_socket_path.display()
                ),
                detail: backend_note,
                remediation: Some(
                    "Start seatd (`systemctl enable --now seatd`) or unset LIBSEAT_BACKEND"
                        .to_owned(),
                ),
            };
        }
        if backend == "logind" && !has_logind {
            return DoctorCheck {
                id: "hardware_seat.seat_provider",
                category: "hardware_seat",
                status: CheckStatus::Warn,
                summary: format!(
                    "LIBSEAT_BACKEND=logind is set, but {} was not found",
                    systemd_seats_dir.display()
                ),
                detail: backend_note,
                remediation: Some(
                    "Ensure systemd-logind is active or unset LIBSEAT_BACKEND".to_owned(),
                ),
            };
        }
    }

    if !providers.is_empty() {
        let mut detail_parts = providers.clone();
        if let Some(note) = backend_note {
            detail_parts.push(note);
        }
        return DoctorCheck {
            id: "hardware_seat.seat_provider",
            category: "hardware_seat",
            status: CheckStatus::Pass,
            summary: format!("Seat provider available: {}", providers.join(", ")),
            detail: Some(detail_parts.join("; ")),
            remediation: None,
        };
    }

    DoctorCheck {
        id: "hardware_seat.seat_provider",
        category: "hardware_seat",
        status: CheckStatus::Warn,
        summary: "No seat provider detected (neither systemd-logind nor seatd)".to_owned(),
        detail: Some(format!(
            "Checked {} and {}{}",
            systemd_seats_dir.display(),
            seatd_socket_path.display(),
            backend_note
                .map(|n| format!(" ({n})"))
                .unwrap_or_default()
        )),
        remediation: Some(
            "Ensure systemd-logind is running or enable seatd for DRM/KMS input & display seat access"
                .to_owned(),
        ),
    }
}

// ---------------------------------------------------------------------------
// Group 5: assets_config
// ---------------------------------------------------------------------------

fn check_assets_config(ctx: &DoctorContext) -> Vec<DoctorCheck> {
    vec![
        check_bundled_assets(ctx),
        check_wayland_session_desktop(&ctx.wayland_sessions_dirs),
        check_user_theme_toml(&ctx.xdg_env),
        check_user_shell_toml(&ctx.xdg_env),
    ]
}

fn check_bundled_assets(ctx: &DoctorContext) -> DoctorCheck {
    let mut found = Vec::new();
    let mut missing = Vec::new();

    // 1. extensions/ (directory containing at least one entry)
    let ext_dirs =
        kylver_layered_asset_dirs(&ctx.xdg_env, "extensions", None, None, ctx.include_dev_tree);
    if let Some(dir) = ext_dirs.iter().rev().find(|dir| dir_has_entries(dir)) {
        found.push(format!("extensions={}", dir.display()));
    } else {
        missing.push("extensions/");
    }

    // 2. layouts/master
    let layout_dirs =
        kylver_layered_asset_dirs(&ctx.xdg_env, "layouts", None, None, ctx.include_dev_tree);
    if let Some(path) = layout_dirs
        .iter()
        .rev()
        .map(|dir| dir.join("master"))
        .find(|p| p.exists())
    {
        found.push(format!("layouts/master={}", path.display()));
    } else {
        missing.push("layouts/master");
    }

    // 3. decorations/default
    let dec_dirs = kylver_layered_asset_dirs(
        &ctx.xdg_env,
        "decorations",
        None,
        None,
        ctx.include_dev_tree,
    );
    if let Some(path) = dec_dirs
        .iter()
        .rev()
        .map(|dir| dir.join("default"))
        .find(|p| p.exists())
    {
        found.push(format!("decorations/default={}", path.display()));
    } else {
        missing.push("decorations/default");
    }

    // 4. workflows/keybinds
    let wf_dirs =
        kylver_layered_asset_dirs(&ctx.xdg_env, "workflows", None, None, ctx.include_dev_tree);
    if let Some(path) = wf_dirs
        .iter()
        .rev()
        .map(|dir| dir.join("keybinds"))
        .find(|p| p.exists())
    {
        found.push(format!("workflows/keybinds={}", path.display()));
    } else {
        missing.push("workflows/keybinds");
    }

    // 5. types/kylver-shell.d.luau
    let type_dirs =
        kylver_layered_asset_dirs(&ctx.xdg_env, "types", None, None, ctx.include_dev_tree);
    if let Some(path) = type_dirs
        .iter()
        .rev()
        .map(|dir| dir.join("kylver-shell.d.luau"))
        .find(|p| p.is_file())
    {
        found.push(format!("types/kylver-shell.d.luau={}", path.display()));
    } else {
        missing.push("types/kylver-shell.d.luau");
    }

    if missing.is_empty() {
        DoctorCheck {
            id: "assets_config.bundled_assets",
            category: "assets_config",
            status: CheckStatus::Pass,
            summary: "All 5 bundled Kylver asset groups found".to_owned(),
            detail: Some(found.join(", ")),
            remediation: None,
        }
    } else {
        DoctorCheck {
            id: "assets_config.bundled_assets",
            category: "assets_config",
            status: CheckStatus::Fail,
            summary: format!("Missing bundled assets: {}", missing.join(", ")),
            detail: if found.is_empty() {
                None
            } else {
                Some(format!("Found: {}", found.join(", ")))
            },
            remediation: Some(
                "Run `mise run install-local` (or system package install) or ensure XDG_DATA_DIRS includes the Kylver share directory"
                    .to_owned(),
            ),
        }
    }
}

fn dir_has_entries(dir: &Path) -> bool {
    fs::read_dir(dir)
        .ok()
        .is_some_and(|mut entries| entries.next().is_some())
}

fn check_wayland_session_desktop(wayland_sessions_dirs: &[PathBuf]) -> DoctorCheck {
    for dir in wayland_sessions_dirs {
        let candidate = dir.join("kylver.desktop");
        if candidate.is_file() {
            return match fs::read_to_string(&candidate) {
                Ok(_) => DoctorCheck {
                    id: "assets_config.wayland_session",
                    category: "assets_config",
                    status: CheckStatus::Pass,
                    summary: format!("Wayland session entry found at {}", candidate.display()),
                    detail: None,
                    remediation: None,
                },
                Err(err) => DoctorCheck {
                    id: "assets_config.wayland_session",
                    category: "assets_config",
                    status: CheckStatus::Warn,
                    summary: format!(
                        "Wayland session entry is unreadable: {}",
                        candidate.display()
                    ),
                    detail: Some(err.to_string()),
                    remediation: Some(format!("Ensure {} has mode 0644", candidate.display())),
                },
            };
        }
    }

    DoctorCheck {
        id: "assets_config.wayland_session",
        category: "assets_config",
        status: CheckStatus::Warn,
        summary: "Wayland session entry wayland-sessions/kylver.desktop not found".to_owned(),
        detail: Some(format!(
            "Searched: {}",
            wayland_sessions_dirs
                .iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
        remediation: Some(
            "Install via a system package or `cargo run -p xtask -- install --destdir ...` for display manager login integration"
                .to_owned(),
        ),
    }
}

fn check_user_theme_toml(xdg_env: &XdgEnv) -> DoctorCheck {
    let Some(config_dir) = xdg_env.kylver_config_dir() else {
        return DoctorCheck {
            id: "assets_config.theme_toml",
            category: "assets_config",
            status: CheckStatus::Warn,
            summary: "Could not resolve user config directory for theme.toml".to_owned(),
            detail: None,
            remediation: Some("Ensure HOME or XDG_CONFIG_HOME is set".to_owned()),
        };
    };

    let theme_path = config_dir.join("theme.toml");
    if matches!(
        fs::symlink_metadata(&theme_path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound
    ) {
        return DoctorCheck {
            id: "assets_config.theme_toml",
            category: "assets_config",
            status: CheckStatus::Pass,
            summary: "No user theme.toml override (using built-in preset defaults)".to_owned(),
            detail: Some(format!("Expected override path: {}", theme_path.display())),
            remediation: None,
        };
    }

    match ThemeOverride::from_toml_file(&theme_path) {
        Ok(_) => DoctorCheck {
            id: "assets_config.theme_toml",
            category: "assets_config",
            status: CheckStatus::Pass,
            summary: format!("User theme.toml syntax is valid ({})", theme_path.display()),
            detail: None,
            remediation: None,
        },
        Err(err) => DoctorCheck {
            id: "assets_config.theme_toml",
            category: "assets_config",
            status: CheckStatus::Fail,
            summary: format!("Invalid user theme.toml at {}", theme_path.display()),
            detail: Some(err.to_string()),
            remediation: Some(format!(
                "Fix TOML syntax or color token values in {}",
                theme_path.display()
            )),
        },
    }
}

fn check_user_shell_toml(xdg_env: &XdgEnv) -> DoctorCheck {
    let Some(config_dir) = xdg_env.kylver_config_dir() else {
        return DoctorCheck {
            id: "assets_config.shell_toml",
            category: "assets_config",
            status: CheckStatus::Warn,
            summary: "Could not resolve user config directory for shell.toml".to_owned(),
            detail: None,
            remediation: Some("Ensure HOME or XDG_CONFIG_HOME is set".to_owned()),
        };
    };

    let shell_path = config_dir.join("shell.toml");
    if matches!(
        fs::symlink_metadata(&shell_path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound
    ) {
        let data_default = kylver_data_file_candidates(xdg_env, "shell.toml")
            .into_iter()
            .rev()
            .find(|p| p.is_file());
        let detail = match data_default {
            Some(path) => format!(
                "User override absent ({}); data default found at {}",
                shell_path.display(),
                path.display()
            ),
            None => format!("Expected override path: {}", shell_path.display()),
        };
        return DoctorCheck {
            id: "assets_config.shell_toml",
            category: "assets_config",
            status: CheckStatus::Pass,
            summary: "No user shell.toml override (using built-in defaults)".to_owned(),
            detail: Some(detail),
            remediation: None,
        };
    }

    match fs::read_to_string(&shell_path) {
        Ok(contents) => DoctorCheck {
            id: "assets_config.shell_toml",
            category: "assets_config",
            status: CheckStatus::Pass,
            summary: format!(
                "User shell.toml is readable ({}, {} bytes)",
                shell_path.display(),
                contents.len()
            ),
            detail: None,
            remediation: None,
        },
        Err(err) => DoctorCheck {
            id: "assets_config.shell_toml",
            category: "assets_config",
            status: CheckStatus::Fail,
            summary: format!("Cannot read user shell.toml at {}", shell_path.display()),
            detail: Some(err.to_string()),
            remediation: Some(format!(
                "Verify file permissions and UTF-8 encoding of {}",
                shell_path.display()
            )),
        },
    }
}

// ---------------------------------------------------------------------------
// Group 6: systemd_dbus
// ---------------------------------------------------------------------------

fn check_systemd_dbus(ctx: &DoctorContext) -> Vec<DoctorCheck> {
    vec![
        check_session_target(&ctx.systemd_user_dirs),
        check_compositor_service(&ctx.systemd_user_dirs),
        check_shell_service(&ctx.systemd_user_dirs),
        check_notifications_dbus(&ctx.dbus_service_dirs),
    ]
}

fn find_first_existing_file(dirs: &[PathBuf], file_name: &str) -> Option<PathBuf> {
    dirs.iter()
        .map(|dir| dir.join(file_name))
        .find(|path| path.is_file())
}

fn check_session_target(systemd_user_dirs: &[PathBuf]) -> DoctorCheck {
    let Some(path) = find_first_existing_file(systemd_user_dirs, "kylver-session.target") else {
        return DoctorCheck {
            id: "systemd_dbus.session_target",
            category: "systemd_dbus",
            status: CheckStatus::Warn,
            summary: "kylver-session.target is not installed".to_owned(),
            detail: Some(format!("Searched: {}", format_dir_list(systemd_user_dirs))),
            remediation: Some(
                "Install systemd user units via `mise run install-local` or system package"
                    .to_owned(),
            ),
        };
    };

    match fs::read_to_string(&path) {
        Ok(_) => DoctorCheck {
            id: "systemd_dbus.session_target",
            category: "systemd_dbus",
            status: CheckStatus::Pass,
            summary: format!("kylver-session.target installed at {}", path.display()),
            detail: None,
            remediation: None,
        },
        Err(err) => DoctorCheck {
            id: "systemd_dbus.session_target",
            category: "systemd_dbus",
            status: CheckStatus::Fail,
            summary: format!("Cannot read kylver-session.target at {}", path.display()),
            detail: Some(err.to_string()),
            remediation: Some(format!("Ensure {} is readable (mode 0644)", path.display())),
        },
    }
}

fn check_compositor_service(systemd_user_dirs: &[PathBuf]) -> DoctorCheck {
    let Some(path) = find_first_existing_file(systemd_user_dirs, "kylver.service") else {
        return DoctorCheck {
            id: "systemd_dbus.compositor_service",
            category: "systemd_dbus",
            status: CheckStatus::Warn,
            summary: "kylver.service is not installed".to_owned(),
            detail: Some(format!("Searched: {}", format_dir_list(systemd_user_dirs))),
            remediation: Some(
                "Install systemd user units via `mise run install-local` or system package"
                    .to_owned(),
            ),
        };
    };

    let contents = match fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(err) => {
            return DoctorCheck {
                id: "systemd_dbus.compositor_service",
                category: "systemd_dbus",
                status: CheckStatus::Fail,
                summary: format!("Cannot read kylver.service at {}", path.display()),
                detail: Some(err.to_string()),
                remediation: Some(format!("Ensure {} is readable (mode 0644)", path.display())),
            };
        }
    };

    let has_external_shell =
        active_unit_directives(&contents)
            .into_iter()
            .any(|(section, key, value)| {
                section == "Service"
                    && key == "ExecStart"
                    && value
                        .split_whitespace()
                        .any(|tok| tok.trim_matches(['"', '\'']) == "--external-shell")
            });

    if has_external_shell {
        DoctorCheck {
            id: "systemd_dbus.compositor_service",
            category: "systemd_dbus",
            status: CheckStatus::Pass,
            summary: format!(
                "kylver.service installed with --external-shell ({})",
                path.display()
            ),
            detail: None,
            remediation: None,
        }
    } else {
        DoctorCheck {
            id: "systemd_dbus.compositor_service",
            category: "systemd_dbus",
            status: CheckStatus::Warn,
            summary: format!(
                "kylver.service omits --external-shell (double-spawn risk: {})",
                path.display()
            ),
            detail: Some(
                "Without `--external-shell` in ExecStart=, kylver spawns kylver-shell internally while systemd also starts kylver-shell.service"
                    .to_owned(),
            ),
            remediation: Some(
                "Add `--external-shell` to ExecStart= in kylver.service or reinstall via `mise run install-local`"
                    .to_owned(),
            ),
        }
    }
}

fn check_shell_service(systemd_user_dirs: &[PathBuf]) -> DoctorCheck {
    let Some(path) = find_first_existing_file(systemd_user_dirs, "kylver-shell.service") else {
        return DoctorCheck {
            id: "systemd_dbus.shell_service",
            category: "systemd_dbus",
            status: CheckStatus::Warn,
            summary: "kylver-shell.service is not installed".to_owned(),
            detail: Some(format!("Searched: {}", format_dir_list(systemd_user_dirs))),
            remediation: Some(
                "Install systemd user units via `mise run install-local` or system package"
                    .to_owned(),
            ),
        };
    };

    let contents = match fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(err) => {
            return DoctorCheck {
                id: "systemd_dbus.shell_service",
                category: "systemd_dbus",
                status: CheckStatus::Fail,
                summary: format!("Cannot read kylver-shell.service at {}", path.display()),
                detail: Some(err.to_string()),
                remediation: Some(format!("Ensure {} is readable (mode 0644)", path.display())),
            };
        }
    };

    let mut has_malloc_arena = false;
    let mut has_conflicts = false;

    for (section, key, value) in active_unit_directives(&contents) {
        if section == "Service"
            && key == "Environment"
            && value
                .split_whitespace()
                .any(|tok| tok.trim_matches(['"', '\'']) == "MALLOC_ARENA_MAX=2")
        {
            has_malloc_arena = true;
        }
        if section == "Unit" && key == "Conflicts" && !value.trim().is_empty() {
            has_conflicts = true;
        }
    }

    let mut missing = Vec::new();
    if !has_malloc_arena {
        missing.push("Environment=MALLOC_ARENA_MAX=2");
    }
    if !has_conflicts {
        missing.push("notification Conflicts=");
    }

    if missing.is_empty() {
        DoctorCheck {
            id: "systemd_dbus.shell_service",
            category: "systemd_dbus",
            status: CheckStatus::Pass,
            summary: format!(
                "kylver-shell.service installed with MALLOC_ARENA_MAX=2 and Conflicts= ({})",
                path.display()
            ),
            detail: None,
            remediation: None,
        }
    } else {
        DoctorCheck {
            id: "systemd_dbus.shell_service",
            category: "systemd_dbus",
            status: CheckStatus::Warn,
            summary: format!(
                "kylver-shell.service is missing {} ({})",
                missing.join(" and "),
                path.display()
            ),
            detail: Some(
                "Recommended directives prevent glibc arena RSS growth and avoid conflicts with external notification daemons (mako, dunst, swaync)"
                    .to_owned(),
            ),
            remediation: Some(
                "Add `Environment=MALLOC_ARENA_MAX=2` in [Service] and `Conflicts=mako.service dunst.service swaync.service` in [Unit], or reinstall via `mise run install-local`"
                    .to_owned(),
            ),
        }
    }
}

fn check_notifications_dbus(dbus_service_dirs: &[PathBuf]) -> DoctorCheck {
    let Some(path) =
        find_first_existing_file(dbus_service_dirs, "org.kylver.Notifications.service")
    else {
        return DoctorCheck {
            id: "systemd_dbus.notifications_dbus",
            category: "systemd_dbus",
            status: CheckStatus::Warn,
            summary: "org.kylver.Notifications.service is not installed".to_owned(),
            detail: Some(format!("Searched: {}", format_dir_list(dbus_service_dirs))),
            remediation: Some(
                "Install D-Bus activation files via `mise run install-local` or system package"
                    .to_owned(),
            ),
        };
    };

    let contents = match fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(err) => {
            return DoctorCheck {
                id: "systemd_dbus.notifications_dbus",
                category: "systemd_dbus",
                status: CheckStatus::Fail,
                summary: format!(
                    "Cannot read org.kylver.Notifications.service at {}",
                    path.display()
                ),
                detail: Some(err.to_string()),
                remediation: Some(format!("Ensure {} is readable (mode 0644)", path.display())),
            };
        }
    };

    let claims_notifications_bus =
        active_unit_directives(&contents)
            .into_iter()
            .any(|(section, key, value)| {
                section == "D-BUS Service"
                    && key == "Name"
                    && value.trim() == "org.freedesktop.Notifications"
            });

    if claims_notifications_bus {
        DoctorCheck {
            id: "systemd_dbus.notifications_dbus",
            category: "systemd_dbus",
            status: CheckStatus::Pass,
            summary: format!(
                "org.kylver.Notifications.service installed at {}",
                path.display()
            ),
            detail: None,
            remediation: None,
        }
    } else {
        DoctorCheck {
            id: "systemd_dbus.notifications_dbus",
            category: "systemd_dbus",
            status: CheckStatus::Warn,
            summary: format!(
                "org.kylver.Notifications.service does not declare Name=org.freedesktop.Notifications ({})",
                path.display()
            ),
            detail: None,
            remediation: Some(
                "Reinstall D-Bus activation files via `mise run install-local`".to_owned(),
            ),
        }
    }
}

/// Iterates active (non-empty, non-comment) `(section, key, value)` directives in a systemd or
/// D-Bus INI unit file.
fn active_unit_directives(contents: &str) -> Vec<(&str, &str, &str)> {
    let mut section = "";
    let mut out = Vec::new();
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(inner) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = inner.trim();
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            out.push((section, key.trim(), value.trim()));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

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

fn format_dir_list(dirs: &[PathBuf]) -> String {
    if dirs.is_empty() {
        "<none>".to_owned()
    } else {
        dirs.iter()
            .map(|d| d.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use kylver_protocol::ipc::{
        OutputSummary, PanelSummary, WorkspaceSnapshot, bind_listener, read_request, write_response,
    };
    use tempfile::TempDir;

    use super::*;

    fn create_executable(dir: &Path, name: &str) {
        let path = dir.join(name);
        fs::write(&path, "#!/bin/sh\nexit 0\n").expect("write mock binary");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
            .expect("chmod +x mock binary");
    }

    fn healthy_snapshot() -> CompositorSnapshot {
        CompositorSnapshot {
            wayland_display: "wayland-1".to_owned(),
            xwayland_display: Some(":0".to_owned()),
            active_workspace: 1,
            active_layout: "master".to_owned(),
            available_layouts: vec!["master".to_owned(), "dwindle".to_owned()],
            focused_window_id: None,
            shell_connected: true,
            theme_name: "kylver-dark".to_owned(),
            roundness_percent: 100,
            workspaces: vec![WorkspaceSnapshot {
                id: 1,
                name: "1".to_owned(),
                layout_id: "master".to_owned(),
                window_count: 0,
                active: true,
                urgent: false,
            }],
            windows: Vec::new(),
            outputs: vec![OutputSummary {
                name: "DP-1".to_owned(),
                width: 2560,
                height: 1440,
                refresh_mhz: 144_000,
                scale_120: 120,
                focused: true,
                ..OutputSummary::default()
            }],
            panels: vec![PanelSummary {
                panel_id: "bar:DP-1".to_owned(),
                role: "bar".to_owned(),
                layer: "bar".to_owned(),
                output_name: Some("DP-1".to_owned()),
                visible: true,
                width: 2560,
                height: 30,
            }],
            shell_ownership_mode: Some("external-systemd".to_owned()),
            shell_supervisor_state: Some("external".to_owned()),
            shell_restart_count: Some(0),
            ..CompositorSnapshot::default()
        }
    }

    fn spawn_status_server(sock_path: &Path, response: ControlResponse) -> thread::JoinHandle<()> {
        let listener = bind_listener(sock_path).expect("bind mock doctor socket");
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept doctor probe");
            let req = read_request(&stream).expect("read status request");
            assert_eq!(req, ControlRequest::Status);
            write_response(&mut stream, &response).expect("write status response");
        })
    }

    /// Populates a complete, healthy `TempDir`-isolated [`DoctorContext`] with every binary,
    /// directory, Vulkan ICD, seat provider, bundled asset, config file, systemd unit, and D-Bus
    /// activation file present and valid.
    fn build_healthy_fixture() -> (TempDir, DoctorContext) {
        let root = TempDir::new().expect("create doctor tempdir");
        let base = root.path();

        let bin_dir = base.join("bin");
        fs::create_dir_all(&bin_dir).expect("mkdir bin");
        for &bin in REQUIRED_BINARIES.iter().chain(OPTIONAL_BINARIES.iter()) {
            create_executable(&bin_dir, bin);
        }

        let runtime_dir = base.join("run-user-1000");
        fs::create_dir_all(&runtime_dir).expect("mkdir runtime_dir");
        fs::set_permissions(&runtime_dir, fs::Permissions::from_mode(0o700))
            .expect("chmod 0700 runtime_dir");

        let socket_path = runtime_dir.join("kylver-wayland-1.sock");

        let dri_dir = base.join("dev-dri");
        fs::create_dir_all(&dri_dir).expect("mkdir dri_dir");
        fs::write(dri_dir.join("card0"), b"").expect("create card0");
        fs::write(dri_dir.join("renderD128"), b"").expect("create renderD128");

        let icd_dir = base.join("vulkan-icd");
        fs::create_dir_all(&icd_dir).expect("mkdir icd_dir");
        fs::write(
            icd_dir.join("radeon_icd.x86_64.json"),
            r#"{"file_format_version":"1.0.0","ICD":{"library_path":"/usr/lib/libvulkan_radeon.so"}}"#,
        )
        .expect("write mock vulkan icd");

        let seats_dir = base.join("run-systemd-seats");
        fs::create_dir_all(&seats_dir).expect("mkdir seats_dir");
        let seatd_sock = base.join("run-seatd.sock");

        let data_share = base.join("share");
        let kylver_share = data_share.join("kylver");
        fs::create_dir_all(kylver_share.join("extensions/kylver.clock")).expect("mkdir extensions");
        fs::create_dir_all(kylver_share.join("layouts/master")).expect("mkdir layouts/master");
        fs::create_dir_all(kylver_share.join("decorations/default"))
            .expect("mkdir decorations/default");
        fs::create_dir_all(kylver_share.join("workflows/keybinds"))
            .expect("mkdir workflows/keybinds");
        fs::create_dir_all(kylver_share.join("types")).expect("mkdir types");
        fs::write(
            kylver_share.join("types/kylver-shell.d.luau"),
            "-- type defs\n",
        )
        .expect("write types");

        let wayland_sessions = data_share.join("wayland-sessions");
        fs::create_dir_all(&wayland_sessions).expect("mkdir wayland-sessions");
        fs::write(
            wayland_sessions.join("kylver.desktop"),
            "[Desktop Entry]\nName=Kylver\nExec=kylver --session\nType=Application\n",
        )
        .expect("write kylver.desktop");

        let config_home = base.join("config");
        let kylver_config = config_home.join("kylver");
        fs::create_dir_all(&kylver_config).expect("mkdir kylver_config");
        fs::write(
            kylver_config.join("theme.toml"),
            "preset = \"tokyo-night\"\nroundness = 1.0\n",
        )
        .expect("write valid theme.toml");
        fs::write(kylver_config.join("shell.toml"), "[bar]\nheight = 30\n")
            .expect("write readable shell.toml");

        let systemd_user_dir = config_home.join("systemd/user");
        fs::create_dir_all(&systemd_user_dir).expect("mkdir systemd/user");
        fs::write(
            systemd_user_dir.join("kylver-session.target"),
            "[Unit]\nDescription=Kylver Wayland Desktop Session\n",
        )
        .expect("write kylver-session.target");
        fs::write(
            systemd_user_dir.join("kylver.service"),
            "[Unit]\nDescription=Kylver\n\n[Service]\nType=notify\nExecStart=/usr/bin/kylver --external-shell\n",
        )
        .expect("write kylver.service");
        fs::write(
            systemd_user_dir.join("kylver-shell.service"),
            "[Unit]\nDescription=Kylver Shell\nConflicts=mako.service dunst.service swaync.service\n\n[Service]\nType=notify\nExecStart=/usr/bin/kylver-shell\nEnvironment=MALLOC_ARENA_MAX=2\n",
        )
        .expect("write kylver-shell.service");

        let data_home = base.join("local-share");
        let dbus_dir = data_home.join("dbus-1/services");
        fs::create_dir_all(&dbus_dir).expect("mkdir dbus-1/services");
        fs::write(
            dbus_dir.join("org.kylver.Notifications.service"),
            "[D-BUS Service]\nName=org.freedesktop.Notifications\nExec=/usr/bin/kylver-shell\n",
        )
        .expect("write notifications dbus service");

        let xdg_env = XdgEnv {
            home: Some(base.to_path_buf()),
            xdg_config_home: Some(config_home),
            xdg_data_home: Some(data_home),
            xdg_data_dirs: Some(data_share.to_string_lossy().into_owned()),
            ..XdgEnv::default()
        };

        let ctx = DoctorContext {
            path_dirs: vec![bin_dir],
            xdg_runtime_dir: Some(runtime_dir),
            wayland_display: Some("wayland-1".to_owned()),
            display: Some(":0".to_owned()),
            kylver_socket_env: Some(socket_path.clone()),
            socket_path,
            xdg_current_desktop: Some("kylver".to_owned()),
            xdg_session_type: Some("wayland".to_owned()),
            dbus_session_bus_address: Some("unix:path=/run/user/1000/bus".to_owned()),
            dri_dir,
            vulkan_icd_dirs: vec![icd_dir],
            vk_icd_filenames: None,
            systemd_seats_dir: seats_dir,
            seatd_socket_path: seatd_sock,
            libseat_backend: None,
            xdg_env,
            wayland_sessions_dirs: vec![wayland_sessions],
            systemd_user_dirs: vec![systemd_user_dir],
            dbus_service_dirs: vec![dbus_dir],
            include_dev_tree: false,
        };

        (root, ctx)
    }

    fn find_check<'a>(report: &'a DoctorReport, id: &str) -> &'a DoctorCheck {
        report
            .checks
            .iter()
            .find(|check| check.id == id)
            .unwrap_or_else(|| panic!("expected check `{id}` in report"))
    }

    #[test]
    fn healthy_live_session_passes_all_six_groups_and_serializes_json_schema() {
        let (_root, ctx) = build_healthy_fixture();
        let reply = ControlResponse::ok_data(
            "status",
            serde_json::to_value(healthy_snapshot()).expect("serialize snapshot"),
        );
        let server = spawn_status_server(&ctx.socket_path, reply);

        let report = run_doctor(&ctx);
        server.join().expect("mock status server joined");

        assert_eq!(report.overall, CheckStatus::Pass, "{:#?}", report.checks);
        assert_eq!(report.exit_code(false), ExitCode::SUCCESS);
        assert_eq!(report.exit_code(true), ExitCode::SUCCESS);

        // Verify all 6 categories are represented.
        for category in [
            "binaries",
            "runtime_env",
            "compositor_ipc",
            "hardware_seat",
            "assets_config",
            "systemd_dbus",
        ] {
            assert!(
                report.checks.iter().any(|c| c.category == category),
                "missing category `{category}`"
            );
        }

        // Verify JSON schema conforms to the specification.
        let json_text = report.to_json_pretty().expect("serialize report json");
        let parsed: Value = serde_json::from_str(&json_text).expect("valid JSON");
        assert_eq!(parsed["overall"], "pass");
        let checks = parsed["checks"].as_array().expect("checks array");
        assert_eq!(checks.len(), report.checks.len());
        for item in checks {
            assert!(item["id"].is_string());
            assert!(item["category"].is_string());
            assert_eq!(item["status"], "pass");
            assert!(item["summary"].is_string());
            // remediation is None for Pass checks and must be omitted.
            assert!(item.get("remediation").is_none());
        }
    }

    #[test]
    fn offline_compositor_warns_gracefully_and_strict_mode_controls_exit_code() {
        let (_root, mut ctx) = build_healthy_fixture();
        // Do not bind socket -> compositor is offline.
        ctx.xdg_current_desktop = Some("GNOME".to_owned());

        let report = run_doctor(&ctx);
        assert_eq!(report.overall, CheckStatus::Warn);
        assert_eq!(report.exit_code(false), ExitCode::SUCCESS);
        assert_eq!(report.exit_code(true), ExitCode::FAILURE);

        let ipc_check = find_check(&report, "compositor_ipc.status");
        assert_eq!(ipc_check.status, CheckStatus::Warn);
        assert!(ipc_check.summary.contains("offline"));

        // Offline session must NOT spuriously warn on XDG_CURRENT_DESKTOP.
        let env_check = find_check(&report, "runtime_env.session");
        assert_eq!(env_check.status, CheckStatus::Pass);
    }

    #[test]
    fn insecure_xdg_runtime_dir_mode_0755_fails() {
        let (_root, ctx) = build_healthy_fixture();
        let runtime_dir = ctx
            .xdg_runtime_dir
            .as_deref()
            .expect("fixture has runtime dir");
        fs::set_permissions(runtime_dir, fs::Permissions::from_mode(0o755))
            .expect("chmod 0755 runtime dir");

        let report = run_doctor(&ctx);
        assert_eq!(report.overall, CheckStatus::Fail);
        assert_eq!(report.exit_code(false), ExitCode::FAILURE);
        assert_eq!(report.exit_code(true), ExitCode::FAILURE);

        let rt_check = find_check(&report, "runtime_env.xdg_runtime_dir");
        assert_eq!(rt_check.status, CheckStatus::Fail);
        assert!(rt_check.summary.contains("0755"));
        assert!(
            rt_check
                .remediation
                .as_deref()
                .is_some_and(|r| r.contains("chmod 0700"))
        );
    }

    #[test]
    fn systemd_units_warn_on_missing_external_shell_malloc_arena_and_conflicts() {
        let (_root, ctx) = build_healthy_fixture();
        let systemd_dir = &ctx.systemd_user_dirs[0];

        // Overwrite kylver.service without `--external-shell` (only present in a comment!).
        fs::write(
            systemd_dir.join("kylver.service"),
            "[Unit]\nDescription=Kylver\n\n[Service]\n# ExecStart=/usr/bin/kylver --external-shell\nExecStart=/usr/bin/kylver\n",
        )
        .expect("write misconfigured kylver.service");

        // Overwrite kylver-shell.service missing both MALLOC_ARENA_MAX=2 and Conflicts=.
        fs::write(
            systemd_dir.join("kylver-shell.service"),
            "[Unit]\nDescription=Kylver Shell\n# Conflicts=mako.service\n\n[Service]\nExecStart=/usr/bin/kylver-shell\n# Environment=MALLOC_ARENA_MAX=2\n",
        )
        .expect("write misconfigured kylver-shell.service");

        let report = run_doctor(&ctx);

        let comp_check = find_check(&report, "systemd_dbus.compositor_service");
        assert_eq!(comp_check.status, CheckStatus::Warn);
        assert!(comp_check.summary.contains("--external-shell"));

        let shell_check = find_check(&report, "systemd_dbus.shell_service");
        assert_eq!(shell_check.status, CheckStatus::Warn);
        assert!(shell_check.summary.contains("MALLOC_ARENA_MAX=2"));
        assert!(shell_check.summary.contains("Conflicts="));
    }

    #[test]
    fn live_session_flags_circuit_open_disconnected_shell_and_wrong_desktop() {
        let (_root, mut ctx) = build_healthy_fixture();
        ctx.xdg_current_desktop = Some("sway".to_owned());

        let mut snap = healthy_snapshot();
        snap.shell_connected = false;
        snap.shell_supervisor_state = Some("circuit-open".to_owned());
        snap.shell_ownership_mode = Some("compositor-owned".to_owned());
        snap.shell_restart_count = Some(5);

        let reply = ControlResponse::ok_data(
            "status",
            serde_json::to_value(snap).expect("serialize circuit-open snapshot"),
        );
        let server = spawn_status_server(&ctx.socket_path, reply);

        let report = run_doctor(&ctx);
        server.join().expect("mock status server joined");

        assert_eq!(report.overall, CheckStatus::Fail);
        let shell_check = find_check(&report, "compositor_ipc.shell");
        assert_eq!(shell_check.status, CheckStatus::Fail);
        assert!(shell_check.summary.contains("circuit breaker"));
        assert!(
            shell_check
                .remediation
                .as_deref()
                .is_some_and(|r| r.contains("kylverctl shell restart"))
        );

        let env_check = find_check(&report, "runtime_env.session");
        assert_eq!(env_check.status, CheckStatus::Warn);
        assert!(env_check.summary.contains("XDG_CURRENT_DESKTOP"));
    }

    #[test]
    fn missing_binaries_invalid_theme_toml_and_missing_hardware_are_reported() {
        let (_root, mut ctx) = build_healthy_fixture();

        // Remove required `kylver-shell` and optional `ffmpeg`.
        fs::remove_file(ctx.path_dirs[0].join("kylver-shell")).expect("remove kylver-shell");
        fs::remove_file(ctx.path_dirs[0].join("ffmpeg")).expect("remove ffmpeg");

        // Break user theme.toml syntax.
        let theme_path = ctx
            .xdg_env
            .kylver_config_dir()
            .expect("config dir")
            .join("theme.toml");
        fs::write(&theme_path, "not valid = [toml\n").expect("write broken theme.toml");

        // Point DRM, Vulkan, and seat provider to empty/missing directories.
        let empty = ctx.path_dirs[0].parent().expect("parent").join("empty-hw");
        fs::create_dir_all(&empty).expect("mkdir empty-hw");
        ctx.dri_dir = empty.clone();
        ctx.vulkan_icd_dirs = vec![empty.clone()];
        ctx.systemd_seats_dir = empty.join("no-seats");
        ctx.seatd_socket_path = empty.join("no-seatd.sock");

        let report = run_doctor(&ctx);
        assert_eq!(report.overall, CheckStatus::Fail);

        let req_bins = find_check(&report, "binaries.required");
        assert_eq!(req_bins.status, CheckStatus::Fail);
        assert!(req_bins.summary.contains("kylver-shell"));

        let opt_bins = find_check(&report, "binaries.optional");
        assert_eq!(opt_bins.status, CheckStatus::Warn);
        assert!(opt_bins.summary.contains("ffmpeg"));

        let theme_check = find_check(&report, "assets_config.theme_toml");
        assert_eq!(theme_check.status, CheckStatus::Fail);

        let drm_check = find_check(&report, "hardware_seat.drm");
        assert_eq!(drm_check.status, CheckStatus::Warn);

        let vk_check = find_check(&report, "hardware_seat.vulkan_icd");
        assert_eq!(vk_check.status, CheckStatus::Warn);

        let seat_check = find_check(&report, "hardware_seat.seat_provider");
        assert_eq!(seat_check.status, CheckStatus::Warn);
    }

    #[test]
    fn seatd_and_vk_icd_filenames_override_are_supported() {
        let (_root, mut ctx) = build_healthy_fixture();
        let base = ctx.path_dirs[0].parent().expect("parent");

        // Switch from systemd-logind to seatd.
        ctx.systemd_seats_dir = base.join("no-logind");
        fs::write(&ctx.seatd_socket_path, b"").expect("create mock seatd socket file");
        ctx.libseat_backend = Some("seatd".to_owned());

        // Move Vulkan ICD into explicit VK_ICD_FILENAMES and clear directory list.
        let icd_path = ctx.vulkan_icd_dirs[0].join("radeon_icd.x86_64.json");
        ctx.vk_icd_filenames = Some(icd_path.to_string_lossy().into_owned());
        ctx.vulkan_icd_dirs.clear();

        let report = run_doctor(&ctx);
        assert_eq!(
            find_check(&report, "hardware_seat.seat_provider").status,
            CheckStatus::Pass
        );
        assert_eq!(
            find_check(&report, "hardware_seat.vulkan_icd").status,
            CheckStatus::Pass
        );
    }

    #[test]
    fn dangling_symlink_or_dir_at_seatd_socket_does_not_pass() {
        use std::os::unix::fs::symlink;

        let (_root, mut ctx) = build_healthy_fixture();
        let base = ctx.path_dirs[0].parent().expect("parent");
        ctx.systemd_seats_dir = base.join("no-logind");

        // Dangling symlink at seatd_socket_path must warn (not falsely pass).
        symlink(
            base.join("nonexistent-seatd-target"),
            &ctx.seatd_socket_path,
        )
        .expect("create dangling seatd symlink");
        let report_dangling = run_doctor(&ctx);
        let seat_dangling = find_check(&report_dangling, "hardware_seat.seat_provider");
        assert_eq!(seat_dangling.status, CheckStatus::Warn);

        // A directory at seatd_socket_path must also not pass as a seatd socket.
        fs::remove_file(&ctx.seatd_socket_path).expect("remove dangling symlink");
        fs::create_dir_all(&ctx.seatd_socket_path).expect("create dir at seatd path");
        let report_dir = run_doctor(&ctx);
        let seat_dir = find_check(&report_dir, "hardware_seat.seat_provider");
        assert_eq!(seat_dir.status, CheckStatus::Warn);
    }

    #[test]
    fn theme_and_shell_toml_fail_on_dangling_symlinks_and_pass_on_valid_symlinks() {
        use std::os::unix::fs::symlink;

        let (_root, ctx) = build_healthy_fixture();
        let base = ctx.path_dirs[0].parent().expect("parent");
        let config_dir = ctx.xdg_env.kylver_config_dir().expect("config dir");
        let theme_path = config_dir.join("theme.toml");
        let shell_path = config_dir.join("shell.toml");

        // Replace both config files with dangling symlinks -> both must report Fail.
        fs::remove_file(&theme_path).expect("remove theme.toml");
        fs::remove_file(&shell_path).expect("remove shell.toml");
        symlink(base.join("missing-theme.toml"), &theme_path)
            .expect("create dangling theme.toml symlink");
        symlink(base.join("missing-shell.toml"), &shell_path)
            .expect("create dangling shell.toml symlink");

        let report_broken = run_doctor(&ctx);
        let theme_broken = find_check(&report_broken, "assets_config.theme_toml");
        assert_eq!(theme_broken.status, CheckStatus::Fail);
        assert!(theme_broken.detail.is_some());

        let shell_broken = find_check(&report_broken, "assets_config.shell_toml");
        assert_eq!(shell_broken.status, CheckStatus::Fail);
        assert!(shell_broken.detail.is_some());

        // Point both symlinks at valid target files -> both must Pass.
        let real_theme = base.join("dotfiles-theme.toml");
        let real_shell = base.join("dotfiles-shell.toml");
        fs::write(&real_theme, "preset = \"nord\"\nroundness = 1.0\n")
            .expect("write target theme.toml");
        fs::write(&real_shell, "[bar]\nheight = 32\n").expect("write target shell.toml");
        fs::remove_file(&theme_path).expect("remove broken theme symlink");
        fs::remove_file(&shell_path).expect("remove broken shell symlink");
        symlink(&real_theme, &theme_path).expect("create valid theme.toml symlink");
        symlink(&real_shell, &shell_path).expect("create valid shell.toml symlink");

        let report_valid = run_doctor(&ctx);
        assert_eq!(
            find_check(&report_valid, "assets_config.theme_toml").status,
            CheckStatus::Pass
        );
        assert_eq!(
            find_check(&report_valid, "assets_config.shell_toml").status,
            CheckStatus::Pass
        );
    }
}
