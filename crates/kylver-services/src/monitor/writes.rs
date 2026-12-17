// SPDX-License-Identifier: MIT

use super::*;

enum WritePlan {
    Sysfs {
        backlight_root: PathBuf,
        device: String,
    },
    DdcCi {
        optimistic: DisplayBrightnessInfo,
    },
}

impl MonitorBrightnessService {
    /// Sets brightness for `connector` to `percent` (clamped to `1..=100`).
    ///
    /// - For [`BrightnessBackend::Sysfs`], writes synchronously to sysfs (with `brightnessctl`
    ///   fallback on the live sysfs root) and updates the cache + 1.5 s holdoff.
    /// - For [`BrightnessBackend::DdcCi`], updates the cached brightness optimistically, sets the
    ///   1.5 s post-write holdoff immediately, and dispatches the latest value to the per-bus
    ///   coalesced `tokio::sync::watch` worker (150 ms debounce, at most one in-flight `ddcutil`
    ///   command per bus).
    ///
    /// # Errors
    /// Returns an error if `connector` is unknown, its backend is [`BrightnessBackend::Unavailable`],
    /// or a sysfs write fails.
    pub fn set_brightness(
        &self,
        connector: &str,
        percent: u32,
    ) -> Result<DisplayBrightnessInfo, String> {
        let clamped = percent.clamp(1, 100);
        let now = Instant::now();

        let plan = self.plan_write(connector, clamped, now)?;
        match plan {
            WritePlan::Sysfs {
                backlight_root,
                device,
            } => {
                let dev_dir = backlight_root.join(&device);
                let status =
                    set_backlight_device_percent_in(&backlight_root, &device, &dev_dir, clamped)?;
                let updated = {
                    let mut guard = self
                        .inner
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(entry) = guard.entries.get_mut(connector) {
                        entry.info.available = status.available;
                        entry.info.percent = status.percent;
                        entry.last_write_at = Some(Instant::now());
                        entry.last_refreshed = Some(Instant::now());
                        entry.info.clone()
                    } else {
                        DisplayBrightnessInfo {
                            connector: connector.to_owned(),
                            available: status.available,
                            percent: status.percent,
                            backend: BrightnessBackend::Sysfs { device },
                        }
                    }
                };
                self.inner.notify_subscribers();
                Ok(updated)
            }
            WritePlan::DdcCi { optimistic } => {
                self.inner.notify_subscribers();
                Ok(optimistic)
            }
        }
    }

    fn plan_write(&self, connector: &str, clamped: u32, now: Instant) -> Result<WritePlan, String> {
        let plan = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let backlight_root = guard.backlight_root.clone();
            let Some(entry) = guard.entries.get_mut(connector) else {
                return Err(format!(
                    "brightness control unavailable for unknown connector `{connector}`"
                ));
            };
            match &entry.info.backend {
                BrightnessBackend::Sysfs { device } => WritePlan::Sysfs {
                    backlight_root,
                    device: device.clone(),
                },
                BrightnessBackend::DdcCi { bus } => {
                    let bus = *bus;
                    entry.info.available = true;
                    entry.info.percent = clamped;
                    entry.last_write_at = Some(now);
                    entry.last_refreshed = Some(now);
                    let optimistic = entry.info.clone();

                    Self::enqueue_bus_write_locked(&self.inner, &mut guard, bus, clamped);

                    WritePlan::DdcCi { optimistic }
                }
                BrightnessBackend::Unavailable => {
                    return Err(format!(
                        "brightness control unavailable for connector `{connector}`"
                    ));
                }
            }
        };
        Ok(plan)
    }

    /// Adjusts brightness for `connector` relatively by `delta_percent` (clamped to `1..=100`).
    ///
    /// # Errors
    /// Returns an error if `connector` has no available brightness backend or updating fails.
    pub fn adjust_brightness(
        &self,
        connector: &str,
        delta_percent: i32,
    ) -> Result<DisplayBrightnessInfo, String> {
        let current = self.get_cached(connector).ok_or_else(|| {
            format!("brightness control unavailable for unknown connector `{connector}`")
        })?;
        if !current.available && matches!(current.backend, BrightnessBackend::Unavailable) {
            return Err(format!(
                "brightness control unavailable for connector `{connector}`"
            ));
        }
        let next = i32::try_from(current.percent)
            .unwrap_or(100)
            .saturating_add(delta_percent)
            .clamp(1, 100);
        self.set_brightness(connector, u32::try_from(next).unwrap_or(1))
    }

    fn enqueue_bus_write_locked(
        inner: &Arc<MonitorBrightnessServiceInner>,
        guard: &mut ServiceState,
        bus: u32,
        percent: u32,
    ) {
        let generation = inner.write_gen.fetch_add(1, Ordering::AcqRel) + 1;
        if let Some(worker) = guard.workers.get(&bus)
            && !worker.handle.is_finished()
        {
            let _ = worker.tx.send(Some((generation, percent)));
            return;
        }

        let Some(rt) = guard
            .runtime_handle
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
        else {
            tracing::warn!(
                bus,
                percent,
                "cannot spawn DDC/CI write worker without a Tokio runtime handle"
            );
            return;
        };

        let (tx, rx) = watch::channel(Some((generation, percent)));
        let transport = Arc::clone(&guard.transport);
        let debounce = guard.write_debounce;
        let bus_lock = MonitorBrightnessServiceInner::bus_lock_locked(guard, bus);
        let weak_inner: Weak<MonitorBrightnessServiceInner> = Arc::downgrade(inner);

        let writer = BusWriter {
            transport,
            bus,
            debounce,
            bus_lock,
            weak_inner,
        };
        let handle = rt.spawn(writer.run(rx));
        guard.workers.insert(bus, BusWorker { tx, handle });
    }
}

