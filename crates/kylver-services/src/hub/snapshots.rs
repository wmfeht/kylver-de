// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::{CompositorSnapshot, KeybindSummary};
use std::collections::BTreeMap;
use std::sync::Arc;

use super::{
    CaptureServiceSnapshot, ServiceHub, ServiceHubInner, ServiceSlice, ShellDecorationSnapshot,
    SliceRevisions, Subscriber, SubscriberEntry,
};
use crate::{
    BluetoothSnapshot, ClipboardEntry, ClockSnapshot, DisplayBrightnessInfo, Fcitx5Snapshot,
    IdleSnapshot, KylverCompositorSnapshot, LauncherSnapshot, MediaSnapshot, MonitorSnapshot,
    NetworkSnapshot, NotificationSnapshot, OpenWindowEntry, PipeWireSnapshot, PolkitSnapshot,
    PortalPickerSnapshot, PowerSnapshot, ShellConfig, ThemeSnapshot, TraySnapshot,
};

#[derive(Clone, Debug)]
pub struct ShellSnapshot {
    pub compositor: KylverCompositorSnapshot,
    pub keybinds: Arc<Vec<KeybindSummary>>,
    pub clock: ClockSnapshot,
    pub theme: ThemeSnapshot,
    pub decoration: ShellDecorationSnapshot,
    pub config: ShellConfig,
    pub launcher: Arc<LauncherSnapshot>,
    pub tray: TraySnapshot,
    pub media: MediaSnapshot,
    pub network: NetworkSnapshot,
    pub power: PowerSnapshot,
    pub pipewire: PipeWireSnapshot,
    pub idle: IdleSnapshot,
    pub fcitx5: Fcitx5Snapshot,
    pub bluetooth: BluetoothSnapshot,
    pub clipboard: Arc<Vec<ClipboardEntry>>,
    pub notifications: Arc<NotificationSnapshot>,
    pub capture: CaptureServiceSnapshot,
    pub brightness_by_connector: BTreeMap<String, DisplayBrightnessInfo>,
    pub monitor: MonitorSnapshot,
    pub polkit: PolkitSnapshot,
    pub portal_picker: PortalPickerSnapshot,
    pub updates: kylver_tokens::UpdateSnapshot,
    pub slices: SliceRevisions,
    pub revision: u64,
}

pub(super) fn replace_changed<T: PartialEq>(slot: &mut T, value: T) -> bool {
    if *slot == value {
        return false;
    }
    *slot = value;
    true
}

impl ShellSnapshot {
    fn update_windows(
        &mut self,
        next: KylverCompositorSnapshot,
        next_windows: Vec<OpenWindowEntry>,
        changed: &mut Vec<ServiceSlice>,
    ) -> bool {
        if self.compositor == next {
            return false;
        }
        // Wake idle observers without feeding Wayland holds back into daemon policy.
        // The compositor already applies them to ext-idle-notify timers.
        if self.compositor.raw().wayland_inhibitors != next.raw().wayland_inhibitors {
            changed.push(ServiceSlice::Idle);
        }
        let outputs_changed = self.compositor.outputs() != next.outputs();
        let windows_changed = if self.launcher.open_windows == next_windows {
            false
        } else {
            Arc::make_mut(&mut self.launcher).open_windows = next_windows;
            true
        };
        self.compositor = next;
        changed.push(ServiceSlice::Compositor);
        if windows_changed {
            changed.push(ServiceSlice::Launcher);
            if crate::portal_picker::enrich_portal_picker_snapshot_from_launcher(
                &mut self.portal_picker,
                &self.launcher,
            ) {
                changed.push(ServiceSlice::PortalPicker);
            }
        }
        outputs_changed
    }
}

