// SPDX-License-Identifier: MIT

//! Publish normalized media activity once all three services have reported.

use kylver_protocol::ipc::ActivitySnapshot;
use kylver_services::{PlaybackStatus, ShellSnapshot, SliceRevisions};

use super::HostRuntime;
use super::transport::HostTransport;

/// Computes initial `(pipewire_ready, media_ready, tray_ready)` flags for gating the first
/// `sync_activity_snapshot` push to the compositor.
///
/// Compares slice revisions against [`SliceRevisions::initial`] (which starts at `1`, not `0`) so
/// live session services never push a premature empty snapshot before initial PipeWire, MPRIS2,
/// and SNI tray discovery completes.
pub(super) fn initial_activity_service_readiness(
    live_session_services: bool,
    snapshot: &ShellSnapshot,
    slices: SliceRevisions,
) -> (bool, bool, bool) {
    let base = SliceRevisions::initial();
    let pipewire =
        !live_session_services || snapshot.pipewire.available || slices.pipewire > base.pipewire;
    let media = !live_session_services || snapshot.media.available || slices.media > base.media;
    let tray = !live_session_services || snapshot.tray.available || slices.tray > base.tray;
    (pipewire, media, tray)
}

/// Builds a normalized [`ActivitySnapshot`] from live PipeWire, MPRIS2, and StatusNotifierItem
/// snapshots for `kylver_shell_manager_v1.sync_activity_snapshot` (protocol v6).
#[must_use]
pub fn build_activity_snapshot(snapshot: &ShellSnapshot) -> ActivitySnapshot {
    let mut activity = ActivitySnapshot::default();

    for node in snapshot
        .pipewire
        .nodes
        .iter()
        .filter(|node| node.is_active_media_stream())
    {
        record_media(&mut activity, node.sec_pid, node.app_name.as_deref());
    }
    for stream in snapshot
        .pipewire
        .streams
        .iter()
        .filter(|s| s.state.eq_ignore_ascii_case("running"))
    {
        record_media(&mut activity, stream.sec_pid, stream.app_name.as_deref());
    }
    record_players(snapshot, &mut activity);
    activity
        .dbus_service_pids
        .extend(snapshot.tray.items.iter().filter_map(|item| item.owner_pid));
    activity.normalize();
    activity
}

fn record_media(activity: &mut ActivitySnapshot, pid: Option<u32>, name: Option<&str>) {
    activity.active_media_pids.extend(pid);
    activity
        .active_media_app_names
        .extend(name.map(str::to_owned));
}

fn record_players(snapshot: &ShellSnapshot, activity: &mut ActivitySnapshot) {
    for player in &snapshot.media.players {
        if let Some(pid) = player.owner_pid {
            activity.dbus_service_pids.push(pid);
        }
        if player.playback_status != PlaybackStatus::Playing {
            continue;
        }
        record_media(activity, player.owner_pid, player.desktop_entry.as_deref());
        if !player.identity.trim().is_empty() {
            activity
                .active_media_app_names
                .push(player.identity.clone());
        }
        if let Some(key_base) = player.key.split('.').next()
            && !key_base.trim().is_empty()
        {
            activity.active_media_app_names.push(key_base.to_owned());
        }
    }
}

impl<T: HostTransport> HostRuntime<T> {
    const fn is_activity_snapshot_ready(&self) -> bool {
        self.activity_pipewire_ready && self.activity_media_ready && self.activity_tray_ready
    }

    pub(super) fn sync_activity_snapshot_if_changed(&mut self, force: bool) {
        if !self.is_activity_snapshot_ready() {
            return;
        }
        let next = build_activity_snapshot(&self.latest_snapshot);
        if !force && self.last_activity_snapshot.as_ref() == Some(&next) {
            return;
        }
        if let Ok(json) = serde_json::to_string(&next) {
            let _ = self.wayland.sync_activity_snapshot(&json);
            self.last_activity_snapshot = Some(next);
        }
    }
}
