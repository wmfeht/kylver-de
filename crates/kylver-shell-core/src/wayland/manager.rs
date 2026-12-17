// SPDX-License-Identifier: MIT

//! Requests to the shell manager and translation of its events.

use std::fs::File;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::FileExt;

use kylver_protocol::ipc::{CaptureEventPayload, CompositorSnapshot};
use kylver_protocol::wayland::client::kylver_shell_manager_v1::Event;
use kylver_protocol::wayland::pack_u64;
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::Proxy;

use super::{DpmsMode, KylverShellManagerV1, WaylandEvent, WaylandShellState};

/// Maximum byte length accepted for a `memfd`-backed shell event (`state_snapshot_fd` /
/// `theme_changed_fd`) sent by the compositor (4 MiB).
const MAX_SHELL_EVENT_BYTES: usize = 4 * 1024 * 1024;
/// Conservative byte ceiling for inline Wayland string `shell_reply` messages.
/// Wayland's wire ring buffer caps single messages at 4096 bytes; larger replies automatically
/// stream over a `memfd` via `shell_reply_fd` so `kylver-shell` never triggers `ECONNRESET`.
const MAX_INLINE_SHELL_REPLY_BYTES: usize = 3072;

fn read_shell_event_memfd(memfd: OwnedFd, byte_size: u32, label: &str) -> std::io::Result<String> {
    let size = usize::try_from(byte_size).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{label} byte_size overflows usize"),
        )
    })?;
    if size > MAX_SHELL_EVENT_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{label} payload size {size} exceeds cap {MAX_SHELL_EVENT_BYTES} bytes"),
        ));
    }
    let file = File::from(memfd);
    let mut buf = vec![0_u8; size];
    if size > 0 {
        file.read_exact_at(&mut buf, 0)?;
    }
    String::from_utf8(buf).map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))
}

fn write_shell_reply_memfd(bytes: &[u8]) -> std::io::Result<(File, u32)> {
    let byte_size = u32::try_from(bytes.len()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "shell_reply payload exceeds u32 byte length",
        )
    })?;
    let fd =
        memfd_create(c"kylver-shell-reply", MemfdFlags::CLOEXEC).map_err(std::io::Error::from)?;
    let file = File::from(fd);
    file.set_len(u64::from(byte_size))?;
    file.write_all_at(bytes, 0)?;
    Ok((file, byte_size))
}

enum RequestVersion {
    Required(u32),
    Optional(u32),
}

impl WaylandShellState {
    /// Requests the compositor to activate workspace `workspace_id`.
    pub fn switch_workspace(&self, workspace_id: u32) {
        if let Some(manager) = &self.manager {
            manager.switch_workspace(workspace_id);
        }
    }

    /// Requests the compositor to cycle the active workspace's layout plugin.
    pub fn cycle_layout(&self) {
        if let Some(manager) = &self.manager {
            manager.cycle_layout();
        }
    }

    /// Requests the compositor to activate `layout_id` on the current workspace.
    pub fn set_layout(&self, layout_id: &str) {
        if let Some(manager) = &self.manager {
            manager.set_layout(layout_id.to_owned());
        }
    }

    /// Requests the compositor to focus window `window_id`.
    pub fn focus_window(&self, window_id: u64) {
        if let Some(manager) = &self.manager {
            let (lo, hi) = pack_u64(window_id);
            manager.focus_window(lo, hi);
        }
    }

    /// Requests the compositor to close window `window_id`.
    pub fn close_window(&self, window_id: u64) {
        if let Some(manager) = &self.manager {
            let (lo, hi) = pack_u64(window_id);
            manager.close_window(lo, hi);
        }
    }

    /// Requests the compositor to toggle floating mode on window `window_id`.
    pub fn toggle_float(&self, window_id: u64) {
        if let Some(manager) = &self.manager {
            let (lo, hi) = pack_u64(window_id);
            manager.toggle_float(lo, hi);
        }
    }

    /// Requests the compositor to reload theme files and broadcast updated tokens.
    pub fn reload_theme(&self) {
        if let Some(manager) = &self.manager {
            manager.reload_theme();
        }
    }

    /// Sends a `shell_reply` (or `shell_reply_fd` via `memfd` when the payload exceeds Wayland's
    /// inline wire message limit) completing a relayed `shell_command` event.
    pub fn shell_reply(&self, seq: u32, ok: bool, json_payload: &str) {
        let Some(manager) = &self.manager else {
            return;
        };
        let bytes = json_payload.as_bytes();
        if bytes.len() <= MAX_INLINE_SHELL_REPLY_BYTES {
            manager.shell_reply(seq, u32::from(ok), json_payload.to_owned());
            return;
        }
        match write_shell_reply_memfd(bytes) {
            Ok((file, byte_size)) => {
                manager.shell_reply_fd(seq, u32::from(ok), file.as_fd(), byte_size);
            }
            Err(err) => {
                tracing::warn!(
                    seq,
                    bytes = bytes.len(),
                    error = %err,
                    "failed to allocate memfd for large shell_reply; sending error reply"
                );
                let fallback = serde_json::json!({
                    "error": format!("failed to send large shell_reply ({} bytes): {err}", bytes.len())
                })
                .to_string();
                manager.shell_reply(seq, 0, fallback);
            }
        }
    }

