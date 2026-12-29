// SPDX-License-Identifier: MIT

use std::rc::Rc;
use std::time::Instant;

use super::input::{Binding, NumberInput};
use super::{
    DragDispatch, DragEventInput, FIELD_SLOT_WIDTH, Field, KNOB, SLIDER_WIDTH, SliderAction,
    SliderFieldState, SliderState,
};
use crate::state::{PendingSliderCommit, SettingsState};
use kylver_kit::KylverLook;
use rune::{Cursor, Drag, El, Phase, Tx, el, row};

const HEIGHT: f32 = 24.0;

struct SliderView<'a> {
    look: &'a KylverLook,
    key: &'static str,
    st: &'a SliderState,
    disabled: bool,
}

impl SliderView<'_> {
    fn draw(&self, mut slider: El, snaps: &[f64]) -> El {
        let Self { look, key, st, .. } = *self;
        let k = &look.kit;
        let c = &k.c;
        let range = st.range();
        let value = st.value();
        let height = HEIGHT;
        let knob = KNOB;
        let track = 6.0;
        let tick = 4.0;
        let mid = height / 2.0;
        let w = if st.width > 1.0 {
            st.width
        } else {
            SLIDER_WIDTH
        };
        let travel = (w - knob).max(0.0);
        let x = knob / 2.0 + range.fraction(value) as f32 * travel;

        let track_y = mid - track / 2.0;
        let track_radius = look.round(999.0).min(track / 2.0);
        let track_fill = k.alpha(look.fill.muted, look.fill.muted.a * 0.72);
        let track_border = k.alpha(c.std_border, c.std_border.a * 0.68);

        slider = slider
            .child(
                el().key(format!("{key}-track"))
                    .pin(Some(0.0), Some(track_y), None, None)
                    .size(w, track)
                    .radius(track_radius)
                    .fill(track_fill)
                    .border(1.0, track_border)
                    .a11y_hidden(),
            )
            .child(
                el().key(format!("{key}-fill"))
                    .pin(Some(0.0), Some(track_y), None, None)
                    .size(x, track)
                    .radius(track_radius)
                    .fill(c.bg_accent)
                    .a11y_hidden(),
            );

        for (i, &snap_val) in snaps.iter().enumerate() {
            let sx = knob / 2.0 + range.fraction(range.clamp(snap_val)) as f32 * travel;
            slider = slider.child(
                el().key(format!("{key}-tick-{i}"))
                    .pin(Some(sx - 0.5), Some(height - tick), None, None)
                    .size(1.0, tick)
                    .fill(c.text_muted)
                    .a11y_hidden(),
            );
        }

        slider.child(self.knob(x))
    }

    fn knob(&self, x: f32) -> El {
        let Self {
            look,
            key,
            st,
            disabled,
        } = *self;
        let k = &look.kit;
        let c = &k.c;
        let knob = KNOB;
        let mid = HEIGHT / 2.0;
        let knob_radius = look.round(999.0).min(knob / 2.0);
        let knob_fill = if st.dragging() && !disabled {
            look.fill.highlight
        } else {
            look.transparency.opaque(c.surface_raised)
        };
        let mut knob_el = el()
            .key(format!("{key}-knob"))
            .pin(Some(x - knob / 2.0), Some(mid - knob / 2.0), None, None)
            .size(knob, knob)
            .radius(knob_radius)
            .fill(knob_fill)
            .border(2.0, c.border_active)
            .shadow(2.0, 7.0, k.alpha(c.bg_base, 0.7))
            .a11y_hidden();

        if !disabled {
            knob_el = knob_el.hover(look.fill.highlight);
            if st.dragging() {
                knob_el = knob_el.scale(1.15);
            }
        }
        knob_el
    }
}

