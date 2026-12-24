// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use kylver_protocol::automation::{
    ErrorCode as Code, Limits, MAX_REQUEST_BYTES, command::Replay as Request,
};
use serde_json::{Value, json};

use super::Replay;
use crate::desktop::{ACTION_SETTLE_MS, FIXTURE_START_MS, POINTER_SETTLE_MS};
use crate::scenario::{self, Run, Step};

fn preflight(request: &Request, limits: &Limits) -> Result<(Run, Vec<u64>), Code> {
    if request.steps.len() > limits.max_sequence_steps {
        return Err(Code::InvalidArgument);
    }
    let mut source = serde_json::to_string(&request.header).map_err(|_| Code::Internal)?;
    for step in &request.steps {
        source.push('\n');
        source.push_str(&serde_json::to_string(step).map_err(|_| Code::Internal)?);
    }
    if source.len() > MAX_REQUEST_BYTES / 4 {
        return Err(Code::InvalidArgument);
    }
    let run = scenario::parse(&source)
        .map_err(|_| Code::InvalidArgument)?
        .into_iter()
        .find(|r| r.variant.id == request.variant)
        .ok_or(Code::InvalidArgument)?;
    let total: u64 = run.steps.iter().map(virtual_delay).sum();
    if total > limits.max_wait_ms {
        return Err(Code::InvalidArgument);
    }
    let gaps = gaps(request, &run, limits.max_wait_ms - total)?;
    Ok((run, gaps))
}

fn gaps(request: &Request, run: &Run, mut budget: u64) -> Result<Vec<u64>, Code> {
    if !request.preserve_timing {
        return Ok(vec![0; run.steps.len()]);
    }
    let expected = request
        .expected_trace
        .as_ref()
        .filter(|entries| entries.len() == run.steps.len())
        .ok_or(Code::InvalidArgument)?;
    let mut previous = FIXTURE_START_MS;
    let mut gaps = Vec::with_capacity(expected.len());
    for (entry, step) in expected.iter().zip(run.steps.iter()) {
        let start = entry["start_ms"].as_u64().ok_or(Code::InvalidArgument)?;
        let end = entry["at_ms"].as_u64().ok_or(Code::InvalidArgument)?;
        let gap = start.checked_sub(previous).ok_or(Code::InvalidArgument)?;
        budget = budget.checked_sub(gap).ok_or(Code::InvalidArgument)?;
        let elapsed = end.checked_sub(start).ok_or(Code::InvalidArgument)?;
        if elapsed
            > virtual_delay(step) + scenario::REPLY_DELAY_MS + ACTION_SETTLE_MS + POINTER_SETTLE_MS
        {
            return Err(Code::InvalidArgument);
        }
        gaps.push(gap);
        previous = end;
    }
    Ok(gaps)
}

fn virtual_delay(step: &Step) -> u64 {
    match step {
        Step::Wait { timeout_ms, .. } => *timeout_ms,
        Step::Tick { tick } => tick.ms,
        Step::Fault {
            fault: scenario::Fault::DelayReply,
        } => scenario::REPLY_DELAY_MS,
        _ => 0,
    }
}

pub(crate) fn execute(request: Request, dry_run: bool) -> Result<Value, Code> {
    if dry_run || request.dry_run {
        return Err(Code::Unsupported);
    }
    let limits = Limits::default();
    let deadline = Instant::now() + Duration::from_millis(limits.max_sequence_ms);
    let (run, gaps) = preflight(&request, &limits)?;
    let mut replay = Replay::new(&run).map_err(|_| Code::Unavailable)?;
    replay.session.desktop.deadline = Some(deadline);
    let divergence = replay.compare(&run, request.expected_trace.as_deref(), &gaps, deadline)?;
    // Keep room to send the trace back alongside the scenario on the next request.
    if serde_json::to_vec(&replay.trace)
        .map_err(|_| Code::Internal)?
        .len()
        > MAX_REQUEST_BYTES / 2
    {
        return Err(Code::FrameTooLarge);
    }
    Ok(json!({
        "environment":"offline", "scenario":run.scenario,
        "fixture":run.fixture.as_str(), "variant":run.variant, "trace":replay.trace,
        "status":if divergence.is_some() {"diverged"} else {"passed"},
        "first_divergence":divergence
    }))
}

impl Replay {
    fn compare(
        &mut self,
        run: &Run,
        expected: Option<&[Value]>,
        gaps: &[u64],
        deadline: Instant,
    ) -> Result<Option<usize>, Code> {
        for (index, step) in run.steps.iter().enumerate() {
            if Instant::now() >= deadline {
                return Err(Code::Timeout);
            }
            self.session.desktop.advance(gaps[index]).map_err(|_| {
                if Instant::now() >= deadline {
                    Code::Timeout
                } else {
                    Code::Unavailable
                }
            })?;
            let line = index + 2;
            let result = self.record(line, step);
            if Instant::now() >= deadline {
                return Err(Code::Timeout);
            }
            if result.is_err()
                || expected.is_some_and(|trace| trace.get(index) != self.trace.last())
            {
                return Ok(Some(line));
            }
        }
        Ok(expected
            .filter(|trace| trace.len() > run.steps.len())
            .map(|_| run.steps.len() + 2))
    }
}
