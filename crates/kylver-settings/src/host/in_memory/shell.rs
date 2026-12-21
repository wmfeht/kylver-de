// SPDX-License-Identifier: MIT

use crate::host::{ConfigFileKind, HostResult, InMemorySettingsHost, PinnedItemSummary};
use kylver_services::ShellConfig;
use kylver_tokens::ThemeTone;

pub(in crate::host) fn shell_config(host: &InMemorySettingsHost) -> ShellConfig {
    host.lock().shell_config.clone()
}

pub(in crate::host) fn save_shell_config(
    host: &InMemorySettingsHost,
    cfg: &ShellConfig,
) -> HostResult {
    let mut g = host.lock();
    g.guard_config_write(ConfigFileKind::Shell)?;
    g.shell_config = cfg.clone().normalized();
    Ok(())
}

pub(in crate::host) fn save_theme_variant(
    host: &InMemorySettingsHost,
    slug: &str,
    tone: ThemeTone,
) -> HostResult {
    let mut g = host.lock();
    g.guard_config_write(ConfigFileKind::Shell)?;
    g.shell_config.theme_variants.insert(slug.to_owned(), tone);
    Ok(())
}

pub(in crate::host) fn pinned_items(host: &InMemorySettingsHost) -> Vec<PinnedItemSummary> {
    host.lock().pinned_items.clone()
}

pub(in crate::host) fn unpin_item(host: &InMemorySettingsHost, id: &str) -> HostResult {
    let mut g = host.lock();
    g.pinned_items.retain(|item| item.id != id);
    Ok(())
}

pub(in crate::host) fn reload_launcher(host: &InMemorySettingsHost) -> HostResult {
    let mut g = host.lock();
    g.launcher_reloads = g.launcher_reloads.saturating_add(1);
    Ok(())
}

pub(in crate::host) fn set_bar_visible(host: &InMemorySettingsHost, visible: bool) -> HostResult {
    let mut g = host.lock();
    g.bar_hidden = !visible;
    Ok(())
}

pub(in crate::host) fn clear_command_history(host: &InMemorySettingsHost) -> HostResult {
    let mut g = host.lock();
    g.command_history_clears = g.command_history_clears.saturating_add(1);
    Ok(())
}
