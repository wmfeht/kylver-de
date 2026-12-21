// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kylver_services::{
    BrightnessWriteQueue, DEFAULT_BRIGHTNESS_WRITE_DEBOUNCE, DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
    DEFAULT_SYSFS_WRITE_DEBOUNCE, WriteSchedule,
};

const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(350);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::host) enum BrightnessTarget {
    Backlight,
    Ddc(String),
}

type WriteFn = Arc<dyn Fn(&BrightnessTarget, u32) -> Result<(), String> + Send + Sync>;

struct SlotState {
    queue: BrightnessWriteQueue,
    stopping: bool,
    finished: bool,
    latest_gen: u64,
    in_flight_gen: Option<u64>,
    write_completed: bool,
    last_written_at: Option<Instant>,
    last_target: Option<u32>,
    pre_write_value: Option<u32>,
    last_error: Option<String>,
}

impl SlotState {
    fn clear_hold(&mut self) {
        self.write_completed = false;
        self.last_written_at = None;
        self.last_target = None;
        self.pre_write_value = None;
    }

    fn is_idle_without_error(&self) -> bool {
        self.queue.pending().is_none()
            && self.queue.in_flight().is_none()
            && self.last_error.is_none()
    }
}

struct DeviceSlot {
    min_percent: u32,
    state: Mutex<SlotState>,
    cvar: Condvar,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl DeviceSlot {
    fn new(min_interval: Duration, min_percent: u32) -> Self {
        Self {
            min_percent,
            state: Mutex::new(SlotState {
                queue: BrightnessWriteQueue::with_min_percent(min_interval, min_percent),
                stopping: false,
                finished: false,
                latest_gen: 0,
                in_flight_gen: None,
                write_completed: false,
                last_written_at: None,
                last_target: None,
                pre_write_value: None,
                last_error: None,
            }),
            cvar: Condvar::new(),
            handle: Mutex::new(None),
        }
    }

    fn enqueue(&self, percent: u32, observed_percent: Option<u32>) -> bool {
        let clamped = percent.clamp(self.min_percent, 100);
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.finished {
            return false;
        }
        if guard.last_target.is_none() {
            guard.pre_write_value = observed_percent;
        }
        let next_gen = guard.latest_gen + 1;
        guard.last_written_at = Some(Instant::now());
        guard.last_target = Some(clamped);
        guard.write_completed = false;
        guard.last_error = None;
        let changed = guard.queue.enqueue(clamped);
        guard.latest_gen =
            if guard.queue.in_flight() == Some(clamped) && guard.queue.pending().is_none() {
                guard.in_flight_gen.unwrap_or(next_gen)
            } else {
                next_gen
            };
        if changed {
            self.cvar.notify_one();
        }
        true
    }

    fn request_stop(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.stopping = true;
        self.cvar.notify_all();
    }

    fn wait_and_join_until(&self, deadline: Instant) {
        let finished = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while !guard.finished {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (next_guard, _) = self
                    .cvar
                    .wait_timeout(guard, deadline.saturating_duration_since(now))
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard = next_guard;
            }
            guard.finished
        };
        if finished
            && let Some(handle) = self
                .handle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
        {
            let _ = handle.join();
        }
    }

    fn held_percent(&self, observed_percent: u32, now: Instant, holdoff: Duration) -> Option<u32> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.queue.pending().is_some() || guard.queue.in_flight().is_some() {
            return guard.last_target;
        }
        let target = guard.last_target?;
        let written_at = guard.last_written_at?;
        if now.saturating_duration_since(written_at) >= holdoff {
            guard.clear_hold();
            return None;
        }
        if guard.write_completed {
            let matched = observed_percent == target;
            let external_change = guard
                .pre_write_value
                .is_some_and(|pre| observed_percent != pre);
            if matched || external_change {
                guard.clear_hold();
                return None;
            }
        }
        Some(target)
    }

    fn is_holding(&self, now: Instant, holdoff: Duration) -> bool {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.queue.pending().is_some() || guard.queue.in_flight().is_some() {
            return true;
        }
        guard.last_target.is_some()
            && guard
                .last_written_at
                .is_some_and(|at| now.saturating_duration_since(at) < holdoff)
    }

    fn take_error(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last_error
            .take()
    }
}

struct WorkerExitGuard<'a> {
    slot: &'a DeviceSlot,
}

