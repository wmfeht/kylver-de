// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::{ServiceHub, ServiceHubInner, ServiceSlice, ShellSnapshot};
use crate::{
    BacklightStatus, DisplayBrightnessInfo, KbdBacklightStatus, MonitorSnapshot,
    adjust_backlight_percent_in, adjust_kbd_backlight_percent_in, read_backlight_status_in,
    read_kbd_backlight_status_in, set_kbd_backlight_percent_in,
};

impl ServiceHub {
    /// Returns the cached [`DisplayBrightnessInfo`] for `connector`, if known.
    #[must_use]
    pub fn brightness_for_connector(&self, connector: &str) -> Option<DisplayBrightnessInfo> {
        self.inner.monitors.get_cached(connector)
    }

    /// Sets brightness for `connector` (`1..=100`), updating the reactive snapshot optimistically
    /// and coalescing external DDC/CI writes on the connector's I2C bus worker.
    ///
    /// # Errors
    /// Returns an error message if `connector` has no available brightness backend or a sysfs
    /// write fails.
    pub fn set_connector_brightness(
        &self,
        connector: &str,
        percent: u32,
    ) -> Result<DisplayBrightnessInfo, String> {
        self.inner.monitors.set_brightness(connector, percent)
    }

    /// Adjusts brightness for `connector` relatively by `delta_percent` (clamped to `1..=100`).
    ///
    /// # Errors
    /// Returns an error message if `connector` has no available brightness backend or updating
    /// brightness fails.
    pub fn adjust_connector_brightness(
        &self,
        connector: &str,
        delta_percent: i32,
    ) -> Result<DisplayBrightnessInfo, String> {
        self.inner
            .monitors
            .adjust_brightness(connector, delta_percent)
    }

    /// Asynchronously refreshes brightness for `connector`, honoring the 1.5 s post-write holdoff
    /// (and the 30 s cache TTL unless `force` is `true`).
    pub async fn refresh_connector_brightness(
        &self,
        connector: &str,
        force: bool,
    ) -> Option<DisplayBrightnessInfo> {
        self.inner
            .monitors
            .refresh_connector(connector, force)
            .await
    }

    /// Asynchronously refreshes brightness for all tracked display connectors.
    pub async fn refresh_all_monitor_brightness(
        &self,
        force: bool,
    ) -> BTreeMap<String, DisplayBrightnessInfo> {
        self.inner.monitors.refresh_all(force).await
    }

    /// Schedules a non-blocking background refresh of tracked monitors on the hub's Tokio
    /// runtime (no-op in offline mode; when `force` is `false`, only refreshes connectors whose
    /// cache is stale and not already refreshing).
    pub fn request_monitor_brightness_refresh(&self, force: bool) {
        if self.inner.monitors.is_offline() {
            return;
        }
        if !force {
            let _ = self.inner.monitors.request_refresh_if_stale();
            return;
        }
        let monitors = self.inner.monitors.clone();
        drop(self.inner.runtime_handle.spawn(async move {
            let _ = monitors.refresh_all(true).await;
        }));
    }

    /// Directly replaces the reactive [`MonitorSnapshot`] (useful for deterministic headless tests
    /// and previews) and bumps [`ServiceSlice::Monitor`] when changed.
    pub fn set_monitor_snapshot(&self, monitor: MonitorSnapshot) {
        self.inner
            .set_slice(ServiceSlice::Monitor, |snap| &mut snap.monitor, monitor);
    }

    /// Configures explicit sysfs roots for primary display backlight (`/sys/class/backlight`) and
    /// keyboard LED backlight (`/sys/class/leds`) and immediately refreshes [`ShellSnapshot::monitor`].
    pub fn set_monitor_sysfs_roots(
        &self,
        backlight_root: Option<PathBuf>,
        leds_root: Option<PathBuf>,
    ) {
        let display_backlight = backlight_root
            .as_deref()
            .map(read_backlight_status_in)
            .unwrap_or_default();
        let kbd_backlight = leds_root
            .as_deref()
            .map(read_kbd_backlight_status_in)
            .unwrap_or_default();
        *self
            .inner
            .backlight_root
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = backlight_root;
        *self
            .inner
            .leds_root
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = leds_root;
        self.inner
            .update_backlights(display_backlight, kbd_backlight);
    }

