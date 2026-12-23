// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use kylver_protocol::automation::{
    Environment, Limits, Timing,
    command::{Predicate, Wait},
    read_frame,
};
use kylver_protocol::ipc::{CompositorSnapshot, WindowSummary};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Code, Isolated, Response, app::Dialog, input};

const STEP_MS: u64 = 16;

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "lowercase", deny_unknown_fields)]
enum Reply {
    Advanced { virtual_ms: u64 },
    Sampled { frame_id: u64 },
    Pending {},
    Bound { slot: usize },
    Blocked {},
}

enum Progress {
    Animating,
    Sampling(Duration),
}

struct Surface {
    id: u64,
    duration: Duration,
    last: Option<(WindowSummary, u64, Duration)>,
}

impl Surface {
    fn remaining(&mut self, window: &WindowSummary, frame: u64, now: Duration) -> Duration {
        let since = match &self.last {
            Some((previous, id, since)) if previous == window && *id == frame => *since,
            _ => {
                self.last = Some((window.clone(), frame, now));
                now
            }
        };
        self.duration.saturating_sub(now.saturating_sub(since))
    }
}

impl Isolated {
    pub(super) fn wait(&mut self, args: Value) -> Response {
        let limits = Limits::default();
        let wait = Wait::deserialize(args).map_err(|_| Code::InvalidArgument)?;
        wait.validate(&limits, Environment::Isolated)?;
        if wait.request_id.is_some() || wait.timeout_ms == Some(0) {
            return Err(Code::InvalidArgument);
        }
        let timeout = wait.timeout_ms.unwrap_or(limits.max_wait_ms);
        let started = Instant::now();
        let deadline = started
            + Duration::from_millis(if self.timing == Timing::Virtual {
                limits.max_wait_ms
            } else {
                timeout
            });
        let target = match wait.until.ok_or(Code::InvalidArgument)? {
            Predicate::Virtual { virtual_ms } => {
                self.advance_to(virtual_ms, timeout, deadline)?;
                return self.observation_before(deadline);
            }
            Predicate::Scene { .. } => None,
            Predicate::Surface { surface, stable_ms } => {
                if self.apps.is_empty() && self.timing == Timing::Realtime {
                    return Err(Code::Unsupported);
                }
                Some(Surface {
                    id: self.refs.resolve_window(&self.id, &surface)?,
                    duration: Duration::from_millis(stable_ms),
                    last: None,
                })
            }
            _ => return Err(Code::Unsupported),
        };
        self.wait_for_settlement(target, timeout, started, deadline)
    }