impl Drop for WorkerExitGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self
            .slot
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.finished = true;
        self.slot.cvar.notify_all();
    }
}

struct DispatchGuard<'a> {
    slot: &'a DeviceSlot,
    dispatch_gen: u64,
    completed: bool,
}

impl<'a> DispatchGuard<'a> {
    fn complete(mut self, target: &BrightnessTarget, percent: u32, result: Result<(), String>) {
        self.completed = true;
        let mut guard = self
            .slot
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.in_flight_gen = None;
        let _ = guard.queue.finish_dispatch();
        match result {
            Ok(()) => {
                guard.last_written_at = Some(Instant::now());
                if guard.queue.pending().is_none() && guard.latest_gen == self.dispatch_gen {
                    guard.write_completed = true;
                }
            }
            Err(err) => {
                tracing::warn!(?target, percent, error = %err, "async settings brightness write failed");
                if guard.queue.pending().is_none() && guard.latest_gen == self.dispatch_gen {
                    guard.clear_hold();
                    guard.last_error = Some(err);
                }
            }
        }
    }
}

impl Drop for DispatchGuard<'_> {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        let mut guard = self
            .slot
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.in_flight_gen = None;
        let _ = guard.queue.finish_dispatch();
        if guard.queue.pending().is_none() && guard.latest_gen == self.dispatch_gen {
            guard.clear_hold();
            guard.last_error = Some("Brightness write worker panicked".to_owned());
        }
    }
}

pub(in crate::host) struct BrightnessDispatcher {
    slots: Mutex<BTreeMap<BrightnessTarget, Arc<DeviceSlot>>>,
    write_fn: WriteFn,
    holdoff: Duration,
    shutdown_timeout: Duration,
}

impl BrightnessDispatcher {
    #[must_use]
    pub(in crate::host) fn new(write_fn: WriteFn) -> Self {
        Self {
            slots: Mutex::new(BTreeMap::new()),
            write_fn,
            holdoff: DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
            shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
        }
    }

    #[cfg(test)]
    fn with_timeouts(write_fn: WriteFn, holdoff: Duration, shutdown_timeout: Duration) -> Self {
        Self {
            slots: Mutex::new(BTreeMap::new()),
            write_fn,
            holdoff,
            shutdown_timeout,
        }
    }

    fn get_or_replace_slot(
        &self,
        target: &BrightnessTarget,
        min_interval: Duration,
        min_percent: u32,
    ) -> (Arc<DeviceSlot>, bool) {
        let mut map = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = map.get(target) {
            let is_finished = existing
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .finished;
            if !is_finished {
                return (Arc::clone(existing), false);
            }
        }
        let created = Arc::new(DeviceSlot::new(min_interval, min_percent));
        map.insert(target.clone(), Arc::clone(&created));
        (created, true)
    }

    pub(in crate::host) fn enqueue(
        &self,
        target: BrightnessTarget,
        percent: u32,
        observed_percent: Option<u32>,
    ) -> Result<(), String> {
        let (min_interval, min_percent) = match target {
            BrightnessTarget::Backlight => (DEFAULT_SYSFS_WRITE_DEBOUNCE, 1),
            BrightnessTarget::Ddc(_) => (DEFAULT_BRIGHTNESS_WRITE_DEBOUNCE, 0),
        };
        loop {
            let (slot, spawn) = self.get_or_replace_slot(&target, min_interval, min_percent);
            if !slot.enqueue(percent, observed_percent) {
                continue;
            }
            if spawn {
                self.spawn_device_worker(slot, target)?;
            }
            return Ok(());
        }
    }

    fn spawn_device_worker(
        &self,
        slot: Arc<DeviceSlot>,
        target: BrightnessTarget,
    ) -> Result<(), String> {
        let worker_slot = Arc::clone(&slot);
        let worker_target = target.clone();
        let write_fn = Arc::clone(&self.write_fn);
        let handle = thread::Builder::new()
            .name("kylver-settings-brightness".to_owned())
            .spawn(move || run_device_worker(&worker_slot, &worker_target, &write_fn));
        match handle {
            Ok(join) => {
                *slot
                    .handle
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(join);
                Ok(())
            }
            Err(err) => {
                let msg = format!("failed to spawn settings brightness worker thread: {err}");
                tracing::warn!(error = %err, "failed to spawn settings brightness worker thread");
                {
                    let mut guard = slot
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.finished = true;
                    guard.clear_hold();
                    slot.cvar.notify_all();
                }
                {
                    let mut map = self
                        .slots
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if map.get(&target).is_some_and(|s| Arc::ptr_eq(s, &slot)) {
                        map.remove(&target);
                    }
                }
                Err(msg)
            }
        }
    }

