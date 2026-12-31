// SPDX-License-Identifier: MIT

use std::{
    os::{fd::AsRawFd, unix::net::UnixStream},
    path::{Path, PathBuf},
    process::Child,
    sync::Arc,
};

use anyhow::Context;
use smithay::reexports::{
    rustix::io::{FdFlags, fcntl_setfd},
    wayland_server::{Client, DisplayHandle},
};
use tracing::info;

use super::spawn_trusted_shell_with_args;
use crate::state::{ClientState, KylverState};

pub fn spawn_trusted_shell(
    display_handle: &DisplayHandle,
    binary_hint: Option<&Path>,
    socket_name: &str,
) -> anyhow::Result<(Client, Child)> {
    spawn_trusted_shell_with_args(display_handle, binary_hint, &[], socket_name, &[])
}

pub fn spawn_trusted_shell_for_state(
    state: &KylverState,
    binary_hint: Option<&Path>,
    args: &[&str],
    extra_env: &[(String, String)],
) -> anyhow::Result<(Client, Child)> {
    let (cursor_theme, cursor_size) = state.effective_cursor_config();
    let mut merged_env: Vec<(String, String)> = Vec::with_capacity(extra_env.len() + 2);
    merged_env.extend(
        extra_env
            .iter()
            .filter(|(k, _)| k != "XCURSOR_THEME" && k != "XCURSOR_SIZE")
            .cloned(),
    );
    merged_env.push(("XCURSOR_THEME".to_owned(), cursor_theme));
    merged_env.push(("XCURSOR_SIZE".to_owned(), cursor_size.to_string()));
    spawn_trusted_shell_with_args(
        &state.display_handle,
        binary_hint,
        args,
        &state.socket_name,
        &merged_env,
    )
}

pub(super) struct ShellLaunch<'a> {
    pub binary_hint: Option<&'a Path>,
    pub args: &'a [&'a str],
    pub socket_name: &'a str,
    pub extra_env: &'a [(String, String)],
}

pub(super) fn launch(
    display_handle: &DisplayHandle,
    launch: ShellLaunch<'_>,
) -> anyhow::Result<(Client, Child)> {
    let ShellLaunch {
        binary_hint,
        args,
        socket_name,
        extra_env,
    } = launch;
    let binary = resolve_shell_binary(binary_hint);
    let (parent, child_stream) =
        UnixStream::pair().context("failed to create UnixStream pair for kylver-shell")?;

    fcntl_setfd(&child_stream, FdFlags::empty())
        .context("failed to clear FD_CLOEXEC on kylver-shell WAYLAND_SOCKET")?;
    let child_fd = child_stream.as_raw_fd();

    let has_explicit_theme = extra_env.iter().any(|(k, _)| k == "XCURSOR_THEME");
    let has_explicit_size = extra_env.iter().any(|(k, _)| k == "XCURSOR_SIZE");
    let (xcursor_theme, cursor_size_px) = if has_explicit_theme && has_explicit_size {
        crate::cursor_theme::effective_cursor_config(&kylver_tokens::CursorConfig::default())
    } else {
        #[cfg(test)]
        let cfg = kylver_tokens::CursorConfig::default();
        #[cfg(not(test))]
        let cfg = kylver_tokens::InputConfigStore::load_default()
            .snapshot()
            .config
            .cursor;
        crate::cursor_theme::effective_cursor_config(&cfg)
    };
    let xcursor_theme = crate::xwayland::sanitize_cursor_theme(&xcursor_theme).to_owned();
    let xcursor_size = cursor_size_px.to_string();
    let mut cmd = crate::rlimit::command(&binary);
    cmd.args(args)
        .env("WAYLAND_SOCKET", child_fd.to_string())
        .env("WAYLAND_DISPLAY", socket_name)
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XCURSOR_SIZE", xcursor_size)
        .env("XCURSOR_THEME", xcursor_theme)
        .env_remove("DISPLAY")
        .env_remove("__GL_4718a5");
    for (key, value) in extra_env {
        if key != "WAYLAND_SOCKET" && key != "__GL_4718a5" {
            cmd.env(key, value);
        }
    }

    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to spawn trusted shell binary {}", binary.display()))?;

    // Drop the child end in the parent immediately so client exit produces immediate EOF.
    drop(child_stream);

    let mut dh = display_handle.clone();
    let client = match dh.insert_client(parent, Arc::new(ClientState::trusted_shell())) {
        Ok(client) => client,
        Err(err) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err)
                .context("failed to register trusted kylver-shell client on Wayland display");
        }
    };

    info!(
        binary = %binary.display(),
        pid = child.id(),
        ?args,
        wayland_display = socket_name,
        "spawned trusted out-of-process kylver-shell"
    );

    Ok((client, child))
}

