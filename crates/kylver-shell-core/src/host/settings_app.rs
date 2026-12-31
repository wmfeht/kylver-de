// SPDX-License-Identifier: MIT

use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use kylver_services::{IncomingNotification, NotificationUrgency, ServiceHub};

use super::launch::spawn_detached_app;
use super::transport::HostTransport;
use super::{HostRuntime, SETTINGS_BIN_NAME, SETTINGS_SOCKET_NAME, SETTINGS_SOCKET_TIMEOUT};

#[derive(Debug, PartialEq, Eq)]
enum SettingsFocusAttempt {
    NotRunning,
    Focused,
    Failed(String),
}

fn recovery_message(detail: &str) -> String {
    format!(
        "{detail}. Find the Settings window ID in `kylverctl window list` and restore it with `kylverctl window unstash <id>`, or close the unresponsive Settings instance and try again."
    )
}

fn notify_settings_error(hub: &ServiceHub, body: String) {
    let _ = hub.notifications().ingest(IncomingNotification {
        app_name: "Kylver Settings".to_owned(),
        app_icon: "dialog-error-symbolic".to_owned(),
        summary: "Could Not Open Settings".to_owned(),
        body,
        urgency: NotificationUrgency::Critical,
        expire_timeout: 8000,
        transient: true,
        category: Some("system.settings.error".to_owned()),
        ..IncomingNotification::default()
    });
    hub.sync_service_snapshots();
}

fn settings_socket_path() -> PathBuf {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    settings_socket_path_with(runtime_dir.as_deref())
}

fn settings_socket_path_with(xdg_runtime_dir: Option<&Path>) -> PathBuf {
    match xdg_runtime_dir.filter(|p| !p.as_os_str().is_empty()) {
        Some(dir) => dir.join(SETTINGS_SOCKET_NAME),
        None => PathBuf::from("/tmp").join(SETTINGS_SOCKET_NAME),
    }
}

fn resolve_settings_binary() -> String {
    let env_override = std::env::var("KYLVER_SETTINGS_BIN").ok();
    let current_exe = std::env::current_exe().ok();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    resolve_settings_binary_with_home(
        env_override.as_deref(),
        current_exe.as_deref(),
        home.as_deref(),
    )
}

#[cfg(test)]
fn resolve_settings_binary_with(env_override: Option<&str>, current_exe: Option<&Path>) -> String {
    resolve_settings_binary_with_home(env_override, current_exe, None)
}

fn resolve_settings_binary_with_home(
    env_override: Option<&str>,
    current_exe: Option<&Path>,
    home: Option<&Path>,
) -> String {
    if let Some(bin) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return bin.to_owned();
    }
    if let Some(exe) = current_exe {
        let is_system_exe = exe.starts_with("/usr/bin") || exe.starts_with("/usr/local/bin");
        if is_system_exe && let Some(local_override) = home.and_then(local_settings_override) {
            return local_override.to_string_lossy().into_owned();
        }
        if let Some(sibling) = exe
            .parent()
            .map(|dir| dir.join(SETTINGS_BIN_NAME))
            .filter(|path| path.is_file())
        {
            return sibling.to_string_lossy().into_owned();
        }
    }
    home.and_then(local_settings_override).map_or_else(
        || SETTINGS_BIN_NAME.to_owned(),
        |path| path.to_string_lossy().into_owned(),
    )
}

fn local_settings_override(home: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    if home.as_os_str().is_empty() {
        return None;
    }
    let candidate = home.join(".local/bin").join(SETTINGS_BIN_NAME);
    let is_exec = std::fs::metadata(&candidate)
        .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0);
    is_exec.then_some(candidate)
}

fn try_focus_running_settings(
    socket_path: &Path,
    page: Option<&str>,
    timeout: Duration,
) -> SettingsFocusAttempt {
    let mut stream = match UnixStream::connect(socket_path) {
        Ok(stream) => stream,
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            ) =>
        {
            return SettingsFocusAttempt::NotRunning;
        }
        Err(err) => {
            return SettingsFocusAttempt::Failed(recovery_message(&format!(
                "Could not connect to running Kylver Settings instance: {err}"
            )));
        }
    };
    let _ = stream.set_write_timeout(Some(timeout));
    let _ = stream.set_read_timeout(Some(timeout));
    let payload = serde_json::json!({
        "op": "focus",
        "page": page,
    });
    let Ok(mut bytes) = serde_json::to_vec(&payload) else {
        return SettingsFocusAttempt::Failed(
            "Failed to encode Settings activation request".to_owned(),
        );
    };
    bytes.push(b'\n');
    if let Err(err) = stream.write_all(&bytes).and_then(|()| stream.flush()) {
        return SettingsFocusAttempt::Failed(recovery_message(&format!(
            "Failed to send activation request to running Kylver Settings instance: {err}"
        )));
    }
    read_focus_reply(stream, timeout)
}

