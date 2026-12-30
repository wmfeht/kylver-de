// SPDX-License-Identifier: MIT

use kylver_tokens::UpdateSnapshot;

use crate::host::live::updates::{validate_release_url, validate_update_command};
use crate::host::{HostResult, InMemorySettingsHost};

#[derive(Clone, Debug, Default)]
pub(super) struct UpdatesMockState {
    pub(super) snapshot: UpdateSnapshot,
    pub(super) check_override: Option<UpdateSnapshot>,
    pub(super) check_calls: Vec<bool>,
    pub(super) launched_commands: Vec<String>,
    pub(super) opened_urls: Vec<String>,
    pub(super) shell_restarts: u32,
    pub(super) fail_launch: Option<String>,
    pub(super) fail_restart: Option<String>,
}

pub(in crate::host) fn update_snapshot(host: &InMemorySettingsHost) -> UpdateSnapshot {
    let mut snap = host.lock().updates_mock.snapshot.clone();
    let cfg = host.lock().shell_config.updates;
    snap.effective_channel = snap.install_source.pinned_channel().unwrap_or(cfg.channel);
    snap
}

pub(in crate::host) fn check_for_updates(
    host: &InMemorySettingsHost,
    force: bool,
) -> UpdateSnapshot {
    let mut guard = host.lock();
    let cfg = guard.shell_config.updates;
    guard.updates_mock.check_calls.push(force);
    if let Some(next) = guard.updates_mock.check_override.clone() {
        guard.updates_mock.snapshot = next;
    }
    guard.updates_mock.snapshot.effective_channel = guard
        .updates_mock
        .snapshot
        .install_source
        .pinned_channel()
        .unwrap_or(cfg.channel);
    guard.updates_mock.snapshot.clone()
}

pub(in crate::host) fn skip_update_version(
    host: &InMemorySettingsHost,
    tag: &str,
) -> UpdateSnapshot {
    let mut guard = host.lock();
    let trimmed = tag.trim();
    if !trimmed.is_empty() {
        guard.updates_mock.snapshot.skipped_tag = Some(trimmed.to_owned());
    }
    guard.updates_mock.snapshot.clone()
}

pub(in crate::host) fn clear_skipped_update(host: &InMemorySettingsHost) -> UpdateSnapshot {
    let mut guard = host.lock();
    guard.updates_mock.snapshot.skipped_tag = None;
    guard.updates_mock.snapshot.clone()
}

pub(in crate::host) fn launch_update_command(
    host: &InMemorySettingsHost,
    command: &str,
) -> HostResult<String> {
    let validated = validate_update_command(command)?;
    let mut guard = host.lock();
    if let Some(err) = guard.updates_mock.fail_launch.clone() {
        return Err(err);
    }
    guard
        .updates_mock
        .launched_commands
        .push(validated.to_owned());
    Ok(format!("Opened update command: {validated}"))
}

pub(in crate::host) fn restart_shell_service(host: &InMemorySettingsHost) -> HostResult {
    let mut guard = host.lock();
    if let Some(err) = guard.updates_mock.fail_restart.clone() {
        return Err(err);
    }
    guard.updates_mock.shell_restarts += 1;
    Ok(())
}

pub(in crate::host) fn open_release_url(host: &InMemorySettingsHost, url: &str) -> HostResult {
    let validated = validate_release_url(url)?;
    host.lock()
        .updates_mock
        .opened_urls
        .push(validated.to_owned());
    Ok(())
}