    /// Sends a `capture_request(action, args_json)` to the compositor.
    pub fn capture_request(&self, action: &str, args_json: &str) {
        if let Some(manager) = &self.manager {
            manager.capture_request(action.to_owned(), args_json.to_owned());
        }
    }

    fn send_versioned(
        &self,
        version: RequestVersion,
        request: &str,
        send: impl FnOnce(&KylverShellManagerV1),
    ) -> bool {
        let minimum = match version {
            RequestVersion::Required(v) | RequestVersion::Optional(v) => v,
        };
        let Some(manager) = &self.manager else {
            match version {
                RequestVersion::Required(_) => {
                    tracing::warn!("kylver_shell_manager_v1 is not bound; cannot send {request}")
                }
                RequestVersion::Optional(_) => {
                    tracing::debug!("kylver_shell_manager_v1 is not bound; cannot send {request}")
                }
            }
            return false;
        };
        if manager.version() >= minimum && self.manager_version >= minimum {
            send(manager);
            return true;
        }
        match version {
            RequestVersion::Required(_) => tracing::warn!(
                version = manager.version(),
                "kylver_shell_manager_v1 bound below v{minimum}; cannot send {request}"
            ),
            RequestVersion::Optional(_) => tracing::debug!(
                version = manager.version(),
                "kylver_shell_manager_v1 bound below v{minimum}; cannot send {request}"
            ),
        }
        false
    }

    /// Requests the compositor to terminate the user desktop session cleanly via
    /// `kylver_shell_manager_v1.quit_session` (protocol v2).
    ///
    /// Returns `true` when the request was queued on a bound v2+ manager, or `false` (after
    /// logging a warning) when the manager is unbound or negotiated at protocol v1.
    #[must_use]
    pub fn quit_session(&self) -> bool {
        self.send_versioned(
            RequestVersion::Required(2),
            "quit_session",
            KylverShellManagerV1::quit_session,
        )
    }

    /// Requests the compositor to update native Night Light settings via
    /// `kylver_shell_manager_v1.set_night_light` (protocol v3).
    ///
    /// Returns `true` when the request was queued on a bound v3+ manager, or `false` (after
    /// logging a warning) when the manager is unbound or negotiated below v3.
    #[must_use]
    pub fn set_night_light(&self, enabled: bool, temperature_k: u32, mode: &str) -> bool {
        self.send_versioned(RequestVersion::Required(3), "set_night_light", |manager| {
            manager.set_night_light(u32::from(enabled), temperature_k, mode.to_owned());
        })
    }

    /// Requests the compositor to update display output DPMS power state via
    /// `kylver_shell_manager_v1.set_dpms` (protocol v4).
    ///
    /// Returns `true` when the request was queued on a bound v4+ manager, or `false` (after
    /// logging a warning) when the manager is unbound or negotiated below v4.
    #[must_use]
    pub fn set_dpms(&self, mode: DpmsMode, output_name: Option<&str>) -> bool {
        self.send_versioned(RequestVersion::Required(4), "set_dpms", |manager| {
            manager.set_dpms(mode.to_protocol(), output_name.unwrap_or("").to_owned());
        })
    }

    /// Requests compositor-supervised session lock via `kylver_shell_manager_v1.request_lock`
    /// (protocol v4).
    ///
    /// Returns `true` when the request was queued on a bound v4+ manager, or `false` (after
    /// logging a warning) when the manager is unbound or negotiated below v4.
    #[must_use]
    pub fn request_lock(&self) -> bool {
        self.send_versioned(
            RequestVersion::Required(4),
            "request_lock",
            KylverShellManagerV1::request_lock,
        )
    }

    /// Requests the compositor to cycle the active XKB keyboard layout group by signed `delta`
    /// (`+1` next, `-1` previous) via `kylver_shell_manager_v1.switch_keyboard_layout`
    /// (protocol v5).
    ///
    /// Returns `true` when the request was queued on a bound v5+ manager, or `false` (after
    /// logging a warning) when the manager is unbound or negotiated below v5.
    #[must_use]
    pub fn switch_keyboard_layout(&self, delta: i32) -> bool {
        self.send_versioned(
            RequestVersion::Required(5),
            "switch_keyboard_layout",
            |manager| {
                manager.switch_keyboard_layout(delta);
            },
        )
    }

    /// Requests the compositor to activate zero-based XKB keyboard layout group `index` via
    /// `kylver_shell_manager_v1.set_keyboard_layout_index` (protocol v5).
    ///
    /// Returns `true` when the request was queued on a bound v5+ manager, or `false` (after
    /// logging a warning) when the manager is unbound or negotiated below v5.
    #[must_use]
    pub fn set_keyboard_layout_index(&self, index: u32) -> bool {
        self.send_versioned(
            RequestVersion::Required(5),
            "set_keyboard_layout_index",
            |manager| {
                manager.set_keyboard_layout_index(index);
            },
        )
    }

