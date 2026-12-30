// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use super::{ServiceHub, ServiceHubInner, ServiceSlice, ShellSnapshot};
use crate::{PipeWireSnapshot, read_backlight_status_in, read_kbd_backlight_status_in};

impl ServiceHub {
    pub fn start_session_services(&self) {
        if self.inner.session_running.swap(true, Ordering::AcqRel) {
            return;
        }

        let rt = self.inner.runtime_handle.clone();
        let running = Arc::clone(&self.inner.session_running);

        self.start_snapshot_feeds(&rt, &running);
        // org.freedesktop.Notifications daemon (snapshot updates flow via subscribe()).
        for task in self.inner.notifications.start(&rt, Arc::clone(&running)) {
            self.record_task(task);
        }

        // Clipboard history watchers (snapshot updates flow via subscribe()).
        self.inner.clipboard.start_watchers();

        // Per-connector sysfs & DDC/CI external monitor brightness (updates flow via
        //     subscribe()).
        let initial_outputs = self.snapshot_arc().compositor.outputs().to_vec();
        let monitor_task = self
            .inner
            .monitors
            .start(&rt, Arc::clone(&running), initial_outputs);
        self.record_task(monitor_task);

        // Native PolicyKit1 AuthenticationAgent registration with bounded backoff (5 attempts:
        //     immediate, then 1s -> 2s -> 4s -> 4s) so early login before polkitd starts succeeds
        //     without blocking the shell. Snapshot updates flow via subscribe().
        self.start_polkit(&rt, &running);
        // Session D-Bus ScreenCast source picker (org.kylver.Shell.PortalPicker; snapshot
        //     updates already flow via subscribe() registered in with_paths_and_monitors()).
        let picker_task = self
            .inner
            .portal_picker
            .start(&rt, Arc::clone(&running), |_| {});
        self.record_task(picker_task);

        // Primary sysfs display/keyboard backlight initial snapshot (only when live session
        //     services are started and no test override was installed).
        self.probe_backlights(&rt);

        self.start_update_scheduler(&rt, &running);
    }

    fn start_update_scheduler(&self, rt: &tokio::runtime::Handle, running: &Arc<AtomicBool>) {
        if !kylver_tokens::updates::updater_enabled() {
            return;
        }
        let weak = Arc::downgrade(&self.inner);
        let running_flag = Arc::clone(running);
        let rt_handle = rt.clone();
        let wakeup = self.inner.updates.wakeup_notifier();
        let task = rt.spawn(async move {
            tokio::select! {
                () = tokio::time::sleep(crate::updates::STARTUP_CHECK_DELAY) => {}
                () = wakeup.notified() => {}
            }
            loop {
                if !running_flag.load(Ordering::Acquire) {
                    return;
                }
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                let _ = inner.updates.refresh_from_disk();
                let _ = inner.updates.refresh_binary_state();
                if inner.updates.should_run_automatic_check() {
                    let connectivity = inner.snapshot_arc().network.connectivity;
                    let offline = matches!(
                        connectivity,
                        crate::ConnectivityState::None | crate::ConnectivityState::Portal
                    );
                    if !offline {
                        inner.updates.spawn_check(&rt_handle, false);
                    }
                }
                drop(inner);
                tokio::select! {
                    () = tokio::time::sleep(crate::updates::DAILY_CHECK_INTERVAL) => {}
                    () = wakeup.notified() => {}
                }
            }
        });
        self.record_task(task);
    }

    fn start_snapshot_feeds(&self, rt: &tokio::runtime::Handle, running: &Arc<AtomicBool>) {
        // The tray intentionally wakes listeners even for an equal snapshot.
        let weak = Arc::downgrade(&self.inner);
        self.record_task(self.inner.tray.start(rt, Arc::clone(running), move |next| {
            if let Some(inner) = weak.upgrade() {
                inner.mutate_slice(ServiceSlice::Tray, |snap| {
                    snap.tray = next;
                    true
                });
            }
        }));
        self.record_task(self.inner.media.start(
            rt,
            Arc::clone(running),
            self.snapshot_feed(ServiceSlice::Media, |s| &mut s.media),
        ));
        let weak = Arc::downgrade(&self.inner);
        self.record_task(
            self.inner
                .network
                .start(rt, Arc::clone(running), move |next| {
                    if let Some(inner) = weak.upgrade() {
                        let prev_offline = matches!(
                            inner.snapshot_arc().network.connectivity,
                            crate::ConnectivityState::None | crate::ConnectivityState::Portal
                        );
                        let next_offline = matches!(
                            next.connectivity,
                            crate::ConnectivityState::None | crate::ConnectivityState::Portal
                        );
                        inner.set_slice(ServiceSlice::Network, |s| &mut s.network, next);
                        if prev_offline && !next_offline {
                            inner.updates.notify_wakeup();
                        }
                    }
                }),
        );
        self.record_task(self.inner.power.start(
            rt,
            Arc::clone(running),
            self.snapshot_feed(ServiceSlice::Power, |s| &mut s.power),
        ));
        let weak = Arc::downgrade(&self.inner);
        self.record_task(
            self.inner
                .pipewire
                .start(rt, Arc::clone(running), move |next| {
                    if let Some(inner) = weak.upgrade() {
                        inner.update_audio(next);
                    }
                }),
        );
        self.record_task(self.inner.bluetooth.start(
            rt,
            Arc::clone(running),
            self.snapshot_feed(ServiceSlice::Bluetooth, |s| &mut s.bluetooth),
        ));
        self.record_task(self.inner.idle.start(
            rt,
            Arc::clone(running),
            true,
            self.snapshot_feed(ServiceSlice::Idle, |s| &mut s.idle),
        ));
        self.record_task(self.inner.fcitx5.start(
            rt,
            Arc::clone(running),
            true,
            self.snapshot_feed(ServiceSlice::Fcitx5, |s| &mut s.fcitx5),
        ));
    }

