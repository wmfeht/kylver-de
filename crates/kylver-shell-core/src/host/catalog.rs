// SPDX-License-Identifier: MIT

//! Build the launcher catalog and transfer changes to the compositor by file descriptor.

use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use std::path::Path;

use kylver_protocol::ipc::AppCatalogWireEntry;
use kylver_services::ShellSnapshot;
use kylver_services::launcher::actions::parse_exec_argv;
use kylver_services::launcher::{LauncherActionKind, MenuKind};
use rustix::fs::{MemfdFlags, memfd_create};

use super::HostRuntime;
use super::transport::HostTransport;

/// Extracts the executable basename from a parsed `.desktop` `Exec=` argv, skipping leading
/// `env` / `KEY=VALUE` wrapper tokens.
fn extract_exec_basename(exec_argv: &[String]) -> String {
    for tok in exec_argv {
        let trimmed = tok.trim();
        if trimmed.is_empty() {
            continue;
        }
        let base = Path::new(trimmed)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(trimmed);
        if base == "env" || trimmed.contains('=') {
            continue;
        }
        return base.to_owned();
    }
    exec_argv
        .first()
        .and_then(|tok| Path::new(tok).file_name().and_then(|s| s.to_str()))
        .unwrap_or_default()
        .to_owned()
}

/// Builds a deterministic sorted list of [`AppCatalogWireEntry`] items from the live
/// [`ShellSnapshot::launcher`] state (all installed desktop applications in `apps` and `menu_tree`,
/// incorporating Start Menu pins, recent command-history rank, resolved icon paths, and fallback
/// `exec_argv`) for `kylver_shell_manager_v1.sync_app_catalog_fd` (protocol v6).
#[must_use]
pub fn build_app_catalog(snapshot: &ShellSnapshot) -> Vec<AppCatalogWireEntry> {
    let launcher = &snapshot.launcher;
    let recent_ranks = recent_ranks(snapshot);
    let mut entries = Vec::with_capacity(launcher.apps.len());
    let mut seen_ids: BTreeSet<String> = BTreeSet::new();

    append_desktop_apps(snapshot, &recent_ranks, &mut entries, &mut seen_ids);
    append_menu_apps(snapshot, &recent_ranks, &mut entries, &mut seen_ids);
    entries.sort_by(|a, b| a.desktop_id.cmp(&b.desktop_id));
    entries
}

fn recent_ranks(snapshot: &ShellSnapshot) -> HashMap<String, u32> {
    let launcher = &snapshot.launcher;
    let history_entries = &launcher.command_history.entries;
    let history_len = history_entries.len();
    let mut recent_ranks: HashMap<String, u32> = HashMap::new();
    for (idx, hist) in history_entries.iter().enumerate() {
        let rank = u32::try_from(history_len.saturating_sub(idx)).unwrap_or(u32::MAX);
        let argv = parse_exec_argv(&hist.command);
        let base = extract_exec_basename(&argv).to_ascii_lowercase();
        if !base.is_empty() {
            recent_ranks
                .entry(base)
                .and_modify(|existing| *existing = (*existing).max(rank))
                .or_insert(rank);
        }
    }
    recent_ranks
}

fn append_desktop_apps(
    snapshot: &ShellSnapshot,
    recent_ranks: &HashMap<String, u32>,
    entries: &mut Vec<AppCatalogWireEntry>,
    seen_ids: &mut BTreeSet<String>,
) {
    let launcher = &snapshot.launcher;
    for app in &launcher.apps {
        let desktop_id = app.desktop_id.trim();
        if desktop_id.is_empty() || !seen_ids.insert(desktop_id.to_owned()) {
            continue;
        }
        let exec_argv = parse_exec_argv(&app.exec);
        let exec_basename = extract_exec_basename(&exec_argv);
        let app_id = app
            .startup_wm_class
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(desktop_id)
            .to_owned();
        let pinned = launcher.pins.is_pinned(&app.id) || launcher.pins.is_pinned(desktop_id);
        let recent_rank = recent_ranks
            .get(&exec_basename.to_ascii_lowercase())
            .copied()
            .max(recent_ranks.get(&desktop_id.to_ascii_lowercase()).copied())
            .unwrap_or(0);

        entries.push(AppCatalogWireEntry {
            desktop_id: desktop_id.to_owned(),
            name: app.name.clone(),
            generic_name: app.generic_name.clone(),
            app_id,
            keywords: app.keywords.clone(),
            exec_basename,
            icon_name: app.icon_name.clone(),
            icon_path: app
                .icon_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            pinned,
            recent_rank,
            exec_argv,
            terminal: app.terminal,
        });
    }
}

