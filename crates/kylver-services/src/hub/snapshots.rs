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

/// Immutable reactive state snapshot shared across all mounted `kylver-shell` surfaces.
#[derive(Clone, Debug)]
pub struct ShellSnapshot {
    /// Live compositor workspaces, active layout, open windows, and outputs.
    pub compositor: KylverCompositorSnapshot,
    /// Active compositor keybind summaries from `kylver_shell_v1.keybinds_snapshot`.
    pub keybinds: Arc<Vec<KeybindSummary>>,
    /// Formatted local wall-clock time and date.
    pub clock: ClockSnapshot,
    /// Resolved semantic theme tokens and active preset metadata.
    pub theme: ThemeSnapshot,
    /// Resolved active window decoration pack specification for shell surfaces.
    pub decoration: ShellDecorationSnapshot,
    /// User shell configuration (`shell.toml`).
    pub config: ShellConfig,
    /// Launcher providers snapshot (apps, open windows, recent files, pins, menu tree).
    pub launcher: Arc<LauncherSnapshot>,
    /// SNI / DBusMenu system tray snapshot.
    pub tray: TraySnapshot,
    /// MPRIS2 media playback snapshot.
    pub media: MediaSnapshot,
    /// NetworkManager connectivity and Wi-Fi snapshot.
    pub network: NetworkSnapshot,
    /// UPower battery and PowerProfilesDaemon snapshot.
    pub power: PowerSnapshot,
    /// PipeWire / WirePlumber audio snapshot.
    pub pipewire: PipeWireSnapshot,
    /// Idle inhibitor / stay-awake snapshot.
    pub idle: IdleSnapshot,
    /// Fcitx5 input method indicator snapshot.
    pub fcitx5: Fcitx5Snapshot,
    /// BlueZ Bluetooth adapter and device snapshot.
    pub bluetooth: BluetoothSnapshot,
    /// Clipboard history entries (most recent first).
    pub clipboard: Arc<Vec<ClipboardEntry>>,
    /// Desktop notification center, active toast deck, and DND snapshot.
    pub notifications: Arc<NotificationSnapshot>,
    /// Native compositor screen & video capture status and recent captures.
    pub capture: CaptureServiceSnapshot,
    /// Per-connector display brightness state (sysfs backlights and external DDC/CI displays).
    pub brightness_by_connector: BTreeMap<String, DisplayBrightnessInfo>,
    /// Reactive display/keyboard backlight and Night Light state.
    pub monitor: MonitorSnapshot,
    /// Native PolicyKit1 authentication agent registration status and active/queued prompts.
    pub polkit: PolkitSnapshot,
    /// Session D-Bus ScreenCast source picker active request and queue depth.
    pub portal_picker: PortalPickerSnapshot,
    /// Per-slice monotonic revision counters.
    pub slices: SliceRevisions,
    /// Global monotonically increasing snapshot revision.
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
        let next_windows: Vec<OpenWindowEntry> = next
            .visible_windows()
            .into_iter()
            .map(OpenWindowEntry::from)
            .collect();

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
    /// Returns a cloned copy of the latest [`ShellSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> ShellSnapshot {
        self.inner.snapshot()
    }

    /// Returns a shared handle to the latest [`ShellSnapshot`] without cloning snapshot fields.
    #[must_use]
    pub fn snapshot_arc(&self) -> Arc<ShellSnapshot> {
        self.inner.snapshot_arc()
    }

    /// Registers a reactive listener invoked whenever any [`ServiceSlice`] updates.
    pub fn subscribe(&self, listener: impl Fn(&ShellSnapshot) + Send + Sync + 'static) {
        self.add_subscriber(
            None,
            Arc::new(move |snap: &Arc<ShellSnapshot>| listener(snap)),
        );
    }

    /// Registers a selective reactive listener invoked only when one of the specified
    /// [`ServiceSlice`] domains changes.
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

    /// Registers a reactive listener receiving a shared `Arc<ShellSnapshot>` on any slice update.
    pub fn subscribe_arc(&self, listener: impl Fn(&Arc<ShellSnapshot>) + Send + Sync + 'static) {
        self.add_subscriber(None, Arc::new(listener));
    }

    /// Registers a selective reactive listener receiving a shared `Arc<ShellSnapshot>` when any of
    /// `interest` changes.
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

    /// Updates compositor state from a `kylver_shell_v1.state_snapshot` payload, bumping
    /// [`ServiceSlice::Compositor`] when compositor state changes, bumping
    /// [`ServiceSlice::Launcher`] when open windows change, and triggering per-connector
    /// brightness discovery when `outputs` changes (notifying each matching subscriber at most
    /// once).
    pub fn update_compositor_snapshot(&self, snapshot: CompositorSnapshot) {
        let next_capture = snapshot.capture.clone();
        let next_outputs = snapshot.outputs.clone();
        let next_night_light = snapshot.night_light.clone();
        let next = KylverCompositorSnapshot::from_protocol(snapshot);
        let fullscreen_active = next.visible_windows().into_iter().any(|w| w.fullscreen);
        self.inner
            .notifications
            .set_fullscreen_active(fullscreen_active);
        let mut outputs_changed = false;
        self.inner.mutate_slices(|snap| {
            let mut changed = Vec::new();
            outputs_changed = snap.update_windows(next, &mut changed);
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

    /// Refreshes the wall-clock snapshot immediately and wakes [`ServiceSlice::Clock`]
    /// subscribers if the formatted time changed.
    pub fn refresh_clock(&self) {
        self.inner.refresh_clock();
    }

    /// Replaces the in-memory [`ClockSnapshot`] directly (ideal for deterministic headless runs
    /// and tests) and wakes [`ServiceSlice::Clock`] subscribers when values change.
    pub fn set_clock_snapshot(&self, clock: ClockSnapshot) {
        self.inner
            .set_slice(ServiceSlice::Clock, |snap| &mut snap.clock, clock);
    }

    /// Synchronizes the aggregated [`ShellSnapshot`] from every underlying service's current
    /// in-memory snapshot (useful in offline mode where background D-Bus loops are not started)
    /// and notifies subscribers for any slices whose values changed.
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
            PortalPicker => portal_picker: self.inner.portal_picker.snapshot(),
        }
    }
}
