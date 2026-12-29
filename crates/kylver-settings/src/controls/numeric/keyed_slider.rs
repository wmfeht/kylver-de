// SPDX-License-Identifier: MIT

use std::rc::Rc;
use std::time::Instant;

use rune::{Drag, El, Phase, Tx};

use super::{DragDispatch, DragEventInput, Range, SliderAction, SliderFieldState};
use crate::state::{PendingSliderCommit, SettingsState};

type SliderCallback = Rc<dyn Fn(&mut SettingsState, f64, &mut Tx)>;

pub(super) struct KeyedSlider {
    pub key: String,
    pub unit: String,
    pub range: Range,
    pub clamped: f64,
    pub snap_mark: Option<f64>,
}

struct KeyedSliderDispatch {
    slider: Rc<KeyedSlider>,
    commit_on_release: bool,
    on_change: SliderCallback,
}

impl KeyedSliderDispatch {
    fn handle_discrete(&self, s: &mut SettingsState, action: SliderAction<'_>, tx: &mut Tx) {
        s.hardware_ops
            .slider_sync
            .pending_commits
            .remove(&self.slider.key);
        let next = {
            let entry = self.slider.entry(s);
            if !entry.slider.dragging() {
                entry.sync(self.slider.clamped);
            }
            if !entry.slider.apply(action) {
                return;
            }
            let v = entry.slider.value();
            entry.set_from_slider(v);
            entry
                .drag
                .on_discrete_change(v, self.slider.clamped, Instant::now());
            v
        };
        (self.on_change)(s, next, tx);
    }

    fn handle_drag(&self, s: &mut SettingsState, d: &Drag, tx: &mut Tx) {
        let now = Instant::now();
        let (dispatch, due_at) = {
            let entry = self.slider.entry(s);
            if !entry.slider.dragging() {
                entry.sync(self.slider.clamped);
            }
            let drag_start = entry.slider.grab_start();
            let changed = entry
                .slider
                .apply(SliderAction::Drag(d, self.slider.snap_mark.as_slice()));
            let value = entry.slider.value();
            if changed {
                entry.set_from_slider(value);
            }
            let dispatch = entry.drag.on_drag_event(DragEventInput {
                phase: d.phase,
                cancelled: d.cancelled(),
                drag_start,
                value,
                backend_value: self.slider.clamped,
                commit_on_release: self.commit_on_release,
                now,
            });
            (dispatch, entry.drag.next_dispatch_at(now))
        };
        self.apply_drag_dispatch(s, (d.phase, dispatch, due_at), tx);
    }

    fn apply_drag_dispatch(
        &self,
        s: &mut SettingsState,
        outcome: (Phase, DragDispatch, Instant),
        tx: &mut Tx,
    ) {
        let (phase, dispatch, due_at) = outcome;
        match dispatch {
            DragDispatch::Now(val) => {
                s.hardware_ops
                    .slider_sync
                    .pending_commits
                    .remove(&self.slider.key);
                (self.on_change)(s, val, tx);
            }
            DragDispatch::Deferred(_) => {
                let key = self.slider.key.clone();
                let cb = Rc::clone(&self.on_change);
                s.hardware_ops.slider_sync.pending_commits.insert(
                    key.clone(),
                    PendingSliderCommit {
                        due_at,
                        flush: Rc::new(move |st, flush_now, flush_tx| {
                            let val = st
                                .slider_fields
                                .get_mut(&key)
                                .and_then(|sf| sf.drag.flush_pending(flush_now));
                            if let Some(v) = val {
                                cb(st, v, flush_tx);
                            }
                        }),
                    },
                );
            }
            DragDispatch::None => {
                if phase == Phase::Up {
                    s.hardware_ops
                        .slider_sync
                        .pending_commits
                        .remove(&self.slider.key);
                }
            }
        }
    }
}

impl KeyedSlider {
    fn entry<'a>(&self, s: &'a mut SettingsState) -> &'a mut SliderFieldState {
        s.slider_fields
            .entry(self.key.clone())
            .or_insert_with(|| SliderFieldState::new(self.clamped, self.range, self.unit.clone()))
    }

    pub(super) fn attach(
        self,
        slider: El,
        commit_on_release: bool,
        on_change: impl Fn(&mut SettingsState, f64, &mut Tx) + 'static,
    ) -> El {
        let layout = Rc::new(self);
        let dispatch = Rc::new(KeyedSliderDispatch {
            slider: Rc::clone(&layout),
            commit_on_release,
            on_change: Rc::new(on_change),
        });
        let drag = Rc::clone(&dispatch);
        let step = Rc::clone(&dispatch);
        let limit = dispatch;
        slider
            .on_layout(move |s: &mut SettingsState, rect| {
                layout.entry(s).slider.set_width(rect[2]);
            })
            .on_drag(move |s: &mut SettingsState, d: &mut Drag, tx: &mut Tx| {
                drag.handle_drag(s, d, tx);
            })
            .on_step(move |s: &mut SettingsState, steps: i32, tx: &mut Tx| {
                step.handle_discrete(s, SliderAction::Step(steps), tx);
            })
            .on_step_limit(move |s: &mut SettingsState, max: bool, tx: &mut Tx| {
                limit.handle_discrete(s, SliderAction::Limit(max), tx);
            })
    }
}
