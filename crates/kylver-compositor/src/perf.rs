// SPDX-License-Identifier: MIT

//! Live compositor frame rate (FPS) and `kylver` process CPU load sampler.
//!
//! Pure Rust with zero `unsafe_code`:
//! - Presented frame rate is computed over a rolling 1-second window from calls to
//!   [`PerfMonitor::record_frame`].
//! - Compositor process CPU usage is computed from `/proc/self/stat` (`utime` + `stime`
//!   clock ticks) over elapsed wall-clock time, reported in tenths of a percent (`34` = `3.4%`).

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// Standard Linux `USER_HZ` (`sysconf(_SC_CLK_TCK)`) used by `/proc/<pid>/stat` on x86_64/arm64.
const LINUX_USER_HZ: f64 = 100.0;
/// Rolling window for presented compositor FPS calculation.
const FPS_WINDOW: Duration = Duration::from_secs(1);
/// Minimum interval between `/proc/self/stat` CPU samples and snapshot updates.
const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

/// Snapshot of compositor telemetry published in [`kylver_protocol::ipc::CompositorSnapshot`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PerfSnapshot {
    /// Presented compositor frames per second over the last 1-second window.
    pub fps: u32,
    /// `kylver` compositor process CPU load in tenths of a percent (`34` = `3.4%`).
    pub cpu_tenths: u32,
}

/// Tracks live compositor presented FPS and `kylver` process CPU load.
#[derive(Debug)]
pub struct PerfMonitor {
    frame_times: VecDeque<Instant>,
    last_sample_at: Instant,
    last_cpu_ticks: Option<u64>,
    current: PerfSnapshot,
}

impl Default for PerfMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl PerfMonitor {
    /// Creates a new [`PerfMonitor`] anchored at `Instant::now()`.
    #[must_use]
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            frame_times: VecDeque::with_capacity(256),
            last_sample_at: now,
            last_cpu_ticks: read_self_cpu_ticks(),
            current: PerfSnapshot::default(),
        }
    }

    /// Returns the most recently sampled [`PerfSnapshot`].
    #[must_use]
    pub const fn snapshot(&self) -> PerfSnapshot {
        self.current
    }

    /// Records a presented compositor frame at `Instant::now()`.
    pub fn record_frame(&mut self) {
        self.record_frame_at(Instant::now());
    }

    /// Records a presented compositor frame at an explicit `now` timestamp (for deterministic tests).
    pub fn record_frame_at(&mut self, now: Instant) {
        self.frame_times.push_back(now);
        self.prune_frames(now);
    }

    /// Refreshes FPS and process CPU load if at least 1 second has elapsed since the previous
    /// sample. Returns `true` if [`PerfMonitor::snapshot`] changed.
    pub fn poll(&mut self) -> bool {
        let now = Instant::now();
        if now.saturating_duration_since(self.last_sample_at) < SAMPLE_INTERVAL {
            return false;
        }
        let ticks = read_self_cpu_ticks();
        self.sample_with(now, ticks)
    }

    /// Deterministic sampling helper used by [`Self::poll`] and unit tests.
    pub fn sample_with(&mut self, now: Instant, cpu_ticks: Option<u64>) -> bool {
        self.prune_frames(now);
        let elapsed_secs = now
            .saturating_duration_since(self.last_sample_at)
            .as_secs_f64();
        self.last_sample_at = now;

        let fps = u32::try_from(self.frame_times.len()).unwrap_or(u32::MAX);
        let cpu_tenths = match (self.last_cpu_ticks, cpu_ticks) {
            (Some(prev), Some(curr)) if elapsed_secs > 0.01 => {
                let delta_ticks = curr.saturating_sub(prev) as f64;
                let cpu_secs = delta_ticks / LINUX_USER_HZ;
                let pct_tenths = (cpu_secs / elapsed_secs) * 1000.0;
                if pct_tenths.is_finite() && pct_tenths >= 0.0 {
                    (pct_tenths.round() as u64).min(u64::from(u32::MAX)) as u32
                } else {
                    0
                }
            }
            _ => self.current.cpu_tenths,
        };
        if cpu_ticks.is_some() {
            self.last_cpu_ticks = cpu_ticks;
        }

        let next = PerfSnapshot { fps, cpu_tenths };
        let changed = next != self.current;
        self.current = next;
        changed
    }

    fn prune_frames(&mut self, now: Instant) {
        while let Some(&front) = self.frame_times.front() {
            if now.saturating_duration_since(front) > FPS_WINDOW {
                self.frame_times.pop_front();
            } else {
                break;
            }
        }
    }
}

/// Reads total user + kernel CPU clock ticks (`utime + stime`) of the current process from
/// `/proc/self/stat`.
#[must_use]
pub fn read_self_cpu_ticks() -> Option<u64> {
    let raw = std::fs::read_to_string("/proc/self/stat").ok()?;
    parse_proc_stat_cpu_ticks(&raw)
}

/// Parses `utime + stime` (fields 14 and 15, 1-indexed) from a Linux `/proc/<pid>/stat` line.
///
/// Correctly handles arbitrary spaces or parentheses inside the `(comm)` field by anchoring on
/// the final `')'`.
#[must_use]
pub fn parse_proc_stat_cpu_ticks(stat_line: &str) -> Option<u64> {
    let rparen = stat_line.rfind(')')?;
    let after_comm = stat_line.get(rparen + 1..)?.trim_start();
    // Fields after `(comm)` start at field 3 (`state`, index 0):
    // index 11 -> field 14 (`utime`), index 12 -> field 15 (`stime`).
    let mut fields = after_comm.split_ascii_whitespace();
    let utime: u64 = fields.nth(11)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    Some(utime.saturating_add(stime))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_stat_with_spaces_and_parens_in_comm() {
        let line = "4242 (kylver (drm) main) S 1 4242 4242 0 -1 4194304 100 0 0 0 250 75 0 0 20 0 4 0 12345";
        assert_eq!(parse_proc_stat_cpu_ticks(line), Some(325));
    }

    #[test]
    fn computes_fps_and_cpu_tenths_deterministically() {
        let t0 = Instant::now();
        let mut mon = PerfMonitor {
            frame_times: VecDeque::new(),
            last_sample_at: t0,
            last_cpu_ticks: Some(1_000),
            current: PerfSnapshot::default(),
        };

        // Simulate 120 frames over 1 second and 12.5 CPU ticks (= 12.5% -> 125 tenths).
        for i in 1..=120 {
            let ts = t0 + Duration::from_micros(i * 8_000);
            mon.record_frame_at(ts);
        }
        let changed = mon.sample_with(t0 + Duration::from_secs(1), Some(1_013));
        assert!(changed);
        assert_eq!(mon.snapshot().fps, 120);
        assert_eq!(mon.snapshot().cpu_tenths, 130);

        // After 2 idle seconds with no frames and 0 ticks, FPS drops to 0 and CPU to 0.0%.
        let changed_idle = mon.sample_with(t0 + Duration::from_secs(3), Some(1_013));
        assert!(changed_idle);
        assert_eq!(mon.snapshot().fps, 0);
        assert_eq!(mon.snapshot().cpu_tenths, 0);
    }
}
