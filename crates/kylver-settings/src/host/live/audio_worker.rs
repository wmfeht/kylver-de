// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kylver_services::pipewire::clamp_volume;
#[cfg(test)]
use kylver_services::pipewire::volume_to_percent;

use crate::host::audio::{AUDIO_VOLUME_HOLDOFF, AudioTarget};

pub(crate) const DEFAULT_AUDIO_VOLUME_DEBOUNCE: Duration = Duration::from_millis(40);
const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(350);

type WriteFn = Arc<dyn Fn(AudioTarget, f64) -> Result<(), String> + Send + Sync>;

#[cfg(test)]
fn same_percent(a: f64, b: f64) -> bool {
    volume_to_percent(a) == volume_to_percent(b)
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct SlotState {
    pending: Option<f64>,
    in_flight: Option<f64>,
    last_dispatch_at: Option<Instant>,
    stopping: bool,
    finished: bool,
    latest_gen: u64,
    in_flight_gen: Option<u64>,
    write_completed: bool,
    last_written_at: Option<Instant>,
    last_target: Option<f64>,
    pre_write_value: Option<f64>,
    last_error: Option<String>,
}

impl SlotState {
    fn new() -> Self {
        Self {
            pending: None,
            in_flight: None,
            last_dispatch_at: None,
            stopping: false,
            finished: false,
            latest_gen: 0,
            in_flight_gen: None,
            write_completed: false,
            last_written_at: None,
            last_target: None,
            pre_write_value: None,
            last_error: None,
        }
    }

    fn clear_hold(&mut self) {
        self.write_completed = false;
        self.last_written_at = None;
        self.last_target = None;
        self.pre_write_value = None;
    }

    fn is_idle_without_error(&self) -> bool {
        self.pending.is_none() && self.in_flight.is_none() && self.last_error.is_none()
    }

    fn begin_dispatch(&mut self, now: Instant) -> Option<(u64, f64)> {
        let volume = self.pending.take()?;
        self.in_flight = Some(volume);
        self.last_dispatch_at = Some(now);
        let dispatch_gen = self.latest_gen;
        self.in_flight_gen = Some(dispatch_gen);
        Some((dispatch_gen, volume))
    }

    fn finish_dispatch(&mut self, dispatch_gen: u64, result: Result<(), String>) {
        self.in_flight = None;
        self.in_flight_gen = None;
        match result {
            Ok(()) => {
                self.last_written_at = Some(Instant::now());
                if self.pending.is_none() && self.latest_gen == dispatch_gen {
                    self.write_completed = true;
                }
            }
            Err(err) => {
                if self.pending.is_none() && self.latest_gen == dispatch_gen {
                    self.clear_hold();
                    self.last_error = Some(err);
                }
            }
        }
    }
}

struct TargetSlot {
    min_interval: Duration,
    state: Mutex<SlotState>,
    cvar: Condvar,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl TargetSlot {
    fn new(min_interval: Duration) -> Self {
        Self {
            min_interval,
            state: Mutex::new(SlotState::new()),
            cvar: Condvar::new(),
            handle: Mutex::new(None),
        }
    }

    fn enqueue(&self, volume: f64, observed_volume: Option<f64>) -> bool {
        let clamped = clamp_volume(volume);
        let mut guard = lock_unpoisoned(&self.state);
        if guard.finished {
            return false;
        }
        if guard.last_target.is_none() {
            guard.pre_write_value = observed_volume;
        }
        guard.last_written_at = Some(Instant::now());
        guard.last_target = Some(clamped);
        guard.write_completed = false;
        guard.last_error = None;

        let matches_in_flight = guard
            .in_flight
            .is_some_and(|vol| (vol - clamped).abs() <= f64::EPSILON);
        let next_gen = guard.latest_gen + 1;
        let changed = if matches_in_flight {
            guard.pending = None;
            guard.latest_gen = guard.in_flight_gen.unwrap_or(next_gen);
            false
        } else {
            let prev = guard.pending.replace(clamped);
            guard.latest_gen = next_gen;
            prev.is_none_or(|vol| (vol - clamped).abs() > f64::EPSILON)
        };
        if changed {
            self.cvar.notify_one();
        }
        true
    }

    fn request_stop(&self) {
        let mut guard = lock_unpoisoned(&self.state);
        guard.stopping = true;
        self.cvar.notify_all();
    }

    fn wait_and_join_until(&self, deadline: Instant) {
        let finished = {
            let mut guard = lock_unpoisoned(&self.state);
            while !guard.finished {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (next, _) = self
                    .cvar
                    .wait_timeout(guard, deadline.saturating_duration_since(now))
                    .unwrap_or_else(PoisonError::into_inner);
                guard = next;
            }
            guard.finished
        };
        if finished && let Some(handle) = lock_unpoisoned(&self.handle).take() {
            let _ = handle.join();
        }
    }

    fn is_holding(&self, now: Instant, holdoff: Duration) -> bool {
        let guard = lock_unpoisoned(&self.state);
        if guard.pending.is_some() || guard.in_flight.is_some() {
            return true;
        }
        if guard.write_completed {
            return false;
        }
        guard.last_target.is_some()
            && guard
                .last_written_at
                .is_some_and(|at| now.saturating_duration_since(at) < holdoff)
    }

    #[cfg(test)]
    fn held_volume(&self, observed_volume: f64, now: Instant, holdoff: Duration) -> Option<f64> {
        let mut guard = lock_unpoisoned(&self.state);
        if guard.pending.is_some() || guard.in_flight.is_some() {
            return guard.last_target;
        }
        let target = guard.last_target?;
        let written_at = guard.last_written_at?;
        if now.saturating_duration_since(written_at) >= holdoff {
            guard.clear_hold();
            return None;
        }
        if guard.write_completed {
            let matched = same_percent(observed_volume, target);
            let external = guard
                .pre_write_value
                .is_some_and(|pre| !same_percent(observed_volume, pre));
            if matched || external {
                guard.clear_hold();
                return None;
            }
        }
        Some(target)
    }

    fn take_error(&self) -> Option<String> {
        lock_unpoisoned(&self.state).last_error.take()
    }
}

struct WorkerExitGuard<'a> {
    slot: &'a TargetSlot,
}

impl Drop for WorkerExitGuard<'_> {
    fn drop(&mut self) {
        let mut guard = lock_unpoisoned(self.state());
        guard.finished = true;
        self.slot.cvar.notify_all();
    }
}

