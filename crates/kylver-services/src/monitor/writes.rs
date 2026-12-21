// SPDX-License-Identifier: MIT

use super::*;

struct FinishDispatchGuard {
    queue: Arc<Mutex<DeviceQueue>>,
}

impl Drop for FinishDispatchGuard {
    fn drop(&mut self) {
        self.queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .inner
            .finish_dispatch();
    }
}

enum WorkerTarget {
    DdcCi {
        transport: Arc<dyn DdcTransport>,
        bus: u32,
        bus_lock: Arc<AsyncMutex<()>>,
    },
    Sysfs {
        backlight_root: PathBuf,
        device: String,
    },
}

struct DeviceWriter {
    target: WorkerTarget,
    queue: Arc<Mutex<DeviceQueue>>,
    notify: Arc<Notify>,
    weak_inner: Weak<MonitorBrightnessServiceInner>,
}

impl MonitorBrightnessService {
    /// Sets brightness for `connector` to `percent` (clamped to `1..=100`).
    ///
    /// Updates cached brightness optimistically, sets the post-write holdoff immediately, and
    /// enqueues the target on the per-device async coalescing/throttled writer (at most one write
    /// in flight per device; never blocks the caller thread).
    ///
    /// # Errors
    /// Returns an error if `connector` is unknown or its backend is
    /// [`BrightnessBackend::Unavailable`].
    pub fn set_brightness(
        &self,
        connector: &str,
        percent: u32,
    ) -> Result<DisplayBrightnessInfo, String> {
        let clamped = percent.clamp(1, 100);
        let now = Instant::now();
        let optimistic = self.enqueue_write(connector, clamped, now)?;
        self.inner.notify_subscribers();
        Ok(optimistic)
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

    fn enqueue_write(
        &self,
        connector: &str,
        clamped: u32,
        now: Instant,
    ) -> Result<DisplayBrightnessInfo, String> {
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
        let (key, target, min_interval) = match &entry.info.backend {
            BrightnessBackend::Sysfs { device } => {
                let device = device.clone();
                (
                    WriteDeviceKey::Sysfs(device.clone()),
                    WorkerTarget::Sysfs {
                        backlight_root,
                        device,
                    },
                    guard.write_debounce.min(DEFAULT_SYSFS_WRITE_DEBOUNCE),
                )
            }
            BrightnessBackend::DdcCi { bus } => {
                let bus = *bus;
                let transport = Arc::clone(&guard.transport);
                let bus_lock = MonitorBrightnessServiceInner::bus_lock_locked(&mut guard, bus);
                (
                    WriteDeviceKey::DdcBus(bus),
                    WorkerTarget::DdcCi {
                        transport,
                        bus,
                        bus_lock,
                    },
                    guard.write_debounce,
                )
            }
            BrightnessBackend::Unavailable => {
                return Err(format!(
                    "brightness control unavailable for connector `{connector}`"
                ));
            }
        };

        let generation = self.inner.write_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let entry = guard
            .entries
            .get_mut(connector)
            .expect("connector entry validated above");
        entry.info.available = true;
        entry.info.percent = clamped;
        entry.last_write_at = Some(now);
        entry.last_refreshed = Some(now);
        entry.last_enqueued_gen = generation;
        let optimistic = entry.info.clone();

        Self::enqueue_device_write_locked(
            &self.inner,
            &mut guard,
            key,
            target,
            min_interval,
            generation,
            clamped,
        );
        Ok(optimistic)
    }

    fn enqueue_device_write_locked(
        inner: &Arc<MonitorBrightnessServiceInner>,
        guard: &mut ServiceState,
        key: WriteDeviceKey,
        target: WorkerTarget,
        min_interval: Duration,
        generation: u64,
        percent: u32,
    ) {
        if let Some(worker) = guard.workers.get(&key)
            && !worker.handle.is_finished()
        {
            let changed = {
                let mut dq = worker
                    .queue
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                dq.latest_gen = generation;
                dq.inner.enqueue(percent)
            };
            if changed {
                worker.notify.notify_one();
            }
            return;
        }

        let Some(rt) = guard
            .runtime_handle
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
        else {
            tracing::warn!(
                ?key,
                percent,
                "cannot spawn brightness write worker without a Tokio runtime handle"
            );
            return;
        };

        let mut initial_queue = BrightnessWriteQueue::new(min_interval);
        let _ = initial_queue.enqueue(percent);
        let queue = Arc::new(Mutex::new(DeviceQueue {
            inner: initial_queue,
            latest_gen: generation,
        }));
        let notify = Arc::new(Notify::new());
        let writer = DeviceWriter {
            target,
            queue: Arc::clone(&queue),
            notify: Arc::clone(&notify),
            weak_inner: Arc::downgrade(inner),
        };
        let handle = rt.spawn(writer.run());
        guard.workers.insert(
            key,
            DeviceWorker {
                queue,
                notify,
                handle,
            },
        );
    }
}

impl DeviceWriter {
    async fn run(self) {
        loop {
            if !self.wait_until_ready().await {
                break;
            }
            let Some(service_inner) = self.weak_inner.upgrade() else {
                break;
            };
            if !service_inner.active.load(Ordering::Acquire) {
                break;
            }

            let stop = match &self.target {
                WorkerTarget::DdcCi {
                    transport,
                    bus,
                    bus_lock,
                } => {
                    self.execute_ddc_write(&service_inner, transport, *bus, bus_lock)
                        .await
                }
                WorkerTarget::Sysfs {
                    backlight_root,
                    device,
                } => {
                    self.execute_sysfs_write(&service_inner, backlight_root, device)
                        .await
                }
            };
            if stop {
                break;
            }
        }
    }

