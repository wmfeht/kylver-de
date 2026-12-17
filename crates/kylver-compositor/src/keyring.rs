// SPDX-License-Identifier: MIT

//! Optional `gnome-keyring-daemon` startup unlock and whitelisted environment bridge.
//!
//! Only `GNOME_KEYRING_CONTROL`, `GNOME_KEYRING_PID`, and `SSH_AUTH_SOCK` are ever accepted from
//! `gnome-keyring-daemon --start` stdout; all other keys and malformed lines are ignored. When
//! `gnome-keyring-daemon` is not installed or fails to respond within [`KEYRING_UNLOCK_TIMEOUT`],
//! session startup degrades silently with an empty export list.

use std::{
    collections::BTreeMap, ffi::OsStr, fs, os::unix::fs::PermissionsExt, path::Path, time::Duration,
};

use tracing::{debug, warn};

use crate::session::{CommandRunner, SystemCommandRunner};

/// Executable name probed on `$PATH` before attempting keyring startup.
pub const KEYRING_DAEMON_BINARY: &str = "gnome-keyring-daemon";

/// Hard timeout enforced when invoking `gnome-keyring-daemon --start` (`2 s`).
pub const KEYRING_UNLOCK_TIMEOUT: Duration = Duration::from_secs(2);

/// Strict whitelist of environment variable names accepted from `gnome-keyring-daemon --start`.
pub const ALLOWED_KEYRING_ENV_KEYS: &[&str] = &[
    "GNOME_KEYRING_CONTROL",
    "GNOME_KEYRING_PID",
    "SSH_AUTH_SOCK",
];

/// Parses `KEY=VALUE` lines emitted by `gnome-keyring-daemon --start`, whitelisting only
/// `GNOME_KEYRING_CONTROL`, `GNOME_KEYRING_PID`, and `SSH_AUTH_SOCK`.
///
/// Malformed lines, comments, empty values, values containing control characters, and arbitrary
/// non-whitelisted environment variables are silently ignored. If a whitelisted key appears
/// multiple times, the last valid value wins while preserving first-seen key order.
#[must_use]
pub fn parse_keyring_env_output(stdout: &str) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = Vec::new();

    for (key, value) in stdout.lines().filter_map(parse_keyring_env_line) {
        if let Some((_, existing_value)) = pairs.iter_mut().find(|(k, _)| k == key) {
            value.clone_into(existing_value);
        } else {
            pairs.push((key.to_owned(), value.to_owned()));
        }
    }

    pairs
}

fn parse_keyring_env_line(raw_line: &str) -> Option<(&str, &str)> {
    let line = raw_line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (raw_key, raw_value) = line.split_once('=')?;
    let key = raw_key.trim();
    if !ALLOWED_KEYRING_ENV_KEYS.contains(&key) {
        return None;
    }
    let value = raw_value.trim();
    if value.is_empty() || value.chars().any(char::is_control) {
        return None;
    }
    Some((key, value))
}

/// Returns the `--components=...` argument passed to `gnome-keyring-daemon --start`.
///
/// Includes `ssh` only when the session does not already provide an `SSH_AUTH_SOCK`.
#[must_use]
pub const fn keyring_components_arg(existing_ssh_auth_sock: bool) -> &'static str {
    if existing_ssh_auth_sock {
        "--components=pkcs11,secrets"
    } else {
        "--components=pkcs11,secrets,ssh"
    }
}

/// Attempts to unlock/start `gnome-keyring-daemon` using the host's `$PATH` and a bounded
/// [`KEYRING_UNLOCK_TIMEOUT`] (`2 s`), returning whitelisted `(KEY, VALUE)` pairs ready to merge
/// into [`crate::session::SessionEnv`].
///
/// Degrades silently (returning an empty `Vec`) when `gnome-keyring-daemon` is not installed,
/// exits non-zero, or times out.
#[must_use]
pub fn try_unlock_keyring(existing_ssh_auth_sock: bool) -> Vec<(String, String)> {
    let path_env = std::env::var_os("PATH");
    try_unlock_keyring_with(
        &SystemCommandRunner,
        path_env.as_deref(),
        existing_ssh_auth_sock,
    )
}

/// Convenience wrapper around [`try_unlock_keyring`] that checks whether `SSH_AUTH_SOCK` is
/// already set and non-empty in the current process environment.
#[must_use]
pub fn try_unlock_keyring_from_env() -> Vec<(String, String)> {
    let has_ssh_sock = std::env::var_os("SSH_AUTH_SOCK").is_some_and(|v| !v.is_empty());
    try_unlock_keyring(has_ssh_sock)
}

