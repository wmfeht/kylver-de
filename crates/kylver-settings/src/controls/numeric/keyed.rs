// SPDX-License-Identifier: MIT

use super::super::{DISABLED_OPACITY, compact_font, icon_button};
use super::keyed_number_box;
use super::keyed_slider::KeyedSlider;
use super::keyed_track::{plain_slider_track, slider_track};
use super::{EPSILON, KeyedNumberBox, KeyedStep, Range, SLIDER_WIDTH, apply_keyed_step};
use crate::state::{KeyedNumberCommitFn, SettingsState};
use kylver_kit::{IconName, KylverLook};
use rune::{Cursor, El, Tx, el, row, text};
use std::rc::Rc;

#[derive(Clone, Copy)]
pub(in crate::controls) struct KeyedHost<'a> {
    pub state: &'a SettingsState,
    pub look: &'a KylverLook,
}

#[derive(Clone, Copy)]
pub(in crate::controls) struct SliderStyle {
    pub track_width: f32,
    pub readout_width: f32,
    pub gap: f32,
    pub plain: bool,
    pub commit_on_release: bool,
    pub disabled: bool,
    pub mark_frac: Option<f32>,
    pub snap_mark: Option<f64>,
    pub backdrop: Option<rune::Color>,
}

#[derive(Clone, Copy)]
pub(in crate::controls) struct SliderInput {
    pub current: f64,
    pub style: SliderStyle,
}

impl SliderStyle {
    pub(in crate::controls) fn standard(look: &KylverLook, commit_on_release: bool) -> Self {
        Self {
            track_width: SLIDER_WIDTH,
            readout_width: 58.0,
            gap: look.space.md,
            plain: false,
            commit_on_release,
            disabled: false,
            mark_frac: None,
            snap_mark: None,
            backdrop: None,
        }
    }
}

fn readout(range: Range, current: f64, unit: &str) -> String {
    if unit.is_empty() {
        range.format(current)
    } else {
        format!("{}{}", range.format(current), unit)
    }
}

pub(in crate::controls) struct KeyedNumber<'a> {
    pub key: String,
    label: String,
    pub clamped: f64,
    range: Range,
    unit: &'a str,
}

impl<'a> KeyedNumber<'a> {
    pub(in crate::controls) fn new(
        field: super::super::FieldLabel,
        value: f64,
        range: Range,
        unit: &'a str,
    ) -> Self {
        let super::super::FieldLabel { key, label } = field;
        Self {
            key,
            label,
            clamped: range.clamp(value),
            range,
            unit,
        }
    }

    pub(in crate::controls) fn stepper(
        self,
        host: KeyedHost<'_>,
        disabled: bool,
        on_change: impl Fn(&mut SettingsState, f64, &mut Tx) + 'static,
    ) -> El {
        let on_change: KeyedNumberCommitFn = Rc::new(on_change);
        let (dec_btn, inc_btn) = self.stepper_buttons(host.look, disabled, &on_change);
        let value_box = keyed_number_box(
            host.state,
            host.look,
            KeyedNumberBox {
                key: self.key.clone(),
                label: self.label,
                current: self.clamped,
                range: self.range,
                unit: self.unit,
                box_width: 64.0,
                height: 30.0,
                pad_x: 8.0,
                disabled,
                framed: true,
                is_slider: false,
                on_change,
            },
        );
        // Each child (`dec_btn`, `value_box`, `inc_btn`) applies DISABLED_OPACITY once.
        row()
            .key(format!("{}-stepper", self.key))
            .disabled(disabled)
            .gap(6.0)
            .items_center()
            .child(dec_btn)
            .child(value_box)
            .child(inc_btn)
    }

    fn stepper_buttons(
        &self,
        look: &KylverLook,
        disabled: bool,
        on_change: &KeyedNumberCommitFn,
    ) -> (El, El) {
        let can_dec = !disabled && self.clamped > self.range.min() + EPSILON;
        let can_inc = !disabled && self.clamped < self.range.max() - EPSILON;
        let dec = self.step_btn(look, (-1, !can_dec), on_change);
        let inc = self.step_btn(look, (1, !can_inc), on_change);
        (dec, inc)
    }

    fn step_btn(
        &self,
        look: &KylverLook,
        (delta, disabled): (i32, bool),
        on_change: &KeyedNumberCommitFn,
    ) -> El {
        let (suffix, verb, icon) = if delta < 0 {
            ("dec", "Decrease", IconName::Minus)
        } else {
            ("inc", "Increase", IconName::Plus)
        };
        let key = self.key.clone();
        let fallback_val = self.range.stepped(self.clamped, delta);
        let cb = Rc::clone(on_change);
        icon_button(
            look,
            format!("{}-{suffix}", self.key),
            format!("{verb} {}", self.label),
            icon,
            disabled,
            move |s, tx| {
                let step = KeyedStep {
                    key: &key,
                    delta,
                    fallback_val,
                    on_change: &cb,
                };
                apply_keyed_step(s, step, tx);
            },
        )
    }