fn read_focus_reply(stream: UnixStream, timeout: Duration) -> SettingsFocusAttempt {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => SettingsFocusAttempt::Failed(recovery_message(
            "Running Kylver Settings instance closed the connection before acknowledging activation",
        )),
        Ok(_) => parse_focus_reply(&line),
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::ConnectionReset | ErrorKind::BrokenPipe
            ) =>
        {
            SettingsFocusAttempt::Failed(recovery_message(
                "Running Kylver Settings instance closed the connection before acknowledging activation",
            ))
        }
        Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
            SettingsFocusAttempt::Failed(recovery_message(&format!(
                "Kylver Settings is already running but did not respond within {}ms (it may be frozen or stashed)",
                timeout.as_millis()
            )))
        }
        Err(err) => SettingsFocusAttempt::Failed(recovery_message(&format!(
            "Failed to read activation reply from running Kylver Settings instance: {err}"
        ))),
    }
}

fn parse_focus_reply(line: &str) -> SettingsFocusAttempt {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
        return SettingsFocusAttempt::Failed(recovery_message(
            "Received invalid activation response from running Kylver Settings instance",
        ));
    };
    if value.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
        return SettingsFocusAttempt::Focused;
    }
    let reason = value
        .get("error")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Kylver Settings could not activate the existing window");
    SettingsFocusAttempt::Failed(reason.to_owned())
}

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn open_settings(&self, page: Option<String>) {
        let page = page.map(|p| p.trim().to_owned()).filter(|p| !p.is_empty());
        #[cfg(test)]
        let socket_path = self
            .settings_socket_override
            .clone()
            .unwrap_or_else(settings_socket_path);
        #[cfg(not(test))]
        let socket_path = settings_socket_path();
        #[cfg(test)]
        let bin = self
            .settings_bin_override
            .clone()
            .unwrap_or_else(resolve_settings_binary);
        #[cfg(not(test))]
        let bin = resolve_settings_binary();
        let displays = self.displays();
        let hub = self.hub.clone();
        drop(self.hub.spawn_blocking(move || {
            match try_focus_running_settings(&socket_path, page.as_deref(), SETTINGS_SOCKET_TIMEOUT)
            {
                SettingsFocusAttempt::Focused => {}
                SettingsFocusAttempt::Failed(reason) => {
                    tracing::warn!(
                        target: super::LOG_TARGET,
                        error = %reason,
                        "failed to activate running kylver-settings instance"
                    );
                    notify_settings_error(&hub, reason);
                }
                SettingsFocusAttempt::NotRunning => {
                    let args: Vec<String> = page.into_iter().collect();
                    if let Err(err) = spawn_detached_app(&bin, &args, false, &displays) {
                        let msg = format!("Failed to launch {bin}: {err}");
                        tracing::warn!(
                            target: super::LOG_TARGET,
                            program = %bin,
                            error = %err,
                            "failed to launch kylver-settings"
                        );
                        notify_settings_error(&hub, msg);
                    }
                }
            }
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn write_exec(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent");
        }
        std::fs::write(path, "#!/bin/sh\n").expect("write stub");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    #[test]
    fn resolve_settings_binary_prefers_local_override_for_system_shell_exe() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let local_override = home.join(".local/bin/kylver-settings");
        write_exec(&local_override);

        assert_eq!(
            resolve_settings_binary_with_home(
                Some(" /custom/settings "),
                Some(Path::new("/usr/bin/kylver-shell")),
                Some(&home),
            ),
            "/custom/settings"
        );
        assert_eq!(
            resolve_settings_binary_with_home(
                None,
                Some(Path::new("/usr/bin/kylver-shell")),
                Some(&home),
            ),
            local_override.to_string_lossy()
        );
        assert_eq!(
            resolve_settings_binary_with_home(
                None,
                Some(Path::new("/usr/local/bin/kylver-shell")),
                Some(&home),
            ),
            local_override.to_string_lossy()
        );

        let dev_dir = tmp.path().join("target/debug");
        let dev_shell = dev_dir.join("kylver-shell");
        let dev_settings = dev_dir.join("kylver-settings");
        write_exec(&dev_shell);
        write_exec(&dev_settings);
        assert_eq!(
            resolve_settings_binary_with_home(None, Some(&dev_shell), Some(&home)),
            dev_settings.to_string_lossy()
        );
        assert_eq!(
            resolve_settings_binary_with(None, Some(Path::new("/nonexistent/kylver-shell"))),
            SETTINGS_BIN_NAME
        );
    }

    #[test]
    fn resolve_settings_binary_ignores_non_executable_local_override() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let local_override = home.join(".local/bin/kylver-settings");
        std::fs::create_dir_all(local_override.parent().expect("parent")).expect("mkdir");
        std::fs::write(&local_override, "not executable").expect("write");
        std::fs::set_permissions(&local_override, std::fs::Permissions::from_mode(0o644))
            .expect("chmod 644");

        assert_eq!(
            resolve_settings_binary_with_home(
                None,
                Some(Path::new("/nonexistent/bin/kylver-shell")),
                Some(&home),
            ),
            SETTINGS_BIN_NAME
        );
    }
}