/// Pure, runner- and `$PATH`-injectable implementation backing [`try_unlock_keyring`].
#[must_use]
pub fn try_unlock_keyring_with<R: CommandRunner>(
    runner: &R,
    path_env: Option<&OsStr>,
    existing_ssh_auth_sock: bool,
) -> Vec<(String, String)> {
    if !binary_exists_on_path(KEYRING_DAEMON_BINARY, path_env) {
        debug!("gnome-keyring-daemon not found on PATH; skipping keyring unlock");
        return Vec::new();
    }

    let components = keyring_components_arg(existing_ssh_auth_sock);
    let args = ["--start", components];
    match runner.run_with_timeout(
        KEYRING_DAEMON_BINARY,
        &args,
        &BTreeMap::new(),
        KEYRING_UNLOCK_TIMEOUT,
    ) {
        Ok(output) if output.success() => {
            let mut parsed = parse_keyring_env_output(&output.stdout);
            if existing_ssh_auth_sock {
                // An already-running pam_gnome_keyring daemon may still echo SSH_AUTH_SOCK even
                // when `--components=pkcs11,secrets` is passed; never clobber a pre-existing agent.
                parsed.retain(|(key, _)| key != "SSH_AUTH_SOCK");
            }
            debug!(
                exported_keys = parsed.len(),
                existing_ssh_auth_sock, "gnome-keyring-daemon initialized"
            );
            parsed
        }
        Ok(output) if output.timed_out => {
            warn!(
                timeout_secs = KEYRING_UNLOCK_TIMEOUT.as_secs(),
                "gnome-keyring-daemon timed out during session startup"
            );
            Vec::new()
        }
        Ok(output) => {
            debug!(
                status = ?output.status_code,
                stderr = %output.stderr.trim(),
                "gnome-keyring-daemon exited non-zero; continuing without keyring env"
            );
            Vec::new()
        }
        Err(err) => {
            debug!(
                error = %err,
                "failed to launch gnome-keyring-daemon; continuing without keyring env"
            );
            Vec::new()
        }
    }
}

/// Returns `true` if `binary_name` resolves to an executable regular file in `path_env`.
pub(crate) fn binary_exists_on_path(binary_name: &str, path_env: Option<&OsStr>) -> bool {
    if binary_name.is_empty() {
        return false;
    }
    let path = Path::new(binary_name);
    if path.is_absolute() || binary_name.contains('/') {
        return is_executable_file(path);
    }
    let Some(raw_path) = path_env else {
        return false;
    };
    std::env::split_paths(raw_path)
        .any(|dir| !dir.as_os_str().is_empty() && is_executable_file(&dir.join(binary_name)))
}

