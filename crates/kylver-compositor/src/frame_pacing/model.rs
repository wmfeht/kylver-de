// SPDX-License-Identifier: MIT

use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet},
    hash::Hash,
    time::{Duration, Instant},
};

pub const NANOS_PER_SEC: u32 = 1_000_000_000;
pub const FIFO_HIDDEN_FALLBACK_INTERVAL: Duration = Duration::from_secs(1);
pub const FIFO_STALL_FALLBACK_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidTimestampError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TargetTimestamp {
    pub tv_sec: u64,
    pub tv_nsec: u32,
}

impl TargetTimestamp {
    pub const fn new(tv_sec: u64, tv_nsec: u32) -> Result<Self, InvalidTimestampError> {
        if tv_nsec >= NANOS_PER_SEC {
            Err(InvalidTimestampError)
        } else {
            Ok(Self { tv_sec, tv_nsec })
        }
    }

    pub const fn from_wire(
        tv_sec_hi: u32,
        tv_sec_lo: u32,
        tv_nsec: u32,
    ) -> Result<Self, InvalidTimestampError> {
        let tv_sec = ((tv_sec_hi as u64) << 32) | (tv_sec_lo as u64);
        Self::new(tv_sec, tv_nsec)
    }

    #[must_use]
    pub const fn from_duration(dur: Duration) -> Self {
        Self {
            tv_sec: dur.as_secs(),
            tv_nsec: dur.subsec_nanos(),
        }
    }

    #[must_use]
    pub const fn to_duration(self) -> Duration {
        Duration::new(self.tv_sec, self.tv_nsec)
    }

    #[must_use]
    pub fn is_due(self, cutoff_clock: Duration) -> bool {
        self <= Self::from_duration(cutoff_clock)
    }

    #[must_use]
    pub fn remaining_until(self, now_clock: Duration) -> Option<Duration> {
        let now_ts = Self::from_duration(now_clock);
        if self <= now_ts {
            return Some(Duration::ZERO);
        }
        Some(self.to_duration().saturating_sub(now_clock))
    }
}

