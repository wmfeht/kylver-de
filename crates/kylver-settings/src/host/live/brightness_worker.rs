// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kylver_services::{
    BrightnessWriteQueue, DEFAULT_BRIGHTNESS_WRITE_DEBOUNCE, DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
    DEFAULT_SYSFS_WRITE_DEBOUNCE, WriteSchedule,
};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::host) enum BrightnessTarget {
    Backlight,
    Ddc(String),
}

type WriteFn = Arc<dyn Fn(&BrightnessTarget, u32) -> Result<(), String> + Send + Sync>;

struct SlotState {
    queue: BrightnessWriteQueue,
    stopping: bool,
    last_written_at: Option<Instant>,
    last_target: Option<u32>,
}

struct DeviceSlot {
    state: Mutex<SlotState>,
    cvar: Condvar,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl DeviceSlot {
    fn new(min_interval: Duration) -> Self {
        Self {
            state: Mutex::new(SlotState {
                queue: BrightnessWriteQueue::new(min_interval),
                stopping: false,
                last_written_at: None,
                last_target: None,
            }),
            cvar: Condvar::new(),
            handle: Mutex::new(None),
        }
    }

    fn enqueue(&self, percent: u32) {
        let clamped = percent.clamp(1, 100);
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.last_written_at = Some(Instant::now());
        guard.last_target = Some(clamped);
        if guard.queue.enqueue(clamped) {
            self.cvar.notify_one();
        }
    }

    fn stop_and_join(&self) {
        {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.stopping = true;
            self.cvar.notify_one();
        }
        if let Some(handle) = self
            .handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = handle.join();
        }
    }

    fn held_percent(&self, now: Instant, holdoff: Duration) -> Option<u32> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.queue.pending().is_some() || guard.queue.in_flight().is_some() {
            return guard.last_target;
        }
        let written_at = guard.last_written_at?;
        if now.saturating_duration_since(written_at) < holdoff {
            guard.last_target
        } else {
            None
        }
    }
}

pub(in crate::host) struct BrightnessDispatcher {
    slots: Mutex<BTreeMap<BrightnessTarget, Arc<DeviceSlot>>>,
    write_fn: WriteFn,
    holdoff: Duration,
}

impl BrightnessDispatcher {
    #[must_use]
    pub(in crate::host) fn new(write_fn: WriteFn) -> Self {
        Self {
            slots: Mutex::new(BTreeMap::new()),
            write_fn,
            holdoff: DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
        }
    }

    pub(in crate::host) fn enqueue(&self, target: BrightnessTarget, percent: u32) {
        let write_fn = Arc::clone(&self.write_fn);
        let min_interval = match target {
            BrightnessTarget::Backlight => DEFAULT_SYSFS_WRITE_DEBOUNCE,
            BrightnessTarget::Ddc(_) => DEFAULT_BRIGHTNESS_WRITE_DEBOUNCE,
        };
        let (slot, spawn) = {
            let mut map = self
                .slots
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = map.get(&target) {
                (Arc::clone(existing), false)
            } else {
                let created = Arc::new(DeviceSlot::new(min_interval));
                map.insert(target.clone(), Arc::clone(&created));
                (created, true)
            }
        };
        slot.enqueue(percent);
        if spawn {
            spawn_device_worker(slot, target, write_fn);
        }
    }

    pub(in crate::host) fn held_percent(
        &self,
        target: &BrightnessTarget,
        now: Instant,
    ) -> Option<u32> {
        let slot = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(target)
            .cloned()?;
        slot.held_percent(now, self.holdoff)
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
        for slot in slots {
            slot.stop_and_join();
        }
    }
}

fn spawn_device_worker(slot: Arc<DeviceSlot>, target: BrightnessTarget, write_fn: WriteFn) {
    let worker_slot = Arc::clone(&slot);
    let handle = thread::Builder::new()
        .name("kylver-settings-brightness".to_owned())
        .spawn(move || run_device_worker(&worker_slot, &target, &write_fn));
    match handle {
        Ok(join) => {
            *slot
                .handle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(join);
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to spawn settings brightness worker thread");
        }
    }
}

fn run_device_worker(slot: &DeviceSlot, target: &BrightnessTarget, write_fn: &WriteFn) {
    loop {
        let next_percent = {
            let mut guard = slot
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            loop {
                let now = Instant::now();
                match guard.queue.schedule(now) {
                    WriteSchedule::Ready => break guard.queue.begin_dispatch(now),
                    WriteSchedule::Idle if guard.stopping => return,
                    WriteSchedule::Idle | WriteSchedule::InFlight => {
                        guard = slot
                            .cvar
                            .wait(guard)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                    }
                    WriteSchedule::WaitUntil(deadline) => {
                        if guard.stopping {
                            // Flush final pending target immediately on shutdown.
                            break guard.queue.begin_dispatch(now);
                        }
                        let timeout = deadline.saturating_duration_since(now);
                        let (next_guard, _) = slot
                            .cvar
                            .wait_timeout(guard, timeout)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard = next_guard;
                    }
                }
            }
        };

        let Some(percent) = next_percent else {
            continue;
        };
        if let Err(err) = write_fn(target, percent) {
            tracing::warn!(?target, percent, error = %err, "async settings brightness write failed");
        }
        let mut guard = slot
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.last_written_at = Some(Instant::now());
        let _ = guard.queue.finish_dispatch();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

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
            dispatcher.enqueue(BrightnessTarget::Ddc("DP-1".to_owned()), pct);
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
}
