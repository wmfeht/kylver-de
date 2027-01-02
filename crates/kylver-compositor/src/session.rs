// SPDX-License-Identifier: MIT

use std::{
    collections::BTreeMap,
    io::ErrorKind,
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};

use smithay::reexports::rustix::event::{PollFd, PollFlags, Timespec, poll as rustix_poll};
use tracing::{debug, error, info, warn};

use crate::signals::{ReceivedSignal, ShutdownSignalWatcher};

mod child;
mod outage;
mod snapshot;

use outage::{OutageStatus, OutageWindow, RetryScope, SessionClock, Systemctl};
pub use snapshot::SessionEnvSnapshot;

pub const KYLVER_DESKTOP_NAME: &str = "kylver";

pub const KYLVER_SESSION_TYPE: &str = "wayland";

pub const SESSION_COMMAND_TIMEOUT: Duration = Duration::from_secs(3);

pub const SESSION_TEARDOWN_TIMEOUT: Duration = Duration::from_secs(25);

pub const SESSION_ENV_KEYS: &[&str] = &[
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "KYLVER_SOCKET",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_DESKTOP",
    "XDG_SESSION_TYPE",
    "XCURSOR_THEME",
    "XCURSOR_SIZE",
    kylver_tokens::NO_SHELL_ENV_VAR,
];

pub const BOOTSTRAP_IMPORT_KEYS: &[&str] = &[
    "XDG_SEAT",
    "XDG_VTNR",
    "XDG_SESSION_ID",
    "XDG_SESSION_CLASS",
    "LANG",
    "PATH",
];

pub const KYLVER_SESSION_TARGET: &str = "kylver-session.target";

pub const KYLVER_COMPOSITOR_SERVICE: &str = "kylver.service";

pub const KYLVER_SHELL_SERVICE: &str = "kylver-shell.service";

pub const KYLVER_BROKER_SERVICE: &str = "kylver-broker.service";

pub const KYLVER_PORTAL_SERVICE: &str = "xdg-desktop-portal-kylver.service";

pub const XDG_DESKTOP_AUTOSTART_TARGET: &str = "xdg-desktop-autostart.target";

pub const NON_SHELL_SESSION_UNITS: &[&str] = &[
    KYLVER_COMPOSITOR_SERVICE,
    KYLVER_BROKER_SERVICE,
    KYLVER_PORTAL_SERVICE,
    XDG_DESKTOP_AUTOSTART_TARGET,
];

pub const SESSION_TEARDOWN_TARGETS: &[&str] = &[
    KYLVER_SESSION_TARGET,
    "graphical-session.target",
    XDG_DESKTOP_AUTOSTART_TARGET,
];

const STARTUP_TRANSITION_GRACE_POLLS: u32 = 20;

const DEACTIVATING_TRANSITION_GRACE_POLLS: u32 = 48;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionEnv {
    vars: BTreeMap<String, String>,
}

