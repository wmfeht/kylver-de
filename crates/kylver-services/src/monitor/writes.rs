// SPDX-License-Identifier: MIT

use super::*;

struct FinishDispatchGuard {
    queue: Arc<Mutex<DeviceQueue>>,
}

impl Drop for FinishDispatchGuard {
    fn drop(&mut self) {
        let mut dq = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        dq.in_flight_gen = None;
        dq.inner.finish_dispatch();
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

struct DeviceWriteRequest {
    key: WriteDeviceKey,
    target: WorkerTarget,
    min_interval: Duration,
    min_percent: u32,
    generation: u64,
    percent: u32,
}

struct DeviceWriter {
    target: WorkerTarget,
    queue: Arc<Mutex<DeviceQueue>>,
    notify: Arc<Notify>,
    weak_inner: Weak<MonitorBrightnessServiceInner>,
}

impl MonitorBrightnessService {
    /// Sets brightness for `connector` to `percent` (clamped to `0..=100` for DDC/CI and
    /// `1..=100` for sysfs).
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
        let now = Instant::now();
        let optimistic = self.enqueue_write(connector, percent, now)?;
        self.inner.notify_subscribers();
        Ok(optimistic)
    }

    /// Adjusts brightness for `connector` relatively by `delta_percent` (clamped to `0..=100` for
    /// DDC/CI and `1..=100` for sysfs).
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
        let min_percent = match current.backend {
            BrightnessBackend::DdcCi { .. } => 0,
            BrightnessBackend::Sysfs { .. } => 1,
            BrightnessBackend::Unavailable if !current.available => {
                return Err(format!(
                    "brightness control unavailable for connector `{connector}`"
                ));
            }
            BrightnessBackend::Unavailable => 1,
        };
        let next = i32::try_from(current.percent)
            .unwrap_or(100)
            .saturating_add(delta_percent)
            .clamp(min_percent, 100);
        self.set_brightness(
            connector,
            u32::try_from(next).unwrap_or(u32::try_from(min_percent).unwrap_or(0)),
        )
    }

    fn enqueue_write(
        &self,
        connector: &str,
        percent: u32,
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
        let (key, target, min_interval, min_percent) = match &entry.info.backend {
            BrightnessBackend::Sysfs { device } => {
                let device = device.clone();
                (
                    WriteDeviceKey::Sysfs(device.clone()),
                    WorkerTarget::Sysfs {
                        backlight_root,
                        device,
                    },
                    guard.sysfs_write_debounce,
                    1,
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
                    0,
                )
            }
            BrightnessBackend::Unavailable => {
                return Err(format!(
                    "brightness control unavailable for connector `{connector}`"
                ));
            }
        };

        let clamped = percent.clamp(min_percent, 100);
        let generation = self.inner.write_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let effective_gen = Self::enqueue_device_write_locked(
            &self.inner,
            &mut guard,
            DeviceWriteRequest {
                key,
                target,
                min_interval,
                min_percent,
                generation,
                percent: clamped,
            },
        );
        let entry = guard
            .entries
            .get_mut(connector)
            .expect("connector entry validated above");
        entry.info.available = true;
        entry.info.percent = clamped;
        entry.last_write_at = Some(now);
        entry.last_refreshed = Some(now);
        entry.last_enqueued_gen = effective_gen;
        Ok(entry.info.clone())
    }

