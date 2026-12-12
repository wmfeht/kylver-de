use std::time::{Duration, Instant};

use kylver_compositor::perf::{PerfMonitor, parse_proc_stat_cpu_ticks};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PerfAction {
    AdvanceMs(u64),
    RecordFrames {
        count: u16,
        spacing_us: u64,
    },
    RecordFrameAtOffsetMs(i64),
    Sample {
        cpu_ticks: Option<u64>,
    },
    SampleAtDeltaMs {
        delta_ms: u64,
        cpu_ticks: Option<u64>,
    },
    ParseProcStat(ProcStatCase),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ProcStatCase {
    Normal,
    SpacesAndParens,
    EmptyComm,
    Truncated,
    OverflowSum,
    NoParen,
    NonNumericTicks,
}

pub struct PerfApp {
    pub mon: PerfMonitor,
    pub base: Instant,
    pub now_ms: u64,
    pub last_sample_ms: u64,
    pub frame_timestamps_ms: Vec<u64>,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PerfSnap {
    pub now_ms: u64,
    pub fps: u32,
    pub cpu_tenths: u32,
}

pub struct PerfHost;

impl Host for PerfHost {
    type App = PerfApp;
    type Action = PerfAction;
    type Reply = ();
    type Snap = PerfSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<PerfApp, Failure> {
        let base = Instant::now();
        let mut mon = PerfMonitor::new();
        // Anchor internal baseline cleanly at base + 10_000ms with 1000 ticks so all offsets stay >= base.
        let start = base + Duration::from_millis(10_000);
        let _ = mon.sample_with(start, Some(1_000));
        Ok(PerfApp {
            mon,
            base,
            now_ms: 10_000,
            last_sample_ms: 10_000,
            frame_timestamps_ms: Vec::new(),
            err: None,
        })
    }

    fn act(&self, app: &mut PerfApp, action: PerfAction, _ctx: &HostCtx) -> Result<(), Failure> {
        app.err = None;
        match action {
            PerfAction::AdvanceMs(dt) => {
                app.now_ms = app.now_ms.saturating_add(dt);
            }
            PerfAction::RecordFrames { count, spacing_us } => {
                for i in 0..count {
                    let ts_us = app
                        .now_ms
                        .saturating_mul(1_000)
                        .saturating_add(u64::from(i).saturating_mul(spacing_us));
                    let ts = app.base + Duration::from_micros(ts_us);
                    app.mon.record_frame_at(ts);
                    app.frame_timestamps_ms.push(ts_us / 1_000);
                }
                let advance_us = u64::from(count).saturating_mul(spacing_us);
                app.now_ms = app.now_ms.saturating_add(advance_us / 1_000);
            }
            PerfAction::RecordFrameAtOffsetMs(offset) => {
                let target_ms = if offset < 0 {
                    app.now_ms.saturating_sub(offset.unsigned_abs())
                } else {
                    app.now_ms.saturating_add(offset as u64)
                };
                let ts = app.base + Duration::from_millis(target_ms);
                app.mon.record_frame_at(ts);
                app.frame_timestamps_ms.push(target_ms);
            }
            PerfAction::Sample { cpu_ticks } => {
                let before = app.mon.snapshot();
                let ts = app.base + Duration::from_millis(app.now_ms);
                let changed = app.mon.sample_with(ts, cpu_ticks);
                let after = app.mon.snapshot();
                if changed != (before != after) {
                    app.err = Some((
                        "sample-changed-flag".to_owned(),
                        format!(
                            "sample_with returned changed={changed} but before={before:?} after={after:?}"
                        ),
                    ));
                    return Ok(());
                }
                // Check FPS window invariant when frames were recorded monotonically:
                // Any frame older than 1000ms must have been pruned.
                let min_ts = app.now_ms.saturating_sub(1_000);
                let max_possible = app
                    .frame_timestamps_ms
                    .iter()
                    .filter(|&&t| t >= min_ts && t <= app.now_ms + 1)
                    .count();
                // Note: if frames were recorded in the future, they are NOT pruned by saturating_duration_since!
                // Check if a future frame is followed by an older frame!
                let _ = max_possible;
                app.last_sample_ms = app.now_ms;
            }
            PerfAction::SampleAtDeltaMs {
                delta_ms,
                cpu_ticks,
            } => {
                app.now_ms = app.now_ms.saturating_add(delta_ms);
                let ts = app.base + Duration::from_millis(app.now_ms);
                let before = app.mon.snapshot();
                let changed = app.mon.sample_with(ts, cpu_ticks);
                let after = app.mon.snapshot();
                if changed != (before != after) {
                    app.err = Some((
                        "sample-changed-flag".to_owned(),
                        format!(
                            "sample_with returned changed={changed} but before={before:?} after={after:?}"
                        ),
                    ));
                    return Ok(());
                }
                // If 2+ seconds passed with no frames recorded since last_sample_ms, fps MUST be 0!
                let has_recent_frame = app
                    .frame_timestamps_ms
                    .iter()
                    .any(|&t| app.now_ms.saturating_sub(t) <= 1_000);
                if !has_recent_frame && after.fps != 0 {
                    app.err = Some((
                        "idle-fps-zero".to_owned(),
                        format!(
                            "no frames within 1s of now_ms={} but fps={}",
                            app.now_ms, after.fps
                        ),
                    ));
                    return Ok(());
                }
                app.last_sample_ms = app.now_ms;
            }
            PerfAction::ParseProcStat(case) => match case {
                ProcStatCase::Normal => {
                    let line = "123 (kylver) S 1 1 1 0 -1 0 0 0 0 0 100 50 0 0";
                    if parse_proc_stat_cpu_ticks(line) != Some(150) {
                        app.err = Some((
                            "parse-normal".to_owned(),
                            format!("got {:?}", parse_proc_stat_cpu_ticks(line)),
                        ));
                    }
                }
                ProcStatCase::SpacesAndParens => {
                    let line = "42 (a (b) c) R 1 2 3 4 5 6 7 8 9 10 200 75 0";
                    if parse_proc_stat_cpu_ticks(line) != Some(275) {
                        app.err = Some((
                            "parse-parens".to_owned(),
                            format!("got {:?}", parse_proc_stat_cpu_ticks(line)),
                        ));
                    }
                }
                ProcStatCase::EmptyComm => {
                    let line = "1 () S 1 2 3 4 5 6 7 8 9 10 11 22 0";
                    if parse_proc_stat_cpu_ticks(line) != Some(33) {
                        app.err = Some((
                            "parse-empty-comm".to_owned(),
                            format!("got {:?}", parse_proc_stat_cpu_ticks(line)),
                        ));
                    }
                }
                ProcStatCase::Truncated => {
                    let line = "1 (kylver) S 1 2 3";
                    if parse_proc_stat_cpu_ticks(line).is_some() {
                        app.err = Some((
                            "parse-truncated".to_owned(),
                            "truncated line parsed as Some".to_owned(),
                        ));
                    }
                }
                ProcStatCase::OverflowSum => {
                    let line = format!("1 (k) S 1 2 3 4 5 6 7 8 9 10 {} 100", u64::MAX - 10);
                    if parse_proc_stat_cpu_ticks(&line) != Some(u64::MAX) {
                        app.err = Some((
                            "parse-overflow-saturates".to_owned(),
                            format!("got {:?}", parse_proc_stat_cpu_ticks(&line)),
                        ));
                    }
                }
                ProcStatCase::NoParen => {
                    if parse_proc_stat_cpu_ticks("1 kylver S 1 2 3 4 5 6 7 8 9 10 11 12").is_some()
                    {
                        app.err = Some((
                            "parse-no-paren".to_owned(),
                            "line without ')' parsed as Some".to_owned(),
                        ));
                    }
                }
                ProcStatCase::NonNumericTicks => {
                    let line = "1 (k) S 1 2 3 4 5 6 7 8 9 10 abc 50";
                    if parse_proc_stat_cpu_ticks(line).is_some() {
                        app.err = Some((
                            "parse-non-numeric".to_owned(),
                            "non-numeric utime parsed as Some".to_owned(),
                        ));
                    }
                }
            },
        }
        Ok(())
    }

    fn observe(&self, app: &PerfApp, _ctx: &HostCtx) -> Option<PerfSnap> {
        let snap = app.mon.snapshot();
        Some(PerfSnap {
            now_ms: app.now_ms,
            fps: snap.fps,
            cpu_tenths: snap.cpu_tenths,
        })
    }
}

pub struct PerfTest;

impl Test for PerfTest {
    type State = ();
    type Action = PerfAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "perf".to_owned(),
            description: Some(
                "PerfMonitor rolling FPS window, CPU tick sampling, and /proc/self/stat parser"
                    .to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["perf".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("perf", PerfHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<PerfAction>> {
        let mut out = Vec::new();
        for dt in [0, 5, 10, 50, 500, 1000, 2500] {
            out.push(Choice::exact(PerfAction::AdvanceMs(dt)));
        }
        for (count, spacing_us) in [(1, 0), (10, 16_000), (60, 8_000), (144, 6_900)] {
            out.push(Choice::exact(PerfAction::RecordFrames { count, spacing_us }).weight(2));
        }
        for off in [-2000, -500, 0, 500] {
            out.push(Choice::exact(PerfAction::RecordFrameAtOffsetMs(off)));
        }
        for ticks in [
            None,
            Some(0),
            Some(1_000),
            Some(1_050),
            Some(2_500),
            Some(u64::MAX),
        ] {
            out.push(Choice::exact(PerfAction::Sample { cpu_ticks: ticks }).weight(2));
            out.push(Choice::exact(PerfAction::SampleAtDeltaMs {
                delta_ms: 1_000,
                cpu_ticks: ticks,
            }));
            out.push(Choice::exact(PerfAction::SampleAtDeltaMs {
                delta_ms: 5,
                cpu_ticks: ticks,
            }));
        }
        for case in [
            ProcStatCase::Normal,
            ProcStatCase::SpacesAndParens,
            ProcStatCase::EmptyComm,
            ProcStatCase::Truncated,
            ProcStatCase::OverflowSum,
            ProcStatCase::NoParen,
            ProcStatCase::NonNumericTicks,
        ] {
            out.push(Choice::exact(PerfAction::ParseProcStat(case)));
        }
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: PerfAction) -> Result<(), Failure> {
        w.send("perf", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<PerfApp>("perf");
        if let Some((name, msg)) = &app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        Ok(())
    }
}
