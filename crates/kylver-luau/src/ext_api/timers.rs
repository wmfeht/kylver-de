// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use mlua::{Function, Lua, Table};

use super::{ApiContext, LocalTimerQueue, ScheduledLocalTimer, host_err};
use crate::error::HostError;
use crate::ext_manifest::ExtensionCapability;
use crate::host_bridge::{MAX_TIMER_MS, MAX_TIMERS_PER_EXT, TimerSpec};

impl LocalTimerQueue {
    pub(crate) fn schedule(
        &mut self,
        ext_id: &str,
        spec: TimerSpec,
        now: Instant,
    ) -> Result<String, HostError> {
        let active_for_ext = self.timers.iter().filter(|t| t.ext_id == ext_id).count();
        if active_for_ext >= MAX_TIMERS_PER_EXT {
            return Err(HostError::OperationFailed(format!(
                "extension '{ext_id}' exceeded maximum active timers ({MAX_TIMERS_PER_EXT})"
            )));
        }
        self.next_id = self.next_id.wrapping_add(1);
        let id = format!("timer-{}-{ext_id}", self.next_id);
        let delay = timer_spec_duration(&spec);
        self.timers.push(ScheduledLocalTimer {
            id: id.clone(),
            ext_id: ext_id.to_owned(),
            spec,
            next_fire: now + delay,
        });
        Ok(id)
    }

    pub(crate) fn cancel(&mut self, ext_id: &str, timer_id: &str) -> bool {
        let before = self.timers.len();
        self.timers
            .retain(|t| !(t.ext_id == ext_id && t.id == timer_id));
        self.timers.len() != before
    }

    pub(crate) fn cancel_all(&mut self, ext_id: &str) -> usize {
        let before = self.timers.len();
        self.timers.retain(|t| t.ext_id != ext_id);
        before - self.timers.len()
    }

    /// Collects all timers due at or before `now`, removing one-shot timers and rescheduling
    /// repeating timers.
    pub(crate) fn pop_due(&mut self, now: Instant) -> Vec<(String, String, String)> {
        let mut fired = Vec::new();
        let mut remaining = Vec::with_capacity(self.timers.len());
        for mut timer in self.timers.drain(..) {
            if timer.next_fire <= now {
                let topic = timer.spec.topic().to_owned();
                fired.push((timer.ext_id.clone(), timer.id.clone(), topic));
                match &timer.spec {
                    TimerSpec::AfterMs { .. } => {
                        // One-shot timer is consumed.
                    }
                    TimerSpec::EveryMs { interval_ms, .. } => {
                        timer.next_fire = now + Duration::from_millis(*interval_ms);
                        remaining.push(timer);
                    }
                    TimerSpec::WallClock { step_ms, .. } => {
                        timer.next_fire = now + Duration::from_millis(*step_ms);
                        remaining.push(timer);
                    }
                }
            } else {
                remaining.push(timer);
            }
        }
        self.timers = remaining;
        fired
    }
}

fn timer_spec_duration(spec: &TimerSpec) -> Duration {
    match spec {
        TimerSpec::AfterMs { delay_ms, .. } => Duration::from_millis(*delay_ms),
        TimerSpec::EveryMs { interval_ms, .. } => Duration::from_millis(*interval_ms),
        TimerSpec::WallClock { step_ms, .. } => Duration::from_millis(*step_ms),
    }
}

fn sanitize_luau_timer_ms(raw: f64) -> u64 {
    if raw.is_nan() || raw <= 0.0 {
        0
    } else if !raw.is_finite() || raw > MAX_TIMER_MS as f64 {
        u64::MAX
    } else {
        raw.floor() as u64
    }
}

fn schedule_timer_with_fallback(ctx: &ApiContext, spec: TimerSpec) -> mlua::Result<String> {
    match ctx.with_host_io(|| ctx.host.timer_schedule(&ctx.ext_id, spec.clone())) {
        Ok(id) => Ok(id),
        Err(HostError::Unsupported(_)) => {
            let mut queue = ctx
                .local_timers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            queue
                .schedule(&ctx.ext_id, spec, Instant::now())
                .map_err(host_err)
        }
        Err(err) => Err(host_err(err)),
    }
}

pub(super) fn build_timer_table(lua: &Lua, ctx: &ApiContext) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    register_timer_schedules(lua, ctx, &t)?;
    {
        let c = ctx.clone();
        t.set(
            "cancel",
            lua.create_function(move |_, timer_id: String| {
                c.require_cap(ExtensionCapability::Timer, "shell.timer.cancel")?;
                match c.with_host_io(|| c.host.timer_cancel(&c.ext_id, &timer_id)) {
                    Ok(removed) => Ok(removed),
                    Err(HostError::Unsupported(_)) => {
                        let mut queue = c
                            .local_timers
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        Ok(queue.cancel(&c.ext_id, &timer_id))
                    }
                    Err(err) => Err(host_err(err)),
                }
            })?,
        )?;
    }
    Ok(t)
}

fn register_timer_schedules(lua: &Lua, ctx: &ApiContext, t: &Table) -> mlua::Result<()> {
    {
        let c = ctx.clone();
        t.set(
            "after_ms",
            lua.create_function(
                move |lua, (delay_ms, topic, cb): (f64, String, Option<Function>)| {
                    c.require_cap(ExtensionCapability::Timer, "shell.timer.after_ms")?;
                    let spec = TimerSpec::AfterMs {
                        delay_ms: sanitize_luau_timer_ms(delay_ms),
                        topic: topic.clone(),
                    }
                    .clamp_with_warn(&c.ext_id);
                    let timer_id = schedule_timer_with_fallback(&c, spec)?;
                    c.subscribe(lua, topic, cb)?;
                    Ok(timer_id)
                },
            )?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "every_ms",
            lua.create_function(
                move |lua, (interval_ms, topic, cb): (f64, String, Option<Function>)| {
                    c.require_cap(ExtensionCapability::Timer, "shell.timer.every_ms")?;
                    let spec = TimerSpec::EveryMs {
                        interval_ms: sanitize_luau_timer_ms(interval_ms),
                        topic: topic.clone(),
                    }
                    .clamp_with_warn(&c.ext_id);
                    let timer_id = schedule_timer_with_fallback(&c, spec)?;
                    c.subscribe(lua, topic, cb)?;
                    Ok(timer_id)
                },
            )?,
        )?;
    }
    {
        let c = ctx.clone();
        t.set(
            "wall_clock",
            lua.create_function(
                move |lua, (step_ms, topic, cb): (f64, Option<String>, Option<Function>)| {
                    c.require_cap(ExtensionCapability::Timer, "shell.timer.wall_clock")?;
                    let resolved_topic = topic.unwrap_or_else(|| "timer.wall_clock".to_owned());
                    let spec = TimerSpec::WallClock {
                        step_ms: sanitize_luau_timer_ms(step_ms),
                        topic: resolved_topic.clone(),
                    }
                    .clamp_with_warn(&c.ext_id);
                    let timer_id = schedule_timer_with_fallback(&c, spec)?;
                    c.subscribe(lua, resolved_topic, cb)?;
                    Ok(timer_id)
                },
            )?,
        )?;
    }
    Ok(())
}
