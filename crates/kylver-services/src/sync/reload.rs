//! Safe, zero-shell post-write reload runners (native `/proc` + `rustix` same-UID/EUID signaling,
//! direct `gsettings get`/`set` with `--` flag guard, and bounded non-shell allowlisted commands)
//! plus a mock runner for hermetic tests.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use kylver_luau::{
    SyncScalar, SyncSignalKind, is_forbidden_dbus_destination, is_forbidden_shell_program,
};
use rustix::process::{Pid, Signal, geteuid, getuid, kill_process};

use crate::ServiceError;

/// Hard wall-clock timeout enforced on direct reload subprocesses (`gsettings`, allowlisted
/// commands).
pub const RELOAD_COMMAND_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum bytes retained in memory from a reload command's stdout or stderr pipe (64 KiB).
pub const MAX_RELOAD_PIPE_BYTES: usize = 64 * 1024;

/// Maximum grace period spent waiting for a pipe drainer thread to observe EOF after the direct
/// child process has already exited (prevents hanging on detached grandchild FDs).
const PIPE_EOF_GRACE: Duration = Duration::from_millis(100);

/// Abstraction over host reload side effects (`signal`, `gsettings`, `command`, `dbus`) enabling
/// deterministic offline testing without touching live processes or D-Bus.
pub trait ReloadRunner: Send + Sync {
    /// Sends `signal` to all running same-UID/EUID processes whose `/proc/<pid>/comm` equals
    /// `process` (excluding the current process). Returns the number of processes signaled.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `/proc` cannot be inspected or the process name is invalid.
    fn send_signal(&self, process: &str, signal: SyncSignalKind) -> Result<usize, ServiceError>;

    /// Applies `value` to GSettings `schema`/`key` if the current value differs. Returns `Ok(true)`
    /// if the setting was mutated, or `Ok(false)` if it already matched.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `gsettings` fails to run or returns an error.
    fn apply_gsettings(
        &self,
        schema: &str,
        key: &str,
        value: &SyncScalar,
    ) -> Result<bool, ServiceError>;

    /// Runs an allowlisted non-shell executable directly via argv (no `sh -c`, 2-second timeout).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `program` is forbidden, fails to spawn, times out, or exits
    /// non-zero.
    fn run_command(&self, program: &str, args: &[String]) -> Result<(), ServiceError>;

    /// Invokes a manifest-allowlisted session D-Bus reload method.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the destination is forbidden or the invocation fails.
    fn invoke_dbus(
        &self,
        destination: &str,
        path: &str,
        interface: &str,
        method: &str,
        args: &[serde_json::Value],
    ) -> Result<(), ServiceError>;
}

/// Live Linux host implementation of [`ReloadRunner`].
#[derive(Clone, Copy, Debug, Default)]
pub struct HostReloadRunner;

impl HostReloadRunner {
    /// Creates a new live [`HostReloadRunner`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl ReloadRunner for HostReloadRunner {
    fn send_signal(&self, process: &str, signal: SyncSignalKind) -> Result<usize, ServiceError> {
        let trimmed = process.trim();
        if trimmed.is_empty()
            || trimmed.contains('/')
            || trimmed.contains('\\')
            || trimmed.contains('\0')
        {
            return Err(ServiceError::InvalidArgs(format!(
                "invalid reload signal process name `{process}`"
            )));
        }

        let my_uid = getuid().as_raw();
        let my_euid = geteuid().as_raw();
        let my_pid = std::process::id();
        let matching_pids =
            find_matching_pids_with_uids_in(Path::new("/proc"), trimmed, my_uid, my_euid, my_pid)?;
        let rustix_sig = match signal {
            SyncSignalKind::Usr1 => Signal::USR1,
            SyncSignalKind::Usr2 => Signal::USR2,
            SyncSignalKind::Hup => Signal::HUP,
        };

        let mut signaled = 0usize;
        for pid in matching_pids {
            let Ok(raw_pid) = i32::try_from(pid) else {
                continue;
            };
            let Some(target_pid) = Pid::from_raw(raw_pid) else {
                continue;
            };
            match kill_process(target_pid, rustix_sig) {
                Ok(()) => signaled += 1,
                Err(rustix::io::Errno::SRCH) => {
                    // Process exited between `/proc` scan and `kill` — harmless race.
                }
                Err(err) => {
                    tracing::debug!(
                        pid,
                        process = trimmed,
                        signal = %signal,
                        error = %err,
                        "failed to send sync reload signal"
                    );
                }
            }
        }

        Ok(signaled)
    }

