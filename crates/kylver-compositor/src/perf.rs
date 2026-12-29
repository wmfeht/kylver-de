// SPDX-License-Identifier: MIT

use std::{
    collections::{BTreeMap, VecDeque},
    time::{Duration, Instant},
};

use kylver_core::OutputId;

const LINUX_USER_HZ: f64 = 100.0;
const FPS_WINDOW: Duration = Duration::from_secs(1);
const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
const INITIAL_FRAME_CAPACITY: usize = 256;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PerfSnapshot {
    pub fps: u32,
    pub cpu_tenths: u32,
}

#[derive(Debug)]
pub struct PerfMonitor {
    output_frames: BTreeMap<OutputId, VecDeque<Instant>>,
    output_fps: BTreeMap<OutputId, u32>,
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
    #[must_use]
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            output_frames: BTreeMap::new(),
            output_fps: BTreeMap::new(),
            last_sample_at: now,
            last_cpu_ticks: read_self_cpu_ticks(),
            current: PerfSnapshot::default(),
        }
    }

    #[must_use]
    pub const fn snapshot(&self) -> PerfSnapshot {
        self.current
    }

    #[must_use]
    pub fn output_fps(&self, output_id: OutputId) -> Option<u32> {
        self.output_fps.get(&output_id).copied()
    }

    pub fn record_frame_for_output(&mut self, output_id: OutputId) {
        self.record_frame_for_output_at(output_id, Instant::now());
    }

    pub fn record_frame_for_output_at(&mut self, output_id: OutputId, now: Instant) {
        let frames = self
            .output_frames
            .entry(output_id)
            .or_insert_with(|| VecDeque::with_capacity(INITIAL_FRAME_CAPACITY));
        frames.push_back(now);
        prune_frame_queue(frames, now);
    }

    pub fn remove_output(&mut self, output_id: OutputId) {
        self.output_frames.remove(&output_id);
        self.output_fps.remove(&output_id);
        self.current.fps = self.max_output_fps();
    }

    pub fn poll(&mut self) -> bool {
        let now = Instant::now();
        if now.saturating_duration_since(self.last_sample_at) < SAMPLE_INTERVAL {
            return false;
        }
        let ticks = read_self_cpu_ticks();
        self.sample_with(now, ticks)
    }

    pub fn sample_with(&mut self, now: Instant, cpu_ticks: Option<u64>) -> bool {
        let elapsed_secs = now
            .saturating_duration_since(self.last_sample_at)
            .as_secs_f64();
        self.last_sample_at = now;

        let output_fps_changed = self.refresh_output_fps(now);
        let fps = self.max_output_fps();
        let cpu_tenths = compute_cpu_tenths(
            self.last_cpu_ticks,
            cpu_ticks,
            elapsed_secs,
            self.current.cpu_tenths,
        );
        if cpu_ticks.is_some() {
            self.last_cpu_ticks = cpu_ticks;
        }

        let next = PerfSnapshot { fps, cpu_tenths };
        let changed = next != self.current || output_fps_changed;
        self.current = next;
        changed
    }

    fn refresh_output_fps(&mut self, now: Instant) -> bool {
        let mut changed = false;
        for (&output_id, frames) in &mut self.output_frames {
            prune_frame_queue(frames, now);
            let fps = u32::try_from(frames.len()).unwrap_or(u32::MAX);
            if self.output_fps.insert(output_id, fps) != Some(fps) {
                changed = true;
            }
        }
        changed
    }

    fn max_output_fps(&self) -> u32 {
        self.output_fps.values().copied().max().unwrap_or(0)
    }
}

fn compute_cpu_tenths(
    prev_ticks: Option<u64>,
    curr_ticks: Option<u64>,
    elapsed_secs: f64,
    fallback: u32,
) -> u32 {
    match (prev_ticks, curr_ticks) {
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
        _ => fallback,
    }
}

