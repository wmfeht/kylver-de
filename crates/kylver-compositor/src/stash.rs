//! Hybrid Window Stash suspension engine (`WaylandSuspended` + `systemd --user`
//! `FreezeUnit`/`ThawUnit`).
//!
//! Stashed Wayland windows receive `xdg_toplevel::State::Suspended` (unless exempt) and, after a
//! configurable grace period (`stash.freeze_grace_ms`, default `250 ms`), isolated native Wayland
//! per-app scopes (`app-*.scope` / `app-*.service`) are atomically frozen via `systemd --user`'s
//! `org.freedesktop.systemd1.Manager.{FreezeUnit,ThawUnit}` D-Bus API using race-free `pidfd`
//! identity resolution.
//!
//! Design invariants:
//! - **Zero `unsafe` code.**
//! - **Zero raw `SIGSTOP` fallback** (non-scoped apps, XWayland windows, terminals, multi-window
//!   scopes, D-Bus service owners, and clipboard owners stay cleanly unfrozen).
//! - **Guaranteed thaw on exit/unwind:** [`StashSuspendManager`] implements [`Drop`] to
//!   synchronously thaw every tracked frozen unit even on panic or compositor exit.

use std::{
    collections::{HashMap, HashSet},
    fs,
    future::Future,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    path::{Path, PathBuf},
    pin::Pin,
    sync::Mutex,
    time::{Duration, Instant},
};

use kylver_core::{
    DEFAULT_MAX_GHOST_CARDS, DEFAULT_OVERVIEW_CELL_SIZE, DEFAULT_WORKSPACE_COUNT,
    MAX_GHOST_CARDS_HARD_CAP, MAX_OVERVIEW_CELL_SIZE, MIN_OVERVIEW_CELL_SIZE, StashSuspendState,
    WindowId, clamp_workspace_count,
};
use kylver_protocol::ipc::ActivitySnapshot;
use rustix::process::{Pid, PidfdFlags, pidfd_open};
use serde::{Deserialize, Serialize};
use smithay::reexports::{
    rustix::event::{PollFd, PollFlags, Timespec, poll as rustix_poll},
    wayland_server::backend::ClientId,
};
use tracing::{debug, info, warn};
use zbus::{
    Connection, Proxy,
    proxy::CacheProperties,
    zvariant::{Fd as ZbusFd, OwnedObjectPath},
};

/// Default grace period (ms) between advertising `xdg_toplevel::State::Suspended` and invoking
/// `systemd --user` `FreezeUnit`.
pub const DEFAULT_FREEZE_GRACE_MS: u64 = 250;

/// Re-poll backoff (ms) when `FreezeUnit` is deferred due to an unsignaled `linux-drm-syncobj-v1`
/// explicit-sync acquire point or transient active child workload, preventing a 100% CPU spin loop.
pub const FREEZE_DEFER_POLL_MS: u64 = 50;

/// Default `[stash].never_freeze` terminal emulator `app_id` allowlist.
pub const DEFAULT_NEVER_FREEZE_APPS: &[&str] = &[
    "foot",
    "footclient",
    "alacritty",
    "kitty",
    "com.mitchellh.ghostty",
    "org.wezfurlong.wezterm",
    "org.kde.konsole",
    "org.gnome.Terminal",
    "xterm",
    "rio",
    "st",
];

/// System-wide layered `shell.toml` path searched first for `[stash]` defaults.
const SYSTEM_SHELL_CONFIG_PATH: &str = "/usr/share/kylver/shell.toml";
/// Per-user `shell.toml` relative path under `$XDG_CONFIG_HOME` / `~/.config`.
const USER_SHELL_CONFIG_REL: &str = "kylver/shell.toml";
/// Optional fallback compositor TOML path under `$XDG_CONFIG_HOME` / `~/.config`.
const FALLBACK_COMPOSITOR_CONFIG_REL: &str = "kylver/kylver.toml";

/// D-Bus destination for `systemd --user`.
const SYSTEMD_BUS_NAME: &str = "org.freedesktop.systemd1";
/// D-Bus object path for `org.freedesktop.systemd1.Manager`.
const SYSTEMD_OBJECT_PATH: &str = "/org/freedesktop/systemd1";
/// D-Bus interface for `org.freedesktop.systemd1.Manager`.
const SYSTEMD_MANAGER_INTERFACE: &str = "org.freedesktop.systemd1.Manager";
/// Bounded RPC timeout for `systemd --user` D-Bus calls so the compositor loop never stalls.
const SYSTEMD_RPC_TIMEOUT: Duration = Duration::from_millis(1500);
/// Negative-cache backoff duration after session D-Bus connection failure so missing D-Bus
/// environments never stall the compositor loop repeatedly.
const SYSTEMD_UNAVAILABLE_BACKOFF: Duration = Duration::from_secs(30);
/// Number of consecutive `WouldBlock` (`EAGAIN`) Wayland per-client flush ticks before proactively
/// thawing frozen clients so they can drain their outbound socket buffers.
pub const BACKPRESSURE_THAW_THRESHOLD: u32 = 3;

/// Configuration under `[stash]` controlling hybrid Window Stash suspension behavior.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StashConfig {
    /// Enable atomic OS-level freezing via `systemd --user` `FreezeUnit`/`ThawUnit` for isolated
    /// native Wayland `app-*.scope` / `app-*.service` units (zero raw `SIGSTOP` fallback).
    pub enable_freeze: bool,
    /// Grace delay in milliseconds between sending `xdg_toplevel::State::Suspended` and calling
    /// `FreezeUnit`.
    pub freeze_grace_ms: u64,
    /// `app_id` patterns (exact or `*` glob, case-insensitive) that are exempt from both
    /// `Suspended` and `FreezeUnit` (`StashedExempt`).
    pub never_suspend: Vec<String>,
    /// `app_id` patterns (exact or `*` glob, case-insensitive) that still receive
    /// `WaylandSuspended` but are never OS-frozen via `FreezeUnit`.
    pub never_freeze: Vec<String>,
}

