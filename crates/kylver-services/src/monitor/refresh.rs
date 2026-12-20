// SPDX-License-Identifier: MIT

use super::*;

enum RefreshPlan<'a> {
    Cached(DisplayBrightnessInfo),
    Sysfs {
        backlight_root: PathBuf,
        device: String,
    },
    DdcCi(DdcRead<'a>),
}

struct DdcRead<'a> {
    bus: u32,
    connector: &'a str,
    force: bool,
    transport: Arc<dyn DdcTransport>,
    bus_lock: Arc<AsyncMutex<()>>,
    started_at: Instant,
}

impl DdcRead<'_> {
    fn superseded(&self, entry: &ConnectorEntry, now: Instant, holdoff: Duration) -> bool {
        entry
            .last_write_at
            .is_some_and(|w| w >= self.started_at || now.saturating_duration_since(w) < holdoff)
    }

    fn cached(&self, guard: &ServiceState, entry: &ConnectorEntry, now: Instant) -> bool {
        if entry.info.backend != (BrightnessBackend::DdcCi { bus: self.bus }) {
            return true;
        }
        if self.superseded(entry, now, guard.write_holdoff) {
            return true;
        }
        !self.force
            && entry.last_refreshed.is_some_and(|t| {
                t >= self.started_at || now.saturating_duration_since(t) < guard.cache_ttl
            })
    }

    fn apply(
        &self,
        entry: &mut ConnectorEntry,
        read_result: Result<u32, DdcError>,
        done_at: Instant,
    ) -> (bool, bool) {
        let bus = self.bus;
        let connector = self.connector;
        let (changed, prune_workers) = match read_result {
            Ok(pct) => (entry.record_percent(pct.min(100)), false),
            Err(err) if err.is_unavailable() => (entry.disable_ddc(), true),
            Err(err) => {
                tracing::debug!(
                    connector,
                    bus,
                    error = %err,
                    "transient DDC/CI brightness read failure"
                );
                (false, false)
            }
        };
        entry.last_refreshed = Some(done_at);
        (changed, prune_workers)
    }
}

impl ConnectorEntry {
    fn record_percent(&mut self, percent: u32) -> bool {
        if !self.info.available || self.info.percent != percent {
            self.info.available = true;
            self.info.percent = percent;
            return true;
        }
        false
    }

    fn disable_ddc(&mut self) -> bool {
        if self.info.available || self.info.backend != BrightnessBackend::Unavailable {
            self.info.available = false;
            self.info.percent = 100;
            self.info.backend = BrightnessBackend::Unavailable;
            return true;
        }
        false
    }
}

impl MonitorBrightnessService {
    /// Refreshes cached brightness for all tracked connectors (skipping connectors inside their
    /// 1.5 s post-write holdoff window, and skipping fresh entries within the 30 s TTL unless
    /// `force` is `true`).
    pub async fn refresh_all(&self, force: bool) -> BTreeMap<String, DisplayBrightnessInfo> {
        let connectors: Vec<String> = {
            let guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.offline {
                return guard
                    .entries
                    .iter()
                    .map(|(k, v)| (k.clone(), v.info.clone()))
                    .collect();
            }
            guard.entries.keys().cloned().collect()
        };
        for connector in connectors {
            let _ = self.refresh_connector(&connector, force).await;
        }
        self.snapshot()
    }

    /// Refreshes brightness for a single `connector`, honoring the 1.5 s post-write readback
    /// holdoff and the 30 s cache TTL (unless `force` is `true`; write holdoff is ALWAYS honored
    /// so stale hardware readbacks never clobber an active slider drag).
    pub async fn refresh_connector(
        &self,
        connector: &str,
        force: bool,
    ) -> Option<DisplayBrightnessInfo> {
        let plan = self.plan_refresh(connector, force)?;
        match plan {
            RefreshPlan::Cached(info) => Some(info),
            RefreshPlan::Sysfs {
                backlight_root,
                device,
            } => self.refresh_sysfs(connector, &backlight_root, &device),
            RefreshPlan::DdcCi(read) => self.refresh_ddc(read).await,
        }
    }