#[must_use]
pub fn resolve_shell_binary(binary_hint: Option<&Path>) -> PathBuf {
    let env_bin = std::env::var_os("KYLVER_SHELL_BIN").map(PathBuf::from);
    let current_exe = std::env::current_exe().ok();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    resolve_shell_binary_with(
        binary_hint,
        env_bin.as_deref(),
        current_exe.as_deref(),
        home.as_deref(),
    )
}

pub(super) fn resolve_shell_binary_with(
    binary_hint: Option<&Path>,
    env_bin: Option<&Path>,
    current_exe: Option<&Path>,
    home: Option<&Path>,
) -> PathBuf {
    if let Some(hint) = binary_hint {
        return hint.to_path_buf();
    }
    resolve_companion_binary_with("kylver-shell", env_bin, current_exe, home, true)
}

pub(crate) fn resolve_companion_binary_with(
    name: &str,
    env_bin: Option<&Path>,
    current_exe: Option<&Path>,
    home: Option<&Path>,
    search_ancestors: bool,
) -> PathBuf {
    if let Some(env_bin) = env_bin.filter(|v| !v.as_os_str().is_empty()) {
        return env_bin.to_path_buf();
    }
    if let Some(exe) = current_exe {
        if is_system_install_exe(exe)
            && let Some(local_override) = home.and_then(|h| local_bin_override(h, name))
        {
            return local_override;
        }
        if let Some(sibling) = sibling_binary(name, exe, search_ancestors) {
            return sibling;
        }
    }

    home.and_then(|h| local_bin_override(h, name))
        .unwrap_or_else(|| PathBuf::from(name))
}

fn is_system_install_exe(exe: &Path) -> bool {
    exe.starts_with("/usr/bin") || exe.starts_with("/usr/local/bin")
}

fn local_bin_override(home: &Path, name: &str) -> Option<PathBuf> {
    if home.as_os_str().is_empty() {
        return None;
    }
    let candidate = home.join(".local/bin").join(name);
    is_executable_file(&candidate).then_some(candidate)
}

fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
}

fn sibling_binary(name: &str, exe: &Path, search_ancestors: bool) -> Option<PathBuf> {
    // When search_ancestors is enabled, also inspect the four parent directories
    // used by Cargo test binaries under deps/ and build/<pkg>/<hash>/out/.
    let depth = if search_ancestors { 5 } else { 1 };
    exe.parent()?
        .ancestors()
        .take(depth)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn write_exec(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(path, "#!/bin/sh\n").expect("write stub");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod +x");
    }

    #[test]
    fn resolve_shell_binary_prefers_hint_then_env_then_local_override_for_system_exe() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let local_override = home.join(".local/bin/kylver-shell");
        write_exec(&local_override);

        let hint = Path::new("/custom/kylver-shell");
        assert_eq!(
            resolve_shell_binary_with(
                Some(hint),
                Some(Path::new("/env/kylver-shell")),
                Some(Path::new("/usr/bin/kylver")),
                Some(&home),
            ),
            hint
        );

        let env_bin = Path::new("/env/kylver-shell");
        assert_eq!(
            resolve_shell_binary_with(
                None,
                Some(env_bin),
                Some(Path::new("/usr/bin/kylver")),
                Some(&home),
            ),
            env_bin
        );

        assert_eq!(
            resolve_shell_binary_with(None, None, Some(Path::new("/usr/bin/kylver")), Some(&home),),
            local_override
        );
        assert_eq!(
            resolve_shell_binary_with(
                None,
                None,
                Some(Path::new("/usr/local/bin/kylver")),
                Some(&home),
            ),
            local_override
        );
    }

    #[test]
    fn resolve_shell_binary_keeps_dev_sibling_over_local_override() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        write_exec(&home.join(".local/bin/kylver-shell"));

        let dev_dir = tmp.path().join("repo/target/debug");
        let dev_compositor = dev_dir.join("kylver");
        let dev_shell = dev_dir.join("kylver-shell");
        write_exec(&dev_compositor);
        write_exec(&dev_shell);

        assert_eq!(
            resolve_shell_binary_with(
                None,
                Some(Path::new("")),
                Some(&dev_compositor),
                Some(&home)
            ),
            dev_shell
        );
    }

    #[test]
    fn resolve_shell_binary_ignores_non_executable_local_override() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let local_override = home.join(".local/bin/kylver-shell");
        fs::create_dir_all(local_override.parent().expect("parent")).expect("mkdir");
        fs::write(&local_override, "not executable").expect("write");
        fs::set_permissions(&local_override, fs::Permissions::from_mode(0o644)).expect("chmod 644");

        assert_eq!(
            resolve_shell_binary_with(
                None,
                None,
                Some(Path::new("/nonexistent/bin/kylver")),
                Some(&home),
            ),
            PathBuf::from("kylver-shell")
        );
    }
}