/// Returns `true` if `path` exists (following symlinks), is a regular file, and has any POSIX
/// execute bit set.
pub(crate) fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap, ffi::OsString, fs, os::unix::fs::PermissionsExt, sync::Mutex,
        time::Duration,
    };

    use tempfile::TempDir;

    use super::{
        KEYRING_DAEMON_BINARY, KEYRING_UNLOCK_TIMEOUT, keyring_components_arg,
        parse_keyring_env_output, try_unlock_keyring_with,
    };
    use crate::session::{CommandOutput, CommandRunner};

    #[derive(Debug, Default)]
    struct RecordingRunner {
        calls: Mutex<Vec<(String, Vec<String>, Duration)>>,
        next_output: Mutex<Option<std::io::Result<CommandOutput>>>,
    }

    impl RecordingRunner {
        fn with_output(output: std::io::Result<CommandOutput>) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                next_output: Mutex::new(Some(output)),
            }
        }
    }

    impl CommandRunner for RecordingRunner {
        fn run_with_timeout(
            &self,
            program: &str,
            args: &[&str],
            _envs: &BTreeMap<String, String>,
            timeout: Duration,
        ) -> std::io::Result<CommandOutput> {
            self.calls.lock().expect("lock calls").push((
                program.to_owned(),
                args.iter().map(|s| (*s).to_owned()).collect(),
                timeout,
            ));
            self.next_output
                .lock()
                .expect("lock next_output")
                .take()
                .unwrap_or_else(|| {
                    Ok(CommandOutput {
                        status_code: Some(0),
                        stdout: String::new(),
                        stderr: String::new(),
                        timed_out: false,
                    })
                })
        }

        fn spawn_detached(
            &self,
            _program: &str,
            _args: &[&str],
            _envs: &BTreeMap<String, String>,
        ) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn create_fake_keyring_bin(dir: &TempDir) -> OsString {
        let bin = dir.path().join(KEYRING_DAEMON_BINARY);
        fs::write(&bin, "#!/bin/sh\n").expect("write fake binary");
        let mut perms = fs::metadata(&bin).expect("stat fake binary").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&bin, perms).expect("chmod fake binary");
        dir.path().as_os_str().to_owned()
    }

    #[test]
    fn parse_keyring_env_output_whitelists_only_expected_keys() {
        let raw = "\
# comment line
GNOME_KEYRING_CONTROL=/run/user/1000/keyring
PATH=/tmp/evil
LD_PRELOAD=/tmp/libevil.so
SSH_AUTH_SOCK=/run/user/1000/keyring/ssh
WAYLAND_DISPLAY=evil-wayland
GNOME_KEYRING_PID=4242
MALFORMED_LINE_WITHOUT_EQUALS
SSH_AUTH_SOCK=
export GNOME_KEYRING_CONTROL=/should/be/ignored
GNOME_KEYRING_CONTROL=/run/user/1000/keyring-v2
";

        let parsed = parse_keyring_env_output(raw);
        assert_eq!(
            parsed,
            vec![
                (
                    "GNOME_KEYRING_CONTROL".to_owned(),
                    "/run/user/1000/keyring-v2".to_owned(),
                ),
                (
                    "SSH_AUTH_SOCK".to_owned(),
                    "/run/user/1000/keyring/ssh".to_owned(),
                ),
                ("GNOME_KEYRING_PID".to_owned(), "4242".to_owned()),
            ]
        );
    }

    #[test]
    fn components_arg_omits_ssh_when_existing_agent_present() {
        assert_eq!(
            keyring_components_arg(false),
            "--components=pkcs11,secrets,ssh"
        );
        assert_eq!(keyring_components_arg(true), "--components=pkcs11,secrets");
    }

    #[test]
    fn try_unlock_keyring_skips_when_binary_absent_on_path() {
        let empty_dir = TempDir::new().expect("create empty dir");
        let runner = RecordingRunner::default();
        let out = try_unlock_keyring_with(&runner, Some(empty_dir.path().as_os_str()), false);
        assert!(out.is_empty());
        assert!(
            runner.calls.lock().expect("lock calls").is_empty(),
            "must not invoke runner when gnome-keyring-daemon is absent"
        );
    }

    #[test]
    fn try_unlock_keyring_invokes_with_two_second_timeout_and_parses_output() {
        let bin_dir = TempDir::new().expect("create bin dir");
        let path_env = create_fake_keyring_bin(&bin_dir);
        let runner = RecordingRunner::with_output(Ok(CommandOutput {
            status_code: Some(0),
            stdout: "GNOME_KEYRING_CONTROL=/run/user/1000/keyring\nSSH_AUTH_SOCK=/run/user/1000/keyring/ssh\nIGNORED=1\n".to_owned(),
            stderr: String::new(),
            timed_out: false,
        }));

        let out = try_unlock_keyring_with(&runner, Some(&path_env), false);
        assert_eq!(
            out,
            vec![
                (
                    "GNOME_KEYRING_CONTROL".to_owned(),
                    "/run/user/1000/keyring".to_owned(),
                ),
                (
                    "SSH_AUTH_SOCK".to_owned(),
                    "/run/user/1000/keyring/ssh".to_owned(),
                ),
            ]
        );

        let calls = runner.calls.lock().expect("lock calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "gnome-keyring-daemon");
        assert_eq!(
            calls[0].1,
            vec!["--start", "--components=pkcs11,secrets,ssh"]
        );
        assert_eq!(calls[0].2, KEYRING_UNLOCK_TIMEOUT);
    }

    #[test]
    fn try_unlock_keyring_degrades_silently_on_timeout_or_failure() {
        let bin_dir = TempDir::new().expect("create bin dir");
        let path_env = create_fake_keyring_bin(&bin_dir);

        let timed_out_runner = RecordingRunner::with_output(Ok(CommandOutput {
            status_code: None,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: true,
        }));
        assert!(try_unlock_keyring_with(&timed_out_runner, Some(&path_env), true).is_empty());

        let failed_runner = RecordingRunner::with_output(Ok(CommandOutput {
            status_code: Some(1),
            stdout: "GNOME_KEYRING_CONTROL=/ignored".to_owned(),
            stderr: "daemon failed".to_owned(),
            timed_out: false,
        }));
        assert!(try_unlock_keyring_with(&failed_runner, Some(&path_env), true).is_empty());
    }

    #[test]
    fn try_unlock_keyring_strips_ssh_auth_sock_when_existing_agent_present() {
        let bin_dir = TempDir::new().expect("create bin dir");
        let path_env = create_fake_keyring_bin(&bin_dir);
        let runner = RecordingRunner::with_output(Ok(CommandOutput {
            status_code: Some(0),
            stdout: "GNOME_KEYRING_CONTROL=/run/user/1000/keyring\nSSH_AUTH_SOCK=/run/user/1000/keyring/ssh\n".to_owned(),
            stderr: String::new(),
            timed_out: false,
        }));

        let out = try_unlock_keyring_with(&runner, Some(&path_env), true);
        assert_eq!(
            out,
            vec![(
                "GNOME_KEYRING_CONTROL".to_owned(),
                "/run/user/1000/keyring".to_owned(),
            )]
        );

        let calls = runner.calls.lock().expect("lock calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "gnome-keyring-daemon");
        assert_eq!(calls[0].1, vec!["--start", "--components=pkcs11,secrets"]);
    }
}
