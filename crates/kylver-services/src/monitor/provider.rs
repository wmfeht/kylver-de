// SPDX-License-Identifier: MIT

use super::*;

pub trait DdcBrightnessProvider {
    fn read_external(&self, output: &OutputBrightnessHint) -> Option<(u32, u32)>;

    fn write_external(&self, output_name: &str, percent: u32) -> Result<u32, String>;
}

impl DdcBrightnessProvider for MonitorBrightnessService {
    fn read_external(&self, output: &OutputBrightnessHint) -> Option<(u32, u32)> {
        let info = self
            .get_cached(output.effective_connector())
            .or_else(|| self.get_cached(output.effective_output_name()))?;
        match info.backend {
            BrightnessBackend::DdcCi { bus } if info.available => {
                Some((bus, info.percent.min(100)))
            }
            BrightnessBackend::DdcCi { .. }
            | BrightnessBackend::Sysfs { .. }
            | BrightnessBackend::Unavailable => None,
        }
    }

    fn write_external(&self, output_name: &str, percent: u32) -> Result<u32, String> {
        let info = self.get_cached(output_name).ok_or_else(|| {
            format!("DDC/CI brightness unavailable for unknown connector `{output_name}`")
        })?;
        match info.backend {
            BrightnessBackend::DdcCi { .. } => {
                let updated = self.set_brightness(output_name, percent.min(100))?;
                match updated.backend {
                    BrightnessBackend::DdcCi { bus } => Ok(bus),
                    BrightnessBackend::Sysfs { .. } => Err(format!(
                        "connector `{output_name}` is bound to sysfs backlight, not DDC/CI"
                    )),
                    BrightnessBackend::Unavailable => Err(format!(
                        "DDC/CI brightness unavailable for connector `{output_name}`"
                    )),
                }
            }
            BrightnessBackend::Sysfs { .. } => Err(format!(
                "connector `{output_name}` is bound to sysfs backlight, not DDC/CI"
            )),
            BrightnessBackend::Unavailable => Err(format!(
                "DDC/CI brightness unavailable for connector `{output_name}`"
            )),
        }
    }
}

#[derive(Debug, Default)]
struct DebounceSlot {
    last_dispatched_at: Option<Instant>,
    pending_percent: Option<u32>,
}

#[derive(Debug)]
pub struct DdcWriteDebouncer {
    window: Duration,
    slots: Mutex<BTreeMap<String, DebounceSlot>>,
}

impl Default for DdcWriteDebouncer {
    fn default() -> Self {
        Self::with_default_window()
    }
}

impl DdcWriteDebouncer {
    #[must_use]
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            slots: Mutex::new(BTreeMap::new()),
        }
    }

    #[must_use]
    pub fn with_default_window() -> Self {
        Self::new(DEFAULT_MONITOR_WRITE_DEBOUNCE)
    }

    #[must_use]
    pub fn record_at(&self, output: &str, percent: u32, now: Instant) -> Option<u32> {
        let clamped = percent.clamp(1, 100);
        let mut guard = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let slot = guard.entry(output.to_owned()).or_default();
        let ready = slot
            .last_dispatched_at
            .is_none_or(|last| now.saturating_duration_since(last) >= self.window);
        if ready {
            slot.last_dispatched_at = Some(now);
            slot.pending_percent = None;
            Some(clamped)
        } else {
            slot.pending_percent = Some(clamped);
            None
        }
    }

    #[must_use]
    pub fn take_pending_ready_at(&self, output: &str, now: Instant) -> Option<u32> {
        let mut guard = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let slot = guard.get_mut(output)?;
        let pending = slot.pending_percent?;
        let ready = slot
            .last_dispatched_at
            .is_none_or(|last| now.saturating_duration_since(last) >= self.window);
        if ready {
            slot.last_dispatched_at = Some(now);
            slot.pending_percent = None;
            Some(pending)
        } else {
            None
        }
    }

    #[must_use]
    pub fn pending_value(&self, output: &str) -> Option<u32> {
        self.slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(output)
            .and_then(|slot| slot.pending_percent)
    }

    #[must_use]
    pub const fn window(&self) -> Duration {
        self.window
    }
}

struct LiveDdcBrightnessProvider;

impl LiveDdcBrightnessProvider {
    fn run_bounded<T: Send + 'static>(
        f: impl FnOnce(DdcutilTransport) -> DdcFuture<'static, Result<T, DdcError>> + Send + 'static,
    ) -> Result<T, String> {
        let handle = std::thread::Builder::new()
            .name("kylver-ddc-sync".to_owned())
            .spawn(move || -> Result<T, String> {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|err| format!("failed to initialize DDC/CI runtime: {err}"))?;
                let transport = DdcutilTransport::new();
                rt.block_on(f(transport)).map_err(|err| err.to_string())
            })
            .map_err(|err| format!("failed to spawn DDC/CI worker thread: {err}"))?;

        handle
            .join()
            .map_err(|_| "DDC/CI worker thread panicked".to_owned())?
    }

    fn resolve_bus_for_descriptor(descriptor: &OutputDescriptor) -> Option<u32> {
        let sysfs_buses = discover_connector_i2c_buses();
        if let Some(&bus) = sysfs_buses.get(&descriptor.connector) {
            return Some(bus);
        }
        let desc = descriptor.clone();
        Self::run_bounded(move |transport| {
            Box::pin(async move {
                let detected = transport.detect_displays().await?;
                match_detected_display_bus(&desc, &detected).ok_or_else(|| {
                    DdcError::CommandFailed(format!(
                        "no DDC/CI display matched connector `{}`",
                        desc.connector
                    ))
                })
            })
        })
        .ok()
    }
}

