// SPDX-License-Identifier: MIT

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use kylver_compositor::perf::{PerfMonitor, parse_proc_stat_cpu_ticks};
use kylver_core::OutputId;
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PerfAction {
    AdvanceMs(u64),
    RecordFrames {
        output_id: u32,
        count: u16,
        spacing_us: u64,
    },
    RecordFrameAtOffsetMs {
        output_id: u32,
        offset_ms: i64,
    },
    RemoveOutput(u32),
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
    pub frame_timestamps_ms: BTreeMap<OutputId, Vec<u64>>,
    pub tracked_outputs: Vec<OutputId>,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PerfSnap {
    pub now_ms: u64,
    pub fps: u32,
    pub cpu_tenths: u32,
    pub tracked_outputs: usize,
}

pub struct PerfHost;

impl PerfApp {
    fn record_frames(&mut self, output_id: u32, count: u16, spacing_us: u64) {
        let out = OutputId(output_id);
        if !self.tracked_outputs.contains(&out) {
            self.tracked_outputs.push(out);
        }
        let log = self.frame_timestamps_ms.entry(out).or_default();
        for i in 0..count {
            let ts_us = self
                .now_ms
                .saturating_mul(1_000)
                .saturating_add(u64::from(i).saturating_mul(spacing_us));
            let ts = self.base + Duration::from_micros(ts_us);
            self.mon.record_frame_for_output_at(out, ts);
            log.push(ts_us / 1_000);
        }
        let advance_us = u64::from(count).saturating_mul(spacing_us);
        self.now_ms = self.now_ms.saturating_add(advance_us / 1_000);
    }

    fn record_offset(&mut self, output_id: u32, offset: i64) {
        let out = OutputId(output_id);
        if !self.tracked_outputs.contains(&out) {
            self.tracked_outputs.push(out);
        }
        let target_ms = if offset < 0 {
            self.now_ms.saturating_sub(offset.unsigned_abs())
        } else {
            self.now_ms.saturating_add(offset as u64)
        };
        let ts = self.base + Duration::from_millis(target_ms);
        self.mon.record_frame_for_output_at(out, ts);
        self.frame_timestamps_ms
            .entry(out)
            .or_default()
            .push(target_ms);
    }

    fn remove_output(&mut self, output_id: u32) {
        let out = OutputId(output_id);
        self.mon.remove_output(out);
        self.frame_timestamps_ms.remove(&out);
        self.tracked_outputs.retain(|&id| id != out);
        if self.mon.output_fps(out).is_some() {
            self.err = Some((
                "remove-output-clears-fps".to_owned(),
                format!("output {out:?} still present in output_fps after remove_output"),
            ));
            return;
        }
        self.check_max_fps();
    }

    fn output_fps_map(&self) -> BTreeMap<OutputId, Option<u32>> {
        self.tracked_outputs
            .iter()
            .map(|&id| (id, self.mon.output_fps(id)))
            .collect()
    }

    fn check_max_fps(&mut self) {
        let expected_max = self
            .tracked_outputs
            .iter()
            .filter_map(|&id| self.mon.output_fps(id))
            .max()
            .unwrap_or(0);
        let actual = self.mon.snapshot().fps;
        if actual != expected_max {
            self.err = Some((
                "max-output-fps".to_owned(),
                format!("snapshot.fps={actual} != max(output_fps)={expected_max}"),
            ));
        }
    }

    fn sample(&mut self, cpu_ticks: Option<u64>) {
        let before = self.mon.snapshot();
        let before_outputs = self.output_fps_map();
        let ts = self.base + Duration::from_millis(self.now_ms);
        let changed = self.mon.sample_with(ts, cpu_ticks);
        let after = self.mon.snapshot();
        let after_outputs = self.output_fps_map();
        let expected_changed = before != after || before_outputs != after_outputs;
        if changed != expected_changed {
            self.err = Some((
                "sample-changed-flag".to_owned(),
                format!(
                    "sample_with returned changed={changed} but before={before:?} after={after:?} outputs {before_outputs:?}->{after_outputs:?}"
                ),
            ));
            return;
        }
        self.check_max_fps();
        self.last_sample_ms = self.now_ms;
    }

    fn sample_at_delta(&mut self, delta_ms: u64, cpu_ticks: Option<u64>) {
        self.now_ms = self.now_ms.saturating_add(delta_ms);
        self.sample(cpu_ticks);
        if self.err.is_some() {
            return;
        }
        let has_recent_frame = self
            .frame_timestamps_ms
            .values()
            .flatten()
            .any(|&t| self.now_ms.saturating_sub(t) <= 1_000);
        let after = self.mon.snapshot();
        if !has_recent_frame && after.fps != 0 {
            self.err = Some((
                "idle-fps-zero".to_owned(),
                format!(
                    "no frames within 1s of now_ms={} but fps={}",
                    self.now_ms, after.fps
                ),
            ));
        }
    }

    fn check_ticks(&mut self, line: &str, expected: u64, label: &str) {
        if parse_proc_stat_cpu_ticks(line) != Some(expected) {
            self.err = Some((
                label.to_owned(),
                format!("got {:?}", parse_proc_stat_cpu_ticks(line)),
            ));
        }
    }

    fn check_proc_stat(&mut self, case: ProcStatCase) {
        match case {
            ProcStatCase::Normal => {
                let line = "123 (kylver) S 1 1 1 0 -1 0 0 0 0 0 100 50 0 0";
                self.check_ticks(line, 150, "parse-normal");
            }
            ProcStatCase::SpacesAndParens => {
                let line = "42 (a (b) c) R 1 2 3 4 5 6 7 8 9 10 200 75 0";
                self.check_ticks(line, 275, "parse-parens");
            }
            ProcStatCase::EmptyComm => {
                let line = "1 () S 1 2 3 4 5 6 7 8 9 10 11 22 0";
                self.check_ticks(line, 33, "parse-empty-comm");
            }
            ProcStatCase::OverflowSum => {
                let line = format!("1 (k) S 1 2 3 4 5 6 7 8 9 10 {} 100", u64::MAX - 10);
                self.check_ticks(&line, u64::MAX, "parse-overflow-saturates");
            }
            ProcStatCase::Truncated => {
                let line = "1 (kylver) S 1 2 3";
                if parse_proc_stat_cpu_ticks(line).is_some() {
                    self.err = Some((
                        "parse-truncated".to_owned(),
                        "truncated line parsed as Some".to_owned(),
                    ));
                }
            }
            ProcStatCase::NoParen => {
                if parse_proc_stat_cpu_ticks("1 kylver S 1 2 3 4 5 6 7 8 9 10 11 12").is_some() {
                    self.err = Some((
                        "parse-no-paren".to_owned(),
                        "line without ')' parsed as Some".to_owned(),
                    ));
                }
            }
            ProcStatCase::NonNumericTicks => {
                let line = "1 (k) S 1 2 3 4 5 6 7 8 9 10 abc 50";
                if parse_proc_stat_cpu_ticks(line).is_some() {
                    self.err = Some((
                        "parse-non-numeric".to_owned(),
                        "non-numeric utime parsed as Some".to_owned(),
                    ));
                }
            }
        }
    }
}

impl Host for PerfHost {
    type App = PerfApp;
    type Action = PerfAction;
    type Reply = ();
    type Snap = PerfSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<PerfApp, Failure> {
        let base = Instant::now();
        let mut mon = PerfMonitor::new();
        let start = base + Duration::from_millis(10_000);
        let _ = mon.sample_with(start, Some(1_000));
        Ok(PerfApp {
            mon,
            base,
            now_ms: 10_000,
            last_sample_ms: 10_000,
            frame_timestamps_ms: BTreeMap::new(),
            tracked_outputs: Vec::new(),
            err: None,
        })
    }

    fn act(&self, app: &mut PerfApp, action: PerfAction, _ctx: &HostCtx) -> Result<(), Failure> {
        app.err = None;
        match action {
            PerfAction::AdvanceMs(dt) => {
                app.now_ms = app.now_ms.saturating_add(dt);
            }
            PerfAction::RecordFrames {
                output_id,
                count,
                spacing_us,
            } => app.record_frames(output_id, count, spacing_us),
            PerfAction::RecordFrameAtOffsetMs {
                output_id,
                offset_ms,
            } => app.record_offset(output_id, offset_ms),
            PerfAction::RemoveOutput(output_id) => app.remove_output(output_id),
            PerfAction::Sample { cpu_ticks } => app.sample(cpu_ticks),
            PerfAction::SampleAtDeltaMs {
                delta_ms,
                cpu_ticks,
            } => app.sample_at_delta(delta_ms, cpu_ticks),
            PerfAction::ParseProcStat(case) => app.check_proc_stat(case),
        }
        Ok(())
    }

    fn observe(&self, app: &PerfApp, _ctx: &HostCtx) -> Option<PerfSnap> {
        let snap = app.mon.snapshot();
        Some(PerfSnap {
            now_ms: app.now_ms,
            fps: snap.fps,
            cpu_tenths: snap.cpu_tenths,
            tracked_outputs: app.tracked_outputs.len(),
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
                "PerfMonitor multi-output rolling FPS window, CPU tick sampling, and /proc/self/stat parser"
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
        for output_id in [1, 2] {
            for (count, spacing_us) in [(1, 0), (10, 16_000), (60, 8_000), (144, 6_900)] {
                out.push(
                    Choice::exact(PerfAction::RecordFrames {
                        output_id,
                        count,
                        spacing_us,
                    })
                    .weight(2),
                );
            }
            for offset_ms in [-2000, -500, 0, 500] {
                out.push(Choice::exact(PerfAction::RecordFrameAtOffsetMs {
                    output_id,
                    offset_ms,
                }));
            }
            out.push(Choice::exact(PerfAction::RemoveOutput(output_id)));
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