impl ServiceHubInner {
    pub(super) fn snapshot_arc(&self) -> Arc<ShellSnapshot> {
        Arc::clone(
            &self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    pub(super) fn snapshot(&self) -> ShellSnapshot {
        (*self.snapshot_arc()).clone()
    }

    pub(super) fn mutate_slice(
        &self,
        slice: ServiceSlice,
        update: impl FnOnce(&mut ShellSnapshot) -> bool,
    ) {
        self.mutate_slices(|snap| {
            if update(snap) {
                vec![slice]
            } else {
                Vec::new()
            }
        });
    }

    pub(super) fn mutate_slices(
        &self,
        update: impl FnOnce(&mut ShellSnapshot) -> Vec<ServiceSlice>,
    ) {
        if let Some((updated, changed_slices)) = self.apply_slice_update(update) {
            self.notify_subscribers(&updated, &changed_slices);
        }
    }

    pub(super) fn apply_slice_update(
        &self,
        update: impl FnOnce(&mut ShellSnapshot) -> Vec<ServiceSlice>,
    ) -> Option<(Arc<ShellSnapshot>, Vec<ServiceSlice>)> {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next = Arc::make_mut(&mut *guard);
        let changed = update(next);
        if changed.is_empty() {
            return None;
        }
        for &slice in &changed {
            next.slices.bump(slice);
        }
        next.revision = next.revision.saturating_add(1);
        Some((Arc::clone(&*guard), changed))
    }

    pub(super) fn notify_subscribers(
        &self,
        updated: &Arc<ShellSnapshot>,
        changed_slices: &[ServiceSlice],
    ) {
        let listeners: Vec<Subscriber> = self
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|entry| {
                entry
                    .interest
                    .is_none_or(|wanted| changed_slices.iter().any(|s| wanted.contains(s)))
            })
            .map(|entry| Arc::clone(&entry.listener))
            .collect();
        for listener in listeners {
            listener(updated);
        }
    }

    pub(super) fn set_slice<T: PartialEq>(
        &self,
        slice: ServiceSlice,
        field: fn(&mut ShellSnapshot) -> &mut T,
        value: T,
    ) {
        self.mutate_slice(slice, |snap| replace_changed(field(snap), value));
    }

    pub(super) fn refresh_clock(&self) {
        self.set_slice(
            ServiceSlice::Clock,
            |snap| &mut snap.clock,
            ClockSnapshot::now(),
        );
    }
}

impl ServiceHub {
    #[must_use]
    pub fn snapshot(&self) -> ShellSnapshot {
        self.inner.snapshot()
    }

    #[must_use]
    pub fn snapshot_arc(&self) -> Arc<ShellSnapshot> {
        self.inner.snapshot_arc()
    }

    pub fn subscribe(&self, listener: impl Fn(&ShellSnapshot) + Send + Sync + 'static) {
        self.add_subscriber(
            None,
            Arc::new(move |snap: &Arc<ShellSnapshot>| listener(snap)),
        );
    }

    pub fn subscribe_slices(
        &self,
        interest: &'static [ServiceSlice],
        listener: impl Fn(&ShellSnapshot) + Send + Sync + 'static,
    ) {
        self.add_subscriber(
            Some(interest),
            Arc::new(move |snap: &Arc<ShellSnapshot>| listener(snap)),
        );
    }

    pub fn subscribe_arc(&self, listener: impl Fn(&Arc<ShellSnapshot>) + Send + Sync + 'static) {
        self.add_subscriber(None, Arc::new(listener));
    }

    pub fn subscribe_slices_arc(
        &self,
        interest: &'static [ServiceSlice],
        listener: impl Fn(&Arc<ShellSnapshot>) + Send + Sync + 'static,
    ) {
        self.add_subscriber(Some(interest), Arc::new(listener));
    }

    fn add_subscriber(&self, interest: Option<&'static [ServiceSlice]>, listener: Subscriber) {
        self.inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(SubscriberEntry { interest, listener });
    }