    pub(in crate::controls) fn slider(
        self,
        host: KeyedHost<'_>,
        input: SliderInput,
        on_change: impl Fn(&mut SettingsState, f64, &mut Tx) + 'static,
    ) -> El {
        let on_change: KeyedNumberCommitFn = Rc::new(on_change);
        let slider = self.slider_track_el(host.look, input, &on_change);
        let gap = input.style.gap;
        let readout_el = self.slider_readout(host, input, on_change);
        row()
            .gap(gap)
            .items_center()
            .child(slider)
            .child(readout_el)
    }

    fn slider_track_el(
        &self,
        look: &KylverLook,
        input: SliderInput,
        on_change: &KeyedNumberCommitFn,
    ) -> El {
        let SliderInput { current, style } = input;
        let frac = self.range.fraction(current) as f32;
        let base = el()
            .key(format!("{}-slider", self.key))
            .role("slider")
            .label(self.label.clone())
            .a11y_value(readout(self.range, current, self.unit))
            .range_value(current, self.range.min(), self.range.max())
            .range_step(self.range.step())
            .size(style.track_width, 24.0)
            .disabled(style.disabled);
        let base = if style.disabled {
            base.layer_opacity(DISABLED_OPACITY)
        } else {
            base.cursor(Cursor::Pointer).focusable(true).focus_ring(
                2.0,
                2.0,
                look.kit.c.border_focus,
            )
        };
        let attached = if style.disabled {
            base
        } else {
            KeyedSlider {
                key: self.key.clone(),
                unit: self.unit.to_owned(),
                range: self.range,
                clamped: self.clamped,
                snap_mark: style.snap_mark,
            }
            .attach(base, style.commit_on_release, Rc::clone(on_change))
        };
        if style.plain {
            plain_slider_track(attached, look, frac, style)
        } else {
            slider_track(attached, look, frac)
        }
    }