#[must_use]
pub const fn commit_timing_latch_cutoff(
    now_clock: Duration,
    next_fixed_vblank_clock: Option<Duration>,
    may_present_immediately: bool,
) -> Duration {
    if may_present_immediately {
        return now_clock;
    }
    match next_fixed_vblank_clock {
        Some(vblank)
            if vblank.as_secs() > now_clock.as_secs()
                || (vblank.as_secs() == now_clock.as_secs()
                    && vblank.subsec_nanos() > now_clock.subsec_nanos()) =>
        {
            vblank
        }
        _ => now_clock,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FifoClearReason {
    Presented,
    TearingDeadlineElapsed,
    Unmapped,
    OutputUnavailable,
    HiddenFallback,
    StallFallback,
    Superseded,
    SurfaceDestroyed,
}

#[derive(Debug)]
struct ActiveFifoBarrier<C, B> {
    barrier_id: u64,
    client: C,
    barrier: B,
    applied_at: Instant,
    hidden_since: Option<Instant>,
    tearing_clear_at: Option<Instant>,
}

impl<C, B> ActiveFifoBarrier<C, B> {
    fn fallback_deadline(&self, visible: bool) -> Instant {
        let stall_at = self
            .applied_at
            .checked_add(FIFO_STALL_FALLBACK_INTERVAL)
            .unwrap_or(self.applied_at);
        let base = if visible {
            stall_at
        } else {
            let hidden_at = self.hidden_since.unwrap_or(self.applied_at);
            let hide_at = hidden_at
                .checked_add(FIFO_HIDDEN_FALLBACK_INTERVAL)
                .unwrap_or(hidden_at);
            stall_at.min(hide_at)
        };
        match self.tearing_clear_at {
            Some(tearing_at) => base.min(tearing_at),
            None => base,
        }
    }

    fn due_clear_reason(&mut self, now: Instant, visible: bool) -> Option<FifoClearReason> {
        if let Some(tearing_at) = self.tearing_clear_at
            && now >= tearing_at
        {
            return Some(FifoClearReason::TearingDeadlineElapsed);
        }
        if visible {
            self.hidden_since = None;
            return (now.saturating_duration_since(self.applied_at)
                >= FIFO_STALL_FALLBACK_INTERVAL)
                .then_some(FifoClearReason::StallFallback);
        }
        let hidden_at = *self.hidden_since.get_or_insert(now);
        if now.saturating_duration_since(hidden_at) >= FIFO_HIDDEN_FALLBACK_INTERVAL {
            return Some(FifoClearReason::HiddenFallback);
        }
        (now.saturating_duration_since(self.applied_at) >= FIFO_STALL_FALLBACK_INTERVAL)
            .then_some(FifoClearReason::StallFallback)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct TimerHeapKey {
    target: TargetTimestamp,
    seq: u64,
}

#[derive(Debug)]
struct PendingTimerEntry<K, C, B> {
    key: K,
    client: C,
    barrier: B,
    target: TargetTimestamp,
}

#[derive(Debug)]
pub struct FramePacingModel<K, C, B> {
    next_barrier_id: u64,
    next_timer_seq: u64,
    fifo_barriers: HashMap<K, ActiveFifoBarrier<C, B>>,
    timers: HashMap<u64, PendingTimerEntry<K, C, B>>,
    timer_heap: BinaryHeap<Reverse<TimerHeapKey>>,
}

impl<K, C, B> Default for FramePacingModel<K, C, B> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, C, B> FramePacingModel<K, C, B> {
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_barrier_id: 1,
            next_timer_seq: 1,
            fifo_barriers: HashMap::new(),
            timers: HashMap::new(),
            timer_heap: BinaryHeap::new(),
        }
    }

    pub fn allocate_barrier_id(&mut self) -> u64 {
        let id = self.next_barrier_id;
        self.next_barrier_id = self.next_barrier_id.wrapping_add(1).max(1);
        id
    }

    #[must_use]
    pub fn active_fifo_count(&self) -> usize {
        self.fifo_barriers.len()
    }

    #[must_use]
    pub fn pending_timer_count(&self) -> usize {
        self.timers.len()
    }

    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.fifo_barriers.is_empty() && self.timers.is_empty()
    }

    #[cfg(test)]
    #[must_use]
    pub(super) fn timer_heap_len(&self) -> usize {
        self.timer_heap.len()
    }
}

impl<K: Eq + Hash + Clone, C, B> FramePacingModel<K, C, B> {
    #[must_use]
    pub fn active_fifo_barrier_id(&self, key: &K) -> Option<u64> {
        self.fifo_barriers.get(key).map(|entry| entry.barrier_id)
    }

    pub fn activate_fifo_barrier(
        &mut self,
        key: K,
        client: C,
        barrier_id: u64,
        barrier: B,
        now: Instant,
    ) -> Option<(C, B)> {
        let entry = ActiveFifoBarrier {
            barrier_id,
            client,
            barrier,
            applied_at: now,
            hidden_since: None,
            tearing_clear_at: None,
        };
        self.fifo_barriers
            .insert(key, entry)
            .map(|prev| (prev.client, prev.barrier))
    }

    pub fn clear_fifo_for_surface(&mut self, key: &K) -> Option<(C, B)> {
        self.fifo_barriers
            .remove(key)
            .map(|entry| (entry.client, entry.barrier))
    }

    pub fn clear_all_fifo(&mut self) -> Vec<(C, B)> {
        self.fifo_barriers
            .drain()
            .map(|(_, entry)| (entry.client, entry.barrier))
            .collect()
    }

    pub fn clear_fifo_presented(
        &mut self,
        presented: &[(K, u64)],
        was_async_flip: bool,
        frame_interval: Duration,
        now: Instant,
    ) -> Vec<(C, B)> {
        let mut cleared = Vec::new();
        for (key, barrier_id) in presented {
            let matches = self
                .fifo_barriers
                .get(key)
                .is_some_and(|entry| entry.barrier_id == *barrier_id);
            if !matches {
                continue;
            }
            if was_async_flip {
                // An async (tearing) flip is not a non-tearing latching deadline per fifo-v1:
                // keep the barrier active until the following refresh deadline passes.
                if let Some(entry) = self.fifo_barriers.get_mut(key) {
                    let next_latch = entry
                        .applied_at
                        .checked_add(frame_interval)
                        .unwrap_or(now)
                        .max(now);
                    entry
                        .tearing_clear_at
                        .get_or_insert(if frame_interval.is_zero() {
                            now
                        } else {
                            next_latch
                        });
                }
                continue;
            }
            if let Some(entry) = self.fifo_barriers.remove(key) {
                cleared.push((entry.client, entry.barrier));
            }
        }
        cleared
    }

    pub fn clear_visible_fifo_on_vblank(
        &mut self,
        is_surface_visible: impl Fn(&K) -> bool,
    ) -> Vec<(C, B)> {
        let keys: Vec<K> = self
            .fifo_barriers
            .keys()
            .filter(|key| is_surface_visible(key))
            .cloned()
            .collect();
        let mut cleared = Vec::with_capacity(keys.len());
        for key in keys {
            if let Some(entry) = self.fifo_barriers.remove(&key) {
                cleared.push((entry.client, entry.barrier));
            }
        }
        cleared
    }

    pub fn poll_fifo_fallbacks(
        &mut self,
        now: Instant,
        has_any_output: bool,
        is_surface_visible: impl Fn(&K) -> bool,
    ) -> Vec<(K, FifoClearReason, C, B)> {
        if !has_any_output {
            return self
                .fifo_barriers
                .drain()
                .map(|(key, entry)| {
                    (
                        key,
                        FifoClearReason::OutputUnavailable,
                        entry.client,
                        entry.barrier,
                    )
                })
                .collect();
        }
        let mut due_keys = Vec::new();
        for (key, entry) in &mut self.fifo_barriers {
            let visible = is_surface_visible(key);
            if let Some(reason) = entry.due_clear_reason(now, visible) {
                due_keys.push((key.clone(), reason));
            }
        }
        let mut cleared = Vec::with_capacity(due_keys.len());
        for (key, reason) in due_keys {
            if let Some(entry) = self.fifo_barriers.remove(&key) {
                cleared.push((key, reason, entry.client, entry.barrier));
            }
        }
        cleared
    }

    pub fn register_commit_timer(
        &mut self,
        key: K,
        client: C,
        target: TargetTimestamp,
        barrier: B,
        now_clock: Duration,
    ) -> Option<(C, B)> {
        if target.is_due(now_clock) {
            return Some((client, barrier));
        }
        let seq = self.next_timer_seq;
        self.next_timer_seq = self.next_timer_seq.wrapping_add(1).max(1);
        self.timers.insert(
            seq,
            PendingTimerEntry {
                key,
                client,
                barrier,
                target,
            },
        );
        self.timer_heap.push(Reverse(TimerHeapKey { target, seq }));
        None
    }

    pub fn poll_commit_timers(
        &mut self,
        max_cutoff: Duration,
        cutoff_for_surface: impl Fn(&K) -> Duration,
    ) -> Vec<(C, B)> {
        let mut deferred = Vec::new();
        let mut released = Vec::new();
        while let Some(Reverse(top)) = self.timer_heap.pop() {
            let Some(entry) = self.timers.get(&top.seq) else {
                continue;
            };
            if !top.target.is_due(max_cutoff) {
                deferred.push(Reverse(top));
                break;
            }
            let cutoff = cutoff_for_surface(&entry.key);
            if top.target.is_due(cutoff) {
                if let Some(removed) = self.timers.remove(&top.seq) {
                    released.push((removed.client, removed.barrier));
                }
                continue;
            }
            deferred.push(Reverse(top));
        }
        for item in deferred {
            self.timer_heap.push(item);
        }
        self.compact_timer_heap();
        released
    }

    pub fn active_timer_keys(&self) -> HashSet<K> {
        self.timers
            .values()
            .map(|entry| entry.key.clone())
            .collect()
    }

    fn compact_timer_heap(&mut self) {
        if self.timers.is_empty() {
            self.timer_heap.clear();
        } else if self.timer_heap.len() > self.timers.len().saturating_mul(2).max(64) {
            self.timer_heap
                .retain(|Reverse(key)| self.timers.contains_key(&key.seq));
        }
    }

    pub fn remove_surface(&mut self, key: &K) -> Vec<(C, B)> {
        let mut cleared = Vec::new();
        if let Some(entry) = self.fifo_barriers.remove(key) {
            cleared.push((entry.client, entry.barrier));
        }
        let matching_seqs: Vec<u64> = self
            .timers
            .iter()
            .filter_map(|(&seq, entry)| (&entry.key == key).then_some(seq))
            .collect();
        for seq in matching_seqs {
            if let Some(entry) = self.timers.remove(&seq) {
                cleared.push((entry.client, entry.barrier));
            }
        }
        self.compact_timer_heap();
        cleared
    }

    pub fn next_deadline(
        &self,
        now: Instant,
        now_clock: Duration,
        is_surface_visible: impl Fn(&K) -> bool,
    ) -> Option<Duration> {
        let mut earliest: Option<Duration> = None;
        for (key, entry) in &self.fifo_barriers {
            let wait = entry
                .fallback_deadline(is_surface_visible(key))
                .saturating_duration_since(now);
            earliest = Some(earliest.map_or(wait, |prev| prev.min(wait)));
        }
        for entry in self.timers.values() {
            if let Some(wait) = entry.target.remaining_until(now_clock) {
                earliest = Some(earliest.map_or(wait, |prev| prev.min(wait)));
            }
        }
        earliest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_timestamp_validates_nanoseconds_and_assembles_u64_seconds() {
        assert_eq!(
            TargetTimestamp::from_wire(0, 10, NANOS_PER_SEC),
            Err(InvalidTimestampError)
        );
        assert_eq!(
            TargetTimestamp::from_wire(0, 10, u32::MAX),
            Err(InvalidTimestampError)
        );
        let ts = TargetTimestamp::from_wire(2, 0x0000_0005, 999_999_999).expect("valid ts");
        assert_eq!(ts.tv_sec, (2_u64 << 32) | 5);
        assert_eq!(ts.tv_nsec, 999_999_999);
        assert_eq!(TargetTimestamp::from_duration(ts.to_duration()), ts);
    }

    #[test]
    fn commit_timing_latch_cutoff_respects_immediate_vs_fixed_vblank() {
        let now = Duration::from_millis(100);
        let vblank = Duration::from_millis(110);
        let past_vblank = Duration::from_millis(95);

        assert_eq!(commit_timing_latch_cutoff(now, Some(vblank), true), now);
        assert_eq!(commit_timing_latch_cutoff(now, Some(vblank), false), vblank);
        assert_eq!(
            commit_timing_latch_cutoff(now, Some(past_vblank), false),
            now
        );
        assert_eq!(commit_timing_latch_cutoff(now, None, false), now);
    }

    #[test]
    fn fifo_barrier_clears_on_matching_present_and_ignores_stale_snapshot() {
        let mut model: FramePacingModel<u32, u32, u64> = FramePacingModel::new();
        let t0 = Instant::now();
        let b1 = model.allocate_barrier_id();
        assert!(model.activate_fifo_barrier(1, 10, b1, b1, t0).is_none());

        // Frame rendered before barrier b1 was active must not clear b1.
        assert!(
            model
                .clear_fifo_presented(&[(1, b1 + 99)], false, Duration::from_millis(16), t0)
                .is_empty()
        );
        assert_eq!(model.active_fifo_barrier_id(&1), Some(b1));

        // Non-tearing presentation of b1 clears it immediately.
        let cleared = model.clear_fifo_presented(&[(1, b1)], false, Duration::from_millis(16), t0);
        assert_eq!(cleared, vec![(10, b1)]);
        assert!(model.is_idle());
    }

    #[test]
    fn fifo_barrier_holds_across_async_flip_until_latch_deadline() {
        let mut model: FramePacingModel<u32, u32, u64> = FramePacingModel::new();
        let t0 = Instant::now();
        let interval = Duration::from_millis(16);
        let b1 = model.allocate_barrier_id();
        assert!(model.activate_fifo_barrier(1, 10, b1, b1, t0).is_none());

        let cleared_async =
            model.clear_fifo_presented(&[(1, b1)], true, interval, t0 + Duration::from_millis(2));
        assert!(cleared_async.is_empty());
        assert_eq!(model.active_fifo_barrier_id(&1), Some(b1));

        assert!(
            model
                .poll_fifo_fallbacks(t0 + Duration::from_millis(10), true, |_| true)
                .is_empty()
        );
        let cleared_deadline = model.poll_fifo_fallbacks(t0 + interval, true, |_| true);
        assert_eq!(cleared_deadline.len(), 1);
        assert_eq!(
            cleared_deadline[0].1,
            FifoClearReason::TearingDeadlineElapsed
        );
        assert_eq!(cleared_deadline[0].3, b1);
    }

    #[test]
    fn fifo_barrier_clears_on_output_unmapped_hidden_and_stall_fallbacks() {
        let mut model: FramePacingModel<u32, u32, u64> = FramePacingModel::new();
        let t0 = Instant::now();
        let b1 = model.allocate_barrier_id();
        let _ = model.activate_fifo_barrier(1, 10, b1, b1, t0);

        let unmapped = model.poll_fifo_fallbacks(t0, false, |_| true);
        assert_eq!(
            unmapped,
            vec![(1, FifoClearReason::OutputUnavailable, 10, b1)]
        );

        let b2 = model.allocate_barrier_id();
        let _ = model.activate_fifo_barrier(2, 20, b2, b2, t0);
        // First hidden poll starts the hidden clock.
        assert!(model.poll_fifo_fallbacks(t0, true, |_| false).is_empty());
        let hidden = model.poll_fifo_fallbacks(t0 + FIFO_HIDDEN_FALLBACK_INTERVAL, true, |_| false);
        assert_eq!(hidden, vec![(2, FifoClearReason::HiddenFallback, 20, b2)]);

        let b3 = model.allocate_barrier_id();
        let _ = model.activate_fifo_barrier(3, 30, b3, b3, t0);
        let stall = model.poll_fifo_fallbacks(t0 + FIFO_STALL_FALLBACK_INTERVAL, true, |_| true);
        assert_eq!(stall, vec![(3, FifoClearReason::StallFallback, 30, b3)]);
    }

    #[test]
    fn commit_timing_latches_past_immediately_and_wakes_for_future_timestamps() {
        let mut model: FramePacingModel<u32, u32, u64> = FramePacingModel::new();
        let now_instant = Instant::now();
        let now_clock = Duration::from_millis(1_000);

        let past = TargetTimestamp::from_duration(Duration::from_millis(950));
        assert_eq!(
            model.register_commit_timer(1, 10, past, 1, now_clock),
            Some((10, 1))
        );
        assert_eq!(model.pending_timer_count(), 0);

        let future_a = TargetTimestamp::from_duration(Duration::from_millis(1_050));
        let future_b = TargetTimestamp::from_duration(Duration::from_millis(1_020));
        assert!(
            model
                .register_commit_timer(1, 10, future_a, 2, now_clock)
                .is_none()
        );
        assert!(
            model
                .register_commit_timer(2, 20, future_b, 3, now_clock)
                .is_none()
        );
        assert_eq!(
            model.next_deadline(now_instant, now_clock, |_| true),
            Some(Duration::from_millis(20))
        );

        // Surface 2 latches at 1020ms while surface 1 stays deferred until 1050ms.
        let due_20 = model.poll_commit_timers(Duration::from_millis(1_025), |_| {
            Duration::from_millis(1_025)
        });
        assert_eq!(due_20, vec![(20, 3)]);
        assert_eq!(model.pending_timer_count(), 1);

        // Surface 1's vblank cutoff at 1055ms releases it early into the vblank window.
        let due_vblank = model.poll_commit_timers(Duration::from_millis(1_055), |&id| {
            if id == 1 {
                Duration::from_millis(1_055)
            } else {
                Duration::from_millis(1_025)
            }
        });
        assert_eq!(due_vblank, vec![(10, 2)]);
        assert!(model.is_idle());
    }

    #[test]
    fn commit_timing_per_surface_cutoff_does_not_starve_fixed_vblank_surface() {
        let mut model: FramePacingModel<u32, u32, u64> = FramePacingModel::new();
        let now_clock = Duration::from_millis(100);
        // Surface 1 has an earlier timestamp on an immediate/VRR output (cutoff = 100ms).
        // Surface 2 has a slightly later timestamp on a fixed-refresh output (cutoff = 116ms).
        let t_imm = TargetTimestamp::from_duration(Duration::from_millis(105));
        let t_fixed = TargetTimestamp::from_duration(Duration::from_millis(112));
        assert!(
            model
                .register_commit_timer(1, 1, t_imm, 1, now_clock)
                .is_none()
        );
        assert!(
            model
                .register_commit_timer(2, 2, t_fixed, 2, now_clock)
                .is_none()
        );

        let due = model.poll_commit_timers(Duration::from_millis(116), |&id| {
            if id == 2 {
                Duration::from_millis(116)
            } else {
                Duration::from_millis(100)
            }
        });
        assert_eq!(due, vec![(2, 2)]);
        assert_eq!(model.pending_timer_count(), 1);
    }

    #[test]
    fn remove_surface_clears_active_fifo_and_pending_timers() {
        let mut model: FramePacingModel<u32, u32, u64> = FramePacingModel::new();
        let t0 = Instant::now();
        let now_clock = Duration::from_millis(500);
        let b1 = model.allocate_barrier_id();
        let _ = model.activate_fifo_barrier(1, 10, b1, b1, t0);
        let _ = model.register_commit_timer(
            1,
            10,
            TargetTimestamp::from_duration(Duration::from_millis(600)),
            99,
            now_clock,
        );
        let removed = model.remove_surface(&1);
        assert_eq!(removed.len(), 2);
        assert!(model.is_idle());
    }

    #[test]
    fn hidden_fifo_barrier_without_intermediate_poll_caps_at_stall_interval() {
        let mut model: FramePacingModel<u32, u32, u64> = FramePacingModel::new();
        let t0 = Instant::now();
        let b1 = model.allocate_barrier_id();
        let _ = model.activate_fifo_barrier(1, 10, b1, b1, t0);

        let cleared = model.poll_fifo_fallbacks(t0 + FIFO_STALL_FALLBACK_INTERVAL, true, |_| false);
        assert_eq!(cleared, vec![(1, FifoClearReason::StallFallback, 10, b1)]);
        assert!(model.is_idle());

        let b2 = model.allocate_barrier_id();
        let _ = model.activate_fifo_barrier(2, 20, b2, b2, t0);
        // Simulate transitioning hidden halfway through the stall interval.
        assert!(
            model
                .poll_fifo_fallbacks(t0 + Duration::from_millis(600), true, |_| false)
                .is_empty()
        );
        assert_eq!(
            model.next_deadline(t0 + Duration::from_millis(600), Duration::ZERO, |_| false),
            Some(Duration::from_millis(400))
        );
        let cleared_capped =
            model.poll_fifo_fallbacks(t0 + FIFO_STALL_FALLBACK_INTERVAL, true, |_| false);
        assert_eq!(
            cleared_capped,
            vec![(2, FifoClearReason::StallFallback, 20, b2)]
        );
        assert!(model.is_idle());
    }

    #[test]
    fn timer_heap_clears_when_empty_and_compacts_tombstones() {
        let mut model: FramePacingModel<u32, u32, u64> = FramePacingModel::new();
        let now_clock = Duration::from_secs(10);
        let far = TargetTimestamp::from_duration(Duration::from_secs(10_000));
        for id in 1..=100 {
            assert!(
                model
                    .register_commit_timer(id, id, far, u64::from(id), now_clock)
                    .is_none()
            );
        }
        assert_eq!(model.timer_heap_len(), 100);
        for id in 1..=100 {
            let _ = model.remove_surface(&id);
        }
        assert!(model.is_idle());
        assert_eq!(model.timer_heap_len(), 0);

        let keep_id = 999;
        assert!(
            model
                .register_commit_timer(keep_id, keep_id, far, 999, now_clock)
                .is_none()
        );
        for id in 1..=100 {
            assert!(
                model
                    .register_commit_timer(id, id, far, u64::from(id), now_clock)
                    .is_none()
            );
        }
        for id in 1..=100 {
            let _ = model.remove_surface(&id);
        }
        assert_eq!(model.pending_timer_count(), 1);
        assert_eq!(model.timer_heap_len(), 1);
    }
}
