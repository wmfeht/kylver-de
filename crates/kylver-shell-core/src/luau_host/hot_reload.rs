// SPDX-License-Identifier: MIT

//! Watch extension roots and refresh modal registrations after a successful reload.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::thread::JoinHandle;
use std::time::Duration;

use kylver_luau::{ExtensionManager, ExtensionWatcher, LuauError};

use super::runtime::panic_payload_message;
use super::{LOG_TARGET, RealHostBridge};
use crate::surface::{ShellAction, ShellDispatcher};

/// RAII guard owning the background [`ExtensionWatcher`] hot-reload thread.
pub struct ExtensionHotReloadGuard {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for ExtensionHotReloadGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionHotReloadGuard")
            .field("running", &!self.stop.load(Ordering::Relaxed))
            .finish()
    }
}

impl Drop for ExtensionHotReloadGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// Spawns a lightweight background thread watching `roots` with [`ExtensionWatcher`] and applying
/// hot-reloads into `extensions`, requesting a shell redraw whenever an extension reloads.
///
/// # Errors
/// Returns [`LuauError`] if initializing [`ExtensionWatcher`] fails.
pub fn spawn_extension_hot_reload(
    extensions: Arc<Mutex<ExtensionManager>>,
    roots: Vec<PathBuf>,
    dispatcher: ShellDispatcher,
) -> Result<ExtensionHotReloadGuard, LuauError> {
    spawn_extension_hot_reload_with_bridge(extensions, roots, dispatcher, None)
}

/// Spawns the [`ExtensionWatcher`] hot-reload thread and refreshes `bridge`'s cached modal specs
/// whenever an extension reloads or is newly discovered.
///
/// # Errors
/// Returns [`LuauError`] if initializing [`ExtensionWatcher`] fails.
pub fn spawn_extension_hot_reload_with_bridge(
    extensions: Arc<Mutex<ExtensionManager>>,
    roots: Vec<PathBuf>,
    dispatcher: ShellDispatcher,
    bridge: Option<Arc<RealHostBridge>>,
) -> Result<ExtensionHotReloadGuard, LuauError> {
    let watcher = ExtensionWatcher::new(roots)?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop);
    let weak_ext = Arc::downgrade(&extensions);
    let weak_bridge = bridge.as_ref().map(Arc::downgrade);

    let handle = thread::Builder::new()
        .name("kylver-ext-watch".to_owned())
        .spawn(move || {
            while !stop_clone.load(Ordering::Relaxed) {
                let Some(event) = watcher.recv_timeout(Duration::from_millis(200)) else {
                    continue;
                };
                if stop_clone.load(Ordering::Relaxed) {
                    break;
                }
                let Some(ext_arc) = weak_ext.upgrade() else {
                    break;
                };

                let mut pending = vec![event];
                pending.extend(watcher.drain_events());

                let reloaded_any = reload_batch(&ext_arc, pending, weak_bridge.as_ref());

                if reloaded_any {
                    dispatcher.dispatch(ShellAction::RequestRedraw);
                }
            }
        })
        .map_err(|err| LuauError::Watcher(err.to_string()))?;

    Ok(ExtensionHotReloadGuard {
        stop,
        thread: Some(handle),
    })
}

fn reload_batch(
    ext_arc: &Mutex<ExtensionManager>,
    pending: Vec<kylver_luau::ExtensionReloadEvent>,
    weak_bridge: Option<&Weak<RealHostBridge>>,
) -> bool {
    match catch_unwind(AssertUnwindSafe(|| {
        let mut mgr = ext_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut reloaded = false;
        for ev in pending {
            reloaded |= reload_path(&mut mgr, &ev.path);
        }

        if reloaded && let Some(br) = weak_bridge.and_then(Weak::upgrade) {
            br.refresh_modal_cache_from(&mgr);
        }
        reloaded
    })) {
        Ok(reloaded) => reloaded,
        Err(err_payload) => {
            tracing::error!(target: LOG_TARGET,
                panic = %panic_payload_message(err_payload.as_ref()),
                "isolated panic in Luau extension hot-reload worker"
            );
            false
        }
    }
}

fn reload_path(mgr: &mut ExtensionManager, path: &Path) -> bool {
    let Some(ext_id) = mgr.extension_id_for_path(path) else {
        let errs = mgr.discover_and_load();
        for err in errs {
            tracing::warn!(target: LOG_TARGET, error = %err, "extension rediscovery error");
        }

        return true;
    };

    match mgr.reload_extension(&ext_id) {
        Ok(()) => {
            tracing::info!(target: LOG_TARGET, extension = %ext_id, "hot-reloaded Luau extension");

            true
        }
        Err(err) => {
            tracing::warn!(target: LOG_TARGET,
                extension = %ext_id,
                error = %err,
                "hot-reload failed for Luau extension"
            );

            false
        }
    }
}

#[cfg(test)]
mod tests;
