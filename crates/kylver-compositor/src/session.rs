//! Immutable session environment construction, synchronous/asynchronous activation environment
//! propagation (`systemd --user` and D-Bus), and zero-bash `kylver --session` login supervision.
//!
//! Rust 2024 marks `std::env::set_var` / `std::env::remove_var` as `unsafe`. Every helper in this
//! module keeps the compositor's own process environment immutable and passes [`SessionEnv`]
//! explicitly to child processes and external commands via `Command::envs(...)`.

use std::{
    collections::BTreeMap,
    io::{ErrorKind, Read},
    path::Path,
    process::{Child, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

use smithay::reexports::rustix::event::{PollFd, PollFlags, Timespec, poll as rustix_poll};
use tracing::{debug, info, warn};

use crate::signals::{ReceivedSignal, ShutdownSignalWatcher};

/// Canonical desktop identifier exported in `XDG_CURRENT_DESKTOP` and `XDG_SESSION_DESKTOP`.
pub const KYLVER_DESKTOP_NAME: &str = "kylver";

/// Session protocol type exported in `XDG_SESSION_TYPE`.
pub const KYLVER_SESSION_TYPE: &str = "wayland";

/// Hard timeout enforced per synchronous `systemctl` / `dbus-update-activation-environment` call
/// (`3 s`).
pub const SESSION_COMMAND_TIMEOUT: Duration = Duration::from_secs(3);

/// Environment variable keys synchronized at compositor startup and unset on clean session exit.
pub const SESSION_ENV_KEYS: &[&str] = &[
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "KYLVER_SOCKET",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_DESKTOP",
    "XDG_SESSION_TYPE",
    "XCURSOR_THEME",
    "XCURSOR_SIZE",
];

/// PAM / display-manager / TTY environment variables imported into `systemd --user` when
/// `kylver --session` delegates supervision to `kylver-session.target`.
pub const BOOTSTRAP_IMPORT_KEYS: &[&str] = &[
    "XDG_SEAT",
    "XDG_VTNR",
    "XDG_SESSION_ID",
    "XDG_SESSION_CLASS",
    "LANG",
    "PATH",
];

/// Primary systemd user target started by `kylver --session`.
pub const KYLVER_SESSION_TARGET: &str = "kylver-session.target";

/// Systemd user service unit for the `kylver` compositor.
pub const KYLVER_COMPOSITOR_SERVICE: &str = "kylver.service";

/// Systemd user service unit for the out-of-process `kylver-shell`.
pub const KYLVER_SHELL_SERVICE: &str = "kylver-shell.service";

/// Systemd user target managing XDG desktop autostart entries.
pub const XDG_DESKTOP_AUTOSTART_TARGET: &str = "xdg-desktop-autostart.target";

/// Systemd user targets stopped during `kylver --session` teardown.
pub const SESSION_TEARDOWN_TARGETS: &[&str] = &[
    KYLVER_SESSION_TARGET,
    "graphical-session.target",
    XDG_DESKTOP_AUTOSTART_TARGET,
];

/// Maximum bytes captured from a single helper command's stdout or stderr stream (`64 KiB`).
const MAX_COMMAND_OUTPUT_BYTES: u64 = 64 * 1024;

/// Polling granularity while waiting on a bounded child process.
const CHILD_POLL_STEP: Duration = Duration::from_millis(5);

/// Maximum time spent draining `stderr` after the direct child process has already exited, so a
/// daemonized grandchild (such as `gnome-keyring-daemon --start`) holding `stderr` open never
/// hangs or burns the full command timeout budget.
const POST_EXIT_STDERR_DRAIN_CAP: Duration = Duration::from_millis(100);

/// Number of initial polls tolerated while waiting for `kylver.service` to transition out of
/// `inactive` after `systemctl --user start --no-block kylver-session.target`.
const STARTUP_TRANSITION_GRACE_POLLS: u32 = 20;

/// Immutable, deterministically ordered set of session environment variables passed explicitly to
/// children (`kylver-shell`, XDG autostart apps) and activation helpers (`systemctl --user`,
/// `dbus-update-activation-environment`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionEnv {
    vars: BTreeMap<String, String>,
}

impl SessionEnv {
    /// Builds the authoritative startup environment for a running `kylver` compositor instance.
    ///
    /// Sets `XDG_CURRENT_DESKTOP="kylver"`, `XDG_SESSION_DESKTOP="kylver"`,
    /// `XDG_SESSION_TYPE="wayland"`, `WAYLAND_DISPLAY`, `KYLVER_SOCKET` (when provided),
    /// `XCURSOR_THEME`, and `XCURSOR_SIZE`, plus any validated `extra_env` pairs (such as
    /// `GNOME_KEYRING_CONTROL`, `GNOME_KEYRING_PID`, and `SSH_AUTH_SOCK`).
    ///
    /// Empty keys/values and `WAYLAND_SOCKET` are filtered out from `extra_env`, and core
    /// compositor keys always take precedence over `extra_env`.
    #[must_use]
    pub fn for_compositor(
        wayland_display: impl Into<String>,
        control_socket: Option<&Path>,
        cursor_theme: impl Into<String>,
        cursor_size: u32,
        extra_env: impl IntoIterator<Item = (String, String)>,
    ) -> Self {
        let mut vars = BTreeMap::new();

        for (key, value) in extra_env {
            let trimmed_key = key.trim();
            if trimmed_key.is_empty()
                || value.is_empty()
                || trimmed_key == "WAYLAND_SOCKET"
                || trimmed_key.contains('=')
            {
                continue;
            }
            vars.insert(trimmed_key.to_owned(), value);
        }

        let wayland_display = wayland_display.into();
        if !wayland_display.is_empty() {
            vars.insert("WAYLAND_DISPLAY".to_owned(), wayland_display);
        }

        if let Some(socket_path) = control_socket {
            let socket_str = socket_path.to_string_lossy();
            if !socket_str.is_empty() {
                vars.insert("KYLVER_SOCKET".to_owned(), socket_str.into_owned());
            }
        }

        let cursor_theme = cursor_theme.into();
        let effective_theme = if cursor_theme.trim().is_empty() {
            "default".to_owned()
        } else {
            cursor_theme
        };

        vars.insert(
            "XDG_CURRENT_DESKTOP".to_owned(),
            KYLVER_DESKTOP_NAME.to_owned(),
        );
        vars.insert(
            "XDG_SESSION_DESKTOP".to_owned(),
            KYLVER_DESKTOP_NAME.to_owned(),
        );
        vars.insert(
            "XDG_SESSION_TYPE".to_owned(),
            KYLVER_SESSION_TYPE.to_owned(),
        );
        vars.insert("XCURSOR_THEME".to_owned(), effective_theme);
        vars.insert("XCURSOR_SIZE".to_owned(), cursor_size.to_string());

        Self { vars }
    }

    /// Constructs a [`SessionEnv`] directly from key/value pairs (filtering out empty keys,
    /// empty values, keys containing `=`, and `WAYLAND_SOCKET`).
    #[must_use]
    pub fn from_pairs(pairs: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut vars = BTreeMap::new();
        for (key, value) in pairs {
            let trimmed_key = key.trim();
            if trimmed_key.is_empty()
                || value.is_empty()
                || trimmed_key == "WAYLAND_SOCKET"
                || trimmed_key.contains('=')
            {
                continue;
            }
            vars.insert(trimmed_key.to_owned(), value);
        }
        Self { vars }
    }

    /// Returns a cloned [`SessionEnv`] with one additional or replaced variable (immutable update).
    #[must_use]
    pub fn with_var(&self, key: impl Into<String>, value: impl Into<String>) -> Self {
        let mut next = self.clone();
        let key = key.into();
        let value = value.into();
        let trimmed_key = key.trim();
        if !trimmed_key.is_empty()
            && !value.is_empty()
            && trimmed_key != "WAYLAND_SOCKET"
            && !trimmed_key.contains('=')
        {
            next.vars.insert(trimmed_key.to_owned(), value);
        }
        next
    }

    /// Returns the underlying ordered environment map for `Command::envs(...)`.
    #[must_use]
    pub const fn as_map(&self) -> &BTreeMap<String, String> {
        &self.vars
    }

    /// Returns owned `(KEY, VALUE)` pairs in deterministic sorted key order.
    #[must_use]
    pub fn as_pairs(&self) -> Vec<(String, String)> {
        self.vars
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// Looks up a single variable value by key.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.vars.get(key).map(String::as_str)
    }

    /// Returns `true` if `key` is present in this environment.
    #[must_use]
    pub fn contains_key(&self, key: &str) -> bool {
        self.vars.contains_key(key)
    }

    /// Returns `true` when no environment variables are populated.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.vars.is_empty()
    }

    /// Returns the number of populated environment variables.
    #[must_use]
    pub fn len(&self) -> usize {
        self.vars.len()
    }
}

