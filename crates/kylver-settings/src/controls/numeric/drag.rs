// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use rune::Phase;

use super::EPSILON;

pub(crate) const SLIDER_DRAG_DEBOUNCE: Duration = Duration::from_millis(45);
pub(crate) const SLIDER_SNAPSHOT_HOLD: Duration = Duration::from_millis(1200);
const MAX_RECENT_ECHOES: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum DragDispatch {
    None,
    Now(f64),
    Deferred(f64),
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct EffectiveValueQuery {
    pub(crate) dragging: bool,
    pub(crate) slider_value: f64,
    pub(crate) backend_value: f64,
    pub(crate) now: Instant,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DragEventInput {
    pub(crate) phase: Phase,
    pub(crate) cancelled: bool,
    pub(crate) drag_start: Option<f64>,
    pub(crate) value: f64,
    pub(crate) backend_value: f64,
    pub(crate) commit_on_release: bool,
    pub(crate) now: Instant,
}

#[derive(Clone, Copy, Debug, Default)]
struct RecentEchoes {
    values: [f64; MAX_RECENT_ECHOES],
    len: usize,
    next: usize,
}

impl RecentEchoes {
    fn record(&mut self, value: f64) {
        if self.contains(value) {
            return;
        }
        self.values[self.next] = value;
        self.next = (self.next + 1) % MAX_RECENT_ECHOES;
        if self.len < MAX_RECENT_ECHOES {
            self.len += 1;
        }
    }

    fn contains(&self, value: f64) -> bool {
        self.values[..self.len].iter().any(|&v| close(v, value))
    }

    fn clear(&mut self) {
        self.len = 0;
        self.next = 0;
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SliderDragTracker {
    hold_target: Option<f64>,
    pre_change_backend: Option<f64>,
    recorded_at: Option<Instant>,
    last_dispatched_at: Option<Instant>,
    last_dispatched_value: Option<f64>,
    pending_value: Option<f64>,
    recent_dispatched: RecentEchoes,
    commit_on_release: bool,
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= EPSILON
}

impl SliderDragTracker {
    #[must_use]
    pub(crate) fn has_pending(&self) -> bool {
        self.pending_value.is_some()
    }

    #[must_use]
    pub(crate) fn has_active_hold(&self, now: Instant) -> bool {
        self.hold_target.is_some()
            && self
                .recorded_at
                .is_some_and(|at| now.saturating_duration_since(at) < SLIDER_SNAPSHOT_HOLD)
    }

    #[must_use]
    pub(crate) fn is_active(&self, dragging: bool, now: Instant) -> bool {
        dragging || self.has_pending() || self.has_active_hold(now)
    }

    pub(crate) fn clear_hold(&mut self) {
        self.hold_target = None;
        self.pre_change_backend = None;
        self.recorded_at = None;
        self.last_dispatched_value = None;
        self.pending_value = None;
        self.recent_dispatched.clear();
        self.commit_on_release = false;
    }

    fn hold_released_for(&self, target: f64, backend_value: f64) -> bool {
        if close(backend_value, target) {
            return true;
        }
        if self.recent_dispatched.contains(backend_value) {
            return false;
        }
        self.pre_change_backend
            .is_some_and(|pre| !close(backend_value, pre))
    }

    #[must_use]
    pub(crate) fn peek_effective_value(&self, query: EffectiveValueQuery) -> f64 {
        if query.dragging {
            return query.slider_value;
        }
        let Some(target) = self.hold_target else {
            return query.backend_value;
        };
        if self.pending_value.is_some() {
            return target;
        }
        if !self.has_active_hold(query.now) || self.hold_released_for(target, query.backend_value) {
            return query.backend_value;
        }
        target
    }

    pub(crate) fn should_suppress_sync(
        &mut self,
        dragging: bool,
        backend_value: f64,
        now: Instant,
    ) -> bool {
        if dragging {
            return true;
        }
        let Some(target) = self.hold_target else {
            return false;
        };
        if self.pending_value.is_some() {
            return true;
        }
        if !self.has_active_hold(now) || self.hold_released_for(target, backend_value) {
            self.clear_hold();
            return false;
        }
        true
    }

    pub(crate) fn begin_or_touch_hold(&mut self, value: f64, backend_value: f64, now: Instant) {
        if self.pre_change_backend.is_none() {
            self.pre_change_backend = Some(backend_value);
        }
        self.hold_target = Some(value);
        self.recorded_at = Some(now);
    }

    pub(crate) fn on_drag_event(&mut self, ev: DragEventInput) -> DragDispatch {
        self.commit_on_release = ev.commit_on_release;
        match ev.phase {
            Phase::Down => self.handle_down(ev),
            Phase::Move => self.handle_move(ev),
            Phase::Up => self.handle_up(ev),
        }
    }

    fn handle_down(&mut self, ev: DragEventInput) -> DragDispatch {
        let baseline = self
            .last_dispatched_value
            .or(self.hold_target)
            .unwrap_or(ev.backend_value);
        let moved = ev.drag_start.is_some_and(|start| !close(ev.value, start))
            || !close(ev.value, baseline);
        if !moved {
            return DragDispatch::None;
        }
        self.begin_or_touch_hold(ev.value, ev.backend_value, ev.now);
        if self.commit_on_release {
            return DragDispatch::None;
        }
        self.schedule_live(ev.value, ev.now)
    }

    fn handle_move(&mut self, ev: DragEventInput) -> DragDispatch {
        self.begin_or_touch_hold(ev.value, ev.backend_value, ev.now);
        if self.commit_on_release {
            return DragDispatch::None;
        }
        if self
            .last_dispatched_value
            .is_some_and(|v| close(v, ev.value))
            && self.pending_value.is_none()
        {
            return DragDispatch::None;
        }
        if self.pending_value.is_some_and(|v| close(v, ev.value)) {
            return DragDispatch::None;
        }
        self.schedule_live(ev.value, ev.now)
    }

    fn needs_release_commit(&self, ev: DragEventInput, had_pending: bool) -> bool {
        let changed_from_start = ev.drag_start.is_some_and(|start| !close(ev.value, start));
        let differs_from_dispatched = self
            .last_dispatched_value
            .is_none_or(|d| !close(ev.value, d));
        if had_pending {
            return true;
        }
        if changed_from_start && differs_from_dispatched {
            return true;
        }
        self.last_dispatched_value.is_some() && differs_from_dispatched
    }

    fn handle_up(&mut self, ev: DragEventInput) -> DragDispatch {
        let had_pending = self.pending_value.take().is_some();
        if ev.cancelled {
            return self.handle_cancel(ev.drag_start, ev.now);
        }
        if self.needs_release_commit(ev, had_pending) {
            self.record_dispatched(ev.value, ev.now);
            return DragDispatch::Now(ev.value);
        }
        let changed_from_start = ev.drag_start.is_some_and(|start| !close(ev.value, start));
        if !changed_from_start && self.last_dispatched_value.is_none() {
            self.clear_hold();
        }
        DragDispatch::None
    }

    fn handle_cancel(&mut self, drag_start: Option<f64>, now: Instant) -> DragDispatch {
        if self.commit_on_release {
            self.clear_hold();
            return DragDispatch::None;
        }
        let Some(start) = drag_start else {
            self.clear_hold();
            return DragDispatch::None;
        };
        let needs_revert = self
            .last_dispatched_value
            .is_some_and(|dispatched| !close(dispatched, start));
        if needs_revert {
            self.record_dispatched(start, now);
            DragDispatch::Now(start)
        } else {
            self.clear_hold();
            DragDispatch::None
        }
    }

    fn schedule_live(&mut self, value: f64, now: Instant) -> DragDispatch {
        let due = self
            .last_dispatched_at
            .is_none_or(|at| now.saturating_duration_since(at) >= SLIDER_DRAG_DEBOUNCE);
        if due {
            self.record_dispatched(value, now);
            DragDispatch::Now(value)
        } else {
            self.pending_value = Some(value);
            DragDispatch::Deferred(value)
        }
    }

    fn record_dispatched(&mut self, value: f64, now: Instant) {
        self.hold_target = Some(value);
        self.recorded_at = Some(now);
        self.last_dispatched_value = Some(value);
        self.last_dispatched_at = Some(now);
        self.recent_dispatched.record(value);
        self.pending_value = None;
    }

    pub(crate) fn on_discrete_change(&mut self, value: f64, backend_value: f64, now: Instant) {
        if self.pre_change_backend.is_none() {
            self.pre_change_backend = Some(backend_value);
        }
        self.record_dispatched(value, now);
    }

    #[cfg(test)]
    pub(crate) fn poll_due(&mut self, now: Instant) -> Option<f64> {
        if self.commit_on_release {
            return None;
        }
        let pending = self.pending_value?;
        let due = self
            .last_dispatched_at
            .is_none_or(|at| now.saturating_duration_since(at) >= SLIDER_DRAG_DEBOUNCE);
        if !due {
            return None;
        }
        self.record_dispatched(pending, now);
        Some(pending)
    }

    pub(crate) fn flush_pending(&mut self, now: Instant) -> Option<f64> {
        let pending = self.pending_value.take()?;
        self.record_dispatched(pending, now);
        Some(pending)
    }

    #[must_use]
    pub(crate) fn next_dispatch_at(&self, now: Instant) -> Instant {
        self.last_dispatched_at
            .map_or(now, |at| at + SLIDER_DRAG_DEBOUNCE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DragFixture {
        tracker: SliderDragTracker,
        start: f64,
        t0: Instant,
    }

    impl DragFixture {
        fn new(start: f64) -> Self {
            Self {
                tracker: SliderDragTracker::default(),
                start,
                t0: Instant::now(),
            }
        }

        fn input(&self, phase: Phase, value: f64, ms: u64) -> DragEventInput {
            DragEventInput {
                phase,
                cancelled: false,
                drag_start: Some(self.start),
                value,
                backend_value: self.start,
                commit_on_release: false,
                now: self.t0 + Duration::from_millis(ms),
            }
        }

        fn down(&mut self, value: f64, ms: u64) -> DragDispatch {
            let ev = self.input(Phase::Down, value, ms);
            self.tracker.on_drag_event(ev)
        }

        fn move_to(&mut self, value: f64, ms: u64) -> DragDispatch {
            let ev = self.input(Phase::Move, value, ms);
            self.tracker.on_drag_event(ev)
        }

        fn up(&mut self, value: f64, ms: u64) -> DragDispatch {
            let ev = self.input(Phase::Up, value, ms);
            self.tracker.on_drag_event(ev)
        }

        fn cancel(&mut self, ms: u64) -> DragDispatch {
            let mut ev = self.input(Phase::Up, self.start, ms);
            ev.cancelled = true;
            self.tracker.on_drag_event(ev)
        }
    }

    #[test]
    fn live_drag_debounces_bursts_and_always_commits_final_value_on_release() {
        let mut fx = DragFixture::new(50.0);
        assert_eq!(fx.down(50.0, 0), DragDispatch::None);
        assert_eq!(fx.move_to(60.0, 5), DragDispatch::Now(60.0));
        assert_eq!(fx.move_to(70.0, 12), DragDispatch::Deferred(70.0));
        assert_eq!(fx.move_to(82.0, 20), DragDispatch::Deferred(82.0));
        assert!(fx.tracker.has_pending());
        assert_eq!(fx.tracker.poll_due(fx.t0 + Duration::from_millis(30)), None);
        assert_eq!(fx.up(82.0, 32), DragDispatch::Now(82.0));
        assert!(!fx.tracker.has_pending());
    }

    #[test]
    fn poll_due_flushes_coalesced_move_after_debounce_interval() {
        let mut fx = DragFixture::new(10.0);
        assert_eq!(fx.move_to(20.0, 0), DragDispatch::Now(20.0));
        assert_eq!(fx.move_to(30.0, 10), DragDispatch::Deferred(30.0));
        assert_eq!(fx.move_to(45.0, 20), DragDispatch::Deferred(45.0));
        let flushed = fx.tracker.poll_due(fx.t0 + SLIDER_DRAG_DEBOUNCE);
        let again = fx.tracker.poll_due(fx.t0 + SLIDER_DRAG_DEBOUNCE * 2);
        assert_eq!((flushed, again), (Some(45.0), None));
    }

    #[test]
    fn stale_snapshots_are_suppressed_mid_drag_and_post_release_until_settled_or_external() {
        let mut fx = DragFixture::new(40.0);
        assert_eq!(fx.move_to(75.0, 0), DragDispatch::Now(75.0));
        let mid = EffectiveValueQuery {
            dragging: true,
            slider_value: 75.0,
            backend_value: 40.0,
            now: fx.t0,
        };
        assert_eq!(fx.tracker.peek_effective_value(mid), 75.0);
        assert!(fx.tracker.should_suppress_sync(true, 40.0, fx.t0));

        assert_eq!(fx.up(75.0, 2), DragDispatch::None);
        let post = EffectiveValueQuery {
            dragging: false,
            now: fx.t0 + Duration::from_millis(100),
            ..mid
        };
        assert_eq!(fx.tracker.peek_effective_value(post), 75.0);
        assert!(fx.tracker.should_suppress_sync(false, 40.0, post.now));

        let external = EffectiveValueQuery {
            backend_value: 55.0,
            now: fx.t0 + Duration::from_millis(120),
            ..post
        };
        assert!(!fx.tracker.should_suppress_sync(false, 55.0, external.now));
        assert_eq!(fx.tracker.peek_effective_value(external), 55.0);
    }

    #[test]
    fn hold_releases_when_backend_matches_or_timeout_expires() {
        let mut fx = DragFixture::new(50.0);
        fx.tracker.on_discrete_change(90.0, 50.0, fx.t0);
        let before =
            fx.tracker
                .should_suppress_sync(false, 50.0, fx.t0 + Duration::from_millis(100));
        let after_timeout =
            fx.tracker
                .should_suppress_sync(false, 50.0, fx.t0 + SLIDER_SNAPSHOT_HOLD);
        assert_eq!((before, after_timeout), (true, false));

        let t1 = fx.t0 + Duration::from_secs(2);
        fx.tracker.on_discrete_change(35.0, 50.0, t1);
        let stale = fx
            .tracker
            .should_suppress_sync(false, 50.0, t1 + Duration::from_millis(50));
        let matched = fx
            .tracker
            .should_suppress_sync(false, 35.0, t1 + Duration::from_millis(60));
        assert_eq!((stale, matched), (true, false));
    }

    #[test]
    fn live_drag_cancel_reverts_dispatched_value_and_click_on_knob_is_noop() {
        let mut fx = DragFixture::new(50.0);
        assert_eq!(
            (fx.down(50.0, 0), fx.up(50.0, 1)),
            (DragDispatch::None, DragDispatch::None)
        );
        assert_eq!(
            (fx.move_to(80.0, 5), fx.cancel(15)),
            (DragDispatch::Now(80.0), DragDispatch::Now(50.0))
        );
    }

    #[test]
    fn clicking_held_knob_with_stale_backend_does_not_redispatch() {
        let mut fx = DragFixture::new(50.0);
        assert_eq!(fx.move_to(82.0, 0), DragDispatch::Now(82.0));
        assert_eq!(fx.up(82.0, 10), DragDispatch::None);

        // User clicks knob currently held at 82 while backend snapshot is still stale 50.
        let click_down = DragEventInput {
            phase: Phase::Down,
            cancelled: false,
            drag_start: Some(82.0),
            value: 82.0,
            backend_value: 50.0,
            commit_on_release: false,
            now: fx.t0 + Duration::from_millis(80),
        };
        let click_up = DragEventInput {
            phase: Phase::Up,
            now: fx.t0 + Duration::from_millis(90),
            ..click_down
        };
        assert_eq!(
            (
                fx.tracker.on_drag_event(click_down),
                fx.tracker.on_drag_event(click_up)
            ),
            (DragDispatch::None, DragDispatch::None)
        );
        assert!(fx.tracker.has_active_hold(click_up.now));
    }

    #[test]
    fn intermediate_and_pre_cancel_echoes_do_not_prematurely_release_hold() {
        let mut fx = DragFixture::new(40.0);
        assert_eq!(fx.move_to(60.0, 0), DragDispatch::Now(60.0));
        assert_eq!(fx.move_to(80.0, 50), DragDispatch::Now(80.0));
        assert_eq!(fx.up(80.0, 60), DragDispatch::None);

        // Delayed echo of earlier intermediate write (60) stays suppressed.
        let echo_60 =
            fx.tracker
                .should_suppress_sync(false, 60.0, fx.t0 + Duration::from_millis(120));
        assert!(echo_60);

        // Cancel back to 40 dispatches revert; delayed echoes of 60 and 80 stay suppressed.
        assert_eq!(fx.cancel(130), DragDispatch::Now(40.0));
        let suppress_60 =
            fx.tracker
                .should_suppress_sync(false, 60.0, fx.t0 + Duration::from_millis(180));
        let suppress_80 =
            fx.tracker
                .should_suppress_sync(false, 80.0, fx.t0 + Duration::from_millis(190));
        let release_ext =
            fx.tracker
                .should_suppress_sync(false, 55.0, fx.t0 + Duration::from_millis(200));
        assert_eq!((suppress_60, suppress_80, release_ext), (true, true, false));
    }

    #[test]
    fn drag_back_to_start_after_intermediate_dispatch_recommits_start() {
        let mut fx = DragFixture::new(50.0);
        let seq = [fx.move_to(85.0, 0), fx.move_to(50.0, 10), fx.up(50.0, 15)];
        assert_eq!(
            seq,
            [
                DragDispatch::Now(85.0),
                DragDispatch::Deferred(50.0),
                DragDispatch::Now(50.0),
            ]
        );
    }
}