struct BusWriter {
    transport: Arc<dyn DdcTransport>,
    bus: u32,
    debounce: Duration,
    bus_lock: Arc<AsyncMutex<()>>,
    weak_inner: Weak<MonitorBrightnessServiceInner>,
}

impl BusWriter {
    async fn run(self, mut rx: watch::Receiver<Option<(u64, u32)>>) {
        let Self {
            transport,
            bus,
            debounce,
            bus_lock,
            weak_inner,
        } = self;
        let mut has_initial = true;
        loop {
            if !has_initial && rx.changed().await.is_err() {
                break;
            }
            has_initial = false;

            if !debounce_updates(&mut rx, debounce).await {
                break;
            }

            // Serialize all DDC/CI reads and writes on the same physical I2C bus and coalesce
            // any slider updates that arrived while waiting on an in-flight read.
            let bus_guard = bus_lock.lock().await;
            let pending = *rx.borrow_and_update();
            let Some((_gen, target_percent)) = pending else {
                continue;
            };

            let write_res = transport.set_brightness(bus, target_percent).await;

            let Some(service_inner) = weak_inner.upgrade() else {
                drop(bus_guard);
                break;
            };

            let notify = service_inner.finish_write(bus, target_percent, write_res);
            drop(bus_guard);
            if notify {
                service_inner.notify_subscribers();
                break;
            }
        }
    }
}
async fn debounce_updates(
    rx: &mut watch::Receiver<Option<(u64, u32)>>,
    debounce: Duration,
) -> bool {
    let _ = *rx.borrow_and_update();
    if !debounce.is_zero() {
        let sleep = tokio::time::sleep(debounce);
        tokio::pin!(sleep);
        loop {
            tokio::select! {
                () = &mut sleep => {
                    break;
                }
                res = rx.changed() => {
                    if res.is_err() {
                        return false;
                    }
                    let _ = *rx.borrow_and_update();
                    sleep.as_mut().reset(tokio::time::Instant::now() + debounce);
                }
            }
        }
    }
    true
}

impl MonitorBrightnessServiceInner {
    fn finish_write(&self, bus: u32, target_percent: u32, write_res: Result<(), DdcError>) -> bool {
        let now = Instant::now();
        let mut notify = false;
        {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entries = st
                .entries
                .values_mut()
                .filter(|entry| entry.info.backend == (BrightnessBackend::DdcCi { bus }));
            match write_res {
                Ok(()) => entries.for_each(|entry| {
                    entry.last_write_at = Some(now);
                    entry.last_refreshed = Some(now);
                }),
                Err(err) if err.is_unavailable() => entries.for_each(|entry| {
                    entry.info.available = false;
                    entry.info.percent = 100;
                    entry.info.backend = BrightnessBackend::Unavailable;
                    entry.last_refreshed = Some(now);
                    notify = true;
                }),
                Err(err) => {
                    tracing::warn!(
                        bus,
                        percent = target_percent,
                        error = %err,
                        "DDC/CI brightness write failed"
                    );
                }
            }
        }
        notify
    }
}