/// Result returned by [`CommandRunner::run_with_timeout`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    /// Exit status code (`0` on success), or `None` if terminated by signal / timeout.
    pub status_code: Option<i32>,
    /// Captured UTF-8 stdout (bounded to `64 KiB`).
    pub stdout: String,
    /// Captured UTF-8 stderr (bounded to `64 KiB`).
    pub stderr: String,
    /// `true` if the command exceeded its timeout and was terminated.
    pub timed_out: bool,
}

impl CommandOutput {
    /// Returns `true` if the command finished within the timeout with exit code `0`.
    #[must_use]
    pub const fn success(&self) -> bool {
        !self.timed_out && matches!(self.status_code, Some(0))
    }
}

/// Injectable subprocess runner for session helper binaries (`systemctl`,
/// `dbus-update-activation-environment`, `gnome-keyring-daemon`).
pub trait CommandRunner: Send + Sync {
    /// Runs `program` synchronously with `args` and `envs`, terminating and reaping it if it does
    /// not finish within `timeout`.
    ///
    /// # Errors
    /// Returns an `io::Error` if spawning `program` fails (for example `ErrorKind::NotFound`).
    fn run_with_timeout(
        &self,
        program: &str,
        args: &[&str],
        envs: &BTreeMap<String, String>,
        timeout: Duration,
    ) -> std::io::Result<CommandOutput>;

    /// Spawns `program` with `args` and `envs` without blocking the caller.
    ///
    /// # Errors
    /// Returns an `io::Error` if spawning `program` fails.
    fn spawn_detached(
        &self,
        program: &str,
        args: &[&str],
        envs: &BTreeMap<String, String>,
    ) -> std::io::Result<()>;
}

/// Production [`CommandRunner`] backed by `std::process::Command`.
///
/// Explicitly strips `WAYLAND_SOCKET` from child environments, drains stdout/stderr concurrently
/// to avoid pipe deadlocks, enforces hard timeouts, and reaps terminated processes so no zombies
/// accumulate.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemCommandRunner;

impl CommandRunner for SystemCommandRunner {
    fn run_with_timeout(
        &self,
        program: &str,
        args: &[&str],
        envs: &BTreeMap<String, String>,
        timeout: Duration,
    ) -> std::io::Result<CommandOutput> {
        let mut child = crate::rlimit::command(program)
            .args(args)
            .envs(envs)
            .env_remove("WAYLAND_SOCKET")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let stdout_rx = child.stdout.take().map(|out| {
            let (tx, rx) = mpsc::channel();
            let _ = std::thread::Builder::new()
                .name("kylver-cmd-stdout".to_owned())
                .spawn(move || {
                    let mut buf = Vec::new();
                    let _ = out.take(MAX_COMMAND_OUTPUT_BYTES).read_to_end(&mut buf);
                    let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
                });
            rx
        });
        let stderr_rx = child.stderr.take().map(|err| {
            let (tx, rx) = mpsc::channel();
            let _ = std::thread::Builder::new()
                .name("kylver-cmd-stderr".to_owned())
                .spawn(move || {
                    let mut buf = Vec::new();
                    let _ = err.take(MAX_COMMAND_OUTPUT_BYTES).read_to_end(&mut buf);
                    let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
                });
            rx
        });

        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = child.try_wait()? {
                let stdout_wait = deadline.saturating_duration_since(Instant::now());
                let stdout = stdout_rx
                    .and_then(|rx| rx.recv_timeout(stdout_wait).ok())
                    .unwrap_or_default();
                let stderr_wait = deadline
                    .saturating_duration_since(Instant::now())
                    .min(POST_EXIT_STDERR_DRAIN_CAP);
                let stderr = stderr_rx
                    .and_then(|rx| rx.recv_timeout(stderr_wait).ok())
                    .unwrap_or_default();
                return Ok(CommandOutput {
                    status_code: status.code(),
                    stdout,
                    stderr,
                    timed_out: false,
                });
            }

            let now = Instant::now();
            if now >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(CommandOutput {
                    status_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    timed_out: true,
                });
            }

            std::thread::sleep((deadline - now).min(CHILD_POLL_STEP));
        }
    }

    fn spawn_detached(
        &self,
        program: &str,
        args: &[&str],
        envs: &BTreeMap<String, String>,
    ) -> std::io::Result<()> {
        let child = crate::rlimit::command(program)
            .args(args)
            .envs(envs)
            .env_remove("WAYLAND_SOCKET")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;

        let label = program.to_owned();
        let _ = std::thread::Builder::new()
            .name(format!("kylver-reap-{label}"))
            .spawn(move || reap_with_timeout(child, &label, SESSION_COMMAND_TIMEOUT));

        Ok(())
    }
}

fn reap_with_timeout(mut child: Child, label: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    debug!(
                        program = label,
                        timeout_secs = timeout.as_secs(),
                        "background session helper timed out; terminating"
                    );
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
                std::thread::sleep((deadline - now).min(CHILD_POLL_STEP));
            }
            Err(err) => {
                debug!(program = label, error = %err, "failed to poll background session helper");
                return;
            }
        }
    }
}