    /// Pushes a JSON-encoded `ActivitySnapshot` to the compositor via
    /// `kylver_shell_manager_v1.sync_activity_snapshot` (protocol v6).
    ///
    /// Returns `true` when the request was queued on a bound v6+ manager, or `false` when the
    /// manager is unbound, negotiated below v6, or the payload exceeds the inline Wayland wire
    /// ceiling.
    #[must_use]
    pub fn sync_activity_snapshot(&self, json_payload: &str) -> bool {
        if json_payload.len() > MAX_INLINE_SHELL_REPLY_BYTES {
            tracing::warn!(
                bytes = json_payload.len(),
                cap = MAX_INLINE_SHELL_REPLY_BYTES,
                "activity_snapshot payload exceeds inline wire cap; dropping update"
            );
            return false;
        }
        self.send_versioned(
            RequestVersion::Optional(6),
            "sync_activity_snapshot",
            |manager| {
                manager.sync_activity_snapshot(json_payload.to_owned());
            },
        )
    }

    /// Pushes the Start Menu application catalog via `kylver_shell_manager_v1.sync_app_catalog_fd`
    /// (protocol v6).
    ///
    /// Returns `true` when the request was queued on a bound v6+ manager, or `false` when the
    /// manager is unbound or negotiated below v6.
    #[must_use]
    pub fn sync_app_catalog_fd(&self, memfd: BorrowedFd<'_>, byte_size: u32) -> bool {
        self.send_versioned(
            RequestVersion::Optional(6),
            "sync_app_catalog_fd",
            |manager| {
                manager.sync_app_catalog_fd(memfd, byte_size);
            },
        )
    }
}

fn snapshot_event(json: &str, label: &str) -> Option<WaylandEvent> {
    match serde_json::from_str::<CompositorSnapshot>(json) {
        Ok(snapshot) => Some(WaylandEvent::StateSnapshot(Box::new(snapshot))),
        Err(err) => {
            tracing::warn!(error = %err, "ignoring malformed {label} payload");
            None
        }
    }
}

fn event_payload(memfd: OwnedFd, byte_size: u32, label: &str) -> Option<String> {
    match read_shell_event_memfd(memfd, byte_size, label) {
        Ok(payload) => Some(payload),
        Err(err) => {
            tracing::warn!(byte_size, error = %err, "ignoring unreadable {label} memfd");
            None
        }
    }
}

fn capture_event(json: &str) -> Option<WaylandEvent> {
    match serde_json::from_str::<CaptureEventPayload>(json) {
        Ok(event) => Some(WaylandEvent::CaptureEvent(event)),
        Err(err) => {
            tracing::warn!(error = %err, "ignoring malformed capture_event payload");
            None
        }
    }
}

pub(super) fn translate_event(event: Event) -> Option<WaylandEvent> {
    match event {
        Event::StateSnapshot { json_payload } => snapshot_event(&json_payload, "state_snapshot"),
        Event::StateSnapshotFd { memfd, byte_size } => {
            event_payload(memfd, byte_size, "state_snapshot_fd")
                .and_then(|json| snapshot_event(&json, "state_snapshot_fd"))
        }
        Event::ThemeChanged { toml_payload } => Some(WaylandEvent::ThemeChanged(toml_payload)),
        Event::ThemeChangedFd { memfd, byte_size } => {
            event_payload(memfd, byte_size, "theme_changed_fd").map(WaylandEvent::ThemeChanged)
        }
        Event::LauncherCommand { action, route } => Some(WaylandEvent::LauncherCommand {
            action,
            route: (!route.trim().is_empty()).then_some(route),
        }),
        Event::BarCommand { action } => Some(WaylandEvent::BarCommand { action }),
        Event::ShellCommand {
            seq,
            target,
            action,
            args_json,
        } => Some(WaylandEvent::ShellCommand {
            seq,
            target,
            action,
            args_json,
        }),
        Event::GpuReset => Some(WaylandEvent::GpuReset),
        Event::CaptureCommand { action, args_json } => {
            Some(WaylandEvent::CaptureCommand { action, args_json })
        }
        Event::CaptureEvent { event_json } => capture_event(&event_json),
        Event::DpmsChanged {
            output_name,
            powered,
        } => Some(WaylandEvent::DpmsChanged {
            output_name,
            powered: powered != 0,
        }),
        Event::LockStateChanged { locked, secure } => Some(WaylandEvent::LockStateChanged {
            locked: locked != 0,
            secure: secure != 0,
        }),
        Event::LaunchDesktopApp {
            desktop_id,
            target_workspace,
        } => Some(WaylandEvent::LaunchDesktopApp {
            desktop_id,
            target_workspace,
        }),
        _ => None,
    }
}