    /// Adjusts display backlight brightness relatively by `delta_pct` (`1..=100`), updates
    /// [`ShellSnapshot::monitor`], and bumps [`ServiceSlice::Monitor`] immediately so reactive
    /// listeners (e.g. `kylver.osd`) receive `monitor.changed`.
    ///
    /// # Errors
    /// Returns an error message if no sysfs backlight or DDC/CI display is available or updating
    /// brightness fails.
    pub fn adjust_display_brightness(&self, delta_pct: i32) -> Result<BacklightStatus, String> {
        let backlight_root = self
            .inner
            .backlight_root
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        let status = if let Some(root) = backlight_root
            && read_backlight_status_in(&root).available
        {
            adjust_backlight_percent_in(&root, delta_pct)?
        } else {
            let snap = self.snapshot();
            let preferred_connector = snap.preferred_connector();
            if let Some(connector) = preferred_connector {
                let updated = self
                    .inner
                    .monitors
                    .adjust_brightness(&connector, delta_pct)?;
                BacklightStatus {
                    available: updated.available,
                    percent: updated.percent,
                    device: Some(updated.connector),
                }
            } else if snap.monitor.display_backlight.available {
                let next = i32::try_from(snap.monitor.display_backlight.percent)
                    .unwrap_or(100)
                    .saturating_add(delta_pct)
                    .clamp(1, 100);
                BacklightStatus {
                    available: true,
                    percent: u32::try_from(next).unwrap_or(1),
                    device: snap.monitor.display_backlight.device,
                }
            } else {
                return Err("no backlight device available".to_owned());
            }
        };

        Ok(self.publish_display(status))
    }

    fn publish_display(&self, status: BacklightStatus) -> BacklightStatus {
        let result = status.clone();
        self.inner.mutate_slice(ServiceSlice::Monitor, |snap| {
            snap.monitor.display_backlight = status;
            true
        });
        result
    }

    /// Asynchronously adjusts display brightness relatively by `delta_pct` (`1..=100`).
    ///
    /// When falling back to an external DDC/CI monitor (no sysfs backlight), lazily refreshes
    /// that connector first if its cache is older than [`crate::DEFAULT_BRIGHTNESS_CACHE_TTL`] (and
    /// outside the post-write holdoff window) so brightness keys stay accurate after external
    /// monitor OSD changes without background polling.
    ///
    /// # Errors
    /// Returns an error message if no sysfs backlight or DDC/CI display is available or updating
    /// brightness fails.
    pub async fn adjust_display_brightness_async(
        &self,
        delta_pct: i32,
    ) -> Result<BacklightStatus, String> {
        let backlight_root = self
            .inner
            .backlight_root
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        if let Some(root) = backlight_root
            && read_backlight_status_in(&root).available
        {
            let hub = self.clone();
            return tokio::task::spawn_blocking(move || hub.adjust_display_brightness(delta_pct))
                .await
                .map_err(|err| format!("display brightness worker failed: {err}"))?;
        }

        let snap = self.snapshot();
        let preferred_connector = snap.preferred_connector();
        if let Some(connector) = preferred_connector {
            let _ = self
                .inner
                .monitors
                .refresh_connector(&connector, false)
                .await;
            let updated = self
                .inner
                .monitors
                .adjust_brightness(&connector, delta_pct)?;
            let status = BacklightStatus {
                available: updated.available,
                percent: updated.percent,
                device: Some(updated.connector),
            };
            return Ok(self.publish_display(status));
        }

        self.adjust_display_brightness(delta_pct)
    }