pub(super) fn menu_desktop_id<'a>(app_id: &'a str, id: &'a str) -> &'a str {
    if app_id.trim().is_empty() {
        id.strip_prefix("apps.").unwrap_or(id).trim()
    } else {
        app_id.trim()
    }
}

fn append_menu_apps(
    snapshot: &ShellSnapshot,
    recent_ranks: &HashMap<String, u32>,
    entries: &mut Vec<AppCatalogWireEntry>,
    seen_ids: &mut BTreeSet<String>,
) {
    let launcher = &snapshot.launcher;
    // Include any additional `MenuKind::App` entries present in `menu_tree` that were not already
    // collected from `launcher.apps`.
    for item_id in &launcher.menu_tree.order {
        let Some(item) = launcher.menu_tree.items.get(item_id) else {
            continue;
        };
        if item.kind != MenuKind::App {
            continue;
        }
        let desktop_id = menu_desktop_id(&item.app_id, &item.id);
        if desktop_id.is_empty() || !seen_ids.insert(desktop_id.to_owned()) {
            continue;
        }
        let (exec_argv, terminal) = match &item.action_kind {
            LauncherActionKind::LaunchApp { exec, terminal, .. } => {
                (parse_exec_argv(exec), *terminal)
            }
            _ => (Vec::new(), false),
        };
        let exec_basename = extract_exec_basename(&exec_argv);
        let pinned = launcher.pins.is_pinned(&item.id) || launcher.pins.is_pinned(desktop_id);
        let recent_rank = recent_ranks
            .get(&exec_basename.to_ascii_lowercase())
            .copied()
            .max(recent_ranks.get(&desktop_id.to_ascii_lowercase()).copied())
            .unwrap_or(0);

        entries.push(AppCatalogWireEntry {
            desktop_id: desktop_id.to_owned(),
            name: item.label.clone(),
            generic_name: item.description.clone(),
            app_id: desktop_id.to_owned(),
            keywords: item.aliases.clone(),
            exec_basename,
            icon_name: item.app_icon.clone(),
            icon_path: item
                .icon_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            pinned,
            recent_rank,
            exec_argv,
            terminal,
        });
    }
}

fn write_app_catalog_memfd(bytes: &[u8]) -> std::io::Result<(File, u32)> {
    let byte_size = u32::try_from(bytes.len()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "app catalog JSON exceeds u32 byte length",
        )
    })?;
    let owned_fd =
        memfd_create(c"kylver-app-catalog", MemfdFlags::CLOEXEC).map_err(std::io::Error::from)?;
    let mut file = File::from(owned_fd);
    file.write_all(bytes)?;
    file.seek(SeekFrom::Start(0))?;
    Ok((file, byte_size))
}

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn sync_app_catalog_if_changed(&mut self, force: bool) {
        let next = build_app_catalog(&self.latest_snapshot);
        if !force && self.last_app_catalog.as_ref() == Some(&next) {
            return;
        }
        let bytes = match serde_json::to_vec(&next) {
            Ok(b) => b,
            Err(err) => {
                tracing::warn!(target: super::LOG_TARGET, error = %err, "failed to serialize app catalog for compositor sync");
                return;
            }
        };
        let (file, byte_size) = match write_app_catalog_memfd(&bytes) {
            Ok(pair) => pair,
            Err(err) => {
                tracing::warn!(target: super::LOG_TARGET, error = %err, "failed to create memfd for sync_app_catalog_fd");
                return;
            }
        };
        if self.wayland.sync_app_catalog_fd(file.as_fd(), byte_size) {
            self.last_app_catalog = Some(next);
        }
    }
}