impl WorkerExitGuard<'_> {
    fn state(&self) -> &Mutex<SlotState> {
        &self.slot.state
    }
}

struct DispatchGuard<'a> {
    slot: &'a TargetSlot,
    dispatch_gen: u64,
    completed: bool,
}

impl DispatchGuard<'_> {
    fn complete(mut self, target: AudioTarget, volume: f64, result: Result<(), String>) {
        self.completed = true;
        if let Err(ref err) = result {
            tracing::warn!(?target, volume, error = %err, "async settings audio volume write failed");
        }
        lock_unpoisoned(&self.slot.state).finish_dispatch(self.dispatch_gen, result);
    }
}

impl Drop for DispatchGuard<'_> {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        lock_unpoisoned(&self.slot.state).finish_dispatch(
            self.dispatch_gen,
            Err("Audio volume write worker panicked".to_owned()),
        );
    }
}

pub(in crate::host) struct AudioVolumeDispatcher {
    slots: Mutex<BTreeMap<AudioTarget, Arc<TargetSlot>>>,
    write_fn: WriteFn,
    min_interval: Duration,
    holdoff: Duration,
    shutdown_timeout: Duration,
}

impl AudioVolumeDispatcher {
    #[must_use]
    pub(in crate::host) fn new(write_fn: WriteFn) -> Self {
        Self {
            slots: Mutex::new(BTreeMap::new()),
            write_fn,
            min_interval: DEFAULT_AUDIO_VOLUME_DEBOUNCE,
            holdoff: AUDIO_VOLUME_HOLDOFF,
            shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
        }
    }

