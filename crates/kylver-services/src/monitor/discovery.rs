// SPDX-License-Identifier: MIT

use super::*;

struct Binding {
    desc: OutputDescriptor,
    backend: BrightnessBackend,
    sysfs_pct: Option<u32>,
}

impl Binding {
    fn from_sysfs(
        desc: &OutputDescriptor,
        backlight: &BacklightStatus,
        buses: &BTreeMap<String, u32>,
    ) -> Self {
        let use_backlight = desc.internal && backlight.available;
        if use_backlight && let Some(device) = backlight.device.clone() {
            return Self {
                desc: desc.clone(),
                backend: BrightnessBackend::Sysfs { device },
                sysfs_pct: Some(backlight.percent),
            };
        }
        let backend = match buses.get(&desc.connector) {
            Some(&bus) => BrightnessBackend::DdcCi { bus },
            None => BrightnessBackend::Unavailable,
        };
        Self {
            desc: desc.clone(),
            backend,
            sysfs_pct: None,
        }
    }

    fn needs_detection(&self) -> bool {
        !self.desc.internal && matches!(self.backend, BrightnessBackend::Unavailable)
    }

    fn resolve(&mut self, detected: &[DdcDetectedDisplay]) {
        if self.needs_detection()
            && let Some(bus) = match_detected_display_bus(&self.desc, detected)
        {
            self.backend = BrightnessBackend::DdcCi { bus };
        }
    }
}

async fn detect_missing(bindings: &mut [Binding], transport: &dyn DdcTransport) {
    if !bindings.iter().any(Binding::needs_detection) {
        return;
    }
    match transport.detect_displays().await {
        Ok(detected) => {
            for binding in bindings {
                binding.resolve(&detected);
            }
        }
        Err(err) => tracing::debug!(error = %err, "ddcutil detect fallback unavailable"),
    }
}

struct DiscoveryUpdate {
    now: Instant,
    holdoff: Duration,
    ttl: Duration,
    changed: bool,
    to_refresh_ddc: Vec<String>,
}

impl DiscoveryUpdate {
    fn apply(&mut self, guard: &mut ServiceState, binding: Binding) {
        let Some(existing) = guard.entries.get_mut(&binding.desc.connector) else {
            self.insert(guard, binding);
            return;
        };
        self.rebind(existing, binding);
    }

    fn rebind(&mut self, existing: &mut ConnectorEntry, binding: Binding) {
        let conn = binding.desc.connector;
        let backend = binding.backend;
        let sysfs_pct = binding.sysfs_pct;
        let now = self.now;
        let in_holdoff = existing
            .last_write_at
            .is_some_and(|w| now.saturating_duration_since(w) < self.holdoff);
        let backend_changed = existing.info.backend != backend;
        if backend_changed {
            existing.info.backend = backend.clone();
            self.changed = true;
        }
        match backend {
            BrightnessBackend::Sysfs { .. } => {
                if !in_holdoff && let Some(pct) = sysfs_pct {
                    self.record(existing, true, pct);
                }
            }
            BrightnessBackend::DdcCi { .. } => {
                if self.needs_read(existing, backend_changed, in_holdoff) {
                    self.to_refresh_ddc.push(conn);
                }
            }
            BrightnessBackend::Unavailable => self.record(existing, false, 100),
        }
    }

    fn needs_read(
        &self,
        existing: &ConnectorEntry,
        backend_changed: bool,
        in_holdoff: bool,
    ) -> bool {
        let now = self.now;
        let stale = existing
            .last_refreshed
            .is_none_or(|t| now.saturating_duration_since(t) >= self.ttl);
        let needs_read = backend_changed || stale;
        !in_holdoff && needs_read
    }

    fn record(&mut self, entry: &mut ConnectorEntry, available: bool, percent: u32) {
        if entry.info.available != available || entry.info.percent != percent {
            entry.info.available = available;
            entry.info.percent = percent;
            self.changed = true;
        }
        entry.last_refreshed = Some(self.now);
    }