    fn plan_refresh<'a>(&self, connector: &'a str, force: bool) -> Option<RefreshPlan<'a>> {
        let now = Instant::now();
        let plan = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let offline = guard.offline;
            let write_holdoff = guard.write_holdoff;
            let cache_ttl = guard.cache_ttl;
            let backlight_root = guard.backlight_root.clone();
            let transport = Arc::clone(&guard.transport);
            let entry = guard.entries.get(connector)?;
            if offline {
                return Some(RefreshPlan::Cached(entry.info.clone()));
            }
            if entry
                .last_write_at
                .is_some_and(|w| now.saturating_duration_since(w) < write_holdoff)
            {
                return Some(RefreshPlan::Cached(entry.info.clone()));
            }
            if !force
                && entry
                    .last_refreshed
                    .is_some_and(|t| now.saturating_duration_since(t) < cache_ttl)
            {
                return Some(RefreshPlan::Cached(entry.info.clone()));
            }
            match &entry.info.backend {
                BrightnessBackend::Sysfs { device } => RefreshPlan::Sysfs {
                    backlight_root,
                    device: device.clone(),
                },
                BrightnessBackend::DdcCi { bus } => {
                    let bus = *bus;
                    let bus_lock = MonitorBrightnessServiceInner::bus_lock_locked(&mut guard, bus);
                    RefreshPlan::DdcCi(DdcRead {
                        connector,
                        force,
                        bus,
                        transport,
                        bus_lock,
                        started_at: now,
                    })
                }
                BrightnessBackend::Unavailable => RefreshPlan::Cached(entry.info.clone()),
            }
        };
        Some(plan)
    }

    fn refresh_sysfs(
        &self,
        connector: &str,
        backlight_root: &Path,
        device: &str,
    ) -> Option<DisplayBrightnessInfo> {
        let dev_dir = backlight_root.join(device);
        let raw = read_raw_brightness(&dev_dir);
        let done_at = Instant::now();
        let (result, changed) = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let holdoff = guard.write_holdoff;
            let entry = guard.entries.get_mut(connector)?;
            if entry
                .last_write_at
                .is_some_and(|w| done_at.saturating_duration_since(w) < holdoff)
            {
                return Some(entry.info.clone());
            }
            let mut changed = false;
            if let Some((cur, max)) = raw {
                let pct = raw_to_percent(cur, max);
                changed = entry.record_percent(pct);
            } else if entry.info.available {
                entry.info.available = false;
                entry.info.percent = 100;
                changed = true;
            }
            entry.last_refreshed = Some(done_at);
            (entry.info.clone(), changed)
        };
        self.notify_if_changed(changed);
        Some(result)
    }

    fn notify_if_changed(&self, changed: bool) {
        if changed {
            self.inner.notify_subscribers();
        }
    }

    async fn refresh_ddc(&self, read: DdcRead<'_>) -> Option<DisplayBrightnessInfo> {
        let connector = read.connector;
        let bus_guard = read.bus_lock.lock().await;

        // Re-check write holdoff, cache TTL, & connector binding after acquiring the
        // per-bus I2C lock so refreshes queued behind a write or another refresh skip
        // without touching I2C.
        {
            let guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = guard.entries.get(connector)?;
            let recheck_at = Instant::now();
            if guard.offline || !self.inner.active.load(Ordering::Acquire) {
                return Some(entry.info.clone());
            }
            if read.cached(&guard, entry, recheck_at) {
                return Some(entry.info.clone());
            }
        }
        let read_result = read.transport.get_brightness(read.bus).await;

        let (result, changed) = self.finish_read(&read, read_result)?;
        drop(bus_guard);
        self.notify_if_changed(changed);
        Some(result)
    }

    fn finish_read(
        &self,
        read: &DdcRead<'_>,
        read_result: Result<u32, DdcError>,
    ) -> Option<(DisplayBrightnessInfo, bool)> {
        let connector = read.connector;
        let done_at = Instant::now();
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let holdoff = guard.write_holdoff;
        let entry = guard.entries.get_mut(connector)?;
        // Discard readback if a write started while `get_brightness` was in flight or
        // within the post-write holdoff window.
        if read.superseded(entry, done_at, holdoff) {
            return Some((entry.info.clone(), false));
        }
        let (changed, prune_workers) = read.apply(entry, read_result, done_at);
        let info = entry.info.clone();
        if prune_workers {
            MonitorBrightnessServiceInner::prune_unused_workers_locked(&mut guard);
        }
        Some((info, changed))
    }
}