    fn enqueue_device_write_locked(
        inner: &Arc<MonitorBrightnessServiceInner>,
        guard: &mut ServiceState,
        req: DeviceWriteRequest,
    ) -> u64 {
        let DeviceWriteRequest {
            key,
            target,
            min_interval,
            min_percent,
            generation,
            percent,
        } = req;
        if let Some(worker) = guard.workers.get(&key)
            && !worker.handle.is_finished()
        {
            let (changed, effective_gen) = {
                let mut dq = worker
                    .queue
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let changed = dq.inner.enqueue(percent);
                // Re-selecting the in-flight target clears pending, so preserve the active
                // write generation so a failure still reconciles back to hardware state.
                let effective_gen =
                    if dq.inner.in_flight() == Some(percent) && dq.inner.pending().is_none() {
                        dq.in_flight_gen.unwrap_or(generation)
                    } else {
                        generation
                    };
                dq.latest_gen = effective_gen;
                (changed, effective_gen)
            };
            if changed {
                worker.notify.notify_one();
            }
            return effective_gen;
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
            return generation;
        };

        let mut initial_queue = BrightnessWriteQueue::with_min_percent(min_interval, min_percent);
        let _ = initial_queue.enqueue(percent);
        let queue = Arc::new(Mutex::new(DeviceQueue {
            inner: initial_queue,
            latest_gen: generation,
            in_flight_gen: None,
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
        generation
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
        q.in_flight_gen = Some(dispatch_gen);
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
        let Some((dispatch_gen, target_percent, _finish_guard)) = self.begin_dispatch() else {
            return false;
        };
        let write_res = transport.set_brightness(bus, target_percent).await;
        let (stop, notify, stale_connectors) =
            service_inner.finish_ddc_write(bus, dispatch_gen, target_percent, write_res);
        drop(_finish_guard);
        drop(bus_guard);
        if notify {
            service_inner.notify_subscribers();
        }
        if !stale_connectors.is_empty() {
            let service = MonitorBrightnessService {
                inner: Arc::clone(service_inner),
            };
            let _ = service.request_connectors_refresh(stale_connectors);
        }
        stop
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

impl MonitorBrightnessService {
    fn request_connectors_refresh(&self, connectors: Vec<String>) -> bool {
        if connectors.is_empty() || !self.inner.active.load(Ordering::Acquire) {
            return false;
        }
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.offline || !self.inner.active.load(Ordering::Acquire) {
            return false;
        }
        let to_refresh: Vec<String> = connectors
            .into_iter()
            .filter(|conn| {
                !guard.in_flight_refreshes.contains(conn)
                    && guard.entries.get(conn).is_some_and(|e| {
                        !matches!(e.info.backend, BrightnessBackend::Unavailable)
                            && e.last_write_at.is_none()
                    })
            })
            .collect();
        if to_refresh.is_empty() {
            return false;
        }
        let Some(rt) = guard
            .runtime_handle
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
        else {
            return false;
        };
        for conn in &to_refresh {
            guard.in_flight_refreshes.insert(conn.clone());
        }
        self.spawn_refresh_connectors_locked(&mut guard, to_refresh, rt);
        true
    }
}

impl MonitorBrightnessServiceInner {
    fn finish_ddc_write(
        &self,
        bus: u32,
        dispatch_gen: u64,
        target_percent: u32,
        write_res: Result<(), DdcError>,
    ) -> (bool, bool, Vec<String>) {
        let now = Instant::now();
        let mut stop = false;
        let mut notify = false;
        let mut stale_connectors = Vec::new();
        {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match write_res {
                Ok(()) => {
                    for entry in st
                        .entries
                        .values_mut()
                        .filter(|entry| entry.info.backend == (BrightnessBackend::DdcCi { bus }))
                    {
                        entry.last_write_at = Some(now);
                        entry.last_refreshed = Some(now);
                    }
                }
                Err(err) if err.is_unavailable() => {
                    for entry in st
                        .entries
                        .values_mut()
                        .filter(|entry| entry.info.backend == (BrightnessBackend::DdcCi { bus }))
                    {
                        entry.info.available = false;
                        entry.info.percent = 100;
                        entry.info.backend = BrightnessBackend::Unavailable;
                        entry.last_write_at = None;
                        entry.last_refreshed = Some(now);
                        notify = true;
                    }
                    // Detach finished worker without aborting the currently executing task.
                    st.workers.remove(&WriteDeviceKey::DdcBus(bus));
                    st.bus_locks.remove(&bus);
                    stop = true;
                }
                Err(err) => {
                    tracing::warn!(
                        bus,
                        percent = target_percent,
                        error = %err,
                        "DDC/CI brightness write failed"
                    );
                    for (conn, entry) in st.entries.iter_mut().filter(|(_, entry)| {
                        entry.info.backend == (BrightnessBackend::DdcCi { bus })
                    }) {
                        if entry.last_enqueued_gen == dispatch_gen {
                            entry.last_write_at = None;
                            entry.last_refreshed = None;
                            stale_connectors.push(conn.clone());
                        }
                    }
                }
            }
        }
        (stop, notify, stale_connectors)
    }

    pub(super) fn finish_sysfs_write(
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
                entries.for_each(|entry| {
                    // Only reconcile when no newer optimistic write superseded this failed one.
                    if entry.last_enqueued_gen != dispatch_gen {
                        return;
                    }
                    entry.last_write_at = None;
                    if let Some((cur, max)) = fallback_raw {
                        let actual_pct = raw_to_percent(cur, max);
                        if entry.info.percent != actual_pct {
                            entry.info.percent = actual_pct;
                            entry.last_refreshed = Some(now);
                            notify = true;
                        }
                    } else {
                        entry.last_refreshed = None;
                    }
                });
            }
        }
        notify
    }
}