/// Summary returned by [`SessionEnvSync::publish_startup`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionPublishReport {
    /// Whether `systemctl --user set-environment` succeeded.
    pub systemd_updated: bool,
    /// Whether `dbus-update-activation-environment` succeeded.
    pub dbus_updated: bool,
}

/// Synchronizes Kylver's session variables with `systemd --user` and D-Bus activation.
#[derive(Debug, Clone)]
pub struct SessionEnvSync<R = SystemCommandRunner> {
    runner: R,
    timeout: Duration,
}

impl Default for SessionEnvSync<SystemCommandRunner> {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionEnvSync<SystemCommandRunner> {
    /// Creates a [`SessionEnvSync`] using [`SystemCommandRunner`] and [`SESSION_COMMAND_TIMEOUT`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            runner: SystemCommandRunner,
            timeout: SESSION_COMMAND_TIMEOUT,
        }
    }
}

impl<R: CommandRunner> SessionEnvSync<R> {
    /// Creates a [`SessionEnvSync`] backed by a custom [`CommandRunner`] (for hermetic tests).
    #[must_use]
    pub const fn with_runner(runner: R) -> Self {
        Self {
            runner,
            timeout: SESSION_COMMAND_TIMEOUT,
        }
    }

    /// Overrides the per-command timeout used by synchronous sync calls.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Returns a reference to the underlying [`CommandRunner`].
    #[must_use]
    pub const fn runner(&self) -> &R {
        &self.runner
    }

    /// Synchronously publishes `env` to `systemd --user` and D-Bus activation with a bounded
    /// per-command timeout (`3 s` by default).
    ///
    /// MUST be called **before** `SdNotifyGuard::notify_ready` so dependent units such as
    /// `kylver-shell.service` (`ConditionEnvironment=WAYLAND_DISPLAY`) observe `WAYLAND_DISPLAY`,
    /// `KYLVER_SOCKET`, and `XDG_CURRENT_DESKTOP` immediately.
    pub fn publish_startup(&self, env: &SessionEnv) -> SessionPublishReport {
        if env.is_empty() {
            return SessionPublishReport::default();
        }

        let ordered_keys = ordered_publish_keys(env);
        let assignments: Vec<String> = ordered_keys
            .iter()
            .filter_map(|key| env.get(key).map(|val| format!("{key}={val}")))
            .collect();

        let mut systemd_args = Vec::with_capacity(2 + assignments.len());
        systemd_args.push("--user");
        systemd_args.push("set-environment");
        for assignment in &assignments {
            systemd_args.push(assignment.as_str());
        }

        let systemd_updated = match self.runner.run_with_timeout(
            "systemctl",
            &systemd_args,
            &BTreeMap::new(),
            self.timeout,
        ) {
            Ok(out) if out.success() => true,
            Ok(out) if out.timed_out => {
                warn!(
                    timeout_secs = self.timeout.as_secs(),
                    "systemctl --user set-environment timed out"
                );
                false
            }
            Ok(out) => {
                debug!(
                    status = ?out.status_code,
                    stderr = %out.stderr.trim(),
                    "systemctl --user set-environment unavailable or failed"
                );
                false
            }
            Err(err) => {
                debug!(error = %err, "systemctl unavailable during startup env sync");
                false
            }
        };

        let mut dbus_args = Vec::with_capacity(1 + ordered_keys.len());
        if systemd_updated {
            dbus_args.push("--systemd");
        }
        for key in &ordered_keys {
            dbus_args.push(key.as_str());
        }

        let dbus_updated = match self.runner.run_with_timeout(
            "dbus-update-activation-environment",
            &dbus_args,
            env.as_map(),
            self.timeout,
        ) {
            Ok(out) if out.success() => true,
            Ok(out) if out.timed_out => {
                warn!(
                    timeout_secs = self.timeout.as_secs(),
                    "dbus-update-activation-environment timed out"
                );
                false
            }
            Ok(out) => {
                debug!(
                    status = ?out.status_code,
                    stderr = %out.stderr.trim(),
                    "dbus-update-activation-environment exited non-zero"
                );
                false
            }
            Err(err) => {
                debug!(
                    error = %err,
                    "dbus-update-activation-environment unavailable during startup env sync"
                );
                false
            }
        };

        SessionPublishReport {
            systemd_updated,
            dbus_updated,
        }
    }

    /// Asynchronously publishes `DISPLAY=<display>` to `systemd --user` and D-Bus activation once
    /// `XWaylandEvent::Ready` fires, without blocking the compositor event loop.
    pub fn publish_xwayland_display(&self, display: &str) {
        let trimmed = display.trim();
        if trimmed.is_empty() {
            return;
        }

        let mut envs = BTreeMap::new();
        envs.insert("DISPLAY".to_owned(), trimmed.to_owned());

        let assignment = format!("DISPLAY={trimmed}");
        if let Err(err) = self.runner.spawn_detached(
            "systemctl",
            &["--user", "set-environment", assignment.as_str()],
            &BTreeMap::new(),
        ) {
            debug!(
                display = trimmed,
                error = %err,
                "failed to spawn systemctl --user set-environment for XWayland DISPLAY"
            );
        }

        if let Err(err) = self.runner.spawn_detached(
            "dbus-update-activation-environment",
            &["--systemd", "DISPLAY"],
            &envs,
        ) {
            debug!(
                display = trimmed,
                error = %err,
                "failed to spawn dbus-update-activation-environment for XWayland DISPLAY"
            );
        }
    }

    /// Unsets all [`SESSION_ENV_KEYS`] in `systemd --user` on clean compositor or session exit.
    ///
    /// Returns `true` if `systemctl --user unset-environment` succeeded.
    pub fn unset_session_env(&self) -> bool {
        let mut args = Vec::with_capacity(2 + SESSION_ENV_KEYS.len());
        args.push("--user");
        args.push("unset-environment");
        args.extend_from_slice(SESSION_ENV_KEYS);

        match self
            .runner
            .run_with_timeout("systemctl", &args, &BTreeMap::new(), self.timeout)
        {
            Ok(out) if out.success() => true,
            Ok(out) if out.timed_out => {
                warn!(
                    timeout_secs = self.timeout.as_secs(),
                    "systemctl --user unset-environment timed out"
                );
                false
            }
            Ok(out) => {
                debug!(
                    status = ?out.status_code,
                    stderr = %out.stderr.trim(),
                    "systemctl --user unset-environment exited non-zero"
                );
                false
            }
            Err(err) => {
                debug!(error = %err, "systemctl unavailable during session env teardown");
                false
            }
        }
    }

    /// Returns `true` when `xdg-desktop-autostart.target` is active, activating, or reloading
    /// under `systemd --user` (indicating systemd is already managing XDG autostart entries).
    #[must_use]
    pub fn is_systemd_autostart_active(&self) -> bool {
        match self.runner.run_with_timeout(
            "systemctl",
            &[
                "--user",
                "show",
                "-p",
                "ActiveState",
                "--value",
                XDG_DESKTOP_AUTOSTART_TARGET,
            ],
            &BTreeMap::new(),
            self.timeout,
        ) {
            Ok(out) if out.success() => {
                matches!(out.stdout.trim(), "active" | "activating" | "reloading")
            }
            _ => false,
        }
    }
}

