// SPDX-License-Identifier: MIT

//! Forward ordered service changes off the synchronous subscriber thread.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::thread::JoinHandle;

use kylver_luau::{ExtensionManager, ServiceDomain};
use kylver_protocol::ipc::KeyboardLayoutSnapshot;
use kylver_services::{ServiceHub, ServiceSlice, ShellConfig, ShellSnapshot, SliceRevisions};
use serde_json::json;

use super::extension_config::sync_extensions_config_diff;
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

    fn forward(&mut self, ext_arc: &Mutex<ExtensionManager>, snap: &ShellSnapshot) -> bool {
        let changed = snap.slices.changed_slices(&self.slices);
        self.slices = snap.slices;
        if changed.is_empty() {
            return false;
        }
        match catch_unwind(AssertUnwindSafe(|| {
            let mut delivered = false;
            let mut mgr = ext_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for slice in changed {
                delivered |= self.deliver_slice(&mut mgr, snap, slice);
            }
            delivered
        })) {
            Ok(delivered) => delivered,
            Err(err_payload) => {
                tracing::error!(target: LOG_TARGET,
                    panic = %panic_payload_message(err_payload.as_ref()),
                    "isolated panic in Luau extension service event worker"
                );
                false
            }
        }
    }

    fn deliver_slice(
        &mut self,
        mgr: &mut ExtensionManager,
        snap: &ShellSnapshot,
        slice: ServiceSlice,
    ) -> bool {
        // Configuration must be applied before config.changed. Never short-circuit delivery.
        let mut delivered = slice == ServiceSlice::Config && self.sync_config(mgr, &snap.config);
        delivered |= deliver_snapshot(mgr, snap, slice);
        match slice {
            ServiceSlice::Compositor => {
                delivered |= self.deliver_keyboard(mgr, &snap.compositor.raw().input.keyboard)
            }
            ServiceSlice::Theme => {
                self.refresh_theme(mgr, snap);
                delivered = true;
            }
            _ => {}
        }
        delivered
    }

    fn sync_config(&mut self, mgr: &mut ExtensionManager, next: &ShellConfig) -> bool {
        if next.extensions == self.config.extensions
            && next.workspace_count == self.config.workspace_count
        {
            return false;
        }
        let changed = sync_extensions_config_diff(mgr, &self.config, next);
        self.config = next.clone();
        changed
    }

    fn deliver_keyboard(
        &mut self,
        mgr: &mut ExtensionManager,
        next: &KeyboardLayoutSnapshot,
    ) -> bool {
        if !keyboard_layout_changed(&self.keyboard, next) {
            return false;
        }
        self.keyboard = next.clone();
        serialize_json(next).is_ok_and(|payload| {
            !mgr.deliver_event("compositor.keyboard_layout_changed", payload)
                .is_empty()
        })
    }

    fn refresh_theme(&mut self, mgr: &mut ExtensionManager, snap: &ShellSnapshot) {
        mgr.invalidate_all_bar_caches();

        if snap.theme.tokens.wallpaper != self.wallpaper {
            self.wallpaper.clone_from(&snap.theme.tokens.wallpaper);
            let bg_payload = json!({
                "wallpaper": snap.theme.tokens.wallpaper,
                "fit": snap.theme.tokens.wallpaper_fit.as_str(),
                "theme": snap.theme.active_preset,
            });
            let _ = mgr.deliver_event("background.changed", bg_payload);
        }
    }
}

fn deliver_snapshot(mgr: &mut ExtensionManager, snap: &ShellSnapshot, slice: ServiceSlice) -> bool {
    let domain = slice_to_domain(slice);
    let topic = service_event_topic(slice);
    let payload_res = if slice == ServiceSlice::Monitor {
        serialize_json(&snap.monitor)
    } else {
        snapshot_domain_to_json(snap, domain)
    };

    payload_res.is_ok_and(|payload| !mgr.deliver_event(topic, payload).is_empty())
}

fn keyboard_layout_changed(prev: &KeyboardLayoutSnapshot, next: &KeyboardLayoutSnapshot) -> bool {
    prev.active_index != next.active_index
        || prev.active_name != next.active_name
        || prev.active_short_code != next.active_short_code
        || prev.layouts != next.layouts
}

/// Subscribes to [`ServiceHub`] reactive slices and forwards change events in deterministic
/// order to `extensions` via [`ExtensionManager::deliver_event`], requesting a shell redraw
/// whenever any extension handles an event.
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

                if state.forward(&ext_arc, &snap) {
                    dispatcher.dispatch(ShellAction::RequestRedraw);
                }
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
