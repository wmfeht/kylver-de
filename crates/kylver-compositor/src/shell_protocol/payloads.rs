// SPDX-License-Identifier: MIT

//! Bounded transfer of snapshots, catalogs and shell replies across Wayland.

use std::{
    ffi::CStr,
    fs::File,
    os::{
        fd::{AsFd, OwnedFd},
        unix::fs::FileExt,
    },
};

use anyhow::Context;
use kylver_protocol::{
    ipc::{ActivitySnapshot, AppCatalogWireEntry},
    wayland::server::kylver_shell_manager_v1::KylverShellManagerV1,
};
use rustix::fs::{MemfdFlags, memfd_create};
use smithay::reexports::wayland_server::Client;
use tracing::{debug, warn};

use super::ShellProtocolState;
use crate::state::KylverState;

/// Maximum byte length accepted for a `kylver_shell_manager_v1.shell_reply_fd` payload (4 MiB).
const MAX_SHELL_REPLY_BYTES: usize = 4 * 1024 * 1024;
/// Maximum byte length accepted for a `kylver_shell_manager_v1.sync_app_catalog_fd` payload (2 MiB).
pub(super) const MAX_APP_CATALOG_BYTES: usize = 2 * 1024 * 1024;
/// Conservative byte ceiling for inline Wayland string events (`state_snapshot`, `theme_changed`).
/// `wayland-backend`'s server socket uses a fixed 4096-byte outgoing buffer (`DEFAULT_MAX_BUFFER_SIZE`)
/// and silently disconnects the client (`DisconnectReason::ConnectionClosed`) on any message that
/// exceeds it. Larger payloads automatically stream over a `memfd` via `*_fd` events.
const MAX_INLINE_SHELL_EVENT_BYTES: usize = 3072;

fn write_shell_event_memfd(name: &CStr, bytes: &[u8]) -> std::io::Result<(File, u32)> {
    let byte_size = u32::try_from(bytes.len()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "shell event payload exceeds u32 byte length",
        )
    })?;
    let fd = memfd_create(name, MemfdFlags::CLOEXEC).map_err(std::io::Error::from)?;
    let file = File::from(fd);
    file.set_len(u64::from(byte_size))?;
    file.write_all_at(bytes, 0)?;
    Ok((file, byte_size))
}

enum ShellEvent {
    Snapshot,
    Theme,
}

pub(super) fn send_state_snapshot(manager: &KylverShellManagerV1, json: &str) {
    send_event(manager, ShellEvent::Snapshot, json);
}

pub(super) fn send_theme_changed(manager: &KylverShellManagerV1, toml_payload: &str) {
    send_event(manager, ShellEvent::Theme, toml_payload);
}

fn send_event(manager: &KylverShellManagerV1, event: ShellEvent, payload: &str) {
    let bytes = payload.as_bytes();
    if bytes.len() <= MAX_INLINE_SHELL_EVENT_BYTES {
        match event {
            ShellEvent::Snapshot => manager.state_snapshot(payload.to_owned()),
            ShellEvent::Theme => manager.theme_changed(payload.to_owned()),
        }
        return;
    }
    send_large_event(manager, event, bytes);
}

fn send_large_event(manager: &KylverShellManagerV1, event: ShellEvent, bytes: &[u8]) {
    let name = match event {
        ShellEvent::Snapshot => c"kylver-state-snapshot",
        ShellEvent::Theme => c"kylver-theme-changed",
    };
    match write_shell_event_memfd(name, bytes) {
        Ok((file, byte_size)) => match event {
            ShellEvent::Snapshot => manager.state_snapshot_fd(file.as_fd(), byte_size),
            ShellEvent::Theme => manager.theme_changed_fd(file.as_fd(), byte_size),
        },
        Err(err) => match event {
            ShellEvent::Snapshot => {
                warn!(
                    bytes = bytes.len(),
                    error = %err,
                    "failed to allocate memfd for large state_snapshot; dropping update to protect shell connection"
                );
            }
            ShellEvent::Theme => {
                warn!(
                    bytes = bytes.len(),
                    error = %err,
                    "failed to allocate memfd for large theme_changed; dropping update to protect shell connection"
                );
            }
        },
    }
}