impl Default for StashConfig {
    fn default() -> Self {
        Self {
            enable_freeze: true,
            freeze_grace_ms: DEFAULT_FREEZE_GRACE_MS,
            never_suspend: Vec::new(),
            never_freeze: DEFAULT_NEVER_FREEZE_APPS
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct StashConfigEnvelope {
    stash: Option<PartialStashConfig>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PartialStashConfig {
    enable_freeze: Option<bool>,
    freeze_grace_ms: Option<u64>,
    never_suspend: Option<Vec<String>>,
    never_freeze: Option<Vec<String>>,
}

impl PartialStashConfig {
    fn apply_onto(self, cfg: &mut StashConfig) {
        if let Some(v) = self.enable_freeze {
            cfg.enable_freeze = v;
        }
        if let Some(v) = self.freeze_grace_ms {
            cfg.freeze_grace_ms = v;
        }
        if let Some(v) = self.never_suspend {
            cfg.never_suspend = v;
        }
        if let Some(v) = self.never_freeze {
            cfg.never_freeze = v;
        }
    }
}

impl StashConfig {
    /// Parses a `[stash]` TOML table from a full TOML configuration document.
    ///
    /// Missing keys fall back to [`StashConfig::default`].
    ///
    /// # Errors
    /// Returns [`toml::de::Error`] if `raw` is not valid TOML or has mistyped `[stash]` fields.
    pub fn from_toml_str(raw: &str) -> Result<Self, toml::de::Error> {
        let env: StashConfigEnvelope = toml::from_str(raw)?;
        let mut cfg = Self::default();
        if let Some(partial) = env.stash {
            partial.apply_onto(&mut cfg);
        }
        Ok(cfg)
    }

    /// Loads `[stash]` configuration from `path`, falling back to [`StashConfig::default`] when
    /// the file does not exist or cannot be parsed.
    #[must_use]
    pub fn load_from_path(path: &Path) -> Self {
        Self::load_layered(&[path.to_path_buf()])
    }

    /// Loads `[stash]` configuration by merging each existing TOML layer in ascending precedence
    /// order (later layers override individual fields from earlier layers).
    #[must_use]
    pub fn load_layered(paths: &[PathBuf]) -> Self {
        let mut cfg = Self::default();
        for path in paths {
            let Ok(raw) = fs::read_to_string(path) else {
                continue;
            };
            match toml::from_str::<StashConfigEnvelope>(&raw) {
                Ok(env) => {
                    if let Some(partial) = env.stash {
                        partial.apply_onto(&mut cfg);
                    }
                }
                Err(err) => {
                    warn!(
                        path = %path.display(),
                        error = %err,
                        "failed to parse [stash] config layer; skipping"
                    );
                }
            }
        }
        cfg
    }

    /// Loads layered `[stash]` configuration from `/usr/share/kylver/shell.toml`,
    /// `$XDG_CONFIG_HOME/kylver/shell.toml` (falling back to `~/.config/kylver/shell.toml`), and
    /// optional fallback `kylver.toml`.
    #[must_use]
    pub fn load_default() -> Self {
        let mut layers = vec![PathBuf::from(SYSTEM_SHELL_CONFIG_PATH)];
        if let Some(cfg_dir) = user_config_root() {
            layers.push(cfg_dir.join(USER_SHELL_CONFIG_REL));
            layers.push(cfg_dir.join(FALLBACK_COMPOSITOR_CONFIG_REL));
        }
        Self::load_layered(&layers)
    }

    /// Returns the grace delay as a [`Duration`].
    #[must_use]
    pub const fn freeze_grace_duration(&self) -> Duration {
        Duration::from_millis(self.freeze_grace_ms)
    }

    /// Returns `true` if `app_id` matches any pattern in [`Self::never_suspend`].
    #[must_use]
    pub fn is_never_suspend(&self, app_id: &str) -> bool {
        self.never_suspend
            .iter()
            .any(|pat| matches_app_id_pattern(pat, app_id))
    }

    /// Returns `true` if `app_id` matches any pattern in [`Self::never_freeze`].
    #[must_use]
    pub fn is_never_freeze(&self, app_id: &str) -> bool {
        self.never_freeze
            .iter()
            .any(|pat| matches_app_id_pattern(pat, app_id))
    }
}

/// Configuration under `[overview]` controlling uniform square preview cell sizing and ghost
/// launcher card limits in global `Mod+O` overview.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverviewConfig {
    /// Target logical side length (px) of each uniform square preview cell (`160.0..=400.0`).
    pub cell_size: f32,
    /// Maximum number of ghost launcher cards prepended when no window matches well (`0..=8`).
    pub max_ghost_cards: usize,
}

impl Default for OverviewConfig {
    fn default() -> Self {
        Self {
            cell_size: DEFAULT_OVERVIEW_CELL_SIZE,
            max_ghost_cards: DEFAULT_MAX_GHOST_CARDS,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct OverviewConfigEnvelope {
    overview: Option<PartialOverviewConfig>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PartialOverviewConfig {
    cell_size: Option<f32>,
    max_ghost_cards: Option<usize>,
}

impl PartialOverviewConfig {
    fn apply_onto(self, cfg: &mut OverviewConfig) {
        if let Some(v) = self.cell_size {
            cfg.cell_size = if v.is_finite() {
                v.clamp(MIN_OVERVIEW_CELL_SIZE, MAX_OVERVIEW_CELL_SIZE)
            } else {
                DEFAULT_OVERVIEW_CELL_SIZE
            };
        }
        if let Some(v) = self.max_ghost_cards {
            cfg.max_ghost_cards = v.min(MAX_GHOST_CARDS_HARD_CAP);
        }
    }
}

impl OverviewConfig {
    /// Returns a copy with `cell_size` clamped to `160.0..=400.0` and `max_ghost_cards` clamped to
    /// `0..=8`.
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            cell_size: if self.cell_size.is_finite() {
                self.cell_size
                    .clamp(MIN_OVERVIEW_CELL_SIZE, MAX_OVERVIEW_CELL_SIZE)
            } else {
                DEFAULT_OVERVIEW_CELL_SIZE
            },
            max_ghost_cards: self.max_ghost_cards.min(MAX_GHOST_CARDS_HARD_CAP),
        }
    }

    /// Parses an `[overview]` TOML table from a full TOML configuration document.
    ///
    /// Missing keys fall back to [`OverviewConfig::default`]; out-of-range values are clamped.
    ///
    /// # Errors
    /// Returns [`toml::de::Error`] if `raw` is not valid TOML or has mistyped `[overview]` fields.
    pub fn from_toml_str(raw: &str) -> Result<Self, toml::de::Error> {
        let env: OverviewConfigEnvelope = toml::from_str(raw)?;
        let mut cfg = Self::default();
        if let Some(partial) = env.overview {
            partial.apply_onto(&mut cfg);
        }
        Ok(cfg.sanitized())
    }

    /// Loads `[overview]` configuration by merging each existing TOML layer in ascending
    /// precedence order (later layers override individual fields from earlier layers).
    #[must_use]
    pub fn load_layered(paths: &[PathBuf]) -> Self {
        let mut cfg = Self::default();
        for path in paths {
            let Ok(raw) = fs::read_to_string(path) else {
                continue;
            };
            match toml::from_str::<OverviewConfigEnvelope>(&raw) {
                Ok(env) => {
                    if let Some(partial) = env.overview {
                        partial.apply_onto(&mut cfg);
                    }
                }
                Err(err) => {
                    warn!(
                        path = %path.display(),
                        error = %err,
                        "failed to parse [overview] config layer; skipping"
                    );
                }
            }
        }
        cfg.sanitized()
    }

    /// Loads layered `[overview]` configuration from `/usr/share/kylver/shell.toml`,
    /// `$XDG_CONFIG_HOME/kylver/shell.toml` (falling back to `~/.config/kylver/shell.toml`), and
    /// optional fallback `kylver.toml`.
    #[must_use]
    pub fn load_default() -> Self {
        let mut layers = vec![PathBuf::from(SYSTEM_SHELL_CONFIG_PATH)];
        if let Some(cfg_dir) = user_config_root() {
            layers.push(cfg_dir.join(USER_SHELL_CONFIG_REL));
            layers.push(cfg_dir.join(FALLBACK_COMPOSITOR_CONFIG_REL));
        }
        Self::load_layered(&layers)
    }
}

/// Top-level workspace count configuration parsed from `shell.toml` / `kylver.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceConfig {
    /// Configured minimum number of workspace slots (`1..=10`, default `5`).
    pub workspace_count: u32,
}

impl Default for WorkspaceConfig {
    fn default() -> Self {
        Self {
            workspace_count: DEFAULT_WORKSPACE_COUNT,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct WorkspaceConfigEnvelope {
    workspace_count: Option<u32>,
}

impl WorkspaceConfig {
    /// Returns a copy with `workspace_count` clamped to `1..=10`.
    #[must_use]
    pub const fn sanitized(self) -> Self {
        Self {
            workspace_count: clamp_workspace_count(self.workspace_count),
        }
    }

    /// Parses top-level `workspace_count` from a full TOML configuration document.
    ///
    /// Missing keys fall back to [`WorkspaceConfig::default`] (`5`); out-of-range values are
    /// clamped into `1..=10`.
    ///
    /// # Errors
    /// Returns [`toml::de::Error`] if `raw` is not valid TOML or has a mistyped
    /// `workspace_count` field.
    pub fn from_toml_str(raw: &str) -> Result<Self, toml::de::Error> {
        let env: WorkspaceConfigEnvelope = toml::from_str(raw)?;
        let mut cfg = Self::default();
        if let Some(count) = env.workspace_count {
            cfg.workspace_count = clamp_workspace_count(count);
        }
        Ok(cfg.sanitized())
    }

    /// Loads workspace count configuration by merging each existing TOML layer in ascending
    /// precedence order (later layers override earlier layers).
    #[must_use]
    pub fn load_layered(paths: &[PathBuf]) -> Self {
        let mut cfg = Self::default();
        for path in paths {
            let Ok(raw) = fs::read_to_string(path) else {
                continue;
            };
            match toml::from_str::<WorkspaceConfigEnvelope>(&raw) {
                Ok(env) => {
                    if let Some(count) = env.workspace_count {
                        cfg.workspace_count = clamp_workspace_count(count);
                    }
                }
                Err(err) => {
                    warn!(
                        path = %path.display(),
                        error = %err,
                        "failed to parse workspace_count config layer; skipping"
                    );
                }
            }
        }
        cfg.sanitized()
    }

    /// Loads layered workspace count configuration from `/usr/share/kylver/shell.toml`,
    /// `$XDG_CONFIG_HOME/kylver/shell.toml` (falling back to `~/.config/kylver/shell.toml`), and
    /// optional fallback `kylver.toml`.
    #[must_use]
    pub fn load_default() -> Self {
        let mut layers = vec![PathBuf::from(SYSTEM_SHELL_CONFIG_PATH)];
        if let Some(cfg_dir) = user_config_root() {
            layers.push(cfg_dir.join(USER_SHELL_CONFIG_REL));
            layers.push(cfg_dir.join(FALLBACK_COMPOSITOR_CONFIG_REL));
        }
        Self::load_layered(&layers)
    }
}

fn user_config_root() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg));
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join(".config"))
}

/// Case-insensitive exact or `*` wildcard glob match used by `stash.never_suspend` and
/// `stash.never_freeze`.
#[must_use]
pub fn matches_app_id_pattern(pattern: &str, app_id: &str) -> bool {
    let pat = pattern.trim().to_ascii_lowercase();
    let candidate = app_id.trim().to_ascii_lowercase();
    if pat.is_empty() || candidate.is_empty() {
        return false;
    }
    glob_match_ascii_bytes(pat.as_bytes(), candidate.as_bytes())
}

fn glob_match_ascii_bytes(pat: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0_usize, 0_usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0_usize;

    while t < text.len() {
        if p < pat.len() && pat[p] == text[t] {
            p += 1;
            t += 1;
        } else if p < pat.len() && pat[p] == b'*' {
            star_idx = Some(p);
            match_idx = t;
            p += 1;
        } else if let Some(star) = star_idx {
            p = star + 1;
            match_idx += 1;
            t = match_idx;
        } else {
            return false;
        }
    }

    while p < pat.len() && pat[p] == b'*' {
        p += 1;
    }
    p == pat.len()
}

/// Returns `true` strictly when `unit` is a dedicated per-application `systemd --user` scope or
/// service (`app-*.scope` or `app-*.service`) that is safe to freeze atomically.
///
/// Always rejects shared session scopes (`session-*.scope`), compositor/shell/portal units, slices,
/// and malformed unit strings.
#[must_use]
pub fn is_isolated_app_systemd_unit(unit: &str) -> bool {
    let trimmed = unit.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return false;
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("session-")
        || lower.starts_with("user@")
        || lower.starts_with("dbus-")
        || lower.starts_with("xdg-desktop-portal")
        || lower == "init.scope"
        || lower == "kylver.service"
        || lower == "kylver-shell.service"
        || lower == "kylver-portal.service"
        || lower.contains("kylver-shell")
        || lower.contains("kylver-portal")
        || lower.ends_with(".slice")
    {
        return false;
    }

    let Some(rest) = trimmed.strip_prefix("app-") else {
        return false;
    };
    if let Some(stem) = rest.strip_suffix(".scope") {
        !stem.is_empty()
    } else if let Some(stem) = rest.strip_suffix(".service") {
        !stem.is_empty()
    } else {
        false
    }
}

/// Extracts the leaf systemd unit name (e.g. `"app-firefox-1234.scope"`) from `/proc/<pid>/cgroup`.
///
/// Handles hybrid cgroup v1+v2 hosts safely: prefers the unified cgroup v2 (`0::`) hierarchy line
/// first, skips root-only lines (`/`), and falls back to v1 hierarchy lines if no v2 line yields
/// a `.scope` or `.service` unit.
#[must_use]
pub fn parse_systemd_unit_from_cgroup(cgroup_contents: &str) -> Option<String> {
    let extract_unit = |path: &str| -> Option<String> {
        let leaf = path
            .trim()
            .rsplit('/')
            .find(|segment| !segment.is_empty())?;
        (leaf.ends_with(".scope") || leaf.ends_with(".service")).then(|| leaf.to_owned())
    };

    // Pass 1: prefer the unified cgroup v2 (`0::...`) entry.
    for line in cgroup_contents.lines() {
        if let Some(path) = line.strip_prefix("0::")
            && let Some(unit) = extract_unit(path)
        {
            return Some(unit);
        }
    }

    // Pass 2: fallback to legacy cgroup v1 lines, skipping empty/root-only paths cleanly.
    for line in cgroup_contents.lines() {
        let Some(path) = line.splitn(3, ':').nth(2) else {
            continue;
        };
        if let Some(unit) = extract_unit(path) {
            return Some(unit);
        }
    }
    None
}

/// Opens a non-blocking Linux `pidfd` for `pid` using safe `rustix::process::pidfd_open`.
#[must_use]
pub fn open_pidfd(pid: u32) -> Option<OwnedFd> {
    let raw_pid = i32::try_from(pid).ok()?;
    let pid_obj = Pid::from_raw(raw_pid)?;
    pidfd_open(pid_obj, PidfdFlags::NONBLOCK).ok()
}

/// Returns `true` if `pidfd` still refers to a live (non-exited) process.
///
/// On Linux, a `pidfd` becomes readable (`POLLIN`) once the referenced process exits.
#[must_use]
pub fn is_pidfd_alive(pidfd: BorrowedFd<'_>) -> bool {
    let mut fds = [PollFd::new(&pidfd, PollFlags::IN)];
    let zero = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    match rustix_poll(&mut fds, Some(&zero)) {
        Ok(0) => true,
        Ok(_) => {
            let revents = fds[0].revents();
            !revents.intersects(PollFlags::IN | PollFlags::ERR | PollFlags::NVAL)
        }
        Err(_) => false,
    }
}

/// Parses a `/proc/<pid>/stat` line and returns `true` when the process state is `'R'` (running /
/// runnable on CPU).
#[must_use]
pub fn proc_stat_is_running_state(stat_line: &str) -> bool {
    let Some(after_comm) = stat_line.rfind(')') else {
        return false;
    };
    stat_line
        .get(after_comm + 1..)
        .and_then(|rest| rest.trim_start().chars().next())
        == Some('R')
}

/// Inspects `/proc/<pid>` to detect whether the process has an open foreground PTY (`/dev/pts/*`)
/// or an actively running (`R`) child task, preventing `FreezeUnit` from freezing active shell
/// sessions or background build/agent workloads.
#[must_use]
pub fn process_has_active_pty_or_child_workload(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }

    // 1. Check whether the process holds an open PTY slave (`/dev/pts/*`).
    let fd_dir = format!("/proc/{pid}/fd");
    if let Ok(entries) = fs::read_dir(&fd_dir) {
        for entry in entries.flatten().take(32) {
            if let Ok(target) = fs::read_link(entry.path())
                && target.to_string_lossy().starts_with("/dev/pts/")
            {
                return true;
            }
        }
    }

    // 2. Check direct child processes for any actively running (`R`) state.
    let task_dir = format!("/proc/{pid}/task");
    if let Ok(tasks) = fs::read_dir(&task_dir) {
        for task in tasks.flatten().take(64) {
            let children_path = task.path().join("children");
            let Ok(children) = fs::read_to_string(&children_path) else {
                continue;
            };
            for child_str in children.split_whitespace().take(64) {
                let Ok(child_pid) = child_str.parse::<u32>() else {
                    continue;
                };
                if let Ok(stat) = fs::read_to_string(format!("/proc/{child_pid}/stat"))
                    && proc_stat_is_running_state(&stat)
                {
                    return true;
                }
            }
        }
    }

    false
}

/// Abstract backend for resolving isolated `systemd --user` units from a `pidfd` and issuing
/// `FreezeUnit` / `ThawUnit` transitions.
///
/// Production uses [`SystemdUnitFreezer`]; hermetic tests inject a mock implementation with zero
/// host systemd/D-Bus side effects.
pub trait UnitFreezer: Send {
    /// Resolves the systemd user unit name for a live process identified by `pidfd` and `pid`.
    fn resolve_unit_for_pidfd(&self, pidfd: BorrowedFd<'_>, pid: u32) -> Option<String>;

    /// Resolves the systemd user unit name for an external activity PID (PipeWire `sec_pid`,
    /// MPRIS2 player PID, or SNI tray owner PID) to catch multi-process helper subprocesses inside
    /// the same isolated `app-*.scope`.
    fn resolve_unit_for_activity_pid(&self, pid: u32) -> Option<String> {
        if pid == 0 {
            return None;
        }
        let cgroup = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
        parse_systemd_unit_from_cgroup(&cgroup)
    }

    /// Freezes the isolated systemd user unit `unit`.
    ///
    /// # Errors
    /// Returns a human-readable error message if `FreezeUnit` fails or is unavailable.
    fn freeze_unit(&mut self, unit: &str) -> Result<(), String>;

    /// Thaws the systemd user unit `unit`.
    ///
    /// # Errors
    /// Returns a human-readable error message if `ThawUnit` fails or is unavailable.
    fn thaw_unit(&mut self, unit: &str) -> Result<(), String>;
}

/// Offline no-op [`UnitFreezer`] that never contacts D-Bus, `/proc`, or `systemd` (used in
/// headless tests).
#[derive(Debug, Default)]
pub struct NoopUnitFreezer;

impl UnitFreezer for NoopUnitFreezer {
    fn resolve_unit_for_pidfd(&self, _pidfd: BorrowedFd<'_>, _pid: u32) -> Option<String> {
        None
    }

    fn resolve_unit_for_activity_pid(&self, _pid: u32) -> Option<String> {
        None
    }

    fn freeze_unit(&mut self, _unit: &str) -> Result<(), String> {
        Err("systemd unit freezer disabled in offline/headless mode".to_owned())
    }

    fn thaw_unit(&mut self, _unit: &str) -> Result<(), String> {
        Ok(())
    }
}

struct SystemdDbusClient {
    connection: Connection,
    proxy: Proxy<'static>,
}

/// Production [`UnitFreezer`] talking to `systemd --user` (`org.freedesktop.systemd1.Manager`)
/// over the session D-Bus via a persistent `CacheProperties::No` `zbus::Proxy` with bounded RPC
/// timeouts and negative-cache backoff when D-Bus is unavailable.
pub struct SystemdUnitFreezer {
    runtime: Option<tokio::runtime::Runtime>,
    client: Mutex<Option<SystemdDbusClient>>,
    unavailable_until: Mutex<Option<Instant>>,
}

impl Default for SystemdUnitFreezer {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemdUnitFreezer {
    /// Creates a new [`SystemdUnitFreezer`] backed by a lightweight single-threaded Tokio runtime.
    #[must_use]
    pub fn new() -> Self {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok();
        Self {
            runtime,
            client: Mutex::new(None),
            unavailable_until: Mutex::new(None),
        }
    }

    fn with_manager_proxy<T>(
        &self,
        op: impl FnOnce(Proxy<'static>) -> Pin<Box<dyn Future<Output = Result<T, String>> + Send>>,
    ) -> Result<T, String> {
        // Fast-fail during negative-cache backoff if session D-Bus was recently unavailable.
        if let Some(until) = *self
            .unavailable_until
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            && Instant::now() < until
        {
            return Err("session D-Bus temporarily in unavailable backoff".to_owned());
        }

        let rt = self
            .runtime
            .as_ref()
            .ok_or_else(|| "systemd freezer tokio runtime unavailable".to_owned())?;

        let cached_proxy = {
            let guard = self
                .client
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .as_ref()
                .filter(|c| c.connection.unique_name().is_some())
                .map(|c| c.proxy.clone())
        };

        let proxy = match cached_proxy {
            Some(p) => p,
            None => {
                let built = rt.block_on(async {
                    let conn = tokio::time::timeout(SYSTEMD_RPC_TIMEOUT, Connection::session())
                        .await
                        .map_err(|_| "timed out connecting to session D-Bus".to_owned())?
                        .map_err(|e| format!("session D-Bus unavailable: {e}"))?;
                    let proxy = tokio::time::timeout(
                        SYSTEMD_RPC_TIMEOUT,
                        zbus::proxy::Builder::<Proxy<'static>>::new(&conn)
                            .destination(SYSTEMD_BUS_NAME)
                            .map_err(|e| format!("invalid systemd destination: {e}"))?
                            .path(SYSTEMD_OBJECT_PATH)
                            .map_err(|e| format!("invalid systemd path: {e}"))?
                            .interface(SYSTEMD_MANAGER_INTERFACE)
                            .map_err(|e| format!("invalid systemd interface: {e}"))?
                            .cache_properties(CacheProperties::No)
                            .build(),
                    )
                    .await
                    .map_err(|_| "timed out building systemd Manager proxy".to_owned())?
                    .map_err(|e| format!("failed to build systemd Manager proxy: {e}"))?;
                    Ok::<SystemdDbusClient, String>(SystemdDbusClient {
                        connection: conn,
                        proxy,
                    })
                });
                match built {
                    Ok(fresh) => {
                        let proxy = fresh.proxy.clone();
                        *self
                            .client
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(fresh);
                        *self
                            .unavailable_until
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                        proxy
                    }
                    Err(err) => {
                        *self
                            .unavailable_until
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            Some(Instant::now() + SYSTEMD_UNAVAILABLE_BACKOFF);
                        return Err(err);
                    }
                }
            }
        };

        let result = rt.block_on(async {
            tokio::time::timeout(SYSTEMD_RPC_TIMEOUT, op(proxy))
                .await
                .map_err(|_| "systemd D-Bus call timed out".to_owned())?
        });

        if result.is_err() {
            let mut guard = self
                .client
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard
                .as_ref()
                .is_some_and(|c| c.connection.unique_name().is_none())
            {
                *guard = None;
                *self
                    .unavailable_until
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some(Instant::now() + SYSTEMD_UNAVAILABLE_BACKOFF);
            }
        }
        result
    }
}

impl UnitFreezer for SystemdUnitFreezer {
    fn resolve_unit_for_pidfd(&self, pidfd: BorrowedFd<'_>, pid: u32) -> Option<String> {
        if !is_pidfd_alive(pidfd) {
            return None;
        }

        if let Ok(dup_fd) = pidfd.try_clone_to_owned() {
            let dbus_res = self.with_manager_proxy(move |proxy| {
                Box::pin(async move {
                    let (_path, unit_id, _invocation_id): (OwnedObjectPath, String, Vec<u8>) =
                        proxy
                            .call("GetUnitByPIDFD", &(ZbusFd::from(dup_fd),))
                            .await
                            .map_err(|e| format!("GetUnitByPIDFD failed: {e}"))?;
                    Ok(unit_id)
                })
            });
            if let Ok(unit) = dbus_res
                && !unit.trim().is_empty()
            {
                return Some(unit);
            }
        }

        // Fallback: inspect `/proc/<pid>/cgroup` while verifying `pidfd` remained alive across
        // the read (prevents PID-reuse races).
        if !is_pidfd_alive(pidfd) {
            return None;
        }
        let cgroup = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
        if !is_pidfd_alive(pidfd) {
            return None;
        }
        parse_systemd_unit_from_cgroup(&cgroup)
    }

    fn freeze_unit(&mut self, unit: &str) -> Result<(), String> {
        if !is_isolated_app_systemd_unit(unit) {
            return Err(format!(
                "refusing to freeze non-isolated systemd unit `{unit}`"
            ));
        }
        let unit_owned = unit.to_owned();
        self.with_manager_proxy(move |proxy| {
            Box::pin(async move {
                let _: () = proxy
                    .call("FreezeUnit", &(unit_owned.as_str(),))
                    .await
                    .map_err(|e| format!("FreezeUnit({unit_owned}) failed: {e}"))?;
                Ok(())
            })
        })
    }

    fn thaw_unit(&mut self, unit: &str) -> Result<(), String> {
        let unit_owned = unit.to_owned();
        self.with_manager_proxy(move |proxy| {
            Box::pin(async move {
                let _: () = proxy
                    .call("ThawUnit", &(unit_owned.as_str(),))
                    .await
                    .map_err(|e| format!("ThawUnit({unit_owned}) failed: {e}"))?;
                Ok(())
            })
        })
    }
}

/// Compositor snapshot of all safety signals for a single stashed window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StashWindowContext {
    /// Target managed window ID.
    pub id: WindowId,
    /// Window `app_id` (used for `never_suspend`, `never_freeze`, and fallback media name checks).
    pub app_id: String,
    /// `true` for native Wayland `xdg_toplevel` clients, `false` for XWayland (`ManagedWindow::X11`).
    pub is_wayland: bool,
    /// Native Wayland peer PID (`client.get_credentials().pid`), or `None` for XWayland.
    pub client_pid: Option<u32>,
    /// Resolved `systemd --user` unit name (from `pidfd`), if available.
    pub systemd_unit: Option<String>,
    /// Total count of live managed windows (stashed or non-stashed) belonging to `systemd_unit`.
    pub live_windows_in_unit: usize,
    /// `true` when this window's surface or another surface owned by the same Wayland client holds
    /// an active `zwp_idle_inhibitor_v1`.
    pub has_idle_inhibitor: bool,
    /// `true` when an active `ext-image-copy-capture-v1` toplevel session or screen recording
    /// targets this window.
    pub is_being_captured: bool,
    /// `true` when this window's client currently owns the Wayland clipboard (`wl_data_source`) or
    /// primary selection (`zwp_primary_selection_source_v1`).
    pub owns_selection: bool,
    /// `true` when this window's last committed buffer (or any child subsurface) carries an
    /// unsignaled `linux-drm-syncobj-v1` explicit-sync acquire timeline point.
    pub has_unsignaled_explicit_sync: bool,
    /// `true` when the client process has an active foreground PTY or actively running child task.
    pub has_active_child_workload: bool,
}

/// Decision emitted by [`StashSuspendManager::evaluate_window`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StashEvalDecision {
    /// Resulting effective [`StashSuspendState`] for the window.
    pub state: StashSuspendState,
    /// Whether `xdg_toplevel::State::Suspended` should be advertised on this window.
    pub set_wayland_suspended: bool,
    /// `true` if `state` changed relative to the previously tracked state.
    pub changed: bool,
}

#[derive(Debug, Clone)]
struct TrackedStashedWindow {
    state: StashSuspendState,
    unit_name: Option<String>,
    freeze_eligible_at: Option<Instant>,
}

/// Coordinates keep-active exemptions, 250 ms grace timers, `systemd --user` `FreezeUnit`/`ThawUnit`
/// lifecycle, shell-disconnect fail-safe, per-client backpressure thaws, and guaranteed [`Drop`]
/// thawing.
pub struct StashSuspendManager {
    config: StashConfig,
    freezer: Box<dyn UnitFreezer>,
    activity_snapshot: ActivitySnapshot,
    activity_snapshot_fresh: bool,
    active_media_units: HashSet<String>,
    dbus_service_units: HashSet<String>,
    cached_units_by_pid: HashMap<u32, Option<String>>,
    frozen_units: HashSet<String>,
    tracked: HashMap<WindowId, TrackedStashedWindow>,
    client_backpressure_counts: HashMap<ClientId, u32>,
}

impl std::fmt::Debug for StashSuspendManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StashSuspendManager")
            .field("config", &self.config)
            .field("activity_snapshot_fresh", &self.activity_snapshot_fresh)
            .field("frozen_units", &self.frozen_units)
            .field("tracked_count", &self.tracked.len())
            .finish_non_exhaustive()
    }
}

impl Drop for StashSuspendManager {
    fn drop(&mut self) {
        let units: Vec<String> = self.frozen_units.drain().collect();
        for unit in units {
            if let Err(err) = self.freezer.thaw_unit(&unit) {
                warn!(
                    unit = %unit,
                    error = %err,
                    "failed to thaw frozen systemd unit during StashSuspendManager drop"
                );
            } else {
                info!(
                    unit = %unit,
                    "thawed frozen systemd unit during StashSuspendManager drop"
                );
            }
        }
    }
}

impl StashSuspendManager {
    /// Creates a new [`StashSuspendManager`] with an explicit [`StashConfig`] and [`UnitFreezer`].
    #[must_use]
    pub fn new(config: StashConfig, freezer: Box<dyn UnitFreezer>) -> Self {
        Self {
            config,
            freezer,
            activity_snapshot: ActivitySnapshot::default(),
            activity_snapshot_fresh: false,
            active_media_units: HashSet::new(),
            dbus_service_units: HashSet::new(),
            cached_units_by_pid: HashMap::new(),
            frozen_units: HashSet::new(),
            tracked: HashMap::new(),
            client_backpressure_counts: HashMap::new(),
        }
    }

