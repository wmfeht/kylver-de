// SPDX-License-Identifier: MIT

//! Forward ordered service changes off the synchronous subscriber thread.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::thread::JoinHandle;

use kylver_luau::{ExtensionHandle, ExtensionManager, ServiceDomain};
use kylver_protocol::ipc::KeyboardLayoutSnapshot;
use kylver_services::{ServiceHub, ServiceSlice, ShellConfig, ShellSnapshot, SliceRevisions};
use serde_json::json;

use super::extension_config::sync_enabled_and_collect_changes;
use super::runtime::panic_payload_message;
use super::{EXTENSION_EVENT_SLICES, LOG_TARGET, serialize_json, snapshot_domain_to_json};
use crate::surface::{ShellAction, ShellDispatcher};

/// RAII guard stopping the asynchronous [`ServiceHub`] -> [`ExtensionManager`] event forwarding
/// worker cleanly when dropped.
pub struct ExtensionEventGuard {
    active: Arc<AtomicBool>,
    tx: Option<mpsc::Sender<Option<ShellSnapshot>>>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for ExtensionEventGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionEventGuard")
            .field("active", &self.active.load(Ordering::Relaxed))
            .finish()
    }
}

impl Drop for ExtensionEventGuard {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Relaxed);
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(None);
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

struct EventState {
    slices: SliceRevisions,
    wallpaper: Option<String>,
    keyboard: KeyboardLayoutSnapshot,
    config: ShellConfig,
}

impl EventState {
    fn new(snap: ShellSnapshot) -> Self {
        Self {
            slices: snap.slices,
            wallpaper: snap.theme.tokens.wallpaper,
            keyboard: snap.compositor.raw().input.keyboard.clone(),
            config: snap.config,
        }
    }