impl SessionEnv {
    #[must_use]
    pub fn for_compositor(
        wayland_display: impl Into<String>,
        control_socket: Option<&Path>,
        cursor_theme: impl Into<String>,
        cursor_size: u32,
        extra_env: impl IntoIterator<Item = (String, String)>,
    ) -> Self {
        let Self { mut vars } = Self::from_pairs(extra_env);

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

    #[must_use]
    pub fn from_pairs(pairs: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut env = Self {
            vars: BTreeMap::new(),
        };
        for (key, value) in pairs {
            env.insert_var(key, value);
        }
        env
    }

    #[must_use]
    pub fn with_var(&self, key: impl Into<String>, value: impl Into<String>) -> Self {
        let mut next = self.clone();
        next.insert_var(key.into(), value.into());
        next
    }

    fn insert_var(&mut self, key: String, value: String) {
        let trimmed_key = key.trim();
        if trimmed_key.is_empty() || value.is_empty() {
            return;
        }
        if trimmed_key != "WAYLAND_SOCKET" && !trimmed_key.contains('=') {
            self.vars.insert(trimmed_key.to_owned(), value);
        }
    }

    #[must_use]
    pub const fn as_map(&self) -> &BTreeMap<String, String> {
        &self.vars
    }

    #[must_use]
    pub fn as_pairs(&self) -> Vec<(String, String)> {
        self.vars
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.vars.get(key).map(String::as_str)
    }

    #[must_use]
    pub fn contains_key(&self, key: &str) -> bool {
        self.vars.contains_key(key)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.vars.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.vars.len()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub status_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

impl CommandOutput {
    #[must_use]
    pub const fn success(&self) -> bool {
        !self.timed_out && matches!(self.status_code, Some(0))
    }
}

pub trait CommandRunner: Send + Sync {
    fn run_with_timeout(
        &self,
        program: &str,
        args: &[&str],
        envs: &BTreeMap<String, String>,
        timeout: Duration,
    ) -> std::io::Result<CommandOutput>;

    fn spawn_detached(
        &self,
        program: &str,
        args: &[&str],
        envs: &BTreeMap<String, String>,
    ) -> std::io::Result<()>;
}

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
        let child = crate::rlimit::command(program)
            .args(args)
            .envs(envs)
            .env_remove("WAYLAND_SOCKET")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        child::capture(child, timeout)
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
            .spawn(move || child::reap_with_timeout(child, &label, SESSION_COMMAND_TIMEOUT));

        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionPublishReport {
    pub systemd_updated: bool,
    pub dbus_updated: bool,
}

#[derive(Debug, Clone)]
pub struct SessionEnvSync<R = SystemCommandRunner> {
    runner: R,
    timeout: Duration,
    clock: SessionClock,
    retry: RetryScope,
}

impl Default for SessionEnvSync<SystemCommandRunner> {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionEnvSync<SystemCommandRunner> {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            runner: SystemCommandRunner,
            timeout: SESSION_COMMAND_TIMEOUT,
            clock: SessionClock::system(),
            retry: RetryScope::Probe,
        }
    }
}

impl<R: CommandRunner> SessionEnvSync<R> {
    #[must_use]
    pub const fn with_runner(runner: R) -> Self {
        Self {
            runner,
            timeout: SESSION_COMMAND_TIMEOUT,
            clock: SessionClock::system(),
            retry: RetryScope::Probe,
        }
    }

    fn with_retry(mut self, clock: SessionClock, retry: RetryScope) -> Self {
        self.clock = clock;
        self.retry = retry;
        self
    }

    fn run_systemctl(&self, args: &[&str]) -> std::io::Result<CommandOutput> {
        Systemctl {
            runner: &self.runner,
            clock: &self.clock,
            scope: self.retry,
        }
        .run(args, self.timeout)
    }

    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    #[must_use]
    pub const fn runner(&self) -> &R {
        &self.runner
    }

    pub fn publish_startup(&self, env: &SessionEnv) -> SessionPublishReport {
        if env.is_empty() {
            return SessionPublishReport::default();
        }

        let ordered_keys = ordered_publish_keys(env);
        let systemd_updated = self.publish_systemd(env, &ordered_keys);
        let dbus_updated = self.publish_dbus(env, &ordered_keys, systemd_updated);
        SessionPublishReport {
            systemd_updated,
            dbus_updated,
        }
    }

    fn publish_systemd(&self, env: &SessionEnv, ordered_keys: &[String]) -> bool {
        let assignments: Vec<String> = ordered_keys
            .iter()
            .filter_map(|key| env.get(key).map(|val| format!("{key}={val}")))
            .collect();

        let systemd_args = set_environment_args(&assignments);

        match self.run_systemctl(&systemd_args) {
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
        }
    }

    fn publish_dbus(
        &self,
        env: &SessionEnv,
        ordered_keys: &[String],
        systemd_updated: bool,
    ) -> bool {
        let mut dbus_args = Vec::with_capacity(1 + ordered_keys.len());
        if systemd_updated {
            dbus_args.push("--systemd");
        }
        dbus_args.extend(ordered_keys.iter().map(String::as_str));

        match self.runner.run_with_timeout(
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
        }
    }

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

    pub fn unset_session_env(&self) -> bool {
        let mut args = Vec::with_capacity(2 + SESSION_ENV_KEYS.len());
        args.push("--user");
        args.push("unset-environment");
        args.extend_from_slice(SESSION_ENV_KEYS);

        match self.run_systemctl(&args) {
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

    #[must_use]
    pub fn is_systemd_autostart_active(&self) -> bool {
        match self.run_systemctl(&[
            "--user",
            "show",
            "-p",
            "ActiveState",
            "--value",
            XDG_DESKTOP_AUTOSTART_TARGET,
        ]) {
            Ok(out) if out.success() => matches!(
                out.stdout.trim(),
                "active" | "activating" | "reloading" | "refreshing"
            ),
            _ => false,
        }
    }
}

fn set_environment_args(assignments: &[String]) -> Vec<&str> {
    let mut args = Vec::with_capacity(2 + assignments.len());
    args.push("--user");
    args.push("set-environment");
    args.extend(assignments.iter().map(String::as_str));
    args
}

fn ordered_publish_keys(env: &SessionEnv) -> Vec<String> {
    let mut keys = Vec::with_capacity(env.len());
    for &core_key in SESSION_ENV_KEYS {
        if env.contains_key(core_key) {
            keys.push(core_key.to_owned());
        }
    }
    keys.extend(
        env.as_map()
            .keys()
            .filter(|key| !SESSION_ENV_KEYS.contains(&key.as_str()))
            .cloned(),
    );
    keys
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEntryAction {
    ManagedSessionCompleted,
    RunInProcess,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionBootstrapConfig {
    pub allow_systemd: bool,
    pub no_shell: bool,
    pub poll_interval: Duration,
    pub command_timeout: Duration,
    pub teardown_timeout: Duration,
}

impl Default for SessionBootstrapConfig {
    fn default() -> Self {
        Self {
            allow_systemd: true,
            no_shell: false,
            poll_interval: Duration::from_millis(250),
            command_timeout: SESSION_COMMAND_TIMEOUT,
            teardown_timeout: SESSION_TEARDOWN_TIMEOUT,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SessionSupervisorBootstrap<R = SystemCommandRunner> {
    config: SessionBootstrapConfig,
    runner: R,
    clock: SessionClock,
}

impl SessionSupervisorBootstrap<SystemCommandRunner> {
    #[must_use]
    pub const fn new(config: SessionBootstrapConfig) -> Self {
        Self {
            config,
            runner: SystemCommandRunner,
            clock: SessionClock::system(),
        }
    }
}

impl<R: CommandRunner> SessionSupervisorBootstrap<R> {
    #[must_use]
    pub const fn with_runner(config: SessionBootstrapConfig, runner: R) -> Self {
        Self {
            config,
            runner,
            clock: SessionClock::system(),
        }
    }

    const fn systemctl(&self, scope: RetryScope) -> Systemctl<'_, R> {
        Systemctl {
            runner: &self.runner,
            clock: &self.clock,
            scope,
        }
    }

    fn run_systemctl(&self, args: &[&str]) -> std::io::Result<CommandOutput> {
        self.systemctl(RetryScope::Established)
            .run(args, self.config.command_timeout)
    }

    #[must_use]
    pub fn is_systemd_session_available(&self) -> bool {
        match self.systemctl(RetryScope::Probe).run(
            &["--user", "cat", KYLVER_COMPOSITOR_SERVICE],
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

        let effective_no_shell = self.config.no_shell || has_truthy_no_shell_env(inherited_env);
        self.import_bootstrap_environment(inherited_env);
        self.reset_failed_units();

        let started_ok = if effective_no_shell {
            self.warn_if_shell_unit_enabled();
            self.start_session_units(NON_SHELL_SESSION_UNITS, "non-shell session units")
        } else {
            self.start_session_units(&[KYLVER_SESSION_TARGET], KYLVER_SESSION_TARGET)
        };

        if !started_ok {
            self.teardown_systemd_session();
            anyhow::bail!("failed to start {KYLVER_SESSION_TARGET} via systemd --user");
        }

        info!(
            target = if effective_no_shell {
                "non-shell-units"
            } else {
                KYLVER_SESSION_TARGET
            },
            no_shell = effective_no_shell,
            "started systemd user session; monitoring {KYLVER_COMPOSITOR_SERVICE}"
        );
        let exit_outcome = self.wait_for_service_exit(signals);
        self.teardown_systemd_session();
        if exit_outcome == ServiceExitOutcome::Failed {
            let message = format!(
                "{KYLVER_COMPOSITOR_SERVICE} entered failed state; inspect logs with `journalctl --user -u {KYLVER_COMPOSITOR_SERVICE}` or run standalone with `kylver --session --no-systemd`"
            );
            error!("{message}");
            anyhow::bail!("{message}");
        }
        Ok(SessionEntryAction::ManagedSessionCompleted)
    }

    fn start_session_units(&self, units: &[&str], label: &str) -> bool {
        let mut args = Vec::with_capacity(3 + units.len());
        args.extend_from_slice(&["--user", "start", "--no-block"]);
        args.extend_from_slice(units);
        match self.run_systemctl(&args) {
            Ok(out) if out.success() => true,
            Ok(out) => {
                warn!(
                    status = ?out.status_code,
                    timed_out = out.timed_out,
                    stderr = %out.stderr.trim(),
                    label,
                    "failed to start systemd session units"
                );
                false
            }
            Err(err) => {
                warn!(error = %err, label, "failed to invoke systemctl --user start");
                false
            }
        }
    }

    fn warn_if_shell_unit_enabled(&self) {
        if let Ok(out) = self.runner.run_with_timeout(
            "systemctl",
            &["--user", "is-enabled", KYLVER_SHELL_SERVICE],
            &BTreeMap::new(),
            self.config.command_timeout,
        ) && out.success()
        {
            info!(
                unit = KYLVER_SHELL_SERVICE,
                "kylver-shell is disabled for this session while kylver-shell.service is still enabled; run `kylverctl shell disable` to disable the unit and shadow D-Bus activation"
            );
        }
    }

    fn bootstrap_assignments(inherited_env: &BTreeMap<String, String>) -> Vec<String> {
        let mut assignments = Vec::with_capacity(BOOTSTRAP_IMPORT_KEYS.len() + 4);
        for &key in BOOTSTRAP_IMPORT_KEYS {
            if let Some(value) = inherited_env.get(key).filter(|v| !v.is_empty()) {
                assignments.push(format!("{key}={value}"));
            }
        }
        if has_truthy_no_shell_env(inherited_env) {
            assignments.push(format!("{}=1", kylver_tokens::NO_SHELL_ENV_VAR));
        }
        assignments.push(format!("XDG_CURRENT_DESKTOP={KYLVER_DESKTOP_NAME}"));
        assignments.push(format!("XDG_SESSION_DESKTOP={KYLVER_DESKTOP_NAME}"));
        assignments.push(format!("XDG_SESSION_TYPE={KYLVER_SESSION_TYPE}"));

        assignments
    }

    fn import_bootstrap_environment(&self, inherited_env: &BTreeMap<String, String>) {
        let assignments = Self::bootstrap_assignments(inherited_env);
        let args = set_environment_args(&assignments);
        match self.run_systemctl(&args) {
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
        if !has_truthy_no_shell_env(inherited_env) {
            let _ = self.run_systemctl(&[
                "--user",
                "unset-environment",
                kylver_tokens::NO_SHELL_ENV_VAR,
            ]);
        }
    }

    fn reset_failed_units(&self) {
        let _ = self.run_systemctl(&[
            "--user",
            "reset-failed",
            KYLVER_COMPOSITOR_SERVICE,
            KYLVER_SHELL_SERVICE,
            KYLVER_BROKER_SERVICE,
            KYLVER_PORTAL_SERVICE,
        ]);
    }

    fn wait_for_service_exit(&self, signals: Option<&ShutdownSignalWatcher>) -> ServiceExitOutcome {
        let mut watch = ServiceWatchState::default();

        loop {
            if let Some(sig) = signals.and_then(ShutdownSignalWatcher::drain_signal) {
                info!(signal = %sig, "received shutdown signal during managed session; stopping target");
                return ServiceExitOutcome::Completed;
            }

            let state = self.query_compositor_active_state();
            if let Some(outcome) = watch.step(state, self.clock.now()) {
                return outcome;
            }

            let signal = self.clock.wait_or(self.config.poll_interval, |interval| {
                wait_for_signal_or_interval(signals, interval)
            });
            if let Some(sig) = signal {
                info!(signal = %sig, "received shutdown signal during managed session; stopping target");
                return ServiceExitOutcome::Completed;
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
            "active" | "activating" | "reloading" | "refreshing" => ServiceLifecycleState::Active,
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

        let stopped = self
            .systemctl(RetryScope::Established)
            .run(&stop_args, self.config.teardown_timeout);
        let unset_retry = if outage::is_transient_failure(&stopped, RetryScope::Established) {
            RetryScope::Never
        } else {
            RetryScope::Established
        };

        match stopped {
            Ok(out) if out.success() => {}
            Ok(out) if out.timed_out => {
                warn!(
                    timeout_secs = self.config.teardown_timeout.as_secs(),
                    "systemctl --user stop timed out during session teardown"
                );
            }
            Ok(out) => {
                warn!(
                    status = ?out.status_code,
                    stderr = %out.stderr.trim(),
                    "systemctl --user stop exited non-zero during session teardown"
                );
            }
            Err(err) => {
                debug!(error = %err, "systemctl --user stop failed during session teardown");
            }
        }

        let sync = SessionEnvSync::with_runner(&self.runner)
            .with_timeout(self.config.command_timeout)
            .with_retry(self.clock.clone(), unset_retry);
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServiceExitOutcome {
    Completed,
    Failed,
}

#[derive(Debug, Default)]
struct ServiceWatchState {
    seen_started: bool,
    deactivating_polls: u32,
    inactive_polls: u32,
    outage: OutageWindow,
}

impl ServiceWatchState {
    fn step(&mut self, state: ServiceLifecycleState, now: Instant) -> Option<ServiceExitOutcome> {
        if state != ServiceLifecycleState::Unknown && self.outage.clear() {
            info!(
                "regained contact with systemd --user while monitoring {KYLVER_COMPOSITOR_SERVICE}"
            );
        }
        match state {
            ServiceLifecycleState::Active => {
                self.seen_started = true;
                None
            }
            ServiceLifecycleState::Failed => {
                warn!("{KYLVER_COMPOSITOR_SERVICE} entered failed state; tearing down session");
                Some(ServiceExitOutcome::Failed)
            }
            ServiceLifecycleState::Deactivating if self.seen_started => {
                info!("{KYLVER_COMPOSITOR_SERVICE} is stopping; tearing down session");
                Some(ServiceExitOutcome::Completed)
            }
            ServiceLifecycleState::Deactivating => {
                self.deactivating_polls = self.deactivating_polls.saturating_add(1);
                if self.deactivating_polls >= DEACTIVATING_TRANSITION_GRACE_POLLS {
                    warn!(
                        "{KYLVER_COMPOSITOR_SERVICE} remained deactivating during startup; tearing down session"
                    );
                    Some(ServiceExitOutcome::Completed)
                } else {
                    None
                }
            }
            ServiceLifecycleState::Inactive => {
                self.inactive_polls = self.inactive_polls.saturating_add(1);
                if self.seen_started || self.inactive_polls >= STARTUP_TRANSITION_GRACE_POLLS {
                    info!("{KYLVER_COMPOSITOR_SERVICE} exited; tearing down session");
                    Some(ServiceExitOutcome::Completed)
                } else {
                    None
                }
            }
            ServiceLifecycleState::Unknown => self.step_unknown(now),
        }
    }

    fn step_unknown(&mut self, now: Instant) -> Option<ServiceExitOutcome> {
        match self.outage.record_failure(now, outage::WATCH_GRACE_WINDOW) {
            OutageStatus::Started => {
                info!(
                    grace_secs = outage::WATCH_GRACE_WINDOW.as_secs(),
                    "systemd --user unreachable while monitoring {KYLVER_COMPOSITOR_SERVICE}; waiting for it to return"
                );
                None
            }
            OutageStatus::Ongoing => None,
            OutageStatus::Expired => {
                warn!(
                    "lost contact with systemd --user while monitoring {KYLVER_COMPOSITOR_SERVICE}"
                );
                Some(ServiceExitOutcome::Completed)
            }
        }
    }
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
        if let Ok(fd) = watcher.poll_fd()
            && poll_signal_fd(&fd, interval)
        {
            return watcher.drain_signal();
        }
    }

    if !interval.is_zero() {
        std::thread::sleep(interval);
    }
    signals.and_then(ShutdownSignalWatcher::drain_signal)
}

fn poll_signal_fd(fd: &std::os::fd::OwnedFd, interval: Duration) -> bool {
    let mut poll_fds = [PollFd::new(fd, PollFlags::IN)];
    let ts = Timespec {
        tv_sec: i64::try_from(interval.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: i64::from(interval.subsec_nanos()),
    };
    match rustix_poll(&mut poll_fds, Some(&ts)) {
        Ok(_) => true,
        Err(err) => std::io::Error::from(err).kind() == ErrorKind::Interrupted,
    }
}

fn has_truthy_no_shell_env(env: &BTreeMap<String, String>) -> bool {
    env.get(kylver_tokens::NO_SHELL_ENV_VAR)
        .is_some_and(|val| kylver_tokens::parse_no_shell_env(val))
}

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
    if let Ok(raw) = std::env::var(kylver_tokens::NO_SHELL_ENV_VAR)
        && kylver_tokens::parse_no_shell_env(&raw)
    {
        env.insert(kylver_tokens::NO_SHELL_ENV_VAR.to_owned(), "1".to_owned());
    }
    env
}

pub fn run_session_entry(
    allow_systemd: bool,
    no_shell: bool,
    signals: Option<&ShutdownSignalWatcher>,
) -> anyhow::Result<SessionEntryAction> {
    run_session_entry_with_env_flag(allow_systemd, no_shell, no_shell, signals)
}

pub(crate) fn run_session_entry_with_env_flag(
    allow_systemd: bool,
    no_shell: bool,
    export_no_shell_env: bool,
    signals: Option<&ShutdownSignalWatcher>,
) -> anyhow::Result<SessionEntryAction> {
    let bootstrap = SessionSupervisorBootstrap::new(SessionBootstrapConfig {
        allow_systemd,
        no_shell,
        ..SessionBootstrapConfig::default()
    });
    let mut inherited = capture_bootstrap_env_from_process();
    if export_no_shell_env {
        inherited.insert(kylver_tokens::NO_SHELL_ENV_VAR.to_owned(), "1".to_owned());
    }
    bootstrap.run_with_env_and_signals(&inherited, signals)
}

#[cfg(test)]
mod tests {
    use std::{
        collections::{BTreeMap, VecDeque},
        path::Path,
        sync::{
            Mutex,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        time::Duration,
    };

    use super::{
        CommandOutput, CommandRunner, KYLVER_COMPOSITOR_SERVICE, KYLVER_SESSION_TARGET,
        SESSION_COMMAND_TIMEOUT, SESSION_ENV_KEYS, SessionBootstrapConfig, SessionEntryAction,
        SessionEnv, SessionEnvSync, SessionSupervisorBootstrap, SystemCommandRunner,
        snapshot::parse_show_environment,
    };
    use crate::{CompositorConfig, backend::nested::NestedActivationEnv, state::KylverState};
    use kylver_core::Size;
    use smithay::reexports::wayland_server::Display;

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

        for (key, expected) in [
            ("WAYLAND_DISPLAY", "wayland-1"),
            ("KYLVER_SOCKET", "/run/user/1000/kylver.sock"),
            ("XDG_CURRENT_DESKTOP", "kylver"),
            ("XDG_SESSION_DESKTOP", "kylver"),
            ("XDG_SESSION_TYPE", "wayland"),
            ("XCURSOR_THEME", "Adwaita"),
            ("XCURSOR_SIZE", "24"),
            ("GNOME_KEYRING_CONTROL", "/run/user/1000/keyring"),
            ("SSH_AUTH_SOCK", "/run/user/1000/keyring/ssh"),
        ] {
            assert_eq!(env.get(key), Some(expected), "{key}");
        }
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

        assert_systemd_publish(&calls[0]);
        assert_dbus_publish(&calls[1]);
        assert_display_updates(&calls[2], &calls[3]);

        // 5. Teardown unsets every SESSION_ENV_KEYS entry
        assert_eq!(calls[4].kind, "sync");
        assert_eq!(calls[4].program, "systemctl");
        let mut expected_unset = vec!["--user".to_owned(), "unset-environment".to_owned()];
        expected_unset.extend(SESSION_ENV_KEYS.iter().map(|k| (*k).to_owned()));
        assert_eq!(calls[4].args, expected_unset);
    }

    fn assert_systemd_publish(call: &RecordedCall) {
        assert_eq!(call.kind, "sync");
        assert_eq!(call.program, "systemctl");
        assert_eq!(call.timeout, Some(SESSION_COMMAND_TIMEOUT));
        let args = &call.args;
        assert_eq!(&args[..2], &["--user", "set-environment"]);
        for assignment in [
            "WAYLAND_DISPLAY=wayland-2",
            "KYLVER_SOCKET=/run/user/1000/kylver.sock",
            "XDG_CURRENT_DESKTOP=kylver",
            "XDG_SESSION_DESKTOP=kylver",
            "XDG_SESSION_TYPE=wayland",
            "GNOME_KEYRING_CONTROL=/run/user/1000/keyring",
        ] {
            assert!(args.contains(&assignment.to_owned()), "{assignment}");
        }
    }

    fn assert_dbus_publish(call: &RecordedCall) {
        assert_eq!(call.kind, "sync");
        assert_eq!(call.program, "dbus-update-activation-environment");
        assert_eq!(call.timeout, Some(SESSION_COMMAND_TIMEOUT));
        let args = &call.args;
        assert_eq!(args[0], "--systemd");
        for key in ["WAYLAND_DISPLAY", "KYLVER_SOCKET", "XDG_CURRENT_DESKTOP"] {
            assert!(args.contains(&key.to_owned()), "{key}");
        }
        assert_eq!(
            call.envs.get("WAYLAND_DISPLAY").map(String::as_str),
            Some("wayland-2")
        );
        assert_eq!(
            call.envs.get("XDG_CURRENT_DESKTOP").map(String::as_str),
            Some("kylver")
        );
    }

    fn assert_display_updates(systemd: &RecordedCall, dbus: &RecordedCall) {
        assert_eq!(systemd.kind, "detached");
        assert_eq!(systemd.program, "systemctl");
        assert_eq!(
            systemd.args,
            vec!["--user", "set-environment", "DISPLAY=:1"]
        );
        assert_eq!(dbus.kind, "detached");
        assert_eq!(dbus.program, "dbus-update-activation-environment");
        assert_eq!(dbus.args, vec!["--systemd", "DISPLAY"]);
        assert_eq!(dbus.envs.get("DISPLAY").map(String::as_str), Some(":1"));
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
                ..SessionBootstrapConfig::default()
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
                ..SessionBootstrapConfig::default()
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
            ok_out(""),                             // unset-environment KYLVER_NO_SHELL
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
                ..SessionBootstrapConfig::default()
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
        assert_eq!(calls.len(), 9);
        assert_eq!(
            calls[0].args,
            vec!["--user", "cat", KYLVER_COMPOSITOR_SERVICE]
        );
        for assignment in [
            "XDG_SEAT=seat0",
            "XDG_VTNR=1",
            "LANG=en_US.UTF-8",
            "XDG_CURRENT_DESKTOP=kylver",
            "XDG_SESSION_TYPE=wayland",
        ] {
            assert!(
                calls[1].args.contains(&assignment.to_owned()),
                "{assignment}"
            );
        }
        assert_eq!(
            calls[2].args,
            vec![
                "--user",
                "unset-environment",
                kylver_tokens::NO_SHELL_ENV_VAR
            ]
        );
        assert_eq!(
            calls[3].args,
            vec![
                "--user",
                "reset-failed",
                "kylver.service",
                "kylver-shell.service",
                "kylver-broker.service",
                "xdg-desktop-portal-kylver.service",
            ]
        );
        assert_eq!(
            calls[4].args,
            vec!["--user", "start", "--no-block", KYLVER_SESSION_TARGET]
        );
        assert_teardown(&calls[7], &calls[8]);
    }

    fn assert_teardown(stop: &RecordedCall, unset: &RecordedCall) {
        assert_eq!(
            stop.args,
            vec![
                "--user",
                "stop",
                "kylver-session.target",
                "graphical-session.target",
                "xdg-desktop-autostart.target",
            ]
        );
        assert_eq!(&unset.args[..2], &["--user", "unset-environment"]);
        for &key in SESSION_ENV_KEYS {
            assert!(unset.args.contains(&key.to_owned()));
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
        for expected in [true, true, false, false] {
            assert_eq!(active_sync.is_systemd_autostart_active(), expected);
        }
    }

    #[test]
    fn bootstrap_tears_down_when_target_start_fails() {
        let runner = MockRunner::with_responses([
            ok_out("[Unit]\n"),             // cat kylver.service
            ok_out(""),                     // set-environment
            ok_out(""),                     // unset-environment KYLVER_NO_SHELL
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
                ..SessionBootstrapConfig::default()
            },
            runner,
        );

        let err = bootstrap
            .run_with_env_and_signals(&BTreeMap::new(), None)
            .expect_err("failed start must return Err");
        assert!(err.to_string().contains(KYLVER_SESSION_TARGET));

        let calls = bootstrap.runner.calls();
        assert_eq!(calls.len(), 7);
        assert_eq!(&calls[5].args[..2], &["--user", "stop"]);
        assert_eq!(&calls[6].args[..2], &["--user", "unset-environment"]);
    }

    #[test]
    fn bootstrap_errors_with_recovery_guidance_when_compositor_service_fails() {
        for states in [vec!["failed\n"], vec!["activating\n", "failed\n"]] {
            let mut responses = vec![
                ok_out("[Unit]\nDescription=Kylver\n"), // cat kylver.service
                ok_out(""),                             // set-environment
                ok_out(""),                             // unset-environment KYLVER_NO_SHELL
                ok_out(""),                             // reset-failed
                ok_out(""),                             // start --no-block kylver-session.target
            ];
            let state_count = states.len();
            for state in states {
                responses.push(ok_out(state));
            }
            responses.push(ok_out("")); // teardown stop targets
            responses.push(ok_out("")); // teardown unset-environment

            let bootstrap = SessionSupervisorBootstrap::with_runner(
                SessionBootstrapConfig {
                    allow_systemd: true,
                    poll_interval: Duration::ZERO,
                    command_timeout: SESSION_COMMAND_TIMEOUT,
                    ..SessionBootstrapConfig::default()
                },
                MockRunner::with_responses(responses),
            );

            let err = bootstrap
                .run_with_env_and_signals(&BTreeMap::new(), None)
                .expect_err("failed kylver.service must return Err, not ManagedSessionCompleted");
            let message = err.to_string();
            assert!(message.contains(KYLVER_COMPOSITOR_SERVICE), "{message}");
            assert!(
                message.contains("journalctl --user -u kylver.service"),
                "{message}"
            );
            assert!(
                message.contains("kylver --session --no-systemd"),
                "{message}"
            );

            let calls = bootstrap.runner.calls();
            let teardown_start = 5 + state_count;
            assert_eq!(calls.len(), teardown_start + 2);
            assert_teardown(&calls[teardown_start], &calls[teardown_start + 1]);
        }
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
        assert_prompt_stderr_drain(elapsed);
    }

    fn assert_prompt_stderr_drain(elapsed: Duration) {
        assert!(
            elapsed < Duration::from_millis(800),
            "post-exit stderr drain must not hang or burn the 2s budget (took {elapsed:?})"
        );
    }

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
            if args.get(1) == Some(&"show") {
                self.notify_first_show();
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

    impl ActiveSignalingRunner {
        fn notify_first_show(&self) {
            if !self.notified.swap(true, Ordering::AcqRel)
                && let Some(tx) = self.notify_tx.lock().expect("lock notify_tx").take()
            {
                let _ = tx.send(());
            }
        }
    }

    #[test]
    fn bootstrap_stops_target_and_unsets_env_on_live_shutdown_signal() {
        use rustix::process::{Signal, getpid, kill_process};
        use signal_hook::consts::signal::SIGUSR1;

        use crate::signals::{SIGNAL_TEST_LOCK, ShutdownSignalWatcher};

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
                ok_out(""),                             // unset-environment KYLVER_NO_SHELL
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
                ..SessionBootstrapConfig::default()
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
        assert_eq!(calls.len(), 8);
        assert_teardown(&calls[6], &calls[7]);
    }

    #[test]
    fn parse_show_environment_handles_quotes_empty_and_invalid_lines() {
        let parsed = parse_show_environment(
            "WAYLAND_DISPLAY=wayland-0\nEMPTY=\nTHEME=\"Bibata Modern\"\nQ='a\"b'\nBAD\n",
        );
        assert_eq!(
            parsed.get("THEME").map(String::as_str),
            Some("Bibata Modern")
        );
        assert_eq!(
            (
                parsed.get("EMPTY").map(String::as_str),
                parsed.get("Q").map(String::as_str),
                parsed.contains_key("BAD")
            ),
            (Some(""), Some("a\"b"), false)
        );
    }

    #[test]
    fn snapshot_and_restore_preserves_prior_host_env_and_handles_failures() {
        let prior = "WAYLAND_DISPLAY=wayland-0\nDISPLAY=:0\nXDG_CURRENT_DESKTOP=Hyprland\nXDG_SESSION_TYPE=wayland\nXCURSOR_THEME=Bibata\nXCURSOR_SIZE=24\n";
        let sync = SessionEnvSync::with_runner(MockRunner::with_responses([ok_out(prior)]));
        let env = SessionEnv::for_compositor(
            "wayland-1",
            Some(Path::new("/tmp/k.sock")),
            "default",
            24,
            [("GNOME_KEYRING_CONTROL".to_owned(), "/tmp/kr".to_owned())],
        );
        let (report, snap) = sync.publish_with_snapshot(&env);
        assert_eq!(
            (
                report.systemd_updated,
                report.dbus_updated,
                snap.has_updates(),
                sync.restore_snapshot(&snap)
            ),
            (true, true, true, true)
        );

        let calls = sync.runner().calls();
        assert_eq!(calls.len(), 6);
        assert_eq!(calls[0].args, vec!["--user", "show-environment"]);
        assert_eq!(calls[3].program, "systemctl");
        assert_eq!(
            calls[3].args,
            vec![
                "--user",
                "set-environment",
                "DISPLAY=:0",
                "WAYLAND_DISPLAY=wayland-0",
                "XCURSOR_SIZE=24",
                "XCURSOR_THEME=Bibata",
                "XDG_CURRENT_DESKTOP=Hyprland",
                "XDG_SESSION_TYPE=wayland",
            ]
        );
        assert_eq!(
            calls[4].args,
            vec![
                "--user",
                "unset-environment",
                "GNOME_KEYRING_CONTROL",
                "KYLVER_NO_SHELL",
                "KYLVER_SOCKET",
                "XDG_SESSION_DESKTOP"
            ]
        );
        assert_eq!(
            (
                calls[5].program.as_str(),
                calls[5].args[0].as_str(),
                calls[5].envs.get("DISPLAY").map(String::as_str),
                calls[5].envs.contains_key("KYLVER_SOCKET")
            ),
            (
                "dbus-update-activation-environment",
                "--systemd",
                Some(":0"),
                false
            )
        );
    }

    #[test]
    fn snapshot_and_restore_handles_failures() {
        let env = SessionEnv::for_compositor("wayland-1", None, "default", 24, []);
        let no_bus =
            SessionEnvSync::with_runner(MockRunner::with_responses([fail_out(1, "no bus")]));
        let (nb_rep, nb_snap) = no_bus.publish_with_snapshot(&env);
        assert_eq!(
            (
                nb_rep.systemd_updated,
                nb_rep.dbus_updated,
                no_bus.restore_snapshot(&nb_snap),
                no_bus.runner().calls().len()
            ),
            (false, false, true, 1)
        );

        let dbus_only = SessionEnvSync::with_runner(MockRunner::with_responses([
            ok_out("WAYLAND_DISPLAY=wayland-0\n"),
            fail_out(1, "denied"),
        ]));
        let (do_rep, do_snap) = dbus_only.publish_with_snapshot(&env);
        assert_eq!(
            (
                do_rep.systemd_updated,
                do_rep.dbus_updated,
                dbus_only.restore_snapshot(&do_snap),
                dbus_only.runner().calls()[3]
                    .args
                    .contains(&"--systemd".to_owned())
            ),
            (false, true, true, false)
        );

        let partial = SessionEnvSync::with_runner(MockRunner::with_responses([
            ok_out("WAYLAND_DISPLAY=wayland-0\n"),
            ok_out(""),
            ok_out(""),
            fail_out(1, "err"),
        ]));
        let (_, p_snap) = partial.publish_with_snapshot(&env);
        assert_eq!(
            (
                partial.restore_snapshot(&p_snap),
                partial.runner().calls().len(),
                partial.runner().calls()[5].program.as_str()
            ),
            (false, 6, "dbus-update-activation-environment")
        );
    }

    #[test]
    fn nested_activation_env_is_child_scoped_by_default_and_restores_on_opt_in() {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let size = Size::new(1280, 720);
        let mut state = KylverState::new(
            display.handle(),
            "kylver-nested-unit-test".to_owned(),
            size,
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        let env = SessionEnv::for_compositor(
            "wayland-nested",
            Some(Path::new("/tmp/k.sock")),
            "default",
            24,
            [],
        );

        let mut run_case = |publish: bool, runner: MockRunner| {
            let mut activation = NestedActivationEnv::new(SessionEnvSync::with_runner(runner));
            let active = activation.sync_startup(&env, publish && !state.headless_mode);
            state.suppress_activation_env = !active;
            let allowed = state.should_publish_activation_env();
            let restored = activation.restore_on_exit();
            let second_restore = activation.restore_on_exit();
            (
                active,
                allowed,
                restored,
                second_restore,
                activation.runner().calls().len(),
            )
        };

        let default_cfg = CompositorConfig::default();
        assert_eq!(
            run_case(default_cfg.publish_activation_env, MockRunner::default()),
            (false, false, false, false, 0)
        );
        assert_eq!(env.get("WAYLAND_DISPLAY"), Some("wayland-nested"));

        let prior = ok_out("WAYLAND_DISPLAY=wayland-0\nDISPLAY=:0\n");
        assert_eq!(
            run_case(true, MockRunner::with_responses([prior])),
            (true, true, true, false, 6)
        );
        assert_eq!(
            run_case(true, MockRunner::with_responses([fail_out(1, "no bus")])),
            (false, false, false, false, 1)
        );

        let dbus_only = MockRunner::with_responses([
            ok_out("WAYLAND_DISPLAY=wayland-0\nDISPLAY=:0\n"),
            fail_out(1, "denied"),
        ]);
        let mut activation = NestedActivationEnv::new(SessionEnvSync::with_runner(dbus_only));
        let active = activation.sync_startup(&env, !state.headless_mode);
        state.suppress_activation_env = !active;
        assert!(!active);
        assert!(state.suppress_activation_env);
        assert!(!state.should_publish_activation_env());
        assert!(activation.restore_on_exit());
        assert!(!activation.restore_on_exit());
        let calls = activation.runner().calls();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[3].program, "dbus-update-activation-environment");
        assert!(!calls[3].args.contains(&"--systemd".to_owned()));
    }

    #[test]
    fn bootstrap_waits_for_prior_deactivating_service_and_resets_all_units() {
        let runner = MockRunner::with_responses([
            ok_out("[Unit]\nDescription=Kylver\n"), // cat kylver.service
            ok_out(""),                             // set-environment
            ok_out(""),                             // unset-environment KYLVER_NO_SHELL
            ok_out(""),                             // reset-failed
            ok_out(""),                             // start --no-block kylver-session.target
            ok_out("deactivating\n"),               // prior instance still stopping
            ok_out("activating\n"),                 // new instance starting
            ok_out("active\n"),                     // new instance ready
            ok_out("deactivating\n"),               // new instance stopping
            ok_out(""),                             // stop targets
            ok_out(""),                             // unset-environment
        ]);
        let bootstrap = SessionSupervisorBootstrap::with_runner(
            SessionBootstrapConfig {
                allow_systemd: true,
                poll_interval: Duration::ZERO,
                command_timeout: SESSION_COMMAND_TIMEOUT,
                ..SessionBootstrapConfig::default()
            },
            runner,
        );

        let action = bootstrap
            .run_with_env_and_signals(&BTreeMap::new(), None)
            .expect("bootstrap must wait through prior deactivating state");
        assert_eq!(action, SessionEntryAction::ManagedSessionCompleted);

        let calls = bootstrap.runner.calls();
        assert_eq!(calls.len(), 11);
        assert_eq!(
            calls[3].args,
            vec![
                "--user",
                "reset-failed",
                "kylver.service",
                "kylver-shell.service",
                "kylver-broker.service",
                "xdg-desktop-portal-kylver.service",
            ]
        );
        assert_eq!(
            calls[9].timeout,
            Some(super::SESSION_TEARDOWN_TIMEOUT),
            "session teardown stop must use teardown_timeout"
        );
        assert_teardown(&calls[9], &calls[10]);
    }

    #[test]
    fn teardown_uses_teardown_timeout_and_unsets_env_when_stop_times_out() {
        let timed_out = Ok(CommandOutput {
            status_code: None,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: true,
        });
        let runner = MockRunner::with_responses([
            ok_out("[Unit]\nDescription=Kylver\n"), // cat kylver.service
            ok_out(""),                             // set-environment
            ok_out(""),                             // unset-environment KYLVER_NO_SHELL
            ok_out(""),                             // reset-failed
            ok_out(""),                             // start --no-block kylver-session.target
            ok_out("active\n"),                     // show ActiveState -> active
            ok_out("inactive\n"),                   // show ActiveState -> inactive
            timed_out,                              // stop targets times out
            ok_out(""),                             // unset-environment still executes
        ]);
        let custom_teardown = Duration::from_secs(12);
        let bootstrap = SessionSupervisorBootstrap::with_runner(
            SessionBootstrapConfig {
                allow_systemd: true,
                no_shell: false,
                poll_interval: Duration::ZERO,
                command_timeout: SESSION_COMMAND_TIMEOUT,
                teardown_timeout: custom_teardown,
            },
            runner,
        );

        let action = bootstrap
            .run_with_env_and_signals(&BTreeMap::new(), None)
            .expect("timed out stop must still complete teardown");
        assert_eq!(action, SessionEntryAction::ManagedSessionCompleted);

        let calls = bootstrap.runner.calls();
        assert_eq!(calls.len(), 9);
        assert_eq!(calls[7].timeout, Some(custom_teardown));
        assert_eq!(calls[8].timeout, Some(SESSION_COMMAND_TIMEOUT));
        assert_teardown(&calls[7], &calls[8]);
    }

    #[test]
    fn bootstrap_survives_long_deactivating_followed_by_inactive_transition() {
        let mut responses = vec![
            ok_out("[Unit]\nDescription=Kylver\n"), // cat kylver.service
            ok_out(""),                             // set-environment
            ok_out(""),                             // unset-environment KYLVER_NO_SHELL
            ok_out(""),                             // reset-failed
            ok_out(""),                             // start --no-block kylver-session.target
        ];
        // 25 polls (> STARTUP_TRANSITION_GRACE_POLLS) while prior instance shuts down
        for _ in 0..25 {
            responses.push(ok_out("deactivating\n"));
        }
        responses.extend([
            ok_out("inactive\n"),     // brief dead gap before replacement starts
            ok_out("activating\n"),   // replacement starting
            ok_out("active\n"),       // replacement ready
            ok_out("deactivating\n"), // clean exit of replacement
            ok_out(""),               // stop targets
            ok_out(""),               // unset-environment
        ]);
        let bootstrap = SessionSupervisorBootstrap::with_runner(
            SessionBootstrapConfig {
                allow_systemd: true,
                poll_interval: Duration::ZERO,
                command_timeout: SESSION_COMMAND_TIMEOUT,
                ..SessionBootstrapConfig::default()
            },
            MockRunner::with_responses(responses),
        );

        let action = bootstrap
            .run_with_env_and_signals(&BTreeMap::new(), None)
            .expect("deactivating -> inactive -> activating must not abort startup");
        assert_eq!(action, SessionEntryAction::ManagedSessionCompleted);

        let calls = bootstrap.runner.calls();
        assert_eq!(calls.len(), 5 + 25 + 4 + 2);
        assert_teardown(&calls[calls.len() - 2], &calls[calls.len() - 1]);
    }

    #[test]
    fn bootstrap_no_shell_imports_env_and_starts_non_shell_units_directly() {
        let runner = MockRunner::with_responses([
            ok_out("[Unit]\nDescription=Kylver\n"), // cat kylver.service
            ok_out(""),                             // set-environment (includes KYLVER_NO_SHELL=1)
            ok_out(""),                             // reset-failed
            ok_out("enabled\n"),                    // is-enabled kylver-shell.service
            ok_out(""),                             // start non-shell units directly
            ok_out("active\n"),                     // show ActiveState -> active
            ok_out("inactive\n"),                   // show ActiveState -> inactive
            ok_out(""),                             // stop targets
            ok_out(""),                             // unset-environment
        ]);
        let bootstrap = SessionSupervisorBootstrap::with_runner(
            SessionBootstrapConfig {
                allow_systemd: true,
                no_shell: true,
                poll_interval: Duration::ZERO,
                command_timeout: SESSION_COMMAND_TIMEOUT,
                ..SessionBootstrapConfig::default()
            },
            runner,
        );

        let mut inherited = BTreeMap::new();
        inherited.insert(kylver_tokens::NO_SHELL_ENV_VAR.to_owned(), "yes".to_owned());
        let action = bootstrap
            .run_with_env_and_signals(&inherited, None)
            .expect("no-shell bootstrap");
        assert_eq!(action, SessionEntryAction::ManagedSessionCompleted);

        let calls = bootstrap.runner.calls();
        assert_eq!(calls.len(), 9);
        assert!(calls[1].args.contains(&"KYLVER_NO_SHELL=1".to_owned()));
        assert_eq!(
            calls[3].args,
            vec!["--user", "is-enabled", super::KYLVER_SHELL_SERVICE]
        );
        assert_eq!(
            calls[4].args,
            vec![
                "--user",
                "start",
                "--no-block",
                "kylver.service",
                "kylver-broker.service",
                "xdg-desktop-portal-kylver.service",
                "xdg-desktop-autostart.target",
            ]
        );
        assert!(calls[8].args.contains(&"KYLVER_NO_SHELL".to_owned()));
    }

    #[test]
    fn bootstrap_config_disabled_unsets_stale_env_and_starts_non_shell_units() {
        let runner = MockRunner::with_responses([
            ok_out("[Unit]\nDescription=Kylver\n"), // cat kylver.service
            ok_out(""),                             // set-environment (no KYLVER_NO_SHELL)
            ok_out(""),                             // unset-environment KYLVER_NO_SHELL
            ok_out(""),                             // reset-failed
            fail_out(1, "disabled\n"),              // is-enabled kylver-shell.service
            ok_out(""),                             // start non-shell units directly
            ok_out("active\n"),                     // show ActiveState -> active
            ok_out("inactive\n"),                   // show ActiveState -> inactive
            ok_out(""),                             // stop targets
            ok_out(""),                             // unset-environment
        ]);
        let bootstrap = SessionSupervisorBootstrap::with_runner(
            SessionBootstrapConfig {
                allow_systemd: true,
                no_shell: true,
                poll_interval: Duration::ZERO,
                command_timeout: SESSION_COMMAND_TIMEOUT,
                ..SessionBootstrapConfig::default()
            },
            runner,
        );

        let action = bootstrap
            .run_with_env_and_signals(&BTreeMap::new(), None)
            .expect("config-disabled bootstrap");
        assert_eq!(action, SessionEntryAction::ManagedSessionCompleted);

        let calls = bootstrap.runner.calls();
        assert_eq!(calls.len(), 10);
        assert!(
            !calls[1]
                .args
                .iter()
                .any(|a| a.starts_with("KYLVER_NO_SHELL="))
        );
        assert_eq!(
            calls[2].args,
            vec!["--user", "unset-environment", "KYLVER_NO_SHELL"]
        );
        assert_eq!(
            calls[5].args,
            vec![
                "--user",
                "start",
                "--no-block",
                "kylver.service",
                "kylver-broker.service",
                "xdg-desktop-portal-kylver.service",
                "xdg-desktop-autostart.target",
            ]
        );
    }
}