    fn apply_gsettings(
        &self,
        schema: &str,
        key: &str,
        value: &SyncScalar,
    ) -> Result<bool, ServiceError> {
        let get_args = [
            "get".to_owned(),
            "--".to_owned(),
            schema.to_owned(),
            key.to_owned(),
        ];
        let get_out = run_direct_command("gsettings", &get_args, RELOAD_COMMAND_TIMEOUT, true)?;
        if gsettings_values_equal(&get_out, value) {
            return Ok(false);
        }

        let formatted = format_gsettings_value(value);
        let set_args = [
            "set".to_owned(),
            "--".to_owned(),
            schema.to_owned(),
            key.to_owned(),
            formatted,
        ];
        let _ = run_direct_command("gsettings", &set_args, RELOAD_COMMAND_TIMEOUT, false)?;
        Ok(true)
    }

    fn run_command(&self, program: &str, args: &[String]) -> Result<(), ServiceError> {
        if program.trim().is_empty()
            || program.contains('/')
            || program.contains('\\')
            || program.contains('\0')
            || is_forbidden_shell_program(program)
        {
            return Err(ServiceError::PermissionDenied(format!(
                "refusing to execute forbidden reload program `{program}`"
            )));
        }
        let _ = run_direct_command(program, args, RELOAD_COMMAND_TIMEOUT, false)?;
        Ok(())
    }

    fn invoke_dbus(
        &self,
        destination: &str,
        _path: &str,
        _interface: &str,
        _method: &str,
        _args: &[serde_json::Value],
    ) -> Result<(), ServiceError> {
        if is_forbidden_dbus_destination(destination) {
            return Err(ServiceError::PermissionDenied(format!(
                "refusing to invoke forbidden D-Bus destination `{destination}`"
            )));
        }
        Err(ServiceError::Dbus(format!(
            "direct D-Bus reload invocation for `{destination}` is not enabled in this build"
        )))
    }
}

/// Scans a `/proc`-compatible directory tree and returns sorted PIDs whose real AND effective UIDs
/// both match `expected_uid` and whose `comm` matches `process` exactly (never returning
/// `self_pid`).
///
/// # Errors
/// Returns [`ServiceError::Io`] if `proc_root` cannot be read.
pub fn find_matching_pids_in(
    proc_root: &Path,
    process: &str,
    expected_uid: u32,
    self_pid: u32,
) -> Result<Vec<u32>, ServiceError> {
    find_matching_pids_with_uids_in(proc_root, process, expected_uid, expected_uid, self_pid)
}

/// Scans a `/proc`-compatible directory tree and returns sorted PIDs whose real UID matches
/// `expected_real_uid`, effective UID matches `expected_euid`, and `comm` matches `process`
/// exactly (never returning `self_pid`).
///
/// # Errors
/// Returns [`ServiceError::Io`] if `proc_root` cannot be read.
pub fn find_matching_pids_with_uids_in(
    proc_root: &Path,
    process: &str,
    expected_real_uid: u32,
    expected_euid: u32,
    self_pid: u32,
) -> Result<Vec<u32>, ServiceError> {
    let entries = fs::read_dir(proc_root)?;
    let mut matched = Vec::new();

    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        if pid == 0 || pid == self_pid {
            continue;
        }

        let pid_dir = entry.path();
        let Ok(comm_raw) = fs::read_to_string(pid_dir.join("comm")) else {
            continue;
        };
        if comm_raw.trim_end_matches(['\n', '\r']) != process {
            continue;
        }

        let Ok(status_raw) = fs::read_to_string(pid_dir.join("status")) else {
            continue;
        };
        if parse_proc_status_uids(&status_raw) == Some((expected_real_uid, expected_euid)) {
            matched.push(pid);
        }
    }

    matched.sort_unstable();
    Ok(matched)
}

