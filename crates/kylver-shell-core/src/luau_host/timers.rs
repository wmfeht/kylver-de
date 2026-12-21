// SPDX-License-Identifier: MIT

//! Wall-clock and virtual timers, including ownership checks and task cleanup.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kylver_luau::{ExtensionManager, HostError, HostResult, MAX_TIMERS_PER_EXT, TimerSpec};
use serde_json::json;
use tokio::task::JoinHandle as TokioJoinHandle;

use super::runtime::panic_payload_message;
use super::{LOG_TARGET, RealHostBridge};
use crate::surface::{ShellAction, ShellDispatcher};

pub(super) struct ActiveTimer {
    ext_id: String,
    pub(super) handle: TokioJoinHandle<()>,
}

pub(super) struct VirtualTimer {
    ext_id: String,
    topic: String,
    next_due_ms: u64,
    interval_ms: Option<u64>,
}

impl RealHostBridge {
    fn timer_manager(&self) -> Option<Weak<Mutex<ExtensionManager>>> {
        self.extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Advances the deterministic virtual timer clock to `elapsed_ms`, firing every due timer
    /// scheduled through `shell.timer.*` on the attached [`ExtensionManager`].
    ///
    /// Returns the number of timer firings delivered.
    pub fn advance_virtual_timers(&self, elapsed_ms: u64) -> usize {
        if !self.virtual_timers_enabled {
            return 0;
        }
        let now_ms = self
            .virtual_now_ms
            .fetch_max(elapsed_ms, Ordering::SeqCst)
            .max(elapsed_ms);

        let Some(weak_mgr) = self.timer_manager() else {
            return 0;
        };

        let mut fired_total = 0usize;
        // Bounded loop prevents pathological zero-interval loops while allowing chained timers.
        for _ in 0..32 {
            let due = self.due_timers(now_ms);

            if due.is_empty() {
                break;
            }

            fired_total += due
                .into_iter()
                .filter(|(ext_id, id, topic)| {
                    deliver_timer_topic_sync(&weak_mgr, ext_id, topic, id, &self.dispatcher)
                })
                .count();
        }
        fired_total
    }

    fn due_timers(&self, now_ms: u64) -> Vec<(String, String, String)> {
        let mut due: Vec<(String, String, String)> = Vec::new();
        {
            let mut vtimers = self
                .virtual_timers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut to_remove = Vec::new();
            for (timer_id, entry) in vtimers.iter_mut() {
                if entry.next_due_ms > now_ms {
                    continue;
                }

                due.push((entry.ext_id.clone(), timer_id.clone(), entry.topic.clone()));
                if let Some(interval) = entry.interval_ms {
                    let step = interval.max(1);
                    entry.next_due_ms = now_ms.saturating_add(step);
                } else {
                    to_remove.push(timer_id.clone());
                }
            }
            for key in to_remove {
                vtimers.remove(&key);
            }
        }

        due.sort_by(|a, b| a.1.cmp(&b.1));

        due
    }

    fn schedule_virtual(&self, ext_id: &str, clamped: TimerSpec) -> HostResult<String> {
        let mut vtimers = self
            .virtual_timers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let existing_for_ext = vtimers.values().filter(|t| t.ext_id == ext_id).count();
        check_timer_limit(ext_id, existing_for_ext)?;
        let seq = self.next_timer_id.fetch_add(1, Ordering::Relaxed);
        let timer_id = format!("vtimer:{ext_id}:{seq}");
        let now_ms = self.virtual_now_ms.load(Ordering::SeqCst);
        let topic = clamped.topic().to_owned();
        let (delay_ms, interval_ms) = match clamped {
            TimerSpec::AfterMs { delay_ms, .. } => (delay_ms, None),
            TimerSpec::EveryMs { interval_ms, .. } => (interval_ms, Some(interval_ms.max(1))),
            TimerSpec::WallClock { step_ms, .. } => {
                let step = step_ms.max(1);
                let wait = step - now_ms % step;
                (wait, Some(step))
            }
        };
        vtimers.insert(
            timer_id.clone(),
            VirtualTimer {
                ext_id: ext_id.to_owned(),
                topic,
                next_due_ms: now_ms.saturating_add(delay_ms),
                interval_ms,
            },
        );

        Ok(timer_id)
    }

    pub(super) fn schedule_timer(&self, ext_id: &str, spec: TimerSpec) -> HostResult<String> {
        let clamped = spec.clamp_with_warn(ext_id);

        if self.virtual_timers_enabled {
            return self.schedule_virtual(ext_id, clamped);
        }

        let Some(weak_mgr) = self.timer_manager() else {
            // Fall back to ExtensionManager's deterministic internal timer queue when not attached.
            return Err(HostError::Unsupported("timer_schedule".to_owned()));
        };

        let mut timers = self
            .timers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Prune completed one-shot/exited timer tasks before enforcing the per-extension cap.
        timers.retain(|_, t| !t.handle.is_finished());
        let existing_for_ext = timers.values().filter(|t| t.ext_id == ext_id).count();
        check_timer_limit(ext_id, existing_for_ext)?;

        let seq = self.next_timer_id.fetch_add(1, Ordering::Relaxed);
        let timer_id = format!("timer:{ext_id}:{seq}");
        let topic = clamped.topic().to_owned();
        let dispatcher = self.dispatcher.clone();
        let timer_id_clone = timer_id.clone();
        let timers_arc = Arc::clone(&self.timers);

        let ext_id_owned = ext_id.to_owned();
        let join = self.hub.spawn_task(async move {
            let fire = || {
                deliver_timer_topic_async(
                    &weak_mgr,
                    &ext_id_owned,
                    &topic,
                    &timer_id_clone,
                    &dispatcher,
                )
            };
            run_timer(clamped, fire).await;

            let _ = timers_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&timer_id_clone);
        });

        timers.insert(
            timer_id.clone(),
            ActiveTimer {
                ext_id: ext_id.to_owned(),
                handle: join,
            },
        );
        Ok(timer_id)
    }

