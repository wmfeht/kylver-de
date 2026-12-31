// SPDX-License-Identifier: MIT

use crate::host::config_health::ConfigFileKind;
use crate::host::{
    HostResult, KeybindEntry, KylverSettingsHost, LiveSettingsHost, resolve_keybind_entries,
    trait_def,
};
use kylver_luau::{
    DEFAULT_RESIZE_STEP_PX, KeybindOverrides, LockscreenKeybindPolicy, UniversalCopyPastePolicy,
};
use kylver_protocol::ipc::{ControlRequest, ControlResponse};

pub(in crate::host) fn keybinds(host: &LiveSettingsHost) -> Vec<KeybindEntry> {
    resolve_keybind_entries(&host.load_keybind_overrides())
}

pub(in crate::host) fn resize_step_px(host: &LiveSettingsHost) -> i32 {
    host.load_keybind_overrides()
        .resize_step_px
        .unwrap_or(DEFAULT_RESIZE_STEP_PX)
}

pub(in crate::host) fn lockscreen_keybind_policy(
    host: &LiveSettingsHost,
) -> LockscreenKeybindPolicy {
    host.load_keybind_overrides().lockscreen
}

pub(in crate::host) fn universal_copy_paste_policy(
    host: &LiveSettingsHost,
) -> UniversalCopyPastePolicy {
    host.load_keybind_overrides().universal_copy_paste
}

pub(in crate::host) fn set_keybind(host: &LiveSettingsHost, id: &str, chord: &str) -> HostResult {
    let canonical = trait_def::canonical_chord(chord)?;
    update_keybinds(host, |overrides| {
        overrides.bindings.insert(id.to_owned(), canonical);
    })
}

pub(in crate::host) fn reset_keybind(host: &LiveSettingsHost, id: &str) -> HostResult {
    update_keybinds(host, |overrides| {
        overrides.bindings.remove(id);
    })
}

pub(in crate::host) fn set_resize_step_px(host: &LiveSettingsHost, px: i32) -> HostResult {
    update_keybinds(host, |overrides| {
        overrides.resize_step_px = Some(px);
    })
}

pub(in crate::host) fn set_lockscreen_keybind_policy(
    host: &LiveSettingsHost,
    policy: LockscreenKeybindPolicy,
) -> HostResult {
    update_keybinds(host, |overrides| {
        overrides.lockscreen = policy;
    })
}

pub(in crate::host) fn set_universal_copy_paste_policy(
    host: &LiveSettingsHost,
    policy: UniversalCopyPastePolicy,
) -> HostResult {
    update_keybinds(host, |overrides| {
        overrides.universal_copy_paste = policy.normalized();
    })
}

pub(in crate::host) fn reset_all_keybinds(host: &LiveSettingsHost) -> HostResult {
    host.guard_config_write(ConfigFileKind::Keybinds)?;
    host.save_keybind_overrides(&KeybindOverrides::default())?;
    let _ = host.reload_workflows();
    Ok(())
}

pub(in crate::host) fn reload_workflows(host: &LiveSettingsHost) -> HostResult {
    match host.send_ipc(&ControlRequest::WorkflowReload)? {
        ControlResponse::Ok { .. } => Ok(()),
        ControlResponse::Err { message } => Err(message),
    }
}

fn update_keybinds(
    host: &LiveSettingsHost,
    change: impl FnOnce(&mut KeybindOverrides),
) -> HostResult {
    let mut overrides = host.load_keybind_overrides_for_write()?;
    change(&mut overrides);
    host.save_keybind_overrides(&overrides)?;
    let _ = host.reload_workflows();
    Ok(())
}

pub(in crate::host) fn app_shortcuts_config(
    _host: &LiveSettingsHost,
) -> kylver_tokens::AppShortcutsConfig {
    kylver_tokens::AppShortcutsConfig::load_default().unwrap_or_default()
}

pub(in crate::host) fn save_app_shortcuts_config(
    _host: &LiveSettingsHost,
    config: &kylver_tokens::AppShortcutsConfig,
) -> HostResult {
    config.save_default().map_err(|err| err.to_string())
}

pub(in crate::host) fn active_app_hotkeys(
    host: &LiveSettingsHost,
) -> Vec<kylver_protocol::ipc::AppHotkeySummary> {
    let Ok(ControlResponse::Ok {
        data: Some(val), ..
    }) = host.send_ipc(&ControlRequest::Input {
        command: kylver_protocol::ipc::InputCommand::AppShortcutsList,
    })
    else {
        return Vec::new();
    };
    serde_json::from_value(val).unwrap_or_default()
}

pub(in crate::host) fn revoke_active_app_hotkey(host: &LiveSettingsHost, id: u64) -> HostResult {
    match host.send_ipc(&ControlRequest::Input {
        command: kylver_protocol::ipc::InputCommand::AppShortcutRevoke { id },
    })? {
        ControlResponse::Ok { .. } => Ok(()),
        ControlResponse::Err { message } => Err(message),
    }
}
