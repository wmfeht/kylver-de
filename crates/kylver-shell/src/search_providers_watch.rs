// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use kylver_luau::{ExtensionWatcher, ManifestSource};
use kylver_services::{
    SearchProviderPolicy, ServiceHub, ServiceSlice, build_provider_registry_from_dirs_with_policy,
    search_provider_policy,
};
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

struct WatcherLoopState {
    include_user: bool,
    dirs: Vec<(PathBuf, ManifestSource)>,
    hub: ServiceHub,
    pending_registry: SharedPendingRegistry,
    dispatcher: ShellDispatcher,
    watcher: ExtensionWatcher,
    stop: Arc<AtomicBool>,
    config_dirty: Arc<AtomicBool>,
    rewatch_requested: Arc<AtomicBool>,
    last_policy: SearchProviderPolicy,
}

impl WatcherLoopState {
    fn run(mut self) {
        while !self.stop.load(Ordering::Relaxed) {
            let fs_changed = self
                .watcher
                .recv_timeout(Duration::from_millis(200))
                .is_some();
            if self.stop.load(Ordering::Relaxed) {
                break;
            }
            if fs_changed {
                let _ = self.watcher.drain_events();
            }
            let rewatch_fs = self.watcher.take_needs_rewatch();
            let rewatch_cmd = self.rewatch_requested.swap(false, Ordering::AcqRel);
            if rewatch_fs || rewatch_cmd {
                self.dirs = filter_search_provider_dirs(self.include_user);
                if let Err(err) = self
                    .watcher
                    .refresh_roots(self.dirs.iter().map(|(dir, _)| dir.clone()))
                {
                    warn!(error = %err, "failed to refresh search provider watches");
                }
            }
            let policy_changed = self.refresh_policy();
            if fs_changed || rewatch_fs || policy_changed {
                rebuild_and_publish_providers(
                    &self.dirs,
                    &self.last_policy,
                    &self.pending_registry,
                    &self.dispatcher,
                );
            }
        }
    }

    fn refresh_policy(&mut self) -> bool {
        if !self.config_dirty.swap(false, Ordering::AcqRel) {
            return false;
        }
        let next = search_provider_policy(&self.hub.snapshot().config);
        if next == self.last_policy {
            return false;
        }
        self.last_policy = next;
        true
    }
}

pub(crate) fn spawn_search_providers_watcher(
    include_user: bool,
    dirs: Vec<(PathBuf, ManifestSource)>,
    hub: ServiceHub,
    pending_registry: SharedPendingRegistry,
    dispatcher: ShellDispatcher,
    rewatch_requested: Arc<AtomicBool>,
) -> Option<SearchProvidersWatchGuard> {
    let roots: Vec<PathBuf> = dirs.iter().map(|(dir, _)| dir.clone()).collect();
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
    let config_dirty = subscribe_config_dirty(&hub, &stop);
    let last_policy = search_provider_policy(&hub.snapshot().config);
    let loop_state = WatcherLoopState {
        include_user,
        dirs,
        hub,
        pending_registry,
        dispatcher,
        watcher,
        stop: Arc::clone(&stop),
        config_dirty,
        rewatch_requested,
        last_policy,
    };
    let thread = thread::Builder::new()
        .name("kylver-search-watch".to_owned())
        .spawn(move || loop_state.run())
        .ok()?;
    Some(SearchProvidersWatchGuard {
        stop,
        thread: Some(thread),
    })
}

fn subscribe_config_dirty(hub: &ServiceHub, stop: &Arc<AtomicBool>) -> Arc<AtomicBool> {
    let stop_sub = Arc::clone(stop);
    let config_dirty = Arc::new(AtomicBool::new(false));
    let config_dirty_sub = Arc::clone(&config_dirty);
    hub.subscribe_slices_arc(&[ServiceSlice::Config], move |_| {
        if !stop_sub.load(Ordering::Relaxed) {
            config_dirty_sub.store(true, Ordering::Release);
        }
    });
    config_dirty
}

pub(crate) fn reload_search_providers_now(
    include_user: bool,
    hub: &ServiceHub,
    pending_registry: &SharedPendingRegistry,
    dispatcher: &ShellDispatcher,
    rewatch_requested: &AtomicBool,
) {
    let dirs = filter_search_provider_dirs(include_user);
    let policy = search_provider_policy(&hub.snapshot().config);
    rebuild_and_publish_providers(&dirs, &policy, pending_registry, dispatcher);
    rewatch_requested.store(true, Ordering::Release);
}

pub(crate) fn rebuild_and_publish_providers(
    dirs: &[(PathBuf, ManifestSource)],
    policy: &SearchProviderPolicy,
    pending_registry: &SharedPendingRegistry,
    dispatcher: &ShellDispatcher,
) {
    let registry = build_provider_registry_from_dirs_with_policy(dirs, policy);
    let diagnostics = registry.diagnostics().clone();
    store_registry(pending_registry, registry);
    dispatcher.dispatch(ShellAction::ReportLauncherDiagnostics(diagnostics));
    dispatcher.dispatch(ShellAction::RequestRedraw);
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