    fn insert(&mut self, guard: &mut ServiceState, binding: Binding) {
        let conn = binding.desc.connector;
        let backend = binding.backend;
        let sysfs_pct = binding.sysfs_pct;
        let now = self.now;
        let entry = match backend {
            BrightnessBackend::Sysfs { device } => ConnectorEntry {
                info: DisplayBrightnessInfo {
                    connector: conn.clone(),
                    available: true,
                    percent: sysfs_pct.unwrap_or(100),
                    backend: BrightnessBackend::Sysfs { device },
                },
                last_refreshed: Some(now),
                last_write_at: None,
                last_enqueued_gen: 0,
            },
            BrightnessBackend::DdcCi { bus } => {
                self.to_refresh_ddc.push(conn.clone());
                ConnectorEntry {
                    info: DisplayBrightnessInfo {
                        connector: conn.clone(),
                        available: false,
                        percent: 100,
                        backend: BrightnessBackend::DdcCi { bus },
                    },
                    last_refreshed: None,
                    last_write_at: None,
                    last_enqueued_gen: 0,
                }
            }
            BrightnessBackend::Unavailable => ConnectorEntry {
                info: DisplayBrightnessInfo::unavailable(conn.clone()),
                last_refreshed: Some(now),
                last_write_at: None,
                last_enqueued_gen: 0,
            },
        };
        guard.entries.insert(conn, entry);
        self.changed = true;
    }
}

impl ServiceState {
    fn tracks_connectors(&self, next: &BTreeSet<String>) -> bool {
        match &self.pending_connector_set {
            Some(pending) => pending == next,
            None => self.discovered && self.connector_set == *next,
        }
    }

    fn update_topology(
        &mut self,
        descriptors: &[OutputDescriptor],
        next_connectors: BTreeSet<String>,
    ) -> bool {
        self.outputs = descriptors.to_vec();
        self.connector_set = next_connectors.clone();
        self.pending_connector_set = None;
        self.discovered = true;

        // Remove disconnected outputs.
        let removed: Vec<String> = self
            .entries
            .keys()
            .filter(|k| !next_connectors.contains(*k))
            .cloned()
            .collect();
        let changed = !removed.is_empty();
        for key in removed {
            self.entries.remove(&key);
        }
        changed
    }
}

impl MonitorBrightnessService {
    fn discovery_current(&self, expected_gen: u64) -> bool {
        self.inner.active.load(Ordering::Acquire)
            && self.inner.discovery_gen.load(Ordering::Acquire) == expected_gen
    }

    /// Notifies the service that `CompositorSnapshot.outputs` changed.
    ///
    /// When connectors are added or removed (and the service is active and not offline), triggers
    /// non-blocking asynchronous re-discovery on the attached Tokio runtime, aborting any stale
    /// in-flight discovery task so out-of-order completions can never overwrite newer topology.
    /// Returns `true` if connector membership changed and re-discovery was scheduled.
    pub fn on_outputs_changed(&self, outputs: &[OutputSummary]) -> bool {
        if !self.inner.active.load(Ordering::Acquire) {
            return false;
        }
        let descriptors: Vec<OutputDescriptor> = outputs
            .iter()
            .filter(|o| !o.name.trim().is_empty())
            .map(OutputDescriptor::from)
            .collect();
        let next_set: BTreeSet<String> = descriptors.iter().map(|d| d.connector.clone()).collect();

        let prev_task = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.offline || !self.inner.active.load(Ordering::Acquire) {
                return false;
            }
            if guard.tracks_connectors(&next_set) {
                guard.outputs = descriptors;
                return false;
            }
            guard.outputs = descriptors.clone();
            let Some(rt) = guard
                .runtime_handle
                .clone()
                .or_else(|| tokio::runtime::Handle::try_current().ok())
            else {
                return false;
            };
            let generation = self.inner.discovery_gen.fetch_add(1, Ordering::AcqRel) + 1;
            guard.pending_connector_set = Some(next_set);
            let prev = guard.discovery_task.take();
            let service = self.clone();
            let handle = rt.spawn(async move {
                let _ = service
                    .discover_and_refresh_descriptors_with_gen(&descriptors, generation)
                    .await;
            });
            guard.discovery_task = Some(handle);
            prev
        };

