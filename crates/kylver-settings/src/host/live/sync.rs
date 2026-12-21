// SPDX-License-Identifier: MIT

use crate::host::config_health::ConfigFileKind;
use crate::host::{HostResult, KylverSettingsHost, LiveSettingsHost};
use kylver_protocol::ipc::{
    ControlRequest, ControlResponse, SyncCommand, SyncPreviewReport, SyncRevertMode, SyncRunReport,
    SyncStatusSnapshot, SyncTargetMode, SyncTargetRunOutcome, SyncTargetState, SyncToneOverride,
};
use kylver_services::{SyncPluginDescriptor, SyncRuntimeInputs};
use kylver_tokens::ThemeTone;
use serde_json::Value;

pub(in crate::host) fn sync_status(host: &LiveSettingsHost) -> SyncStatusSnapshot {
    host.refresh_sync_config_health();
    if let Some(snapshot) = shell_sync_status(host) {
        return snapshot;
    }
    let _ = host.sync_service.reload_config();
    host.sync_service.status_snapshot()
}

pub(in crate::host) fn sync_plugin_descriptors(
    host: &LiveSettingsHost,
) -> Vec<SyncPluginDescriptor> {
    host.refresh_sync_config_health();
    let _ = host.sync_service.reload_config();
    let mut descriptors = host.sync_service.plugin_descriptors();
    if let Some(snapshot) = shell_sync_status(host) {
        for desc in &mut descriptors {
            if let Some(live) = snapshot.targets.iter().find(|t| t.id == desc.id) {
                desc.mode = live.mode;
                desc.tone_override = live.tone_override;
                desc.effective_tone = live.effective_tone;
                desc.detected = live.detected;
                desc.active = live.active;
                desc.status = live.status;
                desc.last_run_unix = live.last_run_unix;
                desc.last_error.clone_from(&live.last_error);
                desc.conflict_paths.clone_from(&live.conflict_paths);
                desc.owned_file_count = live.owned_file_count;
            }
        }
    }
    descriptors
}

pub(in crate::host) fn sync_set_enabled(host: &LiveSettingsHost, enabled: bool) -> HostResult {
    host.guard_config_write(ConfigFileKind::Sync)?;
    host.update_config(
        host.sync_service.set_enabled(enabled),
        "Failed to update sync enabled state",
    )
}

pub(in crate::host) fn sync_set_auto(host: &LiveSettingsHost, auto_sync: bool) -> HostResult {
    host.guard_config_write(ConfigFileKind::Sync)?;
    host.update_config(
        host.sync_service.set_auto_sync(auto_sync),
        "Failed to update auto-sync setting",
    )
}

pub(in crate::host) fn sync_set_global_tone(
    host: &LiveSettingsHost,
    tone: ThemeTone,
) -> HostResult {
    host.update_sync(Change::GlobalTone(tone))
}

pub(in crate::host) fn sync_set_target_mode(
    host: &LiveSettingsHost,
    id: &str,
    mode: SyncTargetMode,
) -> HostResult {
    host.update_sync(Change::Mode(id, mode))
}

pub(in crate::host) fn sync_set_target_tone(
    host: &LiveSettingsHost,
    id: &str,
    tone: SyncToneOverride,
) -> HostResult {
    host.update_sync(Change::Tone(id, tone))
}

pub(in crate::host) fn sync_set_target_setting(
    host: &LiveSettingsHost,
    id: &str,
    key: &str,
    value: Value,
) -> HostResult {
    host.update_sync(Change::Setting(id, key, value))
}

pub(in crate::host) fn sync_reset_target_settings(host: &LiveSettingsHost, id: &str) -> HostResult {
    host.update_sync(Change::Reset(id))
}

pub(in crate::host) fn sync_run(
    host: &LiveSettingsHost,
    target: Option<&str>,
    force: bool,
) -> HostResult<SyncRunReport> {
    let command = SyncCommand::Run {
        target: target.map(str::to_owned),
        force,
    };
    host.report(command, "run", |inputs| {
        host.sync_service
            .run(target, force, inputs)
            .map_err(|err| format!("Sync failed: {err}"))
    })
}

