// SPDX-License-Identifier: MIT

//! Launch a compositor-owned shell on a private socket pair.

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

/// Spawns the trusted out-of-process `kylver-shell` binary connected via a pre-authenticated
/// `UnixStream::pair()` (`WAYLAND_SOCKET`) with `ClientState::is_trusted_shell = true`.
///
/// Clears `FD_CLOEXEC` on the child socket descriptor using safe `rustix::io::fcntl_setfd` so the
/// child inherits the pre-connected Wayland descriptor without any `unsafe` code.
///
/// # Errors
/// Returns an error if creating the socket pair, clearing `FD_CLOEXEC`, spawning `kylver-shell`,
/// or inserting the trusted client into `display_handle` fails.
pub fn spawn_trusted_shell(
    display_handle: &DisplayHandle,
    binary_hint: Option<&Path>,
    socket_name: &str,
) -> anyhow::Result<(Client, Child)> {
    spawn_trusted_shell_with_args(display_handle, binary_hint, &[], socket_name, &[])
}

/// Spawns the trusted out-of-process `kylver-shell` binary for a live [`KylverState`], inheriting
/// the compositor's live effective `(XCURSOR_THEME, XCURSOR_SIZE)` configuration from
/// [`KylverState::effective_cursor_config`] alongside any `extra_env` session overrides.
///
/// # Errors
/// Returns an error if creating the socket pair, clearing `FD_CLOEXEC`, spawning `kylver-shell`,
/// or inserting the trusted client into `state.display_handle` fails.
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
        .env_remove("DISPLAY");
    for (key, value) in extra_env {
        if key != "WAYLAND_SOCKET" {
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

/// Resolves the `kylver-shell` executable path in priority order:
/// 1. Explicit `binary_hint` if provided.
/// 2. Non-empty `KYLVER_SHELL_BIN` environment variable override (useful in dev scripts and tests).
/// 3. Sibling `kylver-shell` next to `std::env::current_exe()` (including `../kylver-shell` when
///    invoked from a Cargo integration test binary under `target/<profile>/deps/`).
/// 4. Fallback bare `"kylver-shell"` resolved via `$PATH`.
#[must_use]
pub fn resolve_shell_binary(binary_hint: Option<&Path>) -> PathBuf {
    if let Some(hint) = binary_hint {
        return hint.to_path_buf();
    }
    if let Some(env_bin) = std::env::var_os("KYLVER_SHELL_BIN").filter(|v| !v.is_empty()) {
        return PathBuf::from(env_bin);
    }

    std::env::current_exe()
        .ok()
        .as_deref()
        .and_then(sibling_binary)
        .unwrap_or_else(|| PathBuf::from("kylver-shell"))
}

fn sibling_binary(exe: &Path) -> Option<PathBuf> {
    // Search the executable directory first, then the four parent directories
    // used by Cargo test binaries under deps/ and build/<pkg>/<hash>/out/.
    exe.parent()?
        .ancestors()
        .take(5)
        .map(|dir| dir.join("kylver-shell"))
        .find(|candidate| candidate.is_file())
}