    fn forward(
        &mut self,
        ext_arc: &Mutex<ExtensionManager>,
        snap: &ShellSnapshot,
        dispatcher: &ShellDispatcher,
    ) {
        let changed = snap.slices.changed_slices(&self.slices);
        self.slices = snap.slices;
        if changed.is_empty() {
            return;
        }
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let mut config_updates = Vec::new();
            let handles: Vec<ExtensionHandle> = {
                let mut mgr = ext_arc
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if changed.contains(&ServiceSlice::Config) {
                    let (toggled, updates) = self.sync_config_locked(&mut mgr, &snap.config);
                    if toggled {
                        dispatcher.dispatch(ShellAction::RequestRedraw);
                    }
                    config_updates = updates;
                }
                if changed.contains(&ServiceSlice::Theme) {
                    mgr.invalidate_all_bar_caches();
                    dispatcher.dispatch(ShellAction::RequestRedraw);
                }
                mgr.extension_handles()
            };
            // Deliver config updates and slice events strictly outside the global manager lock.
            dispatch_config_updates(config_updates, dispatcher);
            let mut events = Vec::new();
            for slice in changed {
                self.collect_slice_events(snap, slice, &mut events);
            }
            fan_out_events(&handles, &events, dispatcher);
        }));
        if let Err(err_payload) = outcome {
            tracing::error!(target: LOG_TARGET,
                panic = %panic_payload_message(err_payload.as_ref()),
                "isolated panic in Luau extension service event worker"
            );
        }
    }

    fn sync_config_locked(
        &mut self,
        mgr: &mut ExtensionManager,
        next: &ShellConfig,
    ) -> (bool, Vec<(ExtensionHandle, serde_json::Value)>) {
        if next.extensions == self.config.extensions
            && next.workspace_count == self.config.workspace_count
        {
            return (false, Vec::new());
        }
        let res = sync_enabled_and_collect_changes(mgr, &self.config, next);
        self.config = next.clone();
        res
    }

    fn collect_slice_events(
        &mut self,
        snap: &ShellSnapshot,
        slice: ServiceSlice,
        out: &mut Vec<(&'static str, serde_json::Value)>,
    ) {
        let domain = slice_to_domain(slice);
        let topic = service_event_topic(slice);
        let payload_res = if slice == ServiceSlice::Monitor {
            serialize_json(&snap.monitor)
        } else {
            snapshot_domain_to_json(snap, domain)
        };
        if let Ok(payload) = payload_res {
            out.push((topic, payload));
        }
        match slice {
            ServiceSlice::Compositor => {
                self.collect_keyboard(&snap.compositor.raw().input.keyboard, out);
            }
            ServiceSlice::Theme => {
                self.collect_wallpaper(snap, out);
            }
            _ => {}
        }
    }

    fn collect_keyboard(
        &mut self,
        next: &KeyboardLayoutSnapshot,
        out: &mut Vec<(&'static str, serde_json::Value)>,
    ) {
        if !keyboard_layout_changed(&self.keyboard, next) {
            return;
        }
        self.keyboard = next.clone();
        if let Ok(payload) = serialize_json(next) {
            out.push(("compositor.keyboard_layout_changed", payload));
        }
    }

    fn collect_wallpaper(
        &mut self,
        snap: &ShellSnapshot,
        out: &mut Vec<(&'static str, serde_json::Value)>,
    ) {
        if snap.theme.tokens.wallpaper != self.wallpaper {
            self.wallpaper.clone_from(&snap.theme.tokens.wallpaper);
            let bg_payload = json!({
                "wallpaper": snap.theme.tokens.wallpaper,
                "fit": snap.theme.tokens.wallpaper_fit.as_str(),
                "theme": snap.theme.active_preset,
            });
            out.push(("background.changed", bg_payload));
        }
    }
}

fn fan_out_events(
    handles: &[ExtensionHandle],
    events: &[(&'static str, serde_json::Value)],
    dispatcher: &ShellDispatcher,
) {
    if events.is_empty() {
        return;
    }
    for handle in handles {
        let batch: Vec<(String, serde_json::Value)> = events
            .iter()
            .filter(|(topic, _)| handle.subscribes_to(topic))
            .map(|(topic, payload)| ((*topic).to_owned(), payload.clone()))
            .collect();
        if batch.is_empty() {
            continue;
        }
        let disp = dispatcher.clone();
        let _ = handle.spawn_events_if_idle(batch, move |changed| {
            if changed {
                disp.dispatch(ShellAction::RequestRedraw);
            }
        });
    }
}

fn dispatch_config_updates(
    updates: Vec<(ExtensionHandle, serde_json::Value)>,
    dispatcher: &ShellDispatcher,
) {
    for (handle, value) in updates {
        let disp = dispatcher.clone();
        let worker_handle = handle.clone();
        let Some(guard) = handle.try_acquire_in_flight() else {
            tracing::debug!(
                target: LOG_TARGET,
                ext_id = %handle.id(),
                "deferring config update while widget update is in flight"
            );
            continue;
        };
        let thread_name = format!("kylver-cfg-{}", handle.id());
        let _ = thread::Builder::new().name(thread_name).spawn(move || {
            let _in_flight = guard;
            if let Err(err) = worker_handle.on_config_changed(value) {
                tracing::warn!(target: LOG_TARGET,
                    ext_id = %worker_handle.id(),
                    error = %err,
                    "failed to notify extension of shell.toml setting update"
                );
            } else {
                disp.dispatch(ShellAction::RequestRedraw);
            }
        });
    }
}

pub(crate) fn fan_out_event(
    handles: &[ExtensionHandle],
    topic: &str,
    payload: &serde_json::Value,
    dispatcher: &ShellDispatcher,
) {
    for handle in handles {
        if !handle.subscribes_to(topic) {
            continue;
        }
        let disp = dispatcher.clone();
        let _ = handle.spawn_event_if_idle(topic.to_owned(), payload.clone(), move |changed| {
            if changed {
                disp.dispatch(ShellAction::RequestRedraw);
            }
        });
    }
}

fn keyboard_layout_changed(prev: &KeyboardLayoutSnapshot, next: &KeyboardLayoutSnapshot) -> bool {
    prev.active_index != next.active_index
        || prev.active_name != next.active_name
        || prev.active_short_code != next.active_short_code
        || prev.layouts != next.layouts
}

/// Subscribes to [`ServiceHub`] reactive slices and forwards change events in deterministic
/// order to `extensions` via isolated per-widget workers, requesting a shell redraw whenever any
/// extension handles an event.
///
/// Also reconciles `shell.toml` `[extensions]` enable/disable flags and per-extension setting
/// overrides whenever [`ServiceSlice::Config`] changes.
#[must_use]
pub fn wire_service_events_to_extensions(
    hub: &ServiceHub,
    extensions: Arc<Mutex<ExtensionManager>>,
    dispatcher: ShellDispatcher,
) -> ExtensionEventGuard {
    let active = Arc::new(AtomicBool::new(true));
    let active_sub = Arc::clone(&active);
    let active_worker = Arc::clone(&active);

    let mut state = EventState::new(hub.snapshot());

    let weak_ext = Arc::downgrade(&extensions);
    let (tx, rx) = mpsc::channel::<Option<ShellSnapshot>>();
    let sub_tx = tx.clone();

    let worker = thread::Builder::new()
        .name("kylver-ext-events".to_owned())
        .spawn(move || {
            while let Ok(Some(snap)) = rx.recv() {
                if !active_worker.load(Ordering::Relaxed) {
                    break;
                }
                let Some(ext_arc) = weak_ext.upgrade() else {
                    break;
                };

                state.forward(&ext_arc, &snap, &dispatcher);
            }
        })
        .ok();

    hub.subscribe_slices(EXTENSION_EVENT_SLICES, move |snap| {
        if !active_sub.load(Ordering::Relaxed) {
            return;
        }
        let _ = sub_tx.send(Some(snap.clone()));
    });

    ExtensionEventGuard {
        active,
        tx: Some(tx),
        thread: worker,
    }
}

/// Converts a [`ServiceSlice`] into its matching [`ServiceDomain`].
#[must_use]
pub const fn slice_to_domain(slice: ServiceSlice) -> ServiceDomain {
    match slice {
        ServiceSlice::Compositor => ServiceDomain::Compositor,
        ServiceSlice::Theme => ServiceDomain::Theme,
        ServiceSlice::Clock => ServiceDomain::Clock,
        ServiceSlice::Config => ServiceDomain::Config,
        ServiceSlice::Launcher => ServiceDomain::Launcher,
        ServiceSlice::Tray => ServiceDomain::Tray,
        ServiceSlice::Media => ServiceDomain::Media,
        ServiceSlice::Network => ServiceDomain::Network,
        ServiceSlice::Power => ServiceDomain::Power,
        ServiceSlice::PipeWire => ServiceDomain::PipeWire,
        ServiceSlice::Idle => ServiceDomain::Idle,
        ServiceSlice::Fcitx5 => ServiceDomain::Fcitx5,
        ServiceSlice::Bluetooth => ServiceDomain::Bluetooth,
        ServiceSlice::Clipboard => ServiceDomain::Clipboard,
        ServiceSlice::Notifications => ServiceDomain::Notifications,
        ServiceSlice::Capture => ServiceDomain::Capture,
        ServiceSlice::Monitors => ServiceDomain::Compositor,
        ServiceSlice::Monitor => ServiceDomain::Compositor,
        ServiceSlice::Polkit => ServiceDomain::Polkit,
        ServiceSlice::PortalPicker => ServiceDomain::Portal,
    }
}

/// Returns the canonical Luau event topic emitted when `slice` changes.
#[must_use]
pub const fn service_event_topic(slice: ServiceSlice) -> &'static str {
    match slice {
        ServiceSlice::Compositor => "compositor.changed",
        ServiceSlice::Theme => "theme.changed",
        ServiceSlice::Clock => "clock.tick",
        ServiceSlice::Config => "config.changed",
        ServiceSlice::Launcher => "launcher.changed",
        ServiceSlice::Tray => "tray.changed",
        ServiceSlice::Media => "media.changed",
        ServiceSlice::Network => "network.changed",
        ServiceSlice::Power => "power.changed",
        ServiceSlice::PipeWire => "pipewire.changed",
        ServiceSlice::Idle => "idle.changed",
        ServiceSlice::Fcitx5 => "fcitx5.changed",
        ServiceSlice::Bluetooth => "bluetooth.changed",
        ServiceSlice::Clipboard => "clipboard.changed",
        ServiceSlice::Notifications => "notifications.changed",
        ServiceSlice::Capture => "capture.changed",
        ServiceSlice::Monitors => "compositor.brightness",
        ServiceSlice::Monitor => "monitor.changed",
        ServiceSlice::Polkit => "polkit.changed",
        ServiceSlice::PortalPicker => "portal.changed",
    }
}

/// Checks whether any [`ServiceSlice`] revision changed between `prev` and `next`.
#[must_use]
pub fn slices_changed(prev: &SliceRevisions, next: &SliceRevisions) -> bool {
    !next.changed_slices(prev).is_empty()
}
