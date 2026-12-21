// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteSchedule {
    Idle,
    InFlight,
    Ready,
    WaitUntil(Instant),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrightnessWriteQueue {
    min_interval: Duration,
    min_percent: u32,
    in_flight: Option<u32>,
    pending: Option<u32>,
    last_dispatch_at: Option<Instant>,
}

impl BrightnessWriteQueue {
    #[must_use]
    pub const fn new(min_interval: Duration) -> Self {
        Self::with_min_percent(min_interval, 1)
    }

    #[must_use]
    pub const fn with_min_percent(min_interval: Duration, min_percent: u32) -> Self {
        let bounded_min = if min_percent > 100 { 100 } else { min_percent };
        Self {
            min_interval,
            min_percent: bounded_min,
            in_flight: None,
            pending: None,
            last_dispatch_at: None,
        }
    }

    #[must_use]
    pub const fn min_interval(&self) -> Duration {
        self.min_interval
    }

    #[must_use]
    pub const fn min_percent(&self) -> u32 {
        self.min_percent
    }

    #[must_use]
    pub const fn in_flight(&self) -> Option<u32> {
        self.in_flight
    }

    #[must_use]
    pub const fn pending(&self) -> Option<u32> {
        self.pending
    }

    pub fn enqueue(&mut self, percent: u32) -> bool {
        let clamped = percent.clamp(self.min_percent, 100);
        if self.in_flight == Some(clamped) {
            return self.pending.take().is_some();
        }
        let changed = self.pending != Some(clamped);
        self.pending = Some(clamped);
        changed
    }

    #[must_use]
    pub fn schedule(&self, now: Instant) -> WriteSchedule {
        if self.in_flight.is_some() {
            return WriteSchedule::InFlight;
        }
        if self.pending.is_none() {
            return WriteSchedule::Idle;
        }
        match self.last_dispatch_at {
            None => WriteSchedule::Ready,
            Some(last) => {
                let elapsed = now.saturating_duration_since(last);
                if elapsed >= self.min_interval {
                    WriteSchedule::Ready
                } else {
                    WriteSchedule::WaitUntil(now + (self.min_interval - elapsed))
                }
            }
        }
    }

    pub fn begin_dispatch(&mut self, now: Instant) -> Option<u32> {
        if self.in_flight.is_some() {
            return None;
        }
        let value = self.pending.take()?;
        self.in_flight = Some(value);
        self.last_dispatch_at = Some(now);
        Some(value)
    }

    pub fn finish_dispatch(&mut self) -> Option<u32> {
        self.in_flight.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leading_edge_dispatch_and_non_resetting_throttle_apply_intermediates() {
        let mut q = BrightnessWriteQueue::new(Duration::from_millis(30));
        let t0 = Instant::now();

        assert_eq!(q.schedule(t0), WriteSchedule::Idle);
        assert!(q.enqueue(10));
        assert_eq!(q.schedule(t0), WriteSchedule::Ready);
        assert_eq!(q.begin_dispatch(t0), Some(10));
        assert_eq!(q.schedule(t0), WriteSchedule::InFlight);

        // Fast write finishes at t+2ms; subsequent updates inside window coalesce without
        // pushing the throttle deadline forward.
        assert_eq!(q.finish_dispatch(), Some(10));
        let t2 = t0 + Duration::from_millis(2);
        assert!(q.enqueue(20));
        assert_eq!(
            q.schedule(t2),
            WriteSchedule::WaitUntil(t0 + Duration::from_millis(30))
        );

        let t15 = t0 + Duration::from_millis(15);
        assert!(q.enqueue(35));
        assert_eq!(
            q.schedule(t15),
            WriteSchedule::WaitUntil(t0 + Duration::from_millis(30))
        );

        let t30 = t0 + Duration::from_millis(30);
        assert_eq!(q.schedule(t30), WriteSchedule::Ready);
        assert_eq!(q.begin_dispatch(t30), Some(35));
        assert_eq!(q.finish_dispatch(), Some(35));
        assert_eq!(q.schedule(t30), WriteSchedule::Idle);
    }

    #[test]
    fn slow_write_dispatches_newest_pending_immediately_upon_completion() {
        let mut q = BrightnessWriteQueue::new(Duration::from_millis(30));
        let t0 = Instant::now();

        assert!(q.enqueue(80));
        assert_eq!(q.begin_dispatch(t0), Some(80));

        for val in [70, 60, 50, 42] {
            assert!(q.enqueue(val));
        }
        assert_eq!(q.pending(), Some(42));
        assert_eq!(q.begin_dispatch(t0 + Duration::from_millis(50)), None);

        // Slow DDC/CI write finishes at t+120ms (> 30ms min_interval) -> immediately Ready.
        let t120 = t0 + Duration::from_millis(120);
        assert_eq!(q.finish_dispatch(), Some(80));
        assert_eq!(q.schedule(t120), WriteSchedule::Ready);
        assert_eq!(q.begin_dispatch(t120), Some(42));
        assert_eq!(q.pending(), None);
    }

    #[test]
    fn returning_to_in_flight_value_clears_redundant_pending_write() {
        let mut q = BrightnessWriteQueue::new(Duration::from_millis(30));
        let t0 = Instant::now();

        assert!(q.enqueue(50));
        assert_eq!(q.begin_dispatch(t0), Some(50));
        assert!(q.enqueue(75));
        assert_eq!(q.pending(), Some(75));

        assert!(q.enqueue(50));
        assert_eq!(q.pending(), None);
        assert_eq!(q.finish_dispatch(), Some(50));
        assert_eq!(
            q.schedule(t0 + Duration::from_millis(100)),
            WriteSchedule::Idle
        );
    }

    #[test]
    fn respects_configured_min_percent_for_ddc_and_sysfs() {
        let mut ddc = BrightnessWriteQueue::with_min_percent(Duration::from_millis(30), 0);
        assert_eq!(ddc.min_percent(), 0);
        assert!(ddc.enqueue(0));
        assert_eq!(ddc.pending(), Some(0));

        let mut sysfs = BrightnessWriteQueue::with_min_percent(Duration::from_millis(25), 1);
        assert_eq!(sysfs.min_percent(), 1);
        assert!(sysfs.enqueue(0));
        assert_eq!(sysfs.pending(), Some(1));
    }
}