        if let Some(prev) = prev_task {
            prev.abort();
        }
        true
    }

    /// Discovers sysfs backlight and DDC/CI I2C bus bindings for `outputs` and refreshes any
    /// connectors whose cached value is missing or past TTL (while respecting the post-write
    /// holdoff window).
    pub async fn discover_and_refresh(
        &self,
        outputs: &[OutputSummary],
    ) -> BTreeMap<String, DisplayBrightnessInfo> {
        let descriptors: Vec<OutputDescriptor> = outputs
            .iter()
            .filter(|o| !o.name.trim().is_empty())
            .map(OutputDescriptor::from)
            .collect();
        self.discover_and_refresh_descriptors(&descriptors).await
    }

    /// Descriptor-level helper backing [`Self::discover_and_refresh`].
    pub async fn discover_and_refresh_descriptors(
        &self,
        descriptors: &[OutputDescriptor],
    ) -> BTreeMap<String, DisplayBrightnessInfo> {
        let next_set: BTreeSet<String> = descriptors.iter().map(|d| d.connector.clone()).collect();
        let (generation, prev_task) = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.offline || !self.inner.active.load(Ordering::Acquire) {
                return guard
                    .entries
                    .iter()
                    .map(|(k, v)| (k.clone(), v.info.clone()))
                    .collect();
            }
            let generation = self.inner.discovery_gen.fetch_add(1, Ordering::AcqRel) + 1;
            guard.pending_connector_set = Some(next_set);
            (generation, guard.discovery_task.take())
        };
        if let Some(prev) = prev_task {
            prev.abort();
        }
        self.discover_and_refresh_descriptors_with_gen(descriptors, generation)
            .await
    }

    async fn discover_and_refresh_descriptors_with_gen(
        &self,
        descriptors: &[OutputDescriptor],
        expected_gen: u64,
    ) -> BTreeMap<String, DisplayBrightnessInfo> {
        let (offline, drm_root, backlight_root, transport) = {
            let guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                guard.offline,
                guard.drm_root.clone(),
                guard.backlight_root.clone(),
                Arc::clone(&guard.transport),
            )
        };

        if offline || !self.discovery_current(expected_gen) {
            return self.snapshot();
        }

        // 1. Fast synchronous DRM sysfs + backlight discovery (< 2 ms).
        let sysfs_i2c = discover_connector_i2c_buses_in(&drm_root);
        let sysfs_backlight = read_backlight_status_in(&backlight_root);

        let mut initial_bindings: Vec<_> = descriptors
            .iter()
            .map(|desc| Binding::from_sysfs(desc, &sysfs_backlight, &sysfs_i2c))
            .collect();
        detect_missing(&mut initial_bindings, transport.as_ref()).await;
        let update = self.commit_discovery(descriptors, initial_bindings, expected_gen);
        let Some(update) = update else {
            return self.snapshot();
        };
        if update.changed {
            self.inner.notify_subscribers();
        }
        for conn in update.to_refresh_ddc {
            if !self.discovery_current(expected_gen) {
                break;
            }
            let _ = self.refresh_connector(&conn, false).await;
        }

        self.snapshot()
    }

    fn commit_discovery(
        &self,
        descriptors: &[OutputDescriptor],
        initial_bindings: Vec<Binding>,
        expected_gen: u64,
    ) -> Option<DiscoveryUpdate> {
        let now = Instant::now();
        let next_connectors: BTreeSet<String> =
            descriptors.iter().map(|d| d.connector.clone()).collect();
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.offline || !self.discovery_current(expected_gen) {
            None
        } else {
            let changed = guard.update_topology(descriptors, next_connectors);
            let mut update = DiscoveryUpdate {
                now,
                holdoff: guard.write_holdoff,
                ttl: guard.cache_ttl,
                changed,
                to_refresh_ddc: Vec::new(),
            };
            for binding in initial_bindings {
                update.apply(&mut guard, binding);
            }
            MonitorBrightnessServiceInner::prune_unused_workers_locked(&mut guard);
            Some(update)
        }
    }
}