pub(in crate::host) fn sync_preview(
    host: &LiveSettingsHost,
    target: Option<&str>,
) -> HostResult<SyncPreviewReport> {
    let command = SyncCommand::Preview {
        target: target.map(str::to_owned),
    };
    host.report(command, "preview", |inputs| {
        host.sync_service
            .preview(target, inputs)
            .map_err(|err| format!("Preview failed: {err}"))
    })
}

pub(in crate::host) fn sync_revert(
    host: &LiveSettingsHost,
    id: &str,
    mode: SyncRevertMode,
) -> HostResult<SyncTargetRunOutcome> {
    sync_response(
        host.try_sync_ipc(SyncCommand::Revert {
            target: id.to_owned(),
            mode,
        }),
        "revert",
        || SyncTargetRunOutcome {
            target_id: id.to_owned(),
            status: SyncTargetState::Ok,
            ..SyncTargetRunOutcome::default()
        },
        || {
            let _ = host.sync_service.reload_config();
            host.sync_service
                .revert_with_mode(id, mode)
                .map_err(|err| format!("Revert failed for `{id}`: {err}"))
        },
    )
}

pub(in crate::host) fn sync_reload_plugins(host: &LiveSettingsHost) -> HostResult {
    host.refresh_sync_config_health();
    match host.try_sync_ipc(SyncCommand::Reload) {
        SyncIpcOutcome::ShellError(msg) => Err(msg),
        SyncIpcOutcome::Ok(_) | SyncIpcOutcome::Unavailable => {
            let _ = host.sync_service.reload_config();
            host.sync_service.reload_plugins();
            Ok(())
        }
    }
}

enum SyncIpcOutcome {
    Ok(Option<Value>),
    ShellError(String),
    Unavailable,
}

impl LiveSettingsHost {
    fn reload_sync_inputs(&self) -> SyncRuntimeInputs {
        let _ = self.sync_service.reload_config();
        self.sync_runtime_inputs()
    }

    fn sync_runtime_inputs(&self) -> SyncRuntimeInputs {
        let theme = self.theme_snapshot();
        let input = self.input_config_store().snapshot().config;
        SyncRuntimeInputs::from_theme_and_input(&theme, input)
    }

    fn try_sync_ipc(&self, command: SyncCommand) -> SyncIpcOutcome {
        match self.send_ipc(&ControlRequest::Sync { command }) {
            Ok(ControlResponse::Ok { data, .. }) => SyncIpcOutcome::Ok(data),
            Ok(ControlResponse::Err { message }) => {
                if message.contains("kylver-shell is not connected") {
                    SyncIpcOutcome::Unavailable
                } else {
                    SyncIpcOutcome::ShellError(message)
                }
            }
            Err(_) => SyncIpcOutcome::Unavailable,
        }
    }

    fn run_local_sync_if_active(&self, target: Option<&str>) -> HostResult {
        let cfg = self.sync_service.config();
        if !cfg.enabled || !cfg.auto_sync_on_change {
            return Ok(());
        }
        if let Some(id) = target {
            let active = self
                .sync_service
                .status_snapshot()
                .targets
                .iter()
                .any(|t| t.id == id && t.active);
            if !active {
                return Ok(());
            }
        }
        let inputs = self.sync_runtime_inputs();
        self.sync_service
            .run(target, false, &inputs)
            .map(|_| ())
            .map_err(|err| format!("Sync failed: {err}"))
    }

    fn notify_shell_sync_reload(&self) {
        let _ = self.send_ipc(&ControlRequest::Sync {
            command: SyncCommand::Reload,
        });
    }
}

fn shell_sync_status(host: &LiveSettingsHost) -> Option<SyncStatusSnapshot> {
    let SyncIpcOutcome::Ok(Some(data)) = host.try_sync_ipc(SyncCommand::Status) else {
        return None;
    };
    serde_json::from_value(data).ok()
}

impl LiveSettingsHost {
    fn update_config(
        &self,
        result: Result<kylver_services::SyncConfig, impl std::fmt::Display>,
        context: &str,
    ) -> HostResult {
        let saved = result.map_err(|err| format!("{context}: {err}"))?;
        self.record_saved(crate::host::live::config_guard::SavedConfig::Sync(&saved));
        self.notify_shell_sync_reload();
        Ok(())
    }