/// Parses the real UID (first column) and effective UID (second column) from the `Uid:` line of
/// Linux `/proc/<pid>/status`.
#[must_use]
pub fn parse_proc_status_uids(status: &str) -> Option<(u32, u32)> {
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            let mut cols = rest.split_whitespace();
            let real_uid = cols.next()?.parse::<u32>().ok()?;
            let eff_uid = cols.next()?.parse::<u32>().ok()?;
            return Some((real_uid, eff_uid));
        }
    }
    None
}

/// Parses the real UID (first numeric column on the `Uid:` line) from Linux `/proc/<pid>/status`.
#[must_use]
pub fn parse_proc_status_real_uid(status: &str) -> Option<u32> {
    parse_proc_status_uids(status).map(|(real_uid, _)| real_uid)
}

/// Formats a [`SyncScalar`] as a `gsettings set` GVariant value string.
#[must_use]
pub fn format_gsettings_value(value: &SyncScalar) -> String {
    match value {
        SyncScalar::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
        SyncScalar::Int(i) => i.to_string(),
        SyncScalar::Float(f) => f.to_string(),
        SyncScalar::String(s) => {
            let mut escaped = String::with_capacity(s.len() + 2);
            escaped.push('\'');
            for ch in s.chars() {
                match ch {
                    '\\' => escaped.push_str("\\\\"),
                    '\'' => escaped.push_str("\\'"),
                    '\n' => escaped.push_str("\\n"),
                    '\r' => escaped.push_str("\\r"),
                    '\t' => escaped.push_str("\\t"),
                    other => escaped.push(other),
                }
            }
            escaped.push('\'');
            escaped
        }
    }
}

/// Compares `gsettings get` stdout against a desired [`SyncScalar`] value.
#[must_use]
pub fn gsettings_values_equal(current_stdout: &str, desired: &SyncScalar) -> bool {
    let trimmed = current_stdout.trim();
    match desired {
        SyncScalar::Bool(b) => trimmed == if *b { "true" } else { "false" },
        SyncScalar::Int(i) => {
            let numeric = trimmed.rsplit_once(' ').map_or(trimmed, |(_, rhs)| rhs);
            numeric.parse::<i64>().is_ok_and(|cur| cur == *i)
        }
        SyncScalar::Float(f) => {
            let numeric = trimmed.rsplit_once(' ').map_or(trimmed, |(_, rhs)| rhs);
            numeric
                .parse::<f64>()
                .is_ok_and(|cur| (cur - *f).abs() < 1e-6)
        }
        SyncScalar::String(s) => {
            trimmed == format_gsettings_value(desired)
                || trimmed == s
                || trimmed
                    .strip_prefix('\'')
                    .and_then(|rest| rest.strip_suffix('\''))
                    .is_some_and(|inner| unescape_gvariant_single_quoted(inner) == *s)
        }
    }
}

fn unescape_gvariant_single_quoted(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && let Some(next) = chars.next()
        {
            match next {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '\\' => out.push('\\'),
                '\'' => out.push('\''),
                '"' => out.push('"'),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn spawn_bounded_pipe_drainer<R: Read + Send + 'static>(
    mut reader: R,
    cap: usize,
) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut captured = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if captured.len() < cap {
                        let take = (cap - captured.len()).min(n);
                        captured.extend_from_slice(&chunk[..take]);
                    }
                }
                Err(_) => break,
            }
        }
        let _ = tx.send(captured);
    });
    rx
}