/// Returns keys from `env` in stable publish order: [`SESSION_ENV_KEYS`] present in `env` first,
/// followed by any extra keys (e.g. keyring exports) in sorted `BTreeMap` order.
fn ordered_publish_keys(env: &SessionEnv) -> Vec<String> {
    let mut keys = Vec::with_capacity(env.len());
    for &core_key in SESSION_ENV_KEYS {
        if env.contains_key(core_key) {
            keys.push(core_key.to_owned());
        }
    }
    for key in env.as_map().keys() {
        if !SESSION_ENV_KEYS.contains(&key.as_str()) {
            keys.push(key.clone());
        }
    }
    keys
}

/// Result of running `kylver --session` bootstrap via [`run_session_entry`] or
/// [`SessionSupervisorBootstrap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEntryAction {
    /// `systemd --user` supervised `kylver-session.target` to completion and teardown has finished;
    /// the `kylver --session` launcher process should exit with status `0`.
    ManagedSessionCompleted,
    /// `systemd --user` supervision is disabled (`--no-systemd`) or `kylver.service` is not
    /// available; `kylver` should run the compositor directly in-process in standalone mode.
    RunInProcess,
}

/// Configuration for [`SessionSupervisorBootstrap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionBootstrapConfig {
    /// Whether `systemd --user` supervision may be used (`false` when `--no-systemd` is passed).
    pub allow_systemd: bool,
    /// Interval between `systemctl --user show kylver.service` liveness polls.
    pub poll_interval: Duration,
    /// Hard per-command timeout for `systemctl` calls.
    pub command_timeout: Duration,
}

impl Default for SessionBootstrapConfig {
    fn default() -> Self {
        Self {
            allow_systemd: true,
            poll_interval: Duration::from_millis(250),
            command_timeout: SESSION_COMMAND_TIMEOUT,
        }
    }
}

/// Zero-bash `kylver --session` login entrypoint supervisor.
///
/// When `systemd --user` is reachable and `kylver.service` is installed (and `--no-systemd` was
/// not passed), imports PAM/TTY session variables, resets failed state, starts
/// `kylver-session.target`, monitors `kylver.service` while watching POSIX shutdown signals, and
/// guarantees session target teardown + environment cleanup on exit. Otherwise returns
/// [`SessionEntryAction::RunInProcess`] so `kylver` runs standalone in-process.
#[derive(Debug, Clone)]
pub struct SessionSupervisorBootstrap<R = SystemCommandRunner> {
    config: SessionBootstrapConfig,
    runner: R,
}

impl SessionSupervisorBootstrap<SystemCommandRunner> {
    /// Creates a [`SessionSupervisorBootstrap`] backed by [`SystemCommandRunner`].
    #[must_use]
    pub const fn new(config: SessionBootstrapConfig) -> Self {
        Self {
            config,
            runner: SystemCommandRunner,
        }
    }
}

impl<R: CommandRunner> SessionSupervisorBootstrap<R> {
    /// Creates a [`SessionSupervisorBootstrap`] with an injected [`CommandRunner`].
    #[must_use]
    pub const fn with_runner(config: SessionBootstrapConfig, runner: R) -> Self {
        Self { config, runner }
    }

    /// Returns `true` if `systemd --user` is active/reachable AND `kylver.service` is installed
    /// (`systemctl --user cat kylver.service` exits `0`).
    #[must_use]
    pub fn is_systemd_session_available(&self) -> bool {
        match self.runner.run_with_timeout(
            "systemctl",
            &["--user", "cat", KYLVER_COMPOSITOR_SERVICE],
            &BTreeMap::new(),
            self.config.command_timeout,
        ) {
            Ok(out) => out.success(),
            Err(err) => {
                debug!(
                    error = %err,
                    "systemd --user / kylver.service unavailable; falling back to in-process mode"
                );
                false
            }
        }
    }

    /// Executes the `kylver --session` bootstrap decision and supervision loop using the supplied
    /// `inherited_env` snapshot (typically captured from PAM/DM/TTY environment variables) and
    /// optional [`ShutdownSignalWatcher`].
    ///
    /// # Errors
    /// Returns an error if `kylver-session.target` is selected for systemd supervision but
    /// `systemctl --user start` fails to enqueue the target (teardown is still performed before
    /// returning the error).
    pub fn run_with_env_and_signals(
        &self,
        inherited_env: &BTreeMap<String, String>,
        signals: Option<&ShutdownSignalWatcher>,
    ) -> anyhow::Result<SessionEntryAction> {
        if !self.config.allow_systemd {
            info!("--no-systemd requested; running kylver session in-process");
            return Ok(SessionEntryAction::RunInProcess);
        }

        if !self.is_systemd_session_available() {
            info!(
                "systemd --user or kylver.service unavailable; running kylver session in-process"
            );
            return Ok(SessionEntryAction::RunInProcess);
        }

        self.import_bootstrap_environment(inherited_env);
        self.reset_failed_units();

        let start_out = self.runner.run_with_timeout(
            "systemctl",
            &["--user", "start", "--no-block", KYLVER_SESSION_TARGET],
            &BTreeMap::new(),
            self.config.command_timeout,
        );

        let started_ok = match start_out {
            Ok(out) if out.success() => true,
            Ok(out) => {
                warn!(
                    status = ?out.status_code,
                    timed_out = out.timed_out,
                    stderr = %out.stderr.trim(),
                    "failed to start kylver-session.target"
                );
                false
            }
            Err(err) => {
                warn!(error = %err, "failed to invoke systemctl --user start");
                false
            }
        };

        if !started_ok {
            self.teardown_systemd_session();
            anyhow::bail!("failed to start {KYLVER_SESSION_TARGET} via systemd --user");
        }

        info!(
            target = KYLVER_SESSION_TARGET,
            "started systemd user session; monitoring {KYLVER_COMPOSITOR_SERVICE}"
        );
        self.wait_for_service_exit(signals);
        self.teardown_systemd_session();
        Ok(SessionEntryAction::ManagedSessionCompleted)
    }

