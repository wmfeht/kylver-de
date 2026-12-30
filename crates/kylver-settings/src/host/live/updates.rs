// SPDX-License-Identifier: MIT

use std::process::{Command, Stdio};

use kylver_services::launcher::detect_terminal_command_with_config;
use kylver_tokens::UpdateSnapshot;
use kylver_tokens::updates::UpgradeCommandSpec;

use crate::host::{HostResult, KylverSettingsHost, LiveSettingsHost};

const ALLOWED_RELEASE_URL_PREFIX: &str = "https://github.com/wmfeht/kylver-de/releases/";
const MAX_COMMAND_LEN: usize = 1024;
const SINGLE_STEP_SCRIPT: &str = "\"$@\"; status=$?; printf '\\n[Command exited with status %s] Press Enter to close...' \"$status\"; read -r _ || true";
const TWO_STEP_SCRIPT: &str = "n=\"$1\"; shift; if \"${@:1:$n}\"; then \"${@:$((n+1))}\"; status=$?; else status=$?; fi; printf '\\n[Command exited with status %s] Press Enter to close...' \"$status\"; read -r _ || true";

pub(in crate::host) fn update_snapshot(host: &LiveSettingsHost) -> UpdateSnapshot {
    let cfg = host.shell_config();
    host.update_service.apply_config(cfg.updates);
    host.update_service.refresh_from_disk()
}

pub(in crate::host) fn check_for_updates(host: &LiveSettingsHost, force: bool) -> UpdateSnapshot {
    let cfg = host.shell_config();
    host.update_service.apply_config(cfg.updates);
    host.update_service.check_now_blocking(force)
}

pub(in crate::host) fn skip_update_version(host: &LiveSettingsHost, tag: &str) -> UpdateSnapshot {
    host.update_service.skip_version(tag)
}

pub(in crate::host) fn clear_skipped_update(host: &LiveSettingsHost) -> UpdateSnapshot {
    host.update_service.clear_skipped()
}

pub(in crate::host) fn launch_update_command(
    host: &LiveSettingsHost,
    command: &str,
) -> HostResult<String> {
    let trimmed = validate_update_command(command)?;
    let snapshot = host.update_service.refresh_from_disk();
    let expected = snapshot.install_source.update_command();
    if expected.as_deref() != Some(trimmed) {
        return Err(
            "Requested command does not match the detected install source upgrade command."
                .to_owned(),
        );
    }
    let Some(spec) = snapshot.install_source.upgrade_command_spec() else {
        return Err(
            "No safe terminal upgrade command is available for this install source.".to_owned(),
        );
    };
    let general = host.shell_config().general;
    let Some((terminal_prog, mut terminal_args)) =
        detect_terminal_command_with_config(general.terminal.as_deref())
    else {
        return Err(
            "No terminal emulator found. Configure a preferred terminal in System & Diagnostics or copy the command."
                .to_owned(),
        );
    };

    terminal_args.extend(build_terminal_argv_for_spec(&spec)?);

    spawn_detached(&terminal_prog, &terminal_args)
        .map_err(|err| format!("Could not launch terminal `{terminal_prog}`: {err}"))?;
    Ok(format!("Opened update command in {terminal_prog}"))
}

pub(crate) fn build_terminal_argv_for_spec(
    spec: &UpgradeCommandSpec,
) -> Result<Vec<String>, String> {
    match spec {
        UpgradeCommandSpec::Argv(argv) => {
            if argv.is_empty() {
                return Err("Update command argv must not be empty".to_owned());
            }
            let mut args = vec![
                "sh".to_owned(),
                "-c".to_owned(),
                SINGLE_STEP_SCRIPT.to_owned(),
                "kylver-update".to_owned(),
            ];
            args.extend(argv.iter().cloned());
            Ok(args)
        }
        UpgradeCommandSpec::TwoStep { first, second } => {
            if first.is_empty() || second.is_empty() {
                return Err("Two-step update command steps must not be empty".to_owned());
            }
            let mut args = vec![
                "bash".to_owned(),
                "-c".to_owned(),
                TWO_STEP_SCRIPT.to_owned(),
                "kylver-update".to_owned(),
                first.len().to_string(),
            ];
            args.extend(first.iter().cloned());
            args.extend(second.iter().cloned());
            Ok(args)
        }
    }
}