    pub(super) fn cancel_timer(&self, ext_id: &str, timer_id: &str) -> HostResult<bool> {
        if self.virtual_timers_enabled {
            let mut vtimers = self
                .virtual_timers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            return Ok(remove_owned(&mut vtimers, timer_id, |t| t.ext_id == ext_id).is_some());
        }

        let mut timers = self
            .timers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(removed) = remove_owned(&mut timers, timer_id, |t| t.ext_id == ext_id) {
            removed.handle.abort();
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub(super) fn cancel_timer_all(&self, ext_id: &str) -> HostResult<usize> {
        if self.virtual_timers_enabled {
            let mut vtimers = self
                .virtual_timers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let before = vtimers.len();
            vtimers.retain(|_, t| t.ext_id != ext_id);
            return Ok(before.saturating_sub(vtimers.len()));
        }

        let mut timers = self
            .timers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let doomed: Vec<String> = timers
            .iter()
            .filter(|(_, t)| t.ext_id == ext_id)
            .map(|(k, _)| k.clone())
            .collect();
        let count = doomed.len();
        for key in doomed {
            if let Some(removed) = timers.remove(&key) {
                removed.handle.abort();
            }
        }
        Ok(count)
    }
}

fn remove_owned<T>(
    timers: &mut HashMap<String, T>,
    timer_id: &str,
    owned: impl FnOnce(&T) -> bool,
) -> Option<T> {
    if !owned(timers.get(timer_id)?) {
        return None;
    }
    timers.remove(timer_id)
}

fn check_timer_limit(ext_id: &str, count: usize) -> HostResult<()> {
    if count >= MAX_TIMERS_PER_EXT {
        return Err(HostError::InvalidArgument(format!(
            "extension `{ext_id}` exceeded max timers ({MAX_TIMERS_PER_EXT})"
        )));
    }
    Ok(())
}

async fn run_timer(clamped: TimerSpec, fire: impl Fn() -> bool) {
    match clamped {
        TimerSpec::AfterMs { delay_ms, .. } => {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;

            fire();
        }
        TimerSpec::EveryMs { interval_ms, .. } => {
            run_interval(interval_ms, fire).await;
        }
        TimerSpec::WallClock { step_ms, .. } => {
            run_wall_clock(step_ms, fire).await;
        }
    }
}

fn deliver_timer_topic_sync(
    weak_mgr: &Weak<Mutex<ExtensionManager>>,
    ext_id: &str,
    topic: &str,
    timer_id: &str,
    dispatcher: &ShellDispatcher,
) -> bool {
    let Some(mgr_arc) = weak_mgr.upgrade() else {
        return false;
    };
    let handle = {
        let mgr = mgr_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        mgr.extension_handle(ext_id)
    };
    let Some(handle) = handle else {
        return false;
    };
    let changed = match catch_unwind(AssertUnwindSafe(|| {
        handle.deliver_event(topic, &json!({ "timer_id": timer_id, "topic": topic }))
    })) {
        Ok(val) => val,
        Err(err_payload) => {
            tracing::error!(target: LOG_TARGET,
                extension = ext_id,
                topic,
                timer_id,
                panic = %panic_payload_message(err_payload.as_ref()),
                "isolated panic delivering virtual Luau extension timer event"
            );
            false
        }
    };
    if changed {
        dispatcher.dispatch(ShellAction::RequestRedraw);
    }
    true
}

fn deliver_timer_topic_async(
    weak_mgr: &Weak<Mutex<ExtensionManager>>,
    ext_id: &str,
    topic: &str,
    timer_id: &str,
    dispatcher: &ShellDispatcher,
) -> bool {
    let Some(mgr_arc) = weak_mgr.upgrade() else {
        return false;
    };
    let handle = match mgr_arc.try_lock() {
        Ok(mgr) => mgr.extension_handle(ext_id),
        Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner().extension_handle(ext_id),
        Err(std::sync::TryLockError::WouldBlock) => return true,
    };
    let Some(handle) = handle else {
        return false;
    };
    // Skip overlapping timer ticks while this widget's previous update is still in flight.
    if handle.is_in_flight() {
        tracing::debug!(
            target: LOG_TARGET,
            extension = ext_id,
            topic,
            timer_id,
            "skipping overlapping timer tick while widget update is still in flight"
        );
        return true;
    }
    let disp = dispatcher.clone();
    let payload = json!({ "timer_id": timer_id, "topic": topic });
    let _ = handle.spawn_event_if_idle(topic.to_owned(), payload, move |changed| {
        if changed {
            disp.dispatch(ShellAction::RequestRedraw);
        }
    });
    true
}

async fn run_interval(interval_ms: u64, fire: impl Fn() -> bool) {
    let mut ticker = tokio::time::interval(Duration::from_millis(interval_ms));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let _ = ticker.tick().await;
    loop {
        let _ = ticker.tick().await;
        if !fire() {
            break;
        }
    }
}

async fn run_wall_clock(step_ms: u64, fire: impl Fn() -> bool) {
    let step = step_ms.max(1);
    loop {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        let wait = step - now_ms % step;
        tokio::time::sleep(Duration::from_millis(wait)).await;
        if !fire() {
            break;
        }
    }
}
