// SPDX-License-Identifier: MIT

//! Ghost-card launch workspace affinity and synced Start Menu app catalog metadata on
//! [`KylverState`].

use std::{collections::HashMap, time::Instant};

use kylver_core::{Action, OutputId, WindowId, WorkspaceKey};
use kylver_protocol::ipc::AppCatalogWireEntry;
use smithay::reexports::wayland_server::backend::ClientId;
use tracing::{info, warn};

use super::{
    CachedGhostAppMeta, GHOST_LAUNCH_AFFINITY_TTL, KylverState,
    MAX_PENDING_GHOST_LAUNCH_AFFINITIES, PendingGhostLaunchAffinity,
};

fn non_empty_or(value: &str, fallback: &str) -> String {
    if value.trim().is_empty() {
        fallback.to_owned()
    } else {
        value.to_owned()
    }
}

pub(crate) struct ShellLaunchResult<'a> {
    pub(crate) request_id: u64,
    pub(crate) ok: bool,
    pub(crate) error_message: &'a str,
}

impl KylverState {
    pub(super) fn record_ghost_launch_affinity(
        &mut self,
        request: (u64, &str),
        target: (u32, OutputId),
        now: Instant,
    ) {
        let (request_id, desktop_id) = request;
        let (target_workspace, target_output) = target;
        self.pending_ghost_launches
            .retain(|entry| entry.expires_at > now);
        while self.pending_ghost_launches.len() >= MAX_PENDING_GHOST_LAUNCH_AFFINITIES {
            self.pending_ghost_launches.remove(0);
        }
        let meta = self.ghost_app_meta(desktop_id);
        let app_id = meta
            .as_ref()
            .map_or_else(|| desktop_id.to_owned(), |m| m.app_id.clone());
        let exec_basename = meta
            .as_ref()
            .map_or_else(String::new, |m| m.exec_basename.clone());
        self.pending_ghost_launches
            .push(PendingGhostLaunchAffinity {
                request_id,
                desktop_id: desktop_id.to_owned(),
                app_id,
                exec_basename,
                target_workspace: target_workspace.max(1),
                target_output,
                expires_at: now + GHOST_LAUNCH_AFFINITY_TTL,
            });
    }

    pub(super) fn discard_ghost_launch_affinity(&mut self, request_id: u64) -> bool {
        let before = self.pending_ghost_launches.len();
        self.pending_ghost_launches
            .retain(|entry| entry.request_id != request_id);
        self.pending_ghost_launches.len() != before
    }

    pub(super) fn record_ghost_shell_request(&mut self, request_id: u64, client_id: ClientId) {
        let pending_launches = &self.core.overview().pending_launches;
        self.pending_ghost_shell_requests.retain(|id, _| {
            pending_launches
                .iter()
                .any(|attempt| attempt.request_id == *id)
        });
        self.pending_ghost_shell_requests
            .insert(request_id, client_id);
    }