impl super::FieldBinding<SliderFieldState> {
    fn handle_drag(
        self,
        s: &mut SettingsState,
        key: &'static str,
        snaps: &'static [f64],
        d: &Drag,
        tx: &mut Tx,
    ) {
        let now = Instant::now();
        let (dispatch, due_at) = {
            let pair = (self.get_mut)(s);
            let backend_val = pair.slider.value();
            let drag_start = pair.slider.grab_start();
            let changed = pair.slider.apply(SliderAction::Drag(d, snaps));
            let val = pair.slider.value();
            if changed {
                pair.set_from_slider(val);
            }
            let dispatch = pair.drag.on_drag_event(DragEventInput {
                phase: d.phase,
                cancelled: d.cancelled(),
                drag_start,
                value: val,
                backend_value: backend_val,
                commit_on_release: false,
                now,
            });
            (dispatch, pair.drag.next_dispatch_at(now))
        };
        match dispatch {
            DragDispatch::Now(val) => {
                s.hardware_ops.slider_sync.pending_commits.remove(key);
                (self.on_change)(s, val, tx);
            }
            DragDispatch::Deferred(_) => {
                let binding = self;
                s.hardware_ops.slider_sync.pending_commits.insert(
                    key.to_owned(),
                    PendingSliderCommit {
                        due_at,
                        flush: Rc::new(move |st, flush_now, flush_tx| {
                            if let Some(val) = (binding.get_mut)(st).drag.flush_pending(flush_now) {
                                (binding.on_change)(st, val, flush_tx);
                            }
                        }),
                    },
                );
            }
            DragDispatch::None => {
                if d.phase == Phase::Up {
                    s.hardware_ops.slider_sync.pending_commits.remove(key);
                }
            }
        }
    }

    fn handle_discrete(
        self,
        s: &mut SettingsState,
        key: &'static str,
        action: SliderAction<'_>,
        tx: &mut Tx,
    ) {
        if let Some(v) = self.apply_discrete(s, key, action) {
            (self.on_change)(s, v, tx);
        }
    }

    fn attach(self, slider: El, key: &'static str, look: &KylverLook, snaps: &'static [f64]) -> El {
        let c = &look.kit.c;
        slider
            .cursor(Cursor::Pointer)
            .focusable(true)
            .focus_ring(2.0, 2.0, c.border_focus)
            .on_drag(move |s: &mut SettingsState, d: &mut Drag, tx: &mut Tx| {
                self.handle_drag(s, key, snaps, d, tx);
            })
            .on_step(move |s: &mut SettingsState, steps: i32, tx: &mut Tx| {
                self.handle_discrete(s, key, SliderAction::Step(steps), tx);
            })
            .on_step_limit(move |s: &mut SettingsState, max: bool, tx: &mut Tx| {
                self.handle_discrete(s, key, SliderAction::Limit(max), tx);
            })
    }
}

impl Field<SliderFieldState> {
    pub(in crate::controls) fn slider(
        &self,
        look: &KylverLook,
        pair: &SliderFieldState,
        snaps: &'static [f64],
    ) -> El {
        let Self {
            key,
            label,
            binding,
            disabled,
        } = *self;
        let get_mut = binding.get_mut;
        let st = &pair.slider;
        let range = st.range();
        let value = st.value();

        let mut slider = el()
            .key(key)
            .role("slider")
            .label(label.to_owned())
            .a11y_value(pair.field.value_text())
            .w_full()
            .h(HEIGHT)
            .min_w(KNOB)
            .range_value(value, range.min(), range.max())
            .range_step(range.step())
            .on_layout_tx(move |s: &mut SettingsState, r: [f32; 4], tx: &mut Tx| {
                if !get_mut(s).slider.set_width(r[2]) {
                    tx.live_only();
                }
            });

        slider = SliderView {
            look,
            key,
            st,
            disabled,
        }
        .draw(slider, snaps);
        if disabled {
            slider.disabled(true).layer_opacity(0.5)
        } else {
            binding.attach(slider, key, look, snaps)
        }
    }

    pub(in crate::controls) fn companion(
        self,
        look: &KylverLook,
        field: &super::NumberFieldState,
    ) -> El {
        NumberInput {
            key: self.key,
            label: self.label,
            binding: Binding::Paired(self.binding.get_mut),
            disabled: self.disabled,
            on_change: self.binding.on_change,
        }
        .frame(look, field, false)
    }
}

