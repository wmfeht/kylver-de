// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use kylver_luau::{ExtensionWatcher, ManifestSource};
use kylver_services::build_provider_registry_from_dirs;
use kylver_shell_core::{ShellAction, ShellDispatcher};
use kylver_shell_ui::start_menu::SharedPendingRegistry;
use tracing::warn;

pub(crate) struct SearchProvidersWatchGuard {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for SearchProvidersWatchGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

pub(crate) fn spawn_search_providers_watcher(
    dirs: Vec<(PathBuf, ManifestSource)>,
    pending_registry: SharedPendingRegistry,
    dispatcher: ShellDispatcher,
) -> Option<SearchProvidersWatchGuard> {
    let roots: Vec<PathBuf> = dirs
        .iter()
        .map(|(dir, _)| dir.clone())
        .filter(|dir| dir.is_dir())
        .collect();
    if roots.is_empty() {
        return None;
    }
    let watcher = match ExtensionWatcher::new(roots) {
        Ok(watcher) => watcher,
        Err(err) => {
            warn!(error = %err, "failed to start search provider hot-reload watcher");
            return None;
        }
    };
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let thread = thread::Builder::new()
        .name("kylver-search-watch".to_owned())
        .spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                let Some(_event) = watcher.recv_timeout(Duration::from_millis(200)) else {
                    continue;
                };
                if stop_bg.load(Ordering::Relaxed) {
                    break;
                }
                let _ = watcher.drain_events();
                let registry = build_provider_registry_from_dirs(&dirs, BTreeSet::new());
                let diagnostics = registry.diagnostics().clone();
                store_registry(&pending_registry, registry);
                dispatcher.dispatch(ShellAction::ReportLauncherDiagnostics(diagnostics));
                dispatcher.dispatch(ShellAction::RequestRedraw);
            }
        })
        .ok()?;
    Some(SearchProvidersWatchGuard {
        stop,
        thread: Some(thread),
    })
}

fn store_registry(slot: &SharedPendingRegistry, registry: kylver_services::ProviderRegistry) {
    let mut guard = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = Some(registry);
}

pub(crate) fn filter_search_provider_dirs(include_user: bool) -> Vec<(PathBuf, ManifestSource)> {
    let mut dirs = kylver_services::discover_search_provider_dirs();
    if !include_user {
        dirs.retain(|(_, source)| *source != ManifestSource::User);
    }
    dirs
}

pub(crate) fn new_pending_registry_slot() -> SharedPendingRegistry {
    Arc::new(Mutex::new(None))
}
