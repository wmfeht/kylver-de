// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use kylver_protocol::automation::{
    Environment, Limits,
    command::{Predicate, Wait},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Code, Response, Session};
use crate::desktop::Desktop;

impl Session {
    pub(super) fn wait(&mut self, args: Value) -> Response {
        let limits = Limits::default();
        let wait = Wait::deserialize(args).map_err(|_| Code::InvalidArgument)?;
        wait.validate(&limits, Environment::Offline)?;
        let until = wait.until.ok_or(Code::InvalidArgument)?;
        if let Predicate::Audio { target, muted } = until {
            return self.wait_audio(&target, muted, wait.request_id);
        }
        self.require("inspect")?;
        if wait.request_id.is_some() {
            return Err(Code::Unsupported);
        }
        let budget = wait.timeout_ms.unwrap_or(limits.max_wait_ms);
        // Charge the requested timeout to fixture time and cap stalled rendering separately.
        let deadline = Instant::now() + Duration::from_millis(limits.max_wait_ms);
        match until {
            Predicate::Virtual { virtual_ms } => {
                let delta = virtual_ms
                    .checked_sub(self.desktop.now_ms)
                    .ok_or(Code::InvalidArgument)?;
                if delta > budget {
                    return Err(Code::Timeout);
                }
                self.advance_clock(delta, deadline)?;
            }
            Predicate::Surface { surface, stable_ms } => {
                self.wait_surface(&surface, stable_ms, budget, deadline)?
            }
            _ => return Err(Code::Unsupported),
        }
        self.observe(super::Op::DesktopSnapshot, json!({}))
    }

    fn wait_audio(&mut self, target: &str, muted: bool, request_id: Option<String>) -> Response {
        let mut observation = self.audio(Some(target))?;
        if let Some(key) = request_id {
            let record = self.history.get(&key).ok_or(Code::NotFound)?;
            if let Some(error) = &record.result.error {
                return Err(error.code);
            }
            observation["status"] = record.result.fields["status"].clone();
            observation["request_id"] = Value::String(key);
        }
        if observation["muted"] != muted {
            return Err(Code::Timeout);
        }
        Ok(observation)
    }

    fn advance_clock(&mut self, delta: u64, deadline: Instant) -> Result<(), Code> {
        if delta == 0 {
            return Ok(());
        }
        let outputs = self.desktop.outputs();
        self.desktop.deadline = Some(deadline);
        let advanced = self.desktop.advance(delta);
        self.desktop.deadline = None;
        self.controls.clear();
        self.revision += 1;
        if self.desktop.outputs() != outputs {
            self.audio_revision += 1;
        }
        if Instant::now() >= deadline {
            return Err(Code::Timeout);
        }
        advanced.map_err(|_| Code::Internal)
    }

    fn wait_surface(
        &mut self,
        surface: &str,
        stable_ms: u64,
        mut remaining: u64,
        deadline: Instant,
    ) -> Result<(), Code> {
        let mut previous = sample(&self.desktop, surface)?;
        let mut quiet = 0;
        while quiet < stable_ms {
            if remaining == 0 {
                return Err(Code::Timeout);
            }
            let step = 16.min(stable_ms - quiet).min(remaining);
            self.advance_clock(step, deadline)?;
            remaining -= step;
            let current = sample(&self.desktop, surface)?;
            if current == previous {
                quiet += step;
            } else {
                quiet = 0;
                previous = current;
            }
        }
        if Instant::now() >= deadline {
            return Err(Code::Timeout);
        }
        Ok(())
    }
}

fn sample(desktop: &Desktop, surface: &str) -> Result<([f64; 2], u32, image::RgbaImage), Code> {
    if desktop.surface() != surface {
        return Err(Code::StaleTarget);
    }
    let (origin, scale, _) = desktop.image_geometry();
    Ok((origin, scale, desktop.pixels().map_err(|_| Code::Internal)?))
}
