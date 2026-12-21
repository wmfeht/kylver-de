// SPDX-License-Identifier: MIT

use super::*;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use std::{cell::Cell, os::unix::net::UnixStream, rc::Rc, sync::Arc};
use wayland_client::Connection;

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Flush,
    Draw(NestedDpmsRenderAction),
    Record,
    Callbacks { visible_already_sent: bool },
}

struct Target {
    result: FrameResult,
    events: Vec<Event>,
}

impl FrameTarget for Target {
    fn flush_clients(&mut self) -> anyhow::Result<()> {
        self.events.push(Event::Flush);
        Ok(())
    }

    fn draw_frame(&mut self, action: NestedDpmsRenderAction) -> anyhow::Result<FrameResult> {
        self.events.push(Event::Draw(action));
        Ok(self.result)
    }

    fn record_frame(&mut self) -> anyhow::Result<()> {
        self.events.push(Event::Record);
        Ok(())
    }

    fn frame_callbacks(&mut self, visible_already_sent: bool) {
        self.events.push(Event::Callbacks {
            visible_already_sent,
        });
    }
}

#[test]
fn protocol_turns_only_flush_even_during_dpms_transitions() -> anyhow::Result<()> {
    use NestedDpmsRenderAction::{PauseRedraw, RenderBlackClear, RenderScene};

    let now = Instant::now();
    let mut pace = FramePace::new(now + Duration::from_secs(60));
    let mut target = Target {
        result: FrameResult::Offscreen,
        events: Vec::new(),
    };
    for action in [RenderScene, RenderBlackClear, PauseRedraw, RenderScene] {
        pace.service(&mut target, action, None)?;
        assert_eq!(target.events, [Event::Flush]);
        target.events.clear();
    }
    pace.service(&mut target, PauseRedraw, Some((1, now)))?;
    assert_eq!(target.events, [Event::Flush, Event::Record, Event::Flush]);
    Ok(())
}

#[test]
fn skips_and_recovery_flush_deferred_acks_but_respect_dpms() -> anyhow::Result<()> {
    use Event::{Callbacks, Draw, Flush};
    use FrameResult::{GpuLost, Offscreen, PresentedScene};
    use NestedDpmsRenderAction::{PauseRedraw, RenderBlackClear, RenderScene};

    for (action, result, callbacks) in [
        (RenderScene, Offscreen, Some(false)),
        (RenderScene, GpuLost, Some(false)),
        (RenderScene, PresentedScene(Duration::ZERO), Some(true)),
        (RenderBlackClear, Offscreen, None),
        (PauseRedraw, Offscreen, None),
        (PauseRedraw, GpuLost, None),
    ] {
        let mut target = Target {
            result,
            events: Vec::new(),
        };
        FramePace::new(Instant::now()).service(&mut target, action, None)?;
        let mut expected = vec![Flush, Draw(action)];
        if let Some(visible_already_sent) = callbacks {
            expected.push(Callbacks {
                visible_already_sent,
            });
        }
        expected.push(Flush);
        assert_eq!(target.events, expected);
    }
    Ok(())
}

#[test]
fn listener_and_serial_sync_requests_wake_before_a_distant_frame() -> anyhow::Result<()> {
    const ROUNDS: usize = 3;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("nested");
    let listener = ListeningSocket::bind_absolute(path.clone())?;
    let mut display = Display::<()>::new()?;
    let mut scheduler = Scheduler::wayland(&listener, &mut display)?;
    // Fail on the timer event itself, not on how fast a busy test runner schedules us.
    let guard = Duration::from_secs(5);
    let expired = Rc::new(Cell::new(false));
    let timeout = Rc::clone(&expired);
    scheduler
        .poll
        .handle()
        .insert_source(Timer::from_duration(guard), move |_, _, ()| {
            timeout.set(true);
            TimeoutAction::Drop
        })
        .expect("register guard timer");
    // The next request cannot arrive until the previous reply reaches the client.
    let client = std::thread::spawn(move || -> anyhow::Result<()> {
        let connection = Connection::from_socket(UnixStream::connect(path)?)?;
        for _ in 0..ROUNDS {
            connection.roundtrip()?;
        }
        Ok(())
    });
    scheduler.wait(guard)?;
    assert!(!expired.get(), "new client did not wake the listener");
    let stream = listener.accept()?.expect("pending connection");
    display.handle().insert_client(stream, Arc::new(()))?;

    for _ in 0..ROUNDS {
        scheduler.wait(guard)?;
        assert!(!expired.get(), "existing client did not wake the display");
        assert_eq!(display.dispatch_clients(&mut ())?, 1);
        display.flush_clients()?;
    }
    client.join().expect("sync client panicked")
}

#[test]
fn sustained_wakeups_neither_grant_extra_frames_nor_postpone_them() {
    let start = Instant::now();
    let mut pace = FramePace::new(start);
    let mut frames = Vec::new();
    for us in 0..=48_000 {
        let now = start + Duration::from_micros(us);
        if pace.take_work(now, None) == Work::Frame {
            frames.push(us);
        }
    }
    assert_eq!(frames, [0, 16_000, 32_000, 48_000]);
    let late = start + Duration::from_secs(1);
    assert!(pace.take_frame(late));
    assert!(!pace.take_frame(late));
    assert_eq!(pace.remaining(late), NESTED_FRAME_INTERVAL);
}

#[test]
fn in_budget_frames_keep_their_cadence_across_the_half_interval() {
    let start = Instant::now();
    let mut pace = FramePace::new(start);
    let mut now = start;
    for us in [7_999, 8_000, 8_100, 15_999]
        .into_iter()
        .chain([10_000; 60])
    {
        assert!(pace.take_frame(now));
        let cost = Duration::from_micros(us);
        pace.frame_finished(now + cost, Duration::ZERO);
        assert_eq!(pace.remaining(now + cost), NESTED_FRAME_INTERVAL - cost);
        now += NESTED_FRAME_INTERVAL;
    }
}