    /// Creates a production [`StashSuspendManager`] backed by [`SystemdUnitFreezer`].
    #[must_use]
    pub fn with_systemd(config: StashConfig) -> Self {
        Self::new(config, Box::new(SystemdUnitFreezer::new()))
    }

    /// Creates an offline [`StashSuspendManager`] backed by [`NoopUnitFreezer`] (used in tests).
    #[must_use]
    pub fn offline(config: StashConfig) -> Self {
        Self::new(config, Box::new(NoopUnitFreezer))
    }

    /// Returns a shared reference to the active [`StashConfig`].
    #[must_use]
    pub const fn config(&self) -> &StashConfig {
        &self.config
    }

    /// Replaces the active [`StashConfig`].
    pub fn set_config(&mut self, config: StashConfig) {
        self.config = config;
    }

    /// Replaces the [`UnitFreezer`] backend (useful for injecting mock freezers in tests).
    pub fn set_freezer(&mut self, freezer: Box<dyn UnitFreezer>) {
        // Thaw any previously frozen units on the old backend before swapping.
        let units: Vec<String> = self.frozen_units.drain().collect();
        for unit in units {
            let _ = self.freezer.thaw_unit(&unit);
        }
        self.cached_units_by_pid.clear();
        self.freezer = freezer;
        self.rebuild_activity_unit_sets();
    }