pub(in crate::controls) fn slider_row(look: &KylverLook, slider: El, field_el: El) -> El {
    row()
        .gap(look.space.md)
        .items_center()
        .child(row().w(SLIDER_WIDTH).items_center().child(slider))
        .child(
            row()
                .min_w(FIELD_SLOT_WIDTH)
                .justify_end()
                .items_center()
                .child(field_el),
        )
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::Arc;
    use std::time::Instant;

    use rune::{Cx, El, Env, Key, KeyEvent, Runtime};

    use crate::controls::slider_field_el;
    use crate::host::InMemorySettingsHost;
    use crate::state::{SettingsPage, SettingsState};

    thread_local! {
        static FIELD_COMMITS: RefCell<Vec<f64>> = const { RefCell::new(Vec::new()) };
    }

    fn record_commit(_s: &mut SettingsState, val: f64, _tx: &mut rune::Tx) {
        FIELD_COMMITS.with(|c| c.borrow_mut().push(val));
    }

    fn test_view(s: &SettingsState, _: &mut Cx<SettingsState>) -> El {
        slider_field_el(
            s,
            &s.look,
            "test-field",
            "Test Field",
            |st| &st.menu_backdrop_dim,
            |st| &mut st.menu_backdrop_dim,
            &[],
            false,
            record_commit,
        )
    }

    fn make_runtime() -> Runtime<SettingsState> {
        FIELD_COMMITS.with(|c| c.borrow_mut().clear());
        let host = Arc::new(InMemorySettingsHost::default());
        let mut state = SettingsState::new(host, SettingsPage::Launcher);
        state.menu_backdrop_dim.sync(50.0);
        let mut rt = Runtime::new(state, test_view, (320.0, 40.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt
    }

    fn recorded() -> Vec<f64> {
        FIELD_COMMITS.with(|c| c.borrow().clone())
    }

    #[test]
    fn slider_field_el_updates_locally_coalesces_drag_holds_stale_sync_and_commits_on_release() {
        let mut rt = make_runtime();

        // Drag from center (50%) toward right edge.
        rt.pointer_move(88.0, 18.0);
        rt.pointer_down(88.0, 18.0);
        rt.frame(0.0);
        rt.pointer_move(110.0, 18.0);
        rt.pointer_move(135.0, 18.0);
        rt.pointer_move(158.0, 18.0);
        rt.frame(0.0);

        let live = rt.state.menu_backdrop_dim.slider.value();
        assert!(live > 85.0, "expected live > 85.0, got {live}");
        assert_eq!(rt.state.menu_backdrop_dim.field.value(), live);

        // Stale backend sync mid-drag must not pull back thumb or readout.
        rt.state.menu_backdrop_dim.sync(50.0);
        assert_eq!(rt.state.menu_backdrop_dim.slider.value(), live);
        assert_eq!(rt.state.menu_backdrop_dim.field.value(), live);

        let mid = recorded();
        assert!(
            mid.len() <= 2,
            "expected coalesced callbacks during rapid drag, got {mid:?}"
        );
        assert!(rt.state.has_pending_slider_commits());

        // Release guarantees final commit immediately.
        rt.pointer_up(158.0, 18.0);
        rt.frame(0.0);
        assert!(!rt.state.has_pending_slider_commits());
        assert_eq!(recorded().last().copied(), Some(live));

        // Stale sync right after release stays suppressed until backend matches or changes.
        rt.state.menu_backdrop_dim.sync(50.0);
        assert_eq!(rt.state.menu_backdrop_dim.slider.value(), live);

        // Matching backend sync clears hold cleanly.
        rt.state.menu_backdrop_dim.sync(live);
        assert!(
            !rt.state
                .menu_backdrop_dim
                .drag
                .has_active_hold(Instant::now())
        );

        // Keyboard step commits immediately from current value.
        let prev = recorded().len();
        rt.key(KeyEvent::from(Key::Left));
        rt.frame(0.0);
        assert_eq!(recorded().len(), prev + 1);
        assert!((recorded()[prev] - (live - 1.0)).abs() < 1e-6);

        // Companion typed numeric input commit updates slider immediately and suppresses stale sync.
        rt.state.menu_backdrop_dim.field.edit.replace_text("37");
        let committed = rt.state.menu_backdrop_dim.field.commit_text();
        assert_eq!(committed, Some(37.0));
        rt.state.menu_backdrop_dim.set_from_field(37.0);
        assert_eq!(rt.state.menu_backdrop_dim.slider.value(), 37.0);
        rt.state.menu_backdrop_dim.sync(live);
        assert_eq!(rt.state.menu_backdrop_dim.slider.value(), 37.0);
    }
}