    #[cfg(test)]
    fn with_timeouts(
        write_fn: WriteFn,
        min_interval: Duration,
        holdoff: Duration,
        shutdown_timeout: Duration,
    ) -> Self {
        Self {
            slots: Mutex::new(BTreeMap::new()),
            write_fn,
            min_interval,
            holdoff,
            shutdown_timeout,
        }
    }

    fn get_or_replace_slot(&self, target: AudioTarget) -> (Arc<TargetSlot>, bool) {
        let mut map = lock_unpoisoned(&self.slots);
        if let Some(existing) = map.get(&target)
            && !lock_unpoisoned(&existing.state).finished
        {
            return (Arc::clone(existing), false);
        }
        let created = Arc::new(TargetSlot::new(self.min_interval));
        map.insert(target, Arc::clone(&created));
        (created, true)
    }

    pub(in crate::host) fn enqueue(
        &self,
        target: AudioTarget,
        volume: f64,
        observed_volume: Option<f64>,
    ) -> Result<(), String> {
        loop {
            let (slot, spawn) = self.get_or_replace_slot(target);
            if !slot.enqueue(volume, observed_volume) {
                continue;
            }
            if spawn {
                self.spawn_worker(slot, target)?;
            }
            return Ok(());
        }
    }

    fn spawn_worker(&self, slot: Arc<TargetSlot>, target: AudioTarget) -> Result<(), String> {
        let worker_slot = Arc::clone(&slot);
        let write_fn = Arc::clone(&self.write_fn);
        let handle = thread::Builder::new()
            .name("kylver-settings-audio-volume".to_owned())
            .spawn(move || run_worker(&worker_slot, target, &write_fn));
        match handle {
            Ok(join) => {
                *lock_unpoisoned(&slot.handle) = Some(join);
                Ok(())
            }
            Err(err) => {
                let msg = format!("failed to spawn settings audio volume worker thread: {err}");
                tracing::warn!(error = %err, "failed to spawn settings audio volume worker thread");
                let mut guard = lock_unpoisoned(&slot.state);
                guard.finished = true;
                guard.clear_hold();
                drop(guard);
                slot.cvar.notify_all();
                let mut map = lock_unpoisoned(&self.slots);
                if map.get(&target).is_some_and(|s| Arc::ptr_eq(s, &slot)) {
                    map.remove(&target);
                }
                Err(msg)
            }
        }
    }

    pub(in crate::host) fn is_holding(&self, target: AudioTarget) -> bool {
        let slot = lock_unpoisoned(&self.slots).get(&target).cloned();
        slot.is_some_and(|s| s.is_holding(Instant::now(), self.holdoff))
    }

    #[cfg(test)]
    fn held_volume(&self, target: AudioTarget, observed_volume: f64, now: Instant) -> Option<f64> {
        let slot = lock_unpoisoned(&self.slots).get(&target).cloned()?;
        slot.held_volume(observed_volume, now, self.holdoff)
    }

    pub(in crate::host) fn take_errors(&self) -> Vec<(AudioTarget, String)> {
        let slots: Vec<(AudioTarget, Arc<TargetSlot>)> = lock_unpoisoned(&self.slots)
            .iter()
            .map(|(k, v)| (*k, Arc::clone(v)))
            .collect();
        slots
            .into_iter()
            .filter_map(|(target, slot)| slot.take_error().map(|err| (target, err)))
            .collect()
    }

    pub(in crate::host) fn prune_disconnected(
        &self,
        active_devices: &BTreeSet<u32>,
        active_streams: &BTreeSet<u32>,
    ) {
        let mut removed = Vec::new();
        {
            let mut map = lock_unpoisoned(&self.slots);
            let stale: Vec<AudioTarget> = map
                .iter()
                .filter(|(target, slot)| {
                    let connected = match target {
                        AudioTarget::Device(id) => active_devices.contains(id),
                        AudioTarget::Stream(id) => active_streams.contains(id),
                    };
                    !connected && lock_unpoisoned(&slot.state).is_idle_without_error()
                })
                .map(|(target, _)| *target)
                .collect();
            for key in stale {
                if let Some(slot) = map.remove(&key) {
                    removed.push(slot);
                }
            }
        }
        for slot in removed {
            slot.request_stop();
        }
    }
}