fn prune_frame_queue(frames: &mut VecDeque<Instant>, now: Instant) {
    while let Some(&front) = frames.front() {
        if now.saturating_duration_since(front) > FPS_WINDOW {
            frames.pop_front();
        } else {
            break;
        }
    }
}

#[must_use]
pub fn read_self_cpu_ticks() -> Option<u64> {
    let raw = std::fs::read_to_string("/proc/self/stat").ok()?;
    parse_proc_stat_cpu_ticks(&raw)
}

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

    fn monitor_at(t0: Instant, ticks: u64) -> PerfMonitor {
        PerfMonitor {
            output_frames: BTreeMap::new(),
            output_fps: BTreeMap::new(),
            last_sample_at: t0,
            last_cpu_ticks: Some(ticks),
            current: PerfSnapshot::default(),
        }
    }

    #[test]
    fn computes_fps_and_cpu_tenths_deterministically() {
        let t0 = Instant::now();
        let out = OutputId(1);
        let mut mon = monitor_at(t0, 1_000);

        // Simulate 120 frames over 1 second and 13 CPU ticks (= 13.0% -> 130 tenths).
        for i in 1..=120 {
            let ts = t0 + Duration::from_micros(i * 8_000);
            mon.record_frame_for_output_at(out, ts);
        }
        let changed = mon.sample_with(t0 + Duration::from_secs(1), Some(1_013));
        assert!(changed);
        assert_eq!(mon.snapshot().fps, 120);
        assert_eq!(mon.output_fps(out), Some(120));
        assert_eq!(mon.snapshot().cpu_tenths, 130);

        // After 2 idle seconds with no frames and 0 ticks, FPS drops to 0 and CPU to 0.0%.
        let changed_idle = mon.sample_with(t0 + Duration::from_secs(3), Some(1_013));
        assert!(changed_idle);
        assert_eq!(mon.snapshot().fps, 0);
        assert_eq!(mon.output_fps(out), Some(0));
        assert_eq!(mon.snapshot().cpu_tenths, 0);
    }

    #[test]
    fn tracks_per_output_fps_without_summing_and_samples_cpu_once() {
        let t0 = Instant::now();
        let dp1 = OutputId(1);
        let hdmi1 = OutputId(2);
        let mut mon = monitor_at(t0, 500);

        for i in 1..=144 {
            let ts = t0 + Duration::from_micros(i * 6_900);
            mon.record_frame_for_output_at(dp1, ts);
        }
        for i in 1..=60 {
            let ts = t0 + Duration::from_micros(i * 16_600);
            mon.record_frame_for_output_at(hdmi1, ts);
        }

        let changed = mon.sample_with(t0 + Duration::from_secs(1), Some(515));
        assert!(changed);
        assert_eq!(mon.output_fps(dp1), Some(144));
        assert_eq!(mon.output_fps(hdmi1), Some(60));
        assert_eq!(mon.snapshot().fps, 144);
        assert_eq!(mon.snapshot().cpu_tenths, 150);

        // Only secondary output drops; aggregate max and CPU stay identical, yet sample reports changed.
        for i in 1..=144 {
            let ts = t0 + Duration::from_secs(1) + Duration::from_micros(i * 6_900);
            mon.record_frame_for_output_at(dp1, ts);
        }
        for i in 1..=30 {
            let ts = t0 + Duration::from_secs(1) + Duration::from_micros(i * 33_000);
            mon.record_frame_for_output_at(hdmi1, ts);
        }
        let secondary_changed = mon.sample_with(t0 + Duration::from_secs(2), Some(530));
        assert!(secondary_changed);
        assert_eq!(mon.output_fps(dp1), Some(144));
        assert_eq!(mon.output_fps(hdmi1), Some(30));
        assert_eq!(mon.snapshot().fps, 144);
        assert_eq!(mon.snapshot().cpu_tenths, 150);

        mon.remove_output(dp1);
        assert_eq!(mon.output_fps(dp1), None);
        assert_eq!(mon.snapshot().fps, 30);
    }
}
