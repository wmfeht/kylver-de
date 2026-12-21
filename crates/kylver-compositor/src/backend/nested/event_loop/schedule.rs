// SPDX-License-Identifier: MIT

//! Level-triggered readiness wakes one compositor turn. Only the frame clock grants a draw.

use super::{
    FrameResult, NESTED_FRAME_INTERVAL, NestedBackend, NestedDpmsRenderAction,
    compute_nested_wait_interval,
};
use anyhow::Context;
use smithay::reexports::{
    calloop::{EventLoop, Interest, Mode, PostAction, generic::Generic},
    wayland_server::{Display, ListeningSocket},
};
use std::{
    os::fd::{AsFd, OwnedFd},
    time::{Duration, Instant},
};

pub(super) struct Scheduler {
    poll: EventLoop<'static, ()>,
}

impl Scheduler {
    pub(super) fn new(backend: &mut NestedBackend) -> anyhow::Result<Self> {
        let scheduler = Self::wayland(&backend.listener, &mut backend.display)?;
        scheduler.watch(backend.event_loop.as_fd().try_clone_to_owned()?, "winit")?;
        scheduler.watch(backend.signal_watcher.poll_fd()?, "shutdown")?;
        scheduler.watch(
            backend.session.security_contexts.poll_fd()?,
            "security contexts",
        )?;
        if let Some(ipc) = &backend.session.ipc_server {
            for fd in ipc.poll_fds()? {
                scheduler.watch(fd, "IPC")?;
            }
        }
        if let Some(xwayland) = &backend.session.xwayland {
            scheduler.watch(xwayland.poll_fd()?, "XWayland")?;
        }
        Ok(scheduler)
    }

    fn wayland<D: 'static>(
        listener: &ListeningSocket,
        display: &mut Display<D>,
    ) -> anyhow::Result<Self> {
        let scheduler = Self {
            poll: EventLoop::try_new().context("failed to create nested event loop")?,
        };
        scheduler.watch(listener.as_fd().try_clone_to_owned()?, "Wayland listener")?;
        let clients = display.backend().poll_fd().try_clone_to_owned()?;
        scheduler.watch(clients, "Wayland clients")?;
        Ok(scheduler)
    }

    // The owning subsystems drain their descriptors in the next turn, outside calloop.
    fn watch(&self, fd: OwnedFd, name: &str) -> anyhow::Result<()> {
        self.poll
            .handle()
            .insert_source(Generic::new(fd, Interest::READ, Mode::Level), |_, _, ()| {
                Ok(PostAction::Continue)
            })
            .map_err(|err| anyhow::anyhow!("failed to register nested {name} source: {err}"))?;
        Ok(())
    }

    pub(super) fn wait(&mut self, timeout: Duration) -> anyhow::Result<()> {
        self.poll
            .dispatch(timeout, &mut ())
            .context("nested event loop dispatch failed")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Work {
    ProtocolOnly,
    Frame,
    Recording,
}

type RecordingDeadline = (u64, Instant);

/// The ordering of protocol flushes, rendering and callback delivery is independent
/// of the GPU and the host window.
pub(super) trait FrameTarget {
    fn flush_clients(&mut self) -> anyhow::Result<()>;
    fn draw_frame(&mut self, action: NestedDpmsRenderAction) -> anyhow::Result<FrameResult>;
    fn record_frame(&mut self) -> anyhow::Result<()>;
    fn frame_callbacks(&mut self, sent_visible_frame_callbacks: bool);
}

pub(super) struct FramePace {
    next: Instant,
    last_attempt: Option<RecordingDeadline>,
}

impl FramePace {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            next: now,
            last_attempt: None,
        }
    }

    fn take_frame(&mut self, now: Instant) -> bool {
        if now < self.next {
            return false;
        }
        // Rebase after overruns rather than granting a burst of catch-up frames.
        self.next = now + NESTED_FRAME_INTERVAL;
        true
    }

    fn frame_finished(&mut self, now: Instant, swap: Duration) {
        // A 16 ms clock slightly outruns a 60 Hz FIFO. Give back at most the
        // difference when present blocks, never the whole render or swap time.
        let slack = Duration::from_secs(1) / 60 - NESTED_FRAME_INTERVAL;
        if now >= self.next {
            // Leave a short dispatch window even after a multi-refresh stall.
            self.next = now + slack;
        } else {
            self.next += swap.saturating_sub(slack).min(slack);
        }
    }

    pub(super) fn remaining(&self, now: Instant) -> Duration {
        self.next.saturating_duration_since(now)
    }

    pub(super) fn frame_gated_wait(&self, now: Instant, deadline: Instant) -> Duration {
        deadline
            .saturating_duration_since(now)
            .max(self.remaining(now))
    }

    // A full readback queue leaves the very same session and deadline due. Retry
    // that frame on the next normal pass. A late success can already be due again.
    fn take_work(&mut self, now: Instant, recording: Option<RecordingDeadline>) -> Work {
        let due = recording.filter(|&(_, at)| at <= now);
        let work = if self.take_frame(now) {
            Work::Frame
        } else if due.is_some() && due != self.last_attempt {
            Work::Recording
        } else {
            return Work::ProtocolOnly;
        };
        self.last_attempt = due;
        work
    }

    pub(super) fn service(
        &mut self,
        target: &mut impl FrameTarget,
        action: NestedDpmsRenderAction,
        recording: Option<RecordingDeadline>,
    ) -> anyhow::Result<()> {
        // Sync/configure replies must not wait behind swapchain acquisition.
        target.flush_clients()?;
        match self.take_work(Instant::now(), recording) {
            Work::ProtocolOnly => return Ok(()),
            Work::Recording => target.record_frame()?,
            Work::Frame => {
                let swap = match target.draw_frame(action)? {
                    FrameResult::PresentedScene(duration) => Some(duration),
                    FrameResult::Offscreen | FrameResult::GpuLost => None,
                };
                self.frame_finished(Instant::now(), swap.unwrap_or_default());
                if action == NestedDpmsRenderAction::RenderScene {
                    target.frame_callbacks(swap.is_some());
                }
            }
        }
        // Also retire deferred shell/Rune acknowledgements after a skipped or recovered frame.
        target.flush_clients()
    }

    pub(super) fn timeout(
        &self,
        now: Instant,
        recording: Option<RecordingDeadline>,
        services: &[Option<Duration>],
    ) -> Duration {
        let base = compute_nested_wait_interval(self.remaining(now), services);
        match recording {
            Some((_, at)) if recording != self.last_attempt => {
                base.min(at.saturating_duration_since(now))
            }
            _ => base,
        }
    }
}

#[cfg(test)]
mod tests;