pub(crate) fn run_direct_command(
    program: &str,
    args: &[String],
    timeout: Duration,
    capture_stdout: bool,
) -> Result<String, ServiceError> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(if capture_stdout {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|source| ServiceError::Spawn {
        command: format!("{program} {}", args.join(" ")),
        source,
    })?;

    let stdout_rx = if capture_stdout {
        child
            .stdout
            .take()
            .map(|pipe| spawn_bounded_pipe_drainer(pipe, MAX_RELOAD_PIPE_BYTES))
    } else {
        None
    };
    let stderr_rx = child
        .stderr
        .take()
        .map(|pipe| spawn_bounded_pipe_drainer(pipe, MAX_RELOAD_PIPE_BYTES));

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ServiceError::Config(format!(
                        "command `{program}` timed out after {} ms",
                        timeout.as_millis()
                    )));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    };

    let pipe_wait = deadline
        .saturating_duration_since(Instant::now())
        .min(PIPE_EOF_GRACE);

    if !status.success() {
        let stderr_bytes = stderr_rx
            .and_then(|rx| rx.recv_timeout(pipe_wait).ok())
            .unwrap_or_default();
        let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_owned();
        return Err(ServiceError::Config(format!(
            "command `{program}` exited with {status}: {stderr}"
        )));
    }

    let stdout_bytes = stdout_rx
        .and_then(|rx| rx.recv_timeout(pipe_wait).ok())
        .unwrap_or_default();
    Ok(String::from_utf8_lossy(&stdout_bytes).into_owned())
}

/// Recorded D-Bus reload invocation tuple `(destination, path, interface, method, args)`.
pub type RecordedDbusCall = (String, String, String, String, Vec<serde_json::Value>);

/// Recorded mock reload invocation log for deterministic unit and integration tests.
#[derive(Debug, Default)]
pub struct MockReloadRunner {
    signals: Mutex<Vec<(String, SyncSignalKind)>>,
    gsettings_state: Mutex<BTreeMap<(String, String), SyncScalar>>,
    gsettings_writes: Mutex<Vec<(String, String, SyncScalar)>>,
    commands: Mutex<Vec<(String, Vec<String>)>>,
    dbus_calls: Mutex<Vec<RecordedDbusCall>>,
}

impl MockReloadRunner {
    /// Creates an empty [`MockReloadRunner`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns all recorded `(process, signal)` calls in invocation order.
    #[must_use]
    pub fn recorded_signals(&self) -> Vec<(String, SyncSignalKind)> {
        self.signals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns all recorded mutating GSettings `(schema, key, value)` writes in order.
    #[must_use]
    pub fn recorded_gsettings_writes(&self) -> Vec<(String, String, SyncScalar)> {
        self.gsettings_writes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns all recorded `(program, args)` command invocations in order.
    #[must_use]
    pub fn recorded_commands(&self) -> Vec<(String, Vec<String>)> {
        self.commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns all recorded D-Bus reload invocations in order.
    #[must_use]
    pub fn recorded_dbus_calls(&self) -> Vec<RecordedDbusCall> {
        self.dbus_calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl ReloadRunner for MockReloadRunner {
    fn send_signal(&self, process: &str, signal: SyncSignalKind) -> Result<usize, ServiceError> {
        self.signals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((process.to_owned(), signal));
        Ok(1)
    }

    fn apply_gsettings(
        &self,
        schema: &str,
        key: &str,
        value: &SyncScalar,
    ) -> Result<bool, ServiceError> {
        let mut state = self
            .gsettings_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry_key = (schema.to_owned(), key.to_owned());
        if state.get(&entry_key) == Some(value) {
            return Ok(false);
        }
        state.insert(entry_key, value.clone());
        drop(state);

        self.gsettings_writes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((schema.to_owned(), key.to_owned(), value.clone()));
        Ok(true)
    }

    fn run_command(&self, program: &str, args: &[String]) -> Result<(), ServiceError> {
        self.commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((program.to_owned(), args.to_vec()));
        Ok(())
    }

    fn invoke_dbus(
        &self,
        destination: &str,
        path: &str,
        interface: &str,
        method: &str,
        args: &[serde_json::Value],
    ) -> Result<(), ServiceError> {
        self.dbus_calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((
                destination.to_owned(),
                path.to_owned(),
                interface.to_owned(),
                method.to_owned(),
                args.to_vec(),
            ));
        Ok(())
    }
}