    /// Returns `true` if a fresh `sync_activity_snapshot` has been received from a live
    /// `kylver-shell` connection.
    #[must_use]
    pub const fn is_activity_snapshot_fresh(&self) -> bool {
        self.activity_snapshot_fresh
    }

    /// Returns the most recently received [`ActivitySnapshot`].
    #[must_use]
    pub const fn activity_snapshot(&self) -> &ActivitySnapshot {
        &self.activity_snapshot
    }

    /// Returns the set of currently frozen systemd user unit names.
    #[must_use]
    pub const fn frozen_units(&self) -> &HashSet<String> {
        &self.frozen_units
    }

    /// Returns `true` when at least one tracked stashed window has a pending grace-period freeze
    /// deadline.
    #[must_use]
    pub fn has_pending_freeze_deadlines(&self) -> bool {
        self.tracked.values().any(|entry| {
            entry.state == StashSuspendState::WaylandSuspended && entry.freeze_eligible_at.is_some()
        })
    }

    /// Returns `true` when at least one tracked stashed window's freeze deadline has elapsed at
    /// `now` (enabling zero-cost O(1) early returns in the compositor main loop).
    #[must_use]
    pub fn has_due_freeze(&self, now: Instant) -> bool {
        self.tracked.values().any(|entry| {
            entry.state == StashSuspendState::WaylandSuspended
                && entry.freeze_eligible_at.is_some_and(|at| now >= at)
        })
    }

    /// Returns the [`WindowId`]s of tracked stashed windows whose freeze deadline has elapsed at
    /// `now`.
    #[must_use]
    pub fn due_freeze_window_ids(&self, now: Instant) -> Vec<WindowId> {
        self.tracked
            .iter()
            .filter_map(|(&id, entry)| {
                (entry.state == StashSuspendState::WaylandSuspended
                    && entry.freeze_eligible_at.is_some_and(|at| now >= at))
                .then_some(id)
            })
            .collect()
    }

    /// Returns all currently `ProcessFrozen` [`WindowId`]s.
    #[must_use]
    pub fn frozen_window_ids(&self) -> Vec<WindowId> {
        self.tracked
            .iter()
            .filter_map(|(&id, entry)| {
                (entry.state == StashSuspendState::ProcessFrozen).then_some(id)
            })
            .collect()
    }

    /// Returns `true` when `id` is currently in [`StashSuspendState::ProcessFrozen`].
    #[must_use]
    pub fn is_window_frozen(&self, id: WindowId) -> bool {
        self.tracked
            .get(&id)
            .is_some_and(|entry| entry.state == StashSuspendState::ProcessFrozen)
    }

    /// Returns the currently tracked [`StashSuspendState`] for `id`, if stashed.
    #[must_use]
    pub fn window_state(&self, id: WindowId) -> Option<StashSuspendState> {
        self.tracked.get(&id).map(|entry| entry.state)
    }

    /// Resolves and caches the systemd unit for a native Wayland client identified by its captured
    /// `pidfd` and `pid`.
    #[must_use]
    pub fn resolve_unit_for_pidfd_cached(
        &mut self,
        pidfd: BorrowedFd<'_>,
        pid: u32,
    ) -> Option<String> {
        if !is_pidfd_alive(pidfd) {
            self.cached_units_by_pid.remove(&pid);
            return None;
        }
        if let Some(cached) = self.cached_units_by_pid.get(&pid) {
            return cached.clone();
        }
        let resolved = self.freezer.resolve_unit_for_pidfd(pidfd, pid);
        self.cached_units_by_pid.insert(pid, resolved.clone());
        resolved
    }

    /// Resolves the systemd unit for a native Wayland client `pid` via safe `pidfd_open` +
    /// [`UnitFreezer::resolve_unit_for_pidfd`], using the cached lookup when available.
    #[must_use]
    pub fn resolve_unit_for_pid(&mut self, pid: u32) -> Option<String> {
        let pidfd = open_pidfd(pid)?;
        self.resolve_unit_for_pidfd_cached(pidfd.as_fd(), pid)
    }

    /// Invalidates any cached systemd unit lookup for `pid` (called when the last window for that
    /// PID is destroyed).
    pub fn invalidate_pid_cache(&mut self, pid: u32) {
        self.cached_units_by_pid.remove(&pid);
    }

