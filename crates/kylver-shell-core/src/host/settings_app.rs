// SPDX-License-Identifier: MIT

//! Focus an existing Settings window or start the application.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use super::launch::spawn_detached_app;
use super::transport::HostTransport;
use super::{HostRuntime, SETTINGS_BIN_NAME, SETTINGS_SOCKET_NAME, SETTINGS_SOCKET_TIMEOUT};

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
    resolve_settings_binary_with(env_override.as_deref(), current_exe.as_deref())
}

fn resolve_settings_binary_with(env_override: Option<&str>, current_exe: Option<&Path>) -> String {
    if let Some(bin) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return bin.to_owned();
    }
    if let Some(sibling) = current_exe
        .and_then(Path::parent)
        .map(|dir| dir.join(SETTINGS_BIN_NAME))
        .filter(|path| path.is_file())
    {
        return sibling.to_string_lossy().into_owned();
    }
    SETTINGS_BIN_NAME.to_owned()
}

fn try_focus_running_settings(socket_path: &Path, page: Option<&str>) -> bool {
    let Ok(mut stream) = UnixStream::connect(socket_path) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(SETTINGS_SOCKET_TIMEOUT));
    let _ = stream.set_read_timeout(Some(SETTINGS_SOCKET_TIMEOUT));
    let payload = serde_json::json!({
        "op": "focus",
        "page": page,
    });
    let Ok(mut bytes) = serde_json::to_vec(&payload) else {
        return false;
    };
    bytes.push(b'\n');
    if stream.write_all(&bytes).is_err() || stream.flush().is_err() {
        return false;
    }
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let Ok(n) = reader.read_line(&mut line) else {
        return false;
    };
    if n == 0 {
        return false;
    }
    serde_json::from_str::<serde_json::Value>(line.trim())
        .ok()
        .and_then(|v| v.get("ok").and_then(serde_json::Value::as_bool))
        .unwrap_or(false)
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
        drop(self.hub.spawn_blocking(move || {
            if try_focus_running_settings(&socket_path, page.as_deref()) {
                return;
            }
            let args: Vec<String> = page.into_iter().collect();
            if let Err(err) = spawn_detached_app(&bin, &args, false, &displays) {
                tracing::warn!(
                    target: super::LOG_TARGET,
                    program = %bin,
                    error = %err,
                    "failed to launch kylver-settings"
                );
            }
        }));
    }
}