    pub fn update_compositor_snapshot(&self, snapshot: CompositorSnapshot) {
        let next_capture = snapshot.capture.clone();
        let next_outputs = snapshot.outputs.clone();
        let next_night_light = snapshot.night_light.clone();
        let next = KylverCompositorSnapshot::from_protocol(snapshot);
        let fullscreen_active = next.visible_windows().into_iter().any(|w| w.fullscreen);
        self.inner
            .notifications
            .set_fullscreen_active(fullscreen_active);
        let current_launcher = Arc::clone(&self.inner.snapshot_arc().launcher);
        let next_windows: Vec<OpenWindowEntry> = next
            .visible_windows()
            .into_iter()
            .map(|w| {
                OpenWindowEntry::from_summary_with_fallback(
                    w,
                    &current_launcher.apps,
                    Some(&self.inner.icon_cache),
                )
            })
            .collect();
        let mut outputs_changed = false;
        self.inner.mutate_slices(|snap| {
            let mut changed = Vec::new();
            outputs_changed = snap.update_windows(next, next_windows, &mut changed);
            if replace_changed(&mut snap.capture.status, next_capture) {
                changed.push(ServiceSlice::Capture);
            }
            if let Some(nl) = next_night_light {
                let enabled = replace_changed(&mut snap.monitor.night_light_enabled, nl.enabled);
                let kelvin =
                    replace_changed(&mut snap.monitor.night_light_kelvin, nl.effective_kelvin);
                if enabled || kelvin {
                    changed.push(ServiceSlice::Monitor);
                }
            }
            changed
        });
        if outputs_changed {
            let _ = self.inner.monitors.on_outputs_changed(&next_outputs);
        }
    }

    pub fn update_keybinds(&self, keybinds: Vec<KeybindSummary>) {
        self.inner.mutate_slice(ServiceSlice::Compositor, |snap| {
            if *snap.keybinds == keybinds {
                return false;
            }
            snap.keybinds = Arc::new(keybinds);
            true
        });
    }

    #[must_use]
    pub fn keybinds(&self) -> Vec<KeybindSummary> {
        (*self.inner.snapshot_arc().keybinds).clone()
    }

    pub fn refresh_clock(&self) {
        self.inner.refresh_clock();
    }

    pub fn set_clock_snapshot(&self, clock: ClockSnapshot) {
        self.inner
            .set_slice(ServiceSlice::Clock, |snap| &mut snap.clock, clock);
    }

    pub fn patch_snapshot_slices(
        &self,
        update: impl FnOnce(&mut ShellSnapshot) -> Vec<ServiceSlice>,
    ) {
        self.inner.mutate_slices(update);
    }

    pub fn sync_service_snapshots(&self) {
        // Read each service before acquiring the shared state lock. Publish once.
        let clipboard = self.inner.clipboard.list();
        let notifications = self.inner.notifications.snapshot();
        macro_rules! sync_slices {
            ($($slice:ident => $field:ident: $read:expr),+ $(,)?) => {
                $(let $field = $read;)+
                self.inner.mutate_slices(|snap| {
                    let mut changed = Vec::new();
                    $(
                        if replace_changed(&mut snap.$field, $field) {
                            changed.push(ServiceSlice::$slice);
                        }
                    )+
                    if *snap.clipboard != clipboard {
                        snap.clipboard = Arc::new(clipboard);
                        changed.push(ServiceSlice::Clipboard);
                    }
                    if *snap.notifications != notifications {
                        snap.notifications = Arc::new(notifications);
                        changed.push(ServiceSlice::Notifications);
                        if snap.capture.prune_notification_paths(&snap.notifications) {
                            changed.push(ServiceSlice::Capture);
                        }
                    }
                    changed
                });
            };
        }
        let current_launcher = Arc::clone(&self.inner.snapshot_arc().launcher);
        let mut enriched_portal_picker = self.inner.portal_picker.snapshot();
        crate::portal_picker::enrich_portal_picker_snapshot_from_launcher(
            &mut enriched_portal_picker,
            &current_launcher,
        );
        sync_slices! {
            Tray => tray: self.inner.tray.snapshot(),
            Media => media: self.inner.media.snapshot(),
            Network => network: self.inner.network.snapshot(),
            Power => power: self.inner.power.snapshot(),
            PipeWire => pipewire: self.inner.pipewire.snapshot(),
            Idle => idle: self.inner.idle.snapshot(),
            Fcitx5 => fcitx5: self.inner.fcitx5.snapshot(),
            Bluetooth => bluetooth: self.inner.bluetooth.snapshot(),
            Monitors => brightness_by_connector: self.inner.monitors.snapshot(),
            Polkit => polkit: self.inner.polkit.snapshot(),
            PortalPicker => portal_picker: enriched_portal_picker,
        }
    }
}
