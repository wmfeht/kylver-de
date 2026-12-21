// SPDX-License-Identifier: MIT

use crate::host::{
    ConfigFileKind, HostResult, InMemorySettingsHost, KeybindEntry, resolve_keybind_entries,
    trait_def,
};
use kylver_luau::{
    DEFAULT_RESIZE_STEP_PX, KeybindOverrides, LockscreenKeybindPolicy, UniversalCopyPastePolicy,
};
use std::collections::BTreeMap;

pub(in crate::host) fn keybinds(host: &InMemorySettingsHost) -> Vec<KeybindEntry> {
    let g = host.lock();
    resolve_keybind_entries(&g.keybinds)
}

pub(in crate::host) fn resize_step_px(host: &InMemorySettingsHost) -> i32 {
    let g = host.lock();
    g.keybinds.resize_step_px.unwrap_or(DEFAULT_RESIZE_STEP_PX)
}

pub(in crate::host) fn lockscreen_keybind_policy(
    host: &InMemorySettingsHost,
) -> LockscreenKeybindPolicy {
    let g = host.lock();
    g.keybinds.lockscreen
}

pub(in crate::host) fn universal_copy_paste_policy(
    host: &InMemorySettingsHost,
) -> UniversalCopyPastePolicy {
    let g = host.lock();
    g.keybinds.universal_copy_paste.clone()
}

pub(in crate::host) fn set_keybind(
    host: &InMemorySettingsHost,
    id: &str,
    chord: &str,
) -> HostResult {
    let canonical = trait_def::canonical_chord(chord)?;
    let mut g = host.lock();
    g.guard_config_write(ConfigFileKind::Keybinds)?;
    g.keybinds.bindings.insert(id.to_owned(), canonical);
    Ok(())
}

pub(in crate::host) fn reset_keybind(host: &InMemorySettingsHost, id: &str) -> HostResult {
    let mut g = host.lock();
    g.guard_config_write(ConfigFileKind::Keybinds)?;
    g.keybinds.bindings.remove(id);
    Ok(())
}

pub(in crate::host) fn set_resize_step_px(host: &InMemorySettingsHost, px: i32) -> HostResult {
    let mut g = host.lock();
    g.guard_config_write(ConfigFileKind::Keybinds)?;
    g.keybinds.resize_step_px = Some(px);
    Ok(())
}

pub(in crate::host) fn set_lockscreen_keybind_policy(
    host: &InMemorySettingsHost,
    policy: LockscreenKeybindPolicy,
) -> HostResult {
    let mut g = host.lock();
    g.guard_config_write(ConfigFileKind::Keybinds)?;
    g.keybinds.lockscreen = policy;
    Ok(())
}

pub(in crate::host) fn set_universal_copy_paste_policy(
    host: &InMemorySettingsHost,
    policy: UniversalCopyPastePolicy,
) -> HostResult {
    let mut g = host.lock();
    g.guard_config_write(ConfigFileKind::Keybinds)?;
    g.keybinds.universal_copy_paste = policy.normalized();
    Ok(())
}

pub(in crate::host) fn reset_all_keybinds(host: &InMemorySettingsHost) -> HostResult {
    let mut g = host.lock();
    g.guard_config_write(ConfigFileKind::Keybinds)?;
    g.keybinds = KeybindOverrides {
        resize_step_px: Some(DEFAULT_RESIZE_STEP_PX),
        bindings: BTreeMap::new(),
        ..KeybindOverrides::default()
    };
    Ok(())
}

pub(in crate::host) fn reload_workflows(host: &InMemorySettingsHost) -> HostResult {
    let mut g = host.lock();
    g.workflow_reloads = g.workflow_reloads.saturating_add(1);
    Ok(())
}
