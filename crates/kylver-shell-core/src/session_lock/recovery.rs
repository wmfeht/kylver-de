// SPDX-License-Identifier: MIT

//! Rune frame acknowledgement deadlines and bounded fallback stages.

use super::surface::RuneTarget;
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RuneRecoveryTrigger {
    /// `kylver_rune_surface_v1.frame_done` did not arrive within `frame_ack_timeout`.
    FrameAckTimeout,
    /// `CpuPanelRuntime::step_frame` failed synchronously inside `render_and_commit_surface`.
    StepError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RuneRecoveryAction {
    /// Disable wallpaper and rebuild a compact v1 gradient-only Rune ring.
    RetryGradientOnlyRune,
    /// Destroy `kylver_rune_surface_v1` and switch the lock surface to `wl_shm` CPU fallback.
    FallbackToWlShm,
    /// No `wl_shm` is available after an async `FrameAckTimeout`; clear in-flight gate and retry once.
    ResyncRuneOnce,
    /// Already in gradient-only Rune mode with no `wl_shm` during a synchronous `StepError`;
    /// clear in-flight state and stop without recursing into `render_and_commit_surface`.
    AbortWithoutRecursing,
}

pub(super) const fn plan_rune_recovery_action(
    can_drop_wallpaper: bool,
    has_shm: bool,
    trigger: RuneRecoveryTrigger,
) -> RuneRecoveryAction {
    if can_drop_wallpaper {
        RuneRecoveryAction::RetryGradientOnlyRune
    } else if has_shm {
        RuneRecoveryAction::FallbackToWlShm
    } else {
        match trigger {
            RuneRecoveryTrigger::FrameAckTimeout => RuneRecoveryAction::ResyncRuneOnce,
            RuneRecoveryTrigger::StepError => RuneRecoveryAction::AbortWithoutRecursing,
        }
    }
}

pub(super) fn next_rune_ack_remaining(
    in_flight_timestamps: impl IntoIterator<Item = Option<Instant>>,
    now: Instant,
    timeout: Duration,
) -> Option<Duration> {
    let mut min_remaining: Option<Duration> = None;
    for since in in_flight_timestamps.into_iter().flatten() {
        let elapsed = now.saturating_duration_since(since);
        let rem = timeout.saturating_sub(elapsed);
        min_remaining = Some(min_remaining.map_or(rem, |cur| cur.min(rem)));
    }
    min_remaining
}

impl LockSurfaceSlot {
    fn in_flight_since(&self) -> Option<Instant> {
        match &self.backend {
            LockSurfaceBackend::Rune {
                in_flight_since, ..
            } => *in_flight_since,
            LockSurfaceBackend::Shm { .. } => None,
        }
    }

    pub(super) fn clear_in_flight(&mut self, resync: bool) {
        if let LockSurfaceBackend::Rune {
            runtime,
            in_flight_since,
            ..
        } = &mut self.backend
        {
            runtime.on_frame_done(0, runtime.frame_seq());
            if resync {
                runtime.force_full_atlas_resync();
            }
            *in_flight_since = None;
        }
    }
}

impl WaylandLockState {
    pub(super) fn cancel_frame_ack_timer_if_idle(&mut self) {
        let any_in_flight = self
            .surfaces
            .values()
            .any(|slot| slot.in_flight_since().is_some());
        if !any_in_flight && let Some(token) = self.frame_ack_timer_token.take() {
            self.loop_handle.remove(token);
        }
    }

    pub(super) fn ensure_frame_ack_timer(&mut self, qh: &QueueHandle<Self>) {
        if self.frame_ack_timer_token.is_some() || self.should_exit {
            return;
        }
        let timeout = self.frame_ack_timeout.max(Duration::from_millis(10));
        let qh_ack = qh.clone();
        let timer = Timer::from_duration(timeout);
        if let Ok(token) = self
            .loop_handle
            .insert_source(timer, move |_, _, st| st.check_frame_deadlines(&qh_ack))
        {
            self.frame_ack_timer_token = Some(token);
        }
    }

    fn check_frame_deadlines(&mut self, qh: &QueueHandle<Self>) -> TimeoutAction {
        if self.should_exit {
            self.frame_ack_timer_token = None;
            return TimeoutAction::Drop;
        }
        let now = Instant::now();
        let stalled: Vec<u32> = self
            .surfaces
            .iter()
            .filter_map(|(&id, slot)| {
                let since = slot.in_flight_since()?;
                (now.saturating_duration_since(since) >= self.frame_ack_timeout).then_some(id)
            })
            .collect();
        for id in stalled {
            self.recover_stalled_rune_surface(id, qh, RuneRecoveryTrigger::FrameAckTimeout);
        }
        let min_remaining = next_rune_ack_remaining(
            self.surfaces.values().map(LockSurfaceSlot::in_flight_since),
            Instant::now(),
            self.frame_ack_timeout,
        );
        if let Some(rem) = min_remaining {
            TimeoutAction::ToDuration(rem.max(Duration::from_millis(10)))
        } else {
            self.frame_ack_timer_token = None;
            TimeoutAction::Drop
        }
    }

    /// Recovers a lock surface whose `kylver_rune_surface_v1` ring/commit failed or timed out
    /// waiting for `frame_done`, preventing a permanent black-screen deadlock while strictly
    /// bounding synchronous re-entry:
    /// 1. First, if a wallpaper was active on the Rune surface, disable wallpaper and rebuild a
    ///    minimal v1 `CpuPanelRuntime` (no image region) so a compact gradient-only ring attaches.
    /// 2. Otherwise, if `wl_shm` is available, seamlessly switch the surface to `wl_shm` fallback
    ///    (destroying `rune_surface`) and commit a CPU-rasterized lock frame immediately.
    /// 3. If `wl_shm` is unavailable: on asynchronous [`RuneRecoveryTrigger::FrameAckTimeout`],
    ///    unblock the in-flight gate and retry once; on synchronous
    ///    [`RuneRecoveryTrigger::StepError`], log and return without recursing into
    ///    `render_and_commit_surface` so persistent step errors cannot overflow the stack.
    pub(super) fn recover_stalled_rune_surface(
        &mut self,
        output_id: u32,
        qh: &QueueHandle<Self>,
        trigger: RuneRecoveryTrigger,
    ) {
        let Some((width, height)) = self
            .surfaces
            .get(&output_id)
            .and_then(|s| s.configured_size)
        else {
            return;
        };
        let target = self.rune_target(output_id, (width, height));
        let can_drop_wallpaper = self.can_drop_wallpaper(output_id);
        let mut action = plan_rune_recovery_action(can_drop_wallpaper, self.shm.is_some(), trigger);

        if action == RuneRecoveryAction::RetryGradientOnlyRune {
            if self.retry_gradient(target) {
                self.render_and_commit_surface(output_id, qh);
                return;
            }
            action = plan_rune_recovery_action(false, self.shm.is_some(), trigger);
        }

        match action {
            RuneRecoveryAction::FallbackToWlShm => {
                self.switch_to_shm(output_id, (width, height));
                self.render_and_commit_surface(output_id, qh);
            }
            RuneRecoveryAction::ResyncRuneOnce => {
                tracing::warn!(
                    output_id,
                    "kylver_rune_surface_v1 lock surface frame_done timed out and wl_shm is unavailable; retrying full resync"
                );
                if let Some(slot) = self.surfaces.get_mut(&output_id) {
                    slot.clear_in_flight(true);
                }
                self.render_and_commit_surface(output_id, qh);
            }
            RuneRecoveryAction::AbortWithoutRecursing
            | RuneRecoveryAction::RetryGradientOnlyRune => {
                tracing::error!(
                    output_id,
                    "kylver_rune_surface_v1 step_frame failed in gradient-only mode and wl_shm is unavailable; halting synchronous retry"
                );
                if let Some(slot) = self.surfaces.get_mut(&output_id) {
                    slot.clear_in_flight(false);
                }
                self.cancel_frame_ack_timer_if_idle();
            }
        }
    }

    fn can_drop_wallpaper(&self, output_id: u32) -> bool {
        let has_wallpaper = self.backdrop.is_loaded();
        self.surfaces.get(&output_id).is_some_and(|slot| {
            matches!(
                &slot.backend,
                LockSurfaceBackend::Rune {
                    wallpaper_disabled: false,
                    runtime,
                    ..
                } if runtime.ring_layout().image_region_bytes() > 0 || has_wallpaper
            )
        })
    }

    fn retry_gradient(&mut self, target: RuneTarget) -> bool {
        let output_id = target.output.output_id;
        let (width, height) = (target.output.width, target.output.height);
        let fresh_runtime = match self.build_rune_runtime(target) {
            Ok(runtime) => runtime,
            Err(err) => {
                tracing::warn!(
                    output_id,
                    error = %err,
                    "failed to allocate gradient-only Rune runtime during recovery; advancing fallback stage"
                );
                return false;
            }
        };
        tracing::warn!(
            output_id,
            width,
            height,
            "kylver_rune_surface_v1 lock frame stalled or failed with wallpaper; retrying gradient-only Rune ring"
        );
        if let Some(slot) = self.surfaces.get_mut(&output_id)
            && let LockSurfaceBackend::Rune {
                runtime,
                in_flight_since,
                wallpaper_disabled,
                ..
            } = &mut slot.backend
        {
            **runtime = fresh_runtime;
            *in_flight_since = None;
            *wallpaper_disabled = true;
        }
        true
    }

    fn switch_to_shm(&mut self, output_id: u32, (width, height): (u32, u32)) {
        tracing::warn!(
            output_id,
            width,
            height,
            "kylver_rune_surface_v1 lock surface did not acknowledge frame; falling back to wl_shm"
        );
        if let Some(slot) = self.surfaces.get_mut(&output_id) {
            let prev = std::mem::replace(&mut slot.backend, LockSurfaceBackend::shm());
            if let LockSurfaceBackend::Rune { rune_surface, .. } = prev {
                rune_surface.destroy();
            }
        }
        self.cancel_frame_ack_timer_if_idle();
    }
}