#[test]
fn slow_fifo_present_never_adds_more_than_the_60_hz_difference() {
    let start = Instant::now();
    let mut pace = FramePace::new(start);
    assert_eq!(pace.take_work(start, None), Work::Frame);
    pace.frame_finished(start + Duration::from_millis(10), Duration::from_millis(9));
    let next = start + Duration::from_secs(1) / 60;
    assert_eq!(pace.take_work(next, None), Work::Frame);
    pace.frame_finished(next + Duration::from_millis(10), Duration::from_micros(100));
    assert_eq!(pace.remaining(next), NESTED_FRAME_INTERVAL);
}

#[test]
fn overruns_leave_a_bounded_dispatch_opportunity_then_resume() {
    let mut now = Instant::now();
    let mut pace = FramePace::new(now);
    for cost in [16, 17, 100] {
        assert!(pace.take_frame(now));
        let finished = now + Duration::from_millis(cost);
        pace.frame_finished(finished, Duration::from_millis(cost));
        let grace = pace.remaining(finished);
        assert!(!grace.is_zero());
        assert!(grace <= Duration::from_millis(4));
        assert!(!pace.take_frame(finished));
        now = finished + grace;
    }
    assert!(pace.take_frame(now));
    pace.frame_finished(now + Duration::from_millis(10), Duration::ZERO);
    assert_eq!(pace.remaining(now), NESTED_FRAME_INTERVAL);
}

#[test]
fn late_success_at_120_fps_is_not_readback_backpressure() {
    let start = Instant::now();
    let mut pace = FramePace::new(start);
    assert_eq!(pace.take_work(start, Some((1, start))), Work::Frame);
    let interval = Duration::from_secs(1) / 120;
    let completed = start + Duration::from_millis(10);
    let next = (start + interval).max(completed);
    pace.frame_finished(completed, Duration::ZERO);
    assert_eq!(
        pace.timeout(completed, Some((1, next)), &[]),
        Duration::ZERO
    );
    assert_eq!(pace.take_work(completed, Some((1, next))), Work::Recording);
    let mut deadline = next + interval;
    let mut captures = 0;
    for ms in 11..=1_010 {
        let now = start + Duration::from_millis(ms);
        let work = pace.take_work(now, Some((1, deadline)));
        if now >= deadline {
            assert_ne!(work, Work::ProtocolOnly);
            captures += 1;
            deadline += interval;
        }
    }
    assert_eq!(captures, 120);
}

#[test]
fn earlier_service_and_ipc_deadlines_do_not_reset_the_frame_budget() {
    let start = Instant::now();
    let mut pace = FramePace::new(start);
    assert!(pace.take_frame(start));
    let ipc = Duration::from_millis(4);
    let key_repeat = Duration::from_millis(2);
    let now = start + Duration::from_millis(10);
    assert_eq!(pace.remaining(now), Duration::from_millis(6));
    assert_eq!(
        pace.timeout(now, None, &[Some(ipc), Some(key_repeat)]),
        key_repeat
    );
    assert!(!pace.take_frame(now + key_repeat));
    assert_eq!(pace.remaining(now + key_repeat), ipc);
    assert!(pace.take_frame(now + key_repeat + ipc));
}

#[test]
fn capture_can_run_between_frames_without_spinning_on_readback_backpressure() {
    let start = Instant::now();
    let mut pace = FramePace::new(start);
    assert!(pace.take_frame(start));
    let recording = Duration::from_millis(8);
    let now = start + recording;
    let due = Some((1, now));
    assert_eq!(pace.timeout(start, due, &[]), recording);
    assert_eq!(pace.take_work(now, due), Work::Recording);
    assert_eq!(pace.take_work(now, due), Work::ProtocolOnly);
    assert_eq!(pace.timeout(now, due, &[]), recording);
    let retry = start + NESTED_FRAME_INTERVAL;
    assert_eq!(pace.take_work(retry, due), Work::Frame);
    assert_eq!(pace.take_work(retry, Some((1, retry))), Work::Recording);
}

#[test]
fn replacing_a_blocked_recording_does_not_inherit_backpressure() {
    let now = Instant::now();
    let mut pace = FramePace::new(now);
    assert_eq!(pace.take_work(now, Some((1, now))), Work::Frame);
    assert_eq!(pace.take_work(now, Some((1, now))), Work::ProtocolOnly);
    let replacement = Some((2, now));
    assert_eq!(pace.timeout(now, replacement, &[]), Duration::ZERO);
    assert_eq!(pace.take_work(now, replacement), Work::Recording);
}

#[test]
fn expired_span_debounce_does_not_spin_while_frame_paced() {
    let start = Instant::now();
    let mut pace = FramePace::new(start);
    assert!(pace.take_frame(start));
    let now = start + Duration::from_millis(6);
    let expected_remaining = Duration::from_millis(10);
    assert_eq!(pace.remaining(now), expected_remaining);

    let expired_debounce = pace.frame_gated_wait(now, start);
    assert_eq!(
        pace.timeout(now, None, &[Some(expired_debounce)]),
        expected_remaining
    );

    let future_debounce = pace.frame_gated_wait(now, now + Duration::from_millis(150));
    assert_eq!(
        pace.timeout(now, None, &[Some(future_debounce)]),
        expected_remaining
    );

    let due_now = start + NESTED_FRAME_INTERVAL;
    let ready_debounce = pace.frame_gated_wait(due_now, start);
    assert_eq!(
        pace.timeout(due_now, None, &[Some(ready_debounce)]),
        Duration::ZERO
    );
}
