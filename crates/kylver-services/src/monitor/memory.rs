// SPDX-License-Identifier: MIT

use super::*;

/// Deterministic in-memory [`DdcTransport`] for unit and integration tests.
///
/// Tracks all `get_brightness` / `set_brightness` calls, optional simulated I2C latency, per-bus
/// maximum concurrency (to assert at most one in-flight command per bus), and injectable errors.
#[derive(Debug, Default)]
pub struct InMemoryDdcTransport {
    state: Mutex<InMemoryDdcState>,
}

#[derive(Debug, Default)]
struct InMemoryDdcState {
    buses: BTreeMap<u32, u32>,
    detected: Vec<DdcDetectedDisplay>,
    get_calls: Vec<u32>,
    set_calls: Vec<(u32, u32)>,
    get_delay: Duration,
    set_delay: Duration,
    detect_delay: Duration,
    active_per_bus: BTreeMap<u32, usize>,
    max_concurrent_per_bus: BTreeMap<u32, usize>,
    forced_error: Option<DdcError>,
    forced_set_error: Option<DdcError>,
}

impl InMemoryDdcTransport {
    /// Creates an empty [`InMemoryDdcTransport`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Seeds an I2C `bus` with an initial brightness `percent` (`0..=100`).
    #[must_use]
    pub fn with_bus(self, bus: u32, percent: u32) -> Self {
        self.set_bus_value(bus, percent);
        self
    }

    /// Configures fallback `ddcutil detect --terse` entries returned by [`Self::detect_displays`].
    #[must_use]
    pub fn with_detected(self, detected: Vec<DdcDetectedDisplay>) -> Self {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .detected = detected;
        self
    }

    /// Configures artificial latency applied to each [`Self::set_brightness`] call.
    #[must_use]
    pub fn with_set_delay(self, delay: Duration) -> Self {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_delay = delay;
        self
    }

    /// Configures artificial latency applied to each [`Self::get_brightness`] call.
    #[must_use]
    pub fn with_get_delay(self, delay: Duration) -> Self {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_delay = delay;
        self
    }

    /// Configures artificial latency applied to each [`Self::detect_displays`] call.
    #[must_use]
    pub fn with_detect_delay(self, delay: Duration) -> Self {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .detect_delay = delay;
        self
    }

    /// Forces every transport method to fail with `error`.
    #[must_use]
    pub fn with_error(self, error: DdcError) -> Self {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .forced_error = Some(error);
        self
    }

    pub fn set_forced_set_error(&self, error: Option<DdcError>) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .forced_set_error = error;
    }

    /// Sets or updates the simulated brightness reading for `bus` directly (useful to simulate a
    /// stale or externally changed hardware register).
    pub fn set_bus_value(&self, bus: u32, percent: u32) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .buses
            .insert(bus, percent.min(100));
    }

    /// Returns the current simulated brightness stored for `bus`, if any.
    #[must_use]
    pub fn brightness_for_bus(&self, bus: u32) -> Option<u32> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .buses
            .get(&bus)
            .copied()
    }

    /// Returns all recorded `(bus, percent)` write calls in execution order.
    #[must_use]
    pub fn set_calls(&self) -> Vec<(u32, u32)> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_calls
            .clone()
    }

    /// Returns all recorded `bus` read calls in execution order.
    #[must_use]
    pub fn get_calls(&self) -> Vec<u32> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_calls
            .clone()
    }

    /// Returns the highest simultaneous in-flight I2C command count (reads + writes) observed on
    /// `bus`.
    #[must_use]
    pub fn max_concurrent_for_bus(&self, bus: u32) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .max_concurrent_per_bus
            .get(&bus)
            .copied()
            .unwrap_or(0)
    }
}

enum BusOperation {
    Read(u32),
    Write(u32),
}

impl InMemoryDdcTransport {
    async fn simulate_io(&self, operation: BusOperation) -> Option<DdcError> {
        let bus = match operation {
            BusOperation::Read(bus) | BusOperation::Write(bus) => bus,
        };
        let (delay, forced_error) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let active = guard.active_per_bus.entry(bus).or_insert(0);
            *active += 1;
            let current_active = *active;
            let peak = guard.max_concurrent_per_bus.entry(bus).or_insert(0);
            if current_active > *peak {
                *peak = current_active;
            }
            match operation {
                BusOperation::Read(_) => {
                    guard.get_calls.push(bus);
                    (guard.get_delay, guard.forced_error.clone())
                }
                BusOperation::Write(_) => (
                    guard.set_delay,
                    guard
                        .forced_set_error
                        .clone()
                        .or_else(|| guard.forced_error.clone()),
                ),
            }
        };
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        forced_error
    }

    fn finish_io(&self, bus: u32) -> std::sync::MutexGuard<'_, InMemoryDdcState> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(active) = guard.active_per_bus.get_mut(&bus) {
            *active = active.saturating_sub(1);
        }
        guard
    }
}

impl DdcTransport for InMemoryDdcTransport {
    fn get_brightness(&self, bus: u32) -> DdcFuture<'_, Result<u32, DdcError>> {
        Box::pin(async move {
            let forced_error = self.simulate_io(BusOperation::Read(bus)).await;
            let guard = self.finish_io(bus);
            if let Some(err) = forced_error {
                return Err(err);
            }
            guard
                .buses
                .get(&bus)
                .copied()
                .ok_or_else(|| DdcError::CommandFailed(format!("no display on bus {bus}")))
        })
    }

    fn set_brightness(&self, bus: u32, percent: u32) -> DdcFuture<'_, Result<(), DdcError>> {
        Box::pin(async move {
            let clamped = percent.min(100);
            let forced_error = self.simulate_io(BusOperation::Write(bus)).await;
            let mut guard = self.finish_io(bus);
            if let Some(err) = forced_error {
                return Err(err);
            }
            guard.set_calls.push((bus, clamped));
            guard.buses.insert(bus, clamped);
            Ok(())
        })
    }

    fn detect_displays(&self) -> DdcFuture<'_, Result<Vec<DdcDetectedDisplay>, DdcError>> {
        Box::pin(async move {
            let delay = {
                self.state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .detect_delay
            };
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(err) = guard.forced_error.clone() {
                return Err(err);
            }
            Ok(guard.detected.clone())
        })
    }
}