    fn wait_for_settlement(
        &mut self,
        mut target: Option<Surface>,
        timeout: u64,
        started: Instant,
        deadline: Instant,
    ) -> Response {
        let mut budget = if self.timing == Timing::Virtual {
            timeout
        } else {
            Limits::default().max_wait_ms
        };
        until_deadline(deadline, || {
            let scene = self.poll_snapshot(deadline)?;
            let progress = match &mut target {
                Some(surface) => self.sample(surface, &scene, started, deadline)?,
                None if scene.settling || scene.windows.iter().any(|w| w.settling) => {
                    Progress::Animating
                }
                None => return self.observation(&scene).map(Some),
            };
            let delay = match progress {
                Progress::Animating => Duration::from_millis(STEP_MS),
                Progress::Sampling(Duration::ZERO) => return self.observation(&scene).map(Some),
                Progress::Sampling(delay) => delay,
            };
            if self.timing == Timing::Virtual
                || (self.timing == Timing::Hybrid && matches!(progress, Progress::Animating))
            {
                self.step(delay.as_millis() as u64, &mut budget, deadline)?;
            } else {
                if self.timing == Timing::Hybrid && scene.settling && budget > 0 {
                    self.step(STEP_MS, &mut budget, deadline)?;
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(delay.min(Duration::from_millis(STEP_MS)).min(remaining));
            }
            Ok(None)
        })
    }

    pub(crate) fn settle_before(&mut self, deadline: Instant, budget_ms: u64) -> Response {
        self.require("inspect")?;
        self.wait_for_settlement(None, budget_ms, Instant::now(), deadline)
    }

    pub(crate) fn observation_before(&mut self, deadline: Instant) -> Response {
        self.require("inspect")?;
        until_deadline(deadline, || {
            let scene = self.poll_snapshot(deadline)?;
            self.observation(&scene).map(Some)
        })
    }

    fn host_reply(&mut self, request: Value, deadline: Instant) -> Result<Reply, Code> {
        let reply = input::exchange_until(&mut self.child, &request, deadline, |reader| {
            read_frame(reader, 128).ok().flatten()
        });
        match reply? {
            Some(Reply::Blocked {}) => Err(Code::Blocked),
            Some(reply) => Ok(reply),
            None => Err(Code::Unavailable),
        }
    }

    pub(super) fn verify_slot(
        &mut self,
        window: u64,
        expected: usize,
        deadline: Instant,
    ) -> Result<(), Code> {
        self.verify_owner(json!({"application_slot":window}), expected, deadline)
    }

    pub(super) fn verify_dialog(
        &mut self,
        dialog: Dialog,
        expected: usize,
        deadline: Instant,
    ) -> Result<(), Code> {
        self.verify_owner(
            json!({"dialog_owner":dialog.window, "parent":dialog.parent}),
            expected,
            deadline,
        )
    }

    fn verify_owner(
        &mut self,
        request: Value,
        expected: usize,
        deadline: Instant,
    ) -> Result<(), Code> {
        match self.host_reply(request, deadline)? {
            Reply::Bound { slot } if slot == expected => Ok(()),
            _ => Err(Code::Denied),
        }
    }

    fn advance_to(&mut self, target: u64, budget: u64, deadline: Instant) -> Result<(), Code> {
        if self.timing == Timing::Realtime {
            return Err(Code::Unsupported);
        }
        let delta = target
            .checked_sub(self.virtual_ms)
            .ok_or(Code::InvalidArgument)?;
        if delta > budget {
            return Err(Code::Timeout);
        }
        let reply = self.host_reply(json!({"advance_ms":delta}), deadline)?;
        if !matches!(reply, Reply::Advanced { virtual_ms } if virtual_ms == target) {
            return Err(Code::Unavailable);
        }
        self.virtual_ms = target;
        Ok(())
    }

    pub(super) fn sample_frame(&mut self, window: u64, deadline: Instant) -> Result<u64, Code> {
        self.poll_frame(window, deadline)?.ok_or(Code::Blocked)
    }

    fn poll_frame(&mut self, window: u64, deadline: Instant) -> Result<Option<u64>, Code> {
        match self.host_reply(json!({"sample":window}), deadline)? {
            Reply::Sampled { frame_id } => Ok(Some(frame_id)),
            Reply::Pending {} => Ok(None),
            _ => Err(Code::Unavailable),
        }
    }

    fn sample(
        &mut self,
        target: &mut Surface,
        scene: &CompositorSnapshot,
        started: Instant,
        deadline: Instant,
    ) -> Result<Progress, Code> {
        let window = scene
            .windows
            .iter()
            .find(|w| w.id == target.id)
            .ok_or(Code::StaleTarget)?;
        if self.apps.len() > 1 && !self.fixtures.contains(&target.id) {
            self.application_before(scene, target.id, deadline)?;
        }
        if window.stashed || scene.overview.as_ref().is_some_and(|o| o.active) {
            return Err(Code::Blocked);
        }
        if window.settling {
            target.last = None;
            return Ok(Progress::Animating);
        }
        let Some(frame_id) = self.poll_frame(target.id, deadline)? else {
            target.last = None;
            return Ok(Progress::Sampling(Duration::from_millis(STEP_MS)));
        };
        let now = if self.timing == Timing::Virtual {
            Duration::from_millis(self.virtual_ms)
        } else {
            started.elapsed()
        };
        Ok(Progress::Sampling(target.remaining(window, frame_id, now)))
    }

    fn step(&mut self, requested: u64, budget: &mut u64, deadline: Instant) -> Result<(), Code> {
        let ms = requested.min(STEP_MS).min(*budget);
        if ms == 0 {
            return Err(Code::Timeout);
        }
        let next = self.virtual_ms.checked_add(ms).ok_or(Code::Timeout)?;
        self.advance_to(next, *budget, deadline)?;
        *budget -= ms;
        Ok(())
    }
}

fn until_deadline<T>(
    deadline: Instant,
    mut poll: impl FnMut() -> Result<Option<T>, Code>,
) -> Result<T, Code> {
    while Instant::now() < deadline {
        let result = poll();
        if Instant::now() >= deadline {
            break;
        }
        if let Some(done) = result? {
            return Ok(done);
        }
    }
    Err(Code::Timeout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_stable_surface_restarts_on_damage_or_geometry_change() {
        let ms = Duration::from_millis;
        let mut target = Surface {
            id: 4,
            duration: ms(150),
            last: None,
        };
        let mut window = WindowSummary::default();
        assert_eq!(target.remaining(&window, 1, ms(0)), ms(150));
        assert_eq!(target.remaining(&window, 1, ms(149)), ms(1));
        assert_eq!(target.remaining(&window, 2, ms(150)), ms(150));
        window.geometry[0] += 1;
        assert_eq!(target.remaining(&window, 2, ms(260)), ms(150));
        assert_eq!(target.remaining(&window, 2, ms(410)), ms(0));
        for frame in 3..20 {
            assert_eq!(
                target.remaining(&window, frame, ms(410 + frame * 32)),
                ms(150)
            );
        }
    }

    #[test]
    fn isolated_scene_wait_rejects_late_settlement() {
        let delay = Duration::from_millis(5);
        for result in [Some(()), None] {
            let deadline = Instant::now() + delay;
            assert_eq!(
                until_deadline(deadline, || {
                    std::thread::sleep(delay + delay);
                    Ok(result)
                }),
                Err(Code::Timeout)
            );
        }
    }
}