impl DdcBrightnessProvider for LiveDdcBrightnessProvider {
    fn read_external(&self, output: &OutputBrightnessHint) -> Option<(u32, u32)> {
        let descriptor = output.to_descriptor();
        let bus = Self::resolve_bus_for_descriptor(&descriptor)?;
        let percent = Self::run_bounded(move |transport| {
            Box::pin(async move { transport.get_brightness(bus).await })
        })
        .ok()?;
        Some((bus, percent.min(100)))
    }

    fn write_external(&self, output_name: &str, percent: u32) -> Result<u32, String> {
        let clamped = percent.min(100);
        let descriptor = OutputDescriptor {
            connector: output_name.to_owned(),
            internal: false,
            ..OutputDescriptor::default()
        };
        let bus = Self::resolve_bus_for_descriptor(&descriptor).ok_or_else(|| {
            format!("no DDC/CI monitor found for external output `{output_name}`")
        })?;
        Self::run_bounded(move |transport| {
            Box::pin(async move { transport.set_brightness(bus, clamped).await })
        })?;
        Ok(bus)
    }
}

pub(super) fn backlight_status_to_entry(
    output_name: Option<&str>,
    status: BacklightStatus,
) -> MonitorBrightnessEntry {
    let device = status.device;
    let backend = match (status.available, device.clone()) {
        (true, Some(dev)) => BrightnessBackend::Sysfs { device: dev },
        _ => BrightnessBackend::Unavailable,
    };
    let resolved_name = output_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| device.clone())
        .unwrap_or_else(|| "internal".to_owned());
    MonitorBrightnessEntry {
        output_name: resolved_name,
        backend,
        available: status.available,
        percent: status.percent,
        device,
    }
}

#[must_use]
pub fn read_all_monitor_brightness(
    outputs: &[OutputBrightnessHint],
) -> Vec<MonitorBrightnessEntry> {
    let provider = LiveDdcBrightnessProvider;
    read_all_monitor_brightness_in(outputs, Path::new(SYSFS_BACKLIGHT_ROOT), &provider)
}

#[must_use]
pub fn read_all_monitor_brightness_in(
    outputs: &[OutputBrightnessHint],
    backlight_root: &Path,
    ddc_provider: &dyn DdcBrightnessProvider,
) -> Vec<MonitorBrightnessEntry> {
    let sysfs = read_backlight_status_in(backlight_root);
    let mut entries = Vec::with_capacity(outputs.len());

    for hint in outputs {
        let output_name = hint.effective_output_name().to_owned();
        if hint.is_internal_panel() {
            if sysfs.available {
                entries.push(backlight_status_to_entry(Some(&output_name), sysfs.clone()));
            } else if let Some((bus, pct)) = ddc_provider.read_external(hint) {
                entries.push(MonitorBrightnessEntry {
                    output_name,
                    backend: BrightnessBackend::DdcCi { bus },
                    available: true,
                    percent: pct.min(100),
                    device: Some(format!("i2c-{bus}")),
                });
            } else {
                entries.push(MonitorBrightnessEntry {
                    output_name,
                    backend: BrightnessBackend::Unavailable,
                    available: false,
                    percent: 100,
                    device: None,
                });
            }
        } else if let Some((bus, pct)) = ddc_provider.read_external(hint) {
            entries.push(MonitorBrightnessEntry {
                output_name,
                backend: BrightnessBackend::DdcCi { bus },
                available: true,
                percent: pct.min(100),
                device: Some(format!("i2c-{bus}")),
            });
        } else {
            entries.push(MonitorBrightnessEntry {
                output_name,
                backend: BrightnessBackend::Unavailable,
                available: false,
                percent: 100,
                device: None,
            });
        }
    }

    entries
}

pub fn set_monitor_brightness(
    output_name: Option<&str>,
    percent: u32,
) -> Result<MonitorBrightnessEntry, String> {
    let provider = LiveDdcBrightnessProvider;
    set_monitor_brightness_in(
        Path::new(SYSFS_BACKLIGHT_ROOT),
        &provider,
        output_name,
        percent,
    )
}

pub fn set_monitor_brightness_in(
    backlight_root: &Path,
    ddc_provider: &dyn DdcBrightnessProvider,
    output_name: Option<&str>,
    percent: u32,
) -> Result<MonitorBrightnessEntry, String> {
    let target = output_name.map(str::trim).filter(|s| !s.is_empty());

    match target {
        None => {
            let status = set_backlight_percent_in(backlight_root, percent.clamp(1, 100))?;
            Ok(backlight_status_to_entry(None, status))
        }
        Some(name) if is_internal_connector(name) => {
            let status = set_backlight_percent_in(backlight_root, percent.clamp(1, 100))?;
            Ok(backlight_status_to_entry(Some(name), status))
        }
        Some(name) => {
            let clamped = percent.min(100);
            let bus = ddc_provider.write_external(name, clamped)?;
            Ok(MonitorBrightnessEntry {
                output_name: name.to_owned(),
                backend: BrightnessBackend::DdcCi { bus },
                available: true,
                percent: clamped,
                device: Some(format!("i2c-{bus}")),
            })
        }
    }
}