impl Drop for AudioVolumeDispatcher {
    fn drop(&mut self) {
        let slots: Vec<Arc<TargetSlot>> = lock_unpoisoned(&self.slots).values().cloned().collect();
        if slots.is_empty() {
            return;
        }
        for slot in &slots {
            slot.request_stop();
        }
        let deadline = Instant::now() + self.shutdown_timeout;
        for slot in slots {
            slot.wait_and_join_until(deadline);
        }
    }
}

fn wait_next_dispatch(slot: &TargetSlot) -> Option<(u64, f64)> {
    let mut guard = lock_unpoisoned(&slot.state);
    loop {
        if guard.in_flight.is_some() {
            guard = slot
                .cvar
                .wait(guard)
                .unwrap_or_else(PoisonError::into_inner);
            continue;
        }
        let Some(_pending) = guard.pending else {
            if guard.stopping {
                return None;
            }
            guard = slot
                .cvar
                .wait(guard)
                .unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        let now = Instant::now();
        let wait_until = guard
            .last_dispatch_at
            .map(|at| at + slot.min_interval)
            .filter(|&deadline| deadline > now && !guard.stopping);
        if let Some(deadline) = wait_until {
            let (next, _) = slot
                .cvar
                .wait_timeout(guard, deadline.saturating_duration_since(now))
                .unwrap_or_else(PoisonError::into_inner);
            guard = next;
            continue;
        }
        return guard.begin_dispatch(now);
    }
}

fn run_worker(slot: &TargetSlot, target: AudioTarget, write_fn: &WriteFn) {
    let _exit = WorkerExitGuard { slot };
    while let Some((dispatch_gen, volume)) = wait_next_dispatch(slot) {
        let guard = DispatchGuard {
            slot,
            dispatch_gen,
            completed: false,
        };
        let result = write_fn(target, volume);
        guard.complete(target, volume, result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    fn dispatcher_is_non_blocking_coalesces_bursts_and_flushes_final_on_drop() {
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(Mutex::new(Vec::<(AudioTarget, f64)>::new()));

        let active_w = Arc::clone(&active);
        let max_active_w = Arc::clone(&max_active);
        let calls_w = Arc::clone(&calls);

        let dispatcher = AudioVolumeDispatcher::new(Arc::new(move |target, vol| {
            let cur = active_w.fetch_add(1, Ordering::AcqRel) + 1;
            max_active_w.fetch_max(cur, Ordering::AcqRel);
            thread::sleep(Duration::from_millis(60));
            lock_unpoisoned(&calls_w).push((target, vol));
            active_w.fetch_sub(1, Ordering::AcqRel);
            Ok(())
        }));

        let start = Instant::now();
        for pct in 10..=85 {
            dispatcher
                .enqueue(AudioTarget::Device(41), f64::from(pct) / 100.0, Some(0.05))
                .expect("enqueue");
        }
        assert!(
            start.elapsed() < Duration::from_millis(20),
            "enqueue must never block the UI thread"
        );
        drop(dispatcher);

        let recorded = lock_unpoisoned(&calls).clone();
        assert_eq!(max_active.load(Ordering::Acquire), 1);
        assert!(
            recorded.len() <= 2,
            "expected coalesced writes, got {recorded:?}"
        );
        assert_eq!(
            recorded.last(),
            Some(&(AudioTarget::Device(41), 0.85)),
            "final volume must always be flushed"
        );
    }

    #[test]
    fn write_failure_clears_hold_and_records_error() {
        let done = Arc::new(AtomicBool::new(false));
        let done_w = Arc::clone(&done);
        let dispatcher = AudioVolumeDispatcher::new(Arc::new(move |_target, _vol| {
            done_w.store(true, Ordering::Release);
            Err("pipewire offline".to_owned())
        }));

        let target = AudioTarget::Stream(61);
        dispatcher
            .enqueue(target, 0.35, Some(0.80))
            .expect("enqueue");
        let deadline = Instant::now() + Duration::from_secs(1);
        while !done.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(20));

        assert_eq!(dispatcher.held_volume(target, 0.80, Instant::now()), None);
        assert_eq!(
            dispatcher.take_errors(),
            vec![(target, "pipewire offline".to_owned())]
        );
    }

    #[test]
    fn stale_echo_stays_held_while_matching_or_external_readback_clears_hold() {
        let finished = Arc::new(AtomicBool::new(false));
        let finished_w = Arc::clone(&finished);
        let dispatcher = AudioVolumeDispatcher::with_timeouts(
            Arc::new(move |_target, _vol| {
                finished_w.store(true, Ordering::Release);
                Ok(())
            }),
            Duration::from_millis(10),
            Duration::from_secs(5),
            Duration::from_millis(200),
        );

        let target = AudioTarget::Device(41);
        dispatcher
            .enqueue(target, 0.30, Some(0.80))
            .expect("enqueue");
        let deadline = Instant::now() + Duration::from_secs(1);
        while !finished.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(20));

        assert_eq!(
            dispatcher.held_volume(target, 0.80, Instant::now()),
            Some(0.30)
        );
        // External volume key change clears hold immediately.
        assert_eq!(dispatcher.held_volume(target, 0.55, Instant::now()), None);

        // Exact matching echo also clears hold cleanly.
        dispatcher
            .enqueue(target, 0.45, Some(0.55))
            .expect("enqueue second");
        thread::sleep(Duration::from_millis(50));
        assert!(
            !dispatcher.is_holding(target),
            "completed write must not remain unconditionally held for full holdoff"
        );
        assert_eq!(dispatcher.held_volume(target, 0.45, Instant::now()), None);
    }

    #[test]
    fn is_holding_is_true_while_in_flight_and_false_after_write_completes() {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let dispatcher = AudioVolumeDispatcher::with_timeouts(
            Arc::new(move |_target, _vol| {
                let _ = started_tx.send(());
                let _ = lock_unpoisoned(&release_rx).recv_timeout(Duration::from_secs(2));
                Ok(())
            }),
            Duration::from_millis(5),
            Duration::from_secs(5),
            Duration::from_millis(200),
        );

        let target = AudioTarget::Device(41);
        dispatcher
            .enqueue(target, 0.30, Some(0.80))
            .expect("enqueue");
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("worker started");
        assert!(dispatcher.is_holding(target));

        release_tx.send(()).expect("release worker");
        let deadline = Instant::now() + Duration::from_secs(1);
        while dispatcher.is_holding(target) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            !dispatcher.is_holding(target),
            "completed write must release unconditional host hold so external changes pass through"
        );
    }

    #[test]
    fn panic_in_write_fn_recovers_slot_and_allows_subsequent_enqueue() {
        let should_panic = Arc::new(AtomicBool::new(true));
        let should_panic_w = Arc::clone(&should_panic);
        let written = Arc::new(Mutex::new(Vec::<f64>::new()));
        let written_w = Arc::clone(&written);

        let dispatcher = AudioVolumeDispatcher::new(Arc::new(move |_target, vol| {
            assert!(
                !should_panic_w.swap(false, Ordering::AcqRel),
                "simulated panic"
            );
            lock_unpoisoned(&written_w).push(vol);
            Ok(())
        }));

        let target = AudioTarget::Device(42);
        dispatcher
            .enqueue(target, 0.30, Some(0.80))
            .expect("enqueue panic");
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut errors = Vec::new();
        while errors.is_empty() && Instant::now() < deadline {
            errors = dispatcher.take_errors();
            if errors.is_empty() {
                thread::sleep(Duration::from_millis(5));
            }
        }
        assert_eq!(errors.len(), 1);
        assert!(errors[0].1.contains("panicked"));

        dispatcher
            .enqueue(target, 0.65, Some(0.80))
            .expect("enqueue recovery");
        drop(dispatcher);
        assert_eq!(*lock_unpoisoned(&written), vec![0.65]);
    }
}