    fn snapshot_feed<T: PartialEq + 'static>(
        &self,
        slice: ServiceSlice,
        field: fn(&mut ShellSnapshot) -> &mut T,
    ) -> impl Fn(T) + use<T> {
        let weak = Arc::downgrade(&self.inner);
        move |next| {
            if let Some(inner) = weak.upgrade() {
                inner.set_slice(slice, field, next);
            }
        }
    }

    fn start_polkit(&self, rt: &tokio::runtime::Handle, running: &Arc<AtomicBool>) {
        const MAX_POLKIT_ATTEMPTS: u32 = 5;
        const POLKIT_BACKOFF_SECS: [u64; 4] = [1, 2, 4, 4];
        let weak = Arc::downgrade(&self.inner);
        let running_flag = Arc::clone(running);
        let rt_for_polkit = rt.clone();
        let polkit_task = rt.spawn(async move {
            for attempt in 1..=MAX_POLKIT_ATTEMPTS {
                if !running_flag.load(Ordering::Acquire) {
                    return;
                }
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                match inner.polkit.register(&rt_for_polkit).await {
                    Ok(()) => {
                        tracing::info!(target: "kylver_services",
                            attempt,
                            "registered native PolicyKit1 authentication agent"
                        );
                        return;
                    }
                    Err(err) => {
                        let err_str = err.to_string();
                        if attempt == MAX_POLKIT_ATTEMPTS {
                            tracing::warn!(target: "kylver_services",
                                attempt,
                                max_attempts = MAX_POLKIT_ATTEMPTS,
                                error = %err_str,
                                "failed to register native PolicyKit1 authentication agent"
                            );
                            return;
                        }
                        let delay_secs = POLKIT_BACKOFF_SECS
                            .get(usize::try_from(attempt - 1).unwrap_or(0))
                            .copied()
                            .unwrap_or(4);
                        if err_str.contains("AlreadyExists")
                            || err_str.to_ascii_lowercase().contains("already exists")
                        {
                            tracing::warn!(target: "kylver_services",
                                attempt,
                                delay_secs,
                                error = %err_str,
                                "another PolicyKit1 authentication agent is already registered; retrying"
                            );
                        } else {
                            tracing::debug!(target: "kylver_services",
                                attempt,
                                delay_secs,
                                error = %err_str,
                                "PolicyKit1 registration failed; retrying after backoff"
                            );
                        }
                        drop(inner);
                        tokio::time::sleep(Duration::from_secs(delay_secs)).await;
                    }
                }
            }
        });
        self.record_task(polkit_task);
    }

    fn probe_backlights(&self, rt: &tokio::runtime::Handle) {
        let bl_root = live_root(&self.inner.backlight_root, "/sys/class/backlight");
        let leds_root = live_root(&self.inner.leds_root, "/sys/class/leds");
        let weak = Arc::downgrade(&self.inner);
        let task = rt.spawn(async move {
            let probe = tokio::task::spawn_blocking(move || {
                let display = bl_root
                    .as_deref()
                    .map(read_backlight_status_in)
                    .unwrap_or_default();
                let kbd = leds_root
                    .as_deref()
                    .map(read_kbd_backlight_status_in)
                    .unwrap_or_default();
                (display, kbd)
            })
            .await;
            if let Ok((display, kbd)) = probe
                && let Some(inner) = weak.upgrade()
            {
                inner.update_backlights(display, kbd);
            }
        });
        self.record_task(task);
    }
}

impl ServiceHubInner {
    fn update_audio(&self, next: PipeWireSnapshot) {
        let restores = self.pipewire.plan_saved_route_restores(&next);
        if !restores.is_empty() {
            let pw = self.pipewire.clone();
            self.runtime_handle.spawn(async move {
                for req in restores {
                    let outcome = pw.move_stream(&req).await;
                    tracing::debug!(
                        target: "kylver_services",
                        request_id = %outcome.request_id,
                        status = ?outcome.status,
                        "applied saved audio route restore"
                    );
                }
            });
        }
        let active_apps: Vec<String> = next
            .playback_streams()
            .into_iter()
            .filter(|s| s.state.eq_ignore_ascii_case("running") && !s.muted)
            .filter_map(|s| {
                s.app_name
                    .as_deref()
                    .filter(|n| !n.trim().is_empty())
                    .or_else(|| (!s.name.trim().is_empty()).then_some(s.name.as_str()))
                    .map(str::to_owned)
            })
            .collect();
        let updated_media = self.media.set_active_audio_apps(active_apps);
        self.mutate_slices(|snap| {
            let mut changed = Vec::new();
            if snap.pipewire != next {
                snap.pipewire = next;
                changed.push(ServiceSlice::PipeWire);
            }
            if let Some(media_snap) = updated_media
                && snap.media != media_snap
            {
                snap.media = media_snap;
                changed.push(ServiceSlice::Media);
            }
            changed
        });
    }
}

fn live_root(root: &RwLock<Option<PathBuf>>, default: &str) -> Option<PathBuf> {
    let mut guard = root
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.get_or_insert_with(|| PathBuf::from(default));
    guard.clone()
}