    fn slider_readout(
        self,
        host: KeyedHost<'_>,
        input: SliderInput,
        on_change: KeyedNumberCommitFn,
    ) -> El {
        let SliderInput { current, style } = input;
        if style.plain {
            return row()
                .w(style.readout_width)
                .justify_end()
                .items_center()
                .child(
                    text(readout(self.range, current, self.unit))
                        .font(compact_font(host.look))
                        .color(host.look.kit.c.text_base),
                );
        }
        keyed_number_box(
            host.state,
            host.look,
            KeyedNumberBox {
                key: self.key,
                label: self.label,
                current,
                range: self.range,
                unit: self.unit,
                box_width: style.readout_width,
                height: 30.0,
                pad_x: 8.0,
                disabled: style.disabled,
                framed: true,
                is_slider: true,
                on_change,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::Arc;

    use rune::{Cx, Env, Key, KeyEvent, Runtime};

    use super::*;
    use crate::controls::keyed_slider_commit_control;
    use crate::host::InMemorySettingsHost;
    use crate::state::SettingsPage;

    thread_local! {
        static TEST_COMMITS: RefCell<Vec<f64>> = const { RefCell::new(Vec::new()) };
        static TEST_PLAIN_CASE: std::cell::Cell<PlainTestCase> = const {
            std::cell::Cell::new(PlainTestCase {
                key: "test-live",
                label: "Test Live",
                value: 50.0,
                max: 100.0,
                snap_to_mark: false,
            })
        };
    }

    fn test_view(s: &SettingsState, _: &mut Cx<SettingsState>) -> El {
        keyed_slider_commit_control(
            s,
            &s.look,
            "test-commit".to_owned(),
            "Test Commit".to_owned(),
            50.0,
            Range::new(0.0, 100.0, 1.0),
            "%",
            |_state, val, _| {
                TEST_COMMITS.with(|c| c.borrow_mut().push(val));
            },
        )
    }

    fn make_test_runtime(
        page: SettingsPage,
        view: fn(&SettingsState, &mut Cx<SettingsState>) -> El,
    ) -> Runtime<SettingsState> {
        TEST_COMMITS.with(|c| c.borrow_mut().clear());
        let host = Arc::new(InMemorySettingsHost::default());
        let state = SettingsState::new(host, page);
        let mut rt = Runtime::new(state, view, (320.0, 30.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt
    }

    #[derive(Clone, Copy)]
    struct PlainTestCase {
        key: &'static str,
        label: &'static str,
        value: f64,
        max: f64,
        snap_to_mark: bool,
    }

    fn plain_test_view(s: &SettingsState, _: &mut Cx<SettingsState>) -> El {
        let case = TEST_PLAIN_CASE.with(std::cell::Cell::get);
        let spec = crate::controls::PlainSliderSpec {
            key: case.key.to_owned(),
            label: case.label.to_owned(),
            value: case.value,
            range: Range::new(0.0, case.max, 1.0),
            unit: "%",
            track_width: 176.0,
            readout_width: 48.0,
            gap: 8.0,
            mark_value: Some(100.0),
            snap_to_mark: case.snap_to_mark,
            backdrop: None,
        };
        crate::controls::keyed_plain_slider(s, &s.look, spec, |_state, val, _| {
            TEST_COMMITS.with(|c| c.borrow_mut().push(val));
        })
    }

    fn make_plain_runtime(case: PlainTestCase) -> Runtime<SettingsState> {
        TEST_PLAIN_CASE.with(|c| c.set(case));
        make_test_runtime(SettingsPage::Audio, plain_test_view)
    }

    fn recorded_commits() -> Vec<f64> {
        TEST_COMMITS.with(|c| c.borrow().clone())
    }

    #[test]
    fn commit_slider_defers_callback_until_drag_release_and_commits_steps() {
        let mut rt = make_test_runtime(SettingsPage::Appearance, test_view);

        // Knob starts near x = 88 (50% of 176px track).
        rt.pointer_move(88.0, 15.0);
        rt.pointer_down(88.0, 15.0);
        rt.frame(0.0);
        rt.pointer_move(110.0, 15.0);
        rt.pointer_move(130.0, 15.0);
        rt.pointer_move(150.0, 15.0);
        rt.frame(0.0);
        assert!(
            recorded_commits().is_empty(),
            "drag moves must not fire commit callback"
        );
        let live_val = rt
            .state
            .slider_fields
            .get("test-commit")
            .expect("slider field state")
            .slider
            .value();
        assert!(live_val > 80.0, "expected live_val > 80.0, got {live_val}");

        rt.pointer_up(150.0, 15.0);
        rt.frame(0.0);
        let commits = recorded_commits();
        assert_eq!(commits.len(), 1);
        assert!((commits[0] - live_val).abs() < EPSILON);

        // Click on the held knob position and release without moving -> no commit.
        let knob_x = 8.0 + (live_val as f32 / 100.0) * (176.0 - 16.0);
        rt.pointer_move(knob_x, 15.0);
        rt.pointer_down(knob_x, 15.0);
        rt.pointer_up(knob_x, 15.0);
        rt.frame(0.0);
        assert_eq!(recorded_commits().len(), 1);

        // Track jump-click (down away from knob, then up) commits once on release.
        rt.pointer_move(168.0, 15.0);
        rt.pointer_down(168.0, 15.0);
        rt.frame(0.0);
        assert_eq!(recorded_commits().len(), 1);
        rt.pointer_up(168.0, 15.0);
        rt.frame(0.0);
        let commits = recorded_commits();
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[1], 100.0);

        // Keyboard step commits immediately from the held value (not stale backend 50).
        rt.key(KeyEvent::from(Key::Left));
        rt.frame(0.0);
        let commits = recorded_commits();
        assert_eq!(commits.len(), 3);
        assert_eq!(commits[2], 99.0);
    }

    #[test]
    fn commit_slider_cancelled_drag_does_not_commit() {
        let mut rt = make_test_runtime(SettingsPage::Appearance, test_view);

        rt.pointer_move(88.0, 15.0);
        rt.pointer_down(88.0, 15.0);
        rt.frame(0.0);
        rt.pointer_move(140.0, 15.0);
        rt.frame(0.0);
        let dragged = rt
            .state
            .slider_fields
            .get("test-commit")
            .expect("slider field state")
            .slider
            .value();
        assert!(dragged > 70.0, "expected dragged > 70.0, got {dragged}");
        rt.key(KeyEvent::from(Key::Escape));
        rt.pointer_up(140.0, 15.0);
        rt.frame(0.0);
        assert!(recorded_commits().is_empty());
    }

    fn slider_a11y_value(rt: &Runtime<SettingsState>, label: &str) -> String {
        rt.accessibility_tree()
            .nodes
            .into_iter()
            .map(|(_, node)| node)
            .find(|node| node.label() == Some(label))
            .and_then(|node| node.value().map(str::to_owned))
            .expect("slider a11y value")
    }

    #[test]
    fn live_slider_updates_readout_immediately_coalesces_drag_and_commits_final_on_release() {
        let mut rt = make_plain_runtime(PlainTestCase {
            key: "test-live",
            label: "Test Live",
            value: 50.0,
            max: 100.0,
            snap_to_mark: false,
        });

        // Grab knob near center (50%) and drag rapidly across multiple positions.
        rt.pointer_move(88.0, 15.0);
        rt.pointer_down(88.0, 15.0);
        rt.frame(0.0);
        rt.pointer_move(105.0, 15.0);
        rt.pointer_move(122.0, 15.0);
        rt.pointer_move(140.0, 15.0);
        rt.pointer_move(158.0, 15.0);
        rt.frame(0.0);

        let live_val = rt
            .state
            .slider_fields
            .get("test-live")
            .expect("slider field state")
            .slider
            .value();
        assert!(live_val > 85.0, "expected live_val > 85.0, got {live_val}");
        assert_eq!(
            slider_a11y_value(&rt, "Test Live"),
            format!("{live_val:.0}%"),
            "rendered readout must follow pointer immediately despite stale backend 50%"
        );
        // Burst moves inside debounce window must coalesce rather than firing per move.
        let mid_commits = recorded_commits();
        assert!(
            mid_commits.len() <= 2,
            "expected coalesced commits mid-drag, got {mid_commits:?}"
        );
        assert!(rt.state.has_pending_slider_commits());

        // Release guarantees final commit immediately even before debounce elapses.
        rt.pointer_up(158.0, 15.0);
        rt.frame(0.0);
        assert!(!rt.state.has_pending_slider_commits());
        let commits = recorded_commits();
        assert_eq!(commits.last().copied(), Some(live_val));

        // Post-release stale backend value (50.0) remains suppressed on subsequent frames.
        assert_eq!(
            slider_a11y_value(&rt, "Test Live"),
            format!("{live_val:.0}%"),
            "stale backend snapshot must not snap readout back after release"
        );
        let prev_count = commits.len();

        // Keyboard nudge commits immediately from the held value.
        rt.key(KeyEvent::from(Key::Right));
        rt.frame(0.0);
        let commits = recorded_commits();
        assert_eq!(commits.len(), prev_count + 1);
        assert!((commits[prev_count] - (live_val + 1.0)).abs() < EPSILON);
    }

    fn x_for_boosted_value(val: f32) -> f32 {
        8.0 + (val / 150.0) * (176.0 - 16.0)
    }

    #[test]
    fn plain_slider_marks_unity_below_thumb_snaps_lightly_and_keeps_keyboard_precise() {
        let mut rt = make_plain_runtime(PlainTestCase {
            key: "test-unity",
            label: "Test Unity",
            value: 100.0,
            max: 150.0,
            snap_to_mark: true,
        });
        let els = rt.elements();
        let mark = els
            .iter()
            .find(|e| e.key.as_deref() == Some("mark-nominal"))
            .expect("nominal mark");
        let thumb = els
            .iter()
            .find(|e| e.key.as_deref() == Some("thumb"))
            .expect("thumb");
        assert!(
            mark.rect[1] >= thumb.rect[1] + thumb.rect[3],
            "nominal mark {:?} must stay visible below thumb {:?}",
            mark.rect,
            thumb.rect
        );

        let slider_val = |runtime: &Runtime<SettingsState>| {
            runtime
                .state
                .slider_fields
                .get("test-unity")
                .expect("unity slider state")
                .slider
                .value()
        };
        let drag_from_to = |runtime: &mut Runtime<SettingsState>, from: f32, to: f32| {
            let x0 = x_for_boosted_value(from);
            let x1 = x_for_boosted_value(to);
            runtime.pointer_move(x0, 12.0);
            runtime.pointer_down(x0, 12.0);
            runtime.frame(0.0);
            runtime.pointer_move(x1, 12.0);
            runtime.frame(0.0);
            runtime.pointer_up(x1, 12.0);
            runtime.frame(0.0);
            slider_val(runtime)
        };

        // Click jump off-knob to 50%, then drag into and out of the 100% snap zone.
        assert_eq!(drag_from_to(&mut rt, 50.0, 50.0), 50.0);
        assert_eq!(drag_from_to(&mut rt, 50.0, 98.0), 100.0);
        assert_eq!(drag_from_to(&mut rt, 100.0, 102.0), 100.0);
        assert_eq!(drag_from_to(&mut rt, 100.0, 95.0), 95.0);
        assert_eq!(drag_from_to(&mut rt, 95.0, 105.0), 105.0);

        // Return to 100% and verify keyboard steps stay precise and untrapped.
        assert_eq!(drag_from_to(&mut rt, 105.0, 100.0), 100.0);
        let before_kb = recorded_commits().len();
        rt.key(KeyEvent::from(Key::Right));
        rt.frame(0.0);
        rt.key(KeyEvent::from(Key::Left));
        rt.frame(0.0);
        rt.key(KeyEvent::from(Key::Left));
        rt.frame(0.0);
        let commits = recorded_commits();
        assert_eq!(&commits[before_kb..], &[101.0, 100.0, 99.0]);
    }
}