    /// Sets keyboard LED backlight brightness to an absolute `percent` (`0..=100`), updates
    /// [`ShellSnapshot::monitor`], and bumps [`ServiceSlice::Monitor`] immediately so reactive
    /// listeners (e.g. `kylver.osd`) receive `monitor.changed`.
    ///
    /// # Errors
    /// Returns an error message if no keyboard backlight device is available or updating
    /// brightness fails.
    pub fn set_kbd_brightness(&self, percent: u32) -> Result<KbdBacklightStatus, String> {
        let clamped = percent.min(100);

        self.update_keyboard(
            |root| set_kbd_backlight_percent_in(root, clamped),
            |_| clamped,
        )
    }

    /// Adjusts keyboard LED backlight brightness relatively by `delta_pct` (`0..=100`), updates
    /// [`ShellSnapshot::monitor`], and bumps [`ServiceSlice::Monitor`] immediately so reactive
    /// listeners (e.g. `kylver.osd`) receive `monitor.changed`.
    ///
    /// # Errors
    /// Returns an error message if no keyboard backlight device is available or updating
    /// brightness fails.
    pub fn adjust_kbd_brightness(&self, delta_pct: i32) -> Result<KbdBacklightStatus, String> {
        self.update_keyboard(
            |root| adjust_kbd_backlight_percent_in(root, delta_pct),
            |current| {
                let next = i32::try_from(current)
                    .unwrap_or(0)
                    .saturating_add(delta_pct)
                    .clamp(0, 100);
                u32::try_from(next).unwrap_or(0)
            },
        )
    }

    fn update_keyboard(
        &self,
        write: impl FnOnce(&Path) -> Result<KbdBacklightStatus, String>,
        fallback: impl FnOnce(u32) -> u32,
    ) -> Result<KbdBacklightStatus, String> {
        let leds_root = self
            .inner
            .leds_root
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        let status = if let Some(root) = leds_root {
            write(&root)?
        } else {
            let snap = self.snapshot();
            if snap.monitor.kbd_backlight.available {
                KbdBacklightStatus {
                    available: true,
                    percent: fallback(snap.monitor.kbd_backlight.percent),
                    device: snap.monitor.kbd_backlight.device,
                }
            } else {
                return Err("no keyboard backlight device available".to_owned());
            }
        };

        let result = status.clone();
        self.inner.mutate_slice(ServiceSlice::Monitor, |snap| {
            snap.monitor.kbd_backlight = status;
            true
        });
        Ok(result)
    }

    /// Updates Night Light enabled state and color temperature (`1700..=6500` K; passing `0` keeps
    /// the current temperature) in [`ShellSnapshot::monitor`] and bumps [`ServiceSlice::Monitor`]
    /// immediately.
    #[must_use]
    pub fn set_night_light(&self, enabled: bool, kelvin: u32) -> MonitorSnapshot {
        let mut updated = MonitorSnapshot::default();
        self.inner.mutate_slice(ServiceSlice::Monitor, |snap| {
            snap.monitor.night_light_enabled = enabled;
            if kelvin > 0 {
                snap.monitor.night_light_kelvin = kylver_core::clamp_kelvin(kelvin);
            }
            updated = snap.monitor.clone();
            true
        });
        updated
    }
}

impl ShellSnapshot {
    fn preferred_connector(&self) -> Option<String> {
        self.compositor
            .focused_output()
            .map(|o| o.name.as_str())
            .filter(|name| {
                self.brightness_by_connector
                    .get(*name)
                    .is_some_and(|info| info.available)
            })
            .map(str::to_owned)
            .or_else(|| {
                self.brightness_by_connector
                    .iter()
                    .find_map(|(name, info)| info.available.then(|| name.clone()))
            })
    }
}

impl ServiceHubInner {
    pub(super) fn update_backlights(
        &self,
        display_backlight: BacklightStatus,
        kbd_backlight: KbdBacklightStatus,
    ) {
        self.mutate_slice(ServiceSlice::Monitor, |snap| {
            let changed = snap.monitor.display_backlight != display_backlight
                || snap.monitor.kbd_backlight != kbd_backlight;
            if changed {
                snap.monitor.display_backlight = display_backlight;
                snap.monitor.kbd_backlight = kbd_backlight;
            }
            changed
        });
    }
}