fn read_bounded_memfd(
    memfd: OwnedFd,
    byte_size: u32,
    max_bytes: usize,
    label: &str,
) -> anyhow::Result<String> {
    let size =
        usize::try_from(byte_size).with_context(|| format!("{label} byte_size overflows usize"))?;
    if size > max_bytes {
        anyhow::bail!("{label} payload size {size} exceeds cap {max_bytes} bytes");
    }
    let file = File::from(memfd);
    let mut buf = vec![0_u8; size];
    if size > 0 {
        file.read_exact_at(&mut buf, 0)
            .with_context(|| format!("failed to read {label} memfd bytes"))?;
    }
    String::from_utf8(buf).with_context(|| format!("{label} payload is not valid UTF-8"))
}

pub(super) fn read_shell_reply_memfd(memfd: OwnedFd, byte_size: u32) -> anyhow::Result<String> {
    read_bounded_memfd(memfd, byte_size, MAX_SHELL_REPLY_BYTES, "shell_reply_fd")
}

pub(super) fn shell_reply(
    shell: &mut ShellProtocolState,
    seq: u32,
    ok: u32,
    payload: anyhow::Result<String>,
) {
    match payload {
        Ok(json_payload) => shell.record_shell_reply(seq, ok != 0, json_payload),
        Err(err) => {
            shell.record_shell_reply(seq, false, format!("invalid shell_reply_fd payload: {err}"))
        }
    }
}

pub(super) fn read_reply(seq: u32, memfd: OwnedFd, byte_size: u32) -> anyhow::Result<String> {
    read_shell_reply_memfd(memfd, byte_size).inspect_err(|err| {
        warn!(
            seq,
            byte_size,
            error = %err,
            "failed to read kylver_shell_manager_v1.shell_reply_fd payload"
        );
    })
}

pub(super) fn sync_catalog(
    state: &mut KylverState,
    client: &Client,
    memfd: OwnedFd,
    byte_size: u32,
) {
    let json_payload = match read_bounded_memfd(
        memfd,
        byte_size,
        MAX_APP_CATALOG_BYTES,
        "sync_app_catalog_fd",
    ) {
        Ok(payload) => payload,
        Err(err) => {
            warn!(
                client_id = ?client.id(),
                byte_size,
                error = %err,
                "failed to read kylver_shell_manager_v1.sync_app_catalog_fd payload"
            );

            return;
        }
    };
    match serde_json::from_str::<Vec<AppCatalogWireEntry>>(&json_payload) {
        Ok(entries) => {
            debug!(
                client_id = ?client.id(),
                bytes = json_payload.len(),
                entries = entries.len(),
                "parsed synced app catalog payload from kylver-shell (v6)"
            );
            state.shell.set_app_catalog_json(json_payload);
            state.on_shell_app_catalog_sync(entries);
        }
        Err(err) => {
            warn!(
                client_id = ?client.id(),
                bytes = json_payload.len(),
                error = %err,
                "ignoring malformed kylver_shell_manager_v1.sync_app_catalog_fd JSON"
            );
        }
    }
}

pub(super) fn sync_activity(state: &mut KylverState, client: &Client, json_payload: &str) {
    match serde_json::from_str::<ActivitySnapshot>(json_payload) {
        Ok(snapshot) => {
            debug!(
                client_id = ?client.id(),
                active_media_pids = snapshot.active_media_pids.len(),
                active_media_app_names = snapshot.active_media_app_names.len(),
                dbus_service_pids = snapshot.dbus_service_pids.len(),
                "received ActivitySnapshot via kylver_shell_manager_v1.sync_activity_snapshot"
            );
            state.on_shell_activity_snapshot(snapshot);
        }
        Err(err) => {
            warn!(
                client_id = ?client.id(),
                error = %err,
                "ignoring malformed kylver_shell_manager_v1.sync_activity_snapshot payload"
            );
        }
    }
}