    async fn wait_until_ready(&self) -> bool {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let Some(service_inner) = self.weak_inner.upgrade() else {
                return false;
            };
            if !service_inner.active.load(Ordering::Acquire) {
                return false;
            }
            let stop_notified = service_inner.stop_notify.notified();
            tokio::pin!(stop_notified);
            stop_notified.as_mut().enable();
            if !service_inner.active.load(Ordering::Acquire) {
                return false;
            }

            let schedule = self
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .inner
                .schedule(Instant::now());
            match schedule {
                WriteSchedule::Ready => return true,
                WriteSchedule::Idle | WriteSchedule::InFlight => {
                    tokio::select! {
                        () = &mut notified => {}
                        () = &mut stop_notified => return false,
                    }
                }
                WriteSchedule::WaitUntil(deadline) => {
                    let sleep = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline));
                    tokio::pin!(sleep);
                    tokio::select! {
                        () = &mut sleep => {}
                        () = &mut stop_notified => return false,
                    }
                }
            }
        }
    }

    fn begin_dispatch(&self) -> Option<(u64, u32, FinishDispatchGuard)> {
        let mut q = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target_percent = q.inner.begin_dispatch(Instant::now())?;
        let dispatch_gen = q.latest_gen;
        Some((
            dispatch_gen,
            target_percent,
            FinishDispatchGuard {
                queue: Arc::clone(&self.queue),
            },
        ))
    }

    async fn execute_ddc_write(
        &self,
        service_inner: &Arc<MonitorBrightnessServiceInner>,
        transport: &Arc<dyn DdcTransport>,
        bus: u32,
        bus_lock: &Arc<AsyncMutex<()>>,
    ) -> bool {
        // Serialize all DDC/CI reads and writes on the same physical I2C bus and pull the
        // newest pending target after acquiring the lock so updates queued during a read coalesce.
        let bus_guard = bus_lock.lock().await;
        if !service_inner.active.load(Ordering::Acquire) {
            return true;
        }
        let Some((_dispatch_gen, target_percent, _finish_guard)) = self.begin_dispatch() else {
            return false;
        };
        let write_res = transport.set_brightness(bus, target_percent).await;
        let notify = service_inner.finish_ddc_write(bus, target_percent, write_res);
        drop(_finish_guard);
        drop(bus_guard);
        if notify {
            service_inner.notify_subscribers();
            return true;
        }
        false
    }

    async fn execute_sysfs_write(
        &self,
        service_inner: &Arc<MonitorBrightnessServiceInner>,
        backlight_root: &Path,
        device: &str,
    ) -> bool {
        let Some((dispatch_gen, target_percent, _finish_guard)) = self.begin_dispatch() else {
            return false;
        };
        let root = backlight_root.to_owned();
        let dev = device.to_owned();
        let outcome = tokio::task::spawn_blocking(move || {
            let dev_dir = root.join(&dev);
            let res = set_backlight_device_percent_in(&root, &dev, &dev_dir, target_percent);
            let fallback_raw = res
                .is_err()
                .then(|| read_raw_brightness(&dev_dir))
                .flatten();
            (res, fallback_raw)
        })
        .await;

        let notify = match outcome {
            Ok((res, fallback_raw)) => service_inner.finish_sysfs_write(
                device,
                dispatch_gen,
                target_percent,
                res,
                fallback_raw,
            ),
            Err(err) => {
                tracing::warn!(
                    device,
                    percent = target_percent,
                    error = %err,
                    "sysfs brightness worker task failed"
                );
                false
            }
        };
        drop(_finish_guard);
        if notify {
            service_inner.notify_subscribers();
        }
        !service_inner.active.load(Ordering::Acquire)
    }
}

impl MonitorBrightnessServiceInner {
    fn finish_ddc_write(
        &self,
        bus: u32,
        target_percent: u32,
        write_res: Result<(), DdcError>,
    ) -> bool {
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

    fn finish_sysfs_write(
        &self,
        device: &str,
        dispatch_gen: u64,
        target_percent: u32,
        write_res: Result<BacklightStatus, String>,
        fallback_raw: Option<(u64, u64)>,
    ) -> bool {
        let now = Instant::now();
        let mut notify = false;
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entries = st.entries.values_mut().filter(|entry| {
            matches!(&entry.info.backend, BrightnessBackend::Sysfs { device: d } if d == device)
        });
        match write_res {
            Ok(_) => entries.for_each(|entry| {
                entry.last_write_at = Some(now);
                entry.last_refreshed = Some(now);
            }),
            Err(err) => {
                tracing::warn!(
                    device,
                    percent = target_percent,
                    error = %err,
                    "sysfs brightness write failed"
                );
                if let Some((cur, max)) = fallback_raw {
                    let actual_pct = raw_to_percent(cur, max);
                    entries.for_each(|entry| {
                        // Only reconcile when no newer optimistic write superseded this failed one.
                        if entry.last_enqueued_gen == dispatch_gen
                            && entry.info.percent != actual_pct
                        {
                            entry.info.percent = actual_pct;
                            entry.last_refreshed = Some(now);
                            notify = true;
                        }
                    });
                }
            }
        }
        notify
    }
}