    #[cfg(test)]
    pub(crate) fn pending_ghost_shell_request_ids(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self.pending_ghost_shell_requests.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    pub(crate) fn on_shell_launch_desktop_app_result(
        &mut self,
        client_id: &ClientId,
        result: ShellLaunchResult<'_>,
    ) {
        if self.pending_ghost_shell_requests.get(&result.request_id) != Some(client_id) {
            return;
        }
        self.pending_ghost_shell_requests.remove(&result.request_id);
        let error = if result.ok {
            None
        } else {
            let discarded = self.discard_ghost_launch_affinity(result.request_id);
            let msg = result.error_message.trim();
            warn!(
                request_id = result.request_id,
                discarded_affinity = discarded,
                error = msg,
                "shell reported failed overview ghost launch"
            );
            Some(if msg.is_empty() {
                "Launch failed".to_owned()
            } else {
                msg.to_owned()
            })
        };
        self.dispatch(Action::OverviewLaunchFinished {
            request_id: result.request_id,
            ok: result.ok,
            error,
        });
    }

    pub(crate) fn on_shell_launch_client_disconnected(&mut self, client_id: &ClientId) {
        let mut orphaned: Vec<u64> = self
            .pending_ghost_shell_requests
            .iter()
            .filter_map(|(&req_id, owner)| (owner == client_id).then_some(req_id))
            .collect();
        orphaned.sort_unstable();
        for request_id in orphaned {
            self.on_shell_launch_desktop_app_result(
                client_id,
                ShellLaunchResult {
                    request_id,
                    ok: false,
                    error_message: "Shell disconnected before launch completed",
                },
            );
        }
    }

    pub(super) fn take_matching_ghost_launch_affinity(
        &mut self,
        app_id: &str,
        now: Instant,
    ) -> Option<super::PendingGhostLaunchAffinity> {
        if app_id.trim().is_empty() {
            return None;
        }
        self.pending_ghost_launches
            .retain(|entry| entry.expires_at > now);
        let idx = self
            .pending_ghost_launches
            .iter()
            .position(|entry| entry.matches_app_id(app_id))?;
        Some(self.pending_ghost_launches.remove(idx))
    }

    pub(super) fn resolve_ghost_launch_target_key(
        &self,
        affinity: &PendingGhostLaunchAffinity,
    ) -> WorkspaceKey {
        let target_output = self
            .core
            .output(affinity.target_output)
            .filter(|o| o.is_independent())
            .map_or_else(|| self.core.focused_output(), |o| o.id);
        WorkspaceKey::new(target_output, affinity.target_workspace.max(1))
    }

    pub(super) fn try_apply_ghost_launch_affinity(
        &mut self,
        id: WindowId,
        app_id: &str,
        now: Instant,
    ) {
        if self.modal_parent_window(id).is_some() {
            return;
        }
        let Some(current_key) = self
            .core
            .window(id)
            .filter(|w| !w.stashed)
            .map(|w| w.workspace_key())
        else {
            return;
        };
        let Some(affinity) = self.take_matching_ghost_launch_affinity(app_id, now) else {
            return;
        };
        let target_key = self.resolve_ghost_launch_target_key(&affinity);
        if current_key != target_key {
            info!(
                ?id,
                app_id,
                desktop_id = %affinity.desktop_id,
                from_output = ?current_key.output,
                from_workspace = current_key.index,
                target_output = ?target_key.output,
                target_workspace = target_key.index,
                "routing newly mapped ghost-launched window to launch affinity workspace"
            );
            self.route_window_to_workspace_key(id, target_key);
            self.sync_window_output_membership(id);
        }
    }

    /// Ingests a synced Start Menu application catalog from `kylver-shell` (`sync_app_catalog_fd`
    /// v6), caches display metadata & fallback `exec_argv` keyed by `desktop_id`, and dispatches
    /// [`Action::SyncAppCatalog`] so `Mod+O` ghost cards evaluate synchronously at 0 ms latency.
    pub fn on_shell_app_catalog_sync(&mut self, wire_entries: Vec<AppCatalogWireEntry>) {
        let mut next_cache = HashMap::with_capacity(wire_entries.len());
        let mut core_entries = Vec::with_capacity(wire_entries.len());

        for entry in wire_entries {
            let desktop_id = entry.desktop_id.trim();
            if desktop_id.is_empty() {
                continue;
            }
            let desktop_id = desktop_id.to_owned();
            let app_id = non_empty_or(&entry.app_id, &desktop_id);
            let name = non_empty_or(&entry.name, &desktop_id);
            let icon_path = entry
                .icon_path
                .map(|p| p.trim().to_owned())
                .filter(|p| !p.is_empty());

            next_cache.insert(
                desktop_id.clone(),
                CachedGhostAppMeta {
                    desktop_id: desktop_id.clone(),
                    name: name.clone(),
                    app_id: app_id.clone(),
                    exec_basename: entry.exec_basename.clone(),
                    icon_name: entry.icon_name.clone(),
                    icon_path: icon_path.clone(),
                    exec_argv: entry.exec_argv,
                    terminal: entry.terminal,
                },
            );

            core_entries.push(kylver_core::AppCatalogEntry {
                desktop_id,
                name,
                generic_name: entry.generic_name,
                app_id,
                keywords: entry.keywords,
                exec_basename: entry.exec_basename,
                icon_name: entry.icon_name,
                icon_path,
                pinned: entry.pinned,
                recent_rank: entry.recent_rank,
            });
        }

        self.app_catalog_cache = next_cache;
        self.metadata_revision = self.metadata_revision.wrapping_add(1);
        self.dispatch(Action::SyncAppCatalog(core_entries));
    }

    /// Looks up cached ghost launcher metadata for `desktop_id` (falling back to any entry synced
    /// directly via [`Action::SyncAppCatalog`]).
    #[must_use]
    pub fn ghost_app_meta(&self, desktop_id: &str) -> Option<CachedGhostAppMeta> {
        if let Some(meta) = self.app_catalog_cache.get(desktop_id) {
            return Some(meta.clone());
        }
        self.core
            .app_catalog()
            .iter()
            .find(|e| e.desktop_id == desktop_id)
            .map(|e| CachedGhostAppMeta {
                desktop_id: e.desktop_id.clone(),
                name: non_empty_or(&e.name, &e.desktop_id),
                app_id: non_empty_or(&e.app_id, &e.desktop_id),
                exec_basename: e.exec_basename.clone(),
                icon_name: e.icon_name.clone(),
                icon_path: e.icon_path.clone(),
                exec_argv: Vec::new(),
                terminal: false,
            })
    }
}