    fn update_sync(&self, change: Change<'_>) -> HostResult {
        self.guard_config_write(ConfigFileKind::Sync)?;
        match self.try_sync_ipc(change.command()) {
            SyncIpcOutcome::Ok(_) => Ok(()),
            SyncIpcOutcome::ShellError(msg) => Err(msg),
            SyncIpcOutcome::Unavailable => {
                let target = change.persist(self)?;
                self.run_local_sync_if_active(target)
            }
        }
    }

    fn report<T: serde::de::DeserializeOwned + Default>(
        &self,
        command: SyncCommand,
        operation: &str,
        offline: impl FnOnce(&SyncRuntimeInputs) -> HostResult<T>,
    ) -> HostResult<T> {
        sync_response(self.try_sync_ipc(command), operation, T::default, || {
            let inputs = self.reload_sync_inputs();
            offline(&inputs)
        })
    }
}

// A change is sent to the shell first. Only an unavailable shell permits a local
// write; a shell-reported error must be returned to the caller as-is.
enum Change<'a> {
    GlobalTone(ThemeTone),
    Mode(&'a str, SyncTargetMode),
    Tone(&'a str, SyncToneOverride),
    Setting(&'a str, &'a str, Value),
    Reset(&'a str),
}

impl<'a> Change<'a> {
    fn command(&self) -> SyncCommand {
        match *self {
            Self::GlobalTone(tone) => SyncCommand::SetTone {
                target: None,
                tone: tone.into(),
            },
            Self::Mode(id, mode) => SyncCommand::SetMode {
                target: id.to_owned(),
                mode,
            },
            Self::Tone(id, tone) => SyncCommand::SetTone {
                target: Some(id.to_owned()),
                tone,
            },
            Self::Setting(id, key, ref value) => SyncCommand::SetSetting {
                target: id.to_owned(),
                key: key.to_owned(),
                value: value.clone(),
            },
            Self::Reset(id) => SyncCommand::ResetSettings {
                target: id.to_owned(),
            },
        }
    }

    fn persist(self, host: &LiveSettingsHost) -> HostResult<Option<&'a str>> {
        let service = &host.sync_service;
        match self {
            Self::GlobalTone(tone) => service
                .set_global_tone(tone)
                .map(|cfg| {
                    host.record_saved(crate::host::live::config_guard::SavedConfig::Sync(&cfg));
                    None
                })
                .map_err(|err| format!("Failed to update global theme tone: {err}")),
            Self::Mode(id, mode) => service
                .set_target_mode(id, mode)
                .map(|cfg| {
                    host.record_saved(crate::host::live::config_guard::SavedConfig::Sync(&cfg));
                    Some(id)
                })
                .map_err(|err| format!("Failed to update target mode for `{id}`: {err}")),
            Self::Tone(id, tone) => service
                .set_target_tone(id, tone)
                .map(|cfg| {
                    host.record_saved(crate::host::live::config_guard::SavedConfig::Sync(&cfg));
                    Some(id)
                })
                .map_err(|err| format!("Failed to update target tone for `{id}`: {err}")),
            Self::Setting(id, key, value) => service
                .set_target_setting(id, key, value)
                .map(|cfg| {
                    host.record_saved(crate::host::live::config_guard::SavedConfig::Sync(&cfg));
                    Some(id)
                })
                .map_err(|err| format!("Failed to update `{key}` for `{id}`: {err}")),
            Self::Reset(id) => service
                .reset_target_settings(id)
                .map(|cfg| {
                    host.record_saved(crate::host::live::config_guard::SavedConfig::Sync(&cfg));
                    Some(id)
                })
                .map_err(|err| format!("Failed to reset settings for `{id}`: {err}")),
        }
    }
}

fn sync_response<T: serde::de::DeserializeOwned>(
    outcome: SyncIpcOutcome,
    operation: &str,
    empty: impl FnOnce() -> T,
    offline: impl FnOnce() -> HostResult<T>,
) -> HostResult<T> {
    match outcome {
        SyncIpcOutcome::Ok(Some(data)) => serde_json::from_value(data)
            .map_err(|err| format!("Invalid sync {operation} response from kylver-shell: {err}")),
        SyncIpcOutcome::Ok(None) => Ok(empty()),
        SyncIpcOutcome::ShellError(msg) => Err(msg),
        SyncIpcOutcome::Unavailable => offline(),
    }
}