    pub(in crate::host) fn is_holding(&self, target: &BrightnessTarget) -> bool {
        let slot = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(target)
            .cloned();
        slot.is_some_and(|s| s.is_holding(Instant::now(), self.holdoff))
    }

    pub(in crate::host) fn held_percent(
        &self,
        target: &BrightnessTarget,
        observed_percent: u32,
        now: Instant,
    ) -> Option<u32> {
        let slot = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(target)
            .cloned()?;
        slot.held_percent(observed_percent, now, self.holdoff)
    }

    pub(in crate::host) fn take_errors(&self) -> Vec<(BrightnessTarget, String)> {
        let slots: Vec<(BrightnessTarget, Arc<DeviceSlot>)> = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|(k, v)| (k.clone(), Arc::clone(v)))
            .collect();
        let mut out = Vec::new();
        for (target, slot) in slots {
            if let Some(err) = slot.take_error() {
                out.push((target, err));
            }
        }
        out
    }

    pub(in crate::host) fn prune_disconnected(
        &self,
        has_backlight: bool,
        active_ddc: &BTreeSet<String>,
    ) {
        let mut removed = Vec::new();
        {
            let mut map = self
                .slots
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let stale: Vec<BrightnessTarget> = map
                .iter()
                .filter(|(target, slot)| {
                    let connected = match target {
                        BrightnessTarget::Backlight => has_backlight,
                        BrightnessTarget::Ddc(conn) => active_ddc.contains(conn),
                    };
                    !connected
                        && slot
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .is_idle_without_error()
                })
                .map(|(target, _)| target.clone())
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

impl Drop for BrightnessDispatcher {
    fn drop(&mut self) {
        let slots: Vec<Arc<DeviceSlot>> = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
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

fn begin_slot_dispatch(guard: &mut SlotState, now: Instant) -> Option<(u64, u32)> {
    let percent = guard.queue.begin_dispatch(now)?;
    let dispatch_gen = guard.latest_gen;
    guard.in_flight_gen = Some(dispatch_gen);
    Some((dispatch_gen, percent))
}

fn wait_next_dispatch(slot: &DeviceSlot) -> Option<(u64, u32)> {
    let mut guard = slot
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    loop {
        let now = Instant::now();
        match guard.queue.schedule(now) {
            WriteSchedule::Ready => {
                if let Some(next) = begin_slot_dispatch(&mut guard, now) {
                    return Some(next);
                }
            }
            WriteSchedule::Idle if guard.stopping => return None,
            WriteSchedule::Idle | WriteSchedule::InFlight => {
                guard = slot
                    .cvar
                    .wait(guard)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            WriteSchedule::WaitUntil(_) if guard.stopping => {
                // Flush final pending target immediately on shutdown; Drop bounds wait.
                return begin_slot_dispatch(&mut guard, now);
            }
            WriteSchedule::WaitUntil(deadline) => {
                let timeout = deadline.saturating_duration_since(now);
                let (next_guard, _) = slot
                    .cvar
                    .wait_timeout(guard, timeout)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard = next_guard;
            }
        }
    }
}

fn run_device_worker(slot: &DeviceSlot, target: &BrightnessTarget, write_fn: &WriteFn) {
    let _exit_guard = WorkerExitGuard { slot };
    while let Some((dispatch_gen, percent)) = wait_next_dispatch(slot) {
        let guard = DispatchGuard {
            slot,
            dispatch_gen,
            completed: false,
        };
        let result = write_fn(target, percent);
        guard.complete(target, percent, result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    fn dispatcher_is_non_blocking_coalesces_fast_bursts_and_flushes_final_on_drop() {
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(Mutex::new(Vec::<(BrightnessTarget, u32)>::new()));

        let active_w = Arc::clone(&active);
        let max_active_w = Arc::clone(&max_active);
        let calls_w = Arc::clone(&calls);

        let dispatcher = BrightnessDispatcher::new(Arc::new(move |target, pct| {
            let now_active = active_w.fetch_add(1, Ordering::AcqRel) + 1;
            max_active_w.fetch_max(now_active, Ordering::AcqRel);
            if matches!(target, BrightnessTarget::Ddc(_)) {
                thread::sleep(Duration::from_millis(60));
            }
            calls_w
                .lock()
                .expect("calls lock")
                .push((target.clone(), pct));
            active_w.fetch_sub(1, Ordering::AcqRel);
            Ok(())
        }));

        let start = Instant::now();
        for pct in 10..=40 {
            dispatcher
                .enqueue(BrightnessTarget::Ddc("DP-1".to_owned()), pct, Some(5))
                .expect("enqueue");
        }
        assert!(
            start.elapsed() < Duration::from_millis(20),
            "enqueue must never block the UI thread"
        );
        drop(dispatcher);

        let recorded = calls.lock().expect("calls lock").clone();
        assert_eq!(max_active.load(Ordering::Acquire), 1);
        assert!(
            recorded.len() <= 2,
            "expected coalesced writes, got {recorded:?}"
        );
        assert_eq!(
            recorded.last(),
            Some(&(BrightnessTarget::Ddc("DP-1".to_owned()), 40)),
            "final value must always be flushed"
        );
    }

    #[test]
    fn drop_bounds_shutdown_on_multiple_hung_slots() {
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let gate = Arc::new(Mutex::new(release_rx));
        let dispatcher = BrightnessDispatcher::with_timeouts(
            Arc::new(move |_target, _pct| {
                let _ = gate
                    .lock()
                    .expect("gate lock")
                    .recv_timeout(Duration::from_secs(5));
                Ok(())
            }),
            Duration::from_secs(2),
            Duration::from_millis(120),
        );
        dispatcher
            .enqueue(BrightnessTarget::Ddc("DP-1".to_owned()), 50, Some(80))
            .expect("enqueue dp1");
        dispatcher
            .enqueue(BrightnessTarget::Ddc("DP-2".to_owned()), 40, Some(70))
            .expect("enqueue dp2");
        thread::sleep(Duration::from_millis(20));

        let start = Instant::now();
        drop(dispatcher);
        let elapsed = start.elapsed();
        drop(release_tx);
        assert!(
            elapsed < Duration::from_millis(350),
            "shutdown must stay bounded across multiple hung slots, took {elapsed:?}"
        );
    }

    #[test]
    fn write_failure_clears_holdoff_and_records_error() {
        let done = Arc::new(AtomicBool::new(false));
        let done_w = Arc::clone(&done);
        let dispatcher = BrightnessDispatcher::new(Arc::new(move |_target, _pct| {
            done_w.store(true, Ordering::Release);
            Err("i2c bus busy".to_owned())
        }));

        let target = BrightnessTarget::Ddc("DP-1".to_owned());
        dispatcher
            .enqueue(target.clone(), 25, Some(80))
            .expect("enqueue");
        let deadline = Instant::now() + Duration::from_secs(1);
        while !done.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        // Allow DispatchGuard::complete to finish under lock.
        thread::sleep(Duration::from_millis(20));

        assert_eq!(dispatcher.held_percent(&target, 80, Instant::now()), None);
        assert_eq!(
            dispatcher.take_errors(),
            vec![(target, "i2c bus busy".to_owned())]
        );
    }

    #[test]
    fn panic_in_write_fn_recovers_slot_and_allows_subsequent_enqueue() {
        let should_panic = Arc::new(AtomicBool::new(true));
        let should_panic_w = Arc::clone(&should_panic);
        let written = Arc::new(Mutex::new(Vec::<u32>::new()));
        let written_w = Arc::clone(&written);

        let dispatcher = BrightnessDispatcher::new(Arc::new(move |_target, pct| {
            assert!(
                !should_panic_w.swap(false, Ordering::AcqRel),
                "simulated write panic"
            );
            written_w.lock().expect("written lock").push(pct);
            Ok(())
        }));

        let target = BrightnessTarget::Ddc("DP-1".to_owned());
        dispatcher
            .enqueue(target.clone(), 30, Some(80))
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
        assert_eq!(dispatcher.held_percent(&target, 80, Instant::now()), None);

        dispatcher
            .enqueue(target.clone(), 65, Some(80))
            .expect("enqueue recovery");
        drop(dispatcher);
        assert_eq!(*written.lock().expect("written lock"), vec![65]);
    }

    #[test]
    fn clamps_ddc_to_zero_and_backlight_to_one() {
        let recorded = Arc::new(Mutex::new(Vec::<(BrightnessTarget, u32)>::new()));
        let recorded_w = Arc::clone(&recorded);
        let dispatcher = BrightnessDispatcher::new(Arc::new(move |target, pct| {
            recorded_w
                .lock()
                .expect("recorded lock")
                .push((target.clone(), pct));
            Ok(())
        }));

        dispatcher
            .enqueue(BrightnessTarget::Ddc("DP-1".to_owned()), 0, Some(50))
            .expect("enqueue ddc 0");
        dispatcher
            .enqueue(BrightnessTarget::Backlight, 0, Some(50))
            .expect("enqueue backlight 0");
        drop(dispatcher);

        let mut calls = recorded.lock().expect("recorded lock").clone();
        calls.sort();
        assert_eq!(
            calls,
            vec![
                (BrightnessTarget::Backlight, 1),
                (BrightnessTarget::Ddc("DP-1".to_owned()), 0),
            ]
        );
    }

    #[test]
    fn post_write_matching_or_external_readback_clears_hold_while_stale_echo_stays_held() {
        let finished = Arc::new(AtomicBool::new(false));
        let finished_w = Arc::clone(&finished);
        let dispatcher = BrightnessDispatcher::with_timeouts(
            Arc::new(move |_target, _pct| {
                finished_w.store(true, Ordering::Release);
                Ok(())
            }),
            Duration::from_secs(5),
            Duration::from_millis(200),
        );

        let target = BrightnessTarget::Ddc("DP-1".to_owned());
        dispatcher
            .enqueue(target.clone(), 30, Some(80))
            .expect("enqueue");
        let deadline = Instant::now() + Duration::from_secs(1);
        while !finished.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(20));

        // Stale pre-write readback (80) remains suppressed.
        assert_eq!(
            dispatcher.held_percent(&target, 80, Instant::now()),
            Some(30)
        );
        // Hardware key change (35, distinct from pre-write 80) clears hold immediately.
        assert_eq!(dispatcher.held_percent(&target, 35, Instant::now()), None);

        // Matching echo (45) also clears hold cleanly.
        dispatcher
            .enqueue(target.clone(), 45, Some(35))
            .expect("enqueue second");
        thread::sleep(Duration::from_millis(50));
        assert_eq!(dispatcher.held_percent(&target, 45, Instant::now()), None);
    }

    #[test]
    fn prune_disconnected_removes_idle_slots_only() {
        let dispatcher = BrightnessDispatcher::new(Arc::new(|_, _| Ok(())));
        let dp1 = BrightnessTarget::Ddc("DP-1".to_owned());
        let dp2 = BrightnessTarget::Ddc("DP-2".to_owned());
        dispatcher
            .enqueue(dp1.clone(), 40, Some(60))
            .expect("enqueue dp1");
        dispatcher
            .enqueue(dp2.clone(), 50, Some(60))
            .expect("enqueue dp2");
        thread::sleep(Duration::from_millis(40));

        let mut active = BTreeSet::new();
        active.insert("DP-1".to_owned());
        dispatcher.prune_disconnected(false, &active);

        let keys: Vec<BrightnessTarget> = dispatcher
            .slots
            .lock()
            .expect("slots lock")
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys, vec![dp1]);
    }

    #[test]
    fn enqueue_replaces_finished_slot_and_clears_pending_errors_for_target() {
        let recorded = Arc::new(Mutex::new(Vec::<u32>::new()));
        let recorded_w = Arc::clone(&recorded);
        let dispatcher = BrightnessDispatcher::new(Arc::new(move |_target, pct| {
            recorded_w.lock().expect("recorded lock").push(pct);
            Ok(())
        }));

        let dp1 = BrightnessTarget::Ddc("DP-1".to_owned());
        let dp2 = BrightnessTarget::Ddc("DP-2".to_owned());
        let finished_dp1 = Arc::new(DeviceSlot::new(Duration::from_millis(10), 0));
        {
            let mut guard = finished_dp1.state.lock().expect("state lock");
            guard.finished = true;
            guard.last_error = Some("stale slot error".to_owned());
        }
        let finished_dp2 = Arc::new(DeviceSlot::new(Duration::from_millis(10), 0));
        {
            let mut guard = finished_dp2.state.lock().expect("state lock");
            guard.finished = true;
            guard.last_error = Some("unrelated error".to_owned());
        }
        {
            let mut slots = dispatcher.slots.lock().expect("slots lock");
            slots.insert(dp1.clone(), finished_dp1);
            slots.insert(dp2.clone(), finished_dp2);
        }

        dispatcher
            .enqueue(dp1, 55, Some(80))
            .expect("enqueue replaces finished slot");
        let errors = dispatcher.take_errors();
        drop(dispatcher);

        assert_eq!(errors, vec![(dp2, "unrelated error".to_owned())]);
        assert_eq!(*recorded.lock().expect("recorded lock"), vec![55]);
    }

    #[test]
    fn superseded_write_failure_preserves_newer_hold_and_drops_stale_error() {
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let started_tx = Arc::new(Mutex::new(Some(started_tx)));
        let release_rx = Arc::new(Mutex::new(release_rx));
        let attempt = Arc::new(AtomicUsize::new(0));
        let attempt_w = Arc::clone(&attempt);

        let dispatcher = BrightnessDispatcher::with_timeouts(
            Arc::new(move |_target, _pct| {
                let idx = attempt_w.fetch_add(1, Ordering::AcqRel);
                if idx == 0 {
                    if let Some(tx) = started_tx.lock().expect("started lock").take() {
                        let _ = tx.send(());
                    }
                    let _ = release_rx
                        .lock()
                        .expect("release lock")
                        .recv_timeout(Duration::from_secs(2));
                    return Err("superseded failure".to_owned());
                }
                Ok(())
            }),
            Duration::from_secs(5),
            Duration::from_millis(500),
        );

        let target = BrightnessTarget::Ddc("DP-1".to_owned());
        dispatcher
            .enqueue(target.clone(), 20, Some(80))
            .expect("first enqueue");
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("first write started");

        // Enqueue a newer target while the first write is still in flight.
        dispatcher
            .enqueue(target.clone(), 65, Some(80))
            .expect("second enqueue");
        let _ = release_tx.send(());

        let deadline = Instant::now() + Duration::from_secs(1);
        while attempt.load(Ordering::Acquire) < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(20));

        assert!(
            dispatcher.take_errors().is_empty(),
            "superseded write failure must not emit an error"
        );
        assert_eq!(
            dispatcher.held_percent(&target, 80, Instant::now()),
            Some(65),
            "newer valid hold must remain active after superseded failure"
        );
    }

    #[test]
    fn enqueue_clears_active_slot_error_only_for_matching_target() {
        let should_fail = Arc::new(AtomicBool::new(true));
        let should_fail_w = Arc::clone(&should_fail);
        let dispatcher = BrightnessDispatcher::new(Arc::new(move |target, _pct| {
            if should_fail_w.load(Ordering::Acquire) {
                return Err(match target {
                    BrightnessTarget::Ddc(conn) => format!("{conn} failed"),
                    BrightnessTarget::Backlight => "backlight failed".to_owned(),
                });
            }
            Ok(())
        }));

        let dp1 = BrightnessTarget::Ddc("DP-1".to_owned());
        let dp2 = BrightnessTarget::Ddc("DP-2".to_owned());
        dispatcher
            .enqueue(dp1.clone(), 40, Some(80))
            .expect("enqueue dp1 fail");
        dispatcher
            .enqueue(dp2.clone(), 50, Some(80))
            .expect("enqueue dp2 fail");

        let deadline = Instant::now() + Duration::from_secs(1);
        let both_failed = loop {
            let ready = {
                let slots = dispatcher.slots.lock().expect("slots lock");
                [&dp1, &dp2].into_iter().all(|target| {
                    slots.get(target).is_some_and(|slot| {
                        slot.state.lock().expect("state lock").last_error.is_some()
                    })
                })
            };
            if ready {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            thread::sleep(Duration::from_millis(5));
        };
        assert!(
            both_failed,
            "expected initial writes to populate last_error on both slots"
        );

        should_fail.store(false, Ordering::Release);
        dispatcher
            .enqueue(dp1, 60, Some(80))
            .expect("enqueue dp1 retry");
        let remaining = dispatcher.take_errors();
        assert_eq!(remaining, vec![(dp2, "DP-2 failed".to_owned())]);
    }
}
