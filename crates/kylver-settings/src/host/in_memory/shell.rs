// SPDX-License-Identifier: MIT

use crate::host::{ConfigFileKind, HostResult, InMemorySettingsHost, PinnedItemSummary};
use kylver_services::ShellConfig;
use kylver_tokens::ThemeTone;

pub(in crate::host) fn shell_config(host: &InMemorySettingsHost) -> ShellConfig {
    host.lock().shell_config.clone()
}

fn update_shell_config(
    host: &InMemorySettingsHost,
    mutate: impl FnOnce(&mut ShellConfig),
) -> HostResult {
    let mut g = host.lock();
    g.guard_config_write(ConfigFileKind::Shell)?;
    mutate(&mut g.shell_config);
    g.refresh_sync_tone_from_appearance();
    Ok(())
}

pub(in crate::host) fn save_shell_config(
    host: &InMemorySettingsHost,
    cfg: &ShellConfig,
) -> HostResult {
    update_shell_config(host, |slot| *slot = cfg.clone().normalized())
}

pub(in crate::host) fn save_theme_variant(
    host: &InMemorySettingsHost,
    slug: &str,
    tone: ThemeTone,
) -> HostResult {
    update_shell_config(host, |slot| {
        slot.theme_variants.insert(slug.to_owned(), tone);
    })
}

pub(in crate::host) fn pinned_items(host: &InMemorySettingsHost) -> Vec<PinnedItemSummary> {
    host.lock().pinned_items.clone()
}

pub(in crate::host) fn launcher_provider_diagnostics(
    host: &InMemorySettingsHost,
) -> kylver_services::LauncherProviderDiagnostics {
    host.lock().launcher_provider_diagnostics.clone()
}

pub(in crate::host) fn unpin_item(host: &InMemorySettingsHost, id: &str) -> HostResult {
    mutate_pins(host, |items| items.retain(|item| item.id != id))
}

pub(in crate::host) fn move_pin(host: &InMemorySettingsHost, id: &str, delta: isize) -> HostResult {
    mutate_pins(host, |items| move_summary_item(items, id, delta))
}

pub(in crate::host) fn reorder_pin(
    host: &InMemorySettingsHost,
    id: &str,
    target_id: &str,
    after: bool,
) -> HostResult {
    mutate_pins(host, |items| {
        reorder_summary_item(items, id, target_id, after)
    })
}

fn mutate_pins(
    host: &InMemorySettingsHost,
    mutate: impl FnOnce(&mut Vec<PinnedItemSummary>),
) -> HostResult {
    let mut g = host.lock();
    if let Some(err) = g.fail_pin_write.clone() {
        return Err(err);
    }
    mutate(&mut g.pinned_items);
    Ok(())
}

fn summary_groups(items: &[PinnedItemSummary]) -> Vec<std::ops::Range<usize>> {
    let mut groups: Vec<std::ops::Range<usize>> = Vec::new();
    let mut i = 0;
    while i < items.len() {
        let folder = items[i].folder_id.as_deref();
        let start = i;
        i += 1;
        if let Some(fid) = folder {
            while i < items.len() && items[i].folder_id.as_deref() == Some(fid) {
                i += 1;
            }
        }
        groups.push(start..i);
    }
    groups
}

fn rotate_move<T>(items: &mut [T], src: usize, dest: usize) {
    if dest < src {
        items[dest..=src].rotate_right(1);
    } else if dest > src {
        items[src..=dest].rotate_left(1);
    }
}

fn apply_group_order(
    items: &mut [PinnedItemSummary],
    mut groups: Vec<std::ops::Range<usize>>,
    src_g: usize,
    dest_g: usize,
) {
    if dest_g == src_g || dest_g >= groups.len() {
        return;
    }
    let moving = groups.remove(src_g);
    groups.insert(dest_g, moving);
    let snapshot = items.to_vec();
    let mut write = 0;
    for range in groups {
        let len = range.len();
        items[write..write + len].clone_from_slice(&snapshot[range]);
        write += len;
    }
}

fn target_insert(src: usize, dst: usize, after: bool) -> usize {
    let raw = dst + usize::from(after);
    if src < raw { raw - 1 } else { raw }
}

fn move_summary_item(items: &mut [PinnedItemSummary], id: &str, delta: isize) {
    let Some(idx) = items.iter().position(|item| item.id == id) else {
        return;
    };
    if delta == 0 {
        return;
    }
    let groups = summary_groups(items);
    let Some(g_idx) = groups.iter().position(|r| r.contains(&idx)) else {
        return;
    };
    if items[idx].folder_id.is_some() {
        let range = &groups[g_idx];
        let max_idx = range.len().saturating_sub(1) as isize;
        let dest = (idx - range.start) as isize;
        let clamped = dest.saturating_add(delta).clamp(0, max_idx) as usize;
        rotate_move(items, idx, range.start + clamped);
        return;
    }
    let max_g = groups.len().saturating_sub(1) as isize;
    let dest_g = (g_idx as isize).saturating_add(delta).clamp(0, max_g) as usize;
    apply_group_order(items, groups, g_idx, dest_g);
}

fn reorder_summary_item(items: &mut [PinnedItemSummary], id: &str, target_id: &str, after: bool) {
    if id == target_id {
        return;
    }
    let (Some(src), Some(dst)) = (
        items.iter().position(|item| item.id == id),
        items.iter().position(|item| item.id == target_id),
    ) else {
        return;
    };
    if let Some(fid) = items[src].folder_id.as_deref() {
        if items[dst].folder_id.as_deref() == Some(fid) {
            rotate_move(items, src, target_insert(src, dst, after));
        }
        return;
    }
    let groups = summary_groups(items);
    let (Some(src_g), Some(dst_g)) = (
        groups.iter().position(|r| r.contains(&src)),
        groups.iter().position(|r| r.contains(&dst)),
    ) else {
        return;
    };
    apply_group_order(items, groups, src_g, target_insert(src_g, dst_g, after));
}

pub(in crate::host) fn reload_launcher(
    host: &InMemorySettingsHost,
) -> HostResult<crate::host::LauncherReloadStatus> {
    let mut g = host.lock();
    g.launcher_mock.reloads = g.launcher_mock.reloads.saturating_add(1);
    g.launcher_mock.reload_result.clone()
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