pub(in crate::host) fn restart_shell_service(_host: &LiveSettingsHost) -> HostResult {
    let _ = Command::new("systemctl")
        .args(["--user", "daemon-reload"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    let output = Command::new("systemctl")
        .args(["--user", "restart", "kylver-shell.service"])
        .stdin(Stdio::null())
        .output()
        .map_err(|err| {
            format!("Could not invoke systemctl ({err}); restart kylver-shell manually.")
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            "Could not restart kylver-shell.service; log out and back in to complete the update."
                .to_owned()
        } else {
            format!("Could not restart kylver-shell.service: {stderr}")
        });
    }
    Ok(())
}

pub(in crate::host) fn open_release_url(_host: &LiveSettingsHost, url: &str) -> HostResult {
    let validated = validate_release_url(url)?;
    spawn_detached("xdg-open", &[validated.to_owned()])
        .map_err(|err| format!("Could not open release page: {err}"))
}

fn spawn_detached(program: &str, args: &[String]) -> std::io::Result<()> {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
}

pub(crate) fn validate_update_command(command: &str) -> Result<&str, String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Err("Update command must not be empty".to_owned());
    }
    if trimmed.len() > MAX_COMMAND_LEN {
        return Err("Update command exceeds maximum supported length".to_owned());
    }
    if trimmed
        .bytes()
        .any(|b| b == 0 || b == b'\n' || b == b'\r' || b < 0x20 || b == 0x7f)
    {
        return Err("Update command contains invalid control characters".to_owned());
    }
    Ok(trimmed)
}

pub(crate) fn validate_release_url(url: &str) -> Result<&str, String> {
    let trimmed = url.trim();
    if !trimmed.starts_with(ALLOWED_RELEASE_URL_PREFIX) {
        return Err("Release URL must point to github.com/wmfeht/kylver-de/releases/".to_owned());
    }
    if trimmed.contains("..")
        || trimmed.contains('\\')
        || trimmed.contains('?')
        || trimmed.contains('#')
    {
        return Err("Release URL contains disallowed path or query characters".to_owned());
    }
    if trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err("Release URL contains invalid whitespace or control characters".to_owned());
    }
    Ok(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_argv_spec_avoids_eval_for_single_and_two_step() {
        let single = build_terminal_argv_for_spec(&UpgradeCommandSpec::Argv(vec![
            "kylverctl".to_owned(),
            "update".to_owned(),
            "apply".to_owned(),
        ]))
        .expect("single step argv");
        assert_eq!(single[0], "sh");
        assert!(!single[2].contains("eval"));
        assert_eq!(&single[4..], ["kylverctl", "update", "apply"]);

        let two = build_terminal_argv_for_spec(&UpgradeCommandSpec::TwoStep {
            first: vec!["git".to_owned(), "pull".to_owned()],
            second: vec![
                "mise".to_owned(),
                "run".to_owned(),
                "install-local".to_owned(),
            ],
        })
        .expect("two step argv");
        assert_eq!(two[0], "bash");
        assert!(!two[2].contains("eval"));
        assert_eq!(two[4], "2");
        assert_eq!(&two[5..], ["git", "pull", "mise", "run", "install-local"]);
    }

    #[test]
    fn validate_release_url_accepts_releases_and_rejects_traversal_or_query() {
        assert!(
            validate_release_url("https://github.com/wmfeht/kylver-de/releases/tag/v0.2.0").is_ok()
        );
        assert!(validate_release_url("https://github.com/wmfeht/kylver-de/issues/1").is_err());
        assert!(
            validate_release_url("https://github.com/wmfeht/kylver-de/releases/tag/../v0.2.0")
                .is_err()
        );
        assert!(
            validate_release_url("https://github.com/wmfeht/kylver-de/releases/tag/v0.2.0?foo=1")
                .is_err()
        );
        assert!(
            validate_release_url("https://github.com/wmfeht/kylver-de/releases/tag/v0.2.0#top")
                .is_err()
        );
    }
}