    /// Updates the live [`ActivitySnapshot`] pushed from `kylver-shell`, resolves isolated app
    /// scopes for all reported PIDs (catching multi-process helper subprocesses inside the same
    /// `app-*.scope`), and marks the snapshot fresh.
    pub fn on_activity_snapshot(&mut self, mut snapshot: ActivitySnapshot) {
        snapshot.normalize();
        self.activity_snapshot = snapshot;
        self.activity_snapshot_fresh = true;
        self.rebuild_activity_unit_sets();
    }

    fn rebuild_activity_unit_sets(&mut self) {
        self.active_media_units.clear();
        self.dbus_service_units.clear();
        for &pid in &self.activity_snapshot.active_media_pids {
            if let Some(unit) = self.freezer.resolve_unit_for_activity_pid(pid)
                && is_isolated_app_systemd_unit(&unit)
            {
                self.active_media_units.insert(unit);
            }
        }
        for &pid in &self.activity_snapshot.dbus_service_pids {
            if let Some(unit) = self.freezer.resolve_unit_for_activity_pid(pid)
                && is_isolated_app_systemd_unit(&unit)
            {
                self.dbus_service_units.insert(unit);
            }
        }
    }

    /// Shell-restart fail-safe: marks the activity snapshot stale/unknown when `kylver-shell`
    /// disconnects so all new `FreezeUnit` transitions are held at `WaylandSuspended` until a
    /// fresh `sync_activity_snapshot` arrives.
    pub fn on_shell_disconnected(&mut self) {
        self.activity_snapshot_fresh = false;
        for entry in self.tracked.values_mut() {
            entry.freeze_eligible_at = None;
        }
    }

    /// Evaluates keep-active exemptions and `FreezeUnit` safety guards for a stashed window at
    /// `now`.
    ///
    /// Never calls `FreezeUnit` directly on initial stash (transitions after the grace timer in
    /// [`Self::tick`]); immediately calls `ThawUnit` if an already-frozen window becomes exempt or
    /// loses freeze eligibility.
    pub fn evaluate_window(&mut self, ctx: &StashWindowContext, now: Instant) -> StashEvalDecision {
        let prev_state = self.tracked.get(&ctx.id).map(|e| e.state);
        let prev_unit = self.tracked.get(&ctx.id).and_then(|e| e.unit_name.clone());
        let prev_eligible_at = self.tracked.get(&ctx.id).and_then(|e| e.freeze_eligible_at);

        // XWayland windows lack `xdg_toplevel::State::Suspended` and NEVER enter `ProcessFrozen`;
        // mirror `StashedExempt` so overview cards do not show a misleading "Suspended" badge.
        if !ctx.is_wayland || self.is_keep_active_exempt(ctx) {
            if prev_state == Some(StashSuspendState::ProcessFrozen)
                && let Some(ref unit) = prev_unit
            {
                self.thaw_tracked_unit(unit);
            }
            self.tracked.insert(
                ctx.id,
                TrackedStashedWindow {
                    state: StashSuspendState::StashedExempt,
                    unit_name: ctx.is_wayland.then(|| ctx.systemd_unit.clone()).flatten(),
                    freeze_eligible_at: None,
                },
            );
            return StashEvalDecision {
                state: StashSuspendState::StashedExempt,
                set_wayland_suspended: false,
                changed: prev_state != Some(StashSuspendState::StashedExempt),
            };
        }

        let eligible_base = self.is_freeze_eligible_ignoring_transient_blocks(ctx);
        let eligible_now =
            eligible_base && !ctx.has_unsignaled_explicit_sync && !ctx.has_active_child_workload;

        if prev_state == Some(StashSuspendState::ProcessFrozen) {
            let still_same_frozen_unit = eligible_now
                && prev_unit.as_deref().is_some_and(|u| {
                    ctx.systemd_unit.as_deref() == Some(u) && self.frozen_units.contains(u)
                });
            if still_same_frozen_unit {
                return StashEvalDecision {
                    state: StashSuspendState::ProcessFrozen,
                    set_wayland_suspended: true,
                    changed: false,
                };
            }
            if let Some(ref unit) = prev_unit {
                self.thaw_tracked_unit(unit);
            }
        }

        // Preserve any already-running grace timer while base freeze eligibility remains true so
        // unrelated re-evaluations or waiting on explicit sync do not reset the 250 ms countdown.
        let freeze_eligible_at = if eligible_base {
            Some(prev_eligible_at.unwrap_or_else(|| now + self.config.freeze_grace_duration()))
        } else {
            None
        };

        self.tracked.insert(
            ctx.id,
            TrackedStashedWindow {
                state: StashSuspendState::WaylandSuspended,
                unit_name: ctx.systemd_unit.clone(),
                freeze_eligible_at,
            },
        );

        StashEvalDecision {
            state: StashSuspendState::WaylandSuspended,
            set_wayland_suspended: true,
            changed: prev_state != Some(StashSuspendState::WaylandSuspended),
        }
    }

    /// Advances pending 250 ms grace timers at `now`, re-verifying every guard (including
    /// explicit-sync readiness) before calling `systemd --user` `FreezeUnit`.
    ///
    /// When freezing is deferred due to an unsignaled explicit-sync acquire point or active child
    /// workload, advances `freeze_eligible_at` forward by [`FREEZE_DEFER_POLL_MS`] (`50 ms`) so
    /// [`Self::next_deadline`] never returns `Duration::ZERO` in a busy loop.
    ///
    /// Returns all `(WindowId, StashSuspendState)` transitions produced on this tick.
    pub fn tick(
        &mut self,
        now: Instant,
        contexts: &[StashWindowContext],
    ) -> Vec<(WindowId, StashSuspendState)> {
        let mut transitions = Vec::new();
        for ctx in contexts {
            let Some(entry) = self.tracked.get(&ctx.id) else {
                continue;
            };
            if entry.state != StashSuspendState::WaylandSuspended {
                continue;
            }
            let Some(eligible_at) = entry.freeze_eligible_at else {
                continue;
            };
            if now < eligible_at {
                continue;
            }

            // Re-evaluate exemptions and all freeze safety guards before invoking `FreezeUnit`.
            if !ctx.is_wayland || self.is_keep_active_exempt(ctx) {
                let decision = self.evaluate_window(ctx, now);
                if decision.changed {
                    transitions.push((ctx.id, decision.state));
                }
                continue;
            }
            if !self.is_freeze_eligible_ignoring_transient_blocks(ctx) {
                if let Some(entry_mut) = self.tracked.get_mut(&ctx.id) {
                    entry_mut.freeze_eligible_at = None;
                }
                continue;
            }
            // Transient guards (explicit-sync acquire fence or active child workload): reschedule
            // with bounded 50 ms backoff so the compositor loop never busy-spins at 100% CPU.
            if ctx.has_unsignaled_explicit_sync || ctx.has_active_child_workload {
                if let Some(entry_mut) = self.tracked.get_mut(&ctx.id) {
                    entry_mut.freeze_eligible_at =
                        Some(now + Duration::from_millis(FREEZE_DEFER_POLL_MS));
                }
                continue;
            }

            let Some(unit) = ctx.systemd_unit.clone() else {
                if let Some(entry_mut) = self.tracked.get_mut(&ctx.id) {
                    entry_mut.freeze_eligible_at = None;
                }
                continue;
            };

            match self.freezer.freeze_unit(&unit) {
                Ok(()) => {
                    info!(
                        window_id = ctx.id.0,
                        unit = %unit,
                        "froze isolated systemd user unit for stashed window"
                    );
                    self.frozen_units.insert(unit.clone());
                    if let Some(entry_mut) = self.tracked.get_mut(&ctx.id) {
                        entry_mut.state = StashSuspendState::ProcessFrozen;
                        entry_mut.unit_name = Some(unit);
                        entry_mut.freeze_eligible_at = None;
                    }
                    transitions.push((ctx.id, StashSuspendState::ProcessFrozen));
                }
                Err(err) => {
                    debug!(
                        window_id = ctx.id.0,
                        unit = %unit,
                        error = %err,
                        "FreezeUnit failed; keeping stashed window in WaylandSuspended"
                    );
                    if let Some(entry_mut) = self.tracked.get_mut(&ctx.id) {
                        entry_mut.freeze_eligible_at = None;
                    }
                }
            }
        }
        transitions
    }

    /// Returns the shortest remaining [`Duration`] until the next pending grace-period freeze
    /// deadline at `now`, or `None` when no stashed window is awaiting freeze.
    #[must_use]
    pub fn next_deadline(&self, now: Instant) -> Option<Duration> {
        let mut shortest: Option<Duration> = None;
        for entry in self.tracked.values() {
            if entry.state != StashSuspendState::WaylandSuspended {
                continue;
            }
            let Some(deadline) = entry.freeze_eligible_at else {
                continue;
            };
            let rem = deadline.saturating_duration_since(now);
            shortest = Some(match shortest {
                Some(cur) => cur.min(rem),
                None => rem,
            });
        }
        shortest
    }

    /// Removes `id` from stash tracking (on unstash or window destroy) and immediately calls
    /// `ThawUnit` if its unit was frozen. Returns `true` if a frozen unit was thawed.
    pub fn resume_window(&mut self, id: WindowId) -> bool {
        let Some(entry) = self.tracked.remove(&id) else {
            return false;
        };
        if entry.state == StashSuspendState::ProcessFrozen
            && let Some(unit) = entry.unit_name
        {
            return self.thaw_tracked_unit(&unit);
        }
        false
    }

    /// Immediately thaws `id` if it is currently [`StashSuspendState::ProcessFrozen`], downgrading
    /// it to [`StashSuspendState::WaylandSuspended`] while keeping it tracked if still stashed.
    ///
    /// Used before `xdg_toplevel::close`, on `xdg_activation_v1`, on paste targeting a frozen
    /// client, or on Wayland socket backpressure. Returns `true` if the window transitioned out of
    /// `ProcessFrozen`.
    pub fn thaw_window(&mut self, id: WindowId) -> bool {
        let unit_to_thaw = self.tracked.get_mut(&id).and_then(|entry| {
            entry.freeze_eligible_at = None;
            if entry.state == StashSuspendState::ProcessFrozen {
                entry.state = StashSuspendState::WaylandSuspended;
                entry.unit_name.clone()
            } else {
                None
            }
        });
        if let Some(unit) = unit_to_thaw {
            self.thaw_tracked_unit(&unit);
            return true;
        }
        false
    }

    /// Immediately thaws `unit` if currently frozen (for example when a second window maps inside
    /// an already-frozen `app-*.scope`), downgrading all tracked windows in that unit to
    /// [`StashSuspendState::WaylandSuspended`] and returning their [`WindowId`]s.
    pub fn thaw_unit_if_frozen(&mut self, unit: &str) -> Vec<WindowId> {
        let mut downgraded = Vec::new();
        for (&win_id, entry) in &mut self.tracked {
            if entry.unit_name.as_deref() == Some(unit) {
                entry.freeze_eligible_at = None;
                if entry.state == StashSuspendState::ProcessFrozen {
                    entry.state = StashSuspendState::WaylandSuspended;
                    downgraded.push(win_id);
                }
            }
        }
        if self.frozen_units.contains(unit) || !downgraded.is_empty() {
            self.thaw_tracked_unit(unit);
        }
        downgraded
    }

