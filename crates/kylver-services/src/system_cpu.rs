// SPDX-License-Identifier: MIT

use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

const PROC_STAT_PATH: &str = "/proc/stat";
const MAX_FIRST_LINE_BYTES: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuCounters {
    pub total: u64,
    pub idle: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SystemCpuSample {
    Available { sample_ms: u64, percent: f32 },
    Unavailable,
}

fn parse_optional_counter(fields: &mut std::str::SplitAsciiWhitespace<'_>) -> Option<u64> {
    match fields.next() {
        Some(raw) => raw.parse().ok(),
        None => Some(0),
    }
}

#[must_use]
pub fn parse_proc_stat_cpu(line: &str) -> Option<CpuCounters> {
    let first = line.lines().next()?;
    let rest = first.strip_prefix("cpu ")?;
    let mut fields = rest.split_ascii_whitespace();
    let user: u64 = fields.next()?.parse().ok()?;
    let nice: u64 = fields.next()?.parse().ok()?;
    let system: u64 = fields.next()?.parse().ok()?;
    let idle: u64 = fields.next()?.parse().ok()?;
    let iowait = parse_optional_counter(&mut fields)?;
    let irq = parse_optional_counter(&mut fields)?;
    let softirq = parse_optional_counter(&mut fields)?;
    let steal = parse_optional_counter(&mut fields)?;

    let total = user
        .saturating_add(nice)
        .saturating_add(system)
        .saturating_add(idle)
        .saturating_add(iowait)
        .saturating_add(irq)
        .saturating_add(softirq)
        .saturating_add(steal);
    let idle_total = idle.saturating_add(iowait);
    Some(CpuCounters {
        total,
        idle: idle_total,
    })
}

#[must_use]
pub fn compute_cpu_percent(prev: CpuCounters, cur: CpuCounters) -> Option<f32> {
    let total_delta = cur.total.checked_sub(prev.total)?;
    if total_delta == 0 {
        return None;
    }
    let idle_delta = cur.idle.checked_sub(prev.idle)?;
    if idle_delta > total_delta {
        return None;
    }
    let busy_delta = total_delta - idle_delta;
    let pct = (busy_delta as f64 / total_delta as f64) * 100.0;
    pct.is_finite().then_some(pct.clamp(0.0, 100.0) as f32)
}

#[derive(Debug)]
pub struct SystemCpuSampler {
    path: PathBuf,
    prev: Option<CpuCounters>,
}

impl Default for SystemCpuSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemCpuSampler {
    #[must_use]
    pub fn new() -> Self {
        Self {
            path: PathBuf::from(PROC_STAT_PATH),
            prev: None,
        }
    }

    #[cfg(test)]
    fn with_path(path: PathBuf) -> Self {
        Self { path, prev: None }
    }

    pub fn sample(&mut self, sample_ms: u64) -> SystemCpuSample {
        let Some(line) = read_first_line(&self.path) else {
            self.prev = None;
            return SystemCpuSample::Unavailable;
        };
        self.sample_from_line(&line, sample_ms)
    }

    pub fn sample_from_line(&mut self, line: &str, sample_ms: u64) -> SystemCpuSample {
        let Some(cur) = parse_proc_stat_cpu(line) else {
            self.prev = None;
            return SystemCpuSample::Unavailable;
        };
        let prev = self.prev.replace(cur);
        match prev.and_then(|p| compute_cpu_percent(p, cur)) {
            Some(percent) => SystemCpuSample::Available { sample_ms, percent },
            None => SystemCpuSample::Unavailable,
        }
    }
}

fn read_first_line(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file.take(MAX_FIRST_LINE_BYTES as u64));
    let mut line = String::new();
    let len = reader.read_line(&mut line).ok()?;
    (len > 0).then_some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_aggregate_line_only_and_ignores_guest_columns() {
        let line = "cpu  100 20 30 400 50 10 5 5 999 888\ncpu0 1 2 3 4\n";
        let counters = parse_proc_stat_cpu(line).expect("aggregate cpu");
        assert_eq!(counters.total, 620);
        assert_eq!(counters.idle, 450);

        assert!(parse_proc_stat_cpu("cpu0 100 20 30 400").is_none());
        assert!(parse_proc_stat_cpu("intr 123 456").is_none());
        assert!(parse_proc_stat_cpu("").is_none());
        assert!(parse_proc_stat_cpu("cpu 10 20 30").is_none());
        assert!(parse_proc_stat_cpu("cpu 10 20 30 40 bad").is_none());
        assert!(parse_proc_stat_cpu("cpu 10 20 30 40 50 bad").is_none());
        assert_eq!(
            parse_proc_stat_cpu("cpu 10 20 30 40"),
            Some(CpuCounters {
                total: 100,
                idle: 40,
            })
        );
    }

    #[test]
    fn computes_delta_percent_and_rejects_invalid_deltas() {
        let prev = CpuCounters {
            total: 1_000,
            idle: 600,
        };
        let cur = CpuCounters {
            total: 1_200,
            idle: 700,
        };
        let pct = compute_cpu_percent(prev, cur).expect("delta");
        assert!((pct - 50.0).abs() < 0.01);

        assert!(compute_cpu_percent(cur, prev).is_none());
        assert!(compute_cpu_percent(prev, prev).is_none());
        let bad_idle = CpuCounters {
            total: 1_100,
            idle: 800,
        };
        assert!(compute_cpu_percent(prev, bad_idle).is_none());
    }

    #[test]
    fn sampler_returns_unavailable_on_first_sample_and_handles_missing_file() {
        let mut sampler = SystemCpuSampler::with_path(PathBuf::from("/nonexistent/proc-stat"));
        assert_eq!(sampler.sample(100), SystemCpuSample::Unavailable);

        assert_eq!(
            sampler.sample_from_line("cpu  100 0 0 100 0 0 0 0", 1_000),
            SystemCpuSample::Unavailable
        );
        match sampler.sample_from_line("cpu  150 0 0 150 0 0 0 0", 2_000) {
            SystemCpuSample::Available { sample_ms, percent } => {
                assert_eq!(sample_ms, 2_000);
                assert!((percent - 50.0).abs() < 0.01);
            }
            SystemCpuSample::Unavailable => panic!("expected available sample"),
        }
        assert_eq!(
            sampler.sample_from_line("bad line", 3_000),
            SystemCpuSample::Unavailable
        );
    }

    #[test]
    fn live_proc_stat_first_line_parses_when_present() {
        if !Path::new(PROC_STAT_PATH).exists() {
            return;
        }
        let mut sampler = SystemCpuSampler::new();
        assert_eq!(sampler.sample(1), SystemCpuSample::Unavailable);
        std::thread::sleep(std::time::Duration::from_millis(20));
        let _ = sampler.sample(2);
    }
}