    fn import_bootstrap_environment(&self, inherited_env: &BTreeMap<String, String>) {
        let mut assignments = Vec::with_capacity(BOOTSTRAP_IMPORT_KEYS.len() + 3);
        for &key in BOOTSTRAP_IMPORT_KEYS {
            if let Some(value) = inherited_env.get(key).filter(|v| !v.is_empty()) {
                assignments.push(format!("{key}={value}"));
            }
        }
        assignments.push(format!("XDG_CURRENT_DESKTOP={KYLVER_DESKTOP_NAME}"));
        assignments.push(format!("XDG_SESSION_DESKTOP={KYLVER_DESKTOP_NAME}"));
        assignments.push(format!("XDG_SESSION_TYPE={KYLVER_SESSION_TYPE}"));

        let mut args = Vec::with_capacity(2 + assignments.len());
        args.push("--user");
        args.push("set-environment");
        for assignment in &assignments {
            args.push(assignment.as_str());
        }

        match self.runner.run_with_timeout(
            "systemctl",
            &args,
            &BTreeMap::new(),
            self.config.command_timeout,
        ) {
            Ok(out) if out.success() => {}
            Ok(out) => {
                warn!(
                    status = ?out.status_code,
                    timed_out = out.timed_out,
                    stderr = %out.stderr.trim(),
                    "systemctl --user set-environment during session bootstrap returned non-zero"
                );
            }
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to import bootstrap environment into systemd --user"
                );
            }
        }
    }

    fn reset_failed_units(&self) {
        let _ = self.runner.run_with_timeout(
            "systemctl",
            &[
                "--user",
                "reset-failed",
                KYLVER_COMPOSITOR_SERVICE,
                KYLVER_SHELL_SERVICE,
            ],
            &BTreeMap::new(),
            self.config.command_timeout,
        );
    }

    fn wait_for_service_exit(&self, signals: Option<&ShutdownSignalWatcher>) {
        let mut seen_started = false;
        let mut startup_polls: u32 = 0;

        loop {
            if let Some(sig) = signals.and_then(ShutdownSignalWatcher::drain_signal) {
                info!(signal = %sig, "received shutdown signal during managed session; stopping target");
                return;
            }

            match self.query_compositor_active_state() {
                ServiceLifecycleState::Active => {
                    seen_started = true;
                }
                ServiceLifecycleState::Failed => {
                    warn!("{KYLVER_COMPOSITOR_SERVICE} entered failed state; tearing down session");
                    return;
                }
                ServiceLifecycleState::Deactivating => {
                    info!("{KYLVER_COMPOSITOR_SERVICE} is stopping; tearing down session");
                    return;
                }
                ServiceLifecycleState::Inactive => {
                    startup_polls = startup_polls.saturating_add(1);
                    if seen_started || startup_polls >= STARTUP_TRANSITION_GRACE_POLLS {
                        info!("{KYLVER_COMPOSITOR_SERVICE} exited; tearing down session");
                        return;
                    }
                }
                ServiceLifecycleState::Unknown => {
                    warn!(
                        "lost contact with systemd --user while monitoring {KYLVER_COMPOSITOR_SERVICE}"
                    );
                    return;
                }
            }

            if let Some(sig) = wait_for_signal_or_interval(signals, self.config.poll_interval) {
                info!(signal = %sig, "received shutdown signal during managed session; stopping target");
                return;
            }
        }
    }

    fn query_compositor_active_state(&self) -> ServiceLifecycleState {
        let Ok(out) = self.runner.run_with_timeout(
            "systemctl",
            &[
                "--user",
                "show",
                "-p",
                "ActiveState",
                "--value",
                KYLVER_COMPOSITOR_SERVICE,
            ],
            &BTreeMap::new(),
            self.config.command_timeout,
        ) else {
            return ServiceLifecycleState::Unknown;
        };

        if !out.success() {
            return ServiceLifecycleState::Unknown;
        }

        match out.stdout.trim() {
            "active" | "activating" | "reloading" => ServiceLifecycleState::Active,
            "deactivating" => ServiceLifecycleState::Deactivating,
            "failed" => ServiceLifecycleState::Failed,
            "inactive" => ServiceLifecycleState::Inactive,
            _ => ServiceLifecycleState::Unknown,
        }
    }

    fn teardown_systemd_session(&self) {
        let mut stop_args = Vec::with_capacity(2 + SESSION_TEARDOWN_TARGETS.len());
        stop_args.push("--user");
        stop_args.push("stop");
        stop_args.extend_from_slice(SESSION_TEARDOWN_TARGETS);

        if let Err(err) = self.runner.run_with_timeout(
            "systemctl",
            &stop_args,
            &BTreeMap::new(),
            self.config.command_timeout,
        ) {
            debug!(error = %err, "systemctl --user stop failed during session teardown");
        }

        let sync =
            SessionEnvSync::with_runner(&self.runner).with_timeout(self.config.command_timeout);
        let _ = sync.unset_session_env();
    }
}

impl<R: CommandRunner> CommandRunner for &R {
    fn run_with_timeout(
        &self,
        program: &str,
        args: &[&str],
        envs: &BTreeMap<String, String>,
        timeout: Duration,
    ) -> std::io::Result<CommandOutput> {
        (*self).run_with_timeout(program, args, envs, timeout)
    }

    fn spawn_detached(
        &self,
        program: &str,
        args: &[&str],
        envs: &BTreeMap<String, String>,
    ) -> std::io::Result<()> {
        (*self).spawn_detached(program, args, envs)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServiceLifecycleState {
    Active,
    Deactivating,
    Inactive,
    Failed,
    Unknown,
}

fn wait_for_signal_or_interval(
    signals: Option<&ShutdownSignalWatcher>,
    interval: Duration,
) -> Option<ReceivedSignal> {
    if let Some(watcher) = signals {
        if let Some(sig) = watcher.drain_signal() {
            return Some(sig);
        }
        if interval.is_zero() {
            return None;
        }
        if let Ok(fd) = watcher.poll_fd() {
            let mut poll_fds = [PollFd::new(&fd, PollFlags::IN)];
            let ts = Timespec {
                tv_sec: i64::try_from(interval.as_secs()).unwrap_or(i64::MAX),
                tv_nsec: i64::from(interval.subsec_nanos()),
            };
            match rustix_poll(&mut poll_fds, Some(&ts)) {
                Ok(_) => return watcher.drain_signal(),
                Err(err) if std::io::Error::from(err).kind() == ErrorKind::Interrupted => {
                    return watcher.drain_signal();
                }
                Err(_) => {}
            }
        }
    }

    if !interval.is_zero() {
        std::thread::sleep(interval);
    }
    signals.and_then(ShutdownSignalWatcher::drain_signal)
}

/// Captures [`BOOTSTRAP_IMPORT_KEYS`] from the current process environment without mutating it.
#[must_use]
pub fn capture_bootstrap_env_from_process() -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for &key in BOOTSTRAP_IMPORT_KEYS {
        if let Ok(val) = std::env::var(key)
            && !val.is_empty()
        {
            env.insert(key.to_owned(), val);
        }
    }
    env
}

/// Top-level entrypoint backing `kylver --session`.
///
/// Inspects whether `systemd --user` and `kylver.service` are available (unless `allow_systemd`
/// is `false`), supervises `kylver-session.target` if available, or returns
/// [`SessionEntryAction::RunInProcess`] for standalone in-process execution.
///
/// # Errors
/// Returns an error if `kylver-session.target` is selected for systemd supervision but cannot be
/// started.
pub fn run_session_entry(
    allow_systemd: bool,
    signals: Option<&ShutdownSignalWatcher>,
) -> anyhow::Result<SessionEntryAction> {
    let bootstrap = SessionSupervisorBootstrap::new(SessionBootstrapConfig {
        allow_systemd,
        ..SessionBootstrapConfig::default()
    });
    let inherited = capture_bootstrap_env_from_process();
    bootstrap.run_with_env_and_signals(&inherited, signals)
}

#[cfg(test)]
mod tests {
    use std::{
        collections::{BTreeMap, VecDeque},
        path::Path,
        sync::Mutex,
        time::Duration,
    };