    /// Records a Wayland outbound flush `WouldBlock` (`EAGAIN`) event for `client_id`.
    ///
    /// Once sustained (`>= BACKPRESSURE_THAW_THRESHOLD`), proactively thaws every `ProcessFrozen`
    /// window owned by that client (downgrading to `WaylandSuspended`) so the client drains its
    /// Wayland socket instead of being disconnected by `wayland-server`.
    pub fn on_client_flush_backpressure(
        &mut self,
        client_id: ClientId,
        windows_for_client: &[WindowId],
    ) -> Vec<(WindowId, StashSuspendState)> {
        let count = self
            .client_backpressure_counts
            .entry(client_id.clone())
            .and_modify(|c| *c = c.saturating_add(1))
            .or_insert(1);
        if *count < BACKPRESSURE_THAW_THRESHOLD {
            return Vec::new();
        }
        self.client_backpressure_counts.remove(&client_id);
        let mut thawed = Vec::new();
        for &win_id in windows_for_client {
            if self.thaw_window(win_id) {
                thawed.push((win_id, StashSuspendState::WaylandSuspended));
            }
        }
        thawed
    }

    /// Clears the accumulated flush-backpressure counter for `client_id` after a clean flush.
    pub fn clear_client_backpressure(&mut self, client_id: &ClientId) {
        self.client_backpressure_counts.remove(client_id);
    }

    /// Clears all accumulated flush-backpressure counters.
    pub fn clear_all_backpressure(&mut self) {
        self.client_backpressure_counts.clear();
    }

    fn thaw_tracked_unit(&mut self, unit: &str) -> bool {
        let was_tracked = self.frozen_units.remove(unit);
        if let Err(err) = self.freezer.thaw_unit(unit) {
            warn!(
                unit = %unit,
                error = %err,
                "failed to thaw systemd user unit"
            );
        } else if was_tracked {
            info!(unit = %unit, "thawed systemd user unit");
        }
        was_tracked
    }

    fn is_keep_active_exempt(&self, ctx: &StashWindowContext) -> bool {
        if self.config.is_never_suspend(&ctx.app_id)
            || ctx.has_idle_inhibitor
            || ctx.is_being_captured
        {
            return true;
        }
        if let Some(pid) = ctx.client_pid
            && self
                .activity_snapshot
                .active_media_pids
                .binary_search(&pid)
                .is_ok()
        {
            return true;
        }
        if let Some(unit) = ctx.systemd_unit.as_deref()
            && self.active_media_units.contains(unit)
        {
            return true;
        }
        matches_active_media_app_name(&ctx.app_id, &self.activity_snapshot.active_media_app_names)
    }

    fn is_freeze_eligible_ignoring_transient_blocks(&self, ctx: &StashWindowContext) -> bool {
        if !self.config.enable_freeze
            || !self.activity_snapshot_fresh
            || !ctx.is_wayland
            || ctx.client_pid.is_none()
            || ctx.live_windows_in_unit != 1
            || self.config.is_never_freeze(&ctx.app_id)
            || ctx.owns_selection
        {
            return false;
        }
        let Some(unit) = ctx.systemd_unit.as_deref() else {
            return false;
        };
        if !is_isolated_app_systemd_unit(unit) {
            return false;
        }
        if let Some(pid) = ctx.client_pid
            && self
                .activity_snapshot
                .dbus_service_pids
                .binary_search(&pid)
                .is_ok()
        {
            return false;
        }
        !self.dbus_service_units.contains(unit)
    }
}

/// Matches a window `app_id` (or its reverse-DNS leaf segment, e.g. `"org.mozilla.firefox"` ->
/// `"firefox"`) against normalized lowercase `active_media_app_names`.
#[must_use]
pub fn matches_active_media_app_name(app_id: &str, active_names: &[String]) -> bool {
    if active_names.is_empty() {
        return false;
    }
    let normalized = app_id.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return false;
    }
    let leaf = normalized
        .rsplit('.')
        .next()
        .unwrap_or(&normalized)
        .strip_suffix(".desktop")
        .unwrap_or_else(|| normalized.rsplit('.').next().unwrap_or(&normalized));
    active_names.iter().any(|name| {
        let candidate = name.trim().to_ascii_lowercase();
        let candidate_stem = candidate.strip_suffix(".desktop").unwrap_or(&candidate);
        !candidate_stem.is_empty()
            && (candidate_stem == normalized
                || candidate_stem == leaf
                || normalized
                    .strip_suffix(".desktop")
                    .is_some_and(|stem| stem == candidate_stem))
    })
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Debug, Default)]
    struct MockFreezerLog {
        frozen: Vec<String>,
        thawed: Vec<String>,
        active_frozen: HashSet<String>,
        unit_by_pid: HashMap<u32, String>,
        resolve_calls: usize,
    }

    struct MockUnitFreezer {
        log: Arc<Mutex<MockFreezerLog>>,
    }

    impl MockUnitFreezer {
        fn new() -> (Self, Arc<Mutex<MockFreezerLog>>) {
            let log = Arc::new(Mutex::new(MockFreezerLog::default()));
            (
                Self {
                    log: Arc::clone(&log),
                },
                log,
            )
        }
    }

    impl UnitFreezer for MockUnitFreezer {
        fn resolve_unit_for_pidfd(&self, _pidfd: BorrowedFd<'_>, pid: u32) -> Option<String> {
            let mut guard = self.log.lock().expect("log lock");
            guard.resolve_calls += 1;
            guard.unit_by_pid.get(&pid).cloned()
        }

        fn resolve_unit_for_activity_pid(&self, pid: u32) -> Option<String> {
            self.log
                .lock()
                .expect("log lock")
                .unit_by_pid
                .get(&pid)
                .cloned()
        }

        fn freeze_unit(&mut self, unit: &str) -> Result<(), String> {
            let mut guard = self.log.lock().expect("log lock");
            guard.frozen.push(unit.to_owned());
            guard.active_frozen.insert(unit.to_owned());
            Ok(())
        }

        fn thaw_unit(&mut self, unit: &str) -> Result<(), String> {
            let mut guard = self.log.lock().expect("log lock");
            guard.thawed.push(unit.to_owned());
            guard.active_frozen.remove(unit);
            Ok(())
        }
    }

    fn base_wayland_ctx(id: u64, app_id: &str, pid: u32, unit: &str) -> StashWindowContext {
        StashWindowContext {
            id: WindowId(id),
            app_id: app_id.to_owned(),
            is_wayland: true,
            client_pid: Some(pid),
            systemd_unit: Some(unit.to_owned()),
            live_windows_in_unit: 1,
            has_idle_inhibitor: false,
            is_being_captured: false,
            owns_selection: false,
            has_unsignaled_explicit_sync: false,
            has_active_child_workload: false,
        }
    }

    #[test]
    fn overview_config_toml_loads_layered_and_clamps_bounds() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sys_shell = dir.path().join("sys-shell.toml");
        let user_shell = dir.path().join("user-shell.toml");
        fs::write(
            &sys_shell,
            r#"
            [overview]
            cell_size = 310.0
            max_ghost_cards = 6
            "#,
        )
        .expect("write sys shell.toml");
        fs::write(
            &user_shell,
            r#"
            [overview]
            max_ghost_cards = 2
            "#,
        )
        .expect("write user shell.toml");

        let layered = OverviewConfig::load_layered(&[sys_shell, user_shell]);
        assert!((layered.cell_size - 310.0).abs() < 1e-4);
        assert_eq!(layered.max_ghost_cards, 2);

        // Out-of-range values clamp strictly to 160..=400 and 0..=8.
        let low =
            OverviewConfig::from_toml_str("[overview]\ncell_size = 20.0\nmax_ghost_cards = 0\n")
                .expect("parse low");
        assert!((low.cell_size - MIN_OVERVIEW_CELL_SIZE).abs() < 1e-4);
        assert_eq!(low.max_ghost_cards, 0);

        let high =
            OverviewConfig::from_toml_str("[overview]\ncell_size = 999.0\nmax_ghost_cards = 99\n")
                .expect("parse high");
        assert!((high.cell_size - MAX_OVERVIEW_CELL_SIZE).abs() < 1e-4);
        assert_eq!(high.max_ghost_cards, MAX_GHOST_CARDS_HARD_CAP);

        let nan_sanitized = OverviewConfig {
            cell_size: f32::NAN,
            max_ghost_cards: 12,
        }
        .sanitized();
        assert!((nan_sanitized.cell_size - DEFAULT_OVERVIEW_CELL_SIZE).abs() < 1e-4);
        assert_eq!(nan_sanitized.max_ghost_cards, MAX_GHOST_CARDS_HARD_CAP);
    }

    #[test]
    fn config_toml_parses_defaults_layered_shell_toml_and_glob_patterns() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sys_shell = dir.path().join("sys-shell.toml");
        let user_shell = dir.path().join("user-shell.toml");
        fs::write(
            &sys_shell,
            r#"
            [stash]
            enable_freeze = true
            freeze_grace_ms = 350
            never_suspend = ["obs"]
            "#,
        )
        .expect("write sys shell.toml");
        fs::write(
            &user_shell,
            r#"
            [stash]
            enable_freeze = false
            never_suspend = ["obs", "*.zoom.*"]
            never_freeze = ["foot", "custom-*"]
            "#,
        )
        .expect("write user shell.toml");

        let cfg = StashConfig::load_layered(&[sys_shell, user_shell]);
        assert!(!cfg.enable_freeze);
        assert_eq!(cfg.freeze_grace_ms, 350);
        assert!(cfg.is_never_suspend("OBS"));
        assert!(cfg.is_never_suspend("us.zoom.Zoom"));
        assert!(!cfg.is_never_suspend("firefox"));
        assert!(cfg.is_never_freeze("foot"));
        assert!(cfg.is_never_freeze("custom-terminal"));
        assert!(!cfg.is_never_freeze("firefox"));

        let default_cfg = StashConfig::default();
        assert!(default_cfg.enable_freeze);
        assert_eq!(default_cfg.freeze_grace_ms, 250);
        assert!(default_cfg.is_never_freeze("foot"));
        assert!(default_cfg.is_never_freeze("com.mitchellh.ghostty"));
        assert!(default_cfg.is_never_freeze("alacritty"));
        assert!(default_cfg.is_never_freeze("st"));
    }

    #[test]
    fn unit_isolation_validator_and_hybrid_v1_v2_cgroup_parser() {
        assert!(is_isolated_app_systemd_unit("app-firefox-1234.scope"));
        assert!(is_isolated_app_systemd_unit(
            "app-gnome-org.mozilla.firefox-42.scope"
        ));
        assert!(is_isolated_app_systemd_unit("app-spotify.service"));

        for rejected in [
            "",
            "app-.scope",
            "app-.service",
            "session-2.scope",
            "kylver.service",
            "kylver-shell.service",
            "kylver-portal.service",
            "app-kylver-shell-1.scope",
            "xdg-desktop-portal-gtk.service",
            "dbus-broker.service",
            "init.scope",
            "user@1000.service",
            "app.slice",
            "app-foo/bar.scope",
        ] {
            assert!(
                !is_isolated_app_systemd_unit(rejected),
                "unit `{rejected}` must NOT be freeze-eligible"
            );
        }

        // Regression test: hybrid cgroup v1+v2 file starting with root-only v1 lines (`12:pids:/`)
        // must NOT abort on `/` and must prefer the unified v2 `0::` hierarchy line.
        let hybrid_cgroup = "\
12:pids:/\n\
11:memory:/\n\
1:name=systemd:/user.slice/user-1000.slice/session-2.scope\n\
0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-firefox-9876.scope\n";
        assert_eq!(
            parse_systemd_unit_from_cgroup(hybrid_cgroup).as_deref(),
            Some("app-firefox-9876.scope")
        );

        // Pure v1 fallback skipping root-only lines works too.
        let v1_only = "12:pids:/\n1:name=systemd:/user.slice/app-code-55.scope\n";
        assert_eq!(
            parse_systemd_unit_from_cgroup(v1_only).as_deref(),
            Some("app-code-55.scope")
        );

        assert!(proc_stat_is_running_state(
            "1234 (cargo) R 100 100 100 0 -1"
        ));
        assert!(!proc_stat_is_running_state(
            "1234 (bash) S 100 100 100 0 -1"
        ));
    }

    #[test]
    fn full_lifecycle_stash_grace_freeze_and_immediate_thaw_on_resume_and_drop() {
        let (freezer, log) = MockUnitFreezer::new();
        let mut mgr = StashSuspendManager::new(StashConfig::default(), Box::new(freezer));
        mgr.on_activity_snapshot(ActivitySnapshot::default());

        let t0 = Instant::now();
        let ctx = base_wayland_ctx(1, "firefox", 1001, "app-firefox-1001.scope");

        // 1. Stash immediately sets WaylandSuspended without freezing yet.
        let decision = mgr.evaluate_window(&ctx, t0);
        assert_eq!(decision.state, StashSuspendState::WaylandSuspended);
        assert!(decision.set_wayland_suspended);
        assert!(decision.changed);
        assert!(log.lock().expect("lock").frozen.is_empty());
        assert_eq!(mgr.next_deadline(t0), Some(Duration::from_millis(250)));
        assert!(!mgr.has_due_freeze(t0 + Duration::from_millis(249)));
        assert!(mgr.has_due_freeze(t0 + Duration::from_millis(250)));

        // 2. Before 250 ms grace period elapses: no freeze yet.
        assert!(
            mgr.tick(t0 + Duration::from_millis(249), std::slice::from_ref(&ctx))
                .is_empty()
        );
        assert!(log.lock().expect("lock").frozen.is_empty());

        // 3. At 250 ms: FreezeUnit called and state advances to ProcessFrozen.
        let transitions = mgr.tick(t0 + Duration::from_millis(250), std::slice::from_ref(&ctx));
        assert_eq!(
            transitions,
            vec![(WindowId(1), StashSuspendState::ProcessFrozen)]
        );
        assert!(mgr.is_window_frozen(WindowId(1)));
        assert!(!mgr.has_due_freeze(t0 + Duration::from_secs(10)));
        assert_eq!(
            log.lock().expect("lock").frozen,
            vec!["app-firefox-1001.scope".to_owned()]
        );

        // 4. Resume immediately calls ThawUnit.
        assert!(mgr.resume_window(WindowId(1)));
        assert!(!mgr.is_window_frozen(WindowId(1)));
        assert_eq!(
            log.lock().expect("lock").thawed,
            vec!["app-firefox-1001.scope".to_owned()]
        );

        // 5. Re-stash + freeze + Drop guarantees synchronous ThawUnit.
        let ctx2 = base_wayland_ctx(2, "gimp", 2002, "app-gimp-2002.scope");
        let _ = mgr.evaluate_window(&ctx2, t0);
        let _ = mgr.tick(t0 + Duration::from_millis(300), &[ctx2]);
        assert!(mgr.frozen_units().contains("app-gimp-2002.scope"));
        drop(mgr);
        assert!(
            log.lock()
                .expect("lock")
                .thawed
                .contains(&"app-gimp-2002.scope".to_owned()),
            "Drop must synchronously thaw every tracked frozen unit"
        );
        assert!(log.lock().expect("lock").active_frozen.is_empty());
    }

    #[test]
    fn xwayland_reports_stashed_exempt_and_non_isolated_units_never_call_freeze_unit() {
        let (freezer, log) = MockUnitFreezer::new();
        let mut mgr = StashSuspendManager::new(StashConfig::default(), Box::new(freezer));
        mgr.on_activity_snapshot(ActivitySnapshot::default());
        let t0 = Instant::now();

        let x11_ctx = StashWindowContext {
            id: WindowId(10),
            app_id: "steam".to_owned(),
            is_wayland: false,
            client_pid: Some(4000),
            systemd_unit: Some("app-steam-4000.scope".to_owned()),
            live_windows_in_unit: 1,
            has_idle_inhibitor: false,
            is_being_captured: false,
            owns_selection: false,
            has_unsignaled_explicit_sync: false,
            has_active_child_workload: false,
        };
        let x11_dec = mgr.evaluate_window(&x11_ctx, t0);
        assert_eq!(
            x11_dec.state,
            StashSuspendState::StashedExempt,
            "XWayland windows must mirror StashedExempt so UI never shows misleading Suspended badge"
        );
        assert!(!x11_dec.set_wayland_suspended);

        let session_ctx = base_wayland_ctx(11, "app", 4001, "session-1.scope");
        let kylver_ctx = base_wayland_ctx(12, "app", 4002, "kylver.service");
        let no_unit_ctx = StashWindowContext {
            systemd_unit: None,
            ..base_wayland_ctx(13, "app", 4003, "")
        };

        for ctx in [&session_ctx, &kylver_ctx, &no_unit_ctx] {
            let dec = mgr.evaluate_window(ctx, t0);
            assert_eq!(dec.state, StashSuspendState::WaylandSuspended);
        }
        assert!(
            mgr.tick(
                t0 + Duration::from_secs(5),
                &[x11_ctx, session_ctx, kylver_ctx, no_unit_ctx]
            )
            .is_empty()
        );
        assert!(log.lock().expect("lock").frozen.is_empty());
    }

    #[test]
    fn multi_window_scope_holds_at_wayland_suspended_and_second_window_thaws_frozen_scope() {
        let (freezer, log) = MockUnitFreezer::new();
        let mut mgr = StashSuspendManager::new(StashConfig::default(), Box::new(freezer));
        mgr.on_activity_snapshot(ActivitySnapshot::default());
        let t0 = Instant::now();

        let mut multi_ctx = base_wayland_ctx(1, "firefox", 1001, "app-firefox-1001.scope");
        multi_ctx.live_windows_in_unit = 2;
        let _ = mgr.evaluate_window(&multi_ctx, t0);
        assert!(
            mgr.tick(
                t0 + Duration::from_secs(1),
                std::slice::from_ref(&multi_ctx)
            )
            .is_empty()
        );
        assert!(log.lock().expect("lock").frozen.is_empty());

        let single_ctx = base_wayland_ctx(2, "code", 1002, "app-code-1002.scope");
        let _ = mgr.evaluate_window(&single_ctx, t0);
        let transitions = mgr.tick(t0 + Duration::from_millis(300), &[single_ctx]);
        assert_eq!(
            transitions,
            vec![(WindowId(2), StashSuspendState::ProcessFrozen)]
        );

        let downgraded = mgr.thaw_unit_if_frozen("app-code-1002.scope");
        assert_eq!(downgraded, vec![WindowId(2)]);
        assert_eq!(
            mgr.window_state(WindowId(2)),
            Some(StashSuspendState::WaylandSuspended)
        );
        assert_eq!(
            log.lock().expect("lock").thawed,
            vec!["app-code-1002.scope".to_owned()]
        );
    }

    #[test]
    fn safety_guards_and_explicit_sync_deferral_avoid_busy_spin() {
        let (freezer, log) = MockUnitFreezer::new();
        let mut mgr = StashSuspendManager::new(StashConfig::default(), Box::new(freezer));
        let t0 = Instant::now();

        // 1. Shell-disconnect stale-snapshot fail-safe holds freeze until fresh snapshot arrives.
        let mut ctx = base_wayland_ctx(1, "gedit", 3001, "app-gedit-3001.scope");
        assert!(!mgr.is_activity_snapshot_fresh());
        let _ = mgr.evaluate_window(&ctx, t0);
        assert!(
            mgr.tick(t0 + Duration::from_secs(1), std::slice::from_ref(&ctx))
                .is_empty()
        );
        assert!(log.lock().expect("lock").frozen.is_empty());

        // 2. D-Bus service owner PID holds at WaylandSuspended.
        mgr.on_activity_snapshot(ActivitySnapshot {
            active_media_pids: Vec::new(),
            active_media_app_names: Vec::new(),
            dbus_service_pids: vec![3001],
        });
        let _ = mgr.evaluate_window(&ctx, t0);
        assert!(
            mgr.tick(t0 + Duration::from_secs(1), std::slice::from_ref(&ctx))
                .is_empty()
        );
        assert!(log.lock().expect("lock").frozen.is_empty());

        // 3. Terminals in never_freeze and active child workloads never freeze.
        mgr.on_activity_snapshot(ActivitySnapshot::default());
        let term_ctx = base_wayland_ctx(2, "foot", 3002, "app-foot-3002.scope");
        let _ = mgr.evaluate_window(&term_ctx, t0);
        assert!(
            mgr.tick(t0 + Duration::from_secs(1), std::slice::from_ref(&term_ctx))
                .is_empty()
        );

        let mut child_ctx = base_wayland_ctx(3, "builder", 3003, "app-builder-3003.scope");
        child_ctx.has_active_child_workload = true;
        let _ = mgr.evaluate_window(&child_ctx, t0);
        let t_child = t0 + Duration::from_millis(300);
        assert!(
            mgr.tick(t_child, std::slice::from_ref(&child_ctx))
                .is_empty()
        );
        assert_eq!(
            mgr.next_deadline(t_child),
            Some(Duration::from_millis(FREEZE_DEFER_POLL_MS)),
            "active child deferral must advance deadline by 50ms to prevent 100% CPU busy-spin"
        );

        // 4. Selection owner holds at WaylandSuspended.
        ctx.owns_selection = true;
        let _ = mgr.evaluate_window(&ctx, t0);
        assert!(
            mgr.tick(t0 + Duration::from_secs(1), std::slice::from_ref(&ctx))
                .is_empty()
        );

        // 5. Explicit-sync acquire unsignaled -> defers AND advances deadline by 50ms!
        ctx.owns_selection = false;
        ctx.has_unsignaled_explicit_sync = true;
        let _ = mgr.evaluate_window(&ctx, t0);
        let t_defer = t0 + Duration::from_millis(300);
        assert!(mgr.tick(t_defer, std::slice::from_ref(&ctx)).is_empty());
        assert!(log.lock().expect("lock").frozen.is_empty());
        assert!(
            mgr.next_deadline(t_defer)
                .is_some_and(|d| d >= Duration::from_millis(FREEZE_DEFER_POLL_MS)),
            "explicit-sync deferral must advance freeze_eligible_at by >= 50ms to avoid busy-spin"
        );
        assert!(!mgr.has_due_freeze(t_defer));

        // Explicit-sync acquire signals -> after 50ms poll window, freezes cleanly!
        ctx.has_unsignaled_explicit_sync = false;
        let transitions = mgr.tick(
            t_defer + Duration::from_millis(FREEZE_DEFER_POLL_MS),
            std::slice::from_ref(&ctx),
        );
        assert_eq!(
            transitions,
            vec![(WindowId(1), StashSuspendState::ProcessFrozen)]
        );
        assert_eq!(
            log.lock().expect("lock").frozen,
            vec!["app-gedit-3001.scope".to_owned()]
        );

        // 6. Shell disconnects -> new stashed window is held at WaylandSuspended again.
        mgr.on_shell_disconnected();
        assert!(!mgr.is_activity_snapshot_fresh());
        let ctx4 = base_wayland_ctx(4, "notes", 3004, "app-notes-3004.scope");
        let _ = mgr.evaluate_window(&ctx4, t0 + Duration::from_secs(2));
        assert!(
            mgr.tick(t0 + Duration::from_secs(5), &[ctx4]).is_empty(),
            "disconnected shell must hold all new FreezeUnit transitions"
        );
    }

    #[test]
    fn multiprocess_scope_matching_catches_helper_dbus_and_media_subprocesses() {
        let (freezer, log) = MockUnitFreezer::new();
        {
            let mut guard = log.lock().expect("lock");
            // Window runs in PID 6001, helper subprocess runs in PID 6099 — same isolated scope!
            guard
                .unit_by_pid
                .insert(6001, "app-electron-6001.scope".to_owned());
            guard
                .unit_by_pid
                .insert(6099, "app-electron-6001.scope".to_owned());
        }
        let mut mgr = StashSuspendManager::new(StashConfig::default(), Box::new(freezer));
        let t0 = Instant::now();
        let ctx = base_wayland_ctx(1, "discord", 6001, "app-electron-6001.scope");

        // Helper subprocess 6099 owns an SNI tray / paused MPRIS D-Bus name -> blocks FreezeUnit!
        mgr.on_activity_snapshot(ActivitySnapshot {
            active_media_pids: Vec::new(),
            active_media_app_names: Vec::new(),
            dbus_service_pids: vec![6099],
        });
        let dec = mgr.evaluate_window(&ctx, t0);
        assert_eq!(dec.state, StashSuspendState::WaylandSuspended);
        assert!(
            mgr.tick(t0 + Duration::from_secs(1), std::slice::from_ref(&ctx))
                .is_empty(),
            "D-Bus helper PID inside the same app-*.scope must prevent FreezeUnit"
        );
        assert!(log.lock().expect("lock").frozen.is_empty());

        // Helper subprocess 6099 plays audio (PipeWire sec_pid = 6099) -> StashedExempt!
        mgr.on_activity_snapshot(ActivitySnapshot {
            active_media_pids: vec![6099],
            active_media_app_names: Vec::new(),
            dbus_service_pids: vec![6099],
        });
        let dec = mgr.evaluate_window(&ctx, t0 + Duration::from_secs(2));
        assert_eq!(
            dec.state,
            StashSuspendState::StashedExempt,
            "active media helper PID inside the same app-*.scope must exempt the window"
        );
        assert!(!dec.set_wayland_suspended);
    }

    #[test]
    fn pidfd_unit_lookup_is_cached_and_invalidated_cleanly() {
        let (freezer, log) = MockUnitFreezer::new();
        let my_pid = std::process::id();
        log.lock()
            .expect("lock")
            .unit_by_pid
            .insert(my_pid, "app-self-1.scope".to_owned());
        let mut mgr = StashSuspendManager::new(StashConfig::default(), Box::new(freezer));
        let pidfd = open_pidfd(my_pid).expect("open self pidfd");

        assert_eq!(
            mgr.resolve_unit_for_pidfd_cached(pidfd.as_fd(), my_pid)
                .as_deref(),
            Some("app-self-1.scope")
        );
        assert_eq!(
            mgr.resolve_unit_for_pidfd_cached(pidfd.as_fd(), my_pid)
                .as_deref(),
            Some("app-self-1.scope")
        );
        assert_eq!(
            log.lock().expect("lock").resolve_calls,
            1,
            "second unit resolution for same PID must hit cache without extra D-Bus RPC"
        );

        mgr.invalidate_pid_cache(my_pid);
        assert_eq!(
            mgr.resolve_unit_for_pidfd_cached(pidfd.as_fd(), my_pid)
                .as_deref(),
            Some("app-self-1.scope")
        );
        assert_eq!(log.lock().expect("lock").resolve_calls, 2);
    }

    #[test]
    fn keep_active_exemptions_and_dynamic_activity_transitions_toggle_cleanly() {
        let (freezer, log) = MockUnitFreezer::new();
        let cfg = StashConfig {
            never_suspend: vec!["*.zoom.*".to_owned()],
            ..StashConfig::default()
        };
        let mut mgr = StashSuspendManager::new(cfg, Box::new(freezer));
        mgr.on_activity_snapshot(ActivitySnapshot::default());
        let t0 = Instant::now();

        let zoom_ctx = base_wayland_ctx(1, "us.zoom.Zoom", 5001, "app-zoom-5001.scope");
        let dec = mgr.evaluate_window(&zoom_ctx, t0);
        assert_eq!(dec.state, StashSuspendState::StashedExempt);
        assert!(!dec.set_wayland_suspended);

        let mut inhib_ctx = base_wayland_ctx(2, "mpv", 5002, "app-mpv-5002.scope");
        inhib_ctx.has_idle_inhibitor = true;
        let dec = mgr.evaluate_window(&inhib_ctx, t0);
        assert_eq!(dec.state, StashSuspendState::StashedExempt);
        assert!(!dec.set_wayland_suspended);

        let mut cap_ctx = base_wayland_ctx(3, "slides", 5003, "app-slides-5003.scope");
        cap_ctx.is_being_captured = true;
        let dec = mgr.evaluate_window(&cap_ctx, t0);
        assert_eq!(dec.state, StashSuspendState::StashedExempt);
        assert!(!dec.set_wayland_suspended);

        let media_ctx = base_wayland_ctx(4, "org.mozilla.firefox", 5004, "app-firefox-5004.scope");
        let dec = mgr.evaluate_window(&media_ctx, t0);
        assert_eq!(dec.state, StashSuspendState::WaylandSuspended);
        let transitions = mgr.tick(
            t0 + Duration::from_millis(300),
            std::slice::from_ref(&media_ctx),
        );
        assert_eq!(
            transitions,
            vec![(WindowId(4), StashSuspendState::ProcessFrozen)]
        );

        mgr.on_activity_snapshot(ActivitySnapshot {
            active_media_pids: vec![5004],
            active_media_app_names: Vec::new(),
            dbus_service_pids: Vec::new(),
        });
        let dec = mgr.evaluate_window(&media_ctx, t0 + Duration::from_millis(400));
        assert_eq!(dec.state, StashSuspendState::StashedExempt);
        assert!(!dec.set_wayland_suspended);
        assert_eq!(
            log.lock().expect("lock").thawed,
            vec!["app-firefox-5004.scope".to_owned()]
        );

        mgr.on_activity_snapshot(ActivitySnapshot::default());
        let t1 = t0 + Duration::from_secs(1);
        let dec = mgr.evaluate_window(&media_ctx, t1);
        assert_eq!(dec.state, StashSuspendState::WaylandSuspended);
        assert!(dec.set_wayland_suspended);
        let transitions = mgr.tick(t1 + Duration::from_millis(250), &[media_ctx]);
        assert_eq!(
            transitions,
            vec![(WindowId(4), StashSuspendState::ProcessFrozen)]
        );
        assert_eq!(log.lock().expect("lock").frozen.len(), 2);
    }

    #[test]
    fn workspace_config_toml_defaults_clamping_and_layered_merge() {
        assert_eq!(WorkspaceConfig::default().workspace_count, 5);
        assert_eq!(
            WorkspaceConfig::from_toml_str("")
                .expect("empty toml")
                .workspace_count,
            5
        );
        assert_eq!(
            WorkspaceConfig::from_toml_str("workspace_count = 0\n")
                .expect("low clamp")
                .workspace_count,
            1
        );
        assert_eq!(
            WorkspaceConfig::from_toml_str("workspace_count = 42\n")
                .expect("high clamp")
                .workspace_count,
            10
        );
        assert_eq!(
            WorkspaceConfig::from_toml_str("workspace_count = 8\n[bar]\nfloating = true\n")
                .expect("full shell.toml")
                .workspace_count,
            8
        );

        let dir = tempfile::tempdir().expect("tempdir");
        let sys = dir.path().join("sys-shell.toml");
        let user = dir.path().join("user-shell.toml");
        fs::write(&sys, "workspace_count = 4\n").expect("write sys");
        fs::write(&user, "workspace_count = 9\n").expect("write user");
        assert_eq!(
            WorkspaceConfig::load_layered(&[sys.clone(), user.clone()]).workspace_count,
            9
        );

        fs::write(&user, "workspace_count = \"bad\"\n").expect("write invalid user");
        assert_eq!(
            WorkspaceConfig::load_layered(&[sys, user]).workspace_count,
            4,
            "malformed user layer must preserve valid earlier layer"
        );
    }
}