    use super::{
        CommandOutput, CommandRunner, KYLVER_COMPOSITOR_SERVICE, KYLVER_SESSION_TARGET,
        SESSION_COMMAND_TIMEOUT, SESSION_ENV_KEYS, SessionBootstrapConfig, SessionEntryAction,
        SessionEnv, SessionEnvSync, SessionSupervisorBootstrap, SystemCommandRunner,
    };

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct RecordedCall {
        kind: &'static str,
        program: String,
        args: Vec<String>,
        envs: BTreeMap<String, String>,
        timeout: Option<Duration>,
    }

    #[derive(Debug, Default)]
    struct MockRunner {
        calls: Mutex<Vec<RecordedCall>>,
        responses: Mutex<VecDeque<std::io::Result<CommandOutput>>>,
    }

    impl MockRunner {
        fn with_responses(
            responses: impl IntoIterator<Item = std::io::Result<CommandOutput>>,
        ) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                responses: Mutex::new(responses.into_iter().collect()),
            }
        }

        fn calls(&self) -> Vec<RecordedCall> {
            self.calls.lock().expect("lock mock calls").clone()
        }
    }

    fn ok_out(stdout: &str) -> std::io::Result<CommandOutput> {
        Ok(CommandOutput {
            status_code: Some(0),
            stdout: stdout.to_owned(),
            stderr: String::new(),
            timed_out: false,
        })
    }

    fn fail_out(code: i32, stderr: &str) -> std::io::Result<CommandOutput> {
        Ok(CommandOutput {
            status_code: Some(code),
            stdout: String::new(),
            stderr: stderr.to_owned(),
            timed_out: false,
        })
    }

    impl CommandRunner for MockRunner {
        fn run_with_timeout(
            &self,
            program: &str,
            args: &[&str],
            envs: &BTreeMap<String, String>,
            timeout: Duration,
        ) -> std::io::Result<CommandOutput> {
            self.calls
                .lock()
                .expect("lock mock calls")
                .push(RecordedCall {
                    kind: "sync",
                    program: program.to_owned(),
                    args: args.iter().map(|s| (*s).to_owned()).collect(),
                    envs: envs.clone(),
                    timeout: Some(timeout),
                });
            self.responses
                .lock()
                .expect("lock mock responses")
                .pop_front()
                .unwrap_or_else(|| ok_out(""))
        }

        fn spawn_detached(
            &self,
            program: &str,
            args: &[&str],
            envs: &BTreeMap<String, String>,
        ) -> std::io::Result<()> {
            self.calls
                .lock()
                .expect("lock mock calls")
                .push(RecordedCall {
                    kind: "detached",
                    program: program.to_owned(),
                    args: args.iter().map(|s| (*s).to_owned()).collect(),
                    envs: envs.clone(),
                    timeout: None,
                });
            Ok(())
        }
    }

    #[test]
    fn session_env_builds_immutable_map_and_protects_core_keys() {
        let env = SessionEnv::for_compositor(
            "wayland-1",
            Some(Path::new("/run/user/1000/kylver.sock")),
            "Adwaita",
            24,
            [
                (
                    "GNOME_KEYRING_CONTROL".to_owned(),
                    "/run/user/1000/keyring".to_owned(),
                ),
                (
                    "SSH_AUTH_SOCK".to_owned(),
                    "/run/user/1000/keyring/ssh".to_owned(),
                ),
                ("WAYLAND_SOCKET".to_owned(), "99".to_owned()),
                ("XDG_CURRENT_DESKTOP".to_owned(), "GNOME".to_owned()),
            ],
        );

        assert_eq!(env.get("WAYLAND_DISPLAY"), Some("wayland-1"));
        assert_eq!(env.get("KYLVER_SOCKET"), Some("/run/user/1000/kylver.sock"));
        assert_eq!(env.get("XDG_CURRENT_DESKTOP"), Some("kylver"));
        assert_eq!(env.get("XDG_SESSION_DESKTOP"), Some("kylver"));
        assert_eq!(env.get("XDG_SESSION_TYPE"), Some("wayland"));
        assert_eq!(env.get("XCURSOR_THEME"), Some("Adwaita"));
        assert_eq!(env.get("XCURSOR_SIZE"), Some("24"));
        assert_eq!(
            env.get("GNOME_KEYRING_CONTROL"),
            Some("/run/user/1000/keyring")
        );
        assert_eq!(env.get("SSH_AUTH_SOCK"), Some("/run/user/1000/keyring/ssh"));
        assert_eq!(
            env.get("WAYLAND_SOCKET"),
            None,
            "WAYLAND_SOCKET must never be leaked into SessionEnv"
        );

        let pairs = env.as_pairs();
        assert_eq!(pairs.len(), env.len());
        assert!(pairs.contains(&("XDG_CURRENT_DESKTOP".to_owned(), "kylver".to_owned())));
        assert!(pairs.contains(&("WAYLAND_DISPLAY".to_owned(), "wayland-1".to_owned())));
    }

    #[test]
    fn publish_startup_and_unset_emit_expected_commands_and_timeouts() {
        let runner = MockRunner::with_responses([ok_out(""), ok_out(""), ok_out("")]);
        let sync = SessionEnvSync::with_runner(runner);
        let env = SessionEnv::for_compositor(
            "wayland-2",
            Some(Path::new("/run/user/1000/kylver.sock")),
            "default",
            24,
            [(
                "GNOME_KEYRING_CONTROL".to_owned(),
                "/run/user/1000/keyring".to_owned(),
            )],
        );

        let report = sync.publish_startup(&env);
        assert!(report.systemd_updated);
        assert!(report.dbus_updated);

        sync.publish_xwayland_display(":1");
        assert!(sync.unset_session_env());

        let calls = sync.runner().calls();
        assert_eq!(calls.len(), 5);

        // 1. systemctl --user set-environment ...
        assert_eq!(calls[0].kind, "sync");
        assert_eq!(calls[0].program, "systemctl");
        assert_eq!(calls[0].timeout, Some(SESSION_COMMAND_TIMEOUT));
        assert_eq!(&calls[0].args[..2], &["--user", "set-environment"]);
        assert!(
            calls[0]
                .args
                .contains(&"WAYLAND_DISPLAY=wayland-2".to_owned())
        );
        assert!(
            calls[0]
                .args
                .contains(&"KYLVER_SOCKET=/run/user/1000/kylver.sock".to_owned())
        );
        assert!(
            calls[0]
                .args
                .contains(&"XDG_CURRENT_DESKTOP=kylver".to_owned())
        );
        assert!(
            calls[0]
                .args
                .contains(&"XDG_SESSION_DESKTOP=kylver".to_owned())
        );
        assert!(
            calls[0]
                .args
                .contains(&"XDG_SESSION_TYPE=wayland".to_owned())
        );
        assert!(
            calls[0]
                .args
                .contains(&"GNOME_KEYRING_CONTROL=/run/user/1000/keyring".to_owned())
        );

        // 2. dbus-update-activation-environment --systemd <KEYS...> with env map passed directly
        assert_eq!(calls[1].kind, "sync");
        assert_eq!(calls[1].program, "dbus-update-activation-environment");
        assert_eq!(calls[1].timeout, Some(SESSION_COMMAND_TIMEOUT));
        assert_eq!(calls[1].args[0], "--systemd");
        assert!(calls[1].args.contains(&"WAYLAND_DISPLAY".to_owned()));
        assert!(calls[1].args.contains(&"KYLVER_SOCKET".to_owned()));
        assert!(calls[1].args.contains(&"XDG_CURRENT_DESKTOP".to_owned()));
        assert_eq!(
            calls[1].envs.get("WAYLAND_DISPLAY").map(String::as_str),
            Some("wayland-2")
        );
        assert_eq!(
            calls[1].envs.get("XDG_CURRENT_DESKTOP").map(String::as_str),
            Some("kylver")
        );

        // 3 & 4. Async XWayland DISPLAY updates
        assert_eq!(calls[2].kind, "detached");
        assert_eq!(calls[2].program, "systemctl");
        assert_eq!(
            calls[2].args,
            vec!["--user", "set-environment", "DISPLAY=:1"]
        );
        assert_eq!(calls[3].kind, "detached");
        assert_eq!(calls[3].program, "dbus-update-activation-environment");
        assert_eq!(calls[3].args, vec!["--systemd", "DISPLAY"]);
        assert_eq!(calls[3].envs.get("DISPLAY").map(String::as_str), Some(":1"));

        // 5. Teardown unsets every SESSION_ENV_KEYS entry
        assert_eq!(calls[4].kind, "sync");
        assert_eq!(calls[4].program, "systemctl");
        let mut expected_unset = vec!["--user".to_owned(), "unset-environment".to_owned()];
        expected_unset.extend(SESSION_ENV_KEYS.iter().map(|k| (*k).to_owned()));
        assert_eq!(calls[4].args, expected_unset);
    }

    #[test]
    fn publish_startup_falls_back_to_plain_dbus_when_systemd_unavailable() {
        let runner = MockRunner::with_responses([fail_out(1, "no bus"), ok_out("")]);
        let sync = SessionEnvSync::with_runner(runner);
        let env = SessionEnv::for_compositor("wayland-0", None, "default", 24, []);

        let report = sync.publish_startup(&env);
        assert!(!report.systemd_updated);
        assert!(report.dbus_updated);

        let calls = sync.runner().calls();
        assert_eq!(calls[1].program, "dbus-update-activation-environment");
        assert!(
            !calls[1].args.contains(&"--systemd".to_owned()),
            "should omit --systemd flag when systemd --user is unavailable"
        );
    }

    #[test]
    fn bootstrap_returns_run_in_process_when_disabled_or_unit_missing() {
        let runner_disabled = MockRunner::default();
        let bootstrap = SessionSupervisorBootstrap::with_runner(
            SessionBootstrapConfig {
                allow_systemd: false,
                poll_interval: Duration::ZERO,
                command_timeout: SESSION_COMMAND_TIMEOUT,
            },
            runner_disabled,
        );
        let action = bootstrap
            .run_with_env_and_signals(&BTreeMap::new(), None)
            .expect("bootstrap with --no-systemd");
        assert_eq!(action, SessionEntryAction::RunInProcess);
        assert!(bootstrap.runner.calls().is_empty());

        let runner_missing = MockRunner::with_responses([fail_out(1, "No files found")]);
        let bootstrap = SessionSupervisorBootstrap::with_runner(
            SessionBootstrapConfig {
                allow_systemd: true,
                poll_interval: Duration::ZERO,
                command_timeout: SESSION_COMMAND_TIMEOUT,
            },
            runner_missing,
        );
        let action = bootstrap
            .run_with_env_and_signals(&BTreeMap::new(), None)
            .expect("bootstrap with missing kylver.service");
        assert_eq!(action, SessionEntryAction::RunInProcess);
        assert_eq!(bootstrap.runner.calls().len(), 1);
        assert_eq!(
            bootstrap.runner.calls()[0].args,
            vec!["--user", "cat", KYLVER_COMPOSITOR_SERVICE]
        );
    }

    #[test]
    fn bootstrap_supervises_systemd_session_and_tears_down_cleanly() {
        let runner = MockRunner::with_responses([
            ok_out("[Unit]\nDescription=Kylver\n"), // cat kylver.service
            ok_out(""),                             // set-environment
            ok_out(""),                             // reset-failed
            ok_out(""),                             // start --no-block kylver-session.target
            ok_out("active\n"),                     // show ActiveState -> active
            ok_out("inactive\n"),                   // show ActiveState -> inactive
            ok_out(""),                             // stop targets
            ok_out(""),                             // unset-environment
        ]);
        let bootstrap = SessionSupervisorBootstrap::with_runner(
            SessionBootstrapConfig {
                allow_systemd: true,
                poll_interval: Duration::ZERO,
                command_timeout: SESSION_COMMAND_TIMEOUT,
            },
            runner,
        );

        let mut inherited = BTreeMap::new();
        inherited.insert("XDG_SEAT".to_owned(), "seat0".to_owned());
        inherited.insert("XDG_VTNR".to_owned(), "1".to_owned());
        inherited.insert("LANG".to_owned(), "en_US.UTF-8".to_owned());

        let action = bootstrap
            .run_with_env_and_signals(&inherited, None)
            .expect("managed systemd bootstrap");
        assert_eq!(action, SessionEntryAction::ManagedSessionCompleted);

        let calls = bootstrap.runner.calls();
        assert_eq!(calls.len(), 8);
        assert_eq!(
            calls[0].args,
            vec!["--user", "cat", KYLVER_COMPOSITOR_SERVICE]
        );
        assert!(calls[1].args.contains(&"XDG_SEAT=seat0".to_owned()));
        assert!(calls[1].args.contains(&"XDG_VTNR=1".to_owned()));
        assert!(calls[1].args.contains(&"LANG=en_US.UTF-8".to_owned()));
        assert!(
            calls[1]
                .args
                .contains(&"XDG_CURRENT_DESKTOP=kylver".to_owned())
        );
        assert!(
            calls[1]
                .args
                .contains(&"XDG_SESSION_TYPE=wayland".to_owned())
        );
        assert_eq!(
            calls[2].args,
            vec![
                "--user",
                "reset-failed",
                "kylver.service",
                "kylver-shell.service"
            ]
        );
        assert_eq!(
            calls[3].args,
            vec!["--user", "start", "--no-block", KYLVER_SESSION_TARGET]
        );
        assert_eq!(
            calls[6].args,
            vec![
                "--user",
                "stop",
                "kylver-session.target",
                "graphical-session.target",
                "xdg-desktop-autostart.target",
            ]
        );
        assert_eq!(&calls[7].args[..2], &["--user", "unset-environment"]);
        for &key in SESSION_ENV_KEYS {
            assert!(calls[7].args.contains(&key.to_owned()));
        }
    }

    #[test]
    fn system_command_runner_enforces_hard_timeout() {
        let runner = SystemCommandRunner;
        let out = runner
            .run_with_timeout(
                "/bin/sh",
                &["-c", "sleep 5"],
                &BTreeMap::new(),
                Duration::from_millis(80),
            )
            .expect("spawn sleep");
        assert!(out.timed_out, "slow child must time out and be killed");
        assert!(!out.success());
    }

    #[test]
    fn is_systemd_autostart_active_checks_unit_active_state() {
        let active_sync = SessionEnvSync::with_runner(MockRunner::with_responses([
            ok_out("active\n"),
            ok_out("activating\n"),
            ok_out("inactive\n"),
            fail_out(1, "no bus"),
        ]));
        assert!(active_sync.is_systemd_autostart_active());
        assert!(active_sync.is_systemd_autostart_active());
        assert!(!active_sync.is_systemd_autostart_active());
        assert!(!active_sync.is_systemd_autostart_active());
    }

    #[test]
    fn bootstrap_tears_down_when_target_start_fails() {
        let runner = MockRunner::with_responses([
            ok_out("[Unit]\n"),             // cat kylver.service
            ok_out(""),                     // set-environment
            ok_out(""),                     // reset-failed
            fail_out(1, "unit not loaded"), // start kylver-session.target fails
            ok_out(""),                     // teardown stop targets
            ok_out(""),                     // teardown unset-environment
        ]);
        let bootstrap = SessionSupervisorBootstrap::with_runner(
            SessionBootstrapConfig {
                allow_systemd: true,
                poll_interval: Duration::ZERO,
                command_timeout: SESSION_COMMAND_TIMEOUT,
            },
            runner,
        );

        let err = bootstrap
            .run_with_env_and_signals(&BTreeMap::new(), None)
            .expect_err("failed start must return Err");
        assert!(err.to_string().contains(KYLVER_SESSION_TARGET));

        let calls = bootstrap.runner.calls();
        assert_eq!(calls.len(), 6);
        assert_eq!(&calls[4].args[..2], &["--user", "stop"]);
        assert_eq!(&calls[5].args[..2], &["--user", "unset-environment"]);
    }

    #[test]
    fn system_command_runner_returns_stdout_promptly_when_grandchild_holds_stderr_open() {
        let runner = SystemCommandRunner;
        let started = std::time::Instant::now();
        let out = runner
            .run_with_timeout(
                "/bin/sh",
                &[
                    "-c",
                    "printf 'GNOME_KEYRING_CONTROL=/run/user/1000/keyring\\n'; (sleep 2 >/dev/null &) ; exit 0",
                ],
                &BTreeMap::new(),
                Duration::from_secs(2),
            )
            .expect("spawn child with daemonized grandchild");
        let elapsed = started.elapsed();

        assert!(
            out.success(),
            "child exited 0 and must report success (got {out:?})"
        );
        assert_eq!(out.status_code, Some(0));
        assert_eq!(
            out.stdout.trim(),
            "GNOME_KEYRING_CONTROL=/run/user/1000/keyring"
        );
        assert!(
            elapsed < Duration::from_millis(800),
            "post-exit stderr drain must not hang or burn the 2s budget (took {elapsed:?})"
        );
    }

    #[test]
    fn bootstrap_stops_target_and_unsets_env_on_live_shutdown_signal() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            mpsc,
        };

        use rustix::process::{Signal, getpid, kill_process};
        use signal_hook::consts::signal::SIGUSR1;

        use crate::signals::{SIGNAL_TEST_LOCK, ShutdownSignalWatcher};

        struct ActiveSignalingRunner {
            inner: MockRunner,
            notified: AtomicBool,
            notify_tx: Mutex<Option<mpsc::SyncSender<()>>>,
        }

        impl CommandRunner for ActiveSignalingRunner {
            fn run_with_timeout(
                &self,
                program: &str,
                args: &[&str],
                envs: &BTreeMap<String, String>,
                timeout: Duration,
            ) -> std::io::Result<CommandOutput> {
                let result = self.inner.run_with_timeout(program, args, envs, timeout);
                if args.get(1) == Some(&"show")
                    && !self.notified.swap(true, Ordering::AcqRel)
                    && let Some(tx) = self.notify_tx.lock().expect("lock notify_tx").take()
                {
                    let _ = tx.send(());
                }
                result
            }

            fn spawn_detached(
                &self,
                program: &str,
                args: &[&str],
                envs: &BTreeMap<String, String>,
            ) -> std::io::Result<()> {
                self.inner.spawn_detached(program, args, envs)
            }
        }

        let _guard = SIGNAL_TEST_LOCK.lock().expect("lock signal test");
        let watcher = ShutdownSignalWatcher::for_test_signal(SIGUSR1)
            .expect("register SIGUSR1 test shutdown watcher");

        let (tx, rx) = mpsc::sync_channel::<()>(1);
        let signal_thread = std::thread::spawn(move || {
            if rx.recv_timeout(Duration::from_secs(2)).is_ok() {
                std::thread::sleep(Duration::from_millis(15));
                kill_process(getpid(), Signal::USR1).expect("send SIGUSR1 to self");
            }
        });

        let runner = ActiveSignalingRunner {
            inner: MockRunner::with_responses([
                ok_out("[Unit]\nDescription=Kylver\n"), // cat kylver.service
                ok_out(""),                             // set-environment
                ok_out(""),                             // reset-failed
                ok_out(""),                             // start --no-block kylver-session.target
                ok_out("active\n"),                     // show ActiveState -> active
                ok_out(""),                             // stop targets
                ok_out(""),                             // unset-environment
            ]),
            notified: AtomicBool::new(false),
            notify_tx: Mutex::new(Some(tx)),
        };

        let bootstrap = SessionSupervisorBootstrap::with_runner(
            SessionBootstrapConfig {
                allow_systemd: true,
                poll_interval: Duration::from_secs(5),
                command_timeout: SESSION_COMMAND_TIMEOUT,
            },
            runner,
        );

        let started = std::time::Instant::now();
        let action = bootstrap
            .run_with_env_and_signals(&BTreeMap::new(), Some(&watcher))
            .expect("signal-interrupted bootstrap");
        let elapsed = started.elapsed();
        signal_thread.join().expect("join signal helper thread");

        assert_eq!(action, SessionEntryAction::ManagedSessionCompleted);
        assert!(
            elapsed < Duration::from_secs(2),
            "shutdown signal must interrupt poll_interval immediately (took {elapsed:?})"
        );

        let calls = bootstrap.runner.inner.calls();
        assert_eq!(calls.len(), 7);
        assert_eq!(
            calls[5].args,
            vec![
                "--user",
                "stop",
                "kylver-session.target",
                "graphical-session.target",
                "xdg-desktop-autostart.target",
            ]
        );
        assert_eq!(&calls[6].args[..2], &["--user", "unset-environment"]);
        for &key in SESSION_ENV_KEYS {
            assert!(calls[6].args.contains(&key.to_owned()));
        }
    }
}
